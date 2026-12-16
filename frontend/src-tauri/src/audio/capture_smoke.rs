//! Capture smoke: one recording through the production start and stop paths,
//! with known synthetic speech, checked and reported without a person.
//!
//! `real_devices` (ignored; run it with `scripts/capture-smoke.ps1`) opens the
//! default microphone and the default output through `start_selected_session`,
//! the entry behind the start command, with live transcription by a Parakeet
//! model from `CLAWSCRIBE_CAPTURE_SMOKE_MODEL`. While it records it plays the
//! script below to the Windows default output with Windows speech synthesis,
//! then stops through the production Stop, waits for the background audio save
//! and checks the result. `dry_run_without_devices` runs the same Stop, checks
//! and report over the synthetic audio fixture, so the harness itself is tested
//! on machines without audio devices.
//!
//! Isolation: the smoke is a mock Tauri app, not a second app instance. Its
//! data folder (settings stores), database, recordings folder and model folder
//! all live in one new temporary folder. It never opens the installed app's data
//! folder, library, credentials, autostart entry or global shortcuts: the mock
//! app registers no such plugin, automatic notes and webhooks stay off because
//! its settings store is empty, and the fixture refuses to run when the data
//! folder would resolve anywhere else.
use super::recording_commands::smoke_hooks::{self, Isolation};
use super::recording_commands::{start_selected_session, SelectedStart};
use super::recording_state::{AudioChunk, DeviceType as RecordingDeviceType};
use serde::Serialize;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tauri::{Listener, Manager};
use tauri_plugin_store::StoreExt;

const MODEL_ENV: &str = "CLAWSCRIBE_CAPTURE_SMOKE_MODEL";
const SECONDS_ENV: &str = "CLAWSCRIBE_CAPTURE_SMOKE_SECONDS";
const REPORT_FILE: &str = "capture-smoke-report.json";

/// Default recording length: one pass of the script with lead-in and tail.
const DEFAULT_SECONDS: u64 = 75;
/// Accepted recording lengths. A long run of 30 minutes is 1800 seconds.
const MIN_SECONDS: u64 = 30;
const MAX_SECONDS: u64 = 7_200;
/// Silence after the recording started and before Stop.
const LEAD_IN: Duration = Duration::from_secs(3);
const TAIL: Duration = Duration::from_secs(3);

// Hard limits. Crossing any of them fails the smoke.
/// Start includes loading the speech model, which takes seconds from a cold disk.
const START_LIMIT: Duration = Duration::from_secs(120);
/// Stop may wait two minutes for queued speech (the production drain limit);
/// the rest covers the capture flush, files and the library commit.
const STOP_LIMIT: Duration = Duration::from_secs(150);
/// The saved audio may be shorter than the recorded length by at most this.
const MAX_AUDIO_SHORTFALL_SECONDS: f64 = 1.0;
/// Lost capture of this many milliseconds or more fails.
const LOST_AUDIO_FAIL_MS: u64 = 1_000;
/// Extra time for the background save beyond the production encode limit.
const SAVE_MARGIN: Duration = Duration::from_secs(30);
/// One pass of the speech script, PowerShell start-up included.
const PASS_LIMIT: Duration = Duration::from_secs(300);

/// Parakeet model folder names the engine discovers.
const PARAKEET_MODELS: &[&str] = &[
    "parakeet-tdt-0.6b-v3-int8",
    "parakeet-tdt-0.6b-v3-smoothquant-int8",
    "parakeet-tdt-0.6b-ultra-int8",
    "parakeet-tdt-0.6b-ultra-fp16",
    "parakeet-tdt-0.6b-v2-int8",
];

#[derive(Clone, Copy, Debug, Serialize, PartialEq, Eq)]
enum Language {
    German,
    English,
}

impl Language {
    fn culture(self) -> &'static str {
        match self {
            Self::German => "de-DE",
            Self::English => "en-US",
        }
    }
}

struct Line {
    language: Language,
    text: &'static str,
    /// Silence after the sentence. Silence and playback resuming after it
    /// are where earlier capture defects showed.
    pause_after_seconds: u32,
}

/// The known speech, about one minute per pass. Constant text only: nothing
/// from outside the test reaches the playback command.
const SCRIPT: &[Line] = &[
    Line {
        language: Language::German,
        text: "Guten Morgen, wir fangen mit der Besprechung an.",
        pause_after_seconds: 3,
    },
    Line {
        language: Language::English,
        text: "Good morning, let us start with the project update.",
        pause_after_seconds: 4,
    },
    Line {
        language: Language::German,
        text: "Genau.",
        pause_after_seconds: 3,
    },
    Line {
        language: Language::German,
        text: "Die Prüfung der Größen für die Übergabe ist fertig.",
        pause_after_seconds: 6,
    },
    Line {
        language: Language::English,
        text: "The release is planned for next Tuesday.",
        pause_after_seconds: 4,
    },
    Line {
        language: Language::German,
        text: "Passt.",
        pause_after_seconds: 8,
    },
    Line {
        language: Language::English,
        text: "Exactly.",
        pause_after_seconds: 3,
    },
    Line {
        language: Language::English,
        text: "Thank you, that sounds good to me.",
        pause_after_seconds: 3,
    },
    Line {
        language: Language::German,
        text: "Dann hören wir uns nächste Woche wieder.",
        pause_after_seconds: 3,
    },
];

// ---- matching ---------------------------------------------------------------

/// Lower case, German spelling folded (ä → ae, ö → oe, ü → ue, ß → ss),
/// punctuation dropped and spaces collapsed.
fn fold(text: &str) -> String {
    let mut folded = String::with_capacity(text.len());
    for character in text.chars().flat_map(char::to_lowercase) {
        match character {
            'ä' => folded.push_str("ae"),
            'ö' => folded.push_str("oe"),
            'ü' => folded.push_str("ue"),
            'ß' => folded.push_str("ss"),
            c if c.is_alphanumeric() => folded.push(c),
            _ => folded.push(' '),
        }
    }
    folded.split_whitespace().collect::<Vec<_>>().join(" ")
}

