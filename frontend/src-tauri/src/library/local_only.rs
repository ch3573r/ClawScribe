//! "Keep on this PC": a per-meeting switch that keeps one meeting's content
//! (transcript, notes, actions, audio, title and attendees) away from every
//! destination outside this PC. Every outbound path calls into this module
//! before it reads or sends meeting content; the UI only displays the state.
//!
//! The switch is stored by meeting ID without a foreign key, so a running
//! recording can be marked by its recording ID. A native recording keeps that
//! ID as its meeting ID when it is saved, so the switch stays in force.
use crate::database::repositories::setting::SettingsRepository;
use crate::state::AppState;
use crate::summary::LLMProvider;
use serde::Serialize;
use sqlx::SqlitePool;
use tauri::{AppHandle, Emitter, Runtime};

/// The one refusal for any action that would send a kept meeting off the PC.
pub(crate) const KEPT_ON_THIS_PC: &str =
    "Keep on this PC is on for this meeting, so nothing was sent. Turn it off on the meeting page to allow this.";
/// Added to a combined result when kept meetings were left out of it.
pub(crate) const LEFT_OUT: &str = "Meetings kept on this PC were left out.";
const UNREADABLE: &str = "Could not check Keep on this PC for this meeting, so nothing was sent.";
const INVALID_ID: &str = "Invalid meeting ID.";
const SAVE_FAILED: &str = "Could not save Keep on this PC.";
pub(crate) const CHANGED_EVENT: &str = "meeting-local-only-changed";

fn valid_id(meeting_id: &str) -> Result<&str, String> {
    let id = meeting_id.trim();
    if id.is_empty() || id != meeting_id || id.chars().count() > 256 {
        return Err(INVALID_ID.into());
    }
    Ok(id)
}

/// Whether the meeting (or the running recording with this ID) is kept on this PC.
pub(crate) async fn is_kept(pool: &SqlitePool, meeting_id: &str) -> Result<bool, String> {
    sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM meeting_local_only WHERE meeting_id = ?)")
        .bind(meeting_id)
        .fetch_one(pool)
        .await
        .map_err(|_| UNREADABLE.into())
}

/// The gate for one meeting. Fails closed when the switch cannot be read.
pub(crate) async fn ensure_may_leave(pool: &SqlitePool, meeting_id: &str) -> Result<(), String> {
    if is_kept(pool, meeting_id).await? {
        Err(KEPT_ON_THIS_PC.into())
    } else {
        Ok(())
    }
}

/// [`ensure_may_leave`] for commands that hold only the app handle.
pub(crate) async fn ensure_may_leave_app<R: Runtime>(
    app: &AppHandle<R>,
    meeting_id: &str,
) -> Result<(), String> {
    use tauri::Manager;
    let state = app.try_state::<AppState>().ok_or(UNREADABLE)?;
    ensure_may_leave(state.db_manager.pool(), meeting_id).await
}

/// The gate for one meeting and a destination that may be local. A local
/// destination (the built-in model, loopback Ollama or a loopback endpoint)
/// stays allowed for a kept meeting.
pub(crate) async fn ensure_route_allowed(
    pool: &SqlitePool,
    meeting_id: &str,
    destination_is_local: bool,
) -> Result<(), String> {
    if destination_is_local {
        return Ok(());
    }
    ensure_may_leave(pool, meeting_id).await
}

/// The gate for a running recording by its recording ID. A recording whose ID
/// cannot be read fails closed.
pub(crate) async fn ensure_recording_may_leave(
    pool: &SqlitePool,
    recording_id: Option<&str>,
) -> Result<(), String> {
    ensure_may_leave(pool, recording_id.ok_or(UNREADABLE)?).await
}

/// Splits meeting IDs into those that may leave the PC and the number left out.
/// For combined requests (search answers, cross-meeting chat, briefs).
/// The order of the remaining IDs is preserved.
pub(crate) async fn shareable(
    pool: &SqlitePool,
    meeting_ids: Vec<String>,
) -> Result<(Vec<String>, usize), String> {
    let kept: std::collections::HashSet<String> =
        sqlx::query_scalar("SELECT meeting_id FROM meeting_local_only")
            .fetch_all(pool)
            .await
            .map_err(|_| UNREADABLE)?
            .into_iter()
            .collect();
    let before = meeting_ids.len();
    let allowed: Vec<String> = meeting_ids
        .into_iter()
        .filter(|id| !kept.contains(id))
        .collect();
    let left_out = before - allowed.len();
    Ok((allowed, left_out))
}

