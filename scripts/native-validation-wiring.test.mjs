// Static checks that keep the native validation wiring from regressing:
// the PR/main native test workflow, the packaged-binary acceptance step in the
// release workflow, and the isolation guarantees of the headless self-test.
// They read source text only; native execution happens on the designated runner.
import assert from 'node:assert/strict';
import { readFileSync } from 'node:fs';
import path from 'node:path';
import test from 'node:test';
import { fileURLToPath } from 'node:url';
import { trustedPullRequestCondition, workflowPolicyErrors } from './verify-workflow-policy.mjs';
import hasNativeChanges from './native-paths.cjs';
import findTestedTree from './find-tested-tree.cjs';

const root = path.resolve(path.dirname(fileURLToPath(import.meta.url)), '..');
const read = relative => readFileSync(path.join(root, relative), 'utf8').replace(/\r\n/g, '\n');

const nativeWorkflow = read('.github/workflows/native-library-tests.yml');
const releaseWorkflow = read('.github/workflows/clawscribe-windows-release.yml');
const nativeScript = read('frontend/scripts/test-windows-native.ps1');
const acceptanceScript = read('frontend/scripts/test-packaged-acceptance.ps1');
const toolchainScript = read('frontend/scripts/ensure-native-toolchain.ps1');
const cacheScript = read('frontend/scripts/limit-native-test-cache.ps1');
const buildScript = read('frontend/scripts/build-windows-release.ps1');
const selfTest = read('frontend/src-tauri/src/self_test.rs');
// Production code only: everything before the unit-test module.
const selfTestProduction = selfTest
  .slice(0, selfTest.indexOf('#[cfg(test)]\nmod tests'))
  .split('\n')
  .filter(line => !line.trim().startsWith('//'))
  .join('\n');

test('release publication preserves numeric updater filenames and verifies signed assets first', () => {
  assert.ok(releaseWorkflow.includes('$nsisName = "ClawScribe_${manifestVersion}_x64-setup.exe"'));
  assert.ok(releaseWorkflow.includes('bundle/nsis/ClawScribe_${{ env.CLAWSCRIBE_INSTALLER_VERSION }}_x64-setup.exe'));
  assert.ok(!releaseWorkflow.includes('$nsisName = $nsisName.Replace($installerVersion, $sourceVersion)'));
  const verification = releaseWorkflow.indexOf('- name: Verify updater compatibility and signed release assets');
  assert.ok(verification > releaseWorkflow.indexOf('- name: Generate updater manifest (latest.json)'));
  assert.ok(verification < releaseWorkflow.indexOf('- name: Publish GitHub Release'));
  assert.match(releaseWorkflow.slice(verification), /node scripts\/verify-release-assets\.mjs --dir/);
});

test('native library tests run for trusted pull requests and main pushes on the hosted runner', () => {
  assert.deepEqual(workflowPolicyErrors('native-library-tests.yml', nativeWorkflow), []);
  assert.match(nativeWorkflow, /^on:\n  pull_request:\n/m);
  assert.match(nativeWorkflow, /^  push:\n    branches:\n      - main\n/m);
  const nativePrCondition = trustedPullRequestCondition.replace(
    'author_association)) }}', "author_association) && !startsWith(github.head_ref, 'release/')) }}",
  );
  assert.ok(nativeWorkflow.includes(`if: ${nativePrCondition}`));
  assert.ok(!nativeWorkflow.includes('pull_request_target'));
  assert.match(stepBlock(nativeWorkflow, 'Checkout repository'), /ref: \$\{\{ inputs\['build-ref'\] \|\| github\.event\.pull_request\.head\.sha \|\| github\.sha \}\}/);
  assert.match(stepBlock(nativeWorkflow, 'Run the native library tests'), /build-windows-release\.ps1 -Feature windows-gpu -CheckOnly -NativeOnly/);
  assert.ok(stepBlock(nativeWorkflow, 'Generate native test summary').includes('$(git rev-parse HEAD)'));
  assert.match(nativeWorkflow, /limit-native-test-cache\.ps1\n/);
  assert.match(nativeWorkflow, /limit-native-test-cache\.ps1 -NoFailOnLowSpace/);
  const cleanup = nativeWorkflow.slice(nativeWorkflow.indexOf('- name: Trim stale test executables'), nativeWorkflow.indexOf('- name: Generate native test summary'));
  assert.match(cleanup, /steps\.verify_runner\.outcome == 'success'/);
  assert.match(cleanup, /steps\.checkout\.outcome == 'success'/);
  // Dispatch needs an immutable reviewed commit, like the other manual validation.
  assert.match(nativeWorkflow, /\^\[0-9a-f\]\{40\}\$/);
});

test('release pushes start native tests alongside packaging and reuse results only after the build', () => {
  const push = nativeWorkflow.split('\n  push:\n')[1].split('\n  workflow_dispatch:')[0];
  assert.match(push, /branches:\n      - main\n      - 'release\/\*\*'/);
  assert.doesNotMatch(push, /paths/);
  const build = releaseWorkflow.indexOf('- name: Build release installers');
  const lookup = releaseWorkflow.indexOf('- name: Find passing native library tests for the build commit');
  const fallback = releaseWorkflow.indexOf('- name: Run native summary and resource regression tests');
  assert.ok(build >= 0 && build < lookup && lookup < fallback);
  assert.ok(!releaseWorkflow.slice(0, lookup).includes('steps.native_tests.outputs'));
});

test('only packaging-specific PowerShell scripts are excluded from standalone native builds', () => {
  const scriptChecks = read('.github/workflows/windows-script-validation.yml');
  const groups = [...nativeWorkflow.matchAll(/^    paths:\n((?:      - .*\n)+)/gm)];
  assert.equal(groups.length, 1);
  const filters = [...groups[0][1].matchAll(/- '([^']+)'/g)].map(match => match[1]);
  assert.deepEqual(filters, hasNativeChanges.paths);
  assert.ok(filters.includes('Cargo.lock') && filters.includes('frontend/src-tauri/**'));
  assert.equal(hasNativeChanges(undefined, 'a'.repeat(40)), true);
  assert.equal(hasNativeChanges('0'.repeat(40), '0'.repeat(40)), true);
  for (const [, paths] of groups) {
    const scripts = paths.indexOf("'frontend/scripts/*.ps1'");
    assert.ok(scripts >= 0);
    const excluded = [...paths.matchAll(/- '!([^']+)'/g)];
    assert.deepEqual(excluded.map(match => match[1]), [
      'frontend/scripts/prepare-release-resources.ps1',
      'frontend/scripts/test-packaged-acceptance.ps1',
    ]);
    for (const match of excluded) {
      assert.ok(match.index > scripts);
      assert.ok(scriptChecks.includes("'" + match[1] + "'"));
    }
  }
});

