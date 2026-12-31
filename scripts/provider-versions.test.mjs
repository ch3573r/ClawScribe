import assert from 'node:assert/strict';
import test from 'node:test';
import { review } from './provider-versions.mjs';

test('reads all current pins and compares vendor releases numerically', async () => {
  const fixture = async url => url.includes('claude.ai') ? new Response('2.1.9\n') : Response.json({ version: '999.0.0' });
  const result = await review(fixture);
  assert.deepEqual(result.map(row => row.status), ['Review update', 'Current', 'Review update']);
  const equal = await review(async url => {
    const index = url.includes('npmjs') ? 0 : url.includes('claude.ai') ? 1 : 2;
    const version = result[index].pinned;
    return index === 1 ? new Response(version) : Response.json({ version });
  });
  assert.ok(equal.every(row => row.status === 'Current'));
});

test('rejects unexpected vendor data and keeps independent lookup failures isolated', async () => {
  const rows = await review(async url => {
    if (url.includes('npmjs')) throw new Error('offline');
    if (url.includes('claude.ai')) return new Response('1.2.3\n::warning::untrusted');
    return Response.json({ version: '1.0.0' });
  });
  assert.deepEqual(rows.map(row => row.status), ['Check failed', 'Check failed', 'Current']);
  assert.ok(!JSON.stringify(rows).includes('untrusted'));
});
