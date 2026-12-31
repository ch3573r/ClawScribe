import assert from 'node:assert/strict';
import test from 'node:test';
import { loadTsModule } from './load-ts-module.mjs';
import { createHookHarness, flush, deferred } from './hook-harness.mjs';

const jsx = (type, props) => ({ type, props });
function nodes(node) {
  if (!node || typeof node !== 'object') return [];
  return Array.isArray(node) ? node.flatMap(nodes) : [node, ...nodes(node.props?.children)];
}

function setup(t, invoke) {
  const hook = createHookHarness();
  const notices = [], pending = [], dismissed = [];
  const main = { visible: true, minimized: false, listeners: new Set() };
  const previous = globalThis.window;
  globalThis.window = new EventTarget();
  t.after(() => { hook.unmount(); globalThis.window = previous; });
  const mocks = {
    react: hook.react, 'react/jsx-runtime': { jsx, jsxs: jsx },
    '@/components/ui/settings-layout': { SettingsRow: 'row' },
    '@/components/ui/button': { Button: 'button' },
    '@/components/ui/dialog': { Dialog: 'dialog', DialogContent: 'content', DialogFooter: 'footer' },
    '@tauri-apps/api/core': { invoke },
    '@tauri-apps/api/window': { getCurrentWindow: () => ({
      isVisible: async () => main.visible, isMinimized: async () => main.minimized,
      onFocusChanged: async listener => { main.listeners.add(listener); return () => main.listeners.delete(listener); },
    }) },
    '@/components/settings/commit-field': { safeMessage: () => 'Try again' },
    sonner: { toast: { info: (_, detail) => notices.push(detail), dismiss: id => dismissed.push(id) } },
  };
  const { ProviderUpdates } = loadTsModule('src/components/ProviderUpdates.tsx', mocks);
  const onPendingChange = count => pending.push(count);
  const { ManagedSignIn } = loadTsModule('src/components/model-settings/InstallProvider.tsx', mocks);
  return {
    notices, pending, dismissed, main,
    focus: async payload => { main.listeners.forEach(listener => listener({ payload })); await flush(); },
    render: automatic => hook.render(() => ProviderUpdates({ automatic, onPendingChange })),
    signin: props => hook.render(() => ManagedSignIn(props)),
  };
}

test('startup respects preferences, filters current tools and verifies before offering update or repair', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const calls = [];
  const { notices, render, pending } = setup(t, async (command, args) => {
    calls.push([command, args.quick]);
    return [
      { provider: 'claude', installedVersion: '1.0.0', targetVersion: '1.0.0', activeSource: 'managed' },
      { provider: 'antigravity', installedVersion: '1.0.0', targetVersion: '1.1.0', activeSource: 'managed' },
      { provider: 'codex', installedVersion: null, targetVersion: '1.0.0', activeSource: 'unknown' },
    ];
  });
  render(false);
  t.mock.timers.tick(10000);
  assert.equal(calls.length, 0);
  render(true);
  t.mock.timers.tick(10000);
  await flush();
  assert.equal(notices.length, 1);
  assert.equal(notices[0].description, 'Antigravity, Codex');
  assert.equal(nodes(render(true)).filter(n => n.type === 'row').length, 0);
  notices[0].action.onClick();
  render(true);
  await flush();
  const entries = nodes(render(true)).filter(n => n.type?.name === 'InstallProvider');
  assert.deepEqual(entries.map(n => n.props.action), ['Update', 'Repair']);
  assert.deepEqual(calls, [['managed_provider_versions', true], ['managed_provider_versions', false]]);
  assert.equal(notices.length, 1);
  window.dispatchEvent(new CustomEvent('managed-provider-installed', { detail: 'codex' }));
  assert.equal(pending.at(-1), 1, 'installing through Summary clears only its own pending count');
});

test('manual review with automatic checks off refreshes the provider only after a verified update', async t => {
  let version = '1';
  const { render, notices, pending } = setup(t, async () => [{ provider: 'codex', installedVersion: version, targetVersion: '2', activeSource: 'managed' }]);
  const events = [];
  window.addEventListener('managed-provider-updated', event => events.push(event.detail));
  render(false);
  window.dispatchEvent(new Event('review-provider-updates'));
  render(false);
  await flush();
  assert.equal(render(false).props.open, true);
  const installer = () => nodes(render(false)).find(node => node.type?.name === 'InstallProvider');
  await assert.rejects(installer().props.onInstalled(), /verify the new version/);
  assert.deepEqual(events, []);
  version = '2';
  await installer().props.onInstalled();
  assert.deepEqual(events, ['codex']);
  assert.equal(installer(), undefined);
  assert.deepEqual(pending, [1, 1, 0]);
  assert.equal(notices.length, 0);
});

