use super::{
    audio_evidence, folder_key, is_recording_marker, meeting_files, pending_audio_ids,
    recovered_provenance, registered_map, registered_rows, repair_saved_recording,
    verify_pending_audio_inputs, RecoveryCacheEntry, REGISTERED_BUDGET,
};
use crate::audio::{
    incremental_saver::{
        recover_interrupted_audio, release_registered_capture, AudioRecoveryStatus,
    },
    outcome::RecordingOutcome,
    recording_commands, recording_mode, recording_preferences,
};
use crate::database::repositories::transcript::TranscriptsRepository;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use std::path::{Path, PathBuf};
use tauri::{AppHandle, Runtime};

// Keep discard and recovery from mutating the same originals concurrently.
pub(super) static MUTATION: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

const NO_CONTENT: &str = "No audio could be recovered yet. Keep the recording folder and retry recovery; a transcript is not required.";
const AUDIO_REQUIRED: &str = "No audio could be recovered yet. Reconnect the recordings folder if needed, then retry. Your draft and original files were kept.";
const NO_TRANSCRIPT_TO_SAVE: &str =
    "There is no transcript to save. Keep the recording folder and retry audio recovery.";
const AUDIO_KEPT_FOR_RETRY: &str =
    "The audio was not rebuilt. The original recording files were kept for a later retry.";
const AUDIO_NOT_FOUND: &str = "No recorded audio was found in the recording folder.";
/// The encoder-free WAV fallback has a 32-bit length: float mono samples.
const WAV_FALLBACK_LIMIT_BYTES: u64 = u32::MAX as u64 - 36;

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct CachedTranscript {
    id: String,
    #[serde(default)]
    started_at: i64,
    #[serde(default)]
    last_updated: i64,
    #[serde(default)]
    had_audio: bool,
    #[serde(default)]
    use_disk_after_copy: bool,
    transcripts: Vec<Value>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct RecoveredMeeting {
    meeting_id: String,
    transcript_count: usize,
    audio_recovery_status: AudioRecoveryStatus,
    /// The meeting was saved without audio although audio was recorded
    /// (rebuilding failed, was skipped on request, or the audio is missing).
    saved_without_audio: bool,
    /// The capture files are still in the recording folder, untouched; the
    /// interrupted-recordings scan offers the audio repair again later.
    audio_kept_for_retry: bool,
}

/// Open one recovery operation. The task retains ownership through the
/// database commit and conditional cleanup if its webview goes away.
///
/// `transcript_only` saves the transcript without rebuilding the audio, for
/// when rebuilding failed: the capture files stay untouched in the folder.
#[tauri::command]
pub(crate) async fn recover_interrupted_recording<R: Runtime>(
    app: AppHandle<R>,
    state: tauri::State<'_, crate::state::AppState>,
    folder: Option<String>,
    meeting_title: String,
    cached: Option<CachedTranscript>,
    transcript_only: Option<bool>,
) -> Result<RecoveredMeeting, String> {
    let transcript_only = transcript_only == Some(true);
    let pool = state.db_manager.pool().clone();
    tauri::async_runtime::spawn(async move {
        let _install = crate::updates::admit_work()?;
        let _recovery = MUTATION.lock().await;
        let Some(folder) = folder else {
            return recover_detached(&pool, &meeting_title, cached.ok_or(NO_CONTENT)?).await;
        };
        let roots = recording_preferences::recording_roots(&app).await;
        let rows = registered_rows(&pool).await?;
        let pending = pending_audio_ids(&pool).await?;
        let active_folder = recording_commands::active_recording_folder();
        let source = folder.clone();
        let (folder, marker, existing) = tokio::task::spawn_blocking(move || {
            let authorised =
                meeting_files::authorize_new_meeting_folder(&source, &roots).or_else(|_| {
                    meeting_files::resolve_recording_folder(Path::new(&source), &roots).map(
                        |path| {
                            meeting_files::plain_path(&path)
                                .to_string_lossy()
                                .into_owned()
                        },
                    )
                })?;
            let path = Path::new(&authorised);
            if active_folder.protects(path) {
                return Err("A recording is running. Try again when it has stopped.".into());
            }
            if crate::audio::background_save::protects(path) {
                return Err(crate::audio::background_save::STILL_SAVING.into());
            }
            let registered = registered_map(rows.clone(), &roots, REGISTERED_BUDGET);
            let marker = meeting_files::read_marker(path);
            let key = folder_key(path);
            let owner = registered.get(&key).or_else(|| {
                rows.iter()
                    .find(|(_, path)| folder_key(Path::new(path)) == key)
                    .map(|(id, _)| id)
            });
            let pending_repair = marker
                .as_ref()
                .filter(|marker| is_recording_marker(marker))
                .and_then(meeting_files::recording_id)
                .is_some_and(|id| pending.contains(id));
            Ok::<_, String>((authorised, marker, owner.is_some() || pending_repair))
        })
        .await
        .map_err(|_| "Could not verify the recording folder")??;

        if let (Some(cache), Some(marker)) = (&cached, &marker) {
            let entry = RecoveryCacheEntry {
                id: cache.id.clone(),
                folder: None,
                started_at: cache.started_at,
                last_updated: cache.last_updated,
            };
            if !entry.matches_marker(marker) {
                return Err(
                    "The recording folder changed. Check for interrupted recordings again.".into(),
                );
            }
        }
        if existing {
            let repaired = repair_saved_recording(&app, &pool, folder).await?;
            if repaired.wake_summary {
                recording_commands::wake_saved_recording_summary(&app, repaired.meeting_id.clone());
            }
            return Ok(RecoveredMeeting {
                meeting_id: repaired.meeting_id,
                transcript_count: 0,
                audio_recovery_status: AudioRecoveryStatus {
                    status: repaired.audio_status,
                    audio_file_path: repaired.audio_path,
                    ..audio_status("none", "")
                },
                saved_without_audio: false,
                audio_kept_for_retry: false,
            });
        }
        let marker = marker
            .filter(|marker| {
                !meeting_files::has_invalid_marker_id(marker) && is_recording_marker(marker)
            })
            .ok_or("The recording folder is no longer available.")?;
        let (recovered, transcribes) = recover_new(
            &pool,
            folder,
            marker,
            meeting_title,
            cached,
            transcript_only,
        )
        .await?;
        if transcribes {
            recording_commands::wake_saved_recording_summary(&app, recovered.meeting_id.clone());
        }
        Ok(recovered)
    })
    .await
    .map_err(|_| {
        "Recording recovery could not finish. Keep the original files and retry.".to_owned()
    })?
}

// Older browser entries need a durable identity of their own when they cannot
// attach their original folder. Include the start time for reused legacy IDs.
pub(super) fn detached_meeting_id(id: &str, started_at: i64) -> String {
    let hash = Sha256::new()
        .chain_update(b"ClawScribe detached transcript recovery")
        .chain_update(started_at.to_be_bytes())
        .chain_update(id.as_bytes())
        .finalize();
    let mut bytes = [0; 16];
    bytes.copy_from_slice(&hash[..16]);
    format!(
        "meeting-{}",
        uuid::Builder::from_custom_bytes(bytes).into_uuid()
    )
}

async fn recover_detached(
    pool: &SqlitePool,
    title: &str,
    cached: CachedTranscript,
) -> Result<RecoveredMeeting, String> {
    let (_, active_id) = recording_commands::active_recording_recovery();
    if active_id.as_deref() == Some(cached.id.as_str()) {
        return Err("A recording is running. Try again when it has stopped.".into());
    }
    let superseded: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM meetings WHERE id = ?
         UNION ALL SELECT 1 FROM recording_library_deletions WHERE meeting_id = ?)",
    )
    .bind(&cached.id)
    .bind(&cached.id)
    .fetch_one(pool)
    .await
    .map_err(|_| "Could not check the library")?;
    if superseded {
        return Err(
            "This recording was already saved or deleted. Check for interrupted recordings again."
                .into(),
        );
    }
    let transcripts = crate::api::parse_recording_transcripts(cached.transcripts)?;
    let audio = audio_status("none", "No folder path available");
    let outcome = recovery_outcome(&audio, transcripts.len(), false, false)?;
    let meeting_id = TranscriptsRepository::save_detached_recovery(
        pool,
        detached_meeting_id(&cached.id, cached.started_at),
        title,
        &transcripts,
        &outcome,
    )
    .await
    .map_err(|_| "Could not save the recovered transcript")?;
    Ok(RecoveredMeeting {
        meeting_id,
        transcript_count: transcripts.len(),
        audio_recovery_status: audio,
        saved_without_audio: false,
        audio_kept_for_retry: false,
    })
}

