//! Keep on this PC for questions: a route that leaves this PC never receives
//! a kept meeting's text, title, overview or earlier answers. Synthetic data
//! and fake dispatch closures only; no provider is called.
use super::*;
use crate::library::local_only::{keep_for_test, KEPT_ON_THIS_PC, LEFT_OUT};

const SHARED: &str = "shared-meeting";
const KEPT: &str = "kept-meeting";

/// Two meetings with short transcripts that fit a complete selection. The
/// kept meeting's text, title and saved summary carry the word "Confidential".
async fn fixture() -> (SqlitePool, tempfile::TempDir) {
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect("sqlite::memory:")
        .await
        .unwrap();
    sqlx::migrate!("./migrations").run(&pool).await.unwrap();
    sqlx::raw_sql(
        "INSERT INTO meetings(id,title,created_at,updated_at) VALUES
           ('shared-meeting','Shared planning','2026-09-01','2026-09-01'),
           ('kept-meeting','Confidential review','2026-09-02','2026-09-02');
         INSERT INTO transcripts(id,meeting_id,transcript,timestamp) VALUES
           ('shared-1','shared-meeting','The launch plan was approved.','00:01'),
           ('kept-1','kept-meeting','Confidential launch figures were discussed.','00:01');
         INSERT INTO summary_processes(meeting_id,status,created_at,updated_at,result)
           VALUES ('kept-meeting','completed',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP,
           '{\"markdown\":\"Confidential overview.\"}');",
    )
    .execute(&pool)
    .await
    .unwrap();
    (pool, tempfile::tempdir().unwrap())
}

fn library_request(owner: ConversationOwner, meetings: &[&str], query: &str) -> AskRequest {
    AskRequest {
        live_reference_scope: None,
        request_id: uuid::Uuid::new_v4().to_string(),
        owner,
        search: SearchRequest {
            scope: KnowledgeScope::Library {
                filter: MeetingFilter {
                    meeting_ids: meetings.iter().map(|id| id.to_string()).collect(),
                    ..Default::default()
                },
            },
            query: query.into(),
            document_ids: vec![],
            mode: SearchMode::Keyword,
        },
    }
}

fn meeting_request(meeting: &str) -> AskRequest {
    AskRequest {
        live_reference_scope: None,
        request_id: uuid::Uuid::new_v4().to_string(),
        owner: ConversationOwner::Meeting(meeting.into()),
        search: SearchRequest {
            scope: KnowledgeScope::Meeting {
                meeting_id: meeting.into(),
            },
            query: "What was discussed?".into(),
            document_ids: vec![],
            mode: SearchMode::Keyword,
        },
    }
}

async fn route(
    pool: &SqlitePool,
    dir: &std::path::Path,
    provider: LLMProviderKind,
) -> ResolvedText {
    let mut resolved = llm_client::resolve_configured_text(
        pool,
        TextEnvironment::local(dir.to_owned()),
        "builtin-ai",
        "qwen3.5:4b",
        tokio::time::Instant::now(),
        &CancellationToken::new(),
    )
    .await
    .unwrap();
    resolved.budget.context_tokens = 128_000;
    resolved.budget.output_tokens = 4096;
    resolved.provider = match provider {
        LLMProviderKind::BuiltIn => llm_client::LLMProvider::BuiltInAI,
        // Ollama without a saved endpoint resolves to its loopback default.
        LLMProviderKind::LoopbackOllama => llm_client::LLMProvider::Ollama,
        LLMProviderKind::External => llm_client::LLMProvider::OpenAI,
    };
    assert_eq!(
        resolved.stays_on_this_pc(),
        !matches!(provider, LLMProviderKind::External)
    );
    resolved
}

#[derive(Clone, Copy)]
enum LLMProviderKind {
    BuiltIn,
    LoopbackOllama,
    External,
}

