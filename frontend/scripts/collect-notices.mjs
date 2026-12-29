// Collect package-supplied legal texts on the machine building the installer.
// Do not copy manifests, absolute file paths, caches or environment variables.
import { execFileSync } from 'node:child_process';
import { readdirSync, readFileSync, writeFileSync, existsSync } from 'node:fs';
import { join, dirname } from 'node:path';
import { fileURLToPath } from 'node:url';

const front = fileURLToPath(new URL('../', import.meta.url));
const notices = new Map();
const packages = new Set();
const missing = [];
function collect(label, root, license, url) {
  const descriptor = [label, license || 'see package', url].join('  ');
  if (packages.has(descriptor)) return;
  packages.add(descriptor);
  let provided = false;
  function scan(dir) {
    for (const entry of readdirSync(dir, { withFileTypes: true })) {
      const file = join(dir, entry.name);
      if (entry.isDirectory() && /^licenses?$/i.test(entry.name) && dir === root) {
        scan(file);
      }
      if (!entry.isFile() || !/^(?:licen[cs]e|notice|copyright|copying|authors|third.party.notices)(?:[._-]|$)/i.test(entry.name)) continue;
      const body = readFileSync(file, 'utf8').replace(/\r\n/g, '\n').trim();
      if (!body || body.includes('\0')) continue;
      if (!/^authors/i.test(entry.name)) provided = true;
      if (!notices.has(body)) notices.set(body, new Set());
      notices.get(body).add(label);
    }
  }
  scan(root);
  if (!provided) missing.push(label);
}

const metadata = JSON.parse(execFileSync('cargo', ['metadata', '--format-version', '1',
  '--locked', '--filter-platform', 'x86_64-pc-windows-msvc', '--features', 'clawscribe/windows-gpu'],
  { cwd: front, maxBuffer: 64 * 1024 * 1024, encoding: 'utf8' }));
for (const pkg of metadata.packages) {
  if (!pkg.source) continue;
  const source = pkg.source.startsWith('git+') ? pkg.source.slice(4)
    : 'https://crates.io/crates/' + pkg.name + '/' + pkg.version;
  collect(pkg.name + ' ' + pkg.version, dirname(pkg.manifest_path), pkg.license, source);
}
const store = join(front, 'node_modules', '.pnpm');
for (const folder of readdirSync(store, { withFileTypes: true })) {
  if (!folder.isDirectory() || folder.name === 'node_modules') continue;
  const modules = join(store, folder.name, 'node_modules');
  if (!existsSync(modules)) continue;
  for (const entry of readdirSync(modules, { withFileTypes: true })) {
    if (!entry.isDirectory()) continue;
    const base = join(modules, entry.name);
    const dirs = entry.name.startsWith('@') ? readdirSync(base, { withFileTypes: true })
      .filter(e => e.isDirectory()).map(e => join(base, e.name)) : [base];
    for (const dir of dirs) {
      if (!existsSync(join(dir, 'package.json'))) continue;
      const pkg = JSON.parse(readFileSync(join(dir, 'package.json'), 'utf8'));
      collect(pkg.name + ' ' + pkg.version, dir, pkg.license?.type ?? pkg.license,
        'https://www.npmjs.com/package/' + pkg.name + '/v/' + pkg.version);
    }
  }
}
if (packages.size <= metadata.packages.length || notices.size === 0) throw new Error('Missing package notices');
const lines = ['ClawScribe dependency inventory (includes build and test dependencies)',
  'Unmodified MPL components are available in source form from the versioned links below.',
  ...[...packages].sort(), '', 'Package license texts and attribution'];
for (const [body, names] of notices) lines.push('', [...names].sort().join(', '), '', body);
writeFileSync(join(front, '../licenses/dependencies.txt'), lines.join('\n') + '\n');
console.log(packages.size + ' packages and ' + notices.size + ' distinct texts');
if (missing.length) console.log('No separate license file in package root:', missing.sort().join(', '));