const TRANSCRIPT_CONFLICT: &str = "RECOVERY_TRANSCRIPT_CONFLICT";

// IDs and display clocks differ between stores. Match an ordered subsequence,
// consuming each occurrence once, and respect any shared timeline anchors.
fn contains_rows(long: &[Value], short: &[Value]) -> bool {
    let mut rows = long.iter();
    short.iter().all(|expected| {
        rows.any(|row| {
            row["text"] == expected["text"]
                && ["sequence_id", "audio_start_time", "audio_end_time"]
                    .iter()
                    .all(|&key| match (row[key].as_f64(), expected[key].as_f64()) {
                        (Some(a), Some(b)) => (a - b).abs() < 0.000001,
                        _ => true,
                    })
                && match (row["speaker"].as_str(), expected["speaker"].as_str()) {
                    (Some(a), Some(b)) => a == b,
                    _ => true,
                }
        })
    })
}

fn recovery_segments(
    folder: &Path,
    cached: Option<CachedTranscript>,
) -> Result<(Vec<crate::api::TranscriptSegment>, bool), String> {
    // The scan budget is for browsing many folders. Allow a larger, still
    // bounded read for one chosen recording. Never treat rejection as absence.
    let path = folder.join("transcripts.json");
    let mut disk = match std::fs::symlink_metadata(&path) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Vec::new(),
        _ => super::read_json(&path, 4 * super::MAX_SNAPSHOT_BYTES)
            .and_then(|mut s| s.get_mut("segments")?.as_array_mut().map(std::mem::take))
            .ok_or("RECOVERY_TRANSCRIPT_UNREADABLE")?,
    };
    let nonblank = |row: &Value| {
        row["text"]
            .as_str()
            .is_some_and(|text| !text.trim().is_empty())
    };
    let mut incomplete = disk.iter().any(|row| !row["text"].is_string());
    disk.retain(nonblank);
    for row in &mut disk {
        row["timestamp"] = Value::String(row["display_time"].as_str().unwrap_or_default().into());
    }
    let mut cache = cached.unwrap_or_default();
    cache.transcripts.retain(nonblank);
    let disk_covers = contains_rows(&disk, &cache.transcripts);
    let cache_covers = contains_rows(&cache.transcripts, &disk);
    if !disk_covers && !cache_covers && !cache.use_disk_after_copy {
        return Err(TRANSCRIPT_CONFLICT.into());
    }
    // Retain readable text even when a segment's id or optional timing is
    // malformed. Prefer an intact cache if it covers every such row.
    let segments = disk
        .into_iter()
        .enumerate()
        .map(|(index, row)| {
            crate::api::TranscriptSegment::deserialize(&row).unwrap_or_else(|_| {
                incomplete = true;
                crate::api::TranscriptSegment {
                    id: format!("recovered-{index}"),
                    text: row["text"].as_str().unwrap().into(),
                    timestamp: row["timestamp"].as_str().unwrap().into(),
                    speaker: row["speaker"].as_str().map(str::to_owned),
                    audio_start_time: None,
                    audio_end_time: None,
                    duration: None,
                    word_timestamps: None,
                }
            })
        })
        .collect();
    if cache_covers && (!disk_covers || incomplete) {
        match crate::api::parse_recording_transcripts(cache.transcripts) {
            Ok(rows) => return Ok((rows, incomplete)),
            Err(error) if !disk_covers => return Err(error),
            Err(_) => (),
        }
    }
    Ok((segments, incomplete))
}

