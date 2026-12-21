// audio/recording_commands.rs
//
// Slim Tauri command layer for recording functionality.
// Delegates to transcription and recording modules for actual implementation.

use anyhow::Result;
use log::{error, info, warn};
use serde::Serialize;
use std::sync::{
    atomic::{AtomicBool, Ordering},
    Arc, Mutex,
};
use std::time::Instant;
use tauri::{AppHandle, Emitter, Manager, Runtime};

use super::transcription::engine::LiveModelFailure;
use super::{
    default_input_device,  // Get default microphone
    default_output_device, // Get default system audio
    parse_audio_device,
    DeviceEvent,
    DeviceMonitorType,
    RecordingManager,
};

// Import transcription modules
use super::transcription;
use super::{
    recording_manager::source_types,
    recording_state::{DeviceType as RecordingDeviceType, RecordingState},
    stream::AudioStreamManager,
};

pub(crate) mod floating;

// Re-export TranscriptUpdate for backward compatibility
pub use super::transcription::TranscriptUpdate;

// ============================================================================
// GLOBAL STATE
// ============================================================================

/// Process-wide recording lifecycle state. Field locks and atomic ordering are
/// independent. The stop owner serializes Stop through publication and queued-start
/// admission. Manager and reconnect ownership still follow the capture identity.
struct RecordingLifecycle {
    is_recording: AtomicBool,
    stop_owner: tokio::sync::Mutex<()>,
    is_starting: AtomicBool,
    is_stopping: AtomicBool,
    saving_recording: Mutex<Option<SavingRecording>>,
    // Advances when a recording becomes active, so a waiting Stop cannot take
    // over a replacement session.
    recording_epoch: std::sync::atomic::AtomicU64,
    live_transcription: AtomicBool,
    recording_job: Mutex<Option<Arc<tokio::sync::OwnedSemaphorePermit>>>,
    recording_manager: Mutex<Option<RecordingManager>>,
    transcription_task: Mutex<Option<transcription::TranscriptionTask>>,
    active_capture: Mutex<Option<ActiveRecording>>,
    // Read with the active capture lock for a consistent status snapshot.
    last_stop_outcome: Mutex<Option<LastStopOutcome>>,
    // Accessed under the manager lock when claiming or returning stream handles.
    // A stalled driver call retains the identity of its own capture.
    reconnect_started: Mutex<Option<(Arc<RecordingState>, Instant)>>,
    cloud_transcription_enabled: AtomicBool,
}

static RECORDING: RecordingLifecycle = RecordingLifecycle {
    is_recording: AtomicBool::new(false),
    stop_owner: tokio::sync::Mutex::const_new(()),
    is_starting: AtomicBool::new(false),
    is_stopping: AtomicBool::new(false),
    saving_recording: Mutex::new(None),
    recording_epoch: std::sync::atomic::AtomicU64::new(0),
    live_transcription: AtomicBool::new(true),
    recording_job: Mutex::new(None),
    recording_manager: Mutex::new(None),
    transcription_task: Mutex::new(None),
    active_capture: Mutex::new(None),
    last_stop_outcome: Mutex::new(None),
    reconnect_started: Mutex::new(None),
    cloud_transcription_enabled: AtomicBool::new(false),
};

#[cfg(test)]
mod stop_tests {
    use super::{acquire_stop_owner, stop_should_continue};
    #[tokio::test]
    async fn duplicate_stop_waits_without_taking_ownership_of_the_next_session() {
        let lock = tokio::sync::Mutex::new(());
        let (first, first_waited) = acquire_stop_owner(&lock).await;
        assert!(!first_waited);
        let duplicate = acquire_stop_owner(&lock);
        tokio::pin!(duplicate);
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(10), &mut duplicate)
                .await
                .is_err()
        );
        drop(first);
        assert!(duplicate.await.1, "the duplicate reports that it waited");
        assert!(!acquire_stop_owner(&lock).await.1);
    }

    #[test]
    fn stop_only_takes_over_the_same_active_epoch() {
        // Failed Start or completed Stop: nothing to take over, even without waiting.
        assert!(!stop_should_continue(false, 3, 3));
        assert!(stop_should_continue(true, 3, 3));
        assert!(!stop_should_continue(true, 3, 4));
        assert!(!stop_should_continue(false, 3, 4));
    }
    #[tokio::test]
    async fn shared_start_preparation_binds_fresh_producer_ids_and_owned_failure_cleanup() {
        use super::*;
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let _admission = crate::audio::inference::claim_job().unwrap();
        let runtime = crate::knowledge::KnowledgeState::default();
        let mut first_manager = RecordingManager::new();
        let (first_start, first_sink) =
            prepare_live_recording(&runtime, &mut first_manager, true).unwrap();
        let first = first_start.session_id.clone();
        assert_eq!(first_manager.live_session_id(), Some(first.as_str()));
        let mut update = TranscriptUpdate {
            session_id: Some(first.clone()),
            text: "Ja".into(),
            timestamp: "12:00:00".into(),
            source: "Me".into(),
            sequence_id: 1,
            chunk_start_time: 6.,
            is_partial: true,
            confidence: Some(0.01),
            audio_start_time: 6.,
            audio_end_time: 7.,
            duration: 1.,
            word_timestamps: None,
        };
        first_sink.ingest(&update, true);
        assert!(runtime.live.snapshot(&first).unwrap().segments.is_empty());
        update.is_partial = false;
        first_sink.ingest(&update, true);
        assert_eq!(
            runtime.live.snapshot(&first).unwrap().segments[0].text,
            "Ja"
        );
        let mut second_manager = RecordingManager::new();
        let (second_start, second_sink) =
            prepare_live_recording(&runtime, &mut second_manager, true).unwrap();
        let second = second_start.commit();
        assert_ne!(first, second);
        assert!(StopTarget::Session(&first).matches(&first_manager));
        assert!(!StopTarget::Session(&first).matches(&second_manager));
        assert!(!StopTarget::DetectedCall(&first).matches(&first_manager));
        first_manager.mark_detected_call(&first);
        assert!(first_manager.owns_detected_call(&first));
        assert!(
            !second_manager.owns_detected_call(&second),
            "Manual starts have no detector owner"
        );
        second_manager.mark_detected_call(&first);
        assert!(
            !second_manager.owns_detected_call(&first),
            "A late response cannot claim a replacement session"
        );
        assert!(!second_manager.owns_detected_call(&second));
        assert!(uuid::Uuid::parse_str(&second).is_ok());
        drop(first_start); // A late failed-start guard must not clear the newer session.
        first_sink.ingest(&update, true); // The old producer retains its first ID.
        assert!(runtime.live.snapshot(&second).unwrap().segments.is_empty());
        update.session_id = Some(second.clone());
        second_sink.ingest(&update, true);
        assert_eq!(
            runtime.live.snapshot(&second).unwrap().segments[0].text,
            "Ja"
        );
        assert_eq!(
            stop_live_assistance(&runtime).map(|identity| identity.session_id),
            Some(second.clone())
        );
        assert!(runtime.live.snapshot(&second).is_err());
    }

    fn generation(wire: &serde_json::Value) -> u64 {
        let decimal = wire["recording_generation"]
            .as_str()
            .expect("producer metadata must carry a decimal generation string");
        let value = decimal.parse::<u64>().expect("generation must fit u64");
        assert!(value > 0, "zero is not an admitted recording generation");
        assert_eq!(decimal, value.to_string(), "generation must be canonical");
        value
    }

    #[tokio::test]
    async fn shared_preparation_pairs_ordered_generations_with_each_live_or_audio_only_producer() {
        use super::*;
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let _admission = crate::audio::inference::claim_job().unwrap();
        let runtime = crate::knowledge::KnowledgeState::default();
        let mut previous = 0;
        for transcribes in [true, false, true] {
            let mut manager = RecordingManager::new();
            let (startup, sink) =
                prepare_live_recording(&runtime, &mut manager, transcribes).unwrap();
            let id = startup.commit();
            let canonical = serde_json::to_value(runtime.live.snapshot(&id).unwrap()).unwrap();
            let producer = serde_json::to_value(sink.snapshot().unwrap()).unwrap();
            assert_eq!(canonical["session_id"], id);
            assert_eq!(producer["session_id"], id);
            assert_eq!(producer["transcription_available"], transcribes);
            let current = generation(&canonical);
            assert!(
                current > previous,
                "native generations must order distinct recordings"
            );
            assert_eq!(
                generation(&producer),
                current,
                "the manager must retain its producer's generation"
            );
            previous = current;
        }
    }

    #[tokio::test]
    async fn captured_stop_identity_retains_its_producer_generation_after_a_new_recording_starts() {
        use super::*;
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let _admission = crate::audio::inference::claim_job().unwrap();
        let runtime = crate::knowledge::KnowledgeState::default();
        let mut first_manager = RecordingManager::new();
        let (first_start, _first_sink) =
            prepare_live_recording(&runtime, &mut first_manager, true).unwrap();
        let first = first_start.commit();
        let first_wire = serde_json::to_value(runtime.live.snapshot(&first).unwrap()).unwrap();
        let stopped = stop_live_assistance(&runtime);
        assert!(runtime.live.snapshot(&first).is_err());
        let mut next_manager = RecordingManager::new();
        let (next_start, _next_sink) =
            prepare_live_recording(&runtime, &mut next_manager, false).unwrap();
        let next = next_start.commit();
        let next_wire = serde_json::to_value(runtime.live.snapshot(&next).unwrap()).unwrap();
        // Serialize the captured shutdown result only after the replacement
        // starts, exactly when a delayed stopped event could be emitted.
        let stopped_wire = serde_json::to_value(stopped).unwrap();
        assert_eq!(
            stopped_wire["session_id"], first,
            "Stop must retain the old producer UUID"
        );
        assert_eq!(generation(&stopped_wire), generation(&first_wire));
        assert!(generation(&next_wire) > generation(&stopped_wire));
        assert_eq!(runtime.live.current_session_id(), Some(next));
    }

    #[tokio::test]
    async fn late_failed_start_cannot_retire_the_newer_producers_generation() {
        use super::*;
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let _admission = crate::audio::inference::claim_job().unwrap();
        let runtime = crate::knowledge::KnowledgeState::default();
        let mut failed_manager = RecordingManager::new();
        let (failed_start, _failed_sink) =
            prepare_live_recording(&runtime, &mut failed_manager, true).unwrap();
        let failed = failed_start.session_id.clone();
        let failed_wire = serde_json::to_value(runtime.live.snapshot(&failed).unwrap()).unwrap();
        let mut current_manager = RecordingManager::new();
        let (current_start, _current_sink) =
            prepare_live_recording(&runtime, &mut current_manager, true).unwrap();
        let current = current_start.commit();
        let before = serde_json::to_value(runtime.live.snapshot(&current).unwrap()).unwrap();
        drop(failed_start);
        let after = serde_json::to_value(runtime.live.snapshot(&current).unwrap()).unwrap();
        assert_eq!(after["session_id"], current);
        assert_eq!(
            generation(&after),
            generation(&before),
            "failed startup cleanup is producer-owned"
        );
        assert!(generation(&after) > generation(&failed_wire));
        assert_eq!(runtime.live.current_session_id(), Some(current));
    }

    #[tokio::test]
    async fn canonical_reload_metadata_reports_the_same_bound_producer_identity_and_generation() {
        use super::*;
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let _admission = crate::audio::inference::claim_job().unwrap();
        // Restore all process globals even when an expected RED assertion panics.
        struct Restore {
            manager: Option<RecordingManager>,
            active: Option<ActiveRecording>,
            recording: bool,
        }
        impl Drop for Restore {
            fn drop(&mut self) {
                *RECORDING
                    .recording_manager
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = self.manager.take();
                *RECORDING
                    .active_capture
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = self.active.take();
                RECORDING
                    .is_recording
                    .store(self.recording, Ordering::SeqCst);
            }
        }
        let restore = Restore {
            manager: RECORDING
                .recording_manager
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take(),
            active: RECORDING
                .active_capture
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .take(),
            recording: RECORDING.is_recording.swap(true, Ordering::SeqCst),
        };
        let runtime = crate::knowledge::KnowledgeState::default();
        let mut manager = RecordingManager::new();
        let (startup, sink) = prepare_live_recording(&runtime, &mut manager, true).unwrap();
        let id = startup.commit();
        let snapshot = serde_json::to_value(runtime.live.snapshot(&id).unwrap()).unwrap();
        *RECORDING
            .recording_manager
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(manager);
        let _ = publish_active_recording(&sink, Some("Pre-start title".into()));
        assert_eq!(
            get_recording_meeting_name().await.unwrap().as_deref(),
            Some("Pre-start title")
        );
        let metadata = get_recording_state().await;
        assert_eq!(
            metadata["session_id"], id,
            "reload must bind the actual recording UUID"
        );
        assert_eq!(generation(&metadata), generation(&snapshot));
        assert_eq!(metadata["is_recording"], true);
        drop(restore);
    }
}
#[cfg(test)]
#[tokio::test]
async fn claiming_and_releasing_starting_state_wakes_the_tray() {
    let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
    let wake = crate::tray::lifecycle_notify_for_test();
    // Drain a notification stored by an earlier test.
    let _ = tokio::time::timeout(std::time::Duration::ZERO, wake.notified()).await;
    let changed = wake.notified();
    tokio::pin!(changed);
    assert!(!changed.as_mut().enable());
    let starting = StartingState::claim().unwrap();
    assert!(is_starting());
    tokio::time::timeout(std::time::Duration::from_millis(250), changed)
        .await
        .unwrap();

    let changed = wake.notified();
    tokio::pin!(changed);
    assert!(!changed.as_mut().enable());
    drop(starting);
    assert!(!is_starting());
    tokio::time::timeout(std::time::Duration::from_millis(250), changed)
        .await
        .unwrap();
}

// A Stop arriving before activation belongs to this attempt, even if it fails
// and a replacement starts before the waiter is scheduled again.
#[derive(Default)]
struct StartAttempt {
    capture: Arc<RecordingState>,
    changed: tokio::sync::Notify,
    settled_epoch: Mutex<Option<u64>>,
}

impl StartAttempt {
    fn request_stop(&self) {
        self.capture.stop_startup();
        self.changed.notify_waiters();
    }

    async fn settled(&self) -> u64 {
        loop {
            let changed = self.changed.notified();
            if let Some(epoch) = *self.settled_epoch.lock().unwrap_or_else(|e| e.into_inner()) {
                return epoch;
            }
            changed.await;
        }
    }

    async fn stop_requested(&self) {
        let changed = self.changed.notified();
        if !self.capture.startup_stopped() {
            changed.await;
        }
    }
}

static START_ATTEMPT: Mutex<Option<Arc<StartAttempt>>> = Mutex::new(None);
struct StartingState(Arc<StartAttempt>);
pub(crate) fn startup_stopping() -> bool {
    START_ATTEMPT
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .is_some_and(|attempt| attempt.capture.startup_stopped())
}

impl StartingState {
    fn finish(self, result: Result<String, String>) -> Result<String, String> {
        let attempt = self.0.clone();
        // Stop records its intent under the same lock Drop uses to retire this
        // attempt. Even a concurrent driver error must not rearm call detection.
        drop(self);
        if attempt.capture.startup_stopped() {
            return Err(if result.is_ok() {
                crate::start_request::STOPPING
            } else {
                crate::start_request::CANCELLED
            }
            .into());
        }
        result
    }

    fn claim() -> Result<Self, String> {
        let mut slot = START_ATTEMPT.lock().unwrap_or_else(|e| e.into_inner());
        if capture_active() || slot.is_some() {
            return Err("Recording already in progress".into());
        }
        RECORDING.is_starting.store(true, Ordering::Release);
        let guard = Self(Arc::default());
        *slot = Some(guard.0.clone());
        drop(slot);
        if crate::exit_guard::exit_in_progress() {
            return Err("The app is closing.".into());
        }
        #[cfg(windows)]
        crate::windows_lifecycle::begin_start()?;
        crate::tray::wake_lifecycle();
        Ok(guard)
    }
}
impl Drop for StartingState {
    fn drop(&mut self) {
        let mut slot = START_ATTEMPT.lock().unwrap_or_else(|e| e.into_inner());
        *self
            .0
            .settled_epoch
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(recording_epoch());
        *slot = None;
        RECORDING.is_starting.store(false, Ordering::Release);
        drop(slot);
        self.0.changed.notify_waiters();
        #[cfg(windows)]
        crate::windows_lifecycle::start_settled();
        crate::tray::wake_lifecycle();
    }
}

pub(crate) fn is_stopping() -> bool {
    RECORDING.is_stopping.load(Ordering::Acquire)
}
pub(crate) fn capture_active() -> bool {
    RECORDING.is_recording.load(Ordering::Acquire) || is_stopping()
}

pub(crate) fn is_starting() -> bool {
    RECORDING.is_starting.load(Ordering::Acquire)
}

#[cfg(windows)]
pub(super) fn audio_signal_check_blocked() -> bool {
    is_starting()
        || capture_active()
        || RECORDING
            .saving_recording
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some()
}

pub(crate) fn calendar_recording_id(session_id: &str) -> Result<String, String> {
    if is_stopping() || !RECORDING.is_recording.load(Ordering::Acquire) {
        return Err("This recording has stopped.".into());
    }
    RECORDING
        .active_capture
        .lock()
        .ok()
        .and_then(|active| {
            active
                .as_ref()
                .filter(|active| active.sink.session_id == session_id)
                .and_then(|active| active.recording_id.clone())
        })
        .ok_or_else(|| "This recording is unavailable.".into())
}

struct StopState;
// The Stop owner opens admission after it has validated the session and closes
// it under the same lock when the save commits or the Stop unwinds.
struct SavingRecording {
    active_seconds: f64,
    progress: u8,
    message: &'static str,
    estimated_seconds_remaining: Option<f64>,
    session_id: Option<String>,
    start_requested: Option<Instant>,
}

impl SavingRecording {
    fn update(
        &mut self,
        want_recording: Option<bool>,
        session_id: Option<&str>,
        now: Instant,
    ) -> bool {
        if session_id.is_some() && self.session_id.as_deref() != session_id {
            return false;
        }
        match want_recording {
            Some(true) => self.start_requested = Some(now),
            Some(false) => self.start_requested = None,
            None => {}
        }
        true
    }
}

pub(crate) fn set_start_after_save(want_recording: Option<bool>, session_id: Option<&str>) -> bool {
    let mut saving = RECORDING
        .saving_recording
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    saving
        .as_mut()
        .is_some_and(|owner| owner.update(want_recording, session_id, Instant::now()))
}

#[tauri::command]
pub fn queue_recording_after_save(session_id: String, enabled: bool) -> bool {
    set_start_after_save(Some(enabled), Some(&session_id))
}

pub(crate) fn same_recording_epoch(epoch: u64) -> bool {
    recording_epoch() == epoch
}

pub(crate) fn recording_epoch() -> u64 {
    RECORDING.recording_epoch.load(Ordering::Acquire)
}

#[cfg(test)]
mod save_intent_tests {
    use super::*;

