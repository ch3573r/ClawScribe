import { VirtualizedTranscriptView } from '@/components/VirtualizedTranscriptView';
import { PermissionWarning } from '@/components/PermissionWarning';
import { LiveConversationMetrics } from '@/components/LiveConversationMetrics';
import { LiveSourceLanguages } from '@/components/LiveSourceLanguages';
import { TaskMarkBadge } from '@/components/TaskMarkBadge';
import type { TranscriptSegmentData } from '@/types';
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
import { LIVE_TASK_MARK_LIMIT, TASK_MARK_MISSING, liveTaskMarkForSegment, taskMarkError, taskMarkOverlaps, type TaskMark, type TranscriptPassage } from '@/lib/transcript-passage';
import { addLiveTaskMark, listLiveTaskMarks, removeLiveTaskMark } from '@/services/meetingActionsService';

/**
 * TranscriptPanel Component
 *
 * Displays transcript content with controls for copying and language settings.
 * Uses TranscriptContext, ConfigContext, and RecordingStateContext internally.
 */

export type SessionMark = { mark: TaskMark; rowIds?: readonly string[] };
type SessionMarks = { sessionId: string; entries: SessionMark[] };

function liveMarkMatches(entry: SessionMark, row: TranscriptSegmentData) {
  // A hydrated mark has persisted times but not the original live row IDs.
  return entry.rowIds && entry.rowIds.length > 0 ? entry.rowIds.includes(row.id) : taskMarkOverlaps(entry.mark, row);
}

