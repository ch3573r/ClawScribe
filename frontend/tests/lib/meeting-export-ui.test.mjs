import assert from 'node:assert/strict';
import test from 'node:test';
import { loadTsModule } from './load-ts-module.mjs';
import { createHookHarness, deferred, flush } from './hook-harness.mjs';

const names = list => Object.fromEntries(list.split(' ').map(name => [name, name]));
const jsx = (type, props) => ({ type, props });
function nodes(root) {
  if (!root || typeof root !== 'object') return [];
  if (Array.isArray(root)) return root.flatMap(nodes);
  return [root, ...nodes(root.props?.children)];
}
const text = root => typeof root === 'string' ? root : Array.isArray(root) ? root.map(text).join('') : text(root?.props?.children ?? '');
const find = (root, type, label) => nodes(root).find(node => node.type === type && (label === undefined || text(node) === label));

async function setup({ kept = false, connected = true, planner = true, todo = true, rest = false, restFailure = false, restOutcome = 'published', save = async () => 'export.docx', canOpen = true, readFailure = false, resumes = [], history = [], candidates = [], webhook = null, coreKept = false, switchFailure = null } = {}) {
  const harness = createHookHarness();
  const calls = [], errors = [], notices = [];
  const draft = loadTsModule('src/lib/confluenceDraft.ts');
  const { MeetingExportButtons } = loadTsModule('src/components/MeetingDetails/MeetingExportButtons.tsx', {
    react: harness.react,
    'next/navigation': { useRouter: () => ({ push: path => calls.push({ kind: 'navigate', path }) }) },
    'react/jsx-runtime': { jsx, jsxs: jsx },
    'lucide-react': names('FileText Loader2 Upload ChevronDown Webhook'),
    '@/hooks/useWebhookSettings': { useWebhookSettings: () => ({ status: 'ready', value: webhook }) },
    '@/components/IntegrationIcons': names('ConfluenceIcon WordIcon OneNoteIcon OneDriveIcon PlannerIcon ToDoIcon'),
    '@/components/ui/button': names('Button'),
    '@/components/ui/checkbox': names('Checkbox'),
    '@/components/ui/input': names('Input'),
    '@/components/ui/textarea': names('Textarea'),
    '@/components/ui/select': names('Select SelectContent SelectItem SelectTrigger SelectValue'),
    '@/components/ui/label': names('Label'),
    '@/components/ui/dropdown-menu': names('DropdownMenu DropdownMenuContent DropdownMenuItem DropdownMenuLabel DropdownMenuTrigger'),
    '@/components/ui/dialog': names('Dialog DialogContent DialogDescription DialogFooter DialogHeader DialogTitle'),
    './ExportContentOptions': names('ExportContentOptions'),
    './WebhookExportHistory': names('WebhookExportHistory'),
    './PlannerExportPreview': names('PlannerExportPreview'),
    './ToDoExportPreview': names('ToDoExportPreview'),
    '@tauri-apps/api/core': { invoke: async (command, args) => {
      if (['pick_word_save_path', 'pick_markdown_save_path', 'pick_subtitle_save_path'].includes(command)) {
        // The core opens the dialog: this is the one place the user picks the file.
        calls.push({ kind: 'save', command, args });
        return save();
      }
      calls.push({ kind: command, args });
      if (command === 'get_meeting_local_only') {
        if (switchFailure) throw switchFailure;
        return coreKept;
      }
      if (command === 'send_meeting_webhook') return { outcome: 'succeeded', httpStatus: 204 };
      if (['export_local_word', 'export_local_markdown', 'export_local_subtitles'].includes(command)) return canOpen;
      if (command === 'get_meeting_export_header') {
        return {
          markdown: '# Review\n\n- Date: 2026-01-01\n',
          html: '<h1>Review</h1><ul><li>Date: 2026-01-01</li></ul>',
        };
      }
      if (command === 'api_get_meeting') {
        if (readFailure) throw new Error('Synthetic read failure');
        return { transcripts: [{ id: 'saved', timestamp: '09:10:11', speaker: 'Speaker A', text: 'Saved words.' }] };
      }
    } },
    sonner: { toast: { success: (...args) => notices.push(['success', ...args]), info: (...args) => notices.push(['info', ...args]), warning: (...args) => notices.push(['warning', ...args]), error: (...args) => errors.push(args) } },
    '@/lib/exportDestinations': {
      getExportDestinations: () => ({ notebookId: 'notebook', notebookName: 'Saved notebook', confluenceMode: rest ? 'rest' : 'draft', confluenceBaseUrl: 'https://confluence.example.com', confluenceSpaceKey: 'TEST' }),
      setExportDestinations() {}, hasPlannerDestination: () => planner, hasToDoDestination: () => todo,
    },
    '@/services/microsoftExportService': {
      isOneNoteLargeLibraryError: () => false,
      microsoftExportService: {
        connectionStatus: async () => ({ state: connected ? 'connected' : 'not_connected' }),
        listOneNoteResumes: async () => resumes,
        getMeetingExportHistory: async () => history,
        listExportRecoveryCandidates: async (...args) => { calls.push({ kind: 'candidates', args }); return { items: candidates, truncated: false }; },
        reconcileMeetingExport: async (...args) => { calls.push({ kind: 'reconcile', args }); },
        listNotebooks: async () => [],

        exportMeetingToOneNoteSection: async (...args) => { calls.push({ kind: 'onenote', args }); return { overall: 'succeeded', items: [] }; },
        exportMeetingToOneDriveFiles: async (args, options) => { calls.push({ kind: 'onedrive', args, options }); return { files: [], destination: { name: 'Folder' } }; },
      },
    },
    '@/lib/confluenceDraft': { ...draft, writeConfluenceDraftToClipboard: async ({ markdown, html }) => { calls.push({ kind: 'clipboard', markdown, html }); return 'rich'; } },
    '@/services/confluenceExportService': { confluenceExportService: { exportPage: async args => {
      calls.push({ kind: 'confluence', args });
      if (restFailure) throw new Error(typeof restFailure === 'string' ? restFailure : 'Synthetic REST failure');
      return { title: 'Page', outcome: restOutcome, webUrl: 'https://confluence.example.com/pages/viewpage.action?pageId=321' };
    } } },
  });
  const props = { meetingId: 'meeting', meetingTitle: 'Review', meetingCreatedAt: '2026-01-01', getMarkdown: async () => 'Edited notes', keptOnThisPc: kept, onReviewEmail: () => calls.push({ kind: 'email' }) };
  const render = () => harness.render(() => MeetingExportButtons(props));
  render();
  await flush();
  return { render, calls, errors, notices, setKept: value => { props.keptOnThisPc = value; } };
}