    #[test]
    fn edited_titles_are_trimmed_and_limited_to_one_line() {
        assert_eq!(
            validate_recording_title("  Planung 📝  ").unwrap(),
            "Planung 📝"
        );
        assert!(validate_recording_title("   ").is_err());
        assert!(validate_recording_title("Two\nlines").is_err());
        assert!(validate_recording_title(&"ä".repeat(161)).is_err());
    }

    #[test]
    fn explicit_requests_coalesce_for_one_save_and_can_be_canceled() {
        let now = Instant::now();
        let mut saving = SavingRecording {
            session_id: Some("current".into()),
            active_seconds: 12.0,
            progress: 20,
            message: "Stopping audio capture…",
            estimated_seconds_remaining: None,
            start_requested: None,
        };
        assert!(!saving.update(Some(true), Some("old"), now));
        assert!(saving.update(None, None, now)); // shortcut toggle
        assert!(saving.start_requested.is_none());
        assert!(saving.update(Some(true), Some("current"), now));
        assert!(saving.update(Some(true), None, now)); // a second explicit CLI start
        assert_eq!(saving.start_requested, Some(now));
        assert!(!saving.update(Some(false), Some("old"), now));
        assert_eq!(saving.start_requested, Some(now));
        assert!(saving.update(Some(false), Some("current"), now));
        assert!(saving.start_requested.is_none());
    }
}

impl StopState {
    fn report<R: Runtime>(
        &self,
        app: &AppHandle<R>,
        identity: &Option<crate::knowledge::live::RecordingIdentity>,
        stage: &str,
        progress: u8,
        message: &'static str,
    ) {
        if let Some(owner) = RECORDING
            .saving_recording
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_mut()
        {
            owner.progress = progress;
            owner.message = message;
            owner.estimated_seconds_remaining = None;
        }
        let _ = app.emit(
            "recording-shutdown-progress",
            serde_json::json!({
                "stage": stage, "identity": identity, "message": message, "progress": progress
            }),
        );
    }

    fn close(&self) -> Option<Instant> {
        let mut saving = RECORDING
            .saving_recording
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        RECORDING.is_stopping.store(false, Ordering::Release);
        saving.take().and_then(|owner| owner.start_requested)
    }
}
impl Drop for StopState {
    fn drop(&mut self) {
        self.close();
    }
}

/// Takes the stop owner lock. The flag is true when another Stop held it first
/// and this one waited for it.
async fn acquire_stop_owner(
    lock: &tokio::sync::Mutex<()>,
) -> (tokio::sync::MutexGuard<'_, ()>, bool) {
    match lock.try_lock() {
        Ok(owner) => (owner, false),
        Err(_) => (lock.lock().await, true),
    }
}

/// Activation publishes the epoch before the active flag. Read active first
/// even for uncontended Stops, so a failed start cannot admit a replacement.
fn stop_should_continue(recording_now: bool, epoch_at_request: u64, epoch_now: u64) -> bool {
    recording_now && epoch_at_request == epoch_now
}
pub(crate) fn active_bookmark_session() -> Option<String> {
    let guard = RECORDING.active_capture.lock().ok()?;
    let active = guard
        .as_ref()
        .filter(|active| active.sink.capture.is_recording() && !is_stopping())?;
    Some(active.sink.session_id.clone())
}

/// Snapshot the requested session's durable ID, folder and pause-adjusted time
/// without disk work. The UI session ID prevents a stale request from writing
/// into a later recording.
pub(crate) fn bookmark_position(session_id: &str) -> Result<(String, String, f64), String> {
    let guard = RECORDING
        .active_capture
        .lock()
        .map_err(|_| "Recording state unavailable.")?;
    let active = guard
        .as_ref()
        .filter(|active| {
            active.sink.capture.is_recording()
                && !is_stopping()
                && active.sink.session_id == session_id
        })
        .ok_or("This recording has ended.")?;
    let recording_id = active
        .recording_id
        .clone()
        .ok_or("Recording identity is unavailable.")?;
    let folder = active
        .folder
        .as_ref()
        .ok_or("Recording folder is not ready.")?;
    let seconds = active
        .sink
        .capture
        .get_active_recording_duration()
        .ok_or("Recording time is unavailable.")?;
    Ok((recording_id, folder.to_string_lossy().into_owned(), seconds))
}
type ModelValidation = tokio::task::JoinHandle<Result<(), LiveModelFailure>>;

/// How long a start waits for the model check before it opens the streams. A
/// missing model fails within this time; a model that has to be loaded does not.
const EARLY_MODEL_VALIDATION_WAIT: std::time::Duration = std::time::Duration::from_millis(250);

/// Starts checking and loading the speech model. Loading takes seconds, and
/// audio spoken meanwhile used to be lost because capture began only
/// afterwards. The check now runs beside the stream start. `Ok(None)` means
/// the model is ready or not needed; `Ok(Some(_))` is a load still in
/// progress, to be awaited with `finish_model_validation` once the streams
/// are open; `Err` is a failure found before the microphone was opened.
async fn begin_model_validation<R: Runtime>(
    app: &AppHandle<R>,
    transcribes: bool,
    job: Arc<tokio::sync::OwnedSemaphorePermit>,
    lifecycle: Arc<tokio::sync::OwnedMutexGuard<()>>,
) -> Result<Option<ModelValidation>, LiveModelFailure> {
    if !transcribes {
        return Ok(None);
    }
    let task_app = app.clone();
    let mut task = tokio::spawn(async move {
        // A timeout or stream-start failure detaches the loader. Keep
        // both permits until the actual load has returned.
        let _ownership = (job, lifecycle);
        transcription::validate_transcription_model_ready(&task_app).await
    });
    match tokio::time::timeout(EARLY_MODEL_VALIDATION_WAIT, &mut task).await {
        Ok(finished) => finished
            .map_err(|_| LiveModelFailure::LoadFailed)?
            .map(|()| None),
        Err(_) => Ok(Some(task)),
    }
}

async fn finish_model_validation(
    pending: Option<ModelValidation>,
    attempt: &StartAttempt,
    saves_audio: bool,
    manager: &mut RecordingManager,
) -> Result<(), LiveModelFailure> {
    let Some(mut task) = pending else {
        return Ok(());
    };
    tokio::select! {
        biased;
        finished = &mut task => finished.map_err(|_| LiveModelFailure::LoadFailed)?,
        _ = attempt.stop_requested() => {
            if saves_audio {
                return Err(LiveModelFailure::LoadFailed);
            }
            // Admission is already closed. Release the devices during the grace
            // period; the normal Stop owner will drain only the captured prefix.
            let mut streams = manager.take_streams();
            let release = tokio::task::spawn_blocking(move || streams.stop_streams());
            let (released, model) = tokio::join!(
                tokio::time::timeout(std::time::Duration::from_secs(5), release),
                tokio::time::timeout(std::time::Duration::from_secs(60), task),
            );
            if !matches!(released, Ok(Ok(Ok(())))) {
                warn!("An audio device did not release cleanly during startup");
            }
            model
                .map_err(|_| LiveModelFailure::LoadFailed)?
                .map_err(|_| LiveModelFailure::LoadFailed)?
        }
    }
}

#[cfg(test)]
#[tokio::test]
async fn stop_during_model_load_waits_for_settlement_not_the_loader() {
    let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
    let starting = StartingState::claim().unwrap();
    let attempt = starting.0.clone();
    let mut manager = RecordingManager::with_state(attempt.capture.clone());
    manager.get_state().start_recording().unwrap();
    let waiter = attempt.clone();
    let stop = tokio::spawn(async move {
        waiter.request_stop();
        waiter.settled().await
    });
    let (release, held) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        held.await.unwrap();
        Ok(())
    });
    let result = tokio::time::timeout(
        std::time::Duration::from_secs(1),
        finish_model_validation(Some(task), &attempt, true, &mut manager),
    )
    .await
    .unwrap();
    assert!(result.is_err());
    assert!(!stop.is_finished());
    assert_eq!(
        starting.finish(Ok("prefix".into())).unwrap_err(),
        crate::start_request::STOPPING
    );
    assert_eq!(stop.await.unwrap(), recording_epoch());
    release.send(()).unwrap();
}

#[cfg(test)]
#[tokio::test]
async fn startup_stop_blocks_device_open_and_freezes_transcript_only_capture() {
    let early = StartAttempt::default();
    let mut manager = RecordingManager::with_state(early.capture.clone());
    early.request_stop();
    let mut stop = Box::pin(early.settled());
    assert!(futures_util::poll!(&mut stop).is_pending());
    assert!(manager
        .start_recording(None, None, true)
        .await
        .err()
        .unwrap()
        .to_string()
        .contains("cancelled"));
    assert!(manager.get_meeting_folder().is_none());

    let attempt = StartAttempt::default();
    let mut manager = RecordingManager::with_state(attempt.capture.clone());
    let state = manager.get_state().clone();
    state.start_recording().unwrap();
    assert!(state.admit_capture(Instant::now(), 480, 48_000).is_some());
    let (release, held) = tokio::sync::oneshot::channel();
    let task = tokio::spawn(async move {
        held.await.unwrap();
        Ok(())
    });
    attempt.request_stop();
    let mut stop = Box::pin(attempt.settled());
    assert!(futures_util::poll!(&mut stop).is_pending());
    let mut validation = Box::pin(finish_model_validation(
        Some(task),
        &attempt,
        false,
        &mut manager,
    ));
    assert!(futures_util::poll!(&mut validation).is_pending());
    assert!(state.admit_capture(Instant::now(), 480, 48_000).is_none());
    assert!(!capture_halted_during_start(&state));
    release.send(()).unwrap();
    assert!(validation.await.is_ok());
}

const CAPTURE_HALTED_DURING_START: &str =
    "Recording could not start because audio capture stopped. Check your microphone and try again.";

/// True when capture stopped itself after the streams opened: a fatal error, or
/// a burst of recoverable ones. The capture state is marked recording by a
/// successful `start_recording`, so a cleared flag means it was halted since.
fn capture_halted_during_start(state: &super::recording_state::RecordingState) -> bool {
    state.has_fatal_error() || !state.is_recording()
}

fn report_model_validation_failure<R: Runtime>(app: &AppHandle<R>, failure: LiveModelFailure) {
    error!("Live model validation failed: {failure:?}");
    let _ = app.emit("live-model-start-failed", failure);
}

/// Once capture is running, a late recognition failure can switch this
/// session to audio-only without reopening its devices or losing the prefix.
async fn finish_recording_start<R: Runtime>(
    app: &AppHandle<R>,
    manager: &mut RecordingManager,
    pending: Option<ModelValidation>,
    attempt: &StartAttempt,
    mode: super::recording_mode::RecordingMode,
    auto_save: bool,
) -> Result<super::recording_mode::RecordingMode, String> {
    let saves_audio = mode.saves_audio(auto_save);
    let validation = finish_model_validation(pending, attempt, saves_audio, manager).await;
    if capture_halted_during_start(manager.get_state()) {
        manager.abort_start(saves_audio).await;
        return Err(CAPTURE_HALTED_DURING_START.to_string());
    }
    if let Err(error) = validation {
        if saves_audio {
            manager.continue_audio_only();
            return Ok(super::recording_mode::RecordingMode::AudioOnly);
        }
        manager.abort_start(false).await;
        if attempt.capture.startup_stopped() {
            let _ = app.emit(
                "recording-start-feedback",
                "Recording stopped before speech recognition was ready. No transcript or audio was saved.",
            );
        } else {
            report_model_validation_failure(app, error);
        }
        return Err(error.code());
    }
    Ok(mode)
}

/// Bind the final mode to the new producer before it emits any transcript.
fn prepare_live_recording(
    runtime: &crate::knowledge::KnowledgeState,
    manager: &mut RecordingManager,
    transcribes: bool,
) -> Result<
    (
        crate::knowledge::live::LiveStartup,
        super::recording_manager::LiveTranscriptSink,
    ),
    String,
> {
    let startup = runtime.live.prepare(transcribes)?;
    let sink = manager.bind_live_session(
        runtime.live.clone(),
        startup.session_id.clone(),
        startup.recording_generation,
    );
    Ok((startup, sink))
}
pub(crate) fn live_snapshot() -> Result<crate::knowledge::live::LiveSnapshot, String> {
    if is_stopping() {
        return Err("This recording session is stopping".into());
    }
    let sink = RECORDING
        .active_capture
        .lock()
        .map_err(|_| "Recording state unavailable")?
        .as_ref()
        .map(|active| &active.sink)
        .filter(|sink| sink.capture.is_recording())
        .cloned()
        .ok_or("No active recording")?;
    sink.snapshot()
}
/// Stop never waits for provider/configuration/index locks or assistance cleanup.
pub(crate) fn stop_live_assistance(
    runtime: &crate::knowledge::KnowledgeState,
) -> Option<crate::knowledge::live::RecordingIdentity> {
    // Capture the same producer's pair atomically before clearing its memory;
    // delayed event emission must never consult a newer global identity.
    runtime.live.stop()
}

fn store_recording_manager(manager: RecordingManager) {
    *RECORDING
        .recording_manager
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(manager);
}

fn take_recording_for_stop() -> Option<RecordingManager> {
    RECORDING
        .recording_manager
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take()
}

/// Publish the active state and worker together so Stop cannot miss the task.
fn activate_recording<R: Runtime>(
    app: &AppHandle<R>,
    transcribes: bool,
    auto_open_floating_controls: bool,
    receiver: transcription::queue::TranscriptionQueueReceiver,
    sink: super::recording_manager::LiveTranscriptSink,
    recording_name: Option<String>,
) {
    let controls_session = (auto_open_floating_controls && !sink.capture.startup_stopped())
        .then(|| sink.session_id.clone());
    let folder = publish_active_recording(&sink, recording_name);
    start_health_watch(sink.session_id.clone(), folder, transcribes);
    RECORDING
        .live_transcription
        .store(transcribes, Ordering::SeqCst);
    let mut task = RECORDING
        .transcription_task
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    RECORDING.recording_epoch.fetch_add(1, Ordering::AcqRel);
    RECORDING.is_recording.store(true, Ordering::SeqCst);
    if transcribes {
        sink.conversation
            .clone()
            .watch(app.clone(), sink.capture.clone());
    }
    *task =
        transcribes.then(|| transcription::start_transcription_task(app.clone(), receiver, sink));
    drop(task);
    if let Some(id) = controls_session {
        floating::open_on_start(app.clone(), id);
    }
    crate::teams_detection::monitor::capture_started(app);
    crate::teams_detection::monitor::join::cancel_pending(app);
}

struct ActiveRecording {
    sink: super::recording_manager::LiveTranscriptSink,
    recording_id: Option<String>,
    folder: Option<std::path::PathBuf>,
    default_meeting_name: Option<String>,
    meeting_name: Option<String>,
}

#[derive(Serialize)]
struct LastStopOutcome {
    library_save_failed: bool,
    message: &'static str,
}

// Read and written while RECORDING.active_capture is locked so the idle snapshot
// includes the outcome of the session that just stopped.
pub(crate) fn active_capture(
    session_id: &str,
) -> Option<Arc<super::recording_state::RecordingState>> {
    RECORDING
        .active_capture
        .lock()
        .ok()?
        .as_ref()
        .map(|active| &active.sink)
        .filter(|sink| sink.session_id == session_id)
        .map(|sink| sink.capture.clone())
}

#[derive(Serialize)]
pub(crate) struct CaptureSnapshot {
    #[serde(flatten)]
    health: super::recording_state::CaptureHealth,
    disconnected_devices: Vec<DisconnectedDeviceInfo>,
    reconnecting: bool,
    capture_incomplete: bool,
    transcription: Option<transcription::queue::TranscriptionMetricsSnapshot>,
}

fn capture_snapshot(session_id: &str) -> Option<CaptureSnapshot> {
    let active = RECORDING.active_capture.lock().ok()?;
    let state = &active
        .as_ref()
        .map(|active| &active.sink)
        .filter(|sink| sink.session_id == session_id)?
        .capture;
    let mut health = state.health.lock().ok()?.clone();
    let check_age = reconnect_age(state);
    if check_age.is_some_and(|age| age >= RECONNECT_TIMEOUT) && !is_stopping() {
        health.warnings.push("The audio device is not responding. Check its connection. You can still stop and save the recording.".into());
    }
    Some(CaptureSnapshot {
        health,
        disconnected_devices: disconnected_devices(state),
        reconnecting: check_age.is_some_and(|age| age >= std::time::Duration::from_secs(1))
            && !is_stopping(),
        capture_incomplete: state.capture_incomplete(),
        transcription: transcription::current_transcription_metrics(),
    })
}

#[tauri::command]
pub(crate) fn get_live_conversation_metrics(
    session_id: String,
) -> Option<super::live_conversation::Readout> {
    let active = RECORDING.active_capture.lock().ok()?;
    let sink = &active.as_ref()?.sink;
    if sink.session_id != session_id || !sink.capture.is_recording() {
        return None;
    }
    sink.conversation.read()
}

#[tauri::command]
pub(crate) fn get_recording_health(session_id: String) -> Option<CaptureSnapshot> {
    capture_snapshot(&session_id)
}

fn publish_active_recording(
    sink: &super::recording_manager::LiveTranscriptSink,
    recording_name: Option<String>,
) -> Option<std::path::PathBuf> {
    let active = {
        let manager = RECORDING
            .recording_manager
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let manager = manager
            .as_ref()
            .expect("recording manager stored before activation");
        ActiveRecording {
            sink: sink.clone(),
            folder: manager.get_meeting_folder(),
            default_meeting_name: manager.get_meeting_name(),
            meeting_name: recording_name,
            recording_id: manager.recording_id().map(str::to_owned),
        }
    };
    let folder = active.folder.clone();
    let mut capture = RECORDING
        .active_capture
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    RECORDING
        .last_stop_outcome
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    *capture = Some(active);
    folder
}

/// Applies one monitor event to the recording. A key left in `available` is
/// reconnected on this pass instead of waiting for its backoff.
fn apply_device_event(
    manager: &mut RecordingManager,
    event: DeviceEvent,
    available: &mut std::collections::HashSet<(String, DeviceMonitorType)>,
) {
    match event {
        DeviceEvent::DeviceDisconnected {
            device_name,
            device_type,
        } => {
            available.remove(&(device_name.clone(), device_type));
            manager.handle_device_disconnect_event(device_name, device_type);
        }
        DeviceEvent::DeviceReconnected {
            device_name,
            device_type,
        } => {
            available.insert((device_name, device_type));
        }
        DeviceEvent::DefaultDeviceChanged {
            device_name,
            device_type,
        } => {
            // Close the old default through the reconnect path: the switch is
            // a gap in the capture, and the new default is reopened at once.
            manager.handle_device_disconnect_event(device_name.clone(), device_type);
            available.insert((device_name, device_type));
        }
        DeviceEvent::DeviceListChanged => {}
    }
}

