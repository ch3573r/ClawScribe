//! App-local daily backups. Only successfully published files recorded by this
//! profile are eligible for retention.
use super::{
    archive::storage::{
        backup_identity, mark_backup_stage, pin_backup_folder, published_backup_identity,
        remove_backup_stage, remove_owned_backup,
    },
    backup,
};
use crate::audio::{disk_space, inference};
use crate::state::AppState;
use serde::{Deserialize, Serialize};
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    path::{Path, PathBuf},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc,
    },
    time::Duration,
};
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::DialogExt;
use uuid::Uuid;

const STORE: &str = "backup-schedule.json";
const CHANGED: &str = "backup-schedule-changed";
const DAILY: i64 = 24 * 60 * 60;
const RETRY: i64 = 15 * 60;
const KEEP: usize = 3;
const MAX_TRACKED: usize = 64;
const MAX_SETTINGS: u64 = 64 * 1024;
const SETTINGS_ERROR: &str = "Could not read or save scheduled backup settings.";
const STAGING_ERROR: &str = "Could not verify or remove the unfinished scheduled backup.";
static JOB: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static RUNNING: AtomicBool = AtomicBool::new(false);

#[derive(Clone, Serialize, Deserialize)]
struct Schedule {
    parent: PathBuf,
    namespace: Uuid,
    enabled: bool,
    #[serde(default)]
    exclude_audio: bool,
    last_success: Option<i64>,
    #[serde(default)]
    last_backup_audio_excluded: bool,
    last_failure: Option<i64>,
    last_error: Option<String>,
    incomplete_meetings: usize,
    #[serde(default)]
    skipped_template_items: usize,
    #[serde(default)]
    omitted_saved_live_answers: u64,
    /// Reference originals missing from the last saved backup.
    #[serde(default)]
    missing_documents: usize,
    /// Last backup without missing originals, once a later one lacks some.
    #[serde(default)]
    last_complete: Option<i64>,
    files: Vec<OwnedArchive>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    staging: Option<OwnedArchive>,
}

#[derive(Clone, Serialize, Deserialize)]
struct OwnedArchive {
    id: Uuid,
    identity: serde_json::Value,
    /// Reference originals were missing. Earlier versions failed instead of
    /// saving such an archive, so their entries are correctly false.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    partial: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    audio_excluded: bool,
}

#[derive(Serialize)]
pub(crate) struct ScheduleStatus {
    enabled: bool,
    exclude_audio: bool,
    running: bool,
    destination: Option<PathBuf>,
    last_success: Option<i64>,
    last_backup_audio_excluded: bool,
    last_error: Option<String>,
    incomplete_meetings: usize,
    skipped_template_items: usize,
    omitted_saved_live_answers: u64,
    missing_documents: usize,
    last_complete: Option<i64>,
}

impl Schedule {
    fn new(parent: PathBuf) -> Self {
        Self {
            parent,
            namespace: Uuid::new_v4(),
            enabled: true,
            exclude_audio: false,
            last_success: None,
            last_backup_audio_excluded: false,
            last_failure: None,
            last_error: None,
            incomplete_meetings: 0,
            skipped_template_items: 0,
            omitted_saved_live_answers: 0,
            missing_documents: 0,
            last_complete: None,
            files: Vec::new(),
            staging: None,
        }
    }

    fn folder(&self) -> PathBuf {
        self.parent
            .join(format!("ClawScribe backups-{}", self.namespace))
    }

    fn due(&self, now: i64) -> bool {
        self.enabled
            && self
                .last_success
                .is_none_or(|then| elapsed(now, then, DAILY))
            && self
                .last_failure
                .is_none_or(|then| elapsed(now, then, RETRY))
    }

    fn last_complete(&self) -> Option<i64> {
        if self.missing_documents == 0 {
            self.last_success
        } else {
            self.last_complete
        }
    }

    fn track(&mut self, id: Uuid, identity: serde_json::Value, missing: usize, now: i64) {
        self.last_complete = self.last_complete();
        self.files.push(OwnedArchive {
            id,
            identity,
            partial: missing > 0,
            audio_excluded: self.exclude_audio,
        });
        self.missing_documents = missing;
        self.last_success = Some(now);
    }

