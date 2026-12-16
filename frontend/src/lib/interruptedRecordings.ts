import type { MeetingMetadata } from "@/services/indexedDBService";

/**
 * Interrupted recordings come from two places: the webview's IndexedDB (which
 * holds the live transcript) and the core's scan of the recording folders (which
 * finds what is on disk even when the webview storage is gone or was never
 * written). This module merges them, one entry per recording folder.
 */

/** What the core's scan reports for one folder. */
export interface DiskRecording {
  folder: string;
  title: string | null;
  startedAt: string | null;
  approxDurationSeconds: number | null;
  sizeBytes: number;
  hasTranscript: boolean;
  transcriptLines: number;
  hasCapture: boolean;
  hasAudio: boolean;
  reasons: string[];
  reason: string;
  registeredMeetingId: string | null;
  /** The user asked not to be asked about this recording again. */
  kept: boolean;
}

export type IncompleteReason = "time_limit" | "folder_limit" | "candidate_limit" | "listing_limit";

/** Why the scan stopped before it looked at every folder, and what it left out. */
export interface ScanIncomplete {
  reason: IncompleteReason;
  /** A minimum: folders that were never listed are not counted. */
  foldersNotChecked: number;
  rootsNotChecked: number;
}

export type RootProblem = "missing" | "no_access" | "not_a_plain_folder" | "unavailable";

/** A recordings folder the scan could not read. */
export interface UnreachableRoot {
  folder: string;
  problem: RootProblem;
}

export interface DiskScan {
  recordings: DiskRecording[];
  truncated: boolean;
  incomplete?: ScanIncomplete | null;
  unreachableRoots?: UnreachableRoot[];
  recordingActive: boolean;
  activeCacheId?: string;
  resolvedCacheIds?: string[];
  detachedCacheIds?: string[];
  unverifiedCacheIds?: string[];
  waitingForAudio?: boolean;
}

export type RecoverySource = "browser" | "disk";
export type OfflineTranscriptSaveResult = "library" | "file" | "cancelled";

/** An entry of the recovery list. `disk` is set when the folder is known to the scan. */
export type RecoveryCandidate = MeetingMetadata & {
  source: RecoverySource;
  recordingFolder?: string;
  folderUnverified?: boolean;
  disk?: DiskRecording;
};

export const EMPTY_DISK_SCAN: DiskScan = { recordings: [], truncated: false, recordingActive: false };

const DISK_PREFIX = "disk:";

/** Set by Settings to ask the home page to open the recovery dialog. */
export const RECOVERY_OPEN_REQUEST = "recovery_open_requested";
/** The value that also shows the recordings the user asked not to be asked about. */
export const RECOVERY_OPEN_ALL = "all"; 
/** Tells a Home page that is already shown to open the recovery dialog. */
export const RECOVERY_OPEN_EVENT = "open-interrupted-recordings";

/**
 * Ask the home page to open Interrupted recordings: at once when it is shown,
 * otherwise when it opens next. The caller then navigates to the home page.
 */
export function requestInterruptedRecordings(includeKept = false): void {
  try { sessionStorage.setItem(RECOVERY_OPEN_REQUEST, includeKept ? RECOVERY_OPEN_ALL : "true"); } catch { /* the home page still offers them on start */ }
  try { window.dispatchEvent(new Event(RECOVERY_OPEN_EVENT)); } catch { /* no window outside the app */ }
}

/** A folder path for comparison: slash direction, case and a trailing separator do not matter. */
export function folderKey(path: string | null | undefined): string {
  if (!path) return "";
  const text = path.replace(/\\/g, "/").toLowerCase();
  const trimmed = text.replace(/\/+$/, "");
  return trimmed === "" || trimmed.endsWith(":") ? text : trimmed;
}

export function isDiskCandidateId(meetingId: string): boolean {
  return meetingId.startsWith(DISK_PREFIX);
}

/** Modern cache keys come from the native recording ID. Legacy keys use the browser clock. */
export function hasStableRecordingId(meetingId: string): boolean {
  return /^meeting-[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}$/.test(meetingId);
}

function text(value: unknown): string | null {
  return typeof value === "string" && value.trim() ? value : null;
}

function readRecording(value: unknown): DiskRecording | null {
  if (!value || typeof value !== "object") return null;
  const source = value as Record<string, unknown>;
  const folder = text(source.folder);
  if (!folder) return null;
  return {
    folder,
    title: text(source.title),
    startedAt: text(source.startedAt),
    approxDurationSeconds: typeof source.approxDurationSeconds === "number" ? source.approxDurationSeconds : null,
    sizeBytes: typeof source.sizeBytes === "number" ? source.sizeBytes : 0,
    hasTranscript: source.hasTranscript === true,
    transcriptLines: typeof source.transcriptLines === "number" ? source.transcriptLines : 0,
    hasCapture: source.hasCapture === true,
    hasAudio: source.hasAudio === true,
    reasons: Array.isArray(source.reasons) ? source.reasons.filter((reason): reason is string => typeof reason === "string") : [],
    reason: text(source.reason) ?? "The recording was interrupted",
    registeredMeetingId: text(source.registeredMeetingId),
    kept: source.kept === true,
  };
}