#[derive(Debug, Serialize)]
struct SentenceResult {
    language: Language,
    expected: &'static str,
    /// The whole sentence appears in one source's transcript.
    found: bool,
    /// Share of the sentence's words that appear in the transcript.
    word_recall: f64,
    sources: Vec<String>,
}

fn match_sentences(transcript: &BTreeMap<String, String>) -> Vec<SentenceResult> {
    let folded: Vec<(String, String)> = transcript
        .iter()
        .map(|(source, text)| (source.clone(), format!(" {} ", fold(text))))
        .collect();
    let all_words: std::collections::HashSet<String> = folded
        .iter()
        .flat_map(|(_, text)| text.split_whitespace().map(str::to_owned))
        .collect();
    SCRIPT
        .iter()
        .map(|line| {
            let expected = fold(line.text);
            let needle = format!(" {expected} ");
            let sources: Vec<String> = folded
                .iter()
                .filter(|(_, text)| text.contains(&needle))
                .map(|(source, _)| source.clone())
                .collect();
            let words: Vec<&str> = expected.split_whitespace().collect();
            let heard = words.iter().filter(|w| all_words.contains(**w)).count();
            SentenceResult {
                language: line.language,
                expected: line.text,
                found: !sources.is_empty(),
                word_recall: if words.is_empty() {
                    0.0
                } else {
                    heard as f64 / words.len() as f64
                },
                sources,
            }
        })
        .collect()
}

// ---- report -----------------------------------------------------------------

#[derive(Debug, Default, Serialize)]
struct StopTiming {
    /// From the Stop call until it returned. The recording slot is released
    /// just before Stop returns, so this is how long the slot was held.
    stop_call_ms: Option<u64>,
    /// Intervals between the stop path's progress events.
    capture_flush_ms: Option<u64>,
    transcript_drain_ms: Option<u64>,
    model_unload_ms: Option<u64>,
    files_and_library_ms: Option<u64>,
}

#[derive(Clone, Debug, Default, Serialize)]
struct Measured {
    started: bool,
    meeting_id: Option<String>,
    stop_returned: bool,
    stop_result: Option<String>,
    recorded_seconds: Option<f64>,
    audio_file: bool,
    audio_file_seconds: Option<f64>,
    audio_pending_at_stop: bool,
    background_save_finished: bool,
    background_save_ms: Option<u64>,
    audio_saved: Option<bool>,
    raw_capture_present: Option<bool>,
    meeting_in_library: bool,
    lost_audio_ms: Option<u64>,
    loss_events: Option<u64>,
    capture_incomplete: bool,
    other_capture_gaps: bool,
    slot_free_after_stop: bool,
    playback_failed: Option<String>,
}

/// The hard failures, with the thresholds above.
fn evaluate(measured: &Measured) -> Vec<String> {
    let mut failures = Vec::new();
    if !measured.started {
        failures.push("The recording did not start.".into());
        return failures;
    }
    if let Some(error) = &measured.playback_failed {
        // Without the known speech the run proves nothing about capture.
        failures.push(format!("The speech playback failed: {error}"));
    }
    if !measured.stop_returned {
        failures.push(format!(
            "Stop did not return within {} s.",
            STOP_LIMIT.as_secs()
        ));
        return failures;
    }
    if let Some(result) = &measured.stop_result {
        failures.push(format!("Stop did not stop the recording: {result}"));
    }
    if measured.audio_pending_at_stop && !measured.background_save_finished {
        failures.push("The background audio save did not finish in time.".into());
    }
    if !measured.audio_file {
        failures.push("No audio file was saved.".into());
    } else {
        match (measured.audio_file_seconds, measured.recorded_seconds) {
            (Some(audio), Some(recorded)) if recorded - audio > MAX_AUDIO_SHORTFALL_SECONDS => {
                failures.push(format!(
                    "The audio file is {:.2} s shorter than the recorded {recorded:.2} s (limit {MAX_AUDIO_SHORTFALL_SECONDS} s).",
                    recorded - audio
                ));
            }
            (None, _) => failures.push("The audio file length could not be read.".into()),
            (_, None) => failures.push("The recorded length is unknown.".into()),
            _ => {}
        }
    }
    if measured.audio_saved == Some(true) && measured.raw_capture_present == Some(true) {
        failures.push("The raw capture is still present after a successful save.".into());
    }
    if !measured.meeting_in_library {
        failures.push("The meeting is missing from the temporary library.".into());
    }
    if let Some(lost) = measured
        .lost_audio_ms
        .filter(|lost| *lost >= LOST_AUDIO_FAIL_MS)
    {
        failures.push(format!(
            "{lost} ms of audio were lost (limit below {LOST_AUDIO_FAIL_MS} ms)."
        ));
    }
    failures
}

#[derive(Debug, Serialize)]
struct Report {
    mode: &'static str,
    passed: bool,
    failures: Vec<String>,
    folder: String,
    microphone: Option<String>,
    output: Option<String>,
    voices: Vec<String>,
    requested_seconds: Option<u64>,
    playback_passes: u32,
    live_transcription: Option<bool>,
    speech_model: Option<String>,
    start_ms: Option<u64>,
    stop: StopTiming,
    #[serde(flatten)]
    measured: Measured,
    transcript: BTreeMap<String, String>,
    sentences: Vec<SentenceResult>,
    warnings: Vec<String>,
}

fn optional<T: std::fmt::Display>(value: &Option<T>) -> String {
    value
        .as_ref()
        .map_or_else(|| "unknown".to_string(), ToString::to_string)
}