    /// Protect the most recent copy with all reference files. After three
    /// audio-free backups the user's exclusion setting takes precedence.
    fn prune(&mut self) -> bool {
        let folder = self.folder();
        let audio_free = self.files.len() >= KEEP
            && self
                .files
                .iter()
                .rev()
                .take(KEEP)
                .all(|file| file.audio_excluded);
        let complete = self
            .files
            .iter()
            .rev()
            .find(|entry| {
                if entry.partial || (audio_free && !entry.audio_excluded) {
                    return false;
                }
                // A replacement is not a fallback. Preserve the existing
                // protection on transient access errors.
                match backup_identity(&folder.join(filename(entry.id))) {
                    Ok(actual) => actual == entry.identity,
                    Err(error) => error.kind() != io::ErrorKind::NotFound,
                }
            })
            .map(|entry| entry.id);
        let mut expired = self.files.len().saturating_sub(KEEP);
        let mut success = true;
        self.files.retain(|entry| {
            if expired == 0 || Some(entry.id) == complete {
                return true;
            }
            expired -= 1;
            let removed =
                remove_owned_backup(&folder.join(filename(entry.id)), &entry.identity).is_ok();
            success &= removed;
            !removed
        });
        success
    }

    fn clean_staging(&mut self) -> Result<(), String> {
        if let Some(stage) = &self.staging {
            remove_backup_stage(
                &self.folder().join(staging_filename(stage.id)),
                &stage.identity,
            )
            .map_err(|_| STAGING_ERROR)?;
            self.staging = None;
        }
        Ok(())
    }

    fn reserve_staging(
        &mut self,
        settings: &Path,
        id: Uuid,
        now: i64,
    ) -> Result<tempfile::NamedTempFile, String> {
        let mut output = tempfile::Builder::new()
            .prefix(&staging_filename(id))
            .rand_bytes(0)
            .tempfile_in(self.folder())
            .map_err(|_| "Could not create the scheduled backup file.")?;
        let identity = mark_backup_stage(output.as_file())
            .map_err(|_| "Could not verify the scheduled backup staging file.")?;
        output
            .as_file()
            .sync_all()
            .map_err(|_| "Could not reserve the scheduled backup staging file.")?;
        // Write the ownership record before any archive bytes. Only this exact
        // file can be cleaned after interruption, and failed reservations back off.
        self.staging = Some(OwnedArchive {
            id,
            identity,
            partial: false,
            audio_excluded: false,
        });
        self.last_failure = Some(now);
        save(settings, self)?;
        output.disable_cleanup(true);
        Ok(output)
    }
}

fn elapsed(now: i64, then: i64, interval: i64) -> bool {
    now < then || now.saturating_sub(then) >= interval
}

fn filename(id: Uuid) -> String {
    format!("ClawScribe-backup-{id}.zip")
}

fn staging_filename(id: Uuid) -> String {
    format!(".ClawScribe-backup-{id}.partial")
}

fn settings_path(app: &AppHandle) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map(|data| data.join(STORE))
        .map_err(|_| SETTINGS_ERROR.into())
}

fn read(path: &Path) -> Result<Option<Schedule>, String> {
    match fs::symlink_metadata(path) {
        Ok(metadata) if metadata.is_file() && !crate::local_path::is_link(&metadata) => {}
        Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
        _ => return Err(SETTINGS_ERROR.into()),
    }
    let file = File::open(path).map_err(|_| SETTINGS_ERROR)?;
    let mut bytes = Vec::new();
    file.take(MAX_SETTINGS + 1)
        .read_to_end(&mut bytes)
        .map_err(|_| SETTINGS_ERROR)?;
    if bytes.len() as u64 > MAX_SETTINGS {
        return Err(SETTINGS_ERROR.into());
    }
    let schedule: Schedule = serde_json::from_slice(&bytes).map_err(|_| SETTINGS_ERROR)?;
    let ids: std::collections::HashSet<_> = schedule.files.iter().map(|entry| entry.id).collect();
    if schedule.files.len() > MAX_TRACKED || ids.len() != schedule.files.len() {
        return Err(SETTINGS_ERROR.into());
    }
    validate_path(&schedule.parent)?;
    Ok(Some(schedule))
}

