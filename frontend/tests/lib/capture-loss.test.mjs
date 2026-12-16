import assert from 'node:assert/strict';
import test from 'node:test';
import { loadTsModule } from './load-ts-module.mjs';
import { createHookHarness, flush } from './hook-harness.mjs';

const jsx = (type, props) => ({ type, props });
const nodes = node => Array.isArray(node) ? node.flatMap(nodes)
  : node && typeof node === 'object' ? [node, ...nodes(node.props?.children)] : [];
const text = node => Array.isArray(node) ? node.map(text).join('')
  : typeof node === 'string' || typeof node === 'number' ? String(node)
    : node === null || node === undefined || typeof node === 'boolean' ? '' : text(node.props?.children);
// What is on screen without opening the popover or a tooltip.
const visible = node => Array.isArray(node) ? node.map(visible).join('')
  : node && typeof node === 'object' ? (['popover-content', 'tooltip-content'].includes(node.type) ? '' : visible(node.props?.children))
    : typeof node === 'string' || typeof node === 'number' ? String(node) : '';
const message = node => visible(node).replace(/\s+/g, ' ').replace(/(Mark reviewed|Undo)$/, '').trim();
// Function components render in place, so the tree holds only host elements.
const expand = node => {
  if (Array.isArray(node)) return node.map(expand);
  if (!node || typeof node !== 'object') return node;
  if (typeof node.type === 'function') return expand(node.type(node.props));
  return { ...node, props: { ...node.props, children: expand(node.props?.children) } };
};

const rules = loadTsModule('src/lib/capture-loss.ts');
const { archiveReview } = loadTsModule('src/lib/archive-review.ts');

const event = (position_ms, lost_ms, source = 'system', place = 'mixer_late') =>
  ({ position_ms, lost_ms, lost_samples: lost_ms * 48, source, place });
const details = (extra = {}) => ({
  dropped_samples: 0, system_silence_periods: 0, backend: null, unfinished_segments: 0, empty_live_transcript: null,
  lost_ms: 0, loss_events: [], loss_events_omitted: 0, other_capture_gaps: false, longest_system_silence_ms: 0, ...extra,
});

test('the capture rule flags long losses, interruptions and old recordings, and reports short losses only', () => {
  const level = facts => rules.captureLossLevel({ incomplete: true, reviewed: false, lostMs: null, otherGaps: false, ...facts });
  assert.equal(level({ incomplete: false, lostMs: 20_000 }), 'none');
  assert.equal(level({ lostMs: 4 }), 'information');
  assert.equal(level({ lostMs: 999 }), 'information');
  assert.equal(level({ lostMs: 4, reviewed: true }), 'information');
  assert.equal(level({ lostMs: 1_000 }), 'attention');
  assert.equal(level({ lostMs: null }), 'attention');
  assert.equal(level({ lostMs: 0, otherGaps: true }), 'attention');
  assert.equal(level({ lostMs: 10_000, reviewed: true }), 'reviewed');
  assert.equal(level({ lostMs: null, reviewed: true }), 'reviewed');

  assert.deepEqual({ ...rules.captureLossFromOutcome({ capture_incomplete: true, capture_reviewed_at: '2026-12-16T10:00:00Z',
    capture_details: details({ lost_ms: 137, other_capture_gaps: true }) }) },
  { incomplete: true, reviewed: true, lostMs: 137, otherGaps: true });
  assert.deepEqual({ ...rules.captureLossFromOutcome({ capture_incomplete: true }) },
    { incomplete: true, reviewed: false, lostMs: null, otherGaps: false });
  assert.deepEqual({ ...rules.captureLossFromRow({ capture_incomplete: true, capture_lost_ms: 4, capture_other_gaps: false, capture_reviewed: true }) },
    { incomplete: true, reviewed: true, lostMs: 4, otherGaps: false });
});