fn start_health_watch(session_id: String, folder: Option<std::path::PathBuf>, live: bool) {
    let disk_session = session_id.clone();
    tokio::spawn(async move {
        let scratch = live.then(transcription::queue::transcription_spool_root);
        let capacity = |path: Option<std::path::PathBuf>| async move {
            match path {
                Some(path) => super::disk_space::free_space_bounded(&path).await,
                None => None,
            }
        };
        while active_capture(&disk_session).is_some() {
            let (destination, scratch) =
                tokio::join!(capacity(folder.clone()), capacity(scratch.clone()));
            {
                let Some(state) = active_capture(&disk_session) else {
                    break;
                };
                let mut health = state.health.lock().unwrap_or_else(|e| e.into_inner());
                health.destination_free_bytes = destination;
                health.scratch_free_bytes = scratch;
            }
            tokio::time::sleep(super::disk_space::CHECK_INTERVAL).await;
        }
    });
    tokio::spawn(async move {
        let mut schedules = std::collections::HashMap::new();
        while let Some(state) = active_capture(&session_id) {
            tokio::time::sleep(std::time::Duration::from_secs(1)).await;
            if is_stopping() || !state.is_recording() {
                continue;
            }
            let available = {
                let mut guard = RECORDING
                    .recording_manager
                    .lock()
                    .unwrap_or_else(|e| e.into_inner());
                let Some(manager) = guard
                    .as_mut()
                    .filter(|m| m.live_session_id() == Some(session_id.as_str()))
                else {
                    continue;
                };
                let mut available = std::collections::HashSet::new();
                while let Some(event) = manager.poll_device_events() {
                    apply_device_event(manager, event, &mut available);
                }
                available
            };
            use super::recording_state::DeviceType;
            let missing: Vec<_> = state
                .disconnected_devices()
                .into_iter()
                .map(|(device, source)| {
                    let kind = match source {
                        DeviceType::Microphone => DeviceMonitorType::Microphone,
                        DeviceType::System => DeviceMonitorType::SystemAudio,
                    };
                    (device.name.clone(), kind)
                })
                .collect();
            schedules.retain(|key, _| missing.contains(key));
            for key in missing {
                let now = Instant::now();
                let schedule = schedules
                    .entry(key.clone())
                    .or_insert_with(|| ReconnectBackoff::new(now));
                if available.contains(&key) || now >= schedule.next_check {
                    let (name, kind) = &key;
                    let result = reconnect_device(name.clone(), *kind, session_id.clone()).await;
                    if result.is_ok_and(|result| result.reconnected) {
                        schedules.remove(&key);
                    } else {
                        schedule.retry_later(Instant::now());
                    }
                }
            }
        }
    });
}

// ============================================================================
// PUBLIC TYPES
// ============================================================================

#[derive(Debug, Serialize, Clone)]
pub struct TranscriptionStatus {
    pub chunks_in_queue: usize,
    pub is_processing: bool,
    pub last_activity_ms: u64,
    pub queued_audio_seconds: f64,
    pub processing_realtime_factor: Option<f64>,
    pub estimated_seconds_remaining: Option<f64>,
    pub spool_bytes: u64,
    pub total_chunks_queued: u64,
    pub total_chunks_completed: u64,
}

// ============================================================================
// RECORDING COMMANDS
// ============================================================================

/// Without the meeting database nothing may start a recording: the app is only
/// waiting for its startup error dialog to be closed.
pub(crate) fn start_allowed() -> Result<(), String> {
    if crate::database::setup::startup_failed() {
        return Err(
            "ClawScribe cannot record because its meeting database could not be opened.".into(),
        );
    }
    Ok(())
}

/// Start recording with default devices
pub async fn start_recording<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    start_recording_with_meeting_name(app, None).await.map(drop)
}

/// Start recording with default devices and optional meeting name
pub async fn start_recording_with_meeting_name<R: Runtime>(
    app: AppHandle<R>,
    meeting_name: Option<String>,
) -> Result<String, String> {
    start_allowed()?;
    let starting = StartingState::claim()?;
    let result = start_default(app, meeting_name, &starting.0).await;
    starting.finish(result)
}

async fn start_default<R: Runtime>(
    app: AppHandle<R>,
    meeting_name: Option<String>,
    attempt: &StartAttempt,
) -> Result<String, String> {
    let start_timer = Instant::now();
    info!("Starting recording with default devices");

    let mode = super::recording_mode::load(&app)?;
    // A recording pre-empts a local summary or a cancellable batch job
    // (retranscription, import, speaker detection, PC test). A running
    // recording holds an unregistered permit and is never pre-empted.
    let job = super::inference::claim_job_for_recording(
        &app,
        "Local summary stopped because a recording started. Generate it again afterwards.",
    )
    .await?;
    attempt.capture.check_startup().map_err(|e| e.to_string())?;
    let _ = crate::summary::summary_engine::force_shutdown_sidecar().await;
    let job = Arc::new(job);
    let engine_lifecycle_guard = Arc::new(super::common::acquire_engine_lifecycle_lock().await);
    attempt.capture.check_startup().map_err(|e| e.to_string())?;

    // Check if already recording
    let current_recording_state = RECORDING.is_recording.load(Ordering::SeqCst);
    info!(
        "🔍 RECORDING.is_recording state check: {}",
        current_recording_state
    );
    if current_recording_state {
        return Err("Recording already in progress".to_string());
    }

    // Loading the speech model takes seconds, so it runs while the streams
    // open. A missing model is still reported before the microphone opens.
    info!("🔍 Validating transcription model availability before starting recording...");
    let model_validation = match begin_model_validation(
        &app,
        mode.transcribes(),
        job.clone(),
        engine_lifecycle_guard.clone(),
    )
    .await
    {
        Ok(pending) => pending,
        Err(validation_error) => {
            if !attempt.capture.startup_stopped() {
                report_model_validation_failure(&app, validation_error);
            }
            return Err(validation_error.code());
        }
    };

    // Async-first approach - no more blocking operations!
    info!("🚀 Starting async recording initialization");

    // Create new recording manager
    let mut manager = RecordingManager::with_state(attempt.capture.clone());
    manager.set_mode(mode);

    // Load recording preferences to get save path, auto_save, and device preferences.
    let preferences = super::recording_preferences::load_recording_preferences(&app)
        .await
        .map_err(|_| "recording_device_preferences_unavailable")?;
    let auto_save = preferences.auto_save;
    let preferred_mic_name = preferences.preferred_mic_device;
    let preferred_system_name = preferences.preferred_system_device;
    let save_folder = preferences.save_folder;

    // Refuse before opening any device when a minimum meeting cannot fit.
    if mode.saves_audio(auto_save) {
        super::disk_space::ensure_space_to_record(&save_folder).await?;
    }

    let microphone_device = Some(Arc::new(match preferred_mic_name {
        Some(name) => {
            parse_audio_device(&name).map_err(|_| "Select a valid microphone in Settings.")?
        }
        None => default_input_device().map_err(|_| "No default microphone is available.")?,
    }));
    // Windows only: a default-output change there is observable from the
    // device list, and the loopback capture can reopen on the new default.
    manager.set_follow_default_output(cfg!(windows) && preferred_system_name.is_none());
    let system_device = match preferred_system_name {
        Some(name) => Some(
            parse_audio_device(&name)
                .map_err(|_| "Select a valid system audio device in Settings.")?,
        ),
        None => default_output_device().ok(),
    }
    .map(Arc::new);

    // Always ensure a meeting name is set so incremental saver initializes
    let effective_meeting_name = meeting_name.clone().unwrap_or_else(|| {
        // Example: Meeting 2025-10-03_08-25-23
        let now = chrono::Local::now();
        format!("Meeting {}", now.format("%Y-%m-%d_%H-%M-%S"))
    });
    manager.set_meeting_name(Some(effective_meeting_name));
    manager.set_recordings_folder(save_folder);

    // Record which transcription engine + model this session uses.
    let (tp, tm, source_language) = if mode.transcribes() {
        resolve_transcription_info(&app).await
    } else {
        (None, None, None)
    };
    // Provider-specific live VAD cap: Nemotron is slower per segment, so cap its
    // live segments shorter to reduce perceived latency; others keep the default.
    crate::audio::pipeline::set_live_max_segment_ms_for_provider(tp.as_deref().unwrap_or(""));
    manager.set_transcription_info(tp, tm, source_language);

    // Set up error callback
    let app_for_error = app.clone();
    manager.set_error_callback(move |error| {
        let _ = app_for_error.emit("recording-error", error.user_message());
    });

    // Surface actionable recording warnings, such as a failed spool write.
    let app_for_warning = app.clone();
    manager.set_warning_callback(move |message| {
        let _ = app_for_warning.emit("recording-warning", message);
    });
    let app_for_warning_cleared = app.clone();
    manager.set_warning_cleared_callback(move |message| {
        let _ = app_for_warning_cleared.emit("recording-warning-cleared", message);
    });
    // Live input levels for the meters, about ten a second.
    let app_for_levels = app.clone();
    manager.set_levels_callback(move |levels| {
        let _ = app_for_levels.emit("recording-levels", levels);
    });
    // One warning per recording when free space for the audio runs low.
    let app_for_disk_space = app.clone();
    manager.set_disk_space_callback(move |free_bytes, folder| {
        let _ = app_for_disk_space.emit(
            "recording-disk-space-low",
            serde_json::json!({ "freeBytes": free_bytes, "folder": folder.to_string_lossy() }),
        );
    });

    // Start recording with resolved devices (replaces start_recording_with_defaults_and_auto_save call)
    let manager_timer = Instant::now();
    let transcription_receiver = manager
        .start_recording(
            microphone_device,
            system_device,
            mode.saves_audio(auto_save),
        )
        .await
        .map_err(|e| format!("Failed to start recording: {}", e))?;
    let requested_mode = mode;
    let mode = finish_recording_start(
        &app,
        &mut manager,
        model_validation,
        attempt,
        mode,
        auto_save,
    )
    .await?;
    let recording_id = manager.recording_id().map(str::to_owned);
    let recording_folder = manager
        .get_meeting_folder()
        .map(|folder| folder.to_string_lossy().into_owned());
    let recording_name = manager.get_meeting_name();
    let (live_startup, live_sink) = match prepare_live_recording(
        &app.state::<crate::knowledge::KnowledgeState>(),
        &mut manager,
        mode.transcribes(),
    ) {
        Ok(prepared) => prepared,
        Err(error) => {
            manager.abort_start(mode.saves_audio(auto_save)).await;
            return Err(error);
        }
    };
    let recording_generation = live_startup.recording_generation;
    let live_session_id = live_startup.commit();
    info!(
        "✅ Recording manager opened streams in {:?}",
        manager_timer.elapsed()
    );

    store_recording_manager(manager);
    *RECORDING
        .recording_job
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(job);
    drop(engine_lifecycle_guard);
    activate_recording(
        &app,
        mode.transcribes(),
        preferences.auto_open_floating_controls,
        transcription_receiver,
        live_sink,
        recording_name.clone(),
    );

    // Emit success event
    app.emit(
        "recording-started",
        serde_json::json!({
            "message": "Recording started",
            "session_id": live_session_id,
            "recording_generation": recording_generation,
            "recording_mode": mode,
            "startup_stopping": attempt.capture.startup_stopped(),
            "recording_id": recording_id,
            "folder_path": recording_folder,
            "meeting_name": recording_name,
            "devices": ["Default Microphone", "Default System Audio"],
            "workers": if mode.transcribes() { 1 } else { 0 }
        }),
    )
    .unwrap_or_else(|_| warn!("Could not announce the active recording"));

    if mode != requested_mode && !attempt.capture.startup_stopped() {
        if let Some(state) = active_capture(&live_session_id) {
            state.report_warning("Speech recognition could not start. Audio is still recording. Choose Transcribe after saving the meeting.");
        }
    }
    crate::tray::update_tray_menu(&app);

    info!(
        "✅ Recording started successfully with async-first approach in {:?}",
        start_timer.elapsed()
    );

    Ok(live_session_id)
}

/// Start recording with specific devices
pub async fn start_recording_with_devices<R: Runtime>(
    app: AppHandle<R>,
    mic_device_name: Option<String>,
    system_device_name: Option<String>,
) -> Result<(), String> {
    start_recording_with_devices_and_meeting(app, mic_device_name, system_device_name, None)
        .await
        .map(drop)
}

/// Start recording with specific devices and optional meeting name
pub async fn start_recording_with_devices_and_meeting<R: Runtime>(
    app: AppHandle<R>,
    mic_device_name: Option<String>,
    system_device_name: Option<String>,
    meeting_name: Option<String>,
) -> Result<String, String> {
    start_selected_session(
        app,
        mic_device_name,
        system_device_name,
        meeting_name,
        SelectedStart::default(),
    )
    .await
}

#[derive(Default)]
pub(crate) struct SelectedStart<'a> {
    pub(crate) use_default_microphone: bool,
    pub(crate) calendar_link: Option<crate::library::calendar::CalendarLink>,
    pub(crate) summary_language: Option<String>,
    pub(crate) custom_title: Option<String>,
    pub(crate) request: Option<&'a crate::start_request::ClaimedStart>,
}

pub(crate) async fn start_selected_session<R: Runtime>(
    app: AppHandle<R>,
    mic_device_name: Option<String>,
    system_device_name: Option<String>,
    meeting_name: Option<String>,
    options: SelectedStart<'_>,
) -> Result<String, String> {
    start_allowed()?;
    let starting = StartingState::claim()?;
    let result = start_selected(
        app,
        mic_device_name,
        system_device_name,
        meeting_name,
        options,
        &starting.0,
    )
    .await;
    starting.finish(result)
}