const destinations = [
  ['Word document (.docx)', 'Save as Word document', 'export_local_word'],
  ['Markdown (.md)', 'Save as Markdown', 'export_local_markdown'],
  ['Confluence', 'Export to Confluence', 'clipboard'],
  ['OneDrive DOCX/PDF', 'Upload to OneDrive', 'onedrive'],
  ['OneNote', 'Export page', 'onenote'],
];

test('subtitle exports save the transcript with the selected format and speaker-label option', async () => {
  for (const [format, label] of [['srt', 'SRT subtitles'], ['vtt', 'WebVTT subtitles']]) {
    const path = `review.${format}`;
    const view = await setup({ connected: false, save: async () => path });
    find(view.render(), 'DropdownMenuItem', `${label} (.${format})`).props.onSelect();
    const dialog = nodes(view.render()).find(node =>
      node.type === 'DialogContent' && find(node, 'DialogTitle', `Export ${label}`));
    assert.ok(dialog);
    assert.equal(find(dialog, 'ExportContentOptions'), undefined);
    const speakers = find(dialog, 'Checkbox');
    assert.equal(speakers.props.checked, true);
    if (format === 'vtt') speakers.props.onCheckedChange(false);
    await find(view.render(), 'Button', 'Save subtitles').props.onClick();
    const save = view.calls.find(call => call.kind === 'save');
    assert.equal(save.command, 'pick_subtitle_save_path');
    assert.equal(save.args.format, format);
    assert.ok(save.args.suggestedName.endsWith(`.${format}`));
    const write = view.calls.find(call => call.kind === 'export_local_subtitles');
    assert.equal(write.args.meetingId, 'meeting');
    assert.equal(write.args.format, format);
    assert.equal(write.args.path, path);
    assert.equal(write.args.includeSpeakers, format === 'srt');
    assert.ok(!view.calls.some(call => call.kind === 'api_get_meeting'));
    assert.deepEqual(view.errors, []);
  }
});

