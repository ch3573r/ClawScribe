import type { TranscriptSegmentData } from '@/types';

/** Matches the backend limit; longer selections fall back to the clicked row. */
export const MAX_PASSAGE_SEGMENTS = 20;

export interface TranscriptPassage {
  transcriptIds: string[];
  selectedText?: string;
}

export interface LiveTaskMark {
  text: string;
  startSeconds: number | null;
  endSeconds: number | null;
}

export const LIVE_TASK_MARK_LIMIT = 100;

export interface TaskMark {
  id: string;
  start_seconds: number;
  end_seconds: number | null;
}

const usableTime = (seconds?: number): seconds is number =>
  seconds !== undefined && Number.isFinite(seconds) && seconds >= 0 && seconds <= 604800;

/** Mirror the native text cap in Unicode characters, keeping whole words when possible. */
function cappedTaskText(text: string): string {
  const clean = text.replace(/[\t\n\r]/g, ' ').replace(/\p{Cc}/gu, '').trim().replace(/\s+/gu, ' ');
  const chars = Array.from(clean);
  if (chars.length <= 2000) return clean;
  const prefix = chars.slice(0, 2000).join('');
  if (chars[2000] === ' ' || prefix.endsWith(' ')) return prefix.trimEnd();
  const boundary = prefix.lastIndexOf(' ');
  return boundary < 0 ? prefix : prefix.slice(0, boundary);
}

export function taskMarkError(error: unknown, fallback: string): string {
  const message = error instanceof Error ? error.message : error;
  return message === `A recording can have at most ${LIVE_TASK_MARK_LIMIT} task marks.` ||
    message === 'This recording has ended.' || message === 'This task mark no longer exists.' ? message : fallback;
}

/** Offsets are half-open for timed rows so marks don't attach to the next utterance at a shared boundary. */
export function taskMarkOverlaps(mark: TaskMark, row: Pick<TranscriptSegmentData, 'timestamp' | 'endTime'>): boolean {
  const start = row.timestamp;
  if (!Number.isFinite(start) || start < 0) return false;
  const end = row.endTime !== undefined && Number.isFinite(row.endTime) && row.endTime > start ? row.endTime : start;
  if (mark.end_seconds === null || mark.end_seconds <= mark.start_seconds) {
    return start === mark.start_seconds || (start < mark.start_seconds && end > mark.start_seconds);
  }
  return start < mark.end_seconds && (start >= mark.start_seconds || end > mark.start_seconds);
}

export function liveTaskMarkForSegment(
  segments: readonly TranscriptSegmentData[],
  id: string,
  selection?: TranscriptPassage,
): { mark: LiveTaskMark; rowIds: readonly string[] } | undefined {
  const row = segments.find(segment => segment.id === id);
  if (!row) return;

  let first = row;
  let last = row;
  let text = row.text;
  let rowIds: readonly string[] = [id];
  if (selection?.selectedText?.trim() && selection.transcriptIds.includes(id)) {
    const start = segments.find(segment => segment.id === selection.transcriptIds[0]);
    const end = segments.find(segment => segment.id === selection.transcriptIds.at(-1));
    if (start && end) {
      first = start;
      last = end;
      text = selection.selectedText;
      rowIds = selection.transcriptIds;
    }
  }
  text = cappedTaskText(text);
  if (!text) return;

  // Native offsets are relative to recording start. A missing start is not zero;
  // let the backend use the current recording position instead.
  const startSeconds = usableTime(first.timestamp) ? first.timestamp : null;
  const endSeconds = startSeconds !== null && usableTime(last.endTime) && last.endTime >= startSeconds
    ? last.endTime : null;
  return { mark: { text, startSeconds, endSeconds }, rowIds };
}

/** Read only words in segment paragraphs, not timestamps, speaker labels or controls. */
export function selectedTranscriptPassage(
  root: HTMLElement,
  selection = root.ownerDocument.getSelection(),
): TranscriptPassage | undefined {
  if (!selection || selection.isCollapsed || selection.rangeCount !== 1) return;
  const range = selection.getRangeAt(0);
  if (!root.contains(range.startContainer) || !root.contains(range.endContainer)) return;

  const rows = Array.from(root.querySelectorAll<HTMLElement>('[data-segment-id]'));
  const parts: string[] = [];
  let first = -1;
  let last = -1;
  rows.forEach((row, index) => {
    const paragraph = row.querySelector('[data-passage-text]');
    if (!paragraph || !range.intersectsNode(paragraph)) return;
    const slice = root.ownerDocument.createRange();
    slice.selectNodeContents(paragraph);
    if (range.compareBoundaryPoints(range.START_TO_START, slice) > 0) {
      slice.setStart(range.startContainer, range.startOffset);
    }
    if (range.compareBoundaryPoints(range.END_TO_END, slice) < 0) {
      slice.setEnd(range.endContainer, range.endOffset);
    }
    const text = slice.toString().trim();
    if (!text) return;
    parts.push(text);
    if (first < 0) first = index;
    last = index;
  });
  if (first < 0 || last - first + 1 > MAX_PASSAGE_SEGMENTS) return;
  return {
    transcriptIds: rows.slice(first, last + 1).map(row => row.dataset.segmentId!),
    selectedText: parts.join(' '),
  };
}