async fn recover_new(
    pool: &SqlitePool,
    folder: String,
    marker: Value,
    title: String,
    cached: Option<CachedTranscript>,
    transcript_only: bool,
) -> Result<(RecoveredMeeting, bool), String> {
    let recording_id = meeting_files::recording_id(&marker)
        .or_else(|| meeting_files::stamped_meeting_id(&marker))
        .map(str::to_owned);
    if let Some(id) = recording_id.as_deref() {
        let unavailable: bool = sqlx::query_scalar(
            "SELECT EXISTS(SELECT 1 FROM meetings WHERE id = ?
             UNION ALL SELECT 1 FROM recording_library_deletions WHERE meeting_id = ?)",
        )
        .bind(id)
        .bind(id)
        .fetch_one(pool)
        .await
        .map_err(|_| "Could not check the library")?;
        if unavailable {
            return Err("This recording belongs to another library entry or was deleted.".into());
        }
    }
    let live = recording_mode::marker_transcribes(&marker);
    let handoff_complete = marker.get("status").and_then(Value::as_str) == Some("completed")
        && meeting_files::recording_id(&marker).is_some();
    let from_cache = cached.is_some();
    let had_audio = cached.as_ref().is_some_and(|cache| cache.had_audio);
    let folder_path = PathBuf::from(&folder);
    let inspect = folder_path.clone();
    let (transcripts, transcript_count, disk_audio, audio_inputs_safe, mut outcome) =
        tokio::task::spawn_blocking(move || {
            let audio_inputs_safe = verify_pending_audio_inputs(&inspect).is_ok();
            let (segments, fallback) = recovery_segments(&inspect, cached)?;
            let count = segments.len();
            let (final_audio, (spool_chunks, spool_bytes), (checkpoints, checkpoint_bytes)) =
                audio_evidence(&inspect);
            let disk_audio = DiskAudio {
                any: final_audio || spool_chunks > 0 || checkpoints > 0,
                capture: spool_chunks > 0 || checkpoints > 0,
                capture_bytes: spool_bytes.saturating_add(checkpoint_bytes),
            };
            let mut outcome = match RecordingOutcome::read(&inspect) {
                Ok(saved) => saved.unwrap_or_default(),
                Err(_) => RecordingOutcome {
                    recording_files_incomplete: true,
                    ..Default::default()
                },
            };
            outcome.transcription_incomplete |= fallback;
            Ok::<_, String>((segments, count, disk_audio, audio_inputs_safe, outcome))
        })
        .await
        .map_err(|_| "Could not read the interrupted recording")??;
    let disk_has_audio = disk_audio.any;

    let audio = if transcript_only {
        if transcript_count == 0 {
            return Err(NO_TRANSCRIPT_TO_SAVE.into());
        }
        // Not rebuilt again: it just failed, and it can take minutes. The
        // capture files are left as they are.
        match (disk_has_audio, had_audio) {
            (true, _) => audio_status("failed", AUDIO_KEPT_FOR_RETRY),
            (false, true) => audio_status("failed", AUDIO_NOT_FOUND),
            (false, false) => audio_status("none", "No audio on disk"),
        }
    } else if !audio_inputs_safe {
        audio_status(
            "failed",
            "Could not verify the audio files. Keep the recording folder and retry.",
        )
    } else if from_cache || disk_has_audio {
        recover_interrupted_audio(folder.clone())
            .await
            .unwrap_or_else(|error| audio_status("failed", &error))
    } else {
        audio_status("none", "No audio on disk")
    };
    let needs_audio =
        from_cache && !transcript_only && (had_audio || disk_has_audio || audio.status == "failed");
    let recovered_outcome = match recovery_outcome(
        &audio,
        transcript_count,
        needs_audio,
        !from_cache && handoff_complete,
    ) {
        Ok(outcome) => outcome,
        Err(error) if error == AUDIO_REQUIRED => {
            let message = if audio.status == "failed" {
                let free = crate::audio::disk_space::free_space_bounded(Path::new(&folder)).await;
                let cause = audio_failure_cause(disk_audio.capture_bytes, free, &audio.message);
                audio_required_message(&cause, transcript_count > 0)
            } else {
                error
            };
            // Targeted recovery can read a larger snapshot than the initial scan.
            return Err(if transcript_count > 0 {
                format!("RECOVERY_TRANSCRIPT_AVAILABLE:{message}")
            } else {
                message
            });
        }
        Err(error) => return Err(error),
    };
    let saved_without_audio = !has_recovered_audio(&audio) && (had_audio || disk_has_audio);
    let audio_kept_for_retry = saved_without_audio && disk_audio.capture;
    outcome.audio_save_failed |= recovered_outcome.audio_save_failed;
    outcome.transcription_incomplete |= recovered_outcome.transcription_incomplete;
    outcome.capture_incomplete |= recovered_outcome.capture_incomplete;
    let provenance =
        tokio::task::spawn_blocking(move || recovered_provenance(&folder_path, &marker, None))
            .await
            .map_err(|_| "Could not read recovered recording details")?;

    let calendar_edits = crate::library::recording_calendar::EDIT.lock().await;
    let meeting_id = match recording_id {
        Some(id) => {
            TranscriptsRepository::save_recording_handoff(
                pool,
                &id,
                &title,
                &transcripts,
                folder.clone(),
                &outcome,
                provenance,
            )
            .await
        }
        None => {
            TranscriptsRepository::save_recording(
                pool,
                &title,
                &transcripts,
                Some(folder.clone()),
                Some(&outcome),
                None,
                provenance,
            )
            .await
        }
    }
    .map_err(|_| "Could not save the recovered recording. The original files were kept.")?;
    drop(calendar_edits);
    finish_committed_recovery(pool, &folder, &meeting_id, &audio).await;
    Ok((
        RecoveredMeeting {
            meeting_id,
            transcript_count,
            audio_recovery_status: audio,
            saved_without_audio,
            audio_kept_for_retry,
        },
        live,
    ))
}

