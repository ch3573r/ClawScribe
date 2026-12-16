// audio/transcription/worker.rs
//
// Parallel transcription worker pool and chunk processing logic.

use super::engine::TranscriptionEngine;
use super::provider::TranscriptionError;
use super::queue::{
    QueuedAudioChunk, TranscriptionMetrics, TranscriptionMetricsSnapshot,
    TranscriptionQueueReceiver,
};
use super::source_language::{
    parakeet_multilingual, LanguageEvidence, SourceLanguageSnapshot, SourceLanguages,
};
use crate::api::TranscriptWord;
use crate::audio::recording_manager::LiveTranscriptSink;
use crate::audio::AudioChunk;
use log::{debug, error, info, warn};
use once_cell::sync::Lazy;
use serde::{Deserialize, Serialize};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex as StdMutex};
use std::time::Instant;
use tauri::{AppHandle, Emitter, Runtime};
use tokio::sync::{mpsc, Mutex};
use tokio_util::sync::CancellationToken;

// Sequence counter for transcript updates
static SEQUENCE_COUNTER: AtomicU64 = AtomicU64::new(0);

/// Beta (opt-in, default off): energy-based "Me"/"Participants" source
/// attribution. Set via `set_source_attribution_enabled`. When off, segments
/// carry no speaker label so nothing mislabels who spoke.
pub static SOURCE_ATTRIBUTION_ENABLED: AtomicBool = AtomicBool::new(false);

static ACTIVE_TRANSCRIPTION_METRICS: Lazy<StdMutex<Option<Arc<TranscriptionMetrics>>>> =
    Lazy::new(|| StdMutex::new(None));

async fn dispatch_chunk<T>(
    sender: &mpsc::Sender<T>,
    item: T,
    chunks_queued: &AtomicU64,
    cancellation: &CancellationToken,
) -> bool {
    let permit = tokio::select! {
        biased;
        _ = cancellation.cancelled() => return false,
        permit = sender.reserve() => permit,
    };
    let Ok(permit) = permit else {
        error!("Failed to send chunk to transcription worker");
        return false;
    };
    // Count a dispatch before it can be completed, and only once it can be sent.
    chunks_queued.fetch_add(1, Ordering::SeqCst);
    permit.send(item);
    true
}

async fn receive_work<T>(
    receiver: &Mutex<mpsc::Receiver<T>>,
    cancellation: &CancellationToken,
) -> Option<T> {
    tokio::select! {
        biased;
        _ = cancellation.cancelled() => None,
        item = async { receiver.lock().await.recv().await } => item,
    }
}

pub struct TranscriptionTask {
    pub handle: tokio::task::JoinHandle<()>,
    cancellation: CancellationToken,
    metrics: Arc<TranscriptionMetrics>,
}

impl TranscriptionTask {
    pub fn cancel(&self) {
        self.cancellation.cancel();
    }

    pub fn mark_stopped(&self) -> TranscriptionMetricsSnapshot {
        self.metrics.set_worker_active(false);
        let snapshot = self.metrics.snapshot();
        if let Ok(mut active_metrics) = ACTIVE_TRANSCRIPTION_METRICS.lock() {
            clear_metrics_if_current(&mut active_metrics, &self.metrics);
        }
        snapshot
    }
}

fn clear_metrics_if_current(
    active_metrics: &mut Option<Arc<TranscriptionMetrics>>,
    completed_metrics: &Arc<TranscriptionMetrics>,
) -> bool {
    if active_metrics
        .as_ref()
        .is_some_and(|current| Arc::ptr_eq(current, completed_metrics))
    {
        *active_metrics = None;
        true
    } else {
        false
    }
}

pub fn current_transcription_metrics() -> Option<TranscriptionMetricsSnapshot> {
    ACTIVE_TRANSCRIPTION_METRICS
        .lock()
        .ok()
        .and_then(|metrics| metrics.as_ref().map(|metrics| metrics.snapshot()))
}

#[tauri::command]
pub(crate) fn get_live_source_languages() -> Option<SourceLanguageSnapshot> {
    let active = ACTIVE_TRANSCRIPTION_METRICS.lock().ok()?.clone()?;
    let state = active.source_languages.lock().ok()?;
    state.as_ref().map(SourceLanguages::snapshot)
}

pub(crate) fn reset_live_source_languages<R: Runtime>(app: &AppHandle<R>) {
    let active = ACTIVE_TRANSCRIPTION_METRICS
        .lock()
        .ok()
        .and_then(|metrics| metrics.clone());
    let snapshot = active.and_then(|metrics| {
        metrics
            .source_languages
            .lock()
            .ok()?
            .as_mut()
            .map(SourceLanguages::reset)
    });
    if let Some(snapshot) = snapshot {
        let _ = app.emit("live-source-languages", snapshot);
    }
}

struct ProcessingMetricsGuard {
    metrics: Arc<TranscriptionMetrics>,
    audio_ms: u64,
    spool_bytes: u64,
    started: Instant,
    completed: bool,
}

impl ProcessingMetricsGuard {
    fn new(metrics: Arc<TranscriptionMetrics>, item: &QueuedAudioChunk) -> Self {
        metrics.mark_processing_started();
        Self {
            metrics,
            audio_ms: item.audio_ms(),
            spool_bytes: item.spool_bytes(),
            started: Instant::now(),
            completed: false,
        }
    }

