// Finds the native run that already passed on the exact
// source tree of a merge commit on main. Used by the native test workflow and by
// the release build. Every doubt returns '' so that the caller runs the suite.
const SHA = /^[0-9a-f]{40}$/;
const WORKFLOW = 'native-library-tests.yml';

module.exports = async function findTestedTree({ github, owner, repo, commit }) {
  if (!SHA.test(commit)) return '';
  const repository = `${owner}/${repo}`;

  // The merge itself is the evidence, never a branch name or a commit message.
  const { data: pulls } = await github.rest.repos.listPullRequestsAssociatedWithCommit({
    owner, repo, commit_sha: commit,
  });
  if (pulls.length !== 1) return '';
  const [pull] = pulls;
  const head = pull.head.sha;
  if (!pull.merged_at || pull.merge_commit_sha !== commit || pull.base.ref !== 'main'
      || pull.base.repo.full_name !== repository || pull.head.repo?.full_name !== repository
      || !SHA.test(head)) return '';

  // Pull request runs check out the head commit, so its tree is the tested one.
  const trees = await Promise.all([commit, head].map(async commit_sha =>
    (await github.rest.git.getCommit({ owner, repo, commit_sha })).data.tree.sha));
  if (!SHA.test(trees[0]) || trees[0] !== trees[1]) return '';

  // Release branches test the push and skip the duplicate PR event. Never
  // infer success from the branch name. Verify the exact push and its job.
  const release = pull.head.ref?.startsWith('release/');
  const event = release ? 'push' : 'pull_request';
  const { data } = await github.rest.actions.listWorkflowRuns({
    owner, repo, workflow_id: WORKFLOW, event, head_sha: head, per_page: 100,
  });
  const runs = data.workflow_runs;
  if (!runs.length || data.total_count !== runs.length
      || !runs.every(run => run.path === `.github/workflows/${WORKFLOW}` && run.event === event
        && (!release || run.head_branch === pull.head.ref)
        && run.head_sha === head && run.head_repository?.full_name === repository
        && run.status === 'completed' && run.conclusion === 'success')) return '';
  const [run] = runs;

  // A successful run can have skipped the suite, so the test step must have passed.
  const jobs = await github.paginate(github.rest.actions.listJobsForWorkflowRun, {
    owner, repo, run_id: run.id, filter: 'latest', per_page: 100,
  });
  const job = jobs.find(({ name }) => name === 'Native library tests');
  const step = job?.steps?.find(({ name }) => name === 'Run the native library tests');
  return job?.conclusion === 'success' && step?.conclusion === 'success'
    && helperTestsPassed(jobs) ? run.html_url : '';
};

// A skipped job can still yield a successful workflow conclusion.
function helperTestsPassed(jobs) {
  const helper = jobs.find(job => job.name === 'Local summary helper tests');
  return helper?.conclusion === 'success' && helper.steps?.some(step =>
    step.name === 'Run helper tests from source' && step.conclusion === 'success');
}
module.exports.helperTestsPassed = helperTestsPassed;