async fn start_selected<R: Runtime>(
    app: AppHandle<R>,
    mic_device_name: Option<String>,
    system_device_name: Option<String>,
    meeting_name: Option<String>,
    options: SelectedStart<'_>,
    attempt: &StartAttempt,
) -> Result<String, String> {
    let start_timer = Instant::now();
    let (custom_title, invalid_custom_title) =
        prepare_recording_title(options.custom_title.as_deref());
    info!("Starting recording with selected devices");
    if let Some(request) = options.request {
        request.check_call()?;
    }

    let mode = super::recording_mode::load(&app)?;
    // A recording pre-empts a local summary or a cancellable batch job
    // (retranscription, import, speaker detection, PC test). A running
    // recording holds an unregistered permit and is never pre-empted.
    let job = super::inference::claim_job_for_recording(
        &app,
        "Local summary stopped because a recording started. Generate it again afterwards.",
    )
    .await?;
    attempt.capture.check_startup().map_err(|e| e.to_string())?;
    let _ = crate::summary::summary_engine::force_shutdown_sidecar().await;
    let job = Arc::new(job);
    let engine_lifecycle_guard = Arc::new(super::common::acquire_engine_lifecycle_lock().await);
    attempt.capture.check_startup().map_err(|e| e.to_string())?;

    // Check if already recording
    let current_recording_state = RECORDING.is_recording.load(Ordering::SeqCst);
    info!(
        "🔍 RECORDING.is_recording state check: {}",
        current_recording_state
    );
    if current_recording_state {
        return Err("Recording already in progress".to_string());
    }

    // Loading the speech model takes seconds, so it runs while the streams
    // open. A missing model is still reported before the microphone opens.
    info!("🔍 Validating transcription model availability before starting recording...");
    let model_validation = match begin_model_validation(
        &app,
        mode.transcribes(),
        job.clone(),
        engine_lifecycle_guard.clone(),
    )
    .await
    {
        Ok(pending) => pending,
        Err(validation_error) => {
            if !attempt.capture.startup_stopped() {
                report_model_validation_failure(&app, validation_error);
            }
            return Err(validation_error.code());
        }
    };

    // Existing IPC callers can select system audio alone. The product's
    // saved null microphone means system default, even with a named output.
    let mic_device = match mic_device_name.as_deref() {
        Some(name) => {
            Some(parse_audio_device(name).map_err(|e| format!("Invalid microphone device: {e}"))?)
        }
        None if system_device_name.is_some() && !options.use_default_microphone => None,
        None => Some(
            default_input_device()
                .map_err(|e| format!("No default microphone is available: {e}"))?,
        ),
    }
    .map(Arc::new);
    let system_device = match system_device_name.as_deref() {
        Some(name) => Some(
            parse_audio_device(name).map_err(|e| format!("Invalid system audio device: {e}"))?,
        ),
        None => default_output_device().ok(),
    }
    .map(Arc::new);

    // Async-first approach for custom devices - no more blocking operations!
    info!("🚀 Starting async recording initialization with custom devices");

    // Create new recording manager
    let mut manager = RecordingManager::with_state(attempt.capture.clone());
    manager.set_mode(mode);
    manager.set_summary_language(options.summary_language.as_deref());
    manager.set_follow_default_output(cfg!(windows) && system_device_name.is_none());

    // Load recording preferences to check save path and auto_save setting.
    let preferences = super::recording_preferences::load_recording_preferences(&app)
        .await
        .map_err(|_| "recording_device_preferences_unavailable")?;
    let (auto_save, save_folder) = (preferences.auto_save, preferences.save_folder);

    // Refuse before opening any stream when a minimum meeting cannot fit.
    if mode.saves_audio(auto_save) {
        super::disk_space::ensure_space_to_record(&save_folder).await?;
    }

    // Always ensure a meeting name is set so incremental saver initializes
    let effective_meeting_name = meeting_name.clone().unwrap_or_else(|| {
        let now = chrono::Local::now();
        format!("Meeting {}", now.format("%Y-%m-%d_%H-%M-%S"))
    });
    manager.set_meeting_name(Some(effective_meeting_name));
    manager.set_recordings_folder(save_folder);

    // Record which transcription engine + model this session uses.
    let (tp, tm, source_language) = if mode.transcribes() {
        resolve_transcription_info(&app).await
    } else {
        (None, None, None)
    };
    // Provider-specific live VAD cap: Nemotron is slower per segment, so cap its
    // live segments shorter to reduce perceived latency; others keep the default.
    crate::audio::pipeline::set_live_max_segment_ms_for_provider(tp.as_deref().unwrap_or(""));
    manager.set_transcription_info(tp, tm, source_language);

    // Set up error callback
    let app_for_error = app.clone();
    manager.set_error_callback(move |error| {
        let _ = app_for_error.emit("recording-error", error.user_message());
    });

    // Surface non-fatal recording warnings (for example silent system audio or
    // a transcription spool that cannot write to disk).
    let app_for_warning = app.clone();
    manager.set_warning_callback(move |message| {
        let _ = app_for_warning.emit("recording-warning", message);
    });
    let app_for_warning_cleared = app.clone();
    manager.set_warning_cleared_callback(move |message| {
        let _ = app_for_warning_cleared.emit("recording-warning-cleared", message);
    });
    // Live input levels for the meters, about ten a second.
    let app_for_levels = app.clone();
    manager.set_levels_callback(move |levels| {
        let _ = app_for_levels.emit("recording-levels", levels);
    });
    // One warning per recording when free space for the audio runs low.
    let app_for_disk_space = app.clone();
    manager.set_disk_space_callback(move |free_bytes, folder| {
        let _ = app_for_disk_space.emit(
            "recording-disk-space-low",
            serde_json::json!({ "freeBytes": free_bytes, "folder": folder.to_string_lossy() }),
        );
    });

    // Start recording with specified devices and auto_save setting
    let devices = [mic_device.as_ref(), system_device.as_ref()]
        .into_iter()
        .flatten()
        .map(|device| device.name.clone())
        .collect::<Vec<_>>();
    let manager_timer = Instant::now();
    let mut staged_calendar_id = None;
    let mut staged_title_id = None;
    let requested_mode = mode;
    let startup = async {
        let staged_id = &mut staged_calendar_id;
        let staged_title_id = &mut staged_title_id;
        let custom_title = custom_title.as_deref();
        let transcription_receiver = manager
            .start_recording_with_preparation(
                mic_device,
                system_device,
                mode.saves_audio(auto_save),
                |recording_id| {
                    let app = &app;
                    let request = options.request;
                    async move {
                        if let Some(request) = request {
                            request.verify_call().await.map_err(anyhow::Error::msg)?;
                        }
                        match crate::library::recording_calendar::stage_initial(
                            app,
                            recording_id.as_deref(),
                            options.calendar_link,
                        )
                        .await
                        {
                            Ok(id) => *staged_id = id,
                            Err(_) if request.is_some_and(|claim| claim.calendar().is_some()) => {
                                anyhow::bail!("Could not link the selected calendar event.");
                            }
                            Err(_) => {
                                let _ = app.emit(
                                    "recording-warning",
                                    "Could not link the selected calendar event. Audio capture continues.",
                                );
                            }
                        }
                        if let Some(request) = request {
                            request.admit(app).map_err(anyhow::Error::msg)?;
                        }
                        if let (Some(id), Some(title)) = (recording_id.as_deref(), custom_title) {
                            let state = app.state::<crate::state::AppState>();
                            match write_recording_title(state.db_manager.pool(), id, title).await {
                                Ok(()) => *staged_title_id = Some(id.to_owned()),
                                Err(_) => {
                                    let _ = app.emit("recording-warning", "Could not save the meeting title. You can edit it while recording.");
                                }
                            }
                        }
                        Ok(())
                    }
                },
            )
            .await
            .map_err(|error| {
                let message = error.to_string();
                if message == crate::start_request::EXPIRED {
                    message
                } else {
                    format!("Failed to start recording: {message}")
                }
            })?;
        let mode =
            finish_recording_start(&app, &mut manager, model_validation, attempt, mode, auto_save).await?;
        let (live_startup, live_sink) = match prepare_live_recording(
            &app.state::<crate::knowledge::KnowledgeState>(),
            &mut manager,
            mode.transcribes(),
        ) {
            Ok(prepared) => prepared,
            Err(error) => {
                manager.abort_start(mode.saves_audio(auto_save)).await;
                return Err(error);
            }
        };
        Ok((transcription_receiver, mode, live_startup, live_sink))
    }
    .await;
    let (transcription_receiver, mode, live_startup, live_sink) = match startup {
        Ok(started) => started,
        Err(error) => {
            let state = app.state::<crate::state::AppState>();
            // After preparation supplied an ID, the saver clears its folder
            // only when it has removed this start's verified empty directory.
            if crate::library::recording_calendar::discard_failed_start_draft(
                state.db_manager.pool(),
                staged_calendar_id.as_deref().or(staged_title_id.as_deref()),
                manager.get_meeting_folder().is_none(),
            )
            .await
            .is_err()
            {
                warn!("Could not remove drafts for an empty failed start");
            }
            return Err(error);
        }
    };
    let recording_id = manager.recording_id().map(str::to_owned);
    let recording_folder = manager
        .get_meeting_folder()
        .map(|folder| folder.to_string_lossy().into_owned());
    // Sign-out can clear the initial calendar draft while the streams open.
    // Resolve the current title under the same edit lock used to publish edits.
    let calendar_edits = crate::library::recording_calendar::EDIT.lock().await;
    let mut recording_name = manager.get_meeting_name();
    if let Some(id) = staged_title_id.as_deref().or(staged_calendar_id.as_deref()) {
        let state = app.state::<crate::state::AppState>();
        match resolve_recording_title(state.db_manager.pool(), id, recording_name.clone()).await {
            Ok(title) => recording_name = title,
            Err(_) => warn!("Could not load the initial recording title"),
        }
    }
    let recording_generation = live_startup.recording_generation;
    let live_session_id = live_startup.commit();
    if options.request.is_some_and(|request| request.is_call()) {
        manager.mark_detected_call(&live_session_id);
    }
    info!(
        "✅ Recording manager opened streams in {:?}",
        manager_timer.elapsed()
    );

    store_recording_manager(manager);
    *RECORDING
        .recording_job
        .lock()
        .unwrap_or_else(|e| e.into_inner()) = Some(job);
    drop(engine_lifecycle_guard);
    activate_recording(
        &app,
        mode.transcribes(),
        preferences.auto_open_floating_controls,
        transcription_receiver,
        live_sink,
        recording_name.clone(),
    );
    // Emit success event
    app.emit(
        "recording-started",
        serde_json::json!({
            "message": "Recording started",
            "session_id": live_session_id,
            "recording_generation": recording_generation,
            "recording_mode": mode,
            "startup_stopping": attempt.capture.startup_stopped(),
            "recording_id": recording_id,
            "folder_path": recording_folder,
            "meeting_name": recording_name,
            "devices": devices,
            "workers": if mode.transcribes() { 1 } else { 0 }
        }),
    )
    .unwrap_or_else(|_| warn!("Could not announce the started recording to the window"));
    drop(calendar_edits);

    if invalid_custom_title && !attempt.capture.startup_stopped() {
        let _ = app.emit(
            "recording-warning",
            "The meeting title was skipped. Enter a title of 1 to 160 characters while recording.",
        );
    }
    if mode != requested_mode && !attempt.capture.startup_stopped() {
        if let Some(state) = active_capture(&live_session_id) {
            state.report_warning("Speech recognition could not start. Audio is still recording. Choose Transcribe after saving the meeting.");
        }
    }
    crate::tray::update_tray_menu(&app);

    info!(
        "✅ Recording started with custom devices using async-first approach in {:?}",
        start_timer.elapsed()
    );

    Ok(live_session_id)
}

/// Stop capture, then drain and save the available recording.
pub async fn stop_recording<R: Runtime>(app: AppHandle<R>) -> Result<bool, String> {
    stop_recording_session(app, None, None).await
}

#[tauri::command]
pub async fn stop_detected_call_recording<R: Runtime>(
    app: AppHandle<R>,
    session_id: String,
) -> Result<bool, String> {
    stop_recording_session(app, Some(StopTarget::DetectedCall(&session_id)), None).await
}

/// One nudge to the existing snapshot worker. The PCM spool is published
/// independently; neither the signal handler nor this request waits on disk.
#[cfg(windows)]
pub(crate) fn request_recovery_snapshot(attempt: u64) {
    if let Ok(active) = RECORDING.active_capture.try_lock() {
        if let Some(active) = active
            .as_ref()
            .filter(|_| crate::windows_lifecycle::is_current(attempt))
        {
            let state = &active.sink.capture;
            if crate::windows_lifecycle::suspend_requested() && state.is_active() {
                state.mark_capture_incomplete();
            }
            state.request_recovery_snapshot();
        }
    }
}

#[cfg(windows)]
pub(crate) async fn stop_after_windows_suspend<R: Runtime>(app: AppHandle<R>, attempt: u64) {
    if stop_recording_session(app.clone(), None, Some(attempt))
        .await
        .is_err()
        && crate::windows_lifecycle::is_current(attempt)
    {
        let _ = app.emit(
            "recording-stop-failed",
            serde_json::json!({
                "message": "Windows sleep may have interrupted the audio. Press Stop again to save the available recording."
            }),
        );
    }
}

enum StopTarget<'a> {
    Session(&'a str),
    DetectedCall(&'a str),
}

impl StopTarget<'_> {
    fn matches(&self, manager: &RecordingManager) -> bool {
        match *self {
            Self::Session(id) => manager.live_session_id() == Some(id),
            Self::DetectedCall(id) => manager.owns_detected_call(id),
        }
    }
}

fn transcription_drain_warning(
    remaining: usize,
    audio_saved: bool,
    audio_save_failed: bool,
) -> String {
    let audio = if audio_saved {
        "The recorded audio is kept and can be retranscribed."
    } else if audio_save_failed {
        "The audio file could not be saved. Check the meeting for recovery options."
    } else {
        "Audio was not kept."
    };
    format!("Stopped transcription after two minutes with {remaining} audio chunks remaining. The transcript may be incomplete. {audio}")
}

#[test]
fn drain_timeout_mentions_retranscription_only_with_a_saved_audio_file() {
    let saved = transcription_drain_warning(3, true, false);
    assert!(saved.contains("3 audio chunks remaining"));
    assert!(saved.contains("can be retranscribed"));
    let transcript_only = transcription_drain_warning(3, false, false);
    assert!(transcript_only.contains("The transcript may be incomplete. Audio was not kept."));
    assert!(!transcript_only.contains("retranscribed"));
    let failed = transcription_drain_warning(3, false, true);
    assert!(failed.contains("Check the meeting for recovery options."));
    assert!(!failed.contains("retranscribed"));
}

async fn stop_recording_session<R: Runtime>(
    app: AppHandle<R>,
    expected_session: Option<StopTarget<'_>>,
    suspend_attempt: Option<u64>,
) -> Result<bool, String> {
    // All entry points share one owner through drain, save and completion.
    // A caller that waited takes over only if the Stop it waited for gave up
    // and left the same recording running.
    let (starting, epoch) = {
        let slot = START_ATTEMPT.lock().unwrap_or_else(|e| e.into_inner());
        let starting = slot
            .as_ref()
            .filter(|_| expected_session.is_none() && suspend_attempt.is_none());
        if let Some(attempt) = starting {
            attempt.request_stop();
        }
        (starting.cloned(), recording_epoch())
    };
    let epoch_at_request = match starting {
        Some(attempt) => {
            crate::tray::wake_lifecycle();
            let _ = app.emit("recording-start-stopping", ());
            attempt.settled().await
        }
        _ => epoch,
    };
    let (_owner, waited) = acquire_stop_owner(&RECORDING.stop_owner).await;
    if !stop_should_continue(
        RECORDING.is_recording.load(Ordering::SeqCst),
        epoch_at_request,
        RECORDING.recording_epoch.load(Ordering::Acquire),
    ) {
        return Ok(false);
    }
    #[cfg(windows)]
    if let Some(attempt) = suspend_attempt {
        if !RECORDING.is_recording.load(Ordering::Acquire)
            || !crate::windows_lifecycle::is_current(attempt)
        {
            return Ok(false);
        }
        let _ = app.emit(
            "recording-warning",
            "Windows sleep interrupted this session. ClawScribe is saving the recording.",
        );
    }
    if waited {
        info!("The Stop this one waited for did not finish; stopping the recording now");
    }
    // Validate inside the shared stop-owner guard. A delayed call detector or
    // floating window request cannot take ownership of a later recording.
    let (active_seconds, session_id) = {
        let manager = RECORDING
            .recording_manager
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if expected_session
            .is_some_and(|expected| !manager.as_ref().is_some_and(|m| expected.matches(m)))
        {
            return Ok(false);
        }
        let active_seconds = manager
            .as_ref()
            .and_then(|m| m.get_active_recording_duration())
            .unwrap_or_default();
        let session_id = manager
            .as_ref()
            .and_then(|m| m.live_session_id())
            .map(str::to_owned);
        (active_seconds, session_id)
    };
    let stopped_live_identity = {
        let mut saving = RECORDING
            .saving_recording
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        RECORDING.is_stopping.store(true, Ordering::Release);
        let identity = stop_live_assistance(&app.state::<crate::knowledge::KnowledgeState>());
        *saving = Some(SavingRecording {
            active_seconds,
            progress: 20,
            message: "Stopping audio capture…",
            estimated_seconds_remaining: None,
            session_id: identity
                .as_ref()
                .map(|identity| identity.session_id.clone())
                .or_else(|| session_id.clone()),
            start_requested: None,
        });
        identity
    };
    let _stop_state = StopState;
    crate::tray::set_tray_state(&app, crate::tray::RecordingState::Stopping);

    // Emit shutdown progress to frontend
    _stop_state.report(
        &app,
        &stopped_live_identity,
        "stopping_audio",
        20,
        "Stopping audio capture...",
    );

    let stop_started = Instant::now();
    let mut manager = take_recording_for_stop();
    let capture_incomplete = stop_audio_capture(&app, manager.as_mut()).await;
    let flush_time = stop_started.elapsed();
    let transcribes = RECORDING.live_transcription.load(Ordering::SeqCst);
    if transcribes {
        _stop_state.report(
            &app,
            &stopped_live_identity,
            "processing_transcripts",
            40,
            "Processing remaining transcript chunks...",
        );
    }
    let drain_started = Instant::now();
    let drain = drain_transcription(&app, &stopped_live_identity, transcribes).await;
    let drain_time = drain_started.elapsed();
    let (mut handoff, capture_details) =
        snapshot_stopped_transcript(manager.as_ref(), &drain, transcribes, capture_incomplete);
    if transcribes {
        _stop_state.report(
            &app,
            &stopped_live_identity,
            "unloading_model",
            70,
            "Unloading speech recognition model...",
        );
        let provider = manager
            .as_ref()
            .and_then(RecordingManager::transcription_provider);
        unload_recording_model(provider).await;
    }
    let unload_time = drain_started.elapsed().saturating_sub(drain_time);
    let files_started = Instant::now();
    _stop_state.report(
        &app,
        &stopped_live_identity,
        "finalizing",
        90,
        "Finalizing recording and cleaning up resources...",
    );
    let FinalizedRecording {
        folder: folder_path_str,
        title: meeting_name_str,
        outcome,
        audio_saved,
        finalization_returned,
        audio_job,
    } = finalize_recording_files(
        &app,
        manager,
        handoff.as_mut(),
        drain.transcription_incomplete,
        capture_incomplete,
        capture_details,
    )
    .await;
    let files_time = files_started.elapsed();
    let recording_id = handoff.as_ref().map(|(id, _, _)| id.clone());
    // The library records the audio as not saved until the background save
    // has attached a verified file: the state recovery already repairs.
    let audio_pending = audio_job.is_some();
    let library_outcome = super::outcome::RecordingOutcome {
        audio_save_failed: outcome.audio_save_failed || audio_pending,
        ..outcome.clone()
    };
    let commit_started = Instant::now();
    let calendar_edits = crate::library::recording_calendar::EDIT.lock().await;
    let (meeting_id, transcript_count) = commit_stopped_recording(
        &app,
        handoff,
        folder_path_str.as_deref(),
        meeting_name_str.as_deref(),
        &library_outcome,
        finalization_returned,
    )
    .await;
    let commit_time = commit_started.elapsed();
    let audio_task = audio_job.map(|job| {
        super::background_save::spawn(
            app.clone(),
            job,
            meeting_id
                .clone()
                .zip(folder_path_str.clone())
                .map(|(meeting_id, folder)| super::background_save::Commit { meeting_id, folder }),
            super::background_save::AfterSave {
                wake_notes: transcribes && suspend_attempt.is_none(),
                notify_webhook: suspend_attempt.is_none(),
            },
        )
    });
    let transcription_incomplete = outcome.transcription_incomplete;
    let capture_incomplete = outcome.capture_incomplete;
    let audio_save_failed = outcome.audio_save_failed;
    let drain_timed_out = drain.drain_timed_out;

    let library_save_failed = meeting_id.is_none();
    // The same rule as the meeting page: under a second of counted loss is
    // noted there quietly; an unknown amount or an interruption needs a look.
    const CAPTURE_ATTENTION_MS: u64 = 1_000;
    let capture_needs_attention = capture_incomplete
        && outcome.capture_details.as_ref().is_none_or(|details| {
            details.other_capture_gaps
                || details
                    .lost_ms
                    .is_none_or(|lost| lost >= CAPTURE_ATTENTION_MS)
        });
    let message = if library_save_failed {
        "Recording stopped. Open Interrupted recordings to recover the meeting."
    } else if audio_save_failed {
        "Recording stopped; audio recovery is needed"
    } else if capture_needs_attention && audio_pending {
        "Recording stopped; some audio is missing. The audio is still being saved."
    } else if capture_needs_attention {
        "Recording stopped; available audio was saved with capture gaps"
    } else if transcription_incomplete && (audio_saved || audio_pending) {
        "Recording stopped; some queued audio still needs retranscription"
    } else if transcription_incomplete {
        "Recording stopped with an incomplete transcript. No audio was saved."
    } else if audio_pending {
        "Recording saved to the library. The audio is still being saved."
    } else {
        "Recording saved to the library"
    };
    if let Some(remaining) = drain_timed_out {
        let warning =
            transcription_drain_warning(remaining, audio_saved || audio_pending, audio_save_failed);
        let _ = app.emit("transcription-warning", warning);
    }
    let floating_session = stopped_live_identity
        .as_ref()
        .map(|identity| identity.session_id.as_str())
        .or(session_id.as_deref());
    let floating_outcome = floating::Status::from_outcome(&outcome, library_save_failed);
    floating_outcome.remember_outcome(floating_session);

    // Release the recording job only after the outcome is persisted.
    let stopped_title = {
        let mut active = RECORDING
            .active_capture
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        *RECORDING
            .last_stop_outcome
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(LastStopOutcome {
            library_save_failed,
            message,
        });
        RECORDING.is_recording.store(false, Ordering::SeqCst);
        active
            .take()
            .and_then(|active| active.meeting_name)
            .or(meeting_name_str)
    };

    // Step 5: Complete shutdown
    let _ = app.emit(
        "recording-shutdown-progress",
        serde_json::json!({
            "stage": "complete",
            "identity": stopped_live_identity,
            "message": if outcome.needs_recovery() || library_save_failed { "Recording stopped; review needed" } else { "Recording stopped" },
            "progress": 100
        }),
    );

    let emitted = app.emit(
        "recording-stopped",
        serde_json::json!({
            "message": message,
            "folder_path": folder_path_str,
            "session_id": stopped_live_identity.as_ref().map(|identity| &identity.session_id),
            "recording_generation": stopped_live_identity.as_ref().map(|identity| identity.recording_generation),
            "meeting_name": stopped_title,
            "meeting_id": meeting_id,
            "recording_id": recording_id,
            "transcript_count": transcript_count,
            "library_save_failed": library_save_failed,
            "recording_mode": if transcribes { "live" } else { "audio_only" },
            "transcription_incomplete": transcription_incomplete,
            // Unknown until the background save reports `recording-audio-finished`.
            "audio_saved": if audio_pending { None } else { Some(audio_saved) },
            "audio_pending": audio_pending,
            "audio_save_failed": audio_save_failed,
            "capture_incomplete": capture_incomplete,
            // How much audio is missing, so the notice can tell a few
            // milliseconds from a real gap. Null for an unknown amount.
            "capture_lost_ms": outcome.capture_details.as_ref().and_then(|details| details.lost_ms),
            "other_capture_gaps": outcome
                .capture_details
                .as_ref()
                .is_some_and(|details| details.other_capture_gaps),
            "recording_files_incomplete": outcome.recording_files_incomplete
        }),
    );
    drop(calendar_edits);
    if emitted.is_err() {
        warn!("Could not notify the webview that recording stopped");
    }

    // Release the old job before admitting another start. Take the request
    // under the admission lock so a request racing the commit cannot vanish.
    RECORDING
        .recording_job
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .take();
    let queued = _stop_state.close();
    floating_outcome.finish(&app, floating_session);
    if let Some(requested) = queued {
        if !library_save_failed
            && suspend_attempt.is_none()
            && !crate::exit_guard::exit_in_progress()
            && requested.elapsed() < crate::start_request::START_TIMEOUT
        {
            let next_app = app.clone();
            tauri::async_runtime::spawn(async move {
                crate::tray::start_after_save(&next_app, epoch_at_request, requested).await;
            });
        } else {
            crate::tray::queued_start_failed(&app);
        }
    }
    crate::tray::update_tray_menu(&app);
    info!(
        "Stop timing: capture flush {} ms, transcript drain {} ms, model unload {} ms, files {} ms, library commit {} ms, recording slot held {} ms{}",
        flush_time.as_millis(),
        drain_time.as_millis(),
        unload_time.as_millis(),
        files_time.as_millis(),
        commit_time.as_millis(),
        stop_started.elapsed().as_millis(),
        if audio_pending { "; audio continues in the background" } else { "" }
    );

    if let Some(id) = meeting_id {
        // With audio still being encoded, the background save notifies and
        // wakes notes once the verified file is attached.
        if suspend_attempt.is_none() && !audio_pending {
            if !audio_save_failed {
                crate::webhook::recording_saved(&app, &id);
            }
            if transcribes {
                wake_saved_recording_summary(&app, id);
            }
        }
        info!("Recording stop committed to the library");
    }
    // A quit waits for the audio inside the exit guard's own time limit. If
    // that runs out, the folder keeps the state recovery repairs.
    if let Some(task) = audio_task {
        if crate::exit_guard::exit_in_progress() {
            info!("Waiting for the audio to be saved before quitting");
            let _ = task.await;
        }
    }
    Ok(true)
}

