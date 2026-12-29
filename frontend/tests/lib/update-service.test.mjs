import assert from 'node:assert/strict';
import test from 'node:test';
import { loadTsModule } from './load-ts-module.mjs';

function deferred() {
  let resolve;
  let reject;
  const promise = new Promise((yes, no) => { resolve = yes; reject = no; });
  return { promise, resolve, reject };
}

function fixture(channel = 'stable') {
  const calls = { checks: 0, downloads: [], installs: [], discarded: [], closed: [], relaunches: 0, native: [] };
  const control = { channel, check: null, saveError: null, download: null, recording: false, backgroundJob: false, installError: null, closeError: null };
  const result = (rid = 1, selected = control.channel) => ({
    channel: selected,
    update: { rid, currentVersion: '0.5.36', version: '0.5.37', prerelease: selected === 'preview', rawJson: {} },
  });
  // The webview never downloads or installs through the plugin: that would
  // bypass the native job exclusion and keep the installer in the page.
  class FakeUpdate {
    constructor(metadata) { Object.assign(this, metadata); }
    async close() { calls.closed.push(this.rid); if (control.closeError) throw control.closeError; }
    async download() { throw new Error('The page must not download through the plugin'); }
    async install() { throw new Error('The page must not install through the plugin'); }
  }
  const core = { Channel: class { onmessage = () => {}; }, invoke: async (command, args) => {
      calls.native.push(command);
      if (command === 'get_release_version') return control.version ?? '0.5.36';
      if (command === 'get_update_channel') return control.channel;
      if (command === 'set_update_channel') {
        if (control.saveError) throw control.saveError;
        control.channel = args.channel;
        return;
      }
      if (command === 'is_recording') return control.recording;
      if (command === 'api_set_summary_edits_pending') {
        if (control.draftAcknowledgementError) throw control.draftAcknowledgementError;
        control.draftsPending = args.pending;
        return;
      }
      if (command === 'api_get_summary') return { status: 'completed' };
      if (command === 'api_save_meeting_title' || command === 'api_save_meeting_summary') {
        if (control.draftSaveError) throw control.draftSaveError;
        return;
      }
      if (command === 'download_app_update') {
        if (control.stagedRid === args.rid) return;
        if (control.backgroundJob) throw new Error('Finish the active job before installing.');
        calls.downloads.push(args.rid);
        args.onEvent.onmessage({ event: 'Started', data: { contentLength: 200 } });
        args.onEvent.onmessage({ event: 'Progress', data: { chunkLength: 200 } });
        if (control.download) await control.download();
        control.stagedRid = args.rid;
        return;
      }
      if (command === 'install_app_update') {
        if (control.backgroundJob) throw new Error('Finish the active job before installing.');
        control.stagedRid = null;
        if (control.installError) throw control.installError;
        calls.installs.push(args.rid);
        return;
      }
      if (command === 'discard_app_update') { calls.discarded.push(args.rid); return; }
      if (command === 'check_app_update') {
        ++calls.checks;
        return control.check ? control.check() : result();
      }
      throw new Error(`Unexpected command: ${command}`);
    } };
  const drafts = loadTsModule('src/lib/meetingDrafts.ts', {
    '@tauri-apps/api/core': core, sonner: { toast: { error() {} } },
  });
  const { UpdateService } = loadTsModule('src/services/updateService.ts', {
    '@tauri-apps/api/core': core,
    '@/lib/meetingDrafts': drafts,
    '@tauri-apps/plugin-updater': { Update: FakeUpdate },
    '@tauri-apps/plugin-process': { relaunch: async () => { ++calls.relaunches; } },
  });
  return { service: new UpdateService(), control, calls, result, drafts };
}

