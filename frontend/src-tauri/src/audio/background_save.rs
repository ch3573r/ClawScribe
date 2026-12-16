//! Finishes a stopped recording's audio after its meeting is in the library.
//!
//! Stop saves the transcript, details and outcome and commits the meeting with
//! its audio marked as not saved (`audio_save_failed`): the state an
//! interrupted save has always left, which the recovery scan lists as
//! unfinished audio of a saved meeting. Stop then frees the recording slot and
//! hands the audio to [`spawn`]: encode into a hidden staged file, verify that
//! the file covers every captured sample, attach it in the library, publish it
//! as `audio.mp4`, and only then remove the raw capture.
//!
//! While that runs the folder is registered here. Recovery, discard, playback
//! and retranscription refuse it with [`STILL_SAVING`] instead of racing the
//! encode, and the recovery scan leaves it out. A crash or kill at any point
//! leaves the committed meeting with its raw capture and no audio file, which
//! the scan offers to repair.

use super::recording_saver::{AudioJob, RecordingSaveReport};
use log::{info, warn};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
#[cfg(test)]
use std::time::Duration;
use std::time::Instant;
use tauri::{AppHandle, Emitter, Manager, Runtime};

/// Returned by playback, export and recovery while the audio is encoded.
pub(crate) const STILL_SAVING: &str =
    "The audio is still being saved. Try again when saving has finished.";

/// Emitted once per background save: `{ meeting_id, audio_saved,
/// audio_save_failed, capture_incomplete, message }`.
pub(crate) const FINISHED_EVENT: &str = "recording-audio-finished";

struct Saving {
    id: u64,
    folder: PathBuf,
    meeting_id: Option<String>,
}

static SAVING: Mutex<Vec<Saving>> = Mutex::new(Vec::new());
static NEXT_ID: AtomicU64 = AtomicU64::new(1);

fn saving() -> MutexGuard<'static, Vec<Saving>> {
    SAVING.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Keeps a folder registered as saving until dropped, including when the
/// task that owns it panics or is dropped.
pub(crate) struct Registration(u64);

impl Registration {
    pub(super) fn new(folder: &Path) -> Self {
        let id = NEXT_ID.fetch_add(1, Ordering::Relaxed);
        saving().push(Saving {
            id,
            folder: folder.to_path_buf(),
            meeting_id: None,
        });
        Self(id)
    }

    fn set_meeting(&self, meeting_id: Option<&str>) {
        if let Some(entry) = saving().iter_mut().find(|entry| entry.id == self.0) {
            entry.meeting_id = meeting_id.map(str::to_owned);
        }
    }
}

impl Drop for Registration {
    fn drop(&mut self) {
        saving().retain(|entry| entry.id != self.0);
    }
}

/// Whether `path` is a folder whose audio is being saved. Touches the file
/// system (folder identity), so call it off the async threads.
pub(crate) fn protects(path: &Path) -> bool {
    let folders: Vec<PathBuf> = saving().iter().map(|entry| entry.folder.clone()).collect();
    folders
        .into_iter()
        .any(|folder| super::interrupted::ActiveFolder::Folder(folder).protects(path))
}

/// Whether any audio is being saved right now. A save registers before Stop
/// frees the recording slot, so a caller that holds the slot and sees `false`
/// here cannot be overtaken by a new save.
pub(crate) fn is_saving() -> bool {
    !saving().is_empty()
}

/// Library meetings whose audio is being saved right now.
pub(crate) fn meeting_ids() -> Vec<String> {
    saving()
        .iter()
        .filter_map(|entry| entry.meeting_id.clone())
        .collect()
}

/// For the meeting page: show "audio is still being saved" instead of a
/// failed save for these meetings, and re-check on [`FINISHED_EVENT`].
#[tauri::command]
pub fn get_meetings_saving_audio() -> Vec<String> {
    meeting_ids()
}

/// The library meeting the audio belongs to, when Stop committed one.
pub(super) struct Commit {
    pub meeting_id: String,
    /// The folder exactly as stored in the library.
    pub folder: String,
}

/// What to do once the audio is attached.
pub(super) struct AfterSave {
    pub wake_notes: bool,
    pub notify_webhook: bool,
}