test('amounts and positions read like the transcript times', () => {
  assert.equal(rules.formatLostAudio(4), '0.004 s');
  assert.equal(rules.formatLostAudio(137), '0.137 s');
  assert.equal(rules.formatLostAudio(1_000), '1.0 s');
  assert.equal(rules.formatLostAudio(12_440), '12.4 s');
  assert.equal(rules.formatLostAudio(59_990), '1 min');
  assert.equal(rules.formatLostAudio(125_000), '2 min 5 s');
  assert.equal(rules.formatCapturePosition(0), '00:00');
  assert.equal(rules.formatCapturePosition(87_900), '01:27');
  assert.equal(rules.formatCapturePosition(3_723_000), '1:02:03');
  const summary = rules.captureLossSummary(details({
    lost_ms: 300, loss_events: [event(90_000, 100, 'microphone'), event(5_000, 200)], loss_events_omitted: 3,
  }));
  assert.deepEqual(Array.from(summary.events, item => item.position_ms), [5_000, 90_000]);
  assert.equal(summary.morePlaces, 4);
  assert.equal(summary.inputs, "the microphone and the other participants' audio");
});

function noticeView(outcome, invoke = async () => '2026-12-16T10:00:00+00:00') {
  const hooks = createHookHarness();
  const calls = [];
  const changes = [];
  const jumps = [];
  const { CaptureLossNotice } = loadTsModule('src/components/MeetingDetails/CaptureLossNotice.tsx', {
    react: hooks.react,
    'react/jsx-runtime': { jsx, jsxs: jsx },
    '@tauri-apps/api/core': { invoke: async (command, args) => { calls.push([command, { ...args }]); return invoke(command, args); } },
    '@/components/ui/button': { Button: 'button' },
    '@/components/ui/popover': { Popover: 'popover', PopoverTrigger: 'popover-trigger', PopoverContent: 'popover-content' },
    '@/components/ui/tooltip': { Tooltip: 'tooltip', TooltipTrigger: 'tooltip-trigger', TooltipContent: 'tooltip-content' },
  });
  let current = outcome;
  const view = {
    calls, changes, jumps,
    set outcome(value) { current = value; },
    render: ({ audioReady = true } = {}) => expand(hooks.render(() => CaptureLossNotice({
      meetingId: 'meeting', outcome: current, onJump: audioReady ? seconds => jumps.push(seconds) : undefined,
      onReviewedChange: value => changes.push(value),
    }))),
    unmount: hooks.unmount,
  };
  return view;
}

const banner = tree => nodes(tree).find(node => node.props?.role === 'alert');
const button = (tree, label) => nodes(tree).find(node => node.type === 'button' && text(node) === label);

test('a long loss shows the amount, the input and the first position, which plays from there', t => {
  const view = noticeView({ capture_incomplete: true, capture_details: details({
    dropped_samples: 597_120, lost_ms: 12_440,
    loss_events: [event(87_900, 12_000), event(3_723_000, 400), event(120_000, 40)], loss_events_omitted: 2,
  }) });
  t.after(view.unmount);
  const tree = view.render();
  const alert = banner(tree);
  assert.ok(alert);
  assert.equal(message(alert), "Meeting needs review. 12.4 s is missing from the other participants' audio at 01:27 and 4 more places. "
    + 'Notes can cover only the saved transcript. Retranscription cannot restore missing sound.');
  button(tree, '01:27').props.onClick();
  assert.deepEqual(view.jumps, [87.9]);

  const list = nodes(tree).find(node => node.type === 'popover-content');
  assert.equal(text(nodes(tree).find(node => node.type === 'popover-trigger')), '4 more places');
  assert.deepEqual(nodes(list).filter(node => node.type === 'li').map(item => visible(item)), [
    "01:2712.0 s from the other participants' audio",
    "02:000.040 s from the other participants' audio",
    "1:02:030.400 s from the other participants' audio",
  ]);
  assert.equal(text(nodes(list).find(node => node.type === 'tooltip-content')), 'mixer_late · 576000 samples');
  assert.match(text(list), /2 more places are not listed\./);
  button(list, '1:02:03').props.onClick();
  assert.deepEqual(view.jumps, [87.9, 3723]);
  assert.equal(text(button(tree, 'Mark reviewed')), 'Mark reviewed');
});