test('Word export uses its integration icon', async () => {
  const view = await setup();
  const item = find(view.render(), 'DropdownMenuItem', 'Word document (.docx)');
  assert.ok(find(item, 'WordIcon'));
});

test('the webhook menu item requires an enabled destination and sends the meeting ID', async () => {
  const configuration = { configured: true, destination: 'https://hooks.example.com', revision: 'example-revision' };
  const off = await setup({ webhook: { ...configuration, enabled: false } });
  assert.equal(find(off.render(), 'DropdownMenuItem', 'Send to webhook'), undefined);
  const on = await setup({ webhook: { ...configuration, enabled: true } });
  const item = find(on.render(), 'DropdownMenuItem', 'Send to webhook');
  assert.ok(item);
  item.props.onSelect();
  item.props.onSelect();
  await flush();
  assert.equal(on.calls.length, 1);
  assert.equal(on.calls[0].kind, 'send_meeting_webhook');
  assert.equal(on.calls[0].args.meetingId, 'meeting');
  assert.equal(on.calls[0].args.revision, 'example-revision');
  assert.deepEqual(on.notices, [['success', 'Meeting sent to webhook']]);
});

for (const [menuLabel, buttonLabel, kind] of destinations) {
  test(`${menuLabel} reviews content before exporting and honors all inclusion modes`, async () => {
    for (const content of ['summary', 'transcript', 'both']) {
      const view = await setup();
      await find(view.render(), 'DropdownMenuItem', menuLabel).props.onClick();
      let dialog = nodes(view.render()).find(node => node.type === 'Dialog' && node.props.open);
      assert.ok(dialog);
      assert.equal(view.calls.length, 0, 'Opening a menu item must not export or copy anything');
      assert.equal(find(dialog, 'ExportContentOptions').props.value.bookmarks ?? false, kind === 'export_local_markdown');
      find(dialog, 'ExportContentOptions').props.onChange({ content, speakers: false, timestamps: false, bookmarks: true });
      dialog = nodes(view.render()).find(node => node.type === 'Dialog' && node.props.open);
      await find(dialog, 'Button', buttonLabel).props.onClick();
      assert.equal(view.errors.length, 0);
      const result = view.calls.find(call => call.kind === kind);
      assert.ok(result, `No ${kind} export`);
      if (kind === 'export_local_word' || kind === 'export_local_markdown') {
        if (kind === 'export_local_markdown') {
          const save = view.calls.find(call => call.kind === 'save');
          assert.equal(save.command, 'pick_markdown_save_path');
          assert.equal(save.args.suggestedName, 'Meeting - Review - 2026-01-01.md');
        }
        assert.equal(result.args.includeTranscript, content !== 'summary');
        assert.equal(result.args.markdown, content === 'transcript' ? '' : 'Edited notes');
        assert.equal(result.args.includeSpeakers, false);
        assert.equal(result.args.includeTimestamps, false);
        assert.equal(result.args.includeBookmarks, true);
      } else {
        const body = kind === 'clipboard' ? result.markdown : kind === 'onenote' ? result.args[2] : `${result.args.markdown}\n${result.args.transcript ?? ''}`;
        assert.equal(body.includes('Edited notes'), content !== 'transcript');
        assert.equal(body.includes('Saved words.'), content !== 'summary');
        assert.ok(!body.includes('Speaker A'));
        assert.ok(!body.includes('09:10:11'));
        assert.equal(view.calls.some(call => call.kind === 'api_get_meeting'), content !== 'summary');
        if (kind === 'clipboard') {
          const header = view.calls.find(call => call.kind === 'get_meeting_export_header').args;
          assert.equal(header.includeBookmarks, true);
          assert.equal(header.timestamps, false);
          assert.ok(result.html.includes('<li>Date: 2026-01-01</li>'));
        } else if (kind === 'onedrive') {
          assert.equal(result.options.bookmarks, true);
        } else {
          assert.equal(result.args[5].bookmarks, true);
        }
      }
    }
  });
}

