import assert from 'node:assert/strict';
import crypto from 'node:crypto';
import fs from 'node:fs';
import os from 'node:os';
import path from 'node:path';
import { spawnSync } from 'node:child_process';
import { fileURLToPath } from 'node:url';
import test from 'node:test';
import { parsePublicKey, releaseAssetNames, verifyAssets, verifyDetached } from './verify-release-assets.mjs';

const script = fileURLToPath(new URL('./verify-release-assets.mjs', import.meta.url));
const version = '1.2.3';
const commit = 'a'.repeat(40);
const repo = 'example/clawscribe';
const names = releaseAssetNames(version);
const sha256 = bytes => crypto.createHash('sha256').update(bytes).digest('hex');

function newKey() {
  const { publicKey, privateKey } = crypto.generateKeyPairSync('ed25519');
  const keyId = crypto.randomBytes(8);
  const raw = publicKey.export({ format: 'der', type: 'spki' }).subarray(-32);
  const publicKeyBase64 = Buffer.from(`untrusted comment: minisign public key\n${Buffer.concat([Buffer.from('Ed'), keyId, raw]).toString('base64')}\n`).toString('base64');
  return { privateKey, keyId, publicKeyBase64 };
}

function sign(body, { privateKey, keyId }, algo = 'ED', trusted = 'timestamp:1 file:test') {
  const message = algo === 'ED' ? crypto.createHash('blake2b512').update(body).digest() : body;
  const signature = crypto.sign(null, message, privateKey);
  const global = crypto.sign(null, Buffer.concat([signature, Buffer.from(trusted)]), privateKey);
  return Buffer.from(['untrusted comment: signature from test key', Buffer.concat([Buffer.from(algo), keyId, signature]).toString('base64'), `trusted comment: ${trusted}`, global.toString('base64'), ''].join('\n')).toString('base64');
}

function stage(t, sourceVersion = version, runtimeVersion = sourceVersion) {
  const root = fs.mkdtempSync(path.join(os.tmpdir(), 'verify-release-assets-'));
  t.after(() => fs.rmSync(root, { recursive: true, force: true }));
  const dir = path.join(root, 'assets');
  fs.mkdirSync(dir);
  const names = releaseAssetNames(sourceVersion);
  const key = newKey();
  const files = { [names.setup]: crypto.randomBytes(4096), [names.msi]: crypto.randomBytes(4096) };
  const setupSig = sign(files[names.setup], key);
  const write = (name, content) => fs.writeFileSync(path.join(dir, name), content);
  for (const [name, bytes] of Object.entries(files)) write(name, bytes);
  write(names.setupSig, setupSig);
  write(names.msiSig, sign(files[names.msi], key));
  write('SHA256SUMS.txt', `${sha256(files[names.setup])}  nsis/${names.setup}\n${sha256(files[names.msi])}  msi/${names.msi}\n`);
  write('BUILD-METADATA.txt', `product=ClawScribe\nversion=${sourceVersion}\ninstaller_product_version=${runtimeVersion}\nbuild_commit=${commit}\nbuild_commit_short=${commit.slice(0, 7)}\nbuild_date_utc=2026-01-01T00:00:00Z\n`);
  write('BUILD-METRICS.json', '{}\n');
  write('latest.json', JSON.stringify({ version: runtimeVersion, platforms: { 'windows-x86_64': { url: `https://github.com/${repo}/releases/download/v${sourceVersion}/${names.setup}`, signature: setupSig } } }));
  const tauriConf = path.join(root, 'tauri.conf.json');
  fs.writeFileSync(tauriConf, JSON.stringify({ plugins: { updater: { pubkey: key.publicKeyBase64 } } }));
  const options = { dir, version: sourceVersion, expectedCommit: commit, tauriConf, repo, minInstallerBytes: 1024 };
  return { root, dir, key, options, write, read: name => fs.readFileSync(path.join(dir, name)) };
}

const failedNames = outcome => outcome.failures.map(entry => entry.name);

test('prerelease installers use numeric filenames recognized by installed updaters', () => {
  assert.deepEqual(releaseAssetNames('1.2.4-preview.1'), {
    setup: 'ClawScribe_1.2.4_x64-setup.exe',
    setupSig: 'ClawScribe_1.2.4_x64-setup.exe.sig',
    msi: 'ClawScribe_1.2.4_x64_en-US.msi',
    msiSig: 'ClawScribe_1.2.4_x64_en-US.msi.sig',
  });
});

