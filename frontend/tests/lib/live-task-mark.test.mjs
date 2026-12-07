import assert from 'node:assert/strict';
import test from 'node:test';
import { createHookHarness, deferred, flush } from './hook-harness.mjs';
import { loadTsModule } from './load-ts-module.mjs';

function nodes(node) {
  if (Array.isArray(node)) return node.flatMap(nodes);
  if (!node || typeof node !== 'object') return [];
  if (typeof node.type === 'function') return nodes(node.type(node.props));
  return [node, ...nodes(node.props.children)];
}

function setup(invoke, listMarks = async () => []) {
  const panelHooks = createHookHarness();
  const viewHooks = createHookHarness();
  const toasts = { success: [], error: [], dismiss: [] };
  const state = { isRecording: true, isPaused: false, status: 'recording', sessionMode: 'live', sessionId: 'live-session' };
  let transcripts = [
    { id: 'early', text: 'Please send the plan.', audio_start_time: 0, audio_end_time: 3 },
    { id: 'later', text: 'To the team tomorrow.', audio_start_time: 5, audio_end_time: 7 },
  ];
  const { TranscriptPanel } = loadTsModule('src/app/_components/TranscriptPanel.tsx', {
    react: panelHooks.react,
    'sonner': { toast: Object.fromEntries(Object.entries(toasts).map(([key, calls]) => [key, (...args) => calls.push(args)])) },
    '@tauri-apps/api/core': { invoke: (command, args) => command === 'list_live_task_marks' ? listMarks(args) : invoke(command, args) },
    '@/components/VirtualizedTranscriptView': { VirtualizedTranscriptView: 'transcript-view' },
    '@/components/TaskMarkBadge': { TaskMarkBadge: 'unmatched-task-mark' },
    '@/components/PermissionWarning': { PermissionWarning: 'permission-warning' },
    '@/components/LiveConversationMetrics': { LiveConversationMetrics: 'live-metrics' },
    '@/components/LiveSourceLanguages': { LiveSourceLanguages: 'live-languages' },
    '@/components/MeetingAttendance': { RecordingCalendarReview: 'calendar-review' },
    '@/components/ui/button': { Button: 'button' },
    '@/components/ui/button-group': { ButtonGroup: 'button-group' },
    '@/contexts/TranscriptContext': { useTranscripts: () => ({ transcripts }) },
    '@/contexts/ConfigContext': { useTranscriptionConfig: () => ({ selectedLanguage: 'en' }) },
    '@/contexts/RecordingStateContext': { RecordingStatus: { STARTING: 'starting' }, useRecordingState: () => state },
    '@/hooks/usePermissionCheck': { usePermissionCheck: () => ({}) },
    '@/hooks/usePlatform': { useIsLinux: () => false },
  });
  const props = { isProcessingStop: false, isStopping: false };
  const panel = () => panelHooks.render(() => nodes(TranscriptPanel(props))).find(node => node.type === 'transcript-view');

  let selection;
  let selectionChanged;
  const root = { ownerDocument: { addEventListener: (_, update) => { selectionChanged = update; }, removeEventListener() {} } };
  const { VirtualizedTranscriptView } = loadTsModule('src/components/VirtualizedTranscriptView.tsx', {
    react: { ...viewHooks.react, memo: component => component, useReducer: () => [0, () => {}] },
    '@tanstack/react-virtual': { useVirtualizer: () => ({}) },
    '@/hooks/useAutoScroll': { useAutoScroll: () => ({}) },
    '@/hooks/useAudioPlayer': { usePlaybackTime: () => undefined },
    '@/lib/transcript-passage': { selectedTranscriptPassage: () => selection },
    './ConfidenceIndicator': { ConfidenceIndicator: 'confidence' },
    './RecordingStatusBar': { RecordingStatusBar: 'status-bar' },
    './MeetingDetails/SpeakerLabelPopover': { SpeakerLabelPopover: 'speaker-label', SpeakerDot: 'speaker-dot' },
    './ui/button': { Button: 'button' },
    './ui/tooltip': { Tooltip: 'tooltip', TooltipTrigger: 'trigger', TooltipContent: 'tip' },
    'framer-motion': { motion: { div: 'div' }, AnimatePresence: 'presence' },
  });
  const view = () => {
    const viewProps = panel().props;
    return viewHooks.render(() => {
      const rendered = nodes(VirtualizedTranscriptView(viewProps));
      rendered.find(node => node.type === 'div' && node.props.ref && !node.props.className).props.ref.current = root;
      return rendered;
    });
  };
  return {
    props, state, transcripts, toasts, panel, view,
    setTranscripts(value) { transcripts = value; },
    select(value) { selection = value; selectionChanged(); },
    unmount() { viewHooks.unmount(); panelHooks.unmount(); },
  };
}

