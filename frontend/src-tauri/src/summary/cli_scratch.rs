//! Scratch folders of the command-line summary providers (Antigravity and
//! Claude Code).
//!
//! Each request runs the provider's CLI in a fresh folder in the system temp
//! folder. That folder can hold the system prompt and, for Antigravity, the
//! CLI's session history with the transcript. A normal request removes it when
//! the child process has been reaped (`cli_process::run`). A crash, kill or
//! power loss in between leaves it behind, so the next start sweeps such
//! leftovers.
//!
//! The sweep removes a folder only when all of these hold:
//! * it sits directly in the temp folder and its name is one of this app's
//!   prefixes followed by the random letters and digits `tempfile` adds;
//! * it is a plain folder (not a link, junction or other reparse point);
//! * it holds the owner file written at creation, as a plain file with the
//!   expected header and the creating process ID;
//! * the creating process is no longer running, or neither the folder nor the
//!   owner file changed for [`SWEEP_MIN_AGE`], well beyond the providers'
//!   five-minute request timeout. A running creator (also another copy of the
//!   app, or an unrelated process that reused the ID) only lets the age rule
//!   apply. Where the process cannot be checked, only the age rule applies.
//!
//! Removal uses `std::fs::remove_dir_all`, which removes a link inside the
//! folder without following it. Nothing else in the temp folder is touched.
//!
//! The sweep runs once per process, on a background thread: at startup, and
//! at the latest before the first scratch folder of a run is created.
use std::fs::{self, Metadata};
use std::io::Write;
use std::path::Path;
use std::time::{Duration, SystemTime};

pub(super) const ANTIGRAVITY_PREFIX: &str = "clawscribe-antigravity-";
pub(super) const CLAUDE_CODE_PREFIX: &str = "clawscribe-claude-";
const PREFIXES: &[&str] = &[ANTIGRAVITY_PREFIX, CLAUDE_CODE_PREFIX];
const OWNER_FILE: &str = ".clawscribe-scratch-owner";
const OWNER_HEADER: &str =
    "ClawScribe summary provider scratch folder. Removed by ClawScribe when no longer used.\n";
const MAX_OWNER_BYTES: u64 = 256;
/// Both providers time out after five minutes; a folder untouched for this
/// long belongs to no running request, whoever created it.
// Not reached from tests, which never sweep the real temp folder.
#[cfg_attr(test, allow(dead_code))]
pub(crate) const SWEEP_MIN_AGE: Duration = Duration::from_secs(60 * 60);
/// Entries of the temp folder looked at in one sweep.
const MAX_ENTRIES: usize = 100_000;

/// A new, owned scratch folder in the system temp folder. Removed when the
/// returned value is dropped (or by `cli_process::run` after the child exits).
pub(super) fn create(prefix: &'static str) -> std::io::Result<tempfile::TempDir> {
    // Tests never sweep the real temp folder.
    #[cfg(not(test))]
    spawn_startup_sweep();
    create_in(&std::env::temp_dir(), prefix)
}

/// Starts the sweep of leftovers from earlier runs on a background thread,
/// once per process. Cheap to call again.
// Not reached from tests, which never sweep the real temp folder.
#[cfg_attr(test, allow(dead_code))]
pub(crate) fn spawn_startup_sweep() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        let started = std::thread::Builder::new()
            .name("summary-scratch-sweep".into())
            .spawn(|| {
                sweep_orphaned_scratch();
            });
        if started.is_err() {
            log::warn!("Could not start the summary provider scratch sweep");
        }
    });
}

fn create_in(parent: &Path, prefix: &'static str) -> std::io::Result<tempfile::TempDir> {
    debug_assert!(PREFIXES.contains(&prefix));
    let scratch = tempfile::Builder::new().prefix(prefix).tempdir_in(parent)?;
    // `create_new` never writes through an existing file or link. On failure the
    // folder is removed when `scratch` is dropped.
    let mut owner = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(scratch.path().join(OWNER_FILE))?;
    owner.write_all(owner_text(std::process::id()).as_bytes())?;
    owner.sync_all()?;
    Ok(scratch)
}

fn owner_text(pid: u32) -> String {
    format!("{OWNER_HEADER}pid={pid}\n")
}

