import assert from 'node:assert/strict';
import test from 'node:test';
import { createHookHarness, deferred, flush } from './hook-harness.mjs';
import { loadTsModule } from './load-ts-module.mjs';

const jsx = (type, props) => ({ type, props });
const nodes = node => Array.isArray(node) ? node.flatMap(nodes)
  : node?.props ? [node, ...nodes(node.props.children)] : [];
const copy = node => Array.isArray(node) ? node.map(copy).join('')
  : typeof node === 'string' ? node : node?.props ? copy(node.props.children) : '';

test('the first scheduled backup can exclude audio and previews the selected size', async t => {
  const hooks = createHookHarness();
  t.after(hooks.unmount);
  const calls = [];
  let status = { enabled: false, destination: null, exclude_audio: false, last_success: null };
  let onScheduleChanged;
  const { ScheduledBackups } = loadTsModule('src/components/ScheduledBackups.tsx', {
    react: { ...hooks.react, useId: () => 'field' },
    'react/jsx-runtime': { jsx, jsxs: jsx, Fragment: 'fragment' },
    '@/components/ui/button': { Button: 'button' },
    '@/components/ui/switch': { Switch: 'switch' },
    '@tauri-apps/api/event': { listen: async (_event, callback) => {
      onScheduleChanged = callback;
      return () => {};
    } },
    '@tauri-apps/api/core': { invoke: async (command, args) => {
      calls.push([command, args]);
      if (command === 'scheduled_backup_status') return status;
      if (command === 'measure_archive_storage') {
        return { saved_audio_bytes: 65 * 1024, database_bytes: 1024, reference_bytes: 1024, partial: false, unavailable_folders: 0 };
      }
      assert.equal(command, 'choose_scheduled_backup_folder');
      status = { ...status, enabled: true, destination: 'Backups', exclude_audio: args.excludeAudio ?? status.exclude_audio };
    } },
  });
  const render = () => hooks.render(() => ScheduledBackups({ disabled: false }));
  render(); await flush();
  assert.match(copy(render()), /Estimated size per backup.*67 KiB/);
  nodes(render()).find(node => node.type === 'switch').props.onCheckedChange(true);
  assert.match(copy(render()), /Estimated size per backup.*2 KiB/);
  assert.match(copy(render()), /Older scheduled copies with audio rotate out after three new backups/);
  await nodes(render()).find(node => node.type === 'button').props.onClick();
  await flush();
  assert.equal(calls.find(([command]) => command === 'choose_scheduled_backup_folder')[1].excludeAudio, true);
  assert.match(copy(render()), /Backups/);
  status = { ...status, exclude_audio: false, last_success: 100, last_backup_audio_excluded: true };
  onScheduleChanged();
  await flush();
  assert.match(copy(render()), /The last backup does not include recording audio/);
  status = { ...status, missing_documents: 2, last_complete: 80 };
  onScheduleChanged();
  await flush();
  assert.match(copy(render()), /reference files are missing.*Last saved with all reference files/);
});

test('a late read cannot hide a backup failure, retries stay quiet and recovery clears the warning', async t => {
  const hooks = createHookHarness();
  t.after(hooks.unmount);
  const notices = [];
  const dismissed = [];
  const startup = deferred();
  let changed;
  let next = startup.promise;
  const router = { push() {} };
  const { BackupScheduleNotice } = loadTsModule('src/components/BackupScheduleNotice.tsx', {
    react: hooks.react,
    'next/navigation': { useRouter: () => router },
    '@tauri-apps/api/event': { listen: async (_, callback) => { changed = callback; return () => {}; } },
    '@tauri-apps/api/core': { invoke: () => next },
    sonner: { toast: { warning: (title, options) => notices.push([title, options]), dismiss: id => dismissed.push(id) } },
  });
  hooks.render(() => BackupScheduleNotice());
  await flush();
  next = { enabled: true, last_error: 'synthetic private detail' };
  changed();
  await flush();
  startup.resolve({ enabled: true, last_error: null });
  await flush();
  changed();
  await flush();
  assert.equal(notices.length, 1);
  assert.doesNotMatch(JSON.stringify(notices), /synthetic private detail/);
  assert.deepEqual(dismissed, []);
  next = { enabled: true, last_success: 90, last_error: null, missing_documents: 1 };
  changed();
  await flush();
  assert.match(notices.at(-1)[0], /missing reference files/);
  next = { enabled: true, last_success: 100, last_error: null };
  changed();
  await flush();
  assert.deepEqual(dismissed, [notices[0][1].id]);
});
