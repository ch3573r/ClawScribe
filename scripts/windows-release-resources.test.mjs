import assert from 'node:assert/strict';
import { spawnSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import { copyFileSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from 'node:fs';
import { tmpdir } from 'node:os';
import { join } from 'node:path';
import test from 'node:test';

test('installer preparation requires matching encoder source and nonempty notices', {
  skip: process.platform !== 'win32',
}, t => {
  const root = mkdtempSync(join(tmpdir(), 'clawscribe-release-resources-'));
  t.after(() => rmSync(root, { recursive: true, force: true }));
  const scripts = join(root, 'frontend/scripts');
  const binaries = join(root, 'frontend/src-tauri/binaries');
  const licenses = join(root, 'licenses');
  for (const dir of [scripts, binaries, licenses]) mkdirSync(dir, { recursive: true });

  const prepare = 'prepare-release-resources.ps1';
  copyFileSync(new URL('../frontend/scripts/' + prepare, import.meta.url), join(scripts, prepare));
  const encoder = join(binaries, 'ffmpeg-x86_64-pc-windows-msvc.exe');
  writeFileSync(encoder, 'synthetic encoder');
  const digest = createHash('sha256').update(readFileSync(encoder)).digest('hex');
  writeFileSync(join(root, 'encoder.sha256'), digest + '  ffmpeg.exe\n');
  const tar = spawnSync('tar', ['-cf', 'licenses/encoder-source.tar', './encoder.sha256'],
    { cwd: root, encoding: 'utf8' });
  assert.equal(tar.status, 0, tar.stderr);

  // Exercise the real PowerShell entry point without fetching any dependencies.
  writeFileSync(join(scripts, 'collect-notices.mjs'), `
    import { writeFileSync } from 'node:fs';
    writeFileSync(new URL('../../licenses/dependencies.txt', import.meta.url), process.env.FIXTURE_NOTICE);
  `);
  const run = notice => spawnSync('pwsh', ['-NoProfile', '-Command',
    "& ./scripts/prepare-release-resources.ps1; if ($env:CLAWSCRIBE_SOURCE_ENCODER -ne '1') { exit 2 }"],
  { cwd: join(root, 'frontend'), encoding: 'utf8',
    env: { ...process.env, FIXTURE_NOTICE: notice, CLAWSCRIBE_SOURCE_ENCODER: '' } });

  const valid = run('sample notice');
  assert.equal(valid.status, 0, valid.stderr);
  assert.equal(readFileSync(join(licenses, 'dependencies.txt'), 'utf8'), 'sample notice');
  const empty = run('');
  assert.notEqual(empty.status, 0);
  assert.match(empty.stderr, /Missing dependency notices/);
  writeFileSync(encoder, 'different encoder');
  const changed = run('sample notice');
  assert.notEqual(changed.status, 0);
  assert.match(changed.stderr, /encoder does not match/);
});
