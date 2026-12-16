use sqlx::sqlite::{SqliteConnectOptions, SqliteJournalMode, SqliteSynchronous};
use sqlx::{ConnectOptions, Connection, Result, Sqlite, SqlitePool, Transaction};
use std::fs;
use std::path::{Path, PathBuf};
use std::time::Duration;
use tauri::Manager;

pub(super) const DATABASE_FILENAME: &str = "meeting_minutes.sqlite";
const SNAPSHOT_NAME: &str = r"^meeting_minutes-\d+-\d{8}T\d{15}\.sqlite$";
const STAGED_SNAPSHOT_NAME: &str =
    r"^\.meeting_minutes-staged-[a-zA-Z0-9]+\.sqlite(?:-journal|-wal|-shm)?$";

pub(super) fn database_exists(root: &Path) -> Result<bool> {
    let inspect = |name: &str| -> std::io::Result<bool> {
        match fs::symlink_metadata(root.join(name)) {
            Ok(metadata) if metadata.is_file() && !crate::local_path::is_link(&metadata) => {
                Ok(true)
            }
            Ok(_) => Err(std::io::Error::other(
                "The database path is not a regular file",
            )),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(error) => Err(error),
        }
    };
    let database = inspect(DATABASE_FILENAME)?;
    for suffix in ["-wal", "-shm", "-journal"] {
        if inspect(&format!("{DATABASE_FILENAME}{suffix}"))? && !database {
            return Err(std::io::Error::other(
                "Database recovery files exist without the database",
            )
            .into());
        }
    }
    Ok(database)
}

#[derive(Clone)]
pub struct DatabaseManager {
    pool: SqlitePool,
    path: PathBuf,
}

impl DatabaseManager {
    pub async fn new(tauri_db_path: &str, backend_db_path: &str) -> Result<Self> {
        Self::open(
            tauri_db_path,
            backend_db_path,
            true,
            publish_migration_snapshot,
        )
        .await
    }

    /// The same backup, repair and migration path as [`Self::new`], without the
    /// step that reads or seals provider credentials through the platform
    /// credential store. The packaged self-test opens its disposable profile this
    /// way so it can never read or write the real credential store.
    pub(crate) async fn new_isolated(tauri_db_path: &str, backend_db_path: &str) -> Result<Self> {
        Self::open(
            tauri_db_path,
            backend_db_path,
            false,
            publish_migration_snapshot,
        )
        .await
    }

    async fn open(
        tauri_db_path: &str,
        backend_db_path: &str,
        migrate_credentials: bool,
        publish_snapshot: SnapshotPublisher,
    ) -> Result<Self> {
        Self::open_with(
            tauri_db_path,
            backend_db_path,
            migrate_credentials,
            publish_snapshot,
            &sqlx::migrate!("./migrations"),
        )
        .await
    }

    async fn open_with(
        tauri_db_path: &str,
        backend_db_path: &str,
        migrate_credentials: bool,
        publish_snapshot: SnapshotPublisher,
        migrator: &sqlx::migrate::Migrator,
    ) -> Result<Self> {
        forget_pre_update_copy(Path::new(tauri_db_path));
        if let Some(parent_dir) = Path::new(tauri_db_path).parent() {
            if !parent_dir.exists() {
                fs::create_dir_all(parent_dir).map_err(|e| sqlx::Error::Io(e))?;
            }
        }

        if !Path::new(tauri_db_path).exists() {
            if Path::new(backend_db_path).exists() {
                log::info!("Migrating the legacy local database");
                snapshot_database(Path::new(backend_db_path), Path::new(tauri_db_path)).await?;
            } else {
                log::info!("Creating the local database");
                // SQLx's URL parser treats the `?` in Windows verbatim paths
                // as a query delimiter and decodes percent escapes in filenames.
                connection_options(Path::new(tauri_db_path))
                    .create_if_missing(true)
                    .connect()
                    .await?
                    .close()
                    .await?;
            }
        }

        // Scrub replaced legacy credentials from database pages on every connection.
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .after_connect(|connection, _| {
                Box::pin(async move {
                    sqlx::query("PRAGMA secure_delete = ON")
                        .execute(connection)
                        .await?;
                    Ok(())
                })
            })
            .connect_with(connection_options(Path::new(tauri_db_path)))
            .await?;

        let path = Path::new(tauri_db_path);
        match Self::prepare(&pool, path, migrator, publish_snapshot, migrate_credentials).await {
            Ok(()) => Ok(DatabaseManager {
                pool,
                path: PathBuf::from(tauri_db_path),
            }),
            Err(error) => {
                // Release every file handle, so the startup dialog can keep the
                // failed database under a new name and put a copy in its place.
                pool.close().await;
                Err(error)
            }
        }
    }

    /// Backup, migration and startup repairs of an opened database.
    async fn prepare(
        pool: &SqlitePool,
        path: &Path,
        migrator: &sqlx::migrate::Migrator,
        publish_snapshot: SnapshotPublisher,
        migrate_credentials: bool,
    ) -> Result<()> {
        if remove_abandoned_snapshot_staging(path).is_err() {
            log::warn!("Could not remove abandoned pre-migration database staging files");
        }
        if backup_before_migrations(pool, path, migrator, publish_snapshot)
            .await
            .is_err()
        {
            log::warn!("Could not create the pre-migration database backup; continuing startup");
        }
        Self::reconcile_line_ending_checksums(pool, migrator).await?;
        migrator.run(pool).await?;
        // Earlier builds could leave enrolled voices behind after opt-out.
        sqlx::query(
            "DELETE FROM speaker_profiles WHERE (SELECT enabled FROM speaker_profile_preferences WHERE id = 1) = 0",
        )
        .execute(pool)
        .await?;
        sqlx::query("UPDATE knowledge_requests SET status='interrupted',failure='application_interrupted' WHERE status IN ('preparing','running')")
            .execute(pool).await?;
        if prune_expired_snapshots(path).is_err() {
            log::warn!("Could not remove expired pre-migration database backups");
        }
        if scrub_speaker_profile_snapshots(path).await.is_err() {
            log::warn!("Could not scrub saved voices from pre-migration database backups");
        }
        crate::database::repositories::summary::SummaryProcessesRepository::fail_interrupted_processes(pool).await?;
        if migrate_credentials {
            crate::database::repositories::setting::migrate_provider_credentials(pool).await;
        }
        // SQLite owns WAL recovery and checkpointing for the live database.
        sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(pool)
            .await?;
        // A large library fills its rebuilt keyword index after the window opens.
        crate::knowledge::keyword_index::resume(pool).await;

        Ok(())
    }

    /// The live DB uses secure_delete on every connection. Checkpoint old WAL
    /// frames as well and scrub any snapshots left by an earlier build.
    pub(crate) async fn finish_speaker_profile_deletion(&self) -> bool {
        let snapshots_clean = scrub_speaker_profile_snapshots(&self.path).await.is_ok();
        let checkpoint = sqlx::query_as::<_, (i64, i64, i64)>("PRAGMA wal_checkpoint(TRUNCATE)")
            .fetch_one(&self.pool)
            .await;
        snapshots_clean && matches!(checkpoint, Ok((0, _, _)))
    }

    /// Repair `_sqlx_migrations` checksums that differ from this build's
    /// embedded migrations only by line endings.
    ///
    /// SQLx hashes migration files at compile time, so a build compiled from
    /// a CRLF-converted checkout embeds different checksums than one compiled
    /// from an LF checkout — and refuses to open databases stamped by the
    /// other variant ("previously applied but has been modified"), locking
    /// installed clients out of their data. When the stored checksum matches
    /// the embedded SQL under either line-ending convention, the migration is
    /// logically identical, so re-stamp it with this build's checksum.
    async fn reconcile_line_ending_checksums(
        pool: &SqlitePool,
        migrator: &sqlx::migrate::Migrator,
    ) -> Result<()> {
        // The ledger only exists once migrations have run at least once.
        let ledger_exists: Option<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
        )
        .fetch_optional(pool)
        .await?;
        if ledger_exists.is_none() {
            return Ok(());
        }

        for migration in migrator.iter() {
            let stored: Option<Vec<u8>> =
                sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = ?")
                    .bind(migration.version)
                    .fetch_optional(pool)
                    .await?;
            let Some(stored) = stored else {
                continue;
            };
            if stored.as_slice() == migration.checksum.as_ref() {
                continue;
            }

            if line_ending_variant_checksums(&migration.sql)
                .iter()
                .any(|variant| variant.as_slice() == stored.as_slice())
            {
                log::warn!("Repairing known migration line-ending checksum drift");
                sqlx::query("UPDATE _sqlx_migrations SET checksum = ? WHERE version = ?")
                    .bind(migration.checksum.as_ref())
                    .bind(migration.version)
                    .execute(pool)
                    .await?;
            }
        }

