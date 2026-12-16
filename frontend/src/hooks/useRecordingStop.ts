import { useEffect, useRef } from 'react';
import { useRouter } from 'next/navigation';
import { toast } from 'sonner';
import type { RecordingStoppedPayload } from '@/services/recordingService';
import { recordingStopNotice } from '@/lib/recording-stop-notice';
import { markAudioSaving } from '@/hooks/useAudioSaving';
import { useTranscriptActions } from '@/contexts/TranscriptContext';
import { useSidebar } from '@/components/Sidebar/SidebarProvider';
import { useRecordingState } from '@/contexts/RecordingStateContext';
import { currentRoute } from '@/lib/current-route';
import { errorText } from '@/lib/errorText';
import { clearActiveRecordingCalendar } from '@/lib/meetingCalendar';
import { detectAndCacheSummaryLanguage } from '@/lib/summary-language-preferences';

/** App-wide post-processing for a Stop the native core has already persisted. */
export function useRecordingStop() {
  const { subscribeStopped } = useRecordingState();
  const { transcriptsRef, flushBuffer, clearTranscripts, markMeetingAsSaved } = useTranscriptActions();
  const { refetchMeetings, setIsMeetingActive } = useSidebar();
  const router = useRouter();

  const finish = async (payload: RecordingStoppedPayload, isCurrent: () => boolean) => {
    if (payload.session_id) clearActiveRecordingCalendar(payload.session_id);
    if (!isCurrent()) return;
    setIsMeetingActive(false);
    const meetingId = payload.meeting_id;
    if (!meetingId) {
      toast.error('Could not add recording to the library', { description: errorText(payload.message) });
      return;
    }

    // Capture the stopped session's UI data for summary language detection.
    flushBuffer();
    const transcripts = [...transcriptsRef.current];
    clearTranscripts();
    void markMeetingAsSaved(payload.recording_id ?? meetingId);
    void refetchMeetings();

    const audioOnly = payload.recording_mode === 'audio_only';
    // The meeting page and lists show "still being saved", not a failed save.
    if (payload.audio_pending) markAudioSaving(meetingId);
    const notice = recordingStopNotice(payload, transcripts.length);
    (notice.tone === 'warning' ? toast.warning : toast.success)(notice.title, {
      description: notice.description,
      action: {
        label: 'View meeting',
        onClick: () => router.push(`/meeting-details?id=${meetingId}`),
      },
    });

    try {
      if (!audioOnly) await detectAndCacheSummaryLanguage(meetingId, transcripts.map(line => line.text));
    } catch {
      toast.warning('Could not set the summary language for the saved meeting');
    }

    const route = currentRoute();
    const meetingRoute = `/meeting-details?id=${meetingId}&source=recording`;
    if (isCurrent() && route.path === '/') {
      router.push(meetingRoute);
    } else if (isCurrent() && route.path === '/meeting-details' && route.id === meetingId) {
      router.replace(meetingRoute);
    }
  };

  const latest = useRef(finish);
  latest.current = finish;
  useEffect(() => subscribeStopped((payload, isCurrent) => {
    void latest.current(payload, isCurrent).catch(() => {
      console.warn('Could not finish updating the saved meeting view.');
    });
  }), [subscribeStopped]);
}
