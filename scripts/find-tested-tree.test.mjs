import assert from 'node:assert/strict';
import test from 'node:test';
import findTestedTree from './find-tested-tree.cjs';

const commit = 'a'.repeat(40);
const head = 'b'.repeat(40);
const url = 'https://github.example/runs/9';

function fixture() {
  return {
    pulls: [{
      merged_at: '2026-01-01T00:00:00Z',
      merge_commit_sha: commit,
      base: { ref: 'main', repo: { full_name: 'o/r' } },
      head: { sha: head, repo: { full_name: 'o/r' } },
    }],
    trees: { [commit]: 'c'.repeat(40), [head]: 'c'.repeat(40) },
    runs: [{
      id: 9, html_url: url, path: '.github/workflows/native-library-tests.yml', event: 'pull_request',
      head_sha: head, head_repository: { full_name: 'o/r' }, status: 'completed', conclusion: 'success',
    }],
    jobs: [{
      name: 'Native library tests', conclusion: 'success',
      steps: [{ name: 'Run the native library tests', conclusion: 'success' }],
    }, {
      name: 'Local summary helper tests', conclusion: 'success',
      steps: [{ name: 'Run helper tests from source', conclusion: 'success' }],
    }],
  };
}

function find(data, sha = commit) {
  const github = {
    rest: {
      repos: { listPullRequestsAssociatedWithCommit: async () => ({ data: data.pulls }) },
      git: { getCommit: async ({ commit_sha }) => ({ data: { tree: { sha: data.trees[commit_sha] } } }) },
      actions: {
        listWorkflowRuns: async request => {
          assert.equal(request.head_sha, head);
          assert.equal(request.event, data.pulls[0].head.ref?.startsWith('release/') ? 'push' : 'pull_request');
          assert.equal(request.status, undefined, 'a newer failed run must stay visible');
          return { data: { total_count: data.total ?? data.runs.length, workflow_runs: data.runs } };
        },
        listJobsForWorkflowRun: 'jobs',
      },
    },
    paginate: async (_endpoint, request) => {
      assert.equal(request.run_id, 9);
      return data.jobs;
    },
  };
  return findTestedTree({ github, owner: 'o', repo: 'r', commit: sha });
}

test('returns the pull request run that passed the identical tree', async () => {
  assert.equal(await find(fixture()), url);
});

test('release merges reuse only the exact successful branch push and executed tests', async () => {
  const data = fixture();
  data.pulls[0].head.ref = 'release/1.2.3-preview.1';
  const run = data.runs[0];
  assert.equal(await find(data), '');
  run.event = 'push';
  run.head_branch = 'main';
  assert.equal(await find(data), '');
  run.head_branch = data.pulls[0].head.ref;
  assert.equal(await find(data), url);
  data.runs.push({ ...run, id: 8, conclusion: 'failure' });
  assert.equal(await find(data), '');
  data.runs.pop();
  data.jobs[0].steps[0].conclusion = 'skipped';
  assert.equal(await find(data), '');
});

test('returns nothing when the evidence is missing or different', async () => {
  const cases = {
    'direct push': d => { d.pulls = []; },
    'ambiguous pull request': d => { d.pulls.push(d.pulls[0]); },
    'not merged': d => { d.pulls[0].merged_at = null; },
    'other merge commit': d => { d.pulls[0].merge_commit_sha = head; },
    'other base branch': d => { d.pulls[0].base.ref = 'next'; },
    'fork': d => { d.pulls[0].head.repo.full_name = 'x/r'; },
    'deleted fork': d => { d.pulls[0].head.repo = null; },
    'other tree': d => { d.trees[head] = 'd'.repeat(40); },
    'unknown trees': d => { d.trees = {}; },
    'no run': d => { d.runs = []; },
    'other workflow': d => { d.runs[0].path = '.github/workflows/other.yml'; },
    'failed run': d => { d.runs[0].conclusion = 'failure'; },
    'unfinished run': d => { d.runs[0].status = 'in_progress'; },
    'failed run of another pull request on the same commit': d => { d.runs.push({ ...d.runs[0], id: 8, conclusion: 'failure' }); },
    'truncated run list': d => { d.total = 2; },
    'skipped job': d => { d.jobs[0].conclusion = 'skipped'; },
    'skipped test step': d => { d.jobs[0].steps[0].conclusion = 'skipped'; },
    'missing helper job': d => { d.jobs.pop(); },
    'skipped helper tests': d => { d.jobs[1].steps[0].conclusion = 'skipped'; },
    'failed helper job': d => { d.jobs[1].conclusion = 'failure'; },
    'no jobs': d => { d.jobs = []; },
  };
  for (const [name, change] of Object.entries(cases)) {
    const data = fixture();
    change(data);
    assert.equal(await find(data), '', name);
  }
  assert.equal(await find(fixture(), 'main'), '');
});