        Ok(())
    }

    // NOTE: So for the first time users they needs to start the application
    // after they can just delete the existing .sqlite file and then copy the existing .db file to
    // the current app dir, So the system detects legacy db and copy it and starts with that data
    // (Newly created .sqlite with the copied content from .db)
    pub async fn new_from_app_handle(app_handle: &tauri::AppHandle) -> Result<Self> {
        // Resolve the app's data directory
        let app_data_dir = app_handle
            .path()
            .app_data_dir()
            .map_err(std::io::Error::other)?;
        database_exists(&app_data_dir)?;
        if !app_data_dir.exists() {
            fs::create_dir_all(&app_data_dir).map_err(|e| sqlx::Error::Io(e))?;
        }

        // Define database paths
        let tauri_db_path = app_data_dir
            .join(DATABASE_FILENAME)
            .to_string_lossy()
            .to_string();
        // Legacy backend DB path (for auto-migration if exists)
        let backend_db_path = app_data_dir
            .join("meeting_minutes.db")
            .to_string_lossy()
            .to_string();

        // WAL files can contain the only copy of committed transactions. Never
        // remove them in response to an opening error; preserve the complete
        // database for SQLite recovery or repair on a separate copy.
        match Self::new(&tauri_db_path, &backend_db_path).await {
            Ok(db_manager) => {
                log::info!("Database opened successfully");
                Ok(db_manager)
            }
            Err(e) => {
                log::error!(
                    "Database could not be opened. Database and recovery files were preserved."
                );
                Err(e)
            }
        }
    }

    /// Check if this is the first launch (sqlite database doesn't exist yet)
    pub async fn is_first_launch(app_handle: &tauri::AppHandle) -> Result<bool> {
        let app_data_dir = app_handle
            .path()
            .app_data_dir()
            .map_err(std::io::Error::other)?;
        Ok(!database_exists(&app_data_dir)?)
    }

    /// Import a legacy database from the specified path and initialize
    pub async fn import_legacy_database(
        app_handle: &tauri::AppHandle,
        legacy_db_path: &str,
    ) -> Result<Self> {
        let app_data_dir = app_handle
            .path()
            .app_data_dir()
            .map_err(std::io::Error::other)?;
        Self::import_legacy_database_in_dir(&app_data_dir, legacy_db_path, true).await
    }

    async fn import_legacy_database_in_dir(
        app_data_dir: &Path,
        legacy_db_path: &str,
        migrate_credentials: bool,
    ) -> Result<Self> {
        if database_exists(app_data_dir)? {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                "Database already exists",
            )
            .into());
        }
        // Opening would otherwise create an empty database and report a
        // successful import, which blocks every later attempt.
        if !Path::new(legacy_db_path).is_file() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::NotFound,
                "Legacy database not found",
            )
            .into());
        }
        if !app_data_dir.exists() {
            fs::create_dir_all(app_data_dir).map_err(sqlx::Error::Io)?;
        }

        let tauri_db_path = app_data_dir
            .join(DATABASE_FILENAME)
            .to_string_lossy()
            .to_string();
        log::info!("Importing legacy database into current storage");
        if migrate_credentials {
            Self::new(&tauri_db_path, legacy_db_path).await
        } else {
            Self::new_isolated(&tauri_db_path, legacy_db_path).await
        }
    }

    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    pub async fn with_transaction<T, F, Fut>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut Transaction<'_, Sqlite>) -> Fut,
        Fut: std::future::Future<Output = Result<T>>,
    {
        let mut tx = self.pool.begin().await?;
        let result = f(&mut tx).await;

        match result {
            Ok(val) => {
                tx.commit().await?;
                Ok(val)
            }
            Err(err) => {
                tx.rollback().await?;
                Err(err)
            }
        }
    }

    /// Cleanup database connection and checkpoint WAL
    /// This should be called on application shutdown to ensure:
    /// - All WAL changes are written to the main database file
    /// - The .wal and .shm files are deleted
    /// - Connection pool is gracefully closed
    pub async fn cleanup(&self) -> Result<()> {
        log::info!("Starting database cleanup...");

        // Force checkpoint of WAL to main database file and remove WAL file
        // TRUNCATE mode: checkpoints all pages AND deletes the WAL file
        match sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&self.pool)
            .await
        {
            Ok(_) => log::info!("WAL checkpoint completed successfully"),
            Err(_e) => log::warn!("WAL checkpoint failed (non-fatal)"),
        }

        // Close the connection pool gracefully
        self.pool.close().await;
        log::info!("Database connection pool closed");

        Ok(())
    }
}

fn connection_options(path: &Path) -> SqliteConnectOptions {
    SqliteConnectOptions::new()
        .filename(path)
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .busy_timeout(Duration::from_secs(5))
        .foreign_keys(true)
}

type SnapshotPublisher = fn(tempfile::TempPath, &Path) -> std::io::Result<()>;

async fn backup_before_migrations(
    pool: &SqlitePool,
    database: &Path,
    migrator: &sqlx::migrate::Migrator,
    publish_snapshot: SnapshotPublisher,
) -> Result<()> {
    let ledger: i64 = sqlx::query_scalar(
        "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
    )
    .fetch_one(pool)
    .await?;
    if ledger == 0 {
        let user_tables: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM sqlite_master WHERE type = 'table' AND name NOT GLOB 'sqlite_*'",
        )
        .fetch_one(pool)
        .await?;
        if user_tables == 0 {
            return Ok(());
        }
    }
    let applied: Vec<i64> = if ledger > 0 {
        sqlx::query_scalar("SELECT version FROM _sqlx_migrations WHERE success = 1")
            .fetch_all(pool)
            .await?
    } else {
        Vec::new()
    };
    if migrator
        .iter()
        .all(|migration| applied.contains(&migration.version))
    {
        return Ok(());
    }
    let root = database.parent().unwrap_or(Path::new(".")).join("backups");
    fs::create_dir_all(&root).map_err(sqlx::Error::Io)?;
    verify_snapshot_directory(&root)?;
    let old_version = applied.iter().max().copied().unwrap_or(0);
    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%9f");
    let target = root.join(format!("meeting_minutes-{old_version}-{stamp}.sqlite"));
    let staged = tempfile::Builder::new()
        .prefix(".meeting_minutes-staged-")
        .suffix(".sqlite")
        .tempfile_in(&root)?
        .into_temp_path();
    // The copy keeps every table, derived indexes included: the old version
    // that may open it has no way to rebuild them.
    let started = std::time::Instant::now();
    sqlx::query("VACUUM INTO ?")
        .bind(staged.to_string_lossy().as_ref())
        .execute(pool)
        .await?;
    let bytes = fs::metadata(&staged).map(|metadata| metadata.len()).ok();
    publish_snapshot(staged, &target)?;
    remember_pre_update_copy(database, &target);
    log::info!(
        "Pre-migration database backup took {} ms for {} MiB",
        started.elapsed().as_millis(),
        bytes.map_or_else(
            || "unknown".to_owned(),
            |bytes| (bytes / (1024 * 1024)).to_string()
        ),
    );
    if scrub_snapshot_profiles(&target).await.is_err() {
        log::warn!("Could not scrub saved voices from the new pre-migration database backup; keeping the rollback copy");
    }
    // Only prune our snapshots, after publishing a successful replacement.
    let pattern = regex::Regex::new(SNAPSHOT_NAME).expect("snapshot filename pattern");
    let mut backups = fs::read_dir(&root)
        .map_err(sqlx::Error::Io)?
        .filter_map(|entry| entry.ok())
        .filter(|entry| pattern.is_match(&entry.file_name().to_string_lossy()))
        .filter_map(|entry| {
            let metadata = fs::symlink_metadata(entry.path()).ok()?;
            if !metadata.is_file() || crate::local_path::is_link(&metadata) {
                return None;
            }
            Some((metadata.modified().ok()?, entry.path()))
        })
        .collect::<Vec<_>>();
    backups.sort_by(|a, b| b.cmp(a));
    for (_, path) in backups.into_iter().skip(2) {
        fs::remove_file(path).map_err(sqlx::Error::Io)?;
    }
    Ok(())
}

fn publish_migration_snapshot(staged: tempfile::TempPath, target: &Path) -> std::io::Result<()> {
    // SQLite has closed the destination. Flush it before the same-directory
    // rename makes it visible to recovery and retention.
    fs::OpenOptions::new()
        .write(true)
        .open(&staged)?
        .sync_all()?;
    staged
        .persist_noclobber(target)
        .map_err(|error| error.error)
}

fn verify_snapshot_directory(root: &Path) -> std::io::Result<()> {
    let metadata = fs::symlink_metadata(root)?;
    if !metadata.is_dir() || crate::local_path::is_link(&metadata) {
        return Err(std::io::Error::other(
            "The database backup directory is not a regular directory",
        ));
    }
    Ok(())
}

fn remove_abandoned_snapshot_staging(database: &Path) -> std::io::Result<()> {
    let root = database.parent().unwrap_or(Path::new(".")).join("backups");
    match verify_snapshot_directory(&root) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    }
    // Only exact staging names and their SQLite sidecars qualify.
    let pattern = regex::Regex::new(STAGED_SNAPSHOT_NAME).expect("staging filename pattern");
    let mut result = Ok(());
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if pattern.is_match(&entry.file_name().to_string_lossy()) {
            let path = entry.path();
            let outcome = fs::symlink_metadata(&path).and_then(|metadata| {
                if metadata.is_file() && !crate::local_path::is_link(&metadata) {
                    fs::remove_file(&path)
                } else {
                    Ok(())
                }
            });
            if let Err(error) = outcome {
                result = Err(error);
            }
        }
    }
    result
}