test('release verification rejects a suffix-only layout that 0.67.0 silently skips', t => {
  const staged = stage(t, '1.2.4-preview.1', '1.2.4');
  for (const name of fs.readdirSync(staged.dir)) {
    if (name.startsWith('ClawScribe_1.2.4_')) {
      fs.renameSync(path.join(staged.dir, name), path.join(staged.dir, name.replace('1.2.4_', '1.2.4-preview.1_')));
    }
  }
  staged.write('SHA256SUMS.txt', staged.read('SHA256SUMS.txt').toString().replaceAll('ClawScribe_1.2.4_', 'ClawScribe_1.2.4-preview.1_'));
  const latest = JSON.parse(staged.read('latest.json'));
  latest.platforms['windows-x86_64'].url = `https://github.com/${repo}/releases/download/v1.2.4-preview.1/ClawScribe_1.2.4-preview.1_x64-setup.exe`;
  staged.write('latest.json', JSON.stringify(latest));
  const outcome = verifyAssets(staged.options);
  assert.equal(outcome.ok, false, 'A manifest and signed assets are insufficient if installed clients cannot discover them');
  assert.ok(failedNames(outcome).includes('asset present: ClawScribe_1.2.4_x64-setup.exe'));
});

test('detached signatures verify and reject tampering, foreign keys and unknown algorithms', () => {
  const key = newKey();
  const publicKey = parsePublicKey(key.publicKeyBase64);
  const body = crypto.randomBytes(5000);
  for (const algo of ['ED', 'Ed']) assert.equal(verifyDetached(body, sign(body, key, algo), publicKey).ok, true, algo);

  const tampered = Buffer.from(body);
  tampered[7] ^= 1;
  assert.equal(verifyDetached(tampered, sign(body, key), publicKey).ok, false);

  const signed = sign(body, key, 'ED', 'timestamp:1 file:real');
  const forgedComment = Buffer.from(Buffer.from(signed, 'base64').toString().replace('file:real', 'file:fake')).toString('base64');
  const forged = verifyDetached(body, forgedComment, publicKey);
  assert.equal(forged.ok, false);
  assert.equal(forged.fileOk, true);
  assert.equal(forged.globalOk, false);

  const other = newKey();
  assert.match(verifyDetached(body, sign(body, other), publicKey).why, /key id/);
  assert.match(verifyDetached(body, sign(body, key, 'XX'), publicKey).why, /unknown algorithm/);
  assert.throws(() => verifyDetached(body, Buffer.from('untrusted comment: x\n').toString('base64'), publicKey), /too few lines/);
  assert.throws(() => parsePublicKey(Buffer.from('not a key').toString('base64')), /public key layout/);
});

test('a complete release passes every check', t => {
  const staged = stage(t);
  const outcome = verifyAssets(staged.options);
  assert.deepEqual(failedNames(outcome), []);
  assert.equal(outcome.ok, true);
  assert.equal(outcome.failed, 0);
  assert.equal(outcome.checked, 28, "a check was added or dropped; update this count deliberately");
  assert.equal(outcome.signatureResults[names.setup].algo, 'ED');
});

test('detached signatures reject malformed trusted-comment lines', () => {
  const key = newKey();
  const publicKey = parsePublicKey(key.publicKeyBase64);
  const body = Buffer.from('synthetic installer');
  const signed = Buffer.from(sign(body, key), 'base64').toString('utf8');
  for (const replacement of ['', 'trusted comment:', '\ntrusted comment: ']) {
    const malformed = Buffer.from(signed.replace(/^trusted comment: /m, replacement)).toString('base64');
    assert.throws(() => verifyDetached(body, malformed, publicKey), /trusted comment/, JSON.stringify(replacement));
  }
});

test('release verification rejects a malformed signature even when the manifest matches it', t => {
  const staged = stage(t);
  const malformed = Buffer.from(staged.read(names.setupSig).toString(), 'base64').toString('utf8').replace(/^trusted comment: /m, '');
  const signature = Buffer.from(malformed).toString('base64');
  staged.write(names.setupSig, signature);
  const latest = JSON.parse(staged.read('latest.json'));
  latest.platforms['windows-x86_64'].signature = signature;
  staged.write('latest.json', JSON.stringify(latest));
  const outcome = verifyAssets(staged.options);
  assert.equal(outcome.ok, false);
  assert.ok(outcome.failures.some(entry => /signature/.test(entry.name) && /trusted comment/.test(entry.detail)));
});

