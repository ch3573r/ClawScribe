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

const usableTime = (seconds?: number): seconds is number =>
  seconds !== undefined && Number.isFinite(seconds) && seconds >= 0 && seconds <= 604800;

export function liveTaskMarkForSegment(
  segments: readonly TranscriptSegmentData[],
  id: string,
  selection?: TranscriptPassage,
): LiveTaskMark | undefined {
  const row = segments.find(segment => segment.id === id);
  if (!row) return;

  let first = row;
  let last = row;
  let text = row.text;
  if (selection?.selectedText?.trim() && selection.transcriptIds.includes(id)) {
    const start = segments.find(segment => segment.id === selection.transcriptIds[0]);
    const end = segments.find(segment => segment.id === selection.transcriptIds.at(-1));
    if (start && end) {
      first = start;
      last = end;
      text = selection.selectedText;
    }
  }

  // Native offsets are relative to recording start. A missing start is not zero;
  // let the backend use the current recording position instead.
  const startSeconds = usableTime(first.timestamp) ? first.timestamp : null;
  const endSeconds = startSeconds !== null && usableTime(last.endTime) && last.endTime >= startSeconds
    ? last.endTime : null;
  return { text, startSeconds, endSeconds };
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
