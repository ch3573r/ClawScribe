import assert from 'node:assert/strict';
import test from 'node:test';
import { createHookHarness, deferred, flush } from './hook-harness.mjs';
import { loadTsModule } from './load-ts-module.mjs';

test('explicit consent failure retains the connected account and shows the admin message', async () => {
  const hooks = createHookHarness();
  let complete;
  const partial = { state: 'connected', userDisplayName: 'Test User', userEmail: null,
    missingScopes: ['Tasks.ReadWrite'], unavailableExports: ['Planner and Microsoft To Do export'], sessionOnly: false };
  let requests = 0;
  const { useMicrosoftExport } = loadTsModule('src/hooks/useMicrosoftExport.ts', {
    react: hooks.react,
    '@tauri-apps/api/event': { listen: async (_, callback) => { complete = callback; return () => {}; }, emit: async () => {} },
    '@/services/microsoftExportService': { microsoftExportService: {
      requestMissingPermissions: async () => { requests++; },
      connectionStatus: async () => partial,
    }, isOneNoteLargeLibraryError: () => false },
    '@/lib/meetingCalendar': { clearMicrosoftCalendarLinks: () => {} },
  });
  const render = () => hooks.render(useMicrosoftExport);
  render();
  await flush();
  await render().refreshStatus();
  await render().requestMissingPermissions();
  assert.equal(requests, 1);
  assert.equal(render().connection.state, 'connected');
  complete({ payload: { state: 'connected', error: 'Ask your administrator to approve: Tasks.ReadWrite' } });
  await flush();
  assert.equal(render().connection.state, 'connected');
  assert.equal(render().error, 'Ask your administrator to approve: Tasks.ReadWrite');
  assert.deepEqual(render().connection.missingScopes, ['Tasks.ReadWrite']);
});

test('Microsoft cancellation calls the backend and refreshes disconnected state', async () => {
  const hooks = createHookHarness();
  const calls = [];
  const { useMicrosoftExport } = loadTsModule('src/hooks/useMicrosoftExport.ts', {
    react: hooks.react,
    '@tauri-apps/api/event': { listen: async () => () => {}, emit: async () => {} },
    '@/services/microsoftExportService': { microsoftExportService: {
      signIn: async () => { calls.push('signIn'); },
      cancelSignIn: async () => { calls.push('cancel'); },
      connectionStatus: async () => ({ state: 'not_connected', userDisplayName: null, userEmail: null }),
    }, isOneNoteLargeLibraryError: () => false },
    '@/lib/meetingCalendar': { clearMicrosoftCalendarLinks: () => {} },
  });
  const render = () => hooks.render(useMicrosoftExport);
  await render().signIn();
  assert.equal(render().signingIn, true);
  await render().cancelSignIn();
  assert.deepEqual(calls, ['signIn', 'cancel']);
  assert.equal(render().signingIn, false);
  assert.equal(render().connection.state, 'not_connected');
  hooks.unmount();
});

test('unmounting before microsoft-auth-complete listen resolves cleans up immediately and ignores late events', async () => {
  const hooks = createHookHarness();
  const listenPending = deferred();
  let capturedCallback;
  let unlistened = 0;
  let statusCalls = 0;
  const { useMicrosoftExport } = loadTsModule('src/hooks/useMicrosoftExport.ts', {
    react: hooks.react,
    '@tauri-apps/api/event': {
      listen: (_event, callback) => {
        capturedCallback = callback;
        return listenPending.promise;
      },
      emit: async () => {},
    },
    '@/services/microsoftExportService': {
      microsoftExportService: {
        connectionStatus: async () => {
          statusCalls++;
          return { state: 'not_connected', userDisplayName: null, userEmail: null };
        },
      },
      isOneNoteLargeLibraryError: () => false,
    },
    '@/lib/meetingCalendar': { clearMicrosoftCalendarLinks: () => {} },
  });
  hooks.render(useMicrosoftExport);
  await flush();
  assert.equal(statusCalls, 1);

  // Unmount before listen() resolves.
  hooks.unmount();
  listenPending.resolve(() => { unlistened++; });
  await flush();
  assert.equal(unlistened, 1, 'late-resolving listen must be unlistened immediately after unmount');

  // Even if an event fires after disposal, it must not trigger status refreshes.
  capturedCallback?.({ payload: { state: 'connected', userDisplayName: 'Late User' } });
  await flush();
  assert.equal(statusCalls, 1);
});