export function indexLiveTaskMarks(
  segments: readonly TranscriptSegmentData[],
  entries: readonly SessionMark[],
): { taskMarksBySegment: Map<string, TaskMark[]>; unmatchedMarks: TaskMark[] } {
  const bySegment = new Map<string, TaskMark[]>();
  const unmatchedMarks: TaskMark[] = [];
  if (entries.length === 0) return { taskMarksBySegment: bySegment, unmatchedMarks };

  const segmentIds = new Set<string>();
  let isMonotonicTimed = true;
  let prevStart = -Infinity;
  const prefixMaxEnd = new Array<number>(segments.length);
  let runningMaxEnd = -Infinity;

  for (let i = 0; i < segments.length; i++) {
    const row = segments[i];
    segmentIds.add(row.id);
    const start = row.timestamp;
    if (!Number.isFinite(start) || start < 0 || start < prevStart) {
      isMonotonicTimed = false;
    } else {
      prevStart = start;
      const end = row.endTime !== undefined && Number.isFinite(row.endTime) && row.endTime > start ? row.endTime : start;
      if (end > runningMaxEnd) runningMaxEnd = end;
      prefixMaxEnd[i] = runningMaxEnd;
    }
  }

  const attach = (id: string, mark: TaskMark) => {
    const matches = bySegment.get(id);
    if (matches) matches.push(mark);
    else bySegment.set(id, [mark]);
  };

  for (const entry of entries) {
    if (entry.rowIds && entry.rowIds.length > 0) {
      let matched = false;
      const seen = entry.rowIds.length > 1 ? new Set<string>() : null;
      for (const id of entry.rowIds) {
        if (!segmentIds.has(id)) continue;
        if (seen) {
          if (seen.has(id)) continue;
          seen.add(id);
        }
        attach(id, entry.mark);
        matched = true;
      }
      if (!matched) unmatchedMarks.push(entry.mark);
      continue;
    }

    let matched = false;
    if (isMonotonicTimed && segments.length > 0) {
      const mark = entry.mark;
      const lower = mark.start_seconds;
      const upper = mark.end_seconds !== null && mark.end_seconds > lower ? mark.end_seconds : lower;
      let lo = 0;
      let hi = segments.length;
      while (lo < hi) {
        const mid = (lo + hi) >>> 1;
        if (prefixMaxEnd[mid] < lower) lo = mid + 1;
        else hi = mid;
      }
      for (let i = lo; i < segments.length; i++) {
        const row = segments[i];
        if (row.timestamp > upper) break;
        if (taskMarkOverlaps(mark, row)) {
          attach(row.id, mark);
          matched = true;
        }
      }
    } else {
      for (const row of segments) {
        if (taskMarkOverlaps(entry.mark, row)) {
          attach(row.id, entry.mark);
          matched = true;
        }
      }
    }
    if (!matched) unmatchedMarks.push(entry.mark);
  }

  return { taskMarksBySegment: bySegment, unmatchedMarks };
}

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

  const [marks, setMarks] = useState<SessionMarks | null>(null);
  const marksRef = useRef<SessionMarks | null>(null);
  const [load, setLoad] = useState<{ sessionId: string; loading: boolean; error: boolean } | null>(null);
  const [loadRevision, reloadMarks] = useState(0);
  const loading = Boolean(liveSession && (load?.sessionId !== liveSession || load.loading));
  const loadFailed = Boolean(liveSession && load?.sessionId === liveSession && load.error);
  const marksReady = marks?.sessionId === liveSession && !loading && !loadFailed;
  const active = useRef({ sessionId: liveSession, segments, marksReady });
  active.current = { sessionId: liveSession, segments, marksReady };
  const panelRef = useRef<HTMLDivElement>(null);
  const mounted = useRef(false);
  const undoToasts = useRef(new Map<string, string>());
  const removing = useRef(new Set<string>());
  const [removingIds, setRemovingIds] = useState<ReadonlySet<string>>(new Set());
  const { taskMarksBySegment, unmatchedMarks } = useMemo(() => {
    if (marks?.sessionId !== liveSession || marks.entries.length === 0) {
      return { taskMarksBySegment: new Map<string, TaskMark[]>(), unmatchedMarks: [] as TaskMark[] };
    }
    return indexLiveTaskMarks(segments, marks.entries);
  }, [liveSession, marks, segments]);

  useEffect(() => {
    if (!liveSession) return;
    let activeLoad = true;
    const sessionId = liveSession;
    setLoad(previous => ({ sessionId, loading: true, error: previous?.sessionId === sessionId && previous.error }));
    void listLiveTaskMarks(sessionId).then(entries => {
      if (!activeLoad || active.current.sessionId !== sessionId) return;
      const previous = marksRef.current;
      const known = new Map(previous?.sessionId === sessionId ? previous.entries.map(entry => [entry.mark.id, entry.rowIds]) : []);
      const snapshot = { sessionId, entries: entries.map(mark => ({ mark, rowIds: known.get(mark.id) })) };
      marksRef.current = snapshot;
      setMarks(snapshot);
      setLoad({ sessionId, loading: false, error: false });
    }).catch(() => {
      if (activeLoad && active.current.sessionId === sessionId) setLoad({ sessionId, loading: false, error: true });
    });
    return () => { activeLoad = false; };
  }, [liveSession, loadRevision]);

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

  const focusTranscriptPanel = useCallback(() => panelRef.current?.focus({ preventScroll: true }), []);
  const removeTaskMark = useCallback(async (id: string, onRemoved?: () => void, session = active.current.sessionId) => {
    const isCurrent = () => mounted.current && active.current.sessionId === session;
    if (!session || !isCurrent() || removing.current.has(id)) return;
    removing.current.add(id);
    setRemovingIds(new Set(removing.current));
    try {
      await removeLiveTaskMark(session, id);
    } catch (error) {
      const message = taskMarkError(error, 'Could not remove the task mark');
      if (message !== TASK_MARK_MISSING) {
        if (isCurrent()) toast.error(message);
        return;
      }
    } finally {
      removing.current.delete(id);
      if (mounted.current) setRemovingIds(new Set(removing.current));
    }
    if (!isCurrent()) return;
    if (undoToasts.current.delete(id)) toast.dismiss(id);
    const previous = marksRef.current;
    if (previous?.sessionId === session) {
      const next = { sessionId: session, entries: previous.entries.filter(entry => entry.mark.id !== id) };
      marksRef.current = next;
      setMarks(next);
    }
    onRemoved?.();
  }, []);

  const markTask = useCallback(async (segmentId: string, _anchor: HTMLButtonElement, selection?: TranscriptPassage) => {
    const { sessionId: session, segments: currentSegments, marksReady } = active.current;
    if (!session || !marksReady || savingTask.current) return;
    const passage = liveTaskMarkForSegment(currentSegments, segmentId, selection);
    if (!passage) return;
    const previous = marksRef.current;
    const selectedIdSet = new Set(passage.rowIds);
    const selectedRows = currentSegments.filter(row => selectedIdSet.has(row.id));
    if (previous?.sessionId === session && previous.entries.some(entry => selectedRows.some(row => liveMarkMatches(entry, row)))) {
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
        action: { label: 'Undo', onClick: () => { void removeTaskMark(mark.id, undefined, session); } },
      });
    } catch (error) {
      if (mounted.current && active.current.sessionId === session) toast.error(taskMarkError(error, 'Could not mark this passage as a task'));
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

  const atLimit = marksReady && (marks?.entries.length ?? 0) >= LIVE_TASK_MARK_LIMIT;
  return (
    <div ref={panelRef} tabIndex={-1} className="min-w-0 w-full border-r border-border bg-card focus-visible:outline-none focus-visible:ring-2 focus-visible:ring-inset focus-visible:ring-ring">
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
          beforeTranscript={<>{permissionWarning}{assistance}
            {loadFailed ? <div className="flex items-center gap-2 text-sm text-muted-foreground" role="status">
              Could not load task marks.
              <Button type="button" variant="outline" size="sm" disabled={loading} aria-busy={loading} onClick={() => {
                if (liveSession && !loading) {
                  setLoad({ sessionId: liveSession, loading: true, error: true });
                  reloadMarks(value => value + 1);
                }
              }}>Try again</Button>
            </div> : loading && <p role="status" className="text-xs text-muted-foreground">Loading task marks…</p>}
            {atLimit && <p role="status" className="text-xs text-muted-foreground">This recording has reached the limit of {LIVE_TASK_MARK_LIMIT} task marks.</p>}
            {marksReady && unmatchedMarks.length > 0 && <div className="flex flex-wrap gap-1 py-1">
              {unmatchedMarks.map(mark => <TaskMarkBadge key={mark.id} mark={mark} showPreview busy={removingIds.has(mark.id)}
                onRemove={removeTaskMark} onRemoved={focusTranscriptPanel} />)}
            </div>}
          </>}
          contentClassName="mx-auto w-2/3 max-w-[750px]"
          segments={segments}
          isRecording={isRecording || isStarting}
          isPaused={isPaused}
          isProcessing={isProcessingStop}
          isStopping={isStopping}
          enableStreaming={isRecording}
          showConfidence={true}
          onMarkTask={liveSession ? markTask : undefined}
          markTaskBusy={markTaskBusy || !marksReady || atLimit}
          taskMarksBySegment={taskMarksBySegment}
          removingTaskMarks={removingIds}
          onRemoveTaskMark={marksReady ? removeTaskMark : undefined}
        />
      )}
    </div>
  );
}