test('Word remains in the menu while Microsoft is disconnected; cancel and duplicate clicks do not write', async () => {
  const wait = deferred();
  const view = await setup({ connected: false, save: () => wait.promise });
  assert.equal(find(view.render(), 'DropdownMenuItem', 'OneDrive DOCX/PDF'), undefined);
  find(view.render(), 'DropdownMenuItem', 'Word document (.docx)').props.onClick();
  const button = find(view.render(), 'Button', 'Save as Word document');
  const first = button.props.onClick();
  await button.props.onClick();
  await flush();
  assert.equal(view.calls.filter(call => call.kind === 'save').length, 1);
  wait.resolve(null);
  await first;
  assert.ok(!view.calls.some(call => call.kind === 'export_local_word'));
  assert.equal(view.errors.length, 0);
});

test('local export toasts open only the successfully saved file or its containing folder', async () => {
  for (const [menuLabel, buttonLabel] of destinations.slice(0, 2)) {
    const saved = await setup();
    find(saved.render(), 'DropdownMenuItem', menuLabel).props.onClick();
    await find(saved.render(), 'Button', buttonLabel).props.onClick();
    const [, , toast] = saved.notices[0];
    assert.equal(toast.action.label, 'Open file');
    assert.equal(toast.cancel.label, 'Show in folder');
    assert.ok(!saved.calls.some(call => call.kind === 'open_saved_meeting_export'));
    toast.action.onClick();
    toast.cancel.onClick();
    const opened = saved.calls.filter(call => call.kind === 'open_saved_meeting_export');
    assert.equal(opened.length, 2);
    assert.ok(opened.every(call => call.args.path === 'export.docx'));
    assert.deepEqual(opened.map(call => call.args.showInFolder), [false, true]);
  }
  const unavailable = await setup({ canOpen: false });
  find(unavailable.render(), 'DropdownMenuItem', 'Word document (.docx)').props.onClick();
  await find(unavailable.render(), 'Button', 'Save as Word document').props.onClick();
  assert.equal(unavailable.notices[0][2], undefined);
});

test('Confluence REST and clipboard fallback preserve the same selected transcript', async () => {
  const view = await setup({ rest: true, restFailure: true });
  find(view.render(), 'DropdownMenuItem', 'Confluence').props.onClick();
  find(view.render(), 'ExportContentOptions').props.onChange({ content: 'transcript', speakers: true, timestamps: true });
  await find(view.render(), 'Button', 'Export to Confluence').props.onClick();
  const html = view.calls.find(call => call.kind === 'confluence').args.bodyStorage;
  const markdown = view.calls.find(call => call.kind === 'clipboard').markdown;
  for (const body of [html, markdown]) {
    assert.match(body, /09:10:11/);
    assert.match(body, /Speaker A: Saved words\./);
    assert.ok(!body.includes('Edited notes'));
  }
  assert.equal(view.errors.length, 1, 'REST failure remains visible after copying a fallback');
});

test('Confluence does not copy a browser draft when the direct publish may have landed', async () => {
  const view = await setup({ rest: true, restFailure: 'Check Confluence and resolve the outcome in Export history.' });
  find(view.render(), 'DropdownMenuItem', 'Confluence').props.onClick();
  await find(view.render(), 'Button', 'Export to Confluence').props.onClick();
  assert.deepEqual(view.calls.map(call => call.kind), ['get_meeting_local_only', 'get_meeting_export_header', 'confluence']);
});

test('One Confluence page can be opened after a repeat or an edited draft without claiming new success', async () => {
  for (const [restOutcome, headline] of [['alreadyPublished', 'Already published to Confluence'], ['draftChanged', 'Confluence page already exists']]) {
    const view = await setup({ rest: true, restOutcome });
    find(view.render(), 'DropdownMenuItem', 'Confluence').props.onClick();
    await find(view.render(), 'Button', 'Export to Confluence').props.onClick();
    assert.deepEqual(view.notices.map(([kind, title]) => [kind, title]), [['info', headline]]);
    assert.equal(view.notices[0][2].action.label, 'Open');
    assert.deepEqual(view.calls.map(call => call.kind), ['get_meeting_local_only', 'get_meeting_export_header', 'confluence']);
  }
});

