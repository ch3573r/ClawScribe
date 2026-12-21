"use client"
import { useSidebar } from "@/components/Sidebar/SidebarProvider";
import { useState, useEffect, useCallback, useMemo, useRef, Suspense } from "react";
import type { MeetingDetails as MeetingDetailsData, MeetingSummary } from "@/types";
import { readMeetingSummary } from '@/lib/meeting-summary';
import PageContent from "./page-content";
import { useRouter, useSearchParams } from "next/navigation";
import { invoke } from "@tauri-apps/api/core";
import { LoaderIcon } from "lucide-react";
import { Button } from "@/components/ui/button";
import { usePaginatedTranscripts } from "@/hooks/usePaginatedTranscripts";
import { listen } from '@tauri-apps/api/event';
import type { SummaryJobSnapshot } from '@/lib/summary-job-status';
import { createSummaryUpdates } from '@/lib/summary-updates';
import { emptyLiveTranscriptMessage, meetingRecoveryWarning, type CaptureDetails, type RecordingOutcome } from '@/lib/recording-outcome';
import { AUDIO_FINISHED_EVENT, type AudioFinishedPayload } from '@/lib/audio-saving';
import { useAudioSaving } from '@/hooks/useAudioSaving';
import { formatLostAudio } from '@/lib/capture-loss';
import { CaptureLossNotice } from '@/components/MeetingDetails/CaptureLossNotice';

const emptySummaryView: {
  snapshot: SummaryJobSnapshot | null;
  content: MeetingSummary | null;
  contentKey: string;
} = { snapshot: null, content: null, contentKey: 'null' };

