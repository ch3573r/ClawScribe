import { useCallback, useEffect, useRef, useState } from 'react';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import {
  LOCAL_ONLY_CHANGED_EVENT,
  localOnlyError,
  readLocalOnlyChange,
  type LocalOnlyState,
} from '@/lib/meeting-local-only';

/**
 * Keep on this PC for one meeting or running recording. Reads the stored
 * switch, saves changes, and follows `meeting-local-only-changed` so every view
 * of the same meeting stays in step.
 */
export function useMeetingLocalOnly(meetingId: string | null) {
  const [state, setState] = useState<LocalOnlyState | null>(null);
  const [savingFor, setSavingFor] = useState<string | null>(null);
  const [saveError, setSaveError] = useState<{ meetingId: string; message: string } | null>(null);
  const [revision, setRevision] = useState(0);
  const current = useRef(meetingId);
  current.current = meetingId;
  // Bumped by every load and every change so an older answer never wins.
  const version = useRef(0);

  useEffect(() => {
    if (!meetingId) return;
    let active = true;
    const listener = listen(LOCAL_ONLY_CHANGED_EVENT, event => {
      const change = readLocalOnlyChange(event.payload);
      if (!active || !change || change.meetingId !== meetingId) return;
      version.current++;
      setState({ status: 'ready', meetingId, keep: change.keep });
    }).catch(() => undefined);
    return () => {
      active = false;
      void listener.then(unlisten => unlisten?.());
    };
  }, [meetingId]);

  useEffect(() => {
    setSaveError(null);
    if (!meetingId) {
      setState(null);
      return;
    }
    let active = true;
    const request = ++version.current;
    setState({ status: 'loading', meetingId });
    void invoke<boolean>('get_meeting_local_only', { meetingId })
      .then(keep => {
        if (active && request === version.current) setState({ status: 'ready', meetingId, keep: keep === true });
      })
      .catch((error: unknown) => {
        if (active && request === version.current) setState({ status: 'error', meetingId, error: localOnlyError(error, 'load') });
      });
    return () => { active = false; };
  }, [meetingId, revision]);

  const setKeep = useCallback(async (keep: boolean) => {
    const id = current.current;
    if (!id) return false;
    const request = ++version.current;
    setSavingFor(id);
    setSaveError(null);
    try {
      const stored = await invoke<boolean>('set_meeting_local_only', { meetingId: id, keep });
      if (current.current === id && request === version.current) {
        setState({ status: 'ready', meetingId: id, keep: stored === true });
      }
      return true;
    } catch (error) {
      if (current.current === id) setSaveError({ meetingId: id, message: localOnlyError(error, 'save') });
      return false;
    } finally {
      setSavingFor(value => value === id ? null : value);
    }
  }, []);

  const visible = state && state.meetingId === meetingId ? state : null;
  return {
    state: visible,
    saving: Boolean(meetingId) && savingFor === meetingId,
    saveError: saveError?.meetingId === meetingId ? saveError.message : null,
    setKeep,
    retry: useCallback(() => setRevision(value => value + 1), []),
  };
}