test('the Windows reader checks the actual encoder archive before the helper build', () => {
  const action = read('.github/actions/build-encoder/action.yml');
  const compile = action.indexOf('bash frontend/scripts/build-encoder.sh');
  const verify = action.indexOf('read-encoder-hash.ps1 -SourcePackage ./licenses/encoder-source.tar');
  assert.ok(compile >= 0 && verify > compile && action.indexOf('Get-FileHash') > verify);
  const encoder = releaseWorkflow.indexOf('uses: ./.github/actions/build-encoder');
  assert.ok(encoder >= 0 && encoder < releaseWorkflow.indexOf('- name: Build llama-helper sidecar'));
});

test('the native-only preflight is reachable only with -CheckOnly and reuses the required groups', () => {
  const build = read('frontend/scripts/build-windows-release.ps1');
  assert.match(build, /\[switch\]\$NativeOnly/);
  assert.match(build, /if \(\$NativeOnly -and -not \$CheckOnly\) \{\n    throw/);
  assert.match(build, /if \(-not \$NativeOnly\) \{\n        pnpm exec tsc --noEmit/);
  assert.match(build, /test-windows-native\.ps1/);
  assert.match(read('frontend/scripts/test-windows-native.ps1'), /self_test::tests::/);
});

test('normal validation builds and lints the frontend and runs the unfiltered native library suite', () => {
  const validation = read('.github/workflows/pr-main-check.yml');
  assert.match(validation, /- name: Lint frontend\n +working-directory: frontend\n +run: pnpm run lint/);
  assert.match(validation, /- name: Build frontend\n +if: .*github.event_name != 'workflow_dispatch'/);
  assert.match(nativeScript, /& \$testExecutable --test-threads=1\n/);
});

test('the app library uses the built-in test profile and keeps the release sidecar test', () => {
  const compile = nativeScript.split('\n').find(line => line.includes('--lib --no-run'));
  assert.match(compile, /& cargo test --locked --manifest-path \$manifest @featureArgs --lib --no-run --message-format=json-render-diagnostics$/);
  assert.doesNotMatch(compile, /--release|--profile/);
  assert.match(nativeScript, /cargo test -p llama-helper --release --locked/);
  for (const [variable, value] of [
    ['CARGO_INCREMENTAL', '0'],
    ['CARGO_PROFILE_TEST_DEBUG', 'line-tables-only'],
    ['CARGO_PROFILE_DEV_DEBUG', 'line-tables-only'],
  ]) {
    const saved = new RegExp(`^\\s*\\$(\\w+) = \\$env:${variable}$`, 'm').exec(nativeScript);
    assert.ok(saved && nativeScript.includes(`$env:${variable} = "${value}"`), variable);
    assert.ok(nativeScript.includes(`$env:${variable} = $${saved[1]}`), variable);
  }
});

test('native test timings cover compilation, the suite and the FFmpeg fixture', () => {
  assert.match(nativeScript, /\[System\.Diagnostics\.Stopwatch\]::StartNew\(\)/);
  for (const phase of ['compile', 'run', 'fixture']) {
    assert.match(nativeScript, new RegExp(`Write-NativeTestTiming "native_test_${phase}_seconds"`));
  }
  assert.match(nativeScript, /Write-Host \$line/);
  // The timings are written from finally blocks, so a failed summary write
  // may only warn; it must not replace the build or test error.
  assert.match(nativeScript, /if \(\$env:GITHUB_STEP_SUMMARY\) \{[^}]*try \{\n\s+"- \$line" \| Out-File .*\$env:GITHUB_STEP_SUMMARY .* -Append\n\s+\} catch \{\n\s+Write-Warning/);
});

test('the MAI measurement runs optimized code, not the unoptimized test build', () => {
  const measurement = nativeScript.slice(nativeScript.indexOf('if ($env:CLAWSCRIBE_MEASURE_MAI -eq "true")'));
  assert.match(measurement, /& cargo test --release --locked --manifest-path \$manifest @featureArgs --lib --no-run /);
  assert.match(measurement, /\$measureExecutable = Resolve-LibraryTestExecutable \$releaseOutput \$metadata\.target_directory/);
  assert.match(measurement, /& \$measureExecutable \$fixture --exact --ignored --nocapture --test-threads=1/);
  assert.doesNotMatch(measurement, /& \$testExecutable/);
});

test('a release build bounds the test cache and checks free space before the installers', () => {
  const steps = [...releaseWorkflow.matchAll(/^      - name: (.+)$/gm)].map(match => match[1]);
  const bound = steps.indexOf('Bound the local build cache and require free space');
  assert.ok(bound > 0 && bound < steps.indexOf('Build release installers'));
  assert.match(stepBlock(releaseWorkflow, 'Bound the local build cache and require free space'), /limit-native-test-cache\.ps1\n/);
  const trim = steps.indexOf('Trim stale test executables after the native tests');
  assert.ok(trim > steps.indexOf('Run native summary and resource regression tests'));
  assert.match(stepBlock(releaseWorkflow, 'Trim stale test executables after the native tests'), /limit-native-test-cache\.ps1 -NoFailOnLowSpace/);
});

test('NSIS removes only ClawScribe startup values on uninstall and preserves them on update', () => {
  const config = JSON.parse(read('frontend/src-tauri/tauri.conf.json'));
  const hookPath = config.bundle.windows.nsis.installerHooks;
  assert.ok(hookPath, 'the NSIS uninstall hook is configured');
  const hook = read(`frontend/src-tauri/${hookPath}`);
  const cleanup = hook.match(/!macro NSIS_HOOK_POSTUNINSTALL\n\s*\$\{If\} \$UpdateMode <> 1\n([\s\S]*?)\$\{EndIf\}\n!macroend/);
  assert.ok(cleanup, 'startup cleanup runs only outside update mode');
  assert.deepEqual(cleanup[1].match(/^\s*DeleteReg.*$/gm).map(line => line.trim()), [
    String.raw`DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Run" "ClawScribe"`,
    String.raw`DeleteRegValue HKCU "Software\Microsoft\Windows\CurrentVersion\Explorer\StartupApproved\Run" "ClawScribe"`,
  ]);
});

test('release builds run packaged-binary acceptance after the native tests and before metadata', () => {
  const native = releaseWorkflow.indexOf('- name: Run native summary and resource regression tests');
  const acceptance = releaseWorkflow.indexOf('- name: Run packaged-binary acceptance');
  const metadata = releaseWorkflow.indexOf('- name: Write build metadata');
  assert.ok(native > 0 && acceptance > native && metadata > acceptance);
  const step = releaseWorkflow.slice(acceptance, metadata);
  assert.match(step, /if: \$\{\{ !inputs\['check-only'\] \}\}/);
  assert.match(step, /RUNNER_ENVIRONMENT: \$\{\{ runner\.environment \}\}/);
  assert.match(step, /test-packaged-acceptance\.ps1 -Installer/);
  assert.match(step, /-MsiInstaller \$msiInstaller/);
  assert.ok(!step.includes('continue-on-error'));
});

test('both installer builds prepare dependency notices and verify encoder source before Tauri', () => {
  const hosted = stepBlock(releaseWorkflow, 'Build release installers');
  for (const source of [buildScript, hosted]) {
    const install = source.indexOf('pnpm install --frozen-lockfile');
    const prepare = source.indexOf('prepare-release-resources.ps1');
    const build = source.indexOf('pnpm exec tauri build');
    assert.ok(install >= 0 && install < prepare && prepare < build);
  }
  const prepare = read('frontend/scripts/prepare-release-resources.ps1');
  for (const source of [prepare, acceptanceScript]) {
    assert.ok(source.includes('read-encoder-hash.ps1'));
  }
  for (const required of ['collect-notices.mjs', 'dependencies.txt', 'encoder-source.tar',
    'Get-FileHash', 'CLAWSCRIBE_SOURCE_ENCODER']) assert.ok(prepare.includes(required), required);
});

test('both release build entry points stage and bundle the verified VC++ runtime', () => {
  const start = releaseWorkflow.indexOf('- name: Build release installers');
  const end = releaseWorkflow.indexOf('- name: Run native summary and resource regression tests');
  for (const source of [buildScript, releaseWorkflow.slice(start, end)]) {
    const stage = source.lastIndexOf('stage-vc-runtime.ps1');
    const config = source.indexOf('tauri.windows-release.conf.json');
    const build = source.indexOf('tauri build --config $releaseConfig');
    assert.ok(stage >= 0 && config > stage && build > config);
  }
  assert.ok(acceptanceScript.indexOf('"verify-packaged-vc-runtime.mjs"') < acceptanceScript.indexOf('Invoke-Phase "run"'));
});

test('packaged acceptance unpacks instead of installing and stays on the runner', () => {
  assert.match(acceptanceScript, /\$env:RUNNER_ENVIRONMENT -ne 'github-hosted'/);
  assert.match(acceptanceScript, /\$env:GITHUB_ACTIONS -ne 'true'/);
  assert.match(acceptanceScript, /& \$sevenZip x -y "-o\$extract" -- \$installerPath/);
  // The installer is never executed, and nothing is stopped by name or pattern.
  assert.ok(!/&\s*\$installerPath/.test(acceptanceScript));
  assert.ok(!/Start-Process|msiexec|Stop-Process|taskkill|Get-Process/i.test(acceptanceScript));
  // No access to the user's own profile or to the network.
  assert.ok(!/APPDATA|LOCALAPPDATA|USERPROFILE|Invoke-WebRequest|Invoke-RestMethod|curl/i.test(acceptanceScript));
  assert.match(acceptanceScript, /'--self-test'|"--self-test"/);
  assert.match(acceptanceScript, /clawscribe-packaged-acceptance-\[0-9a-f\]\{32\}/);
});

test('the self-test entry point is wired before the desktop app starts', () => {
  const main = read('frontend/src-tauri/src/main.rs');
  assert.ok(main.indexOf('app_lib::self_test::dispatch()') > 0);
  assert.ok(main.indexOf('app_lib::self_test::dispatch()') < main.indexOf('app_lib::run()'));
  assert.match(read('frontend/src-tauri/src/lib.rs'), /^pub mod self_test;$/m);
});

test('the self-test cannot reach the real profile, credentials or providers', () => {
  const production = selfTestProduction;
  // Data stays inside the explicit profile folder, which must pass the isolation check.
  assert.match(production, /fn reject_application_folders/);
  assert.match(production, /fn prepare_profile/);
  assert.match(production, /Phase::Run => \{\n\s+let mut entries/);
  for (const forbidden of [
    'platform_store', 'credentials::', 'get_template(', 'app_data_dir', 'tauri::', 'AppHandle',
    'download', 'keyring', 'Invoke-', 'std::env::var',
  ]) {
    assert.ok(!production.includes(forbidden), `self_test.rs must not use ${forbidden}`);
  }
  // The only network use is the loopback stub and the provider call to it.
  const urls = [...production.matchAll(/https?:\/\/[^\s"']+/g)].map(match => match[0]);
  assert.ok(urls.every(url => url.startsWith('http://{}') || url.startsWith('http://127.0.0.1')), urls.join(', '));
  assert.match(production, /127\.0\.0\.1:0/);
  // The shared lookup may download an encoder; the check requires the packaged one first.
  assert.match(production, /fn packaged_encoder/);
  assert.ok(production.indexOf('packaged_encoder()') < production.indexOf('recording_recovery(profile)'));
});

// ---- native workflow: toolchain, frontend assets, permissions -------------------------

const stepBlock = (source, name) => {
  const start = source.indexOf(`- name: ${name}`);
  assert.ok(start >= 0, `missing step: ${name}`);
  const next = source.indexOf('\n      - name:', start + 1);
  return source.slice(start, next < 0 ? undefined : next);
};

test('release reuse requires successful native tests on the exact same-repository push or PR head', () => {
  const lookup = stepBlock(releaseWorkflow, 'Find passing native library tests for the build commit');
  const request = lookup.match(/listWorkflowRuns\(\{([\s\S]+?)\}\)/)?.[1];
  assert.match(request, /workflow_id: 'native-library-tests\.yml'/);
  assert.match(request, /head_sha: commit/);
  assert.doesNotMatch(request, /status:/, 'a failed run of the commit must stay visible');
  assert.doesNotMatch(request, /\b(?:event|branch):/);
  assert.match(lookup, /feature === 'windows-gpu' && !measuringMai/);
  assert.match(lookup, /run\.head_sha !== commit \|\| run\.conclusion !== 'success'/);
  assert.match(lookup, /run\.path !== '\.github\/workflows\/native-library-tests\.yml'/);
  assert.ok(lookup.includes('run.head_repository?.full_name !== `${context.repo.owner}/${context.repo.repo}`'));
  assert.match(lookup, /\|\| \(run\.event !== 'push' && run\.event !== 'pull_request'\)\) continue;/);
  assert.match(lookup, /jobs\.find\(job => job\.name === 'Native library tests'\)/);
  assert.match(lookup, /steps\?\.find\(step => step\.name === 'Run the native library tests'\)/);
  assert.match(lookup, /testJob\?\.conclusion === 'success' && testStep\?\.conclusion === 'success'/);
  assert.match(lookup, /catch \(error\) \{\n.*the release runs the suite.*\n\s+runUrl = '';/);
  assert.match(stepBlock(releaseWorkflow, 'Run native summary and resource regression tests'), /steps\.native_tests\.outputs\.passed_run == ''/);
});

test('a failed native run of the build commit rules out every release reuse', async () => {
  const script = stepBlock(releaseWorkflow, 'Find passing native library tests for the build commit').split('script: |\n')[1];
  const lookup = Object.getPrototypeOf(async () => {}).constructor('github', 'context', 'core', 'require', 'process', script);
  const commit = 'a'.repeat(40);
  const run = (conclusion, event = 'push') => ({
    id: 1, html_url: 'commit-run', head_sha: commit, conclusion, event,
    path: '.github/workflows/native-library-tests.yml', head_repository: { full_name: 'o/r' },
  });
  const find = async (runs, testStep = 'success', total = runs.length, helperStep = 'success') => {
    let passed;
    await lookup(
      {
        rest: { actions: { listWorkflowRuns: async () => ({ data: { total_count: total, workflow_runs: runs } }) } },
        paginate: async () => [{ name: 'Native library tests', conclusion: 'success',
          steps: [{ name: 'Run the native library tests', conclusion: testStep }] },
        { name: 'Local summary helper tests', conclusion: 'success',
          steps: [{ name: 'Run helper tests from source', conclusion: helperStep }] }],
      },
      { repo: { owner: 'o', repo: 'r' } },
      { info() {}, warning(message) { assert.fail(message); }, setOutput(_name, value) { passed = value; } },
      () => Object.assign(async () => 'pull-request-run', { helperTestsPassed: findTestedTree.helperTestsPassed }),
      { env: { BUILD_COMMIT: commit, REQUESTED_FEATURE: 'windows-gpu' } },
    );
    return passed;
  };
  assert.equal(await find([run('success')]), 'commit-run');
  assert.equal(await find([run('success')], 'success', 1, 'skipped'), 'pull-request-run');
  assert.equal(await find([{ ...run('success'), head_branch: 'main' }], 'success', 1, 'skipped'), 'commit-run');
  assert.equal(await find([run('success')], 'skipped'), 'pull-request-run');
  assert.equal(await find([]), 'pull-request-run');
  assert.equal(await find([run('cancelled')]), 'pull-request-run');
  assert.equal(await find([run('failure')]), '');
  assert.equal(await find([run('failure'), run('success')]), '');
  assert.equal(await find([run('timed_out')]), '');
  assert.equal(await find([run('success')], 'success', 2), '');
  assert.equal(await find([run('failure', 'workflow_dispatch')]), 'pull-request-run');
});

test('main links a pull request result only for the identical tree and otherwise runs every native step', () => {
  const lookup = stepBlock(nativeWorkflow, 'Find passing native library tests for the merged tree');
  assert.ok(lookup.includes("github.event_name == 'push' && github.ref == 'refs/heads/main'"));
  assert.ok(lookup.includes('hasNativeChanges(context.payload.before, context.sha)'));
  assert.match(lookup, /catch \(error\) \{\n.*running the suite/);
  for (const name of ['Verify the pinned native toolchain', 'Verify the Vulkan loader', 'Build llama-helper sidecar',
    'Run the native library tests', 'Generate native test summary']) {
    assert.match(stepBlock(nativeWorkflow, name), /if: \$\{\{ steps\.tested\.outputs\.skip == '' \}\}/, name);
  }
  // The release accepts the same evidence, after the exact commit and inside its fail-closed lookup.
  const release = stepBlock(releaseWorkflow, 'Find passing native library tests for the build commit');
  const fallback = release.indexOf("require('./scripts/find-tested-tree.cjs')");
  assert.ok(fallback > release.indexOf('listWorkflowRuns({') && fallback < release.indexOf('catch (error)'));
});

test('the hosted workflow provisions the pinned toolchain on a fresh VM', () => {
  const toolchain = stepBlock(nativeWorkflow, 'Verify the pinned native toolchain');
  assert.match(toolchain, /ensure-native-toolchain\.ps1 -Provision -AllowMissingVulkanSdk/);
  assert.doesNotMatch(nativeWorkflow, /provision-toolchain:/);
  const stage = stepBlock(nativeWorkflow, 'Stage the pinned Vulkan SDK');
  assert.match(stage, /if: \$\{\{ steps\.toolchain\.outputs\.vulkan_sdk == 'missing' \}\}/);
  assert.match(stage, /uses: \.\/\.github\/actions\/vulkan-sdk/);
  const loader = stepBlock(nativeWorkflow, 'Verify the Vulkan loader');
  assert.match(loader, /ensure-windows-vulkan-runtime\.ps1 -InstallFromSdk/);
  // Verification happens before anything is compiled.
  assert.ok(nativeWorkflow.indexOf('ensure-native-toolchain.ps1') < nativeWorkflow.indexOf('Build llama-helper sidecar'));
  assert.ok(nativeWorkflow.indexOf('Verify the Vulkan loader') < nativeWorkflow.indexOf('Build llama-helper sidecar'));
});

test('the native workflow stays read-only and never publishes, tags or uploads', () => {
  assert.match(nativeWorkflow, /^permissions:\n  contents: read\n/m);
  assert.ok(!/contents:\s*write|packages:|id-token:|pull-requests:\s*write/.test(nativeWorkflow));
  assert.ok(!/gh release|git (tag|push)|action-gh-release|upload-artifact|actions\/cache|gh api|--publish/i.test(nativeWorkflow));
  assert.match(nativeWorkflow, /persist-credentials: false/);
  // Triggers are the trusted ones only.
  assert.ok(!/workflow_run|issue_comment|schedule:/.test(nativeWorkflow));
});

test('the toolchain script installs nothing unless provisioning was requested', () => {
  const lines = toolchainScript.split('\n');
  const installs = lines
    .map((line, index) => ({ line, index }))
    .filter(({ line }) => /^\s*&\s*(choco|rustup)\s+(toolchain\s+)?install\b/.test(line));
  assert.equal(installs.length, 2, 'rustup and LLVM are the only installs');
  for (const { index } of installs) {
    const before = lines.slice(Math.max(0, index - 8), index).join('\n');
    assert.match(before, /if \(\$Provision/, `install at line ${index + 1} must be guarded by -Provision`);
  }
  assert.match(toolchainScript, /--allow-downgrade replaces a newer LLVM, which is why this runs only here/);
  assert.match(toolchainScript, /\$LlvmVersion = "20\.1\.8"/);
  assert.match(toolchainScript, /\$VulkanSdkVersion = "1\.4\.309\.0"/);
  assert.match(toolchainScript, /rust-toolchain\.toml/);
  // The same pins as the release workflow.
  assert.match(releaseWorkflow, /choco install llvm --version=20\.1\.8/);
  assert.match(releaseWorkflow, /version: 1\.4\.309\.0/);
});

test('the native-only preflight rebuilds the embedded frontend assets from a clean folder', () => {
  assert.match(buildScript, /if \(-not \$SkipInstall\) \{\n    pnpm install --frozen-lockfile/);
  assert.ok(!/-not \$SkipInstall -and -not \$NativeOnly/.test(buildScript));
  assert.match(buildScript, /function Build-FrontendAssets \{\n    Remove-GeneratedFrontendFolder "out"\n    pnpm build\n/);
  assert.match(buildScript, /Assert-File \(Join-Path \$frontendRoot "out\/index\.html"\)/);
  assert.match(buildScript, /if \(\$CheckOnly\) \{\n    Build-FrontendAssets\n    Push-Location \$tauriRoot\n    try \{\n        cargo check/);
  assert.match(buildScript, /Build-FrontendAssets\n\n\$cargoMetadata/);
  // The folder is removed only inside the frontend workspace and only without links.
  const remover = buildScript.slice(buildScript.indexOf('function Remove-GeneratedFrontendFolder'), buildScript.indexOf('function Build-FrontendAssets'));
  assert.match(remover, /StartsWith\(\$frontendPrefix/);
  assert.match(remover, /ReparsePoint/);
  // No skip or stand-in distributable.
  assert.ok(!/mkdir.*out|New-Item.*\bout\b|index\.html"? -Value|Set-Content.*index\.html/i.test(buildScript));
});

test('the native workflow checks the volume that holds the Cargo target folder', () => {
  assert.match(cacheScript, /"Cargo target volume" = \$targetDirectory/);
  assert.match(cacheScript, /"Checkout volume" = \$repoRoot/);
  assert.match(cacheScript, /DriveType -ne \[System\.IO\.DriveType\]::Fixed/);
  assert.match(cacheScript, /\[A-Za-z\]:\\\\\$/);
  assert.ok(!/DriveInfo\]::new\(\$root\)\s*\n\s*\$freeGiB/.test(cacheScript));
});

test('the native cache keeps the newest test executables per debug and release dependency folder', () => {
  assert.match(cacheScript, /foreach \(\$relativeDeps in @\("debug\/deps", "release\/deps"\)\) \{/);
  assert.match(cacheScript, /Join-Path \$targetResolved \$relativeDeps/);
  assert.match(cacheScript, /Where-Object \{ \$_\.Name -match '\^app_lib-\[0-9a-f\]\{16\}\\\.exe\$' \}/);
  assert.match(cacheScript, /Sort-Object LastWriteTimeUtc -Descending\)\n\s+\$stale = @\(\$executables \| Select-Object -Skip \$KeepTestExecutables\)/);
  assert.match(cacheScript, /@\("exe", "pdb", "d"\)/);
  assert.match(cacheScript, /if \(\$entry\.Attributes -band \[System\.IO\.FileAttributes\]::ReparsePoint\) \{ throw/);
  assert.match(cacheScript, /if \(\$file\.Attributes -band \[System\.IO\.FileAttributes\]::ReparsePoint\) \{ continue \}/);
});

test('Whisper cache cleanup covers the application debug and release builds', () => {
  const portability = read('frontend/scripts/verify-windows-portability.mjs');
  assert.match(portability, /staleProfiles = \[profile, join\(metadata\.target_directory, 'debug'\)\];/);
  assert.match(portability, /const removed = staleProfiles\.flatMap\(removeStaleCaches\);/);
  // The bundle hook passes no folder and must judge only what the installer
  // links: a developer's own debug build is not built for the portable baseline.
  assert.match(portability, /Verified \$\{verifyProfile\(profile\)\} Whisper build cache\(s\)/);
  for (const workflow of [nativeWorkflow, releaseWorkflow]) {
    assert.match(stepBlock(workflow, 'Remove host-tuned Whisper build caches'), /verify-windows-portability\.mjs --remove-stale/);
  }
  assert.ok(nativeScript.includes('"verify-windows-portability.mjs") (Split-Path -Parent $testDirectory)'));
});

test('release candidates validate the frontend inside the single stage job', () => {
  const candidate = read('.github/workflows/windows-candidate.yml');
  const jobs = candidate.slice(candidate.indexOf('\njobs:'));
  assert.deepEqual([...jobs.matchAll(/^  ([\w-]+):$/gm)].map(match => match[1]), ['stage']);
  assert.match(jobs, /uses: \.\/\.github\/workflows\/clawscribe-windows-release\.yml/);
  assert.ok(!candidate.includes('frontend-validated') && !releaseWorkflow.includes('frontend-validated'));
  assert.match(stepBlock(releaseWorkflow, 'Reject private paths and committed secrets'), /node scripts\/verify-public-repo-safety\.mjs/);
  const build = stepBlock(releaseWorkflow, 'Build release installers');
  assert.match(build, /pnpm install --frozen-lockfile\n\s+pnpm typecheck\n\s+pnpm test/);
  assert.ok(build.includes("Join-Path $PWD.Path '.next/types'"));
  const cleanup = build.indexOf('Remove-Item -LiteralPath $resolved -Recurse -Force');
  assert.ok(cleanup >= 0 && cleanup < build.indexOf('pnpm typecheck'));
});

test('release readiness runs only the reference document harness on its PR paths or dispatch', () => {
  const readiness = read('.github/workflows/release-readiness.yml');
  assert.match(readiness, /^on:\n  pull_request:\n    paths:\n((?:      - .*\n)+)  workflow_dispatch:$/m);
  const paths = [...readiness.matchAll(/^      - '([^']+)'$/gm)].map(match => match[1]);
  assert.deepEqual(paths.sort(), [
    '.github/workflows/release-readiness.yml',
    'frontend/scripts/test-reference-documents.ps1',
    'frontend/src-tauri/migrations/**',
    'frontend/src-tauri/src/knowledge/document_contract_tests.rs',
    'frontend/src-tauri/src/knowledge/documents/**',
  ]);
  assert.match(readiness, /jobs:\n  documents:/);
  assert.doesNotMatch(readiness, /^  core:/m);
  assert.match(readiness, /run: \.\/frontend\/scripts\/test-reference-documents\.ps1/);
});

test('Windows script validation filters release pushes and cancels superseded runs', () => {
  const validation = read('.github/workflows/windows-script-validation.yml');
  const paths = [...validation.matchAll(/^    paths: (.+)$/gm)].map(match => match[1]);
  assert.equal(paths.length, 2);
  assert.equal(paths[0], paths[1]);
  assert.match(validation, /push:\n    branches: \['release\/\*\*'\]/);
  assert.ok(validation.includes('group: windows-script-validation-${{ github.ref }}\n  cancel-in-progress: true'));
});

// ---- packaged acceptance: isolation, failure reporting, cleanup -------------------------

test('packaged acceptance reports only safe categories and keeps the first failure', () => {
  // Exit codes are always shown; a missing report is a categorised failure, not a crash.
  assert.match(acceptanceScript, /function Format-ExitCode/);
  assert.match(acceptanceScript, /Write-Host "\[\$Phase\] exit code: \$\(Format-ExitCode \$result\.ExitCode\)"/);
  assert.match(acceptanceScript, /no readable report; exit code/);
  assert.match(acceptanceScript, /\$knownChecks = @\(/);
  // The application's own output and error text are never kept or printed.
  assert.ok(!/\.Output\b|\.Errors\b|\$output\.Result|\$errors\.Result/.test(acceptanceScript));
  assert.ok(!/\$check\.detail\)?"|\$\(\$check\.detail\)/.test(acceptanceScript), 'failure detail text is not printed');
  assert.match(acceptanceScript, /function Get-SafeDetail/);
  // Only deliberate messages reach the log; anything else is reduced to its type name.
  assert.match(acceptanceScript, /class AcceptanceFailure : System\.Exception/);
  assert.match(acceptanceScript, /stopped unexpectedly \(\$\(\$_\.Exception\.GetType\(\)\.Name\)\)/);
  // Cleanup cannot replace the first failure.
  assert.match(acceptanceScript, /\} catch \{\n    # The first failure is kept\./);
  assert.match(acceptanceScript, /try \{ Remove-OwnedWorkFolder -Folder \$work -Base \$workBase \} catch \{ \$cleanupFailure = /);
  assert.ok(acceptanceScript.indexOf('if ($firstFailure) {') > acceptanceScript.indexOf('} finally {'));
  assert.match(acceptanceScript, /Also: \$cleanupFailure/);
  // The work folder is on a fixed local drive with enough room.
  assert.match(acceptanceScript, /DriveType -ne \[System\.IO\.DriveType\]::Fixed -or \$volume\.AvailableFreeSpace -lt 3GB/);
});

test('packaged acceptance checks real refusals with exact exit codes and untouched folders', () => {
  for (const [label, code] of [
    ['no phase', 2], ['no profile folder', 2], ['unknown phase', 2], ['extra argument', 2],
    ['relative profile folder', 4], ['non-empty profile folder', 4], ['profile folder with only a stale marker', 4],
    ['verify on an unmarked folder', 4], ['verify with a forged marker and state', 4],
  ]) {
    assert.match(acceptanceScript, new RegExp(`Test-Refusal "${label}" @\\([^\\n]*\\) ${code}\\b`), label);
  }
  assert.match(acceptanceScript, /\$ok = \(-not \$result\.TimedOut\) -and \(\$result\.ExitCode -eq \$ExpectedExit\) -and \(\$before -ceq \$after\)/);
  assert.match(acceptanceScript, /New-Item -ItemType Junction -Path \$link -Target \$outside/);
  assert.match(acceptanceScript, /nothing was written through the link/);
  assert.match(acceptanceScript, /\[System\.IO\.Directory\]::Delete\(\$Path\)/);
  // The child process gets a disposable temporary folder.
  assert.match(acceptanceScript, /\$info\.Environment\["TEMP"\] = \$TempFolder/);
});

test('the self-test cannot write outside an owned profile or touch a credential store', () => {
  // Credential store: only the isolated open path, never the production one.
  assert.ok(selfTestProduction.includes('DatabaseManager::new_isolated('));
  assert.ok(!selfTestProduction.includes('DatabaseManager::new('));
  const manager = read('frontend/src-tauri/src/database/manager.rs');
  assert.equal([...manager.matchAll(/migrate_provider_credentials/g)].length, 1);
  assert.match(manager, /if migrate_credentials \{\n\s+crate::database::repositories::setting::migrate_provider_credentials\(pool\)\.await;\n\s+\}/);
  assert.match(manager, /Self::open\(\s*tauri_db_path,\s*backend_db_path,\s*true,/);
  assert.match(manager, /Self::open\(\s*tauri_db_path,\s*backend_db_path,\s*false,/);
  // The profile: marker, state and report are created, never overwritten or followed.
  assert.match(selfTestProduction, /write_new\(&plain\.join\(PROFILE_MARKER\)/);
  assert.match(selfTestProduction, /write_new\(&profile\.join\(STATE_FILE\)/);
  assert.match(selfTestProduction, /write_new\(&path, &bytes\)/);
  assert.ok(!/fs::write\(\s*(plain|profile)\.join\((PROFILE_MARKER|STATE_FILE)/.test(selfTestProduction));
  assert.match(selfTestProduction, /\.create_new\(true\)/);
  // Verify trusts only a marked, link-free folder and relative state paths inside it.
  assert.match(selfTestProduction, /let run_id = read_marker\(&plain\)\?;\n\s+reject_links\(&plain\)\?;/);
  assert.match(selfTestProduction, /profile_file\(profile, relative\)/);
  assert.ok(!/PathBuf::from\(path\)/.test(selfTestProduction), 'state paths are never used as absolute paths');
  assert.match(selfTestProduction, /The saved state does not belong to this profile/);
  assert.match(selfTestProduction, /The profile holds no database from a run phase/);
  // Recording and import folders are inside the profile, never the application's.
  assert.match(selfTestProduction, /let root = profile\.join\("recordings"\)/);
  assert.match(selfTestProduction, /Recovery wrote audio outside the profile folder/);
  assert.match(selfTestProduction, /\.no_proxy\(\)/);
});

test('the self-test tests exercise real behaviour, not constants', () => {
  const tests = selfTest.slice(selfTest.indexOf('#[cfg(test)]\nmod tests'));
  assert.ok(!tests.includes('Phase::Run.name() != Phase::Verify.name()'), 'the vacuous usage test is gone');
  for (const name of [
    'malformed_self_test_command_lines_are_usage_errors', 'a_non_empty_profile_folder_is_refused_untouched',
    'verify_refuses_a_profile_that_contains_a_link', 'verify_refuses_unmarked_and_forged_markers',
    'saved_state_paths_stay_inside_the_profile', 'saved_state_must_belong_to_this_run',
    'a_refused_run_reports_the_refusal_exit_code_and_changes_nothing', 'each_missing_or_wrong_package_element_is_named',
    'legacy_database_upgrades_imports_summarizes_and_reopens', 'recent_schema_with_seeded_rows_upgrades_imports_summarizes_and_reopens',
    'bundled_template_list_matches_the_source_folder_and_the_bundle_config',
  ]) assert.ok(tests.includes(`fn ${name}`), name);
  // The migrate/import/summary/reopen fixture runs in the required PR test group.
  assert.match(read('frontend/scripts/test-windows-native.ps1'), /self_test::tests::/);
  assert.match(tests, /summary_stub\(manager\.pool\(\), &meeting_id\)/);
  assert.match(tests, /DatabaseManager::new_isolated\(/);
  // The seeded recent-schema fixture leaves the newest migrations to apply and checks them.
  assert.match(selfTest, /const RECENT_SCHEMA_VERSION: i64 = 20261010000000;/);
  assert.match(selfTestProduction, /column_exists\(pool, "meetings", "calendar_link"\)/);
  assert.match(selfTestProduction, /column_exists\(pool, "transcript_file_sync", "retranscription_json"\)/);
});

test('the docs describe the toolchain, frontend and acceptance behaviour accurately', () => {
  const docs = read('docs/windows-release.md');
  assert.ok(docs.includes('ensure-native-toolchain.ps1'));
  assert.ok(docs.includes('windows-2025'));
  assert.ok(!docs.includes('`-NativeOnly` skips frontend install'), 'NativeOnly now installs and builds the frontend assets');
  assert.ok(docs.includes('rebuilds the exported frontend assets'));
  assert.ok(docs.includes('volume that holds the Cargo target folder'));
  assert.ok(docs.includes('forged marker'));
  assert.ok(docs.includes('exit code'));
  assert.ok(read('.github/workflows/WORKFLOWS_OVERVIEW.md').includes('windows-2025'));
});

// ---- Vulkan SDK acquisition: one isolated implementation ----------------------------------

const composite = read('.github/actions/vulkan-sdk/action.yml');
const workflowFiles = ['clawscribe-windows-release', 'native-library-tests', 'summary-chunking-tests', 'windows-native-loader-diagnostics', 'windows-candidate', 'release-readiness']
  .map(name => [name, read(`.github/workflows/${name}.yml`)]);

test('only the vulkan-sdk action unpacks the SDK, and it stages it in its own folder', () => {
  for (const [name, source] of workflowFiles) {
    assert.ok(!source.includes('install-vulkan-sdk'), `${name} must use the isolated vulkan-sdk action`);
  }
  assert.equal([...composite.matchAll(/humbletim\/install-vulkan-sdk@v1\.2/g)].length, 1);
  assert.ok(!/actions\/(cache|upload-artifact)|Swatinem\/rust-cache/.test(composite));
  // Order: resolve by content, prepare the isolated folder, unpack, verify and promote, clean up.
  const order = ['resolve-vulkan-sdk.ps1', '-Phase Prepare', 'humbletim/install-vulkan-sdk', '-Phase Promote', '-Phase Clean']
    .map(marker => composite.indexOf(marker));
  assert.ok(order.every(index => index > 0) && order.every((index, i) => i === 0 || index > order[i - 1]), order.join());
  // Everything that writes runs only when no matching SDK was found.
  for (const name of ['Ensure the SDK extractor', 'Prepare an isolated SDK staging folder', 'Extract the pinned Vulkan SDK into the staging folder', 'Verify the staged SDK and move it into its per-version folder']) {
    const block = stepBlock(composite.replace(/\n    - name:/g, '\n      - name:').replace(/^    - name:/m, '      - name:'), name);
    assert.match(block, /steps\.resolve\.outputs\.found != 'true'/, name);
  }
  assert.match(composite, /env\.CLAWSCRIBE_VULKAN_STAGING != ''/);
  assert.match(composite, /if: \$\{\{ always\(\) && steps\.prepare\.outcome == 'success' \}\}/);
  // Without install-missing a missing SDK fails (read-only use).
  assert.match(composite, /install-missing:\n\s+description: [^\n]+\n\s+default: 'false'/);
  assert.match(composite, /if \(\$env:INSTALL_MISSING -eq 'true'\) \{\n\s+& "\$\{\{ github\.workspace \}\}\/frontend\/scripts\/resolve-vulkan-sdk\.ps1" -Version \$env:PINNED_VERSION -AllowMissing\n\s+\} else \{\n\s+& "\$\{\{ github\.workspace \}\}\/frontend\/scripts\/resolve-vulkan-sdk\.ps1" -Version \$env:PINNED_VERSION\n\s+\}/);
});

test('release builds reuse a matching SDK or stage it in isolation', () => {
  const step = stepBlock(releaseWorkflow, 'Use the pinned Vulkan SDK');
  assert.match(step, /if: \$\{\{ inputs\.feature == 'windows-gpu' \|\| inputs\.feature == 'vulkan' \}\}/);
  assert.match(step, /uses: \.\/\.github\/actions\/vulkan-sdk/);
  assert.match(step, /version: 1\.4\.309\.0/);
  assert.match(step, /install-missing: 'true'/);
  // The old unconditional extraction and configuration steps are gone.
  assert.ok(!releaseWorkflow.includes('Install Vulkan SDK prerequisites'));
  assert.ok(!/choco install 7zip/.test(releaseWorkflow));
  // windows-candidate shares this implementation through the reusable release workflow.
  assert.match(read('.github/workflows/windows-candidate.yml'), /uses: \.\/\.github\/workflows\/clawscribe-windows-release\.yml/);
  assert.ok(releaseWorkflow.indexOf('Use the pinned Vulkan SDK') > releaseWorkflow.indexOf('uses: actions/checkout@'));
});

test('the staging script only ever writes to a fresh folder of its own', () => {
  const stage = read('frontend/scripts/stage-vulkan-sdk.ps1');
  assert.match(stage, /\$env:VULKAN_SDK \(or VULKAN_SDK_VERSION\)|VULKAN_SDK_VERSION/);
  assert.match(stage, /\$stagingPattern = '\^\\.staging-\[0-9a-f\]\{32\}\$'/);
  // Deletion: only the staging folder, after name, parent and link checks.
  assert.equal([...stage.matchAll(/Remove-Item/g)].length, 1);
  assert.match(stage, /Assert-NoLinkInPath \$stagingFull\n\s+if \(Get-ChildItem[^\n]+ReparsePoint[^\n]+\{ throw "contains a link" \}\n\s+Remove-Item -LiteralPath \$stagingFull -Recurse -Force/);
  // The per-version folder is created by a rename of the verified staging folder.
  assert.match(stage, /Move-Item -LiteralPath \$stagingFull -Destination \$final/);
  assert.match(stage, /The SDK installer did not use the isolated staging folder/);
  assert.match(stage, /The inherited SDK changed while the pinned SDK was staged/);
  assert.match(stage, /never overwritten or deleted automatically/);
});

test('the registered loader validation has a bounded read-only verify mode', () => {
  const loader = read('.github/workflows/windows-native-loader-diagnostics.yml');
  assert.deepEqual(workflowPolicyErrors('windows-native-loader-diagnostics.yml', loader), []);
  assert.match(loader, /push:\n    branches: \['release\/\*\*'\]/);
  assert.match(loader, /^permissions:\n  contents: read\n/m);
  assert.match(loader, /workflow_dispatch:\n    inputs:\n      verify-only:\n        description: [^\n]+\n        type: boolean\n        default: false/);
  assert.match(loader, /timeout-minutes: 10/);
  assert.match(loader, /persist-credentials: false/);
  const readOnly = ['Verify the pinned native toolchain', 'Find the pinned Vulkan SDK without installing it', 'Probe the Vulkan loader without installing it', 'Summarize the read-only verification'];
  const block = name => stepBlock(loader, name);
  for (const name of readOnly) assert.match(block(name), /if: \$\{\{ inputs\['verify-only'\]/, name);
  // The read-only steps never install, provision or stage anything.
  for (const name of readOnly) {
    assert.ok(!/-Provision|-InstallFromSdk|install-missing: 'true'|choco|Move-Item|Remove-Item/.test(block(name)), name);
  }
  assert.match(block('Find the pinned Vulkan SDK without installing it'), /install-missing: 'false'/);
  assert.match(block('Verify the pinned native toolchain'), /\.\/frontend\/scripts\/ensure-native-toolchain\.ps1$/);
  // Everything that installs, extracts or builds is skipped in that mode.
  for (const name of ['Use the exact release SDK', 'Build a native load-time Vulkan dependency fixture', 'Verify missing-runtime rejection, installation and idempotence']) {
    assert.match(block(name), /if: \$\{\{ !inputs\['verify-only'\] \}\}/, name);
  }
  // The same summary evidence is produced by the SDK search.
  assert.match(read('frontend/scripts/vulkan-sdk-common.ps1'), /Vulkan SDK candidates/);
});

test('release metadata uses the dispatch repository and the environment-approved commit', () => {
  assert.match(releaseWorkflow, /environment: windows-release/);
  assert.match(releaseWorkflow, /HEAD\).Trim\(\) -ne \$env:GITHUB_SHA/);
  assert.doesNotMatch(releaseWorkflow, /github[.]com\/ch3573r\/ClawScribe/);
  assert.equal(releaseWorkflow.split('https://github.com/$env:GITHUB_REPOSITORY/releases/').length - 1, 3);
});
