import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { createHookHarness, flush } from './hook-harness.mjs';
import { loadTsModule } from './load-ts-module.mjs';

const jsx = (type, props) => ({ type, props });
const names = list => Object.fromEntries(list.split(' ').map(name => [name, name]));
const nodes = node => Array.isArray(node) ? node.flatMap(nodes) : node && typeof node === 'object' ? [node, ...nodes(node.props?.children)] : [];
const text = node => Array.isArray(node) ? node.map(text).join('') : typeof node === 'string' || typeof node === 'number' ? String(node) : node ? text(node.props?.children) : '';
const plain = value => JSON.parse(JSON.stringify(value));
const root = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', '..');

function actionsDialog(initial) {
  const harness = createHookHarness();
  let persisted = initial;
  let open = true;
  const saved = [];
  const { ReviewedActions } = loadTsModule('src/components/MeetingDetails/ReviewedActions.tsx', {
    react: harness.react, 'react/jsx-runtime': { jsx, jsxs: jsx },
    ...Object.fromEntries(['button Button', 'checkbox Checkbox', 'input Input', 'label Label', 'textarea Textarea', 'date-input DateInput']
      .map(entry => entry.split(' ')).map(([file, name]) => [`@/components/ui/${file}`, names(name)])),
    'lucide-react': names('ChevronDown ChevronRight'),
    '@/components/ui/dialog': names('Dialog DialogContent DialogDescription DialogFooter DialogHeader DialogTitle'),
    '@tauri-apps/api/core': { invoke: async (command, args) => {
      if (command === 'get_meeting_export_history') return [];
      if (command === 'get_reviewed_action_editor') return { actions: persisted, revision: 'r1' };
      if (command === 'save_reviewed_meeting_actions') { saved.push(plain(args.actions)); persisted = args.actions; }
    } },
  });
  const render = () => nodes(harness.render(() => ReviewedActions({ open, onOpenChange: value => { open = value; }, meetingId: 'm', getMarkdown: async () => '' })));
  return { render, saved, harness };
}

test('due text that is not a date is shown beside the empty date picker and sent back unchanged', async () => {
  const rows = [
    { id: 'text', title: 'Bericht schreiben', owner: 'Dana', dueDate: null, dueText: 'bis Freitag', done: false, sourceKey: null, legacyAction: null },
    { id: 'plain', title: 'Angebot senden', owner: 'Björn', dueDate: '2027-01-15', done: false, sourceKey: null, legacyAction: null },
  ];
  const d = actionsDialog(rows);
  d.render(); await flush();
  const view = d.render();
  const note = view.find(node => node.props?.id === 'action-due-text-text');
  assert.equal(text(note), 'As written: bis Freitag');
  assert.equal(view.find(node => node.type === 'DateInput' && node.props.id === 'action-date-text').props['aria-describedby'], 'action-due-text-text');
  assert.equal(view.find(node => node.props?.id === 'action-due-text-plain'), undefined);
  assert.doesNotMatch(view.map(text).join(' '), /As written: .*2027/, 'a real date is never shown as written text');

  // A row added by hand gets no due text, and no row gains one.
  view.find(node => node.type === 'Button' && node.props.children === 'Add action').props.onClick();
  d.render().find(node => node.type === 'Input' && node.props.id.startsWith('action-title-') && node.props.value === '').props
    .onChange({ target: { value: 'Neu' } });
  d.render().find(node => node.type === 'form').props.onSubmit({ preventDefault() {} });
  await flush();
  const [first, second, third] = d.saved[0];
  assert.equal(first.dueText, 'bis Freitag');
  assert.equal(first.dueDate, null);
  assert.ok(!('dueText' in second), 'a row that had no due text is sent without the field');
  assert.ok(!('dueText' in third), 'a new row is sent without the field');
  d.harness.unmount();
});

test('the as-written text disappears once a date is chosen', async () => {
  const d = actionsDialog([{ id: 'text', title: 'Bericht', owner: null, dueDate: null, dueText: 'KW 3', done: false, sourceKey: null, legacyAction: null }]);
  d.render(); await flush();
  d.render().find(node => node.type === 'DateInput').props.onChange('2027-01-18');
  const view = d.render();
  assert.equal(view.find(node => node.props?.id === 'action-due-text-text'), undefined);
  assert.equal(view.find(node => node.type === 'DateInput').props['aria-describedby'], undefined);
  d.harness.unmount();
});

test('open actions show the due text where the due date would be', async t => {
  const board = createHookHarness();
  const previous = globalThis.window;
  globalThis.window = { setTimeout: callback => { callback(); return 1; }, clearTimeout() {} };
  t.after(() => { board.unmount(); globalThis.window = previous; });
  const actions = [
    { id: 'text', title: 'Bericht', owner: 'Dana', dueDate: null, dueText: 'Ende Januar', done: false },
    { id: 'none', title: 'Anruf', owner: null, dueDate: null, done: false },
  ];
  const { OpenMeetingActions } = loadTsModule('src/components/Archive/OpenMeetingActions.tsx', {
    react: board.react, 'react/jsx-runtime': { jsx, jsxs: jsx },
    'next/link': { __esModule: true, default: 'Link' }, 'next/navigation': { useRouter: () => ({ push() {} }) },
    'lucide-react': {}, sonner: { toast: { success() {}, error() {}, dismiss() {} } },
    '@tauri-apps/api/event': { listen: async () => () => {} },
    '@tauri-apps/api/core': { invoke: async command => command === 'list_open_reviewed_actions'
      ? { rows: actions.map(action => ({ action, meetingId: 'm', meetingTitle: 'Review', createdAt: '2026-12-01' })), series: [], hasMore: false }
      : [] },
    ...Object.fromEntries(['button Button', 'checkbox Checkbox', 'date-input DateInput', 'input Input', 'label Label', 'page-section PageSection']
      .map(entry => entry.split(' ')).map(([file, name]) => [`@/components/ui/${file}`, names(name)])),
    '@/components/ui/dropdown-menu': names('DropdownMenu DropdownMenuContent DropdownMenuItem DropdownMenuTrigger'),
    '@/components/ui/select': names('Select SelectContent SelectItem SelectTrigger SelectValue'),
    '@/components/ui/tooltip': names('Tooltip TooltipContent TooltipTrigger'),
    '@/components/MeetingDetails/PlannerExportPreview': names('PlannerExportPreview'),
    '@/components/MeetingDetails/ToDoExportPreview': names('ToDoExportPreview'),
  });
  const rowText = id => board.render(() => {
    const row = nodes(OpenMeetingActions()).find(node => node.props?.row?.action.id === id);
    return row ? nodes(row.type(row.props)).map(text).join(' ') : '';
  });
  rowText('text'); await flush(); await flush();
  assert.match(rowText('text'), /Dana · Due as written: Ende Januar/);
  assert.match(rowText('none'), /Unassigned · No due date/);
});

test('the reviewed action and open action types carry the due text as an optional field only', () => {
  const reviewed = fs.readFileSync(path.join(root, 'src/components/MeetingDetails/ReviewedActions.tsx'), 'utf8');
  const followThrough = fs.readFileSync(path.join(root, 'src/lib/meeting-follow-through.ts'), 'utf8');
  assert.match(reviewed, /dueText\?: string;/);
  assert.match(followThrough, /dueText\?: string;/);
  assert.doesNotMatch(reviewed, /dueText: (null|"")/, 'never invents an empty due text');
});
