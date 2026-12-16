import { errorText } from './errorText';

/**
 * Stop commits the meeting first and saves its audio in the background. Until
 * that finishes the library marks the audio as not saved, so every view asks
 * the store in hooks/useAudioSaving.ts before it shows a failed save or
 * "needs attention" for the audio.
 */

/** The core's answer to playback, retranscription, recovery and discard while the audio is saved. */
export const STILL_SAVING_AUDIO = 'The audio is still being saved. Try again when saving has finished.';
/** Shown in place of the player or the failed-audio state. */
export const AUDIO_SAVING_TEXT = 'The audio is still being saved.';
/** The core's stop message while the audio is saved in the background. */
export const STOP_AUDIO_PENDING_MESSAGE = 'Recording saved to the library. The audio is still being saved.';
/** The core's message when the background save failed. */
export const AUDIO_SAVE_FAILED_MESSAGE = 'The audio could not be saved. Open Interrupted recordings to recover it.';
/** The event the core emits once per background save. */
export const AUDIO_FINISHED_EVENT = 'recording-audio-finished';

export interface AudioFinishedPayload {
  meeting_id: string | null;
  audio_saved: boolean;
  audio_save_failed: boolean;
  capture_incomplete: boolean;
  message: string | null;
}

/** Whether a failure is the core's "still being saved" answer. */
export function isStillSavingAudio(error: unknown): boolean {
  return errorText(error, '') === STILL_SAVING_AUDIO;
}

/** A failure text that keeps the core's "still being saved" answer as it is. */
export function audioActionError(error: unknown, fallback: string): string {
  return isStillSavingAudio(error) ? STILL_SAVING_AUDIO : fallback;
}

/** A library row as shown while its audio is being saved: not a failed save. */
export function withAudioSaving<T extends { id: string; audio_save_failed?: boolean }>(
  row: T,
  savingIds: ReadonlySet<string>,
): T & { audio_saving?: boolean } {
  return savingIds.has(row.id) ? { ...row, audio_save_failed: false, audio_saving: true } : row;
}
