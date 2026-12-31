import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { getCurrentWindow } from '@tauri-apps/api/window';
import { toast } from 'sonner';
import { Button } from '@/components/ui/button';
import { SettingsRow } from '@/components/ui/settings-layout';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { InstallProvider, tools } from './model-settings/InstallProvider';

type Entry = {
  provider: keyof typeof tools;
  installedVersion: string | null;
  targetVersion: string;
  activeSource: 'managed' | 'external' | 'invalidPath' | 'unknown';
  managedBytes?: number;
};
const noticeId = 'managed-provider-updates';
const outdated = (item: Entry) => item.targetVersion !== item.installedVersion;

// Updating a copy that ClawScribe does not run changes nothing for the user.
// Repair stays available, because an unrecognized copy cannot run at all.
const actionFor = (item: Entry): 'Repair' | 'Update' | null => item.activeSource === 'invalidPath' ? null
  : !item.installedVersion ? 'Repair'
  : outdated(item) && item.activeSource !== 'external' ? 'Update' : null;

// Notices are stricter: the managed copy must be in use, or be unusable with
// no system tool known to replace it.
const needsAttention = (item: Entry) => item.activeSource !== 'invalidPath' && outdated(item)
  && (item.activeSource === 'managed' || (item.activeSource !== 'external' && !item.installedVersion));

function describe({ provider, activeSource, installedVersion, targetVersion, managedBytes }: Entry) {
  if (activeSource === 'invalidPath') return 'Fix or clear Program path in Summary settings before updating.';
  const versions = installedVersion === targetVersion ? targetVersion + ' · Up to date'
    : installedVersion + ' → ' + targetVersion;
  const repair = 'is outdated or damaged. Repair installs version ' + targetVersion + '.';
  const status = activeSource === 'external'
    ? 'ClawScribe uses your system copy. Update it with its original installer. '
      + (installedVersion ? 'The ClawScribe copy (' + installedVersion + ') is not in use.' : 'The unused ClawScribe copy ' + repair
        // A verified managed Codex runs before a system copy. The other tools prefer the system copy.
        + (provider === 'codex' ? ' ClawScribe then uses that copy instead.' : ''))
    : !installedVersion ? 'The ClawScribe copy ' + repair
    : activeSource === 'managed' ? 'In use · ' + versions
    : 'Could not confirm which copy is in use. ClawScribe copy: ' + versions;
  return managedBytes ? status + (status.endsWith('.') ? ' ' : ' · ') + Math.max(1, Math.round(managedBytes / 1e6)) + ' MB on disk' : status;
}

// The page can report itself as visible while the native window sits in the tray.
async function isWindowVisible() {
  try {
    const main = getCurrentWindow();
    const [visible, minimized] = await Promise.all([main.isVisible(), main.isMinimized()]);
    return visible && !minimized;
  } catch {
    return true;
  }
}