impl Report {
    fn plain(&self) -> String {
        let m = &self.measured;
        let mut out = vec![
            format!(
                "Capture smoke ({}): {}",
                self.mode,
                if self.passed { "PASSED" } else { "FAILED" }
            ),
            format!("Folder: {}", self.folder),
        ];
        for failure in &self.failures {
            out.push(format!("  FAIL {failure}"));
        }
        out.push(format!(
            "Devices: microphone {}, output {}",
            optional(&self.microphone),
            optional(&self.output)
        ));
        if !self.voices.is_empty() {
            out.push(format!("Voices: {}", self.voices.join(", ")));
        }
        out.push(format!(
            "Recording: start {} ms, recorded {} s, playback passes {}, live transcription {}, speech model {}",
            optional(&self.start_ms),
            optional(&m.recorded_seconds.map(|s| format!("{s:.2}"))),
            self.playback_passes,
            optional(&self.live_transcription),
            optional(&self.speech_model)
        ));
        out.push(format!(
            "Stop: call {} ms (recording slot held), capture flush {} ms, transcript drain {} ms, model unload {} ms, files and library {} ms; slot free afterwards {}",
            optional(&self.stop.stop_call_ms),
            optional(&self.stop.capture_flush_ms),
            optional(&self.stop.transcript_drain_ms),
            optional(&self.stop.model_unload_ms),
            optional(&self.stop.files_and_library_ms),
            m.slot_free_after_stop
        ));
        out.push(format!(
            "Audio: file {}, length {} s against recorded {} s, background save {} ms, saved {}, raw capture removed {}",
            m.audio_file,
            optional(&m.audio_file_seconds.map(|s| format!("{s:.2}"))),
            optional(&m.recorded_seconds.map(|s| format!("{s:.2}"))),
            optional(&m.background_save_ms),
            optional(&m.audio_saved),
            optional(&m.raw_capture_present.map(|present| !present)),
        ));
        out.push(format!(
            "Loss: {} ms in {} events, capture incomplete {}, other gaps {}; meeting in library {}",
            optional(&m.lost_audio_ms),
            optional(&m.loss_events),
            m.capture_incomplete,
            m.other_capture_gaps,
            m.meeting_in_library
        ));
        if self.transcript.is_empty() {
            out.push("Transcript: none".into());
        }
        for (source, text) in &self.transcript {
            out.push(format!("Transcript [{source}]: {text}"));
        }
        let found = self.sentences.iter().filter(|s| s.found).count();
        out.push(format!(
            "Sentences recognised: {found} of {} (reported, not failing)",
            self.sentences.len()
        ));
        for sentence in &self.sentences {
            out.push(format!(
                "  {} [{}] words {:.0}% {}",
                if sentence.found { "found  " } else { "missing" },
                sentence.language.culture(),
                sentence.word_recall * 100.0,
                sentence.expected
            ));
        }
        for warning in &self.warnings {
            out.push(format!("Warning: {warning}"));
        }
        out.join("\n")
    }

    fn publish(&self, root: &Path) -> PathBuf {
        let path = root.join(REPORT_FILE);
        match serde_json::to_vec_pretty(self) {
            Ok(bytes) => {
                if std::fs::write(&path, bytes).is_err() {
                    println!("Could not write the JSON report");
                }
            }
            Err(_) => println!("Could not serialize the JSON report"),
        }
        println!("{}", self.plain());
        println!("Capture smoke report: {}", path.display());
        path
    }
}

// ---- the isolated app -------------------------------------------------------