/// Asks with a fake provider that records the prompt and answers `text`.
async fn ask_with(
    pool: &SqlitePool,
    runtime: &super::super::KnowledgeState,
    request: &AskRequest,
    resolved: ResolvedText,
    text: &str,
) -> (Result<AssistantReply, String>, Option<String>) {
    let sent = Arc::new(std::sync::Mutex::new(None));
    let seen = sent.clone();
    let text = text.to_owned();
    let result = ask_resolved(
        pool,
        runtime,
        request,
        resolved,
        &CancellationToken::new(),
        move |resolved, _, prompt, _| async move {
            *seen.lock().unwrap() = Some(prompt);
            Ok(ConfiguredTextReply {
                text,
                provider: llm_client::canonical_provider(&resolved.provider).into(),
                model: resolved.model,
            })
        },
    )
    .await;
    let prompt = sent.lock().unwrap().take();
    (result, prompt)
}

#[tokio::test]
async fn one_kept_meeting_refuses_an_external_route_and_stays_usable_locally() {
    let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
    let (pool, dir) = fixture().await;
    keep_for_test(&pool, KEPT).await;
    let runtime = super::super::KnowledgeState::default();

    let request = meeting_request(KEPT);
    let (result, prompt) = ask_with(
        &pool,
        &runtime,
        &request,
        route(&pool, dir.path(), LLMProviderKind::External).await,
        "unused",
    )
    .await;
    assert_eq!(result.unwrap_err(), KEPT_ON_THIS_PC);
    assert!(prompt.is_none(), "nothing may be dispatched");
    let rows: i64 = sqlx::query_scalar("SELECT count(*) FROM knowledge_requests")
        .fetch_one(&pool)
        .await
        .unwrap();
    assert_eq!(rows, 0, "the refused question is not reserved");

    for kind in [LLMProviderKind::BuiltIn, LLMProviderKind::LoopbackOllama] {
        let request = meeting_request(KEPT);
        let (result, prompt) = ask_with(
            &pool,
            &runtime,
            &request,
            route(&pool, dir.path(), kind).await,
            "Figures were discussed [K1].",
        )
        .await;
        let reply = result.unwrap();
        assert!(prompt.unwrap().contains("Confidential launch figures"));
        assert!(!reply.content.contains(LEFT_OUT));
    }
}

#[tokio::test]
async fn library_question_leaves_kept_meetings_out_of_an_external_prompt() {
    let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
    let (pool, dir) = fixture().await;
    let runtime = super::super::KnowledgeState::default();
    let owner = conversations::create_library(&pool).await.unwrap();

    // Without the switch, both meetings reach an external route and the
    // reply carries no left-out sentence.
    let request = library_request(owner.clone(), &[SHARED, KEPT], "launch");
    let (result, prompt) = ask_with(
        &pool,
        &runtime,
        &request,
        route(&pool, dir.path(), LLMProviderKind::External).await,
        "Both were discussed [K1][K2].",
    )
    .await;
    assert!(prompt.unwrap().contains("Confidential launch figures"));
    assert!(!result.unwrap().content.contains(LEFT_OUT));

    keep_for_test(&pool, KEPT).await;
    let owner = conversations::create_library(&pool).await.unwrap();
    let request = library_request(owner, &[SHARED, KEPT], "launch");
    let (result, prompt) = ask_with(
        &pool,
        &runtime,
        &request,
        route(&pool, dir.path(), LLMProviderKind::External).await,
        "The plan was approved [K1].",
    )
    .await;
    let prompt = prompt.expect("the remaining meeting is dispatched");
    assert!(prompt.contains("The launch plan was approved."));
    assert!(prompt.contains("Shared planning"));
    assert!(
        !prompt.contains("Confidential"),
        "no text, title or overview of the kept meeting"
    );
    let reply = result.unwrap();
    assert!(reply.content.ends_with(LEFT_OUT));
    assert!(reply
        .evidence_metadata
        .iter()
        .all(|row| row.title != "Confidential review"));
    let frozen = conversations::frozen_scope(&pool, &request.request_id)
        .await
        .unwrap();
    assert_eq!(frozen.meeting_ids, vec![SHARED.to_string()]);
    // A local route still sees the kept meeting, without the sentence.
    let owner = conversations::create_library(&pool).await.unwrap();
    let request = library_request(owner, &[SHARED, KEPT], "launch");
    let (result, prompt) = ask_with(
        &pool,
        &runtime,
        &request,
        route(&pool, dir.path(), LLMProviderKind::LoopbackOllama).await,
        "Both were discussed [K1][K2].",
    )
    .await;
    assert!(prompt.unwrap().contains("Confidential launch figures"));
    assert!(!result.unwrap().content.contains(LEFT_OUT));
}

