import assert from 'node:assert/strict';
import test from 'node:test';
import { loadTsModule } from './load-ts-module.mjs';
import { deferred, flush } from './hook-harness.mjs';

const { createLiveAssistanceStore } = loadTsModule('src/lib/live-assistance-state.ts');
// Synthetic one-hour bilingual meeting, with a delayed final minute. The UI must
// retain only metadata and submit backend identity, never these transcript bodies.
const hour = Array.from({ length: 720 }, (_, i) => ({
  sequence_id: i + 1,
  text: i % 7 === 0 ? 'Sollen wir die Freigabe am Freitag prüfen? Ja.' : `Public fixture discussion ${i + 1}: review the rollout and unresolved checks.`,
  start_seconds: i * 5,
  end_seconds: (i + 1) * 5,
}));
const nativeGeneration = id => ({ 'session-one': '2', 'session-two': '3', 'session-prior': '1' }[id]);
const snapshot = (id, generation = nativeGeneration(id)) => ({ session_id: id, recording_generation: generation, finalized_through_seconds: 3540,
  segments: hour.filter(segment => segment.end_seconds > 2940 && segment.end_seconds <= 3540),
  transcription_incomplete: true, transcription_available: true });
const document = (id, meeting) => ({ attachment: { id, display_name: 'Public reference', format: 'text',
  file_size: 40, sha256: 'fixture-hash', extraction_status: 'ready', indexing_status: 'ready' }, meeting_ids: [meeting] });
function fixture(overrides = {}, options = {}) {
  let backendId = 'session-one', sequence = 0;
  const requests = [], cancellations = [], registrations = [], timers = new Set(), handlers = new Map(), writes = [];
  const service = {
    liveSnapshot: async () => snapshot(backendId), liveSharing: async () => options.sharing ?? true,
    setLiveSharing: async enabled => { writes.push(['transcript', enabled]); },
    documentSharing: async () => false,
    setDocumentSharing: async (owner, enabled) => { writes.push(['documents', owner.id, enabled]); },
    scopeDocuments: async () => [document('doc-one', 'saved-one')],
    ask: async request => reply(request), cancel: async (id, session) => { cancellations.push([id, session]); },
    ...overrides,
  };
  const owner = createLiveAssistanceStore({
    service: { ...service, ask: request => { requests.push(JSON.parse(JSON.stringify(request))); return service.ask(request); } },
    listen: async (event, callback) => {
      registrations.push(event);
      handlers.set(event, payload => callback({
        ...payload, recording_generation: payload.recording_generation ?? nativeGeneration(payload.session_id),
      }));
      return () => handlers.delete(event);
    },
    interval: callback => { timers.add(callback); return () => timers.delete(callback); },
    uuid: () => `request-${++sequence}`,
  });
  owner.configureProvider('custom-openai', 'fixture-model');
  const disconnect = owner.connect();
  return { owner, requests, cancellations, registrations, timers, handlers, writes,
    async start(id = 'session-one', mode = 'live') { backendId = id; handlers.get('recording-started')?.({ session_id: id, recording_mode: mode }); owner.setRecording('recording'); await flush(); },
    disconnect,
  };
}
function reply(request, overrides = {}) {
  return { request_id: request.request_id, message_id: `answer-${request.request_id}`, content: 'Review remains open.',
    evidence: [], evidence_metadata: [], cited_tags: [], context_links: [], retrieval_mode: 'keyword',
    provider: 'custom-openai', model: 'fixture-model',
    live_context: { session_id: request.owner.id, finalized_through_seconds: 3540, transcription_incomplete: true }, ...overrides };
}
async function active(overrides, options) { const app = fixture(overrides, options); await flush(); await app.start(); return app; }

async function rejectedStartingStore() {
  const checks = []; let started = false;
  const app = fixture({ liveSnapshot: () => {
    if (!started) return Promise.reject(new Error('Public fixture has no active recording'));
    const check = deferred(); checks.push(check); return check.promise;
  } });
  await flush(); app.owner.setRecording('starting'); started = true;
  app.handlers.get('recording-started')({ session_id: 'session-two', recording_generation: '3', recording_mode: 'live' });
  assert.equal(checks.length, 1);
  checks[0].reject(new Error('Public fixture metadata failure')); await flush();
  assert.match(app.owner.getSnapshot().snapshotError ?? '', /verify|retry/i);
  return { app, checks };
}

