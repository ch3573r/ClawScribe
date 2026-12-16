import assert from 'node:assert/strict';
import test from 'node:test';
import { createHookHarness, flush } from './hook-harness.mjs';
import { loadTsModule } from './load-ts-module.mjs';

const lib = loadTsModule('src/lib/interruptedRecordings.ts');
// Values made inside the module's context: compare them as plain data.
const plain = value => JSON.parse(JSON.stringify(value));
const jsx = (type, props) => ({ type, props });
const nodes = node => Array.isArray(node) ? node.flatMap(nodes) : node && typeof node === 'object' ? [node, ...nodes(node.props?.children)] : [];
const text = node => Array.isArray(node) ? node.map(text).join('') : typeof node === 'string' || typeof node === 'number' ? String(node)
  : node && typeof node.type === 'function' ? text(node.type(node.props)) : node ? text(node.props?.children) : '';

test('the scan result keeps why it stopped early and which recordings folders could not be read', () => {
  const scan = lib.readDiskScan({
    recordings: [], truncated: true, recordingActive: false,
    incomplete: { reason: 'time_limit', foldersNotChecked: 12, rootsNotChecked: 1 },
    unreachableRoots: [{ folder: 'R:/recordings', problem: 'missing' }, { folder: '', problem: 'missing' }, { folder: 'S:/rec', problem: 'new_kind' }],
  });
  assert.equal(scan.truncated, true);
  assert.deepEqual(plain(scan.incomplete), { reason: 'time_limit', foldersNotChecked: 12, rootsNotChecked: 1 });
  assert.deepEqual(plain(scan.unreachableRoots), [{ folder: 'R:/recordings', problem: 'missing' }, { folder: 'S:/rec', problem: 'unavailable' }]);
  // An older core sends neither field; a complete scan sends null and [].
  const older = lib.readDiskScan({ recordings: [], truncated: false, recordingActive: false });
  assert.equal(older.incomplete, undefined);
  assert.equal(older.unreachableRoots, undefined);
  assert.equal(lib.describeScanCoverage(lib.readDiskScan({ recordings: [], truncated: false, incomplete: null, unreachableRoots: [] })), null);
});

test('the scan line says what was not checked, with the count only when it is above zero', () => {
  const line = coverage => lib.describeScanCoverage({ truncated: true, unreachableRoots: [], ...coverage })?.summary;
  assert.equal(line({ incomplete: { reason: 'folder_limit', foldersNotChecked: 1, rootsNotChecked: 0 } }),
    'The scan stopped early: at least 1 recording folder not checked.');
  assert.equal(line({ incomplete: { reason: 'time_limit', foldersNotChecked: 40, rootsNotChecked: 2 } }),
    'The scan stopped early: at least 40 recording folders and 2 recordings locations not checked.');
  assert.equal(line({ incomplete: { reason: 'listing_limit', foldersNotChecked: 0, rootsNotChecked: 0 } }),
    'The scan stopped early, so not every recording folder was checked.');
  // An older core reports only `truncated`.
  assert.equal(line({ incomplete: undefined }), 'The scan stopped early, so not every recording folder was checked.');
});

test('each unreachable recordings folder is named with the reason in plain words', () => {
  const note = lib.describeScanCoverage({ truncated: false, incomplete: null, unreachableRoots: [
    { folder: 'R:/a', problem: 'missing' }, { folder: 'R:/b', problem: 'no_access' },
    { folder: 'R:/c', problem: 'not_a_plain_folder' }, { folder: 'R:/d', problem: 'unavailable' },
  ] });
  assert.equal(note.summary, '4 recordings locations could not be checked.');
  assert.deepEqual(plain(note.folders), [
    { folder: 'R:/a', problem: 'not found; it may be renamed, deleted or on a drive that is not connected' },
    { folder: 'R:/b', problem: 'access denied' },
    { folder: 'R:/c', problem: 'is a link, not a folder' },
    { folder: 'R:/d', problem: 'could not be read' },
  ]);
  assert.equal(lib.describeScanCoverage({ truncated: false, unreachableRoots: [{ folder: 'R:/a', problem: 'missing' }] }).summary,
    'One recordings location could not be checked.');
});

