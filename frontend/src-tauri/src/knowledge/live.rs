//! Recording-scoped, ephemeral assistance; saved conversations are independent.
use super::{live_notes, types::*};
use crate::audio::transcription::TranscriptUpdate;
use crate::summary::llm_client::ConfiguredTextReply;
use std::{
    collections::{BTreeMap, VecDeque},
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio_util::sync::CancellationToken;

/// Native lifecycle order; decimal strings preserve all u64 bits in JavaScript.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct RecordingGeneration(u64);
impl serde::Serialize for RecordingGeneration {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        serializer.serialize_str(&self.0.to_string())
    }
}
impl<'de> serde::Deserialize<'de> for RecordingGeneration {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        let decimal = <String as serde::Deserialize>::deserialize(deserializer)?;
        let value = decimal
            .parse::<u64>()
            .map_err(|_| serde::de::Error::custom("Invalid recording generation"))?;
        if value == 0 || decimal != value.to_string() {
            return Err(serde::de::Error::custom("Invalid recording generation"));
        }
        Ok(Self(value))
    }
}
#[derive(Debug, Clone, serde::Serialize)]
pub struct RecordingIdentity {
    pub session_id: String,
    pub recording_generation: RecordingGeneration,
}

#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LiveEvidenceSegment {
    pub sequence_id: u64,
    pub text: String,
    pub start_seconds: Option<f64>,
    pub end_seconds: Option<f64>,
}
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LiveSnapshot {
    pub session_id: String,
    pub recording_generation: RecordingGeneration,
    pub finalized_through_seconds: f64,
    pub segments: Vec<LiveEvidenceSegment>,
    pub transcription_incomplete: bool,
    pub transcription_available: bool,
}
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct LiveReplyContext {
    pub session_id: String,
    pub finalized_through_seconds: f64,
    pub transcription_incomplete: bool,
}
#[derive(Default, Debug)]
pub struct LiveState {
    inner: Mutex<Inner>,
    consent_io: tokio::sync::Mutex<()>,
}
#[derive(Default, Debug)]
struct Inner {
    session: Option<Session>,
    // The app owns one LiveState for its process lifetime. Stop and failed
    // startup never reset this counter or retain a growing identity history.
    last_generation: u64,
    sharing: bool,
    consent_revision: u64,
    consent_pending: bool,
    consent_failed: bool,
    early_cancellations: VecDeque<String>,
}
#[derive(Debug)]
struct Session {
    id: String,
    generation: RecordingGeneration,
    transcribes: bool,
    finalized_through: f64,
    segments: BTreeMap<u64, LiveEvidenceSegment>,
    bytes: usize,
    incomplete: bool,
    document_sharing: bool,
    request: Option<(String, CancellationToken)>,
    history: VecDeque<HistoryMessage>,
    note_candidates: VecDeque<live_notes::NoteCandidate>,
}
const CONTEXT_SECONDS: f64 = 600.;
const MAX_SEGMENTS: usize = 1024;
const MAX_CONTEXT_BYTES: usize = 256 * 1024;
const MAX_HISTORY_BYTES: usize = 64 * 1024;
const MAX_NOTE_CANDIDATES: usize = 32;
#[derive(Debug)]
pub struct LiveLease {
    pub session_id: String,
    pub request_id: String,
    pub token: CancellationToken,
    pub deadline: tokio::time::Instant,
    provider: String,
    state: Arc<LiveState>,
    pub(crate) snapshot: Option<LiveSnapshot>,
    /// Set by the app core from the resolved route. A lease without it sends nothing.
    pub(crate) route: Option<LiveRoute>,
}
/// Keep on this PC for one live request: whether the resolved route stays on
/// this PC, and the running recording's ID, which carries the switch.
#[derive(Clone, Debug)]
pub(crate) struct LiveRoute {
    pub(crate) stays_on_this_pc: bool,
    pub(crate) recording_id: Option<String>,
}
/// A route that leaves this PC sends nothing for a kept recording or a kept
/// saved reference. Fails closed when the route or the switch is unknown.
async fn may_leave(
    pool: &sqlx::SqlitePool,
    route: Option<&LiveRoute>,
    saved: Option<&super::retrieval::FrozenScope>,
) -> Result<(), String> {
    use crate::library::local_only;
    let Some(route) = route else {
        return local_only::ensure_recording_may_leave(pool, None).await;
    };
    if route.stays_on_this_pc {
        return Ok(());
    }
    local_only::ensure_recording_may_leave(pool, route.recording_id.as_deref()).await?;
    if let Some(scope) = saved {
        let mut connection = pool
            .acquire()
            .await
            .map_err(|_| "Reference storage unavailable")?;
        if local_only::any_kept(&mut connection, &scope.meeting_ids).await? {
            return Err(local_only::KEPT_ON_THIS_PC.into());
        }
    }
    Ok(())
}
pub struct LiveStartup {
    pub session_id: String,
    pub recording_generation: RecordingGeneration,
    state: Arc<LiveState>,
    committed: bool,
}
impl LiveStartup {
    pub fn commit(mut self) -> String {
        self.committed = true;
        self.session_id.clone()
    }
}
impl Drop for LiveStartup {
    fn drop(&mut self) {
        if !self.committed {
            self.state.stop_session(&self.session_id);
        }
    }
}
impl Drop for LiveLease {
    fn drop(&mut self) {
        self.token.cancel();
        if let Ok(mut inner) = self.state.inner.lock() {
            if let Some(session) = inner.session.as_mut().filter(|s| s.id == self.session_id) {
                if session
                    .request
                    .as_ref()
                    .is_some_and(|(id, _)| id == &self.request_id)
                {
                    session.request = None;
                }
            }
        }
    }
}
impl LiveState {
    pub fn prepare(self: &Arc<Self>, transcribes: bool) -> Result<LiveStartup, String> {
        let identity = self.allocate_session(transcribes)?;
        Ok(LiveStartup {
            session_id: identity.session_id,
            recording_generation: identity.recording_generation,
            state: self.clone(),
            committed: false,
        })
    }
    #[cfg(test)]
    pub fn start(&self, transcribes: bool) -> Result<String, String> {
        self.allocate_session(transcribes)
            .map(|identity| identity.session_id)
    }
    fn allocate_session(&self, transcribes: bool) -> Result<RecordingIdentity, String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "Live recording state unavailable")?;
        // Fail before touching the current producer or its request on exhaustion.
        let next = inner
            .last_generation
            .checked_add(1)
            .ok_or("Recording generation exhausted; restart ClawScribe")?;
        let id = uuid::Uuid::new_v4().to_string();
        let generation = RecordingGeneration(next);
        inner.last_generation = next;
        inner.early_cancellations.clear();
        if let Some(session) = inner.session.take() {
            if let Some((_, token)) = session.request {
                token.cancel();
            }
        }
        inner.session = Some(Session {
            id: id.clone(),
            generation,
            transcribes,
            finalized_through: 0.,
            segments: BTreeMap::new(),
            bytes: 0,
            incomplete: false,
            document_sharing: false,
            request: None,
            history: VecDeque::new(),
            note_candidates: VecDeque::new(),
        });
        Ok(RecordingIdentity {
            session_id: id,
            recording_generation: generation,
        })
    }
    pub fn stop(&self) -> Option<RecordingIdentity> {
        if let Ok(mut inner) = self.inner.lock() {
            inner.early_cancellations.clear();
            if let Some(session) = inner.session.take() {
                if let Some((_, token)) = session.request {
                    token.cancel();
                }
                return Some(RecordingIdentity {
                    session_id: session.id,
                    recording_generation: session.generation,
                });
            }
        }
        None
    }
    pub(crate) fn stop_session(&self, id: &str) {
        if let Ok(mut inner) = self.inner.lock() {
            if inner.session.as_ref().is_some_and(|s| s.id == id) {
                inner.early_cancellations.clear();
                if let Some(session) = inner.session.take() {
                    if let Some((_, token)) = session.request {
                        token.cancel();
                    }
                }
            }
        }
    }
    pub fn ingest(&self, session_id: &str, update: &TranscriptUpdate) {
        if update.is_partial || update.text.trim().is_empty() {
            return;
        }
        let Ok(mut inner) = self.inner.lock() else {
            return;
        };
        let Some(session) = inner
            .session
            .as_mut()
            .filter(|s| s.id == session_id && s.transcribes)
        else {
            return;
        };
        if session.segments.contains_key(&update.sequence_id) {
            return;
        }
        if !update.audio_start_time.is_finite()
            || !update.audio_end_time.is_finite()
            || update.audio_start_time < 0.
            || update.audio_end_time < update.audio_start_time
        {
            session.incomplete = true;
            return;
        }
        session.finalized_through = session.finalized_through.max(update.audio_end_time);
        let cutoff = session.finalized_through - CONTEXT_SECONDS;
        if update.audio_end_time < cutoff {
            return;
        }
        let text = super::live_context::prefix(&update.text, 2048).to_owned();
        session.incomplete |= text.len() < update.text.len();
        session.bytes += text.len();
        session.segments.insert(
            update.sequence_id,
            LiveEvidenceSegment {
                sequence_id: update.sequence_id,
                text,
                start_seconds: Some(update.audio_start_time),
                end_seconds: Some(update.audio_end_time),
            },
        );
        session.segments.retain(|_, s| {
            let keep = s.end_seconds.is_some_and(|end| end >= cutoff);
            if !keep {
                session.bytes -= s.text.len();
            }
            keep
        });
        while session.segments.len() > MAX_SEGMENTS || session.bytes > MAX_CONTEXT_BYTES {
            if let Some((_, segment)) = session.segments.pop_first() {
                session.bytes -= segment.text.len();
                session.incomplete = true;
            }
        }
    }
    pub fn snapshot(&self, id: &str) -> Result<LiveSnapshot, String> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| "Live recording state unavailable")?;
        let session = inner
            .session
            .as_ref()
            .filter(|s| s.id == id)
            .ok_or("This recording session has ended")?;
        Ok(LiveSnapshot {
            session_id: session.id.clone(),
            recording_generation: session.generation,
            finalized_through_seconds: session.finalized_through,
            segments: session.segments.values().cloned().collect(),
            transcription_incomplete: session.incomplete,
            transcription_available: session.transcribes,
        })
    }
    pub fn set_sharing(&self, enabled: bool) {
        let mut inner = self.inner.lock().unwrap();
        inner.consent_revision = inner.consent_revision.wrapping_add(1);
        inner.sharing = enabled;
        if !enabled {
            if let Some((_, token)) = inner.session.as_ref().and_then(|s| s.request.as_ref()) {
                token.cancel();
            }
        }
    }
    pub fn current_session_id(&self) -> Option<String> {
        self.inner
            .lock()
            .ok()
            .and_then(|inner| inner.session.as_ref().map(|session| session.id.clone()))
    }
    pub fn sharing(&self) -> bool {
        self.inner
            .lock()
            .map(|s| s.sharing && !s.consent_pending && !s.consent_failed)
            .unwrap_or(false)
    }
    pub fn set_document_sharing(&self, id: &str, enabled: bool) -> Result<(), String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "Live recording state unavailable")?;
        let session = inner
            .session
            .as_mut()
            .filter(|s| s.id == id)
            .ok_or("This recording session has ended")?;
        session.document_sharing = enabled;
        if !enabled {
            if let Some((_, token)) = &session.request {
                token.cancel();
            }
        }
        Ok(())
    }
    pub fn document_sharing(&self, id: &str) -> Result<bool, String> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| "Live recording state unavailable")?;
        Ok(inner
            .session
            .as_ref()
            .filter(|s| s.id == id)
            .ok_or("This recording session has ended")?
            .document_sharing)
    }
    pub fn claim(
        self: &Arc<Self>,
        id: &str,
        request: &str,
        provider: &str,
    ) -> Result<LiveLease, String> {
        if uuid::Uuid::parse_str(request)
            .map(|id| id.to_string())
            .ok()
            .as_deref()
            != Some(request)
        {
            return Err("Invalid live request identity".into());
        }
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "Live recording state unavailable")?;
        if inner.early_cancellations.iter().any(|key| key == request) {
            return Err("Live request cancelled".into());
        }
        let sharing = inner.sharing && !inner.consent_pending && !inner.consent_failed;
        let session = inner
            .session
            .as_mut()
            .filter(|s| s.id == id)
            .ok_or("This recording session has ended")?;
        if provider == "builtin-ai" {
            return Err("Built-in AI is unavailable during capture. Ask after recording.".into());
        }
        if !session.transcribes {
            return Err(
                "Audio-only recording has no live transcript. Transcribe after recording.".into(),
            );
        }
        if !sharing {
            return Err("Enable live text sharing before asking the configured provider".into());
        }
        if session.request.is_some() {
            return Err("One live request is already in flight".into());
        }
        if session
            .history
            .iter()
            .any(|row| row.request_id.as_deref() == Some(request))
        {
            return Err("This live request has already completed".into());
        }
        let token = CancellationToken::new();
        session.request = Some((request.to_owned(), token.clone()));
        Ok(LiveLease {
            session_id: id.into(),
            request_id: request.into(),
            token,
            deadline: tokio::time::Instant::now() + Duration::from_secs(30),
            provider: provider.into(),
            state: self.clone(),
            snapshot: None,
            route: None,
        })
    }
    pub fn validate(&self, lease: &LiveLease, documents: bool) -> Result<(), String> {
        if lease.token.is_cancelled() {
            return Err("Live request cancelled".into());
        }
        if tokio::time::Instant::now() >= lease.deadline {
            return Err("Live request deadline expired".into());
        }
        let inner = self
            .inner
            .lock()
            .map_err(|_| "Live recording state unavailable")?;
        validate_in(&inner, lease, documents)
    }
    pub fn cancel(&self, id: &str) -> bool {
        if uuid::Uuid::parse_str(id)
            .map(|id| id.to_string())
            .ok()
            .as_deref()
            != Some(id)
        {
            return false;
        }
        let Ok(mut inner) = self.inner.lock() else {
            return false;
        };
        if !inner.early_cancellations.iter().any(|key| key == id) {
            if inner.early_cancellations.len() == 32 {
                inner.early_cancellations.pop_front();
            }
            inner.early_cancellations.push_back(id.into());
        }
        if let Some((_, token)) = inner
            .session
            .as_ref()
            .and_then(|s| s.request.as_ref())
            .filter(|(key, _)| key == id)
        {
            token.cancel();
            true
        } else {
            false
        }
    }
    pub fn history(&self, id: &str) -> Result<Vec<HistoryMessage>, String> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| "Live recording state unavailable")?;
        Ok(inner
            .session
            .as_ref()
            .filter(|s| s.id == id)
            .ok_or("This recording session has ended")?
            .history
            .iter()
            .cloned()
            .collect())
    }
    pub fn clear_history(&self, id: &str) -> Result<u64, String> {
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "Live recording state unavailable")?;
        let session = inner
            .session
            .as_mut()
            .filter(|s| s.id == id)
            .ok_or("This recording session has ended")?;
        if let Some((_, token)) = &session.request {
            token.cancel();
        }
        let count = session.history.len() as u64;
        session.history.clear();
        session.note_candidates.clear();
        Ok(count)
    }

    pub(super) fn select_note(
        &self,
        session_id: &str,
        answer_id: &str,
    ) -> Result<live_notes::NoteCandidate, String> {
        let inner = self
            .inner
            .lock()
            .map_err(|_| "Live recording state unavailable")?;
        let session = inner
            .session
            .as_ref()
            .filter(|session| session.id == session_id)
            .ok_or("This recording session has ended")?;
        session
            .note_candidates
            .iter()
            .find(|note| {
                note.answer.id == answer_id && note.answer.context.session_id == session_id
            })
            .cloned()
            .ok_or_else(|| "This answer is no longer available to save.".into())
    }
    pub fn resolve(
        &self,
        reference: &EvidenceRef,
    ) -> Result<super::evidence::ResolvedEvidence, String> {
        use super::evidence::{EvidenceStatus, ResolvedEvidence};
        let missing = |status| ResolvedEvidence {
            status,
            passage: None,
            navigation: None,
        };
        if reference.historical {
            return Ok(missing(EvidenceStatus::Stale));
        }
        let EvidenceLocator::Live {
            session_id,
            sequence_ids,
        } = &reference.locator
        else {
            return Ok(missing(EvidenceStatus::Invalid));
        };
        if sequence_ids.len() != 1 {
            return Ok(missing(EvidenceStatus::Invalid));
        }
        let Ok(snapshot) = self.snapshot(session_id) else {
            return Ok(missing(EvidenceStatus::Missing));
        };
        let Some(segment) = snapshot
            .segments
            .iter()
            .find(|s| s.sequence_id == sequence_ids[0])
        else {
            return Ok(missing(EvidenceStatus::Missing));
        };
        let passage = super::live_context::passage(&snapshot, segment);
        if &passage.evidence != reference {
            return Ok(missing(EvidenceStatus::Invalid));
        }
        Ok(ResolvedEvidence {
            status: EvidenceStatus::Current,
            passage: Some(passage),
            navigation: None,
        })
    }
    fn complete(
        &self,
        lease: &LiveLease,
        request: &AskRequest,
        reply: &AssistantReply,
        note: Option<live_notes::NoteCandidate>,
    ) -> Result<(), String> {
        if lease.token.is_cancelled() || tokio::time::Instant::now() >= lease.deadline {
            return Err("Live request cancelled or deadline expired".into());
        }
        #[cfg(test)]
        tests::before_completion_lock();
        let mut inner = self
            .inner
            .lock()
            .map_err(|_| "Live recording state unavailable")?;
        validate_in(&inner, lease, !request.search.document_ids.is_empty())?;
        let session = inner
            .session
            .as_mut()
            .ok_or("This recording session has ended")?;
        let timestamp = chrono::Utc::now().to_rfc3339();
        if let Some(candidate) = note {
            if session.note_candidates.len() == MAX_NOTE_CANDIDATES {
                session.note_candidates.pop_front();
            }
            session.note_candidates.push_back(candidate);
        }
        for (id, role, content, result) in [
            (
                uuid::Uuid::new_v4().to_string(),
                "user",
                request.search.query.clone(),
                None,
            ),
            (
                reply.message_id.clone(),
                "assistant",
                reply.content.clone(),
                Some(reply.clone()),
            ),
        ] {
            session.history.push_back(HistoryMessage {
                id,
                request_id: Some(lease.request_id.clone()),
                role: role.into(),
                content,
                created_at: timestamp.clone(),
                status: "completed".into(),
                legacy: false,
                reply: result,
            });
        }
        trim_history(&mut session.history);
        Ok(())
    }
}
/// Bound live history to 32 messages and `MAX_HISTORY_BYTES` in total.
/// An exchange that exceeds the byte bound on its own (such as a window recap
/// with hundreds of evidence entries) is left out of the display history by
/// itself; it stays selectable as a note, and earlier exchanges are kept.
fn trim_history(history: &mut VecDeque<HistoryMessage>) {
    let bytes = |messages: &[&HistoryMessage]| {
        serde_json::to_vec(messages).map_or(usize::MAX, |encoded| encoded.len())
    };
    if history.len() >= 2 {
        let newest: Vec<&HistoryMessage> = history.iter().skip(history.len() - 2).collect();
        if bytes(&newest) > MAX_HISTORY_BYTES {
            history.pop_back();
            history.pop_back();
        }
    }
    while history.len() > 32 || bytes(&history.iter().collect::<Vec<_>>()) > MAX_HISTORY_BYTES {
        history.pop_front();
        history.pop_front();
    }
}
fn validate_in(inner: &Inner, lease: &LiveLease, documents: bool) -> Result<(), String> {
    if lease.token.is_cancelled() || tokio::time::Instant::now() >= lease.deadline {
        return Err("Live request cancelled or deadline expired".into());
    }
    let session = inner
        .session
        .as_ref()
        .filter(|s| s.id == lease.session_id)
        .ok_or("This recording session has ended")?;
    if !inner.sharing || inner.consent_pending || inner.consent_failed {
        return Err("Live text sharing is disabled".into());
    }
    if !session
        .request
        .as_ref()
        .is_some_and(|(id, _)| id == &lease.request_id)
    {
        return Err("Live request superseded".into());
    }
    if documents && !session.document_sharing {
        return Err(
            "Enable reference sharing for this live session before sending document excerpts"
                .into(),
        );
    }
    Ok(())
}
pub(crate) async fn answer<F, Fut>(
    pool: &sqlx::SqlitePool,
    state: &Arc<LiveState>,
    request: AskRequest,
    lease: LiveLease,
    budget: usize,
    dispatch: F,
) -> Result<AssistantReply, String>
where
    F: FnOnce(String, CancellationToken) -> Fut,
    Fut: std::future::Future<Output = Result<ConfiguredTextReply, String>>,
{
    let operation = async {
        validate_request(&request, &lease)?;
        let documents = !request.search.document_ids.is_empty();
        state.validate(&lease, documents)?;
        let snapshot = lease
            .snapshot
            .clone()
            .unwrap_or(state.snapshot(&lease.session_id)?);
        if snapshot.session_id != lease.session_id {
            return Err("Live snapshot belongs to another recording".into());
        }
        if snapshot.segments.is_empty() {
            return Err("No finalized live transcript is available yet".into());
        }
        let route = lease.route.clone();
        may_leave(pool, route.as_ref(), None).await?;
        let leaves_pc = !route.as_ref().is_some_and(|route| route.stays_on_this_pc);
        let (saved_scope, saved, left_out) =
            super::live_context::saved(pool, &request, leaves_pc).await?;
        let intent = super::live_context::intent(&request.search.query);
        let mut window_coverage = None;
        let passages = if intent.uses_window() {
            // Recaps and open-question sweeps need the whole rolling window,
            // not a dozen keyword hits. Keep the newest speech that fits;
            // saved references fill any remaining budget.
            let window = super::live_context::window(&snapshot);
            let prompt_budget = budget.saturating_sub(512);
            let mut passages =
                super::live_context::fit_newest(&request.search.query, &window, prompt_budget)?;
            window_coverage = Some(
                if passages.len() == snapshot.segments.len() && !snapshot.transcription_incomplete {
                    "complete_window"
                } else {
                    "partial_window"
                },
            );
            // Saved references join only while the whole set still fits, so
            // the final prompt is built in one linear pass.
            for reference in saved.into_iter().take(12) {
                passages.push(reference);
                if !super::live_context::fits(&request.search.query, &passages, prompt_budget)? {
                    passages.pop();
                }
            }
            passages
        } else {
            let live_limit = if saved.is_empty() { 12 } else { 6 };
            let live = super::live_context::lexical(&snapshot, &request.search.query, live_limit);
            let mut passages: Vec<_> = live.iter().take(live_limit).cloned().collect();
            passages.extend(saved.into_iter().take(12 - passages.len()));
            for passage in live {
                if passages.len() == 12 {
                    break;
                }
                if !passages.iter().any(|p| p.evidence == passage.evidence) {
                    passages.push(passage);
                }
            }
            passages
        };
        let (prompt, selected, contexts) = super::live_context::build_prompt(
            &snapshot,
            &request.search.query,
            &passages,
            budget.saturating_sub(512),
        )?;
        let mut envelope: serde_json::Value =
            serde_json::from_str(&prompt).map_err(|_| "Invalid live evidence prompt")?;
        envelope["live_context"] = serde_json::json!({"session_id":snapshot.session_id,"finalized_through_seconds":snapshot.finalized_through_seconds,
            "transcription_incomplete":snapshot.transcription_incomplete,"context_window_seconds":600,
            "evidence_selection":window_coverage.unwrap_or("relevant_excerpts"),
            "notice":"Evidence is finalized transcript through the stated recording time, not a real-time description of the current moment."});
        let prompt = envelope.to_string();
        if prompt.len() > budget {
            return Err("Live context exceeds the configured model budget".into());
        }
        // Track every external passage in the final prompt, including passages
        // omitted from the provider's citations. Live history is display-only.
        let dependencies = live_notes::source_dependencies(pool, &selected).await?;
        super::live_context::recheck(pool, saved_scope.as_ref(), &selected).await?;
        load_sharing(pool, state).await?;
        state.validate(&lease, documents)?;
        // Keep on this PC may have been turned on while this request waited.
        may_leave(pool, route.as_ref(), saved_scope.as_ref()).await?;
        let output = dispatch(prompt, lease.token.child_token()).await?;
        if output.provider != lease.provider {
            return Err("Configured provider changed during the live request".into());
        }
        if output.text.len() > MAX_HISTORY_BYTES / 2 {
            return Err("Live answer exceeded the bounded response limit".into());
        }
        super::live_context::recheck(pool, saved_scope.as_ref(), &selected).await?;
        if !dependencies.is_empty() {
            let mut conn = pool
                .acquire()
                .await
                .map_err(|_| "Reference storage unavailable")?;
            live_notes::recheck_dependencies(&mut conn, &dependencies).await?;
        }
        load_sharing(pool, state).await?;
        state.validate(&lease, documents)?;
        let reply = AssistantReply {
            request_id: lease.request_id.clone(),
            message_id: uuid::Uuid::new_v4().to_string(),
            content: if left_out > 0 {
                format!(
                    "{}\n\n{}",
                    output.text.trim_end(),
                    crate::library::local_only::LEFT_OUT
                )
            } else {
                output.text
            },
            evidence: selected.iter().map(|p| p.evidence.clone()).collect(),
            evidence_metadata: selected
                .iter()
                .enumerate()
                .map(|(index, p)| EvidenceDisplay {
                    title: p.title.clone(),
                    date: p.date.clone(),
                    speaker: p.speaker.clone(),
                    metadata_truncated: p.metadata_truncated,
                    preceding_question_tag: contexts[index],
                })
                .collect(),
            cited_tags: vec![],
            context_links: vec![],
            retrieval_mode: SearchMode::Keyword,
            provider: output.provider,
            model: output.model,
            live_context: Some(LiveReplyContext {
                session_id: snapshot.session_id.clone(),
                finalized_through_seconds: snapshot.finalized_through_seconds,
                transcription_incomplete: snapshot.transcription_incomplete,
            }),
        };
        let mut reply = reply;
        reply.cited_tags = super::evidence::tag_numbers(&reply.content, reply.evidence.len());
        reply.context_links = reply
            .cited_tags
            .iter()
            .filter_map(|tag| {
                contexts[tag - 1].map(|context_tag| CitationContextLink {
                    kind: CitationContextKind::PrecedingQuestion,
                    cited_tag: *tag,
                    context_tag,
                })
            })
            .collect();
        let citations = live_notes::citations(&reply, &snapshot, &selected);
        let note = live_notes::SelectedAnswer::from_reply(&reply, citations).map(|answer| {
            live_notes::NoteCandidate {
                answer,
                dependencies,
            }
        });
        state.complete(&lease, &request, &reply, note)?;
        Ok(reply)
    };
    tokio::select! {biased;
        _=lease.token.cancelled()=>Err("Live request cancelled".into()),
        _=tokio::time::sleep_until(lease.deadline)=>{lease.token.cancel();Err("Live request deadline expired".into())},
        result=operation=>result,
    }
}
fn validate_request(request: &AskRequest, lease: &LiveLease) -> Result<(), String> {
    if request.request_id != lease.request_id
        || request.search.query.trim().is_empty()
        || request.search.query.len() > 1024
        || request.search.document_ids.len() > super::evidence::MAX_EVIDENCE_ENTRIES
    {
        return Err("Invalid live answer request".into());
    }
    match (&request.owner, &request.search.scope) {
        (ConversationOwner::Live(owner), KnowledgeScope::Live { session_id })
            if owner == session_id && owner == &lease.session_id =>
        {
            Ok(())
        }
        _ => Err("Live owner and recording session do not match".into()),
    }
}
pub(crate) async fn ask<F>(
    pool: &sqlx::SqlitePool,
    runtime: &super::KnowledgeState,
    request: AskRequest,
    environment: F,
) -> Result<AssistantReply, String>
where
    F: FnOnce(
        &crate::summary::llm_client::LLMProvider,
    ) -> Result<crate::summary::llm_client::TextEnvironment, String>,
{
    use crate::summary::llm_client;
    let started = tokio::time::Instant::now();
    let deadline = started + Duration::from_secs(30);
    let session_id = match (&request.owner, &request.search.scope) {
        (ConversationOwner::Live(owner), KnowledgeScope::Live { session_id })
            if owner == session_id =>
        {
            owner.clone()
        }
        _ => return Err("Live owner and recording session do not match".into()),
    };
    let setup = async {
        load_sharing(pool, &runtime.live).await?;
        let settings =
            crate::database::repositories::setting::SettingsRepository::get_model_config(pool)
                .await
                .map_err(|_| "Provider settings unavailable")?
                .ok_or("Configure a summary provider before asking a question")?;
        Ok::<_, String>(settings)
    };
    let settings = tokio::time::timeout(Duration::from_secs(1), setup)
        .await
        .map_err(|_| "Live provider settings lookup timed out")??;
    let provider = llm_client::LLMProvider::from_str(&settings.provider)?;
    let mut lease = runtime.live.claim(
        &session_id,
        &request.request_id,
        llm_client::canonical_provider(&provider),
    )?;
    lease.deadline = deadline;
    validate_request(&request, &lease)?;
    runtime
        .live
        .validate(&lease, !request.search.document_ids.is_empty())?;
    // Read the backend manager's finalized snapshot and health for this exact session.
    let snapshot = crate::audio::recording_commands::live_snapshot()?;
    if snapshot.session_id != session_id {
        return Err("Live recording session changed".into());
    }
    lease.snapshot = Some(snapshot);
    let mut resolved = tokio::select! {biased;
        _=lease.token.cancelled()=>return Err("Live request cancelled".into()),
        _=tokio::time::sleep_until(deadline)=>return Err("Live request deadline expired".into()),
        result=llm_client::resolve_configured_text(pool,environment(&provider)?,&settings.provider,&settings.model,started,&lease.token)=>result?,
    };
    resolved.deadline = resolved.deadline.min(deadline);
    lease.deadline = resolved.deadline;
    lease.provider = llm_client::canonical_provider(&resolved.provider).into();
    // The switch is stored under the running recording's ID; an unknown ID
    // fails closed for a route that leaves this PC.
    lease.route = Some(LiveRoute {
        stays_on_this_pc: resolved.stays_on_this_pc(),
        recording_id: crate::audio::recording_commands::calendar_recording_id(&session_id).ok(),
    });
    let budget = resolved
        .budget
        .input(
            &resolved.provider,
            &resolved.model,
            super::answers::SYSTEM.len() + 1024,
        )?
        .min(512 * 1024);
    let expected_model = resolved.model.clone();
    answer(pool,&runtime.live,request,lease,budget,move |prompt,token|async move {
        let system=format!("{}\nLIVE RECORDING: Use only finalized evidence through live_context.finalized_through_seconds. Transcription may lag capture. Never claim this is what is happening now; qualify incomplete transcription and the bounded ten-minute window.",super::answers::SYSTEM);
        let result=llm_client::dispatch_resolved_text(resolved,system,prompt,&token).await?;
        if result.model != expected_model { return Err("Configured model changed during the live request".into()); }
        Ok(result)
    }).await
}
pub(crate) async fn load_sharing(
    pool: &sqlx::SqlitePool,
    state: &LiveState,
) -> Result<bool, String> {
    let revision = state
        .inner
        .lock()
        .map_err(|_| "Live sharing settings unavailable")?
        .consent_revision;
    let _io = state.consent_io.lock().await;
    let enabled: bool =
        sqlx::query_scalar("SELECT live_text_sharing=1 FROM knowledge_settings WHERE singleton=1")
            .fetch_one(pool)
            .await
            .map_err(|_| "Live sharing settings unavailable")?;
    let mut inner = state
        .inner
        .lock()
        .map_err(|_| "Live sharing settings unavailable")?;
    if inner.consent_revision == revision && !inner.consent_pending && !inner.consent_failed {
        inner.sharing = enabled;
        if !enabled {
            if let Some((_, token)) = inner.session.as_ref().and_then(|s| s.request.as_ref()) {
                token.cancel();
            }
        }
    }
    Ok(inner.sharing && !inner.consent_pending && !inner.consent_failed)
}
pub(crate) async fn save_sharing(
    pool: &sqlx::SqlitePool,
    state: &LiveState,
    enabled: bool,
) -> Result<(), String> {
    // Fail closed and signal cancellation before any database or configuration wait.
    let revision = {
        let mut inner = state
            .inner
            .lock()
            .map_err(|_| "Live sharing settings unavailable")?;
        inner.consent_revision = inner.consent_revision.wrapping_add(1);
        inner.sharing = false;
        inner.consent_pending = true;
        if let Some((_, token)) = inner.session.as_ref().and_then(|s| s.request.as_ref()) {
            token.cancel();
        }
        inner.consent_revision
    };
    let _io = state.consent_io.lock().await;
    if state
        .inner
        .lock()
        .map_err(|_| "Live sharing settings unavailable")?
        .consent_revision
        != revision
    {
        return Ok(());
    }
    let result = sqlx::query("UPDATE knowledge_settings SET live_text_sharing=? WHERE singleton=1")
        .bind(enabled)
        .execute(pool)
        .await;
    let mut inner = state
        .inner
        .lock()
        .map_err(|_| "Live sharing settings unavailable")?;
    if inner.consent_revision == revision {
        inner.consent_pending = false;
        inner.consent_failed = result.as_ref().map_or(true, |row| row.rows_affected() != 1);
        inner.sharing = enabled && !inner.consent_failed;
    }
    if result
        .map_err(|_| "Could not save live sharing. Sharing remains disabled for this session.")?
        .rows_affected()
        != 1
    {
        return Err(
            "Could not save live sharing. Sharing remains disabled for this session.".into(),
        );
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn history_message(content: String) -> HistoryMessage {
        HistoryMessage {
            id: uuid::Uuid::new_v4().to_string(),
            request_id: None,
            role: "assistant".into(),
            content,
            created_at: String::new(),
            status: "completed".into(),
            legacy: false,
            reply: None,
        }
    }

    #[test]
    fn an_oversized_exchange_does_not_wipe_earlier_history() {
        let mut history: VecDeque<_> = (0..6)
            .map(|i| history_message(format!("small {i}")))
            .collect();
        history.push_back(history_message("question".into()));
        history.push_back(history_message("x".repeat(MAX_HISTORY_BYTES * 2)));
        trim_history(&mut history);
        assert_eq!(history.len(), 6, "earlier exchanges survive a large recap");
        assert_eq!(history.back().unwrap().content, "small 5");

        history.push_back(history_message("next".into()));
        history.push_back(history_message("y".repeat(MAX_HISTORY_BYTES / 2)));
        history.push_back(history_message("again".into()));
        history.push_back(history_message("z".repeat(MAX_HISTORY_BYTES / 2)));
        trim_history(&mut history);
        let total = serde_json::to_vec(&history).unwrap().len();
        assert!(total <= MAX_HISTORY_BYTES);
        assert_eq!(history.back().unwrap().content.len(), MAX_HISTORY_BYTES / 2);

        let mut long: VecDeque<_> = (0..40).map(|i| history_message(i.to_string())).collect();
        trim_history(&mut long);
        assert_eq!(long.len(), 32);
    }

    fn snapshot_wire(generation: serde_json::Value) -> serde_json::Value {
        serde_json::json!({
            "session_id": "00000000-0000-4000-8000-000000000001",
            "recording_generation": generation,
            "finalized_through_seconds": 0.0,
            "segments": [],
            "transcription_incomplete": false,
            "transcription_available": true
        })
    }

    #[test]
    fn recording_generation_wire_roundtrips_exactly_beyond_javascript_integer_precision() {
        for decimal in ["9007199254740993", "18446744073709551615"] {
            let snapshot: LiveSnapshot =
                serde_json::from_value(snapshot_wire(serde_json::json!(decimal))).unwrap();
            let wire = serde_json::to_value(snapshot).unwrap();
            assert_eq!(
                wire["recording_generation"], decimal,
                "generation must never pass through a JSON number"
            );
        }
    }

    #[test]
    fn recording_generation_wire_rejects_overflow_zero_and_noncanonical_values() {
        for invalid in [
            serde_json::json!("18446744073709551616"),
            serde_json::json!("0"),
            serde_json::json!("01"),
            serde_json::json!("-1"),
            serde_json::json!("+1"),
            serde_json::json!("1.0"),
            serde_json::json!(1),
            serde_json::Value::Null,
        ] {
            let result = serde_json::from_value::<LiveSnapshot>(snapshot_wire(invalid.clone()));
            assert!(
                result.is_err(),
                "invalid generation must fail closed: {invalid}"
            );
        }
    }

    #[test]
    fn exhausted_recording_generation_preserves_the_current_producer_and_request() {
        let (state, id) = ready();
        let request_id = uuid::Uuid::new_v4().to_string();
        let lease = state.claim(&id, &request_id, "openai").unwrap();
        let before = serde_json::to_value(state.snapshot(&id).unwrap()).unwrap();
        state.inner.lock().unwrap().last_generation = u64::MAX;
        let result = state.prepare(true);
        assert!(matches!(result, Err(message) if message.contains("generation exhausted")));
        assert_eq!(state.current_session_id(), Some(id.clone()));
        assert_eq!(
            serde_json::to_value(state.snapshot(&id).unwrap()).unwrap(),
            before
        );
        assert!(
            !lease.token.is_cancelled(),
            "exhaustion must not retire the current producer"
        );
    }

    thread_local! {
        static COMPLETION_LOCK_HOOK: std::cell::RefCell<Option<Box<dyn FnOnce()>>> =
            std::cell::RefCell::new(None);
    }
    pub(super) fn before_completion_lock() {
        COMPLETION_LOCK_HOOK.with(|hook| {
            if let Some(hook) = hook.borrow_mut().take() {
                hook();
            }
        });
    }
    #[test]
    fn cancellation_winning_contended_delivery_prevents_success_and_history() {
        let (state, id) = ready();
        let request_id = uuid::Uuid::new_v4().to_string();
        let lease = state.claim(&id, &request_id, "openai").unwrap();
        let ask = request(&id, &request_id);
        let reply = AssistantReply {
            request_id: request_id.clone(),
            message_id: uuid::Uuid::new_v4().to_string(),
            content: "Public synthetic completed output".into(),
            evidence: vec![],
            evidence_metadata: vec![],
            cited_tags: vec![],
            context_links: vec![],
            retrieval_mode: SearchMode::Keyword,
            provider: "openai".into(),
            model: "synthetic".into(),
            live_context: None,
        };
        let (checked_tx, checked_rx) = std::sync::mpsc::channel();
        let (resume_tx, resume_rx) = std::sync::mpsc::channel();
        let complete_state = state.clone();
        let delivery = std::thread::spawn(move || {
            COMPLETION_LOCK_HOOK.with(|hook| {
                *hook.borrow_mut() = Some(Box::new(move || {
                    checked_tx.send(()).unwrap();
                    resume_rx.recv_timeout(Duration::from_secs(5)).unwrap();
                }));
            });
            complete_state.complete(&lease, &ask, &reply, None)
        });
        checked_rx.recv_timeout(Duration::from_secs(5)).unwrap();
        // Completion has passed its first token check. Hold the actual state
        // mutex so the real Cancel operation contends before winning delivery.
        let guard = state.inner.lock().unwrap();
        let cancel_state = state.clone();
        let cancellation = std::thread::spawn(move || cancel_state.cancel(&request_id));
        drop(guard);
        let cancelled = cancellation.join().unwrap();
        resume_tx.send(()).unwrap();
        let result = delivery.join().unwrap();
        assert!(cancelled);
        assert!(
            result.is_err(),
            "Cancelled completion must not report success"
        );
        assert!(state.history(&id).unwrap().is_empty());
    }
    fn producer_update(id: &str, sequence: u64, text: &str, partial: bool) -> TranscriptUpdate {
        let mut row = update(sequence, sequence as f64 + 1., text, partial);
        row.session_id = Some(id.into());
        row
    }
    #[test]
    fn stale_producer_cannot_write_to_a_replacement_recording() {
        let state = Arc::new(LiveState::default());
        let old_id = state.start(true).unwrap();
        let mut old_manager = crate::audio::RecordingManager::new();
        let old_sink = old_manager.bind_live_session(
            state.clone(),
            old_id.clone(),
            state.snapshot(&old_id).unwrap().recording_generation,
        );
        old_manager.close_transcript_input();
        let id = state.start(true).unwrap();
        let mut manager = crate::audio::RecordingManager::new();
        let sink = manager.bind_live_session(
            state.clone(),
            id.clone(),
            state.snapshot(&id).unwrap().recording_generation,
        );
        let stale = producer_update(&old_id, 1, "Old producer must be excluded", false);
        assert!(!old_sink.ingest(&stale, true));
        assert!(!sink.ingest(&stale, true));
        assert!(!old_sink.ingest(&producer_update(&id, 2, "Foreign session", false), true));
        let mut unowned = producer_update(&id, 2, "Missing session", false);
        unowned.session_id = None;
        assert!(!sink.ingest(&unowned, true));
        assert!(sink.ingest(
            &producer_update(&id, 2, "Current finalized words", false),
            true
        ));
        let rows = manager.library_transcripts();
        assert_eq!(
            rows.iter().map(|row| row.text.as_str()).collect::<Vec<_>>(),
            vec!["Current finalized words"]
        );
        assert!(old_manager.library_transcripts().is_empty());
    }
    #[test]
    fn same_session_partial_and_final_survive_the_stop_drain() {
        let state = Arc::new(LiveState::default());
        let id = state.start(true).unwrap();
        let mut manager = crate::audio::RecordingManager::new();
        let sink = manager.bind_live_session(
            state.clone(),
            id.clone(),
            state.snapshot(&id).unwrap().recording_generation,
        );
        assert!(sink.ingest(&producer_update(&id, 1, "Draft", true), true));
        assert!(state.snapshot(&id).unwrap().segments.is_empty());
        let _ = state.stop();
        // Stop owns the manager locally while it flushes streams. Live
        // assistance is already gone, but the worker must still save text.
        assert!(state.snapshot(&id).is_err());
        assert!(sink.ingest(&producer_update(&id, 2, "Another partial", true), true));
        assert!(sink.ingest(&producer_update(&id, 1, "Ja", false), true));
        assert!(sink.ingest(&producer_update(&id, 3, "Last final segment", false), true));
        manager.close_transcript_input();
        assert!(!sink.ingest(
            &producer_update(&id, 4, "Past the drain deadline", false),
            true
        ));
        let rows = manager.get_transcript_segments();
        assert_eq!(rows.last().unwrap().speaker.as_deref(), Some("Me"));
        assert_eq!(
            rows.iter()
                .map(|row| (row.sequence_id, row.text.as_str()))
                .collect::<Vec<_>>(),
            vec![(1, "Ja"), (2, "Another partial"), (3, "Last final segment")]
        );
    }
    #[tokio::test]
    async fn dispatched_live_budget_cannot_orphan_a_short_reply() {
        let state = Arc::new(LiveState::default());
        let id = state.start(true).unwrap();
        let pool = enabled_pool(&state).await;
        let source_question = format!("Is this proposal approved {}?", "x".repeat(1950));
        assert!(source_question.len() < 2048);
        state.ingest(&id, &update(1, 10., &source_question, false));
        state.ingest(&id, &update(2, 11., "Ja", false));
        state.ingest(
            &id,
            &update(3, 12., "Release timing remains undecided.", false),
        );
        let request_id = uuid::Uuid::new_v4().to_string();
        let lease = state.claim(&id, &request_id, "openai").unwrap();
        let mut ask = request(&id, &request_id);
        ask.search.query = "Ja".into();
        let reply = answer(
            &pool,
            &state,
            ask,
            on_this_pc(lease),
            2048,
            |prompt, _| async move {
                let envelope: serde_json::Value = serde_json::from_str(&prompt).unwrap();
                let rows = envelope["transcript_evidence"].as_array().unwrap();
                assert!(prompt.len() <= 2048);
                assert!(rows
                    .iter()
                    .any(|row| row["text"] == "Release timing remains undecided."));
                assert!(
                    rows.iter().all(|row| row["text"] != "Ja"),
                    "Final dispatch cannot turn a source affirmation into contextless evidence"
                );
                Ok(ConfiguredTextReply {
                    text: "Timing remains undecided [K1]".into(),
                    provider: "openai".into(),
                    model: "synthetic".into(),
                })
            },
        )
        .await
        .unwrap();
        assert_eq!(reply.evidence.len(), 1);
        assert!(
            matches!(&reply.evidence[0].locator, EvidenceLocator::Live {sequence_ids, ..} if sequence_ids == &[3])
        );
    }
    fn external(recording_id: Option<&str>) -> LiveRoute {
        LiveRoute {
            stays_on_this_pc: false,
            recording_id: recording_id.map(str::to_owned),
        }
    }
    /// Asks once with a fake provider; returns the result and whether the
    /// provider was called.
    async fn ask_live(
        pool: &sqlx::SqlitePool,
        state: &Arc<LiveState>,
        id: &str,
        route: Option<LiveRoute>,
        references: &[&str],
    ) -> (Result<AssistantReply, String>, Option<String>) {
        let request_id = uuid::Uuid::new_v4().to_string();
        let mut lease = state.claim(id, &request_id, "openai").unwrap();
        lease.route = route;
        let mut input = request(id, &request_id);
        input.search.query = "launch".into();
        if !references.is_empty() {
            input.live_reference_scope = Some(MeetingFilter {
                meeting_ids: references.iter().map(|id| id.to_string()).collect(),
                ..Default::default()
            });
        }
        let sent = Arc::new(std::sync::Mutex::new(None));
        let seen = sent.clone();
        let result = answer(
            pool,
            state,
            input,
            lease,
            16384,
            move |prompt, _| async move {
                *seen.lock().unwrap() = Some(prompt);
                Ok(ConfiguredTextReply {
                    text: "Synthetic live answer".into(),
                    provider: "openai".into(),
                    model: "synthetic".into(),
                })
            },
        )
        .await;
        let prompt = sent.lock().unwrap().take();
        (result, prompt)
    }
    #[tokio::test]
    async fn a_kept_recording_sends_nothing_to_a_route_outside_this_pc() {
        use crate::library::local_only::{keep_for_test, KEPT_ON_THIS_PC};
        let (state, id) = ready();
        let pool = enabled_pool(&state).await;
        let (result, prompt) = ask_live(
            &pool,
            &state,
            &id,
            Some(external(Some("recording-synthetic"))),
            &[],
        )
        .await;
        assert!(result.is_ok() && prompt.is_some(), "control: not kept yet");
        keep_for_test(&pool, "recording-synthetic").await;
        let (result, prompt) = ask_live(
            &pool,
            &state,
            &id,
            Some(external(Some("recording-synthetic"))),
            &[],
        )
        .await;
        assert_eq!(result.unwrap_err(), KEPT_ON_THIS_PC);
        assert!(prompt.is_none());
        // Fail closed: no recording ID, or no route decision at all.
        for route in [Some(external(None)), None] {
            let (result, prompt) = ask_live(&pool, &state, &id, route, &[]).await;
            assert!(result
                .unwrap_err()
                .starts_with("Could not check Keep on this PC"));
            assert!(prompt.is_none());
        }
        // A route on this PC is never restricted.
        let (result, prompt) = ask_live(&pool, &state, &id, on_this_pc_route(), &[]).await;
        assert!(result.is_ok() && prompt.is_some());
        sqlx::query("DROP TABLE meeting_local_only")
            .execute(&pool)
            .await
            .unwrap();
        let (result, prompt) = ask_live(
            &pool,
            &state,
            &id,
            Some(external(Some("recording-synthetic"))),
            &[],
        )
        .await;
        assert!(result
            .unwrap_err()
            .starts_with("Could not check Keep on this PC"));
        assert!(prompt.is_none());
    }
    #[tokio::test]
    async fn kept_saved_references_are_left_out_of_a_live_prompt() {
        use crate::library::local_only::{keep_for_test, LEFT_OUT};
        let (state, id) = ready();
        let pool = enabled_pool(&state).await;
        sqlx::raw_sql(
            "INSERT INTO meetings(id,title,created_at,updated_at) VALUES
               ('shared-meeting','Shared planning','2026-09-01','2026-09-01'),
               ('kept-meeting','Confidential review','2026-09-02','2026-09-02');
             INSERT INTO transcripts(id,meeting_id,transcript,timestamp) VALUES
               ('shared-1','shared-meeting','The launch plan was approved.','00:01'),
               ('kept-1','kept-meeting','Confidential launch figures.','00:01');",
        )
        .execute(&pool)
        .await
        .unwrap();
        let both = ["shared-meeting", "kept-meeting"];
        let route = || Some(external(Some("recording-synthetic")));
        let (result, prompt) = ask_live(&pool, &state, &id, route(), &both).await;
        assert!(prompt.unwrap().contains("Confidential launch figures"));
        assert!(!result.unwrap().content.contains(LEFT_OUT));

        keep_for_test(&pool, "kept-meeting").await;
        let (result, prompt) = ask_live(&pool, &state, &id, route(), &both).await;
        let prompt = prompt.unwrap();
        assert!(prompt.contains("The launch plan was approved."));
        assert!(!prompt.contains("Confidential"));
        assert!(result.unwrap().content.ends_with(LEFT_OUT));
        // Only kept references: the live transcript alone is sent.
        let (result, prompt) = ask_live(&pool, &state, &id, route(), &["kept-meeting"]).await;
        assert!(!prompt.unwrap().contains("Confidential"));
        assert!(result.unwrap().content.ends_with(LEFT_OUT));
        // On this PC the kept reference stays usable.
        let (result, prompt) = ask_live(&pool, &state, &id, on_this_pc_route(), &both).await;
        assert!(prompt.unwrap().contains("Confidential launch figures"));
        assert!(!result.unwrap().content.contains(LEFT_OUT));
    }
    #[tokio::test]
    async fn dispatched_live_short_reply_preserves_source_question_metadata() {
        let state = Arc::new(LiveState::default());
        let id = state.start(true).unwrap();
        let pool = enabled_pool(&state).await;
        state.ingest(&id, &update(1, 10., "Is the supplier approved?", false));
        state.ingest(&id, &update(2, 11., "Nein", false));
        let request_id = uuid::Uuid::new_v4().to_string();
        let lease = state.claim(&id, &request_id, "openai").unwrap();
        let mut ask = request(&id, &request_id);
        ask.search.query = "Nein".into();
        let reply = answer(
            &pool,
            &state,
            ask,
            on_this_pc(lease),
            8192,
            |prompt, _| async move {
                let envelope: serde_json::Value = serde_json::from_str(&prompt).unwrap();
                let rows = envelope["transcript_evidence"].as_array().unwrap();
                assert_eq!(rows[0]["text"], "Is the supplier approved?");
                assert_eq!(rows[1]["text"], "Nein");
                assert_eq!(
                    rows[1]["preceding_question_tag"], 1,
                    "The dispatched reply row must point at its selected source question"
                );
                Ok(ConfiguredTextReply {
                    text: "The supplier was rejected [K2]".into(),
                    provider: "openai".into(),
                    model: "synthetic".into(),
                })
            },
        )
        .await
        .unwrap();
        assert_eq!(reply.evidence_metadata[1].preceding_question_tag, Some(1));
        assert_eq!(
            serde_json::to_value(&reply.context_links).unwrap(),
            serde_json::json!([{"kind":"preceding_question","cited_tag":2,"context_tag":1}])
        );
    }
    fn update(sequence_id: u64, end: f64, text: &str, partial: bool) -> TranscriptUpdate {
        TranscriptUpdate {
            session_id: None,
            text: text.into(),
            timestamp: "12:00:00".into(),
            source: "Me".into(),
            sequence_id,
            chunk_start_time: end - 1.,
            is_partial: partial,
            confidence: Some(0.01),
            audio_start_time: end - 1.,
            audio_end_time: end,
            duration: 1.,
            word_timestamps: None,
        }
    }
    /// A route on this PC: Keep on this PC never restricts it.
    fn on_this_pc_route() -> Option<LiveRoute> {
        Some(LiveRoute {
            stays_on_this_pc: true,
            recording_id: None,
        })
    }
    fn on_this_pc(mut lease: LiveLease) -> LiveLease {
        lease.route = on_this_pc_route();
        lease
    }
    fn ready() -> (Arc<LiveState>, String) {
        let state = Arc::new(LiveState::default());
        let id = state.start(true).unwrap();
        state.set_sharing(true);
        state.ingest(&id, &update(1, 7., "Ja", false));
        (state, id)
    }
    fn request(id: &str, request_id: &str) -> AskRequest {
        AskRequest {
            live_reference_scope: None,
            request_id: request_id.into(),
            owner: ConversationOwner::Live(id.into()),
            search: SearchRequest {
                scope: KnowledgeScope::Live {
                    session_id: id.into(),
                },
                query: "What was confirmed?".into(),
                document_ids: vec![],
                mode: SearchMode::Keyword,
            },
        }
    }
    async fn pool() -> sqlx::SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        pool
    }
    async fn enabled_pool(state: &LiveState) -> sqlx::SqlitePool {
        let pool = pool().await;
        save_sharing(&pool, state, true).await.unwrap();
        pool
    }
    #[test]
    fn partial_segments_excluded() {
        let (state, id) = ready();
        state.ingest(&id, &update(2, 12., "Pending hypothesis", true));
        let snapshot = state.snapshot(&id).unwrap();
        assert_eq!(snapshot.segments.len(), 1);
        assert_eq!(
            snapshot.segments[0].text, "Ja",
            "Short low-confidence finalized words must survive"
        );
        assert_eq!(snapshot.finalized_through_seconds, 7.);
    }
    #[test]
    fn context_uses_last_ten_minutes() {
        let (state, id) = ready();
        state.ingest(&id, &update(2, 500., "Boundary", false));
        state.ingest(&id, &update(3, 1100., "Recent", false));
        let snapshot = state.snapshot(&id).unwrap();
        assert_eq!(
            snapshot
                .segments
                .iter()
                .map(|s| s.sequence_id)
                .collect::<Vec<_>>(),
            vec![2, 3]
        );
        assert_eq!(snapshot.finalized_through_seconds, 1100.);
    }
    #[test]
    fn realistic_hour_keeps_only_recent_finalized_context() {
        let (state, id) = ready();
        for sequence in 2..=601 {
            state.ingest(
                &id,
                &update(
                    sequence,
                    (sequence - 1) as f64 * 6.,
                    "Public synthetic meeting decision",
                    false,
                ),
            );
        }
        let snapshot = state.snapshot(&id).unwrap();
        assert_eq!(snapshot.finalized_through_seconds, 3600.);
        assert_eq!(snapshot.segments.first().unwrap().sequence_id, 501);
        assert_eq!(snapshot.segments.last().unwrap().sequence_id, 601);
        assert_eq!(snapshot.segments.len(), 101);
    }
    #[test]
    fn failed_start_clears_live_state_without_clearing_remembered_consent() {
        let state = Arc::new(LiveState::default());
        state.set_sharing(true);
        let startup = state.prepare(true).unwrap();
        let id = startup.session_id.clone();
        assert!(state.snapshot(&id).is_ok());
        drop(startup);
        assert!(state.snapshot(&id).is_err());
        assert!(state.sharing());
        let next = state.prepare(true).unwrap().commit();
        assert_ne!(id, next);
        assert!(state.snapshot(&next).is_ok());
    }
    #[test]
    fn audio_only_has_no_live_context() {
        let state = Arc::new(LiveState::default());
        let id = state.start(false).unwrap();
        state.set_sharing(true);
        state.ingest(&id, &update(1, 7., "Unrelated", false));
        assert!(state.snapshot(&id).unwrap().segments.is_empty());
        assert!(state
            .claim(&id, &uuid::Uuid::new_v4().to_string(), "openai")
            .unwrap_err()
            .contains("Audio-only"));
    }
    #[test]
    fn local_builtin_rejected_during_capture() {
        let (state, id) = ready();
        assert!(state
            .claim(&id, &uuid::Uuid::new_v4().to_string(), "builtin-ai")
            .unwrap_err()
            .contains("after recording"));
    }
    #[test]
    fn every_recording_has_a_fresh_uuid_and_rejects_old_ingestion() {
        let (state, first) = ready();
        assert_eq!(uuid::Uuid::parse_str(&first).unwrap().to_string(), first);
        let _ = state.stop();
        let second = state.start(true).unwrap();
        assert_ne!(first, second);
        state.ingest(&first, &update(9, 15., "Late old result", false));
        assert!(state.snapshot(&second).unwrap().segments.is_empty());
    }
    #[test]
    fn one_request_in_flight_and_thirty_second_deadline() {
        let (state, id) = ready();
        let now = tokio::time::Instant::now();
        let lease = state
            .claim(&id, &uuid::Uuid::new_v4().to_string(), "openai")
            .unwrap();
        assert!(lease.deadline >= now + Duration::from_secs(30));
        assert!(lease.deadline < now + Duration::from_secs(31));
        assert!(state
            .claim(&id, &uuid::Uuid::new_v4().to_string(), "openai")
            .is_err());
        drop(lease);
        assert!(state
            .claim(&id, &uuid::Uuid::new_v4().to_string(), "openai")
            .is_ok());
    }
    #[test]
    fn live_sharing_is_independent_off_by_default_and_revocation_cancels() {
        let state = Arc::new(LiveState::default());
        let id = state.start(true).unwrap();
        state.ingest(&id, &update(1, 7., "Ja", false));
        assert!(!state.sharing());
        assert!(state
            .claim(&id, &uuid::Uuid::new_v4().to_string(), "openai")
            .is_err());
        state.set_sharing(true);
        assert!(!state.document_sharing(&id).unwrap());
        let lease = state
            .claim(&id, &uuid::Uuid::new_v4().to_string(), "openai")
            .unwrap();
        state.set_sharing(false);
        assert!(lease.token.is_cancelled());
        assert!(state.validate(&lease, false).is_err());
        assert_eq!(state.snapshot(&id).unwrap().segments[0].text, "Ja");
    }
    #[test]
    fn document_permission_is_separate_and_session_specific() {
        let (state, id) = ready();
        state.set_document_sharing(&id, true).unwrap();
        assert!(state.document_sharing(&id).unwrap());
        let lease = state
            .claim(&id, &uuid::Uuid::new_v4().to_string(), "openai")
            .unwrap();
        state.set_document_sharing(&id, false).unwrap();
        assert!(lease.token.is_cancelled());
        let _ = state.stop();
        let second = state.start(true).unwrap();
        assert!(state.sharing(), "Remembered live opt-in survives sessions");
        assert!(!state.document_sharing(&second).unwrap());
        assert!(state.set_document_sharing(&id, true).is_err());
    }
    #[test]
    fn old_session_reply_discarded() {
        let (state, id) = ready();
        let lease = state
            .claim(&id, &uuid::Uuid::new_v4().to_string(), "openai")
            .unwrap();
        let _ = state.stop();
        let _second = state.start(true).unwrap();
        assert!(lease.token.is_cancelled());
        assert!(state.validate(&lease, false).is_err());
    }
    #[test]
    fn context_has_hard_byte_and_segment_caps() {
        let (state, id) = ready();
        for sequence in 2..1500 {
            state.ingest(&id, &update(sequence, 10., &"ü".repeat(2048), false));
        }
        let snapshot = state.snapshot(&id).unwrap();
        assert!(snapshot.segments.len() <= 1024);
        assert!(
            snapshot
                .segments
                .iter()
                .map(|s| s.text.len())
                .sum::<usize>()
                <= 256 * 1024
        );
        assert!(snapshot.segments.iter().all(|s| s.text.len() <= 2048));
        assert!(
            snapshot.transcription_incomplete,
            "Truncated live context must be disclosed"
        );
    }
    #[tokio::test]
    async fn stop_does_not_wait_for_provider() {
        let (state, id) = ready();
        let pool = enabled_pool(&state).await;
        let request_id = uuid::Uuid::new_v4().to_string();
        let lease = state.claim(&id, &request_id, "openai").unwrap();
        let token = lease.token.clone();
        let task_state = state.clone();
        let (started, started_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            answer(
                &pool,
                &task_state,
                request(&id, &request_id),
                on_this_pc(lease),
                8192,
                move |_, _| async move {
                    let _ = started.send(());
                    std::future::pending::<Result<ConfiguredTextReply, String>>().await
                },
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(1), started_rx)
            .await
            .unwrap()
            .unwrap();
        let before = std::time::Instant::now();
        let _ = state.stop();
        assert!(before.elapsed() < Duration::from_millis(100));
        assert!(token.is_cancelled());
        assert!(tokio::time::timeout(Duration::from_millis(100), task)
            .await
            .unwrap()
            .unwrap()
            .is_err());
    }
    #[tokio::test]
    async fn request_deadline_bounds_a_never_ending_provider() {
        let (state, id) = ready();
        let pool = enabled_pool(&state).await;
        let request_id = uuid::Uuid::new_v4().to_string();
        let mut lease = state.claim(&id, &request_id, "openai").unwrap();
        lease.deadline = tokio::time::Instant::now() + Duration::from_millis(20);
        let result = tokio::time::timeout(
            Duration::from_millis(200),
            answer(
                &pool,
                &state,
                request(&id, &request_id),
                on_this_pc(lease),
                8192,
                |_, _| std::future::pending::<Result<ConfiguredTextReply, String>>(),
            ),
        )
        .await
        .unwrap();
        assert!(result.unwrap_err().contains("deadline"));
    }
    #[tokio::test]
    async fn live_history_is_never_persisted_and_clears_on_stop() {
        let (state, id) = ready();
        let pool = enabled_pool(&state).await;
        let request_id = uuid::Uuid::new_v4().to_string();
        let lease = state.claim(&id, &request_id, "openai").unwrap();
        let reply = answer(
            &pool,
            &state,
            request(&id, &request_id),
            on_this_pc(lease),
            8192,
            |prompt, _| async move {
                let value: serde_json::Value = serde_json::from_str(&prompt).unwrap();
                assert_eq!(value["live_context"]["finalized_through_seconds"], 7.);
                Ok(ConfiguredTextReply {
                    text: "Confirmed [K1]".into(),
                    provider: "openai".into(),
                    model: "synthetic".into(),
                })
            },
        )
        .await
        .unwrap();
        assert_eq!(reply.evidence.len(), 1);
        let context = reply.live_context.as_ref().unwrap();
        assert_eq!(context.session_id, id);
        assert_eq!(context.finalized_through_seconds, 7.);
        assert!(!context.transcription_incomplete);
        assert_eq!(state.history(&id).unwrap().len(), 2);
        let selected = state.select_note(&id, &reply.message_id).unwrap();
        assert_eq!(selected.answer.provider, "openai");
        assert_eq!(selected.answer.context.finalized_through_seconds, 7.);
        assert_eq!(selected.answer.citations.len(), 1);
        assert!(selected.dependencies.is_empty());
        assert!(state.select_note(&id, &request_id).is_err());
        for table in [
            "knowledge_owners",
            "knowledge_requests",
            "knowledge_messages",
            "knowledge_request_evidence",
            "knowledge_request_sources",
            "knowledge_document_permissions",
            "saved_live_answers",
            "saved_live_answer_dependencies",
        ] {
            let count: i64 = sqlx::query_scalar(&format!("SELECT COUNT(*) FROM {table}"))
                .fetch_one(&pool)
                .await
                .unwrap();
            assert_eq!(count, 0, "Live state must not create durable {table}");
        }
        let _ = state.stop();
        assert!(state.history(&id).is_err());
        assert!(state.select_note(&id, &reply.message_id).is_err());
        let second = state.start(true).unwrap();
        assert!(state.history(&second).unwrap().is_empty());
        assert!(state.select_note(&second, &reply.message_id).is_err());
    }
    #[tokio::test]
    async fn remembered_consent_is_off_by_default_persists_and_reloads_independently() {
        let pool = pool().await;
        let state = LiveState::default();
        assert!(!load_sharing(&pool, &state).await.unwrap());
        save_sharing(&pool, &state, true).await.unwrap();
        let restarted = LiveState::default();
        assert!(load_sharing(&pool, &restarted).await.unwrap());
        assert!(restarted.sharing());
        let id = restarted.start(true).unwrap();
        assert!(!restarted.document_sharing(&id).unwrap());
        save_sharing(&pool, &restarted, false).await.unwrap();
        assert!(!load_sharing(&pool, &LiveState::default()).await.unwrap());
        let durable: i64 =
            sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_document_permissions")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(durable, 0);
    }
    #[tokio::test]
    async fn revoked_consent_cancels_a_never_ending_request() {
        let (state, id) = ready();
        let pool = enabled_pool(&state).await;
        let consent_pool = pool.clone();
        let request_id = uuid::Uuid::new_v4().to_string();
        let lease = state.claim(&id, &request_id, "openai").unwrap();
        let task_state = state.clone();
        let (started, started_rx) = tokio::sync::oneshot::channel();
        let task = tokio::spawn(async move {
            answer(
                &pool,
                &task_state,
                request(&id, &request_id),
                on_this_pc(lease),
                8192,
                move |_, _| async move {
                    let _ = started.send(());
                    std::future::pending::<Result<ConfiguredTextReply, String>>().await
                },
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(1), started_rx)
            .await
            .unwrap()
            .unwrap();
        save_sharing(&consent_pool, &state, false).await.unwrap();
        assert!(tokio::time::timeout(Duration::from_millis(100), task)
            .await
            .unwrap()
            .unwrap()
            .is_err());
    }
    #[tokio::test]
    async fn pending_index_cannot_delay_stop() {
        let (state, id) = ready();
        let runtime = super::super::KnowledgeState {
            live: state.clone(),
            ..Default::default()
        };
        runtime
            .scheduler
            .notifications
            .lock()
            .unwrap()
            .notify("meeting:public-fixture".into(), 1)
            .unwrap();
        let _pending_index_lock = runtime.configuration.lock().await;
        assert_eq!(
            crate::audio::recording_commands::stop_live_assistance(&runtime)
                .map(|identity| identity.session_id),
            Some(id.clone())
        );
        assert!(state.snapshot(&id).is_err());
        assert_eq!(
            runtime
                .scheduler
                .notifications
                .lock()
                .unwrap()
                .next()
                .unwrap()
                .source_id,
            "meeting:public-fixture"
        );
    }
    #[tokio::test]
    async fn stale_consent_read_cannot_undo_revocation() {
        let (state, id) = ready();
        let pool = enabled_pool(&state).await;
        let lease = state
            .claim(&id, &uuid::Uuid::new_v4().to_string(), "openai")
            .unwrap();
        let io = state.consent_io.lock().await;
        let load = load_sharing(&pool, &state);
        tokio::pin!(load);
        assert!(tokio::time::timeout(Duration::from_millis(10), &mut load)
            .await
            .is_err());
        let revoke = save_sharing(&pool, &state, false);
        tokio::pin!(revoke);
        assert!(tokio::time::timeout(Duration::from_millis(10), &mut revoke)
            .await
            .is_err());
        assert!(lease.token.is_cancelled());
        assert!(!state.sharing());
        drop(io);
        assert!(
            !load.await.unwrap(),
            "The stale persisted true must not reopen sharing"
        );
        revoke.await.unwrap();
        assert!(!load_sharing(&pool, &state).await.unwrap());
        assert!(state
            .claim(&id, &uuid::Uuid::new_v4().to_string(), "openai")
            .is_err());
    }
    #[tokio::test]
    async fn consent_persistence_failure_is_visible_and_stays_fail_closed() {
        let (state, id) = ready();
        let pool = enabled_pool(&state).await;
        let lease = state
            .claim(&id, &uuid::Uuid::new_v4().to_string(), "openai")
            .unwrap();
        sqlx::query("CREATE TRIGGER deny_live_setting BEFORE UPDATE OF live_text_sharing ON knowledge_settings BEGIN SELECT RAISE(ABORT,'synthetic write failure'); END").execute(&pool).await.unwrap();
        assert!(save_sharing(&pool, &state, false).await.is_err());
        assert!(lease.token.is_cancelled());
        assert!(!load_sharing(&pool, &state).await.unwrap());
        assert!(!state.sharing());
        let durable: bool =
            sqlx::query_scalar("SELECT live_text_sharing=1 FROM knowledge_settings")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(
            durable,
            "Exercise a failed durable revocation rather than a successful write"
        );
    }
    #[tokio::test]
    async fn upgraded_settings_keep_semantic_enablement_but_do_not_enable_live_sharing() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::query("CREATE TABLE knowledge_settings(singleton INTEGER PRIMARY KEY,enabled INTEGER NOT NULL); INSERT INTO knowledge_settings VALUES(1,1)").execute(&pool).await.unwrap();
        sqlx::query(include_str!(
            "../../migrations/20261010000000_live_text_sharing.sql"
        ))
        .execute(&pool)
        .await
        .unwrap();
        let flags: (bool, bool) =
            sqlx::query_as("SELECT enabled=1,live_text_sharing=1 FROM knowledge_settings")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(flags, (true, false));
        assert!(
            sqlx::query("UPDATE knowledge_settings SET live_text_sharing=2")
                .execute(&pool)
                .await
                .is_err()
        );
    }
    #[tokio::test]
    async fn live_owner_scope_mismatch_never_dispatches() {
        let (state, id) = ready();
        let pool = enabled_pool(&state).await;
        let request_id = uuid::Uuid::new_v4().to_string();
        let lease = state.claim(&id, &request_id, "openai").unwrap();
        let mut input = request(&id, &request_id);
        input.search.scope = KnowledgeScope::Live {
            session_id: uuid::Uuid::new_v4().to_string(),
        };
        assert!(answer(
            &pool,
            &state,
            input,
            on_this_pc(lease),
            8192,
            |_, _| async { panic!("Mismatched sessions must never dispatch") }
        )
        .await
        .is_err());
        assert!(state.history(&id).unwrap().is_empty());
    }
    #[tokio::test]
    async fn configured_builtin_branch_is_rejected_before_model_or_durable_work() {
        let runtime = super::super::KnowledgeState::default();
        let id = runtime.live.start(true).unwrap();
        let pool = enabled_pool(&runtime.live).await;
        sqlx::query("INSERT INTO settings(id,provider,model,whisperModel) VALUES('1','builtin-ai','synthetic','tiny')").execute(&pool).await.unwrap();
        let result = super::super::answers::ask(
            &pool,
            &runtime,
            request(&id, &uuid::Uuid::new_v4().to_string()),
            |_| panic!("Built-in AI must never resolve or load during capture"),
        )
        .await;
        assert!(result.unwrap_err().contains("after recording"));
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_requests")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
    }
    #[tokio::test]
    async fn provider_completion_after_session_replacement_cannot_enter_new_history() {
        let (state, id) = ready();
        let pool = enabled_pool(&state).await;
        let request_id = uuid::Uuid::new_v4().to_string();
        let lease = state.claim(&id, &request_id, "openai").unwrap();
        let changing = state.clone();
        let result = answer(
            &pool,
            &state,
            request(&id, &request_id),
            on_this_pc(lease),
            8192,
            move |_, _| async move {
                let _ = changing.stop();
                changing.start(true).unwrap();
                Ok(ConfiguredTextReply {
                    text: "Old completed answer [K1]".into(),
                    provider: "openai".into(),
                    model: "synthetic".into(),
                })
            },
        )
        .await;
        assert!(result.is_err());
        let second = state.current_session_id().unwrap();
        assert_ne!(id, second);
        assert!(state.history(&second).unwrap().is_empty());
    }
    #[tokio::test]
    async fn selected_saved_references_require_independent_live_document_permission() {
        let (pool, document) = super::super::document_context::tests::fixture().await;
        let (state, id) = ready();
        save_sharing(&pool, &state, true).await.unwrap();
        let make_request = |request_id: &str| {
            let mut input = request(&id, request_id);
            input.search.query = "decision_p24".into();
            input.live_reference_scope = Some(MeetingFilter {
                meeting_ids: vec!["aster".into()],
                ..Default::default()
            });
            input.search.document_ids = vec![document.clone()];
            input
        };
        let request_id = uuid::Uuid::new_v4().to_string();
        let lease = state.claim(&id, &request_id, "openai").unwrap();
        assert!(answer(
            &pool,
            &state,
            make_request(&request_id),
            on_this_pc(lease),
            16384,
            |_, _| async { panic!("Document consent is separate from live text sharing") }
        )
        .await
        .is_err());
        // Durable saved-owner consent must not grant this recording permission.
        super::super::document_context::set_sharing(
            &pool,
            &ConversationOwner::Meeting("aster".into()),
            true,
        )
        .await
        .unwrap();
        assert!(!state.document_sharing(&id).unwrap());
        state.set_document_sharing(&id, true).unwrap();
        let request_id = uuid::Uuid::new_v4().to_string();
        let lease = state.claim(&id, &request_id, "openai").unwrap();
        let reply = answer(
            &pool,
            &state,
            make_request(&request_id),
            on_this_pc(lease),
            16384,
            |prompt, _| async move {
                let value: serde_json::Value = serde_json::from_str(&prompt).unwrap();
                assert_eq!(value["document_evidence"].as_array().unwrap().len(), 1);
                assert!(value["document_evidence"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("decision_p24"));
                assert_eq!(value["transcript_evidence"][0]["text"], "Ja");
                Ok(ConfiguredTextReply {
                    text: "Reference decision [K2]".into(),
                    provider: "openai".into(),
                    model: "synthetic".into(),
                })
            },
        )
        .await
        .unwrap();
        assert_eq!(reply.cited_tags, vec![2]);
        assert!(
            matches!(&reply.evidence[1].locator,EvidenceLocator::Document {document_id,..} if document_id == &document)
        );
        assert_eq!(
            super::super::evidence::resolve(&pool, &reply.evidence[1])
                .await
                .unwrap()
                .status,
            super::super::evidence::EvidenceStatus::Current
        );
        let count: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM knowledge_requests")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(count, 0);
    }
    #[tokio::test]
    async fn foreign_and_unselected_saved_references_cannot_enter_live_prompt() {
        let (pool, document) = super::super::document_context::tests::fixture().await;
        let (state, id) = ready();
        save_sharing(&pool, &state, true).await.unwrap();
        state.set_document_sharing(&id, true).unwrap();
        let request_id = uuid::Uuid::new_v4().to_string();
        let lease = state.claim(&id, &request_id, "openai").unwrap();
        let mut foreign = request(&id, &request_id);
        foreign.search.document_ids = vec![document.clone()];
        foreign.live_reference_scope = Some(MeetingFilter {
            meeting_ids: vec!["birch".into()],
            ..Default::default()
        });
        assert!(answer(
            &pool,
            &state,
            foreign,
            on_this_pc(lease),
            16384,
            |_, _| async { panic!("Foreign document must not reach the provider") }
        )
        .await
        .is_err());
        let request_id = uuid::Uuid::new_v4().to_string();
        let lease = state.claim(&id, &request_id, "openai").unwrap();
        let mut unselected = request(&id, &request_id);
        unselected.search.query = "decision_p24".into();
        let reply = answer(
            &pool,
            &state,
            unselected,
            on_this_pc(lease),
            16384,
            |prompt, _| async move {
                let value: serde_json::Value = serde_json::from_str(&prompt).unwrap();
                assert!(value["document_evidence"].as_array().unwrap().is_empty());
                assert!(!prompt.contains("Supplier reference"));
                Ok(ConfiguredTextReply {
                    text: "Not established in the live transcript.".into(),
                    provider: "openai".into(),
                    model: "synthetic".into(),
                })
            },
        )
        .await
        .unwrap();
        assert!(reply
            .evidence
            .iter()
            .all(|e| matches!(e.locator, EvidenceLocator::Live { .. })));
    }
    #[tokio::test]
    async fn detached_selected_reference_discards_provider_completion() {
        let (pool, document) = super::super::document_context::tests::fixture().await;
        let (state, id) = ready();
        save_sharing(&pool, &state, true).await.unwrap();
        state.set_document_sharing(&id, true).unwrap();
        let request_id = uuid::Uuid::new_v4().to_string();
        let lease = state.claim(&id, &request_id, "openai").unwrap();
        let mut input = request(&id, &request_id);
        input.search.query = "decision_p24".into();
        input.search.document_ids = vec![document.clone()];
        input.live_reference_scope = Some(MeetingFilter {
            meeting_ids: vec!["aster".into()],
            ..Default::default()
        });
        let changed_pool = pool.clone();
        let result = answer(
            &pool,
            &state,
            input,
            on_this_pc(lease),
            16384,
            move |_, _| async move {
                super::super::documents::store::detach(&changed_pool, "aster", &document)
                    .await
                    .unwrap();
                Ok(ConfiguredTextReply {
                    text: "Stale reference response [K2]".into(),
                    provider: "openai".into(),
                    model: "synthetic".into(),
                })
            },
        )
        .await;
        assert!(result.is_err());
        assert!(state.history(&id).unwrap().is_empty());
    }

    async fn select_uncited_note(
        pool: &sqlx::SqlitePool,
        state: &Arc<LiveState>,
        session: &str,
        meeting: Option<&str>,
        document: Option<&str>,
    ) -> live_notes::NoteCandidate {
        let request_id = uuid::Uuid::new_v4().to_string();
        let mut input = request(session, &request_id);
        if let Some(meeting) = meeting {
            input.live_reference_scope = Some(MeetingFilter {
                meeting_ids: vec![meeting.into()],
                ..Default::default()
            });
        }
        if let Some(document) = document {
            input.search.document_ids = vec![document.into()];
        }
        input.search.query = if document.is_some() {
            "decision_p24"
        } else {
            "meeting_budget"
        }
        .into();
        let expects_saved_evidence = meeting.is_some();
        let expects_document = document.is_some();
        let reply = answer(
            pool,
            state,
            input,
            on_this_pc(state.claim(session, &request_id, "openai").unwrap()),
            16384,
            |prompt, _| async move {
                assert!(!prompt.contains("Earlier uncited answer."));
                let prompt: serde_json::Value = serde_json::from_str(&prompt).unwrap();
                let section = if expects_document {
                    "document_evidence"
                } else {
                    "transcript_evidence"
                };
                let passages = prompt[section].as_array().unwrap();
                assert_eq!(
                    passages.iter().any(|entry| {
                        entry["text"]
                            .as_str()
                            .unwrap()
                            .contains(if expects_document {
                                "decision_p24"
                            } else {
                                "meeting_budget"
                            })
                    }),
                    expects_saved_evidence
                );
                Ok(ConfiguredTextReply {
                    text: "Earlier uncited answer.".into(),
                    provider: "openai".into(),
                    model: "synthetic".into(),
                })
            },
        )
        .await
        .unwrap();
        assert!(reply.cited_tags.is_empty());
        state.select_note(session, &reply.message_id).unwrap()
    }

    async fn store_note(
        pool: &sqlx::SqlitePool,
        recording: &str,
        note: &live_notes::NoteCandidate,
    ) -> Result<(), String> {
        let mut tx = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        live_notes::store(&mut tx, recording, note).await?;
        tx.commit().await.unwrap();
        Ok(())
    }

    async fn note_exists(pool: &sqlx::SqlitePool, note: &live_notes::NoteCandidate) -> bool {
        sqlx::query_scalar("SELECT EXISTS(SELECT 1 FROM saved_live_answers WHERE id=?)")
            .bind(&note.answer.id)
            .fetch_one(pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn deleting_an_uncited_meeting_source_wins_against_old_note_saves() {
        let (state, session) = ready();
        let pool = enabled_pool(&state).await;
        let add_source = || async {
            sqlx::query("INSERT INTO meetings (id, title, created_at, updated_at) VALUES ('aster', 'Source meeting', '2026-09-01', '2026-09-01')")
                .execute(&pool).await.unwrap();
            sqlx::query(
                "INSERT INTO transcripts (id, meeting_id, transcript, timestamp) VALUES
                ('source-row-a', 'aster', 'The meeting_budget was proposed.', '00:01'),
                ('source-row-b', 'aster', 'The meeting_budget was approved.', '00:02')",
            )
            .execute(&pool)
            .await
            .unwrap();
        };
        add_source().await;
        let saved = select_uncited_note(&pool, &state, &session, Some("aster"), None).await;
        let waiting = select_uncited_note(&pool, &state, &session, Some("aster"), None).await;
        let live_only = select_uncited_note(&pool, &state, &session, None, None).await;
        store_note(&pool, &session, &saved).await.unwrap();
        store_note(&pool, &session, &saved).await.unwrap();
        store_note(&pool, &session, &live_only).await.unwrap();
        let passages: Vec<String> = sqlx::query_scalar(
            "SELECT json_extract(reference_json, '$.locator.transcript_ids[0]')
             FROM saved_live_answer_dependencies WHERE answer_id=? ORDER BY 1",
        )
        .bind(&saved.answer.id)
        .fetch_all(&pool)
        .await
        .unwrap();
        assert_eq!(passages, ["source-row-a", "source-row-b"]);

        let mut deletion = pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
        sqlx::query("DELETE FROM meetings WHERE id='aster'")
            .execute(&mut *deletion)
            .await
            .unwrap();
        let queued = store_note(&pool, &session, &waiting);
        tokio::pin!(queued);
        assert!(futures_util::poll!(&mut queued).is_pending());
        deletion.commit().await.unwrap();
        assert!(queued.await.is_err());
        add_source().await;
        assert!(store_note(&pool, &session, &saved).await.is_err());
        assert!(!note_exists(&pool, &saved).await);
        assert!(!note_exists(&pool, &waiting).await);
        assert!(note_exists(&pool, &live_only).await);
    }

    #[tokio::test]
    async fn shared_document_detach_invalidates_only_the_original_scoped_association() {
        let (pool, document) = super::super::document_context::tests::fixture().await;
        let (state, session) = ready();
        save_sharing(&pool, &state, true).await.unwrap();
        state.set_document_sharing(&session, true).unwrap();
        let attach = || {
            sqlx::query("INSERT INTO knowledge_document_attachments(meeting_id,document_id) VALUES ('birch',?)")
                .bind(&document)
                .execute(&pool)
        };
        attach().await.unwrap();
        let aster =
            select_uncited_note(&pool, &state, &session, Some("aster"), Some(&document)).await;
        let birch =
            select_uncited_note(&pool, &state, &session, Some("birch"), Some(&document)).await;
        store_note(&pool, &session, &aster).await.unwrap();
        store_note(&pool, &session, &birch).await.unwrap();
        let documents = super::super::documents::store::detach(&pool, "birch", &document)
            .await
            .unwrap();
        assert!(documents.is_none());
        assert!(note_exists(&pool, &aster).await);
        assert!(!note_exists(&pool, &birch).await);
        attach().await.unwrap();
        assert!(store_note(&pool, &session, &birch).await.is_err());
        let fresh =
            select_uncited_note(&pool, &state, &session, Some("birch"), Some(&document)).await;
        store_note(&pool, &session, &fresh).await.unwrap();

        super::super::documents::store::delete(&pool, "aster", &document)
            .await
            .unwrap();
        assert!(!note_exists(&pool, &aster).await);
        assert!(!note_exists(&pool, &fresh).await);
    }

    #[test]
    fn live_citations_are_canonical_and_expire_with_the_session() {
        let (state, id) = ready();
        let snapshot = state.snapshot(&id).unwrap();
        let passage = super::super::live_context::passage(&snapshot, &snapshot.segments[0]);
        assert_eq!(
            state.resolve(&passage.evidence).unwrap().status,
            super::super::evidence::EvidenceStatus::Current
        );
        let mut invented = passage.evidence.clone();
        invented.fingerprint = "invented".into();
        assert_eq!(
            state.resolve(&invented).unwrap().status,
            super::super::evidence::EvidenceStatus::Invalid
        );
        let _ = state.stop();
        assert_eq!(
            state.resolve(&passage.evidence).unwrap().status,
            super::super::evidence::EvidenceStatus::Missing
        );
    }
    #[tokio::test]
    async fn live_history_remains_bounded_over_repeated_manual_requests() {
        let (state, id) = ready();
        let pool = enabled_pool(&state).await;
        for _ in 0..40 {
            let request_id = uuid::Uuid::new_v4().to_string();
            let lease = state.claim(&id, &request_id, "openai").unwrap();
            answer(
                &pool,
                &state,
                request(&id, &request_id),
                on_this_pc(lease),
                8192,
                |_, _| async {
                    Ok(ConfiguredTextReply {
                        text: "Public synthetic answer ".repeat(100),
                        provider: "openai".into(),
                        model: "synthetic".into(),
                    })
                },
            )
            .await
            .unwrap();
        }
        let history = state.history(&id).unwrap();
        assert!(history.len() <= 32);
        assert!(serde_json::to_vec(&history).unwrap().len() <= 64 * 1024);
        assert!(!history.is_empty());
    }

    #[tokio::test]
    async fn a_completed_answer_remains_selectable_after_native_chat_history_eviction() {
        let (state, id) = ready();
        let pool = enabled_pool(&state).await;
        let request_id = uuid::Uuid::new_v4().to_string();
        let lease = state.claim(&id, &request_id, "openai").unwrap();
        let reply = answer(
            &pool,
            &state,
            request(&id, &request_id),
            on_this_pc(lease),
            8192,
            |_, _| async {
                Ok(ConfiguredTextReply {
                    text: "\"".repeat(30 * 1024),
                    provider: "openai".into(),
                    model: "synthetic".into(),
                })
            },
        )
        .await
        .unwrap();
        assert!(state.history(&id).unwrap().is_empty());
        assert_eq!(
            state
                .select_note(&id, &reply.message_id)
                .unwrap()
                .answer
                .content,
            reply.content
        );
        state.clear_history(&id).unwrap();
        assert!(state.select_note(&id, &reply.message_id).is_err());
    }
}
