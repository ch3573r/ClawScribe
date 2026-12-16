export interface CaptureLossEvent {
  /** Position on the recording timeline, matching playback and transcript times. */
  position_ms: number;
  lost_ms: number;
  /** Exact amount in 48 kHz frames of the affected source. */
  lost_samples: number;
  source: 'microphone' | 'system';
  /** Where in the capture path the samples were lost; internal, for diagnostics. */
  place: 'capture_buffer' | 'microphone_gap' | 'mixer_queue' | 'mixer_late' | 'mixer_overflow';
}

export interface CaptureDetails {
  dropped_samples: number;
  system_silence_periods: number;
  backend: string | null;
  unfinished_segments: number;
  empty_live_transcript: 'no_speech_detected' | 'no_text_recognized' | 'incomplete' | null;
  /** Total lost time in ms; null or absent for recordings saved before amounts were stored. */
  lost_ms?: number | null;
  loss_events?: CaptureLossEvent[];
  loss_events_omitted?: number;
  /** Incomplete for a reason other than counted loss: a source disconnected, a stall or a failed write. */
  other_capture_gaps?: boolean;
  longest_system_silence_ms?: number;
}

export interface RecordingOutcome {
  audio_save_failed: boolean;
  transcription_incomplete: boolean;
  capture_incomplete?: boolean;
  recording_files_incomplete?: boolean;
  recovery_files_elsewhere?: boolean;
  capture_details?: CaptureDetails | null;
  /** When the capture problems were marked reviewed (RFC 3339, UTC). */
  capture_reviewed_at?: string | null;
}

export function recordingOutcome(value?: Partial<RecordingOutcome> | null): RecordingOutcome {
  return {
    audio_save_failed: value?.audio_save_failed === true,
    transcription_incomplete: value?.transcription_incomplete === true,
    capture_incomplete: value?.capture_incomplete === true,
    recording_files_incomplete: value?.recording_files_incomplete === true,
    recovery_files_elsewhere: value?.recovery_files_elsewhere === true,
    ...(value?.capture_details ? { capture_details: value.capture_details } : {}),
    ...(value?.capture_reviewed_at ? { capture_reviewed_at: value.capture_reviewed_at } : {}),
  };
}

export function emptyLiveTranscriptMessage(reason: CaptureDetails['empty_live_transcript']) {
  switch (reason) {
    case 'no_speech_detected':
      return 'Live transcription detected no speech. Play the recording to check what was captured.';
    case 'no_text_recognized':
      return 'Live transcription processed speech but returned no text. Check the recording and try retranscribing.';
    case 'incomplete':
      return 'The live transcript ended empty after a capture or transcription problem. Check the audio before retranscribing.';
    default:
      return null;
  }
}

export function recordingBlocksAutoSummary(value?: Partial<RecordingOutcome> | null): boolean {
  return value?.audio_save_failed === true || value?.transcription_incomplete === true;
}

/**
 * Recovery text for a saved meeting. Pass `includeCapture: false` where the
 * capture loss is shown by its own notice with amount and position, and
 * `audioPending` while the audio is still being saved in the background.
 */
export function recordingRecoveryMessage(
  value: RecordingOutcome,
  audioSaved?: boolean,
  { includeCapture = true, audioPending = false }: { includeCapture?: boolean; audioPending?: boolean } = {},
): string | null {
  const messages: string[] = [];
  if (value.recovery_files_elsewhere) {
    messages.push('Audio could not be fully saved on the computer where this meeting was recorded. Its recovery files were not included in this backup. Recover the audio on that computer, then back it up again.');
  } else if (value.audio_save_failed) {
    messages.push('Audio could not be fully saved. Check disk space and use Retranscribe to recover the available audio. Keep the meeting recovery files.');
  }
  if (value.capture_incomplete && includeCapture) {
    messages.push('Some audio was lost during capture. Notes can cover only the saved transcript. Retranscription cannot restore missing sound.');
  }
  if (value.transcription_incomplete && !value.recovery_files_elsewhere) {
    const remaining = value.capture_details?.unfinished_segments ?? 0;
    messages.push('The live transcript is incomplete.');
    if (remaining > 0) {
      messages.push(`Stop left ${remaining} speech ${remaining === 1 ? 'segment' : 'segments'} unfinished.`);
    }
    if (audioPending && !value.audio_save_failed) {
      messages.push('Use Retranscribe when the audio has been saved.');
    } else if (audioSaved) {
      messages.push(remaining > 0
        ? 'Use Retranscribe to process the saved audio.'
        : 'Use Retranscribe to process the saved audio before relying on notes or exports.');
    } else if (audioSaved === false && !value.audio_save_failed) {
      messages.push('Audio was not kept.');
    } else if (!value.audio_save_failed) {
      messages.push('If audio is available, use Retranscribe before relying on notes or exports.');
    }
  }
  if (value.recording_files_incomplete && !value.recovery_files_elsewhere) {
    messages.push('Some recording details or transcript backup files could not be saved. Review the library transcript and keep the meeting folder.');
  }
  return messages.length ? messages.join(' ') : null;
}

/**
 * The review banner of a saved meeting. While the audio is still being saved
 * in the background, the library's "audio not saved" mark is not a failure.
 */
export function meetingRecoveryWarning(value: RecordingOutcome, { audioSaving = false }: { audioSaving?: boolean } = {}): string | null {
  const shown = audioSaving ? { ...value, audio_save_failed: false } : value;
  // Capture loss has its own notice with amount, position and review.
  const warning = recordingRecoveryMessage(shown, undefined, { includeCapture: false, audioPending: audioSaving });
  return warning && recordingBlocksAutoSummary(shown) ? `${warning} Automatic notes are paused.` : warning;
}