async fn scrub_speaker_profile_snapshots(database: &Path) -> Result<()> {
    static SCRUB: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = SCRUB.lock().await;
    let root = database.parent().unwrap_or(Path::new(".")).join("backups");
    match verify_snapshot_directory(&root) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error.into()),
    }
    let published = regex::Regex::new(SNAPSHOT_NAME).expect("snapshot filename pattern");
    let mut result = Ok(());
    for entry in fs::read_dir(&root)? {
        let entry = entry?;
        if published.is_match(&entry.file_name().to_string_lossy()) {
            if let Err(error) = scrub_snapshot_profiles(&entry.path()).await {
                result = Err(error);
            }
        }
    }
    result
}

async fn scrub_snapshot_profiles(path: &Path) -> Result<()> {
    // Avoid following links through SQLite's auxiliary filenames as well.
    for suffix in ["", "-wal", "-shm", "-journal"] {
        let mut file = path.as_os_str().to_os_string();
        file.push(suffix);
        match fs::symlink_metadata(&file) {
            Ok(metadata) if metadata.is_file() && !crate::local_path::is_link(&metadata) => {}
            Err(error) if !suffix.is_empty() && error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err(error.into()),
            Ok(_) => {
                return Err(
                    std::io::Error::other("A database backup path is not a regular file").into(),
                )
            }
        }
    }
    let options = SqliteConnectOptions::new()
        .filename(path)
        .create_if_missing(false)
        .busy_timeout(Duration::from_secs(5));
    let mut reader = options.clone().read_only(true).connect().await?;
    // Backups predating speaker profiles have neither table.
    let tables: Vec<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name IN ('speaker_profile_suggestions', 'speaker_profiles')",
    ).fetch_all(&mut reader).await?;
    let mut deletes = Vec::new();
    for (table, has_rows, delete) in [
        (
            "speaker_profile_suggestions",
            "SELECT EXISTS(SELECT 1 FROM speaker_profile_suggestions)",
            "DELETE FROM speaker_profile_suggestions",
        ),
        (
            "speaker_profiles",
            "SELECT EXISTS(SELECT 1 FROM speaker_profiles)",
            "DELETE FROM speaker_profiles",
        ),
    ] {
        if tables.iter().any(|name| name == table)
            && sqlx::query_scalar::<_, bool>(has_rows)
                .fetch_one(&mut reader)
                .await?
        {
            deletes.push(delete);
        }
    }
    reader.close().await?;
    if deletes.is_empty() {
        return Ok(());
    }

    let file = fs::OpenOptions::new().write(true).open(path)?;
    let original_mtime = file.metadata()?.modified()?;
    let scrub = async {
        let mut connection = options
            .journal_mode(SqliteJournalMode::Delete)
            .pragma("secure_delete", "ON")
            .connect()
            .await?;
        let deletion = async {
            let mut tx = connection.begin().await?;
            for statement in deletes {
                sqlx::query(statement).execute(&mut *tx).await?;
            }
            tx.commit().await
        }
        .await;
        deletion.and(connection.close().await)
    }
    .await;
    // Scrubbing must not extend the lifetime of a copy, including after a
    // rollback or a journal-mode change.
    let restored = file.set_times(fs::FileTimes::new().set_modified(original_mtime));
    scrub.and(restored.map_err(sqlx::Error::Io))
}

#[cfg(test)]
fn stamp_snapshot(path: &Path, modified: std::time::SystemTime) -> std::io::Result<()> {
    fs::OpenOptions::new()
        .write(true)
        .open(path)?
        .set_times(fs::FileTimes::new().set_modified(modified))
}

fn prune_expired_snapshots(database: &Path) -> std::io::Result<()> {
    let root = database.parent().unwrap_or(Path::new(".")).join("backups");
    match verify_snapshot_directory(&root) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error),
    }
    let pattern = regex::Regex::new(SNAPSHOT_NAME).expect("snapshot filename pattern");
    let mut snapshots = Vec::new();
    for entry in fs::read_dir(root)? {
        let entry = entry?;
        if !pattern.is_match(&entry.file_name().to_string_lossy()) {
            continue;
        }
        let metadata = fs::symlink_metadata(entry.path())?;
        if metadata.is_file() && !crate::local_path::is_link(&metadata) {
            snapshots.push((metadata.modified()?, entry.path()));
        }
    }
    // The newest copy is the only way back from the last update, however long
    // ago that was. Older copies expire after 14 days.
    snapshots.sort_by(|a, b| b.cmp(a));
    for (modified, path) in snapshots.into_iter().skip(1) {
        if modified
            .elapsed()
            .is_ok_and(|age| age > Duration::from_secs(14 * 24 * 60 * 60))
        {
            fs::remove_file(path)?;
        }
    }
    Ok(())
}

/// Why the meeting database could not be opened at startup.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum StartupFailure {
    /// A newer ClawScribe applied a migration this build does not know.
    NewerBuild,
    /// A migration of this build could not be applied.
    MigrationFailed,
    /// The file could not be opened or read as a meeting database.
    Unopenable,
}

/// The newest migration this build carries.
fn latest_known_migration() -> i64 {
    sqlx::migrate!("./migrations")
        .iter()
        .map(|migration| migration.version)
        .max()
        .unwrap_or(0)
}

/// Sorts an opening error into the causes the startup dialog names. SQLx
/// reports a database stamped with a migration it does not carry as
/// `VersionMissing` before it applies anything.
pub(crate) fn classify_open_error(error: &sqlx::Error) -> StartupFailure {
    use sqlx::migrate::MigrateError;
    match error {
        sqlx::Error::Migrate(error) => match error.as_ref() {
            MigrateError::VersionMissing(version) if *version > latest_known_migration() => {
                StartupFailure::NewerBuild
            }
            // An older unknown migration comes from another build line; a copy
            // from before this update carries it too.
            MigrateError::VersionMissing(_) => StartupFailure::Unopenable,
            _ => StartupFailure::MigrationFailed,
        },
        _ => StartupFailure::Unopenable,
    }
}

/// The copy this process made of each database just before running its
/// pending migrations. Only that copy is offered for restoring: an older one
/// could predate meetings saved since.
static PRE_UPDATE_COPIES: std::sync::Mutex<std::collections::BTreeMap<PathBuf, PathBuf>> =
    std::sync::Mutex::new(std::collections::BTreeMap::new());

fn pre_update_copies(
) -> std::sync::MutexGuard<'static, std::collections::BTreeMap<PathBuf, PathBuf>> {
    PRE_UPDATE_COPIES
        .lock()
        .unwrap_or_else(|error| error.into_inner())
}

fn remember_pre_update_copy(database: &Path, copy: &Path) {
    pre_update_copies().insert(database.to_path_buf(), copy.to_path_buf());
}

fn forget_pre_update_copy(database: &Path) {
    pre_update_copies().remove(database);
}

fn is_regular_file(path: &Path) -> bool {
    fs::symlink_metadata(path)
        .is_ok_and(|metadata| metadata.is_file() && !crate::local_path::is_link(&metadata))
}

/// The copy made just before this start ran its migrations on `database`,
/// while it still exists. None when no copy was made.
pub(crate) fn pre_update_copy(database: &Path) -> Option<PathBuf> {
    pre_update_copies()
        .get(database)
        .filter(|copy| is_regular_file(copy))
        .cloned()
}

const RESTORE_FAILED: &str = "The copy could not be put back. Your current database was not changed. Check available disk space and access to the app data folder.";

/// Puts the pre-update `copy` in place of `database`. The current database and
/// its SQLite sidecar files are first kept beside it under a new name (never
/// deleted); the copy itself stays in the backups folder. Returns the name the
/// current database is kept under. Every handle on `database` must be closed.
pub(crate) async fn restore_pre_update_copy(
    database: &Path,
    copy: &Path,
) -> std::result::Result<PathBuf, String> {
    let root = database.parent().unwrap_or(Path::new("."));
    let backups = root.join("backups");
    let name = copy.file_name().map(|name| name.to_string_lossy());
    let pattern = regex::Regex::new(SNAPSHOT_NAME).expect("snapshot filename pattern");
    if copy.parent() != Some(backups.as_path())
        || !name.is_some_and(|name| pattern.is_match(&name))
        || !is_regular_file(copy)
        || verify_snapshot_directory(&backups).is_err()
    {
        return Err("The copy made before this update is no longer available.".into());
    }
    if database.file_name() != Some(std::ffi::OsStr::new(DATABASE_FILENAME))
        || !matches!(database_exists(root), Ok(true))
    {
        return Err(RESTORE_FAILED.into());
    }
    // Read the whole copy through SQLite into a staged file beside the
    // database. A damaged copy fails here, before anything is moved.
    let staged = tempfile::Builder::new()
        .prefix(".meeting_minutes-restore-")
        .suffix(".sqlite")
        .tempfile_in(root)
        .map_err(|_| RESTORE_FAILED)?
        .into_temp_path();
    let read = async {
        let mut source = SqliteConnectOptions::new()
            .filename(copy)
            .read_only(true)
            .create_if_missing(false)
            .busy_timeout(Duration::from_secs(5))
            .connect()
            .await?;
        let checked: Result<String> = sqlx::query_scalar("PRAGMA quick_check")
            .fetch_one(&mut source)
            .await;
        let copied = match checked {
            Ok(result) if result == "ok" => sqlx::query("VACUUM INTO ?")
                .bind(staged.to_string_lossy().as_ref())
                .execute(&mut source)
                .await
                .map(|_| ()),
            Ok(_) => Err(sqlx::Error::Protocol("the copy is damaged".into())),
            Err(error) => Err(error),
        };
        source.close().await?;
        copied?;
        fs::OpenOptions::new()
            .write(true)
            .open(&staged)?
            .sync_all()?;
        Ok::<_, sqlx::Error>(())
    };
    if read.await.is_err() {
        return Err("The copy made before this update could not be read. Your current database was not changed.".into());
    }

    let stamp = chrono::Utc::now().format("%Y%m%dT%H%M%S%3f");
    let kept_name = format!("meeting_minutes-failed-update-{stamp}.sqlite");
    let kept = root.join(&kept_name);
    let mut moves = Vec::new();
    for suffix in ["", "-wal", "-journal", "-shm"] {
        let from = root.join(format!("{DATABASE_FILENAME}{suffix}"));
        let to = root.join(format!("{kept_name}{suffix}"));
        match fs::symlink_metadata(&from) {
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Ok(metadata) if metadata.is_file() && !crate::local_path::is_link(&metadata) => {}
            _ => {
                undo_moves(&moves);
                return Err(RESTORE_FAILED.into());
            }
        }
        // `rename` replaces an existing target on Windows; never let it.
        if fs::symlink_metadata(&to).is_ok() || fs::rename(&from, &to).is_err() {
            undo_moves(&moves);
            return Err(RESTORE_FAILED.into());
        }
        moves.push((from, to));
    }
    if staged.persist_noclobber(database).is_err() {
        if undo_moves(&moves) {
            return Err(RESTORE_FAILED.into());
        }
        return Err(format!(
            "The copy could not be put back, and the current database could not be returned to its place. It is kept as {kept_name} in the app data folder."
        ));
    }
    Ok(kept)
}