async fn stop_audio_capture<R: Runtime>(
    app: &AppHandle<R>,
    manager: Option<&mut RecordingManager>,
) -> bool {
    let mut capture_incomplete = false;
    if let Some(manager) = manager {
        if reconnect_age(manager.get_state()).is_some() {
            warn!("Stopping recording while an audio device reconnect is still running");
            let _ = app.emit(
                "recording-warning",
                "An audio device is still reconnecting. ClawScribe is saving the available recording.",
            );
        }
        #[cfg(windows)]
        if crate::windows_lifecycle::suspend_requested() && manager.get_state().is_active() {
            manager.get_state().mark_capture_incomplete();
        }
        // Use FORCE FLUSH to immediately process all accumulated audio - eliminates 30s delay!
        info!("🚀 Using FORCE FLUSH to eliminate pipeline accumulation delays");
        let stop_result = manager.stop_streams_and_force_flush().await;
        capture_incomplete |= manager.get_state().capture_incomplete();
        if stop_result.is_err() {
            capture_incomplete = true;
            manager.get_state().mark_capture_incomplete();
            warn!("Audio pipeline did not finish cleanly; preserving recovery data");
        }
    } else {
        warn!("No recording manager found to stop");
    }

    capture_incomplete
}

struct TranscriptionDrain {
    transcription_incomplete: bool,
    drain_timed_out: Option<usize>,
    queued_segments: u64,
    unfinished_segments: usize,
}

async fn drain_transcription<R: Runtime>(
    app: &AppHandle<R>,
    stopped_live_identity: &Option<crate::knowledge::live::RecordingIdentity>,
    transcribes: bool,
) -> TranscriptionDrain {
    let transcription_task = {
        let mut global_task = RECORDING
            .transcription_task
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        global_task.take()
    };

    let mut transcription_incomplete = false;
    let mut drain_timed_out = None;
    let mut queued_segments = 0;
    let mut unfinished_segments = 0;
    if let Some(mut task) = transcription_task {
        const TRANSCRIPTION_DRAIN_TIMEOUT: tokio::time::Duration =
            tokio::time::Duration::from_secs(120);
        const TRANSCRIPTION_CANCEL_GRACE: tokio::time::Duration =
            tokio::time::Duration::from_secs(5);
        info!(
            "⏳ Draining transcription queue (maximum {:?})",
            TRANSCRIPTION_DRAIN_TIMEOUT
        );

        // Enhanced progress monitoring during shutdown
        let progress_app = app.clone();
        let progress_identity = stopped_live_identity.clone();
        let progress_task = tokio::spawn(async move {
            let last_update = std::time::Instant::now();

            loop {
                tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;

                let status = transcription::current_transcription_metrics();
                let remaining = status
                    .as_ref()
                    .map(|status| status.chunks_in_queue)
                    .unwrap_or(0);
                let estimated_seconds = status
                    .as_ref()
                    .and_then(|status| status.estimated_seconds_remaining);
                if let Some(owner) = RECORDING
                    .saving_recording
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .as_mut()
                {
                    owner.estimated_seconds_remaining = estimated_seconds;
                }

                // Emit periodic progress updates during shutdown
                let elapsed = last_update.elapsed().as_secs();
                let _ = progress_app.emit(
                    "recording-shutdown-progress",
                    serde_json::json!({
                        "stage": "processing_transcripts",
                        "identity": progress_identity,
                        "message": format!("Processing {} remaining transcript chunks...", remaining),
                        "progress": 40,
                        "detailed": true,
                        "elapsed_seconds": elapsed,
                        "chunks_remaining": remaining,
                        "estimated_seconds_remaining": estimated_seconds
                    }),
                );
            }
        });

        // Borrow the handle through the timeout. If it expires, retaining the
        // handle lets us cancel and join/abort instead of detaching the task.
        match tokio::time::timeout(TRANSCRIPTION_DRAIN_TIMEOUT, &mut task.handle).await {
            Ok(Ok(())) => {
                info!("Transcription worker finished; checking completion metrics");
            }
            Ok(Err(_e)) => {
                warn!("⚠️ Transcription task completed with error");
                transcription_incomplete = true;
            }
            Err(_) => {
                transcription_incomplete = true;
                let status = transcription::current_transcription_metrics();
                drain_timed_out = Some(status.map(|status| status.chunks_in_queue).unwrap_or(0));
                warn!("Transcription drain exceeded 120 seconds with chunks remaining; cancelling worker");
                task.cancel();

                if tokio::time::timeout(TRANSCRIPTION_CANCEL_GRACE, &mut task.handle)
                    .await
                    .is_err()
                {
                    warn!("Transcription worker did not stop after cancellation; aborting it");
                    task.handle.abort();
                }
            }
        }
        let outcome = task.mark_stopped();
        queued_segments = outcome.total_chunks_queued;
        unfinished_segments = outcome.chunks_in_queue;
        if outcome.chunks_in_queue > 0 || outcome.failed_chunks > 0 {
            transcription_incomplete = true;
        }

        // Stop progress monitoring
        progress_task.abort();
        let _ = progress_task.await;
    } else if transcribes {
        info!("ℹ️ No transcription task found to wait for");
        if transcription::current_transcription_metrics()
            .is_some_and(|status| status.chunks_in_queue > 0)
        {
            transcription_incomplete = true;
        }
    }

    TranscriptionDrain {
        transcription_incomplete,
        drain_timed_out,
        queued_segments,
        unfinished_segments,
    }
}

type RecordingHandoff = (
    String,
    Vec<crate::api::TranscriptSegment>,
    super::provenance::RecordingProvenance,
);

fn snapshot_stopped_transcript(
    manager: Option<&RecordingManager>,
    drain: &TranscriptionDrain,
    transcribes: bool,
    capture_incomplete: bool,
) -> (
    Option<RecordingHandoff>,
    Option<super::outcome::CaptureDetails>,
) {
    if let Some(manager) = manager {
        // If the dispatcher was aborted, a child worker may still be exiting.
        // Serialize closing with ingestion before taking the final snapshots.
        manager.close_transcript_input();
    }
    let handoff = manager.and_then(|manager| {
        Some((
            manager.recording_id()?.to_owned(),
            manager.library_transcripts(),
            manager.recording_provenance(),
        ))
    });
    let capture_details = manager.map(|manager| {
        let mut details = manager
            .get_state()
            .capture_details_for_outcome(capture_incomplete);
        details.unfinished_segments = drain.unfinished_segments;
        details.empty_live_transcript = super::outcome::EmptyLiveTranscript::from_live_result(
            transcribes,
            handoff
                .as_ref()
                .is_some_and(|(_, transcripts, _)| !transcripts.is_empty()),
            drain.transcription_incomplete || capture_incomplete,
            drain.queued_segments,
        );
        details
    });

    (handoff, capture_details)
}

async fn unload_recording_model(provider: Option<&str>) {
    info!("🧠 All transcript chunks processed. Now safely unloading transcription model...");

    // Use the session's provider snapshot; stopping never loads credentials or
    // settings that may have changed since recording started.
    let config = provider.map(|provider| {
        if crate::audio::transcription::cloud::is_cloud_provider(Some(provider)) {
            "parakeet"
        } else {
            provider
        }
    });

    if tokio::time::timeout(std::time::Duration::from_secs(3), async {
        match config {
            Some("parakeet") => {
                info!("🦜 Unloading Parakeet model...");
                let engine_clone = {
                    let engine_guard = crate::parakeet_engine::commands::PARAKEET_ENGINE
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    engine_guard.as_ref().cloned()
                };

                if let Some(engine) = engine_clone {
                    let current_model = engine
                        .get_current_model()
                        .await
                        .unwrap_or_else(|| "unknown".to_string());
                    info!("Current Parakeet model before unload: '{}'", current_model);

                    if engine.unload_model().await {
                        info!(
                            "✅ Parakeet model '{}' unloaded successfully",
                            current_model
                        );
                    } else {
                        warn!("Failed to unload Parakeet model");
                    }
                } else {
                    warn!("⚠️ No Parakeet engine found to unload model");
                }
            }
            Some("nemotron") => {
                info!("🌊 Unloading Nemotron model...");
                let engine_clone = {
                    let engine_guard = crate::nemotron_engine::commands::NEMOTRON_ENGINE
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    engine_guard.as_ref().cloned()
                };

                if let Some(engine) = engine_clone {
                    let current_model = engine
                        .get_current_model()
                        .await
                        .unwrap_or_else(|| "unknown".to_string());
                    if engine.unload_model().await {
                        info!(
                            "✅ Nemotron model '{}' unloaded successfully",
                            current_model
                        );
                    } else {
                        warn!("Failed to unload Nemotron model");
                    }
                } else {
                    warn!("⚠️ No Nemotron engine found to unload model");
                }
            }
            _ => {
                // Default to Whisper
                info!("🎤 Unloading Whisper model...");
                let engine_clone = {
                    let engine_guard = crate::whisper_engine::commands::WHISPER_ENGINE
                        .lock()
                        .unwrap_or_else(|e| e.into_inner());
                    engine_guard.as_ref().cloned()
                };

                if let Some(engine) = engine_clone {
                    let current_model = engine
                        .get_current_model()
                        .await
                        .unwrap_or_else(|| "unknown".to_string());
                    info!("Current Whisper model before unload: '{}'", current_model);

                    if engine.unload_model().await {
                        info!("✅ Whisper model '{}' unloaded successfully", current_model);
                    } else {
                        warn!("Failed to unload Whisper model");
                    }
                } else {
                    warn!("⚠️ No Whisper engine found to unload model");
                }
            }
        }
    })
    .await
    .is_err()
    {
        warn!("Speech engine still finishing a native call; model retained until it returns");
    }
}

struct FinalizedRecording {
    folder: Option<String>,
    title: Option<String>,
    outcome: super::outcome::RecordingOutcome,
    audio_saved: bool,
    finalization_returned: bool,
    /// Audio to encode after the library commit.
    audio_job: Option<super::recording_saver::AudioJob>,
}

async fn finalize_recording_files<R: Runtime>(
    app: &AppHandle<R>,
    manager: Option<RecordingManager>,
    handoff: Option<&mut RecordingHandoff>,
    transcription_incomplete: bool,
    mut capture_incomplete: bool,
    capture_details: Option<super::outcome::CaptureDetails>,
) -> FinalizedRecording {
    let mut audio_save_failed = false;
    let mut recording_files_incomplete = false;
    // Perform final cleanup with the manager if available
    let mut finalization_returned = false;
    let mut audio_saved = false;
    let mut audio_job = None;
    let (meeting_folder, meeting_name) = if let Some(mut manager) = manager {
        info!("🧹 Performing final cleanup and saving recording data");

        // Extract meeting info BEFORE async operations
        let meeting_folder = manager.get_meeting_folder();
        let meeting_name = manager.get_meeting_name();

        // The audio is encoded after the commit; this only writes the
        // transcript snapshot, details and outcome.
        match tokio::time::timeout(
            tokio::time::Duration::from_secs(120),
            manager.save_recording_only(
                app,
                super::outcome::RecordingOutcome {
                    transcription_incomplete,
                    capture_incomplete,
                    capture_details: capture_details.clone(),
                    ..Default::default()
                },
            ),
        )
        .await
        {
            Ok(Ok((report, job))) => {
                finalization_returned = true;
                audio_job = job;
                audio_saved = report.audio_path.is_some();
                audio_save_failed |= report.outcome.audio_save_failed;
                capture_incomplete |= report.outcome.capture_incomplete;
                recording_files_incomplete |= report.outcome.recording_files_incomplete;
                info!("Recording file save attempts completed");
            }
            Ok(Err(_e)) => {
                audio_save_failed = true;
                warn!("⚠️ Error during recording cleanup (transcripts preserved)");
                // Don't fail shutdown - transcripts are already preserved
            }
            Err(_) => {
                audio_save_failed = true;
                warn!("Recording finalization deadline reached; originals retained");
                // Don't fail shutdown - transcripts are already preserved
            }
        }

        if let Some((_, _, provenance)) = handoff {
            *provenance = manager.recording_provenance();
        }
        (meeting_folder, meeting_name)
    } else {
        info!("ℹ️ No recording manager available for cleanup");
        (None, None)
    };

    // Commit before announcing completion. The folder's stable ID also lets
    // recovery finish a handoff interrupted before the database commit.
    let (folder_path_str, meeting_name_str) = match (&meeting_folder, &meeting_name) {
        (Some(path), Some(name)) => (Some(path.to_string_lossy().to_string()), Some(name.clone())),
        _ => (None, None),
    };

    let mut outcome = super::outcome::RecordingOutcome {
        audio_save_failed,
        transcription_incomplete,
        capture_incomplete,
        recording_files_incomplete,
        recovery_files_elsewhere: false,
        capture_details,
        capture_reviewed_at: None,
    };
    if let (false, Some(folder)) = (finalization_returned, meeting_folder) {
        let disk_outcome = outcome.clone();
        if !matches!(
            tokio::time::timeout(
                std::time::Duration::from_secs(5),
                tokio::task::spawn_blocking(move || disk_outcome.write(&folder))
            )
            .await,
            Ok(Ok(Ok(())))
        ) {
            outcome.recording_files_incomplete = true;
        }
    }
    FinalizedRecording {
        folder: folder_path_str,
        title: meeting_name_str,
        outcome,
        audio_saved,
        finalization_returned,
        audio_job,
    }
}

/// Commit before announcing completion. The folder’s stable recording ID also lets
/// recovery finish a handoff interrupted before the database commit.
async fn commit_stopped_recording<R: Runtime>(
    app: &AppHandle<R>,
    handoff: Option<RecordingHandoff>,
    folder: Option<&str>,
    title: Option<&str>,
    outcome: &super::outcome::RecordingOutcome,
    finalization_returned: bool,
) -> (Option<String>, usize) {
    match (handoff, folder, title) {
        (Some((recording_id, transcripts, provenance)), Some(folder), Some(title)) => {
            let state = app.state::<crate::state::AppState>();
            let saved = crate::database::repositories::transcript::TranscriptsRepository::save_recording_handoff(
                state.db_manager.pool(), &recording_id, title, &transcripts, folder.to_owned(), outcome, provenance,
            ).await;
            match saved {
                Ok(id) => {
                    // The database commit is authoritative. A failed stamp
                    // leaves the stable recording ID in the original marker.
                    if finalization_returned && id == recording_id {
                        let path = std::path::PathBuf::from(folder);
                        let stamp = id.clone();
                        let stamped = tokio::time::timeout(
                            std::time::Duration::from_secs(2),
                            tokio::task::spawn_blocking(move || {
                                crate::database::meeting_files::stamp_meeting_id(&path, &stamp)
                            }),
                        )
                        .await;
                        if !matches!(stamped, Ok(Ok(Ok(())))) {
                            warn!("Could not stamp the recording folder after library save");
                        }
                    }
                    (Some(id), transcripts.len())
                }
                Err(_) => {
                    warn!("Recording library handoff failed; the recording folder remains available for recovery");
                    (None, transcripts.len())
                }
            }
        }
        _ => (None, 0),
    }
}

/// Dispatch only after library registration or repair commits. The summary
/// entry point owns eligibility, consent and duplicate protection.
pub(crate) fn wake_saved_recording_summary<R: Runtime>(app: &AppHandle<R>, meeting_id: String) {
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        let pool = app
            .state::<crate::state::AppState>()
            .db_manager
            .pool()
            .clone();
        if crate::summary::automatic::start(app, pool, meeting_id)
            .await
            .is_err()
        {
            warn!("Could not dispatch automatic notes for the saved recording");
        }
    });
}

/// Check if recording is active
pub async fn is_recording() -> bool {
    RECORDING.is_recording.load(Ordering::SeqCst)
}

/// The folder a running (or stopping) recording writes to.
pub(crate) fn active_recording_folder() -> super::interrupted::ActiveFolder {
    active_recording_recovery().0
}

pub(crate) fn active_recording_recovery() -> (super::interrupted::ActiveFolder, Option<String>) {
    use super::interrupted::ActiveFolder;
    if RECORDING.is_starting.load(Ordering::Acquire) {
        return (ActiveFolder::Unknown, None);
    }
    if !capture_active() {
        return (ActiveFolder::None, None);
    }
    let Ok(active) = RECORDING.active_capture.try_lock() else {
        return (ActiveFolder::Unknown, None);
    };
    let Some(active) = active.as_ref() else {
        return (ActiveFolder::Unknown, None);
    };
    (
        active
            .folder
            .clone()
            .map_or(ActiveFolder::Unknown, ActiveFolder::Folder),
        active.recording_id.clone(),
    )
}