export function ProviderUpdates({ automatic, onPendingChange }: {
  automatic: boolean; onPendingChange: (count: number) => void;
}) {
  const [open, setOpen] = useState(false);
  const [items, setItems] = useState<Entry[]>([]);
  const [checking, setChecking] = useState(false);
  const [installing, setInstalling] = useState(false);
  const [error, setError] = useState(false);
  const generation = useRef(0);
  const pendingTools = useRef(new Set<Entry['provider']>());
  const updateCount = useCallback((entries: Entry[]) => {
    pendingTools.current = new Set(entries.map(item => item.provider));
    onPendingChange(pendingTools.current.size);
  }, [onPendingChange]);
  const review = useCallback(() => {
    toast.dismiss(noticeId);
    setOpen(true);
  }, []);
  const check = useCallback(async () => {
    const id = ++generation.current;
    setChecking(true);
    setError(false);
    try {
      const result = await invoke<Entry[]>('managed_provider_versions', { quick: false });
      if (id !== generation.current) return;
      setItems(result);
      updateCount(result.filter(item => item.activeSource !== 'external' && outdated(item)));
      return result;
    } catch {
      if (id === generation.current) setError(true);
    } finally {
      if (id === generation.current) setChecking(false);
    }
  }, [updateCount]);

  useEffect(() => {
    const installed = (event: Event) => {
      if (!pendingTools.current.delete((event as CustomEvent).detail)) return;
      toast.dismiss(noticeId);
      onPendingChange(pendingTools.current.size);
    };
    window.addEventListener('managed-provider-installed', installed);
    window.addEventListener('review-provider-updates', review);
    return () => {
      generation.current++;
      window.removeEventListener('managed-provider-installed', installed);
      window.removeEventListener('review-provider-updates', review);
      toast.dismiss(noticeId);
    };
  }, [review, onPendingChange]);

  // Approved releases change with the app, so one check per session is enough.
  // It waits for a visible window: a notice shown in the tray would expire
  // unseen, and an earlier result could be out of date by then.
  const checked = useRef(false);
  useEffect(() => {
    if (open) {
      checked.current = true;
      void check();
      return;
    }
    if (!automatic) {
      toast.dismiss(noticeId);
      return;
    }
    if (checked.current) return;
    let active = true;
    let started = false;
    let stopListening: (() => void) | undefined;
    const attempt = async () => {
      if (!active || started || !await isWindowVisible() || !active || started) return;
      started = true;
      try {
        const result = await invoke<Entry[]>('managed_provider_versions', { quick: true });
        if (!active) return;
        stopListening?.();
        stopListening = undefined;
        checked.current = true;
        const pending = result.filter(needsAttention);
        updateCount(result.filter(item => item.activeSource !== 'external' && outdated(item)));
        if (pending.length) {
          toast.info('Provider tools need attention', {
            id: noticeId,
            description: pending.map(item => tools[item.provider][0]).join(', '),
            action: { label: 'Review', onClick: review },
            duration: 12000,
          });
        }
      } catch { started = false; /* Retry on the next focus, without polling. */ }
    };
    const timer = setTimeout(async () => {
      try {
        const stop = await getCurrentWindow().onFocusChanged(({ payload }) => { if (payload) void attempt(); });
        if (active && !checked.current) stopListening = stop;
        else stop();
      } catch { /* Browser previews do not have Tauri's native window API. */ }
      void attempt();
    }, 8000);
    return () => {
      active = false;
      clearTimeout(timer);
      stopListening?.();
    };
  }, [automatic, open, check, review, updateCount]);

  const busy = installing || checking;
  return <Dialog open={open} onOpenChange={next => { if (!installing) setOpen(next); }}>
    <DialogContent>
      <DialogHeader>
        <DialogTitle>Provider updates</DialogTitle>
        <DialogDescription>Shows only the copies ClawScribe installed. Tools you installed yourself update through their original installer.</DialogDescription>
      </DialogHeader>
      {checking && <p role="status">Checking provider tools…</p>}
      {error && <p role="alert" className="text-sm text-destructive">Could not verify the installed tools. Try again.</p>}
      {!checking && !error && !items.length && <p className="text-sm text-muted-foreground">No ClawScribe copies found. Choose a provider in Summary settings to set one up.</p>}
      {!error && <div className="divide-y divide-border">
        {items.map(item => ({ item, action: actionFor(item) })).map(({ item, action }) => <SettingsRow
          key={item.provider} title={tools[item.provider][0]} description={describe(item)}>
          {action && <InstallProvider provider={item.provider} action={action} disabled={busy}
            onBusy={setInstalling} onInstalled={async () => {
              const verified = await check();
              if (!verified) return;
              if (!verified.some(row => row.provider === item.provider && !outdated(row))) {
                throw new Error('Could not verify the new version. Check again or retry the download.');
              }
              window.dispatchEvent(new CustomEvent('managed-provider-updated', { detail: item.provider }));
            }} />}
        </SettingsRow>)}
      </div>}
      <DialogFooter>
        <Button type="button" variant="outline" onClick={() => void check()} disabled={busy}>Check again</Button>
        <Button type="button" onClick={() => setOpen(false)} disabled={installing}>Done</Button>
      </DialogFooter>
    </DialogContent>
  </Dialog>;
}