test('shows the installed and offered preview revisions even when Windows versions match', async () => {
  const f = fixture('preview');
  f.control.version = '0.75.0-preview.1';
  await f.service.initialize();
  assert.equal(f.service.getSnapshot().currentVersion, '0.75.0-preview.1');
  const next = f.result();
  Object.assign(next.update, { currentVersion: f.control.version, version: '0.75.0-preview.2' });
  f.control.check = async () => next;
  const info = await f.service.checkForUpdates();
  assert.equal(info.available, true);
  assert.equal(info.version, '0.75.0-preview.2');
  assert.equal(info.prerelease, true);
});

test('loads persisted channel and actual installed version before checking', async () => {
  const f = fixture('preview');
  assert.equal(f.service.getSnapshot().channel, 'stable');
  const info = await f.service.checkForUpdates();
  assert.equal(f.service.getSnapshot().channel, 'preview');
  assert.equal(info.currentVersion, '0.5.36');
  assert.equal(info.prerelease, true);
});

test('concurrent entry points share one check and successful cache retains update', async () => {
  const f = fixture();
  const pending = deferred();
  f.control.check = () => pending.promise;
  const checks = [f.service.checkForUpdates(true), f.service.checkForUpdates(true)];
  await new Promise(resolve => setImmediate(resolve));
  assert.equal(f.calls.checks, 1);
  pending.resolve(f.result());
  const [first, second] = await Promise.all(checks);
  assert.equal(first, second);
  assert.equal(await f.service.checkForUpdates(), first);
  assert.equal(f.calls.checks, 1);
});

test('network failure is visible and does not suppress a retry for 24 hours', async () => {
  const f = fixture();
  f.control.check = () => { throw new Error('Offline'); };
  await assert.rejects(f.service.checkForUpdates(), /Offline/);
  assert.match(f.service.getSnapshot().error, /Offline/);
  f.control.check = null;
  assert.equal((await f.service.checkForUpdates()).available, true);
  assert.equal(f.calls.checks, 2);
  assert.equal(f.service.getSnapshot().error, null);
});

test('channel switch invalidates cached release and checks the new channel immediately', async () => {
  const f = fixture('preview');
  const previous = await f.service.checkForUpdates();
  await f.service.setChannel('stable');
  assert.equal(f.service.getSnapshot().updateInfo, null);
  assert.deepEqual(f.calls.closed, [1]);
  const next = await f.service.checkForUpdates();
  assert.equal(next.channel, 'stable');
  assert.equal(next.prerelease, false);
  assert.equal(f.calls.checks, 2);
  await assert.rejects(f.service.downloadAndInstall(previous, () => {}, () => true), /selected update changed/);
});

test('late old-channel result is closed without replacing newer state', async () => {
  const f = fixture('preview');
  const pending = deferred();
  f.control.check = () => pending.promise;
  const oldCheck = f.service.checkForUpdates(true);
  await new Promise(resolve => setImmediate(resolve));
  await f.service.setChannel('stable');
  f.control.check = () => f.result(2, 'stable');
  const current = await f.service.checkForUpdates(true);
  pending.resolve(f.result(1, 'preview'));
  assert.equal(await oldCheck, null);
  assert.equal(f.service.getSnapshot().updateInfo, current);
  assert.deepEqual(f.calls.closed, [1]);
});

test('failed preference write keeps the prior channel and checked resource', async () => {
  const f = fixture();
  const previous = await f.service.checkForUpdates();
  f.control.saveError = new Error('Could not save');
  await assert.rejects(f.service.setChannel('preview'), /Could not save/);
  assert.equal(f.service.getSnapshot().channel, 'stable');
  assert.equal(f.service.getSnapshot().updateInfo, previous);
  assert.equal(f.service.getSnapshot().isSavingChannel, false);
  assert.deepEqual(f.calls.closed, []);
});