fn save(path: &Path, schedule: &Schedule) -> Result<(), String> {
    let write = || -> Result<(), Box<dyn std::error::Error>> {
        let parent = path.parent().ok_or(SETTINGS_ERROR)?;
        let mut file = tempfile::NamedTempFile::new_in(parent)?;
        serde_json::to_writer(&mut file, schedule)?;
        file.flush()?;
        file.as_file().sync_all()?;
        file.persist(path)?;
        Ok(())
    };
    write().map_err(|_| SETTINGS_ERROR.into())
}

fn validate_path(path: &Path) -> Result<(), String> {
    if !crate::local_path::is_local_path_text(&path.to_string_lossy())
        || path
            .components()
            .any(|part| matches!(part, std::path::Component::ParentDir))
    {
        return Err("Choose a local folder for scheduled backups.".into());
    }
    Ok(())
}

#[tauri::command]
pub(crate) async fn scheduled_backup_status(app: AppHandle) -> Result<ScheduleStatus, String> {
    let path = settings_path(&app)?;
    tokio::task::spawn_blocking(move || {
        let schedule = read(&path)?;
        Ok(ScheduleStatus {
            enabled: schedule.as_ref().is_some_and(|schedule| schedule.enabled),
            exclude_audio: schedule
                .as_ref()
                .is_some_and(|schedule| schedule.exclude_audio),
            running: RUNNING.load(Ordering::Acquire),
            destination: schedule.as_ref().map(Schedule::folder),
            last_success: schedule.as_ref().and_then(|schedule| schedule.last_success),
            last_backup_audio_excluded: schedule
                .as_ref()
                .is_some_and(|schedule| schedule.last_backup_audio_excluded),
            last_error: schedule
                .as_ref()
                .and_then(|schedule| schedule.last_error.clone()),
            incomplete_meetings: schedule
                .as_ref()
                .map_or(0, |schedule| schedule.incomplete_meetings),
            skipped_template_items: schedule
                .as_ref()
                .map_or(0, |schedule| schedule.skipped_template_items),
            omitted_saved_live_answers: schedule
                .as_ref()
                .map_or(0, |schedule| schedule.omitted_saved_live_answers),
            missing_documents: schedule
                .as_ref()
                .map_or(0, |schedule| schedule.missing_documents),
            last_complete: schedule.as_ref().and_then(Schedule::last_complete),
        })
    })
    .await
    .map_err(|_| SETTINGS_ERROR)?
}

#[tauri::command]
pub(crate) async fn choose_scheduled_backup_folder(
    app: AppHandle,
    exclude_audio: Option<bool>,
) -> Result<(), String> {
    if app.try_state::<AppState>().is_none() {
        return Err("Open the meeting library first.".into());
    }
    let picker = app.clone();
    let parent = tokio::task::spawn_blocking(move || {
        picker
            .dialog()
            .file()
            .set_title("Choose a folder for daily backups")
            .blocking_pick_folder()
            .and_then(|path| path.into_path().ok())
    })
    .await
    .map_err(|_| "The folder picker could not open.")?;
    let Some(parent) = parent else { return Ok(()) };
    let job = JOB
        .try_lock()
        .map_err(|_| "Wait for the scheduled backup to finish.")?;
    let settings = settings_path(&app)?;
    tokio::task::spawn_blocking(move || {
        let _job = job;
        validate_path(&parent)?;
        let _pins = pin_backup_folder(&parent)
            .map_err(|_| "The backup folder is unavailable or linked.")?;
        let mut schedule = Schedule::new(parent);
        if let Ok(Some(mut previous)) = read(&settings) {
            schedule.enabled = previous.enabled;
            schedule.exclude_audio = previous.exclude_audio;
            let _ = previous.clean_staging();
        }
        if let Some(exclude_audio) = exclude_audio {
            schedule.exclude_audio = exclude_audio;
        }
        let folder = schedule.folder();
        fs::create_dir(&folder).map_err(|_| "Could not create the scheduled backups folder.")?;
        if let Err(error) = save(&settings, &schedule) {
            let _ = fs::remove_dir(folder);
            return Err(error);
        }
        Ok::<(), String>(())
    })
    .await
    .map_err(|_| SETTINGS_ERROR)??;
    let _ = app.emit(CHANGED, ());
    Ok(())
}

