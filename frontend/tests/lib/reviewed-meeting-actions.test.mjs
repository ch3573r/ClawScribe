import assert from 'node:assert/strict';
import test from 'node:test';
import { createHookHarness, flush } from './hook-harness.mjs';
import { loadTsModule } from './load-ts-module.mjs';

const names = list => Object.fromEntries(list.split(' ').map(name => [name, name]));
const jsx = (type, props) => ({ type, props });
function nodes(root) {
  if (Array.isArray(root)) return root.flatMap(nodes);
  if (!root || typeof root !== 'object') return [];
  return [root, ...nodes(root.props?.children)];
}

test('reviewed actions edit and save offline with stable IDs and provenance, and lock once exported', async () => {
  const harness = createHookHarness();
  const suggested = { id: 'saved-id', title: 'Bericht senden', details: 'Include the dates.', owner: null, dueDate: null, done: false, sourceKey: 'abc123', legacyAction: null };
  let persisted = [];
  let open = true;
  let exported = false;
  const calls = [];
  const { ReviewedActions } = loadTsModule('src/components/MeetingDetails/ReviewedActions.tsx', {
    react: harness.react,
    'react/jsx-runtime': { jsx, jsxs: jsx },
    '@/components/ui/button': names('Button'),
    '@/components/ui/checkbox': names('Checkbox'),
    '@/components/ui/input': names('Input'),
    '@/components/ui/label': names('Label'),
    '@/components/ui/textarea': names('Textarea'),
    '@/components/ui/date-input': names('DateInput'),
    'lucide-react': names('ChevronDown ChevronRight'),
    '@/components/ui/dialog': names('Dialog DialogContent DialogDescription DialogFooter DialogHeader DialogTitle'),
    '@tauri-apps/api/core': { invoke: async (command, args) => {
      calls.push([command, args]);
      if (command === 'get_meeting_export_history') return exported ? [{ actionId: 'saved-id', destination: 'Planner', status: 'succeeded' }] : [];
      if (command === 'get_reviewed_action_editor') return { actions: persisted, revision: 'reviewed-revision' };
      if (command === 'suggest_meeting_actions') return [{ ...suggested, legacyAction: { id: 'action-1', titleHash: '0'.repeat(16) } }];
      if (command === 'save_reviewed_meeting_actions') {
        assert.equal(args.expectedRevision, 'reviewed-revision');
        persisted = args.actions;
      }
    } },
  });
  const render = () => nodes(harness.render(() => ReviewedActions({ open, onOpenChange: value => { open = value; }, meetingId: 'meeting', getMarkdown: async () => '## Aufgaben\n- Bericht senden' })));
  render();
  await flush();
  const item = (type, label) => render().find(node => node.type === type && (node.props.children === label || node.props.id === label));

  item('Button', 'Add action').props.onClick();
  const manualInput = render().find(node => node.type === 'Input' && node.props.id.startsWith('action-title-'));
  assert.match(manualInput.props.id, /^action-title-[0-9a-f-]{36}$/);
  manualInput.props.onChange({ target: { value: 'Manual follow-up' } });
  item('Button', 'Add summary suggestions').props.onClick();
  await flush();
  item('Input', 'action-title-saved-id').props.onChange({ target: { value: 'Bericht morgen senden' } });
  item('Input', 'action-owner-saved-id').props.onChange({ target: { value: 'Dana' } });
  assert.equal(item('Textarea', 'action-details-saved-id'), undefined, 'details stay behind the row expander');
  render().find(node => node.type === 'Button' && node.props['aria-label'] === 'Show details for Bericht morgen senden').props.onClick();
  const details = item('Textarea', 'action-details-saved-id');
  assert.equal(details.props.value, 'Include the dates.');
  assert.equal(details.props.maxLength, 4000);
  details.props.onChange({ target: { value: 'Confirm the dates.\nInclude the agenda.' } });
  item('DateInput', 'action-date-saved-id').props.onChange('2026-11-30');
  item('Checkbox', 'action-done-saved-id').props.onCheckedChange(true);
  render().find(node => node.type === 'form').props.onSubmit({ preventDefault() {} });
  await flush();
  assert.equal(open, false);
  assert.equal(persisted[0].title, 'Manual follow-up');
  assert.equal(persisted[0].legacyAction, null);
  assert.equal(persisted[1].id, 'saved-id');
  assert.equal(persisted[1].sourceKey, 'abc123');
  assert.equal(persisted[1].owner, 'Dana');
  assert.equal(persisted[1].dueDate, '2026-11-30');
  assert.equal(persisted[1].done, true);
  render();
  exported = true;
  open = true;
  render();
  await flush();
  assert.equal(item('Input', 'action-title-saved-id').props.value, 'Bericht morgen senden');
  assert.equal(item('DateInput', 'action-date-saved-id').props.value, '2026-11-30');
  render().find(node => node.type === 'Button' && node.props['aria-label'] === 'Show details for Bericht morgen senden').props.onClick();
  assert.equal(item('Textarea', 'action-details-saved-id').props.value, 'Confirm the dates.\nInclude the agenda.');
  assert.equal(calls.filter(([command]) => command === 'get_meeting_export_history').length, 2);
  assert.ok(render().some(node => node.type === 'p' && node.props.children?.includes('Planner')));
  assert.equal(item('Input', 'action-title-saved-id').props.readOnly, true, 'an exported task is changed in Microsoft 365');
  assert.equal(item('Input', 'action-owner-saved-id').props.readOnly, true);
  assert.equal(item('DateInput', 'action-date-saved-id').props.disabled, true);
  assert.equal(item('Textarea', 'action-details-saved-id').props.readOnly, true);
  assert.equal(item('Checkbox', 'action-done-saved-id'), undefined, 'done is not offered for an exported task');
  const manual = render().find(node => node.type === 'Input' && node.props.id.startsWith('action-title-') && node.props.id !== 'action-title-saved-id');
  assert.equal(manual.props.readOnly, false, 'a task that was not exported stays editable');
  assert.deepEqual(calls.filter(([command]) => command !== 'get_meeting_export_history').map(([command]) => command), ['get_reviewed_action_editor', 'suggest_meeting_actions', 'save_reviewed_meeting_actions', 'get_reviewed_action_editor']);
});

