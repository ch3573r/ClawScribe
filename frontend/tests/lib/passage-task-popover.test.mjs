import assert from 'node:assert/strict';
import test from 'node:test';
import { createHookHarness, deferred, flush } from './hook-harness.mjs';
import { loadTsModule } from './load-ts-module.mjs';

function setup({ model = 'test-model', draftTaskFromPassage, addTaskFromPassage, cancelPassageTaskDraft = async () => {} }) {
  const hooks = createHookHarness();
  const added = [];
  const closed = [];
  const { PassageTaskPopover } = loadTsModule('src/components/MeetingDetails/PassageTaskPopover.tsx', {
    react: { ...hooks.react, useId: () => 'task' },
    '@/components/ui/button': { Button: 'button' },
    '@/components/ui/input': { Input: 'input' },
    '@/components/ui/label': { Label: 'label' },
    '@/components/ui/textarea': { Textarea: 'textarea' },
    '@/components/ui/popover': { Popover: 'popover', PopoverAnchor: 'anchor', PopoverContent: 'content' },
    '@/contexts/ConfigContext': { useSummaryConfig: () => ({ modelConfig: { provider: 'builtin-ai', model } }) },
    '@/services/meetingActionsService': { draftTaskFromPassage, addTaskFromPassage, cancelPassageTaskDraft },
  });
  const props = {
    meetingId: 'meeting', passage: { transcriptIds: ['a', 'b'], selectedText: 'send the plan' }, anchor: {},
    onClose: () => closed.push(true), onReturnFocus() {}, onAdded: id => added.push(id),
  };
  function nodes(node) {
    if (Array.isArray(node)) return node.flatMap(nodes);
    if (!node || typeof node !== 'object') return [];
    return [node, ...nodes(node.props.children)];
  }
  return { render: () => nodes(hooks.render(() => PassageTaskPopover(props))), props, added, closed, unmount: hooks.unmount };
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
    error.find(node => node.type === 'button' && node.props.children === 'Retry').props.onClick();
    view.render();
    await flush();
    assert.deepEqual(drafts.map(args => args.slice(0, 4)), Array(2).fill(['meeting', view.props.passage, 'builtin-ai', 'test-model']));
    assert.notEqual(drafts[0][4], drafts[1][4]);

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
