/**
 * "Keep on this PC" for one meeting. The app core stores the switch and refuses
 * every outbound action for a kept meeting; the UI shows the state, disables the
 * actions that would be refused and passes the core's fixed texts through.
 */

export const LOCAL_ONLY_CHANGED_EVENT = 'meeting-local-only-changed';

export const LOCAL_ONLY_LABEL = 'Keep on this PC';
export const LOCAL_ONLY_EXPLANATION =
  'Nothing from this meeting is sent anywhere outside this PC. The built-in model and a model server on this PC still work.';
export const LOCAL_ONLY_REASON = 'Keep on this PC is on for this meeting.';

/** Fixed refusals from the app core, shown exactly as they arrive. */
export const KEPT_ON_THIS_PC = 'Keep on this PC is on for this meeting, so nothing was sent. Turn it off on the meeting page to allow this.';
export const LOCAL_ONLY_UNREADABLE = 'Could not check Keep on this PC for this meeting, so nothing was sent.';
const AUTOMATIC_SKIP_PREFIX = 'Kept on this PC: no notes were requested from ';

const LOAD_FAILED = 'Could not load Keep on this PC.';
const SAVE_FAILED = 'Could not save Keep on this PC.';

export type LocalOnlyChanged = { meetingId: string; keep: boolean };

export type LocalOnlyState =
  | { status: 'loading'; meetingId: string }
  | { status: 'ready'; meetingId: string; keep: boolean }
  | { status: 'error'; meetingId: string; error: string };

/** The payload of `meeting-local-only-changed`, or null when it is malformed. */
export function readLocalOnlyChange(payload: unknown): LocalOnlyChanged | null {
  if (!payload || typeof payload !== 'object') return null;
  const { meetingId, keep } = payload as Record<string, unknown>;
  return typeof meetingId === 'string' && meetingId && typeof keep === 'boolean' ? { meetingId, keep } : null;
}

/** The core's own error text for a load or save, or the fixed fallback. */
export function localOnlyError(error: unknown, action: 'load' | 'save'): string {
  return typeof error === 'string' && error.trim() ? error : action === 'load' ? LOAD_FAILED : SAVE_FAILED;
}

/** True when the meeting is known to be kept. Loading and errors do not disable actions. */
export function isKept(state: LocalOnlyState | null | undefined, meetingId: string | null | undefined): boolean {
  return Boolean(state && meetingId && state.meetingId === meetingId && state.status === 'ready' && state.keep);
}

/**
 * Refusals that already name their reason and action. A caller shows them as
 * the whole message instead of a generic failure title.
 */
export function fixedRefusal(error: unknown): string | null {
  // The core rejects with a string; a service wrapper may carry it in an Error.
  const text = error instanceof Error ? error.message : error;
  return typeof text === 'string' && isFixedText(text) ? text : null;
}

function isFixedText(error: string): boolean {
  return error === KEPT_ON_THIS_PC
    || error === LOCAL_ONLY_UNREADABLE
    || error.startsWith(AUTOMATIC_SKIP_PREFIX)
    || error.startsWith('Automatic notes are paused: ')
    || error.startsWith('Automatic notes are unavailable with Antigravity');
}