/// Start finishing the audio. The registration moves with the job, so the
/// folder stays protected until the task ends.
pub(super) fn spawn<R: Runtime>(
    app: AppHandle<R>,
    job: AudioJob,
    commit: Option<Commit>,
    after: AfterSave,
) -> tauri::async_runtime::JoinHandle<()> {
    job.registration
        .set_meeting(commit.as_ref().map(|commit| commit.meeting_id.as_str()));
    #[cfg(test)]
    let gate = test_gate::take(&job.folder);
    tauri::async_runtime::spawn(async move {
        #[cfg(test)]
        let forced = match gate {
            // The process "dies" after the library commit: nothing more happens.
            Some(test_gate::Gate::Abandon) => return,
            Some(test_gate::Gate::Hold(release)) => {
                let _ = tokio::task::spawn_blocking(move || release.recv()).await;
                None
            }
            other => other,
        };
        #[cfg(not(test))]
        let forced: Option<()> = None;
        finish(app, job, commit, after, forced).await;
    })
}

#[cfg(test)]
type Forced = Option<test_gate::Gate>;
#[cfg(not(test))]
type Forced = Option<()>;

async fn finish<R: Runtime>(
    app: AppHandle<R>,
    job: AudioJob,
    commit: Option<Commit>,
    after: AfterSave,
    forced: Forced,
) {
    let started = Instant::now();
    let encoded = job.encode().await;
    #[cfg(test)]
    let encoded = match &forced {
        Some(test_gate::Gate::FailEncode) => {
            if let Ok(staged) = encoded {
                job.discard(staged).await;
            }
            Err("Synthetic encoder failure: unspecified encoder failure".to_string())
        }
        _ => encoded,
    };
    #[cfg(not(test))]
    let _ = forced;
    let encode_time = started.elapsed();

    let verify_started = Instant::now();
    let encoded = match encoded {
        Ok(staged) => {
            let verified = job.verify(&staged).await;
            #[cfg(test)]
            let verified = verified && !matches!(&forced, Some(test_gate::Gate::FailVerify));
            if verified {
                Ok(staged)
            } else {
                job.discard(staged).await;
                Err("encoded audio did not cover the capture".to_string())
            }
        }
        Err(error) => Err(error),
    };
    let verify_time = verify_started.elapsed();

    // Attach in the library before the file becomes visible. A crash between
    // the two leaves a saved meeting with its raw capture and no audio file,
    // which the recovery scan offers to repair.
    let library_started = Instant::now();
    let pool = app
        .try_state::<crate::state::AppState>()
        .map(|state| state.db_manager.pool().clone());
    let mut attached = false;
    let encoded = match (encoded, &commit) {
        (Ok(staged), Some(commit)) => {
            match pool.as_ref() {
                Some(pool) => attached = attach(pool, commit, staged.gaps).await,
                None => warn!("The library is unavailable; the audio stays unattached"),
            }
            if attached {
                Ok(staged)
            } else {
                job.discard(staged).await;
                Err("The saved meeting could not be updated".to_string())
            }
        }
        (encoded, _) => encoded,
    };
    let library_time = library_started.elapsed();

    let publish_started = Instant::now();
    let meeting_name = job.meeting_name().map(str::to_owned);
    // Without a library meeting the folder is recovered as a whole later, as
    // before; with one, the raw capture goes only once the audio is attached.
    let release_capture = commit.is_none() || attached;
    let report = job.publish(encoded, release_capture).await;
    let publish_time = publish_started.elapsed();
    let saved = report.audio_path.is_some();

    if attached && !saved {
        // The file could not be published after all: say so in the library.
        if let (Some(pool), Some(commit)) = (pool.as_ref(), &commit) {
            detach(pool, &commit.meeting_id).await;
        }
    }
    info!(
        "Background audio save {} in {} ms (encode {} ms, verify {} ms, library {} ms, publish and cleanup {} ms)",
        if saved { "finished" } else { "failed" },
        started.elapsed().as_millis(),
        encode_time.as_millis(),
        verify_time.as_millis(),
        library_time.as_millis(),
        publish_time.as_millis(),
    );

    report_finished(&app, &report, commit.as_ref(), meeting_name.as_deref());
    if saved && attached {
        if let Some(commit) = &commit {
            if after.notify_webhook {
                crate::webhook::recording_saved(&app, &commit.meeting_id);
            }
            if after.wake_notes {
                super::recording_commands::wake_saved_recording_summary(
                    &app,
                    commit.meeting_id.clone(),
                );
            }
        }
    }
}