const taskButton = (nodes, label) => nodes.find(node => node.type === 'button' && node.props['aria-label'] === label);

test('a live click saves the selected passage without a dialog or model and Undo removes that mark', async t => {
  // Without requestAnimationFrame the reveal steps on timers and reads the clock.
  t.mock.timers.enable({ apis: ['setTimeout', 'Date'] });
  const add = deferred();
  const calls = [];
  const app = setup((command, args) => {
    calls.push([command, { ...args }]);
    if (command === 'add_live_task_mark') return add.promise;
    if (command === 'remove_live_task_mark') return Promise.resolve();
    assert.fail(`Unexpected command: ${command}`);
  });
  try {
    app.view(); await flush();
    const initial = app.view();
    assert.equal(initial.filter(node => node.props['aria-label'] === 'Mark as task').length, 1, 'No task button on the revealing row');
    assert.equal(initial.filter(node => node.props['data-passage-text']).length, 1);
    t.mock.timers.tick(1000);
    const revealed = app.view();
    assert.equal(revealed.filter(node => node.props['data-passage-text']).length, 2, 'The newest row is markable after its reveal');
    app.select({ transcriptIds: ['early', 'later'], selectedText: 'send the plan. To the team' });
    const button = taskButton(app.view(), 'Mark selected text as task');
    assert.ok(button);
    assert.equal(button.props['aria-haspopup'], undefined);
    const click = { currentTarget: {} };
    button.props.onClick(click);
    button.props.onClick(click);
    assert.deepEqual(calls, [['add_live_task_mark', {
      sessionId: 'live-session', text: 'send the plan. To the team', startSeconds: 0, endSeconds: 7,
    }]]);
    const busy = taskButton(app.view(), 'Mark selected text as task');
    assert.equal(busy.props['aria-disabled'], true);
    assert.equal(busy.props.disabled, undefined, 'The button keeps keyboard focus during the write');
    assert.equal(app.toasts.success.length, 0);
    add.resolve({ id: 'task-mark', start_seconds: 0, end_seconds: 7 });
    await flush();
    const marked = app.view();
    assert.equal(marked.filter(node => node.type === 'span' && node.props.children === 'Marked as task').length, 2);
    assert.equal(taskButton(marked, 'Already marked as task').props['aria-disabled'], true);
    taskButton(marked, 'Already marked as task').props.onClick(click);
    assert.equal(calls.length, 1, 'An already marked row does not write again');
    const [[message, { action }]] = app.toasts.success;
    assert.equal(message, 'Marked as task');
    assert.equal(action.label, 'Undo');
    action.onClick();
    await flush();
    assert.deepEqual(calls[1], ['remove_live_task_mark', { sessionId: 'live-session', id: 'task-mark' }]);
    const undone = app.view();
    assert.ok(!undone.some(node => node.type === 'span' && node.props.children === 'Marked as task'));
    assert.equal(taskButton(undone, 'Mark selected text as task').props['aria-disabled'], false);
    assert.deepEqual(app.toasts.error, []);
  } finally { app.unmount(); }
});

test('remounting hydrates the active recording marks, limit, and duplicate guard', async () => {
  const entries = Array.from({ length: 100 }, (_, index) => ({ id: `mark-${index}`, start_seconds: index === 0 ? 1 : 100 + index, end_seconds: null, text: 'Existing text' }));
  const sessions = [];
  const calls = [];
  const app = setup(async (command, args) => {
    calls.push([command, { ...args }]);
    if (command === 'remove_live_task_mark') throw 'This task mark no longer exists.';
    assert.fail(`Unexpected command ${command}`);
  }, async args => { sessions.push(args.sessionId); return entries; });
  try {
    assert.equal(app.panel().props.markTaskBusy, true);
    await flush();
    const transcript = app.panel().props;
    assert.equal(transcript.taskMarksBySegment.get('early')[0].id, 'mark-0');
    assert.ok(nodes(transcript.beforeTranscript).some(node => node.props.role === 'status' && node.props.children.join?.('')?.includes('100 task marks')));
    assert.equal(transcript.markTaskBusy, true);
    await transcript.onMarkTask('early', {});
    assert.equal(calls.length, 0, 'Hydrated marks block duplicate writes');
    let focus = 0;
    await transcript.onRemoveTaskMark('mark-0', () => focus++);
    assert.deepEqual(calls, [['remove_live_task_mark', { sessionId: 'live-session', id: 'mark-0' }]]);
    assert.equal(app.panel().props.taskMarksBySegment.has('early'), false);
    assert.equal(app.panel().props.markTaskBusy, false);
    assert.equal(focus, 1);
    assert.deepEqual(sessions, ['live-session']);
    assert.deepEqual(app.toasts.error.slice(-1).filter(([message]) => message === 'This task mark no longer exists.'), []);
  } finally { app.unmount(); }
});

