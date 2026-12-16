import assert from 'node:assert/strict';
import test from 'node:test';
import { createHookHarness, deferred, flush } from './hook-harness.mjs';
import { loadTsModule } from './load-ts-module.mjs';

const plain = value => JSON.parse(JSON.stringify(value));
const signIn = {
  provider: 'codex', model: 'synthetic-model', endpoint: null, external: true, unencrypted: false,
  fingerprint: 'reviewed', approved: true, account: 'person@example.invalid (plus)', approvedAccount: 'person@example.invalid (plus)',
};
const SIGNED_OUT = 'Automatic notes are paused: Codex is signed out. Sign in to the account you approved, then check it in Settings.';
const ANTIGRAVITY = 'Automatic notes are unavailable with Antigravity because its CLI does not report which Google account is signed in. Generate notes from the saved meeting.';

test('the review names provider, model and account for a sign-in provider', () => {
  const review = loadTsModule('src/components/settings/summary-destination-review.ts');
  assert.deepEqual(plain(review.destinationReviewRows(signIn)), [
    { label: 'Provider', value: 'Codex' },
    { label: 'Model', value: 'synthetic-model' },
    { label: 'Account', value: 'person@example.invalid (plus)' },
  ]);
  // Not yet approved: the account is shown once.
  assert.deepEqual(plain(review.destinationReviewRows({ ...signIn, approved: false, approvedAccount: null })).at(-1),
    { label: 'Account', value: 'person@example.invalid (plus)' });
  // An endpoint provider shows its address instead.
  assert.deepEqual(plain(review.destinationReviewRows({
    ...signIn, provider: 'custom-openai', account: null, approvedAccount: null, endpoint: 'https://models.example.com/v1',
  })).at(-1), { label: 'Address', value: 'https://models.example.com/v1' });
});

test('a changed account shows both accounts and says automatic notes are paused', () => {
  const review = loadTsModule('src/components/settings/summary-destination-review.ts');
  const changed = { ...signIn, provider: 'claude-code', approved: false, account: 'other@example.invalid' };
  assert.equal(review.accountChanged(changed), true);
  assert.equal(review.accountChanged(signIn), false);
  assert.equal(review.accountChanged({ ...changed, approvedAccount: null }), false);
  assert.deepEqual(plain(review.destinationReviewRows(changed)).slice(2), [
    { label: 'Approved', value: 'person@example.invalid (plus)' },
    { label: 'Signed in now', value: 'other@example.invalid' },
  ]);
  assert.equal(review.automaticNotesDescription({ destination: changed, error: null, isAutoSummary: true }),
    'Approved: person@example.invalid (plus). Signed in now: other@example.invalid. Automatic notes are paused until you approve the new account.');
});

test('the Settings description covers loading, core errors, review and the approved account', () => {
  const review = loadTsModule('src/components/settings/summary-destination-review.ts');
  const describe = (destination, error = null, isAutoSummary = true) => review.automaticNotesDescription({ destination, error, isAutoSummary });
  assert.equal(describe(null), 'Checking the summary provider…');
  // Fixed texts from the core are shown as they are.
  assert.equal(describe(null, SIGNED_OUT), SIGNED_OUT);
  assert.equal(describe(null, ANTIGRAVITY), ANTIGRAVITY);
  assert.equal(describe({ ...signIn, approved: false, approvedAccount: null }), 'Review what ClawScribe sends before automatic notes can run.');
  assert.equal(describe(signIn), 'Generates notes with Codex after a recording is saved. Signed in as person@example.invalid (plus).');
  assert.equal(describe(signIn, null, false), 'Generate notes with your selected summary provider after a recording is saved.');
});

test('the import dialog names the signed-in account instead of a missing address', () => {
  const review = loadTsModule('src/components/settings/summary-destination-review.ts');
  const text = review.importSummaryDescription(signIn);
  assert.match(text, /^Sends the transcripts and notes context to Codex, signed in as person@example\.invalid \(plus\)\./);
  assert.ok(!text.includes('null'));
  assert.match(review.importSummaryDescription({ ...signIn, approved: false, account: 'other@example.invalid' }),
    /This is not the account approved for automatic notes\.$/);
  assert.match(review.importSummaryDescription({ ...signIn, account: null, approvedAccount: null, endpoint: 'https://models.example.com/v1', provider: 'openai' }),
    /to OpenAI \(https:\/\/models\.example\.com\/v1\)\./);
  assert.equal(review.importSummaryDescription({ ...signIn, external: false, provider: 'builtin-ai', account: null }),
    'Generates summaries locally with Built-in AI.');
});

test('the destination hook reports loading while the provider reads its account, then the core error', async () => {
  const hooks = createHookHarness();
  const answer = deferred();
  const { useSummaryDestination } = loadTsModule('src/hooks/useSummaryDestination.ts', {
    react: hooks.react,
    '@tauri-apps/api/core': { invoke: () => answer.promise },
    '@tauri-apps/api/event': { listen: async () => () => {} },
  });
  const config = { provider: 'codex', model: 'synthetic-model' };
  const render = () => hooks.render(() => useSummaryDestination(true, config));
  render();
  assert.equal(render().loading, true);
  answer.reject(SIGNED_OUT);
  await flush();
  const settled = render();
  assert.equal(settled.loading, false);
  assert.equal(settled.error, SIGNED_OUT);
  assert.equal(settled.destination, null);
  hooks.unmount();
});