type Events = Arc<Mutex<Vec<(Instant, &'static str, serde_json::Value)>>>;

struct Smoke {
    app: tauri::App<tauri::test::MockRuntime>,
    pool: sqlx::SqlitePool,
    root: PathBuf,
    recordings: PathBuf,
    events: Events,
}

const OBSERVED_EVENTS: &[&str] = &[
    "recording-started",
    "recording-shutdown-progress",
    "recording-stopped",
    super::background_save::FINISHED_EVENT,
    "recording-warning",
    "recording-error",
    "transcription-warning",
    "live-model-start-failed",
];

impl Smoke {
    async fn new(root: &Path) -> Result<Self, String> {
        let root = root.to_path_buf();
        let app_data = root.join("app-data");
        let recordings = root.join("recordings");
        for folder in [&app_data, &recordings] {
            std::fs::create_dir_all(folder).map_err(|e| format!("Temporary folder: {e}"))?;
        }
        let db_manager = crate::database::manager::DatabaseManager::new_isolated(
            &root.join("library.sqlite").to_string_lossy(),
            &root.join("absent.sqlite").to_string_lossy(),
        )
        .await
        .map_err(|e| format!("Temporary library: {e}"))?;
        let pool = db_manager.pool().clone();
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        // An absolute identifier: the path resolver joins it onto the
        // platform data folder, so the app data folder becomes this
        // temporary folder and every settings store is written there.
        context.config_mut().identifier = app_data.to_string_lossy().into_owned();
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::default().build())
            .manage(crate::knowledge::KnowledgeState::default())
            .manage(crate::state::AppState { db_manager })
            .build(context)
            .map_err(|e| format!("Mock app: {e}"))?;
        let resolved = app
            .path()
            .app_data_dir()
            .map_err(|e| format!("App data folder: {e}"))?;
        if resolved != app_data {
            return Err(
                "The mock app's data folder is not the temporary folder; refusing to run.".into(),
            );
        }
        if crate::database::recovery::data_dir().is_some() {
            return Err("A recovery library is active in this process; refusing to run.".into());
        }
        let behavior = app
            .store(crate::behavior_settings::STORE_FILE)
            .map_err(|_| "Behaviour settings store")?;
        if !behavior.is_empty() {
            return Err("The temporary behaviour settings are not empty; refusing to run.".into());
        }
        let events: Events = Arc::default();
        for &name in OBSERVED_EVENTS {
            let received = events.clone();
            app.listen(name, move |event| {
                let payload = serde_json::from_str(event.payload()).unwrap_or_default();
                received.lock().unwrap_or_else(|e| e.into_inner()).push((
                    Instant::now(),
                    name,
                    payload,
                ));
            });
        }
        Ok(Self {
            app,
            pool,
            root,
            recordings,
            events,
        })
    }

    /// Closes the temporary library so its files can be removed.
    async fn close(self) {
        self.pool.close().await;
        drop(self.app);
    }

    fn handle(&self) -> tauri::AppHandle<tauri::test::MockRuntime> {
        self.app.handle().clone()
    }

    fn events(&self, name: &str) -> Vec<(Instant, serde_json::Value)> {
        self.events
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .filter(|(_, event, _)| *event == name)
            .map(|(at, _, payload)| (*at, payload.clone()))
            .collect()
    }

    /// Settings for a real start: recordings in the temporary folder, trusted
    /// as if picked in the folder picker; no floating controls.
    async fn configure_real_start(&self) -> Result<(), String> {
        let app = self.app.handle();
        let preferences = super::RecordingPreferences {
            save_folder: self.recordings.clone(),
            auto_save: true,
            auto_open_floating_controls: false,
            remember_floating_position: false,
            preferred_mic_device: None,
            preferred_system_device: None,
            ..Default::default()
        };
        app.store("recording_preferences.json")
            .map_err(|_| "Recording preferences store")?
            .set(
                "preferences",
                serde_json::to_value(&preferences).map_err(|e| e.to_string())?,
            );
        let trust = app
            .store(crate::trusted_roots::STORE_FILE)
            .map_err(|_| "Trusted folders store")?;
        trust.set("trusted", serde_json::json!([self.recordings]));
        trust.set("takeover_done", true);
        trust.set("registered_takeover_done", true);
        let loaded = super::recording_preferences::load_recording_preferences(app)
            .await
            .map_err(|e| format!("Recording preferences: {e}"))?;
        if loaded.save_folder != self.recordings
            || loaded.folder_notice.is_some()
            || loaded.auto_open_floating_controls
        {
            return Err(
                "The start would not use the temporary recordings folder; refusing to run.".into(),
            );
        }
        if crate::summary::automatic::get_automatic_summary_preference(app.clone()).await? {
            return Err(
                "Automatic notes are on in the temporary settings; refusing to run.".into(),
            );
        }
        Ok(())
    }

    /// Links (or copies) the model files into the temporary model folder and
    /// selects the model as the live Parakeet model.
    async fn install_model(&self, model: &Path) -> Result<String, String> {
        let name = model
            .file_name()
            .and_then(|name| name.to_str())
            .filter(|name| PARAKEET_MODELS.contains(name))
            .ok_or_else(|| {
                format!(
                    "{MODEL_ENV} must name a Parakeet model folder called one of: {}",
                    PARAKEET_MODELS.join(", ")
                )
            })?
            .to_owned();
        let target = self
            .root
            .join("app-data")
            .join("models")
            .join("parakeet")
            .join(&name);
        std::fs::create_dir_all(&target).map_err(|e| format!("Model folder: {e}"))?;
        let entries = std::fs::read_dir(model).map_err(|e| format!("{MODEL_ENV}: {e}"))?;
        for entry in entries.flatten() {
            let source = entry.path();
            if !source.is_file() {
                continue;
            }
            let destination = target.join(entry.file_name());
            if std::fs::hard_link(&source, &destination).is_err() {
                std::fs::copy(&source, &destination).map_err(|e| format!("Model copy: {e}"))?;
            }
        }
        crate::parakeet_engine::commands::set_models_directory(self.app.handle());
        crate::database::repositories::setting::SettingsRepository::save_transcript_config(
            &self.pool, "parakeet", &name,
        )
        .await
        .map_err(|e| format!("Transcript settings: {e}"))?;
        Ok(name)
    }
}

// ---- stop, save and checks ---------------------------------------------------

struct Run<'a> {
    mode: &'static str,
    smoke: &'a Smoke,
    microphone: Option<String>,
    output: Option<String>,
    voices: Vec<String>,
    requested_seconds: Option<u64>,
    playback_passes: u32,
    speech_model: Option<String>,
    start_ms: Option<u64>,
    measured: Measured,
    warnings: Vec<String>,
}

impl<'a> Run<'a> {
    fn new(mode: &'static str, smoke: &'a Smoke) -> Self {
        Self {
            mode,
            smoke,
            microphone: None,
            output: None,
            voices: Vec::new(),
            requested_seconds: None,
            playback_passes: 0,
            speech_model: None,
            start_ms: None,
            measured: Measured::default(),
            warnings: Vec::new(),
        }
    }

    fn report(self, stop: StopTiming, transcript: BTreeMap<String, String>) -> Report {
        let failures = evaluate(&self.measured);
        let mut warnings = self.warnings;
        if let (Some(audio), Some(recorded)) = (
            self.measured.audio_file_seconds,
            self.measured.recorded_seconds,
        ) {
            if audio - recorded > MAX_AUDIO_SHORTFALL_SECONDS {
                warnings.push(format!(
                    "The audio file is {:.2} s longer than the recorded {recorded:.2} s.",
                    audio - recorded
                ));
            }
        }
        for name in [
            "recording-warning",
            "recording-error",
            "transcription-warning",
            "live-model-start-failed",
        ] {
            for (_, payload) in self.smoke.events(name) {
                warnings.push(match payload {
                    serde_json::Value::String(text) => format!("{name}: {text}"),
                    other => format!("{name}: {other}"),
                });
            }
        }
        let live_transcription = self
            .smoke
            .events("recording-started")
            .last()
            .and_then(|(_, payload)| payload["recording_mode"].as_str().map(|m| m == "live"));
        Report {
            mode: self.mode,
            passed: failures.is_empty(),
            failures,
            folder: self.smoke.root.display().to_string(),
            microphone: self.microphone,
            output: self.output,
            voices: self.voices,
            requested_seconds: self.requested_seconds,
            playback_passes: self.playback_passes,
            live_transcription,
            speech_model: self.speech_model,
            start_ms: self.start_ms,
            stop,
            measured: self.measured,
            sentences: match_sentences(&transcript),
            transcript,
            warnings,
        }
    }

