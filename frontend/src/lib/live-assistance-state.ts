import type { LiveAskRequest, LiveReply, LiveSnapshot, ScopedDocument } from '@/types/knowledge';
import { recordingIdentity, compareGeneration, sameIdentity, type RecordingIdentity } from '@/lib/recording-identity';
export interface LiveAssistanceState {
  sessionId: string | null;
  snapshot: Omit<LiveSnapshot, 'segments'> | null;
  messages: { question: string; reply: LiveReply }[];
  pending: boolean;
  transcriptSharing: boolean;
  sharingReady: boolean;
  sharingBusy: boolean;
  documentSharing: boolean;
  documentSharingBusy: boolean;
  meetingIds: string[];
  documentIds: string[];
  documents: ScopedDocument[];
  documentsLoading: boolean;
  provider: string;
  model: string;
  error: string | null;
  snapshotError: string | null;
  referenceError: string | null;
}
export interface LiveAssistanceDependencies {
  service: {
    liveSnapshot(): Promise<LiveSnapshot>;
    liveSharing(): Promise<boolean>;
    setLiveSharing(enabled: boolean): Promise<void>;
    documentSharing(owner: { kind: 'live'; id: string }): Promise<boolean>;
    setDocumentSharing(owner: { kind: 'live'; id: string }, enabled: boolean): Promise<void>;
    scopeDocuments(scope: { kind: 'library'; filter: NonNullable<LiveAskRequest['live_reference_scope']> }): Promise<ScopedDocument[]>;
    ask(request: LiveAskRequest): Promise<LiveReply>;
    cancel(id: string, sessionId: string): Promise<void>;
  };
  listen(event: string, callback: (payload: { session_id?: string; recording_generation?: string; recording_mode?: string }) => void): Promise<() => void>;
  interval(callback: () => void, milliseconds: number): () => void;
  uuid(): string;
}

type SnapshotMetadata = Omit<LiveSnapshot, 'segments'>;

function snapshotMetadata({
  session_id, recording_generation, finalized_through_seconds, transcription_incomplete, transcription_available,
}: LiveSnapshot): SnapshotMetadata {
  return { session_id, recording_generation, finalized_through_seconds, transcription_incomplete, transcription_available };
}

function sameSnapshotMetadata(a: SnapshotMetadata | null, b: SnapshotMetadata): boolean {
  return a !== null
    && a.session_id === b.session_id
    && a.recording_generation === b.recording_generation
    && a.finalized_through_seconds === b.finalized_through_seconds
    && a.transcription_incomplete === b.transcription_incomplete
    && a.transcription_available === b.transcription_available;
}