#[tauri::command]
pub(crate) async fn set_scheduled_backups(
    app: AppHandle,
    enabled: Option<bool>,
    exclude_audio: Option<bool>,
) -> Result<(), String> {
    if app.try_state::<AppState>().is_none() {
        return Err("Open the meeting library first.".into());
    }
    let job = JOB
        .try_lock()
        .map_err(|_| "Wait for the scheduled backup to finish.")?;
    let settings = settings_path(&app)?;
    tokio::task::spawn_blocking(move || {
        let _job = job;
        update_schedule(&settings, enabled, exclude_audio)
    })
    .await
    .map_err(|_| SETTINGS_ERROR)??;
    let _ = app.emit(CHANGED, ());
    Ok(())
}

fn update_schedule(
    settings: &Path,
    enabled: Option<bool>,
    exclude_audio: Option<bool>,
) -> Result<(), String> {
    let mut schedule = read(settings)?.ok_or("Choose a folder for scheduled backups first.")?;
    if let Some(enabled) = enabled {
        schedule.enabled = enabled;
        schedule.last_failure = None;
        schedule.last_error = None;
    }
    if let Some(exclude_audio) = exclude_audio {
        schedule.exclude_audio = exclude_audio;
    }
    save(settings, &schedule)
}

pub(crate) fn start(app: AppHandle) {
    tauri::async_runtime::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(60)).await;
            if app.try_state::<AppState>().is_some() && run_if_due(&app).await.is_err() {
                log::warn!("Could not update scheduled backup status");
            }
        }
    });
}

async fn run_if_due(app: &AppHandle) -> Result<(), String> {
    let Ok(job) = JOB.try_lock() else {
        return Ok(());
    };
    let settings = settings_path(app)?;
    let source = settings.clone();
    let Some(mut schedule) = tokio::task::spawn_blocking(move || read(&source))
        .await
        .map_err(|_| SETTINGS_ERROR)??
    else {
        return Ok(());
    };
    let now = chrono::Utc::now().timestamp();
    if schedule.staging.is_some()
        && (schedule.last_error.as_deref() != Some(STAGING_ERROR)
            || schedule
                .last_failure
                .is_none_or(|then| elapsed(now, then, RETRY)))
    {
        let index_path = settings.clone();
        schedule = tokio::task::spawn_blocking(move || {
            if let Err(error) = schedule.clean_staging() {
                schedule.last_failure = Some(now);
                schedule.last_error = Some(error);
            }
            save(&index_path, &schedule)?;
            Ok::<_, String>(schedule)
        })
        .await
        .map_err(|_| SETTINGS_ERROR)??;
        let _ = app.emit(CHANGED, ());
    }
    if !schedule.due(now)
        || schedule.staging.is_some()
        || !inference::job_slot_idle()
        || backup::scheduled_backup_should_yield()
    {
        return Ok(());
    }
    RUNNING.store(true, Ordering::Release);
    let _ = app.emit(CHANGED, ());
    let result = run_backup(app, &settings, &mut schedule, now).await;
    if let Err(error) = result {
        schedule.last_failure = Some(chrono::Utc::now().timestamp());
        schedule.last_error = Some(error);
    }
    let saved = tokio::task::spawn_blocking(move || save(&settings, &schedule))
        .await
        .map_err(|_| SETTINGS_ERROR);
    RUNNING.store(false, Ordering::Release);
    drop(job);
    let _ = app.emit(CHANGED, ());
    saved?
}

