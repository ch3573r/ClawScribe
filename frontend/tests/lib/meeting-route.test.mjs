import assert from 'node:assert/strict';
import { test } from 'node:test';
import { fileURLToPath } from 'node:url';
import { loadTsModule } from './load-ts-module.mjs';
import { createHookHarness, deferred, flush } from './hook-harness.mjs';

function createView({ fromRecording = false, outcome = null } = {}) {
  const harness = createHookHarness();
  let meetingId = 'first';
  let metadata = null;
  let transcriptError = null;
  const retries = [];
  const calls = [];
  const summaries = new Map();
  const listeners = new Map();
  const jsx = (type, props) => ({ type, props });
  const sidebar = { setCurrentMeeting() {}, refetchMeetings() {} };
  const router = { push() {} };
  const transcripts = [{ id: 'segment', text: 'A synthetic test meeting.' }];
  const { default: MeetingDetails } = loadTsModule(fileURLToPath(new URL('../../src/app/meeting-details/page.tsx', import.meta.url)), {
    react: { ...harness.react, Suspense: 'Suspense' },
    'react/jsx-runtime': { jsx, jsxs: jsx },
    './page-content': { default: 'PageContent', __esModule: true },
    '@/components/ui/button': { Button: 'button' },
    '@/components/MeetingDetails/CaptureLossNotice': { CaptureLossNotice: 'CaptureLossNotice' },
    '@/components/Sidebar/SidebarProvider': { useSidebar: () => sidebar },
    'next/navigation': { useRouter: () => router, useSearchParams: () => ({ get: key => key === 'id' ? meetingId : fromRecording ? 'recording' : null }) },
    '@/contexts/ConfigContext': { useConfig: () => ({ isAutoSummary: true }) },
    '@/hooks/usePaginatedTranscripts': { usePaginatedTranscripts: () => ({ metadata, transcripts, error: transcriptError, retry: () => retries.push(meetingId) }) },
    '@tauri-apps/api/event': { listen: async (event, callback) => {
      if (!listeners.has(event)) listeners.set(event, new Set());
      const callbacks = listeners.get(event);
      callbacks.add(callback);
      return () => callbacks.delete(callback);
    } },
    '@tauri-apps/api/core': { invoke(command, args) {
      calls.push({ command, args });
      if (command === 'get_recording_outcome') return Promise.resolve(outcome && { ...outcome });
      if (command === 'api_get_summary') {
        const request = deferred();
        summaries.set(args.meetingId, request);
        return request.promise;
      }
      return Promise.resolve(command === 'api_get_model_config' ? {} : null);
    } },
  });
  const findContent = node => {
    if (!node || typeof node !== 'object') return undefined;
    if (Array.isArray(node)) return node.map(findContent).find(Boolean);
    if (node.type === 'PageContent') return node.props;
    return findContent(node.props?.children);
  };
  const render = () => harness.render(() => MeetingDetails().props.children.type());
  return {
    ...harness, calls, summaries, render,
    emit(event, payload) { listeners.get(event)?.forEach(callback => callback({ payload })); },
    retries, failRead(message) { transcriptError = message; },
    content() { return findContent(render()); },
    navigate(id) { meetingId = id; metadata = null; render(); },
    loadMetadata() { metadata = { id: meetingId, title: meetingId }; render(); },
  };
}

