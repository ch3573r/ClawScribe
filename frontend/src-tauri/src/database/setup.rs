use log::info;
use tauri::{AppHandle, Emitter, Manager};
use tauri_plugin_dialog::MessageDialogResult;

use super::manager::{DatabaseManager, StartupFailure};
use crate::state::AppState;

/// Initialize database on app startup
/// Handles first launch detection and conditional initialization
pub async fn initialize_database_on_startup(app: &AppHandle) -> Result<(), String> {
    super::recovery::startup_status()?;
    // Check if this is the first launch (no database exists yet)
    let is_first_launch = DatabaseManager::is_first_launch(app)
        .await
        .map_err(|e| format!("Failed to check first launch status: {}", e))?;

    if is_first_launch && super::recovery::data_dir().is_some() {
        return Err("The selected recovery database is missing.".into());
    }
    if is_first_launch {
        info!("First launch detected - will notify window when ready");

        // Delay event emission to ensure window is ready and React listeners are registered
        let app_handle = app.clone();
        tauri::async_runtime::spawn(async move {
            tokio::time::sleep(tokio::time::Duration::from_millis(500)).await;
            app_handle
                .emit("first-launch-detected", ())
                .expect("Failed to emit first-launch-detected event");
            info!("Emitted first-launch-detected after delay");
        });
    } else {
        // Normal flow - initialize database immediately
        let db_manager = DatabaseManager::new_from_app_handle(app)
            .await
            .map_err(|e| {
                record_startup_cause(super::manager::classify_open_error(&e));
                format!("Failed to initialize database manager: {}", e)
            })?;

        let pool = db_manager.pool().clone();
        // Finish bookmark cleanup before publishing the database to recording commands.
        if crate::library::cleanup_orphaned_bookmarks(&pool)
            .await
            .is_err()
        {
            log::warn!("Could not clean abandoned recording bookmarks");
        }
        // Run once per startup in the background; busy foreground work skips it.
        let cleanup_pool = pool.clone();
        let originals = app
            .path()
            .app_data_dir()
            .map(|data| data.join("reference-documents"));
        let imports = app
            .state::<crate::knowledge::KnowledgeState>()
            .documents
            .clone();
        tauri::async_runtime::spawn(async move {
            match originals {
                Ok(root) => {
                    match crate::knowledge::document_cleanup::sweep(&cleanup_pool, &root, &imports)
                        .await
                    {
                        Ok(warnings) => {
                            for warning in warnings {
                                log::warn!("{}", warning);
                            }
                        }
                        Err(warning) => log::warn!("{}", warning),
                    }
                }
                Err(_) => log::warn!("Reference document storage is unavailable for cleanup"),
            }
        });
        tauri::async_runtime::spawn(async move {
            crate::summary::codex_provider::cleanup_orphaned_runs(&pool).await;
        });
        app.manage(AppState { db_manager });
        crate::knowledge::indexer::start_installed_pool(app);
        info!("Database initialized successfully");
    }

    Ok(())
}

static STARTUP_FAILED: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);

/// True once the meeting database could not be opened at startup. The app is
/// then waiting for the recovery choice. Do not show the main window, start
/// a recording or run a command-line request in this state.
pub fn startup_failed() -> bool {
    STARTUP_FAILED.load(std::sync::atomic::Ordering::SeqCst)
}

/// How long the app stays alive for a startup-failure dialog nobody closes (or
/// that never appeared). Ten minutes is long enough to read the message and
/// find the log; after that the process ends with code 1 rather than staying
/// alive invisibly without a window or a tray.
pub(crate) const STARTUP_FAILURE_EXIT_AFTER: std::time::Duration =
    std::time::Duration::from_secs(10 * 60);

#[cfg(test)]
pub(crate) fn set_startup_failed_for_tests(failed: bool) {
    STARTUP_FAILED.store(failed, std::sync::atomic::Ordering::SeqCst);
}