async fn run_backup(
    app: &AppHandle,
    settings: &Path,
    schedule: &mut Schedule,
    now: i64,
) -> Result<(), String> {
    if schedule.files.len() >= MAX_TRACKED {
        return Err(
            "Retention could not remove older backups. Check the folder or choose a new one."
                .into(),
        );
    }
    let folder = schedule.folder();
    let id = Uuid::new_v4();
    let destination = folder.join(filename(id));
    let app_data = settings.parent().ok_or(SETTINGS_ERROR)?.to_owned();
    let index_path = settings.to_owned();
    let mut reservation = schedule.clone();
    let (pins, stage, output, control) = tokio::task::spawn_blocking(move || {
        let pins = pin_backup_folder(&folder)
            .map_err(|_| "The backup folder is unavailable or linked.")?;
        let control = backup::ScheduledBackup::new(
            disk_space::free_space_volume(&app_data),
            disk_space::free_space_volume(&folder),
        );
        let output = reservation.reserve_staging(&index_path, id, now)?;
        Ok::<_, String>((pins, reservation.staging, output, Arc::new(control)))
    })
    .await
    .map_err(|_| "Could not prepare the scheduled backup.")??;
    schedule.staging = stage.clone();
    let result = backup::try_scheduled_backup(
        app.clone(),
        destination.clone(),
        output,
        control,
        schedule.exclude_audio,
    )
    .await;
    let mut cleanup = schedule.clone();
    let (cleanup, pins) = tokio::task::spawn_blocking(move || {
        cleanup.clean_staging()?;
        Ok::<_, String>((cleanup.staging, pins))
    })
    .await
    .map_err(|_| "Could not clear the unfinished scheduled backup.")??;
    schedule.staging = cleanup;
    let Some(report) = result? else {
        // Keep the previous success and error state. A recording is expected
        // activity, so the next idle scheduler tick can try again.
        return Ok(());
    };
    let stage = stage.ok_or("Could not verify the saved backup.")?;
    let identity = tokio::task::spawn_blocking(move || {
        let _pins = pins;
        published_backup_identity(&destination, &stage.identity)
    })
    .await
    .map_err(|_| "Could not verify the saved backup.")?
    .map_err(|_| "Could not verify the saved backup.")?;

    schedule.track(
        id,
        identity,
        report.missing_documents.len(),
        chrono::Utc::now().timestamp(),
    );
    schedule.last_backup_audio_excluded = report.audio_excluded;
    schedule.last_failure = None;
    schedule.last_error = None;
    schedule.incomplete_meetings = report.incomplete_meetings.len();
    schedule.skipped_template_items = report.skipped_template_items;
    schedule.omitted_saved_live_answers = report.omitted_saved_live_answers;
    // Make the new archive durable in the local index before touching old files.
    let settings = settings.to_owned();
    let mut index = schedule.clone();
    let (saved, complete) = tokio::task::spawn_blocking(move || {
        save(&settings, &index)?;
        let complete = index.prune();
        Ok::<_, String>((index.files, complete))
    })
    .await
    .map_err(|_| SETTINGS_ERROR)??;
    schedule.files = saved;
    if !complete {
        return Err("Backup saved. Some older backups could not be verified or removed.".into());
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn older_schedules_include_audio() {
        let schedule = Schedule::new(PathBuf::new());
        let mut old = serde_json::to_value(schedule).unwrap();
        old.as_object_mut().unwrap().remove("exclude_audio");
        assert!(
            !serde_json::from_value::<Schedule>(old)
                .unwrap()
                .exclude_audio
        );
    }

    #[test]
    fn retention_only_removes_identified_old_files() {
        let temp = tempfile::tempdir().unwrap();
        let mut schedule = Schedule::new(temp.path().to_owned());
        fs::create_dir(schedule.folder()).unwrap();
        for _ in 0..5 {
            let id = Uuid::new_v4();
            let path = schedule.folder().join(filename(id));
            fs::write(&path, "archive data").unwrap();
            let identity = backup_identity(&path).unwrap();
            schedule.files.push(OwnedArchive {
                id,
                identity,
                partial: false,
                audio_excluded: false,
            });
        }
        let oldest = schedule.folder().join(filename(schedule.files[0].id));
        let replaced = schedule.folder().join(filename(schedule.files[1].id));
        fs::remove_file(&replaced).unwrap();
        fs::write(&replaced, "replacement data").unwrap();
        let unrelated = schedule.folder().join(filename(Uuid::new_v4()));
        fs::write(&unrelated, "manual backup").unwrap();

        assert!(!schedule.prune());
        assert!(!oldest.exists());
        assert_eq!(fs::read_to_string(replaced).unwrap(), "replacement data");
        assert_eq!(fs::read_to_string(unrelated).unwrap(), "manual backup");
        assert_eq!(schedule.files.len(), 4);
    }

    #[test]
    fn repeated_partial_backups_keep_the_last_complete_archive() {
        let temp = tempfile::tempdir().unwrap();
        let mut schedule = Schedule::new(temp.path().to_owned());
        fs::create_dir(schedule.folder()).unwrap();
        let run = |schedule: &mut Schedule, missing: usize, now: i64| {
            let id = Uuid::new_v4();
            let path = schedule.folder().join(filename(id));
            fs::write(&path, "archive data").unwrap();
            schedule.track(id, backup_identity(&path).unwrap(), missing, now);
            assert!(schedule.prune());
            path
        };
        let older = run(&mut schedule, 0, 1);
        let complete = run(&mut schedule, 0, 2);

        // An index from an earlier version has neither marker. Its archives are
        // complete, because a missing original used to fail the backup.
        let mut old = serde_json::to_value(&schedule).unwrap();
        for field in ["missing_documents", "last_complete"] {
            old.as_object_mut().unwrap().remove(field);
        }
        assert!(old["files"][0].get("partial").is_none());
        let mut schedule: Schedule = serde_json::from_value(old).unwrap();
        assert_eq!(schedule.last_complete(), Some(2));

        let partial: Vec<_> = (3..10).map(|now| run(&mut schedule, 1, now)).collect();
        assert!(complete.exists() && !older.exists());
        assert_eq!(schedule.files.len(), KEEP);
        assert!(partial[partial.len() - 2..]
            .iter()
            .all(|path| path.exists()));
        assert!(!partial[partial.len() - 3].exists());
        assert_eq!(schedule.last_success, Some(9));
        assert_eq!(schedule.last_complete(), Some(2));

        // Once originals are back, the old complete archive can age out.
        for now in 10..13 {
            run(&mut schedule, 0, now);
        }
        assert!(!complete.exists());
        assert_eq!(schedule.files.len(), KEEP);
        assert_eq!(schedule.last_complete(), Some(12));

        // A complete copy the user deleted does not protect anything.
        let names: Vec<_> = schedule
            .files
            .iter()
            .map(|file| filename(file.id))
            .collect();
        fs::remove_file(schedule.folder().join(&names[2])).unwrap();
        run(&mut schedule, 1, 13);
        run(&mut schedule, 1, 14);
        assert!(schedule.folder().join(&names[1]).exists());
        assert_eq!(schedule.files.len(), KEEP);

        // A replaced file can't take the protected slot. When removal of
        // that foreign file is refused it remains untouched.
        let replaced = run(&mut schedule, 0, 15);
        let fallback = run(&mut schedule, 0, 16);
        let changed = run(&mut schedule, 0, 17);
        fs::write(&changed, "replacement").unwrap();
        run(&mut schedule, 1, 18);
        assert!(!replaced.exists());
        let id = Uuid::new_v4();
        let path = schedule.folder().join(filename(id));
        fs::write(&path, "archive data").unwrap();
        schedule.track(id, backup_identity(&path).unwrap(), 1, 19);
        assert!(!schedule.prune());
        assert!(fallback.exists());
        assert_eq!(fs::read_to_string(changed).unwrap(), "replacement");
    }

    #[test]
    fn excluding_audio_rotates_out_even_a_protected_reference_backup() {
        let temp = tempfile::tempdir().unwrap();
        let mut schedule = Schedule::new(temp.path().to_owned());
        fs::create_dir(schedule.folder()).unwrap();
        for day in 0..=KEEP {
            let id = Uuid::new_v4();
            let path = schedule.folder().join(filename(id));
            fs::write(&path, "archive data").unwrap();
            schedule.exclude_audio = day > 0;
            schedule.track(
                id,
                backup_identity(&path).unwrap(),
                usize::from(day > 0),
                day as i64,
            );
            assert!(schedule.prune());
            assert_eq!(
                schedule.files.iter().any(|entry| !entry.audio_excluded),
                day < KEEP
            );
        }
        assert_eq!(fs::read_dir(schedule.folder()).unwrap().count(), KEEP);
    }

    #[test]
    fn schedule_waits_a_day_after_success_and_backs_off_after_failure() {
        let mut schedule = Schedule::new(PathBuf::new());
        assert!(schedule.due(100));
        schedule.last_failure = Some(100);
        assert!(!schedule.due(999));
        assert!(schedule.due(1000));
        schedule.last_success = Some(1000);
        assert!(!schedule.due(87399));
        assert!(schedule.due(87400));
        schedule.enabled = false;
        assert!(!schedule.due(87400));
    }

    #[test]
    fn changing_audio_exclusion_preserves_failure_until_enabled_is_set() {
        let temp = tempfile::tempdir().unwrap();
        let settings = temp.path().join("schedule.json");
        let mut schedule = Schedule::new(temp.path().to_owned());
        schedule.last_failure = Some(100);
        schedule.last_error = Some("Backup failed".into());
        save(&settings, &schedule).unwrap();

        update_schedule(&settings, None, Some(true)).unwrap();
        let updated = read(&settings).unwrap().unwrap();
        assert!(updated.enabled && updated.exclude_audio);
        assert_eq!(updated.last_failure, Some(100));
        assert_eq!(updated.last_error.as_deref(), Some("Backup failed"));
        assert!(!updated.due(999));

        update_schedule(&settings, Some(false), None).unwrap();
        let updated = read(&settings).unwrap().unwrap();
        assert!(!updated.enabled && updated.exclude_audio);
        assert_eq!(updated.last_failure, None);
        assert_eq!(updated.last_error, None);
    }

    #[test]
    fn restart_cleanup_only_removes_the_recorded_staging_file() {
        let temp = tempfile::tempdir().unwrap();
        let mut schedule = Schedule::new(temp.path().to_owned());
        fs::create_dir(schedule.folder()).unwrap();
        let id = Uuid::new_v4();
        let stage = schedule.folder().join(staging_filename(id));
        let index = temp.path().join(STORE);
        let unrelated = schedule.folder().join(staging_filename(Uuid::new_v4()));
        let prior = schedule.folder().join(filename(Uuid::new_v4()));
        fs::write(&unrelated, "unrelated partial").unwrap();
        fs::write(&prior, "previous archive").unwrap();

        let mut partial = schedule.reserve_staging(&index, id, 100).unwrap();
        assert_eq!(partial.path(), stage);
        partial
            .write_all(b"backup data written after reservation")
            .unwrap();
        drop(partial);

        let mut restarted = read(&index).unwrap().unwrap();
        restarted.clean_staging().unwrap();
        assert!(restarted.staging.is_none());
        assert!(!stage.exists());
        assert_eq!(fs::read_to_string(&unrelated).unwrap(), "unrelated partial");
        assert_eq!(fs::read_to_string(prior).unwrap(), "previous archive");

        // A user can replace a file in the chosen folder while the app is down.
        fs::write(&stage, "replacement").unwrap();
        assert!(read(&index).unwrap().unwrap().clean_staging().is_err());
        assert_eq!(fs::read_to_string(stage).unwrap(), "replacement");
    }

    #[test]
    fn published_stage_can_be_tracked_by_retention() {
        let temp = tempfile::tempdir().unwrap();
        let mut schedule = Schedule::new(temp.path().to_owned());
        fs::create_dir(schedule.folder()).unwrap();
        let id = Uuid::new_v4();
        let mut stage = schedule
            .reserve_staging(&temp.path().join(STORE), id, 100)
            .unwrap();
        stage.write_all(b"completed archive").unwrap();
        let destination = schedule.folder().join(filename(id));
        drop(stage.persist_noclobber(&destination).unwrap());

        let identity =
            published_backup_identity(&destination, &schedule.staging.as_ref().unwrap().identity)
                .unwrap();
        assert_eq!(identity, backup_identity(&destination).unwrap());
        schedule.clean_staging().unwrap();
        assert_eq!(fs::read(destination).unwrap(), b"completed archive");
    }
}
