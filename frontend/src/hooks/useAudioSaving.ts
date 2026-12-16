import { useEffect, useSyncExternalStore } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { AUDIO_FINISHED_EVENT, type AudioFinishedPayload } from '@/lib/audio-saving';

/**
 * One store of the meetings whose audio is being saved in the background, so
 * the meeting page, the Meetings list and the stop notice agree. It follows
 * the core's events and checks again when a view opens; while a save runs it
 * also checks every few seconds in case an event was missed.
 */

/** A fallback check while a save runs, in case an event was missed. */
const RECHECK_MS = 10_000;

const EMPTY: ReadonlySet<string> = new Set();
let saving: ReadonlySet<string> = EMPTY;
const subscribers = new Set<() => void>();
let request = 0;
let stopListening: (() => void) | null = null;
let timer: ReturnType<typeof setTimeout> | null = null;

function publish(next: ReadonlySet<string>) {
  if (next.size === saving.size && [...next].every(id => saving.has(id))) {
    // Unchanged while a save still runs: keep checking, or a missed event would leave it marked forever.
    schedule();
    return;
  }
  saving = next.size ? next : EMPTY;
  subscribers.forEach(notify => notify());
  schedule();
}

function schedule() {
  if (timer) clearTimeout(timer);
  timer = null;
  if (saving.size && subscribers.size) timer = setTimeout(() => { void refreshAudioSaving(); }, RECHECK_MS);
}

/** Ask the core which meetings are saving audio now. A newer change wins over an older answer. */
export async function refreshAudioSaving(): Promise<void> {
  const latest = ++request;
  try {
    const ids = await invoke<string[]>('get_meetings_saving_audio');
    if (latest !== request) return;
    publish(new Set(Array.isArray(ids) ? ids.filter(id => typeof id === 'string') : []));
  } catch {
    // Keep what is known; the next event or check corrects it.
    if (latest === request) schedule();
  }
}

/** Stop reported that this meeting's audio is still being saved. */
export function markAudioSaving(meetingId: string | null | undefined) {
  if (!meetingId || saving.has(meetingId)) return;
  request++;
  publish(new Set([...saving, meetingId]));
}

/** The background save of this meeting has ended. */
export function markAudioFinished(meetingId: string | null | undefined) {
  request++;
  if (meetingId && saving.has(meetingId)) publish(new Set([...saving].filter(id => id !== meetingId)));
}

function start() {
  let disposed = false;
  const subscriptions = [
    listen<AudioFinishedPayload>(AUDIO_FINISHED_EVENT, ({ payload }) => {
      markAudioFinished(payload?.meeting_id);
      void refreshAudioSaving();
    }),
    listen<{ audio_pending?: boolean; meeting_id?: string | null }>('recording-stopped', ({ payload }) => {
      if (!payload?.audio_pending) return;
      markAudioSaving(payload.meeting_id);
      // A short save can end before this event arrives; the core's answer is the current state.
      void refreshAudioSaving();
    }),
  ];
  for (const subscription of subscriptions) {
    void subscription.then(unlisten => { if (disposed) unlisten(); }).catch(() => {});
  }
  stopListening = () => {
    disposed = true;
    for (const subscription of subscriptions) void subscription.then(unlisten => unlisten()).catch(() => {});
  };
}

function subscribe(notify: () => void) {
  subscribers.add(notify);
  if (!stopListening) start();
  schedule();
  return () => {
    subscribers.delete(notify);
    if (subscribers.size) return;
    stopListening?.();
    stopListening = null;
    if (timer) clearTimeout(timer);
    timer = null;
  };
}

const snapshot = () => saving;
const serverSnapshot = () => EMPTY;

/** Meeting IDs whose audio is being saved. Checks again when a view opens. */
export function useMeetingsSavingAudio(): ReadonlySet<string> {
  const ids = useSyncExternalStore(subscribe, snapshot, serverSnapshot);
  useEffect(() => { void refreshAudioSaving(); }, []);
  return ids;
}

/** Whether this meeting's audio is being saved. */
export function useAudioSaving(meetingId: string | null | undefined): boolean {
  const ids = useMeetingsSavingAudio();
  return Boolean(meetingId && ids.has(meetingId));
}

