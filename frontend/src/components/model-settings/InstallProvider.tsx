import { useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { Button } from '@/components/ui/button';
import { safeMessage } from '@/components/settings/commit-field';

const tools = {
  claude: ['Claude Code', 'Anthropic', '322 MB'],
  antigravity: ['Antigravity', 'Google', '335 MB'],
  codex: ['Codex', 'OpenAI via npm', '187 MB'],
};

export function InstallProvider({ provider, onInstalled, disabled }: {
  provider: keyof typeof tools; onInstalled: () => void; disabled?: boolean;
}) {
  const installing = useRef(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [name, vendor, size] = tools[provider];
  const install = async () => {
    if (installing.current || disabled) return;
    installing.current = true;
    setBusy(true);
    setError('');
    try {
      if (provider === 'codex') await invoke('codex_install_runtime');
      else await invoke('install_provider_cli', { provider });
      onInstalled();
    } catch (reason) {
      setError(safeMessage(reason, 'Installation failed. Check your connection and free disk space, then try again.'));
    } finally { installing.current = false; setBusy(false); }
  };
  return <div className="space-y-2">
    <p className="text-sm text-muted-foreground">Download from {vendor} ({size}) for ClawScribe only. Your system PATH stays unchanged.</p>
    <Button type="button" disabled={busy || disabled} onClick={() => void install()}>
      {busy ? 'Downloading and verifying…' : 'Install ' + name}
    </Button>
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
  </div>;
}