test('Planner reports selected tasks that had no attempt when the batch stopped', async () => {
  const view = await setup();
  find(view.render(), 'DropdownMenuItem', 'Planner action items').props.onSelect();
  find(view.render(), 'PlannerExportPreview').props.onReport({
    overall: 'partial',
    items: [
      { status: 'unknownaftersubmit', graphCalled: true, code: 'submission_unconfirmed' },
      { status: 'skipped', graphCalled: false, code: 'export_stopped_before_attempt' },
      { status: 'skipped', graphCalled: false, code: 'export_stopped_before_attempt' },
    ],
  });
  const [[kind, title, detail]] = view.notices;
  assert.equal(kind, 'warning');
  assert.equal(title, 'Planner export finished with issues');
  assert.match(detail.description, /2 tasks were not attempted/);
});

test('unconfigured task destinations navigate to Microsoft 365 settings', async () => {
  const view = await setup({ planner: false, todo: false });
  const tree = view.render();
  for (const label of ['Set up Planner', 'Set up Microsoft To Do']) {
    find(tree, 'DropdownMenuItem', label).props.onSelect();
  }
  assert.deepEqual(view.calls, [
    { kind: 'navigate', path: '/settings?tab=ms365' },
    { kind: 'navigate', path: '/settings?tab=ms365' },
  ]);
  assert.equal(find(view.render(), 'PlannerExportPreview').props.open, false);
  assert.equal(find(view.render(), 'ToDoExportPreview').props.open, false);
});

test('failed transcript reads prevent remote exports and leave the dialog open for retry', async () => {
  const view = await setup({ readFailure: true });
  find(view.render(), 'DropdownMenuItem', 'OneDrive DOCX/PDF').props.onClick();
  find(view.render(), 'ExportContentOptions').props.onChange({ content: 'both', speakers: true, timestamps: true });
  await find(view.render(), 'Button', 'Upload to OneDrive').props.onClick();
  assert.ok(!view.calls.some(call => call.kind === 'onedrive'));
  assert.equal(view.errors.length, 1);
  assert.ok(nodes(view.render()).some(node => node.type === 'Dialog' && node.props.open));
});

test('summary-only controls hide speakers and keep timestamps enabled without clearing choices', () => {
  const { ExportContentOptions } = loadTsModule('src/components/MeetingDetails/ExportContentOptions.tsx', {
    'react/jsx-runtime': { jsx, jsxs: jsx },
    '@/components/ui/checkbox': names('Checkbox'),
    '@/components/ui/select': names('Select SelectContent SelectItem SelectTrigger SelectValue'),
  });
  for (const content of ['summary', 'transcript', 'both']) {
    const root = ExportContentOptions({ value: { content, speakers: true, timestamps: false }, onChange() {} });
    const inputs = nodes(root).filter(node => node.type === 'Checkbox');
    assert.equal(inputs.length, content === 'summary' ? 2 : 3);
    assert.ok(inputs.every(input => input.props.disabled === false));
    assert.equal(text(root).includes('Speaker labels'), content !== 'summary');
    assert.match(text(root), /Timestamps/);
    assert.match(text(root), /Source times in the summary and line times in the transcript/);
    assert.match(text(root), /Notes and bookmarks/);
    assert.equal(inputs.at(-2).props.checked, false);
    assert.equal(inputs.at(-1).props.checked, false);
    if (content !== 'summary') assert.equal(inputs[0].props.checked, true);
  }
});

test('OneNote resumes with the saved content options and explicit section identity', async () => {
  const options = { content: 'transcript', speakers: false, timestamps: false };
  const view = await setup({ resumes: [{
    id: 'saved-section-attempt', pageTitle: 'Original title', sectionName: 'Original section',
    startedAt: '2026-01-01T12:00:00Z', options, canResume: true,
  }] });
  await find(view.render(), 'DropdownMenuItem', 'OneNote').props.onClick();
  const dialog = nodes(view.render()).find(node => node.type === 'Dialog' && node.props.open);
  assert.ok(find(dialog, 'SelectItem', 'Create another section'));
  assert.equal(find(dialog, 'ExportContentOptions'), undefined);
  await find(dialog, 'Button', 'Resume export').props.onClick();
  const call = view.calls.find(call => call.kind === 'onenote');
  assert.equal(call.args[1], 'Original title');
  assert.equal(call.args[2], '## Transcript\n\nSaved words.');
  assert.deepEqual(call.args.slice(5), [options, 'saved-section-attempt', false]);
});

