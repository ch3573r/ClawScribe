pub(crate) use super::request_config::AuthorizedRequest;
use super::request_config::{AutomaticRequest, DestinationReview, DispatchCheck};
use super::service::{SummaryProviderRequest, SummaryService};
use super::summary_engine::client::is_exiting;
use crate::{
    behavior_settings::{self, Backing},
    database::repositories::summary::{SummaryProcessesRepository, NO_TRANSCRIPT, RECOVERY_NEEDED},
    state::AppState,
};
use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use sqlx::{Row, SqlitePool};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::Arc;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tauri_plugin_store::StoreExt;

pub(crate) mod publication;

const LEGACY_AUTO_SUMMARY: &str = "automatic_summary";
const AUTO_SUMMARY: &str = "automatic_summary_v2";
pub(super) const DISABLED: &str = "Automatic summaries are off. You can generate notes here.";
pub(super) const REVIEW_REQUIRED: &str =
    "Review the summary provider in Settings to allow automatic notes at this destination.";
pub(super) const DESTINATION_CHANGED: &str =
    "The summary destination changed. Review it and try again.";
pub(crate) const PAUSED_FOR_INFERENCE: &str =
    "Automatic notes are paused while recording or transcription uses local inference.";
pub(crate) const PAUSED_FOR_EXIT: &str =
    "Automatic notes are paused because ClawScribe is closing.";
pub(super) const PAUSE_ENDED: &str = "Automatic notes stopped. Generate a summary to try again.";
pub(crate) const CHANGED_EVENT: &str = "summary-job-changed";
pub(crate) static ROUTE_CHANGE_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
static PREFERENCE_EPOCH: AtomicU64 = AtomicU64::new(0);
static ROUTE_EPOCH: AtomicU64 = AtomicU64::new(0);
static PREFERENCE_LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
static APPROVAL_CHANGED: std::sync::LazyLock<tokio::sync::watch::Sender<()>> =
    std::sync::LazyLock::new(|| tokio::sync::watch::channel(()).0);

#[derive(Default, Serialize, Deserialize)]
struct Preference {
    enabled: bool,
    external_fingerprint: Option<String>,
    /// The sign-in account approved together with `external_fingerprint`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    approved_account: Option<ApprovedAccount>,
}

/// Stored locally with the approval; never logged.
#[derive(Clone, Serialize, Deserialize)]
struct ApprovedAccount {
    hash: String,
    label: String,
}

impl Preference {
    fn read(backing: &dyn Backing) -> Self {
        if let Some(stored) = backing.read(AUTO_SUMMARY) {
            return serde_json::from_value(stored).unwrap_or_default();
        }
        Self {
            enabled: backing.read(LEGACY_AUTO_SUMMARY).and_then(|v| v.as_bool()) == Some(true),
            external_fingerprint: None,
            approved_account: None,
        }
    }

    fn allows(&self, review: &DestinationReview) -> bool {
        self.enabled
            && (!review.external
                || self.external_fingerprint.as_deref() == Some(review.fingerprint.as_str()))
    }

    /// The specific refusal when a sign-in provider now reports another account.
    fn refusal(&self, review: &DestinationReview) -> String {
        match (&self.approved_account, review.account_hash.as_deref()) {
            (Some(approved), Some(current)) if approved.hash != current => {
                super::request_config::account_changed(sign_in_name(review.provider))
            }
            _ => REVIEW_REQUIRED.into(),
        }
    }

    fn migrate(backing: &dyn Backing, legacy_enabled: Option<bool>) -> Result<Self, String> {
        let mut preference = Self::read(backing);
        if backing.read(AUTO_SUMMARY).is_none() {
            if let Some(enabled) = backing
                .read(LEGACY_AUTO_SUMMARY)
                .and_then(|v| v.as_bool())
                .or(legacy_enabled)
            {
                preference.enabled = enabled;
            }
            preference.persist(backing)?;
        }
        Ok(preference)
    }

    fn persist(&self, backing: &dyn Backing) -> Result<(), String> {
        behavior_settings::persist(backing, AUTO_SUMMARY, serde_json::json!(self))
    }
}

fn with_preference<R: Runtime, T>(
    app: &AppHandle<R>,
    action: impl FnOnce(&dyn Backing) -> Result<T, String>,
) -> Result<T, String> {
    let _guard = PREFERENCE_LOCK
        .lock()
        .map_err(|_| "Automatic summary settings are unavailable")?;
    let store = app
        .store(behavior_settings::STORE_FILE)
        .map_err(|_| "Could not open automatic summary settings")?;
    action(store.as_ref())
}

/// Called under ROUTE_CHANGE_LOCK before a saved route changes. The request
/// gate holds only the approved identity, so it can notice revocation without
/// consulting any mutable routing settings.
pub(crate) fn invalidate_external_review<R: Runtime>(app: &AppHandle<R>) -> Result<(), String> {
    with_preference(app, |store| {
        let mut preference = Preference::read(store);
        let account = preference.approved_account.take();
        if preference.external_fingerprint.take().is_some() || account.is_some() {
            preference.persist(store)?;
        }
        Ok(())
    })?;
    ROUTE_EPOCH.fetch_add(1, Ordering::SeqCst);
    APPROVAL_CHANGED.send_replace(());
    let _ = app.emit("summary-destination-changed", ());
    Ok(())
}

/// Provider-specific saves already hold ROUTE_CHANGE_LOCK. Editing an inactive
/// provider must not interrupt the approved meeting destination.
pub(super) async fn invalidate_selected_provider<R: Runtime>(
    app: &AppHandle<R>,
    provider: super::llm_client::LLMProvider,
) -> Result<(), String> {
    let state = app.state::<AppState>();
    let selected = crate::database::repositories::setting::SettingsRepository::get_model_config(
        state.db_manager.pool(),
    )
    .await
    .map_err(|_| "Could not read the saved summary model settings")?
    .and_then(|settings| super::llm_client::LLMProvider::from_str(&settings.provider).ok());
    if selected == Some(provider) {
        invalidate_external_review(app)?;
    }
    Ok(())
}

pub(crate) fn same_endpoint(old: &str, new: &str) -> bool {
    let normalize = |value: &str| {
        let value = value.trim().trim_end_matches('/');
        url::Url::parse(value)
            .map(|url| url.as_str().trim_end_matches('/').to_owned())
            .unwrap_or_else(|_| value.to_owned())
    };
    normalize(old) == normalize(new)
}

#[tauri::command]
pub async fn get_automatic_summary_preference<R: Runtime>(
    app: AppHandle<R>,
) -> Result<bool, String> {
    with_preference(&app, |store| Ok(Preference::read(store).enabled))
}

#[tauri::command]
pub async fn migrate_automatic_summary_preference<R: Runtime>(
    app: AppHandle<R>,
    legacy_enabled: Option<bool>,
) -> Result<bool, String> {
    let _guard = ROUTE_CHANGE_LOCK.lock().await;
    with_preference(&app, |store| {
        Ok(Preference::migrate(store, legacy_enabled)?.enabled)
    })
}