test('late old-channel failure does not overwrite a successful new-channel check', async () => {
  const f = fixture('preview');
  const pending = deferred();
  f.control.check = () => pending.promise;
  const oldCheck = f.service.checkForUpdates(true);
  await new Promise(resolve => setImmediate(resolve));
  await f.service.setChannel('stable');
  f.control.check = () => f.result(2, 'stable');
  const current = await f.service.checkForUpdates(true);
  pending.reject(new Error('Old preview request failed'));
  assert.equal(await oldCheck, null);
  assert.equal(f.service.getSnapshot().updateInfo, current);
  assert.equal(f.service.getSnapshot().error, null);
  assert.equal(f.service.getSnapshot().isChecking, false);
});

test('install uses the exact checked preview resource without checking stable again', async () => {
  const f = fixture('preview');
  f.control.check = () => f.result(42);
  const info = await f.service.checkForUpdates();
  const progress = [];
  await f.service.downloadAndInstall(info, p => progress.push(p), () => true);
  assert.equal(f.calls.checks, 1);
  assert.deepEqual(f.calls.downloads, [42]);
  assert.deepEqual(f.calls.installs, [42]);
  assert.equal(f.calls.relaunches, 1);
  assert.equal(progress.at(-1).phase, 'installing');
  assert.equal(progress.at(-1).percentage, 100);
});

test('double install clicks are idempotent and channel changes are blocked during install', async () => {
  const f = fixture();
  const pending = deferred();
  f.control.download = () => pending.promise;
  const info = await f.service.checkForUpdates();
  const first = f.service.downloadAndInstall(info, () => {}, () => true);
  await new Promise(resolve => setImmediate(resolve));
  await f.service.downloadAndInstall(info, () => {}, () => true);
  await assert.rejects(f.service.setChannel('preview'), /Wait for/);
  pending.resolve();
  await first;
  assert.equal(f.calls.downloads.length, 1);
  assert.equal(f.calls.installs.length, 1);
});

test('failed signature/download releases memory and never installs or relaunches', async () => {
  const f = fixture();
  f.control.download = () => { throw new Error('Signature verification failed'); };
  const info = await f.service.checkForUpdates();
  await assert.rejects(f.service.downloadAndInstall(info, () => {}, () => true), /Signature verification/);
  assert.equal(f.calls.installs.length, 0);
  assert.equal(f.calls.relaunches, 0);
  assert.deepEqual(f.calls.closed, [1]);
  assert.equal(f.service.getSnapshot().isInstalling, false);
  assert.equal(f.service.getSnapshot().updateInfo, null);
});

test('active capture and recording started during download both prevent installation', async () => {
  for (const timing of ['before', 'during']) {
    const f = fixture();
    f.control.recording = timing === 'before';
    f.control.download = () => { f.control.recording = true; };
    const info = await f.service.checkForUpdates();
    await assert.rejects(f.service.downloadAndInstall(info, () => {}, () => true), /Finish recording/);
    assert.equal(f.calls.installs.length, 0);
    assert.equal(f.calls.relaunches, 0);
  }
});

test('an active background job before or during download preserves work and permits a later update', async () => {
  for (const timing of ['before', 'during']) {
    const f = fixture();
    f.control.backgroundJob = timing === 'before';
    f.control.download = () => {
        f.control.backgroundJob = true;
    };
    const info = await f.service.checkForUpdates();
    await assert.rejects(f.service.downloadAndInstall(info, () => {}, () => true), /active job/);
    assert.equal(f.calls.downloads.length, timing === 'before' ? 0 : 1);
    assert.deepEqual(f.calls.installs, []);
    assert.equal(f.calls.relaunches, 0);
    f.control.backgroundJob = false;
    f.control.download = null;
    const retry = await f.service.checkForUpdates();
    if (timing === 'during') {
      assert.equal(retry, info);
      assert.deepEqual(f.calls.discarded, []);
      assert.deepEqual(f.calls.closed, []);
    }
    await f.service.downloadAndInstall(retry, () => {}, () => true);
    assert.equal(f.calls.relaunches, 1);
    assert.equal(f.calls.downloads.length, 1);
  }
});