test('OneNote edits are reviewed before updating the saved section', async () => {
  const options = { content: 'summary', speakers: false, timestamps: false };
  const view = await setup({ resumes: [{
    id: 'saved', pageTitle: 'Original title', sectionName: 'Original section',
    startedAt: '2026-01-01T12:00:00Z', options, canResume: true,
  }] });
  await find(view.render(), 'DropdownMenuItem', 'OneNote').props.onClick();
  const select = nodes(view.render()).find(node => node.type === 'Select' && node.props.value === 'resume');
  select.props.onValueChange('update');
  await find(view.render(), 'Button', 'Review changes').props.onClick();
  assert.ok(!view.calls.some(call => call.kind === 'onenote'));
  const draft = find(view.render(), 'Textarea');
  assert.equal(draft.props.value, 'Edited notes');
  draft.props.onChange({ target: { value: 'Only these reviewed notes' } });
  await find(view.render(), 'Button', 'Update exported page').props.onClick();
  const { args } = view.calls.find(call => call.kind === 'onenote');
  assert.equal(args[2], 'Only these reviewed notes');
  assert.deepEqual(args.slice(5), [options, 'saved', true]);
});

test('offline export history shows results and offers safe available links', async () => {
  const view = await setup({ connected: false, history: [
    { destination: 'OneNote', status: 'succeeded', at: '2026-01-01T12:00:00Z', webUrl: 'https://www.onenote.com/page' },
    { entryKey: 'opaque-key', destination: 'Microsoft To Do', status: 'unknown_after_submit', at: null, webUrl: null },
  ] });
  find(view.render(), 'DropdownMenuItem', 'Export history').props.onClick();
  await flush();
  const dialog = nodes(view.render()).find(node => node.type === 'Dialog' && node.props.open);
  assert.match(text(dialog), /OneNote · Exported/);
  assert.match(text(dialog), /Microsoft To Do · Outcome unknown/);
  assert.equal(find(dialog, 'Button', 'Open').props['aria-label'], 'Open in OneNote');
  assert.equal(find(dialog, 'WebhookExportHistory').props.meetingId, 'meeting');
});

test('webhook export history displays a meeting-scoped outcome and refreshes on delivery', async () => {
  const harness = createHookHarness();
  let delivery = {
    id: 'delivery', event: 'summary.ready', startedAt: '2026-01-01T12:00:00Z',
    outcome: 'pending', attempts: 0, httpStatus: null, errorClass: null,
  };
  let refresh, stopped;
  const { WebhookExportHistory } = loadTsModule('src/components/MeetingDetails/WebhookExportHistory.tsx', {
    react: harness.react,
    'react/jsx-runtime': { jsx, jsxs: jsx },
    '@/components/ui/button': names('Button'),
    '@tauri-apps/api/core': { invoke: async (command, args) => {
      assert.equal(command, 'get_meeting_webhook_history');
      assert.equal(args.meetingId, 'meeting');
      return [delivery];
    } },
    '@tauri-apps/api/event': { listen: async (event, callback) => {
      assert.equal(event, 'webhook-updated');
      refresh = callback;
      return () => { stopped = true; };
    } },
  });
  const render = () => harness.render(() => WebhookExportHistory({ meetingId: 'meeting' }));
  assert.match(text(render()), /Loading webhook deliveries/);
  await flush();
  assert.match(text(render()), /Summary readyDelivery started/);
  delivery = { ...delivery, outcome: 'failed', attempts: 3, httpStatus: 503 };
  await refresh();
  assert.match(text(render()), /Delivery failed \(HTTP 503\)/);
  assert.match(text(render()), /3 attempts/);
  assert.equal(find(render(), 'Button'), undefined);
  harness.unmount();
  await flush();
  assert.equal(stopped, true);
});