test('existing Live refresh retries rejected Started verification while starting without automatic provider work', async () => {
  const { app, checks } = await rejectedStartingStore();
  try {
    assert.equal(app.owner.getSnapshot().sessionId, null); assert.equal(app.requests.length, 0);
    const retry = app.owner.refresh();
    assert.equal(checks.length, 2, 'the offered Retry performs a canonical lookup while Starting');
    checks[1].resolve(snapshot('session-two', '3')); await retry; await flush();
    const state = app.owner.getSnapshot();
    assert.equal(state.sessionId, 'session-two'); assert.equal(state.snapshot.transcription_available, true);
    assert.equal(state.snapshot.recording_generation, '3'); assert.equal(state.snapshotError, null);
    assert.equal('segments' in state.snapshot, false); assert.equal(app.requests.length, 0);
    await app.owner.ask('What remains open?'); assert.equal(app.requests.length, 1);
    assert.equal(app.requests[0].owner.id, 'session-two', 'only an explicit action sends a provider request after recovery');
  } finally { app.disconnect(); }
});

test('current native Stop clears a deferred Live retry before the recording-context callback', async () => {
  const { app, checks } = await rejectedStartingStore();
  try {
    const retry = app.owner.refresh(); assert.equal(checks.length, 2);
    app.handlers.get('recording-stopped')({ session_id: 'session-two', recording_generation: '3' });
    // The global recording-context callback has not run: native ownership must suffice.
    assert.equal(app.owner.getSnapshot().sessionId, null); assert.equal(app.owner.getSnapshot().snapshotError, null);
    checks[1].resolve(snapshot('session-two', '3')); await retry; await flush();
    assert.equal(app.owner.getSnapshot().sessionId, null); assert.equal(app.owner.getSnapshot().snapshot, null);
    await app.owner.refresh(); assert.equal(checks.length, 2, 'Stop retires the retry owner synchronously');
    assert.equal(app.requests.length, 0);
  } finally { app.disconnect(); }
});

test('newer Started ownership supersedes a deferred Live retry without accepting its captured old snapshot', async () => {
  const { app, checks } = await rejectedStartingStore();
  try {
    const retry = app.owner.refresh(); assert.equal(checks.length, 2);
    app.handlers.get('recording-started')({ session_id: 'session-newest', recording_generation: '4', recording_mode: 'live' });
    assert.equal(checks.length, 2, 'the direct store keeps one canonical lane during retry and newer Started');
    checks[1].resolve(snapshot('session-two', '3')); await retry; await flush();
    assert.equal(app.owner.getSnapshot().sessionId, null, 'the captured older retry cannot adopt a session');
    assert.equal(checks.length, 3, 'the newest producer receives a fresh canonical lookup');
    checks[2].resolve(snapshot('session-newest', '4')); await flush();
    assert.equal(app.owner.getSnapshot().sessionId, 'session-newest');
    assert.equal(app.owner.getSnapshot().snapshot.recording_generation, '4'); assert.equal(app.requests.length, 0);
    app.handlers.get('recording-stopped')({ session_id: 'session-two', recording_generation: '3' });
    assert.equal(app.owner.getSnapshot().sessionId, 'session-newest');
    app.handlers.get('recording-stopped')({ session_id: 'session-newest', recording_generation: '4' });
    assert.equal(app.owner.getSnapshot().sessionId, null);
  } finally { app.disconnect(); }
});

