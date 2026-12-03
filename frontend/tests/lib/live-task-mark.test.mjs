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

function setup(invoke) {
  const panelHooks = createHookHarness();
  const viewHooks = createHookHarness();
  const toasts = { success: [], error: [] };
  const state = { isRecording: true, isPaused: false, status: 'recording', sessionMode: 'live', sessionId: 'live-session' };
  const transcripts = [
    { id: 'early', text: 'Please send the plan.', audio_start_time: 0, audio_end_time: 3 },
    { id: 'later', text: 'To the team tomorrow.', audio_start_time: 5, audio_end_time: 7 },
  ];
  const { TranscriptPanel } = loadTsModule('src/app/_components/TranscriptPanel.tsx', {
    react: panelHooks.react,
    'sonner': { toast: Object.fromEntries(Object.entries(toasts).map(([key, calls]) => [key, (...args) => calls.push(args)])) },
    '@tauri-apps/api/core': { invoke },
    '@/components/VirtualizedTranscriptView': { VirtualizedTranscriptView: 'transcript-view' },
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
    select(value) { selection = value; selectionChanged(); },
    unmount() { viewHooks.unmount(); panelHooks.unmount(); },
  };
}

const taskButton = (nodes, label) => nodes.find(node => node.type === 'button' && node.props['aria-label'] === label);

test('a live click saves the selected passage without a dialog or model and Undo removes that mark', async t => {
  t.mock.timers.enable({ apis: ['setInterval'] });
  const add = deferred();
  const calls = [];
  const app = setup((command, args) => {
    calls.push([command, { ...args }]);
    if (command === 'add_live_task_mark') return add.promise;
    if (command === 'remove_live_task_mark') return Promise.resolve();
    assert.fail(`Unexpected command: ${command}`);
  });
  try {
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
    assert.equal(taskButton(app.view(), 'Mark selected text as task').props.disabled, true);
    assert.equal(app.toasts.success.length, 0);
    add.resolve('task-mark');
    await flush();
    assert.equal(taskButton(app.view(), 'Mark selected text as task').props.disabled, false);
    const [[message, { action }]] = app.toasts.success;
    assert.equal(message, 'Marked as task');
    assert.equal(action.label, 'Undo');
    action.onClick();
    await flush();
    assert.deepEqual(calls[1], ['remove_live_task_mark', { sessionId: 'live-session', id: 'task-mark' }]);
    assert.deepEqual(app.toasts.error, []);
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
    await app.panel().props.onMarkTask('early', {});
    assert.deepEqual(calls, [['add_live_task_mark', {
      sessionId: 'live-session', text: 'Keep this whole row', startSeconds: null, endSeconds: null,
    }]]);
    assert.deepEqual(app.toasts.success, []);
    assert.deepEqual(app.toasts.error, [['Could not mark this passage as a task']]);
  } finally { app.unmount(); }
});