/// What is on disk of a recording's audio.
struct DiskAudio {
    /// Capture files or a final audio file.
    any: bool,
    /// Capture files (spool chunks or legacy checkpoints).
    capture: bool,
    capture_bytes: u64,
}

fn gigabytes(bytes: u64) -> String {
    format!("{:.1} GB", bytes as f64 / 1_000_000_000.0)
}

/// The likely cause of a failed audio rebuild, in a sentence for the screen.
/// `capture_bytes` is the size of the capture files, which is also about the
/// size of the encoder-free WAV fallback. Observations only: the encoder's own
/// error is not available here.
fn audio_failure_cause(capture_bytes: u64, free: Option<u64>, fallback: &str) -> String {
    if capture_bytes > WAV_FALLBACK_LIMIT_BYTES {
        return "The audio could not be rebuilt: the compact format could not be written, and this recording is longer than the backup format can hold (about 6 hours).".into();
    }
    if let Some(free) = free.filter(|free| *free < capture_bytes) {
        return format!(
            "The audio could not be rebuilt and free disk space is low: rebuilding may need up to {}, and {} is free.",
            gigabytes(capture_bytes),
            gigabytes(free)
        );
    }
    let fallback = fallback.trim();
    if fallback.is_empty() {
        "No audio could be recovered yet.".into()
    } else {
        fallback.to_string()
    }
}

fn audio_required_message(cause: &str, has_transcript: bool) -> String {
    if has_transcript {
        format!("{cause} Your draft and original files were kept. Retry, or save the transcript without audio.")
    } else {
        format!("{cause} Your draft and original files were kept. Retry when the problem is fixed.")
    }
}

async fn finish_committed_recovery(
    pool: &SqlitePool,
    folder: &str,
    meeting_id: &str,
    audio: &AudioRecoveryStatus,
) {
    let owns_folder: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM active_meetings WHERE id = ? AND folder_path = ?)",
    )
    .bind(meeting_id)
    .bind(folder)
    .fetch_one(pool)
    .await
    .unwrap_or(false);
    if !owns_folder {
        return;
    }
    let path = PathBuf::from(folder);
    let id = meeting_id.to_owned();
    if !matches!(
        tokio::task::spawn_blocking(move || meeting_files::stamp_meeting_id(&path, &id)).await,
        Ok(Ok(()))
    ) {
        log::warn!("Could not stamp the recovered meeting folder");
        return;
    }
    if has_recovered_audio(audio) {
        if release_registered_capture(pool, folder).await.is_err() {
            log::warn!("Could not release recovered capture files");
        }
        if audio.status == "success" {
            super::remove_legacy_checkpoints(folder, audio.audio_file_path.as_deref()).await;
        }
    }
}

fn has_recovered_audio(audio: &AudioRecoveryStatus) -> bool {
    audio.audio_file_path.is_some() && matches!(audio.status.as_str(), "success" | "partial")
}

fn recovery_outcome(
    audio: &AudioRecoveryStatus,
    transcript_count: usize,
    needs_audio: bool,
    handoff_complete: bool,
) -> Result<RecordingOutcome, String> {
    if !has_recovered_audio(audio) {
        if needs_audio {
            return Err(AUDIO_REQUIRED.into());
        }
        if transcript_count == 0 {
            return Err(NO_CONTENT.into());
        }
    }
    Ok(RecordingOutcome {
        audio_save_failed: audio.status == "failed",
        transcription_incomplete: transcript_count > 0 && !handoff_complete,
        capture_incomplete: audio.status == "partial",
        ..Default::default()
    })
}

