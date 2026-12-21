import assert from 'node:assert/strict';
import fs from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { createHookHarness, flush } from './hook-harness.mjs';
import { loadTsModule } from './load-ts-module.mjs';

const root = path.join(path.dirname(fileURLToPath(import.meta.url)), '..', '..');
const jsx = (type, props) => ({ type, props });
const nodes = node => Array.isArray(node) ? node.flatMap(nodes) : node && typeof node === 'object'
  ? [node, ...nodes(node.props?.children)] : [];
const text = node => typeof node === 'string' || typeof node === 'number' ? String(node)
  : Array.isArray(node) ? node.map(text).join('') : node?.props ? text(node.props.children) : '';
const names = list => Object.fromEntries(list.split(' ').map(name => [name, name]));

const SUGGESTION_GONE = 'This suggestion is no longer in the notes. Reload the actions.';
const EXPORTED_LOCKED = 'This task is now in Microsoft 365. Change or complete it there.';

const saved = (id, extra = {}) => ({ id, title: `Saved ${id}`, owner: 'Dana', dueDate: '2026-12-20', sourceKey: null, done: false, suggested: false, exportedTo: [], ...extra });
const suggestion = (id, extra = {}) => ({ id: `suggested:${id}:hash-${id}`, title: `Suggested ${id}`, owner: 'Pat', dueDate: null, dueText: 'next week', sourceKey: null, done: false, suggested: true, exportedTo: [], ...extra });
const row = action => ({ meetingId: 'synthetic-meeting', meetingTitle: 'Synthetic review', createdAt: '2026-12-01', action });

function openActions(t, initialRows, { handle = async () => null, page: extra = {} } = {}) {
  const board = createHookHarness();
  const timers = [];
  const previous = globalThis.window;
  globalThis.window = { setTimeout: callback => { timers.push(callback); return timers.length; }, clearTimeout() {} };
  t.after(() => { board.unmount(); globalThis.window = previous; });
  const calls = [];
  const toasts = [];
  let changed;
  let page = { rows: initialRows, series: [], hasMore: false, skippedMeetings: 0, exportHistoryUnavailable: 0, ...extra };
  const { OpenMeetingActions } = loadTsModule('src/components/Archive/OpenMeetingActions.tsx', {
    react: board.react, 'react/jsx-runtime': { jsx, jsxs: jsx },
    'next/link': { __esModule: true, default: 'Link' }, 'next/navigation': { useRouter: () => ({ push() {} }) },
    'lucide-react': {},
    sonner: { toast: {
      success: message => toasts.push(['success', message]), error: message => toasts.push(['error', message]),
      info() {}, warning() {}, dismiss() {},
    } },
    '@tauri-apps/api/event': { listen: async (_event, callback) => { changed = callback; return () => {}; } },
    '@tauri-apps/api/core': { invoke: async (command, args) => {
      calls.push([command, JSON.parse(JSON.stringify(args))]);
      if (command === 'list_open_reviewed_actions' && page.failure) throw page.failure;
      return command === 'list_open_reviewed_actions' ? page : handle(command, args);
    } },
    ...Object.fromEntries(['button Button', 'checkbox Checkbox', 'date-input DateInput', 'input Input', 'label Label', 'page-section PageSection']
      .map(entry => entry.split(' ')).map(([file, name]) => [`@/components/ui/${file}`, names(name)])),
    '@/components/ui/dropdown-menu': names('DropdownMenu DropdownMenuContent DropdownMenuItem DropdownMenuTrigger'),
    '@/components/ui/select': names('Select SelectContent SelectItem SelectTrigger SelectValue'),
    '@/components/ui/tooltip': names('Tooltip TooltipContent TooltipTrigger'),
    '@/components/MeetingDetails/PlannerExportPreview': names('PlannerExportPreview'),
    '@/components/MeetingDetails/ToDoExportPreview': names('ToDoExportPreview'),
  });
  // Rows render after the list's hooks, in the same harness, one slot each.
  const render = () => board.render(() => {
    const tree = nodes(OpenMeetingActions());
    const rows = tree.filter(node => node.props?.row).map(node => ({ node, parts: nodes(node.type(node.props)) }));
    return { tree, rows, row: id => rows.find(item => item.node.props.row.action.id === id) };
  });
  const tick = async () => { timers.splice(0).forEach(callback => callback()); await flush(); await flush(); };
  const lists = () => calls.filter(([command]) => command === 'list_open_reviewed_actions');
  return { change: () => changed(), render, tick, calls, toasts, lists, setPage: next => { page = { ...page, ...next }; } };
}

