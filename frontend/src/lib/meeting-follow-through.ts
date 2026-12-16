import { markdownToPlainText } from "./clipboard-format";
import { calendarLinkFromEvent, type MeetingCalendarLink } from "./meetingCalendar";
import type { UpcomingEntry } from "@/hooks/useUpcomingEvents";

export type FollowUpDestination = "planner" | "todo" | "email";
export const SERIES_REVIEW_CHANGED = "clawscribe-series-review-changed";
export const REVIEWED_ACTIONS_CHANGED = "reviewed-actions-changed";
export const MICROSOFT_EXPORT_SETTINGS = "/settings?tab=ms365";
export const SERIES_NOTES_LIMIT = 2000;

export function upcomingSeriesLink({ event, sourceId }: UpcomingEntry): MeetingCalendarLink | null {
  return event.seriesId && event.start
    ? calendarLinkFromEvent({ ...event, sourceId, attendees: [] })
    : null;
}

interface DraftSummary {
  markdown?: string;
  structured_meeting_output?: {
    executive_summary?: string;
    decisions?: { decision?: string }[];
  };
}

export function draftSeriesNotes(data: DraftSummary | null, current: string): string | null {
  const structured = data?.structured_meeting_output;
  const plain = (text: unknown) => typeof text === "string" ? markdownToPlainText(text).trim() : "";
  const decisions = Array.isArray(structured?.decisions)
    ? [...new Set(structured.decisions.map(item => plain(item?.decision)).filter(Boolean))]
    : [];
  const summary = plain(structured?.executive_summary) || plain(data?.markdown);
  const sections = [
    decisions.length ? `Decisions\n${decisions.map(decision => `- ${decision}`).join("\n")}` : "",
    summary ? `Summary\n${summary}` : "",
  ].filter(Boolean);
  const draft = sections.join("\n\n");
  const prefix = current.trimEnd() ? `${current.trimEnd()}\n\n` : "";
  const available = SERIES_NOTES_LIMIT - prefix.length;
  if (!draft || current.includes(draft) || available < (decisions.length ? 13 : 9)) return null;
  const excerpt = draft.length > available
    ? `${draft.slice(0, available - 1).replace(/[\uD800-\uDBFF]$/u, "").trimEnd()}…`
    : draft;
  return prefix + excerpt;
}

export interface SeriesPreferences {
  language: string | null;
  includeApprovedNotes: boolean;
  destination: FollowUpDestination | null;
}

export interface OpenAction {
  id: string;
  title: string;
  owner: string | null;
  dueDate: string | null;
  /** The due value as written when it is not a date. Present only when the core sent it. */
  dueText?: string;
  sourceKey: string | null;
  done: boolean;
  /** An action item in the notes that is neither saved nor dismissed. Its `id`
   * is the suggestion ID that Accept and Dismiss send back. */
  suggested: boolean;
  /** Where this saved action was exported ("Planner", "Microsoft To Do"). Such
   * an action is changed and completed there. Always empty on a suggestion. */
  exportedTo: string[];
}

export interface OpenActionRow {
  meetingId: string;
  meetingTitle: string;
  createdAt: string;
  action: OpenAction;
}

export interface ActionExportGroup {
  meetingId: string;
  meetingTitle: string;
  actionIds: string[];
}

export interface MeetingActionsOverview {
  openCount: number;
  hasSuggestions: boolean;
  /** Open action items in the notes that are neither saved nor dismissed. */
  suggestedCount: number;
}

/** The Actions button text: "Actions (2) · 3 suggested". */
export function meetingActionsText(overview: MeetingActionsOverview | null) {
  if (!overview) return "Actions";
  const suggested = overview.suggestedCount > 0 ? ` · ${overview.suggestedCount} suggested` : "";
  return `Actions (${overview.openCount})${suggested}`;
}

/** The Actions button's accessible name, without the visual separator. */
export function meetingActionsLabel(overview: MeetingActionsOverview | null) {
  return meetingActionsText(overview).replace(" · ", ", ");
}

/** Core errors the Open actions view answers by reloading the list. */
export const SUGGESTION_GONE = "This suggestion is no longer in the notes. Reload the actions.";
export const EXPORTED_LOCKED = "This task is now in Microsoft 365. Change or complete it there.";
export const EXPORT_HISTORY_UNAVAILABLE = "Could not check where this task was exported. Try again.";

const SUGGESTION_ID_PREFIX = "suggested:";

/** A suggested row's ID ("suggested:<localId>:<titleHash>") never names a saved action. */
export function isSuggestedActionId(id: string | null | undefined) {
  return !!id?.startsWith(SUGGESTION_ID_PREFIX);
}

/** Where a saved action was exported; empty for suggestions and actions kept here. */
export function exportedDestinations(action: Pick<OpenAction, "suggested" | "exportedTo">): readonly string[] {
  return action.suggested ? [] : action.exportedTo ?? [];
}

/** The line shown on an exported action, in the meeting dialog and in Open actions. */
export function exportedActionNotice(destinations: readonly string[]) {
  return `Now in ${destinations.join(" and ")}. Change or complete it there.`;
}

/** Only open, saved actions that still live here can be exported. */
export function canSelectForExport(action: Pick<OpenAction, "done" | "suggested" | "exportedTo">) {
  return !action.done && !action.suggested && exportedDestinations(action).length === 0;
}

export function actionRowKey(meetingId: string, actionId: string) {
  return JSON.stringify([meetingId, actionId]);
}

export function groupSelectedActions(rows: readonly OpenActionRow[], selected: ReadonlySet<string>) {
  const groups = new Map<string, ActionExportGroup>();
  for (const { meetingId, meetingTitle, action } of rows) {
    if (!canSelectForExport(action) || !selected.has(actionRowKey(meetingId, action.id))) continue;
    let group = groups.get(meetingId);
    if (!group) {
      group = { meetingId, meetingTitle, actionIds: [] };
      groups.set(meetingId, group);
    }
    group.actionIds.push(action.id);
  }
  return [...groups.values()];
}

export interface SeriesOccurrence {
  meetingId: string;
  title: string;
  startsAt: string;
  approvedNotes: string | null;
  actions: OpenAction[];
}

/** Opens the meeting's Actions dialog, focused on a saved action. A suggestion
 * has no saved action to focus, so its link opens the dialog alone, which
 * offers "Add summary suggestions". */
export function meetingActionUrl(meetingId: string, actionId: string, fromArchive = true) {
  const query = new URLSearchParams({ id: meetingId, archiveAction: "actions" });
  if (!isSuggestedActionId(actionId)) query.set("actionId", actionId);
  if (fromArchive) query.set("from", "archive");
  return `/meeting-details?${query}`;
}
