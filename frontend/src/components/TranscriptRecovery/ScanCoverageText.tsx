import { describeScanCoverage, type DiskScan } from '@/lib/interruptedRecordings';

/** Shown while the wider scan that Scan again starts is running. */
export const THOROUGH_SCAN_TEXT = 'Checking all recording folders. This can take up to 30 seconds.';

/**
 * What the last recovery scan did not look at: one line, then each recordings
 * folder that could not be read and why. Spans only, so it fits inside a
 * paragraph (the Settings row description).
 */
export function ScanCoverageText({ coverage, id }: {
  coverage: Pick<DiskScan, 'truncated' | 'incomplete' | 'unreachableRoots'> | null | undefined;
  id?: string;
}) {
  const note = describeScanCoverage(coverage);
  if (!note) return null;
  return (
    <span id={id} className="block">
      <span className="block">{note.summary}</span>
      {note.folders.map(entry => (
        <span key={entry.folder} className="block break-words">
          <span className="break-all text-foreground">{entry.folder}</span>: {entry.problem}
        </span>
      ))}
    </span>
  );
}