function recoveryHook({ scan, recover } = {}) {
  const hooks = createHookHarness();
  const calls = [];
  const { useTranscriptRecovery } = loadTsModule('src/hooks/useTranscriptRecovery.ts', {
    react: hooks.react,
    '@/lib/interruptedRecordings': lib,
    '@tauri-apps/api/core': { invoke: async (command, args) => {
      calls.push([command, args]);
      if (command === 'find_interrupted_recordings') return scan(args);
      if (command === 'has_audio_checkpoints') return true;
      if (command === 'recover_interrupted_recording') return recover(args);
      throw new Error('Unexpected command: ' + command);
    } },
    '@/services/indexedDBService': { indexedDBService: {
      getAllMeetings: async () => [], getMeetingMetadata: async () => null, getTranscripts: async () => [], markMeetingSaved: async () => {},
    } },
    '@/lib/summary-language-preferences': { applyPinnedSummaryLanguageToMeeting: async () => {} },
    sonner: { toast: { warning() {}, info() {} } },
  });
  return { calls, render: () => hooks.render(useTranscriptRecovery), hooks };
}

const disk = (folder, overrides = {}) => ({
  folder, title: 'Interrupted', startedAt: '2026-12-01T10:00:00Z', approxDurationSeconds: 60, sizeBytes: 1000,
  hasTranscript: true, transcriptLines: 3, hasCapture: true, hasAudio: true, reasons: ['capture'], reason: 'The recording was interrupted',
  registeredMeetingId: null, kept: false, ...overrides,
});

test('an incomplete scan is reported also when nothing was found, and Scan again asks for the thorough scan', async () => {
  const thorough = [];
  const h = recoveryHook({ scan: args => {
    thorough.push(args.thorough);
    return args.thorough
      ? { recordings: [disk('C:/Rec/late')], truncated: false, incomplete: null, unreachableRoots: [], recordingActive: false }
      : { recordings: [], truncated: true, incomplete: { reason: 'time_limit', foldersNotChecked: 7, rootsNotChecked: 0 },
        unreachableRoots: [{ folder: 'N:/share', problem: 'missing' }], recordingActive: false };
  } });
  await h.render().checkForRecoverableTranscripts();
  assert.equal(h.render().recoverableMeetings.length, 0);
  assert.deepEqual(plain(h.render().scanCoverage.incomplete), { reason: 'time_limit', foldersNotChecked: 7, rootsNotChecked: 0 });
  assert.equal(h.render().scanCoverage.unreachableRoots[0].folder, 'N:/share');
  assert.ok(!('thorough' in h.calls[0][1]), 'the ordinary scan does not send the new argument');

  const pending = h.render().checkForRecoverableTranscripts({ thorough: true });
  assert.equal(h.render().isThoroughScan, true);
  assert.equal(h.render().isLoading, true);
  await pending;
  assert.deepEqual(plain(thorough), [null, true]);
  assert.equal(h.render().isThoroughScan, false);
  assert.equal(h.render().recoverableMeetings.length, 1);
  assert.equal(lib.describeScanCoverage(h.render().scanCoverage), null);
  h.hooks.unmount();
});

test('Save transcript without audio sends transcriptOnly and returns what the core saved', async () => {
  const sent = [];
  const h = recoveryHook({
    scan: () => ({ recordings: [disk('C:/Rec/one')], truncated: false, incomplete: null, unreachableRoots: [], recordingActive: false }),
    recover: args => {
      sent.push(args);
      if (!args.transcriptOnly) throw 'The audio could not be rebuilt and free disk space is low: rebuilding may need up to 2.0 GB, and 0.5 GB is free. Your draft and original files were kept. Retry, or save the transcript without audio.';
      return { meetingId: 'saved', transcriptCount: 3, savedWithoutAudio: true, audioKeptForRetry: true,
        audioRecoveryStatus: { status: 'failed', chunk_count: 0, estimated_duration_seconds: 0, message: 'kept' } };
    },
  });
  await h.render().checkForRecoverableTranscripts();
  const id = h.render().recoverableMeetings[0].meetingId;
  await assert.rejects(h.render().recoverMeeting(id), /free disk space is low/);
  assert.ok(!('transcriptOnly' in sent[0]), 'an ordinary attempt does not send the new argument');
  assert.equal(h.render().recoverableMeetings.length, 1, 'the entry stays for Retry');
  const result = await h.render().recoverMeeting(id, { transcriptOnly: true });
  assert.equal(sent[1].transcriptOnly, true);
  assert.equal(sent[1].folder, 'C:/Rec/one');
  assert.equal(result.success, true);
  assert.equal(result.savedWithoutAudio, true);
  assert.equal(result.audioKeptForRetry, true);
  h.hooks.unmount();
});