    /// Stops through the production Stop, waits for the background save and
    /// measures everything the checks need.
    async fn stop_save_and_check(mut self) -> Report {
        let smoke = self.smoke;
        self.measured.started = true;
        self.measured.recorded_seconds = smoke_hooks::active_seconds();
        let called = Instant::now();
        let result = tokio::time::timeout(STOP_LIMIT, smoke_hooks::stop(smoke.handle())).await;
        let returned = Instant::now();
        let mut stop = StopTiming::default();
        match result {
            Err(_) => return self.report(stop, BTreeMap::new()),
            Ok(result) => {
                self.measured.stop_returned = true;
                stop.stop_call_ms = Some(ms(returned - called));
                match result {
                    Ok(true) => {}
                    Ok(false) => {
                        self.measured.stop_result = Some("no recording was running".into())
                    }
                    Err(error) => self.measured.stop_result = Some(error),
                }
            }
        }
        stop_intervals(&smoke.events("recording-shutdown-progress"), &mut stop);
        match crate::audio::inference::claim_job() {
            Ok(permit) => {
                self.measured.slot_free_after_stop = true;
                drop(permit);
            }
            Err(_) => self.measured.slot_free_after_stop = false,
        }

        let stopped = smoke
            .events("recording-stopped")
            .last()
            .map(|(_, payload)| payload.clone())
            .unwrap_or_default();
        let meeting_id = stopped["meeting_id"].as_str().map(str::to_owned);
        self.measured.meeting_id = meeting_id.clone();
        self.measured.audio_pending_at_stop = stopped["audio_pending"] == true;
        self.measured.capture_incomplete = stopped["capture_incomplete"] == true;
        self.measured.other_capture_gaps = stopped["other_capture_gaps"] == true;
        self.measured.lost_audio_ms = stopped["capture_lost_ms"].as_u64();
        if !self.measured.audio_pending_at_stop {
            self.measured.audio_saved = stopped["audio_saved"].as_bool();
        }

        if self.measured.audio_pending_at_stop {
            let limit = super::audio_spool::encode_timeout(
                self.measured.recorded_seconds.unwrap_or_default(),
            ) + SAVE_MARGIN;
            self.measured.background_save_finished = super::background_save::wait_idle(limit).await;
            let finished = smoke.events(super::background_save::FINISHED_EVENT);
            if let Some((at, payload)) = finished.last() {
                self.measured.background_save_ms = Some(ms(at.saturating_duration_since(returned)));
                self.measured.audio_saved = payload["audio_saved"].as_bool();
            }
        }

        let folder = stopped["folder_path"].as_str().map(PathBuf::from);
        if let Some(folder) = &folder {
            let audio = folder.join("audio.mp4");
            self.measured.audio_file = audio.is_file();
            if self.measured.audio_file {
                self.measured.audio_file_seconds = audio_seconds(audio).await;
            }
            self.measured.raw_capture_present = Some(has_raw_capture(folder));
        }

        let mut transcript = BTreeMap::new();
        if let Some(id) = &meeting_id {
            self.measured.meeting_in_library =
                sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM active_meetings WHERE id = ?")
                    .bind(id)
                    .fetch_one(&smoke.pool)
                    .await
                    .is_ok_and(|count| count == 1);
            let outcome: Option<super::outcome::RecordingOutcome> =
                sqlx::query_as("SELECT * FROM recording_outcomes WHERE meeting_id = ?")
                    .bind(id)
                    .fetch_optional(&smoke.pool)
                    .await
                    .unwrap_or_default();
            if let Some(details) = outcome.and_then(|outcome| outcome.capture_details) {
                self.measured.lost_audio_ms = details.lost_ms.or(self.measured.lost_audio_ms);
                self.measured.loss_events =
                    Some(details.loss_events.len() as u64 + u64::from(details.loss_events_omitted));
                self.measured.other_capture_gaps |= details.other_capture_gaps;
            }
            let rows: Vec<(Option<String>, String)> = sqlx::query_as(
                "SELECT speaker, transcript FROM transcripts WHERE meeting_id = ?
                 ORDER BY audio_start_time, timestamp",
            )
            .bind(id)
            .fetch_all(&smoke.pool)
            .await
            .unwrap_or_default();
            for (speaker, text) in rows {
                let entry: &mut String = transcript
                    .entry(speaker.unwrap_or_else(|| "unattributed".into()))
                    .or_default();
                if !entry.is_empty() {
                    entry.push(' ');
                }
                entry.push_str(text.trim());
            }
        } else {
            self.warnings
                .push("Stop reported no meeting ID; the library was not checked.".into());
        }
        self.report(stop, transcript)
    }
}

fn ms(duration: Duration) -> u64 {
    u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
}

/// Intervals between the stop path's progress stages. Without live
/// transcription the drain and unload stages are not reported.
fn stop_intervals(progress: &[(Instant, serde_json::Value)], stop: &mut StopTiming) {
    let at = |stage: &str| {
        progress
            .iter()
            .find(|(_, payload)| payload["stage"] == stage)
            .map(|(at, _)| *at)
    };
    let between = |from: Option<Instant>, to: Option<Instant>| match (from, to) {
        (Some(from), Some(to)) => Some(ms(to.saturating_duration_since(from))),
        _ => None,
    };
    let stopping = at("stopping_audio");
    let draining = at("processing_transcripts");
    let unloading = at("unloading_model");
    let finalizing = at("finalizing");
    stop.capture_flush_ms = between(stopping, draining.or(unloading).or(finalizing));
    stop.transcript_drain_ms = between(draining, unloading);
    stop.model_unload_ms = between(unloading, finalizing);
    stop.files_and_library_ms = between(finalizing, at("complete"));
}

