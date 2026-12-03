import assert from 'node:assert/strict';
import test from 'node:test';
import { createHookHarness, deferred, flush } from './hook-harness.mjs';
import { loadTsModule } from './load-ts-module.mjs';

const { LOCAL_ONLY_DRAFT_BLOCKED } = loadTsModule('src/services/meetingActionsService', { '@tauri-apps/api/core': { invoke() {} } });

function setup({ model = 'test-model', provider = 'builtin-ai', draftTaskFromPassage, addTaskFromPassage, cancelPassageTaskDraft = async () => {} }) {
  const hooks = createHookHarness();
  const added = [];
  const closed = [];
  const config = { provider, model };
  const { PassageTaskPopover } = loadTsModule('src/components/MeetingDetails/PassageTaskPopover.tsx', {
    react: { ...hooks.react, useId: () => 'task' },
    '@/components/ui/button': { Button: 'button' },
    '@/components/ui/input': { Input: 'input' },
    '@/components/ui/label': { Label: 'label' },
    '@/components/ui/textarea': { Textarea: 'textarea' },
    '@/components/ui/popover': { Popover: 'popover', PopoverAnchor: 'anchor', PopoverContent: 'content' },
    '@/contexts/ConfigContext': { useSummaryConfig: () => ({ modelConfig: config }) },
    '@/services/meetingActionsService': { draftTaskFromPassage, addTaskFromPassage, cancelPassageTaskDraft, LOCAL_ONLY_DRAFT_BLOCKED },
  });
  const props = {
    meetingId: 'meeting', passage: { transcriptIds: ['a', 'b'], selectedText: 'send the plan' },
    anchor: { isConnected: true, getBoundingClientRect: () => ({ x: 250, y: 300 }) }, anchorRect: { x: 180, y: 200 },
    onClose: () => closed.push(true), onReturnFocus() {}, onAdded: id => added.push(id),
  };
  function nodes(node) {
    if (Array.isArray(node)) return node.flatMap(nodes);
    if (!node || typeof node !== 'object') return [];
    return [node, ...nodes(node.props.children)];
  }
  return { render: () => nodes(hooks.render(() => PassageTaskPopover(props))), props, config, added, closed, unmount: hooks.unmount };
}

test('an unconfigured summary model does not draft but allows entering the task by hand', async () => {
  const saves = [];
  const view = setup({ model: '', draftTaskFromPassage: () => assert.fail('Must not invoke a model'),
    addTaskFromPassage: (...args) => { saves.push(args); return Promise.resolve('manual-action'); } });
  try {
    const nodes = view.render();
    assert.match(nodes.find(node => node.props.role === 'status').props.children, /Choose a summary model/);
    assert.equal(nodes.find(node => node.props.id === 'task-title').props.value, 'send the plan');
    nodes.find(node => node.props.id === 'task-owner').props.onChange({ target: { value: 'Dana' } });
    view.render().find(node => node.type === 'form').props.onSubmit({ preventDefault() {} });
    await flush();
    assert.equal(saves.length, 1);
    assert.equal(saves[0][2].title, 'send the plan');
    assert.equal(saves[0][2].owner, 'Dana');
    assert.deepEqual(view.added, ['manual-action']);
  } finally { view.unmount(); }
});

test('a remote draft needs a click for the disclosed destination and never follows an endpoint change', async () => {
  const drafted = [];
  const manual = [];
  const draft = deferred();
  const view = setup({ provider: 'ollama', draftTaskFromPassage: (...args) => { drafted.push(args); return draft.promise; },
    addTaskFromPassage: async (...args) => { manual.push(args); return 'manual'; } });
  view.config.ollamaEndpoint = 'http://gateway.example.com:11434';
  const button = (nodes, host) => nodes.find(node => node.type === 'button' && node.props.children?.join?.('') === `Draft with Ollama on ${host}`);
  try {
    const nodes = view.render();
    await flush();
    assert.equal(drafted.length, 0);
    assert.ok(nodes.some(node => node.type === 'p' && node.props.children?.join?.('').includes('to Ollama on gateway.example.com')));
    assert.equal(nodes.find(node => node.props.id === 'task-title').props.value, 'send the plan');
    assert.equal(button(nodes, 'gateway.example.com').props.variant, 'outline');
    button(nodes, 'gateway.example.com').props.onClick();
    view.render(); await flush();
    assert.equal(drafted.length, 1);
    assert.equal(drafted[0][2], 'ollama');
    assert.equal(drafted[0][5], true);
    view.config.ollamaEndpoint = 'http://another.example.com:11434';
    assert.ok(button(view.render(), 'another.example.com'));
    await flush();
    assert.equal(drafted.length, 1);
    const form = view.render().find(node => node.type === 'form');
    form.props.onSubmit({ preventDefault() {} });
    await flush();
    assert.equal(manual[0][2].title, 'send the plan');
  } finally { view.unmount(); draft.resolve({ title: 'Late draft' }); }
});

