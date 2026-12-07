import assert from 'node:assert/strict';
import { test } from 'node:test';
import { loadTsModule } from './load-ts-module.mjs';
import { createHookHarness } from './hook-harness.mjs';

function nodes(node) {
  if (Array.isArray(node)) return node.flatMap(nodes);
  if (!node || typeof node !== 'object') return [];
  if (typeof node.type === 'function') return nodes(node.type(node.props));
  return [node, ...nodes(node.props.children)];
}

// Load after the test enables its mock timers: without requestAnimationFrame the
// reveal steps on setTimeout and reads the clock.
function createView() {
  const harness = createHookHarness();
  const { VirtualizedTranscriptView } = loadTsModule('src/components/VirtualizedTranscriptView.tsx', {
    react: { ...harness.react, useReducer: () => [0, () => {}] },
    '@tanstack/react-virtual': { useVirtualizer: () => ({}) },
    '@/hooks/useAutoScroll': { useAutoScroll: () => ({}) },
    '@/hooks/useAudioPlayer': { usePlaybackTime: () => undefined },
    './ConfidenceIndicator': { ConfidenceIndicator: 'confidence' },
    './RecordingStatusBar': { RecordingStatusBar: 'status-bar' },
    './MeetingDetails/SpeakerLabelPopover': { SpeakerLabelPopover: 'speaker-label', SpeakerDot: 'speaker-dot' },
    './ui/button': { Button: 'button' },
    './ui/tooltip': { Tooltip: 'tooltip', TooltipTrigger: 'trigger', TooltipContent: 'tip' },
    'framer-motion': { motion: { div: 'div' }, AnimatePresence: 'presence' },
  });
  const rows = (segments, isRecording) => harness.render(() =>
    nodes(VirtualizedTranscriptView({ segments, isRecording, enableStreaming: true, onMarkTask() {} })))
    .filter(node => node.type === 'p' && String(node.props.className).includes('font-reading'));
  return {
    ...harness,
    /** Text of the newest row, and whether it is a normal (markable) row. */
    newest(segments, isRecording = true) {
      const row = rows(segments, isRecording).at(-1);
      return { text: row.props.children, settled: row.props['data-passage-text'] === true };
    },
  };
}

test('refreshing the segment array does not restart the reveal, and a finished reveal is a normal row', t => {
  t.mock.timers.enable({ apis: ['setTimeout', 'Date'] });
  const view = createView();
  t.after(view.unmount);
  const segment = { id: 'first', text: 'Die Besprechung beginnt am Freitag.', timestamp: 0 };
  assert.deepEqual(view.newest([segment]), { text: segment.text.slice(0, 5), settled: false });
  t.mock.timers.tick(200);
  const before = view.newest([segment]);
  assert.ok(before.text.length > 5 && before.text.length < segment.text.length);
  assert.ok(segment.text.startsWith(before.text));
  t.mock.timers.tick(200);
  const refreshed = view.newest([{ ...segment }]);
  assert.ok(refreshed.text.length > before.text.length, 'A new array with the same row continues the reveal');
  assert.equal(refreshed.settled, false);
  t.mock.timers.tick(1000);
  assert.deepEqual(view.newest([{ ...segment }]), { text: segment.text, settled: true });
  // Nothing restarts the reveal while no newer row arrives.
  t.mock.timers.tick(1000);
  assert.deepEqual(view.newest([segment]), { text: segment.text, settled: true });
});

test('a corrected segment and a stopped recording never display an earlier utterance', t => {
  t.mock.timers.enable({ apis: ['setTimeout', 'Date'] });
  const view = createView();
  t.after(view.unmount);
  const segment = { id: 'first', text: 'The meeting starts on Friday.', timestamp: 0 };
  const corrected = { ...segment, text: 'The meeting starts on Monday at nine.' };
  view.newest([segment]);
  t.mock.timers.tick(1000);
  assert.equal(view.newest([segment]).settled, true);
  const revealing = view.newest([corrected]);
  assert.equal(revealing.settled, false, 'Corrected text is revealed again');
  assert.ok(corrected.text.startsWith(revealing.text));
  t.mock.timers.tick(400);
  assert.ok(corrected.text.startsWith(view.newest([corrected]).text));
  assert.deepEqual(view.newest([corrected], false), { text: corrected.text, settled: true }, 'Stop shows the full row at once');
});