/// Get recording statistics
pub async fn get_transcription_status() -> TranscriptionStatus {
    if !RECORDING.live_transcription.load(Ordering::SeqCst) {
        return TranscriptionStatus {
            chunks_in_queue: 0,
            is_processing: false,
            last_activity_ms: 0,
            queued_audio_seconds: 0.0,
            processing_realtime_factor: None,
            estimated_seconds_remaining: None,
            spool_bytes: 0,
            total_chunks_queued: 0,
            total_chunks_completed: 0,
        };
    }
    match transcription::current_transcription_metrics() {
        Some(status) => TranscriptionStatus {
            chunks_in_queue: status.chunks_in_queue,
            is_processing: status.is_processing,
            last_activity_ms: status.last_activity_ms,
            queued_audio_seconds: status.queued_audio_seconds,
            processing_realtime_factor: status.processing_realtime_factor,
            estimated_seconds_remaining: status.estimated_seconds_remaining,
            spool_bytes: status.spool_bytes,
            total_chunks_queued: status.total_chunks_queued,
            total_chunks_completed: status.total_chunks_completed,
        },
        None => TranscriptionStatus {
            chunks_in_queue: 0,
            is_processing: false,
            last_activity_ms: 0,
            queued_audio_seconds: 0.0,
            processing_realtime_factor: None,
            estimated_seconds_remaining: None,
            spool_bytes: 0,
            total_chunks_queued: 0,
            total_chunks_completed: 0,
        },
    }
}

/// Pause the current recording.
#[tauri::command]
pub async fn pause_recording<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    set_recording_paused(&app, None, true).await
}

#[tauri::command]
pub async fn resume_recording<R: Runtime>(app: AppHandle<R>) -> Result<(), String> {
    set_recording_paused(&app, None, false).await
}

async fn set_recording_paused<R: Runtime>(
    app: &AppHandle<R>,
    expected_session: Option<&str>,
    paused: bool,
) -> Result<(), String> {
    if !RECORDING.is_recording.load(Ordering::Acquire) {
        return Err("No recording is currently active.".into());
    }
    let epoch = recording_epoch();
    {
        // Pause changes capture state only. Serialize with Stop admission,
        // which can run independently of a driver call.
        let _saving = RECORDING
            .saving_recording
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let guard = RECORDING
            .active_capture
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let sink = guard
            .as_ref()
            .map(|active| &active.sink)
            .filter(|sink| {
                !is_stopping() && recording_epoch() == epoch && sink.capture.is_recording()
            })
            .filter(|sink| expected_session.is_none_or(|id| sink.session_id == id))
            .ok_or("This recording is no longer active.")?;
        if paused {
            sink.capture.pause_recording()
        } else {
            sink.capture.resume_recording()
        }
        .map_err(|error| error.to_string())?;
    }
    let (event, message) = if paused {
        ("recording-paused", "Recording paused")
    } else {
        ("recording-resumed", "Recording resumed")
    };
    let _ = app.emit(event, serde_json::json!({ "message": message }));
    crate::tray::update_tray_menu(app);
    Ok(())
}

/// Check if recording is currently paused
pub async fn is_recording_paused() -> bool {
    RECORDING
        .active_capture
        .lock()
        .unwrap()
        .as_ref()
        .is_some_and(|active| active.sink.capture.is_paused())
}

/// Get detailed recording state
#[tauri::command]
pub async fn get_recording_state() -> serde_json::Value {
    let active = RECORDING
        .active_capture
        .lock()
        .unwrap_or_else(|e| e.into_inner());
    let is_recording = RECORDING.is_recording.load(Ordering::SeqCst);
    let is_stopping = is_stopping();
    // The ID the saved meeting will have; Keep on this PC is stored under it.
    let recording_id = active
        .as_ref()
        .and_then(|active| active.recording_id.clone());
    if let Some(sink) = active.as_ref().map(|active| &active.sink) {
        let state = &sink.capture;
        serde_json::json!({
            "is_recording": is_recording,
            "is_stopping": is_stopping,
            "session_id": sink.session_id,
            "recording_id": recording_id,
            "recording_generation": sink.recording_generation,
            "recording_mode": if RECORDING.live_transcription.load(Ordering::SeqCst) { "live" } else { "audio_only" },
            "is_paused": state.is_paused(),
            "is_active": state.is_active(),
            "recording_duration": state.get_recording_duration(),
            "active_duration": state.get_active_recording_duration(),
            "total_pause_duration": state.get_total_pause_duration(),
            "current_pause_duration": state.get_current_pause_duration()
        })
    } else {
        let last_stop_outcome = RECORDING
            .last_stop_outcome
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        serde_json::json!({
            "is_recording": is_recording,
            "is_stopping": is_stopping,
            "last_stop_outcome": last_stop_outcome.as_ref(),
            "session_id": null,
            "recording_generation": null,
            "recording_mode": if RECORDING.live_transcription.load(Ordering::SeqCst) { "live" } else { "audio_only" },
            "is_paused": false,
            "is_active": false,
            "recording_duration": null,
            "active_duration": null,
            "total_pause_duration": 0.0,
            "current_pause_duration": null
        })
    }
}

/// Get the meeting folder path for the current recording
/// Returns the path if a meeting name was set and folder structure initialized
#[tauri::command]
pub async fn get_meeting_folder_path() -> Result<Option<String>, String> {
    Ok(RECORDING
        .active_capture
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|active| {
            active
                .folder
                .as_ref()
                .map(|path| path.to_string_lossy().into_owned())
        }))
}

/// Get accumulated transcript segments from current recording session
/// Used for syncing frontend state after page reload during active recording
#[tauri::command]
pub async fn get_transcript_history(
) -> Result<Vec<crate::audio::recording_saver::TranscriptSegment>, String> {
    let sink = RECORDING
        .active_capture
        .lock()
        .unwrap()
        .as_ref()
        .map(|active| active.sink.clone());
    Ok(sink.map_or_else(Vec::new, |sink| sink.transcript_segments()))
}

/// Get meeting name from current recording session
/// Used for syncing frontend state after page reload during active recording
#[tauri::command]
pub async fn get_recording_meeting_name() -> Result<Option<String>, String> {
    Ok(RECORDING
        .active_capture
        .lock()
        .unwrap()
        .as_ref()
        .and_then(|active| active.meeting_name.clone()))
}

#[test]
fn initial_title_normalizes_controls_and_drops_invalid_values() {
    assert_eq!(
        prepare_recording_title(Some(" \tPlan\u{0085}review\n")),
        (Some("Plan review".to_owned()), false)
    );
    assert_eq!(prepare_recording_title(None), (None, false));
    assert_eq!(prepare_recording_title(Some("\t\r")), (None, true));
    assert_eq!(
        prepare_recording_title(Some(&"ä".repeat(161))),
        (None, true)
    );
}

fn prepare_recording_title(value: Option<&str>) -> (Option<String>, bool) {
    let Some(value) = value else {
        return (None, false);
    };
    let normalized: String = value
        .chars()
        .map(|character| {
            if character.is_control() {
                ' '
            } else {
                character
            }
        })
        .collect();
    match validate_recording_title(&normalized) {
        Ok(title) => (Some(title), false),
        Err(_) => (None, true),
    }
}

fn validate_recording_title(value: &str) -> Result<String, String> {
    let title = value.trim();
    if title.is_empty() || title.chars().count() > 160 || title.chars().any(char::is_control) {
        return Err("Enter a meeting title of 1 to 160 characters on one line.".into());
    }
    Ok(title.to_owned())
}

async fn write_recording_title(
    pool: &sqlx::SqlitePool,
    id: &str,
    title: &str,
) -> Result<(), String> {
    sqlx::query(
        "INSERT INTO recording_title_drafts (recording_id, title) VALUES (?, ?)
         ON CONFLICT(recording_id) DO UPDATE SET title = excluded.title",
    )
    .bind(id)
    .bind(title)
    .execute(pool)
    .await
    .map_err(|_| "Could not save this recording's title.".to_string())?;
    Ok(())
}

#[tauri::command]
pub(crate) async fn get_active_recording_title<R: Runtime>(
    app: AppHandle<R>,
    session_id: String,
) -> Result<String, String> {
    let id = calendar_recording_id(&session_id)?;
    let state = app.state::<crate::state::AppState>();
    let fallback = RECORDING.active_capture.lock().ok().and_then(|active| {
        active
            .as_ref()
            .filter(|active| active.sink.session_id == session_id)
            .and_then(|active| active.default_meeting_name.clone())
    });
    resolve_recording_title(state.db_manager.pool(), &id, fallback)
        .await?
        .ok_or_else(|| "This recording's title is unavailable.".into())
}

async fn resolve_recording_title(
    pool: &sqlx::SqlitePool,
    id: &str,
    fallback: Option<String>,
) -> Result<Option<String>, String> {
    let title = sqlx::query_scalar::<_, String>(
        "SELECT title FROM recording_title_drafts WHERE recording_id = ?",
    )
    .bind(id)
    .fetch_optional(pool)
    .await
    .map_err(|_| "Could not load this recording's title.".to_string())?;
    if title.is_some() {
        return Ok(title);
    }
    Ok(crate::library::recording_calendar::draft_subject(pool, id)
        .await?
        .or(fallback))
}

/// Caller holds the calendar edit lock across the draft change and refresh.
pub(crate) async fn refresh_active_recording_title<R: Runtime>(app: &AppHandle<R>) {
    let active = RECORDING
        .active_capture
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|active| {
            Some((
                active.sink.session_id.clone(),
                active.recording_id.clone()?,
                active.default_meeting_name.clone(),
            ))
        });
    let Some((session_id, id, fallback)) = active else {
        return;
    };
    let state = app.state::<crate::state::AppState>();
    let title = match resolve_recording_title(state.db_manager.pool(), &id, fallback.clone()).await
    {
        Ok(title) => title,
        Err(_) => {
            warn!("Could not refresh the recording title");
            fallback
        }
    };
    update_cached_recording_title(app, &session_id, title);
}

fn update_cached_recording_title<R: Runtime>(
    app: &AppHandle<R>,
    session_id: &str,
    title: Option<String>,
) {
    {
        let mut capture = RECORDING
            .active_capture
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let Some(active) = capture
            .as_mut()
            .filter(|active| active.sink.session_id == session_id)
        else {
            return;
        };
        if active.meeting_name == title {
            return;
        }
        active.meeting_name.clone_from(&title);
    }
    if app.emit(
        "recording-title-changed",
        serde_json::json!({"session_id": session_id, "title": title.as_deref().unwrap_or_default()}),
    ).is_err() {
        warn!("Could not announce the updated recording title");
    }
    crate::tray::update_tray_menu(app);
}

#[tokio::test]
async fn recording_title_follows_the_current_calendar_and_keeps_custom_titles() {
    let pool = crate::database::transcript_edits::tests::fixture().await;
    let id = "synthetic-recording";
    let resolved = || resolve_recording_title(&pool, id, Some("Local recording".into()));
    let set_link = |link| {
        sqlx::query("INSERT INTO recording_calendar_drafts (recording_id, calendar_link, revision) VALUES (?, ?, 1) ON CONFLICT(recording_id) DO UPDATE SET calendar_link = excluded.calendar_link")
            .bind(id).bind(link).execute(&pool)
    };
    let link = r#"{"source":"microsoft","eventId":"event-a","subject":"Calendar subject"}"#;
    set_link(link).await.unwrap();
    assert_eq!(
        resolved().await.unwrap().as_deref(),
        Some("Calendar subject")
    );
    set_link("null").await.unwrap();
    assert_eq!(
        resolved().await.unwrap().as_deref(),
        Some("Local recording")
    );
    set_link(link).await.unwrap();
    crate::library::calendar::clear_microsoft(&pool)
        .await
        .unwrap();
    assert_eq!(
        resolved().await.unwrap().as_deref(),
        Some("Local recording")
    );
    set_link(link).await.unwrap();
    write_recording_title(&pool, id, "Custom title")
        .await
        .unwrap();
    assert_eq!(resolved().await.unwrap().as_deref(), Some("Custom title"));
    crate::library::calendar::clear_microsoft(&pool)
        .await
        .unwrap();
    assert_eq!(resolved().await.unwrap().as_deref(), Some("Custom title"));
}

#[tauri::command]
pub(crate) async fn set_active_recording_title<R: Runtime>(
    app: AppHandle<R>,
    session_id: String,
    title: String,
) -> Result<String, String> {
    let title = validate_recording_title(&title)?;
    // The meeting handoff already waits for admitted metadata edits after
    // capture stops. A late editor cannot change another session or the saved row.
    let _edit = crate::library::recording_calendar::EDIT.lock().await;
    let id = calendar_recording_id(&session_id)?;
    let state = app.state::<crate::state::AppState>();
    write_recording_title(state.db_manager.pool(), &id, &title).await?;
    update_cached_recording_title(&app, &session_id, Some(title.clone()));
    Ok(title)
}

// ============================================================================
// DEVICE MONITORING COMMANDS (AirPods/Bluetooth disconnect/reconnect support)
// ============================================================================

#[derive(Debug, Serialize, Clone)]
pub struct DisconnectedDeviceInfo {
    pub name: String,
    pub device_type: String,
}

fn disconnected_devices(
    state: &super::recording_state::RecordingState,
) -> Vec<DisconnectedDeviceInfo> {
    use super::recording_state::DeviceType;
    state
        .disconnected_devices()
        .into_iter()
        .map(|(device, kind)| DisconnectedDeviceInfo {
            name: device.name.clone(),
            device_type: match kind {
                DeviceType::Microphone => "Microphone",
                DeviceType::System => "SystemAudio",
            }
            .into(),
        })
        .collect()
}

/// Manually trigger device reconnection attempt
/// Useful for UI "Retry" button
#[tauri::command]
pub async fn attempt_device_reconnect(
    device_name: String,
    device_type: String,
    session_id: String,
) -> Result<super::recording_manager::ReconnectResult, String> {
    // Parse device type first
    let monitor_type = match device_type.as_str() {
        "Microphone" => DeviceMonitorType::Microphone,
        "SystemAudio" => DeviceMonitorType::SystemAudio,
        _ => return Err(format!("Invalid device type: {}", device_type)),
    };

    reconnect_device(device_name, monitor_type, session_id).await
}

async fn reconnect_device(
    device_name: String,
    monitor_type: DeviceMonitorType,
    session_id: String,
) -> Result<super::recording_manager::ReconnectResult, String> {
    let handle = tokio::runtime::Handle::current();
    let (source, _) = source_types(monitor_type);
    let outcome = with_reconnect_streams(
        RECONNECT_TIMEOUT,
        &session_id,
        source,
        move |state, streams| {
            super::com_anchor::ensure_device_enumerator();
            handle.block_on(RecordingManager::reconnect_streams(
                state,
                streams,
                &device_name,
                monitor_type,
            ))
        },
    )
    .await?;
    outcome.map_err(|_| "Could not check the audio device. Try reconnecting again.".into())
}

fn reconnect_age(state: &Arc<RecordingState>) -> Option<std::time::Duration> {
    RECORDING
        .reconnect_started
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .filter(|(owner, _)| Arc::ptr_eq(owner, state))
        .map(|(_, started)| started.elapsed())
}

struct ReconnectBackoff {
    next_check: Instant,
    delay: std::time::Duration,
}

impl ReconnectBackoff {
    fn new(now: Instant) -> Self {
        let delay = std::time::Duration::from_secs(12);
        Self {
            next_check: now + delay,
            delay,
        }
    }

    fn retry_later(&mut self, now: Instant) {
        self.delay = (self.delay * 2).min(std::time::Duration::from_secs(60));
        self.next_check = now + self.delay;
    }
}

/// How long a reconnection command waits for its result. Listing devices and
/// reopening a stream take well under a second on a healthy driver. This
/// bounds only the wait: a cpal/WASAPI call that hangs inside the driver
/// cannot be interrupted. Only the stream handles go with that call.
const RECONNECT_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(15);

const AUDIO_DEVICE_NOT_RESPONDING: &str =
    "The audio device is not responding. Try again in a moment.";

/// Keep the pipeline and saver accessible to Stop during the driver call.
/// When Stop takes the manager, a late reconnect can only release its own
/// stream handles on the blocking thread.
async fn with_reconnect_streams<T: Send + 'static>(
    limit: std::time::Duration,
    session_id: &str,
    source: RecordingDeviceType,
    work: impl FnOnce(&RecordingState, &mut AudioStreamManager) -> T + Send + 'static,
) -> Result<T, String> {
    let (state, mut streams) = {
        let mut manager = RECORDING
            .recording_manager
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if is_stopping() {
            return Err("The recording is stopping.".into());
        }
        let manager = manager
            .as_mut()
            .filter(|m| m.live_session_id() == Some(session_id) && m.get_state().is_recording())
            .ok_or("The recording session has ended.")?;
        let state = manager.get_state().clone();
        let mut started = RECORDING
            .reconnect_started
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        if started
            .as_ref()
            .is_some_and(|(owner, _)| Arc::ptr_eq(owner, &state))
        {
            return Err("A device reconnection is already in progress.".into());
        }
        *started = Some((state.clone(), Instant::now()));
        (state, manager.take_reconnect_stream(&source))
    };
    let task = tokio::task::spawn_blocking(move || {
        let result =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| work(&state, &mut streams)));
        let restored = {
            let mut manager = RECORDING
                .recording_manager
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            let mut started = RECORDING
                .reconnect_started
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if started
                .as_ref()
                .is_some_and(|(owner, _)| Arc::ptr_eq(owner, &state))
            {
                *started = None;
            }
            if let Some(manager) = manager
                .as_mut()
                .filter(|m| Arc::ptr_eq(m.get_state(), &state) && state.is_recording())
            {
                if result.is_err() {
                    state.mark_capture_incomplete();
                }
                manager.restore_reconnect_stream(&source, streams);
                true
            } else {
                false
            }
        };
        if !restored {
            return Err("The recording session has ended.".into());
        }
        result.map_err(|_| {
            if state.is_recording() {
                state.report_warning(
                    "An audio device operation failed unexpectedly and some audio may be missing. Try reconnecting the device.",
                );
            }
            "The device reconnection failed unexpectedly.".to_string()
        })
    });
    match tokio::time::timeout(limit, task).await {
        Ok(Ok(result)) => result,
        Ok(Err(error)) => Err(format!("Task join error: {error}")),
        Err(_) => {
            warn!("A device reconnection is taking longer than {limit:?}; it keeps running");
            Err(AUDIO_DEVICE_NOT_RESPONDING.to_string())
        }
    }
}

