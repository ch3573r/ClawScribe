import assert from 'node:assert/strict';
import test from 'node:test';
import { createHookHarness, deferred, flush } from './hook-harness.mjs';
import { loadTsModule } from './load-ts-module.mjs';

const KEPT = 'Keep on this PC is on for this meeting, so nothing was sent. Turn it off on the meeting page to allow this.';
const plain = value => JSON.parse(JSON.stringify(value));
const UNREADABLE = 'Could not check Keep on this PC for this meeting, so nothing was sent.';

function setupHook(answers = {}) {
  const hooks = createHookHarness();
  const calls = [];
  const listeners = [];
  let unlistened = 0;
  const { useMeetingLocalOnly } = loadTsModule('src/hooks/useMeetingLocalOnly.ts', {
    react: hooks.react,
    '@tauri-apps/api/core': { invoke: (command, args) => {
      calls.push([command, plain(args)]);
      const answer = answers[command];
      return typeof answer === 'function' ? answer(args) : Promise.resolve(answer);
    } },
    '@tauri-apps/api/event': { listen: async (event, listener) => {
      assert.equal(event, 'meeting-local-only-changed');
      listeners.push(listener);
      return () => { unlistened++; };
    } },
  });
  let id = 'meeting-a';
  const render = () => hooks.render(() => useMeetingLocalOnly(id));
  return { hooks, calls, listeners, render, setId: value => { id = value; }, unlistened: () => unlistened };
}

test('the switch loads, saves the returned state and reports the core texts', async () => {
  const view = setupHook({ get_meeting_local_only: false, set_meeting_local_only: ({ keep }) => Promise.resolve(keep) });
  // The first frame has no state yet; the switch treats that as loading.
  assert.equal(view.render().state, null);
  assert.equal(view.render().state.status, 'loading');
  await flush();
  assert.deepEqual(plain(view.render().state), { status: 'ready', meetingId: 'meeting-a', keep: false });

  const saved = view.render().setKeep(true);
  assert.equal(view.render().saving, true);
  assert.equal(await saved, true);
  const after = view.render();
  assert.equal(after.saving, false);
  assert.deepEqual(plain(after.state), { status: 'ready', meetingId: 'meeting-a', keep: true });
  assert.deepEqual(view.calls.at(-1), ['set_meeting_local_only', { meetingId: 'meeting-a', keep: true }]);

  const failing = setupHook({ get_meeting_local_only: () => Promise.reject('Could not load Keep on this PC.') });
  failing.render();
  await flush();
  assert.deepEqual(plain(failing.render().state), { status: 'error', meetingId: 'meeting-a', error: 'Could not load Keep on this PC.' });

  const refused = setupHook({ get_meeting_local_only: true, set_meeting_local_only: () => Promise.reject('Could not save Keep on this PC.') });
  refused.render();
  await flush();
  assert.equal(await refused.render().setKeep(false), false);
  const shown = refused.render();
  assert.equal(shown.saveError, 'Could not save Keep on this PC.');
  // A failed save keeps the stored state.
  assert.equal(shown.state.keep, true);

  const generic = setupHook({ get_meeting_local_only: () => Promise.reject(new Error('synthetic')) });
  generic.render();
  await flush();
  assert.equal(generic.render().state.error, 'Could not load Keep on this PC.');
});

test('the change event keeps two views in step and ignores other meetings and stale loads', async () => {
  const load = deferred();
  const view = setupHook({ get_meeting_local_only: () => load.promise });
  view.render();
  await flush();
  view.listeners.forEach(listener => listener({ payload: { meetingId: 'meeting-b', keep: true } }));
  view.listeners.forEach(listener => listener({ payload: { meetingId: 'meeting-a' } }));
  assert.equal(view.render().state.status, 'loading');
  view.listeners.forEach(listener => listener({ payload: { meetingId: 'meeting-a', keep: true } }));
  assert.deepEqual(plain(view.render().state), { status: 'ready', meetingId: 'meeting-a', keep: true });
  // The load that started before the event must not overwrite it.
  load.resolve(false);
  await flush();
  assert.equal(view.render().state.keep, true);

  view.setId('meeting-b');
  const moved = view.render();
  assert.equal(moved.state?.meetingId ?? 'meeting-b', 'meeting-b');
  await flush();
  view.hooks.unmount();
  await flush();
  assert.ok(view.unlistened() >= 1);
});

test('no ID means no request and no switch state', async () => {
  const view = setupHook({ get_meeting_local_only: true });
  view.setId(null);
  const result = view.render();
  await flush();
  assert.equal(result.state, null);
  assert.equal(await result.setKeep(true), false);
  assert.deepEqual(view.calls, []);
});

test('only the core fixed refusals replace a generic failure; the kept state disables only when known', () => {
  const lib = loadTsModule('src/lib/meeting-local-only.ts');
  for (const text of [
    KEPT,
    UNREADABLE,
    'Kept on this PC: no notes were requested from Codex.',
    'Automatic notes are paused: Codex is signed out. Sign in to the account you approved, then check it in Settings.',
    'Automatic notes are paused: Claude Code is now signed in to a different account than the one you approved. Review it in Settings.',
    'Automatic notes are unavailable with Antigravity because its CLI does not report which Google account is signed in. Generate notes from the saved meeting.',
  ]) {
    assert.equal(lib.fixedRefusal(text), text);
    assert.equal(lib.fixedRefusal(new Error(text)), text);
  }
  assert.equal(lib.fixedRefusal('Graph returned 500'), null);
  assert.equal(lib.fixedRefusal(undefined), null);

  assert.equal(lib.isKept({ status: 'ready', meetingId: 'a', keep: true }, 'a'), true);
  assert.equal(lib.isKept({ status: 'ready', meetingId: 'a', keep: true }, 'b'), false);
  assert.equal(lib.isKept({ status: 'loading', meetingId: 'a' }, 'a'), false);
  assert.equal(lib.isKept({ status: 'error', meetingId: 'a', error: 'x' }, 'a'), false);
  assert.deepEqual(plain(lib.readLocalOnlyChange({ meetingId: 'a', keep: false })), { meetingId: 'a', keep: false });
  assert.equal(lib.readLocalOnlyChange({ meetingId: '', keep: true }), null);
  assert.equal(lib.readLocalOnlyChange(null), null);
});