#[tauri::command]
pub async fn get_automatic_summary_destination<R: Runtime>(
    app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
) -> Result<DestinationReview, String> {
    let _guard = ROUTE_CHANGE_LOCK.lock().await;
    let mut review = AutomaticRequest::resolve_app(&app, state.db_manager.pool())
        .await?
        .review();
    let preference = with_preference(&app, |store| Ok(Preference::read(store)))?;
    review.approved = preference.allows(&review);
    review.approved_account = preference
        .approved_account
        .filter(|_| review.account_hash.is_some())
        .map(|account| account.label);
    Ok(review)
}

#[tauri::command]
pub async fn set_automatic_summary_preference<R: Runtime>(
    app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    enabled: bool,
    fingerprint: Option<String>,
) -> Result<(), String> {
    let _guard = ROUTE_CHANGE_LOCK.lock().await;
    let mut approved_account = None;
    let external_fingerprint = if enabled {
        let review = AutomaticRequest::resolve_app(&app, state.db_manager.pool())
            .await?
            .review();
        if fingerprint
            .as_ref()
            .is_some_and(|value| *value != review.fingerprint)
        {
            return Err(DESTINATION_CHANGED.into());
        }
        if review.external && fingerprint.is_none() {
            return Err(REVIEW_REQUIRED.into());
        }
        // The fingerprint binds the account; the label lets Settings name it.
        approved_account = review
            .account_hash
            .clone()
            .zip(review.account.clone())
            .map(|(hash, label)| ApprovedAccount { hash, label });
        review.external.then_some(review.fingerprint)
    } else {
        None
    };
    with_preference(&app, |store| {
        Preference {
            enabled,
            external_fingerprint,
            approved_account,
        }
        .persist(store)?;
        if !enabled {
            PREFERENCE_EPOCH.fetch_add(1, Ordering::SeqCst);
        }
        APPROVAL_CHANGED.send_replace(());
        Ok(())
    })
}

/// Called while the route lock holds the selected Built-in AI model in place.
/// Setup can enable local automatic notes without granting an outbound approval.
pub(crate) fn finish_builtin_onboarding<R: Runtime>(
    app: &AppHandle<R>,
    enabled: Option<bool>,
    finish: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let Some(enabled) = enabled else {
        return finish();
    };
    with_preference(app, |store| {
        finish_local_setup(store, enabled, finish)?;
        if !enabled {
            PREFERENCE_EPOCH.fetch_add(1, Ordering::SeqCst);
        }
        APPROVAL_CHANGED.send_replace(());
        Ok(())
    })
}

fn finish_local_setup(
    store: &dyn Backing,
    enabled: bool,
    finish: impl FnOnce() -> Result<(), String>,
) -> Result<(), String> {
    let previous = store.read(AUTO_SUMMARY);
    Preference {
        enabled,
        external_fingerprint: None,
        approved_account: None,
    }
    .persist(store)?;
    if let Err(error) = finish() {
        // Restore the live value even if the disk refuses to save the rollback.
        match previous {
            Some(value) => store.write(AUTO_SUMMARY, value),
            None => store.remove(AUTO_SUMMARY),
        }
        if store.commit().is_err() {
            log::warn!("Could not restore the automatic notes preference after setup failed");
        }
        return Err(error);
    }
    Ok(())
}

fn dispatch_check<R: Runtime>(app: AppHandle<R>, review: DestinationReview) -> DispatchCheck {
    let epoch = ROUTE_EPOCH.load(Ordering::SeqCst);
    let preference_epoch = PREFERENCE_EPOCH.load(Ordering::SeqCst);
    Arc::new(move || {
        with_preference(&app, |store| {
            let preference = Preference::read(store);
            if !preference.enabled || PREFERENCE_EPOCH.load(Ordering::SeqCst) != preference_epoch {
                return Err(DISABLED.into());
            }
            if !preference.allows(&review) {
                return Err(preference.refusal(&review));
            }
            if ROUTE_EPOCH.load(Ordering::SeqCst) != epoch {
                return Err(DESTINATION_CHANGED.into());
            }
            Ok(())
        })
    })
}

pub(crate) async fn prepare_import<R: Runtime>(
    app: &AppHandle<R>,
    pool: &SqlitePool,
    fingerprint: Option<&str>,
    use_automatic_preference: bool,
) -> Result<AuthorizedRequest, String> {
    let _guard = ROUTE_CHANGE_LOCK.lock().await;
    let request = AutomaticRequest::resolve_app(app, pool).await?;
    let review = request.review();
    validate_import_approval(&review, fingerprint, use_automatic_preference)?;
    let check: DispatchCheck = if use_automatic_preference {
        dispatch_check(app.clone(), review)
    } else {
        let epoch = ROUTE_EPOCH.load(Ordering::SeqCst);
        Arc::new(move || {
            if ROUTE_EPOCH.load(Ordering::SeqCst) == epoch {
                Ok(())
            } else {
                Err(DESTINATION_CHANGED.into())
            }
        })
    };
    check()?;
    Ok(AuthorizedRequest { request, check })
}

fn validate_import_approval(
    review: &DestinationReview,
    fingerprint: Option<&str>,
    use_automatic_preference: bool,
) -> Result<(), String> {
    // Older import clients only offered explicit Built-in AI notes.
    if fingerprint == Some(review.fingerprint.as_str())
        || (!use_automatic_preference && fingerprint.is_none() && review.provider == "builtin-ai")
    {
        Ok(())
    } else {
        Err("The import's summary approval expired or the destination changed. Generate a summary from the saved meeting.".into())
    }
}

pub(crate) async fn start<R: Runtime>(
    app: AppHandle<R>,
    pool: SqlitePool,
    meeting_id: String,
) -> Result<(), String> {
    launch_recording(app, pool, meeting_id).await?;
    Ok(())
}

async fn launch_recording<R: Runtime>(
    app: AppHandle<R>,
    pool: SqlitePool,
    meeting_id: String,
) -> Result<Launch, String> {
    if !recording_allowed(&app, &pool, &meeting_id).await? {
        return Ok(Launch::Handled);
    }
    launch(app, pool, meeting_id, Start::Recording).await
}

async fn recording_allowed<R: Runtime>(
    app: &AppHandle<R>,
    pool: &SqlitePool,
    meeting_id: &str,
) -> Result<bool, String> {
    let restored = app
        .path()
        .app_data_dir()
        .map_err(|_| "Could not check the recording location")?
        .join("restored-recordings");
    let roots = crate::audio::recording_preferences::recording_roots(app).await;
    is_local_recording(pool, meeting_id, &restored, &roots).await
}

async fn is_local_recording(
    pool: &SqlitePool,
    meeting: &str,
    restored_root: &std::path::Path,
    roots: &[std::path::PathBuf],
) -> Result<bool, String> {
    let row: Option<(Option<String>, Option<String>)> =
        sqlx::query_as("SELECT recording_source, folder_path FROM active_meetings WHERE id = ?")
            .bind(meeting)
            .fetch_optional(pool)
            .await
            .map_err(|_| "Could not check the recording source")?;
    let Some((source, Some(folder))) = row else {
        return Ok(false);
    };
    // Archive restore preserves the source field but does not transfer automatic consent.
    if source.as_deref() == Some("import")
        || crate::local_path::lexically_inside(&folder, restored_root)
    {
        return Ok(false);
    }
    // Before recording_source existed, only an owned native recording marker
    // can establish origin. A folder or a recording_outcomes row alone cannot.
    let recorded_here = source.as_deref() == Some("recording");
    let meeting = meeting.to_owned();
    let roots = roots.to_vec();
    let restored_root = restored_root.to_owned();
    tauri::async_runtime::spawn_blocking(move || {
        use crate::database::meeting_files;
        let Ok(folder) = crate::trusted_roots::resolve_allowed(&folder, &roots) else {
            return recorded_here;
        };
        if crate::local_path::lexically_inside(&folder.to_string_lossy(), &restored_root) {
            return false;
        }
        let Some(marker) = meeting_files::read_marker(&folder) else {
            return recorded_here;
        };
        let owner = meeting_files::stamped_meeting_id(&marker)
            .or_else(|| meeting_files::recording_id(&marker));
        if meeting_files::has_invalid_marker_id(&marker)
            || marker["source"] == "import"
            || owner.is_some_and(|id| id != meeting)
        {
            return false;
        }
        recorded_here
            || (owner.is_some() && crate::audio::interrupted::is_recording_marker(&marker))
    })
    .await
    .map_err(|_| "Could not check the recording source".into())
}