test('unticked suggestions are left out of the save and Select all and Select none cover every row', async () => {
  const harness = createHookHarness();
  const rows = Array.from({ length: 3 }, (_, index) => ({ id: `row-${index}`, title: `Task ${index}`, details: null, owner: null, dueDate: null, done: false, sourceKey: null, legacyAction: index === 2 ? { id: 'legacy-2', titleHash: '1'.repeat(16) } : null }));
  let saved = null;
  const { ReviewedActions } = loadTsModule('src/components/MeetingDetails/ReviewedActions.tsx', {
    react: harness.react,
    'react/jsx-runtime': { jsx, jsxs: jsx },
    '@/components/ui/button': names('Button'), '@/components/ui/checkbox': names('Checkbox'), '@/components/ui/input': names('Input'),
    '@/components/ui/label': names('Label'), '@/components/ui/textarea': names('Textarea'), '@/components/ui/date-input': names('DateInput'),
    'lucide-react': names('ChevronDown ChevronRight'),
    '@/components/ui/dialog': names('Dialog DialogContent DialogDescription DialogFooter DialogHeader DialogTitle'),
    '@tauri-apps/api/core': { invoke: async (command, args) => {
      if (command === 'get_meeting_export_history') return [];
      if (command === 'get_reviewed_action_editor') return { actions: rows, revision: 'r' };
      if (command === 'save_reviewed_meeting_actions') saved = args;
    } },
  });
  const render = () => nodes(harness.render(() => ReviewedActions({ open: true, onOpenChange() {}, meetingId: 'meeting', getMarkdown: async () => '' })));
  render(); await flush();
  const button = label => render().find(node => node.type === 'Button' && node.props.children === label);
  const keep = title => render().find(node => node.type === 'Checkbox' && node.props['aria-label'] === `Keep ${title}`);
  assert.equal(button('Select all').props.disabled, true);
  button('Select none').props.onClick();
  assert.ok(['Task 0', 'Task 1', 'Task 2'].every(title => keep(title).props.checked === false));
  button('Select all').props.onClick();
  assert.ok(['Task 0', 'Task 1', 'Task 2'].every(title => keep(title).props.checked === true));
  keep('Task 1').props.onCheckedChange(false);
  keep('Task 2').props.onCheckedChange(false);
  render().find(node => node.type === 'form').props.onSubmit({ preventDefault() {} });
  await flush();
  assert.deepEqual(saved.actions.map(action => action.id), ['row-0']);
  assert.equal(JSON.stringify(saved.dismissed), JSON.stringify([{ id: 'row-2', legacyAction: rows[2].legacyAction }]), 'an unticked suggestion is dismissed like Remove');
});