test('Live retry clicks and failures stay bounded and recovery still requires the exact producer pair', async () => {
  const { app, checks } = await rejectedStartingStore();
  try {
    const retries = Array.from({ length: 32 }, () => app.owner.refresh());
    assert.equal(checks.length, 2, 'manual Retry clicks do not queue another lookup behind the in-flight retry');
    checks[1].reject(new Error('Public fixture second metadata failure')); await Promise.all(retries); await flush();
    assert.equal(checks.length, 2, 'settled rejection requires another explicit Retry, with no automatic storm');
    assert.equal(app.owner.getSnapshot().sessionId, null); assert.match(app.owner.getSnapshot().snapshotError ?? '', /verify|retry/i);
    const mismatch = app.owner.refresh(); assert.equal(checks.length, 3);
    checks[2].resolve(snapshot('session-two', '4')); await mismatch; await flush();
    assert.equal(app.owner.getSnapshot().sessionId, null, 'matching UUID with another generation is insufficient');
    const recovery = app.owner.refresh(); assert.equal(checks.length, 4);
    checks[3].resolve(snapshot('session-two', '3')); await recovery; await flush();
    assert.equal(app.owner.getSnapshot().sessionId, 'session-two'); assert.equal(app.owner.getSnapshot().snapshotError, null);
    assert.equal(app.requests.length, 0);
  } finally { app.disconnect(); }
});

test('route_change_does_not_duplicate_listener', async () => {
  const answer = deferred(); const app = await active({ ask: () => answer.promise });
  try {
    const home = app.owner.subscribe(() => {}); const pending = app.owner.ask('Decision?');
    home(); const settings = app.owner.subscribe(() => {}); settings(); const homeAgain = app.owner.subscribe(() => {});
    assert.equal(app.registrations.filter(event => event === 'recording-started').length, 1);
    assert.equal(app.registrations.filter(event => event === 'recording-stopped').length, 1);
    assert.equal(app.registrations.includes('transcript-update'), false);
    assert.equal(app.requests.length, 1);
    answer.resolve(reply(app.requests[0])); await pending;
    assert.equal(app.owner.getSnapshot().messages.length, 1, 'route changes preserve the global request'); homeAgain();
  } finally { app.disconnect(); }
  assert.equal(app.handlers.size, 0); assert.equal(app.timers.size, 0);
});

test('stop_clears_live_messages', async () => {
  const answer = deferred(); let deferAnswer = false;
  const app = await active({ ask: request => deferAnswer ? answer.promise : Promise.resolve(reply(request)) });
  try {
    await app.owner.ask('Summarize so far'); assert.equal(app.owner.getSnapshot().messages.length, 1);
    await app.owner.setDocumentSharing(true); await app.owner.setReferences(['saved-one'], ['doc-one']);
    deferAnswer = true; const pending = app.owner.ask('What remains open?');
    app.owner.setRecording('stopping'); app.owner.setRecording('stopping');
    const state = app.owner.getSnapshot();
    assert.equal(state.sessionId, null); assert.equal(state.messages.length, 0); assert.equal(state.snapshot, null);
    assert.equal(state.pending, false); assert.equal(state.documentSharing, false); assert.equal(state.documentIds.length, 0);
    assert.equal(app.cancellations.length, 1, 'repeated Stop only signals once, before recording-stopped');
    answer.resolve(reply(app.requests.at(-1))); await pending; assert.equal(app.owner.getSnapshot().messages.length, 0);
  } finally { app.disconnect(); }
});

test('second_session_cannot_receive_first_reply', async () => {
  const first = deferred(); const app = await active({ ask: request => request.owner.id === 'session-one' ? first.promise : Promise.resolve(reply(request)) });
  try {
    const old = app.owner.ask('Old question'); assert.equal(app.requests.length, 1); app.owner.setRecording('stopping'); await app.start('session-two');
    await app.owner.ask('Current question'); first.resolve(reply(app.requests[0])); await old;
    assert.equal(app.owner.getSnapshot().sessionId, 'session-two'); assert.equal(app.owner.getSnapshot().messages.length, 1);
    assert.equal(app.owner.getSnapshot().messages[0].question, 'Current question');
    app.handlers.get('recording-stopped')?.({ session_id: 'session-one' });
    assert.equal(app.owner.getSnapshot().sessionId, 'session-two', 'late Stop event cannot clear the replacement');
  } finally { app.disconnect(); }
});