const button = (parts, label) => parts.find(node => node.type === 'Button' && text(node) === label);
const doneBox = parts => parts.find(node => node.type === 'Checkbox' && node.props['aria-label']?.startsWith('Done:'));

test('a suggested row is marked, has no done box and offers Accept and Dismiss', async t => {
  const view = openActions(t, [row(saved('kept')), row(suggestion('one'))]);
  view.render();
  await view.tick();
  const { parts } = view.render().row('suggested:one:hash-one');
  assert.match(parts.map(text).join(' '), /Suggested · Pat · Due as written: next week/);
  assert.equal(doneBox(parts), undefined);
  assert.equal(button(parts, 'Edit'), undefined);
  assert.equal(button(parts, 'Accept').props.variant, 'outline');
  assert.equal(button(parts, 'Dismiss').props.variant, 'ghost');
  // The reason the row cannot be selected for export sits on a focusable wrapper.
  const reason = parts.find(node => node.props?.role === 'checkbox');
  assert.equal(reason.props['aria-disabled'], 'true');
  assert.equal(reason.props.tabIndex, 0);
  assert.equal(reason.props['aria-label'], 'Accept Suggested one first to select it for export');
  assert.equal(text(parts.find(node => node.type === 'TooltipContent')), 'Accept it first');
  assert.ok(doneBox(view.render().row('kept').parts), 'saved rows keep their done box');
});

test('Accept saves the suggestion and updates the row in place without hiding the list', async t => {
  const accepted = { id: 'saved-from-notes', title: 'Suggested one', owner: 'Pat', dueDate: null, dueText: 'next week', sourceKey: null, done: false, legacyAction: { id: 'one', titleHash: 'hash-one' } };
  const view = openActions(t, [row(saved('kept')), row(suggestion('one'))], {
    handle: async command => { assert.equal(command, 'accept_suggested_meeting_action'); return accepted; },
  });
  view.render();
  await view.tick();
  view.render().tree.find(node => node.props.id === 'follow-up-search').props.onChange({ target: { value: 'one' } });
  view.render();
  await view.tick();
  const before = view.lists().length;
  await button(view.render().row('suggested:one:hash-one').parts, 'Accept').props.onClick();
  await flush();
  assert.deepEqual(view.calls.find(([command]) => command === 'accept_suggested_meeting_action'),
    ['accept_suggested_meeting_action', { meetingId: 'synthetic-meeting', suggestionId: 'suggested:one:hash-one' }]);
  const now = view.render();
  assert.equal(now.row('suggested:one:hash-one'), undefined);
  const replaced = now.row('saved-from-notes');
  assert.ok(doneBox(replaced.parts), 'the accepted action is a saved action with a done box');
  assert.equal(now.tree.find(node => node.type === 'ul').props.hidden, false, 'the list stays on screen');
  assert.equal(now.tree.some(node => text(node) === 'Loading actions…'), false);
  assert.deepEqual(view.toasts, [['success', 'Action saved']]);
  view.setPage({ rows: [row(saved('kept')), row({ ...saved('saved-from-notes'), title: 'Suggested one' })] });
  view.render();
  await view.tick();
  assert.equal(view.lists().length, before + 1);
  assert.equal(view.lists().at(-1)[1].filters.search, 'one', 'the reload keeps the filters');
  assert.equal(view.lists().at(-1)[1].page, 0);
});

test('Dismiss removes the suggestion in place', async t => {
  const view = openActions(t, [row(suggestion('one')), row(suggestion('two'))], { handle: async () => null });
  view.render();
  await view.tick();
  await button(view.render().row('suggested:two:hash-two').parts, 'Dismiss').props.onClick();
  await flush();
  assert.deepEqual(view.calls.at(-1), ['dismiss_suggested_meeting_action', { meetingId: 'synthetic-meeting', suggestionId: 'suggested:two:hash-two' }]);
  const now = view.render();
  assert.deepEqual(now.rows.map(item => item.node.props.row.action.id), ['suggested:one:hash-one']);
  assert.equal(now.tree.find(node => node.type === 'ul').props.hidden, false);
  assert.deepEqual(view.toasts, [['success', 'Suggestion dismissed']]);
});