for (const incomplete of [false, true]) {
  test(`a capture gap goes to its own notice with automatic notes ${incomplete ? 'paused for incomplete recognition' : 'available'}`, async () => {
    const view = createView({ outcome: { capture_incomplete: true, transcription_incomplete: incomplete } });
    view.render();
    view.loadMetadata();
    await flush();
    const alert = view.render().props.children.find(child => child?.props?.role === 'alert');
    const message = alert ? alert.props.children.filter(child => typeof child === 'string').join(' ') : '';
    // The general banner no longer repeats the capture text; the notice shows it with amount and position.
    assert.doesNotMatch(message, /lost during capture/);
    assert.equal(/notes are paused/i.test(message), incomplete);
    assert.equal(Boolean(alert), incomplete);
    const jump = () => {};
    const notice = view.content().captureNotice(jump);
    assert.equal(notice.type, 'CaptureLossNotice');
    assert.equal(notice.props.meetingId, 'first');
    assert.equal(notice.props.outcome.capture_incomplete, true);
    assert.equal(notice.props.onJump, jump);
    assert.ok(view.content().meeting.transcripts.length);
    view.unmount();
  });
}

test('marking capture problems reviewed updates the notice of the open meeting only', async t => {
  const view = createView({ outcome: { capture_incomplete: true, capture_details: { dropped_samples: 96000, lost_ms: 2000 } } });
  t.after(view.unmount);
  view.render();
  view.loadMetadata();
  await flush();
  const notice = () => view.content().captureNotice(undefined);
  assert.equal(notice().props.outcome.capture_reviewed_at, undefined);
  notice().props.onReviewedChange('2026-12-16T10:00:00+00:00');
  assert.equal(notice().props.outcome.capture_reviewed_at, '2026-12-16T10:00:00+00:00');
  notice().props.onReviewedChange(null);
  assert.equal(notice().props.outcome.capture_reviewed_at, null);
  const stale = notice().props.onReviewedChange;
  view.navigate('second');
  view.loadMetadata();
  await flush();
  stale('2026-12-16T11:00:00+00:00');
  assert.equal(notice().props.meetingId, 'second');
  assert.equal(notice().props.outcome.capture_reviewed_at, undefined);
});

test('quiet periods are reported with their length only for recordings that store amounts', async t => {
  const quietLine = async details => {
    const view = createView({ outcome: { capture_details: details } });
    t.after(view.unmount);
    view.render();
    view.loadMetadata();
    await flush();
    const line = view.render().props.children.find(child => child?.type?.name === 'RecordingCaptureDetails');
    return line ? line.type(line.props)?.props.children ?? null : null;
  };
  const base = { dropped_samples: 788, backend: null, unfinished_segments: 0, empty_live_transcript: null };
  assert.equal(await quietLine({ ...base, system_silence_periods: 4 }), null);
  assert.equal(await quietLine({ ...base, lost_ms: 17, system_silence_periods: 0, longest_system_silence_ms: 40_000 }), null);
  assert.equal(await quietLine({ ...base, lost_ms: 0, system_silence_periods: 1, longest_system_silence_ms: 432_000 }),
    "The other participants' audio was silent for 7 min 12 s.");
  assert.equal(await quietLine({ ...base, lost_ms: 0, system_silence_periods: 2, longest_system_silence_ms: 360_000 }),
    "The other participants' audio was silent 2 times, the longest for 6 min.");
});

test('a restored meeting with a successful recording outcome and no folder has no recovery warning', async t => {
  const view = createView({ outcome: { audio_save_failed: false, transcription_incomplete: false } });
  t.after(view.unmount);
  view.render();
  view.loadMetadata();
  await flush();
  assert.equal(view.content().meeting.folder_path, undefined);
  assert.equal(view.render().props.children.some(child => child?.props?.role === 'alert'), false);
});

test('restoring a transcript refreshes the completeness warning in the open meeting', async t => {
  const outcome = { transcription_incomplete: false };
  const view = createView({ outcome });
  t.after(view.unmount);
  view.render();
  view.loadMetadata();
  await flush();
  const warning = () => view.render().props.children.some(child => child?.props?.role === 'alert');
  assert.equal(warning(), false);
  for (const incomplete of [true, false]) {
    outcome.transcription_incomplete = incomplete;
    view.emit('transcript-text-edited', { meeting_id: 'first' });
    await flush();
    assert.equal(warning(), incomplete);
  }
});