    fn complete(&mut self) {
        if !self.completed {
            self.metrics
                .mark_completed(self.audio_ms, self.spool_bytes, self.started.elapsed());
            self.completed = true;
        }
    }
}

impl Drop for ProcessingMetricsGuard {
    fn drop(&mut self) {
        if !self.completed {
            self.metrics.mark_failed();
            self.metrics.mark_processing_stopped();
        }
    }
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub struct TranscriptUpdate {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session_id: Option<String>,
    pub text: String,
    pub timestamp: String, // Wall-clock time for reference (e.g., "14:30:05")
    pub source: String,
    pub sequence_id: u64,
    pub chunk_start_time: f64, // Legacy field, kept for compatibility
    pub is_partial: bool,
    #[serde(default)]
    pub confidence: Option<f32>,
    // NEW: Recording-relative timestamps for playback sync
    pub audio_start_time: f64, // Seconds from recording start (e.g., 125.3)
    pub audio_end_time: f64,   // Seconds from recording start (e.g., 128.6)
    pub duration: f64,         // Segment duration in seconds (e.g., 3.3)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub word_timestamps: Option<Vec<TranscriptWord>>,
}

fn publish_transcript_update(
    sink: &LiveTranscriptSink,
    update: &TranscriptUpdate,
    clear_source: bool,
    notify_frontend: impl FnOnce(&TranscriptUpdate),
) {
    if sink.ingest(update, clear_source) {
        notify_frontend(update);
    }
}

/// Start the serial, memory-bounded transcription task.
pub fn start_transcription_task<R: Runtime>(
    app: AppHandle<R>,
    transcription_receiver: TranscriptionQueueReceiver,
    live_sink: LiveTranscriptSink,
) -> TranscriptionTask {
    let metrics = transcription_receiver.metrics();
    metrics.set_worker_active(true);
    if let Ok(mut active_metrics) = ACTIVE_TRANSCRIPTION_METRICS.lock() {
        *active_metrics = Some(metrics.clone());
    }
    let cancellation = CancellationToken::new();
    let task_cancellation = cancellation.clone();
    let task_metrics = metrics.clone();
    let handle = tokio::spawn(async move {
        info!("Starting memory-bounded transcription task");

        // Initialize transcription engine (Whisper or Parakeet based on config)
        let transcription_engine = match super::engine::get_or_init_transcription_engine(&app).await
        {
            Ok(engine) => engine,
            Err(e) => {
                error!("Failed to initialize transcription engine");
                live_sink.capture.report_warning("Live transcription could not start. Check the saved audio and model settings after stopping.");
                let _ = app.emit("transcription-error", serde_json::json!({
                    "error": e,
                    "userMessage": "Live transcription could not start. Stop and save the recording, check model settings, then retranscribe the saved audio.",
                    "actionable": true
                }));
                task_metrics.mark_failed();
                task_metrics.set_worker_active(false);
                let _ = app.emit(
                    "transcription-complete",
                    serde_json::json!({
                        "cancelled": false,
                        "failed": true,
                        "error": e
                    }),
                );
                return;
            }
        };

        // Snapshot once per recording; an empty list adds no per-segment matching.
        let vocabulary = Arc::new(crate::audio::vocabulary_settings::load_vocabulary(&app));

        // Serial processing keeps transcript emission in chronological order.
        const NUM_WORKERS: usize = 1;
        // A single buffered item plus the item currently in inference bounds the
        // worker-side memory. The remaining backlog stays in the disk queue.
        let (work_sender, work_receiver) = mpsc::channel::<QueuedAudioChunk>(1);
        let work_receiver = Arc::new(Mutex::new(work_receiver));

        // Track completion: AtomicU64 for chunks queued, AtomicU64 for chunks completed
        let chunks_queued = Arc::new(AtomicU64::new(0));
        let chunks_completed = Arc::new(AtomicU64::new(0));

        info!(
            "📊 Starting {} transcription worker{} (serial mode for ordered emission)",
            NUM_WORKERS,
            if NUM_WORKERS == 1 { "" } else { "s" }
        );

        let failure_notice = Arc::new(SegmentFailureNotice::default());
        let current_model = transcription_engine
            .get_current_model()
            .await
            .unwrap_or_else(|| "unknown".to_string());
        let evidence = match &transcription_engine {
            TranscriptionEngine::Whisper(_) => Some(LanguageEvidence::WhisperAudio),
            TranscriptionEngine::Parakeet(_) if parakeet_multilingual(&current_model) => {
                Some(LanguageEvidence::TranscriptText)
            }
            _ => None,
        };
        if let Some(evidence) = evidence {
            if let Ok(mut languages) = task_metrics.source_languages.lock() {
                *languages = Some(SourceLanguages::new(live_sink.session_id.clone(), evidence));
            }
        }

        // Spawn worker tasks
        let mut worker_handles = tokio::task::JoinSet::new();
        for worker_id in 0..NUM_WORKERS {
            let engine_clone = match &transcription_engine {
                TranscriptionEngine::Whisper(e) => TranscriptionEngine::Whisper(e.clone()),
                TranscriptionEngine::Parakeet(e) => TranscriptionEngine::Parakeet(e.clone()),
                TranscriptionEngine::Provider(p) => TranscriptionEngine::Provider(p.clone()),
            };
            let app_clone = app.clone();
            let work_receiver_clone = work_receiver.clone();
            let chunks_completed_clone = chunks_completed.clone();
            let cancellation = task_cancellation.clone();
            let chunks_queued_clone = chunks_queued.clone();
            let metrics_clone = task_metrics.clone();
            let failure_notice = failure_notice.clone();
            let live_sink = live_sink.clone();
            let vocabulary = vocabulary.clone();
            let current_model = current_model.clone();

            worker_handles.spawn(async move {
                info!("👷 Worker {} started", worker_id);

                // PRE-VALIDATE model state to avoid repeated async calls per chunk
                let initial_model_loaded = engine_clone.is_model_loaded().await;
                let engine_name = engine_clone.provider_name();

                if initial_model_loaded {
                    info!(
                        "✅ Worker {} pre-validation: {} model '{}' is loaded and ready",
                        worker_id, engine_name, current_model
                    );
                } else {
                    warn!("⚠️ Worker pre-validation: model not loaded - chunks may be skipped");
                }

                loop {
                    match receive_work(&work_receiver_clone, &cancellation).await {
                        Some(queued_chunk) => {
                            let mut metrics_guard =
                                ProcessingMetricsGuard::new(metrics_clone.clone(), &queued_chunk);
                            let chunk = queued_chunk.chunk;
                            // PERFORMANCE OPTIMIZATION: Reduce logging in hot path
                            // Only log every 10th chunk per worker to reduce I/O overhead
                            let should_log_this_chunk = chunk.chunk_id % 10 == 0;

                            if should_log_this_chunk {
                                info!(
                                    "👷 Worker {} processing chunk {} with {} samples",
                                    worker_id,
                                    chunk.chunk_id,
                                    chunk.data.len()
                                );
                            }

                            // Check if model is still loaded before processing
                            if !engine_clone.is_model_loaded().await {
                                warn!("Transcription model unavailable; preserving queued audio");
                                metrics_clone.mark_failed();
                                chunks_completed_clone.fetch_add(1, Ordering::SeqCst);
                                metrics_guard.complete();
                                continue;
                            }

                            let chunk_timestamp = chunk.timestamp;
                            let chunk_duration = chunk.data.len() as f64 / chunk.sample_rate as f64;
                            let source = chunk.device_type.clone();
                            let clear_source = queued_chunk.clear_source;
                            let mut language = crate::get_language_preference_internal();
                            let auto = matches!(language.as_deref(), None | Some("auto"));
                            let input = if auto && clear_source {
                                metrics_clone.source_languages.lock().ok().and_then(|state|
                                    state.as_ref().map(|s| s.input(&source, chunk_timestamp, chunk_duration)))
                            } else {
                                None
                            };
                            if let Some((_, Some(hint))) = input {
                                language = Some(hint.to_owned());
                            }

                            // Speaker label from the segment's dominant source (set
                            // by the pipeline): mic = "Me", system audio = "Participants".
                            // Gated behind a Beta toggle (default off) — the energy
                            // heuristic isn't reliable yet, so when disabled we emit
                            // no label rather than a wrong one.
                            let source_label = if SOURCE_ATTRIBUTION_ENABLED.load(Ordering::Relaxed)
                            {
                                match &chunk.device_type {
                                    crate::audio::recording_state::DeviceType::System => {
                                        "Participants"
                                    }
                                    _ => "Me",
                                }
                            } else {
                                ""
                            };

                            // Transcribe with provider-agnostic approach. A segment
                            // that fails or comes back incomplete is tried once
                            // more from the same audio before it counts as failed.
                            let (result, _retried) = transcribe_with_one_retry(
                                || transcribe_chunk_with_provider(&engine_clone, &chunk, language.clone(), &live_sink.capture),
                                || cancellation.is_cancelled(),
                            )
                            .await;
                            match result
                            {
                                Ok((
                                    mut transcript,
                                    confidence_opt,
                                    is_partial,
                                    provider_word_timestamps,
                                    detected_language,
                                )) => {
                                    debug!("Transcription result: chars={}, confidence={:?}, partial={}", transcript.chars().count(), confidence_opt, is_partial);
                                    if is_partial {
                                        metrics_clone.mark_failed();
                                        let _ = app_clone.emit("transcription-warning", "A speech segment is incomplete.");
                                    }

                                    // Every non-empty transcript is kept. A confidence
                                    // threshold used to discard results below 0.3 here, but
                                    // Whisper's "confidence" was derived from text LENGTH,
                                    // which silently dropped short valid utterances ("Ja",
                                    // "Nein", names, numbers). Confidence is display-only.
                                    if !transcript.trim().is_empty() {
                                        if let Some((generation, _)) = input.filter(|_| !is_partial) {
                                            let snapshot = metrics_clone.source_languages.lock().ok().and_then(|mut state| {
                                                state.as_mut()?.observe(generation, &source, detected_language, chunk_timestamp, chunk_duration, confidence_opt, &transcript)
                                            });
                                            if let Some(snapshot) = snapshot {
                                                let _ = app_clone.emit("live-source-languages", snapshot);
                                            }
                                        }
                                        // PERFORMANCE: Only log transcription results, not every processing step
                                        debug!("Recognized speech retained");

                                        // Generate sequence ID and calculate timestamps FIRST
                                        let sequence_id =
                                            SEQUENCE_COUNTER.fetch_add(1, Ordering::SeqCst);
                                        let audio_start_time = chunk_timestamp; // Already in seconds from recording start
                                        let audio_end_time = chunk_timestamp + chunk_duration;
                                        let source_label_opt = if source_label.is_empty() {
                                            None
                                        } else {
                                            Some(source_label)
                                        };
                                        let mut word_timestamps = provider_word_timestamps
                                            .map(|words| with_word_speaker(words, source_label_opt))
                                            .or_else(|| {
                                                crate::audio::common::estimate_word_timestamps(
                                                    &transcript,
                                                    audio_start_time,
                                                    audio_end_time,
                                                    confidence_opt,
                                                    source_label_opt,
                                                )
                                            });

                                        crate::audio::vocabulary_settings::correct_transcript(
                                            &vocabulary, &mut transcript, &mut word_timestamps,
                                            audio_start_time, audio_end_time,
                                        );

                                        let update = TranscriptUpdate {
                                            session_id: Some(live_sink.session_id.clone()),
                                            text: transcript,
                                            timestamp: format_current_timestamp(), // Wall-clock for reference
                                            source: source_label.to_string(),
                                            sequence_id,
                                            chunk_start_time: chunk_timestamp, // Legacy compatibility
                                            is_partial,
                                            confidence: confidence_opt,
                                            // NEW: Recording-relative timestamps for sync
                                            audio_start_time,
                                            audio_end_time,
                                            duration: chunk_duration,
                                            word_timestamps,
                                        };

                                        publish_transcript_update(&live_sink, &update, clear_source, |update| {
                                            if app_clone.emit("transcript-update", update).is_err() {
                                                error!("Failed to emit transcript update");
                                            }
                                        });
                                        // PERFORMANCE: Removed verbose logging of every emission
                                    } else if !transcript.trim().is_empty() && should_log_this_chunk
                                    {
                                        // PERFORMANCE: Only log low-confidence results occasionally
                                        if let Some(c) = confidence_opt {
                                            info!("Worker {} low-confidence transcription (confidence: {:.2}), skipping", worker_id, c);
                                        }
                                    }
                                }
                                Err(e) => {
                                    // Improved error handling with specific cases
                                    match e {
                                        TranscriptionError::AudioTooShort { .. } => {
                                            // Skip silently, this is expected for very short chunks
                                            info!("Worker {}: {}", worker_id, e);
                                            chunks_completed_clone.fetch_add(1, Ordering::SeqCst);
                                            metrics_guard.complete();
                                            continue;
                                        }
                                        TranscriptionError::ModelNotLoaded => {
                                            metrics_clone.mark_failed();
                                            warn!("Model unloaded during transcription");
                                            failure_notice.report(&e, |event, payload| {
                                                let _ = app_clone.emit(event, payload);
                                            });
                                            chunks_completed_clone.fetch_add(1, Ordering::SeqCst);
                                            metrics_guard.complete();
                                            continue;
                                        }
                                        _ => {
                                            metrics_clone.mark_failed();
                                            warn!("Worker transcription failed");
                                            failure_notice.report(&e, |event, payload| {
                                                let _ = app_clone.emit(event, payload);
                                            });
                                        }
                                    }
                                }
                            }

                            // Mark chunk as completed
                            let completed =
                                chunks_completed_clone.fetch_add(1, Ordering::SeqCst) + 1;
                            metrics_guard.complete();
                            let queued = chunks_queued_clone.load(Ordering::SeqCst);

                            // PERFORMANCE: Only log progress every 5th chunk to reduce I/O overhead
                            if completed % 5 == 0 || should_log_this_chunk {
                                info!(
                                    "Worker {}: Progress {}/{} chunks ({:.1}%)",
                                    worker_id,
                                    completed,
                                    queued,
                                    (completed as f64 / queued.max(1) as f64 * 100.0)
                                );
                            }

                            // Avoid a WebView event and serialization round-trip
                            // for every segment. Exact status remains available
                            // through get_transcription_status.
                            if completed % 5 == 0 || should_log_this_chunk {
                                let progress_percentage = if queued > 0 {
                                    (completed as f64 / queued as f64 * 100.0) as u32
                                } else {
                                    100
                                };

                                let _ = app_clone.emit("transcription-progress", serde_json::json!({
                                    "worker_id": worker_id,
                                    "chunks_completed": completed,
                                    "chunks_queued": queued,
                                    "progress_percentage": progress_percentage,
                                    "message": format!("Worker {} processing... ({}/{})", worker_id, completed, queued)
                                }));
                            }
                        }
                        None => break,
                    }
                }

                info!("👷 Worker {} completed", worker_id);
            });
        }
        drop(work_receiver);

        // Main dispatcher: receive chunks and distribute to workers
        let mut receiver = transcription_receiver;
        loop {
            let next_item = tokio::select! {
                biased;
                _ = task_cancellation.cancelled() => break,
                item = receiver.recv() => item,
            };

            match next_item {
                Ok(Some(item)) => {
                    if !dispatch_chunk(&work_sender, item, &chunks_queued, &task_cancellation).await
                    {
                        break;
                    }
                }
                Ok(None) => break,
                Err(error) => {
                    task_metrics.mark_failed();
                    error!("Failed to read transcription queue");
                    let _ = app.emit("transcription-warning", "A staged audio segment could not be read. The transcript may be incomplete.");
                    if !failure_notice.error_emitted.swap(true, Ordering::AcqRel) {
                        let _ = app.emit("transcription-error", serde_json::json!({
                            "error": error.to_string(),
                            "userMessage": "A staged audio segment could not be read. The transcript may be incomplete.",
                            "actionable": false,
                            "warningEmitted": true
                        }));
                    }
                    break;
                }
            }
        }

        // Signal that input is finished
        drop(work_sender); // Close the channel to signal workers

        let total_chunks_queued = chunks_queued.load(Ordering::SeqCst);
        info!("📭 Input finished with {} total chunks queued. Waiting for all {} workers to complete...",
              total_chunks_queued, NUM_WORKERS);

        // Emit final chunk count to frontend
        let _ = app.emit("transcription-queue-complete", serde_json::json!({
            "total_chunks": total_chunks_queued,
            "message": format!("{} chunks queued for processing - waiting for completion", total_chunks_queued)
        }));

        // Wait for all workers to complete
        let mut finished_worker_id = 0usize;
        while let Some(result) = worker_handles.join_next().await {
            if let Err(_e) = result {
                task_metrics.mark_failed();
                error!("❌ Worker panicked");
            } else {
                info!("✅ Worker {} completed successfully", finished_worker_id);
            }
            finished_worker_id += 1;
        }

        // Once all workers have joined, neither count can change.
        let final_completed = chunks_completed.load(Ordering::SeqCst);
        if task_cancellation.is_cancelled() {
            warn!("Transcription cancelled with {final_completed}/{total_chunks_queued} dispatched chunks completed");
        } else if final_completed < total_chunks_queued {
            error!("Only {final_completed}/{total_chunks_queued} dispatched chunks completed");
            let _ = app.emit(
                "transcript-chunk-loss-detected",
                serde_json::json!({
                    "chunks_queued": total_chunks_queued,
                    "chunks_completed": final_completed,
                    "chunks_lost": total_chunks_queued - final_completed,
                    "message": "Some transcript chunks may have been lost during shutdown"
                }),
            );
        }

        task_metrics.set_worker_active(false);
        let status = task_metrics.snapshot();
        let _ = app.emit(
            "transcription-complete",
            serde_json::json!({
                "cancelled": task_cancellation.is_cancelled(),
                "failed": status.failed_chunks > 0 || status.chunks_in_queue > 0,
                "failed_chunks": status.failed_chunks,
                "chunks_remaining": status.chunks_in_queue,
                "chunks_completed": status.total_chunks_completed
            }),
        );
        info!("✅ Transcription task completed - worker stopped, ready for model unload");
    });

    TranscriptionTask {
        handle,
        cancellation,
        metrics,
    }
}

#[derive(Default)]
struct SegmentFailureNotice {
    error_emitted: AtomicBool,
}

impl SegmentFailureNotice {
    fn report(&self, error: &TranscriptionError, mut emit: impl FnMut(&str, serde_json::Value)) {
        emit(
            "transcription-warning",
            serde_json::json!("A speech segment could not be transcribed."),
        );
        if !self.error_emitted.swap(true, Ordering::AcqRel) {
            emit(
                "transcription-error",
                serde_json::json!({
                    "error": error.to_string(),
                    "userMessage": format!("Transcription failed: {}", error),
                    "actionable": false,
                    "warningEmitted": true
                }),
            );
        }
    }
}

/// A live segment's result: text, confidence, partial flag, word timings and
/// a detected language.
type SegmentResult = std::result::Result<
    (
        String,
        Option<f32>,
        bool,
        Option<Vec<TranscriptWord>>,
        Option<&'static str>,
    ),
    TranscriptionError,
>;

/// Whether a segment result is worth one more attempt from the same audio.
/// Too-short audio, a missing model or an unsupported language fail the same
/// way again; an engine failure or an incomplete result may not.
fn segment_needs_retry(result: &SegmentResult) -> bool {
    match result {
        Ok((_, _, is_partial, _, _)) => *is_partial,
        Err(TranscriptionError::EngineFailed(_)) => true,
        Err(_) => false,
    }
}

/// Run a segment's transcription and, when it failed or came back incomplete,
/// once more. Returns the final result and whether a retry ran.
async fn transcribe_with_one_retry<F, Fut>(
    mut attempt: F,
    cancelled: impl Fn() -> bool,
) -> (SegmentResult, bool)
where
    F: FnMut() -> Fut,
    Fut: std::future::Future<Output = SegmentResult>,
{
    let first = attempt().await;
    if !segment_needs_retry(&first) || cancelled() {
        return (first, false);
    }
    let second = attempt().await;
    // A retry must not erase words the first attempt recognised: when the
    // retry yields no text, the incomplete first result is kept as it is.
    let has_text =
        |result: &SegmentResult| matches!(result, Ok((text, ..)) if !text.trim().is_empty());
    if has_text(&first) && !has_text(&second) {
        warn!("A speech segment's retry gave no text; its incomplete first result is kept");
        return (first, true);
    }
    if segment_needs_retry(&second) {
        warn!("A speech segment failed again on its retry");
    } else {
        info!("A speech segment succeeded on its retry");
    }
    (second, true)
}

/// Transcribe audio chunk using the appropriate provider (Whisper, Parakeet, or trait-based)
async fn transcribe_chunk_with_provider(
    engine: &TranscriptionEngine,
    chunk: &AudioChunk,
    language: Option<String>,
    capture: &crate::audio::recording_state::RecordingState,
) -> SegmentResult {
    let chunk_start_time = chunk.timestamp;
    let chunk_duration = chunk.data.len() as f64 / chunk.sample_rate as f64;
    let chunk_end_time = chunk_start_time + chunk_duration;

    // Convert to 16kHz mono for transcription
    let transcription_data = if chunk.sample_rate != 16000 {
        crate::audio::audio_processing::resample_audio(&chunk.data, chunk.sample_rate, 16000)
    } else {
        chunk.data.clone()
    };

    // Skip VAD processing here since the pipeline already extracted speech using VAD
    let speech_samples = transcription_data;

    // Check for empty samples - improved error handling
    if speech_samples.is_empty() {
        warn!("Audio chunk is empty, skipping transcription");
        return Err(TranscriptionError::AudioTooShort {
            samples: 0,
            minimum: 1600, // 100ms at 16kHz
        });
    }

    // Calculate energy for logging/monitoring only
    let energy: f32 =
        speech_samples.iter().map(|&x| x * x).sum::<f32>() / speech_samples.len() as f32;
    debug!(
        "Processing speech audio chunk {} with {} samples (energy: {:.6})",
        chunk.chunk_id,
        speech_samples.len(),
        energy
    );

    // Transcribe using the appropriate engine (with improved error handling)
    match engine {
        TranscriptionEngine::Whisper(whisper_engine) => {
            match whisper_engine
                .transcribe_live(speech_samples, language)
                .await
            {
                Ok(((text, confidence, is_partial), backend, detected)) => {
                    use crate::whisper_engine::acceleration::WhisperCompiledBackend;
                    let backend = match backend {
                        Some(WhisperCompiledBackend::Cpu)
                            if WhisperCompiledBackend::current() != WhisperCompiledBackend::Cpu =>
                        {
                            Some("CPU fallback")
                        }
                        Some(backend) => Some(backend.as_str()),
                        None => None,
                    };
                    if let Some(backend) = backend {
                        capture.observe_transcription_backend(format!("Whisper · {backend}"));
                    }
                    let cleaned_text = text.trim().to_string();
                    if cleaned_text.is_empty() {
                        return Ok((String::new(), confidence, is_partial, None, None));
                    }

                    debug!(
                        "Whisper transcription complete (confidence: {:?}, partial: {})",
                        confidence, is_partial
                    );

                    Ok((cleaned_text, confidence, is_partial, None, detected))
                }
                Err(e) => {
                    error!("Whisper transcription failed for chunk");

                    let transcription_error = TranscriptionError::EngineFailed(e.to_string());

                    Err(transcription_error)
                }
            }
        }
        TranscriptionEngine::Parakeet(parakeet_engine) => {
            match parakeet_engine
                .transcribe_audio_timestamped(speech_samples)
                .await
            {
                Ok(result) => {
                    if let Some((directml, _)) = parakeet_engine.session_status().await {
                        use crate::parakeet_engine::parakeet_engine::directml_expected;
                        let backend = if directml {
                            "DirectML + CPU"
                        } else if directml_expected() {
                            "CPU fallback"
                        } else {
                            "CPU"
                        };
                        capture.observe_transcription_backend(format!("Parakeet · {backend}"));
                    }
                    let cleaned_text = result.text.trim().to_string();
                    if cleaned_text.is_empty() {
                        return Ok((String::new(), None, false, None, None));
                    }

                    debug!("Parakeet transcription completed");

                    let word_timestamps =
                        crate::audio::common::transcript_words_from_token_timestamps(
                            &cleaned_text,
                            &result.tokens,
                            &result.timestamps,
                            chunk_start_time,
                            chunk_end_time,
                            None,
                            None,
                        );

                    Ok((cleaned_text, None, false, word_timestamps, None))
                }
                Err(e) => {
                    error!("Parakeet transcription failed for chunk");

                    let transcription_error = TranscriptionError::EngineFailed(e.to_string());

                    Err(transcription_error)
                }
            }
        }
        TranscriptionEngine::Provider(provider) => {
            // NEW: Trait-based provider (clean, unified interface)
            match provider.transcribe(speech_samples, language).await {
                Ok(result) => {
                    if let Some(backend) = provider.live_backend().await {
                        capture.observe_transcription_backend(backend);
                    }
                    let cleaned_text = result.text.trim().to_string();
                    if cleaned_text.is_empty() {
                        return Ok((
                            String::new(),
                            result.confidence,
                            result.is_partial,
                            None,
                            None,
                        ));
                    }

                    debug!(
                        "Provider result: chars={}, confidence={:?}, partial={}",
                        cleaned_text.chars().count(),
                        result.confidence,
                        result.is_partial
                    );

                    Ok((
                        cleaned_text,
                        result.confidence,
                        result.is_partial,
                        result.word_timestamps,
                        None,
                    ))
                }
                Err(e) => {
                    error!("transcription failed for chunk");

                    Err(e)
                }
            }
        }
    }
}

/// Format current timestamp (wall-clock time)
fn format_current_timestamp() -> String {
    format_timestamp_at(std::time::SystemTime::now())
}

fn format_timestamp_at(now: std::time::SystemTime) -> String {
    chrono::DateTime::<chrono::Local>::from(now)
        .format("%H:%M:%S")
        .to_string()
}

fn with_word_speaker(words: Vec<TranscriptWord>, speaker: Option<&str>) -> Vec<TranscriptWord> {
    let Some(speaker) = speaker.map(str::to_string) else {
        return words;
    };

    words
        .into_iter()
        .map(|mut word| {
            word.speaker = Some(speaker.clone());
            word
        })
        .collect()
}

/// Format recording-relative time as [MM:SS]
#[allow(dead_code)]
fn format_recording_time(seconds: f64) -> String {
    let total_seconds = seconds.floor() as u64;
    let minutes = total_seconds / 60;
    let secs = total_seconds % 60;

    format!("[{:02}:{:02}]", minutes, secs)
}

#[cfg(test)]
mod transcript_delivery_tests {
    use super::*;
    use crate::audio::RecordingManager;
    use crate::knowledge::live::LiveState;