fn has_raw_capture(folder: &Path) -> bool {
    std::fs::read_dir(folder.join(".audio-spool"))
        .map(|entries| {
            entries
                .flatten()
                .any(|entry| entry.path().extension().and_then(|e| e.to_str()) == Some("chunk"))
        })
        .unwrap_or(false)
}

async fn audio_seconds(path: PathBuf) -> Option<f64> {
    tokio::task::spawn_blocking(move || {
        super::import::extract_duration_from_metadata(&path)
            .ok()
            .or_else(|| {
                super::decoder::decode_audio_file(&path)
                    .ok()
                    .map(|decoded| decoded.duration_seconds)
            })
    })
    .await
    .ok()
    .flatten()
}

// ---- speech playback ----------------------------------------------------------

/// The PowerShell script that speaks one pass of `SCRIPT` to the Windows
/// default output. Built only from the constants above.
fn playback_script() -> String {
    let mut script = String::from(
        "$ErrorActionPreference = 'Stop'\n\
         Add-Type -AssemblyName System.Speech\n\
         $synth = New-Object System.Speech.Synthesis.SpeechSynthesizer\n\
         $synth.SetOutputToDefaultAudioDevice()\n\
         $synth.Volume = 100\n\
         $voices = @($synth.GetInstalledVoices() | Where-Object { $_.Enabled } | ForEach-Object { $_.VoiceInfo })\n\
         function Say([string]$culture, [string]$text, [int]$pause) {\n\
         \x20 $prefix = $culture.Substring(0, 3)\n\
         \x20 $voice = $voices | Where-Object { $_.Culture.Name.StartsWith($prefix) } | Select-Object -First 1\n\
         \x20 if ($voice) { $synth.SelectVoice($voice.Name); $found = 'available' } else { $found = 'missing' }\n\
         \x20 [Console]::Out.WriteLine(\"voice $culture $found\")\n\
         \x20 $synth.Speak($text)\n\
         \x20 Start-Sleep -Seconds $pause\n\
         }\n",
    );
    for line in SCRIPT {
        script.push_str(&format!(
            "Say '{}' '{}' {}\n",
            line.language.culture(),
            line.text,
            line.pause_after_seconds
        ));
    }
    script.push_str("$synth.Dispose()\n");
    script
}

/// `-EncodedCommand` takes the script as Base64 of UTF-16LE.
fn encoded_command(script: &str) -> String {
    use base64::Engine;
    let bytes: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
    base64::engine::general_purpose::STANDARD.encode(bytes)
}

/// The shell that speaks. PowerShell 7 at its fixed install path is preferred:
/// its System.Speech also lists the voices installed with Windows language
/// packs, where a German voice usually is. Windows PowerShell 5.1 lists only
/// the desktop voices and is the fallback.
fn speech_shell() -> PathBuf {
    std::env::var_os("ProgramFiles")
        .map(PathBuf::from)
        .map(|root| root.join("PowerShell").join("7").join("pwsh.exe"))
        .filter(|path| path.is_file())
        .unwrap_or_else(windows_powershell)
}

fn windows_powershell() -> PathBuf {
    std::env::var_os("SystemRoot")
        .map(PathBuf::from)
        .map(|root| {
            root.join("System32")
                .join("WindowsPowerShell")
                .join("v1.0")
                .join("powershell.exe")
        })
        .filter(|path| path.is_file())
        .unwrap_or_else(|| PathBuf::from("powershell.exe"))
}

async fn read_pipe(pipe: Option<impl tokio::io::AsyncRead + Unpin>) -> String {
    use tokio::io::AsyncReadExt;
    let mut text = String::new();
    if let Some(mut pipe) = pipe {
        let _ = pipe.read_to_string(&mut text).await;
    }
    text
}

/// Speaks one pass. Returns the voice lines the script printed.
async fn play_pass() -> Result<Vec<String>, String> {
    let mut child = tokio::process::Command::new(speech_shell())
        .args([
            "-NoLogo",
            "-NoProfile",
            "-NonInteractive",
            "-EncodedCommand",
            &encoded_command(&playback_script()),
        ])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("could not start PowerShell: {e}"))?;
    let stdout = child.stdout.take();
    let stderr = child.stderr.take();
    let waited = tokio::time::timeout(PASS_LIMIT, async {
        tokio::join!(read_pipe(stdout), read_pipe(stderr), child.wait())
    })
    .await;
    match waited {
        Err(_) => {
            // Only the child started here is stopped.
            let _ = child.kill().await;
            Err(format!(
                "one pass took longer than {} s",
                PASS_LIMIT.as_secs()
            ))
        }
        Ok((out, err, status)) => match status {
            Ok(status) if status.success() => Ok(out
                .lines()
                .filter(|line| line.starts_with("voice "))
                .map(str::to_owned)
                .collect()),
            Ok(status) => {
                let first = err
                    .lines()
                    .find(|line| !line.trim().is_empty())
                    .unwrap_or("");
                Err(format!(
                    "PowerShell exited with {status}: {}",
                    first.chars().take(200).collect::<String>()
                ))
            }
            Err(e) => Err(format!("PowerShell did not finish: {e}")),
        },
    }
}

/// Plays passes of the script until the recording has run for `seconds`.
/// Returns the number of passes and the voices used, or the playback error.
async fn play_until(started: Instant, seconds: u64) -> (u32, Vec<String>, Option<String>) {
    let deadline = started + Duration::from_secs(seconds);
    tokio::time::sleep(LEAD_IN).await;
    let mut passes = 0;
    let mut longest = Duration::ZERO;
    let mut voices = Vec::new();
    let failure = loop {
        let pass_started = Instant::now();
        match play_pass().await {
            Ok(lines) => {
                for line in lines {
                    let voice = line.trim_start_matches("voice ").to_owned();
                    if !voices.contains(&voice) {
                        voices.push(voice);
                    }
                }
            }
            Err(error) => break Some(error),
        }
        passes += 1;
        longest = longest.max(pass_started.elapsed());
        if Instant::now() + longest + TAIL > deadline {
            break None;
        }
    };
    let end = deadline.max(Instant::now() + TAIL);
    tokio::time::sleep_until(end.into()).await;
    (passes, voices, failure)
}

