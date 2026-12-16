import { invoke } from "@tauri-apps/api/core";
import type { MeetingActionsOverview, OpenAction } from "@/lib/meeting-follow-through";
import type { LiveTaskMark, TaskMark, TranscriptPassage } from "@/lib/transcript-passage";

export async function listMeetingTaskMarks(meetingId: string) {
  return invoke<TaskMark[]>('list_meeting_task_marks', { meetingId });
}

export async function listLiveTaskMarks(sessionId: string) {
  return invoke<TaskMark[]>('list_live_task_marks', { sessionId });
}

export function removeMeetingTaskMark(meetingId: string, markId: string) {
  return invoke<void>('remove_meeting_task_mark', { meetingId, markId });
}

export function addLiveTaskMark(sessionId: string, mark: LiveTaskMark) {
  return invoke<TaskMark>('add_live_task_mark', { sessionId, ...mark });
}

export function removeLiveTaskMark(sessionId: string, id: string) {
  return invoke<void>('remove_live_task_mark', { sessionId, id });
}

export interface PassageTaskDraft {
  title: string;
  owner: string | null;
  dueDate: string | null;
  details: string | null;
}

export const LOCAL_ONLY_DRAFT_BLOCKED = 'Automatic task drafts cannot use the saved provider because its destination is not verified as local.';

export async function draftTaskFromPassage(meetingId: string, passage: TranscriptPassage, model: string, modelName: string, requestId: string, allowRemote: boolean): Promise<PassageTaskDraft> {
  const { due_date, ...draft } = await invoke<Omit<PassageTaskDraft, 'dueDate'> & { due_date: string | null }>('draft_task_from_passage', {
    meetingId, transcriptIds: passage.transcriptIds, selectedText: passage.selectedText ?? null, model, modelName, requestId, allowRemote,
  });
  return { ...draft, dueDate: due_date };
}

export function cancelPassageTaskDraft(requestId: string) {
  return invoke<void>('cancel_passage_task_draft', { requestId });
}

export function addTaskFromPassage(meetingId: string, transcriptIds: string[], task: PassageTaskDraft) {
  // This is an append under the write lock, not a replacement of an editor snapshot.
  return invoke<string>('add_task_from_passage', { meetingId, transcriptIds, ...task, expectedRevision: null });
}

type FieldEdit<T> = { from: T; to: T };

export interface ReviewedActionEdit {
  id: string;
  title?: FieldEdit<string>;
  details?: FieldEdit<string | null>;
  owner?: FieldEdit<string | null>;
  dueDate?: FieldEdit<string | null>;
  done?: FieldEdit<boolean>;
}

/** A saved action as the core returns it, without the Open actions list fields. */
export interface SavedAction extends Omit<OpenAction, "suggested" | "exportedTo"> {
  details?: string;
  legacyAction?: { id: string; titleHash: string } | null;
}

export interface SummaryActionEdit {
  localId: string;
  originalTitleHash: string;
  title?: string;
  details?: string;
}

export function getMeetingActionsOverview(meetingId: string, markdown: string) {
  return invoke<MeetingActionsOverview>("get_meeting_actions_overview", { meetingId, markdown });
}

export function editReviewedActions(meetingId: string, edits: ReviewedActionEdit[]) {
  return invoke<SavedAction[]>("edit_reviewed_meeting_actions", { meetingId, edits });
}

/** Change one saved action from Open actions. The core refuses actions that
 * were exported to Microsoft 365. */
export function editOpenReviewedAction(meetingId: string, edit: ReviewedActionEdit) {
  return invoke<SavedAction>("edit_open_reviewed_action", { meetingId, edit });
}

/** Save one suggestion from the notes as a reviewed action. */
export function acceptSuggestedAction(meetingId: string, suggestionId: string) {
  return invoke<SavedAction>("accept_suggested_meeting_action", { meetingId, suggestionId });
}

/** Hide one suggestion from the notes for this meeting. */
export function dismissSuggestedAction(meetingId: string, suggestionId: string) {
  return invoke<void>("dismiss_suggested_meeting_action", { meetingId, suggestionId });
}

export function savePreviewedSummaryActions(meetingId: string, markdown: string, edits: SummaryActionEdit[]) {
  return invoke<SavedAction[]>("save_previewed_summary_actions", { meetingId, markdown, edits });
}
