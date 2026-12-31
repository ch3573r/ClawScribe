import { useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { Button } from '@/components/ui/button';
import { safeMessage } from '@/components/settings/commit-field';

export const tools = {
  claude: ['Claude Code', 'Anthropic', '329 MB'],
  antigravity: ['Antigravity', 'Google', '336 MB'],
  codex: ['Codex', 'OpenAI via npm', '173 MB'],
};

export function InstallProvider({ provider, onInstalled, disabled, action = 'Install', onBusy }: {
  provider: keyof typeof tools; onInstalled: () => void; disabled?: boolean;
  action?: 'Install' | 'Update' | 'Repair'; onBusy?: (busy: boolean) => void;
}) {
  const installing = useRef(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const [name, vendor, size] = tools[provider];
  const install = async () => {
    if (installing.current || disabled) return;
    installing.current = true;
    onBusy?.(true);
    setBusy(true);
    setError('');
    try {
      if (provider === 'codex') await invoke('codex_install_runtime');
      else await invoke('install_provider_cli', { provider });
      if (action === 'Install' && typeof window !== 'undefined') {
        window.dispatchEvent(new CustomEvent('managed-provider-installed', { detail: provider }));
      }
      await onInstalled();
    } catch (reason) {
      setError(safeMessage(reason, 'Installation failed. Check your connection and free disk space, then try again.'));
    } finally { installing.current = false; setBusy(false); onBusy?.(false); }
  };
  return <div className="space-y-2">
    <p className="text-sm text-muted-foreground">{action === 'Install' ? 'Download from ' + vendor + ' (' + size + ') for ClawScribe only. Your system PATH stays unchanged.' : vendor + ' · ' + size}</p>
    <Button type="button" disabled={busy || disabled} onClick={() => void install()}>
      {busy ? 'Downloading and verifying…' : action + ' ' + name}
    </Button>
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
  </div>;
}

export function ManagedSignIn({ provider, onComplete }: { provider: 'claude' | 'antigravity'; onComplete: () => void }) {
  const pending = useRef(false);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState('');
  const start = async () => {
    if (pending.current) return;
    pending.current = true;
    setBusy(true);
    setError('');
    try { await invoke('sign_in_managed_cli', { provider }); onComplete(); }
    catch (reason) { setError(safeMessage(reason, 'Could not open sign-in. Check your installation and try again.')); }
    finally { pending.current = false; setBusy(false); }
  };
  return <div className="space-y-2 px-5 py-3">
    <p className="text-sm text-muted-foreground">Complete sign-in in the provider window. ClawScribe will check your account when it closes.</p>
    <Button type="button" disabled={busy} onClick={() => void start()}>
      {busy ? 'Waiting for sign-in…' : provider === 'claude' ? 'Sign in with Claude Code' : 'Sign in with Google'}
    </Button>
    {error && <p role="alert" className="text-sm text-destructive">{error}</p>}
  </div>;
}