test('out-of-order Planner bucket and discovery fetches never overwrite newer state', async () => {
  const hooks = createHookHarness();
  const planABuckets = deferred();
  const planBBuckets = deferred();
  const status1 = deferred();
  const status2 = deferred();
  const notebooks1 = deferred();
  const notebooks2 = deferred();
  const plans1 = deferred();
  const plans2 = deferred();
  const todo1 = deferred();
  const todo2 = deferred();
  let statusCount = 0;
  let notebookCount = 0;
  let planCount = 0;
  let todoCount = 0;

  const { useMicrosoftExport } = loadTsModule('src/hooks/useMicrosoftExport.ts', {
    react: hooks.react,
    '@tauri-apps/api/event': { listen: async () => () => {}, emit: async () => {} },
    '@/services/microsoftExportService': {
      microsoftExportService: {
        connectionStatus: () => {
          statusCount++;
          if (statusCount === 1) return Promise.resolve({ state: 'connected', userDisplayName: 'Initial', userEmail: null });
          return statusCount === 2 ? status1.promise : status2.promise;
        },
        listBuckets: (planId) => (planId === 'plan-a' ? planABuckets.promise : planBBuckets.promise),
        listNotebooks: () => (++notebookCount === 1 ? notebooks1.promise : notebooks2.promise),
        listPlans: () => (++planCount === 1 ? plans1.promise : plans2.promise),
        listToDoLists: () => (++todoCount === 1 ? todo1.promise : todo2.promise),
      },
      isOneNoteLargeLibraryError: () => false,
    },
    '@/lib/meetingCalendar': { clearMicrosoftCalendarLinks: () => {} },
  });

  const render = () => hooks.render(useMicrosoftExport);
  render();
  await flush();

  // Fast Planner plan switch: plan-a starts first, plan-b starts second and finishes first.
  const reqA = render().loadBuckets('plan-a');
  const reqB = render().loadBuckets('plan-b');
  planBBuckets.resolve([{ id: 'b-new', name: 'Plan B Bucket' }]);
  await reqB;
  assert.deepEqual(render().buckets, [{ id: 'b-new', name: 'Plan B Bucket' }]);
  assert.equal(render().loadingBuckets, false);

  // Stale plan-a rejects (or resolves) later and must not overwrite plan-b or set an error.
  planABuckets.reject(new Error('Stale plan-a error'));
  await reqA;
  assert.deepEqual(render().buckets, [{ id: 'b-new', name: 'Plan B Bucket' }]);
  assert.equal(render().error, null);

  // Out-of-order status, notebooks, plans, and todoLists.
  const s1 = render().refreshStatus();
  const s2 = render().refreshStatus();
  status2.resolve({ state: 'connected', userDisplayName: 'Newer User', userEmail: 'new@example.com' });
  await s2;
  status1.resolve({ state: 'not_connected', userDisplayName: null, userEmail: null });
  await s1;
  assert.equal(render().connection.userDisplayName, 'Newer User');

  const n1 = render().loadNotebooks();
  const n2 = render().loadNotebooks();
  notebooks2.resolve([{ id: 'nb-2', displayName: 'Second Notebook' }]);
  await n2;
  notebooks1.resolve([{ id: 'nb-1', displayName: 'First Notebook' }]);
  await n1;
  assert.deepEqual(render().notebooks, [{ id: 'nb-2', displayName: 'Second Notebook' }]);

  const p1 = render().loadPlans();
  const p2 = render().loadPlans();
  plans2.resolve([{ id: 'pl-2', title: 'Second Plan' }]);
  await p2;
  plans1.resolve([{ id: 'pl-1', title: 'First Plan' }]);
  await p1;
  assert.deepEqual(render().plans, [{ id: 'pl-2', title: 'Second Plan' }]);

  const t1 = render().loadToDoLists();
  const t2 = render().loadToDoLists();
  todo2.resolve([{ id: 'td-2', displayName: 'Second List' }]);
  await t2;
  todo1.resolve([{ id: 'td-1', displayName: 'First List' }]);
  await t1;
  assert.deepEqual(render().todoLists, [{ id: 'td-2', displayName: 'Second List' }]);

  hooks.unmount();
});