test('the notice after recovery promises a retry only when the core kept the files for it', () => {
  const failed = { status: 'failed' };
  assert.deepEqual(plain(lib.describeRecoveryResult({ audioRecoveryStatus: failed, savedWithoutAudio: true, audioKeptForRetry: true })), {
    title: 'Meeting saved without audio',
    description: 'The recording files were kept. You can repair the audio later from the interrupted recordings list.',
  });
  assert.deepEqual(plain(lib.describeRecoveryResult({ audioRecoveryStatus: failed, savedWithoutAudio: true, audioKeptForRetry: false })), {
    title: 'Meeting saved without audio', description: 'No audio could be recovered.',
  });
  assert.equal(lib.describeRecoveryResult({ audioRecoveryStatus: failed, audioKeptForRetry: true }).description,
    'Transcripts saved. Audio recovery needs a retry; original recording files were kept.');
  for (const result of [{ audioRecoveryStatus: failed }, { audioRecoveryStatus: failed, audioKeptForRetry: false }]) {
    assert.doesNotMatch(lib.describeRecoveryResult(result).description, /needs a retry/);
  }
  assert.equal(lib.describeRecoveryResult({ audioRecoveryStatus: { status: 'success' }, transcriptCount: 2 }).description, 'Transcripts and audio recovered');
});

function dialog(props) {
  const hooks = createHookHarness();
  const { TranscriptRecovery } = loadTsModule('src/components/TranscriptRecovery/TranscriptRecovery.tsx', {
    react: hooks.react, 'react/jsx-runtime': { jsx, jsxs: jsx }, 'lucide-react': {},
    sonner: { toast: { error() {}, success() {} } },
    '@/components/ui/button': { Button: 'button' },
    '@/components/ui/dialog': { Dialog: 'dialog', DialogContent: 'content', DialogTitle: 'title', DialogDescription: 'description', DialogHeader: 'header', DialogFooter: 'footer' },
    '@/components/ui/scroll-area': { ScrollArea: 'scroll-area' }, '@/components/ui/alert': {},
    '@/lib/interruptedRecordings': lib,
  });
  const render = () => nodes(hooks.render(() => TranscriptRecovery({
    isOpen: true, recordingActive: false, onClose() {}, isScanning: false, scanFailed: false, hasUnverifiedFolders: false,
    onRetryScan() {}, onDelete: async () => {}, onLoadPreview: async () => [], onSaveOfflineTranscript: async () => 'cancelled', ...props,
  })));
  const button = label => render().find(node => node.type === 'button' && text(node) === label);
  return { render, button, hooks };
}

test('the dialog shows the scan line and Scan again when nothing was found, with a loading state', async () => {
  let scans = 0;
  const props = {
    recoverableMeetings: [],
    scanCoverage: { truncated: true, incomplete: { reason: 'time_limit', foldersNotChecked: 5, rootsNotChecked: 0 }, unreachableRoots: [{ folder: 'D:/Rec', problem: 'no_access' }] },
    onScanAgain: () => { scans++; },
  };
  const d = dialog(props);
  const all = d.render().map(text).join(' ');
  assert.match(all, /No interrupted recordings found\./);
  assert.match(all, /The scan stopped early: at least 5 recording folders not checked\./);
  assert.match(all, /D:\/Rec: access denied/);
  assert.equal(d.button('Scan again').props.variant, 'outline');
  d.button('Scan again').props.onClick();
  assert.equal(scans, 1);
  props.isScanning = true;
  props.isThoroughScan = true;
  assert.match(d.render().map(text).join(' '), /Checking all recording folders\. This can take up to 30 seconds\./);
  assert.equal(d.button('Scan again'), undefined);
  d.hooks.unmount();
});

test('the dialog shows nothing extra after a complete scan', () => {
  const d = dialog({ recoverableMeetings: [], scanCoverage: { truncated: false, incomplete: null, unreachableRoots: [] }, onScanAgain() {} });
  assert.equal(d.button('Scan again'), undefined);
  d.hooks.unmount();
});