static STARTUP_CAUSE: std::sync::Mutex<Option<StartupFailure>> = std::sync::Mutex::new(None);

fn record_startup_cause(cause: StartupFailure) {
    *STARTUP_CAUSE
        .lock()
        .unwrap_or_else(|error| error.into_inner()) = Some(cause);
}

fn take_startup_cause() -> StartupFailure {
    STARTUP_CAUSE
        .lock()
        .unwrap_or_else(|error| error.into_inner())
        .take()
        .unwrap_or(StartupFailure::Unopenable)
}

pub(crate) const RESTORE_BUTTON: &str = "Restore the copy made before this update";
pub(crate) const RECOVER_BUTTON: &str = "Open recovery library";
pub(crate) const EXIT_BUTTON: &str = "Exit";

/// Text of the dialog shown when the meeting database cannot be opened. It
/// names the cause. The underlying error goes to the log only: it can contain
/// paths and internals that mean nothing to the user.
pub(crate) fn startup_failure_message(
    cause: StartupFailure,
    offers_restore: bool,
    data_dir: Option<&std::path::Path>,
    log_dir: Option<&std::path::Path>,
) -> String {
    let show = |dir: Option<&std::path::Path>| {
        dir.map(|dir| dir.display().to_string())
            .unwrap_or_else(|| "not available".to_string())
    };
    let headline = match cause {
        StartupFailure::NewerBuild => {
            "Your meeting database was last opened by a newer version of ClawScribe. \
             Install that version or a newer one to open it."
        }
        StartupFailure::MigrationFailed => {
            "ClawScribe could not update its meeting database to this version."
        }
        StartupFailure::Unopenable => "ClawScribe could not open its meeting database.",
    };
    let mut message = format!(
        "{headline}\n\nApp data folder: {}\nLog folder: {}\n\n",
        show(data_dir),
        show(log_dir)
    );
    if offers_restore {
        message.push_str(
            "Choose Restore the copy made before this update to put back the copy \
             ClawScribe saved just before the update and start again. The current \
             database is kept beside it under a new name. Enrolled voices are not \
             part of the copy. If the update fails again, install your previous \
             version of ClawScribe; the restored copy opens there.\n\n",
        );
    } else if cause == StartupFailure::MigrationFailed {
        message.push_str("No copy from before this update is available.\n\n");
    }
    message.push_str(
        "Choose Open recovery library to restart ClawScribe in a separate \
         workspace. A previous recovery workspace is reused when available. \
         If you exported a backup, you can restore it from Meetings there. \
         Your current database, recovery files and recordings stay in place.\n\n",
    );
    message.push_str(match cause {
        StartupFailure::NewerBuild => "Choose Exit to close ClawScribe.",
        _ => "Choose Exit to close ClawScribe and check the log.",
    });
    message
}

#[derive(Debug, PartialEq, Eq)]
enum StartupChoice {
    Restore,
    Recover,
    Exit,
}

/// Maps the pressed button to a choice. Closing the dialog exits.
fn startup_choice(result: &MessageDialogResult, offers_restore: bool) -> StartupChoice {
    match result {
        MessageDialogResult::Custom(label) if offers_restore && label == RESTORE_BUTTON => {
            StartupChoice::Restore
        }
        MessageDialogResult::Custom(label) if label == RECOVER_BUTTON => StartupChoice::Recover,
        MessageDialogResult::Yes if offers_restore => StartupChoice::Restore,
        MessageDialogResult::No if offers_restore => StartupChoice::Recover,
        MessageDialogResult::Ok if !offers_restore => StartupChoice::Recover,
        _ => StartupChoice::Exit,
    }
}