#[tokio::test]
async fn a_kept_meetings_saved_overview_and_title_stay_out_of_an_external_prompt() {
    let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
    let (pool, dir) = fixture().await;
    // Large enough that the complete selection does not fit, so the kept
    // meeting (no match for the question) would be covered by its overview.
    for index in 0..400 {
        sqlx::query("INSERT INTO transcripts(id,meeting_id,transcript,timestamp,audio_start_time) VALUES (?,'shared-meeting',?,?,?)")
            .bind(format!("bulk-{index:04}"))
            .bind(format!("Budget line {index} was reviewed in detail."))
            .bind(format!("00:{index:04}"))
            .bind(index as f64)
            .execute(&pool).await.unwrap();
    }
    let runtime = super::super::KnowledgeState::default();
    let owner = conversations::create_library(&pool).await.unwrap();
    let small = |mut resolved: ResolvedText| {
        resolved.budget.context_tokens = 8192;
        resolved.budget.output_tokens = 1024;
        resolved
    };
    let request = library_request(owner.clone(), &[SHARED, KEPT], "approved");
    let (_, prompt) = ask_with(
        &pool,
        &runtime,
        &request,
        small(route(&pool, dir.path(), LLMProviderKind::BuiltIn).await),
        "Approved [K1].",
    )
    .await;
    let prompt = prompt.unwrap();
    assert!(
        prompt.contains("Confidential overview.") && prompt.contains("Confidential review"),
        "control: the overview path covers the unmatched meeting"
    );

    keep_for_test(&pool, KEPT).await;
    let request = library_request(owner, &[SHARED, KEPT], "approved");
    let (result, prompt) = ask_with(
        &pool,
        &runtime,
        &request,
        small(route(&pool, dir.path(), LLMProviderKind::External).await),
        "Approved [K1].",
    )
    .await;
    let prompt = prompt.unwrap();
    assert!(prompt.contains("The launch plan was approved."));
    assert!(!prompt.contains("Confidential"));
    assert!(result.unwrap().content.ends_with(LEFT_OUT));
}

#[tokio::test]
async fn earlier_answers_about_a_kept_meeting_are_not_sent_as_history() {
    let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
    let (pool, dir) = fixture().await;
    let runtime = super::super::KnowledgeState::default();
    let owner = conversations::create_library(&pool).await.unwrap();
    let local = || route(&pool, dir.path(), LLMProviderKind::BuiltIn);
    let request = library_request(owner.clone(), &[SHARED], "launch");
    let (result, _) = ask_with(
        &pool,
        &runtime,
        &request,
        local().await,
        "Shared answer marker [K1].",
    )
    .await;
    result.unwrap();
    let request = library_request(owner.clone(), &[SHARED, KEPT], "launch");
    let (result, _) = ask_with(
        &pool,
        &runtime,
        &request,
        local().await,
        "Kept answer marker [K2].",
    )
    .await;
    result.unwrap();

    // Control: an external route receives both earlier answers as history.
    let request = library_request(owner.clone(), &[SHARED, KEPT], "launch");
    let external = route(&pool, dir.path(), LLMProviderKind::External).await;
    let (_, prompt) = ask_with(&pool, &runtime, &request, external, "Again [K1].").await;
    let prompt = prompt.unwrap();
    assert!(prompt.contains("Shared answer marker") && prompt.contains("Kept answer marker"));

    keep_for_test(&pool, KEPT).await;
    let request = library_request(owner, &[SHARED, KEPT], "launch");
    let external = route(&pool, dir.path(), LLMProviderKind::External).await;
    let (result, prompt) = ask_with(&pool, &runtime, &request, external, "Once more [K1].").await;
    let prompt = prompt.unwrap();
    assert!(prompt.contains("Shared answer marker"));
    assert!(!prompt.contains("Kept answer marker"));
    assert!(!prompt.contains("Confidential"));
    assert!(result.unwrap().content.ends_with(LEFT_OUT));
}