test('positions are plain text while saved audio is not ready', t => {
  const view = noticeView({ capture_incomplete: true, capture_details: details({ lost_ms: 2_000, loss_events: [event(61_000, 2_000, 'microphone')] }) });
  t.after(view.unmount);
  const tree = view.render({ audioReady: false });
  assert.match(message(banner(tree)), /2\.0 s is missing from the microphone at 01:01\./);
  assert.equal(button(tree, '01:01'), undefined);
});

test('an interruption without counted loss and an old recording without amounts keep a banner without numbers', t => {
  const interrupted = noticeView({ capture_incomplete: true, capture_details: details({ other_capture_gaps: true }) });
  t.after(interrupted.unmount);
  assert.match(message(banner(interrupted.render())), /^Meeting needs review\. Capture was interrupted, so some audio may be missing\. Notes/);

  const old = noticeView({ capture_incomplete: true, capture_details: { dropped_samples: 788, system_silence_periods: 0, backend: null, unfinished_segments: 0, empty_live_transcript: null } });
  t.after(old.unmount);
  const tree = old.render();
  const shown = message(banner(tree));
  assert.match(shown, /Some audio was lost during capture\. Older recordings do not store how much or where\./);
  assert.doesNotMatch(shown, /\d/);
  assert.ok(button(tree, 'Mark reviewed'));

  const none = noticeView({ capture_incomplete: true });
  t.after(none.unmount);
  assert.match(text(banner(none.render())), /Some audio was lost during capture\./);
});

test('a short loss is a quiet line with the jump and no banner or review action', t => {
  const view = noticeView({ capture_incomplete: true, capture_details: details({ dropped_samples: 178, lost_ms: 4, loss_events: [event(0, 4)] }) });
  t.after(view.unmount);
  const tree = view.render();
  assert.equal(banner(tree), undefined);
  assert.equal(message(tree), "0.004 s missing from the other participants' audio at 00:00.");
  assert.equal(button(tree, 'Mark reviewed'), undefined);
  button(tree, '00:00').props.onClick();
  assert.deepEqual(view.jumps, [0]);

  const complete = noticeView({ capture_incomplete: false, capture_details: details() });
  t.after(complete.unmount);
  assert.equal(complete.render(), null);
});

test('Mark reviewed and Undo call the command and leave a quiet reviewed line', async t => {
  const outcome = { capture_incomplete: true, capture_details: details({ lost_ms: 10_000, loss_events: [event(30_000, 10_000)] }) };
  const view = noticeView(outcome, async (_command, args) => args.reviewed ? '2026-12-16T10:00:00+00:00' : null);
  t.after(view.unmount);
  button(view.render(), 'Mark reviewed').props.onClick();
  assert.equal(button(view.render(), 'Mark reviewed').props.disabled, true);
  await flush();
  assert.deepEqual(view.calls, [['set_capture_reviewed', { meetingId: 'meeting', reviewed: true }]]);
  assert.deepEqual(view.changes, ['2026-12-16T10:00:00+00:00']);

  view.outcome = { ...outcome, capture_reviewed_at: '2026-12-16T10:00:00+00:00' };
  const reviewed = view.render();
  assert.equal(banner(reviewed), undefined);
  assert.equal(message(reviewed),
    "Capture problems reviewed. 10.0 s missing from the other participants' audio at 00:30.");
  button(reviewed, 'Undo').props.onClick();
  await flush();
  assert.deepEqual(view.calls.at(-1), ['set_capture_reviewed', { meetingId: 'meeting', reviewed: false }]);
  assert.deepEqual(view.changes, ['2026-12-16T10:00:00+00:00', null]);
});

test('a failed review save keeps the banner and says why', async t => {
  const view = noticeView({ capture_incomplete: true }, async () => { throw 'This meeting has no capture status to review'; });
  t.after(view.unmount);
  button(view.render(), 'Mark reviewed').props.onClick();
  await flush();
  const tree = view.render();
  assert.deepEqual(view.changes, []);
  assert.match(message(banner(tree)), /This meeting has no capture status to review\.$/);
  assert.equal(button(tree, 'Mark reviewed').props.disabled, false);
});

