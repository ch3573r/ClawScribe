import { VirtualizedTranscriptView } from '@/components/VirtualizedTranscriptView';
import { PermissionWarning } from '@/components/PermissionWarning';
import { LiveConversationMetrics } from '@/components/LiveConversationMetrics';
import { LiveSourceLanguages } from '@/components/LiveSourceLanguages';
import { RecordingCalendarReview } from '@/components/MeetingAttendance';
import { Button } from '@/components/ui/button';
import { ButtonGroup } from '@/components/ui/button-group';
import { Copy } from 'lucide-react';
import { useTranscripts } from '@/contexts/TranscriptContext';
import { useTranscriptionConfig } from '@/contexts/ConfigContext';
import { RecordingStatus, useRecordingState } from '@/contexts/RecordingStateContext';
import { usePermissionCheck } from '@/hooks/usePermissionCheck';
import { useIsLinux } from '@/hooks/usePlatform';
import { useCallback, useEffect, useMemo, useRef, useState, type ReactNode } from 'react';
import { toast } from 'sonner';
import { LIVE_TASK_MARK_LIMIT, liveTaskMarkForSegment, taskMarkError, type TaskMark, type TranscriptPassage } from '@/lib/transcript-passage';
import { addLiveTaskMark, removeLiveTaskMark } from '@/services/meetingActionsService';

/**
 * TranscriptPanel Component
 *
 * Displays transcript content with controls for copying and language settings.
 * Uses TranscriptContext, ConfigContext, and RecordingStateContext internally.
 */

interface TranscriptPanelProps {
  // indicates stop-processing state for transcripts; derived from backend statuses.
  isProcessingStop: boolean;
  isStopping: boolean;
  assistance?: ReactNode;
}