    #[test]
    fn complete_update_is_saved_before_frontend_notification() {
        let live = Arc::new(LiveState::default());
        let startup = live.prepare(true).unwrap();
        let mut manager = RecordingManager::new();
        let sink = manager.bind_live_session(
            live,
            startup.session_id.clone(),
            startup.recording_generation,
        );
        let update = TranscriptUpdate {
            session_id: Some(startup.commit()),
            text: "Ja".into(),
            timestamp: "12:02:03".into(),
            source: "Participants".into(),
            sequence_id: 0,
            chunk_start_time: 3.0,
            is_partial: false,
            confidence: Some(0.1),
            audio_start_time: 3.0,
            audio_end_time: 4.0,
            duration: 1.0,
            word_timestamps: Some(vec![TranscriptWord {
                text: "Ja".into(),
                start: 3.1,
                end: 3.4,
                confidence: Some(0.1),
                speaker: Some("Participants".into()),
                timestamp_source: Some(crate::api::TranscriptWordTimestampSource::Estimated),
            }]),
        };

        let mut notifications = 0;
        publish_transcript_update(&sink, &update, true, |event| {
            notifications += 1;
            assert_eq!(event.session_id, update.session_id);
            let rows = manager.get_transcript_segments();
            assert_eq!(rows.len(), 1);
            assert_eq!(rows[0].confidence, Some(0.1));
            assert_eq!(rows[0].display_time, "12:02:03");
        });
        assert_eq!(notifications, 1);
        let rows = manager.library_transcripts();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "seg_0");
        assert_eq!(rows[0].text, "Ja");
        assert_eq!(rows[0].speaker.as_deref(), Some("Participants"));
        assert_eq!(rows[0].audio_start_time, Some(3.0));
        assert_eq!(rows[0].audio_end_time, Some(4.0));
        assert_eq!(rows[0].duration, Some(1.0));
        assert_eq!(rows[0].word_timestamps, update.word_timestamps);