/** One app-owned store; route subscribers never own native events or requests. */
export function createLiveAssistanceStore(dependencies: LiveAssistanceDependencies) {
  const { service } = dependencies;
  let state: LiveAssistanceState = {
    sessionId: null, snapshot: null, messages: [], pending: false,
    transcriptSharing: false, sharingReady: false, sharingBusy: false,
    documentSharing: false, documentSharingBusy: false, meetingIds: [], documentIds: [],
    documents: [], documentsLoading: false, provider: '', model: '',
    error: null, snapshotError: null, referenceError: null,
  };
  const subscribers = new Set<() => void>();
  const update = (patch: Partial<LiveAssistanceState>) => {
    state = { ...state, ...patch };
    subscribers.forEach(callback => callback());
  };
  let generation = 0;
  let permissionRevision = 0;
  let documentRevision = 0;
  let referenceRevision = 0;
  let snapshotRevision = 0;
  let recording = 'idle';
  let sessionRecordingMode: string | null = null;
  let configuredRecordingMode = 'live';
  let lifecycleRevision = 0;
  let lifecycleOwner: RecordingIdentity | null = null;
  let stoppedGeneration: string | null = null;
  let connected = false;
  let connectionRevision = 0;
  let reading: Promise<void> | null = null;
  let refreshQueued = false;
  let stopInterval: (() => void) | null = null;
  type StartCheck = { identity: RecordingIdentity; version: number; phase: number; connection: number };
  let queuedStart: StartCheck | null = null;
  let retryStart: StartCheck | null = null;
  let pending: { id: string; sessionId: string; promise: Promise<void> } | null = null;
  const isAudioOnly = () =>
    (sessionRecordingMode ?? configuredRecordingMode) === 'audio_only'
    || (state.snapshot !== null && !state.snapshot.transcription_available);
  const shouldPoll = () =>
    connected
    && subscribers.size > 0
    && !isAudioOnly()
    && (Boolean(state.sessionId) || recording === 'recording')
    && !['stopping', 'processing', 'saving', 'completed', 'error'].includes(recording);
  const syncPolling = () => {
    if (shouldPoll()) {
      if (!stopInterval) {
        stopInterval = dependencies.interval(() => {
          if (!retryStart && shouldPoll()) void refresh();
        }, 5000);
      }
    } else if (stopInterval) {
      stopInterval();
      stopInterval = null;
    }
  };
  const applySnapshot = (snapshot: LiveSnapshot) => {
    const next = snapshotMetadata(snapshot);
    if (state.snapshotError !== null || !sameSnapshotMetadata(state.snapshot, next)) {
      update({ snapshot: next, snapshotError: null });
    }
    syncPolling();
  };
  const current = (version: number, sessionId: string | null) =>
    generation === version && state.sessionId === sessionId;
  const cancel = (showFailure = true) => {
    const request = pending;
    pending = null;
    if (state.pending) update({ pending: false });
    if (!request) return;
    const version = generation;
    void service.cancel(request.id, request.sessionId).catch(() => {
      if (showFailure && current(version, request.sessionId) && !pending)
        update({ error: 'Could not confirm assistance cancellation. Late replies are hidden; retry or check the provider.' });
    });
  };
  const clearSession = () => {
    retryStart = null;
    sessionRecordingMode = null;
    generation++;
    snapshotRevision++;
    documentRevision++;
    referenceRevision++;
    cancel(false);
    update({ sessionId: null, snapshot: null, messages: [], documentSharing: false,
      documentSharingBusy: false, documents: [], documentsLoading: false,
      meetingIds: [], documentIds: [], error: null, snapshotError: null, referenceError: null });
    syncPolling();
  };
  const startSession = (id: string) => {
    if (state.sessionId === id) return;
    const preservedMode = sessionRecordingMode;
    clearSession();
    sessionRecordingMode = preservedMode;
    update({ sessionId: id });
    syncPolling();
    const version = generation;
    const revision = documentRevision;
    void service.documentSharing({ kind: 'live', id }).then(enabled => {
      if (current(version, id) && revision === documentRevision) update({ documentSharing: enabled });
    }).catch(() => {
      if (current(version, id) && revision === documentRevision)
        update({ referenceError: 'Could not read reference sharing. It remains off; retry the switch.' });
    });
  };
  const filter = (meetingIds: string[]): NonNullable<LiveAskRequest['live_reference_scope']> => ({
    all_meetings: false, meeting_ids: [...meetingIds], tags: [], tag_mode: 'any', untagged: false, from: null, to: null,
  });
  const refresh = (): Promise<void> => {
    if (!connected || ['stopping', 'processing', 'saving', 'completed', 'error'].includes(recording)) return Promise.resolve();
    if (recording === 'starting' || retryStart) {
      // Manual retry shares the Started lane. Repeated clicks must not queue
      // automatic work when this verification is already outstanding.
      if (reading) return reading;
      if (!retryStart || !currentStart(retryStart)) return Promise.resolve();
      queuedStart = retryStart;
      retryStart = null;
      verifyStart();
      return reading ?? Promise.resolve();
    }
    if (reading) { refreshQueued = true; return reading; }
    const version = generation;
    const revision = ++snapshotRevision;
    const phase = lifecycleRevision;
    const work: Promise<void> = service.liveSnapshot().then(snapshot => {
      if (generation !== version || snapshotRevision !== revision || lifecycleRevision !== phase) return;
      const identity = recordingIdentity(snapshot.session_id, snapshot.recording_generation);
      if (!identity || (stoppedGeneration && compareGeneration(identity.generation, stoppedGeneration) <= 0)) return;
      if (lifecycleOwner && !sameIdentity(lifecycleOwner, identity) &&
        compareGeneration(identity.generation, lifecycleOwner.generation) <= 0) return;
      if (state.sessionId && snapshot.session_id !== state.sessionId) return;
      lifecycleOwner = identity;
      if (!state.sessionId) startSession(snapshot.session_id);
      // Text is native evidence only. Retain bounded metadata, never a second UI transcript.
      applySnapshot(snapshot);
    }).catch(() => {
      if (generation === version && snapshotRevision === revision && lifecycleRevision === phase && state.sessionId)
        update({ snapshotError: 'Could not read finalized transcript status. Retry before asking.' });
    }).finally(() => finishRead(work));
    reading = work;
    return work;
  };
  const retireOwner = () => {
    if (lifecycleOwner && (!stoppedGeneration || compareGeneration(lifecycleOwner.generation, stoppedGeneration) > 0))
      stoppedGeneration = lifecycleOwner.generation;
    queuedStart = null;
    retryStart = null;
    refreshQueued = false;
  };
  function finishRead(work: Promise<void>): void {
    if (reading !== work) return;
    reading = null;
    if (queuedStart) verifyStart();
    // A context phase change can retire a queued event check while still
    // requiring the canonical reload/read. Both kinds share this one lane.
    if (!reading && refreshQueued) { refreshQueued = false; if (!retryStart) void refresh(); }
  }
  function currentStart(candidate: StartCheck): boolean {
    return connected && candidate.connection === connectionRevision && candidate.version === generation &&
      candidate.phase === lifecycleRevision && sameIdentity(lifecycleOwner, candidate.identity);
  }
  function failedStart(candidate: StartCheck): void {
    if (!currentStart(candidate)) return;
    retryStart = candidate;
    update({ snapshotError: 'Could not verify the current recording. Retry finalized transcript status before asking.' });
  }
  function verifyStart(): void {
    if (reading || !queuedStart) return;
    const candidate = queuedStart;
    queuedStart = null;
    if (!currentStart(candidate)) return;
    const work: Promise<void> = service.liveSnapshot().then(snapshot => {
      if (!currentStart(candidate)) return;
      const identity = recordingIdentity(snapshot.session_id, snapshot.recording_generation);
      if (!identity || !sameIdentity(candidate.identity, identity)) { failedStart(candidate); return; }
      retryStart = null;
      recording = 'recording';
      lifecycleRevision++;
      snapshotRevision++;
      startSession(identity.id);
      applySnapshot(snapshot);
    }).catch(() => failedStart(candidate)).finally(() => finishRead(work));
    reading = work;
  }
  const api = {
    getSnapshot: () => state,
    subscribe(callback: () => void) {
      const wasEmpty = subscribers.size === 0;
      subscribers.add(callback);
      syncPolling();
      if (wasEmpty && shouldPoll() && !retryStart) {
        void refresh();
      }
      return () => {
        subscribers.delete(callback);
        syncPolling();
      };
    },
    connect() {
      if (connected) return () => {};
      connected = true;
      const connection = ++connectionRevision;
      let disposed = false;
      const unlisteners: (() => void)[] = [];
      const register = (event: string, callback: (payload: { session_id?: string; recording_generation?: string; recording_mode?: string }) => void) => {
        void dependencies.listen(event, payload => { if (!disposed) callback(payload); }).then(unlisten => {
          if (disposed) unlisten(); else unlisteners.push(unlisten);
        }).catch(() => {
          if (!disposed) update({ snapshotError: 'Could not watch recording changes. Reopen ClawScribe before using live assistance.' });
        });
      };
      register('recording-started', payload => {
        if (['stopping', 'processing', 'saving', 'completed', 'error'].includes(recording)) return;
        const identity = recordingIdentity(payload.session_id, payload.recording_generation);
        if (!identity || (stoppedGeneration && compareGeneration(identity.generation, stoppedGeneration) <= 0)) return;
        if (lifecycleOwner) {
          const order = compareGeneration(identity.generation, lifecycleOwner.generation);
          if (order < 0 || (order === 0 && !sameIdentity(lifecycleOwner, identity))) return;
          if (order === 0 && (state.sessionId === identity.id || reading || queuedStart)) return;
        }
        // Supersede older native work before awaiting any canonical result.
        lifecycleOwner = identity;
        clearSession();
        if (payload.recording_mode === 'audio_only' || payload.recording_mode === 'live') {
          sessionRecordingMode = payload.recording_mode;
        }
        queuedStart = { identity, version: generation, phase: lifecycleRevision, connection };
        verifyStart();
      });
      register('recording-stopped', payload => {
        const identity = recordingIdentity(payload.session_id, payload.recording_generation);
        if (payload.recording_generation != null && !identity) return;
        if (identity) {
          if (stoppedGeneration && compareGeneration(identity.generation, stoppedGeneration) <= 0) return;
          if (lifecycleOwner) {
            const order = compareGeneration(identity.generation, lifecycleOwner.generation);
            if (order < 0 || (order === 0 && !sameIdentity(lifecycleOwner, identity))) return;
          }
          lifecycleOwner = identity;
        } else if (payload.session_id && payload.session_id !== lifecycleOwner?.id) return;
        retireOwner();
        recording = 'stopping';
        lifecycleRevision++;
        clearSession();
      });
      const revision = permissionRevision;
      void service.liveSharing().then(enabled => {
        if (!disposed && revision === permissionRevision) update({ transcriptSharing: enabled, sharingReady: true });
      }).catch(() => {
        if (!disposed && revision === permissionRevision)
          update({ sharingReady: true, transcriptSharing: false, error: 'Could not read live sharing. It remains off; retry the switch.' });
      });
      // Covers an active backend recording after a WebView reload. Events are
      // registered first and every read is guarded against a newer lifecycle.
      void refresh();
      syncPolling();
      return () => {
        if (disposed || connection !== connectionRevision) return;
        disposed = true;
        connected = false;
        queuedStart = null;
        refreshQueued = false;
        syncPolling();
        unlisteners.forEach(unlisten => unlisten());
        recording = 'idle';
        clearSession();
        lifecycleOwner = null;
      };
    },
    setRecording(status: string) {
      if (status === recording) return;
      retryStart = null;
      lifecycleRevision++;
      recording = status;
      syncPolling();
      if (status === 'recording') void refresh();
      else if (status !== 'starting') {
        retireOwner();
        clearSession();
      }
    },
    setRecordingMode(mode: string) {
      if (configuredRecordingMode === mode) return;
      configuredRecordingMode = mode;
      syncPolling();
    },
    configureProvider(provider: string, model: string) {
      if (state.provider === provider && state.model === model) return;
      cancel(false);
      update({ provider, model, error: null });
    },
    refresh,
    async setTranscriptSharing(enabled: boolean) {
      if (state.sharingBusy) return;
      const revision = ++permissionRevision;
      cancel(false);
      update({ sharingBusy: true, sharingReady: true, transcriptSharing: false, error: null });
      try {
        await service.setLiveSharing(enabled);
        if (permissionRevision === revision) update({ transcriptSharing: enabled });
      } catch {
        if (permissionRevision === revision)
          update({ transcriptSharing: false, error: 'Could not save live sharing. It remains off; retry.' });
      } finally { if (permissionRevision === revision) update({ sharingBusy: false }); }
    },
    async setDocumentSharing(enabled: boolean) {
      const id = state.sessionId;
      if (!id || state.documentSharingBusy) return;
      const version = generation;
      const revision = ++documentRevision;
      cancel(false);
      update({ documentSharing: false, documentSharingBusy: true, referenceError: null });
      try {
        await service.setDocumentSharing({ kind: 'live', id }, enabled);
        if (current(version, id) && documentRevision === revision) update({ documentSharing: enabled });
      } catch {
        if (current(version, id) && documentRevision === revision)
          update({ documentSharing: false, referenceError: 'Could not update reference sharing. It remains off; retry.' });
      } finally { if (current(version, id) && documentRevision === revision) update({ documentSharingBusy: false }); }
    },
    async setReferences(meetingIds: string[], documentIds: string[]) {
      const id = state.sessionId;
      if (!id) return;
      cancel(false);
      const ids = [...new Set(meetingIds)].filter(value => value.trim());
      const version = generation;
      const revision = ++referenceRevision;
      const sameScope = JSON.stringify(state.meetingIds) === JSON.stringify(ids);
      const eligible = (documents: ScopedDocument[]) => documentIds.filter(docId =>
        documents.some(row => row.attachment.id === docId && row.meeting_ids.some(meetingId => ids.includes(meetingId))));
      update({ meetingIds: ids, documentIds: sameScope ? eligible(state.documents) : [],
        documents: sameScope ? state.documents : [], documentsLoading: !!ids.length, referenceError: null });
      if (!ids.length) { update({ documentIds: [], documentsLoading: false }); return; }
      try {
        const documents = await service.scopeDocuments({ kind: 'library', filter: filter(ids) });
        if (current(version, id) && referenceRevision === revision)
          update({ documents, documentIds: eligible(documents), referenceError: null });
      } catch {
        if (current(version, id) && referenceRevision === revision)
          update({ documentIds: [], referenceError: 'Could not load selected references. Retry before asking.' });
      } finally { if (current(version, id) && referenceRevision === revision) update({ documentsLoading: false }); }
    },
    ask(question: string): Promise<void> {
      if (pending) return pending.promise;
      const text = question.trim();
      if (!text) return Promise.resolve();
      const snapshot = state.snapshot;
      const sessionId = state.sessionId;
      const unavailable = state.provider === 'builtin-ai' ? 'Built-in AI is available after recording. Open the saved meeting to ask.'
        : !sessionId || !snapshot?.transcription_available ? 'No live transcript is available. Ask after transcription in the saved meeting.'
        : !state.provider || !state.model ? 'Choose a summary provider and model in Settings.'
        : !state.sharingReady || !state.transcriptSharing || state.sharingBusy ? 'Enable live transcript sharing before asking.'
        : state.documentSharingBusy || state.documentsLoading || state.referenceError && state.meetingIds.length ? 'Wait for references or retry their error before asking.'
        : state.snapshotError ? 'Retry finalized transcript status before asking.'
        : snapshot.finalized_through_seconds <= 0 ? 'Waiting for finalized transcript. Try again when speech has been transcribed.'
        : utf8Bytes(text) > 1024 ? 'Keep your question within 1,024 UTF-8 bytes.' : null;
      if (unavailable || !sessionId) { update({ error: unavailable }); return Promise.resolve(); }
      const version = generation;
      const id = dependencies.uuid();
      const request: LiveAskRequest = { request_id: id, owner: { kind: 'live', id: sessionId }, search: {
        scope: { kind: 'live', session_id: sessionId }, query: text,
        document_ids: state.documentSharing ? [...state.documentIds] : [], mode: 'keyword',
      }, ...(state.meetingIds.length ? { live_reference_scope: filter(state.meetingIds) } : {}) };
      const entry = { id, sessionId, promise: Promise.resolve() };
      pending = entry;
      update({ pending: true, error: null });
      const valid = () => current(version, sessionId) && pending === entry;
      entry.promise = service.ask(request).then(reply => {
        if (!valid()) return;
        if (reply.request_id !== id || reply.live_context?.session_id !== sessionId) {
          update({ error: 'This assistance reply belongs to a different request or session. Ask again.' }); return;
        }
        const newest = { question: text, reply };
        if (utf8Bytes(JSON.stringify([newest])) > 65536) {
          update({ error: 'This answer is too large to display in live assistance. Ask a narrower question or request a shorter answer.' });
          return;
        }
        const messages = [...state.messages, newest].slice(-32);
        while (messages.length && utf8Bytes(JSON.stringify(messages)) > 65536) messages.shift();
        update({ messages });
      }).catch(() => {
        if (valid()) update({ error: 'Live assistance could not answer. Check the provider connection or resources and retry. Recording status is shown separately.' });
      }).finally(() => { if (valid()) { pending = null; update({ pending: false }); } });
      return entry.promise;
    },
    cancel() { cancel(); },
  };
  return api;
}

function utf8Bytes(text: string) {
  let bytes = 0;
  for (const character of text) {
    const code = character.codePointAt(0)!;
    bytes += code <= 0x7f ? 1 : code <= 0x7ff ? 2 : code <= 0xffff ? 3 : 4;
  }
  return bytes;
}