fn requested_seconds() -> Result<u64, String> {
    match std::env::var(SECONDS_ENV) {
        Err(_) => Ok(DEFAULT_SECONDS),
        Ok(text) => text
            .trim()
            .parse::<u64>()
            .ok()
            .filter(|seconds| (MIN_SECONDS..=MAX_SECONDS).contains(seconds))
            .ok_or_else(|| {
                format!("{SECONDS_ENV} must be a whole number from {MIN_SECONDS} to {MAX_SECONDS}")
            }),
    }
}

// ---- the tests ----------------------------------------------------------------

#[tokio::test(flavor = "multi_thread")]
#[ignore = "records from the default microphone and output and plays speech; run scripts/capture-smoke.ps1"]
async fn real_devices() {
    let model = std::env::var_os(MODEL_ENV)
        .map(PathBuf::from)
        .filter(|folder| folder.is_dir())
        .unwrap_or_else(|| {
            panic!("Set {MODEL_ENV} to a Parakeet model folder (for example one named parakeet-tdt-0.6b-v3-int8)")
        });
    let seconds = requested_seconds().unwrap_or_else(|error| panic!("{error}"));
    let _serial = super::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
    let _isolation = Isolation::take();
    // Kept after the run so the report and the audio can be inspected.
    let root = tempfile::Builder::new()
        .prefix("clawscribe-capture-smoke-")
        .tempdir()
        .expect("temporary folder")
        .keep();
    let smoke = Smoke::new(&root).await.unwrap_or_else(|e| panic!("{e}"));
    smoke
        .configure_real_start()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let model_name = smoke
        .install_model(&model)
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let mut run = Run::new("real devices", &smoke);
    run.requested_seconds = Some(seconds);
    run.microphone = super::default_input_device()
        .ok()
        .map(|device| super::device_log::label("microphone", &device.name));
    run.output = super::default_output_device()
        .ok()
        .map(|device| super::device_log::label("output", &device.name));
    run.speech_model = Some(model_name);

    let start_called = Instant::now();
    let started = tokio::time::timeout(
        START_LIMIT,
        start_selected_session(
            smoke.handle(),
            None,
            None,
            Some("Capture smoke".into()),
            SelectedStart {
                use_default_microphone: true,
                ..Default::default()
            },
        ),
    )
    .await;
    let failed_start = match started {
        Ok(Ok(_session)) => None,
        Ok(Err(error)) => Some(error),
        Err(_) => Some(format!("no answer within {} s", START_LIMIT.as_secs())),
    };
    let report = if let Some(error) = failed_start {
        run.warnings.push(format!("Start: {error}"));
        run.report(StopTiming::default(), BTreeMap::new())
    } else {
        let recording_started = Instant::now();
        run.start_ms = Some(ms(recording_started - start_called));
        let (passes, voices, failure) = play_until(recording_started, seconds).await;
        run.playback_passes = passes;
        run.voices = voices;
        run.measured.playback_failed = failure;
        run.stop_save_and_check().await
    };
    smoke.close().await;
    // The model links are not needed after the run.
    let _ = std::fs::remove_dir_all(root.join("app-data").join("models"));
    report.publish(&root);
    assert!(report.passed, "{}", report.failures.join("\n"));
}