#[tokio::test]
async fn a_library_of_only_kept_meetings_refuses_an_external_route() {
    let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
    let (pool, dir) = fixture().await;
    keep_for_test(&pool, KEPT).await;
    let runtime = super::super::KnowledgeState::default();
    let owner = conversations::create_library(&pool).await.unwrap();
    let request = library_request(owner, &[KEPT], "launch");
    let (result, prompt) = ask_with(
        &pool,
        &runtime,
        &request,
        route(&pool, dir.path(), LLMProviderKind::External).await,
        "unused",
    )
    .await;
    assert_eq!(result.unwrap_err(), KEPT_ON_THIS_PC);
    assert!(prompt.is_none());
}

#[tokio::test]
async fn switch_turned_on_after_reservation_stops_the_dispatch() {
    let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
    let (pool, dir) = fixture().await;
    let runtime = super::super::KnowledgeState::default();
    // One meeting: the switch is turned on after retrieval, just before dispatch.
    *runtime.answers.keep_before_dispatch.lock().unwrap() = Some(KEPT.into());
    let request = meeting_request(KEPT);
    let (result, prompt) = ask_with(
        &pool,
        &runtime,
        &request,
        route(&pool, dir.path(), LLMProviderKind::External).await,
        "unused",
    )
    .await;
    assert_eq!(result.unwrap_err(), KEPT_ON_THIS_PC);
    assert!(prompt.is_none());

    // A library question that already reserved the meeting.
    sqlx::query("DELETE FROM meeting_local_only")
        .execute(&pool)
        .await
        .unwrap();
    *runtime.answers.keep_before_dispatch.lock().unwrap() = Some(KEPT.into());
    let owner = conversations::create_library(&pool).await.unwrap();
    let request = library_request(owner, &[SHARED, KEPT], "launch");
    let (result, prompt) = ask_with(
        &pool,
        &runtime,
        &request,
        route(&pool, dir.path(), LLMProviderKind::External).await,
        "unused",
    )
    .await;
    assert_eq!(result.unwrap_err(), KEPT_ON_THIS_PC);
    assert!(prompt.is_none());

    // The same change on a local route is never a restriction.
    sqlx::query("DELETE FROM meeting_local_only")
        .execute(&pool)
        .await
        .unwrap();
    *runtime.answers.keep_before_dispatch.lock().unwrap() = Some(KEPT.into());
    let request = meeting_request(KEPT);
    let (result, prompt) = ask_with(
        &pool,
        &runtime,
        &request,
        route(&pool, dir.path(), LLMProviderKind::BuiltIn).await,
        "Figures [K1].",
    )
    .await;
    result.unwrap();
    assert!(prompt.is_some());
}

#[tokio::test]
async fn switch_turned_on_during_generation_discards_the_answer() {
    let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
    let (pool, dir) = fixture().await;
    let runtime = super::super::KnowledgeState::default();
    let owner = conversations::create_library(&pool).await.unwrap();
    let request = library_request(owner.clone(), &[SHARED, KEPT], "launch");
    let keep_pool = pool.clone();
    let result = ask_resolved(
        &pool,
        &runtime,
        &request,
        route(&pool, dir.path(), LLMProviderKind::External).await,
        &CancellationToken::new(),
        move |resolved, _, _, token| async move {
            keep_for_test(&keep_pool, KEPT).await;
            tokio::time::timeout(Duration::from_secs(5), token.cancelled())
                .await
                .expect("the source monitor cancels the provider call");
            Ok(ConfiguredTextReply {
                text: "Late answer [K1].".into(),
                provider: llm_client::canonical_provider(&resolved.provider).into(),
                model: resolved.model,
            })
        },
    )
    .await;
    assert!(result.is_err());
    assert!(conversations::history(&pool, &owner)
        .await
        .unwrap()
        .iter()
        .all(|row| row.role != "assistant"));
}

