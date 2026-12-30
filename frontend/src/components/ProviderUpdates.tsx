import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { toast } from 'sonner';
import { Button } from '@/components/ui/button';
import { SettingsRow } from '@/components/ui/settings-layout';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';
import { InstallProvider, tools } from './model-settings/InstallProvider';

type Entry = { provider: keyof typeof tools; installedVersion: string | null; targetVersion: string };
const noticeId = 'managed-provider-updates';
const needsAction = (item: Entry) => item.targetVersion !== item.installedVersion;

export function ProviderUpdates({ automatic }: { automatic: boolean }) {
  const [open, setOpen] = useState(false);
  const [items, setItems] = useState<Entry[]>([]);
  const [checking, setChecking] = useState(false);
  const [installing, setInstalling] = useState(false);
  const [error, setError] = useState(false);
  const generation = useRef(0);
  const review = useCallback(() => {
    toast.dismiss(noticeId);
    setOpen(true);
  }, []);
  const check = useCallback(async (notify = false) => {
    const id = ++generation.current;
    setChecking(true);
    setError(false);
    try {
      const result = await invoke<Entry[]>('managed_provider_versions', { quick: notify });
      if (id !== generation.current) return;
      if (!notify) setItems(result);
      const pending = result.filter(needsAction);
      if (notify && pending.length) {
        toast.info('Provider tools need attention', {
          id: noticeId,
          description: pending.map(item => tools[item.provider][0]).join(', '),
          action: { label: 'Review', onClick: review },
          duration: 12000,
        });
      }
      return result;
    } catch {
      if (id === generation.current) setError(true);
    } finally {
      if (id === generation.current) setChecking(false);
    }
  }, [review]);

  useEffect(() => {
    window.addEventListener('review-provider-updates', review);
    return () => {
      generation.current++;
      window.removeEventListener('review-provider-updates', review);
      toast.dismiss(noticeId);
    };
  }, [review]);

  // Approved releases change with the app. No polling, CLI execution or
  // outbound requests are needed to compare the installed files.
  const notified = useRef(false);
  useEffect(() => {
    if (open) {
      notified.current = true;
      void check();
      return;
    }
    if (!automatic || notified.current) return;
    const timer = setTimeout(() => {
      notified.current = true;
      void check(true);
    }, 8000);
    return () => clearTimeout(timer);
  }, [automatic, open, check]);

  const busy = installing || checking;
  return <Dialog open={open} onOpenChange={next => { if (!installing) setOpen(next); }}>
    <DialogContent>
      <DialogHeader>
        <DialogTitle>Provider updates</DialogTitle>
        <DialogDescription>Checks installed ClawScribe copies against the verified versions in this release. System tools keep their own update process.</DialogDescription>
      </DialogHeader>
      {checking && <p role="status">Checking provider tools…</p>}
      {error && <p role="alert" className="text-sm text-destructive">Could not verify the installed tools. Try again.</p>}
      {!checking && !error && !items.length && <p className="text-sm text-muted-foreground">No managed tools found. Choose a provider in Summary settings to set one up.</p>}
      {!error && <div className="divide-y divide-border">
        {items.map(item => <SettingsRow key={item.provider} title={tools[item.provider][0]}
          description={!item.installedVersion ? 'Verification failed. Repair with version ' + item.targetVersion
            : needsAction(item) ? item.installedVersion + ' → ' + item.targetVersion
            : item.targetVersion + ' · Up to date'}>
          {needsAction(item) && <InstallProvider provider={item.provider}
            action={item.installedVersion ? 'Update' : 'Repair'} disabled={busy}
            onBusy={setInstalling} onInstalled={async () => {
              const verified = await check();
              if (!verified) return;
              if (!verified.some(row => row.provider === item.provider && !needsAction(row))) {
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
