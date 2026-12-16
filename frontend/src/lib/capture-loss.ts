import type { CaptureDetails, CaptureLossEvent, RecordingOutcome } from './recording-outcome';

/** Losses shorter than this in total are reported, not flagged. */
export const CAPTURE_LOSS_ATTENTION_MS = 1_000;

/**
 * How a meeting's capture state is shown.
 * - `none`: capture was complete.
 * - `information`: a short counted loss only; a quiet note, no banner, not in "needs attention".
 * - `attention`: a long loss, an interruption, or an older recording without amounts.
 * - `reviewed`: an `attention` meeting that someone marked as reviewed.
 */
export type CaptureLossLevel = 'none' | 'information' | 'attention' | 'reviewed';

export interface CaptureLossFacts {
  incomplete: boolean;
  reviewed: boolean;
  /** Total lost time in ms; `null` for recordings saved before amounts were stored. */
  lostMs: number | null;
  /** Capture was incomplete for a reason other than counted sample loss. */
  otherGaps: boolean;
}

export function captureLossLevel({ incomplete, reviewed, lostMs, otherGaps }: CaptureLossFacts): CaptureLossLevel {
  if (!incomplete) return 'none';
  const serious = lostMs == null || !Number.isFinite(lostMs) || otherGaps || lostMs >= CAPTURE_LOSS_ATTENTION_MS;
  if (!serious) return 'information';
  return reviewed ? 'reviewed' : 'attention';
}

export function captureLossFromOutcome(outcome: Partial<RecordingOutcome> | null | undefined): CaptureLossFacts {
  const details = outcome?.capture_details;
  return {
    incomplete: outcome?.capture_incomplete === true,
    reviewed: Boolean(outcome?.capture_reviewed_at),
    lostMs: typeof details?.lost_ms === 'number' ? details.lost_ms : null,
    otherGaps: details?.other_capture_gaps === true,
  };
}

export interface CaptureLossRow {
  capture_incomplete?: boolean;
  capture_lost_ms?: number | null;
  capture_other_gaps?: boolean;
  capture_reviewed?: boolean;
}

export function captureLossFromRow(row: CaptureLossRow): CaptureLossFacts {
  return {
    incomplete: row.capture_incomplete === true,
    reviewed: row.capture_reviewed === true,
    lostMs: typeof row.capture_lost_ms === 'number' ? row.capture_lost_ms : null,
    otherGaps: row.capture_other_gaps === true,
  };
}

/** Lost time: three decimals under a second, one decimal under a minute, then minutes and seconds. */
export function formatLostAudio(ms: number): string {
  const value = Math.max(0, ms);
  if (value < 1_000) return `${(value / 1_000).toFixed(3)} s`;
  if (value < 60_000) {
    const seconds = Math.round(value / 100) / 10;
    return seconds >= 60 ? '1 min' : `${seconds.toFixed(1)} s`;
  }
  const total = Math.round(value / 1_000);
  const minutes = Math.floor(total / 60);
  const seconds = total % 60;
  return seconds ? `${minutes} min ${seconds} s` : `${minutes} min`;
}

/** Recording position as mm:ss, or h:mm:ss from one hour on. */
export function formatCapturePosition(ms: number): string {
  const total = Math.max(0, Math.floor(ms / 1_000));
  const hours = Math.floor(total / 3_600);
  const minutes = Math.floor(total / 60) % 60;
  const seconds = total % 60;
  const pad = (value: number) => String(value).padStart(2, '0');
  return hours ? `${hours}:${pad(minutes)}:${pad(seconds)}` : `${pad(minutes)}:${pad(seconds)}`;
}

export const captureSourceLabel: Record<CaptureLossEvent['source'], string> = {
  microphone: 'the microphone',
  system: "the other participants' audio",
};

/** Plain names for the inputs that lost audio, in a fixed order. */
export function captureLossInputs(events: readonly CaptureLossEvent[]): string | null {
  const sources = (['microphone', 'system'] as const).filter(source => events.some(event => event.source === source));
  return sources.length ? sources.map(source => captureSourceLabel[source]).join(' and ') : null;
}

export interface CaptureLossSummary {
  lostMs: number | null;
  /** Listed losses, earliest first. */
  events: CaptureLossEvent[];
  /** Places after the first, including the ones not listed. */
  morePlaces: number;
  /** Places counted but not listed. */
  omitted: number;
  inputs: string | null;
}

export function captureLossSummary(details: CaptureDetails | null | undefined): CaptureLossSummary {
  const events = [...(details?.loss_events ?? [])].sort((a, b) => a.position_ms - b.position_ms);
  const omitted = Math.max(0, details?.loss_events_omitted ?? 0);
  return {
    lostMs: typeof details?.lost_ms === 'number' ? details.lost_ms : null,
    events,
    morePlaces: Math.max(0, events.length - 1) + omitted,
    omitted,
    inputs: captureLossInputs(events),
  };
}

export const morePlacesLabel = (count: number) => `${count} more ${count === 1 ? 'place' : 'places'}`;
