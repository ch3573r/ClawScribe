// Advisory only. Never fetch binaries, trust a manifest URL or change a pin here.
import { readFileSync, appendFileSync } from 'node:fs';

const source = name => readFileSync(new URL('../frontend/src-tauri/src/summary/' + name, import.meta.url), 'utf8');
const cli = source('cli_install.rs');
const codex = source('codex_provider.rs');
const providers = [
  ['Codex', /const CODEX_RUNTIME_VERSION: &str = "([^"]+)"/.exec(codex)?.[1],
    'https://registry.npmjs.org/@openai/codex/latest'],
  ['Claude Code', /const CLAUDE: Tool = Tool \{[^}]*version:\s*"([^"]+)"/.exec(cli)?.[1],
    'https://downloads.claude.ai/claude-code-releases/latest'],
  ['Antigravity', /const AGY: Tool = Tool \{[^}]*version:\s*"([^"]+)"/.exec(cli)?.[1],
    'https://antigravity-cli-auto-updater-974169037036.us-central1.run.app/manifests/windows_amd64.json'],
];

function version(value) {
  if (typeof value !== 'string' || !/^\d{1,8}\.\d{1,8}\.\d{1,8}$/.test(value)) throw new Error('Invalid release version');
  return value;
}

export async function review(fetchMetadata = fetch) {
  return Promise.all(providers.map(async ([name, pinned, url]) => {
    try {
      version(pinned);
      const response = await fetchMetadata(url, { redirect: 'error', signal: AbortSignal.timeout(15000) });
      if (!response.ok) throw new Error('Release lookup failed');
      const latest = version(name === 'Claude Code' ? (await response.text()).trim() : (await response.json()).version);
      const current = pinned.split('.').map(Number);
      const difference = latest.split('.').map((part, i) => Number(part) - current[i]).find(n => n !== 0);
      return { name, pinned, latest, status: difference > 0 ? 'Review update' : 'Current' };
    } catch {
      return { name, status: 'Check failed' };
    }
  }));
}

if (import.meta.main) {
  const rows = await review();
  const lines = ['| Provider | Approved | Vendor | Status |', '| --- | --- | --- | --- |'];
  for (const { name, pinned, latest, status } of rows) {
    lines.push('| ' + [name, pinned ?? '—', latest ?? '—', status].join(' | ') + ' |');
    if (status !== 'Current') {
      process.exitCode = 1;
      console.error('::error title=' + name + '::' + status + (latest ? ' from ' + pinned + ' to ' + latest : ' for provider version metadata'));
    }
  }
  const report = lines.join('\n') + '\n';
  console.log(report);
  if (process.env.GITHUB_STEP_SUMMARY) appendFileSync(process.env.GITHUB_STEP_SUMMARY, report);
}