test('source prereleases retain their tag while filenames, metadata and updater use the numeric runtime version', t => {
  const staged = stage(t, '1.2.4-beta.1', '1.2.4');
  const outcome = verifyAssets(staged.options);
  assert.deepEqual(failedNames(outcome), []);
  assert.equal(outcome.ok, true);

  const latest = JSON.parse(staged.read('latest.json'));
  for (const invalidVersion of ['1.2.4-beta.1', '1.2.3']) {
    staged.write('latest.json', JSON.stringify({ ...latest, version: invalidVersion }));
    assert.ok(failedNames(verifyAssets(staged.options)).includes('latest.json version'));
  }
  staged.write('latest.json', JSON.stringify(latest));
  const metadata = staged.read('BUILD-METADATA.txt').toString();
  for (const invalidVersion of ['1.2.4-beta.1', '1.2.3']) {
    staged.write('BUILD-METADATA.txt', metadata.replace('installer_product_version=1.2.4\n', `installer_product_version=${invalidVersion}\n`));
    assert.ok(failedNames(verifyAssets(staged.options)).includes('metadata installer_product_version'));
  }
});

test('repaired prereleases may retain suffixed aliases only for identical installer and signature bytes', t => {
  const staged = stage(t, '1.2.4-preview.1', '1.2.4');
  const canonical = releaseAssetNames('1.2.4-preview.1');
  for (const name of Object.values(canonical)) staged.write(name.replace('1.2.4_', '1.2.4-preview.1_'), staged.read(name));
  assert.equal(verifyAssets(staged.options).ok, true);
  const alias = canonical.setup.replace('1.2.4_', '1.2.4-preview.1_');
  staged.write(alias, crypto.randomBytes(4096));
  assert.ok(failedNames(verifyAssets(staged.options)).includes(`compatibility alias has identical bytes: ${alias}`));
});

test('numeric candidate assets require a numeric installer URL in the prerelease manifest', t => {
  const staged = stage(t, '1.2.4-preview.1', '1.2.4');
  const latest = JSON.parse(staged.read('latest.json'));
  latest.platforms['windows-x86_64'].url = `https://github.com/${repo}/releases/download/v1.2.4-preview.1/ClawScribe_1.2.4-preview.1_x64-setup.exe`;
  staged.write('latest.json', JSON.stringify(latest));
  assert.ok(failedNames(verifyAssets(staged.options)).includes('latest.json installer URL names this version and installer'));
});

test('a tampered installer fails its checksum and signature checks', t => {
  const staged = stage(t);
  const bytes = staged.read(names.setup);
  bytes[10] ^= 1;
  staged.write(names.setup, bytes);
  const failed = failedNames(verifyAssets(staged.options));
  assert.ok(failed.includes(`SHA256SUMS matches local hash of ${names.setup}`));
  assert.ok(failed.includes(`Ed25519 signature verifies against the pinned updater key: ${names.setup}`));
});

test('identity, manifest and asset-set mismatches are reported', t => {
  const staged = stage(t);
  assert.ok(failedNames(verifyAssets({ ...staged.options, expectedCommit: 'b'.repeat(40) })).includes('metadata build_commit equals expected commit'));
  assert.ok(failedNames(verifyAssets({ ...staged.options, version: '9.9.9' })).includes(`asset present: ${releaseAssetNames('9.9.9').setup}`));

  staged.write('latest.json', JSON.stringify({ version, platforms: { 'windows-x86_64': { url: 'https://example.invalid/setup.exe', signature: 'other' } } }));
  const manifest = failedNames(verifyAssets(staged.options));
  assert.ok(manifest.includes('latest.json installer URL names this version and installer'));
  assert.ok(manifest.includes('latest.json signature equals the setup .sig file'));

  staged.write('notes.txt', 'unexpected');
  assert.ok(failedNames(verifyAssets(staged.options)).includes('no unexpected extra assets'));
  fs.rmSync(path.join(staged.dir, 'notes.txt'));

  staged.write('VERIFICATION.json', '{}');
  assert.ok(!failedNames(verifyAssets(staged.options)).includes('no unexpected extra assets'));

  fs.rmSync(path.join(staged.dir, names.msi));
  const missing = verifyAssets(staged.options);
  assert.equal(missing.ok, false);
  assert.ok(failedNames(missing).includes(`asset present: ${names.msi}`));
});