const row = extra => ({
  id: 'meeting', has_folder: true, has_transcript: true, has_summary: true, summary_status: 'completed',
  audio_save_failed: false, transcription_incomplete: false, capture_incomplete: true,
  recording_files_incomplete: false, recovery_files_elsewhere: false, pending_file_sync: false,
  recording_source: 'recording', duration_seconds: 60, capture_lost_ms: null, capture_other_gaps: false, capture_reviewed: false,
  ...extra,
});

test('the archive groups meetings by the same capture rule', () => {
  const attention = extra => archiveReview(row(extra)).needsAttention;
  const warned = extra => archiveReview(row(extra)).warnings.includes('Audio was lost during capture');
  assert.equal(attention({ capture_lost_ms: 4 }), false);
  assert.equal(warned({ capture_lost_ms: 4 }), false);
  assert.equal(attention({ capture_lost_ms: 10_000 }), true);
  assert.equal(warned({ capture_lost_ms: 10_000 }), true);
  assert.equal(attention({ capture_lost_ms: 10_000, capture_reviewed: true }), false);
  assert.equal(attention({ capture_lost_ms: null }), true);
  assert.equal(attention({ capture_lost_ms: null, capture_reviewed: true }), false);
  assert.equal(attention({ capture_lost_ms: 0, capture_other_gaps: true }), true);
  // Rows from an app version without these fields keep the old behaviour.
  const { capture_lost_ms: _a, capture_other_gaps: _b, capture_reviewed: _c, ...legacy } = row({});
  assert.equal(archiveReview(legacy).needsAttention, true);
  // A reviewed capture problem does not hide a separate recovery need.
  assert.equal(archiveReview(row({ capture_lost_ms: 10_000, capture_reviewed: true, transcription_incomplete: true })).needsAttention, true);
});

test('the archive list puts only meetings that need attention under that heading', t => {
  const hooks = createHookHarness();
  t.after(hooks.unmount);
  const { ArchiveMeetingRows } = loadTsModule('src/components/Archive/ArchiveMeetingRows.tsx', {
    react: hooks.react,
    'react/jsx-runtime': { jsx, jsxs: jsx },
    'lucide-react': {}, 'next/link': 'link',
    '@tauri-apps/api/core': { invoke: async () => [] },
    '@tauri-apps/api/event': { listen: async () => () => {} },
    '@/components/ui/button': { Button: 'button' }, '@/components/ui/checkbox': { Checkbox: 'checkbox' },
    '@/components/ui/dropdown-menu': {}, '@/components/ui/tooltip': {},
    '@/components/MeetingDetails/ProjectTags': { ProjectTags: 'project-tags' },
    '@/components/Sidebar/SidebarProvider': { useSidebar: () => ({}) },
    './ArchiveAudioRemoval': { ArchiveAudioRemoval: 'audio-removal' },
  });
  const meetings = ['short', 'long', 'reviewed', 'old'].map(id => ({ id, title: id, created_at: '2026-12-16' }));
  const metadata = new Map([
    ['short', row({ id: 'short', capture_lost_ms: 4 })],
    ['long', row({ id: 'long', capture_lost_ms: 10_000 })],
    ['reviewed', row({ id: 'reviewed', capture_lost_ms: 10_000, capture_reviewed: true })],
    ['old', row({ id: 'old', capture_lost_ms: null })],
  ]);
  const tree = hooks.render(() => ArchiveMeetingRows({
    meetings, projectTags: [], status: { metadata, error: false, refresh: async () => {} },
    onOpen() {}, onBulk() {}, onAsk() {},
  }));
  const section = nodes(tree).find(node => node.type === 'section');
  assert.equal(text(nodes(section).find(node => node.type === 'h2')), 'Meetings that need attention');
  const titles = node => nodes(node).filter(item => item.type === 'link' && item.props.className?.includes('truncate')).map(text);
  assert.deepEqual(titles(section), ['long', 'old']);
  const rest = nodes(tree).filter(node => node.type === 'ul').at(-1);
  assert.deepEqual(titles(rest), ['short', 'reviewed']);
});