test('a summary that arrives after navigation cannot appear in or overwrite the next meeting', async () => {
  const view = createView();
  view.render();
  await flush();
  view.navigate('second');
  view.loadMetadata();
  await flush();
  view.summaries.get('second').resolve({ status: 'completed', data: { markdown: 'Second notes' } });
  await flush();
  view.summaries.get('first').resolve({ status: 'completed', data: { markdown: 'First notes' } });
  await flush();
  const content = view.content();
  assert.equal(content.meeting.id, 'second');
  assert.equal(content.summaryData.markdown, 'Second notes');
  view.unmount();
});

test('opening a recorded meeting displays an existing native summary', async () => {
  const view = createView({ fromRecording: true });
  view.render();
  view.loadMetadata();
  view.render();
  await flush();
  assert.equal(view.calls.some(call => call.command === 'api_get_model_config'), false);
  view.summaries.get('first').resolve({ status: 'completed', data: { markdown: 'Already saved' } });
  await flush();
  assert.equal(view.content().summaryData.markdown, 'Already saved');
  await flush();
  assert.equal(view.calls.some(call => call.command === 'api_get_model_config'), false);
  view.unmount();
});

test('transcript and progress updates keep the same editor data until the saved content changes', async t => {
  const view = createView();
  t.after(view.unmount);
  const snapshot = (notes, changed) => ({
    status: changed ? 'processing' : 'completed',
    transcript_changed: changed,
    data: {
      generation: { model: changed ? 'new-metadata' : 'old-metadata' },
      summary_json: [{
        id: 'note', type: 'paragraph', props: {}, children: [],
        content: [{ type: 'text', text: notes, styles: {} }],
      }],
    },
  });
  view.render();
  view.loadMetadata();
  await flush();
  view.summaries.get('first').resolve(snapshot('Saved notes', false));
  await flush();
  const original = view.content().summaryData;
  assert.equal(original.summary_json[0].content[0].text, 'Saved notes');

  view.emit('transcript-text-edited', { meeting_id: 'first' });
  view.summaries.get('first').resolve(snapshot('Saved notes', true));
  await flush();
  assert.equal(view.content().summaryJob.transcript_changed, true);
  assert.equal(view.content().summaryData, original);

  view.emit('summary-job-progress', 'first');
  view.summaries.get('first').resolve({
    ...snapshot('Saved notes', true),
    progress: { completed: 1, total: 3, level: 1 },
  });
  await flush();
  assert.equal(view.content().summaryJob.progress.completed, 1);
  assert.equal(view.content().summaryData, original);

  view.emit('summary-job-changed', 'first');
  view.summaries.get('first').resolve(snapshot('New notes', false));
  await flush();
  assert.notEqual(view.content().summaryData, original);
  assert.equal(view.content().summaryData.summary_json[0].content[0].text, 'New notes');
});

test('reopening a skipped recording displays its reason without starting a second job', async () => {
  const view = createView({ fromRecording: true });
  view.render();
  view.loadMetadata();
  await flush();
  view.summaries.get('first').resolve({ status: 'skipped', error: 'Automatic summaries are off.' });
  await flush();
  assert.equal(view.content().summaryJob.error, 'Automatic summaries are off.');
  assert.equal(view.calls.some(call => /generate|start_recording_summary|get_model_config/.test(call.command)), false);
  view.unmount();
});