#[tokio::test]
async fn an_unreadable_switch_sends_nothing_to_an_external_route() {
    let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
    let (pool, dir) = fixture().await;
    sqlx::query("DROP TABLE meeting_local_only")
        .execute(&pool)
        .await
        .unwrap();
    let runtime = super::super::KnowledgeState::default();
    let owner = conversations::create_library(&pool).await.unwrap();
    for request in [
        meeting_request(SHARED),
        library_request(owner, &[SHARED, KEPT], "launch"),
    ] {
        let (result, prompt) = ask_with(
            &pool,
            &runtime,
            &request,
            route(&pool, dir.path(), LLMProviderKind::External).await,
            "unused",
        )
        .await;
        assert!(result
            .unwrap_err()
            .starts_with("Could not check Keep on this PC"));
        assert!(prompt.is_none());
    }
    // A local route does not depend on the switch.
    let (result, prompt) = ask_with(
        &pool,
        &runtime,
        &meeting_request(SHARED),
        route(&pool, dir.path(), LLMProviderKind::BuiltIn).await,
        "Approved [K1].",
    )
    .await;
    result.unwrap();
    assert!(prompt.is_some());
}

#[tokio::test]
async fn personal_excerpts_from_a_kept_meeting_are_refused_for_an_external_route() {
    let _serial = crate::audio::inference::GLOBAL_JOB_TEST_LOCK.lock().await;
    let (pool, _dir) = fixture().await;
    sqlx::raw_sql(
        "INSERT INTO meeting_bookmarks(id,meeting_id,seconds,label) VALUES
         ('kept-marker','kept-meeting',1,'Fixture marker kept'),
         ('shared-marker','shared-meeting',1,'Fixture marker shared');",
    )
    .execute(&pool)
    .await
    .unwrap();
    let hits = store::saved_search::search(&pool, "fixture marker".into(), None, false)
        .await
        .unwrap()
        .hits;
    let reference = |id: &str| {
        hits.iter()
            .find(|hit| hit.reference.id == id)
            .unwrap()
            .reference
            .clone()
    };
    let owner = conversations::create_library(&pool).await.unwrap();
    let request = library_request(owner, &[SHARED, KEPT], "launch");
    let refs = vec![reference("kept-marker")];
    keep_for_test(&pool, KEPT).await;
    assert_eq!(
        super::super::note_review::resolve(&pool, &request, &refs, false)
            .await
            .err()
            .as_deref(),
        Some(KEPT_ON_THIS_PC)
    );
    assert!(
        super::super::note_review::resolve(&pool, &request, &refs, true)
            .await
            .is_ok()
    );
    assert!(super::super::note_review::resolve(
        &pool,
        &request,
        &[reference("shared-marker")],
        false
    )
    .await
    .is_ok());
    sqlx::query("DROP TABLE meeting_local_only")
        .execute(&pool)
        .await
        .unwrap();
    assert!(super::super::note_review::resolve(
        &pool,
        &request,
        &[reference("shared-marker")],
        false
    )
    .await
    .is_err());
}

#[tokio::test]
async fn a_reference_attached_only_to_kept_meetings_is_refused_for_an_external_route() {
    let (pool, document) = super::super::document_context::tests::fixture().await;
    keep_for_test(&pool, "aster").await;
    let owner = conversations::create_library(&pool).await.unwrap();
    let mut request = library_request(owner, &["aster", "birch"], "supplier");
    request.search.document_ids = vec![document];
    // The provider name only selects reference consent here; the route
    // decision is the explicit flag.
    let refused = conversations::reserve_cancellable(
        &pool,
        &request,
        "builtin-ai",
        "qwen3.5:4b",
        false,
        &CancellationToken::new(),
    )
    .await;
    assert_eq!(refused.unwrap_err(), conversations::KEPT_REFERENCE);
    assert!(conversations::reserve_cancellable(
        &pool,
        &request,
        "builtin-ai",
        "qwen3.5:4b",
        true,
        &CancellationToken::new()
    )
    .await
    .unwrap()
    .is_none());
}
