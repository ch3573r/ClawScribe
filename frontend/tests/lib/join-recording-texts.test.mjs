import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { createHookHarness } from './hook-harness.mjs';
import { loadTsModule } from './load-ts-module.mjs';

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const read = relative => fs.readFileSync(path.join(root, relative), 'utf8');
const jsx = (type, props) => ({ type, props });
const nodes = node => Array.isArray(node) ? node.flatMap(nodes) : node && typeof node === 'object' ? [node, ...nodes(node.props?.children)] : [];
const text = node => Array.isArray(node) ? node.map(text).join('') : typeof node === 'string' ? node : node ? text(node.props?.children) : '';

function upcoming() {
  const hooks = createHookHarness();
  return loadTsModule('src/components/UpcomingMeetings.tsx', {
    react: hooks.react, 'react/jsx-runtime': { jsx, jsxs: jsx }, 'lucide-react': {},
    '@/components/ui/button': { Button: 'button' },
    '@/components/ui/tooltip': { Tooltip: 'tooltip', TooltipTrigger: 'tooltip-trigger', TooltipContent: 'tooltip-content' },
    '@/components/MeetingDetails/SeriesPreparation': { UpcomingSeriesPreparation: 'Brief' },
    '@/hooks/useUpcomingEvents': { useUpcomingEvents: () => ({}) },
    '@/hooks/useJoinRecording': { supportsJoinRecording: () => true, useJoinRecording: () => ({}) },
    '@/lib/openExternal': { openExternal: async () => {} },
  });
}

test('the Join and record tooltip says what happens: from 15 minutes before the start, joining records until the call ends', () => {
  const { JOIN_AND_RECORD_HINT, renderJoinAndRecordButton } = upcoming();
  assert.equal(JOIN_AND_RECORD_HINT,
    'Opens the meeting link. From 15 minutes before the start, joining the call starts the recording; it stops when the call ends.');
  const joined = [];
  const recording = { busy: false, pending: null, join: entry => joined.push(entry) };
  const tree = nodes(renderJoinAndRecordButton(recording, { id: 'event' }));
  const button = tree.find(node => node.type === 'button');
  assert.equal(button.props.children, 'Join and record');
  assert.equal(button.props.variant, 'outline');
  assert.equal(text(tree.find(node => node.type === 'tooltip-content')), JOIN_AND_RECORD_HINT);
  button.props.onClick();
  assert.deepEqual(joined.map(entry => entry.id), ['event']);
  assert.equal(nodes(renderJoinAndRecordButton({ ...recording, pending: { id: 'x' } }, { id: 'event' })).find(node => node.type === 'button').props.disabled, true);
  assert.doesNotMatch(JOIN_AND_RECORD_HINT, /\b(five|5) minutes/);
});

test('the waiting line says the request lasts until the meeting ends and the recording stops with the call', () => {
  const { renderJoinRecordingStatus } = upcoming();
  const status = pending => text(nodes(renderJoinRecordingStatus({ pending, busy: false, cancel() {}, confirm() {} })).find(node => node.props?.role === 'status'));
  assert.equal(status({ id: 'a', subject: 'Planning', opening: false, promptKey: null }),
    'Waiting for the call for “Planning” until the meeting ends. Recording starts when you join, from 15 minutes before the start, and stops when the call ends.');
  assert.equal(status({ id: 'a', subject: 'Planning', opening: true, promptKey: null }), 'Opening “Planning”…');
  assert.equal(status({ id: 'a', subject: 'Planning', opening: false, promptKey: 'k' }), 'Is this the call for “Planning”?');
});

test('both Join and record buttons use the shared button with its explanation', () => {
  for (const file of ['src/components/UpcomingMeetings.tsx', 'src/components/Sidebar/NextUpCard.tsx']) {
    const source = read(file);
    assert.match(source, /renderJoinAndRecordButton\(recording, (entry|next)\)/, file);
    assert.equal((source.match(/>Join and record</g) ?? []).length, file.endsWith('UpcomingMeetings.tsx') ? 1 : 0, file);
  }
});

test('the automatic stop setting says Join and record recordings always stop when the call ends', () => {
  assert.match(read('src/components/settings/CallDetectionSettings.tsx'),
    /description="For recordings that call detection started\. Recordings from Join and record always stop when the call ends\. Switching browser tabs keeps the recording running\."/);
});