pub(crate) async fn start_import<R: Runtime>(
    app: AppHandle<R>,
    pool: SqlitePool,
    meeting_id: String,
    request: Result<AuthorizedRequest, String>,
) -> Result<(), String> {
    match request {
        Ok(request) => {
            launch(app, pool, meeting_id, Start::Import(request)).await?;
        }
        Err(reason) => {
            if let Some(_route) = lock_launch_route(is_exiting).await {
                record_outcome(&app, &pool, &meeting_id, "import", &reason).await?;
            }
        }
    }
    Ok(())
}

pub(crate) async fn resume_at_startup<R: Runtime>(app: AppHandle<R>, pool: SqlitePool) {
    if is_exiting() {
        return;
    }
    publication::resume(&app, &pool).await;
    resume_automatic_notes(app, pool, None).await;
}

pub(crate) async fn resume_after_restore<R: Runtime>(
    app: AppHandle<R>,
    pool: SqlitePool,
    meeting: String,
) {
    // Let any pending retranscription publication claim its job first.
    let _ = publication::wake(&app, meeting.clone()).await;
    resume_automatic_notes(app, pool, Some(meeting)).await;
}

async fn resume_automatic_notes<R: Runtime>(
    app: AppHandle<R>,
    pool: SqlitePool,
    only_meeting: Option<String>,
) {
    if get_automatic_summary_preference(app.clone()).await != Ok(true) {
        return;
    }
    let Some(route_guard) = lock_launch_route(is_exiting).await else {
        return;
    };
    let Ok(request) = AutomaticRequest::resolve_app(&app, &pool).await else {
        return;
    };
    let review = request.review();
    let fingerprint = review.fingerprint.clone();
    let check = dispatch_check(app.clone(), review);
    if check().is_err() {
        return;
    }
    let request = AuthorizedRequest { request, check };
    drop(route_guard);

    let profile = publication::stored_profile(&app).ok().flatten();
    let local = request.request.provider == super::llm_client::LLMProvider::BuiltInAI;
    let mut after = String::new();
    while !is_exiting() {
        let Ok(candidates) = SummaryProcessesRepository::automatic_resume_candidates_after(
            &pool,
            &fingerprint,
            profile.as_deref(),
            &after,
            local,
            only_meeting.as_deref(),
        )
        .await
        else {
            log::warn!("Could not read interrupted automatic notes");
            return;
        };
        if candidates.is_empty() {
            return;
        }
        for (meeting, stored_fingerprint) in candidates {
            if is_exiting() {
                return;
            }
            after.clone_from(&meeting);
            if stored_fingerprint != fingerprint
                && recording_allowed(&app, &pool, &meeting).await != Ok(true)
            {
                continue;
            }
            match launch(
                app.clone(),
                pool.clone(),
                meeting,
                Start::Resume(request.clone(), stored_fingerprint),
            )
            .await
            {
                Ok(Launch::Started(worker)) => {
                    let _ = worker.await;
                }
                Ok(Launch::Exiting) => return,
                Ok(_) => {}
                Err(_) => log::warn!("Could not resume automatic notes"),
            }
        }
        if only_meeting.is_some() || !local {
            // Retain the existing bound on automatically retried external requests.
            return;
        }
    }
}

enum Start {
    Recording,
    Import(AuthorizedRequest),
    Resume(AuthorizedRequest, String),
}

enum Launch {
    Handled,
    Busy,
    Exiting,
    Started(tauri::async_runtime::JoinHandle<()>),
}

async fn lock_launch_route(
    exiting: impl Fn() -> bool,
) -> Option<tokio::sync::MutexGuard<'static, ()>> {
    if exiting() {
        return None;
    }
    let route = ROUTE_CHANGE_LOCK.lock().await;
    (!exiting()).then_some(route)
}

async fn launch<R: Runtime>(
    app: AppHandle<R>,
    pool: SqlitePool,
    meeting: String,
    start: Start,
) -> Result<Launch, String> {
    if matches!(&start, Start::Resume(_, _)) && is_exiting() {
        return Ok(Launch::Exiting);
    }
    let (origin, resume, prepared) = match start {
        Start::Recording => ("recording", None, None),
        Start::Import(request) => ("import", None, Some(request)),
        Start::Resume(request, fingerprint) => ("", Some(fingerprint), Some(request)),
    };
    // Stop and repair can both wake this path. Avoid even resolving a provider
    // for rows that cannot be claimed. The write repeats this eligibility check.
    if resume.is_none()
        && !SummaryProcessesRepository::can_start_automatic_process(&pool, &meeting, origin)
            .await
            .map_err(|_| "Could not read automatic notes status")?
    {
        return Ok(Launch::Handled);
    }
    let skip = if origin != "import" && !get_automatic_summary_preference(app.clone()).await? {
        Some(DISABLED)
    } else {
        transcript_unavailable(&pool, &meeting).await?
    };

    let route = lock_launch_route(is_exiting).await;
    if route.is_none() && resume.is_some() {
        return Ok(Launch::Exiting);
    }
    if let Some(reason) = skip {
        return record_outcome(&app, &pool, &meeting, origin, reason).await;
    }
    // Keep on this PC is decided before any provider account is read.
    match kept_on_this_pc(&pool, &meeting, None).await {
        Ok(None) => {}
        Ok(Some(reason)) | Err(reason) => {
            return record_outcome(&app, &pool, &meeting, origin, &reason).await
        }
    }

    let authorized = if let Some(authorized) = prepared {
        authorized
    } else {
        let request = match AutomaticRequest::resolve_app(&app, &pool).await {
            Ok(request) => request,
            Err(reason) => return record_outcome(&app, &pool, &meeting, origin, &reason).await,
        };
        let check = dispatch_check(app.clone(), request.review());
        AuthorizedRequest { request, check }
    };
    if let Err(reason) = (authorized.check)() {
        return record_outcome(&app, &pool, &meeting, origin, &reason).await;
    }
    // The resolved route is authoritative: an external one never serves a kept meeting.
    match kept_on_this_pc(&pool, &meeting, Some(&authorized.request)).await {
        Ok(None) => {}
        Ok(Some(reason)) | Err(reason) => {
            return record_outcome(&app, &pool, &meeting, origin, &reason).await
        }
    }
    let request = &authorized.request;
    let fingerprint = request.review().fingerprint;
    let provider = super::llm_client::canonical_provider(&request.provider);
    let local = request.provider == super::llm_client::LLMProvider::BuiltInAI;
    // Exit can set the flag without this lock if acquiring it timed out.
    if route.is_none() || is_exiting() {
        drop(route);
        return Ok(defer_new_launch_for_exit(&pool, &meeting, origin, &fingerprint).await);
    }
    let Some(mut job) = SummaryService::try_register_job(&meeting, provider, true)? else {
        return Ok(Launch::Busy);
    };
    if is_exiting() {
        drop(job);
        drop(route);
        return Ok(defer_new_launch_for_exit(&pool, &meeting, origin, &fingerprint).await);
    }

    let claimed = if let Some(fingerprint) = resume {
        SummaryProcessesRepository::claim_automatic_resume(&pool, &meeting, &fingerprint, local)
            .await
    } else {
        SummaryProcessesRepository::create_automatic_process(&pool, &meeting, origin, &fingerprint)
            .await
    }
    .map_err(|_| "Could not start automatic notes")?;
    if !claimed {
        return Ok(Launch::Handled);
    }
    let _ = app.emit(CHANGED_EVENT, &meeting);
    drop(route);

    Ok(Launch::Started(tauri::async_runtime::spawn(async move {
        loop {
            let prepared = super::llm_client::with_cancellation(
                Some(job.token()),
                prepare(&app, &pool, &meeting),
            )
            .await;
            match prepared {
                Ok((context, language)) => {
                    SummaryService::process_transcript_background(
                        app.clone(),
                        pool.clone(),
                        meeting.clone(),
                        String::new(),
                        SummaryProviderRequest::Automatic(authorized.clone()),
                        context.prompt,
                        context.template,
                        language,
                        true,
                        &job,
                    )
                    .await;
                }
                Err(reason) => {
                    super::service::finish_provider_error(&pool, &meeting, job.token(), &reason)
                        .await;
                }
            }
            if !local
                || !resume_after_preemption(&pool, &meeting, &mut job, &authorized.check, || {
                    let _ = app.emit(CHANGED_EVENT, &meeting);
                })
                .await
            {
                break;
            }
        }
        let ready = SummaryProcessesRepository::get_summary_data(&pool, &meeting)
            .await
            .is_ok_and(|row| row.is_some_and(|row| row.status == "completed"));
        drop(job);
        let _ = app.emit(CHANGED_EVENT, &meeting);
        if ready {
            notify_ready(&app, &pool, &meeting).await;
        }
    })))
}

