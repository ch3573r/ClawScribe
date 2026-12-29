import test from 'node:test';
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import { workflowPolicyErrors } from './verify-workflow-policy.mjs';
const manual = "${{ github.event_name == 'workflow_dispatch' && inputs.knowledge && inputs['answer-acceptance'] && vars.CLAWSCRIBE_LOCAL_QA == 'true' }}";
const workflow = readFileSync('.github/workflows/summary-chunking-tests.yml', 'utf8').replace(/\r\n/g, '\n');

test('summary and knowledge regression workflows run only on manual dispatch', () => {
  assert.match(workflow, /^on:\n  workflow_dispatch:\n/m);
  assert.doesNotMatch(workflow, /^  (?:pull_request|push):/m);
  assert.match(workflow, /jobs:\n  chunking:\n    runs-on:/);
  assert.doesNotMatch(workflow, /inspect-runner-storage|prune-debug-build/);
  assert.ok(workflow.includes('if: ${{ inputs.knowledge && inputs.acceptance && !inputs[\'answer-acceptance\'] }}'));
  assert.ok(workflow.includes('if: ${{ inputs.knowledge && !inputs[\'answer-acceptance\'] }}'));
  assert.deepEqual(workflowPolicyErrors('manual-qa', workflow), []);
});

test('exact manual QA condition excludes all pull requests before scheduling', () => {
  const withPullRequests = workflow.replace('on:\n', 'on:\n  pull_request:\n');
  const qaErrors = source => workflowPolicyErrors('manual-qa', source).filter(error => error.includes('(answer-qa)'));
  assert.ok(workflow.includes(`  answer-qa:\n    if: ${manual}`));
  assert.ok(qaErrors(withPullRequests).some(error => error.includes('manual provider QA')));
  for (const unsafe of [
    manual.replace("== 'workflow_dispatch'", "!= 'push'"),
    manual.replace(' && inputs.knowledge', ' || inputs.knowledge'),
  ]) {
    assert.ok(qaErrors(withPullRequests.replace(manual, unsafe)).some(error => error.includes('exclude forks')));
  }
});

test('hosted knowledge validation prepares all required external binaries and the web export', () => {
  const preparation = workflow.slice(workflow.indexOf('Prepare embedded assets'), workflow.indexOf('Run knowledge validation'));
  assert.match(preparation, /cargo build -p llama-helper/);
  assert.match(preparation, /Copy-Item .*binaries\/llama-helper-x86_64-pc-windows-msvc.exe/);
  assert.doesNotMatch(preparation, /stage-codex-runtime\.ps1/);
  assert.match(preparation, /pnpm --dir frontend install --frozen-lockfile/);
  assert.match(preparation, /pnpm --dir frontend run build/);
});