/// Whether any of these meetings is kept on this PC, read on the caller's
/// connection so it can run inside a transaction. Fails closed.
pub(crate) async fn any_kept(
    connection: &mut sqlx::SqliteConnection,
    meeting_ids: &[String],
) -> Result<bool, String> {
    let ids = serde_json::to_string(meeting_ids).map_err(|_| UNREADABLE)?;
    sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM meeting_local_only WHERE meeting_id IN (SELECT value FROM json_each(?)))",
    )
    .bind(ids)
    .fetch_one(connection)
    .await
    .map_err(|_| UNREADABLE.into())
}

/// The reason a kept meeting's automatic notes were skipped.
pub(crate) fn automatic_skip_reason(provider: &LLMProvider) -> String {
    format!(
        "Kept on this PC: no notes were requested from {}.",
        crate::summary::llm_client::provider_name(provider)
    )
}

/// Whether a summary route stays on this PC. Only the built-in model and
/// endpoint providers whose resolved endpoint is a loopback address qualify.
pub(crate) fn route_is_local(
    provider: &LLMProvider,
    ollama_endpoint: Option<&str>,
    custom_endpoint: Option<&str>,
) -> bool {
    let loopback = |raw: &str| {
        crate::summary::request_config::canonical_endpoint(raw)
            .is_ok_and(|url| crate::summary::request_config::is_loopback(&url))
    };
    match provider {
        LLMProvider::BuiltInAI => true,
        LLMProvider::Ollama => loopback(
            ollama_endpoint
                .map(str::trim)
                .filter(|url| !url.is_empty())
                .unwrap_or("http://localhost:11434"),
        ),
        LLMProvider::CustomOpenAI => custom_endpoint.is_some_and(loopback),
        _ => false,
    }
}

/// Whether the saved route for this provider name stays on this PC. Unknown
/// providers and unreadable settings count as leaving the PC.
pub(crate) async fn saved_route_is_local(pool: &SqlitePool, provider_name: &str) -> bool {
    let Ok(provider) = LLMProvider::from_str(provider_name) else {
        return false;
    };
    match provider {
        LLMProvider::BuiltInAI => true,
        LLMProvider::Ollama => match SettingsRepository::get_model_config(pool).await {
            Ok(settings) => route_is_local(
                &provider,
                settings.and_then(|s| s.ollama_endpoint).as_deref(),
                None,
            ),
            Err(_) => false,
        },
        LLMProvider::CustomOpenAI => match SettingsRepository::get_custom_openai_config(pool).await
        {
            Ok(Some(config)) => route_is_local(&provider, None, Some(&config.endpoint)),
            _ => false,
        },
        _ => false,
    }
}

async fn set(pool: &SqlitePool, meeting_id: &str, keep: bool) -> Result<(), sqlx::Error> {
    if keep {
        sqlx::query(
            "INSERT INTO meeting_local_only (meeting_id) VALUES (?) ON CONFLICT (meeting_id) DO NOTHING",
        )
        .bind(meeting_id)
        .execute(pool)
        .await?;
    } else {
        sqlx::query("DELETE FROM meeting_local_only WHERE meeting_id = ?")
            .bind(meeting_id)
            .execute(pool)
            .await?;
    }
    Ok(())
}

#[derive(Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalOnlyChanged {
    pub meeting_id: String,
    pub keep: bool,
}

/// Reads the switch for a saved meeting or a running recording by its ID.
#[tauri::command]
pub async fn get_meeting_local_only(
    state: tauri::State<'_, AppState>,
    meeting_id: String,
) -> Result<bool, String> {
    let id = valid_id(&meeting_id)?;
    is_kept(state.db_manager.pool(), id)
        .await
        .map_err(|_| "Could not load Keep on this PC.".into())
}

/// Sets or clears the switch for a saved meeting or a running recording by
/// its ID. Returns the stored value.
#[tauri::command]
pub async fn set_meeting_local_only<R: Runtime>(
    app: AppHandle<R>,
    state: tauri::State<'_, AppState>,
    meeting_id: String,
    keep: bool,
) -> Result<bool, String> {
    let id = valid_id(&meeting_id)?;
    set(state.db_manager.pool(), id, keep)
        .await
        .map_err(|_| SAVE_FAILED.to_string())?;
    let _ = app.emit(
        CHANGED_EVENT,
        LocalOnlyChanged {
            meeting_id: id.to_owned(),
            keep,
        },
    );
    Ok(keep)
}

