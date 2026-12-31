import assert from 'node:assert/strict';
import { execFileSync } from 'node:child_process';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import test from 'node:test';
import { checkInstaller, eligible, fingerprints, pin, restore } from '../frontend/scripts/restore-windows-dependencies.mjs';

const root = path.resolve(import.meta.dirname, '..');

function fixture(t) {
  const dir = fs.mkdtempSync(path.join(os.tmpdir(), 'cs-inputs-'));
  t.after(() => fs.rmSync(dir, { recursive: true, force: true }));
  execFileSync('git', ['init', '-q'], { cwd: dir });
  for (const name of ['Cargo.toml', 'Cargo.lock', 'rust-toolchain.toml', '.cargo/config.toml',
    'llama-helper/Cargo.toml', 'llama-helper/src/main.rs', 'frontend/src-tauri/Cargo.toml',
    'frontend/src-tauri/tauri.conf.json', 'frontend/scripts/stage-llama-helper.ps1',
    'frontend/scripts/configure-windows-portability.ps1', 'frontend/scripts/portable-ggml.cmake',
    'frontend/scripts/stage-sherpa-runtime.ps1', 'frontend/scripts/build-encoder.sh',
    '.github/actions/build-encoder/action.yml']) {
    fs.mkdirSync(path.dirname(path.join(dir, name)), { recursive: true });
    fs.copyFileSync(path.join(root, name), path.join(dir, name));
  }
  return dir;
}

test('dependency eligibility is independent and DirectML never replaces CPU', () => {
  assert.deepEqual(eligible(pin.inputs, 'windows-gpu'), ['helper', 'sherpa', 'encoder']);
  assert.deepEqual(eligible(pin.inputs, 'cpu'), ['helper', 'encoder']);
  assert.deepEqual(eligible({ ...pin.inputs, helper: 'different' }, 'directml'), ['sherpa', 'encoder']);
  assert.deepEqual(eligible({}, 'windows-gpu'), []);
});

test('each build input invalidates its own group, app version bumps preserve reuse', t => {
  const dir = fixture(t);
  const base = fingerprints(dir);
  function change(name, expected, edit = s => s + '\n# change') {
    const file = path.join(dir, name);
    const original = fs.existsSync(file) ? fs.readFileSync(file, 'utf8') : null;
    fs.writeFileSync(file, edit(original ?? ''));
    const after = fingerprints(dir);
    assert.deepEqual(Object.keys(base).filter(key => base[key] !== after[key]), expected, name);
    if (original === null) fs.unlinkSync(file);
    else fs.writeFileSync(file, original);
  }
  for (const file of ['llama-helper/src/main.rs', 'llama-helper/src/new.rs', 'Cargo.lock',
    '.cargo/config.toml', 'rust-toolchain.toml', 'frontend/scripts/portable-ggml.cmake',
    'frontend/scripts/stage-llama-helper.ps1']) change(file, ['helper']);
  change('frontend/scripts/stage-sherpa-runtime.ps1', ['sherpa']);
  change('frontend/src-tauri/Cargo.toml', ['sherpa'], s => s.replace(/sherpa-onnx = /g, 'sherpa-onnx =  '));
  change('frontend/scripts/build-encoder.sh', ['encoder']);
  change('.github/actions/build-encoder/action.yml', ['encoder']);
  change('Cargo.lock', [], s => s.replace(/(name = "clawscribe"\r?\nversion = )"[^"]+"/, '$1"999.0.0"'));
  change('frontend/scripts/stage-llama-helper.ps1', [], s => s.replace(/\r?\n/g, '\r\n'));
});

test('unavailable assets fall back before staging, corrupt assets fail closed', async t => {
  const dir = fixture(t);
  const env = { WINDOWS_FEATURE: 'windows-gpu', GITHUB_REPOSITORY: 'owner/example' };
  const assets = [];
  const fallback = await restore(dir, env, async url => {
    assets.push(url);
    throw new Error('offline');
  });
  assert.deepEqual(fallback, []);
  // This fixture may already differ from every pinned input after a dependency update.
  if (eligible(fingerprints(dir), env.WINDOWS_FEATURE).length) {
    assert.ok(assets[0].startsWith('https://github.com/owner/example/releases/download/v' + pin.version + '/'));
    await assert.rejects(restore(dir, env, async () => Buffer.from('bad')), /digest mismatch/);
  }
  assert.throws(() => checkInstaller(Buffer.from('bad'), '', ''), /digest mismatch/);
  assert.ok(!fs.existsSync(path.join(dir, 'frontend/src-tauri/binaries')));
});

test('native and packaging workflows retain source builds and helper regression coverage', () => {
  const workflow = name => fs.readFileSync(path.join(root, '.github/workflows/' + name + '.yml'), 'utf8');
  const native = workflow('native-library-tests');
  const release = workflow('clawscribe-windows-release');
  for (const source of [native, release]) {
    assert.ok(source.indexOf('restore-windows-dependencies.mjs') > source.indexOf('actions/setup-node@'));
    assert.match(source, /stage-llama-helper\.ps1 -Restored:.*steps\.dependencies\.outputs\.helper/);
  }
  assert.match(native, /Run helper tests from source[\s\S]+env\.PARALLEL_HELPER_TESTS == 'true'[\s\S]+cargo test -p llama-helper --release --locked/);
  assert.match(native, /if \(\$env:PARALLEL_HELPER_TESTS -eq 'true'\) \{ \$options\.ParallelHelperTests = \$true \}/);
  assert.match(release, /steps\.dependencies\.outputs\.encoder != 'true'[\s\S]+uses: \.\/\.github\/actions\/build-encoder/);
  assert.match(release, /steps\.dependencies\.outputs\.encoder == 'true'[\s\S]+build-encoder\.sh --verify-only/);
});