/// Resolve the transcription provider + model recorded in meeting metadata.
/// When no transcript config exists, recording defaults to Parakeet.
async fn resolve_transcription_info<R: Runtime>(
    app: &AppHandle<R>,
) -> (Option<String>, Option<String>, Option<String>) {
    let Ok(route) = transcription::engine::live_transcription_route(app).await else {
        return (None, None, None);
    };
    let Some(provider) = route.provider else {
        return (None, None, None);
    };
    let model = route.configured_model.or_else(|| match provider {
        "parakeet" => Some(crate::config::DEFAULT_PARAKEET_MODEL.to_string()),
        "nemotron" => Some(crate::nemotron_engine::nemotron_engine::NEMOTRON_MODEL.to_string()),
        _ => None,
    });
    let language_preference = crate::get_language_preference_internal();
    let source_language = super::common::transcription_source_language_hint(
        language_preference.as_deref(),
    )
    .or_else(|| {
        (provider == "nemotron")
            .then(|| {
                super::transcription::nemotron_provider::resolve_requested_language(
                    language_preference.as_deref(),
                    sys_locale::get_locale().as_deref(),
                )
                .ok()
            })
            .flatten()
    });

    (Some(provider.to_string()), model, source_language)
}

/// Beta (opt-in, default off): toggle energy-based "Me"/"Participants" source
/// attribution. Applies to segments transcribed after the change.
#[tauri::command]
pub async fn set_source_attribution_enabled<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    enabled: bool,
) -> Result<(), String> {
    let _change = crate::behavior_settings::CHANGE_LOCK.lock().await;
    apply_source_attribution(&app, enabled).await
}

/// Shared by the command and the hand-over of the webview's old values.
pub(crate) async fn apply_source_attribution<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    enabled: bool,
) -> Result<(), String> {
    let app = app.clone();
    // Stored first: a failed save leaves the running value as it is.
    tauri::async_runtime::spawn_blocking(move || {
        crate::behavior_settings::save_source_attribution(&app, enabled)
    })
    .await
    .map_err(|_| "Could not save the setting".to_string())??;
    crate::audio::transcription::worker::SOURCE_ATTRIBUTION_ENABLED
        .store(enabled, Ordering::Relaxed);
    info!("Source attribution set to {enabled}");
    Ok(())
}

/// Beta (opt-in, default off): allow hosted whole-file transcription providers
/// for import and retranscription. Live recording remains local-only.
#[tauri::command]
pub async fn set_cloud_transcription_enabled<R: tauri::Runtime>(
    app: tauri::AppHandle<R>,
    enabled: bool,
) -> Result<(), String> {
    let _change = crate::behavior_settings::CHANGE_LOCK.lock().await;
    apply_cloud_transcription(&app, enabled).await
}

/// Shared by the command and the hand-over of the webview's old values.
pub(crate) async fn apply_cloud_transcription<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    enabled: bool,
) -> Result<(), String> {
    let app = app.clone();
    // Stored first: a failed save leaves the running value as it is.
    tauri::async_runtime::spawn_blocking(move || {
        crate::behavior_settings::save_cloud_transcription(&app, enabled)
    })
    .await
    .map_err(|_| "Could not save the setting".to_string())??;
    RECORDING
        .cloud_transcription_enabled
        .store(enabled, Ordering::Relaxed);
    info!("Cloud transcription set to {enabled}");
    Ok(())
}

/// Applies the stored value at start-up (no persistence).
pub(crate) fn set_cloud_transcription_runtime(enabled: bool) {
    RECORDING
        .cloud_transcription_enabled
        .store(enabled, Ordering::Relaxed);
}

pub(crate) fn cloud_transcription_enabled() -> bool {
    RECORDING
        .cloud_transcription_enabled
        .load(Ordering::Relaxed)
}

#[cfg(test)]
mod start_halt_tests {
    use super::capture_halted_during_start;
    use crate::audio::recording_state::{AudioError, RecordingState};

    #[test]
    fn a_healthy_start_is_committed() {
        let state = RecordingState::new();
        state.start_recording().unwrap();
        assert!(!capture_halted_during_start(&state));
        // Recoverable glitches alone do not discard a start.
        state.report_error(AudioError::BufferOverflow);
        assert!(!capture_halted_during_start(&state));
    }

    #[test]
    fn a_fatal_capture_error_during_the_model_load_discards_the_start() {
        let state = RecordingState::new();
        state.start_recording().unwrap();
        state.report_error(AudioError::PermissionDenied);
        assert!(capture_halted_during_start(&state));
    }

    #[test]
    fn a_burst_of_recoverable_errors_that_halts_capture_discards_the_start() {
        let state = RecordingState::new();
        state.start_recording().unwrap();
        for _ in 0..10 {
            state.report_error(AudioError::StreamFailed);
        }
        // The last error is recoverable, but capture has stopped itself.
        assert!(!state.has_fatal_error());
        assert!(capture_halted_during_start(&state));
    }
}