test('install hands the exact checked resource to native code in order, with progress', async () => {
  const f = fixture('preview');
  f.control.check = () => f.result(42);
  const info = await f.service.checkForUpdates();
  const progress = [];
  await f.service.downloadAndInstall(info, p => progress.push(p), () => true);
  assert.deepEqual(f.calls.native.filter(c => /_app_update$/.test(c) && c !== 'check_app_update'), ['download_app_update', 'install_app_update']);
  assert.deepEqual(progress.map(p => p.phase), ['downloading', 'downloading', 'installing']);
  assert.equal(progress[1].percentage, 100);
});

test('installer failure never relaunches and keeps the original error when cleanup also fails', async () => {
  const f = fixture();
  const info = await f.service.checkForUpdates();
  f.control.installError = new Error('Installer failed');
  f.control.closeError = new Error('Close failed');
  await assert.rejects(f.service.downloadAndInstall(info, () => {}, () => true), /Installer failed/);
  assert.match(f.service.getSnapshot().error, /Installer failed/);
  assert.equal(f.service.getSnapshot().isInstalling, false);
  assert.equal(f.calls.relaunches, 0);
});

test('page state changing after the download still blocks the installer hand-off', async () => {
  const f = fixture();
  let allowed = true;
  const info = await f.service.checkForUpdates();
  f.control.download = () => { allowed = false; };
  await assert.rejects(f.service.downloadAndInstall(info, () => {}, () => allowed), /Finish recording/);
  assert.deepEqual(f.calls.installs, []);
});

test('installer hand-off saves a dirty title and notes, including edits created during download', async () => {
  const f = fixture();
  const draft = f.drafts.meetingDraft('draft-during-download');
  draft.edit({ title: 'Edited title' });
  f.control.download = () => { draft.edit({ summary: { markdown: 'Edited notes' } }); };
  const info = await f.service.checkForUpdates();
  await f.service.downloadAndInstall(info, () => {}, () => true);
  assert.deepEqual(f.calls.native.filter(command => command.startsWith('api_save_meeting_') || /^(download|install)_app_update$/.test(command)), [
    'download_app_update', 'api_save_meeting_title', 'api_save_meeting_summary', 'install_app_update',
  ]);
  assert.equal(f.control.draftsPending, false);
  assert.equal(draft.dirty(), false);
});

test('failed draft save during hand-off leaves edits pending and prevents the installer and restart', async () => {
  const f = fixture();
  const draft = f.drafts.meetingDraft('failed-update-save');
  f.control.draftSaveError = new Error('Synthetic write failure');
  f.control.download = () => { draft.edit({ summary: { markdown: 'Unsaved notes' } }); };
  const info = await f.service.checkForUpdates();
  await assert.rejects(f.service.downloadAndInstall(info, () => {}, () => true), /save.*meeting edits/i);
  assert.equal(draft.state, 'error');
  assert.equal(draft.edits.summary.markdown, 'Unsaved notes');
  assert.equal(f.control.draftsPending, true);
  assert.deepEqual(f.calls.discarded, [1]);
  assert.deepEqual(f.calls.installs, []);
  assert.equal(f.calls.relaunches, 0);
  f.control.draftSaveError = null;
  await f.drafts.flushMeetingDrafts();
  assert.equal(draft.dirty(), false);
});

test('an unavailable native draft acknowledgement blocks installation even after disk writes succeed', async () => {
  const f = fixture();
  const info = await f.service.checkForUpdates();
  const draft = f.drafts.meetingDraft('draft-acknowledgement');
  f.control.download = () => {
    draft.edit({ title: 'Pending title' });
    f.control.draftAcknowledgementError = new Error('Synthetic IPC error');
  };
  await assert.rejects(f.service.downloadAndInstall(info, () => {}, () => true), /save.*meeting edits/i);
  assert.equal(draft.dirty(), false);
  assert.deepEqual(f.calls.installs, []);
  assert.deepEqual(f.calls.discarded, [1]);
  assert.equal(f.calls.relaunches, 0);
});
