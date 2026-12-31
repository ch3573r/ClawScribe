import { InstallProvider, ManagedSignIn } from '@/components/model-settings/InstallProvider';
import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { CommitInputRow, CopyCommandRow } from '@/components/settings/summary-provider-parts';
import { NoteRow } from '@/components/settings/settings-parts';
import { SaveError, type CommitResult } from '@/components/settings/commit-field';
import type { ProviderStatus } from './shared';

type AntigravityConfig = { programPath: string | null };
type SignIn = { kind: 'managed' } | { kind: 'command'; command: string };
type AntigravityStatus =
  | { state: 'not_installed' }
  | { state: 'managed_sign_in' }
  | { state: 'not_signed_in'; version: string; command: string }
  | { state: 'ready'; version: string }
  | { state: 'error'; message: string; sign_in?: SignIn | null };

export const ANTIGRAVITY_DEFAULT_MODEL = 'antigravity-default';
export const ANTIGRAVITY_WINDOWS_ONLY = 'Antigravity is available on Windows only.';
const CHECK_ERROR = 'Could not check Antigravity. Check Program path and try again';

export function antigravityModelProblem(value: string) {
  const model = value.trim();
  return !model || /^[A-Za-z0-9][A-Za-z0-9_.-]{0,127}$/.test(model) ? null : 'Enter a valid model ID';
}

export function useAntigravityProvider(active: boolean) {
  const [status, setStatus] = useState<AntigravityStatus | null>(null);
  const [programPath, setProgramPath] = useState('');
  const [busy, setBusy] = useState(false);
  const epoch = useRef(0);
  const checking = useRef(false);

  const check = useCallback(async (loadConfig = false) => {
    if (!active || checking.current) return;
    const current = epoch.current;
    checking.current = true;
    setBusy(true);
    try {
      if (loadConfig) {
        const config = await invoke<AntigravityConfig>('antigravity_get_config');
        if (current !== epoch.current) return;
        setProgramPath(config.programPath ?? '');
      }
      const next = await invoke<AntigravityStatus>('antigravity_check_status');
      if (current === epoch.current) setStatus(next);
    } catch {
      if (current === epoch.current) setStatus({ state: 'error', message: CHECK_ERROR });
    } finally {
      if (current === epoch.current) {
        checking.current = false;
        setBusy(false);
      }
    }
  }, [active]);

  useEffect(() => {
    if (!active) return;
    setStatus(null);
    void check(true);
    return () => { epoch.current += 1; checking.current = false; };
  }, [active, check]);

  const refresh = useCallback((reloadConfig = true) => {
    epoch.current += 1;
    checking.current = false;
    return check(reloadConfig);
  }, [check]);

  const savePath = async (value: string) => {
    const current = epoch.current;
    try {
      const config = await invoke<AntigravityConfig>('antigravity_save_config', {
        config: { programPath: value.trim() || null },
      });
      if (current !== epoch.current) return;
      setProgramPath(config.programPath ?? '');
      // Discard a check that may have started before the saved path changed.
      await refresh(false);
    } catch {
      throw new SaveError('Could not save the program path. Choose a local Antigravity program');
    }
  };

  const health: ProviderStatus = busy ? { tone: 'neutral', text: 'Checking Antigravity…' }
    : status?.state === 'ready' ? { tone: 'ok', text: 'Ready', meta: status.version }
    : status?.state === 'managed_sign_in' ? { tone: 'warning', text: 'Not signed in to Antigravity' }
    : status?.state === 'not_signed_in' ? { tone: 'warning', text: 'Not signed in to Antigravity', meta: status.version }
    : status?.state === 'not_installed' ? { tone: 'warning', text: 'Antigravity is not installed' }
    : status?.state === 'error' ? { tone: 'error', text: 'Could not check Antigravity' }
    : { tone: 'neutral', text: 'Not checked yet' };
  return { status, programPath, busy, health, check, refresh, savePath };
}

type AntigravityState = ReturnType<typeof useAntigravityProvider>;

function SignInStep({ signIn, onComplete }: { signIn: SignIn; onComplete: () => void }) {
  if (signIn.kind === 'managed') return <ManagedSignIn onComplete={onComplete} provider="antigravity" />;
  return <CopyCommandRow id="antigravity-sign-in" title="Sign-in command" command={signIn.command}
    description="Run this in PowerShell to sign in, then choose Check again" />;
}

export function AntigravitySettings({ state, model, disabled, commitModel }: {
  state: AntigravityState; model: string; disabled: boolean; commitModel: (value: string) => Promise<CommitResult>;
}) {
  const { status, busy } = state;
  if (busy) return <NoteRow role="status">Checking Antigravity…</NoteRow>;
  switch (status?.state) {
    case 'not_installed':
      return <div className="p-5"><InstallProvider provider="antigravity" onInstalled={() => void state.check()} /></div>;
    case 'managed_sign_in':
      return <SignInStep signIn={{ kind: 'managed' }} onComplete={() => void state.check()} />;
    case 'not_signed_in':
      return <SignInStep signIn={{ kind: 'command', command: status.command }} onComplete={() => void state.check()} />;
    case 'ready':
      return <CommitInputRow id="antigravity-model" title="Model ID" placeholder="Antigravity default"
        description="Leave empty to use Antigravity’s default model" maxLength={128}
        value={model === ANTIGRAVITY_DEFAULT_MODEL ? '' : model} disabled={disabled}
        validate={antigravityModelProblem} onCommit={commitModel} />;
    case 'error':
      return <>
        <NoteRow tone="error">{status.message}</NoteRow>
        {status.sign_in && <SignInStep signIn={status.sign_in} onComplete={() => void state.check()} />}
      </>;
    default:
      return null;
  }
}

export function AntigravityAdvanced({ state }: { state: AntigravityState }) {
  return <CommitInputRow id="antigravity-program" title="Program path" placeholder="Full path (optional)"
    description="Leave empty to find Antigravity automatically, or enter the full path to agy.exe"
    value={state.programPath} disabled={state.busy} onCommit={state.savePath} />;
}