function MeetingDetailsContent() {
  const searchParams = useSearchParams() ?? new URLSearchParams();
  const meetingId = searchParams.get('id');
  const evidenceToken = searchParams.get('evidence');
  const fromArchive = searchParams.get('from') === 'archive';
  const archiveAction = searchParams.get('archiveAction');
  const { currentMeeting, setCurrentMeeting, refetchMeetings } = useSidebar();
  const router = useRouter();
  const [meetingDetails, setMeetingDetails] = useState<MeetingDetailsData | null>(null);
  const [{ snapshot: summaryJob, content: meetingSummary }, setSummaryView] = useState(emptySummaryView);
  const summaryUpdates = useMemo(() => meetingId && meetingId !== 'intro-call' ? createSummaryUpdates(meetingId) : null, [meetingId]);
  const [error, setError] = useState<string | null>(null);
  const [statusUnavailable, setStatusUnavailable] = useState(false);
  const [capture, setCapture] = useState<{ meetingId: string; outcome: RecordingOutcome; details: CaptureDetails | null } | null>(null);
  const setCaptureReviewed = useCallback((id: string, reviewedAt: string | null) => {
    setCapture(current => current?.meetingId === id
      ? { ...current, outcome: { ...current.outcome, capture_reviewed_at: reviewedAt } }
      : current);
  }, []);

  useEffect(() => {
    let active = true;
    const refresh = async () => {
      if (!meetingId) return;
      try {
        const outcome = await invoke<RecordingOutcome | null>('get_recording_outcome', { meetingId });
        if (active) {
          setCapture(outcome ? { meetingId, outcome, details: outcome.capture_details ?? null } : null);
          setStatusUnavailable(false);
        }
      } catch {
        if (active) setStatusUnavailable(true);
      }
    };
    void refresh();
    const refreshMeeting = (event: { payload: { meeting_id: string } }) => {
      if (event.payload.meeting_id === meetingId) void refresh();
    };
    const subscriptions = [
      listen('retranscription-complete', refreshMeeting),
      listen('transcript-text-edited', refreshMeeting),
      listen('transcript-files-synchronized', refreshMeeting),
      listen<AudioFinishedPayload>(AUDIO_FINISHED_EVENT, event => {
        if (!meetingId || event.payload?.meeting_id !== meetingId) return;
        // Clear the old "not saved" mark at once so the banner does not flash
        // before the stored outcome is read again.
        if (event.payload.audio_saved) {
          setCapture(current => current?.meetingId === meetingId
            ? { ...current, outcome: { ...current.outcome, audio_save_failed: false } }
            : current);
        }
        void refresh();
      }),
    ];
    return () => {
      active = false;
      subscriptions.forEach(subscription => void subscription.then(unlisten => unlisten()).catch(() => {}));
    };
  }, [meetingId]);
  const audioSaving = useAudioSaving(meetingId);
  const recoveryMessage = useMemo(() => {
    if (statusUnavailable) return 'Recording status could not be checked. Check the transcript before generating notes.';
    const outcome = capture?.meetingId === meetingId ? capture.outcome : null;
    return outcome ? meetingRecoveryWarning(outcome, { audioSaving }) : null;
  }, [statusUnavailable, capture, meetingId, audioSaving]);

  // Use pagination hook for efficient transcript loading
  const {
    metadata,
    segments,
    timelineSegments,
    timelineComplete,
    transcripts,
    isLoading: isLoadingTranscript,
    isLoadingMore,
    hasMore,
    totalCount,
    loadedCount,
    loadMore,
    refetch,
    retry,
    patchTranscriptText,
    revealSource,
    updateSpeaker,
    applySpeakerToMatching,
    error: transcriptError,
  } = usePaginatedTranscripts({ meetingId: meetingId || '' });

  const currentMeetingTitle =
    metadata && currentMeeting?.id === metadata.id ? currentMeeting.title : undefined;

  // Sync meeting metadata from pagination hook to meeting details state
  const syncedMetadata = useRef<typeof metadata>(null);
  useEffect(() => {
    if (!metadata || metadata.id !== meetingId || meetingId === 'intro-call') {
      // If invalid meeting ID, don't sync
      return;
    }

    // Metadata read from the database is authoritative once per load. Later runs
    // come from transcript pagination or edits and must keep a title that was
    // renamed since, instead of reverting to the loaded one.
    const loaded = syncedMetadata.current !== metadata;
    syncedMetadata.current = metadata;
    if (loaded) setCurrentMeeting({ id: metadata.id, title: metadata.title });
    setMeetingDetails((prev) => ({
      id: metadata.id,
      title: loaded || prev?.id !== metadata.id ? metadata.title : currentMeetingTitle ?? prev.title,
      created_at: metadata.created_at,
      updated_at: metadata.updated_at,
      transcripts: transcripts, // Paginated transcripts from hook
      folder_path: metadata.folder_path, // For retranscription feature
    }));
  }, [metadata, transcripts, meetingId, currentMeetingTitle, setCurrentMeeting]);

  // Extract fetchMeetingDetails for use in child components (now refetches via hook)
  const fetchMeetingDetails = useCallback(async () => {
    if (!meetingId || meetingId === 'intro-call') {
      return;
    }

    // The usePaginatedTranscripts hook automatically refetches when meetingId changes
    // This function is kept for compatibility with onMeetingUpdated callback
  }, [meetingId]);

  // Reset states when meetingId changes (prevent race conditions)
  useEffect(() => {
    setMeetingDetails(null);
    setError(null);
  }, [meetingId]);

  useEffect(() => {
    setSummaryView(emptySummaryView);
    if (!summaryUpdates) {
      console.warn("No valid meeting ID in URL - meetingId:");
      setError("No meeting selected");
      return;
    }
    return summaryUpdates.subscribe(snapshot => {
      if (snapshot.status === 'unavailable') {
        setSummaryView(previous => ({ ...previous, snapshot: { ...previous.snapshot, ...snapshot } }));
        return;
      }
      // Progress and transcript events can change metadata without changing
      // the notes. Keep the editor model and its block array in that case.
      const content = readMeetingSummary(snapshot.data).summary;
      const contentKey = JSON.stringify(content);
      setSummaryView(previous => ({
        snapshot,
        contentKey,
        content: previous.contentKey === contentKey ? previous.content : content,
      }));
    });
  }, [summaryUpdates]);

  // A failed read replaces the page only while there is nothing to show yet.
  const loadError = error ?? (meetingDetails?.id === meetingId ? null : transcriptError);
  if (loadError) {
    return (
      <div className="flex h-full items-center justify-center">
        <div className="text-center">
          <p className="text-destructive mb-4">{loadError}</p>
          <Button onClick={() => router.push('/')}>
            Go back
          </Button>
        </div>
      </div>
    );
  }

  // Show the full-page spinner only for the initial load. Post-processing
  // refetches must keep PageContent mounted so completion benchmark dialogs
  // are not destroyed as soon as retranscription/diarization finishes.
  if (!summaryUpdates || !meetingDetails || meetingDetails.id !== meetingId) {
    return <div className="flex h-full items-center justify-center">
      <LoaderIcon className="animate-spin size-6 " />
    </div>;
  }

  return <div className="flex h-full min-h-0 flex-col">
    {recoveryMessage && <div role="alert" className="shrink-0 border-b border-warning-border/40 bg-warning px-4 py-3 text-sm text-foreground">
      <strong>Meeting needs review. </strong>{recoveryMessage}
    </div>}
    {transcriptError && <div role="alert" className="flex shrink-0 items-center justify-between gap-3 border-b border-warning-border/40 bg-warning px-4 py-2 text-sm text-foreground">
      <span>Part of this meeting could not be loaded.</span>
      <Button variant="outline" size="sm" onClick={() => void retry()}>Try again</Button>
    </div>}
    {capture?.meetingId === meetingId && capture.details && <RecordingCaptureDetails details={capture.details} />}
    <div className="min-h-0 flex-1 [container-name:meeting-details] [container-type:size]"><PageContent
    key={meetingDetails.id}
    meeting={meetingDetails}
    evidenceToken={evidenceToken}
    savedSourceToken={searchParams.get('savedSource')}
    fromArchive={fromArchive}
    archiveAction={archiveAction}
    actionId={searchParams.get('actionId')}
    actionRequest={searchParams.get('actionRequest')}
    summaryData={meetingSummary}
    summaryJob={summaryJob}
    subscribeToSummary={summaryUpdates.subscribe}
    refreshSummary={summaryUpdates.refresh}
    onSummaryAdopted={(version, markdown, hasPrevious) => {
      // Replace the failed snapshot before refreshing. A failed read keeps
      // the last known content, which must now be the committed excerpts.
      setSummaryView(previous => {
        if (previous.snapshot?.recovery_version !== version) return previous;
        const content = { markdown };
        return {
          snapshot: { status: 'completed', data: content, has_previous_result: hasPrevious },
          content, contentKey: JSON.stringify(content),
        };
      });
      summaryUpdates.refresh();
    }}
    onMeetingUpdated={async () => {
      // Refetch meeting details to get updated title from backend
      await fetchMeetingDetails();
      // Refetch meetings list to update sidebar
      await refetchMeetings();
    }}
    onRefetchTranscripts={refetch}
    onPatchTranscriptText={patchTranscriptText}
    onRevealTranscript={revealSource}
    onUpdateTranscriptSpeaker={updateSpeaker}
    onApplySpeakerToMatching={applySpeakerToMatching}
    // Pagination props for efficient transcript loading
    segments={segments}
    timelineSegments={timelineSegments}
    timelineComplete={timelineComplete}
    hasMore={hasMore}
    isLoadingTranscript={isLoadingTranscript && !loadedCount}
    isLoadingMore={isLoadingMore}
    totalCount={totalCount}
    emptyLiveMessage={capture?.meetingId === meetingId ? emptyLiveTranscriptMessage(capture?.details?.empty_live_transcript ?? null) : null}
    loadedCount={loadedCount}
    onLoadMore={loadMore}
    captureNotice={capture?.meetingId === meetingId ? jump => <CaptureLossNotice meetingId={capture.meetingId}
      outcome={capture.outcome} onJump={jump}
      onReviewedChange={reviewedAt => setCaptureReviewed(capture.meetingId, reviewedAt)} /> : undefined}
  /></div></div>;
}