/// The creating process ID, if the text is exactly an owner file.
fn owner_pid(text: &[u8]) -> Option<u32> {
    let digits = std::str::from_utf8(text)
        .ok()?
        .strip_prefix(OWNER_HEADER)?
        .strip_prefix("pid=")?
        .strip_suffix('\n')?;
    if digits.is_empty() || digits.len() > 10 || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    digits.parse().ok()
}

/// Whether a process with this ID is running. Errs towards "running": only a
/// definite answer that it is not lets a folder go before the age limit.
#[cfg(windows)]
fn process_running(pid: u32) -> bool {
    use windows::Win32::{
        Foundation::{CloseHandle, E_INVALIDARG},
        System::Threading::{GetExitCodeProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    const STILL_ACTIVE: u32 = 259;
    if pid == 0 {
        return true;
    }
    match unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) } {
        Ok(process) => {
            let mut code = STILL_ACTIVE;
            let queried = unsafe { GetExitCodeProcess(process, &mut code) };
            let _ = unsafe { CloseHandle(process) };
            queried.is_err() || code == STILL_ACTIVE
        }
        // No process has this ID.
        Err(error) if error.code() == E_INVALIDARG => false,
        // For example access denied: it exists.
        Err(_) => true,
    }
}

#[cfg(not(windows))]
fn process_running(_pid: u32) -> bool {
    true
}

/// What one sweep did. Counts only; never paths or contents.
#[derive(Debug, Default, PartialEq, Eq)]
pub(crate) struct SweepReport {
    pub removed: usize,
    pub failed: usize,
}

/// Removes leftover scratch folders of earlier runs from the system temp
/// folder. Blocking; call it off the async runtime threads.
// Not reached from tests, which never sweep the real temp folder.
#[cfg_attr(test, allow(dead_code))]
fn sweep_orphaned_scratch() -> SweepReport {
    let report = sweep_in(&std::env::temp_dir(), SWEEP_MIN_AGE, SystemTime::now());
    if report.removed > 0 || report.failed > 0 {
        log::info!(
            "Summary provider scratch sweep: removed {}, could not remove {}",
            report.removed,
            report.failed
        );
    }
    report
}

fn sweep_in(parent: &Path, min_age: Duration, now: SystemTime) -> SweepReport {
    let mut report = SweepReport::default();
    let Ok(entries) = fs::read_dir(parent) else {
        return report;
    };
    for entry in entries.take(MAX_ENTRIES).flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        if !is_scratch_name(name) {
            continue;
        }
        let folder = parent.join(name);
        if !is_orphaned(&folder, min_age, now) {
            continue;
        }
        match fs::remove_dir_all(&folder) {
            Ok(()) => report.removed += 1,
            Err(_) => report.failed += 1,
        }
    }
    report
}

/// One of the prefixes followed by `tempfile`'s random letters and digits.
fn is_scratch_name(name: &str) -> bool {
    PREFIXES.iter().any(|prefix| {
        name.strip_prefix(prefix).is_some_and(|random| {
            (1..=32).contains(&random.len()) && random.bytes().all(|b| b.is_ascii_alphanumeric())
        })
    })
}

/// Neither a symbolic link nor (on Windows) any other reparse point, such as a
/// junction or a cloud placeholder.
fn is_plain(metadata: &Metadata) -> bool {
    if metadata.file_type().is_symlink() {
        return false;
    }
    #[cfg(windows)]
    {
        use std::os::windows::fs::MetadataExt;
        const FILE_ATTRIBUTE_REPARSE_POINT: u32 = 0x0400;
        if metadata.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT != 0 {
            return false;
        }
    }
    true
}