/// Reports a database that could not be opened at startup: logs the error,
/// shows a native error dialog naming the cause, and exits with a non-zero
/// code once the user closes it. After a failed migration it offers to put
/// back the copy made just before it. The dialog is not blocking, because
/// setup runs on the main thread before the event loop starts.
pub fn report_startup_failure(app: &AppHandle, error: &str) {
    use tauri_plugin_dialog::{DialogExt, MessageDialogButtons, MessageDialogKind};

    STARTUP_FAILED.store(true, std::sync::atomic::Ordering::SeqCst);
    log::error!("The meeting database could not be opened: {error}");
    let cause = take_startup_cause();
    let data_dir = app.path().app_data_dir().ok();
    let database = data_dir
        .as_deref()
        .map(|dir| dir.join(super::manager::DATABASE_FILENAME));
    // Restoring after a newer build would go back behind the user's data.
    let copy = match (cause, &database) {
        (StartupFailure::MigrationFailed, Some(database)) => {
            super::manager::pre_update_copy(database).map(|copy| (database.clone(), copy))
        }
        _ => None,
    };
    let offers_restore = copy.is_some();
    log::error!("Startup failure cause: {cause:?}; pre-update copy available: {offers_restore}");
    let message = startup_failure_message(
        cause,
        offers_restore,
        data_dir.as_deref(),
        app.path().app_log_dir().ok().as_deref(),
    );
    // Nothing useful can be shown without the database.
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.hide();
    }
    let buttons = if offers_restore {
        MessageDialogButtons::YesNoCancelCustom(
            RESTORE_BUTTON.into(),
            RECOVER_BUTTON.into(),
            EXIT_BUTTON.into(),
        )
    } else {
        MessageDialogButtons::OkCancelCustom(RECOVER_BUTTON.into(), EXIT_BUTTON.into())
    };
    let choice_app = app.clone();
    // Once a button was pressed, the fallback below must not end the process:
    // it could fall between moving the failed database away and putting the
    // copy in its place.
    let answered = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
    let dialog_answered = answered.clone();
    app.dialog()
        .message(message)
        .title("Recover the meeting library")
        .kind(MessageDialogKind::Error)
        .buttons(buttons)
        .show_with_result(move |result| {
            dialog_answered.store(true, std::sync::atomic::Ordering::SeqCst);
            match startup_choice(&result, offers_restore) {
            StartupChoice::Exit => choice_app.exit(1),
            StartupChoice::Restore => {
                let Some((database, copy)) = copy else {
                    choice_app.exit(1);
                    return;
                };
                spawn_recovery_step(async move {
                    match super::manager::restore_pre_update_copy(&database, &copy).await {
                        Ok(_) => {
                            log::info!(
                                "Restored the pre-update database copy; the failed database was kept beside it"
                            );
                            choice_app.request_restart();
                        }
                        Err(message) => {
                            log::error!("The pre-update database copy could not be restored");
                            let exit_app = choice_app.clone();
                            choice_app
                                .dialog()
                                .message(message)
                                .title("Could not restore the copy")
                                .kind(MessageDialogKind::Error)
                                .show(move |_| exit_app.exit(1));
                        }
                    }
                });
            }
            StartupChoice::Recover => {
                spawn_recovery_step(async move {
                    match super::recovery::prepare().await {
                        Ok(()) => choice_app.request_restart(),
                        Err(message) => {
                            let exit_app = choice_app.clone();
                            choice_app
                                .dialog()
                                .message(message)
                                .title("Could not open a recovery library")
                                .kind(MessageDialogKind::Error)
                                .show(move |_| exit_app.exit(1));
                        }
                    }
                });
            }
            }
        });
    // Fallback: the dialog normally ends the process (above). If it never
    // appears or is never closed, do not stay alive without a window.
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(STARTUP_FAILURE_EXIT_AFTER).await;
        if answered.load(std::sync::atomic::Ordering::SeqCst) {
            return;
        }
        log::error!("The startup error dialog was not closed in time; exiting");
        std::process::exit(1);
    });
}

/// Runs the step chosen in the startup dialog. The window is hidden and the
/// exit fallback is off by then, so a step that dies without ending the
/// process would leave the app running out of sight.
fn spawn_recovery_step(step: impl std::future::Future<Output = ()> + Send + 'static) {
    let step = tauri::async_runtime::spawn(step);
    tauri::async_runtime::spawn(async move {
        if step.await.is_err() {
            log::error!("The chosen recovery step ended unexpectedly; exiting");
            std::process::exit(1);
        }
    });
}