async fn resume_after_preemption(
    pool: &SqlitePool,
    meeting: &str,
    job: &mut super::service::SummaryJob,
    check: &DispatchCheck,
    on_pause: impl FnOnce(),
) -> bool {
    let Ok(Some(paused)) = SummaryProcessesRepository::get_summary_data(pool, meeting).await else {
        return false;
    };
    if paused.status != "cancelled" || paused.error.as_deref() != Some(PAUSED_FOR_INFERENCE) {
        return false;
    }
    let mut approval_changes = APPROVAL_CHANGED.subscribe();
    on_pause();
    loop {
        if job.token().is_cancelled() && !job.renew_after_preemption() {
            super::service::finish_provider_error(pool, meeting, job.token(), PAUSE_ENDED).await;
            return false;
        }
        if let Err(reason) = check() {
            super::service::finish_provider_error(pool, meeting, job.token(), &reason).await;
            return false;
        }
        // Each model request takes its own permit and rechecks consent at dispatch.
        tokio::select! {
            biased;
            _ = approval_changes.changed() => continue,
            available = crate::audio::inference::wait_for_job(job.token()) => {
                if available.is_ok() {
                    break;
                }
            }
        }
    }
    if let Err(reason) = check() {
        super::service::finish_provider_error(pool, meeting, job.token(), &reason).await;
        return false;
    }
    let Ok(Some(fingerprint)) = sqlx::query_scalar::<_, Option<String>>(
        "SELECT automatic_request_fingerprint FROM summary_processes WHERE meeting_id = ?",
    )
    .bind(meeting)
    .fetch_one(pool)
    .await
    else {
        return false;
    };
    // Serialize the claim with exit cancellation so a parked job cannot
    // replace its resumable row with a new pending attempt during shutdown.
    let _route = ROUTE_CHANGE_LOCK.lock().await;
    if job.cancelled_for_exit() {
        super::service::finish_provider_error(pool, meeting, job.token(), PAUSED_FOR_EXIT).await;
        return false;
    }
    SummaryProcessesRepository::claim_automatic_resume(pool, meeting, &fingerprint, true)
        .await
        .unwrap_or(false)
}

/// Resume jobs keep their existing row and retry budget when exit wins admission.
async fn defer_new_launch_for_exit(
    pool: &SqlitePool,
    meeting: &str,
    origin: &str,
    fingerprint: &str,
) -> Launch {
    if matches!(origin, "recording" | "import")
        && SummaryProcessesRepository::defer_automatic_process_for_exit(
            pool,
            meeting,
            origin,
            fingerprint,
        )
        .await
        .is_err()
    {
        log::warn!("Could not save automatic notes for the next startup during application exit");
    }
    Launch::Exiting
}

async fn record_outcome<R: Runtime>(
    app: &AppHandle<R>,
    pool: &SqlitePool,
    meeting: &str,
    origin: &str,
    reason: &str,
) -> Result<Launch, String> {
    if is_exiting() {
        return Ok(Launch::Exiting);
    }
    if !origin.is_empty() {
        SummaryProcessesRepository::record_automatic_outcome(
            pool, meeting, "skipped", reason, origin,
        )
        .await
        .map_err(|_| "Could not save automatic notes status")?;
        let _ = app.emit(CHANGED_EVENT, meeting);
    }
    Ok(Launch::Handled)
}

fn sign_in_name(provider: &str) -> &'static str {
    match provider {
        "codex" => "Codex",
        "claude-code" => "Claude Code",
        _ => "The provider",
    }
}

/// The reason to skip automatic notes for a meeting kept on this PC, or None
/// when the meeting may use the route. Without a resolved request the saved
/// route is judged; a resolved request is judged by its own destination.
async fn kept_on_this_pc(
    pool: &SqlitePool,
    meeting: &str,
    resolved: Option<&AutomaticRequest>,
) -> Result<Option<String>, String> {
    use crate::library::local_only;
    if !local_only::is_kept(pool, meeting).await? {
        return Ok(None);
    }
    let provider = match resolved {
        Some(request) => {
            if request.stays_on_this_pc() {
                return Ok(None);
            }
            Some(request.provider.clone())
        }
        None => {
            let saved =
                crate::database::repositories::setting::SettingsRepository::get_model_config(pool)
                    .await
                    .ok()
                    .flatten()
                    .map(|settings| settings.provider);
            if let Some(name) = saved.as_deref() {
                if local_only::saved_route_is_local(pool, name).await {
                    return Ok(None);
                }
            }
            saved.and_then(|name| super::llm_client::LLMProvider::from_str(&name).ok())
        }
    };
    Ok(Some(match provider {
        Some(provider) => local_only::automatic_skip_reason(&provider),
        None => local_only::KEPT_ON_THIS_PC.into(),
    }))
}