test('repeated_action_sends_once', async () => {
  const answer = deferred(); const app = await active({ ask: () => answer.promise });
  try {
    const first = app.owner.ask('Summarize so far'); const repeated = app.owner.ask('Summarize so far'); const different = app.owner.ask('List open questions');
    assert.equal(app.requests.length, 1); assert.equal(app.owner.getSnapshot().pending, true);
    answer.resolve(reply(app.requests[0])); await Promise.all([first, repeated, different]);
    assert.equal(app.owner.getSnapshot().messages.length, 1); assert.equal(app.owner.getSnapshot().pending, false);
  } finally { app.disconnect(); }
});

test('backlog_timestamp_stays_visible', async () => {
  const app = await active({ ask: async () => { throw 'provider failure'; } });
  try {
    const state = app.owner.getSnapshot(); assert.ok(state.snapshot, 'finalized backend metadata is available'); assert.equal(state.snapshot.finalized_through_seconds, 3540);
    assert.equal(state.snapshot.transcription_incomplete, true); assert.equal('segments' in state.snapshot, false);
    await app.owner.ask('What remains open?'); assert.match(app.owner.getSnapshot().error, /assistance|provider/i);
    assert.equal(app.owner.getSnapshot().snapshot.finalized_through_seconds, 3540);
    assert.equal(app.owner.getSnapshot().snapshot.transcription_incomplete, true);
  } finally { app.disconnect(); }
});

test('remembered transcript consent and session document consent are independent', async () => {
  const app = await active({}, { sharing: false });
  try {
    assert.equal(app.owner.getSnapshot().transcriptSharing, false);
    await app.owner.setDocumentSharing(true); await app.owner.ask('Question'); assert.equal(app.requests.length, 0);
    await app.owner.setTranscriptSharing(true); await app.owner.ask('Question'); assert.equal(app.requests.length, 1);
    assert.deepEqual(app.writes, [['documents', 'session-one', true], ['transcript', true]]);
    app.owner.setRecording('stopping'); await app.start('session-two');
    assert.equal(app.owner.getSnapshot().transcriptSharing, true); assert.equal(app.owner.getSnapshot().documentSharing, false);
  } finally { app.disconnect(); }
});

test('reference selection is explicit and never submits UI transcript bodies', async () => {
  const app = await active();
  try {
    await app.owner.setReferences(['saved-one'], ['doc-one', 'unselected-document']);
    await app.owner.ask('Decision?');
    assert.equal(app.requests.length, 1);
    assert.deepEqual(app.requests[0].search.document_ids, [], 'document permission defaults off');
    await app.owner.setDocumentSharing(true); await app.owner.setReferences(['saved-one'], ['doc-one', 'unselected-document']); await app.owner.ask('Decision?');
    const request = app.requests[1]; assert.deepEqual(request.owner, { kind: 'live', id: 'session-one' });
    assert.deepEqual(request.search, { scope: { kind: 'live', session_id: 'session-one' }, query: 'Decision?', document_ids: ['doc-one'], mode: 'keyword' });
    assert.deepEqual(request.live_reference_scope, { all_meetings: false, meeting_ids: ['saved-one'], tags: [], tag_mode: 'any', untagged: false, from: null, to: null });
    assert.equal(JSON.stringify(request).includes('Public fixture discussion'), false);
    await app.owner.setReferences([], ['doc-one']); await app.owner.ask('Current recording only');
    assert.equal('live_reference_scope' in app.requests[2], false); assert.deepEqual(app.requests[2].search.document_ids, []);
  } finally { app.disconnect(); }
});

test('consent revocation rejects late completion and failed persistence stays disabled', async () => {
  const answer = deferred(), permission = deferred();
  const app = await active({ ask: () => answer.promise, setLiveSharing: () => permission.promise });
  try {
    const ask = app.owner.ask('Decision?'); const revoke = app.owner.setTranscriptSharing(false);
    assert.equal(app.owner.getSnapshot().pending, false); assert.equal(app.owner.getSnapshot().transcriptSharing, false);
    assert.equal(app.cancellations.length, 1); answer.resolve(reply(app.requests[0])); await ask;
    permission.reject('write failed'); await revoke; assert.equal(app.owner.getSnapshot().messages.length, 0);
    assert.equal(app.owner.getSnapshot().transcriptSharing, false); assert.match(app.owner.getSnapshot().error, /sharing/i);
  } finally { app.disconnect(); }
});