#[cfg(test)]
mod startup_failure_tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn the_message_names_the_data_and_log_folders_in_plain_words() {
        let message = startup_failure_message(
            StartupFailure::Unopenable,
            false,
            Some(Path::new("D:/data/app")),
            Some(Path::new("D:/data/app/logs")),
        );
        assert!(message.contains("could not open its meeting database"));
        assert!(message.contains("App data folder: D:/data/app"));
        assert!(message.contains("Log folder: D:/data/app/logs"));
        assert!(!message.contains("panicked"));
        assert!(!message.contains(RESTORE_BUTTON));
    }

    #[test]
    fn each_cause_is_named_and_only_a_failed_migration_with_a_copy_offers_the_restore() {
        let newer = startup_failure_message(StartupFailure::NewerBuild, false, None, None);
        assert!(newer.contains("last opened by a newer version of ClawScribe"));
        assert!(newer.contains("Install that version or a newer one"));
        assert!(!newer.contains(RESTORE_BUTTON));

        let failed = startup_failure_message(StartupFailure::MigrationFailed, true, None, None);
        assert!(failed.contains("could not update its meeting database to this version"));
        assert!(failed.contains(&format!("Choose {RESTORE_BUTTON}")));
        assert!(failed.contains("kept beside it under a new name"));

        let no_copy = startup_failure_message(StartupFailure::MigrationFailed, false, None, None);
        assert!(no_copy.contains("No copy from before this update is available."));
        assert!(!no_copy.contains(RESTORE_BUTTON));

        for message in [newer, failed, no_copy] {
            assert!(message.contains(&format!("Choose {RECOVER_BUTTON}")));
            assert!(message.contains(&format!("Choose {EXIT_BUTTON}")));
        }
    }

    #[test]
    fn buttons_map_to_choices_and_closing_the_dialog_exits() {
        let custom = |label: &str| MessageDialogResult::Custom(label.into());
        assert_eq!(
            startup_choice(&custom(RESTORE_BUTTON), true),
            StartupChoice::Restore
        );
        assert_eq!(
            startup_choice(&custom(RESTORE_BUTTON), false),
            StartupChoice::Exit
        );
        assert_eq!(
            startup_choice(&custom(RECOVER_BUTTON), true),
            StartupChoice::Recover
        );
        assert_eq!(
            startup_choice(&custom(RECOVER_BUTTON), false),
            StartupChoice::Recover
        );
        assert_eq!(
            startup_choice(&custom(EXIT_BUTTON), true),
            StartupChoice::Exit
        );
        assert_eq!(
            startup_choice(&MessageDialogResult::Yes, true),
            StartupChoice::Restore
        );
        assert_eq!(
            startup_choice(&MessageDialogResult::No, true),
            StartupChoice::Recover
        );
        assert_eq!(
            startup_choice(&MessageDialogResult::Ok, false),
            StartupChoice::Recover
        );
        assert_eq!(
            startup_choice(&MessageDialogResult::Yes, false),
            StartupChoice::Exit
        );
        assert_eq!(
            startup_choice(&MessageDialogResult::Cancel, true),
            StartupChoice::Exit
        );
    }

    #[test]
    fn the_fallback_waits_long_enough_to_read_the_dialog_but_is_bounded() {
        use super::STARTUP_FAILURE_EXIT_AFTER as limit;
        assert!(limit >= std::time::Duration::from_secs(5 * 60));
        assert!(limit <= std::time::Duration::from_secs(60 * 60));
    }

    #[test]
    fn missing_folders_are_reported_not_hidden() {
        let message = startup_failure_message(StartupFailure::Unopenable, false, None, None);
        assert!(message.contains("App data folder: not available"));
        assert!(message.contains("Log folder: not available"));
    }
}