async fn transcript_unavailable(
    pool: &SqlitePool,
    meeting: &str,
) -> Result<Option<&'static str>, String> {
    let needs_recovery: bool = sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM recording_outcomes WHERE meeting_id = ?1
            AND (audio_save_failed OR transcription_incomplete))
         OR EXISTS(SELECT 1 FROM transcript_file_sync WHERE meeting_id = ?1
            AND retranscription_json IS NOT NULL)",
    )
    .bind(meeting)
    .fetch_one(pool)
    .await
    .map_err(|_| "Could not check the transcript recovery status")?;
    if needs_recovery {
        return Ok(Some(RECOVERY_NEEDED));
    }
    // SQLite TRIM only removes spaces, and SQLite permits blobs in a TEXT column.
    // Validate all saved passages, including those following a usable short reply.
    let mut rows = sqlx::query("SELECT transcript FROM transcripts WHERE meeting_id = ?")
        .bind(meeting)
        .fetch(pool);
    let mut has_text = false;
    while let Some(row) = rows
        .try_next()
        .await
        .map_err(|_| "Could not check the saved transcript")?
    {
        let Ok(text) = row.try_get::<&str, _>("transcript") else {
            return Ok(Some(RECOVERY_NEEDED));
        };
        if text.contains('\0') {
            return Ok(Some(RECOVERY_NEEDED));
        }
        has_text |= !text.trim().is_empty();
    }
    Ok((!has_text).then_some(NO_TRANSCRIPT))
}

async fn prepare<R: Runtime>(
    app: &AppHandle<R>,
    pool: &SqlitePool,
    meeting_id: &str,
) -> Result<(super::commands::MeetingSummaryContext, Option<String>), String> {
    let context = crate::library::context::read(pool, meeting_id).await?;
    let folder: Option<String> =
        sqlx::query_scalar("SELECT folder_path FROM active_meetings WHERE id = ?")
            .bind(meeting_id)
            .fetch_one(pool)
            .await
            .map_err(|_| "Could not read the saved meeting")?;
    let context =
        super::commands::meeting_summary_context(app, pool, meeting_id, context, None).await?;
    let language = tauri::async_runtime::spawn_blocking(move || {
        let language = folder
            .filter(|path| !path.is_empty())
            .map(|path| {
                super::metadata::read_summary_language_from_metadata(std::path::Path::new(&path))
            })
            .transpose()
            .map_err(|_| "Could not read the meeting's summary language")?
            .flatten();
        Ok::<_, String>(language)
    })
    .await
    .map_err(|_| "Could not read automatic summary preferences")??;
    let language = language.or_else(|| context.series_language.clone());
    Ok((context, language))
}