#[cfg(test)]
pub(crate) async fn keep_for_test(pool: &SqlitePool, meeting_id: &str) {
    set(pool, meeting_id, true).await.unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn switch_set_for_a_recording_survives_save_and_is_removed_with_the_meeting() {
        let pool = crate::database::transcript_edits::tests::fixture().await;
        let recording = "recording-synthetic-1";
        set(&pool, recording, true).await.unwrap();
        assert!(is_kept(&pool, recording).await.unwrap());
        // The native save path inserts the meeting under the recording's ID.
        sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at) VALUES (?, 'Synthetic', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)")
            .bind(recording)
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(
            ensure_may_leave(&pool, recording).await.unwrap_err(),
            KEPT_ON_THIS_PC
        );
        // Moving to Trash keeps the switch; deleting the meeting removes it.
        sqlx::query("UPDATE meetings SET deleted_at = CURRENT_TIMESTAMP WHERE id = ?")
            .bind(recording)
            .execute(&pool)
            .await
            .unwrap();
        assert!(is_kept(&pool, recording).await.unwrap());
        sqlx::query("DELETE FROM meetings WHERE id = ?")
            .bind(recording)
            .execute(&pool)
            .await
            .unwrap();
        assert!(!is_kept(&pool, recording).await.unwrap());
        assert!(ensure_may_leave(&pool, recording).await.is_ok());
    }

    #[tokio::test]
    async fn clearing_the_switch_allows_sending_again_and_combined_lists_report_left_out() {
        let pool = crate::database::transcript_edits::tests::fixture().await;
        set(&pool, "review-test", true).await.unwrap();
        set(&pool, "review-test", true).await.unwrap();
        let (allowed, left_out) = shareable(
            &pool,
            vec!["other".into(), "review-test".into(), "third".into()],
        )
        .await
        .unwrap();
        assert_eq!(allowed, vec!["other".to_string(), "third".to_string()]);
        assert_eq!(left_out, 1);
        assert!(ensure_route_allowed(&pool, "review-test", true)
            .await
            .is_ok());
        assert_eq!(
            ensure_route_allowed(&pool, "review-test", false)
                .await
                .unwrap_err(),
            KEPT_ON_THIS_PC
        );
        set(&pool, "review-test", false).await.unwrap();
        assert!(ensure_may_leave(&pool, "review-test").await.is_ok());
    }

    #[tokio::test]
    async fn an_unreadable_switch_fails_closed() {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        assert_eq!(
            ensure_may_leave(&pool, "review-test").await.unwrap_err(),
            UNREADABLE
        );
        assert!(shareable(&pool, vec!["a".into()]).await.is_err());
    }

    async fn mock_app(
        root: &std::path::Path,
    ) -> (tauri::App<tauri::test::MockRuntime>, SqlitePool) {
        let db_manager = crate::database::manager::DatabaseManager::new_isolated(
            root.join("library.sqlite").to_str().unwrap(),
            root.join("absent.sqlite").to_str().unwrap(),
        )
        .await
        .unwrap();
        let pool = db_manager.pool().clone();
        let mut context = tauri::test::mock_context(tauri::test::noop_assets());
        context.config_mut().identifier =
            format!("net.example.clawscribe.test.{}", uuid::Uuid::new_v4());
        let app = tauri::test::mock_builder()
            .manage(AppState { db_manager })
            .build(context)
            .unwrap();
        sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at) VALUES ('kept', 'Synthetic', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP)")
            .execute(&pool).await.unwrap();
        sqlx::query("INSERT INTO transcripts (id, meeting_id, transcript, timestamp, audio_start_time, audio_end_time) VALUES ('kept-a', 'kept', 'Synthetic words.', '00:00', 0, 3)")
            .execute(&pool).await.unwrap();
        set(&pool, "kept", true).await.unwrap();
        (app, pool)
    }

    #[tokio::test]
    async fn exports_polish_and_summaries_refuse_a_kept_meeting_before_any_request() {
        use tauri::Manager;
        let root = tempfile::tempdir().unwrap();
        let (app, pool) = mock_app(root.path()).await;
        let handle = app.handle().clone();

        let export = crate::exports::confluence::confluence_export_page(
            handle.clone(),
            "kept".into(),
            "https://wiki.example.com".into(),
            "KEY".into(),
            None,
            "Synthetic".into(),
            "<p>Synthetic</p>".into(),
        )
        .await;
        assert_eq!(export.err().as_deref(), Some(KEPT_ON_THIS_PC));

        let polish = crate::summary::commands::polish_planner_tasks(
            handle.clone(),
            handle.state::<AppState>(),
            vec!["other".into(), "kept".into()],
            "openai".into(),
            "synthetic-model".into(),
            vec![serde_json::from_value(serde_json::json!({"title": "Send the report"})).unwrap()],
        )
        .await;
        assert_eq!(polish.err().as_deref(), Some(KEPT_ON_THIS_PC));

        // The follow-up mail draft. The recipient is invalid, so even without
        // the gate no mail client could open; the gate must answer first.
        let mail = crate::library::follow_through::open_reviewed_follow_up_draft(
            handle.state::<AppState>(),
            "kept".into(),
            vec!["not an address\r\nBcc: x".into()],
            None,
            "Synthetic".into(),
            "Synthetic".into(),
        )
        .await;
        assert_eq!(mail.err().as_deref(), Some(KEPT_ON_THIS_PC));

        // A manual summary: external refused, a local route passes the gate.
        for (provider, refused) in [
            ("openai", true),
            ("claude-code", true),
            ("codex", true),
            ("builtin-ai", false),
            ("ollama", false),
        ] {
            let result =
                crate::summary::commands::refuse_kept_meeting(&pool, "kept", provider).await;
            assert_eq!(result.is_err(), refused, "{provider}");
        }
        // The service repeats the check on the route it dispatches.
        crate::database::repositories::summary::SummaryProcessesRepository::create_or_reset_process(&pool, "kept")
            .await
            .unwrap();
        let job = crate::summary::SummaryService::register_job("kept", "claude-code").unwrap();
        crate::summary::SummaryService::process_transcript_background(
            handle.clone(),
            pool.clone(),
            "kept".into(),
            "Synthetic words.".into(),
            crate::summary::service::SummaryProviderRequest::Manual {
                provider: "claude-code".into(),
                model: "sonnet".into(),
                retry_translation: false,
            },
            String::new(),
            "standard_meeting".into(),
            None,
            true,
            &job,
        )
        .await;
        drop(job);
        let row =
            crate::database::repositories::summary::SummaryProcessesRepository::get_summary_data(
                &pool, "kept",
            )
            .await
            .unwrap()
            .unwrap();
        assert_eq!(row.error.as_deref(), Some(KEPT_ON_THIS_PC));
    }

    #[test]
    fn only_the_built_in_model_and_loopback_endpoints_are_local() {
        assert!(route_is_local(&LLMProvider::BuiltInAI, None, None));
        assert!(route_is_local(&LLMProvider::Ollama, None, None));
        assert!(route_is_local(
            &LLMProvider::Ollama,
            Some("http://127.0.0.1:11434"),
            None
        ));
        assert!(!route_is_local(
            &LLMProvider::Ollama,
            Some("http://models.example.com:11434"),
            None
        ));
        assert!(!route_is_local(
            &LLMProvider::Ollama,
            Some("http://localhost.example.com:11434"),
            None
        ));
        assert!(route_is_local(
            &LLMProvider::CustomOpenAI,
            None,
            Some("http://localhost:8080/v1")
        ));
        assert!(!route_is_local(&LLMProvider::CustomOpenAI, None, None));
        for provider in [
            LLMProvider::Codex,
            LLMProvider::ClaudeCode,
            LLMProvider::Antigravity,
            LLMProvider::OpenAI,
            LLMProvider::OpenAICompatible,
            LLMProvider::Claude,
            LLMProvider::Groq,
            LLMProvider::OpenRouter,
        ] {
            assert!(!route_is_local(
                &provider,
                Some("http://localhost:11434"),
                Some("http://localhost:8080")
            ));
        }
    }

    #[test]
    fn ids_are_validated() {
        assert!(valid_id("").is_err());
        assert!(valid_id(" padded").is_err());
        assert!(valid_id(&"x".repeat(257)).is_err());
        assert_eq!(valid_id("meeting-1").unwrap(), "meeting-1");
    }
}
