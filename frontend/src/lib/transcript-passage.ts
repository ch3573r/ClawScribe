/** Matches the backend limit; longer selections fall back to the clicked row. */
export const MAX_PASSAGE_SEGMENTS = 20;

export interface TranscriptPassage {
  transcriptIds: string[];
  selectedText?: string;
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