test('failed enable and stale consent initialization cannot enable sharing', async () => {
  const initial = deferred(); const app = fixture({ liveSharing: () => initial.promise, setLiveSharing: async () => { throw 'write failed'; } });
  try {
    await app.start(); await app.owner.setTranscriptSharing(true); initial.resolve(true); await flush();
    assert.equal(app.owner.getSnapshot().transcriptSharing, false); assert.match(app.owner.getSnapshot().error, /sharing/i);
    await app.owner.ask('Decision?'); assert.equal(app.requests.length, 0);
  } finally { app.disconnect(); }
});

test('provider and cancellation errors preserve recording metadata and allow manual retry', async () => {
  let fail = true; const answer = deferred();
  const app = await active({ ask: request => fail ? Promise.reject('provider failure') : answer.promise,
    cancel: async () => { throw 'cancel failed'; } });
  try {
    await app.owner.ask('Decision?'); assert.equal(app.owner.getSnapshot().pending, false); assert.equal(app.owner.getSnapshot().sessionId, 'session-one');
    assert.match(app.owner.getSnapshot().error, /assistance|provider/i); fail = false;
    const next = app.owner.ask('Decision?'); app.owner.cancel(); await flush();
    assert.equal(app.owner.getSnapshot().pending, false); assert.match(app.owner.getSnapshot().error, /cancel/i);
    assert.equal(app.owner.getSnapshot().snapshot.finalized_through_seconds, 3540);
    answer.resolve(reply(app.requests[1])); await next; assert.equal(app.owner.getSnapshot().messages.length, 0);
  } finally { app.disconnect(); }
});

test('snapshot, references and permission operations cannot restore a stopped session', async () => {
  const read = deferred(), docs = deferred(), permission = deferred(); let slow = false;
  const app = await active({ liveSnapshot: () => slow ? read.promise : Promise.resolve(snapshot('session-one')),
    scopeDocuments: () => docs.promise, setDocumentSharing: () => permission.promise });
  try {
    assert.equal(app.owner.getSnapshot().sessionId, 'session-one');
    slow = true; const refresh = app.owner.refresh(); const references = app.owner.setReferences(['saved-one'], ['doc-one']); const sharing = app.owner.setDocumentSharing(true);
    app.owner.setRecording('stopping'); read.resolve(snapshot('session-one')); docs.resolve([document('doc-one', 'saved-one')]); permission.resolve();
    await Promise.all([refresh, references, sharing]); assert.equal(app.owner.getSnapshot().sessionId, null);
    assert.equal(app.owner.getSnapshot().snapshot, null); assert.equal(app.owner.getSnapshot().documentIds.length, 0); assert.equal(app.owner.getSnapshot().documentSharing, false);
  } finally { app.disconnect(); }
});

test('mismatched request and session replies are rejected without an assistant message', async () => {
  for (const mismatch of ['request', 'session']) {
    const app = await active({ ask: request => Promise.resolve(reply(request, mismatch === 'request' ? { request_id: 'foreign-request' } : { live_context: { session_id: 'foreign-session', finalized_through_seconds: 3540, transcription_incomplete: true } })) });
    try { await app.owner.ask('Decision?'); assert.equal(app.owner.getSnapshot().messages.length, 0); assert.match(app.owner.getSnapshot().error, /session|reply/i); }
    finally { app.disconnect(); }
  }
});

test('audio-only and Built-in AI never dispatch a live provider request', async () => {
  const app = await active({ liveSnapshot: async () => ({ ...snapshot('session-one'), segments: [], transcription_available: false }) });
  try {
    await app.owner.ask('Decision?'); assert.equal(app.requests.length, 0); assert.match(app.owner.getSnapshot().error, /transcript|audio/i);
    app.owner.configureProvider('builtin-ai', 'local-model'); await app.owner.ask('Decision?'); assert.equal(app.requests.length, 0);
    assert.match(app.owner.getSnapshot().error, /Built-in AI|recording/i);
  } finally { app.disconnect(); }
});