        publish_transcript_update(&sink, &update, true, |_| {});
        assert_eq!(manager.library_transcripts().len(), 1);
    }
}

#[cfg(test)]
mod metrics_lifecycle_tests {
    use super::*;

    #[tokio::test]
    async fn cancelled_dispatch_does_not_count_an_item_waiting_for_capacity() {
        let (sender, mut receiver) = mpsc::channel(1);
        let cancellation = CancellationToken::new();
        let queued = AtomicU64::new(0);
        assert!(dispatch_chunk(&sender, 1, &queued, &cancellation).await);

        let pending = dispatch_chunk(&sender, 2, &queued, &cancellation);
        tokio::pin!(pending);
        assert!(futures_util::poll!(&mut pending).is_pending());
        cancellation.cancel();
        assert!(!pending.await);
        assert_eq!(queued.load(Ordering::SeqCst), 1);
        assert_eq!(receiver.try_recv().unwrap(), 1);
        assert!(receiver.try_recv().is_err());
        drop(receiver);
        assert!(!dispatch_chunk(&sender, 3, &queued, &CancellationToken::new()).await);
        assert_eq!(queued.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn waiting_worker_exits_on_cancel_and_drains_on_normal_channel_close() {
        let (sender, receiver) = mpsc::channel(1);
        let receiver = Mutex::new(receiver);
        let cancellation = CancellationToken::new();
        let pending = receive_work(&receiver, &cancellation);
        tokio::pin!(pending);
        assert!(futures_util::poll!(&mut pending).is_pending());
        cancellation.cancel();
        assert_eq!(pending.await, None);

        sender.send(1).await.unwrap();
        drop(sender);
        let normal_stop = CancellationToken::new();
        assert_eq!(receive_work(&receiver, &normal_stop).await, Some(1));
        assert_eq!(receive_work(&receiver, &normal_stop).await, None);
    }

    #[test]
    fn live_timestamp_uses_local_time_for_the_supplied_instant() {
        let instant = std::time::UNIX_EPOCH + std::time::Duration::from_secs(1_700_000_123);
        let expected = chrono::DateTime::<chrono::Local>::from(instant)
            .format("%H:%M:%S")
            .to_string();
        assert_eq!(format_timestamp_at(instant), expected);
    }

    fn complete(text: &str) -> SegmentResult {
        Ok((text.to_owned(), None, false, None, None))
    }

    async fn run_attempts(
        results: Vec<SegmentResult>,
        cancelled: bool,
    ) -> (SegmentResult, bool, usize) {
        let results = StdMutex::new(results.into_iter());
        let calls = AtomicU64::new(0);
        let (result, retried) = transcribe_with_one_retry(
            || {
                calls.fetch_add(1, Ordering::SeqCst);
                let next = results.lock().unwrap().next().expect("an attempt result");
                async move { next }
            },
            || cancelled,
        )
        .await;
        (result, retried, calls.load(Ordering::SeqCst) as usize)
    }

    #[tokio::test]
    async fn a_segment_that_fails_once_is_retried_and_its_text_kept() {
        let failure = || Err(TranscriptionError::EngineFailed("Synthetic failure".into()));
        let (result, retried, calls) =
            run_attempts(vec![failure(), complete("Synthetic words")], false).await;
        assert!(retried);
        assert_eq!(calls, 2);
        let (text, _, partial, _, _) = result.expect("the retry result is used");
        assert_eq!(text, "Synthetic words");
        assert!(!partial);

        // An incomplete first result is retried the same way.
        let incomplete = Ok(("Synth".to_owned(), None, true, None, None));
        let (result, retried, _) =
            run_attempts(vec![incomplete, complete("Synthetic words")], false).await;
        assert!(retried && !segment_needs_retry(&result));
    }

    #[tokio::test]
    async fn an_incomplete_result_survives_a_retry_without_text() {
        let incomplete = || -> SegmentResult { Ok(("Synth".to_owned(), None, true, None, None)) };
        for second in [
            Err(TranscriptionError::EngineFailed("Synthetic failure".into())),
            complete("  "),
        ] {
            let (result, retried, calls) = run_attempts(vec![incomplete(), second], false).await;
            assert!(retried);
            assert_eq!(calls, 2);
            let (text, _, partial, _, _) = result.expect("the first result is kept");
            assert_eq!(text, "Synth");
            assert!(partial, "the segment still counts as incomplete");
        }
    }

    #[tokio::test]
    async fn a_segment_that_fails_twice_still_counts_as_failed() {
        let failure = || Err(TranscriptionError::EngineFailed("Synthetic failure".into()));
        let (result, retried, calls) = run_attempts(vec![failure(), failure()], false).await;
        assert!(retried);
        assert_eq!(calls, 2, "only one retry");
        assert!(matches!(result, Err(TranscriptionError::EngineFailed(_))));
    }

    #[tokio::test]
    async fn successes_and_permanent_failures_are_not_retried() {
        for first in [
            complete("Synthetic words"),
            Err(TranscriptionError::ModelNotLoaded),
            Err(TranscriptionError::AudioTooShort {
                samples: 1,
                minimum: 1600,
            }),
            Err(TranscriptionError::UnsupportedLanguage("xx".into())),
        ] {
            let (_, retried, calls) = run_attempts(vec![first], false).await;
            assert!(!retried);
            assert_eq!(calls, 1);
        }
        // A stopping session does not spend time on a retry.
        let failure = Err(TranscriptionError::EngineFailed("Synthetic failure".into()));
        let (_, retried, calls) = run_attempts(vec![failure], true).await;
        assert!(!retried);
        assert_eq!(calls, 1);
    }

    #[test]
    fn repeated_segment_failures_warn_but_only_notify_once_per_session() {
        let notice = SegmentFailureNotice::default();
        let mut errors = 0;
        let mut warnings = 0;
        for _ in 0..10 {
            notice.report(
                &TranscriptionError::EngineFailed("Synthetic failure".into()),
                |event, payload| match event {
                    "transcription-warning" => {
                        warnings += 1;
                        assert!(payload.is_string());
                    }
                    "transcription-error" => {
                        errors += 1;
                        assert!(payload["userMessage"].is_string());
                        assert_eq!(payload["warningEmitted"], true);
                    }
                    _ => panic!("Unexpected event"),
                },
            );
        }
        assert_eq!(errors, 1);
        assert_eq!(warnings, 10);
        SegmentFailureNotice::default().report(
            &TranscriptionError::EngineFailed("Synthetic failure".into()),
            |event, _| {
                if event == "transcription-error" {
                    errors += 1;
                }
            },
        );
        assert_eq!(errors, 2, "A new recording gets its own notice");
    }

    #[test]
    fn completed_session_only_clears_its_own_metrics() {
        let completed = Arc::new(TranscriptionMetrics::default());
        let replacement = Arc::new(TranscriptionMetrics::default());
        let mut active = Some(replacement.clone());

        assert!(!clear_metrics_if_current(&mut active, &completed));
        assert!(active
            .as_ref()
            .is_some_and(|metrics| Arc::ptr_eq(metrics, &replacement)));
        assert!(clear_metrics_if_current(&mut active, &replacement));
        assert!(active.is_none());
    }
}