export function TranscriptPanel({
  isProcessingStop,
  isStopping,
  assistance,
}: TranscriptPanelProps) {
  // Contexts
  const { transcripts, copyTranscript } = useTranscripts();
  const { selectedLanguage } = useTranscriptionConfig();
  const { isRecording, isPaused, status, sessionMode, sessionId } = useRecordingState();
  const { checkPermissions, isChecking, hasSystemAudio, hasMicrophone } = usePermissionCheck();
  const isLinux = useIsLinux();
  const isStarting = status === RecordingStatus.STARTING;
  const liveSession = isRecording && sessionMode === 'live' && !isStopping && !isProcessingStop ? sessionId : null;
  const savingTask = useRef(false);
  const [markTaskBusy, setMarkTaskBusy] = useState(false);

  // Convert transcripts to segments for virtualized view
  const segments = useMemo(() =>
    transcripts.map(t => ({
      id: t.id,
      timestamp: t.audio_start_time ?? Number.NaN,
      endTime: t.audio_end_time,
      text: t.text,
      confidence: t.confidence,
      speaker: t.speaker,
    })),
    [transcripts]
  );

  type SessionMarks = { sessionId: string; entries: { mark: TaskMark; rowIds: readonly string[] }[] };
  const [marks, setMarks] = useState<SessionMarks | null>(null);
  const marksRef = useRef<SessionMarks | null>(null);
  const active = useRef({ sessionId: liveSession, segments });
  active.current = { sessionId: liveSession, segments };
  const mounted = useRef(false);
  const undoToasts = useRef(new Map<string, string>());
  const removing = useRef(new Set<string>());
  const taskMarksBySegment = useMemo(() => {
    const bySegment = new Map<string, TaskMark[]>();
    if (marks?.sessionId === liveSession) {
      for (const { mark, rowIds } of marks.entries) {
        for (const id of rowIds) {
          const row = bySegment.get(id) ?? [];
          row.push(mark);
          bySegment.set(id, row);
        }
      }
    }
    return bySegment;
  }, [liveSession, marks]);

  useEffect(() => {
    mounted.current = true;
    return () => { mounted.current = false; };
  }, []);
  useEffect(() => () => {
    for (const [id, owner] of undoToasts.current) {
      if (owner === liveSession) {
        toast.dismiss(id);
        undoToasts.current.delete(id);
      }
    }
  }, [liveSession]);

  const removeTaskMark = useCallback(async (id: string, session = active.current.sessionId) => {
    if (!session || active.current.sessionId !== session || removing.current.has(id)) return;
    removing.current.add(id);
    try {
      await removeLiveTaskMark(session, id);
      if (undoToasts.current.delete(id)) toast.dismiss(id);
      const previous = marksRef.current;
      if (mounted.current && previous?.sessionId === session) {
        const next = { sessionId: session, entries: previous.entries.filter(entry => entry.mark.id !== id) };
        marksRef.current = next;
        setMarks(next);
      }
    } catch (error) {
      if (mounted.current) toast.error(taskMarkError(error, 'Could not remove the task mark'));
    } finally {
      removing.current.delete(id);
    }
  }, []);

  const markTask = useCallback(async (segmentId: string, _anchor: HTMLButtonElement, selection?: TranscriptPassage) => {
    const { sessionId: session, segments: currentSegments } = active.current;
    if (!session || savingTask.current) return;
    const passage = liveTaskMarkForSegment(currentSegments, segmentId, selection);
    if (!passage) return;
    const previous = marksRef.current;
    if (previous?.sessionId === session && previous.entries.some(entry => entry.rowIds.some(id => passage.rowIds.includes(id)))) {
      toast.error('Part of this passage is already marked as a task');
      return;
    }
    savingTask.current = true;
    setMarkTaskBusy(true);
    try {
      const mark = await addLiveTaskMark(session, passage.mark);
      if (!mounted.current || active.current.sessionId !== session) return;
      const latest = marksRef.current;
      const next = { sessionId: session, entries: [...(latest?.sessionId === session ? latest.entries : []), { mark, rowIds: passage.rowIds }] };
      marksRef.current = next;
      setMarks(next);
      undoToasts.current.set(mark.id, session);
      const forgetToast = () => { undoToasts.current.delete(mark.id); };
      toast.success('Marked as task', {
        description: next.entries.length === LIVE_TASK_MARK_LIMIT ? `This recording has reached the ${LIVE_TASK_MARK_LIMIT}-task-mark limit.` : undefined,
        id: mark.id, onAutoClose: forgetToast, onDismiss: forgetToast,
        action: { label: 'Undo', onClick: () => { void removeTaskMark(mark.id, session); } },
      });
    } catch (error) {
      if (mounted.current) toast.error(taskMarkError(error, 'Could not mark this passage as a task'));
    } finally {
      savingTask.current = false;
      if (mounted.current) setMarkTaskBusy(false);
    }
  }, [removeTaskMark]);

  const header = (
    <div className="flex flex-col gap-2 p-4">
      <div className="flex justify-center">
        <ButtonGroup>
          {transcripts.length > 0 && (
            <Button variant="outline" size="sm" onClick={copyTranscript} title="Copy transcript">
              <Copy />
              <span className="hidden md:inline">Copy</span>
            </Button>
          )}
        </ButtonGroup>
      </div>
      {isRecording && sessionId && <RecordingCalendarReview key={sessionId} sessionId={sessionId} disabled={isStopping || isProcessingStop} />}
      {isRecording && sessionMode === 'live' && sessionId && (
        <div className="mx-auto w-full max-w-[750px] empty:hidden">
          <LiveConversationMetrics sessionId={sessionId} />
        </div>
      )}
      {isRecording && sessionMode === 'live' && sessionId && selectedLanguage === 'auto' && (
        <LiveSourceLanguages key={sessionId} sessionId={sessionId} />
      )}
    </div>
  );

  const permissionWarning = !isRecording && !isStarting && !isChecking && !isLinux && (
    <div className="flex justify-center px-4 pt-4">
      <PermissionWarning
        hasMicrophone={hasMicrophone}
        hasSystemAudio={hasSystemAudio}
        onRecheck={checkPermissions}
        isRechecking={isChecking}
      />
    </div>
  );

  return (
    <div className="min-w-0 w-full border-r border-border bg-card">
      {isRecording && sessionMode === 'audio_only' ? (
        <div className="h-full overflow-y-auto pb-20">
          <div className="sticky top-0 z-10 bg-card">{header}</div>
          <div className="mx-auto w-2/3 max-w-[750px]">
            {assistance}
            <div role="status" className="py-12 text-center">
              <h2 className="font-semibold">Recording audio</h2>
              <p className="mt-2 text-sm text-muted-foreground">Live transcription is off. Your audio is being saved; transcribe it from the saved meeting when ready.</p>
            </div>
          </div>
        </div>
      ) : (
        <VirtualizedTranscriptView
          header={header}
          beforeTranscript={<>{permissionWarning}{assistance}</>}
          contentClassName="mx-auto w-2/3 max-w-[750px]"
          segments={segments}
          isRecording={isRecording || isStarting}
          isPaused={isPaused}
          isProcessing={isProcessingStop}
          isStopping={isStopping}
          enableStreaming={isRecording}
          showConfidence={true}
          onMarkTask={liveSession ? markTask : undefined}
          markTaskBusy={markTaskBusy}
          taskMarksBySegment={taskMarksBySegment}
          onRemoveTaskMark={liveSession ? removeTaskMark : undefined}
        />
      )}
    </div>
  );
}