#[cfg(test)]
mod reconnect_tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Duration;
    use tauri::Listener;

    const RECONNECT_SOURCE: RecordingDeviceType = RecordingDeviceType::System;

    #[tokio::test]
    async fn stop_persists_and_emits_once_while_reconnect_is_blocked() {
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("test.sqlite");
        let db_manager = crate::database::manager::DatabaseManager::new_isolated(
            database.to_str().unwrap(),
            root.path().join("absent.sqlite").to_str().unwrap(),
        )
        .await
        .unwrap();
        let pool = db_manager.pool().clone();
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().identifier =
            format!("net.example.clawscribe.test.{}", uuid::Uuid::new_v4());
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::default().build())
            .manage(crate::knowledge::KnowledgeState::default())
            .manage(crate::state::AppState { db_manager })
            .build(context)
            .unwrap();
        let events = Arc::new(Mutex::new(Vec::<serde_json::Value>::new()));
        let received = events.clone();
        app.listen("recording-stopped", move |event| {
            received
                .lock()
                .unwrap()
                .push(serde_json::from_str(event.payload()).unwrap());
        });
        let _restore = Restore(take_recording_for_stop());
        let _flags = RestoreStopGlobals::take();
        let mut manager = RecordingManager::new();
        let (startup, sink) = prepare_live_recording(
            &app.state::<crate::knowledge::KnowledgeState>(),
            &mut manager,
            false,
        )
        .unwrap();
        let audio = manager.start_audio_fixture(root.path().to_owned());
        let recording_id = manager.recording_id().unwrap().to_owned();
        let folder = manager.get_meeting_folder().unwrap();
        audio
            .send(super::super::recording_state::AudioChunk {
                data: vec![0.05; 4_800],
                sample_rate: 48_000,
                timestamp: 0.0,
                chunk_id: 0,
                device_type: RecordingDeviceType::Microphone,
            })
            .await
            .unwrap();
        drop(audio);
        startup.commit();
        store_recording_manager(manager);
        publish_active_recording(&sink, None);

        let (release, wait) = mpsc::channel::<()>();
        let id = sink.session_id.clone();
        let stalled = tokio::spawn(async move {
            with_reconnect_streams(
                Duration::from_secs(30),
                &id,
                RECONNECT_SOURCE,
                move |_, _| {
                    wait.recv().unwrap();
                },
            )
            .await
        });
        until(|| reconnect_age(&sink.capture).is_some()).await;
        let result = tokio::time::timeout(
            Duration::from_secs(15),
            stop_recording_session(app.handle().clone(), None, None),
        )
        .await
        .unwrap();
        assert_eq!(result, Ok(true));
        assert!(!stalled.is_finished());
        assert!(!sink.capture.is_recording());
        assert!(RECORDING.recording_manager.lock().unwrap().is_none());
        assert_eq!(
            get_recording_state().await["last_stop_outcome"]["library_save_failed"],
            false
        );
        {
            let events = events.lock().unwrap();
            assert_eq!(events.len(), 1);
            assert_eq!(events[0]["meeting_id"], recording_id);
            assert_eq!(events[0]["library_save_failed"], false);
            // The audio is finished after the slot is released.
            assert_eq!(events[0]["audio_pending"], true);
            assert!(events[0]["audio_saved"].is_null());
        }
        assert!(super::super::background_save::wait_idle(Duration::from_secs(30)).await);
        assert!(folder.join("audio.mp4").is_file());

        release.send(()).unwrap();
        assert_eq!(
            stalled.await.unwrap().unwrap_err(),
            "The recording session has ended."
        );
        assert!(RECORDING.recording_manager.lock().unwrap().is_none());
        assert_eq!(events.lock().unwrap().len(), 1);
        let count = sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM meetings WHERE id = ?")
            .bind(recording_id)
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 1);
    }

    struct RestoreStopGlobals(Option<ActiveRecording>, Option<LastStopOutcome>, bool, bool);
    impl RestoreStopGlobals {
        fn take() -> Self {
            Self(
                RECORDING
                    .active_capture
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take(),
                RECORDING
                    .last_stop_outcome
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take(),
                RECORDING.is_recording.swap(true, Ordering::SeqCst),
                RECORDING.live_transcription.swap(false, Ordering::SeqCst),
            )
        }
    }
    impl Drop for RestoreStopGlobals {
        fn drop(&mut self) {
            *RECORDING
                .active_capture
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = self.0.take();
            *RECORDING
                .last_stop_outcome
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = self.1.take();
            RECORDING.is_recording.store(self.2, Ordering::SeqCst);
            RECORDING.live_transcription.store(self.3, Ordering::SeqCst);
        }
    }

    /// Restores the process-wide recording manager after a test.
    struct Restore(Option<RecordingManager>);
    impl Drop for Restore {
        fn drop(&mut self) {
            *RECORDING
                .recording_manager
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = self.0.take();
        }
    }

    fn new_recording() -> (
        RecordingManager,
        super::super::recording_manager::LiveTranscriptSink,
    ) {
        let mut manager = RecordingManager::new();
        let runtime = crate::knowledge::KnowledgeState::default();
        let (startup, sink) = prepare_live_recording(&runtime, &mut manager, true).unwrap();
        startup.commit();
        sink.capture.start_recording().unwrap();
        (manager, sink)
    }

    #[tokio::test]
    async fn recovery_and_release_protect_only_the_active_capture_folder() {
        use crate::audio::{
            audio_spool::release_recovered_capture, incremental_saver::recover_interrupted_audio,
            interrupted::ActiveFolder, recording_state::AudioChunk,
            transcription::queue::recording_audio_queue,
        };

        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let active = tempfile::tempdir().unwrap();
        let interrupted = tempfile::tempdir().unwrap();
        for folder in [active.path(), interrupted.path()] {
            let (writer, _, _) = recording_audio_queue(folder).unwrap();
            writer
                .send(AudioChunk {
                    data: vec![0.05; 4_800],
                    sample_rate: 48_000,
                    timestamp: 0.0,
                    chunk_id: 0,
                    device_type: RecordingDeviceType::System,
                })
                .await
                .unwrap();
        }
        let (_manager, sink) = new_recording();
        let _flags = RestoreStopGlobals::take();
        *RECORDING.active_capture.lock().unwrap() = Some(ActiveRecording {
            sink,
            recording_id: None,
            folder: Some(active.path().to_owned()),
            default_meeting_name: None,
            meeting_name: None,
        });

        let owner = active_recording_folder();
        assert_eq!(owner, ActiveFolder::Folder(active.path().to_owned()));
        assert!(owner.protects(active.path()));
        assert!(!owner.protects(interrupted.path()));
        let result = recover_interrupted_audio(active.path().to_string_lossy().into_owned()).await;
        assert!(matches!(result, Err(message) if message.contains("Stop recording")));
        let result = release_recovered_capture(active.path()).await;
        assert!(matches!(result, Err(message) if message.contains("Stop recording")));

        let recovered =
            recover_interrupted_audio(interrupted.path().to_string_lossy().into_owned())
                .await
                .unwrap();
        assert_eq!(recovered.status, "success");
        assert!(std::path::Path::new(&recovered.audio_file_path.unwrap()).is_file());
        release_recovered_capture(interrupted.path()).await.unwrap();
        assert!(!interrupted.path().join(".audio-spool").exists());
        assert!(active
            .path()
            .join(".audio-spool/00000000000000000000.chunk")
            .is_file());
        assert_eq!(std::fs::read_dir(active.path()).unwrap().count(), 1);
    }

    fn install_manager() -> (Restore, super::super::recording_manager::LiveTranscriptSink) {
        let (manager, sink) = new_recording();
        let restore = Restore(
            RECORDING
                .recording_manager
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .replace(manager),
        );
        (restore, sink)
    }

    #[test]
    fn a_changed_default_output_marks_a_gap_and_reconnects_to_the_new_default_at_once() {
        let (mut manager, sink) = new_recording();
        let mut available = std::collections::HashSet::new();
        assert!(!sink.capture.capture_incomplete());
        apply_device_event(
            &mut manager,
            DeviceEvent::DefaultDeviceChanged {
                device_name: "Synthetic headset".into(),
                device_type: DeviceMonitorType::SystemAudio,
            },
            &mut available,
        );
        // The capture records the switch as a gap.
        assert!(sink.capture.capture_incomplete());
        // The system source waits for the new default, not the old device...
        let missing = sink.capture.disconnected_devices();
        assert_eq!(missing.len(), 1);
        assert_eq!(missing[0].0.name, "Synthetic headset");
        assert_eq!(missing[0].1, RecordingDeviceType::System);
        // ...and is reopened on this pass, without the reconnect backoff.
        assert!(available.contains(&(
            "Synthetic headset".to_string(),
            DeviceMonitorType::SystemAudio
        )));
    }

    use super::super::background_save::{self, test_gate};

    struct SaveFixture {
        app: tauri::App<tauri::test::MockRuntime>,
        pool: sqlx::SqlitePool,
        root: tempfile::TempDir,
        finished: Arc<Mutex<Vec<serde_json::Value>>>,
    }

    async fn save_fixture() -> SaveFixture {
        let root = tempfile::tempdir().unwrap();
        let database = root.path().join("test.sqlite");
        let db_manager = crate::database::manager::DatabaseManager::new_isolated(
            database.to_str().unwrap(),
            root.path().join("absent.sqlite").to_str().unwrap(),
        )
        .await
        .unwrap();
        let pool = db_manager.pool().clone();
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().identifier =
            format!("net.example.clawscribe.test.{}", uuid::Uuid::new_v4());
        let app = tauri::test::mock_builder()
            .plugin(tauri_plugin_store::Builder::default().build())
            .manage(crate::knowledge::KnowledgeState::default())
            .manage(crate::state::AppState { db_manager })
            .build(context)
            .unwrap();
        let finished = Arc::new(Mutex::new(Vec::new()));
        let received = finished.clone();
        app.listen(background_save::FINISHED_EVENT, move |event| {
            received
                .lock()
                .unwrap()
                .push(serde_json::from_str(event.payload()).unwrap());
        });
        SaveFixture {
            app,
            pool,
            root,
            finished,
        }
    }

    /// Records a short synthetic capture into its own folder under `root`
    /// and stops it. Returns the meeting id and folder.
    async fn record_and_stop(
        fixture: &SaveFixture,
        name: &str,
        gate: Option<test_gate::Gate>,
    ) -> (String, std::path::PathBuf) {
        let mut manager = RecordingManager::new();
        let (startup, sink) = prepare_live_recording(
            &fixture.app.state::<crate::knowledge::KnowledgeState>(),
            &mut manager,
            false,
        )
        .unwrap();
        let audio = manager.start_audio_fixture(fixture.root.path().join(name));
        let recording_id = manager.recording_id().unwrap().to_owned();
        let folder = manager.get_meeting_folder().unwrap();
        for chunk_id in 0..4 {
            audio
                .send(super::super::recording_state::AudioChunk {
                    data: vec![0.05; 4_800],
                    sample_rate: 48_000,
                    timestamp: chunk_id as f64 * 0.1,
                    chunk_id,
                    device_type: RecordingDeviceType::Microphone,
                })
                .await
                .unwrap();
        }
        drop(audio);
        startup.commit();
        store_recording_manager(manager);
        publish_active_recording(&sink, None);
        *RECORDING.recording_job.lock().unwrap() = Some(Arc::new(
            crate::audio::inference::claim_job().expect("the recording slot is free"),
        ));
        RECORDING.is_recording.store(true, Ordering::SeqCst);
        if let Some(gate) = gate {
            test_gate::set(&folder, gate);
        }
        let stopped = tokio::time::timeout(
            Duration::from_secs(30),
            stop_recording_session(fixture.app.handle().clone(), None, None),
        )
        .await
        .unwrap();
        assert_eq!(stopped, Ok(true));
        (recording_id, folder)
    }

    async fn audio_save_failed(pool: &sqlx::SqlitePool, meeting_id: &str) -> bool {
        sqlx::query_scalar::<_, bool>(
            "SELECT audio_save_failed FROM recording_outcomes WHERE meeting_id = ?",
        )
        .bind(meeting_id)
        .fetch_one(pool)
        .await
        .unwrap()
    }

    fn has_spool(folder: &std::path::Path) -> bool {
        std::fs::read_dir(folder.join(".audio-spool"))
            .map(|entries| {
                entries
                    .flatten()
                    .any(|entry| entry.path().extension().and_then(|e| e.to_str()) == Some("chunk"))
            })
            .unwrap_or(false)
    }

    /// The recovery scan over the fixture root, with the library's folders.
    async fn scan_reasons(
        fixture: &SaveFixture,
        folder: &std::path::Path,
        meeting_id: &str,
    ) -> Option<(Vec<&'static str>, Option<String>)> {
        use super::super::interrupted::{folder_key, scan, ActiveFolder, Limits, ScanInput};
        let roots = vec![fixture.root.path().to_owned()];
        let registered =
            std::collections::HashMap::from([(folder_key(folder), meeting_id.to_owned())]);
        let ids = std::collections::HashSet::from([meeting_id.to_owned()]);
        let deleted = std::collections::HashSet::new();
        let result = scan(&ScanInput {
            roots: &roots,
            kept: &[],
            registered: &registered,
            registered_ids: &ids,
            deleted: &deleted,
            active: ActiveFolder::None,
            limits: Limits::default(),
        });
        // The scan reports the folder as the file system spells it, while the
        // temporary folder can be spelled with Windows short names.
        let spelled = |path: &std::path::Path| {
            folder_key(&std::fs::canonicalize(path).unwrap_or_else(|_| path.to_owned()))
        };
        let wanted = spelled(folder);
        result
            .recordings
            .into_iter()
            // Both fixture recordings share a folder name under different
            // parents: match the whole folder.
            .find(|found| spelled(std::path::Path::new(&found.folder)) == wanted)
            .map(|found| (found.reasons, found.registered_meeting_id))
    }

    #[tokio::test]
    async fn stop_frees_the_slot_while_a_slow_encode_runs_and_both_meetings_finish() {
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let _restore = Restore(take_recording_for_stop());
        let _flags = RestoreStopGlobals::take();
        let fixture = save_fixture().await;

        let (release, hold) = mpsc::channel::<()>();
        let (first_id, first) =
            record_and_stop(&fixture, "first", Some(test_gate::Gate::Hold(hold))).await;
        // Stop has returned and the encode of the first is held.
        assert!(RECORDING.recording_job.lock().unwrap().is_none());
        assert!(
            crate::audio::inference::claim_job().is_ok(),
            "the slot is free"
        );
        assert!(background_save::protects(&first));
        assert!(background_save::meeting_ids().contains(&first_id));
        assert!(
            audio_save_failed(&fixture.pool, &first_id).await,
            "pending in the library"
        );
        assert!(!first.join("audio.mp4").exists());
        assert!(
            has_spool(&first),
            "raw capture kept while the audio is pending"
        );
        // Playback and recovery refuse the folder instead of racing the encode.
        let playback = crate::audio::incremental_saver::resolve_audio_file_or_recover(&first).await;
        assert_eq!(playback.unwrap_err(), background_save::STILL_SAVING);
        // On disk the folder is already repairable, which is what a crash now
        // would leave; the scan command leaves it out while it is registered.
        let (reasons, _) = scan_reasons(&fixture, &first, &first_id).await.unwrap();
        assert_eq!(reasons, vec!["unfinished_audio"]);

        // A second recording starts, writes its own folder and stops meanwhile.
        let (second_id, second) = record_and_stop(&fixture, "second", None).await;
        assert_ne!(first, second);
        let finished_second = tokio::time::timeout(Duration::from_secs(30), async {
            while !second.join("audio.mp4").is_file() || background_save::protects(&second) {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await;
        assert!(
            finished_second.is_ok(),
            "the second save does not wait for the first"
        );
        assert!(!first.join("audio.mp4").exists());
        assert!(has_spool(&first));

        release.send(()).unwrap();
        assert!(background_save::wait_idle(Duration::from_secs(30)).await);
        for (id, folder) in [(&first_id, &first), (&second_id, &second)] {
            assert!(folder.join("audio.mp4").is_file());
            assert!(!audio_save_failed(&fixture.pool, id).await);
            assert!(
                !has_spool(folder),
                "raw capture released after verified audio"
            );
            assert!(!folder.join(".audio-finalizing.mp4").exists());
            assert!(scan_reasons(&fixture, folder, id).await.is_none());
        }
        let finished = fixture.finished.lock().unwrap();
        assert_eq!(finished.len(), 2);
        assert!(finished.iter().all(|event| event["audio_saved"] == true));
    }

    #[tokio::test]
    async fn a_failed_encode_or_verification_keeps_the_capture_for_recovery() {
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let _restore = Restore(take_recording_for_stop());
        let _flags = RestoreStopGlobals::take();
        let fixture = save_fixture().await;

        for (name, gate) in [
            ("encode-fails", test_gate::Gate::FailEncode),
            ("verify-fails", test_gate::Gate::FailVerify),
        ] {
            let (id, folder) = record_and_stop(&fixture, name, Some(gate)).await;
            assert!(background_save::wait_idle(Duration::from_secs(30)).await);
            assert!(has_spool(&folder), "{name}: raw capture kept");
            assert!(!folder.join("audio.mp4").exists(), "{name}: no audio file");
            assert!(!folder.join(".audio-finalizing.mp4").exists());
            assert!(audio_save_failed(&fixture.pool, &id).await);
            let (reasons, registered) = scan_reasons(&fixture, &folder, &id)
                .await
                .expect("the recovery scan offers the folder");
            assert!(reasons.contains(&"unfinished_audio"), "{name}: {reasons:?}");
            assert_eq!(registered.as_deref(), Some(id.as_str()));
        }
        let finished = fixture.finished.lock().unwrap();
        assert_eq!(finished.len(), 2);
        assert!(finished.iter().all(|event| event["audio_saved"] == false
            && event["message"]
                .as_str()
                .is_some_and(|m| m.contains("Interrupted recordings"))));
    }

    #[tokio::test]
    async fn a_kill_after_the_library_commit_leaves_a_repairable_meeting() {
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let _restore = Restore(take_recording_for_stop());
        let _flags = RestoreStopGlobals::take();
        let fixture = save_fixture().await;

        let (id, folder) =
            record_and_stop(&fixture, "killed", Some(test_gate::Gate::Abandon)).await;
        assert!(background_save::wait_idle(Duration::from_secs(30)).await);
        assert!(has_spool(&folder));
        assert!(!folder.join("audio.mp4").exists());
        assert!(audio_save_failed(&fixture.pool, &id).await);
        let (reasons, registered) = scan_reasons(&fixture, &folder, &id)
            .await
            .expect("the recovery scan offers the folder");
        assert_eq!(reasons, vec!["unfinished_audio"]);
        assert_eq!(registered.as_deref(), Some(id.as_str()));
        // The existing recovery turns the kept capture into audio.
        let recovered = crate::audio::incremental_saver::recover_interrupted_audio(
            folder.to_string_lossy().into_owned(),
        )
        .await
        .unwrap();
        assert_eq!(recovered.status, "success");
        assert!(fixture.finished.lock().unwrap().is_empty());
    }

    async fn until(mut condition: impl FnMut() -> bool) {
        tokio::time::timeout(Duration::from_secs(5), async {
            while !condition() {
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        })
        .await
        .expect("condition was not reached");
    }

    #[tokio::test]
    async fn a_second_reconnection_is_refused_until_the_stream_handles_return() {
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let (_restore, sink) = install_manager();
        let (release, wait) = mpsc::channel::<()>();
        let id = sink.session_id.clone();
        let first = tokio::spawn(async move {
            with_reconnect_streams(
                Duration::from_secs(5),
                &id,
                RECONNECT_SOURCE,
                move |_, _| {
                    // Stop can still reach the pipeline and saver.
                    let manager = RECORDING
                        .recording_manager
                        .try_lock()
                        .unwrap_or_else(|_| panic!("manager lock held"));
                    assert!(manager.is_some());
                    drop(manager);
                    wait.recv().unwrap();
                    7
                },
            )
            .await
        });
        until(|| reconnect_age(&sink.capture).is_some()).await;
        let second = with_reconnect_streams(
            Duration::from_secs(5),
            &sink.session_id,
            RECONNECT_SOURCE,
            |_, _| (),
        )
        .await;
        assert_eq!(
            second.unwrap_err(),
            "A device reconnection is already in progress."
        );
        release.send(()).unwrap();
        assert_eq!(first.await.unwrap().unwrap(), 7);
        assert!(reconnect_age(&sink.capture).is_none());
    }

    #[tokio::test]
    async fn a_stale_session_cannot_reconnect_the_current_recording() {
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let (_restore, _sink) = install_manager();
        let result = with_reconnect_streams(
            Duration::from_secs(5),
            "stale-session",
            RECONNECT_SOURCE,
            |_, _| panic!("a stale session must not run device work"),
        )
        .await;
        assert_eq!(result.unwrap_err(), "The recording session has ended.");
    }

    #[tokio::test]
    async fn a_failing_or_panicking_reconnection_still_returns_the_stream_handles() {
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let (_restore, sink) = install_manager();
        let failed = with_reconnect_streams(
            Duration::from_secs(5),
            &sink.session_id,
            RECONNECT_SOURCE,
            |_, _| Err::<(), _>("device unavailable"),
        )
        .await;
        assert_eq!(failed.unwrap().unwrap_err(), "device unavailable");
        assert!(reconnect_age(&sink.capture).is_none());

        let warnings = Arc::new(Mutex::new(Vec::<String>::new()));
        let reported = warnings.clone();
        sink.capture.set_warning_callback(move |message| {
            reported.lock().unwrap().push(message.to_owned());
        });
        let panicked = with_reconnect_streams(
            Duration::from_secs(5),
            &sink.session_id,
            RECONNECT_SOURCE,
            |_, _| panic!("synthetic device panic"),
        )
        .await;
        assert_eq!(
            panicked.unwrap_err(),
            "The device reconnection failed unexpectedly."
        );
        assert!(sink.capture.capture_incomplete());
        assert_eq!(warnings.lock().unwrap().len(), 1);
        assert!(reconnect_age(&sink.capture).is_none());
        assert!(with_reconnect_streams(
            Duration::from_secs(5),
            &sink.session_id,
            RECONNECT_SOURCE,
            |_, _| ()
        )
        .await
        .is_ok());
    }

    #[tokio::test]
    async fn stop_freezes_capture_and_keeps_queued_audio_during_a_stalled_reconnect() {
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let (_restore, sink) = install_manager();
        let (audio_sender, mut audio_receiver) = tokio::sync::mpsc::channel(1);
        sink.capture.set_audio_sender(audio_sender);
        sink.capture
            .send_audio_chunk(super::super::recording_state::AudioChunk {
                data: vec![0.25, -0.25],
                sample_rate: 48_000,
                timestamp: 0.0,
                chunk_id: 0,
                device_type: super::super::recording_state::DeviceType::Microphone,
            })
            .unwrap();

        let (release, wait) = mpsc::channel::<()>();
        let id = sink.session_id.clone();
        let stalled = tokio::spawn(async move {
            with_reconnect_streams(
                Duration::from_secs(5),
                &id,
                RECONNECT_SOURCE,
                move |_, _| wait.recv().unwrap(),
            )
            .await
        });
        until(|| reconnect_age(&sink.capture).is_some()).await;
        let mut stopped = take_recording_for_stop().unwrap();
        stopped.stop_streams_and_force_flush().await.unwrap();
        assert!(!sink.capture.is_recording());
        assert_eq!(audio_receiver.try_recv().unwrap().data, [0.25, -0.25]);
        assert!(audio_receiver.recv().await.is_none());
        assert!(take_recording_for_stop().is_none());
        assert!(!stalled.is_finished());

        let (new_manager, new_sink) = new_recording();
        store_recording_manager(new_manager);
        let (release_new, wait_new) = mpsc::channel::<()>();
        let id = new_sink.session_id.clone();
        let next = tokio::spawn(async move {
            with_reconnect_streams(
                Duration::from_secs(5),
                &id,
                RECONNECT_SOURCE,
                move |_, _| wait_new.recv().unwrap(),
            )
            .await
        });
        until(|| reconnect_age(&new_sink.capture).is_some()).await;
        release.send(()).unwrap();
        assert_eq!(
            stalled.await.unwrap().unwrap_err(),
            "The recording session has ended."
        );
        assert!(
            reconnect_age(&new_sink.capture).is_some(),
            "the late result must not clear the new reconnect"
        );
        release_new.send(()).unwrap();
        next.await.unwrap().unwrap();
        assert!(Arc::ptr_eq(
            take_recording_for_stop().unwrap().get_state(),
            &new_sink.capture
        ));
    }

    #[tokio::test]
    async fn a_reconnect_timeout_returns_an_error_and_leaves_capture_available() {
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let (_restore, sink) = install_manager();
        let (release, wait) = mpsc::channel::<()>();
        let result = with_reconnect_streams(
            Duration::from_millis(50),
            &sink.session_id,
            RECONNECT_SOURCE,
            move |_, _| {
                wait.recv().unwrap();
            },
        )
        .await;
        assert_eq!(result.unwrap_err(), AUDIO_DEVICE_NOT_RESPONDING);
        assert!(reconnect_age(&sink.capture).is_some());
        assert!(sink.capture.is_recording());
        assert!(RECORDING.recording_manager.lock().unwrap().is_some());
        release.send(()).unwrap();
        until(|| reconnect_age(&sink.capture).is_none()).await;
    }

    #[tokio::test]
    async fn session_metadata_and_notes_stay_available_during_a_reconnection() {
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let (_restore, sink) = install_manager();
        struct RestoreCapture(Option<ActiveRecording>, bool);
        impl Drop for RestoreCapture {
            fn drop(&mut self) {
                *RECORDING
                    .active_capture
                    .lock()
                    .unwrap_or_else(|e| e.into_inner()) = self.0.take();
                RECORDING.is_recording.store(self.1, Ordering::SeqCst);
            }
        }
        let id = sink.session_id.clone();
        let capture = sink.capture.clone();
        capture.pause_recording().unwrap();
        capture.report_warning("Synthetic backend warning");
        let _capture = RestoreCapture(
            RECORDING
                .active_capture
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .replace(ActiveRecording {
                    sink,
                    recording_id: Some("synthetic-recording".into()),
                    folder: Some("synthetic-folder".into()),
                    default_meeting_name: Some("Synthetic meeting".into()),
                    meeting_name: Some("Synthetic meeting".into()),
                }),
            RECORDING.is_recording.swap(true, Ordering::SeqCst),
        );
        let (release, wait) = mpsc::channel::<()>();
        let reconnect_id = id.clone();
        let reconnect = tokio::spawn(async move {
            with_reconnect_streams(
                Duration::from_secs(5),
                &reconnect_id,
                RECONNECT_SOURCE,
                move |_, _| {
                    wait.recv().unwrap();
                },
            )
            .await
        });
        until(|| reconnect_age(&capture).is_some()).await;
        let state = get_recording_state().await;
        assert_eq!(state["session_id"], id.as_str());
        assert_eq!(state["is_paused"], true);
        assert_eq!(active_bookmark_session().as_deref(), Some(id.as_str()));
        assert_eq!(calendar_recording_id(&id).unwrap(), "synthetic-recording");
        let (recording_id, folder, seconds) = bookmark_position(&id).unwrap();
        assert_eq!(recording_id, "synthetic-recording");
        assert_eq!(folder, "synthetic-folder");
        assert!((seconds - capture.get_active_recording_duration().unwrap()).abs() < 0.05);
        assert_eq!(
            get_recording_meeting_name().await.unwrap().as_deref(),
            Some("Synthetic meeting")
        );
        assert_eq!(
            capture_snapshot(&id).unwrap().health.warnings,
            ["Synthetic backend warning"]
        );
        assert!(bookmark_position("stale-session").is_err());
        release.send(()).unwrap();
        reconnect.await.unwrap().unwrap();
    }

    #[test]
    fn automatic_reconnect_backs_off_after_failed_checks() {
        let start = Instant::now();
        let mut retry = ReconnectBackoff::new(start);
        assert_eq!(retry.next_check - start, Duration::from_secs(12));
        for seconds in [24, 48, 60, 60] {
            let completed = retry.next_check + Duration::from_secs(2);
            retry.retry_later(completed);
            assert_eq!(retry.next_check - completed, Duration::from_secs(seconds));
        }
    }
}

#[cfg(test)]
mod startup_guard_tests {
    use super::start_allowed;

    #[tokio::test]
    async fn starting_recording_keeps_recovery_away_from_the_spool() {
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let root = tempfile::tempdir().unwrap();
        let spool = root.path().join(".audio-spool");
        std::fs::create_dir(&spool).unwrap();
        let chunk = spool.join("00000000000000000000.chunk");
        std::fs::write(&chunk, b"synthetic capture prefix").unwrap();
        let _starting = super::StartingState::claim().unwrap();
        let owner = super::active_recording_folder();
        assert_eq!(owner, crate::audio::interrupted::ActiveFolder::Unknown);
        assert!(owner.protects(root.path()));
        let result = crate::audio::incremental_saver::recover_audio_in_folder(
            root.path().to_string_lossy().into_owned(),
        )
        .await;
        assert!(matches!(result, Err(message) if message.contains("Stop recording")));
        let result = crate::audio::incremental_saver::recover_interrupted_audio(
            root.path().to_string_lossy().into_owned(),
        )
        .await;
        assert!(matches!(result, Err(message) if message.contains("Stop recording")));
        let result = crate::audio::audio_spool::release_recovered_capture(root.path()).await;
        assert!(matches!(result, Err(message) if message.contains("Stop recording")));
        assert_eq!(std::fs::read(&chunk).unwrap(), b"synthetic capture prefix");
        assert_eq!(std::fs::read_dir(root.path()).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn recording_cannot_start_after_the_database_failed_to_open() {
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        assert!(start_allowed().is_ok());
        crate::database::setup::set_startup_failed_for_tests(true);
        let refused = start_allowed();
        crate::database::setup::set_startup_failed_for_tests(false);
        assert!(refused.unwrap_err().contains("meeting database"));
        assert!(start_allowed().is_ok());
    }
}

/// Test-only access for the capture smoke in `audio/capture_smoke.rs`. It
/// reaches the private Stop and lifecycle state without changing them.
#[cfg(test)]
pub(super) mod smoke_hooks {
    use super::*;

    /// The production Stop, exactly as the stop command calls it.
    pub(in crate::audio) async fn stop<R: Runtime>(app: AppHandle<R>) -> Result<bool, String> {
        stop_recording_session(app, None, None).await
    }

    /// The pause-adjusted length of the running recording, as Stop reads it.
    pub(in crate::audio) fn active_seconds() -> Option<f64> {
        RECORDING
            .recording_manager
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .as_ref()
            .and_then(RecordingManager::get_active_recording_duration)
    }

    /// Installs a synthetic audio-only capture the way the save tests do and
    /// returns its audio input, recording ID and folder.
    pub(in crate::audio) fn start_fixture<R: Runtime>(
        app: &AppHandle<R>,
        root: std::path::PathBuf,
    ) -> Result<
        (
            transcription::queue::TranscriptionQueueSender,
            String,
            std::path::PathBuf,
        ),
        String,
    > {
        let mut manager = RecordingManager::new();
        let (startup, sink) = prepare_live_recording(
            &app.state::<crate::knowledge::KnowledgeState>(),
            &mut manager,
            false,
        )?;
        let audio = manager.start_audio_fixture(root);
        let recording_id = manager
            .recording_id()
            .ok_or("The fixture has no recording ID")?
            .to_owned();
        let folder = manager
            .get_meeting_folder()
            .ok_or("The fixture has no recording folder")?;
        startup.commit();
        store_recording_manager(manager);
        publish_active_recording(&sink, None);
        *RECORDING
            .recording_job
            .lock()
            .unwrap_or_else(|e| e.into_inner()) =
            Some(Arc::new(crate::audio::inference::claim_job()?));
        RECORDING.live_transcription.store(false, Ordering::SeqCst);
        RECORDING.is_recording.store(true, Ordering::SeqCst);
        Ok((audio, recording_id, folder))
    }

    /// Clears the process-wide recording state for one smoke run and puts the
    /// previous state back when dropped, so other tests are not disturbed.
    pub(in crate::audio) struct Isolation {
        manager: Option<RecordingManager>,
        active: Option<ActiveRecording>,
        last_outcome: Option<LastStopOutcome>,
        job: Option<Arc<tokio::sync::OwnedSemaphorePermit>>,
        is_recording: bool,
        live_transcription: bool,
    }

    impl Isolation {
        pub(in crate::audio) fn take() -> Self {
            Self {
                manager: take_recording_for_stop(),
                active: RECORDING
                    .active_capture
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take(),
                last_outcome: RECORDING
                    .last_stop_outcome
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take(),
                job: RECORDING
                    .recording_job
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .take(),
                is_recording: RECORDING.is_recording.swap(false, Ordering::SeqCst),
                live_transcription: RECORDING.live_transcription.load(Ordering::SeqCst),
            }
        }
    }

    impl Drop for Isolation {
        fn drop(&mut self) {
            *RECORDING
                .recording_manager
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = self.manager.take();
            *RECORDING
                .active_capture
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = self.active.take();
            *RECORDING
                .last_stop_outcome
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = self.last_outcome.take();
            *RECORDING
                .recording_job
                .lock()
                .unwrap_or_else(|e| e.into_inner()) = self.job.take();
            RECORDING
                .is_recording
                .store(self.is_recording, Ordering::SeqCst);
            RECORDING
                .live_transcription
                .store(self.live_transcription, Ordering::SeqCst);
        }
    }
}
