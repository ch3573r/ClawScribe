import Head from 'next/head';
import Image from 'next/image';
import { useCallback, useEffect, useRef, useState, type MouseEvent } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { Mic } from 'lucide-react';
import { Button } from '@/components/ui/button';
import { CALL_PROVIDERS } from '@/lib/autoRecord';
import type { CallPrompt } from '@/services/callDetectionService';
import {
  applyAccent, applyInterfaceFont, applyThemePreference, DEFAULT_ACCENT_ID, DEFAULT_FONT,
  subscribeToSystemTheme, type RecordingWindowAppearance,
} from '@/lib/theme';

const CHECK_FAILED = 'Could not check the call. You can also answer from the tray.';

export default function CallRecordingPrompt() {
  const [prompt, setPrompt] = useState<CallPrompt | null>(null);
  const [busy, setBusy] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const [appearance, setAppearance] = useState<RecordingWindowAppearance | null>(null);
  const answering = useRef(false);

  useEffect(() => {
    let disposed = false;
    void invoke<RecordingWindowAppearance | null>('recording_window_appearance').then(value => {
      if (!disposed) setAppearance(value);
    }).catch(() => {});
    return () => { disposed = true; };
  }, []);

  useEffect(() => {
    applyInterfaceFont(appearance?.font ?? DEFAULT_FONT, appearance?.custom_font ?? '');
    const applyAppearance = () => {
      applyThemePreference(appearance?.theme ?? 'system');
      applyAccent(appearance?.accent ?? DEFAULT_ACCENT_ID);
    };
    applyAppearance();
    return subscribeToSystemTheme(applyAppearance);
  }, [appearance]);

  useEffect(() => {
    let disposed = false;
    let timer: ReturnType<typeof setTimeout>;
    async function refresh() {
      try {
        const next = await invoke<CallPrompt | null>('get_pending_call_prompt');
        if (!disposed) {
          setPrompt(next);
          setError(current => current === CHECK_FAILED ? null : current);
        }
      } catch {
        if (!disposed) {
          setPrompt(null);
          setError(CHECK_FAILED);
        }
      }
      if (!disposed) timer = setTimeout(refresh, 1000);
    }
    void refresh();
    return () => { disposed = true; clearTimeout(timer); };
  }, []);

  const answer = useCallback(async (key: string, dismiss: boolean) => {
    if (answering.current) return;
    answering.current = true;
    setBusy(true);
    setError(null);
    try {
      await invoke(dismiss ? 'dismiss_call_detection_prompt' : 'confirm_call_detection_prompt', { key });
      setPrompt(null);
    } catch {
      setError(dismiss ? 'Could not dismiss the prompt. Try again.' : 'Could not start recording. You can also answer from the tray.');
    } finally {
      answering.current = false;
      setBusy(false);
    }
  }, []);

  const promptKey = prompt?.key;
  useEffect(() => {
    if (!promptKey) return;
    const onKeyDown = (event: KeyboardEvent) => {
      if (event.defaultPrevented || event.isComposing || (event.key !== 'Enter' && event.key !== 'Escape')) return;
      if (event.ctrlKey || event.altKey || event.metaKey || event.shiftKey) return;
      // Enter on a focused button answers with that button, not with Record.
      if (event.key === 'Enter' && (event.target as Element | null)?.tagName === 'BUTTON') return;
      event.preventDefault();
      if (!event.repeat) void answer(promptKey, event.key === 'Escape');
    };
    window.addEventListener('keydown', onKeyDown);
    return () => window.removeEventListener('keydown', onKeyDown);
  }, [answer, promptKey]);

  // The window has no title bar, so the card itself moves it.
  function drag(event: MouseEvent<HTMLElement>) {
    if (event.button === 0 && !(event.target as Element).closest('button')) {
      void invoke('call_prompt_drag').catch(() => {});
    }
  }

  return <>
    <Head>
      <title>Record this call</title>
      <meta httpEquiv="Content-Security-Policy" content="frame-src 'none'; object-src 'none'; media-src 'none'; img-src 'self'; form-action 'none'; connect-src 'self' ipc: http://ipc.localhost https://ipc.localhost" />
    </Head>
    <main onMouseDown={drag} className="call-recording-prompt flex h-dvh cursor-default select-none flex-col rounded-xl border border-border bg-card px-3 py-2.5 text-card-foreground">
      <div className="space-y-0.5">
        {prompt && <>
          {!error && <div className="flex items-center gap-1.5 text-xs text-muted-foreground">
            <Image src="/brand/clawscribe-icon-16.png" width={16} height={16} alt="" />
            <span>{`ClawScribe · ${CALL_PROVIDERS[prompt.provider]}`}</span>
          </div>}
          <h1 className="truncate text-[15px] font-semibold leading-5">{prompt.retry ? 'Could not start recording' : 'Record this call?'}</h1>
        </>}
        {error
          ? <p role="alert" className="line-clamp-2 text-sm leading-5 text-destructive">{error}</p>
          : prompt?.eventTitle && <p className="truncate text-sm text-muted-foreground">{prompt.eventTitle}</p>}
      </div>
      {prompt && (
        <div className="mt-auto flex justify-end gap-2">
          <Button size="sm" variant="ghost" disabled={busy} onClick={() => void answer(prompt.key, true)}>Not now</Button>
          <Button size="sm" disabled={busy} onClick={() => void answer(prompt.key, false)}>
            <Mic aria-hidden="true" />
            {prompt.retry ? 'Try again' : 'Record'}
          </Button>
        </div>
      )}
    </main>
  </>;
}