fn is_orphaned(folder: &Path, min_age: Duration, now: SystemTime) -> bool {
    let Ok(folder_meta) = fs::symlink_metadata(folder) else {
        return false;
    };
    if !folder_meta.is_dir() || !is_plain(&folder_meta) {
        return false;
    }
    let owner = folder.join(OWNER_FILE);
    let Ok(owner_meta) = fs::symlink_metadata(&owner) else {
        return false;
    };
    if !owner_meta.is_file() || !is_plain(&owner_meta) || owner_meta.len() > MAX_OWNER_BYTES {
        return false;
    }
    let Some(pid) = fs::read(&owner).ok().as_deref().and_then(owner_pid) else {
        return false;
    };
    if !process_running(pid) {
        return true;
    }
    // The newest of both times; an unreadable or future time keeps the folder.
    [folder_meta.modified(), owner_meta.modified()]
        .into_iter()
        .all(|modified| {
            modified
                .ok()
                .and_then(|modified| now.duration_since(modified).ok())
                .is_some_and(|age| age >= min_age)
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    const AGE: Duration = Duration::from_secs(60);
    /// Never a running process: Windows process IDs are multiples of four.
    const DEAD_PID: u32 = 4_294_967_293;

    fn later() -> SystemTime {
        SystemTime::now() + AGE * 10
    }

    #[test]
    fn created_folders_carry_the_owner_file_and_a_recognised_name() {
        let parent = tempfile::tempdir().unwrap();
        for prefix in PREFIXES {
            let scratch = create_in(parent.path(), prefix).unwrap();
            let name = scratch.path().file_name().unwrap().to_str().unwrap();
            assert!(is_scratch_name(name), "unexpected scratch name");
            let text = fs::read(scratch.path().join(OWNER_FILE)).unwrap();
            assert_eq!(owner_pid(&text), Some(std::process::id()));
            let path = scratch.path().to_path_buf();
            drop(scratch);
            assert!(!path.exists(), "a dropped scratch folder is removed");
        }
    }

    #[test]
    fn the_sweep_removes_an_old_owned_folder_and_keeps_a_fresh_one() {
        let parent = tempfile::tempdir().unwrap();
        let old = create_in(parent.path(), ANTIGRAVITY_PREFIX).unwrap().keep();
        fs::create_dir_all(old.join("home/.history")).unwrap();
        fs::write(old.join("home/.history/session.txt"), b"synthetic").unwrap();
        // Fresh: the sweep runs "now".
        assert_eq!(
            sweep_in(parent.path(), AGE, SystemTime::now()),
            SweepReport::default()
        );
        assert!(old.is_dir());
        // Old: the same folder, looked at well after the minimum age.
        assert_eq!(
            sweep_in(parent.path(), AGE, later()),
            SweepReport {
                removed: 1,
                failed: 0
            }
        );
        assert!(!old.exists());
    }

    #[test]
    fn the_owner_file_is_parsed_strictly() {
        assert_eq!(owner_pid(owner_text(1234).as_bytes()), Some(1234));
        for text in [
            String::new(),
            format!("{OWNER_HEADER}pid=\n"),
            format!("{OWNER_HEADER}pid=12a\n"),
            format!("{OWNER_HEADER}pid=1234"),
            format!("{OWNER_HEADER}pid=1234\nextra\n"),
            format!("{OWNER_HEADER}pid=99999999999\n"),
            format!("x{OWNER_HEADER}pid=1234\n"),
        ] {
            assert_eq!(owner_pid(text.as_bytes()), None, "accepted {text:?}");
        }
    }

    #[cfg(windows)]
    #[test]
    fn a_fresh_folder_of_a_process_that_is_gone_is_removed_and_a_running_one_kept() {
        let parent = tempfile::tempdir().unwrap();
        let mut child = std::process::Command::new("cmd.exe")
            .args(["/C", "exit", "0"])
            .spawn()
            .unwrap();
        let gone = child.id();
        child.wait().unwrap();
        assert!(!process_running(gone));
        assert!(process_running(std::process::id()));
        let orphan = create_in(parent.path(), ANTIGRAVITY_PREFIX).unwrap().keep();
        fs::write(orphan.join(OWNER_FILE), owner_text(gone)).unwrap();
        let live = create_in(parent.path(), CLAUDE_CODE_PREFIX).unwrap();
        assert_eq!(
            sweep_in(parent.path(), AGE, SystemTime::now()),
            SweepReport {
                removed: 1,
                failed: 0
            }
        );
        assert!(!orphan.exists());
        assert!(
            live.path().is_dir(),
            "a running creator's fresh folder stays"
        );
    }

    #[test]
    fn foreign_folders_and_files_with_similar_names_are_kept() {
        let parent = tempfile::tempdir().unwrap();
        // Right name, no owner file.
        let no_owner = parent.path().join(format!("{CLAUDE_CODE_PREFIX}abc123"));
        fs::create_dir(&no_owner).unwrap();
        // Right name, owner file with other content.
        let forged = parent.path().join(format!("{ANTIGRAVITY_PREFIX}abc123"));
        fs::create_dir(&forged).unwrap();
        fs::write(forged.join(OWNER_FILE), b"not ours\n").unwrap();
        // Right name and header, but no valid process ID.
        let bad_pid = parent.path().join(format!("{ANTIGRAVITY_PREFIX}abc124"));
        fs::create_dir(&bad_pid).unwrap();
        fs::write(bad_pid.join(OWNER_FILE), format!("{OWNER_HEADER}pid=x\n")).unwrap();
        // Owner file but a name outside the pattern.
        let renamed = parent.path().join(format!("{CLAUDE_CODE_PREFIX}abc_123"));
        fs::create_dir(&renamed).unwrap();
        fs::write(renamed.join(OWNER_FILE), owner_text(DEAD_PID)).unwrap();
        let other_app = parent.path().join("clawscribe-other-abc123");
        fs::create_dir(&other_app).unwrap();
        fs::write(other_app.join(OWNER_FILE), owner_text(DEAD_PID)).unwrap();
        // A plain file with a scratch name.
        let file = parent.path().join(format!("{CLAUDE_CODE_PREFIX}xyz789"));
        fs::write(&file, owner_text(DEAD_PID)).unwrap();
        // The owner file is a folder.
        let owner_dir = parent.path().join(format!("{CLAUDE_CODE_PREFIX}def456"));
        fs::create_dir_all(owner_dir.join(OWNER_FILE)).unwrap();

        assert_eq!(
            sweep_in(parent.path(), AGE, later()),
            SweepReport::default()
        );
        for kept in [
            &no_owner, &forged, &bad_pid, &renamed, &other_app, &file, &owner_dir,
        ] {
            assert!(kept.exists(), "a foreign entry was removed");
        }
    }

    #[cfg(windows)]
    fn link_dir(link: &Path, target: &Path) {
        use std::os::windows::process::CommandExt;
        let status = std::process::Command::new("cmd.exe")
            .args(["/C", "mklink", "/J"])
            .arg(link)
            .arg(target)
            .creation_flags(0x08000000)
            .output()
            .unwrap();
        assert!(status.status.success());
    }

    #[cfg(unix)]
    fn link_dir(link: &Path, target: &Path) {
        std::os::unix::fs::symlink(target, link).unwrap();
    }

    #[test]
    fn the_sweep_never_follows_a_link() {
        let parent = tempfile::tempdir().unwrap();
        let elsewhere = tempfile::tempdir().unwrap();
        // A foreign folder that looks owned, reached only through links.
        let target = elsewhere.path().join("target");
        fs::create_dir(&target).unwrap();
        fs::write(target.join(OWNER_FILE), owner_text(DEAD_PID)).unwrap();
        fs::write(target.join("keep.txt"), b"synthetic").unwrap();

        // 1. The scratch name itself is a link to the foreign folder.
        let linked = parent.path().join(format!("{ANTIGRAVITY_PREFIX}lnk001"));
        link_dir(&linked, &target);
        // 2. An owned folder holds a link to the foreign folder.
        let owned = create_in(parent.path(), CLAUDE_CODE_PREFIX).unwrap().keep();
        link_dir(&owned.join("profile"), &target);

        let report = sweep_in(parent.path(), AGE, later());
        assert_eq!(report.failed, 0);
        assert_eq!(report.removed, 1, "only the owned folder is removed");
        assert!(!owned.exists());
        assert!(
            fs::symlink_metadata(&linked).is_ok(),
            "a linked scratch name is left alone"
        );
        assert!(
            target.join("keep.txt").is_file(),
            "the link target is untouched"
        );
        assert!(target.join(OWNER_FILE).is_file());
        #[cfg(windows)]
        fs::remove_dir(&linked).unwrap();
        #[cfg(unix)]
        fs::remove_file(&linked).unwrap();
    }
}