test('the short commit may be any git abbreviation of the build commit', t => {
  const staged = stage(t);
  const metadata = fs.readFileSync(path.join(staged.dir, 'BUILD-METADATA.txt'), 'utf8');
  const full = staged.options.expectedCommit;
  const withShort = short => metadata.replace(/build_commit_short=.*/, `build_commit_short=${short}`);
  for (const short of [full.slice(0, 8), full.slice(0, 12), full]) {
    staged.write('BUILD-METADATA.txt', withShort(short));
    assert.ok(!failedNames(verifyAssets(staged.options)).includes('metadata build_commit_short'), short);
  }
  for (const short of [full.slice(0, 6), '', `${full.slice(0, 7)}z`, '0'.repeat(7) === full.slice(0, 7) ? '1111111' : '0000000']) {
    staged.write('BUILD-METADATA.txt', withShort(short));
    assert.ok(failedNames(verifyAssets(staged.options)).includes('metadata build_commit_short'), short);
  }
});

test('GitHub digests and sizes must match the local files', t => {
  const staged = stage(t);
  const assets = fs.readdirSync(staged.dir).map(name => ({ name, state: 'uploaded', size: staged.read(name).length, digest: `sha256:${sha256(staged.read(name))}` }));
  const release = { tag_name: 'v1.2.3', draft: true, prerelease: false, assets };
  assert.deepEqual(failedNames(verifyAssets({ ...staged.options, release })), []);

  const wrongDigest = assets.map(asset => (asset.name === names.msi ? { ...asset, digest: `sha256:${'0'.repeat(64)}` } : asset));
  assert.ok(failedNames(verifyAssets({ ...staged.options, release: { ...release, assets: wrongDigest } })).includes(`GitHub digest matches local hash: ${names.msi}`));

  const partial = assets.filter(asset => asset.name !== 'latest.json');
  assert.ok(failedNames(verifyAssets({ ...staged.options, release: { ...release, assets: partial } })).includes('every required asset is uploaded to the release'));

  const unknown = [...assets, { name: 'surprise.zip', state: 'uploaded', size: 1, digest: 'sha256:00' }];
  assert.ok(failedNames(verifyAssets({ ...staged.options, release: { ...release, assets: unknown } })).includes('GitHub asset surprise.zip has a local copy'));
});

test('GitHub release tags must match the source version used in the download URL', t => {
  for (const [sourceVersion, runtimeVersion, expectedTag, wrongTag] of [
    ['1.2.3', '1.2.3', 'v1.2.3', 'v9.9.9'],
    ['1.2.4-beta.1', '1.2.4', 'v1.2.4-beta.1', 'v1.2.4'],
    ['1.2.4-preview.2', '1.2.4', 'v1.2.4-preview.2', 'v1.2.4-preview.1'],
  ]) {
    const staged = stage(t, sourceVersion, runtimeVersion);
    const assets = fs.readdirSync(staged.dir).map(name => ({ name, state: 'uploaded', size: staged.read(name).length, digest: `sha256:${sha256(staged.read(name))}` }));
    const release = { tag_name: expectedTag, draft: true, prerelease: false, assets };
    assert.equal(verifyAssets({ ...staged.options, release }).ok, true);

    for (const tag_name of [wrongTag, sourceVersion, undefined]) {
      const outcome = verifyAssets({ ...staged.options, release: { ...release, tag_name } });
      assert.equal(outcome.ok, false);
      assert.ok(failedNames(outcome).includes('GitHub release tag matches the source version'));
    }
  }
});

test('the command line exits 0 for a valid release, 1 for a failing one and 2 for bad input', t => {
  const staged = stage(t);
  const run = (...args) => spawnSync(process.execPath, [script, ...args], { encoding: 'utf8' });
  const base = ['--dir', staged.dir, '--version', version, '--commit', commit, '--tauri-conf', staged.options.tauriConf, '--repo', repo];

  // Synthetic installers are smaller than the real-size floor, which is the only failing check.
  const small = run(...base);
  assert.equal(small.status, 1);
  assert.deepEqual(JSON.parse(small.stdout).failures.map(entry => entry.name), [`installer is non-trivial in size: ${names.setup}`, `installer is non-trivial in size: ${names.msi}`]);

  assert.equal(run(...base.slice(0, 4)).status, 2);
  assert.equal(run('--dir').status, 2);
});
