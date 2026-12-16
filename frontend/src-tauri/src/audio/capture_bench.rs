//! Opt-in fixture benchmark. Runs in an isolated temporary recording folder.
use super::*;
use crate::audio::{
    audio_spool, batch_audio,
    device_detection::InputDeviceKind,
    devices::DeviceType as CaptureDeviceType,
    disk_space,
    retranscription::{MAX_TRANSCRIPTION_SEGMENT_SAMPLES, VAD_REDEMPTION_TIME_MS},
    transcription::queue::{recording_audio_queue, transcription_queue},
};
use crate::parakeet_engine::ParakeetModel;
use anyhow::{ensure, Context};
use std::path::{Path, PathBuf};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

const RATE: usize = 48_000;
const CALLBACK_SAMPLES: usize = RATE / 100;
const MIC: usize = 0;
const SYSTEM: usize = 1;
const DE: &str = "Guten Morgen. Heute planen wir die nächsten Schritte für unser Projekt. Am Mittwoch sprechen wir mit dem Team über die offenen Fragen. Danach schreiben wir die Ergebnisse auf und vereinbaren einen Termin für die nächste Woche.";
const EN: &str = "Good morning. Today we are planning the next steps for our project. On Wednesday we will meet with the team to discuss the open questions. Afterwards we will write down the results and arrange a meeting for next week.";
static CANCELLED: AtomicBool = AtomicBool::new(false);

struct Passage {
    name: &'static str,
    start: usize,
    tracks: [Vec<f32>; 2],
    reference: [&'static str; 2],
    short: bool,
}

impl Passage {
    fn end(&self) -> usize {
        self.start + self.tracks[0].len().max(self.tracks[1].len()) * 3
    }