test('provider change cancels an in-flight answer and bounded ephemeral history does not grow indefinitely', async () => {
  const answer = deferred(); let slow = true;
  const app = await active({ ask: request => slow ? answer.promise : Promise.resolve(reply(request)) });
  try {
    const first = app.owner.ask('Decision?'); app.owner.configureProvider('ollama', 'other-model');
    assert.equal(app.cancellations.length, 1); answer.resolve(reply(app.requests[0])); await first;
    assert.equal(app.owner.getSnapshot().messages.length, 0); slow = false;
    for (let i = 0; i < 80; i++) await app.owner.ask(`Question ${i}?`);
    assert.ok(app.owner.getSnapshot().messages.length > 0); assert.ok(app.owner.getSnapshot().messages.length <= 32);
  } finally { app.disconnect(); }
});

test('disconnect releases registrations that finish after cleanup and rejects pending replies', async () => {
  const subscriptions = [], answer = deferred(); let released = 0;
  const app = fixture({ ask: () => answer.promise }); await flush(); await app.start();
  const pending = app.owner.ask('Decision?'); assert.equal(app.requests.length, 1); app.disconnect(); answer.resolve(reply(app.requests[0])); await pending;
  assert.equal(app.owner.getSnapshot().messages.length, 0); assert.equal(app.handlers.size, 0); assert.equal(app.timers.size, 0);
  const owner = createLiveAssistanceStore({ service: { liveSharing: async () => false, liveSnapshot: async () => { throw 'not recording'; } },
    listen: () => { const late = deferred(); subscriptions.push(late); return late.promise; }, interval: () => () => {}, uuid: () => 'unused' });
  const cleanup = owner.connect(); cleanup(); subscriptions.forEach(subscription => subscription.resolve(() => released++)); await flush();
  assert.equal(subscriptions.length, 2); assert.equal(released, 2);
});

test('a duplicate start after first Stop cannot revive Live, but a fresh backend session can start', async () => {
  const app = await active();
  try {
    await app.owner.ask('Before Stop');
    app.owner.setRecording('stopping');
    // Native Stop has not run yet: its old snapshot is still readable.
    app.handlers.get('recording-started')({ session_id: 'session-one', recording_mode: 'live' });
    await flush();
    assert.equal(app.owner.getSnapshot().sessionId, null, 'first Stop is final even while the native snapshot remains old');
    assert.equal(app.owner.getSnapshot().snapshot, null);
    await app.owner.ask('After Stop'); assert.equal(app.requests.length, 1);
    app.owner.setRecording('starting'); await app.start('session-two');
    assert.equal(app.owner.getSnapshot().sessionId, 'session-two');
    await app.owner.ask('Fresh recording'); assert.equal(app.requests.at(-1).owner.id, 'session-two');
  } finally { app.disconnect(); }
});

test('a prior start followed by its Stop cannot replace the authoritative current Live session', async () => {
  const app = await active();
  try {
    app.owner.setRecording('stopping'); app.owner.setRecording('starting'); await app.start('session-two');
    await app.owner.ask('Current answer');
    app.handlers.get('recording-started')({ session_id: 'session-one', recording_mode: 'audio_only' });
    await flush();
    app.handlers.get('recording-stopped')({ session_id: 'session-one' });
    assert.equal(app.owner.getSnapshot().sessionId, 'session-two');
    assert.equal(app.owner.getSnapshot().messages[0].question, 'Current answer');
    assert.equal(app.owner.getSnapshot().snapshot.session_id, 'session-two');
    await app.owner.ask('Still current'); assert.equal(app.requests.at(-1).owner.id, 'session-two');
  } finally { app.disconnect(); }
});

test('a delayed start identity check cannot complete after first Stop', async () => {
  const check = deferred(); let delayed = false;
  const app = await active({ liveSnapshot: () => delayed ? check.promise : Promise.resolve(snapshot('session-one')) });
  try {
    delayed = true;
    app.handlers.get('recording-started')({ session_id: 'session-one', recording_mode: 'live' });
    app.owner.setRecording('stopping'); check.resolve(snapshot('session-one')); await flush();
    assert.equal(app.owner.getSnapshot().sessionId, null); assert.equal(app.owner.getSnapshot().snapshot, null);
  } finally { app.disconnect(); }
});

