'use client';

import { ListTodo, MoreHorizontal } from 'lucide-react';
import { useEffect, useRef, useState, type ReactNode } from 'react';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import { EditableTitle } from '@/components/EditableTitle';
import { ActionIcon } from './ActionIcon';
import { ProjectTags } from './ProjectTags';
import { MeetingExportButtons } from './MeetingExportButtons';
import { ReviewedActions } from './ReviewedActions';
import { DropdownMenu, DropdownMenuContent, DropdownMenuItem, DropdownMenuTrigger } from '@/components/ui/dropdown-menu';
import { Button } from '@/components/ui/button';
import { formatArchiveDate } from '@/lib/archive-review';
import { meetingActionsLabel, meetingActionsText, REVIEWED_ACTIONS_CHANGED, type FollowUpDestination, type MeetingActionsOverview } from '@/lib/meeting-follow-through';
import { getMeetingActionsOverview } from '@/services/meetingActionsService';
import { FollowUpEmail, type FollowUpEmailDraft } from './FollowUpEmail';
import { SavedSeriesReview } from './SeriesPreparation';
import { KeepOnThisPcNote, KeepOnThisPcSwitch } from '@/components/KeepOnThisPc';
import { useMeetingLocalOnly } from '@/hooks/useMeetingLocalOnly';
import { isKept } from '@/lib/meeting-local-only';