    fn sample(&self, source: usize, index: usize) -> f32 {
        let offset = index - self.start;
        let track = &self.tracks[source];
        let first = track.get(offset / 3).copied().unwrap_or(0.0);
        let next = track.get(offset / 3 + 1).copied().unwrap_or(0.0);
        first + (next - first) * (offset % 3) as f32 / 3.0
    }
}

fn pcm(bytes: &[u8], gain: f32) -> Vec<f32> {
    bytes
        .chunks_exact(2)
        .map(|pair| i16::from_le_bytes([pair[0], pair[1]]) as f32 * gain / 32768.0)
        .collect()
}

fn fixture(directory: &Path, silence_seconds: usize) -> Result<Vec<Passage>> {
    let german = pcm(include_bytes!("pc_test_samples/de.s16le"), 0.15);
    let english = pcm(include_bytes!("pc_test_samples/en.s16le"), 0.45);
    let mut passages = vec![
        Passage {
            name: "German microphone",
            start: RATE * 2,
            tracks: [german.clone(), Vec::new()],
            reference: [DE, ""],
            short: false,
        },
        Passage {
            name: "English system with quiet mic bleed",
            start: 0,
            tracks: [
                english.iter().map(|sample| sample * 0.015).collect(),
                english.clone(),
            ],
            reference: ["", EN],
            short: false,
        },
    ];
    passages[1].start = passages[0].end() + RATE * 2;
    let mut start = passages[1].end() + RATE * silence_seconds;
    for (name, source) in [
        ("ja", MIC),
        ("yes", SYSTEM),
        ("genau", MIC),
        ("right", SYSTEM),
    ] {
        let bytes = std::fs::read(directory.join(format!("{name}.s16le")))
            .with_context(|| format!("Missing synthetic reply fixture {name}.s16le"))?;
        ensure!(
            (3_200..=32_000).contains(&bytes.len()) && bytes.len() % 2 == 0,
            "Use a 0.1–1 s, 16 kHz mono PCM16 fixture for {name}"
        );
        let mut tracks = [Vec::new(), Vec::new()];
        tracks[source] = pcm(&bytes, if source == MIC { 0.12 } else { 0.45 });
        let mut reference = ["", ""];
        reference[source] = name;
        let passage = Passage {
            name,
            start,
            tracks,
            reference,
            short: true,
        };
        start = passage.end() + RATE * 2;
        passages.push(passage);
    }
    passages.push(Passage {
        name: "Overlapping German and English",
        start,
        tracks: [german, english],
        reference: [DE, EN],
        short: false,
    });
    Ok(passages)
}

struct Decoded {
    start: f64,
    end: f64,
    words: Vec<String>,
}

fn words(text: &str) -> Vec<String> {
    text.split(|character: char| !character.is_alphanumeric())
        .filter(|word| !word.is_empty())
        .map(str::to_lowercase)
        .collect()
}

fn word_errors(expected: &[String], actual: &[String]) -> usize {
    let mut previous: Vec<_> = (0..=actual.len()).collect();
    for (index, expected_word) in expected.iter().enumerate() {
        let mut next = vec![index + 1];
        for (column, actual_word) in actual.iter().enumerate() {
            let substitution = previous[column] + usize::from(expected_word != actual_word);
            next.push(
                substitution
                    .min(previous[column + 1] + 1)
                    .min(next[column] + 1),
            );
        }
        previous = next;
    }
    previous[actual.len()]
}

fn score(passages: &[Passage], decoded: &[Decoded], isolated_source: Option<usize>) {
    // Exclude adjacent speech and VAD context at the ends of the silent interval.
    let silence_start = passages[1].end() as f64 / RATE as f64 + 0.5;
    let silence_end = passages[2].start as f64 / RATE as f64 - 0.5;
    let silence_words: usize = decoded
        .iter()
        .filter(|row| row.start >= silence_start && row.end <= silence_end)
        .map(|row| row.words.len())
        .sum();
    println!(
        "  interior_digital_silence_s={:.3} false_words={silence_words}",
        silence_end - silence_start
    );

    let mut by_passage = vec![Vec::new(); passages.len()];
    let mut unassigned = 0;
    for row in decoded {
        let closest = passages
            .iter()
            .enumerate()
            .map(|(index, passage)| {
                let start = passage.start as f64 / RATE as f64;
                let end = passage.end() as f64 / RATE as f64;
                (index, row.end.min(end) - row.start.max(start))
            })
            .max_by(|left, right| left.1.total_cmp(&right.1));
        if let Some((index, _)) = closest.filter(|(_, overlap)| *overlap > 0.0) {
            by_passage[index].push(row);
        } else {
            unassigned += row.words.len();
        }
    }

    let mut errors_total = unassigned;
    let mut reference_total = 0;
    for (passage, rows) in passages.iter().zip(by_passage) {
        let start = passage.start as f64 / RATE as f64;
        let end = passage.end() as f64 / RATE as f64;
        let bookmark = (start + end) / 2.0;
        let bookmark_gap = rows
            .iter()
            .map(|row| (row.start - bookmark).max(bookmark - row.end).max(0.0))
            .min_by(f64::total_cmp);
        let actual: Vec<_> = rows
            .iter()
            .flat_map(|row| row.words.iter().cloned())
            .collect();
        let expected: Vec<_> = passage
            .reference
            .iter()
            .enumerate()
            .filter(|(source, _)| isolated_source.is_none_or(|active| active == *source))
            .flat_map(|(_, text)| words(text))
            .collect();
        let overlap =
            isolated_source.is_none() && passage.reference.iter().all(|text| !text.is_empty());
        if overlap || expected.is_empty() {
            if !overlap {
                errors_total += actual.len();
            }
            println!(
                "  {}: segments={} words={} bookmark_s={bookmark:.3} bookmark_gap_s={bookmark_gap:?}",
                passage.name,
                rows.len(),
                actual.len()
            );
        } else {
            let errors = word_errors(&expected, &actual);
            errors_total += errors;
            reference_total += expected.len();
            let cue_coverage_pct = passage.short.then(|| {
                let mut covered = 0.0;
                let mut through = start;
                for row in &rows {
                    covered += (row.end.min(end) - row.start.max(through)).max(0.0);
                    through = row.end.max(through);
                }
                (100.0 * covered / (end - start)).round() as u32
            });
            println!(
                "  {}: segments={} blank={} errors={errors}/{} short_reply_match={:?} cue_coverage_pct={cue_coverage_pct:?} bookmark_s={bookmark:.3} bookmark_gap_s={bookmark_gap:?}",
                passage.name,
                rows.len(),
                rows.iter().filter(|row| row.words.is_empty()).count(),
                expected.len(),
                passage.short.then(|| actual == expected)
            );
        }
    }
    let wer = 100.0 * errors_total as f64 / reference_total as f64;
    println!("  word_error_rate={wer:.2}% errors={errors_total}/{reference_total} unassigned_words={unassigned}");
}

fn read_rss(system: &mut sysinfo::System, pid: sysinfo::Pid) -> u64 {
    system.refresh_processes(sysinfo::ProcessesToUpdate::Some(&[pid]), true);
    system.process(pid).map_or(0, sysinfo::Process::memory)
}

async fn probe_reply_windows(
    model: &mut ParakeetModel,
    saved_audio: &Path,
    passages: &[Passage],
    isolated_source: Option<usize>,
) -> Result<()> {
    for passage in passages.iter().filter(|passage| passage.short) {
        if isolated_source.is_some_and(|source| passage.reference[source].is_empty()) {
            continue;
        }
        let start = passage.start as f64 / RATE as f64 - 0.15;
        let end = passage.end() as f64 / RATE as f64 + 0.20;
        let mut decoder = batch_audio::audio_decoder_command(saved_audio)?;
        let output = tokio::time::timeout(
            Duration::from_secs(15),
            decoder
                .args([
                    "-ss",
                    &format!("{start:.3}"),
                    "-t",
                    &format!("{:.3}", end - start),
                ])
                .args(["-f", "f32le", "pipe:1"])
                .stdout(std::process::Stdio::piped())
                .output(),
        )
        .await??;
        ensure!(
            output.status.success() && !output.stdout.is_empty(),
            "Reply window decoding failed"
        );
        let audio: Vec<_> = output
            .stdout
            .chunks_exact(4)
            .map(|bytes| f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
            .collect();
        let expected = words(passage.name);
        let started = Instant::now();
        let original = model.transcribe_samples_with_retry(audio.clone(), &|| false)?;
        let padded = model.transcribe_samples([vec![0.0; 16_000], audio].concat())?;
        println!(
            "  targeted {}: window_s={:.3} exact={} exact_with_silence_lead={} decode_s={:.3}",
            passage.name,
            end - start,
            words(&original.text) == expected,
            words(&padded.text) == expected,
            started.elapsed().as_secs_f64()
        );
    }
    Ok(())
}

struct CaptureResult {
    stopped: Instant,
    wall_seconds: f64,
    media_seconds: f64,
    callback_total: Duration,
    callback_peak: Duration,
    rss: (u64, u64, u64),
}

struct CaptureOptions {
    vad_cap_ms: u32,
    min_speech_ms: Option<u64>,
    uncapped: bool,
    paced: bool,
    isolated_source: Option<usize>,
    attribution_segments: Option<std::sync::mpsc::Sender<AttributionSegment>>,
}

pub(super) struct AttributionSegment {
    pub(super) start_ms: f64,
    pub(super) end_ms: f64,
    pub(super) legacy: DeviceType,
    pub(super) current: DeviceType,
}

#[derive(serde::Deserialize)]
struct AttributionScenario {
    name: String,
    speech: Vec<SpeechCue>,
}

#[derive(serde::Deserialize)]
struct SpeechCue {
    start_ms: f64,
    end_ms: f64,
    source: SpeechSource,
}

#[derive(Clone, Copy, PartialEq, serde::Deserialize)]
#[serde(rename_all = "lowercase")]
enum SpeechSource {
    Mic,
    System,
}

impl From<&DeviceType> for SpeechSource {
    fn from(device: &DeviceType) -> Self {
        match device {
            DeviceType::Microphone => Self::Mic,
            DeviceType::System => Self::System,
        }
    }
}

impl SpeechSource {
    fn label(self) -> &'static str {
        match self {
            Self::Mic => "Me",
            Self::System => "Participants",
        }
    }
}

#[derive(Default)]
struct AttributionScore {
    correct: [usize; 2],
    errors: [usize; 2],
    mislabelled_ms: [f64; 2],
    covered_ms: f64,
    unscored: usize,
    no_speech: usize,
}

fn score_attribution(speech: &[SpeechCue], segments: &[AttributionSegment]) -> AttributionScore {
    let mut score = AttributionScore::default();
    // The segments arrive in timestamp order. If VAD padding makes two
    // segments overlap, credit any shared speaker-time to the earlier one.
    let mut covered_until: Vec<_> = speech.iter().map(|cue| cue.start_ms).collect();
    for segment in segments {
        let labels = [
            SpeechSource::from(&segment.legacy),
            SpeechSource::from(&segment.current),
        ];
        let mut mic_ms = 0.0;
        let mut system_ms = 0.0;
        for (cue, covered) in speech.iter().zip(&mut covered_until) {
            let start = cue.start_ms.max(segment.start_ms);
            let end = cue.end_ms.min(segment.end_ms);
            let overlap = (end - start).max(0.0);
            match cue.source {
                SpeechSource::Mic => mic_ms += overlap,
                SpeechSource::System => system_ms += overlap,
            }
            let new_overlap = (end - start.max(*covered)).max(0.0);
            if new_overlap > 0.0 {
                *covered = end;
                score.covered_ms += new_overlap;
                for (index, label) in labels.iter().enumerate() {
                    if *label != cue.source {
                        score.mislabelled_ms[index] += new_overlap;
                    }
                }
            }
        }
        let expected = if (mic_ms - system_ms).abs() < 0.001 {
            score.unscored += 1;
            score.no_speech += usize::from(mic_ms + system_ms == 0.0);
            "(unscored)"
        } else {
            let expected = if mic_ms > system_ms {
                SpeechSource::Mic
            } else {
                SpeechSource::System
            };
            for (index, label) in labels.iter().enumerate() {
                if *label == expected {
                    score.correct[index] += 1;
                } else {
                    score.errors[index] += 1;
                }
            }
            expected.label()
        };
        println!(
            "  [{:.3}, {:.3}) s: old={} new={} majority={expected} reference_ms=(mic:{mic_ms:.1}, system:{system_ms:.1})",
            segment.start_ms / 1000.0,
            segment.end_ms / 1000.0,
            labels[0].label(),
            labels[1].label()
        );
    }
    score
}

#[test]
fn attribution_scores_mixed_segments_without_counting_padded_overlap_twice() {
    let speech = [
        SpeechCue {
            start_ms: 100.0,
            end_ms: 500.0,
            source: SpeechSource::System,
        },
        SpeechCue {
            start_ms: 300.0,
            end_ms: 1000.0,
            source: SpeechSource::Mic,
        },
    ];
    let segments = [
        AttributionSegment {
            start_ms: 0.0,
            end_ms: 500.0,
            legacy: DeviceType::Microphone,
            current: DeviceType::System,
        },
        AttributionSegment {
            start_ms: 450.0,
            end_ms: 800.0,
            legacy: DeviceType::System,
            current: DeviceType::Microphone,
        },
        AttributionSegment {
            start_ms: 1200.0,
            end_ms: 1500.0,
            legacy: DeviceType::System,
            current: DeviceType::Microphone,
        },
    ];
    let score = score_attribution(&speech, &segments);
    assert_eq!(score.correct, [0, 2]);
    assert_eq!(score.errors, [2, 0]);
    assert_eq!(score.mislabelled_ms, [700.0, 200.0]);
    assert_eq!(score.covered_ms, 900.0);
    assert_eq!(score.unscored, 1);
    assert_eq!(score.no_speech, 1);
}

#[tokio::test(flavor = "multi_thread")]
async fn mixed_capture_clock_survives_mismatched_callbacks_and_stop() -> Result<()> {
    const MIC_RATE: usize = 44_100;
    const MIC_FRAMES: usize = 220_985;
    const SYSTEM_FRAMES: usize = 240_528; // 5.011 seconds at 48 kHz.
    const MARKERS: [usize; 2] = [96_000, SYSTEM_FRAMES - 1];
    let folder = tempfile::tempdir()?;
    let (capture_writer, mut saved, _) = recording_audio_queue(folder.path())?;
    let (speech_writer, _speech, _) = transcription_queue()?;
    let (sender, receiver) = mpsc::channel(128);
    let state = RecordingState::new();
    let mic = AudioCapture::new(
        Arc::new(AudioDevice::new(
            "Fixture mic".into(),
            CaptureDeviceType::Input,
        )),
        state.clone(),
        MIC_RATE as u32,
        1,
        DeviceType::Microphone,
    );
    let system = AudioCapture::new(
        Arc::new(AudioDevice::new(
            "Fixture system".into(),
            CaptureDeviceType::Output,
        )),
        state.clone(),
        RATE as u32,
        1,
        DeviceType::System,
    );
    let mut pipeline = AudioPipeline::new(
        receiver,
        speech_writer,
        state.clone(),
        0,
        RATE as u32,
        "Fixture mic".into(),
        InputDeviceKind::Unknown,
        "Fixture system".into(),
        InputDeviceKind::Unknown,
        Ok(None),
    )?;
    pipeline.recording_sender_for_mixed =
        Some(BufferedSpool::new(capture_writer, state.clone(), true));
    let pipeline_task = tokio::spawn(pipeline.run());
    state.set_audio_sender(sender.clone());
    state.start_recording()?;

    let (mut mic_cursor, mut system_cursor) = (0, 0);
    while mic_cursor < MIC_FRAMES || system_cursor < SYSTEM_FRAMES {
        let mic_end = (mic_cursor + 317).min(MIC_FRAMES);
        let system_end = (system_cursor + 1_024).min(SYSTEM_FRAMES);
        while sender.capacity() == 0 {
            ensure!(!sender.is_closed(), "Fixture capture pipeline exited early");
            tokio::task::yield_now().await;
        }
        // Order each callback by the time its last sample became available.
        // No sleeps are needed to reproduce the same interleaving.
        if mic_cursor < MIC_FRAMES
            && (system_cursor == SYSTEM_FRAMES
                || mic_end as u64 * RATE as u64 <= system_end as u64 * MIC_RATE as u64)
        {
            let samples: Vec<_> = (mic_cursor..mic_end)
                .map(|index| {
                    if (MIC_RATE..MIC_RATE + 1_323).contains(&index) {
                        0.02 * (std::f32::consts::TAU * (index % 147) as f32 / 147.0).sin()
                    } else {
                        0.0
                    }
                })
                .collect();
            mic.process_fixture_data(&samples, mic_cursor as f64 / MIC_RATE as f64);
            mic_cursor = mic_end;
        } else {
            let samples: Vec<_> = (system_cursor..system_end)
                .map(|index| if MARKERS.contains(&index) { 0.5 } else { 0.0 })
                .collect();
            system.process_fixture_data(&samples, system_cursor as f64 / RATE as f64);
            system_cursor = system_end;
        }
    }

    mic.finish_capture(|chunk| state.send_audio_chunk(chunk));
    state.stop_recording();
    drop(sender);
    pipeline_task.await??;
    let mut pcm = Vec::new();
    while let Some(item) = saved.recv().await? {
        pcm.extend(item.chunk.data);
    }
    assert!(!state.capture_incomplete());
    assert_eq!(
        pcm.len(),
        SYSTEM_FRAMES,
        "mixed PCM changed the sample clock"
    );
    let actual_markers: Vec<_> = pcm
        .iter()
        .enumerate()
        .filter_map(|(index, sample)| (*sample > 0.49).then_some(index))
        .collect();
    assert_eq!(actual_markers, MARKERS);
    // The 30 ms mic tone starts at 1 s, allowing for the 10 ms limiter delay.
    assert!(pcm[RATE..RATE + 2_400]
        .iter()
        .any(|sample| sample.abs() > 0.01));
    Ok(())
}

async fn capture_fixture(
    folder: &Path,
    passages: &[Passage],
    options: &CaptureOptions,
    speech_writer: TranscriptionQueueSender,
) -> Result<CaptureResult> {
    let (capture_writer, mut saved, capture_metrics) = recording_audio_queue(folder)?;
    let (sender, receiver) = mpsc::channel(128);
    let state = RecordingState::new();
    let mic = Arc::new(AudioDevice::new(
        "Fixture mic".into(),
        CaptureDeviceType::Input,
    ));
    let system = Arc::new(AudioDevice::new(
        "Fixture system".into(),
        CaptureDeviceType::Output,
    ));
    state.set_microphone_device(mic.clone());
    state.set_system_device(system.clone());
    let mic = AudioCapture::new(mic, state.clone(), RATE as u32, 1, DeviceType::Microphone);
    let system = AudioCapture::new(system, state.clone(), RATE as u32, 1, DeviceType::System);
    if options.uncapped {
        mic.normalizer
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .use_uncapped_gain_for_benchmark();
    }
    let mut pipeline = AudioPipeline::new(
        receiver,
        speech_writer,
        state.clone(),
        0,
        RATE as u32,
        "Fixture mic".into(),
        InputDeviceKind::Unknown,
        "Fixture system".into(),
        InputDeviceKind::Unknown,
        Ok(None),
    )?;
    let mut vad = ContinuousVadProcessor::new_with_max_segment_duration(
        RATE as u32,
        LIVE_VAD_REDEMPTION_MS,
        Some(options.vad_cap_ms),
    )?;
    if let Some(min_speech_ms) = options.min_speech_ms {
        vad.set_min_speech_for_benchmark(min_speech_ms);
    }
    pipeline.vad_processor = Some(vad);
    pipeline.attribution_segments = options.attribution_segments.clone();
    pipeline.recording_sender_for_mixed =
        Some(BufferedSpool::new(capture_writer, state.clone(), true));
    let pipeline_task = tokio::spawn(pipeline.run());

    let pid = sysinfo::get_current_pid().map_err(anyhow::Error::msg)?;
    let mut process = sysinfo::System::new();
    let initial_rss = read_rss(&mut process, pid);
    let mut peak_rss = initial_rss;
    let end = passages.last().unwrap().end() + RATE;
    let mut passage_index = 0;
    let mut callback_total = Duration::ZERO;
    let mut callback_peak = Duration::ZERO;
    let begin = tokio::time::Instant::now();
    state.set_audio_sender(sender.clone());
    state.start_recording()?;
    for tick in (0..end).step_by(CALLBACK_SAMPLES) {
        if options.paced {
            tokio::time::sleep_until(begin + Duration::from_secs_f64(tick as f64 / RATE as f64))
                .await;
        }
        while sender.capacity() < 2 {
            ensure!(!sender.is_closed(), "Fixture capture pipeline exited early");
            tokio::task::yield_now().await;
        }
        let mut mic_input = [0.0; CALLBACK_SAMPLES];
        let mut system_input = [0.0; CALLBACK_SAMPLES];
        let callback_samples = (end - tick).min(CALLBACK_SAMPLES);
        for offset in 0..callback_samples {
            let index = tick + offset;
            while passage_index < passages.len() && index >= passages[passage_index].end() {
                passage_index += 1;
            }
            if let Some(passage) = passages
                .get(passage_index)
                .filter(|passage| index >= passage.start)
            {
                mic_input[offset] = passage.sample(MIC, index);
                system_input[offset] = passage.sample(SYSTEM, index);
            }
            if index < passages[0].start {
                // Deterministic quiet background to exercise integrated gain on startup.
                mic_input[offset] +=
                    0.002 * (std::f32::consts::TAU * (index % 48) as f32 / 48.0).sin();
            }
        }
        if options.isolated_source == Some(SYSTEM) {
            mic_input.fill(0.0);
        } else if options.isolated_source == Some(MIC) {
            system_input.fill(0.0);
        }
        let before = Instant::now();
        let timestamp = tick as f64 / RATE as f64;
        mic.process_fixture_data(&mic_input[..callback_samples], timestamp);
        system.process_fixture_data(&system_input[..callback_samples], timestamp);
        let elapsed = before.elapsed();
        callback_total += elapsed;
        callback_peak = callback_peak.max(elapsed);
        if tick % RATE == 0 {
            peak_rss = peak_rss.max(read_rss(&mut process, pid));
        }
    }
    let stopped = Instant::now();
    state.stop_recording();
    drop(sender);
    pipeline_task.await??;
    let snapshot = capture_metrics.snapshot();
    ensure!(
        snapshot.failed_chunks == 0 && !state.capture_incomplete(),
        "Capture spool has gaps"
    );
    let wall_seconds = begin.elapsed().as_secs_f64();
    let first = saved.recv().await?.context("No audio was saved")?.chunk;
    let background = first
        .data
        .get(RATE * 3 / 5..RATE)
        .context("Captured opening was shorter than the background window")?;
    let background_rms = (background.iter().map(|sample| sample * sample).sum::<f32>()
        / background.len() as f32)
        .sqrt();
    let mut total_samples = first.data.len();
    while let Some(queued) = saved.recv().await? {
        total_samples += queued.chunk.data.len();
    }
    println!(
        "capture spool_bytes={} startup_background_rms={background_rms:.5}",
        snapshot.spool_bytes
    );
    Ok(CaptureResult {
        stopped,
        wall_seconds,
        media_seconds: total_samples as f64 / RATE as f64,
        callback_total,
        callback_peak,
        rss: (initial_rss, peak_rss, read_rss(&mut process, pid)),
    })
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires generated attribution fixtures"]
async fn two_source_capture_attribution() -> Result<()> {
    let fixtures = PathBuf::from(
        std::env::var_os("CLAWSCRIBE_AUDIO_BENCH_FIXTURES")
            .context("Set CLAWSCRIBE_AUDIO_BENCH_FIXTURES")?,
    );
    let manifest = std::fs::read(fixtures.join("attribution.json"))
        .context("Generate the attribution fixtures before running this benchmark")?;
    let scenarios: Vec<AttributionScenario> = serde_json::from_slice(&manifest)?;
    ensure!(!scenarios.is_empty(), "No attribution scenarios");
    let paced = std::env::var_os("CLAWSCRIBE_AUDIO_BENCH_PACED").is_some();
    let vad_cap_ms = live_max_segment_ms_for_provider("parakeet");
    println!("attribution: cap_ms={vad_cap_ms} paced={paced}");
    let mut table = vec![
        "| Scenario | Segments | Old correct / wrong | New correct / wrong | Unscored | Old mislabelled | New mislabelled | Speech coverage |".to_owned(),
        "| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |".to_owned(),
    ];
    for scenario in scenarios {
        let name = &scenario.name;
        ensure!(
            !name.is_empty()
                && name
                    .bytes()
                    .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || byte == b'-'),
            "Invalid attribution fixture name"
        );
        let read_track = |source| -> Result<_> {
            let bytes = std::fs::read(fixtures.join(format!("{name}.{source}.s16le")))
                .with_context(|| format!("Missing {source} track for {name}"))?;
            ensure!(!bytes.is_empty() && bytes.len() % 2 == 0, "Invalid PCM16");
            Ok(pcm(&bytes, 1.0))
        };
        let passage = Passage {
            name: "Attribution fixture",
            start: 0,
            tracks: [read_track("mic")?, read_track("system")?],
            reference: ["", ""],
            short: false,
        };
        let duration_ms = passage.end() as f64 * 1000.0 / RATE as f64;
        ensure!(
            passage.tracks[MIC].len() == passage.tracks[SYSTEM].len()
                && !scenario.speech.is_empty()
                && scenario.speech.iter().all(|cue| {
                    0.0 <= cue.start_ms && cue.start_ms < cue.end_ms && cue.end_ms <= duration_ms
                }),
            "Unaligned tracks or invalid speech intervals for {name}"
        );
        let folder = tempfile::tempdir()?;
        // The capture spool holds 48 kHz float PCM plus queue and filesystem overhead.
        let scratch_bytes = (duration_ms / 1000.0).ceil() as u64 * 256_000 + 16 * 1024 * 1024;
        ensure!(
            disk_space::free_space_bounded(folder.path())
                .await
                .is_some_and(|bytes| bytes >= scratch_bytes),
            "The local temporary volume needs at least {scratch_bytes} free bytes for {name}"
        );
        let (speech_writer, mut speech, metrics) = transcription_queue()?;
        let (sender, receiver) = std::sync::mpsc::channel();
        println!("{name}");
        let capture = capture_fixture(
            folder.path(),
            &[passage],
            &CaptureOptions {
                vad_cap_ms,
                min_speech_ms: None,
                uncapped: false,
                paced,
                isolated_source: None,
                attribution_segments: Some(sender),
            },
            speech_writer,
        )
        .await?;
        ensure!(
            (capture.media_seconds - (duration_ms / 1000.0 + 1.0)).abs() < 0.5 / RATE as f64,
            "Mixed PCM clock differs from {name} fixture ground truth"
        );
        let segments: Vec<_> = receiver.try_iter().collect();
        ensure!(
            segments
                .windows(2)
                .all(|pair| pair[0].start_ms <= pair[1].start_ms),
            "VAD segments for {name} are out of timestamp order"
        );
        for segment in &segments {
            let chunk = speech
                .recv()
                .await?
                .context("Missing queued segment")?
                .chunk;
            let start_ms = chunk.timestamp * 1000.0;
            let end_ms = start_ms + 1000.0 * chunk.data.len() as f64 / f64::from(chunk.sample_rate);
            ensure!(
                segment.current == chunk.device_type
                    && (segment.start_ms - start_ms).abs() < 0.001
                    && (segment.end_ms - end_ms).abs() < 0.001,
                "The attribution hook and queued segment disagree"
            );
        }
        ensure!(
            speech.recv().await?.is_none() && metrics.snapshot().failed_chunks == 0,
            "Live speech spool and attribution hook disagree for {name}"
        );
        let score = score_attribution(&scenario.speech, &segments);
        let total_ms: f64 = scenario
            .speech
            .iter()
            .map(|cue| cue.end_ms - cue.start_ms)
            .sum();
        let mislabelled = |index: usize| {
            if score.covered_ms > 0.0 {
                format!(
                    "{:.1}%",
                    100.0 * score.mislabelled_ms[index] / score.covered_ms
                )
            } else {
                "n/a".to_owned()
            }
        };
        println!(
            "  covered_speaker_ms={:.1}/{total_ms:.1} old_mislabelled_ms={:.1} new_mislabelled_ms={:.1} no_speech_segments={}",
            score.covered_ms, score.mislabelled_ms[0], score.mislabelled_ms[1], score.no_speech
        );
        table.push(format!(
            "| {name} | {} | {} / {} | {} / {} | {} | {} | {} | {:.1}% |",
            segments.len(),
            score.correct[0],
            score.errors[0],
            score.correct[1],
            score.errors[1],
            score.unscored,
            mislabelled(0),
            mislabelled(1),
            100.0 * score.covered_ms / total_ms
        ));
    }
    println!("{}", table.join("\n"));
    Ok(())
}

#[tokio::test(flavor = "multi_thread")]
#[ignore = "requires a local Parakeet model, FFmpeg, and synthetic short reply fixtures"]
async fn two_source_capture_quality() -> Result<()> {
    let directory = |name| {
        std::env::var_os(name)
            .map(PathBuf::from)
            .with_context(|| format!("Set {name}"))
    };
    let model_dir = directory("CLAWSCRIBE_AUDIO_BENCH_MODEL")?;
    let fixtures = directory("CLAWSCRIBE_AUDIO_BENCH_FIXTURES")?;
    let silence = std::env::var("CLAWSCRIBE_AUDIO_BENCH_SILENCE_SECONDS")
        .map_or(Ok(120), |value| value.parse::<usize>())?;
    let cap = std::env::var("CLAWSCRIBE_AUDIO_BENCH_CAP_MS")
        .map_or(Ok(live_max_segment_ms_for_provider("parakeet")), |value| {
            value.parse::<u32>()
        })?;
    ensure!(
        (2..=7_200).contains(&silence) && (1_000..=60_000).contains(&cap),
        "Invalid fixture silence or cap"
    );
    let uncapped = std::env::var_os("CLAWSCRIBE_AUDIO_BENCH_UNCAPPED").is_some();
    let paced = std::env::var_os("CLAWSCRIBE_AUDIO_BENCH_PACED").is_some();
    let bitrate = std::env::var("CLAWSCRIBE_AUDIO_BENCH_AAC_KBPS")
        .map_or(Ok(crate::audio::encode::RECORDING_AAC_KBPS), |value| {
            value.parse::<u32>()
        })?;
    ensure!(
        [64, 96, 128, crate::audio::encode::RECORDING_AAC_KBPS].contains(&bitrate),
        "Use 64, 96, 128 or 192 kb/s for AAC"
    );
    let min_speech_ms = std::env::var("CLAWSCRIBE_AUDIO_BENCH_MIN_SPEECH_MS")
        .ok()
        .map(|value| value.parse::<u64>())
        .transpose()?;
    ensure!(
        min_speech_ms.is_none_or(|value| (30..=250).contains(&value)),
        "Invalid minimum speech time"
    );
    let isolated_source = match std::env::var("CLAWSCRIBE_AUDIO_BENCH_SOURCE").as_deref() {
        Ok("mic") => Some(MIC),
        Ok("system") => Some(SYSTEM),
        Ok(_) => anyhow::bail!("Set source to mic or system"),
        Err(_) => None,
    };
    let passages = fixture(&fixtures, silence)?;
    let folder = tempfile::tempdir()?;
    let expected_duration = (passages.last().unwrap().end() + RATE) as f64 / RATE as f64;
    // Capture + AAC + decoded PCM + staged speech, including some overhead.
    let scratch_bytes = expected_duration.ceil() as u64 * 384_000 + 64 * 1024 * 1024;
    ensure!(
        disk_space::free_space_bounded(folder.path())
            .await
            .is_some_and(|bytes| bytes >= scratch_bytes),
        "The local temporary volume needs at least {scratch_bytes} free bytes for this run"
    );
    let model_variant = model_dir
        .file_name()
        .and_then(|name| name.to_str())
        .filter(|name| {
            matches!(
                *name,
                "parakeet-tdt-0.6b-v3-int8"
                    | "parakeet-tdt-0.6b-ultra-int8"
                    | "parakeet-tdt-0.6b-v3-smoothquant-int8"
                    | "parakeet-tdt-0.6b-v2-int8"
            )
        })
        .unwrap_or("custom int8");
    let model_start = Instant::now();
    let model = ParakeetModel::new(&model_dir, Some("int8"), false)?;
    println!(
        "Parakeet CPU de/en model={model_variant} load_s={:.3} cap_ms={cap} min_speech_ms={min_speech_ms:?} uncapped={uncapped} paced={paced} source={isolated_source:?}",
        model_start.elapsed().as_secs_f64(),
    );

    let (speech_writer, mut speech, metrics) = transcription_queue()?;
    let live_metrics = metrics.clone();
    let live_task = tokio::spawn(async move {
        let mut model = model;
        let mut decoded = Vec::new();
        let mut max_queued_seconds = 0.0f64;
        live_metrics.set_worker_active(true);
        while let Some(queued) = speech.recv().await? {
            let before = Instant::now();
            live_metrics.mark_processing_started();
            max_queued_seconds =
                max_queued_seconds.max(live_metrics.snapshot().queued_audio_seconds);
            let audio_ms = queued.audio_ms();
            let spool_bytes = queued.spool_bytes();
            let chunk = queued.chunk;
            let finish = chunk.timestamp + chunk.data.len() as f64 / 16_000.0;
            let (returned_model, text) = tokio::task::spawn_blocking(move || {
                let text = model
                    .transcribe_samples_with_retry(chunk.data, &|| false)?
                    .text;
                Ok::<_, anyhow::Error>((model, words(&text)))
            })
            .await??;
            model = returned_model;
            max_queued_seconds =
                max_queued_seconds.max(live_metrics.snapshot().queued_audio_seconds);
            live_metrics.mark_completed(audio_ms, spool_bytes, before.elapsed());
            decoded.push(Decoded {
                start: chunk.timestamp,
                end: finish,
                words: text,
            });
        }
        live_metrics.set_worker_active(false);
        Ok::<_, anyhow::Error>((model, decoded, max_queued_seconds, Instant::now()))
    });
    let capture = capture_fixture(
        folder.path(),
        &passages,
        &CaptureOptions {
            vad_cap_ms: cap,
            min_speech_ms,
            uncapped,
            paced,
            isolated_source,
            attribution_segments: None,
        },
        speech_writer,
    )
    .await?;
    let (mut model, live, queued_seconds, live_end) = live_task.await??;
    let snapshot = metrics.snapshot();
    ensure!(
        snapshot.failed_chunks == 0 && snapshot.chunks_in_queue == 0,
        "Live speech spool lost segments"
    );
    println!(
        "capture pipeline_s={:.3} input_s={expected_duration:.3} saved_pcm_s={:.3} clock_drift_s={:.3} callback_total_s={:.3} callback_max_ms={:.3} rss_bytes_start_peak_end={:?}",
        capture.wall_seconds, capture.media_seconds, capture.media_seconds - expected_duration,
        capture.callback_total.as_secs_f64(), capture.callback_peak.as_secs_f64() * 1_000.0, capture.rss
    );
    let adjacent = live
        .windows(2)
        .filter(|pair| (pair[0].end - pair[1].start).abs() < 0.000_001)
        .count();
    println!(
        "live segments={} contiguous_cuts={adjacent} decode_rtf={:?} sampled_peak_queued_audio_s={queued_seconds:.3} stop_to_last_decode_s={:.3}",
        live.len(), snapshot.processing_realtime_factor, live_end.saturating_duration_since(capture.stopped).as_secs_f64()
    );
    score(&passages, &live, isolated_source);

    let output = folder.path().join("audio.mp4");
    let encode_started = Instant::now();
    let (has_gaps, complete) =
        audio_spool::encode_capture_at_bitrate(folder.path(), &output, bitrate)?;
    ensure!(!has_gaps && complete, "Saved audio has capture gaps");
    let encode_seconds = encode_started.elapsed().as_secs_f64();
    let prepare_started = Instant::now();
    let prepared = batch_audio::prepare(
        &output,
        VAD_REDEMPTION_TIME_MS,
        MAX_TRANSCRIPTION_SEGMENT_SAMPLES,
        &CANCELLED,
    )
    .await?;
    let prepare_seconds = prepare_started.elapsed().as_secs_f64();
    let duration = prepared.duration_seconds;
    ensure!(
        (duration - capture.media_seconds).abs() < 0.05,
        "Encoded duration {duration:.3} s differs from captured PCM clock {:.3} s",
        capture.media_seconds
    );
    let decode_started = Instant::now();
    let mut final_rows = Vec::new();
    for segment in &prepared.segments {
        if segment.sample_count < 1_600 {
            continue;
        }
        let segment = segment.load().await?;
        let result = model.transcribe_samples_with_retry(segment.samples, &|| false)?;
        final_rows.push(Decoded {
            start: segment.start_timestamp_ms / 1_000.0,
            end: segment.end_timestamp_ms / 1_000.0,
            words: words(&result.text),
        });
    }
    println!(
        "final media_s={duration:.3} aac_kbps={bitrate} aac_bytes={} encode_s={encode_seconds:.3} prepare_s={prepare_seconds:.3} decode_s={:.3} segments={}",
        std::fs::metadata(&output)?.len(), decode_started.elapsed().as_secs_f64(), final_rows.len(),
    );
    score(&passages, &final_rows, isolated_source);
    if std::env::var_os("CLAWSCRIBE_AUDIO_BENCH_TARGETED").is_some() {
        probe_reply_windows(&mut model, &output, &passages, isolated_source).await?;
    }
    Ok(())
}
/// 16 kHz mono PCM16 WAV, as written by Windows speech synthesis.
fn read_wav_16k(path: &Path) -> Result<Vec<f32>> {
    let bytes = std::fs::read(path)?;
    let mut offset = 12;
    while offset + 8 <= bytes.len() {
        let len = u32::from_le_bytes(bytes[offset + 4..offset + 8].try_into()?) as usize;
        if &bytes[offset..offset + 4] == b"data" {
            let end = (offset + 8 + len).min(bytes.len());
            return Ok(pcm(&bytes[offset + 8..end], 1.0));
        }
        offset += 8 + len + (len & 1);
    }
    anyhow::bail!("No PCM data in fixture")
}

/// Short replies after a question, through the live VAD settings and the
/// real Parakeet model. Set CLAWSCRIBE_VAD_CLIPS to a folder of 16 kHz mono
/// WAV clips (`<lang>_question.wav`, `<lang>_<reply>.wav`) and
/// CLAWSCRIBE_AUDIO_BENCH_MODEL to a Parakeet int8 model folder.
#[test]
#[ignore = "requires a local Parakeet model and synthetic speech clips"]
fn short_reply_transcription_probe() -> Result<()> {
    let folder = PathBuf::from(
        std::env::var_os("CLAWSCRIBE_VAD_CLIPS").context("Set CLAWSCRIBE_VAD_CLIPS")?,
    );
    let model_dir = PathBuf::from(
        std::env::var_os("CLAWSCRIBE_AUDIO_BENCH_MODEL")
            .context("Set CLAWSCRIBE_AUDIO_BENCH_MODEL")?,
    );
    let mut model = ParakeetModel::new(&model_dir, Some("int8"), false)?;
    let mut names: Vec<_> = std::fs::read_dir(&folder)?
        .filter_map(|entry| entry.ok()?.file_name().into_string().ok())
        .filter(|name| name.ends_with(".wav") && !name.contains("question"))
        .collect();
    names.sort();
    let upsample = |samples: &[f32]| -> Vec<f32> {
        (0..samples.len() * 3)
            .map(|index| {
                let first = samples[index / 3];
                let next = samples.get(index / 3 + 1).copied().unwrap_or(0.0);
                first + (next - first) * (index % 3) as f32 / 3.0
            })
            .collect()
    };
    let mut seed = 7u32;
    let mut noise = |samples: usize| -> Vec<f32> {
        (0..samples)
            .map(|_| {
                seed = seed.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (seed >> 8) as f32 / (1u32 << 24) as f32 * 0.004 - 0.002
            })
            .collect()
    };
    for name in &names {
        let reply_16k = read_wav_16k(&folder.join(name))?;
        let alone = model.transcribe_samples_with_retry(reply_16k.clone(), &|| false)?;
        let question = upsample(&read_wav_16k(
            &folder.join(format!("{}_question.wav", &name[..2])),
        )?);
        let reply = upsample(&reply_16k);
        for at_stop in [false, true] {
            let mut stream = noise(48_000);
            stream.extend(question.iter());
            stream.extend(noise(57_600));
            let reply_start = stream.len() as f64 / 48.0;
            let reply_noise = noise(reply.len());
            stream.extend(
                reply
                    .iter()
                    .zip(reply_noise)
                    .map(|(sample, noise)| sample + noise),
            );
            let reply_end = stream.len() as f64 / 48.0;
            stream.extend(noise(if at_stop { 4_800 } else { 96_000 }));
            let mut vad = ContinuousVadProcessor::new_with_max_segment_duration(
                RATE as u32,
                LIVE_VAD_REDEMPTION_MS,
                Some(live_max_segment_ms_for_provider("parakeet")),
            )?;
            let mut segments = Vec::new();
            for window in stream.chunks(RATE * 600 / 1_000) {
                segments.extend(vad.process_audio(window)?);
            }
            segments.extend(vad.flush()?);
            let mut texts = Vec::new();
            for segment in segments
                .into_iter()
                .filter(|segment| segment.samples.len() >= 800)
                .filter(|segment| {
                    segment.end_timestamp_ms > reply_start && segment.start_timestamp_ms < reply_end
                })
            {
                let seconds = segment.samples.len() as f64 / 16_000.0;
                let text = model
                    .transcribe_samples_with_retry(segment.samples, &|| false)?
                    .text;
                texts.push(format!("{seconds:.2}s {:?}", text.trim()));
            }
            println!(
                "{name} at_stop={at_stop} alone={:?} live={texts:?}",
                alone.text.trim()
            );
        }
    }
    Ok(())
}