fn report_finished<R: Runtime>(
    app: &AppHandle<R>,
    report: &RecordingSaveReport,
    commit: Option<&Commit>,
    meeting_name: Option<&str>,
) {
    let saved = report.audio_path.is_some();
    if saved {
        let folder = report
            .audio_path
            .as_deref()
            .and_then(|path| Path::new(path).parent());
        let _ = app.emit(
            "recording-saved",
            serde_json::json!({
                "audio_file": report.audio_path,
                "transcript_file": folder.map(|folder| folder.join("transcripts.json")),
                "meeting_name": meeting_name,
                "meeting_folder": folder,
            }),
        );
    }
    let message = if saved {
        None
    } else {
        Some("The audio could not be saved. Open Interrupted recordings to recover it.")
    };
    if !report.warnings().is_empty() {
        let _ = app.emit("recording-warning", report.warnings().join(" "));
    }
    let _ = app.emit(
        FINISHED_EVENT,
        serde_json::json!({
            "meeting_id": commit.map(|commit| commit.meeting_id.as_str()),
            "audio_saved": saved,
            "audio_save_failed": report.outcome.audio_save_failed,
            "capture_incomplete": report.outcome.capture_incomplete,
            "message": message,
        }),
    );
}

/// Mark the meeting's audio as saved, only while it is still the meeting this
/// folder was committed as and nothing else has changed its audio state.
async fn attach(pool: &sqlx::SqlitePool, commit: &Commit, gaps: bool) -> bool {
    let result = sqlx::query(
        "UPDATE recording_outcomes
            SET audio_save_failed = 0, capture_incomplete = capture_incomplete OR ?1
          WHERE meeting_id = ?2 AND audio_save_failed = 1
            AND EXISTS (SELECT 1 FROM meetings
                         WHERE id = ?2 AND folder_path = ?3 AND deleted_at IS NULL)",
    )
    .bind(i64::from(gaps))
    .bind(&commit.meeting_id)
    .bind(&commit.folder)
    .execute(pool)
    .await;
    match result {
        Ok(done) if done.rows_affected() == 1 => true,
        Ok(_) => {
            warn!("The saved meeting changed during the audio save; the audio stays unattached");
            false
        }
        Err(_) => {
            warn!("Could not attach the saved audio in the library");
            false
        }
    }
}

async fn detach(pool: &sqlx::SqlitePool, meeting_id: &str) {
    if sqlx::query("UPDATE recording_outcomes SET audio_save_failed = 1 WHERE meeting_id = ?")
        .bind(meeting_id)
        .execute(pool)
        .await
        .is_err()
    {
        warn!("Could not mark the unsaved audio in the library");
    }
}

/// Wait until no audio is being saved, for at most `limit`.
#[cfg(test)]
pub(crate) async fn wait_idle(limit: Duration) -> bool {
    let deadline = Instant::now() + limit;
    while !saving().is_empty() {
        if Instant::now() >= deadline {
            return false;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    true
}

/// Test-only control over one folder's background save.
#[cfg(test)]
pub(crate) mod test_gate {
    use std::path::{Path, PathBuf};
    use std::sync::Mutex;

    pub(crate) enum Gate {
        /// Start encoding only once the sender sends or is dropped.
        Hold(std::sync::mpsc::Receiver<()>),
        /// The encoder fails.
        FailEncode,
        /// The encode does not pass verification.
        FailVerify,
        /// The process ends right after the library commit.
        Abandon,
    }

    static GATES: Mutex<Vec<(PathBuf, Gate)>> = Mutex::new(Vec::new());

    pub(crate) fn set(folder: &Path, gate: Gate) {
        GATES.lock().unwrap().push((folder.to_path_buf(), gate));
    }

    pub(super) fn take(folder: &Path) -> Option<Gate> {
        let mut gates = GATES.lock().unwrap();
        let index = gates.iter().position(|(path, _)| path == folder)?;
        Some(gates.remove(index).1)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_registered_folder_is_protected_until_its_registration_ends() {
        let root = tempfile::tempdir().unwrap();
        let saving = root.path().join("saving");
        let other = root.path().join("other");
        std::fs::create_dir_all(&saving).unwrap();
        std::fs::create_dir_all(&other).unwrap();
        let registration = Registration::new(&saving);
        registration.set_meeting(Some("meeting-synthetic"));
        assert!(protects(&saving));
        assert!(!protects(&other));
        assert!(meeting_ids().contains(&"meeting-synthetic".to_string()));
        drop(registration);
        assert!(!protects(&saving));
        assert!(!meeting_ids().contains(&"meeting-synthetic".to_string()));
    }
}
