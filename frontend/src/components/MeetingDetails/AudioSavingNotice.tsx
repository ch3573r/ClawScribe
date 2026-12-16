import { Loader2 } from 'lucide-react';
import { AUDIO_SAVING_TEXT } from '@/lib/audio-saving';

/** Shown in place of the player while the audio of a stopped recording is saved. */
export function AudioSavingNotice() {
  return <div role="status" className="flex shrink-0 items-center gap-2 border-b border-border px-4 py-2 text-xs text-muted-foreground">
    <Loader2 aria-hidden="true" className="size-3.5 shrink-0 animate-spin" />
    <span>{AUDIO_SAVING_TEXT}</span>
  </div>;
}