function RecordingCaptureDetails({ details }: { details: CaptureDetails }) {
  // Lost audio is shown by CaptureLossNotice. Quiet periods are reported only
  // for recordings that store amounts: older ones counted 15-second stretches,
  // which happen whenever one person speaks.
  const longest = details.longest_system_silence_ms ?? 0;
  const quiet = details.lost_ms != null && details.system_silence_periods > 0 && longest > 0;
  const notes = [
    quiet ? (details.system_silence_periods === 1
      ? `The other participants' audio was silent for ${formatLostAudio(longest)}.`
      : `The other participants' audio was silent ${details.system_silence_periods} times, the longest for ${formatLostAudio(longest)}.`)
      : null,
  ].filter(Boolean);
  // The engine name has no full stop of its own, so it gets one before any note.
  const text = [details.backend ? `${details.backend}${notes.length ? '.' : ''}` : null, ...notes].filter(Boolean).join(' ');
  return text
    ? <p className="shrink-0 border-b border-border px-4 py-2 text-xs text-muted-foreground">{text}</p>
    : null;
}

export default function MeetingDetails() {
  return (
    <Suspense fallback={
      <div className="flex h-full items-center justify-center">
        <LoaderIcon className="animate-spin size-6" />
      </div>
    }>
      <MeetingDetailsContent />
    </Suspense>
  );
}