export function MeetingHeader({ meeting, title, isEditing, onStartEditing, onFinishEditing, onChange, duration, segmentCount, disabled, getMarkdown, onOpenFolder, attendance, initialActionId, initialActionsOpen, actionRequest, initialSeriesOpen, seriesDestination, emailDraft }: {
  meeting: { id: string; created_at: string; folder_path?: string | null };
  title: string; isEditing: boolean; onStartEditing: () => void; onFinishEditing: () => void;
  onChange: (title: string) => void; duration?: number; segmentCount: number; disabled: boolean;
  getMarkdown: () => Promise<string>; onOpenFolder: () => Promise<void>;
  attendance?: ReactNode;
  initialActionId?: string | null;
  /** Opens the Actions dialog without a saved action to focus, as a suggestion's link does. */
  initialActionsOpen?: boolean;
  actionRequest?: string | null;
  initialSeriesOpen?: boolean;
  seriesDestination?: FollowUpDestination | null;
  emailDraft?: FollowUpEmailDraft | null;
}) {
  const [actionsOpen, setActionsOpen] = useState(!!initialActionId || !!initialActionsOpen);
  const [targetActionId, setTargetActionId] = useState(initialActionId);
  const [seriesOpen, setSeriesOpen] = useState(!!initialSeriesOpen);
  const [emailOpen, setEmailOpen] = useState(false);
  const retainActionFocusRef = useRef(false);
  const overflowRef = useRef<HTMLButtonElement>(null);
  const actionsRef = useRef<HTMLButtonElement>(null);
  const [actionOverview, setActionOverview] = useState<{ meetingId: string; status: MeetingActionsOverview } | null>(null);
  const overview = actionOverview?.meetingId === meeting.id ? actionOverview.status : null;
  const localOnly = useMeetingLocalOnly(meeting.id);
  const kept = isKept(localOnly.state, meeting.id);
  useEffect(() => {
    let active = true;
    let version = 0;
    const refresh = async () => {
      const request = ++version;
      try {
        const markdown = await getMarkdown().catch(() => '');
        const status = await getMeetingActionsOverview(meeting.id, markdown);
        if (active && request === version) setActionOverview({ meetingId: meeting.id, status });
      } catch {
        if (active && request === version) setActionOverview(null);
      }
    };
    const subscriptions = [REVIEWED_ACTIONS_CHANGED, 'summary-job-changed'].map(name =>
      listen<string>(name, ({ payload }) => {
        if (active && payload === meeting.id) void refresh();
      }));
    void Promise.allSettled(subscriptions).then(() => { if (active) void refresh(); });
    return () => {
      active = false;
      for (const subscription of subscriptions) void subscription.then(unlisten => unlisten()).catch(() => {});
    };
  }, [meeting.id, getMarkdown, disabled]);
  useEffect(() => {
    setTargetActionId(initialActionId);
    if (initialActionId || initialActionsOpen) setActionsOpen(true);
  }, [initialActionId, initialActionsOpen, actionRequest]);
  useEffect(() => {
    if (initialSeriesOpen) setSeriesOpen(true);
  }, [initialSeriesOpen]);
  const seconds = Math.max(0, Math.floor(duration || 0));
  const length = seconds >= 3600
    ? `${Math.floor(seconds / 3600)}:${String(Math.floor(seconds / 60) % 60).padStart(2, '0')}:${String(seconds % 60).padStart(2, '0')}`
    : `${Math.floor(seconds / 60)}:${String(seconds % 60).padStart(2, '0')}`;
  return <header className="flex shrink-0 items-center gap-3 border-b border-border bg-card px-5 py-4">
    <div className="min-w-0 flex-1 space-y-1">
      <EditableTitle title={title} isEditing={isEditing} onStartEditing={onStartEditing} onFinishEditing={onFinishEditing} onChange={onChange} disabled={disabled} meetingTitle />
      <div className="flex min-w-0 items-center gap-2 text-xs text-muted-foreground">
        <span className="shrink-0">{formatArchiveDate(meeting.created_at)}</span>
        {seconds > 0 && <><span aria-hidden>·</span><span className="font-mono">{length}</span></>}
        <span aria-hidden>·</span><span className="shrink-0">{segmentCount} segments</span>
        <span aria-hidden>·</span><ProjectTags key={meeting.id} meetingId={meeting.id} compact />
        <span aria-hidden>·</span><KeepOnThisPcSwitch control={localOnly} id="meeting-keep-on-this-pc" />
      </div>
      <KeepOnThisPcNote control={localOnly} id="meeting-keep-on-this-pc" />
    </div>
    {attendance}
    <Button ref={actionsRef} variant="outline" className="shrink-0 tabular-nums" aria-haspopup="dialog"
      aria-label={meetingActionsLabel(overview)} onClick={() => setActionsOpen(true)}>
      <ListTodo aria-hidden />{meetingActionsText(overview)}
    </Button>
    <MeetingExportButtons key={meeting.id} meetingId={meeting.id} meetingTitle={title} meetingCreatedAt={meeting.created_at} disabled={disabled} getMarkdown={getMarkdown}
      onReviewActions={() => setActionsOpen(true)} onReviewEmail={() => setEmailOpen(true)} seriesDestination={seriesDestination}
      keptOnThisPc={kept} />
    <DropdownMenu><DropdownMenuTrigger asChild><ActionIcon ref={overflowRef} label="More meeting actions" className="h-9 w-9 shrink-0"><MoreHorizontal /></ActionIcon></DropdownMenuTrigger>
      <DropdownMenuContent align="end" onCloseAutoFocus={event => {
        if (retainActionFocusRef.current) event.preventDefault();
        retainActionFocusRef.current = false;
      }}>
        <DropdownMenuItem onSelect={() => { retainActionFocusRef.current = true; setSeriesOpen(true); }}>Recurring meeting</DropdownMenuItem>
        <DropdownMenuItem onSelect={() => void navigator.clipboard.writeText(meeting.id)
          .then(() => toast.success('Meeting reference copied.'), () => toast.error('Could not copy the meeting reference.'))}>Copy meeting reference</DropdownMenuItem>
        <DropdownMenuItem disabled={disabled} onSelect={() => { retainActionFocusRef.current = true; onStartEditing(); }}>Rename meeting</DropdownMenuItem>
        {meeting.folder_path && <DropdownMenuItem onSelect={() => void onOpenFolder()}>Open recording folder</DropdownMenuItem>}
      </DropdownMenuContent>
    </DropdownMenu>
    <ReviewedActions key={meeting.id} open={actionsOpen} onOpenChange={open => {
      setActionsOpen(open);
      if (!open) setTargetActionId(null);
    }} meetingId={meeting.id} targetActionId={targetActionId} actionRequest={actionRequest}
      getMarkdown={getMarkdown} onReturnFocus={() => actionsRef.current?.focus()} />
    {seriesOpen && <SavedSeriesReview meetingId={meeting.id} close={() => { setSeriesOpen(false); overflowRef.current?.focus(); }} />}
    {emailOpen && <FollowUpEmail meetingId={meeting.id} initialDraft={emailDraft} close={() => setEmailOpen(false)} />}
  </header>;
}