const INCOMPLETE_REASONS: readonly string[] = ["time_limit", "folder_limit", "candidate_limit", "listing_limit"];
const ROOT_PROBLEMS: readonly string[] = ["missing", "no_access", "not_a_plain_folder", "unavailable"];

function count(value: unknown): number {
  return typeof value === "number" && Number.isFinite(value) && value > 0 ? Math.floor(value) : 0;
}

function readIncomplete(value: unknown): ScanIncomplete | null {
  if (!value || typeof value !== "object") return null;
  const source = value as Record<string, unknown>;
  const reason = typeof source.reason === "string" && INCOMPLETE_REASONS.includes(source.reason)
    ? source.reason as IncompleteReason : "time_limit";
  return { reason, foldersNotChecked: count(source.foldersNotChecked), rootsNotChecked: count(source.rootsNotChecked) };
}

function readUnreachableRoot(value: unknown): UnreachableRoot | null {
  if (!value || typeof value !== "object") return null;
  const source = value as Record<string, unknown>;
  const folder = text(source.folder);
  if (!folder) return null;
  const problem = typeof source.problem === "string" && ROOT_PROBLEMS.includes(source.problem)
    ? source.problem as RootProblem : "unavailable";
  return { folder, problem };
}

/** A scan result from the core, tolerating anything unexpected. */
export function readDiskScan(value: unknown): DiskScan {
  if (!value || typeof value !== "object") return EMPTY_DISK_SCAN;
  const source = value as Record<string, unknown>;
  const recordings = Array.isArray(source.recordings)
    ? source.recordings.map(readRecording).filter((recording): recording is DiskRecording => recording !== null)
    : [];
  const resolvedCacheIds = Array.isArray(source.resolvedCacheIds)
    ? source.resolvedCacheIds.filter((id): id is string => typeof id === 'string') : [];
  const activeCacheId = text(source.activeCacheId);
  const detachedCacheIds = Array.isArray(source.detachedCacheIds)
    ? source.detachedCacheIds.filter((id): id is string => typeof id === 'string') : [];
  const unverifiedCacheIds = Array.isArray(source.unverifiedCacheIds)
    ? source.unverifiedCacheIds.filter((id): id is string => typeof id === 'string') : [];
  const incomplete = readIncomplete(source.incomplete);
  const unreachableRoots = Array.isArray(source.unreachableRoots)
    ? source.unreachableRoots.map(readUnreachableRoot).filter((root): root is UnreachableRoot => root !== null) : [];
  return { recordings, truncated: source.truncated === true || incomplete !== null, recordingActive: source.recordingActive === true,
    ...(incomplete ? { incomplete } : {}),
    ...(unreachableRoots.length > 0 ? { unreachableRoots } : {}),
    ...(activeCacheId ? { activeCacheId } : {}),
    ...(resolvedCacheIds.length > 0 ? { resolvedCacheIds } : {}),
    ...(detachedCacheIds.length > 0 ? { detachedCacheIds } : {}),
    ...(unverifiedCacheIds.length > 0 ? { unverifiedCacheIds } : {}),
    ...(source.waitingForAudio === true ? { waitingForAudio: true } : {}) };
}

/** Why a recordings folder could not be checked, in plain words. */
export function describeRootProblem(problem: RootProblem): string {
  switch (problem) {
    case "missing": return "not found; it may be renamed, deleted or on a drive that is not connected";
    case "no_access": return "access denied";
    case "not_a_plain_folder": return "is a link, not a folder";
    default: return "could not be read";
  }
}

const plural = (value: number, one: string, many: string) => `${value} ${value === 1 ? one : many}`;

/**
 * What a scan did not look at, for the recovery dialog and Settings: one line,
 * plus one entry per recordings folder that could not be read. Null when the
 * scan covered everything it was asked to.
 */
export function describeScanCoverage(scan: Pick<DiskScan, "truncated" | "incomplete" | "unreachableRoots"> | null | undefined):
  { summary: string; folders: Array<{ folder: string; problem: string }> } | null {
  if (!scan) return null;
  const incomplete = scan.incomplete ?? (scan.truncated ? { reason: "time_limit" as const, foldersNotChecked: 0, rootsNotChecked: 0 } : null);
  const unreachable = scan.unreachableRoots ?? [];
  if (!incomplete && unreachable.length === 0) return null;
  const parts: string[] = [];
  if (incomplete) {
    const missed = [
      incomplete.foldersNotChecked > 0 ? `at least ${plural(incomplete.foldersNotChecked, "recording folder", "recording folders")}` : "",
      incomplete.rootsNotChecked > 0 ? plural(incomplete.rootsNotChecked, "recordings location", "recordings locations") : "",
    ].filter(Boolean);
    parts.push(missed.length > 0
      ? `The scan stopped early: ${missed.join(" and ")} not checked.`
      : "The scan stopped early, so not every recording folder was checked.");
  }
  if (unreachable.length > 0) {
    parts.push(unreachable.length === 1 ? "One recordings location could not be checked." : `${unreachable.length} recordings locations could not be checked.`);
  }
  return {
    summary: parts.join(" "),
    folders: unreachable.map(root => ({ folder: root.folder, problem: describeRootProblem(root.problem) })),
  };
}