test('a suggestion that left the notes shows the core text as it is and reloads the list', async t => {
  const view = openActions(t, [row(suggestion('one'))], { handle: async () => { throw SUGGESTION_GONE; } });
  view.render();
  await view.tick();
  const before = view.lists().length;
  await button(view.render().row('suggested:one:hash-one').parts, 'Accept').props.onClick();
  await flush();
  assert.deepEqual(view.toasts, [['error', SUGGESTION_GONE]]);
  view.setPage({ rows: [] });
  view.render();
  await view.tick();
  assert.equal(view.lists().length, before + 1);
  assert.equal(view.render().rows.length, 0);
});

test('saves go through the Open actions command and its refusal for exported tasks is shown as it is', async t => {
  const view = openActions(t, [row(saved('kept'))], { handle: async () => { throw EXPORTED_LOCKED; } });
  view.render();
  await view.tick();
  const before = view.lists().length;
  doneBox(view.render().row('kept').parts).props.onCheckedChange(true);
  await flush();
  assert.deepEqual(view.calls.find(([command]) => command.startsWith('edit_')),
    ['edit_open_reviewed_action', { meetingId: 'synthetic-meeting', edit: { id: 'kept', done: { from: false, to: true } } }]);
  assert.equal(view.calls.some(([command]) => command === 'edit_reviewed_meeting_actions'), false);
  assert.deepEqual(view.toasts, [['error', EXPORTED_LOCKED]]);
  view.render();
  await view.tick();
  assert.equal(view.lists().length, before + 1, 'the list reloads to show the task as exported');
});

test('an export history error is shown as it is without a reload', async t => {
  const unavailable = 'Could not check where this task was exported. Try again.';
  const view = openActions(t, [row(saved('kept'))], { handle: async () => { throw unavailable; } });
  view.render();
  await view.tick();
  const before = view.lists().length;
  doneBox(view.render().row('kept').parts).props.onCheckedChange(true);
  await flush();
  assert.deepEqual(view.toasts, [['error', unavailable]]);
  view.render();
  await view.tick();
  assert.equal(view.lists().length, before);
});

test('an exported row is read-only, says where it is, and cannot be selected', async t => {
  const view = openActions(t, [row(saved('exported', { exportedTo: ['Planner', 'Microsoft To Do'] })), row(saved('local'))]);
  view.render();
  await view.tick();
  const { parts } = view.render().row('exported');
  assert.equal(doneBox(parts), undefined);
  assert.equal(button(parts, 'Edit'), undefined);
  const notice = parts.find(node => node.type === 'p' && text(node).startsWith('Now in'));
  assert.equal(text(notice), 'Now in Planner and Microsoft To Do. Change or complete it there.');
  const select = parts.find(node => node.type === 'Checkbox' && node.props['aria-label']?.startsWith('Select'));
  assert.equal(select.props.disabled, true);
  assert.equal(select.props['aria-describedby'], notice.props.id);
});

test('the Exported filter is shown by default and sets hideExported when hidden', async t => {
  const view = openActions(t, [row(saved('kept'))]);
  view.render();
  await view.tick();
  const first = view.lists()[0][1].filters;
  assert.equal(first.hideExported, null);
  assert.equal('exported' in first, false, 'the core rejects unknown filter fields');
  const control = view.render().tree.find(node => node.type === 'Select' && nodes(node).some(child => child.props?.id === 'follow-up-exported'));
  assert.equal(control.props.value, 'show');
  assert.equal(text(view.render().tree.find(node => node.type === 'Label' && node.props.htmlFor === 'follow-up-exported')), 'Exported');
  control.props.onValueChange('hide');
  view.render();
  await view.tick();
  assert.equal(view.lists().at(-1)[1].filters.hideExported, true);
});

test('Select page and export grouping leave out suggested and exported rows', async t => {
  const rows = [row(saved('a')), row(suggestion('s')), row(saved('x', { exportedTo: ['Planner'] })), row(saved('b'))];
  const view = openActions(t, rows);
  view.render();
  await view.tick();
  button(view.render().tree, 'Select page').props.onClick();
  const tree = view.render().tree;
  assert.equal(text(tree.find(node => node.type === 'Button' && text(node).startsWith('Review export'))), 'Review export (2) ');
  assert.ok(button(tree, 'Clear selection'), 'every selectable row is selected');

  const { groupSelectedActions, actionRowKey, canSelectForExport } = loadTsModule('src/lib/meeting-follow-through.ts');
  const everything = new Set(rows.map(item => actionRowKey(item.meetingId, item.action.id)));
  assert.deepEqual(JSON.parse(JSON.stringify(groupSelectedActions(rows, everything))),
    [{ meetingId: 'synthetic-meeting', meetingTitle: 'Synthetic review', actionIds: ['a', 'b'] }]);
  assert.equal(canSelectForExport({ done: false, suggested: false, exportedTo: [] }), true);
  assert.equal(canSelectForExport({ done: false, suggested: true, exportedTo: [] }), false);
  assert.equal(canSelectForExport({ done: false, suggested: false, exportedTo: ['Microsoft To Do'] }), false);
  assert.equal(canSelectForExport({ done: true, suggested: false, exportedTo: [] }), false);
});

