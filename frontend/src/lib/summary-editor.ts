import type { RefObject } from 'react';

const LIMIT_MS = 10_000;

/**
 * The mounted notes editor. Its code loads after the page, so a copy or export
 * started early waits for it instead of leaving the notes out.
 */
export async function readySummaryEditor<T>(editor: RefObject<T | null>, hasSummary: boolean): Promise<T | null> {
  const end = Date.now() + LIMIT_MS;
  while (hasSummary && !editor.current) {
    if (Date.now() >= end) throw new Error('The notes are still loading. Try again.');
    await new Promise(resolve => setTimeout(resolve, 50));
  }
  return editor.current;
}