test('transcript pagination and edits preserve an edited meeting title in SidebarContext and meetingDetails', async t => {
  const harness = createHookHarness();
  t.after(harness.unmount);
  let meetingId = 'first';
  let metadata = null;
  let transcripts = [{ id: 'seg-1', text: 'Initial segment.' }];
  let currentMeeting = null;
  let setCurrentMeetingCalls = 0;
  const jsx = (type, props) => ({ type, props });
  const sidebar = {
    get currentMeeting() { return currentMeeting; },
    setCurrentMeeting(next) {
      setCurrentMeetingCalls++;
      currentMeeting = typeof next === 'function' ? next(currentMeeting) : next;
    },
    refetchMeetings() {},
  };
  const { default: MeetingDetails } = loadTsModule(fileURLToPath(new URL('../../src/app/meeting-details/page.tsx', import.meta.url)), {
    react: { ...harness.react, Suspense: 'Suspense' },
    'react/jsx-runtime': { jsx, jsxs: jsx },
    './page-content': { default: 'PageContent', __esModule: true },
    '@/components/ui/button': { Button: 'button' },
    '@/components/MeetingDetails/CaptureLossNotice': { CaptureLossNotice: 'CaptureLossNotice' },
    '@/components/Sidebar/SidebarProvider': { useSidebar: () => sidebar },
    'next/navigation': { useRouter: () => ({ push() {} }), useSearchParams: () => ({ get: key => key === 'id' ? meetingId : null }) },
    '@/hooks/usePaginatedTranscripts': { usePaginatedTranscripts: () => ({ metadata, transcripts }) },
    '@tauri-apps/api/event': { listen: async () => () => {} },
    // The summary read stays pending; this test is about the title only.
    '@tauri-apps/api/core': { invoke: command => command === 'api_get_summary' ? new Promise(() => {}) : Promise.resolve(null) },
  });
  const findContent = node => {
    if (!node || typeof node !== 'object') return undefined;
    if (Array.isArray(node)) return node.map(findContent).find(Boolean);
    if (node.type === 'PageContent') return node.props;
    return findContent(node.props?.children);
  };
  const render = () => harness.render(() => MeetingDetails().props.children.type());

  render();
  metadata = { id: 'first', title: 'Original title', created_at: '2026-01-01', updated_at: '2026-01-01' };
  render();
  await flush();
  assert.deepEqual({ ...currentMeeting }, { id: 'first', title: 'Original title' });
  assert.equal(findContent(render()).meeting.title, 'Original title');

  // Simulate the user editing the meeting title via useMeetingData -> SidebarContext.
  const callsBeforeEdit = setCurrentMeetingCalls;
  currentMeeting = { id: 'first', title: 'Edited title' };
  render();

  // Transcript pagination / edits produce a new transcripts array while metadata.title stays stale.
  transcripts = [...transcripts, { id: 'seg-2', text: 'Loaded more segments.' }];
  render();
  await flush();
  assert.equal(setCurrentMeetingCalls, callsBeforeEdit, 'transcript updates must not re-invoke setCurrentMeeting');
  assert.equal(currentMeeting.title, 'Edited title');
  assert.equal(findContent(render()).meeting.title, 'Edited title');
  assert.equal(findContent(render()).meeting.transcripts.length, 2);

  // Switching to another meeting takes its title from the loaded metadata, also
  // when navigation set a different one (a search hit or a source passage title).
  meetingId = 'second';
  metadata = null;
  currentMeeting = { id: 'second', title: 'Title from a search hit' };
  render();
  metadata = { id: 'second', title: 'Second meeting', created_at: '2026-01-02', updated_at: '2026-01-02' };
  render();
  await flush();
  assert.deepEqual({ ...currentMeeting }, { id: 'second', title: 'Second meeting' });
  assert.equal(findContent(render()).meeting.title, 'Second meeting');
});

test('a failed transcript read keeps an open meeting and offers a retry', async t => {
  const view = createView();
  t.after(view.unmount);
  view.render();
  view.failRead('Failed to load transcripts');
  assert.equal(view.content(), undefined, 'nothing is loaded yet, so the error fills the page');
  view.loadMetadata();
  await flush();
  assert.ok(view.content(), 'the open meeting stays');
  const alert = view.render().props.children.find(child => child?.props?.role === 'alert');
  alert.props.children.find(child => child.type === 'button').props.onClick();
  assert.deepEqual(view.retries, ['first']);
  view.failRead(null);
  assert.ok(view.content());
});
