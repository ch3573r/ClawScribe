'use client';
import { useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { Button } from '@/components/ui/button';
import { Popover, PopoverContent, PopoverTrigger } from '@/components/ui/popover';
import { Tooltip, TooltipContent, TooltipTrigger } from '@/components/ui/tooltip';
import type { RecordingOutcome } from '@/lib/recording-outcome';
import {
  captureLossFromOutcome, captureLossLevel, captureLossSummary, captureSourceLabel,
  formatCapturePosition, formatLostAudio, morePlacesLabel, type CaptureLossSummary,
} from '@/lib/capture-loss';

type Jump = ((seconds: number) => void) | undefined;

function TimeJump({ ms, onJump, className }: { ms: number; onJump: Jump; className: string }) {
  const time = formatCapturePosition(ms);
  if (!onJump) return <span className="font-medium tabular-nums">{time}</span>;
  return <Button type="button" variant="link" size="sm" aria-label={`Play from ${time}`}
    className={`h-auto p-0 align-baseline font-medium tabular-nums ${className}`}
    onClick={() => onJump(ms / 1_000)}>{time}</Button>;
}

function LossPlaces({ summary, onJump, className }: { summary: CaptureLossSummary; onJump: Jump; className: string }) {
  const [first] = summary.events;
  if (!first) return null;
  return <>
    {' at '}<TimeJump ms={first.position_ms} onJump={onJump} className={className} />
    {summary.morePlaces > 0 && <>{' and '}<Popover>
      <PopoverTrigger asChild>
        <Button type="button" variant="link" size="sm" className={`h-auto p-0 align-baseline ${className}`}>{morePlacesLabel(summary.morePlaces)}</Button>
      </PopoverTrigger>
      <PopoverContent align="start" className="w-80 p-3 text-sm">
        <h3 className="mb-2 font-medium">Missing audio</h3>
        <ul className="max-h-64 space-y-1 overflow-y-auto">
          {summary.events.map((event, index) => <li key={`${event.position_ms}-${event.source}-${index}`} className="flex items-baseline gap-2">
            <TimeJump ms={event.position_ms} onJump={onJump} className="text-sm" />
            <Tooltip>
              <TooltipTrigger asChild>
                <span tabIndex={0} className="rounded-sm text-muted-foreground focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-ring">
                  {formatLostAudio(event.lost_ms)} from {captureSourceLabel[event.source]}
                </span>
              </TooltipTrigger>
              <TooltipContent>{event.place} · {event.lost_samples} samples</TooltipContent>
            </Tooltip>
          </li>)}
        </ul>
        {summary.omitted > 0 && <p className="mt-2 text-xs text-muted-foreground">
          {summary.omitted === 1 ? '1 more place is not listed.' : `${summary.omitted} more places are not listed.`}
        </p>}
      </PopoverContent>
    </Popover></>}
  </>;
}

/** "0.004 s missing from the microphone at 00:12 and 2 more places" */
function LossSentence({ summary, onJump, verb, className }: {
  summary: CaptureLossSummary; onJump: Jump; verb: string; className: string;
}) {
  const amount = formatLostAudio(summary.lostMs ?? 0);
  return <>
    {summary.inputs ? `${amount} ${verb}missing from ${summary.inputs}` : `${amount} of audio ${verb}missing`}
    <LossPlaces summary={summary} onJump={onJump} className={className} />.
  </>;
}

/**
 * Capture state of a saved meeting: a banner with "Mark reviewed" when it
 * needs attention, otherwise a quiet line. The rule is in lib/capture-loss.ts.
 */
export function CaptureLossNotice({ meetingId, outcome, onReviewedChange, onJump }: {
  meetingId: string;
  outcome: RecordingOutcome;
  onReviewedChange: (reviewedAt: string | null) => void;
  onJump?: (seconds: number) => void;
}) {
  const [saving, setSaving] = useState(false);
  const [error, setError] = useState<string | null>(null);
  const facts = captureLossFromOutcome(outcome);
  const level = captureLossLevel(facts);
  if (level === 'none') return null;
  const summary = captureLossSummary(outcome.capture_details);
  const counted = (summary.lostMs ?? 0) > 0;

  const setReviewed = async (reviewed: boolean) => {
    setSaving(true);
    setError(null);
    try {
      const reviewedAt = await invoke<string | null>('set_capture_reviewed', { meetingId, reviewed });
      onReviewedChange(reviewed ? reviewedAt ?? new Date().toISOString() : null);
    } catch (reason) {
      const message = typeof reason === 'string' && reason.trim() ? reason.trim() : 'Could not save the review status';
      setError(/[.!?]$/.test(message) ? message : `${message}.`);
    } finally {
      setSaving(false);
    }
  };
  const errorText = error && <span role="alert" className="text-destructive">{error}</span>;

  if (level === 'attention') {
    return <div role="alert" className="flex shrink-0 flex-wrap items-start gap-x-4 gap-y-2 border-b border-warning-border/40 bg-warning px-4 py-3 text-sm text-foreground">
      <p className="min-w-0 flex-1">
        <strong>Meeting needs review. </strong>
        {facts.lostMs == null
          ? 'Some audio was lost during capture. Older recordings do not store how much or where. '
          : <>
            {counted && <><LossSentence summary={summary} onJump={onJump} verb="is " className="text-sm" />{' '}</>}
            {facts.otherGaps && (counted
              ? 'Capture was also interrupted, so more audio may be missing. '
              : 'Capture was interrupted, so some audio may be missing. ')}
          </>}
        Notes can cover only the saved transcript. Retranscription cannot restore missing sound.
        {errorText && <> {errorText}</>}
      </p>
      <Button type="button" variant="outline" size="sm" className="shrink-0" disabled={saving}
        onClick={() => void setReviewed(true)}>Mark reviewed</Button>
    </div>;
  }

  return <div className="flex shrink-0 flex-wrap items-center gap-x-2 border-b border-border px-4 py-2 text-xs text-muted-foreground">
    <p className="min-w-0">
      {level === 'reviewed' && 'Capture problems reviewed'}
      {level === 'reviewed' && (counted ? '. ' : '.')}
      {counted
        ? <LossSentence summary={summary} onJump={onJump} verb="" className="text-xs" />
        : level === 'information' && 'Capture was incomplete, but no missing audio was counted.'}
      {errorText && <> {errorText}</>}
    </p>
    {level === 'reviewed' && <Button type="button" variant="ghost" size="sm" className="h-7 px-2" disabled={saving}
      onClick={() => void setReviewed(false)}>Undo</Button>}
  </div>;
}
