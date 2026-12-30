// Run from the repository root in a fresh Windows checkout. Only a reviewed,
// signed release can supply binaries. Never look up "latest" or run the setup.
import { execFileSync } from 'node:child_process';
import { createHash } from 'node:crypto';
import fs from 'node:fs';
import path from 'node:path';
import { parsePublicKey, releaseAssetNames, verifyDetached } from '../../scripts/verify-release-assets.mjs';

export const pin = {
  version: '0.75.0-preview.1',
  installer: '177f7a4cae23a49096398dacde03165da7735a8c1f1c7df31a6ab36e204c2a6a',
  sherpaVersion: '1.13.3',
  inputs: {
    helper: 'e140d9dacaec0fb08fc2e155991147b156fe9d09485a0ab272602c67cc9661e3',
    sherpa: '3c05e335a70820f411fc8ffc82954352e5dd1c7b5aab2569fa350da8e5d45094',
    encoder: 'cb49f49b190aad323e506a3e1ec1c7b09e7dd8edd255f02968fbbcaae7c8f609',
  },
};

const sha256 = bytes => createHash('sha256').update(bytes).digest('hex');
const sherpaFiles = ['DirectML.dll', 'onnxruntime.dll', 'sherpa-onnx-c-api.dll', 'sherpa-onnx-cxx-api.dll'];
const binaries = 'frontend/src-tauri/binaries';
const target = 'x86_64-pc-windows-msvc.exe';

export function fingerprints(root) {
  const read = name => fs.readFileSync(path.join(root, name), 'utf8').replaceAll('\r\n', '\n');
  const hash = entries => sha256(JSON.stringify(entries));
  const files = names => names.map(name => [name, read(name)]);
  const helper = execFileSync('git', ['ls-files', '-z', '--cached', '--others', '--exclude-standard',
    '--', 'llama-helper/', '.cargo/'], { cwd: root, encoding: 'utf8' }).split('\0').filter(Boolean).sort();
  // A metadata-only app release changes no helper dependencies. Retain every
  // other lockfile entry, including checksums, sources and transitive versions.
  const lock = read('Cargo.lock').replace(/(\[\[package\]\]\nname = "clawscribe"\nversion = )"[^"]+"/, '$1"app"');
  const sherpa = read('frontend/src-tauri/Cargo.toml').split('\n').filter(line => /^\s*sherpa-onnx\s*=/.test(line));
  return {
    helper: hash([lock, ...files([...helper, 'Cargo.toml', 'rust-toolchain.toml',
      'frontend/scripts/stage-llama-helper.ps1', 'frontend/scripts/configure-windows-portability.ps1',
      'frontend/scripts/portable-ggml.cmake'])]),
    sherpa: hash([pin.sherpaVersion, sherpa, read('frontend/scripts/stage-sherpa-runtime.ps1')]),
    encoder: hash(files(['frontend/scripts/build-encoder.sh', '.github/actions/build-encoder/action.yml'])),
  };
}

export function eligible(inputs, feature) {
  return Object.keys(pin.inputs).filter(name => inputs[name] === pin.inputs[name]
    && (name !== 'sherpa' || ['windows-gpu', 'directml'].includes(feature)));
}

export function checkInstaller(bytes, sig, publicKey) {
  if (sha256(bytes) !== pin.installer) throw new Error('Pinned installer digest mismatch');
  if (!verifyDetached(bytes, sig, parsePublicKey(publicKey)).ok) throw new Error('Installer signature mismatch');
}

async function download(url, limit) {
  const response = await fetch(url, { signal: AbortSignal.timeout(90000) });
  if (!response.ok || Number(response.headers.get('content-length')) > limit) throw new Error('Unavailable asset');
  const chunks = [];
  for await (const chunk of response.body) {
    limit -= chunk.length;
    if (limit < 0) throw new Error('Oversized asset');
    chunks.push(chunk);
  }
  return Buffer.concat(chunks);
}

