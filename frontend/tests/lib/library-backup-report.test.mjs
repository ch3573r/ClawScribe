import assert from 'node:assert/strict';
import test from 'node:test';
import { loadTsModule } from './load-ts-module.mjs';
import { createHookHarness } from './hook-harness.mjs';

const jsx = (type, props) => ({ type, props });
const flatten = node => !node || typeof node !== 'object' ? [] : Array.isArray(node)
  ? node.flatMap(flatten) : [node, ...flatten(node.props?.children)];
const text = node => typeof node === 'string' || typeof node === 'number' ? String(node)
  : Array.isArray(node) ? node.map(text).join('') : node ? text(node.props?.children) : '';

for (const restore of [false, true]) {
  test(`${restore ? 'restore' : 'backup'} displays every incomplete meeting in a persistent report`, async () => {
    const hooks = createHookHarness();
    const notifications = [];
    let refreshes = 0;
    let pickerPath = 'synthetic.zip';
    let invokeFails = false;
    let invokes = 0;
    let expectedRestore = restore;
    let report = { meetings: 3, skipped: 1, files: 2, omitted_saved_live_answers: 2, incomplete_meetings: [
      { meeting_id: 'recovered', title: 'Recovered meeting', recovery_files_excluded: true, audio_unavailable: false, recording_folder_missing: false },
      { meeting_id: 'pending', title: 'Pending recovery', recovery_files_excluded: true, audio_unavailable: true, recording_folder_missing: false },
      { meeting_id: 'missing', title: 'Missing recording', recovery_files_excluded: false, audio_unavailable: true, recording_folder_missing: true },
    ] };
    const { LibraryBackup } = loadTsModule('src/components/LibraryBackup.tsx', {
      react: { ...hooks.react, useId: () => 'repair-note' }, 'react/jsx-runtime': { jsx, jsxs: jsx },
      '@/components/ui/button': { Button: 'button' },
      '@/components/ui/checkbox': { Checkbox: 'checkbox' },
      '@/components/ui/input': { Input: 'input' },
      '@/components/ui/switch': { Switch: 'switch' },
      '@/components/ScheduledBackups': { ScheduledBackups: 'ScheduledBackups' },
      '@/components/ui/dialog': Object.fromEntries(['Dialog', 'DialogContent', 'DialogHeader', 'DialogTitle', 'DialogDescription'].map(name => [name, name])),
      '@/contexts/RecordingStateContext': { useRecordingState: () => ({}) },
      '@/components/Sidebar/SidebarProvider': { useSidebar: () => ({ refetchMeetings: async () => { refreshes++; }, refreshProjectTags: async () => { refreshes++; } }) },
      '@tauri-apps/api/core': { invoke: async (command, args) => {
        // The core opens the dialogs; the picker commands return the chosen path.
        if (command === 'pick_backup_save_path' || command === 'pick_backup_restore_path') {
          assert.equal(command, expectedRestore ? 'pick_backup_restore_path' : 'pick_backup_save_path');
          return pickerPath;
        }
        invokes++;
        assert.equal(command, expectedRestore ? 'restore_library' : 'backup_library');
        if (expectedRestore) assert.equal(args.repairMissingAudio, false);
        if (invokeFails) throw new Error('Synthetic archive failure');
        return report;
      } },
      sonner: { toast: Object.fromEntries(['success', 'warning', 'error'].map(kind => [kind, (title, options) => notifications.push({ kind, title, ...options })])) },
    });
    const render = () => hooks.render(() => LibraryBackup());
    const run = (nextRestore = restore) => {
      expectedRestore = nextRestore;
      const nodes = flatten(render());
      return nextRestore
        ? nodes.find(node => node.type === 'button' && text(node) === 'Choose archive to restore').props.onClick()
        : nodes.find(node => node.type === 'form').props.onSubmit({ preventDefault() {} });
    };
    await run();
    assert.equal(notifications[0].kind, 'warning');
    const alert = flatten(render()).find(node => node.props?.role === 'alert');
    assert.ok(alert);
    assert.match(text(alert), /Recovered meeting: recovery files excluded/);
    assert.match(text(alert), /Pending recovery: recovery files excluded; saved audio unavailable/);
    assert.match(text(alert), /Missing recording: recording folder missing; saved audio unavailable/);
    assert.match(text(alert), /keep a separate copy/);
    assert.match(text(render()), /2 saved live answers were excluded/);
    assert.equal(refreshes, restore ? 2 : 0);
    // Cancelling either picker preserves the last completed report.
    pickerPath = null;
    await run(!restore);
    assert.equal(invokes, 1);
    assert.equal(text(flatten(render()).find(node => node.props?.role === 'alert')), text(alert));
    assert.match(text(render()), /2 saved live answers were excluded/);
    // A selected file starts a fresh operation, even when that operation fails.
    pickerPath = 'synthetic.zip'; invokeFails = true;
    await run(!restore);
    assert.equal(notifications.at(-1).kind, 'error');
    assert.equal(flatten(render()).find(node => node.props?.role === 'alert'), undefined);
    assert.doesNotMatch(text(render()), /saved live answers were excluded/);
    invokeFails = false;
    await run();
    assert.ok(flatten(render()).find(node => node.props?.role === 'alert'));
    report = { meetings: 3, files: 3, skipped: 0, omitted_saved_live_answers: 1 };
    await run();
    assert.equal(notifications.at(-1).kind, 'warning');
    assert.match(text(flatten(render()).find(node => node.props?.role === 'alert')), /1 saved live answer was excluded/);
    report = { meetings: 3, files: 0, skipped: 0, audio_excluded: true };
    await run();
    const excluded = flatten(render()).find(node => node.props?.role === 'alert');
    assert.match(text(excluded), /This backup does not include recording audio/);
    assert.match(notifications.at(-1).description, /This backup does not include recording audio/);
    report = { meetings: 3, files: 1, skipped: 0, missing_documents: [
      { document_id: 'doc', name: 'Budget.pdf', meetings: [{ meeting_id: 'meeting', title: 'Planning' }] },
    ] };
    await run();
    assert.equal(notifications.at(-1).kind, 'warning');
    assert.match(notifications.at(-1).description, /1 reference file is missing/);
    assert.doesNotMatch(notifications.at(-1).description, /Budget|Planning/);
    const missing = text(flatten(render()).find(node => node.props?.role === 'alert'));
    assert.match(missing, /Budget\.pdf.*Planning/);
    assert.match(missing, restore ? /Restore an older backup/ : /extracted text/);
    // A later complete operation replaces the old warning instead of leaving it stale.
    report = { meetings: 3, files: 3, skipped: 0, incomplete_meetings: [] };
    await run();
    assert.equal(notifications.at(-1).kind, 'success');
    assert.equal(flatten(render()).find(node => node.props?.role === 'alert'), undefined);
    report = { ...report, skipped_template_items: 2 };
    await run();
    assert.equal(notifications.at(-1).kind, 'warning');
    assert.match(text(flatten(render()).find(node => node.props?.role === 'alert')), /Skipped 2 template items/);
    if (restore) {
      report = { meetings: 0, files: 0, skipped: 1, unavailable_audio_locations: 1 };
      await run();
      assert.equal(notifications.at(-1).kind, 'warning');
      assert.match(text(flatten(render()).find(node => node.props?.role === 'alert')), /Recording locations were unavailable for 1 meeting/);
    }
  });
}