test('the scan line also appears above a list of found recordings', () => {
  const d = dialog({
    recoverableMeetings: [{ meetingId: 'a', title: 'A', lastUpdated: Date.now(), startTime: Date.now(), transcriptCount: 1 }],
    scanCoverage: { truncated: false, incomplete: null, unreachableRoots: [{ folder: 'E:/Old', problem: 'not_a_plain_folder' }] },
    onScanAgain() {},
    onRecover: async () => {},
  });
  assert.match(d.render().map(text).join(' '), /E:\/Old: is a link, not a folder/);
  assert.ok(d.button('Scan again'));
  d.hooks.unmount();
});

test('after a failed attempt a draft with a transcript offers Save transcript without audio next to Retry', async () => {
  const attempts = [];
  const meeting = { meetingId: 'a', title: 'A', lastUpdated: Date.now(), startTime: Date.now(), transcriptCount: 2 };
  const props = {
    recoverableMeetings: [meeting],
    onRecover: async (id, options) => {
      attempts.push([id, options]);
      if (!options) throw new Error('No audio could be recovered yet. Retry, or save the transcript without audio.');
    },
  };
  const d = dialog(props);
  d.render(); await flush();
  assert.equal(d.button('Save transcript without audio'), undefined, 'offered only after a failure');
  await d.button('Recover').props.onClick();
  assert.equal(d.render().find(node => node.props?.role === 'alert').props.children,
    'No audio could be recovered yet. Retry, or save the transcript without audio.');
  assert.ok(d.button('Retry'));
  const save = d.button('Save transcript without audio');
  assert.equal(save.props.variant, 'outline');
  await save.props.onClick();
  assert.deepEqual(plain(attempts), [['a', null], ['a', { transcriptOnly: true }]]);
  assert.equal(d.render().find(node => node.props?.role === 'alert'), undefined);
  d.hooks.unmount();
});

test('a failed attempt without a transcript, or for a meeting already saved, does not offer a transcript-only save', async () => {
  for (const meeting of [
    { meetingId: 'empty', title: 'Empty', lastUpdated: Date.now(), startTime: Date.now(), transcriptCount: 0 },
    { meetingId: 'saved', title: 'Saved', lastUpdated: Date.now(), startTime: Date.now(), transcriptCount: 3, disk: disk('C:/Rec/saved', { registeredMeetingId: 'meeting-1' }) },
  ]) {
    const d = dialog({ recoverableMeetings: [meeting], onRecover: async () => { throw new Error('Rebuild failed.'); } });
    d.render(); await flush();
    await d.button('Recover').props.onClick();
    assert.ok(d.button('Retry'));
    assert.equal(d.button('Save transcript without audio'), undefined, meeting.meetingId);
    d.hooks.unmount();
  }
});

test('Settings scans again thoroughly and keeps the coverage of the last scan', async () => {
  const hooks = createHookHarness();
  const requests = [];
  const { useInterruptedRecordings } = loadTsModule('src/hooks/useInterruptedRecordings.ts', {
    react: hooks.react,
    '@/hooks/useTranscriptRecovery': { fetchRecoveryCandidates: async options => {
      requests.push(options);
      return { candidates: [], keptCount: 0, scanFailed: false, scan: options.thorough
        ? { recordings: [], truncated: false, recordingActive: false }
        : { recordings: [], truncated: true, recordingActive: false, incomplete: { reason: 'folder_limit', foldersNotChecked: 3, rootsNotChecked: 0 } } };
    } },
  });
  const render = () => hooks.render(() => useInterruptedRecordings(true));
  render(); await flush();
  assert.equal(render().coverage.incomplete.foldersNotChecked, 3);
  assert.deepEqual(plain(requests), [{}]);
  render().scanAgain();
  render();
  assert.equal(render().thoroughScanning, true);
  await flush();
  assert.deepEqual(plain(requests), [{}, { thorough: true }]);
  assert.equal(render().thoroughScanning, false);
  assert.equal(lib.describeScanCoverage(render().coverage), null);
  render().refresh();
  render(); await flush();
  assert.deepEqual(plain(requests.at(-1)), {});
  hooks.unmount();
});