/// Moves renamed files back, newest first. True when all of them returned.
fn undo_moves(moves: &[(PathBuf, PathBuf)]) -> bool {
    let mut restored = true;
    for (from, to) in moves.iter().rev() {
        if fs::symlink_metadata(from).is_ok() || fs::rename(to, from).is_err() {
            restored = false;
        }
    }
    restored
}

fn paths_refer_to_same_file(source: &Path, target: &Path) -> bool {
    if source == target {
        return true;
    }
    match (fs::canonicalize(source), fs::canonicalize(target)) {
        (Ok(src), Ok(dst)) => src == dst,
        _ => false,
    }
}

/// A SQLite snapshot includes committed WAL pages even when another reader
/// prevents a complete checkpoint. Never copy only the main database file. The
/// source is opened read-only and is never created, checkpointed or modified:
/// it may be a database the app does not own.
async fn snapshot_database(source: &Path, target: &Path) -> Result<()> {
    if paths_refer_to_same_file(source, target) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidInput,
            "Snapshot source and target paths must differ",
        )
        .into());
    }
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            SqliteConnectOptions::new()
                .filename(source)
                .read_only(true)
                .create_if_missing(false)
                .busy_timeout(Duration::from_secs(5)),
        )
        .await?;
    let staged = match tempfile::NamedTempFile::new_in(target.parent().unwrap_or(Path::new("."))) {
        Ok(file) => file.into_temp_path(),
        Err(error) => {
            pool.close().await;
            return Err(sqlx::Error::Io(error));
        }
    };
    let vacuum = sqlx::query("VACUUM INTO ?")
        .bind(staged.to_string_lossy().as_ref())
        .execute(&pool)
        .await;
    pool.close().await;
    vacuum?;
    std::fs::rename(&staged, target).map_err(sqlx::Error::Io)?;
    Ok(())
}