test('an oversized newest reply shows an actionable error and preserves bounded previous answers', async () => {
  let oversized = false;
  const app = await active({ ask: async request => reply(request, { content: oversized ? '界'.repeat(24000) : 'Previous usable answer' }) });
  try {
    await app.owner.ask('Previous question'); oversized = true;
    await app.owner.ask('Large question');
    const state = app.owner.getSnapshot();
    assert.equal(state.pending, false); assert.match(state.error, /answer.*(large|size)|shorter|narrower/i);
    assert.equal(state.messages.length, 1); assert.equal(state.messages[0].question, 'Previous question');
    assert.ok(Buffer.byteLength(JSON.stringify(state.messages), 'utf8') <= 65536);
    oversized = false; await app.owner.ask('Narrower question');
    assert.equal(app.owner.getSnapshot().error, null); assert.equal(app.owner.getSnapshot().messages.at(-1).question, 'Narrower question');
  } finally { app.disconnect(); }
});

test('byte-budget eviction keeps the newest fitting reply and drops only older entries', async () => {
  const app = await active({ ask: async request => reply(request, { content: '界'.repeat(8000) }) });
  try {
    for (let i = 0; i < 4; i++) await app.owner.ask(`Question ${i}`);
    const state = app.owner.getSnapshot();
    assert.equal(state.error, null); assert.equal(state.pending, false);
    assert.deepEqual(Array.from(state.messages, entry => entry.question), ['Question 2', 'Question 3']);
    assert.ok(Buffer.byteLength(JSON.stringify(state.messages), 'utf8') <= 65536);
  } finally { app.disconnect(); }
});

test('a pending current native Stop clears Live before its recording-context callback', async () => {
  const replacement = deferred(); const older = deferred();
  let read = Promise.resolve(snapshot('session-one'));
  const app = await active({ liveSnapshot: () => read });
  try {
    app.owner.setRecording('stopping'); app.owner.setRecording('starting');
    read = replacement.promise;
    app.handlers.get('recording-started')({ session_id: 'session-two', recording_generation: '3', recording_mode: 'live' });
    read = older.promise;
    app.handlers.get('recording-started')({ session_id: 'session-prior', recording_generation: '1', recording_mode: 'live' });
    older.resolve(snapshot('session-two')); await flush();
    app.handlers.get('recording-stopped')({ session_id: 'session-two', recording_generation: '3' });
    // No setRecording('stopping') callback is supplied for this native Stop.
    replacement.resolve(snapshot('session-two')); await flush();
    assert.equal(app.owner.getSnapshot().sessionId, null, 'current Stop must invalidate the pending native adoption directly');
    assert.equal(app.owner.getSnapshot().snapshot, null); assert.equal(app.owner.getSnapshot().messages.length, 0);
  } finally { app.disconnect(); }
});

test('an older captured canonical snapshot cannot adopt Live after a newer native Started generation', async () => {
  const older = deferred(); const replacement = deferred(); let read;
  const app = fixture({ liveSnapshot: () => read ?? Promise.reject('No active recording') });
  await flush();
  try {
    app.owner.setRecording('starting');
    // The older producer's canonical snapshot was captured before the newer
    // start, but its RPC result arrives after the newer native event.
    read = older.promise;
    app.handlers.get('recording-started')({ session_id: 'session-prior', recording_generation: '1', recording_mode: 'live' });
    read = replacement.promise;
    app.handlers.get('recording-started')({ session_id: 'session-two', recording_generation: '3', recording_mode: 'live' });
    older.resolve(snapshot('session-prior', '1')); await flush();
    assert.equal(app.owner.getSnapshot().sessionId, null, 'the newer generation must invalidate older canonical completion');
    replacement.resolve(snapshot('session-two')); await flush();
    assert.equal(app.owner.getSnapshot().sessionId, 'session-two');
    assert.equal(app.owner.getSnapshot().snapshot.recording_generation, '3');
  } finally { app.disconnect(); }
});