/// The dry mode: the same Stop, checks and report over the synthetic audio
/// fixture, with no device, model or playback.
#[tokio::test(flavor = "multi_thread")]
async fn dry_run_without_devices() {
    const DRY_SECONDS: f64 = 2.0;
    const CHUNKS_PER_SECOND: f64 = 10.0;
    const CHUNK_SAMPLES: usize = 4_800; // 100 ms at 48 kHz
    let _serial = super::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
    let _isolation = Isolation::take();
    let root = tempfile::Builder::new()
        .prefix("clawscribe-capture-smoke-dry-")
        .tempdir()
        .unwrap();
    let smoke = Smoke::new(root.path()).await.unwrap();
    let (audio, recording_id, folder) =
        smoke_hooks::start_fixture(&smoke.handle(), smoke.recordings.clone()).unwrap();
    assert!(folder.starts_with(root.path()));
    // Fed by the clock, like a capture device: however slowly a busy machine
    // runs this loop, the audio supplied is as long as the time that passed,
    // so the length check measures the save and not the pacing. The saver
    // receives one mixed stream, as the pipeline sends it: two tones standing
    // in for microphone and system.
    let fed_from = Instant::now();
    let mut chunk: u32 = 0;
    loop {
        let elapsed = fed_from.elapsed().as_secs_f64();
        let due = (elapsed * CHUNKS_PER_SECOND) as u32;
        while chunk < due {
            let data = (0..CHUNK_SAMPLES)
                .map(|n| {
                    let t = (chunk as usize * CHUNK_SAMPLES + n) as f32 / 48_000.0;
                    let tone = |hz: f32| (2.0 * std::f32::consts::PI * hz * t).sin();
                    0.05 * (tone(220.0) + tone(330.0))
                })
                .collect();
            audio
                .send(AudioChunk {
                    data,
                    sample_rate: 48_000,
                    timestamp: f64::from(chunk) / CHUNKS_PER_SECOND,
                    chunk_id: u64::from(chunk),
                    device_type: RecordingDeviceType::Microphone,
                })
                .await
                .unwrap();
            chunk += 1;
        }
        if elapsed >= DRY_SECONDS {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    drop(audio);

    let report = Run::new("dry run, synthetic fixture without devices", &smoke)
        .stop_save_and_check()
        .await;
    report.publish(root.path());
    let json: serde_json::Value =
        serde_json::from_slice(&std::fs::read(root.path().join(REPORT_FILE)).unwrap()).unwrap();
    smoke.close().await;
    root.close()
        .expect("the dry run's temporary folder is removed");
    println!("The dry run's temporary folder was removed.");
    assert!(report.passed, "{}", report.failures.join("\n"));
    let measured = &report.measured;
    let (audio, recorded) = (
        measured.audio_file_seconds.unwrap(),
        measured.recorded_seconds.unwrap(),
    );
    assert!(
        (audio - recorded).abs() < 1.0,
        "{audio} s against {recorded} s"
    );
    assert!(measured.meeting_in_library);
    assert_eq!(measured.raw_capture_present, Some(false));
    assert_eq!(measured.audio_saved, Some(true));
    assert!(audio > 1.5);
    assert!(report.stop.stop_call_ms.is_some());
    assert!(report.stop.files_and_library_ms.is_some());
    assert!(measured.slot_free_after_stop);
    assert_eq!(measured.lost_audio_ms.unwrap_or_default(), 0);
    // No speech recognition in the fixture: every sentence is reported missing.
    assert_eq!(report.sentences.len(), SCRIPT.len());
    assert!(report.sentences.iter().all(|s| !s.found));
    assert_eq!(json["passed"], true);
    assert_eq!(json["meeting_in_library"], true);
    assert_eq!(measured.meeting_id.as_deref(), Some(recording_id.as_str()));
}

#[test]
fn german_spelling_case_and_punctuation_are_folded() {
    assert_eq!(
        fold("Die Prüfung der Größen für die Übergabe ist fertig."),
        "die pruefung der groessen fuer die uebergabe ist fertig"
    );
    assert_eq!(fold("  Genau!  "), "genau");
    let transcript = BTreeMap::from([
        (
            "Participants".to_string(),
            "Die Pruefung der Grössen für die Übergabe ist fertig. Passt, danke.".to_string(),
        ),
        ("You".to_string(), "genau".to_string()),
    ]);
    let results = match_sentences(&transcript);
    let by_text = |text: &str| results.iter().find(|r| r.expected == text).unwrap();
    let umlauts = by_text("Die Prüfung der Größen für die Übergabe ist fertig.");
    assert!(umlauts.found);
    assert_eq!(umlauts.sources, vec!["Participants".to_string()]);
    assert_eq!(by_text("Genau.").sources, vec!["You".to_string()]);
    assert!(by_text("Passt.").found);
    let missing = by_text("The release is planned for next Tuesday.");
    assert!(!missing.found);
    assert_eq!(missing.word_recall, 0.0);
    // A word inside another word does not count as the short reply.
    let only_inside = BTreeMap::from([("You".to_string(), "unpasstlich".to_string())]);
    assert!(!match_sentences(&only_inside)
        .iter()
        .any(|r| r.expected == "Passt." && r.found));
}

#[test]
fn the_thresholds_decide_the_hard_failures() {
    let good = Measured {
        started: true,
        stop_returned: true,
        recorded_seconds: Some(60.0),
        audio_file: true,
        audio_file_seconds: Some(59.1),
        audio_pending_at_stop: true,
        background_save_finished: true,
        audio_saved: Some(true),
        raw_capture_present: Some(false),
        meeting_in_library: true,
        lost_audio_ms: Some(LOST_AUDIO_FAIL_MS - 1),
        ..Default::default()
    };
    assert!(evaluate(&good).is_empty(), "{:?}", evaluate(&good));
    let failing = |change: fn(&mut Measured)| {
        let mut measured = good.clone();
        change(&mut measured);
        evaluate(&measured)
    };
    assert_eq!(failing(|m| m.started = false).len(), 1);
    assert!(failing(|m| m.stop_returned = false)[0].contains("Stop did not return"));
    assert!(failing(|m| m.audio_file = false)[0].contains("No audio file"));
    assert!(failing(|m| m.audio_file_seconds = Some(58.9))[0].contains("shorter"));
    assert!(failing(|m| m.raw_capture_present = Some(true))[0].contains("raw capture"));
    assert!(failing(|m| m.meeting_in_library = false)[0].contains("missing from"));
    assert!(failing(|m| m.lost_audio_ms = Some(LOST_AUDIO_FAIL_MS))[0].contains("lost"));
    assert!(failing(|m| m.background_save_finished = false)[0].contains("background"));
    assert!(failing(|m| m.playback_failed = Some("no voice".into()))[0].contains("playback"));
    // A failed save keeps the raw capture on purpose: that is not a failure.
    assert!(failing(|m| {
        m.audio_saved = Some(false);
        m.raw_capture_present = Some(true);
    })
    .is_empty());
}

#[test]
fn the_playback_command_is_built_only_from_the_script_constants() {
    for line in SCRIPT {
        // A quote would end the PowerShell string literal.
        assert!(!line.text.contains('\''), "{}", line.text);
    }
    let script = playback_script();
    for line in SCRIPT {
        assert!(script.contains(&format!(
            "Say '{}' '{}' {}",
            line.language.culture(),
            line.text,
            line.pause_after_seconds
        )));
    }
    use base64::Engine;
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(encoded_command(&script))
        .unwrap();
    let units: Vec<u16> = bytes
        .chunks_exact(2)
        .map(|pair| u16::from_le_bytes([pair[0], pair[1]]))
        .collect();
    assert_eq!(String::from_utf16(&units).unwrap(), script);
    // About a minute of pauses and speech per pass, with short replies and umlauts.
    let pauses: u32 = SCRIPT.iter().map(|line| line.pause_after_seconds).sum();
    assert!((25..=50).contains(&pauses));
    assert!(SCRIPT.iter().any(|line| line.text == "Genau."));
    assert!(SCRIPT.iter().any(|line| line.text == "Passt."));
    assert!(SCRIPT
        .iter()
        .any(|line| line.text.contains(['ä', 'ö', 'ü', 'ß'])));
}