test('export history requires an explicit finding before allowing another submission', async () => {
  const view = await setup({ history: [
    { entryKey: 'opaque-key', destination: 'Confluence', status: 'unknown_after_submit', at: null, webUrl: null, canResolve: true, canConfirmAbsence: true },
  ] });
  await find(view.render(), 'DropdownMenuItem', 'Export history').props.onClick();
  await flush();
  find(view.render(), 'Button', 'Resolve outcome').props.onClick();
  assert.equal(find(view.render(), 'Button', 'Save outcome').props.disabled, true);
  const select = nodes(view.render()).find(node => node.type === 'Select' && node.props.value === '');
  select.props.onValueChange('absent');
  assert.equal(find(view.render(), 'Button', 'Allow retry').props.disabled, false);
  find(view.render(), 'form').props.onSubmit({ preventDefault() {} });
  await flush();
  assert.equal(view.calls.length, 1);
  const [{ kind, args }] = view.calls;
  assert.equal(kind, 'reconcile');
  assert.deepEqual(args.slice(0, 3), ['meeting', 'opaque-key', null]);
  assert.equal(args[3].baseUrl, 'https://confluence.example.com');
  assert.equal(args[3].spaceKey, 'TEST');
});

test('export history can review a confirmed link using candidates from the recorded destination', async () => {
  const view = await setup({ history: [
    { entryKey: 'opaque-key', destination: 'Microsoft To Do', status: 'partial_failure', at: null, webUrl: null, canResolve: true, canConfirmAbsence: true },
  ], candidates: [{ id: 'chosen-id', title: 'Review numbers', createdAt: null, webUrl: null }] });
  await find(view.render(), 'DropdownMenuItem', 'Export history').props.onClick();
  await flush();
  find(view.render(), 'Button', 'Review link').props.onClick();
  let dialog = view.render();
  nodes(dialog).find(node => node.type === 'Select' && node.props.value === '').props.onValueChange('exists');
  view.render();
  await flush();
  dialog = view.render();
  assert.ok(find(dialog, 'SelectItem', 'Review numbers'));
  assert.equal(find(dialog, 'Input'), undefined);
  nodes(dialog).find(node => node.type === 'Select' && node.props.value === '').props.onValueChange('chosen-id');
  find(view.render(), 'form').props.onSubmit({ preventDefault() {} });
  await flush();
  assert.deepEqual(view.calls, [
    { kind: 'candidates', args: ['meeting', 'opaque-key'] },
    { kind: 'reconcile', args: ['meeting', 'opaque-key', 'chosen-id', null] },
  ]);
});

test('OneDrive recovery shows what a manually linked file will be used for', async () => {
  for (const [destination, title, uses] of [
    ['OneDrive Word document', 'Revised notes.docx', 'unfinished PDF conversion and Word sharing'],
    ['OneDrive PDF', 'Revised notes.pdf', 'PDF sharing'],
  ]) {
    const view = await setup({
      history: [{ entryKey: 'opaque-key', destination, status: 'succeeded', at: null, webUrl: null, canResolve: true, canConfirmAbsence: true }],
      candidates: [{ id: 'chosen-id', title, createdAt: null, webUrl: null }],
    });
    await find(view.render(), 'DropdownMenuItem', 'Export history').props.onClick();
    await flush();
    find(view.render(), 'Button', 'Review link').props.onClick();
    nodes(view.render()).find(node => node.type === 'Select' && node.props.value === '').props.onValueChange('exists');
    view.render();
    await flush();
    nodes(view.render()).find(node => node.type === 'Select' && node.props.value === '').props.onValueChange('chosen-id');
    const form = find(view.render(), 'form');
    assert.ok(text(form).includes(`A repeat export of this draft will use “${title}” for ${uses}, if requested.`));
    assert.equal(view.calls.filter(call => call.kind === 'reconcile').length, 0);
  }
});