test('a stale local setting falls back to manual entry and an explicit remote draft', async () => {
  const calls = [];
  const view = setup({ provider: 'ollama', draftTaskFromPassage: async (...args) => {
    calls.push(args);
    if (!args[5]) throw LOCAL_ONLY_DRAFT_BLOCKED;
    return { title: 'Send the plan' };
  } });
  view.config.ollamaEndpoint = 'http://localhost:11434';
  try {
    view.render(); await flush();
    assert.deepEqual(calls.map(args => args[5]), [false]);
    const nodes = view.render();
    assert.equal(nodes.find(node => node.props.role === 'alert').props.children, LOCAL_ONLY_DRAFT_BLOCKED);
    assert.equal(nodes.find(node => node.props.id === 'task-title').props.value, 'send the plan');
    assert.ok(nodes.some(node => typeof node.props.children === 'string' && node.props.children.includes('may send this passage outside this PC')));
    const draft = nodes.find(node => node.type === 'button' && node.props.children?.join?.('') === 'Draft with configured provider');
    draft.props.onClick();
    view.render(); await flush();
    assert.deepEqual(calls.map(args => args[5]), [false, true]);
    assert.equal(view.render().find(node => node.props.id === 'task-title').props.value, 'Send the plan');
  } finally { view.unmount(); }
});

test('the draft service sends the remote permission explicitly with the IPC request', async () => {
  const calls = [];
  const { draftTaskFromPassage } = loadTsModule('src/services/meetingActionsService', {
    '@tauri-apps/api/core': { invoke: async (command, args) => { calls.push([command, args.allowRemote]); return { title: 'Send the plan', due_date: null }; } },
  });
  for (const allowRemote of [false, true]) {
    await draftTaskFromPassage('meeting', { transcriptIds: ['a'] }, 'ollama', 'test-model', 'test-request', allowRemote);
  }
  assert.deepEqual(calls, [['draft_task_from_passage', false], ['draft_task_from_passage', true]]);
});

test('the virtual anchor falls back to the rectangle captured when opened', () => {
  const view = setup({ model: '' });
  try {
    const rect = view.render().find(node => node.type === 'anchor').props.virtualRef.current;
    assert.deepEqual(rect.getBoundingClientRect(), { x: 250, y: 300 });
    view.props.anchor.isConnected = false;
    assert.equal(rect.getBoundingClientRect(), view.props.anchorRect);
  } finally { view.unmount(); }
});

test('closing the popover cancels only its pending draft', async () => {
  const draft = deferred();
  const calls = [], cancelled = [];
  const view = setup({
    draftTaskFromPassage: (...args) => { calls.push(args); return draft.promise; },
    cancelPassageTaskDraft: async id => { cancelled.push(id); },
  });
  view.render();
  await flush();
  assert.equal(calls.length, 1);
  const id = calls[0][4];
  assert.match(id, /^[0-9a-f-]{36}$/);
  view.unmount();
  assert.deepEqual(cancelled, [id]);
  draft.reject('Task draft cancelled.');
  await flush();
});

test('retry drafts from the same selected passage and saves only the edited, confirmed task', async () => {
  const first = deferred(), second = deferred(), save = deferred();
  const drafts = [], saves = [];
  const view = setup({
    draftTaskFromPassage: (...args) => { drafts.push(args); return drafts.length === 1 ? first.promise : second.promise; },
    addTaskFromPassage: (...args) => { saves.push(args); return save.promise; },
  });
  try {
    assert.equal(view.render().find(node => node.props.role === 'status').props.children, 'Reading the passage…');
    await flush();
    first.reject('Try the model again.');
    await flush();
    const error = view.render();
    assert.equal(error.find(node => node.props.role === 'alert').props.children, 'Try the model again.');
    const retry = error.find(node => node.type === 'button' && node.props.children === 'Retry');
    assert.equal(retry.props.variant, 'outline');
    assert.equal(retry.props.disabled, false);
    retry.props.onClick();
    view.render();
    await flush();
    assert.deepEqual(drafts.map(args => args.slice(0, 4)), Array(2).fill(['meeting', view.props.passage, 'builtin-ai', 'test-model']));
    assert.notEqual(drafts[0][4], drafts[1][4]);
    assert.deepEqual(drafts.map(args => args[5]), [false, false]);

    second.resolve({ title: 'Send the plan', owner: null, dueDate: null, details: null });
    await flush();
    const form = view.render();
    assert.equal(saves.length, 0);
    form.find(node => node.props.id === 'task-title').props.onChange({ target: { value: 'Send the revised plan' } });
    form.find(node => node.type === 'textarea').props.onChange({ target: { value: 'Include dates.\nUse the latest version.' } });
    const updated = view.render();
    const submit = updated.find(node => node.type === 'form').props.onSubmit;
    const preventDefault = () => {};
    let requested = 0;
    const key = { key: 'Enter', nativeEvent: { isComposing: false }, preventDefault,
      currentTarget: { form: { requestSubmit() { requested++; submit({ preventDefault }); } } } };
    const details = updated.find(node => node.type === 'textarea');
    details.props.onKeyDown({ ...key, shiftKey: true });
    assert.equal(requested, 0);
    details.props.onKeyDown(key);
    submit({ preventDefault }); // A second submit before React re-renders must not duplicate the task.
    assert.equal(requested, 1);
    assert.equal(saves.length, 1);
    assert.equal(saves[0][0], 'meeting');
    assert.deepEqual(saves[0][1], ['a', 'b']);
    assert.equal(saves[0][2].title, 'Send the revised plan');
    assert.equal(saves[0][2].details, 'Include dates.\nUse the latest version.');
    view.render().find(node => node.type === 'popover').props.onOpenChange(false);
    assert.deepEqual(view.closed, []);
    save.resolve('new-action');
    await flush();
    assert.deepEqual(view.added, ['new-action']);
  } finally { view.unmount(); }
});
