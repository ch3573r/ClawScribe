'use client';

import { Switch } from '@/components/ui/switch';
import { Button } from '@/components/ui/button';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import { VisuallyHidden } from '@/components/ui/visually-hidden';
import { cn } from '@/lib/utils';
import { LOCAL_ONLY_EXPLANATION, LOCAL_ONLY_LABEL } from '@/lib/meeting-local-only';
import type { useMeetingLocalOnly } from '@/hooks/useMeetingLocalOnly';

type LocalOnlyControl = ReturnType<typeof useMeetingLocalOnly>;

/** The switch with its label. The explanation is on hover and in `KeepOnThisPcNote`. */
export function KeepOnThisPcSwitch({ control, id, disabled, className }: {
  control: LocalOnlyControl; id: string; disabled?: boolean; className?: string;
}) {
  const { state, saving, setKeep } = control;
  const loading = !state || state.status === 'loading';
  const checked = state?.status === 'ready' && state.keep;
  // The wrapper is the tooltip trigger: a trigger's data-state would replace the switch's own.
  return <Tooltip>
    <TooltipTrigger asChild>
      <div className={cn('flex shrink-0 items-center gap-2', className)}>
        <Switch id={id} checked={checked} aria-describedby={`${id}-note`} aria-busy={loading || saving}
          disabled={disabled || loading || saving || state?.status === 'error'}
          onCheckedChange={keep => { void setKeep(keep); }} />
        <label htmlFor={id} className="whitespace-nowrap text-xs text-foreground">{LOCAL_ONLY_LABEL}</label>
      </div>
    </TooltipTrigger>
    <TooltipContent className="max-w-xs">{LOCAL_ONLY_EXPLANATION}</TooltipContent>
  </Tooltip>;
}

/**
 * One line under the switch: the explanation while the meeting is kept, a
 * load or save error, or the explanation for screen readers only.
 */
export function KeepOnThisPcNote({ control, id, className }: { control: LocalOnlyControl; id: string; className?: string }) {
  const { state, saveError, retry } = control;
  const loadError = state?.status === 'error' ? state.error : null;
  const kept = state?.status === 'ready' && state.keep;
  const error = loadError ?? saveError;
  return <>
    {kept
      ? <p id={`${id}-note`} className={cn('text-xs text-muted-foreground', className)}>{LOCAL_ONLY_EXPLANATION}</p>
      : <VisuallyHidden id={`${id}-note`}>{LOCAL_ONLY_EXPLANATION}</VisuallyHidden>}
    {error && <p role="alert" className={cn('flex flex-wrap items-center gap-x-2 text-xs text-destructive', className)}>
      {error}
      {loadError && <Button type="button" variant="link" size="sm" className="h-auto p-0 text-xs" onClick={retry}>Try again</Button>}
    </p>}
  </>;
}
