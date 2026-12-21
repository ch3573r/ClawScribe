# Meeting Intelligence Implementation Plan

> **For agentic workers:** Use `executing-plans` for sequential implementation,
> or `subagent-driven-development` when the user selects delegation. Read the
> design and repository instructions before starting each phase. Checkboxes
> track implementation work, not capabilities already delivered.

**Goal:** Add semantic meeting search, reference-document context, and manual
live assistance without compromising recording or local data control.

**Delivery split:** The first preview delivers meeting memory only (Phase 1,
Tasks 1–4). Reference documents (Tasks 5–6) are now implemented in source for
the next preview. The live assistance backend and manual panel (Tasks 7–8) are
implemented in source; installed and comparable two-hour enabled/disabled
recording acceptance remain pending. Automated frontend
and canonical-navigation checks remain mandatory. Installed offline,
provider-failure, focus, citation-click and playback acceptance is explicitly
pending until an isolated native desktop test is available, following the
[optional device checks](windows-release.md#optional-real-device-checks).

**Architecture:** One Rust knowledge subsystem owns source revisions, local
embeddings, hybrid retrieval, evidence, and request identities. It uses the
existing SQLite database, Tauri commands/events, model downloads, and summary
providers. Deliver search, documents, and live assistance as separate phases.

**Tech stack:** Existing Rust/Tauri 2, SQLx/SQLite, ONNX Runtime through
`ort = 2.0.0-rc.10`, React/Next.js/TypeScript, and pnpm. Add a tokenizer and
document parsers only through the compatibility tasks below.

**Spec:** [Meeting Intelligence Design](meeting-intelligence-design.md).

## Global constraints

- Windows is the supported release target. Keep the Tauri application runtime.
- Recording remains the highest-priority workload; inference runs on blocking workers.
- Local embeddings are opt-in; cloud embeddings are outside the initial scope.
- Semantic chunk bodies are at most 320 model tokens with 48-token overlap; keyword-only windows are at most 2,048 UTF-8 bytes with at most 128-byte overlap. Query limit is 1,024 UTF-8 bytes.
- Retrieval uses 64 candidates per channel, reciprocal rank fusion constant 60, and at most 12 passages.
- One embedding input at a time, at most two inference threads, a 32-entry coalesced notification queue, and 60-second idle unload.
- Reference limits: 25 MiB input, 2 MiB extracted text, 500 PDF pages, 10-second extraction, 512 MiB child memory, 32 MiB DOCX decompression, and 5 MiB per XML entry.
- Live context is a fixed window of up to 10 minutes with no setting (this plan once called it a default; the shipped build does not offer another value); one request in flight; request deadline is 30 seconds.
- Preserve current histories, summary-source identifiers, provider isolation, credential storage, and backup restore compatibility.
- Add migrations; never edit shipped migrations. Commit neither models nor private runtime data.
- Run CI, builds, and native Windows diagnostics only on the trusted runner configured by `CLAWSCRIBE_BUILD_RUNNER`.
- Every implementation commit runs `node scripts/verify-public-repo-safety.mjs` first.
- Version bumps, tags, publishing, and releases require a separate release request.

## Review focus

1. A transcript correction or deletion during indexing must exclude the older generation immediately. Task 2 owns this test.
2. A retry or late provider completion must produce exactly one assistant reply for its owner/request. Task 3 owns this test.
3. A source removed during an answer must not be sent from a queued snapshot or persisted as a current citation. Task 3 owns this test.
4. A renamed extension, oversized DOCX entry, scanned PDF, or stuck parser must fail without publishing an attachment. Task 5 owns these tests.
5. Stop, route changes, and a second recording must not expose an earlier live reply or delay capture finalization. Task 7 owns these tests.

## Existing integration points

| Existing file | Role in the change |
| --- | --- |
| `frontend/src-tauri/src/summary/chat_commands.rs` | Existing meeting chat, history compatibility, question validation. |
| `frontend/src-tauri/src/summary/chat_context.rs` | Current lexical selection; retain as the small-meeting fallback. |
| `frontend/src-tauri/src/summary/llm_client.rs` | Shared provider resolution; add cancellation without duplicating credentials or routing. |
| `frontend/src-tauri/src/summary/context_budget.rs` | Provider input/output budgets. |
| `frontend/src-tauri/src/summary/sources.rs` | Existing source-tag/fingerprint conventions; preserve saved summary links. |
| `frontend/src-tauri/src/database/repositories/transcript.rs` | Existing archive keyword search and saved transcript writes. |
| `frontend/src-tauri/src/database/transcript_edits.rs` | Correction, replacement, undo, restore. |
| `frontend/src-tauri/src/database/repositories/meeting.rs` | Transactional meeting deletion. |
| `frontend/src-tauri/src/library/backup.rs` | Authoritative backup tables and file manifests. |
| `frontend/src-tauri/src/audio/inference.rs` | Job/native permit lifetime and recording preemption. |
| `frontend/src-tauri/src/audio/recording_commands.rs` | Backend transcript snapshots and recording lifecycle. |
| `frontend/src-tauri/src/model_download.rs` | Resumable transfers and cancellation reservations. |
| `frontend/src/app/meetings/page.tsx` | Archive search and project scope. |
| `frontend/src/components/MeetingDetails/MeetingChat.tsx` | Meeting conversation UI. |
| `frontend/src/components/MeetingDetails/SummarySources.tsx` | Source preview/reveal/play behavior. |
| `frontend/src/contexts/RecordingStateContext.tsx` and `TranscriptContext.tsx` | Authoritative frontend state and subscriptions. |

All new paths below are proposed files. Existing integration paths are the
current implementation, not renamed placeholders.

## Phase 1 Meeting knowledge

### Task 1 Local embedding runtime and recording priority

**Files:** Create `frontend/src-tauri/src/knowledge/{mod.rs,model.rs,embedding.rs,scheduler.rs,types.rs}`
and `embedding-model-pins.json`; modify `frontend/src-tauri/Cargo.toml`,
`Cargo.lock`, `frontend/src-tauri/src/lib.rs`, and `audio/inference.rs`.
Tests live in the new modules; add public synthetic fixtures under
`frontend/src-tauri/tests/fixtures/knowledge/`.

**Interfaces:**

```rust
enum EmbeddingPurpose { Query, Passage }
struct EmbeddingSpace { id: String, dimensions: usize }
trait EmbeddingBackend {
    fn space(&self) -> EmbeddingSpace;
    fn embed(&mut self, text: &str, purpose: EmbeddingPurpose)
        -> Result<Vec<f32>, KnowledgeError>;
}
// KnowledgeError categories include disabled, model unavailable, busy,
// cancelled, invalid input, extraction failure, storage, and provider failure.
```

`KnowledgeState` owns the cancellation registry and scheduler; existing
`AppState` continues to own the database. The scheduler acquires the existing
job/native permits for embeddings and releases the native permit only inside
the completed blocking call. Extend recording preemption to cancel indexing
before trying to claim its job; preserve local-summary preemption behavior.

- [x] Add tests `rejects_bad_dimensions_and_nonfinite_vectors`, `query_and_passage_prefixes`, `cancel_retains_native_permit`, and `recording_preempts_indexing`. Assert 384 finite normalized values, the correct prefix, and no overlap between native calls.
- [x] Run `cargo test -p clawscribe --lib knowledge::`; the new behavior tests must fail before implementation.
- [x] Implement CPU inference, masked mean pooling, normalization, two-thread configuration, one-input batches, idle unload, and the bounded/coalesced scheduler. Validate disabled graph optimization/prepacking on the unchanged float32 artifact before accepting the revised loading policy.
- [x] Pin the candidate model revision from the design, required files and actual SHA-256 values. Reuse `model_download.rs`; add a Rust tokenizer dependency with an exact tested version and compatible license/MSRV. Preserve the existing ORT version.
- [x] On the designated runner, compare embeddings with independently generated model-card reference outputs. Measure warm single-input completion, model memory, and start-recording preemption. Require a native input/preemption bound of two seconds and incremental worker memory no greater than 1 GiB.
- [x] If the baseline misses these bounds, stop Phase 1 implementation and revise the model artifact/scheduling design with measured results. Do not silently select an unsupported quantized export.
- [x] Run targeted tests, `cargo fmt --all -- --check`, `cargo check -p clawscribe --features windows-gpu`, and the safety scan; commit `feat: add local knowledge embedding runtime`.

### Task 2 Source generations, chunking, and hybrid search

**Files:** Create `knowledge/{store.rs,chunking.rs,indexer.rs,retrieval.rs}`
and `frontend/src-tauri/migrations/20261007000000_knowledge_index.sql`.
Extend `knowledge/types.rs` for the shared evidence DTOs below.
Modify database initialization only where needed to start the worker after
migrations; register commands in `lib.rs`. Validate that this migration ID is
unused before creating it.

**Interfaces:**

```rust
enum KnowledgeScope {
    Meeting { meeting_id: String },
    Library { filter: MeetingFilter },
    Live { session_id: String },
}
struct MeetingFilter {
    all_meetings: bool, meeting_ids: Vec<String>, tags: Vec<String>,
    tag_mode: TagMatch, untagged: bool,
    from: Option<String>, to: Option<String>,
}
enum TagMatch { Any, All }
struct SearchRequest { scope: KnowledgeScope, query: String,
    document_ids: Vec<String>, mode: SearchMode }
enum SearchMode { Keyword, Hybrid }
struct EvidenceRef { source_id: String, source_revision: i64,
    chunk_id: String, fingerprint: String, locator: EvidenceLocator }
enum EvidenceLocator {
    Transcript { meeting_id: String, transcript_ids: Vec<String>,
        spans: Vec<TextSpan>, start_seconds: Option<f64> },
    Document { document_id: String, page: Option<u32>, paragraph: u32 },
    Live { session_id: String, sequence_ids: Vec<u64> },
}
struct TextSpan { transcript_id: String, start_byte: usize, end_byte: usize }
async fn retrieve(pool: &SqlitePool, runtime: &KnowledgeState,
    request: &SearchRequest) -> Result<SearchResponse, KnowledgeError>;
```

`SearchResponse` contains passages, actual retrieval mode, and index status.
Each passage contains `EvidenceRef`, display metadata, text, and rank;
define `EvidenceRef` in this task so Task 3 can implement its resolver.
Each speaker/title/date display string is limited to 1,024 UTF-8 bytes on a
character boundary, with `metadata_truncated: bool` marking any incomplete
display metadata. Hash full canonical metadata without truncation. Task 3
must label incomplete metadata in prompts and avoid treating clipped names or
dates as complete facts; Task 4 must show the indication in source previews.
Keep scope checks in the backend and use
the existing tag semantics. Live is rejected until Task 7 supplies its source.

- [x] Write clean/upgrade database tests and retrieval tests: `edited_source_cannot_publish_old_generation`, `delete_cascades_index`, `restore_requeues_index`, `tag_scope_applies_before_ranking`, `hybrid_preserves_identifier_hits`, `unicode_chunk_spans_roundtrip`, and `model_space_change_requires_reindex`.
- [x] Pin assertions: 320-token maximum, 48-token overlap, vector pages of at most 512 rows, 64 candidates per channel, and at most 12 final passages. Verify sources outside the selected meetings/tags never appear.
- [x] Keep tokenizer-free lexical windows separate from model chunks: 2,048-byte maximum, at most 128-byte overlap, exact canonical UTF-8 spans. Never estimate model-token counts or require a tokenizer download for keyword readiness. Fuse only actual matching evidence identities, preserve identifier hits, and resolve citations without a foreign key to derived chunks.
- [x] Run the new tests and confirm the absent behavior fails.
- [x] Add the source/chunk/vector/job tables and FTS5 table. Test FTS5 availability in the supported bundled SQLite runtime. Add transcript mutation triggers and source deletion cascades in the new migration.
- [x] Implement streaming chunk construction with transcript IDs/byte spans, durable coalesced jobs, three-attempt retry limit, and conditional generation publication. Restarted jobs remain recoverable.
- [x] Implement quoted/sanitized lexical queries and normalized cosine search with a bounded heap; combine ranks using constant 60. Return keyword-only status when semantic work cannot run.
- [x] Index current speaker labels in a separate lexical field while preserving body-only semantic embeddings. Test Unicode label edits, old-name invalidation, and real canonical evidence for speaker-only hits.
- [x] When multiple currently indexed sources are eligible, select at most three semantic candidates per source within the global 64 budget; a sole source keeps all 64. Keep lexical identifiers, distinct dates/spans, and RRF 60 unchanged. Test single-source budgets and multi-source starvation without merging or deleting stored evidence.
- [x] Register `knowledge_search`, `knowledge_index_status`, `knowledge_reindex`, `knowledge_cancel_index`, and model enable/download/status commands. Commands never accept a client-provided SQL filter or embedding-space identity.
- [x] Require explicit `all_meetings` for unconstrained library scope; freeze allowed meeting IDs for an answer and recheck metadata/tag membership before dispatch and persistence. Start exactly one worker for the current pool across normal and first-run database initialization.
- [x] Run targeted tests and the 10,000-passage/30-question English-German acceptance corpus on the designated runner: at least 27 expected top-five hits and warm p95 no greater than two seconds. Commit after Rust checks and the safety scan: `feat: add hybrid meeting retrieval`.

### Task 3 Evidence, answer requests, and conversation persistence

**Files:** Create `knowledge/{evidence.rs,answers.rs,conversations.rs,commands.rs}`
and `frontend/src-tauri/migrations/20261007000001_knowledge_conversations.sql`.
Modify `summary/llm_client.rs`, `summary/chat_commands.rs`, `lib.rs`,
`database/repositories/meeting.rs`, and `library/backup.rs` as needed.

**Interfaces:**

```rust
// Consumes SearchRequest and EvidenceRef from Task 2.
enum ConversationOwner { Meeting(String), Library(String), Live(String) }
struct AskRequest { request_id: String, owner: ConversationOwner,
    search: SearchRequest }
struct AssistantReply { request_id: String, message_id: String,
    content: String, evidence: Vec<EvidenceRef>, retrieval_mode: SearchMode,
    provider: String, model: String }
struct ConfiguredTextReply { text: String, provider: String, model: String }
```

`knowledge_ask(request) -> AssistantReply`, `knowledge_cancel_request(request_id)`,
`knowledge_history(owner)`, and `knowledge_resolve_evidence(reference)` are the
frontend boundary. Resolve configured provider/model server-side at request
start; do not accept credentials from these commands. Live owners remain
in-memory when enabled in Task 7.

Use one absolute saved-answer budget across setup, queueing, retries, and reads:
HTTP 300 seconds or compatible configuration; Codex configured duration/default
600 seconds with its existing 30-second minimum; Built-in AI 900 seconds. Cleanup
has a separate overall five-second allowance. Surface cleanup failures and retain
native/process ownership until actual exit/reaping or explicit quarantine; an
expired deadline must not release active inference admission. Test with injected
short durations. Task 7 retains its separate 30-second live deadline.

- [x] Write tests `duplicate_request_returns_same_reply`, `unknown_tag_has_no_link`, `changed_passage_resolves_stale`, `deleted_source_aborts_queued_dispatch`, `deleted_source_discards_completed_answer`, `cancelled_request_cannot_commit`, `prompt_injection_stays_inside_evidence`, and `changed_decision_retains_dates_and_both_sources`.
- [x] Assert one assistant message per owner/request, zero navigable links for invented tags, no provider dispatch after detected source deletion, and an insufficient-evidence answer for unsupported questions. Run tests and observe failure before implementation.
- [x] Implement backend-owned `[K1]` maps and fingerprint resolution. Preserve saved summary-source links. Recheck source revisions immediately before dispatch and transactionally before persisting a reply; redact invalidated dependent conversation turns on source deletion.
- [x] Add request/message tables with a unique owner/request identity and normalized evidence associations. Existing `ai_chat_messages` remain readable; merge legacy history for a meeting deterministically while writing new knowledge turns only once.
- [x] Add durable library owner rows, globally unique request UUIDs, immutable input fingerprints, and create/list/clear lifecycle commands. Clear cancels pending work and removes legacy/new history together. Normalize dependencies inherited from any history sent to the provider; source deletion redacts dependent turns before association cascades.
- [x] Constrain inherited prompt history to the current frozen scope as well as its evidence dependencies. Omit out-of-scope or unverifiable prior turns after a project/date/document selection changes; add a filter-change regression while preserving readable saved history.
- [x] Add `generate_configured_text_cancellable` beside the current helper with the existing app/state/provider/model/system/user inputs plus `&CancellationToken`, returning `Result<ConfiguredTextReply, String>`. Keep the existing helper as a compatibility wrapper returning only text. Report the actual resolved provider/model and propagate cancellation/deadlines through every existing provider, including bundled Codex, without creating a second credential path.
- [x] Build bounded prompts using `summary/context_budget.rs`, meeting titles/dates, distinct transcript/document sections, and only selected evidence. A latest-decision question must retain conflicting dated evidence and qualify incomplete retrieval. Persist user turns before generation; failed requests keep a retryable status and their request identity.
- [x] Extend version-1 backup optional tables for authoritative knowledge conversations and exclude derived indexes; restore requeues sources. Add round-trip tests with pre-feature archives.
- [x] Import owner/request/message/evidence tables in dependency order using table-specific validation instead of the existing generic `meeting_id` assumption. Test library-only histories, mixed restored/skipped sources, thread-ID collisions, interrupted requests, and stale canonical references without restored chunk rows.
- [x] On the designated runner, review the design's 12-case synthetic answer set with the configured provider/model: supported facts, absent evidence, changed decisions, project collisions, and short German responses. Require correct source navigation and no unsupported claims; record sanitized outcome metadata only.
- [x] Run relevant `knowledge::`, summary-provider cancellation/reconciliation tests, Rust checks, and the safety scan; commit `feat: add cited knowledge conversations`.

### Task 4 Archive search and scope UI

**Files:** Create `frontend/src/{types/knowledge.ts,services/knowledgeService.ts,hooks/useKnowledgeSearch.ts,lib/knowledge-state.ts}`,
`components/Knowledge/{SearchResults.tsx,KnowledgeChat.tsx,EvidencePreview.tsx}`,
and `components/KnowledgeSettings.tsx`. Modify `app/meetings/page.tsx`,
`app/_components/SettingsModal.tsx`, and `components/MeetingDetails/MeetingChat.tsx`.
Add `frontend/tests/lib/knowledge-state.test.mjs` and `knowledge-scope.test.mjs`.

**Interfaces:** TypeScript mirrors Task 2/3 DTOs. `knowledgeService` is the only
invoke wrapper. `useKnowledgeSearch` owns request sequence, loading state,
actual retrieval mode, and scope; components render that state. Expose index
progress, Pause/Retry/Rebuild, and model download in Settings.

- [x] Add helper tests `old_query_cannot_replace_new_results`, `meeting_navigation_discards_late_reply`, `scope_and_project_filter_stay_synchronized`, and `repeated_submit_reuses_request_id`. Assert only the newest response is visible and a single request is sent while pending.
- [x] Run `pnpm run test` from `frontend` and confirm the new assertions fail before implementation.
- [x] Add Keyword/Semantic search modes, selected-meeting/project scope, ranked passages, and an Ask about these meetings action. Keep keyword mode usable before model download.
- [x] Add citation previews with transcript reveal/playback navigation and stale/missing-source messages. Preserve existing meeting history and default scope. Show the configured answer provider and the actual retrieval mode.
- [x] Implement cancellation, empty/error states, accessible focus/keyboard behavior, dark/light/accent styling, and narrow-layout behavior using existing shared components.
- [x] Run `pnpm run typecheck`, `pnpm run test`, and `pnpm run build` on the designated runner. Update `README.md`, `docs/architecture.md`, and `docs/local-library.md` to describe only delivered behavior.
- [ ] Complete installed-app offline retrieval, provider-failure recovery, citation navigation/playback, focus, and actual theme/narrow-layout smoke on the designated runner. These checks remain pending for the explicitly labeled preview; automated checks do not establish installed acceptance.
- [x] Run the safety scan and commit `feat: add meeting knowledge interface`.

**Phase 1 gate:** Search and cited library questions work independently of
documents/live assistance. Pass fresh/upgrade database, mutation, deletion,
backup, resource-preemption, offline, and English/German acceptance cases before
starting Phase 2.

## Phase 2 Reference documents

### Task 5 Bounded document extraction and attachment persistence

**Files:** Create `knowledge/documents/{mod.rs,extract.rs,import.rs,store.rs}`
and `frontend/src-tauri/migrations/20261008000001_knowledge_documents.sql`.
Modify `frontend/src-tauri/src/main.rs` for an early extraction-worker mode,
`Cargo.toml`/`Cargo.lock` for tested parser dependencies and Windows Job Object
APIs, and `knowledge/commands.rs` for document commands.

**Interfaces:**

```rust
struct DocumentBlock { page: Option<u32>, paragraph: u32, text: String }
struct ExtractedDocument { format: DocumentFormat, blocks: Vec<DocumentBlock> }
enum DocumentFormat { Pdf, Docx, Text, Markdown }
async fn import_document(pool: &SqlitePool, runtime: &KnowledgeState,
    meeting_id: &str, selected_path: &Path,
    cancel: CancellationToken) -> Result<DocumentAttachment, KnowledgeError>;
```

`DocumentAttachment` exposes ID, display name, format, size, hash, extraction
status, and indexing status; it never exposes an original filesystem path.
Commands: `knowledge_import_document`, `knowledge_list_documents`,
`knowledge_remove_attachment`, `knowledge_delete_document`, and
`knowledge_get_document_blocks`. Read blocks by document ID and anchor with
backend ownership checks.

- [x] Add public synthetic PDF/DOCX/TXT/Markdown fixtures and tests `format_mismatch_rejected`, `scanned_pdf_reports_no_text`, `encrypted_pdf_reports_unsupported`, `zip_expansion_limit`, `xml_external_relationship_ignored`, `invalid_utf8_rejected`, `cancelled_import_not_published`, and `shared_document_survives_detach`.
- [x] Assert every exact file/text/page/decompression limit from the design. Use a deliberately stalled test child to assert timeout/cancellation kills and reaps it and leaves no published attachment. Run and verify failure first.
- [x] Select and pin a Rust PDF extractor and `quick-xml` plus the existing ZIP implementation after Windows, Rust compatibility, and license checks. Extract actual PDF pages and DOCX paragraphs; do not use a whole-file PDF string with invented page numbers.
- [x] Implement the early child mode before Tauri single-instance/plugin initialization. Parent validates and copies inputs, applies the hidden-process/512 MiB Job Object boundary, bounds IPC output to 2 MiB, and terminates the child after 10 seconds.
- [x] Add document metadata, blocks, and meeting-attachment relations. Publish all database rows only after extraction succeeds; queue indexing through Task 2. Removing a relation preserves content attached elsewhere; explicit document deletion invalidates its evidence and dependent turns.
- [x] Run targeted Rust/parser tests and native cancellation/limit smoke on the designated runner, Rust checks, and the safety scan; commit `feat: add local reference document ingestion`.

### Task 6 Document selection, evidence UI, and portable archives

**Files:** Create `frontend/src/components/MeetingDetails/ReferenceDocuments.tsx`
and `frontend/tests/lib/knowledge-documents.test.mjs`; modify knowledge types,
service, chat, evidence preview, meeting detail composition, Rust retrieval,
answer scope validation, `library/backup.rs`, and the focused documentation.

**Interfaces:** Task 5 supplies attachment IDs and document blocks; Task 2
accepts selected IDs; Task 3 resolves their citations. Add owner-specific
context-sharing settings rather than a new provider credential/configuration.

- [x] Add tests `unselected_document_not_retrieved`, `foreign_attachment_rejected`, `external_context_requires_enablement`, `replacement_marks_citation_stale`, `backup_v2_document_roundtrip`, and `restore_v1_without_documents`. Assert no provider receives a reference excerpt before the owner enables sharing.
- [x] Run failing Rust and frontend helper tests, then add Attach/Preview/Select/Detach/Retry controls and page/paragraph citation previews. Keep errors and actual indexed status visible.
- [x] Extend hybrid retrieval to documents after backend attachment-scope validation. Label transcript evidence separately from reference material in prompts and UI.
- [x] Add version-2 archive attachment-file metadata and safe relative storage references. Preserve version-1 restore, validate hashes/IDs, restore blocks and originals transactionally, and rebuild derived indexes. Never include model files or credentials.
- [x] Verify offline use, mixed meeting/document answers, malicious document text, replacement/detach behavior, and portable restoration on the designated runner. Run Rust checks and frontend typecheck/tests/build.
- [x] Update user/architecture/library/backup documentation, run the safety scan, and commit `feat: add reference document context and backup`.

- [ ] Complete installed document controls, actual-provider answers/citations, offline/restore workflows and theme/focus/narrow-layout acceptance before stable promotion. Automated synthetic prompt/privacy/archive checks do not establish installed acceptance.

**Phase 2 gate:** Local extraction, explicitly selected context, real anchors,
external-sharing controls, and old/new archive restoration all pass before
starting Phase 3.

## Phase 3 Manual live assistance

### Task 7 Backend live-session requests and cancellation

**Files:** Create `knowledge/{live.rs,live_context.rs}`; modify
`audio/recording_manager.rs`, `audio/recording_commands.rs`, knowledge commands,
answer orchestration, and `lib.rs`. Tests live in `knowledge/live.rs` and
existing recording command test modules.

**Interfaces:**

```rust
struct LiveSnapshot { session_id: String, finalized_through_seconds: f64,
    segments: Vec<LiveEvidenceSegment>, transcription_incomplete: bool }
struct LiveEvidenceSegment { sequence_id: u64, text: String,
    start_seconds: Option<f64>, end_seconds: Option<f64> }
// knowledge_live_snapshot() -> LiveSnapshot
// knowledge_ask(AskRequest with Live owner/scope) -> AssistantReply
```

Assign a new UUID at recording start; clear it at stop. Read finalized segments
from the backend recording manager, never a UI-submitted transcript. Do not
embed live text or add a second capture/transcription pipeline.

- [x] Add tests `partial_segments_excluded`, `context_uses_last_ten_minutes`, `audio_only_has_no_live_context`, `local_builtin_rejected_during_capture`, `old_session_reply_discarded`, `stop_does_not_wait_for_provider`, and `pending_index_cannot_delay_stop`.
- [x] Assert a new session UUID on each recording, one request in flight, a 30-second request deadline, and no persisted live history after stop. Fake a never-ending provider to prove stop only signals cancellation and never awaits its completion. Run and observe failures.
- [x] Implement snapshot scoping, current-session validation, bounded lexical live retrieval, and optional explicitly selected saved references. Report the latest finalized time and incomplete-transcription status in replies.
- [x] Require independent remembered live text-sharing enablement, off by default, before external provider dispatch. Document permission remains separate for each Live owner. Built-in AI offers a post-recording action rather than bypassing the job gate. Pause document extraction and index/model work when capture starts.
- [x] Invalidate session/request tokens on stop and recheck them before delivery. Retain native inference permits until calls finish; never make recording finalization depend on assistance completion.
- [x] Run recording stop/start, job arbitration, provider cancellation/reconciliation, and knowledge tests plus Rust checks and the safety scan; commit `feat: add recording-scoped live assistance`. Designated-runner validation passed 895 native library tests and 172 knowledge tests; this does not establish physical recording/performance acceptance.

### Task 8 Live panel and recording acceptance

**Files:** Create `frontend/src/{components/LiveAssistancePanel.tsx,contexts/LiveAssistanceContext.tsx,hooks/useLiveAssistance.ts,lib/live-assistance-state.ts}`
and `frontend/tests/lib/live-assistance-state.test.mjs`. Modify Home route
composition, settings, knowledge service/types, and existing shared context
integration only where needed.

**Interfaces:** One provider/context owns live requests across route/panel
changes. Use Task 7 session IDs and snapshot/reply DTOs; reuse existing
recording/transcript context state and cleanup patterns.

- [x] Add tests `route_change_does_not_duplicate_listener`, `stop_clears_live_messages`, `second_session_cannot_receive_first_reply`, `repeated_action_sends_once`, and `backlog_timestamp_stays_visible`. Run the new tests and confirm failure before implementation. The designated runner observed fifteen owner-contract failures before implementation, then five panel/provider/first-Stop failures before UI wiring; existing tests passed.
- [x] Add a collapsible panel with Ask, Summarize (labelled "Summarize so far" in this historical plan, now "Summarize the last 10 minutes"), List open questions, Cancel, selected references, provider, and finalized-transcript time. Make live sharing opt-in and distinguish provider/resource errors from recording health.
- [x] Add unavailable states for audio-only mode and Built-in AI while recording. Keep focus, keyboard, dark/light/accent, and narrow-layout behavior consistent with existing recording controls. Installed visual and keyboard acceptance remains pending.
- [x] Run frontend typecheck/tests/build and relevant Rust tests on the designated runner. Automated regressions exercise provider failure, cancellation, navigation, repeated Stop and a second recording; installed acceptance remains pending.
- [ ] Perform a release-like two-hour dual-source smoke with features enabled and a comparable disabled baseline. Record engine/model/language/backend, memory trend, transcription elapsed time/backlog, search/answer times, stop timing, saved audio playback, and second-start behavior. Accept only if assistance creates no capture gaps/unbounded memory and Stop never waits on its backlog.
- [x] Update `README.md`, architecture/meeting-quality documentation and the acceptance checklist with delivered behavior and disclosed limitations. Run the safety scan; commit `feat: add manual live assistance panel`. No measured two-hour performance result is claimed.

## Implementation and release boundaries

Recommended execution is sequential, one task and validation cycle at a time.
Phase 1 must clear its resource gate before document or live work starts.
Finish each phase with an independent behavior review; interfaces and recording
lifecycle need particular attention.

Use the smallest relevant tests while iterating. Before each Rust commit, run
format checks, compilation, and targeted tests; before UI commits, also run
frontend typecheck/tests/build. Keep native diagnostics and installer checks on
the designated trusted runner. Run the public-repository safety scanner before
every commit and preserve a clean worktree.

This plan does not schedule a release or version change. A separately requested
release must follow `docs/windows-release.md`, including the metadata-only
release commit, `-CheckOnly`, and updater acceptance. Capture testing is optional.