export async function restore(root, env, get = download) {
  const wanted = eligible(fingerprints(root), env.WINDOWS_FEATURE);
  if (!wanted.length) return [];
  const { setup, setupSig } = releaseAssetNames(pin.version);
  const base = 'https://github.com/' + env.GITHUB_REPOSITORY + '/releases/download/v' + pin.version + '/';
  let bytes, sig;
  try {
    sig = await get(base + setupSig, 4096);
    bytes = await get(base + setup, 100 * 1024 * 1024);
  } catch {
    console.warn('Pinned assets unavailable. Building Windows dependencies from source.');
    return [];
  }
  const config = JSON.parse(fs.readFileSync(path.join(root, 'frontend/src-tauri/tauri.conf.json'), 'utf8'));
  checkInstaller(bytes, sig.toString('utf8'), config.plugins.updater.pubkey);

  const temp = fs.mkdtempSync(path.join(env.RUNNER_TEMP, 'cs-deps-'));
  const archive = path.join(temp, setup);
  fs.writeFileSync(archive, bytes);
  const cache = path.join(temp, 'sherpa');
  const destinations = new Map();
  if (wanted.includes('sherpa')) {
    for (const dll of sherpaFiles) destinations.set(dll, path.join(cache, 'v' + pin.sherpaVersion, 'i/lib', dll));
  }
  if (wanted.includes('helper')) destinations.set('llama-helper.exe', path.join(root, binaries, 'llama-helper-' + target));
  if (wanted.includes('encoder')) {
    destinations.set('ffmpeg.exe', path.join(root, binaries, 'ffmpeg-' + target));
    destinations.set('encoder-source.tar', path.join(root, 'licenses/encoder-source.tar'));
  }
  // Check every member before writing anything into the build tree. "e"
  // discards installer paths. Only exact, unique names are eligible.
  const zip = path.join(env.ProgramFiles, '7-Zip/7z.exe');
  const options = { cwd: temp, timeout: 60000, encoding: 'utf8' };
  const members = Array.from(destinations.keys(), name => name === 'encoder-source.tar' ? 'licenses\\' + name : name);
  try {
    const listing = execFileSync(zip, ['l', '-slt', '-ba', archive], options).split(/\r?\n/);
    if (members.some(name => listing.filter(line => line === 'Path = ' + name).length !== 1)) {
      throw new Error('Unexpected installer layout');
    }
    execFileSync(zip, ['e', '-ssc', '-y', archive, ...members], options);
    for (const name of destinations.keys()) {
      const stat = fs.lstatSync(path.join(temp, name));
      if (!stat.isFile() || !stat.size) throw new Error('Incomplete extraction');
    }
  } catch {
    console.warn('Cannot extract pinned dependencies. Using normal builds.');
    return [];
  } finally {
    fs.unlinkSync(archive);
  }
  if (wanted.includes('encoder')) {
    const expected = execFileSync('pwsh', ['-NoProfile', '-File', path.join(root, 'frontend/scripts/read-encoder-hash.ps1'),
      '-SourcePackage', path.join(temp, 'encoder-source.tar')], options).trim().toLowerCase();
    if (sha256(fs.readFileSync(path.join(temp, 'ffmpeg.exe'))) !== expected) {
      throw new Error('Restored encoder does not match the corresponding source archive');
    }
  }
  for (const [name, destination] of destinations) {
    const source = path.join(temp, name);
    fs.mkdirSync(path.dirname(destination), { recursive: true });
    fs.copyFileSync(source, destination, fs.constants.COPYFILE_EXCL);
    fs.unlinkSync(source);
  }
  if (wanted.includes('sherpa')) fs.appendFileSync(env.GITHUB_ENV, 'CLAWSCRIBE_SHERPA_DIRECTML_CACHE=' + cache + '\n');
  if (wanted.includes('encoder')) fs.appendFileSync(env.GITHUB_ENV, 'CLAWSCRIBE_SOURCE_ENCODER=1\n');
  return wanted;
}

if (import.meta.main) {
  const root = process.cwd();
  if (process.argv[2] === '--fingerprints') {
    console.log(JSON.stringify(fingerprints(root), null, 2));
  } else {
    const restored = await restore(root, process.env);
    if (restored.length) fs.appendFileSync(process.env.GITHUB_OUTPUT, 'version=' + pin.version + '\n');
    for (const name of Object.keys(pin.inputs)) {
      const hit = restored.includes(name);
      console.log(name + (hit ? ' verified from v' + pin.version : ' using normal build path'));
      fs.appendFileSync(process.env.GITHUB_OUTPUT, name + '=' + hit + '\n');
    }
  }
}