async fn notify_ready<R: Runtime>(app: &AppHandle<R>, pool: &SqlitePool, meeting: &str) {
    use crate::notifications::{
        commands::NotificationManagerState,
        types::{Notification, NotificationType},
    };
    if let Some(state) = app.try_state::<NotificationManagerState<R>>() {
        let manager = state.read().await;
        if let Some(manager) = manager.as_ref() {
            let title: Option<String> =
                sqlx::query_scalar("SELECT title FROM active_meetings WHERE id = ?")
                    .bind(meeting)
                    .fetch_optional(pool)
                    .await
                    .unwrap_or_default();
            let notification = Notification::new(
                "Meeting notes are ready",
                title.unwrap_or_else(|| "Open the saved meeting in ClawScribe.".into()),
                NotificationType::TranscriptionComplete,
            );
            let _ = manager.show_notification(notification).await;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn a_launch_queued_behind_the_route_lock_observes_exit_before_claiming() {
        let exit = std::cell::Cell::new(false);
        let route = ROUTE_CHANGE_LOCK.lock().await;
        let admission = lock_launch_route(|| exit.get());
        tokio::pin!(admission);
        assert!(futures_util::poll!(&mut admission).is_pending());
        exit.set(true);
        drop(route);
        assert!(admission.await.is_none());
    }

    #[tokio::test]
    async fn new_recording_and_import_launches_leave_resumable_intent_on_exit() {
        let pool = crate::database::transcript_edits::tests::fixture().await;
        let mut expected = Vec::new();
        for origin in ["import", "recording"] {
            let meeting = format!("exit-deferred-{origin}");
            sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at) VALUES (?, 'Synthetic', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)")
                .bind(&meeting).execute(&pool).await.unwrap();
            assert!(matches!(
                defer_new_launch_for_exit(&pool, &meeting, origin, "approved").await,
                Launch::Exiting
            ));
            assert!(!SummaryService::is_running_for(&meeting));
            assert!(matches!(
                defer_new_launch_for_exit(&pool, &meeting, "", "different").await,
                Launch::Exiting
            ));
            let row: (String, String, i64) = sqlx::query_as(
                "SELECT status, error, automatic_resume_attempted FROM summary_processes WHERE meeting_id = ?",
            )
            .bind(&meeting)
            .fetch_one(&pool)
            .await
            .unwrap();
            assert_eq!(row, ("cancelled".into(), PAUSED_FOR_EXIT.into(), 0));
            expected.push((meeting, "approved".into()));
        }
        for local in [true, false] {
            assert_eq!(
                SummaryProcessesRepository::automatic_resume_candidates_after(
                    &pool, "approved", None, "", local, None,
                )
                .await
                .unwrap(),
                expected
            );
        }
    }

    #[tokio::test]
    async fn exit_cancels_a_parked_job_without_renewing_and_startup_can_claim_it() {
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let pool = crate::database::transcript_edits::tests::fixture().await;
        let meeting = "review-test";
        let foreground = crate::audio::inference::claim_job().unwrap();
        let mut job = SummaryService::try_register_job(meeting, "builtin-ai", true)
            .unwrap()
            .unwrap();
        SummaryProcessesRepository::create_automatic_process(
            &pool,
            meeting,
            "recording",
            "approved",
        )
        .await
        .unwrap();
        SummaryService::cancel_local_summaries_for_recording();
        super::super::service::finish_provider_error(&pool, meeting, job.token(), "preempted")
            .await;

        let pause = tokio::sync::Notify::new();
        let check: DispatchCheck = Arc::new(|| Ok(()));
        let (resumed, ()) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            tokio::join!(
                resume_after_preemption(&pool, meeting, &mut job, &check, || pause.notify_one()),
                async {
                    pause.notified().await;
                    let _route = ROUTE_CHANGE_LOCK.lock().await;
                    SummaryService::cancel_local_summaries_for_exit();
                    drop(foreground);
                }
            )
        })
        .await
        .unwrap();
        assert!(!resumed);
        assert!(job.token().is_cancelled());
        let row = SummaryProcessesRepository::get_summary_data(&pool, meeting)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.status, "cancelled");
        assert_eq!(row.error.as_deref(), Some(PAUSED_FOR_EXIT));
        drop(job);
        SummaryService::wait_for_exit_pauses().await;
        let candidates = SummaryProcessesRepository::automatic_resume_candidates_after(
            &pool, "approved", None, "", true, None,
        )
        .await
        .unwrap();
        assert_eq!(candidates, vec![(meeting.into(), "approved".into())]);
        assert!(SummaryProcessesRepository::claim_automatic_resume(
            &pool, meeting, "approved", true
        )
        .await
        .unwrap());
        assert!(!SummaryProcessesRepository::claim_automatic_resume(
            &pool, meeting, "approved", true
        )
        .await
        .unwrap());
    }

    #[tokio::test]
    async fn revoked_approval_ends_a_pause_while_transcription_still_holds_the_slot() {
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let pool = crate::database::transcript_edits::tests::fixture().await;
        let meeting = "review-test";
        let _foreground = crate::audio::inference::claim_job().unwrap();
        let mut job = SummaryService::try_register_job(meeting, "builtin-ai", true)
            .unwrap()
            .unwrap();
        SummaryProcessesRepository::create_automatic_process(
            &pool,
            meeting,
            "recording",
            "approved",
        )
        .await
        .unwrap();
        SummaryService::cancel_local_summaries("test interruption");
        super::super::service::finish_provider_error(&pool, meeting, job.token(), "interrupted")
            .await;

        let approved = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let check: DispatchCheck = {
            let approved = approved.clone();
            Arc::new(move || {
                if approved.load(Ordering::SeqCst) {
                    Ok(())
                } else {
                    Err(DISABLED.into())
                }
            })
        };
        let paused = tokio::sync::Notify::new();
        let revoke = async {
            paused.notified().await;
            approved.store(false, Ordering::SeqCst);
            APPROVAL_CHANGED.send_replace(());
        };
        let (resumed, _) = tokio::time::timeout(std::time::Duration::from_secs(2), async {
            tokio::join!(
                resume_after_preemption(&pool, meeting, &mut job, &check, || paused.notify_one()),
                revoke
            )
        })
        .await
        .unwrap();
        assert!(!resumed);
        let row = SummaryProcessesRepository::get_summary_data(&pool, meeting)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.status, "failed");
        assert_eq!(row.error.as_deref(), Some(DISABLED));
    }

    async fn sign_in_app(root: &std::path::Path) -> tauri::App<tauri::test::MockRuntime> {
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
            .manage(AppState { db_manager })
            .build(context)
            .unwrap()
    }

    #[tokio::test]
    async fn provider_saves_revoke_only_the_selected_route_and_reject_stale_review() {
        use super::super::claude_code_provider::{
            claude_code_save_config, tests::Fixture, ClaudeCodeConfig,
        };
        use super::super::codex_provider::{codex_save_config, CodexProviderConfig};
        use crate::database::repositories::setting::SettingsRepository;
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let root = tempfile::tempdir().unwrap();
        let app = sign_in_app(root.path()).await;
        let handle = app.handle();
        let state = handle.state::<AppState>();
        let pool = state.db_manager.pool();
        let approved = || {
            with_preference(handle, |store| {
                Ok(Preference::read(store).external_fingerprint.is_some())
            })
            .unwrap()
        };
        SettingsRepository::save_model_config(pool, "claude-code", "sonnet", "large-v3", None)
            .await
            .unwrap();
        let first = Fixture::new("ok");
        let second = Fixture::new("ok");
        let program = |fixture: &Fixture| ClaudeCodeConfig {
            program_path: Some(format!(" {} ", fixture.program.display())),
        };
        claude_code_save_config(handle.clone(), program(&first))
            .await
            .unwrap();
        let review = AutomaticRequest::resolve_app(handle, pool)
            .await
            .unwrap()
            .review();
        set_automatic_summary_preference(
            handle.clone(),
            handle.state(),
            true,
            Some(review.fingerprint.clone()),
        )
        .await
        .unwrap();
        claude_code_save_config(handle.clone(), program(&first))
            .await
            .unwrap();
        let mut config = CodexProviderConfig::default();
        config.model = "synthetic-model".into();
        codex_save_config(handle.clone(), config.clone())
            .await
            .unwrap();
        assert!(
            approved(),
            "no-op and inactive saves must preserve approval"
        );
        claude_code_save_config(handle.clone(), program(&second))
            .await
            .unwrap();
        assert!(!approved());
        let error = set_automatic_summary_preference(
            handle.clone(),
            handle.state(),
            true,
            Some(review.fingerprint),
        )
        .await
        .unwrap_err();
        assert_eq!(error, DESTINATION_CHANGED);

        SettingsRepository::save_model_config(pool, "codex", &config.model, "large-v3", None)
            .await
            .unwrap();
        with_preference(handle, |store| {
            Preference {
                enabled: true,
                external_fingerprint: Some("synthetic".into()),
                approved_account: None,
            }
            .persist(store)
        })
        .unwrap();
        config.timeout_seconds += 1;
        codex_save_config(handle.clone(), config.clone())
            .await
            .unwrap();
        assert!(approved(), "timeout alone is not a destination change");
        config.model = "other-model".into();
        codex_save_config(handle.clone(), config).await.unwrap();
        assert!(!approved());
        let data = handle.path().app_data_dir().unwrap();
        let settings = handle.path().app_config_dir().unwrap();
        drop(app);
        let _ = std::fs::remove_dir_all(data);
        let _ = std::fs::remove_dir_all(settings);
    }

    #[tokio::test]
    async fn sign_in_account_and_keep_on_this_pc_are_decided_before_any_provider_request() {
        use super::super::claude_code_provider::tests::Fixture;
        use super::super::request_config::{
            account_changed, account_signed_out, account_unreadable,
        };
        let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
        let root = tempfile::tempdir().unwrap();
        let app = sign_in_app(root.path()).await;
        let handle = app.handle().clone();
        let pool = handle.state::<AppState>().db_manager.pool().clone();
        let data = handle.path().app_data_dir().unwrap();
        std::fs::create_dir_all(&data).unwrap();
        let meeting = format!("p004-{}", uuid::Uuid::new_v4());
        sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at) VALUES (?, 'Synthetic', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)")
            .bind(&meeting).execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, audio_end_time) VALUES (?, ?, 'Synthetic project review.', '00:00', 0, 3)")
            .bind(format!("{meeting}-a")).bind(&meeting).execute(&pool).await.unwrap();
        crate::database::repositories::setting::SettingsRepository::save_model_config(
            &pool,
            "claude-code",
            "sonnet",
            "large-v3",
            None,
        )
        .await
        .unwrap();
        let use_program = |fixture: &Fixture| {
            std::fs::write(
                data.join("claude-code-config.json"),
                serde_json::json!({ "programPath": fixture.program }).to_string(),
            )
            .unwrap();
        };
        let outcome = || async {
            let row = SummaryProcessesRepository::get_summary_data(&pool, &meeting)
                .await
                .unwrap()
                .unwrap();
            sqlx::query("DELETE FROM summary_processes WHERE meeting_id = ?")
                .bind(&meeting)
                .execute(&pool)
                .await
                .unwrap();
            (row.status, row.error.unwrap_or_default())
        };

        // The owner approves the account Claude Code reports.
        let approved = Fixture::new("ok");
        use_program(&approved);
        let review = AutomaticRequest::resolve_app(&handle, &pool)
            .await
            .unwrap()
            .review();
        assert!(review.external);
        assert_eq!(review.account.as_deref(), Some("private@example.invalid"));
        with_preference(&handle, |store| {
            Preference {
                enabled: true,
                external_fingerprint: Some(review.fingerprint.clone()),
                approved_account: Some(ApprovedAccount {
                    hash: review.account_hash.clone().unwrap(),
                    label: review.account.clone().unwrap(),
                }),
            }
            .persist(store)
        })
        .unwrap();

        // Keep on this PC: skipped with its reason, no request of any kind.
        crate::library::local_only::keep_for_test(&pool, &meeting).await;
        let launched = launch(
            handle.clone(),
            pool.clone(),
            meeting.clone(),
            Start::Recording,
        )
        .await
        .unwrap();
        assert!(matches!(launched, Launch::Handled));
        assert_eq!(
            outcome().await,
            (
                "skipped".into(),
                "Kept on this PC: no notes were requested from Claude Code.".into()
            )
        );
        assert!(!approved.generated());
        sqlx::query("DELETE FROM meeting_local_only")
            .execute(&pool)
            .await
            .unwrap();

        // Another account, signed out, or no identity: refused before any request.
        for (mode, expected) in [
            ("other-account", account_changed("Claude Code")),
            ("signed-out", account_signed_out("Claude Code")),
            ("no-identity", account_unreadable("Claude Code")),
        ] {
            let fixture = Fixture::new(mode);
            use_program(&fixture);
            let launched = launch(
                handle.clone(),
                pool.clone(),
                meeting.clone(),
                Start::Recording,
            )
            .await
            .unwrap();
            assert!(matches!(launched, Launch::Handled), "{mode}");
            assert_eq!(outcome().await, ("skipped".into(), expected), "{mode}");
            assert!(!fixture.generated(), "{mode}: no generation request");
        }

        // The approved account: the automatic run sends its request without a click.
        use_program(&approved);
        match launch(
            handle.clone(),
            pool.clone(),
            meeting.clone(),
            Start::Recording,
        )
        .await
        .unwrap()
        {
            Launch::Started(worker) => worker.await.unwrap(),
            _ => panic!("the approved account must start automatic notes"),
        }
        assert!(approved.generated());
        drop(app);
        let _ = std::fs::remove_dir_all(&data);
    }

    #[test]
    fn failed_setup_restores_the_previous_local_preference() {
        use crate::behavior_settings::test_memory::Memory;
        for previous in [None, Some(serde_json::json!({"enabled": false}))] {
            let memory = Memory::default();
            if let Some(value) = &previous {
                behavior_settings::persist(&memory, AUTO_SUMMARY, value.clone()).unwrap();
            }
            assert!(
                finish_local_setup(&memory, true, || Err("Setup could not be saved".into()))
                    .is_err()
            );
            assert_eq!(memory.read(AUTO_SUMMARY), previous);
            assert_eq!(memory.persisted(AUTO_SUMMARY), previous);
            finish_local_setup(&memory, true, || Ok(())).unwrap();
            let preference = Preference::read(&memory);
            assert!(preference.enabled);
            assert!(preference.external_fingerprint.is_none());
        }
    }

    #[tokio::test]
    async fn previous_approvals_only_match_routes_that_still_keep_notes_local() {
        use crate::behavior_settings::test_memory::Memory;
        use sha2::{Digest, Sha256};

        let pool = crate::database::transcript_edits::tests::fixture().await;
        for (meeting, endpoint, external) in [
            ("review-test", "https://models.example.com", true),
            ("local-notes", "http://localhost:11434", false),
        ] {
            sqlx::query("INSERT OR IGNORE INTO meetings (id, title, created_at, updated_at) VALUES (?, 'Synthetic', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)")
                .bind(meeting).execute(&pool).await.unwrap();
            let request = AutomaticRequest {
                provider: super::super::llm_client::LLMProvider::Ollama,
                model: "fixture-model".into(),
                execution: super::super::request_config::Execution::Ollama {
                    base: url::Url::parse(endpoint).unwrap(),
                    client: super::super::request_config::direct_client()
                        .build()
                        .unwrap(),
                },
            };
            let identity = serde_json::json!([
                "automatic-summary-v2",
                "ollama",
                "fixture-model",
                endpoint,
                "direct-ollama",
                null,
                null
            ]);
            let old = format!(
                "{:x}",
                Sha256::digest(serde_json::to_vec(&identity).unwrap())
            );
            let memory = Memory::with(&[(
                AUTO_SUMMARY,
                serde_json::json!({
                    "enabled": true, "external_fingerprint": old
                }),
            )]);
            let review = request.review();
            assert_eq!(Preference::read(&memory).allows(&review), !external);
            assert_eq!(
                validate_import_approval(&review, Some(&old), false).is_ok(),
                !external
            );
            assert_eq!(
                validate_import_approval(&review, Some(&old), true).is_ok(),
                !external
            );
            assert!(validate_import_approval(&review, Some(&review.fingerprint), false).is_ok());
            assert!(SummaryProcessesRepository::create_automatic_process(
                &pool, meeting, "import", &old
            )
            .await
            .unwrap());
            SummaryProcessesRepository::fail_interrupted_processes(&pool)
                .await
                .unwrap();
            assert_eq!(
                SummaryProcessesRepository::automatic_resume_candidates(
                    &pool,
                    &review.fingerprint,
                    None
                )
                .await
                .unwrap()
                .contains(&(meeting.to_owned(), old)),
                !external
            );
        }
    }

    #[tokio::test]
    async fn gap_allows_usable_text_but_incomplete_publication_and_damaged_text_wait() {
        let pool = crate::database::transcript_edits::tests::fixture().await;
        let meeting = "review-test";
        sqlx::query("INSERT INTO recording_outcomes (meeting_id, capture_incomplete, recording_files_incomplete) VALUES (?, 1, 1)")
            .bind(meeting).execute(&pool).await.unwrap();
        sqlx::query("UPDATE transcripts SET transcript = 'Ja.'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(transcript_unavailable(&pool, meeting).await.unwrap(), None);
        for field in ["audio_save_failed", "transcription_incomplete"] {
            sqlx::query(&format!("UPDATE recording_outcomes SET {field} = 1"))
                .execute(&pool)
                .await
                .unwrap();
            assert_eq!(
                transcript_unavailable(&pool, meeting).await.unwrap(),
                Some(RECOVERY_NEEDED)
            );
            sqlx::query(&format!("UPDATE recording_outcomes SET {field} = 0"))
                .execute(&pool)
                .await
                .unwrap();
        }
        sqlx::query("INSERT INTO transcript_file_sync (meeting_id, retranscription_json) VALUES (?, 'broken')")
            .bind(meeting).execute(&pool).await.unwrap();
        assert_eq!(
            transcript_unavailable(&pool, meeting).await.unwrap(),
            Some(RECOVERY_NEEDED)
        );
        sqlx::query("DELETE FROM transcript_file_sync")
            .execute(&pool)
            .await
            .unwrap();
        for expression in ["x'4142'", "CAST(x'FF' AS TEXT)", "'OK' || char(0)"] {
            sqlx::query(&format!(
                "UPDATE transcripts SET transcript = {expression} WHERE id = 'b'"
            ))
            .execute(&pool)
            .await
            .unwrap();
            assert_eq!(
                transcript_unavailable(&pool, meeting).await.unwrap(),
                Some(RECOVERY_NEEDED)
            );
        }
        sqlx::query("UPDATE transcripts SET transcript = ?")
            .bind(" \t\n\u{a0}")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            transcript_unavailable(&pool, meeting).await.unwrap(),
            Some(NO_TRANSCRIPT)
        );
    }

    #[tokio::test]
    async fn repairing_an_empty_transcript_claims_one_job_and_preserves_prior_results() {
        let pool = crate::database::transcript_edits::tests::fixture().await;
        let meeting = "review-test";
        SummaryProcessesRepository::record_automatic_outcome(
            &pool,
            meeting,
            "skipped",
            NO_TRANSCRIPT,
            "recording",
        )
        .await
        .unwrap();
        for column in ["result", "previous_result", "result_backup", "metadata"] {
            sqlx::query(&format!("UPDATE summary_processes SET {column} = 'saved'"))
                .execute(&pool)
                .await
                .unwrap();
            assert!(!SummaryProcessesRepository::can_start_automatic_process(
                &pool,
                meeting,
                "recording"
            )
            .await
            .unwrap());
            assert!(!SummaryProcessesRepository::create_automatic_process(
                &pool,
                meeting,
                "recording",
                "approved"
            )
            .await
            .unwrap());
            sqlx::query(&format!("UPDATE summary_processes SET {column} = NULL"))
                .execute(&pool)
                .await
                .unwrap();
        }
        assert!(SummaryProcessesRepository::can_start_automatic_process(
            &pool,
            meeting,
            "recording"
        )
        .await
        .unwrap());
        assert!(SummaryProcessesRepository::create_automatic_process(
            &pool,
            meeting,
            "recording",
            "approved"
        )
        .await
        .unwrap());
        assert!(!SummaryProcessesRepository::create_automatic_process(
            &pool,
            meeting,
            "recording",
            "approved"
        )
        .await
        .unwrap());
    }

    #[tokio::test]
    async fn retranscription_requires_a_local_recording_or_matching_legacy_marker() {
        let pool = crate::database::transcript_edits::tests::fixture().await;
        let folder = tempfile::tempdir().unwrap();
        let id = format!("meeting-{}", uuid::Uuid::new_v4());
        let restored = folder.path().join("restored-recordings");
        sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at, folder_path) VALUES (?, 'Synthetic', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, ?)")
            .bind(&id).bind(folder.path().to_string_lossy().as_ref()).execute(&pool).await.unwrap();
        let local = || is_local_recording(&pool, &id, &restored, &[]);
        assert!(!local().await.unwrap());
        for (owner, mode, source, allowed) in [
            (id.as_str(), "audio_only", "recording", true),
            (id.as_str(), "live", "recording", true),
            (id.as_str(), "live", "import", false),
            ("foreign", "live", "recording", false),
        ] {
            std::fs::write(
                folder.path().join("metadata.json"),
                serde_json::json!({
                    "version": "1.0", "transcript_file": "transcripts.json", "meeting_id": owner,
                    "source": source, "recording_mode": mode
                })
                .to_string(),
            )
            .unwrap();
            assert_eq!(local().await.unwrap(), allowed);
        }
        sqlx::query("UPDATE meetings SET recording_source = 'import' WHERE id = ?")
            .bind(&id)
            .execute(&pool)
            .await
            .unwrap();
        assert!(!local().await.unwrap());
        sqlx::query(
            "UPDATE meetings SET recording_source = 'recording', folder_path = ? WHERE id = ?",
        )
        .bind(restored.join("copy").to_string_lossy().as_ref())
        .bind(&id)
        .execute(&pool)
        .await
        .unwrap();
        assert!(!local().await.unwrap());
    }

    #[test]
    fn upgrades_keep_local_preference_once_and_require_explicit_external_consent() {
        use crate::behavior_settings::test_memory::Memory;
        let memory = Memory::default();
        let preference = Preference::migrate(&memory, Some(true)).unwrap();
        let mut review = DestinationReview {
            provider: "ollama",
            model: "synthetic".into(),
            endpoint: None,
            external: false,
            unencrypted: false,
            fingerprint: "first".into(),
            approved: false,
            account: None,
            approved_account: None,
            account_hash: None,
        };
        assert!(preference.allows(&review));
        review.external = true;
        assert!(!preference.allows(&review));
        let approval = Preference {
            enabled: true,
            external_fingerprint: Some(review.fingerprint.clone()),
            approved_account: None,
        };
        approval.persist(&memory).unwrap();
        assert!(Preference::migrate(&memory, Some(false))
            .unwrap()
            .allows(&review));
        review.fingerprint = "second".into();
        assert!(!Preference::read(&memory).allows(&review));

        let disabled = Memory::with(&[(LEGACY_AUTO_SUMMARY, serde_json::json!(false))]);
        assert!(!Preference::migrate(&disabled, Some(true)).unwrap().enabled);
    }

    #[tokio::test]
    async fn automatic_attempt_cannot_replace_an_existing_summary_or_skip() {
        let pool = crate::database::transcript_edits::tests::fixture().await;
        let meeting = "review-test";
        SummaryProcessesRepository::record_automatic_outcome(
            &pool,
            meeting,
            "skipped",
            "Automatic summaries are off.",
            "recording",
        )
        .await
        .unwrap();
        assert!(!SummaryProcessesRepository::create_automatic_process(
            &pool,
            meeting,
            "recording",
            "reviewed"
        )
        .await
        .unwrap());
        let skipped = SummaryProcessesRepository::get_summary_data_for_meeting(&pool, meeting)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(skipped.status, "skipped");
        assert_eq!(
            skipped.error.as_deref(),
            Some("Automatic summaries are off.")
        );
        SummaryProcessesRepository::create_or_reset_process(&pool, meeting)
            .await
            .unwrap();
        SummaryProcessesRepository::update_process_completed(
            &pool,
            meeting,
            serde_json::json!({"markdown": "Reviewed notes"}),
            1,
            0.0,
        )
        .await
        .unwrap();
        assert!(!SummaryProcessesRepository::create_automatic_process(
            &pool,
            meeting,
            "recording",
            "reviewed"
        )
        .await
        .unwrap());
        let saved = SummaryProcessesRepository::get_summary_data_for_meeting(&pool, meeting)
            .await
            .unwrap()
            .unwrap();
        assert!(saved.result.unwrap().contains("Reviewed notes"));
    }

    #[tokio::test]
    async fn publishing_old_notes_cannot_overwrite_a_changed_transcript() {
        let pool = crate::database::transcript_edits::tests::fixture().await;
        let meeting = "review-test";
        assert!(SummaryProcessesRepository::create_automatic_process(
            &pool,
            meeting,
            "recording",
            "reviewed"
        )
        .await
        .unwrap());
        assert!(!SummaryProcessesRepository::create_automatic_process(
            &pool,
            meeting,
            "recording",
            "reviewed"
        )
        .await
        .unwrap());
        let snapshot = super::super::sources::prepare_snapshot(
            &pool,
            meeting,
            "Untrusted payload".into(),
            true,
        )
        .await
        .unwrap();
        assert!(snapshot.text.contains("Äpfel project"));
        assert!(snapshot.text.contains("Project confirmed"));
        assert!(!snapshot.text.contains("Untrusted payload"));
        sqlx::query("UPDATE transcripts SET transcript = 'Synthetic correction' WHERE id = 'a'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(snapshot.revision.is_some());
        let saved = SummaryProcessesRepository::complete_for_revision(
            &pool,
            meeting,
            serde_json::json!({"markdown": "Stale notes"}),
            1,
            0.0,
            snapshot.revision,
        )
        .await
        .unwrap();
        assert!(!saved);
        assert!(
            SummaryProcessesRepository::get_summary_data_for_meeting(&pool, meeting)
                .await
                .unwrap()
                .unwrap()
                .result
                .is_none()
        );
    }
}