test('a page of suggestions alone offers no export selection', async t => {
  const view = openActions(t, [row(suggestion('one'))]);
  view.render();
  await view.tick();
  assert.equal(button(view.render().tree, 'Select page'), undefined);
});

test('one quiet line says when export state could not be checked', async t => {
  const line = 'Export status could not be checked for some meetings.';
  const checked = openActions(t, [row(saved('kept'))]);
  checked.render();
  await checked.tick();
  assert.equal(checked.render().tree.some(node => text(node) === line), false);
  const unchecked = openActions(t, [row(saved('kept'))], { page: { exportHistoryUnavailable: 2 } });
  unchecked.render();
  await unchecked.tick();
  const shown = unchecked.render().tree.filter(node => node.type === 'p' && text(node) === line);
  assert.equal(shown.length, 1);
  assert.equal(shown[0].props.role, 'status');
  assert.match(shown[0].props.className, /text-muted-foreground/);
});

test('a suggestion link opens the meeting Actions dialog without a saved action ID', () => {
  const { meetingActionUrl, isSuggestedActionId } = loadTsModule('src/lib/meeting-follow-through.ts');
  const url = new URL(meetingActionUrl('synthetic-meeting', 'suggested:one:hash-one', false), 'https://example.com');
  assert.deepEqual(Object.fromEntries(url.searchParams), { id: 'synthetic-meeting', archiveAction: 'actions' });
  assert.equal(new URL(meetingActionUrl('synthetic-meeting', 'saved-id'), 'https://example.com').searchParams.get('actionId'), 'saved-id');
  assert.equal(isSuggestedActionId('suggested:one:hash-one'), true);
  assert.equal(isSuggestedActionId('saved-id'), false);
  assert.equal(isSuggestedActionId(null), false);
  // An older link that still carries a suggestion ID opens the dialog without a target.
  const page = fs.readFileSync(path.join(root, 'src/app/meeting-details/page-content.tsx'), 'utf8');
  assert.match(page, /initialActionId=\{archiveAction === 'actions' && !isSuggestedActionId\(actionId\) \? actionId : null\}/);
  assert.match(page, /initialActionsOpen=\{archiveAction === 'actions'\}/);
});

test('the meeting header opens the Actions dialog for a suggestion link', async () => {
  const hooks = createHookHarness();
  const { MeetingHeader } = loadTsModule('src/components/MeetingDetails/MeetingHeader.tsx', {
    react: hooks.react, 'react/jsx-runtime': { jsx, jsxs: jsx }, 'lucide-react': names('ListTodo MoreHorizontal'), sonner: { toast: {} },
    '@tauri-apps/api/event': { listen: async () => () => {} },
    '@/components/EditableTitle': names('EditableTitle'), './ActionIcon': names('ActionIcon'), './ProjectTags': names('ProjectTags'),
    './MeetingExportButtons': names('MeetingExportButtons'), './ReviewedActions': { ReviewedActions: 'reviewed-actions' },
    './FollowUpEmail': names('FollowUpEmail'), './SeriesPreparation': names('SavedSeriesReview'),
    '@/components/ui/dropdown-menu': names('DropdownMenu DropdownMenuContent DropdownMenuItem DropdownMenuTrigger'), '@/components/ui/button': names('Button'),
    '@/services/meetingActionsService': { getMeetingActionsOverview: async () => ({ openCount: 0, hasSuggestions: true, suggestedCount: 4 }) },
    '@/components/KeepOnThisPc': { KeepOnThisPcSwitch: 'keep', KeepOnThisPcNote: 'keep-note' },
    '@/hooks/useMeetingLocalOnly': { useMeetingLocalOnly: () => ({ state: null }) },
  });
  try {
    const render = () => nodes(hooks.render(() => MeetingHeader({
      meeting: { id: 'synthetic-meeting', created_at: '2026-12-01' }, title: 'Synthetic', segmentCount: 1, disabled: false,
      getMarkdown: async () => '', onOpenFolder: async () => {}, initialActionId: null, initialActionsOpen: true,
    })));
    render();
    await flush();
    const tree = render();
    const dialog = tree.find(node => node.type === 'reviewed-actions');
    assert.equal(dialog.props.open, true);
    assert.equal(dialog.props.targetActionId, null);
    assert.equal(text(tree.find(node => node.props?.['aria-haspopup'] === 'dialog')), 'Actions (0) · 4 suggested');
  } finally { hooks.unmount(); }
});

