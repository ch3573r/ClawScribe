import { invoke } from '@tauri-apps/api/core';
import { toast } from 'sonner';

const KNOWN_FAILURE_MESSAGES: Record<string, string | null> = {
  recording_request_expired: null,
  recording_start_busy: 'Recording is busy. Wait for the current operation to finish, then try again.',
  recording_device_preferences_unavailable: 'Could not verify audio device preferences. Open Recording settings and try again.',
  'live_model:missing': 'Download a speech model in Transcription settings.',
  'live_model:downloading': 'The speech model is still downloading. Try again when it finishes.',
  'live_model:load_failed': 'ClawScribe could not load the speech model. Retry or choose another model in Transcription settings.',
  'live_model:unsupported_provider': 'Choose an on-device speech engine in Transcription settings.',
  'live_model:vulkan_runtime_missing': 'Whisper needs a working Vulkan runtime and a compatible device. Update your graphics driver and restart ClawScribe, or choose Parakeet in Transcription settings.',
};

const DEFAULT_FAILURE_DESCRIPTION = 'Check your audio devices and settings, then try starting the recording again.';

function formatCancellationFailure(failure: unknown): string | null {
  const raw = typeof failure === 'string'
    ? failure.trim()
    : failure instanceof Error
      ? failure.message.trim()
      : typeof (failure as { message?: unknown } | null | undefined)?.message === 'string'
        ? ((failure as { message: string }).message).trim()
        : '';
  if (!raw) return DEFAULT_FAILURE_DESCRIPTION;
  if (Object.prototype.hasOwnProperty.call(KNOWN_FAILURE_MESSAGES, raw)) {
    return KNOWN_FAILURE_MESSAGES[raw];
  }
  // Avoid leaking internal machine tokens (e.g. snake_case or namespace:code identifiers) to the user.
  if (!/\s/.test(raw) && /^[a-z0-9_:-]+$/i.test(raw)) {
    return DEFAULT_FAILURE_DESCRIPTION;
  }
  return raw;
}

export async function offerSpeakerDetectionCancellation(error: unknown, retry: () => Promise<unknown>): Promise<void> {
  if (!String(error).toLowerCase().includes('speaker detection')) return;
  const meetingId = await invoke<string | null>('active_speaker_diarization_command');
  if (!meetingId) return;
  let pending = false;
  toast.error('Speaker detection is running', {
    duration: 15000,
    action: {
      label: 'Cancel speaker detection and record',
      onClick: async () => {
        if (pending) return;
        pending = true;
        const notice = toast.loading('Stopping speaker detection. On long meetings the current step can take a few minutes.');
        try {
          await invoke('cancel_speaker_diarization_command', { meetingId });
          const deadline = Date.now() + 5 * 60 * 1000;
          while (await invoke<string | null>('active_speaker_diarization_command') === meetingId) {
            if (Date.now() >= deadline) throw new Error('Speaker detection is still finishing its current step. Recording did not start. Try again in a moment.');
            await new Promise(resolve => setTimeout(resolve, 250));
          }
          await retry();
        } catch (failure) {
          const description = formatCancellationFailure(failure);
          if (description !== null) {
            toast.error('Could not start recording', { description });
          }
        } finally {
          toast.dismiss(notice);
          pending = false;
        }
      },
    },
  });
}