test('encrypted backup confirms the passphrase and restore prompts only after archive detection', async () => {
  const hooks = createHookHarness();
  const commands = [];
  const archive = 'synthetic.clawbackup';
  const phrase = ['synthetic', 'sample'].join(' ');
  const { LibraryBackup } = loadTsModule('src/components/LibraryBackup.tsx', {
    react: { ...hooks.react, useId: () => 'repair-note' }, 'react/jsx-runtime': { jsx, jsxs: jsx },
    '@/components/ui/button': { Button: 'button' },
    '@/components/ui/checkbox': { Checkbox: 'checkbox' },
    '@/components/ui/input': { Input: 'input' },
    '@/components/ui/switch': { Switch: 'switch' },
    '@/components/ScheduledBackups': { ScheduledBackups: 'ScheduledBackups' },
    '@/components/ui/dialog': Object.fromEntries(['Dialog', 'DialogContent', 'DialogHeader', 'DialogTitle', 'DialogDescription'].map(name => [name, name])),
    '@/contexts/RecordingStateContext': { useRecordingState: () => ({}) },
    '@/components/Sidebar/SidebarProvider': { useSidebar: () => ({ refetchMeetings: async () => {}, refreshProjectTags: async () => {} }) },
    '@tauri-apps/api/core': { invoke: async (command, args) => {
      commands.push({ command, args });
      if (command.startsWith('pick_backup_')) return archive;
      if (command === 'restore_library' && !args.passphrase) throw 'Enter the passphrase for this backup.';
      if (command === 'restore_library' && args.passphrase !== phrase) throw 'The passphrase is incorrect or the encrypted backup is damaged.';
      return { meetings: 1, files: 1, skipped: 0, repaired_audio: 1 };
    } },
    sonner: { toast: { success() {}, warning() {}, error() {} } },
  });
  const render = () => flatten(hooks.render(() => LibraryBackup()));
  const find = (type, label) => render().find(node => node.type === type && (label === undefined || text(node) === label));
  const enter = (index, value) => render().filter(node => node.type === 'input')[index].props.onChange({ target: { value } });
  const submit = () => find('form').props.onSubmit({ preventDefault() {} });
  find('switch').props.onCheckedChange(true);
  enter(0, phrase);
  enter(1, 'different');
  assert.equal(find('button', 'Save backup').props.disabled, true);
  enter(1, phrase);
  await submit();
  assert.equal(commands[0].args.encrypted, true);
  assert.match(commands[0].args.suggestedName, /\.clawbackup$/);
  assert.equal(commands[1].command, 'backup_library');
  assert.deepEqual({ ...commands[1].args }, { path: archive, passphrase: phrase });
  assert.ok(render().filter(node => node.type === 'input').every(node => node.props.value === ''));

  const repair = find('checkbox');
  const nodes = render();
  const restoreButton = nodes.findIndex(node => node.type === 'button' && text(node) === 'Choose archive to restore');
  const repairControl = nodes.findIndex(node => node.type === 'checkbox');
  assert.ok(repairControl < restoreButton);
  const repairNote = nodes.find(node => node.type === 'p' && node.props.id === repair.props['aria-describedby']);
  assert.match(text(repairNote), /may also bring back audio you removed before this version/i);
  assert.equal(repair.props.checked, false);
  repair.props.onCheckedChange(true);
  await find('button', 'Choose archive to restore').props.onClick();
  assert.equal(commands[3].args.passphrase, undefined);
  assert.equal(commands[3].args.repairMissingAudio, true);
  enter(0, 'different');
  await submit();
  assert.ok(find('button', 'Unlock and restore'));
  assert.equal(find('input').props.value, '');
  enter(0, phrase);
  await submit();
  assert.equal(commands[5].command, 'restore_library');
  assert.deepEqual({ ...commands[5].args }, { path: archive, passphrase: phrase, repairMissingAudio: true });
  assert.equal(find('button', 'Unlock and restore'), undefined);
  assert.equal(find('checkbox').props.checked, false);
});