test('multi-row mark uses outermost usable timestamps, with starts filling missing ends', () => {
  const { liveTaskMarkForSegment } = loadTsModule('src/lib/transcript-passage');
  const rows = [
    { id: 'a', timestamp: NaN, endTime: NaN, text: 'First' },
    { id: 'b', timestamp: 4, endTime: 19, text: 'Middle' },
    { id: 'c', timestamp: 2, endTime: 7, text: 'Also selected' },
    { id: 'd', timestamp: 12, text: 'Last' },
  ];
  const selection = { transcriptIds: ['a', 'b', 'c', 'd'], selectedText: 'Selected text' };
  const mark = () => liveTaskMarkForSegment(rows, 'b', selection).mark;
  assert.equal(mark().startSeconds, 2);
  assert.equal(mark().endSeconds, 19);
  rows[1].endTime = undefined;
  rows[2].endTime = undefined;
  // The span must still include the last selected row's start after a reload.
  assert.ok(mark().endSeconds > 12 && mark().endSeconds < 12.01);
});

test('starting Stop dismisses the Undo toast and a delayed save cannot show a new one', async () => {
  const pending = deferred();
  const calls = [];
  const app = setup((command, args) => {
    calls.push([command, { ...args }]);
    assert.equal(command, 'add_live_task_mark');
    return calls.length === 1 ? Promise.resolve({ id: 'first', start_seconds: 0, end_seconds: 3 }) : pending.promise;
  });
  try {
    app.panel(); await flush();
    const handler = app.panel().props.onMarkTask;
    app.setTranscripts([...app.transcripts, { id: 'new', text: 'Next row', audio_start_time: 8 }]);
    assert.equal(app.panel().props.onMarkTask, handler, 'New transcript rows do not replace the handler');
    await handler('early', {});
    const [[, firstToast]] = app.toasts.success;
    assert.equal(firstToast.id, 'first');
    const saving = handler('new', {});
    assert.equal(calls[1][1].text, 'Next row', 'The stable handler uses the latest rows');
    app.props.isStopping = true;
    assert.equal(app.panel().props.onMarkTask, undefined);
    assert.deepEqual(app.toasts.dismiss, [['first']]);
    firstToast.action.onClick();
    pending.resolve({ id: 'late', start_seconds: 8, end_seconds: null });
    await saving;
    assert.equal(app.toasts.success.length, 1);
    assert.equal(calls.length, 2, 'Stale Undo sends no command');
  } finally { app.unmount(); }
});

test('live marks cap text at a word boundary and surface only known command errors', async () => {
  const calls = [];
  const known = ['A recording can have at most 100 task marks.', 'This recording has ended.'];
  const app = setup((command, args) => {
    calls.push([command, { ...args }]);
    return Promise.reject(known[calls.length - 1]);
  });
  try {
    app.panel(); await flush();
    const handler = app.panel().props.onMarkTask;
    const prefix = '🙂'.repeat(1998);
    const selection = { transcriptIds: ['early', 'later'], selectedText: ` ${prefix}\t long word ` };
    await handler('later', {}, selection);
    await handler('early', {});
    assert.equal(calls[0][1].text, prefix);
    assert.equal(calls[0][1].startSeconds, 0);
    assert.equal(calls[0][1].endSeconds, 7);
    assert.deepEqual(app.toasts.error, known.map(message => [message]));
  } finally { app.unmount(); }
});

test('live marking is scoped to a running live session and reports save failures without exposing errors', async () => {
  const calls = [];
  const app = setup((command, args) => {
    calls.push([command, { ...args }]);
    return Promise.reject(new Error('internal error, not for display'));
  });
  try {
    app.transcripts[0] = { id: 'early', text: 'Keep this whole row', audio_end_time: 3 };
    app.state.isRecording = false;
    assert.equal(app.panel().props.onMarkTask, undefined);
    app.state.isRecording = true;
    app.state.sessionMode = 'audio_only';
    assert.equal(app.panel(), undefined);
    app.state.sessionMode = 'live';
    app.state.sessionId = null;
    assert.equal(app.panel().props.onMarkTask, undefined);
    app.state.sessionId = 'live-session';
    app.props.isStopping = true;
    assert.equal(app.panel().props.onMarkTask, undefined);
    app.props.isStopping = false;
    app.panel(); await flush();
    await app.panel().props.onMarkTask('early', {});
    assert.deepEqual(calls, [['add_live_task_mark', {
      sessionId: 'live-session', text: 'Keep this whole row', startSeconds: null, endSeconds: null,
    }]]);
    assert.deepEqual(app.toasts.success, []);
    assert.deepEqual(app.toasts.error, [['Could not mark this passage as a task']]);
  } finally { app.unmount(); }
});