fn audio_status(status: &str, message: &str) -> AudioRecoveryStatus {
    AudioRecoveryStatus {
        status: status.into(),
        chunk_count: 0,
        estimated_duration_seconds: 0.0,
        audio_file_path: None,
        message: message.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::audio::incremental_saver::recover_audio_in_folder;
    use crate::audio::inference;
    use crate::audio::recording_state::{AudioChunk, DeviceType};
    use serde_json::json;
    use tauri::Manager;

    #[test]
    fn outcome_preserves_audio_only_partial_and_complete_handoff_cases() {
        for status in ["success", "partial"] {
            let audio = AudioRecoveryStatus {
                audio_file_path: Some("synthetic-audio.wav".into()),
                ..audio_status(status, "")
            };
            let audio_only = recovery_outcome(&audio, 0, true, false).unwrap();
            assert_eq!(audio_only.capture_incomplete, status == "partial");
            assert!(!audio_only.transcription_incomplete);
            assert!(!audio_only.audio_save_failed);
            assert!(
                recovery_outcome(&audio, 1, true, false)
                    .unwrap()
                    .transcription_incomplete
            );
            assert!(
                !recovery_outcome(&audio, 1, true, true)
                    .unwrap()
                    .transcription_incomplete
            );
        }
        for status in ["none", "failed"] {
            let missing = audio_status(status, "");
            assert_eq!(
                recovery_outcome(&missing, 0, false, false).unwrap_err(),
                NO_CONTENT
            );
            assert_eq!(
                recovery_outcome(&missing, 1, true, false).unwrap_err(),
                AUDIO_REQUIRED
            );
            let transcript_only = recovery_outcome(&missing, 1, false, false).unwrap();
            assert_eq!(transcript_only.audio_save_failed, status == "failed");
            assert!(transcript_only.transcription_incomplete);
        }
    }

    async fn pool() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        pool
    }

    fn cache(started_at: i64) -> CachedTranscript {
        CachedTranscript {
            id: "legacy-cache".into(),
            started_at,
            last_updated: started_at + 1_000,
            had_audio: false,
            use_disk_after_copy: false,
            transcripts: vec![
                json!({"id":"synthetic-row", "text":"Synthetic words", "timestamp":"00:00"}),
            ],
        }
    }

    async fn test_app(root: &Path) -> tauri::App<tauri::test::MockRuntime> {
        let db_manager = crate::database::manager::DatabaseManager::new_isolated(
            root.join("library.sqlite").to_str().unwrap(),
            root.join("absent.sqlite").to_str().unwrap(),
        )
        .await
        .unwrap();
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().identifier =
            format!("net.example.clawscribe.test.{}", uuid::Uuid::new_v4());
        tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::default().build())
            .manage(crate::state::AppState { db_manager })
            .build(context)
            .unwrap()
    }

    fn draft_folder(root: &Path, mode: &str) -> (String, PathBuf) {
        let id = format!("meeting-{}", uuid::Uuid::new_v4());
        let folder = root.join(&id);
        std::fs::create_dir(&folder).unwrap();
        meeting_files::register_core_folder(&folder);
        let marker = json!({
            "recording_id": id, "source": "recording", "status": "completed",
            "created_at": "2026-01-01T12:00:00Z", "recording_mode": mode,
            "version": "1.0", "transcript_file": "transcripts.json",
        });
        std::fs::write(folder.join("metadata.json"), marker.to_string()).unwrap();
        std::fs::write(
            folder.join("transcripts.json"),
            json!({"segments": [{"id": "native-row", "text": "Synthetic words", "display_time": "00:01"}]}).to_string(),
        ).unwrap();
        (id, folder)
    }

    async fn recording_fixture(root: &Path, mode: &str, partial: bool) -> (String, PathBuf) {
        let (id, folder) = draft_folder(root, mode);
        let (sender, _, _) =
            crate::audio::transcription::queue::recording_audio_queue(&folder).unwrap();
        for index in 0..3 {
            sender
                .send(AudioChunk {
                    data: vec![0.05; 4800],
                    sample_rate: 48000,
                    timestamp: index as f64 / 10.0,
                    chunk_id: index,
                    device_type: DeviceType::System,
                })
                .await
                .unwrap();
        }
        drop(sender);
        if partial {
            std::fs::write(
                folder.join(".audio-spool/00000000000000000001.chunk"),
                b"torn capture",
            )
            .unwrap();
        }
        let checkpoints = folder.join(".checkpoints");
        std::fs::create_dir(&checkpoints).unwrap();
        crate::audio::encode::encode_single_audio(
            bytemuck::cast_slice(&vec![0.05f32; 4800]),
            48000,
            1,
            &checkpoints.join("audio_chunk_0.mp4"),
        )
        .unwrap();
        (id, folder)
    }

    async fn run_recovery(
        app: &tauri::App<tauri::test::MockRuntime>,
        folder: &Path,
        cached: Option<CachedTranscript>,
    ) -> Result<RecoveredMeeting, String> {
        run_recovery_with(app, folder, cached, None).await
    }

    async fn run_recovery_with(
        app: &tauri::App<tauri::test::MockRuntime>,
        folder: &Path,
        cached: Option<CachedTranscript>,
        transcript_only: Option<bool>,
    ) -> Result<RecoveredMeeting, String> {
        recover_interrupted_recording(
            app.handle().clone(),
            app.state(),
            Some(folder.to_string_lossy().into_owned()),
            "Recovered".into(),
            cached,
            transcript_only,
        )
        .await
    }

    #[test]
    fn the_failure_cause_names_low_disk_space_and_the_backup_format_limit() {
        let fallback = "Audio recovery could not finish.";
        let low = audio_failure_cause(3_000_000_000, Some(1_000_000_000), fallback);
        assert!(low.contains("free disk space is low"), "{low}");
        assert!(low.contains("3.0 GB") && low.contains("1.0 GB"), "{low}");
        let long = audio_failure_cause(WAV_FALLBACK_LIMIT_BYTES + 1, Some(u64::MAX), fallback);
        assert!(long.contains("about 6 hours"), "{long}");
        assert_eq!(
            audio_failure_cause(1_000, Some(1_000_000), fallback),
            fallback
        );
        assert_eq!(audio_failure_cause(1_000, None, fallback), fallback);
        assert_eq!(
            audio_failure_cause(1_000, None, " "),
            "No audio could be recovered yet."
        );
        assert!(
            audio_required_message("Cause.", true).ends_with("save the transcript without audio.")
        );
        assert!(!audio_required_message("Cause.", false).contains("without audio"));
    }

    #[tokio::test]
    async fn a_failed_audio_rebuild_allows_a_transcript_only_save_and_keeps_the_capture() {
        let _serial = inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let root = tempfile::tempdir().unwrap();
        let app = test_app(root.path()).await;
        let pool = app
            .state::<crate::state::AppState>()
            .db_manager
            .pool()
            .clone();
        let (id, folder) = draft_folder(root.path(), "live");
        // Capture that cannot be turned into audio: the rebuild fails.
        let spool = folder.join(".audio-spool");
        std::fs::create_dir(&spool).unwrap();
        let chunk = spool.join("00000000000000000000.chunk");
        std::fs::write(&chunk, b"torn capture").unwrap();
        // The scan and browser both see zero rows, but targeted recovery has text.
        let path = folder.join("transcripts.json");
        let mut snapshot = std::fs::read(&path).unwrap();
        snapshot.resize(super::super::MAX_SNAPSHOT_BYTES as usize + 1, b' ');
        std::fs::write(path, snapshot).unwrap();
        assert_eq!(super::super::snapshot_summary(&folder).0, 0);
        let draft = || CachedTranscript {
            id: id.clone(),
            had_audio: true,
            ..Default::default()
        };

        let error = run_recovery(&app, &folder, Some(draft()))
            .await
            .err()
            .unwrap();
        assert!(
            error.starts_with("RECOVERY_TRANSCRIPT_AVAILABLE:")
                && error.ends_with("save the transcript without audio."),
            "{error}"
        );
        assert!(!error.contains("Reconnect"), "{error}");
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meetings")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
        assert_eq!(std::fs::read(&chunk).unwrap(), b"torn capture");

        let saved = run_recovery_with(&app, &folder, Some(draft()), Some(true))
            .await
            .unwrap();
        assert_eq!(saved.meeting_id, id);
        assert_eq!(saved.transcript_count, 1);
        assert!(saved.saved_without_audio);
        assert!(saved.audio_kept_for_retry);
        assert_eq!(saved.audio_recovery_status.status, "failed");
        assert_eq!(saved.audio_recovery_status.message, AUDIO_KEPT_FOR_RETRY);
        assert!(saved.audio_recovery_status.audio_file_path.is_none());
        let audio_save_failed: bool = sqlx::query_scalar(
            "SELECT audio_save_failed FROM recording_outcomes WHERE meeting_id = ?",
        )
        .bind(&id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(audio_save_failed);
        // The capture is untouched and no audio file was made.
        assert_eq!(std::fs::read(&chunk).unwrap(), b"torn capture");
        assert!(!folder.join("audio-recovered.mp4").exists());
        assert!(!folder.join("audio-recovered.wav").exists());
        // The saved meeting is offered again for the audio repair.
        let registered = [(folder_key(&folder), id.clone())].into_iter().collect();
        let scan = super::super::scan(&super::super::ScanInput {
            roots: &[root.path().to_path_buf()],
            kept: &[],
            registered: &registered,
            registered_ids: &[id.clone()].into_iter().collect(),
            deleted: &Default::default(),
            active: super::super::ActiveFolder::None,
            limits: Default::default(),
        });
        assert_eq!(scan.recordings.len(), 1);
        assert_eq!(scan.recordings[0].reasons, vec!["unfinished_audio"]);
        assert_eq!(
            scan.recordings[0].registered_meeting_id.as_deref(),
            Some(id.as_str())
        );
    }

    #[test]
    fn recovery_keeps_the_ordered_superset_or_requires_a_copy() {
        let root = tempfile::tempdir().unwrap();
        let (_, folder) = draft_folder(root.path(), "live");
        let mut browser = cache(1);
        browser.transcripts.clear();
        assert_eq!(
            recovery_segments(&folder, Some(browser)).unwrap().0.len(),
            1
        );
        let mut longer = cache(1);
        longer
            .transcripts
            .push(json!({"id":"late", "text":"Later", "timestamp":"00:03"}));
        assert_eq!(recovery_segments(&folder, Some(longer)).unwrap().0.len(), 2);
        std::fs::write(
            folder.join("transcripts.json"),
            json!({"segments":[
                {"id":"a","text":"Synthetic words","sequence_id":2}, {"id":"b","text":"Later"}
            ]})
            .to_string(),
        )
        .unwrap();
        assert_eq!(
            recovery_segments(&folder, Some(cache(1))).unwrap().0[1].text,
            "Later"
        );
        let mut conflict = cache(1);
        conflict.transcripts[0]["sequence_id"] = json!(1);
        assert_eq!(
            recovery_segments(&folder, Some(conflict)).err().unwrap(),
            TRANSCRIPT_CONFLICT
        );
        let mut copied = cache(1);
        copied.transcripts[0]["text"] = json!("Different");
        copied.use_disk_after_copy = true;
        assert_eq!(
            recovery_segments(&folder, Some(copied)).unwrap().0[0].text,
            "Synthetic words"
        );
    }

    #[test]
    fn damaged_snapshot_keeps_readable_words_and_does_not_hide_the_draft() {
        let root = tempfile::tempdir().unwrap();
        let path = root.path().join("transcripts.json");
        let read = || recovery_segments(root.path(), Some(cache(1)));
        std::fs::write(&path, r#"{"segments":[{"text":"Synthetic words"}]}"#).unwrap();
        let (rows, incomplete) = read().unwrap();
        assert!(incomplete);
        assert_eq!(rows[0].id, "synthetic-row");
        std::fs::write(
            &path,
            r#"{"segments":[{"text":"Synthetic words"},{"text":"Later"}]}"#,
        )
        .unwrap();
        let (rows, incomplete) = read().unwrap();
        assert!(incomplete);
        assert_eq!(rows[1].text, "Later");
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(read().err().unwrap(), "RECOVERY_TRANSCRIPT_UNREADABLE");
    }

    #[tokio::test]
    async fn a_transcript_only_save_needs_a_transcript() {
        let _serial = inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let root = tempfile::tempdir().unwrap();
        let app = test_app(root.path()).await;
        let (id, folder) = draft_folder(root.path(), "live");
        std::fs::remove_file(folder.join("transcripts.json")).unwrap();
        let draft = CachedTranscript {
            id,
            had_audio: true,
            transcripts: Vec::new(),
            ..cache(1)
        };
        let error = run_recovery_with(&app, &folder, Some(draft), Some(true))
            .await
            .err()
            .unwrap();
        assert_eq!(error, NO_TRANSCRIPT_TO_SAVE);
    }

    #[tokio::test]
    async fn new_recovery_succeeds_while_an_inference_job_owns_the_slot() {
        let _serial = inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let root = tempfile::tempdir().unwrap();
        let app = test_app(root.path()).await;
        let (id, folder) = recording_fixture(root.path(), "audio_only", false).await;
        let _job = inference::claim_job().unwrap();
        let saved = run_recovery(&app, &folder, None).await.unwrap();
        assert_eq!(saved.meeting_id, id);
        assert_eq!(saved.audio_recovery_status.status, "success");
        assert!(!inference::job_slot_idle());
    }

    #[tokio::test]
    async fn another_recovery_succeeds_when_local_notes_take_the_slot_after_the_first_save() {
        let _serial = inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let root = tempfile::tempdir().unwrap();
        let app = test_app(root.path()).await;
        let (first_id, first) = recording_fixture(root.path(), "live", false).await;
        let (second_id, second) = recording_fixture(root.path(), "audio_only", false).await;
        assert_eq!(
            run_recovery(&app, &first, None).await.unwrap().meeting_id,
            first_id
        );
        // Take the same permit as the local automatic notes worker at its start,
        // without depending on model files or inference timing.
        let _notes = inference::claim_local_summary(None).await.unwrap();
        assert_eq!(
            run_recovery(&app, &second, None).await.unwrap().meeting_id,
            second_id
        );
        assert!(!inference::job_slot_idle());
    }

    #[tokio::test]
    async fn full_recovery_releases_originals_only_after_the_database_commits() {
        let _serial = inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let root = tempfile::tempdir().unwrap();
        let app = test_app(root.path()).await;
        let pool = app
            .state::<crate::state::AppState>()
            .db_manager
            .pool()
            .clone();
        let (id, folder) = recording_fixture(root.path(), "audio_only", false).await;
        sqlx::query("CREATE TRIGGER fail_recovery BEFORE INSERT ON meetings BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END")
            .execute(&pool).await.unwrap();
        assert!(run_recovery(&app, &folder, None).await.is_err());
        assert!(folder.join("audio-recovered.mp4").is_file());
        assert!(folder.join(".audio-spool").is_dir());
        assert!(folder.join(".checkpoints").is_dir());
        sqlx::query("DROP TRIGGER fail_recovery")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            run_recovery(&app, &folder, None).await.unwrap().meeting_id,
            id
        );
        assert!(!folder.join(".audio-spool").exists());
        assert!(!folder.join(".checkpoints").exists());
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meetings")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn partial_recovery_keeps_checkpoints_and_unreadable_originals() {
        let _serial = inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let root = tempfile::tempdir().unwrap();
        let app = test_app(root.path()).await;
        let (_, folder) = recording_fixture(root.path(), "audio_only", true).await;
        let saved = run_recovery(&app, &folder, None).await.unwrap();
        assert_eq!(saved.audio_recovery_status.status, "partial");
        assert!(folder
            .join(".audio-spool/00000000000000000001.chunk")
            .is_file());
        assert!(folder.join(".checkpoints/audio_chunk_0.mp4").is_file());
    }

    #[tokio::test]
    async fn mismatched_cached_marker_rejects_the_command_before_recovery() {
        let _serial = inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let root = tempfile::tempdir().unwrap();
        let app = test_app(root.path()).await;
        let (_, folder) = recording_fixture(root.path(), "audio_only", false).await;
        let error = run_recovery(&app, &folder, Some(cache(1)))
            .await
            .err()
            .unwrap();
        assert!(error.contains("folder changed"));
        assert!(!folder.join("audio-recovered.mp4").exists());
        assert!(folder.join(".audio-spool").is_dir());
        let pool = app
            .state::<crate::state::AppState>()
            .db_manager
            .pool()
            .clone();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meetings")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn cached_draft_with_missing_expected_audio_stays_unsaved() {
        let _serial = inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let root = tempfile::tempdir().unwrap();
        let app = test_app(root.path()).await;
        let (id, folder) = draft_folder(root.path(), "live");
        let draft = CachedTranscript {
            id,
            had_audio: true,
            ..cache(1)
        };
        let error = run_recovery(&app, &folder, Some(draft))
            .await
            .err()
            .unwrap();
        assert_eq!(
            error,
            format!("RECOVERY_TRANSCRIPT_AVAILABLE:{AUDIO_REQUIRED}")
        );
        let pool = app
            .state::<crate::state::AppState>()
            .db_manager
            .pool()
            .clone();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meetings")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
    }

    #[tokio::test]
    async fn retry_after_commit_defers_busy_repair_and_reuses_the_saved_meeting() {
        let _serial = inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let root = tempfile::tempdir().unwrap();
        let app = test_app(root.path()).await;
        let (id, folder) = recording_fixture(root.path(), "audio_only", false).await;
        let pool = app
            .state::<crate::state::AppState>()
            .db_manager
            .pool()
            .clone();
        let path = folder.to_string_lossy().into_owned();
        let audio = recover_audio_in_folder(path.clone()).await.unwrap();
        assert_eq!(audio.status, "success");
        // Simulate the process stopping after the database commit, before the
        // marker stamp, original release, or command reply.
        let rows = crate::api::read_recording_snapshot(Some(&folder)).unwrap();
        TranscriptsRepository::save_recording_handoff(
            &pool,
            &id,
            "Recovered",
            &rows,
            path,
            &RecordingOutcome::default(),
            Default::default(),
        )
        .await
        .unwrap();
        assert!(folder.join(".audio-spool").is_dir());
        let job = inference::claim_job().unwrap();
        let deferred = run_recovery(&app, &folder, None).await.unwrap();
        assert_eq!(deferred.meeting_id, id);
        assert_eq!(deferred.audio_recovery_status.status, "deferred");
        assert!(folder.join(".audio-spool").is_dir());
        drop(job);
        let saved = run_recovery(&app, &folder, None).await.unwrap();
        assert_eq!(saved.meeting_id, id);
        assert!(!folder.join(".audio-spool").exists());
        assert!(!folder.join(".checkpoints").exists());
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meetings")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
    }

    #[tokio::test]
    async fn detached_cache_retries_return_the_same_meeting_and_resolve_the_scan() {
        let pool = pool().await;
        let saved = recover_detached(&pool, "Recovered", cache(1))
            .await
            .unwrap();
        let retry = recover_detached(&pool, "Recovered", cache(1))
            .await
            .unwrap();
        let other_generation = recover_detached(&pool, "Recovered later", cache(2))
            .await
            .unwrap();
        assert_eq!(saved.meeting_id, retry.meeting_id);
        assert_ne!(saved.meeting_id, other_generation.meeting_id);
        let ids = super::super::recovery_owners(&pool).await.unwrap();
        let reconciled = super::super::reconcile_cache_entries(
            vec![RecoveryCacheEntry {
                id: "legacy-cache".into(),
                folder: None,
                started_at: 1,
                last_updated: 1_001,
            }],
            &ids,
            &Default::default(),
            &[],
            &super::super::ActiveFolder::None,
            std::time::Instant::now() + std::time::Duration::from_secs(1),
        );
        assert_eq!(reconciled.resolved, ["legacy-cache"]);
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM transcripts WHERE meeting_id = ?")
            .bind(&saved.meeting_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(rows, 1);
    }

    #[tokio::test]
    async fn failed_handoff_keeps_originals_and_retry_commits_the_native_snapshot() {
        let pool = pool().await;
        let temp = tempfile::tempdir().unwrap();
        let path = temp.path();
        let id = format!("meeting-{}", uuid::Uuid::new_v4());
        let marker = json!({
            "recording_id": id, "source": "recording", "status": "completed",
            "created_at": "2026-01-01T12:00:00Z", "recording_mode": "live",
            "version": "1.0", "transcript_file": "transcripts.json",
        });
        std::fs::write(path.join("metadata.json"), marker.to_string()).unwrap();
        std::fs::write(path.join("transcripts.json"), json!({
            "segments": [{"id":"native-row", "text":"Synthetic native words", "display_time":"00:01"}],
        }).to_string()).unwrap();
        let checkpoints = path.join(".checkpoints");
        std::fs::create_dir(&checkpoints).unwrap();
        // A nonempty saved audio file lets the legacy resolver skip encoding.
        // Its invalid contents must prevent the subsequent cleanup.
        std::fs::write(path.join("audio.mp4"), b"invalid audio").unwrap();
        std::fs::write(
            checkpoints.join("audio_chunk_0.mp4"),
            b"original checkpoint",
        )
        .unwrap();
        sqlx::query("CREATE TRIGGER fail_recovery BEFORE INSERT ON meetings BEGIN SELECT RAISE(ABORT, 'synthetic failure'); END")
            .execute(&pool).await.unwrap();
        let folder = path.to_string_lossy().into_owned();
        let result = recover_new(
            &pool,
            folder.clone(),
            marker.clone(),
            "Recovered".into(),
            None,
            false,
        )
        .await;
        assert!(result.is_err());
        assert!(checkpoints.join("audio_chunk_0.mp4").is_file());
        assert!(
            meeting_files::stamped_meeting_id(&meeting_files::read_marker(path).unwrap()).is_none()
        );

        sqlx::query("DROP TRIGGER fail_recovery")
            .execute(&pool)
            .await
            .unwrap();
        let (saved, live) = recover_new(&pool, folder, marker, "Recovered".into(), None, false)
            .await
            .unwrap();
        assert!(live);
        assert_eq!(saved.meeting_id, id);
        assert_eq!(saved.transcript_count, 1);
        assert_eq!(
            meeting_files::stamped_meeting_id(&meeting_files::read_marker(path).unwrap()),
            Some(id.as_str())
        );
        let incomplete: bool = sqlx::query_scalar(
            "SELECT transcription_incomplete FROM recording_outcomes WHERE meeting_id = ?",
        )
        .bind(id)
        .fetch_one(&pool)
        .await
        .unwrap();
        assert!(!incomplete);
        assert!(checkpoints.join("audio_chunk_0.mp4").is_file());
    }
}