test('a native Started burst keeps one Live canonical check in flight and coalesces the newest producer', async () => {
  const check = deferred(); let delayed = false; let lookups = 0;
  const app = fixture({ liveSnapshot: () => {
    if (!delayed) return Promise.reject('No active recording');
    lookups++; return check.promise;
  } });
  await flush();
  try {
    app.owner.setRecording('starting'); delayed = true;
    for (let generation = 1; generation <= 32; generation++) {
      app.handlers.get('recording-started')({ session_id: `session-${generation}`, recording_generation: String(generation), recording_mode: 'live' });
    }
    assert.equal(lookups, 1, 'a native event burst must not create an unbounded snapshot backlog');
    check.resolve(snapshot('session-32', '32')); await flush();
    assert.equal(lookups, 2, 'only the first check and newest coalesced check may run');
    assert.equal(app.owner.getSnapshot().sessionId, 'session-32');
    assert.equal(app.owner.getSnapshot().snapshot.recording_generation, '32');
  } finally { app.disconnect(); }
});

test('identical 5s snapshot polls do not notify subscribers while scalar changes and error recovery do', async () => {
  let finalized = 120;
  let incomplete = true;
  let failRead = false;
  const app = await active({
    liveSnapshot: async () => {
      if (failRead) throw new Error('Transient read failure');
      return {
        ...snapshot('session-one'),
        finalized_through_seconds: finalized,
        transcription_incomplete: incomplete,
      };
    },
  });
  try {
    let notifications = 0;
    const unsubscribe = app.owner.subscribe(() => { notifications++; });
    await flush();
    notifications = 0;

    // Identical poll must not trigger React subscriber notifications.
    await app.owner.refresh();
    assert.equal(notifications, 0, 'identical snapshot metadata must not notify subscribers');

    // A scalar change must notify subscribers.
    finalized = 125;
    await app.owner.refresh();
    assert.equal(notifications, 1);
    assert.equal(app.owner.getSnapshot().snapshot.finalized_through_seconds, 125);

    // Another identical poll stays quiet.
    await app.owner.refresh();
    assert.equal(notifications, 1);

    // Error followed by recovery with the same snapshot metadata must still notify to clear snapshotError.
    failRead = true;
    await app.owner.refresh();
    assert.equal(notifications, 2);
    assert.ok(app.owner.getSnapshot().snapshotError);

    failRead = false;
    await app.owner.refresh();
    assert.equal(notifications, 3);
    assert.equal(app.owner.getSnapshot().snapshotError, null);
    unsubscribe();
  } finally { app.disconnect(); }
});

test('5s polling runs only while active, live (not audio_only), and at least one UI consumer is subscribed', async () => {
  let reads = 0;
  const app = fixture({
    liveSnapshot: async () => {
      reads++;
      return snapshot('session-one');
    },
  });
  await flush();
  try {
    // Idle and unsubscribed -> no interval.
    assert.equal(app.timers.size, 0);

    // Active recording but zero subscribers -> no interval.
    await app.start('session-one', 'live');
    assert.equal(app.timers.size, 0);

    // First subscriber mounts during active recording -> starts interval AND triggers immediate refresh.
    const readsBeforeMount = reads;
    const unsub1 = app.owner.subscribe(() => {});
    assert.equal(app.timers.size, 1);
    assert.equal(reads, readsBeforeMount + 1, 'first subscriber triggers an immediate refresh');
    await flush();

    // Second subscriber does not create a duplicate timer or extra immediate refresh.
    const unsub2 = app.owner.subscribe(() => {});
    assert.equal(app.timers.size, 1);
    assert.equal(reads, readsBeforeMount + 1);

    // Switching to audio_only pauses polling immediately.
    app.owner.setRecordingMode('audio_only');
    // Reset to idle and start an audio_only session to verify both session and configured mode pause polling.
    app.owner.setRecording('stopping');
    assert.equal(app.timers.size, 0);

    await app.start('session-two', 'audio_only');
    assert.equal(app.timers.size, 0, 'audio_only recordings must not run the 5s poll interval');

    // Back to a live recording with subscribers -> polling resumes.
    app.owner.setRecording('stopping');
    app.owner.setRecordingMode('live');
    await app.start('session-one', 'live');
    assert.equal(app.timers.size, 1);

    // Unmounting all subscribers pauses polling immediately.
    unsub1();
    assert.equal(app.timers.size, 1);
    unsub2();
    assert.equal(app.timers.size, 0);
  } finally { app.disconnect(); }
});