test('unnamed Confluence history offers a manual recovery path', async () => {
  const view = await setup({ history: [
    { entryKey: 'opaque-key', destination: 'Confluence', status: 'unknown_after_submit', at: null, webUrl: null, canResolve: true, canConfirmAbsence: false },
  ] });
  await find(view.render(), 'DropdownMenuItem', 'Export history').props.onClick();
  await flush();
  find(view.render(), 'Button', 'Resolve outcome').props.onClick();
  const form = find(view.render(), 'form');
  assert.ok(text(form).includes('This export has no saved page title.'));
  assert.ok(text(form).includes('review a browser draft before publishing manually'));
  assert.ok(find(form, 'SelectItem', 'I found the exported item'));
  assert.equal(find(form, 'SelectItem', 'I confirmed the item is missing'), undefined);
});

const KEPT = 'Keep on this PC is on for this meeting, so nothing was sent. Turn it off on the meeting page to allow this.';

test('Keep on this PC disables every export that leaves the PC and names the reason', async () => {
  const configuration = { configured: true, destination: 'https://hooks.example.com', revision: 'example-revision', enabled: true };
  const view = await setup({ kept: true, webhook: configuration });
  const tree = view.render();
  const reason = nodes(tree).find(node => node.props?.id === 'export-kept-on-this-pc');
  assert.equal(text(reason), 'Keep on this PC is on for this meeting.');
  for (const label of ['OneNote', 'OneDrive DOCX/PDF', 'Planner action items', 'Microsoft To Do tasks', 'Confluence', 'Send to webhook', 'Follow-up email']) {
    const item = find(tree, 'DropdownMenuItem', label);
    assert.equal(item.props.disabled, true, label);
    assert.equal(item.props['aria-describedby'], 'export-kept-on-this-pc', label);
  }
  for (const label of ['Word document (.docx)', 'Markdown (.md)', 'Export history']) {
    assert.ok(!find(tree, 'DropdownMenuItem', label).props.disabled, label);
  }

  const open = await setup({ webhook: configuration });
  const openTree = open.render();
  assert.equal(nodes(openTree).find(node => node.props?.id === 'export-kept-on-this-pc'), undefined);
  for (const label of ['OneNote', 'Confluence', 'Send to webhook', 'Follow-up email']) {
    assert.ok(!find(openTree, 'DropdownMenuItem', label).props.disabled, label);
  }
});

test('Keep on this PC stops a browser-draft Confluence export opened before the switch changed', async () => {
  const view = await setup();
  find(view.render(), 'DropdownMenuItem', 'Confluence').props.onClick();
  // The switch turns on while the dialog is open.
  view.setKept(true);
  await find(view.render(), 'Button', 'Export to Confluence').props.onClick();
  assert.deepEqual(view.calls, []);
  assert.deepEqual(view.errors, [[KEPT]]);
});

test('a browser-draft Confluence export asks the core for the switch and stops when it is on or unreadable', async () => {
  const turnedOn = await setup({ coreKept: true });
  find(turnedOn.render(), 'DropdownMenuItem', 'Confluence').props.onClick();
  await find(turnedOn.render(), 'Button', 'Export to Confluence').props.onClick();
  assert.deepEqual(turnedOn.calls.map(call => call.kind), ['get_meeting_local_only']);
  assert.deepEqual(turnedOn.errors, [[KEPT]]);

  const unreadable = await setup({ switchFailure: 'Could not read whether this meeting is kept on this PC.' });
  find(unreadable.render(), 'DropdownMenuItem', 'Confluence').props.onClick();
  await find(unreadable.render(), 'Button', 'Export to Confluence').props.onClick();
  assert.deepEqual(unreadable.calls.map(call => call.kind), ['get_meeting_local_only']);
  assert.deepEqual(unreadable.errors, [['Could not read whether this meeting is kept on this PC.']]);
});

test('a Keep on this PC refusal is shown unchanged and no fallback draft is copied', async () => {
  const view = await setup({ rest: true, restFailure: KEPT });
  find(view.render(), 'DropdownMenuItem', 'Confluence').props.onClick();
  await find(view.render(), 'Button', 'Export to Confluence').props.onClick();
  assert.deepEqual(view.calls.map(call => call.kind), ['get_meeting_local_only', 'get_meeting_export_header', 'confluence']);
  assert.deepEqual(view.errors, [[KEPT]]);
});
