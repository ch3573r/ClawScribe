import { useEffect, useState } from 'react';
import { recordingService } from '@/services/recordingService';

interface RecordingBinding {
  sessionId: string;
  recordingId: string;
}

/**
 * The ID the saved meeting of the running recording will have. Only an ID that
 * belongs to the current session is used: the one announced by
 * `recording-started`, or, when that event was missed (a reload during the
 * recording), the one `get_recording_state` reports for the same session.
 */
export function activeRecordingId({ isRecording, sessionId, binding, snapshot }: {
  isRecording: boolean;
  sessionId: string | null | undefined;
  binding: RecordingBinding | null | undefined;
  snapshot: RecordingBinding | null | undefined;
}): string | null {
  if (!isRecording || !sessionId) return null;
  if (binding?.sessionId === sessionId && binding.recordingId) return binding.recordingId;
  if (snapshot?.sessionId === sessionId && snapshot.recordingId) return snapshot.recordingId;
  return null;
}

/** {@link activeRecordingId}, asking the core once per session when the start event was missed. */
export function useActiveRecordingId(
  isRecording: boolean,
  sessionId: string | null | undefined,
  binding: RecordingBinding | null | undefined,
): string | null {
  const [snapshot, setSnapshot] = useState<RecordingBinding | null>(null);
  const missed = Boolean(isRecording && sessionId && binding?.sessionId !== sessionId);
  useEffect(() => {
    if (!missed || !sessionId) return;
    let active = true;
    recordingService.getRecordingState().then(state => {
      if (!active || !state.is_recording || state.session_id !== sessionId) return;
      if (typeof state.recording_id === 'string' && state.recording_id) {
        setSnapshot({ sessionId, recordingId: state.recording_id });
      }
    }).catch(() => {
      // Without a confirmed ID the switch stays hidden, as before.
    });
    return () => { active = false; };
  }, [missed, sessionId]);
  return activeRecordingId({ isRecording, sessionId, binding, snapshot });
}