test('unused and unconfirmed copies stay quiet at startup and are never shown as the active tool', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const { notices, pending, render } = setup(t, async () => [
    { provider: 'claude', installedVersion: '1.0.0', targetVersion: '1.1.0', activeSource: 'external', managedBytes: 321807008 },
    { provider: 'antigravity', installedVersion: null, targetVersion: '1.1.0', activeSource: 'external' },
    { provider: 'codex', installedVersion: null, targetVersion: '1.1.0', activeSource: 'external' },
    { provider: 'claude', installedVersion: '1.0.0', targetVersion: '1.1.0', activeSource: 'unknown' },
  ]);
  render(true);
  t.mock.timers.tick(8000);
  await flush();
  assert.deepEqual(notices, []);
  assert.deepEqual(pending, [1], 'an unconfirmed outdated copy appears in About without a toast');
  window.dispatchEvent(new Event('review-provider-updates'));
  render(true);
  await flush();
  const rows = nodes(render(true)).filter(n => n.type === 'row');
  const actions = rows.map(row => nodes(row).find(n => n.type?.name === 'InstallProvider')?.props.action);
  assert.deepEqual(actions, [undefined, 'Repair', 'Repair', 'Update']);
  const [unused, broken, codex, unconfirmed] = rows.map(row => row.props.description);
  assert.match(unused, /uses your system copy.*original installer.*\(1\.0\.0\) is not in use.*322 MB/);
  assert.match(broken, /uses your system copy.*unused ClawScribe copy.*Repair/);
  assert.doesNotMatch(broken, /then uses that copy/);
  assert.match(codex, /then uses that copy instead/);
  assert.match(unconfirmed, /Could not confirm which copy is in use/);
  assert.ok(rows.every(row => !row.props.description.startsWith('In use')));
});

test('a hidden or minimized window delays the single startup check until it is shown', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  let calls = 0;
  const { notices, pending, main, focus, render } = setup(t, async () => {
    calls++;
    return [{ provider: 'claude', installedVersion: '1', targetVersion: '2', activeSource: 'managed' }];
  });
  main.visible = false;
  render(true);
  t.mock.timers.tick(8000);
  await flush();
  main.visible = true;
  main.minimized = true;
  await focus(true);
  assert.equal(calls, 0);
  main.minimized = false;
  await focus(false);
  assert.equal(calls, 0);
  main.listeners.forEach(listener => { listener({ payload: true }); listener({ payload: true }); });
  await flush();
  assert.equal(calls, 1);
  assert.equal(notices.length, 1);
  assert.deepEqual(pending, [1]);
  assert.equal(main.listeners.size, 0);
});

test('turning automatic checks off drops a running check and dismisses its notice', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const requests = [];
  const { notices, dismissed, render } = setup(t, () => {
    requests.push(deferred());
    return requests.at(-1).promise;
  });
  const result = [{ provider: 'claude', installedVersion: '1', targetVersion: '2', activeSource: 'managed' }];
  render(true);
  t.mock.timers.tick(8000);
  await flush();
  render(false);
  requests[0].resolve(result);
  await flush();
  assert.deepEqual(notices, []);
  render(true);
  t.mock.timers.tick(8000);
  await flush();
  requests[1].resolve(result);
  await flush();
  assert.equal(notices.length, 1);
  dismissed.length = 0;
  render(false);
  assert.deepEqual(dismissed, ['managed-provider-updates']);
  render(true);
  t.mock.timers.tick(8000);
  await flush();
  assert.equal(requests.length, 2);
});

test('managed sign-in coalesces clicks and rechecks only after the vendor finishes', async t => {
  const login = deferred();
  const calls = [];
  let completed = 0;
  const { signin } = setup(t, (...args) => { calls.push(structuredClone(args)); return login.promise; });
  const button = () => nodes(signin({ provider: 'claude', onComplete: () => completed++ })).find(n => n.type === 'button');
  const click = button().props.onClick;
  assert.equal(calls.length, 0);
  click(); click();
  assert.equal(button().props.disabled, true);
  assert.deepEqual(calls, [['sign_in_managed_cli', { provider: 'claude' }]]);
  assert.equal(completed, 0);
  login.resolve();
  await flush();
  assert.equal(completed, 1);
});

test('interrupted Google sign-in leaves the account unchecked and allows retry', async t => {
  const calls = [];
  let completed = 0;
  const { signin } = setup(t, async (...args) => {
    calls.push(structuredClone(args));
    throw new Error('interrupted');
  });
  const view = () => nodes(signin({ provider: 'antigravity', onComplete: () => completed++ }));
  const button = () => view().find(n => n.type === 'button');
  assert.equal(button().props.children, 'Sign in with Google');
  button().props.onClick();
  await flush();
  assert.deepEqual(calls, [['sign_in_managed_cli', { provider: 'antigravity' }]]);
  assert.equal(completed, 0);
  assert.equal(button().props.disabled, false);
  assert.equal(view().find(n => n.props?.role === 'alert').props.children, 'Try again');
});