test('the series brief marks suggested rows and names where exported rows went', async t => {
  const hooks = createHookHarness();
  const original = globalThis.window;
  globalThis.window = new EventTarget();
  t.after(() => { hooks.unmount(); globalThis.window = original; });
  const { UpcomingSeriesPreparation } = loadTsModule('src/components/MeetingDetails/SeriesPreparation.tsx', {
    react: hooks.react, 'react/jsx-runtime': { jsx, jsxs: jsx }, 'next/link': 'Link',
    ...Object.fromEntries(['button Button', 'checkbox Checkbox', 'label Label', 'textarea Textarea']
      .map(entry => entry.split(' ')).map(([file, name]) => [`@/components/ui/${file}`, names(name)])),
    '@/components/ui/dialog': names('Dialog DialogContent DialogDescription DialogFooter DialogHeader DialogTitle'),
    '@/components/ui/select': names('Select SelectContent SelectItem SelectTrigger SelectValue'),
    '@/lib/meetingCalendarStore': { MEETING_SERIES_TEMPLATE_CHANGED: 'series-template-changed' },
    '@tauri-apps/api/core': { invoke: async name => {
      assert.equal(name, 'get_upcoming_series_brief');
      return [{ meetingId: 'prior', title: 'Weekly', startsAt: '2026-12-01T09:00:00Z', approvedNotes: null, actions: [
        saved('saved'), saved('exported', { exportedTo: ['Microsoft To Do'] }), suggestion('one'),
      ] }];
    } },
  });
  const event = { source: 'ics', subject: 'Weekly' };
  // The brief is a nested component: render it in place to read its rows.
  const render = () => nodes(hooks.render(() => UpcomingSeriesPreparation({ event, close() {} })))
    .flatMap(node => node.props?.occurrences && typeof node.type === 'function' ? nodes(node.type(node.props)) : [node]);
  render();
  await flush();
  const items = render().filter(node => node.type === 'li');
  assert.equal(items.length, 3);
  assert.doesNotMatch(text(items[0]), /Suggested|Now in/);
  assert.match(text(items[1]), /Now in Microsoft To Do\. Change or complete it there\./);
  assert.match(text(items[2]), /Suggested one · Pat\s*Suggested/);
  const links = items.map(item => nodes(item).find(node => node.type === 'Link').props.href);
  assert.match(links[0], /actionId=saved/);
  assert.doesNotMatch(links[2], /actionId/, 'a suggestion opens the Actions dialog, not a saved action');
  assert.equal(items.some(item => nodes(item).some(node => ['Accept', 'Dismiss'].includes(text(node)))), false);
});

test('the meeting dialog and Open actions share the exported wording', () => {
  const { exportedActionNotice } = loadTsModule('src/lib/meeting-follow-through.ts');
  assert.equal(exportedActionNotice(['Planner']), 'Now in Planner. Change or complete it there.');
  for (const file of ['src/components/MeetingDetails/ReviewedActions.tsx', 'src/components/Archive/OpenMeetingActions.tsx', 'src/components/MeetingDetails/SeriesPreparation.tsx']) {
    const source = fs.readFileSync(path.join(root, file), 'utf8');
    assert.match(source, /exportedActionNotice\(/, file);
    assert.doesNotMatch(source, /Change or complete it there/, `${file} repeats the wording`);
  }
});

test('a failed quiet refresh keeps the rows; a failed filter change hides them', async t => {
  const view = openActions(t, [row(saved('kept'))]);
  view.render();
  await view.tick();
  assert.ok(view.render().row('kept'));
  view.setPage({ failure: 'Could not read the actions.' });
  view.change();
  view.render();
  await view.tick();
  const { tree, row: find } = view.render();
  assert.ok(find('kept'), 'the row and any edit open in it stay');
  assert.match(tree.filter(node => node.props?.role === 'alert').map(text).join(' '), /Could not read/);
  tree.find(node => node.type === 'Input').props.onChange({ target: { value: 'other' } });
  view.render();
  await view.tick();
  assert.equal(view.render().row('kept'), undefined);
});
