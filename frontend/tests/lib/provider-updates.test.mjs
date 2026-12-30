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
  const notices = [];
  const previous = globalThis.window;
  globalThis.window = new EventTarget();
  t.after(() => { hook.unmount(); globalThis.window = previous; });
  const mocks = {
    react: hook.react, 'react/jsx-runtime': { jsx, jsxs: jsx },
    '@/components/ui/settings-layout': { SettingsRow: 'row' },
    '@/components/ui/button': { Button: 'button' },
    '@/components/ui/dialog': { Dialog: 'dialog', DialogContent: 'content', DialogFooter: 'footer' },
    '@tauri-apps/api/core': { invoke },
    '@/components/settings/commit-field': { safeMessage: () => 'Try again' },
    sonner: { toast: { info: (_, detail) => notices.push(detail), dismiss() {} } },
  };
  const { ProviderUpdates } = loadTsModule('src/components/ProviderUpdates.tsx', mocks);
  const { ManagedSignIn } = loadTsModule('src/components/model-settings/InstallProvider.tsx', mocks);
  return {
    notices, render: automatic => hook.render(() => ProviderUpdates({ automatic })),
    signin: props => hook.render(() => ManagedSignIn(props)),
  };
}

test('startup respects preferences, filters current tools and verifies before offering update or repair', async t => {
  t.mock.timers.enable({ apis: ['setTimeout'] });
  const calls = [];
  const { notices, render } = setup(t, async (command, args) => {
    calls.push([command, args.quick]);
    return [
      { provider: 'claude', installedVersion: '1.0.0', targetVersion: '1.0.0' },
      { provider: 'antigravity', installedVersion: '1.0.0', targetVersion: '1.1.0' },
      { provider: 'codex', installedVersion: null, targetVersion: '1.0.0' },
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
});

test('manual review with automatic checks off refreshes the provider only after a verified update', async t => {
  let version = '1';
  const { render, notices } = setup(t, async () => [{ provider: 'codex', installedVersion: version, targetVersion: '2' }]);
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
  assert.equal(notices.length, 0);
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
