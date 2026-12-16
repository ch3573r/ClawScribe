import { captureLossLevel } from './capture-loss';
import { AUDIO_SAVING_TEXT, STOP_AUDIO_PENDING_MESSAGE } from './audio-saving';
import { recordingOutcome, recordingRecoveryMessage } from './recording-outcome';

/** The fields of `recording-stopped` that decide the notice after Stop. */
export interface RecordingStopFacts {
  recording_mode?: 'live' | 'audio_only';
  audio_save_failed?: boolean;
  /** `null` while the audio is still being saved. */
  audio_saved?: boolean | null;
  /** The audio is being saved in the background; `recording-audio-finished` follows. */
  audio_pending?: boolean;
  capture_incomplete?: boolean;
  /** Missing audio in ms; `null` for an unknown amount. */
  capture_lost_ms?: number | null;
  other_capture_gaps?: boolean;
  recording_files_incomplete?: boolean;
  transcription_incomplete?: boolean;
  transcript_count?: number;
}

export interface RecordingStopNotice {
  tone: 'success' | 'warning';
  title: string;
  description: string;
}

/**
 * The toast after Stop saved a meeting. Missing audio is mentioned only when
 * the capture-loss rule says the meeting needs attention; a short loss is
 * shown quietly on the meeting page instead. A pending audio save is not a
 * failed one.
 */
export function recordingStopNotice(payload: RecordingStopFacts, liveSegments: number): RecordingStopNotice {
  const pending = payload.audio_pending === true;
  const captureAttention = captureLossLevel({
    incomplete: payload.capture_incomplete === true,
    reviewed: false,
    lostMs: typeof payload.capture_lost_ms === 'number' ? payload.capture_lost_ms : null,
    otherGaps: payload.other_capture_gaps === true,
  }) === 'attention';
  const audioSaved = pending || typeof payload.audio_saved !== 'boolean' ? undefined : payload.audio_saved;
  const recovery = recordingRecoveryMessage(recordingOutcome(payload), audioSaved, {
    includeCapture: captureAttention,
    audioPending: pending,
  });
  if (recovery) {
    return {
      tone: 'warning',
      title: 'Meeting saved with warnings',
      description: pending ? `${recovery} ${AUDIO_SAVING_TEXT}` : recovery,
    };
  }
  if (pending) return { tone: 'success', title: 'Recording saved', description: STOP_AUDIO_PENDING_MESSAGE };
  return {
    tone: 'success',
    title: 'Recording saved',
    description: payload.recording_mode === 'audio_only'
      ? 'Audio saved. Open the meeting and choose Transcribe when ready.'
      : `${payload.transcript_count ?? liveSegments} transcript segments saved.`,
  };
}