/** What a successful recovery saved, as the core reports it. */
export interface RecoveryResultSummary {
  audioRecoveryStatus?: { status: string } | null;
  transcriptCount?: number;
  savedWithoutAudio?: boolean;
  audioKeptForRetry?: boolean;
}

/**
 * The notice after a recovery. "Needs a retry" is said only when the core
 * reports that the recording files were kept for it.
 */
export function describeRecoveryResult(result: RecoveryResultSummary): { title: string; description: string } {
  const status = result.audioRecoveryStatus?.status;
  const kept = result.audioKeptForRetry === true;
  if (result.savedWithoutAudio === true) {
    return {
      title: "Meeting saved without audio",
      description: kept
        ? "The recording files were kept. You can repair the audio later from the interrupted recordings list."
        : "No audio could be recovered.",
    };
  }
  const description = status === "partial"
    ? "Available audio recovered with gaps. You can transcribe it from the saved meeting."
    : status === "success"
      ? result.transcriptCount === 0
        ? "Audio recovered. You can transcribe it from the saved meeting."
        : "Transcripts and audio recovered"
      : status === "failed"
        ? kept
          ? "Transcripts saved. Audio recovery needs a retry; original recording files were kept."
          : "Transcripts saved. No audio could be recovered."
        : "Transcripts recovered (no audio available)";
  return { title: "Meeting recovered", description };
}

/** A recording found only on disk, shaped like an entry of the browser list. */
export function diskCandidate(recording: DiskRecording): RecoveryCandidate {
  const started = recording.startedAt ? Date.parse(recording.startedAt) : NaN;
  const startTime = Number.isFinite(started) ? started : 0;
  return {
    meetingId: DISK_PREFIX + recording.folder,
    title: recording.title ?? "Untitled recording",
    startTime,
    lastUpdated: startTime,
    transcriptCount: recording.transcriptLines,
    savedToSQLite: false,
    // The list shows "Audio available" for an entry with a folder.
    folderPath: recording.hasAudio ? recording.folder : undefined,
    source: "disk",
    disk: recording,
  };
}

/**
 * One entry per recording folder. An entry known from the browser keeps its own
 * data (it holds the transcript the webview collected) and gets the disk
 * information attached; a folder known only to the scan becomes a disk entry.
 * Entries without a folder stay as they are.
 */
export function mergeRecoveryCandidates(
  browser: Array<MeetingMetadata & { recordingFolder?: string; folderUnverified?: boolean }>,
  disk: DiskRecording[],
): RecoveryCandidate[] {
  const byFolder = new Map(disk.map(recording => [folderKey(recording.folder), recording]));
  const claimed = new Set<string>();
  const merged: RecoveryCandidate[] = browser.map(entry => {
    const { recordingFolder, ...meeting } = entry;
    const key = folderKey(recordingFolder ?? entry.folderPath);
    const recording = key && !entry.folderUnverified ? byFolder.get(key) : undefined;
    if (recording) claimed.add(key);
    return { ...meeting, ...(recordingFolder ? { recordingFolder } : {}), source: "browser" as const, ...(recording ? { disk: recording } : {}) };
  });
  for (const recording of disk) {
    const key = folderKey(recording.folder);
    if (!claimed.has(key)) {
      claimed.add(key);
      merged.push(diskCandidate(recording));
    }
  }
  return merged.sort((a, b) => b.lastUpdated - a.lastUpdated);
}

/** "1 h 5 min", "12 min", "under a minute": an approximate length for the list. */
export function describeDuration(seconds: number | null | undefined): string | null {
  if (typeof seconds !== "number" || !Number.isFinite(seconds) || seconds <= 0) return null;
  if (seconds < 60) return "under a minute";
  const minutes = Math.round(seconds / 60);
  return minutes < 60 ? `${minutes} min` : `${Math.floor(minutes / 60)} h ${minutes % 60} min`;
}

export function describeSize(bytes: number | null | undefined): string | null {
  if (typeof bytes !== "number" || !Number.isFinite(bytes) || bytes <= 0) return null;
  if (bytes < 1024 * 1024) return `${Math.max(1, Math.round(bytes / 1024))} KB`;
  if (bytes < 1024 * 1024 * 1024) return `${Math.round(bytes / (1024 * 1024))} MB`;
  return `${(bytes / (1024 * 1024 * 1024)).toFixed(1)} GB`;
}