/// SHA-384 checksums of the migration SQL under both line-ending
/// conventions, matching how SQLx hashes migration files at compile time.
fn line_ending_variant_checksums(sql: &str) -> [Vec<u8>; 2] {
    use sha2::{Digest, Sha384};

    let lf = sql.replace("\r\n", "\n");
    let crlf = lf.replace('\n', "\r\n");
    [
        Sha384::digest(lf.as_bytes()).to_vec(),
        Sha384::digest(crlf.as_bytes()).to_vec(),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;
    use sha2::{Digest, Sha384};

    /// Measures the update path on a synthetic library copy that is safe to
    /// change: `CLAWSCRIBE_SYNTHETIC_DB` names a file migrated up to the
    /// previous release, with its `_sqlx_migrations` ledger. Never point it
    /// at a real library.
    #[tokio::test]
    #[ignore = "needs a synthetic library; run by hand for measurements"]
    async fn measure_update_and_search_on_a_synthetic_library() {
        use crate::knowledge::{keyword_index, retrieval, store::literal};
        use std::time::Instant;
        let path = PathBuf::from(std::env::var("CLAWSCRIBE_SYNTHETIC_DB").unwrap());
        let pool = SqlitePool::connect_with(connection_options(&path))
            .await
            .unwrap();
        let migrator = sqlx::migrate!("./migrations");
        let started = Instant::now();
        backup_before_migrations(&pool, &path, &migrator, publish_migration_snapshot)
            .await
            .unwrap();
        println!("pre-migration copy: {} ms", started.elapsed().as_millis());
        let started = Instant::now();
        DatabaseManager::reconcile_line_ending_checksums(&pool, &migrator)
            .await
            .unwrap();
        migrator.run(&pool).await.unwrap();
        println!("migrations: {} ms", started.elapsed().as_millis());
        println!(
            "fill pending: {}",
            keyword_index::pending(&pool).await.unwrap()
        );
        let started = Instant::now();
        let added = keyword_index::backfill(&pool).await.unwrap();
        println!(
            "background fill: {added} rows in {} ms",
            started.elapsed().as_millis()
        );
        let meetings: Vec<String> = sqlx::query_scalar("SELECT id FROM meetings ORDER BY rowid")
            .fetch_all(&pool)
            .await
            .unwrap();
        for query in [
            "Özgür",
            "jörg",
            "bär",
            "söder",
            "größeren",
            "grösseren",
            "groesseren",
            "GRÖSSEREN",
            "verfugbarkeit",
            "kosten budget",
            "projekt",
        ] {
            let mut conn = pool.acquire().await.unwrap();
            let started = Instant::now();
            let hits = literal::search_transcript_terms(&mut conn, query, None, 50)
                .await
                .unwrap();
            println!(
                "archive {query:?}: {} ms, passages {}, oldest meeting found {}, limited {}",
                started.elapsed().as_millis(),
                hits.passages.len(),
                hits.passages
                    .iter()
                    .any(|hit| hit.meeting_id == meetings[0]),
                hits.limited
            );
        }
        let question = "Was haben wir zum Budget der nächsten Phase entschieden";
        let body = r#""haben" OR "wir" OR "Budget" OR "nächsten" OR "Phase" OR "entschieden""#;
        let expression = format!(
            r#"text: ({body}) OR speaker: ("Was" OR "haben" OR "wir" OR "zum" OR "Budget" OR "der" OR "nächsten" OR "Phase" OR "entschieden")"#
        );
        for (label, scope) in [
            ("oldest meeting", &meetings[..1]),
            ("newest meeting", &meetings[meetings.len() - 1..]),
            ("20 meetings", &meetings[..20]),
            ("100 meetings", &meetings[..100]),
            ("all meetings", &meetings[..]),
        ] {
            let allowed = serde_json::to_string(scope).unwrap();
            for (term, expression) in [
                ("question", expression.as_str()),
                ("projekt", r#"text: ("projekt")"#),
            ] {
                let started = Instant::now();
                let hits =
                    retrieval::keyword_candidates(&pool, scope, &allowed, "[]", expression, body)
                        .await
                        .unwrap();
                println!(
                    "keyword {label} {term}: {} ms SQL, {} hits",
                    started.elapsed().as_millis(),
                    hits.len()
                );
            }
        }
        let frozen = retrieval::FrozenScope {
            scope: crate::knowledge::types::KnowledgeScope::Meeting {
                meeting_id: meetings[0].clone(),
            },
            meeting_ids: vec![meetings[0].clone()],
            document_ids: Vec::new(),
        };
        let started = Instant::now();
        let passages = retrieval::search_channels(&pool, &frozen, question, None)
            .await
            .unwrap();
        println!(
            "one-meeting question end to end (with passage checks): {} ms, {} passages",
            started.elapsed().as_millis(),
            passages.len()
        );
        let mut tx = pool.begin().await.unwrap();
        let started = Instant::now();
        sqlx::query("DELETE FROM knowledge_sources WHERE meeting_id=?")
            .bind(&meetings[5])
            .execute(&mut *tx)
            .await
            .unwrap();
        println!(
            "source delete trigger: {} ms",
            started.elapsed().as_millis()
        );
        tx.rollback().await.unwrap();
        pool.close().await;
    }

    #[tokio::test]
    async fn fresh_database_uses_the_literal_filename() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("meeting%20minutes.sqlite");
        let legacy = dir.path().join("missing.db");
        let manager =
            DatabaseManager::new_isolated(database.to_str().unwrap(), legacy.to_str().unwrap())
                .await
                .unwrap();

        manager.cleanup().await.unwrap();
        assert!(database.is_file());
        assert!(!dir.path().join("meeting minutes.sqlite").exists());
    }

    #[tokio::test]
    async fn startup_prunes_expired_snapshots_and_preserves_recent_and_unowned_files() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join("meeting_minutes.sqlite");
        let legacy = dir.path().join("missing.db");
        let manager = DatabaseManager::new(database.to_str().unwrap(), legacy.to_str().unwrap())
            .await
            .unwrap();
        manager.pool.close().await;
        let backups = dir.path().join("backups");
        assert!(!backups.exists());
        fs::create_dir(&backups).unwrap();
        let old = backups.join("meeting_minutes-1-20260101T000000000000000.sqlite");
        let recent = backups.join("meeting_minutes-2-20260102T000000000000000.sqlite");
        let unowned = backups.join("manual.sqlite");
        for file in [&old, &recent, &unowned] {
            fs::write(file, b"snapshot").unwrap();
        }
        let expired = std::time::SystemTime::now() - Duration::from_secs(15 * 24 * 60 * 60);
        for file in [&old, &unowned] {
            fs::OpenOptions::new()
                .write(true)
                .open(file)
                .unwrap()
                .set_times(fs::FileTimes::new().set_modified(expired))
                .unwrap();
        }
        let manager = DatabaseManager::new(database.to_str().unwrap(), legacy.to_str().unwrap())
            .await
            .unwrap();
        assert!(!old.exists());
        assert!(recent.exists());
        assert!(unowned.exists());
        manager.pool.close().await;
    }

    #[tokio::test]
    async fn startup_removes_voices_left_by_an_earlier_opt_out() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DATABASE_FILENAME);
        let legacy = dir.path().join("missing.db");
        let open =
            || DatabaseManager::new_isolated(path.to_str().unwrap(), legacy.to_str().unwrap());
        let manager = open().await.unwrap();
        sqlx::query("INSERT INTO speaker_profiles VALUES ('alex', 'model', 'Alex', X'00')")
            .execute(&manager.pool)
            .await
            .unwrap();
        manager.pool.close().await;
        let manager = open().await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM speaker_profiles")
                .fetch_one(&manager.pool)
                .await
                .unwrap(),
            0
        );
    }

    #[tokio::test]
    async fn scrubbing_a_clean_snapshot_preserves_its_bytes_and_expiration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DATABASE_FILENAME);
        let backups = dir.path().join("backups");
        fs::create_dir(&backups).unwrap();
        let old = backups.join("meeting_minutes-1-20261101T000000000000000.sqlite");
        let mut connection = SqliteConnectOptions::new()
            .filename(&old)
            .create_if_missing(true)
            .connect()
            .await
            .unwrap();
        sqlx::query("CREATE TABLE speaker_profiles (embedding BLOB)")
            .execute(&mut connection)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE speaker_profile_suggestions (speaker TEXT)")
            .execute(&mut connection)
            .await
            .unwrap();
        connection.close().await.unwrap();
        let expired = std::time::SystemTime::now() - Duration::from_secs(20 * 24 * 60 * 60);
        stamp_snapshot(&old, expired).unwrap();
        let bytes = fs::read(&old).unwrap();
        let modified = fs::metadata(&old).unwrap().modified().unwrap();

        scrub_speaker_profile_snapshots(&path).await.unwrap();

        assert_eq!(fs::read(&old).unwrap(), bytes);
        assert_eq!(fs::metadata(&old).unwrap().modified().unwrap(), modified);
        // The newest copy is never pruned by age; a newer one lets this expire.
        let newer = backups.join("meeting_minutes-2-20261201T000000000000000.sqlite");
        fs::write(&newer, b"snapshot").unwrap();
        prune_expired_snapshots(&path).unwrap();
        assert!(!old.exists());
        assert!(newer.exists());
    }

    #[tokio::test]
    async fn startup_migrates_after_snapshot_publish_fails_and_cleans_the_stage() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DATABASE_FILENAME);
        let legacy = dir.path().join("missing.db");
        let mut connection = connection_options(&path)
            .create_if_missing(true)
            .connect()
            .await
            .unwrap();
        sqlx::query("CREATE TABLE legacy_data (value TEXT)")
            .execute(&mut connection)
            .await
            .unwrap();
        sqlx::query("INSERT INTO legacy_data VALUES ('preserved')")
            .execute(&mut connection)
            .await
            .unwrap();
        connection.close().await.unwrap();

        let manager = DatabaseManager::open(
            path.to_str().unwrap(),
            legacy.to_str().unwrap(),
            false,
            |staged, target| {
                // A destination collision makes the real no-clobber rename fail.
                fs::copy(&staged, target).unwrap();
                Err(publish_migration_snapshot(staged, target).unwrap_err())
            },
        )
        .await
        .unwrap();

        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM speaker_profile_preferences")
                .fetch_one(&manager.pool)
                .await
                .unwrap(),
            1
        );
        assert_eq!(
            sqlx::query_scalar::<_, String>("SELECT value FROM legacy_data")
                .fetch_one(&manager.pool)
                .await
                .unwrap(),
            "preserved"
        );
        let files = fs::read_dir(dir.path().join("backups"))
            .unwrap()
            .collect::<std::io::Result<Vec<_>>>()
            .unwrap();
        assert_eq!(files.len(), 1);
        assert!(regex::Regex::new(SNAPSHOT_NAME)
            .unwrap()
            .is_match(&files[0].file_name().to_string_lossy()));
        manager.pool.close().await;
    }

    #[tokio::test]
    async fn a_failed_voice_scrub_keeps_the_published_rollback_snapshot() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DATABASE_FILENAME);
        let pool = SqlitePool::connect_with(connection_options(&path).create_if_missing(true))
            .await
            .unwrap();
        let migrator = sqlx::migrate!("./migrations");
        migrator.run(&pool).await.unwrap();
        sqlx::query("INSERT INTO speaker_profiles VALUES ('alex', 'model', 'Alex', X'00')")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("CREATE TRIGGER fail_scrub BEFORE DELETE ON speaker_profiles BEGIN SELECT RAISE(ABORT, 'synthetic scrub refusal'); END")
            .execute(&pool).await.unwrap();
        sqlx::query("DELETE FROM _sqlx_migrations WHERE version = (SELECT MAX(version) FROM _sqlx_migrations)")
            .execute(&pool).await.unwrap();

        backup_before_migrations(&pool, &path, &migrator, publish_migration_snapshot)
            .await
            .unwrap();

        let backups = dir.path().join("backups");
        let snapshot = fs::read_dir(backups).unwrap().next().unwrap().unwrap();
        assert!(regex::Regex::new(SNAPSHOT_NAME)
            .unwrap()
            .is_match(&snapshot.file_name().to_string_lossy()));
        let mut copy = SqliteConnectOptions::new()
            .filename(snapshot.path())
            .read_only(true)
            .connect()
            .await
            .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, String>("PRAGMA integrity_check")
                .fetch_one(&mut copy)
                .await
                .unwrap(),
            "ok"
        );
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT COUNT(*) FROM speaker_profiles")
                .fetch_one(&mut copy)
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn startup_clears_abandoned_staging_without_blocking_profile_cleanup() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DATABASE_FILENAME);
        let legacy = dir.path().join("missing.db");
        let backups = dir.path().join("backups");
        fs::create_dir(&backups).unwrap();
        let staged_files = [
            backups.join(".meeting_minutes-staged-Ab12.sqlite"),
            backups.join(".meeting_minutes-staged-Ab12.sqlite-journal"),
            backups.join(".meeting_minutes-staged-orphan.sqlite-wal"),
            backups.join(".meeting_minutes-staged-orphan.sqlite-shm"),
        ];
        let unrelated = backups.join(".meeting_minutes-staged-user-created.sqlite");
        for path in staged_files.iter().chain(std::iter::once(&unrelated)) {
            fs::write(path, b"incomplete SQLite file").unwrap();
        }
        // Delete/disable only scrubs published snapshots, even before startup cleanup.
        scrub_speaker_profile_snapshots(&path).await.unwrap();

        let manager =
            DatabaseManager::new_isolated(path.to_str().unwrap(), legacy.to_str().unwrap())
                .await
                .unwrap();
        assert!(staged_files.iter().all(|path| !path.exists()));
        assert!(unrelated.is_file());
        assert!(manager.finish_speaker_profile_deletion().await);
        manager.pool.close().await;
    }

    #[tokio::test]
    async fn migration_snapshots_strip_voice_records_and_old_copies_can_be_scrubbed() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DATABASE_FILENAME);
        let pool = SqlitePool::connect_with(connection_options(&path).create_if_missing(true))
            .await
            .unwrap();
        let migrator = sqlx::migrate!("./migrations");
        migrator.run(&pool).await.unwrap();
        let embedding = (0..1024)
            .map(|index| (index % 137 + 101) as u8)
            .collect::<Vec<_>>();
        sqlx::query("INSERT INTO speaker_profiles VALUES ('alex', 'model', 'Alex', ?)")
            .bind(&embedding)
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at) VALUES ('saved', 'Saved meeting', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO speaker_profile_suggestions VALUES ('saved', 'Speaker 1', X'00', 'alex', 'model')")
            .execute(&pool).await.unwrap();
        sqlx::query("DELETE FROM _sqlx_migrations WHERE version = (SELECT MAX(version) FROM _sqlx_migrations)")
            .execute(&pool).await.unwrap();
        backup_before_migrations(&pool, &path, &migrator, publish_migration_snapshot)
            .await
            .unwrap();

        let backups = dir.path().join("backups");
        let published = fs::read_dir(&backups)
            .unwrap()
            .next()
            .unwrap()
            .unwrap()
            .path();
        assert!(!fs::read(&published)
            .unwrap()
            .windows(embedding.len())
            .any(|bytes| bytes == embedding));
        let old = backups.join("meeting_minutes-1-20261101T000000000000000.sqlite");
        let unrelated = backups.join("manual.sqlite");
        for snapshot in [&old, &unrelated] {
            sqlx::query("VACUUM INTO ?")
                .bind(snapshot.to_str().unwrap())
                .execute(&pool)
                .await
                .unwrap();
            assert!(fs::read(snapshot)
                .unwrap()
                .windows(embedding.len())
                .any(|bytes| bytes == embedding));
        }
        stamp_snapshot(
            &old,
            std::time::SystemTime::now() - Duration::from_secs(24 * 60 * 60),
        )
        .unwrap();
        let original_mtime = fs::metadata(&old).unwrap().modified().unwrap();
        scrub_speaker_profile_snapshots(&path).await.unwrap();
        assert_eq!(
            fs::metadata(&old).unwrap().modified().unwrap(),
            original_mtime
        );

        for snapshot in [&published, &old] {
            assert!(!fs::read(snapshot)
                .unwrap()
                .windows(embedding.len())
                .any(|bytes| bytes == embedding));
            let mut connection = SqliteConnectOptions::new()
                .filename(snapshot)
                .read_only(true)
                .connect()
                .await
                .unwrap();
            for query in [
                "SELECT COUNT(*) FROM speaker_profiles",
                "SELECT COUNT(*) FROM speaker_profile_suggestions",
            ] {
                assert_eq!(
                    sqlx::query_scalar::<_, i64>(query)
                        .fetch_one(&mut connection)
                        .await
                        .unwrap(),
                    0
                );
            }
            assert_eq!(
                sqlx::query_scalar::<_, String>("SELECT title FROM meetings WHERE id = 'saved'")
                    .fetch_one(&mut connection)
                    .await
                    .unwrap(),
                "Saved meeting"
            );
        }
        assert!(fs::read(unrelated)
            .unwrap()
            .windows(embedding.len())
            .any(|bytes| bytes == embedding));
        assert_eq!(
            sqlx::query_scalar::<_, Vec<u8>>("SELECT embedding FROM speaker_profiles")
                .fetch_one(&pool)
                .await
                .unwrap(),
            embedding
        );
    }

    #[tokio::test]
    async fn snapshots_only_for_pending_migrations_keep_the_newest_two() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("meeting.sqlite");
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(connection_options(&path).create_if_missing(true))
            .await
            .unwrap();
        let migrator = sqlx::migrate!("./migrations");
        backup_before_migrations(&pool, &path, &migrator, publish_migration_snapshot)
            .await
            .unwrap();
        assert!(
            !dir.path().join("backups").exists(),
            "fresh databases need no snapshot"
        );
        sqlx::query("CREATE TABLE legacy_data (value TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        backup_before_migrations(&pool, &path, &migrator, publish_migration_snapshot)
            .await
            .unwrap();
        migrator.run(&pool).await.unwrap();
        let backup_dir = dir.path().join("backups");
        assert_eq!(fs::read_dir(&backup_dir).unwrap().count(), 1);
        let leftover = backup_dir.join(".meeting_minutes-staged-Leftover123.sqlite");
        fs::write(&leftover, b"partial snapshot").unwrap();
        stamp_snapshot(
            &leftover,
            std::time::SystemTime::now() + Duration::from_secs(24 * 60 * 60),
        )
        .unwrap();
        backup_before_migrations(&pool, &path, &migrator, publish_migration_snapshot)
            .await
            .unwrap();
        assert_eq!(fs::read_dir(&backup_dir).unwrap().count(), 2);
        sqlx::query("DELETE FROM _sqlx_migrations WHERE version = (SELECT MAX(version) FROM _sqlx_migrations)").execute(&pool).await.unwrap();
        for _ in 0..3 {
            backup_before_migrations(&pool, &path, &migrator, publish_migration_snapshot)
                .await
                .unwrap();
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(fs::read(&leftover).unwrap(), b"partial snapshot");
        remove_abandoned_snapshot_staging(&path).unwrap();
        assert!(!leftover.exists());
        assert_eq!(fs::read_dir(&backup_dir).unwrap().count(), 2);
        for entry in fs::read_dir(&backup_dir).unwrap() {
            let snapshot = SqlitePool::connect(entry.unwrap().path().to_str().unwrap())
                .await
                .unwrap();
            let valid: String = sqlx::query_scalar("PRAGMA integrity_check")
                .fetch_one(&snapshot)
                .await
                .unwrap();
            assert_eq!(valid, "ok");
            snapshot.close().await;
        }
        pool.close().await;
    }

    #[tokio::test]
    async fn fresh_database_uses_wal_and_snapshot_includes_uncheckpointed_data() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("meeting.sqlite");
        let db = DatabaseManager::new(
            path.to_str().unwrap(),
            dir.path().join("missing.db").to_str().unwrap(),
        )
        .await
        .unwrap();
        let mode: String = sqlx::query_scalar("PRAGMA journal_mode")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(mode, "wal");
        let foreign_keys: i64 = sqlx::query_scalar("PRAGMA foreign_keys")
            .fetch_one(db.pool())
            .await
            .unwrap();
        assert_eq!(foreign_keys, 1);
        sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at) VALUES ('wal-test', 'Synthetic meeting', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)").execute(db.pool()).await.unwrap();
        let target = dir.path().join("copy.sqlite");
        snapshot_database(&path, &target).await.unwrap();
        let copy = SqlitePool::connect(target.to_str().unwrap()).await.unwrap();
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM meetings WHERE id = 'wal-test'")
            .fetch_one(&copy)
            .await
            .unwrap();
        assert_eq!(count, 1);
        copy.close().await;
        db.cleanup().await.unwrap();
    }

    #[tokio::test]
    async fn gapped_canonical_rows_keep_fts_alignment_through_snapshot_and_import() {
        use crate::knowledge::{retrieval, types::KnowledgeScope};
        let directory = tempfile::tempdir().unwrap();
        let source = directory.path().join("source.sqlite");
        let missing = directory.path().join("missing.sqlite");
        let database = DatabaseManager::new(source.to_str().unwrap(), missing.to_str().unwrap())
            .await
            .unwrap();
        sqlx::query("INSERT INTO meetings(id,title,created_at,updated_at) VALUES ('gap','Public gap fixture','2026-09-01','2026-09-01')").execute(database.pool()).await.unwrap();
        for (id, text) in [
            ("a", "First retained passage"),
            ("b", "Middle deleted passage"),
            ("c", "Last retained passage"),
        ] {
            sqlx::query("INSERT INTO transcripts(id,meeting_id,transcript,timestamp) VALUES (?,'gap',?,'00:01')").bind(id).bind(text).execute(database.pool()).await.unwrap();
        }
        sqlx::query("DELETE FROM transcripts WHERE id='b'")
            .execute(database.pool())
            .await
            .unwrap();
        let rowids: Vec<i64> = sqlx::query_scalar("SELECT rowid FROM transcripts ORDER BY rowid")
            .fetch_all(database.pool())
            .await
            .unwrap();
        assert_eq!(
            rowids,
            vec![1, 3],
            "Fixture must contain a real physical rowid gap"
        );
        let snapshot = directory.path().join("snapshot.sqlite");
        snapshot_database(&source, &snapshot).await.unwrap();
        let imported = directory.path().join("imported.sqlite");
        // This uses DatabaseManager's actual VACUUM INTO import path a second time.
        let copy = DatabaseManager::new(imported.to_str().unwrap(), snapshot.to_str().unwrap())
            .await
            .unwrap();
        let misaligned:i64=sqlx::query_scalar("SELECT count(*) FROM transcripts t LEFT JOIN knowledge_fts f ON f.rowid=t.rowid WHERE f.transcript_id IS NOT t.id").fetch_one(copy.pool()).await.unwrap();
        assert_eq!(
            misaligned, 0,
            "Copied derived FTS rowids must still match canonical IDs"
        );
        sqlx::query("UPDATE transcripts SET transcript='Updated canonical signal' WHERE id='c'")
            .execute(copy.pool())
            .await
            .unwrap();
        let scope = retrieval::freeze_scope(
            copy.pool(),
            &KnowledgeScope::Meeting {
                meeting_id: "gap".into(),
            },
        )
        .await
        .unwrap();
        let result =
            retrieval::search_channels(copy.pool(), &scope, "Updated canonical signal", None)
                .await
                .unwrap();
        assert_eq!(result.len(), 1);
        assert!(
            matches!(&result[0].evidence.locator,crate::knowledge::types::EvidenceLocator::Transcript{transcript_ids,..} if transcript_ids==&["c"])
        );
        sqlx::query("DELETE FROM transcripts WHERE id='a'")
            .execute(copy.pool())
            .await
            .unwrap();
        assert!(
            retrieval::search_channels(copy.pool(), &scope, "First retained passage", None)
                .await
                .unwrap()
                .iter()
                .all(|passage| !passage.text.contains("First"))
        );
        let remaining: i64 = sqlx::query_scalar("SELECT count(*) FROM knowledge_fts")
            .fetch_one(copy.pool())
            .await
            .unwrap();
        assert_eq!(remaining, 1);
        copy.cleanup().await.unwrap();
        database.cleanup().await.unwrap();
    }

    #[tokio::test]
    async fn failed_open_preserves_committed_wal_data() {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("recovery.sqlite");
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(&path)
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .pragma("wal_autocheckpoint", "0");
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await
            .unwrap();
        sqlx::query("CREATE TABLE recovery_probe (value TEXT)")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("INSERT INTO recovery_probe VALUES ('synthetic committed data')")
            .execute(&pool)
            .await
            .unwrap();
        // Force a genuine migration collision. The failing opener must not erase WAL.
        sqlx::query("CREATE TABLE _sqlx_migrations (incompatible INTEGER)")
            .execute(&pool)
            .await
            .unwrap();
        let wal = path.with_file_name("recovery.sqlite-wal");
        assert!(std::fs::metadata(&wal).unwrap().len() > 0);
        assert!(DatabaseManager::new(
            path.to_str().unwrap(),
            directory.path().join("absent.db").to_str().unwrap()
        )
        .await
        .is_err());
        let value: String = sqlx::query_scalar("SELECT value FROM recovery_probe")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(value, "synthetic committed data");
        assert!(wal.exists());
    }

    async fn pool_with_migration_ledger() -> SqlitePool {
        let pool = SqlitePool::connect(":memory:").await.unwrap();
        sqlx::query(
            "CREATE TABLE _sqlx_migrations (
                version BIGINT PRIMARY KEY,
                description TEXT NOT NULL,
                installed_on TIMESTAMP NOT NULL DEFAULT CURRENT_TIMESTAMP,
                success BOOLEAN NOT NULL,
                checksum BLOB NOT NULL,
                execution_time BIGINT NOT NULL
            )",
        )
        .execute(&pool)
        .await
        .unwrap();
        pool
    }

    #[tokio::test]
    async fn repairs_checksum_stamped_by_opposite_line_ending_build() {
        let migrator = sqlx::migrate!("./migrations");
        let migration = migrator.iter().next().expect("at least one migration");

        // Simulate a database stamped by a build compiled from a checkout
        // with the opposite line endings.
        let lf = migration.sql.replace("\r\n", "\n");
        let opposite = if migration.sql.contains("\r\n") {
            lf
        } else {
            lf.replace('\n', "\r\n")
        };
        let opposite_checksum = Sha384::digest(opposite.as_bytes()).to_vec();
        assert_ne!(
            opposite_checksum.as_slice(),
            migration.checksum.as_ref(),
            "test requires the opposite-line-ending variant to differ"
        );

        let pool = pool_with_migration_ledger().await;
        sqlx::query(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
             VALUES (?, ?, 1, ?, 0)",
        )
        .bind(migration.version)
        .bind(migration.description.as_ref())
        .bind(&opposite_checksum)
        .execute(&pool)
        .await
        .unwrap();

        DatabaseManager::reconcile_line_ending_checksums(&pool, &migrator)
            .await
            .unwrap();

        let repaired: Vec<u8> =
            sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = ?")
                .bind(migration.version)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(repaired.as_slice(), migration.checksum.as_ref());
    }

    #[tokio::test]
    async fn leaves_matching_and_genuinely_modified_checksums_alone() {
        let migrator = sqlx::migrate!("./migrations");
        let mut migrations = migrator.iter();
        let matching = migrations.next().expect("at least one migration");
        let modified = migrations.next().expect("at least two migrations");

        let pool = pool_with_migration_ledger().await;
        sqlx::query(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
             VALUES (?, ?, 1, ?, 0)",
        )
        .bind(matching.version)
        .bind(matching.description.as_ref())
        .bind(matching.checksum.as_ref())
        .execute(&pool)
        .await
        .unwrap();

        // A checksum that matches neither line-ending variant must stay
        // untouched so real migration tampering still fails loudly.
        let bogus_checksum = vec![0xAB_u8; 48];
        sqlx::query(
            "INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time)
             VALUES (?, ?, 1, ?, 0)",
        )
        .bind(modified.version)
        .bind(modified.description.as_ref())
        .bind(&bogus_checksum)
        .execute(&pool)
        .await
        .unwrap();

        DatabaseManager::reconcile_line_ending_checksums(&pool, &migrator)
            .await
            .unwrap();

        let kept: Vec<u8> =
            sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = ?")
                .bind(matching.version)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(kept.as_slice(), matching.checksum.as_ref());

        let untouched: Vec<u8> =
            sqlx::query_scalar("SELECT checksum FROM _sqlx_migrations WHERE version = ?")
                .bind(modified.version)
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(untouched, bogus_checksum);
    }

    #[tokio::test]
    async fn reconcile_is_a_no_op_before_first_migration_run() {
        let migrator = sqlx::migrate!("./migrations");
        let pool = SqlitePool::connect(":memory:").await.unwrap();

        DatabaseManager::reconcile_line_ending_checksums(&pool, &migrator)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn legacy_import_of_a_missing_file_fails_without_creating_a_database() {
        let dir = tempfile::tempdir().unwrap();
        let missing = dir.path().join("meeting_minutes.db");

        let result = DatabaseManager::import_legacy_database_in_dir(
            dir.path(),
            missing.to_str().unwrap(),
            false,
        )
        .await;

        assert!(result.is_err());
        assert!(!database_exists(dir.path()).unwrap());
    }

    #[tokio::test]
    async fn legacy_import_preserves_wal_source_and_snapshot_rejects_same_path() {
        let dir = tempfile::tempdir().unwrap();
        let legacy = dir.path().join("meeting_minutes.db");
        let legacy_pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&legacy)
                    .create_if_missing(true)
                    .journal_mode(SqliteJournalMode::Wal),
            )
            .await
            .unwrap();
        sqlx::query(
            "CREATE TABLE meetings (
                 id TEXT PRIMARY KEY,
                 title TEXT NOT NULL,
                 created_at TEXT NOT NULL,
                 updated_at TEXT NOT NULL
             )",
        )
        .execute(&legacy_pool)
        .await
        .unwrap();
        sqlx::query(
            "INSERT INTO meetings (id, title, created_at, updated_at)
             VALUES ('legacy-1', 'Legacy WAL meeting', '2026-01-01', '2026-01-01')",
        )
        .execute(&legacy_pool)
        .await
        .unwrap();

        assert!(snapshot_database(&legacy, &legacy).await.is_err());
        assert!(
            snapshot_database(&legacy, &dir.path().join(".").join("meeting_minutes.db"))
                .await
                .is_err()
        );

        let legacy_bytes_before = fs::read(&legacy).unwrap();
        let legacy_mtime_before = fs::metadata(&legacy).unwrap().modified().unwrap();

        let imported = DatabaseManager::import_legacy_database_in_dir(
            dir.path(),
            legacy.to_str().unwrap(),
            false,
        )
        .await
        .unwrap();

        let title: String = sqlx::query_scalar("SELECT title FROM meetings WHERE id = 'legacy-1'")
            .fetch_one(imported.pool())
            .await
            .unwrap();
        assert_eq!(title, "Legacy WAL meeting");
        assert!(dir.path().join(DATABASE_FILENAME).is_file());
        assert_eq!(fs::read(&legacy).unwrap(), legacy_bytes_before);
        assert_eq!(
            fs::metadata(&legacy).unwrap().modified().unwrap(),
            legacy_mtime_before
        );
        assert!(
            DatabaseManager::import_legacy_database_in_dir(
                dir.path(),
                legacy.to_str().unwrap(),
                false,
            )
            .await
            .is_err(),
            "Legacy import must refuse once meeting_minutes.sqlite already exists"
        );

        imported.cleanup().await.unwrap();
        legacy_pool.close().await;
    }

    /// Opens a library built by this build's migrations, with one meeting.
    async fn library_with_a_meeting(dir: &Path) -> PathBuf {
        let database = dir.join(DATABASE_FILENAME);
        let manager = DatabaseManager::new_isolated(
            database.to_str().unwrap(),
            dir.join("absent.db").to_str().unwrap(),
        )
        .await
        .unwrap();
        sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at) VALUES ('kept-meeting', 'Synthetic meeting', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)")
            .execute(manager.pool())
            .await
            .unwrap();
        manager.cleanup().await.unwrap();
        database
    }

    async fn read_only(path: &Path) -> sqlx::SqliteConnection {
        SqliteConnectOptions::new()
            .filename(path)
            .read_only(true)
            .create_if_missing(false)
            .connect()
            .await
            .unwrap()
    }

    async fn has_table(path: &Path, table: &str) -> bool {
        let mut connection = read_only(path).await;
        let found: Option<String> =
            sqlx::query_scalar("SELECT name FROM sqlite_master WHERE type = 'table' AND name = ?")
                .bind(table)
                .fetch_optional(&mut connection)
                .await
                .unwrap();
        connection.close().await.unwrap();
        found.is_some()
    }

    async fn has_kept_meeting(path: &Path) -> bool {
        let mut connection = read_only(path).await;
        let found: Option<String> =
            sqlx::query_scalar("SELECT title FROM meetings WHERE id = 'kept-meeting'")
                .fetch_optional(&mut connection)
                .await
                .unwrap();
        connection.close().await.unwrap();
        found.is_some()
    }

    /// This build's migrations plus `extra`, as a later build would carry them.
    fn migrator_with(extra: &[(&'static str, &'static str)]) -> sqlx::migrate::Migrator {
        use sqlx::migrate::{Migration, MigrationType};
        let mut migrator = sqlx::migrate!("./migrations");
        let mut migrations = migrator.migrations.to_vec();
        for (offset, (description, sql)) in extra.iter().enumerate() {
            migrations.push(Migration::new(
                latest_known_migration() + 1 + offset as i64,
                (*description).into(),
                MigrationType::Simple,
                (*sql).into(),
                false,
            ));
        }
        migrator.migrations = std::borrow::Cow::Owned(migrations);
        migrator
    }

    fn files_named(dir: &Path, prefix: &str) -> Vec<String> {
        let mut names: Vec<String> = fs::read_dir(dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name().to_string_lossy().into_owned())
            .filter(|name| name.starts_with(prefix))
            .collect();
        names.sort();
        names
    }

    #[tokio::test]
    async fn a_database_from_a_newer_build_is_reported_as_the_newer_version_cause() {
        let dir = tempfile::tempdir().unwrap();
        let database = library_with_a_meeting(dir.path()).await;
        // A later build applied one migration this build does not carry.
        let future = latest_known_migration() + 1;
        {
            let mut connection = SqliteConnectOptions::new()
                .filename(&database)
                .connect()
                .await
                .unwrap();
            sqlx::query("INSERT INTO _sqlx_migrations (version, description, success, checksum, execution_time) VALUES (?, 'synthetic future', 1, X'00', 0)")
                .bind(future)
                .execute(&mut connection)
                .await
                .unwrap();
            connection.close().await.unwrap();
        }
        let error = match DatabaseManager::new_isolated(
            database.to_str().unwrap(),
            dir.path().join("absent.db").to_str().unwrap(),
        )
        .await
        {
            Ok(_) => panic!("a database from a newer build must not open"),
            Err(error) => error,
        };
        // How SQLx reports it, observed rather than assumed.
        match &error {
            sqlx::Error::Migrate(migrate) => assert!(
                matches!(migrate.as_ref(), sqlx::migrate::MigrateError::VersionMissing(version) if *version == future),
                "unexpected migration error: {migrate}"
            ),
            other => panic!("unexpected error: {other}"),
        }
        assert_eq!(classify_open_error(&error), StartupFailure::NewerBuild);
        // No copy is made or offered: it would be older than the user's data.
        assert_eq!(pre_update_copy(&database), None);
        assert!(!dir.path().join("backups").exists());
        assert!(has_kept_meeting(&database).await);
    }

    #[tokio::test]
    async fn after_a_failed_migration_the_copy_from_before_it_can_be_put_back() {
        let dir = tempfile::tempdir().unwrap();
        let database = library_with_a_meeting(dir.path()).await;
        // The first new migration applies, the second fails.
        let update = migrator_with(&[
            (
                "synthetic progress",
                "CREATE TABLE synthetic_progress (id INTEGER);",
            ),
            ("synthetic failure", "CREATE TABLE meetings (id TEXT);"),
        ]);
        let error = match DatabaseManager::open_with(
            database.to_str().unwrap(),
            dir.path().join("absent.db").to_str().unwrap(),
            false,
            publish_migration_snapshot,
            &update,
        )
        .await
        {
            Ok(_) => panic!("the synthetic migration must fail"),
            Err(error) => error,
        };
        assert!(matches!(
            &error,
            sqlx::Error::Migrate(migrate) if matches!(migrate.as_ref(), sqlx::migrate::MigrateError::ExecuteMigration(_, version) if *version == latest_known_migration() + 2)
        ));
        assert_eq!(classify_open_error(&error), StartupFailure::MigrationFailed);
        assert!(has_table(&database, "synthetic_progress").await);

        let copy = pre_update_copy(&database).expect("the copy made before the update");
        assert!(!has_table(&copy, "synthetic_progress").await);
        let kept = restore_pre_update_copy(&database, &copy).await.unwrap();

        // The failed database is kept beside the library under a new name.
        assert_eq!(kept.parent(), Some(dir.path()));
        assert!(kept
            .file_name()
            .unwrap()
            .to_string_lossy()
            .starts_with("meeting_minutes-failed-update-"));
        assert!(has_table(&kept, "synthetic_progress").await);
        assert!(has_kept_meeting(&kept).await);
        // The copy is in place and stays in the backups folder.
        assert!(!has_table(&database, "synthetic_progress").await);
        assert!(has_kept_meeting(&database).await);
        assert!(copy.is_file());
        assert!(files_named(dir.path(), ".meeting_minutes-restore-").is_empty());

        // The library opens normally again.
        let manager = DatabaseManager::new_isolated(
            database.to_str().unwrap(),
            dir.path().join("absent.db").to_str().unwrap(),
        )
        .await
        .unwrap();
        let title: String =
            sqlx::query_scalar("SELECT title FROM meetings WHERE id = 'kept-meeting'")
                .fetch_one(manager.pool())
                .await
                .unwrap();
        assert_eq!(title, "Synthetic meeting");
        manager.cleanup().await.unwrap();
        assert!(kept.is_file());
    }

    #[tokio::test]
    async fn without_a_copy_from_this_start_no_restore_is_offered() {
        fn refuse(_: tempfile::TempPath, _: &Path) -> std::io::Result<()> {
            Err(std::io::Error::other("synthetic publish failure"))
        }
        let dir = tempfile::tempdir().unwrap();
        let database = library_with_a_meeting(dir.path()).await;
        // A copy left by an earlier update may predate meetings saved since.
        let backups = dir.path().join("backups");
        fs::create_dir(&backups).unwrap();
        fs::copy(
            &database,
            backups.join("meeting_minutes-1-20260101T000000000000000.sqlite"),
        )
        .unwrap();
        let update = migrator_with(&[("synthetic failure", "CREATE TABLE meetings (id TEXT);")]);
        let error = match DatabaseManager::open_with(
            database.to_str().unwrap(),
            dir.path().join("absent.db").to_str().unwrap(),
            false,
            refuse,
            &update,
        )
        .await
        {
            Ok(_) => panic!("the synthetic migration must fail"),
            Err(error) => error,
        };
        assert_eq!(classify_open_error(&error), StartupFailure::MigrationFailed);
        assert_eq!(pre_update_copy(&database), None);
    }

    #[tokio::test]
    async fn a_damaged_copy_is_not_put_back_and_the_database_stays() {
        let dir = tempfile::tempdir().unwrap();
        let database = library_with_a_meeting(dir.path()).await;
        let backups = dir.path().join("backups");
        fs::create_dir(&backups).unwrap();
        let copy = backups.join("meeting_minutes-1-20260101T000000000000000.sqlite");
        fs::write(&copy, b"not a database").unwrap();
        let before = fs::read(&database).unwrap();
        assert!(restore_pre_update_copy(&database, &copy).await.is_err());
        assert_eq!(fs::read(&database).unwrap(), before);
        assert!(files_named(dir.path(), "meeting_minutes-failed-update-").is_empty());
        assert!(files_named(dir.path(), ".meeting_minutes-restore-").is_empty());
        // Only copies in the backups folder qualify.
        let outside = dir
            .path()
            .join("meeting_minutes-1-20260101T000000000000000.sqlite");
        fs::copy(&database, &outside).unwrap();
        assert!(restore_pre_update_copy(&database, &outside).await.is_err());
        assert_eq!(fs::read(&database).unwrap(), before);
    }

    #[tokio::test]
    async fn the_newest_copy_survives_pruning_at_any_age_while_older_ones_expire() {
        let dir = tempfile::tempdir().unwrap();
        let database = dir.path().join(DATABASE_FILENAME);
        let backups = dir.path().join("backups");
        fs::create_dir(&backups).unwrap();
        let day = Duration::from_secs(24 * 60 * 60);
        let now = std::time::SystemTime::now();
        let copies = [
            ("meeting_minutes-1-20260101T000000000000000.sqlite", 90),
            ("meeting_minutes-2-20260201T000000000000000.sqlite", 60),
            ("meeting_minutes-3-20260301T000000000000000.sqlite", 30),
        ];
        for (name, age) in copies {
            let path = backups.join(name);
            fs::write(&path, b"snapshot").unwrap();
            stamp_snapshot(&path, now - day * age).unwrap();
        }
        prune_expired_snapshots(&database).unwrap();
        assert_eq!(files_named(&backups, "meeting_minutes-"), vec![copies[2].0]);
        // Still the only way back after another year.
        stamp_snapshot(&backups.join(copies[2].0), now - day * 400).unwrap();
        prune_expired_snapshots(&database).unwrap();
        assert_eq!(files_named(&backups, "meeting_minutes-"), vec![copies[2].0]);
        // A newer copy takes over; the old one then expires as usual.
        let newer = "meeting_minutes-4-20261201T000000000000000.sqlite";
        fs::write(backups.join(newer), b"snapshot").unwrap();
        prune_expired_snapshots(&database).unwrap();
        assert_eq!(files_named(&backups, "meeting_minutes-"), vec![newer]);
    }
}
