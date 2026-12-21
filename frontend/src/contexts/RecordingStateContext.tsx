'use client';

import React, { createContext, useContext, useState, useEffect, useRef, useCallback, useMemo } from 'react';
import { recordingService, type RecordingState as NativeRecordingState, type RecordingStoppedPayload } from '@/services/recordingService';
import { knowledgeService } from '@/services/knowledgeService';
import { recordingIdentity, compareGeneration, sameIdentity, type RecordingIdentity } from '@/lib/recording-identity';
import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import { drainEta } from '@/lib/recording-progress';
export type RecordingMode = 'live' | 'audio_only';

/**
 * Recording state synchronized with backend
 * This context provides a single source of truth for recording state
 * that automatically syncs with the Rust backend, solving:
 * 1. Page refresh desync (backend recording but UI shows stopped)
 * 2. Pause state visibility across components
 * 3. Comprehensive state for future features (reconnection, etc.)
 */

// Recording lifecycle status enum
export enum RecordingStatus {
  IDLE = 'idle',                          // Not recording
  STARTING = 'starting',                  // Initiating recording
  RECORDING = 'recording',                // Active recording
  STOPPING = 'stopping',                  // Stop initiated, waiting for backend
  PROCESSING_TRANSCRIPTS = 'processing',  // Transcription completion wait
  SAVING = 'saving',                      // Saving to database
  COMPLETED = 'completed',                // Successfully saved
  ERROR = 'error'                         // Error occurred
}

interface RecordingState {
  sessionId: string | null;
  sessionMode: RecordingMode;
  isRecording: boolean;           // Is a recording session active
  isPaused: boolean;              // Is the recording paused
  isActive: boolean;              // Is actively recording (recording && !paused)

  // NEW: Lifecycle status
  status: RecordingStatus;
  statusMessage?: string;  // Optional message for current status
  verificationError: string | null;
}

interface RecordingStateContextType extends RecordingState {
  floatingControlsVisible: boolean;
  recordingMode: RecordingMode | null;
  modeError: string | null;
  isSavingMode: boolean;
  setRecordingMode: (mode: RecordingMode) => Promise<boolean>;
  // NEW: Setters for status management
  setStatus: (status: RecordingStatus, message?: string) => void;
  reconcileNothingToStop: (result: unknown) => Promise<boolean>;
  subscribeLifecycle: (callback: (status: RecordingStatus) => void) => () => void;
  subscribeStopped: (callback: RecordingStoppedListener) => () => void;
  retryVerification: () => void;

  // Computed helpers (derived from status)
  isStarting: boolean;
  isStopping: boolean;
  isProcessing: boolean;
  isSaving: boolean;
}

type RecordingStoppedListener = (payload: RecordingStoppedPayload, isCurrent: () => boolean) => void;

const shutdownStages = {
  stopping_audio: 'Stopping audio capture…',
  processing_transcripts: 'Finishing live transcription…',
  unloading_model: 'Closing the transcription model…',
  finalizing: 'Saving the recording to your library…',
} as const;

const RecordingStateContext = createContext<RecordingStateContextType | null>(null);
const RecordingElapsedContext = createContext(0);

export function useRecordingElapsedSeconds() {
  return useContext(RecordingElapsedContext);
}

export const useRecordingState = () => {
  const context = useContext(RecordingStateContext);
  if (!context) {
    throw new Error('useRecordingState must be used within a RecordingStateProvider');
  }
  return context;
};

export function RecordingStateProvider({ children }: { children: React.ReactNode }) {
  const [recordingMode, updateRecordingMode] = useState<RecordingMode | null>(null);
  const [modeError, setModeError] = useState<string | null>(null);
  const [isSavingMode, setIsSavingMode] = useState(false);
  const modeSave = useRef(false);
  const modeVersion = useRef(0);
  useEffect(() => {
    let active = true;
    const request = modeVersion.current;
    const subscription = listen<RecordingMode>('recording-mode-changed', event => {
      modeVersion.current++;
      if (active) { updateRecordingMode(event.payload); setModeError(null); }
    });
    void invoke<RecordingMode>('get_recording_mode').then(mode => {
      if (active && request === modeVersion.current) updateRecordingMode(mode);
    }).catch(() => { if (active && request === modeVersion.current) setModeError('Could not load recording mode. Choose a mode to retry.'); });
    void subscription.catch(() => { if (active) setModeError('Could not watch recording mode changes. Reopen ClawScribe to retry.'); });
    return () => { active = false; void subscription.then(unlisten => unlisten()).catch(() => {}); };
  }, []);
  const setRecordingMode = useCallback(async (mode: RecordingMode) => {
    if (modeSave.current) return false;
    modeSave.current = true; setIsSavingMode(true); setModeError(null);
    try { await invoke('set_recording_mode', { mode }); modeVersion.current++; updateRecordingMode(mode); return true; }
    catch { setModeError('Could not save recording mode. Please retry.'); return false; }
    finally { modeSave.current = false; setIsSavingMode(false); }
  }, []);
  const [state, setState] = useState<RecordingState>({
    sessionId: null,
    sessionMode: 'live',
    isRecording: false,
    isPaused: false,
    isActive: false,
    status: RecordingStatus.IDLE,  // NEW: Initialize with IDLE status
    statusMessage: undefined,       // NEW: No message initially
    verificationError: null,
  });
  const [elapsedSeconds, setElapsedSeconds] = useState(0);
  const [floating, setFloating] = useState<{ sessionId: string; visible: boolean } | null>(null);
  const sessionId = state.sessionId;
  useEffect(() => {
    if (!sessionId) return;
    let disposed = false;
    let changed = false;
    const subscription = listen<[string, boolean]>('floating-controls-visibility-changed', ({ payload: [owner, visible] }) => {
      if (disposed || owner !== sessionId) return;
      changed = true;
      setFloating({ sessionId, visible });
    });
    const hydrate = async () => {
      const visible = await invoke<boolean>('floating_controls_visible', { sessionId });
      if (!disposed && !changed) setFloating({ sessionId, visible: visible === true });
    };
    void subscription.then(hydrate, hydrate).catch(() => {});
    return () => {
      disposed = true;
      void subscription.then(unlisten => unlisten(), () => {});
    };
  }, [sessionId]);
  const floatingControlsVisible = floating?.sessionId === sessionId && floating.visible;

  const lifecycleListeners = useRef(new Set<(status: RecordingStatus) => void>());
  const stoppedListeners = useRef(new Set<RecordingStoppedListener>());
  const lifecycleStatus = useRef(RecordingStatus.IDLE);
  const lifecycleRevision = useRef(0);
  const retryStartWork = useRef<() => void>(() => {});
  const retryVerification = useCallback(() => retryStartWork.current(), []);
  const subscribeLifecycle = useCallback((callback: (status: RecordingStatus) => void) => {
    lifecycleListeners.current.add(callback);
    return () => { lifecycleListeners.current.delete(callback); };
  }, []);
  const subscribeStopped = useCallback((callback: RecordingStoppedListener) => {
    stoppedListeners.current.add(callback);
    return () => { stoppedListeners.current.delete(callback); };
  }, []);

  const setStatus = useCallback((status: RecordingStatus, message?: string) => {
    // Ephemeral assistance invalidates at the caller's first Stop, before any
    // React render or backend recording-stopped event can be awaited.
    lifecycleStatus.current = status;
    lifecycleRevision.current++;
    lifecycleListeners.current.forEach(callback => callback(status));
    setState(prev => ({ ...prev, status, statusMessage: message, verificationError: null }));
  }, []);

  const clearStopping = useCallback((outcome: NativeRecordingState['last_stop_outcome']) => {
    if (outcome?.library_save_failed) {
      setStatus(RecordingStatus.ERROR, outcome.message);
    } else {
      setStatus(RecordingStatus.IDLE);
    }
    setElapsedSeconds(0);
    setState(prev => ({ ...prev, sessionId: null, isRecording: false, isPaused: false, isActive: false }));
  }, [setStatus]);

  const reconcileNothingToStop = useCallback(async (result: unknown) => {
    if (result !== false) return false;
    const revision = lifecycleRevision.current;
    const backend = await recordingService.getRecordingState().catch(() => {
      console.warn('Could not read the recording state after Stop returned no recording.');
      return null;
    });
    // A newer lifecycle event owns the UI if it arrived during the state read.
    if (revision !== lifecycleRevision.current || lifecycleStatus.current !== RecordingStatus.STOPPING) return true;
    if (!backend?.is_recording) {
      clearStopping(backend?.last_stop_outcome);
    } else if (!backend.is_stopping) {
      setStatus(RecordingStatus.RECORDING);
      setState(prev => ({
        ...prev, sessionId: backend.session_id ?? null, isRecording: true,
        isPaused: backend.is_paused, isActive: backend.is_active,
      }));
    }
    return true;
  }, [clearStopping, setStatus]);

  useEffect(() => {
    let active = true;
    let revision = 0;
    let syncing = false;
    let backendSession: RecordingIdentity | null = null;
    let lifecycleOwner: RecordingIdentity | null = null;
    let stoppedGeneration: string | null = null;
    type StartCheck = { identity: RecordingIdentity; mode: RecordingMode; phase: number };
    let queuedStart: StartCheck | null = null;
    let retryStart: StartCheck | null = null;
    let checkingStart = false;
    let polling: ReturnType<typeof setInterval> | undefined;
    const unsubscribers: (() => void)[] = [];
    const stopPolling = () => {
      if (polling !== undefined) clearInterval(polling);
      polling = undefined;
    };
    const startPolling = () => {
      if (polling === undefined) polling = setInterval(() => { void sync(); }, 500);
    };
    const sync = async () => {
      if (!active || syncing) return;
      syncing = true;
      const request = revision;
      const phase = lifecycleRevision.current;
      try {
        const backend = await recordingService.getRecordingState();
        // A stop/pause event is newer than a poll that began before it.
        if (!active || request !== revision || phase !== lifecycleRevision.current) return;
        const metadata = recordingIdentity(backend.session_id, backend.recording_generation);
        if (backend.is_recording && backend.session_id && !metadata) return;
        if (backend.is_recording && metadata && lifecycleOwner && !sameIdentity(lifecycleOwner, metadata)) return;
        if (backend.is_recording && backendSession === null && lifecycleStatus.current === RecordingStatus.IDLE) {
          // Bind reload recovery once too; rejected old start events must not
          // leave the stopped-event filter without the current identity.
          const snapshot = await knowledgeService.liveSnapshot().catch(() => null);
          if (!active || request !== revision || phase !== lifecycleRevision.current) return;
          const canonical = snapshot && recordingIdentity(snapshot.session_id, snapshot.recording_generation);
          if (!canonical || (metadata && !sameIdentity(metadata, canonical)) ||
            (stoppedGeneration && compareGeneration(canonical.generation, stoppedGeneration) <= 0)) return;
          backendSession = canonical;
          lifecycleOwner = canonical;
        }
        if (backend.is_recording) startPolling();
        else stopPolling();
        if (!backend.is_recording && lifecycleStatus.current === RecordingStatus.STOPPING) {
          clearStopping(backend.last_stop_outcome);
        }
        const status = backend.is_recording && lifecycleStatus.current === RecordingStatus.IDLE
          ? RecordingStatus.RECORDING : lifecycleStatus.current;
        lifecycleStatus.current = status;
        const activeId = backendSession?.id ?? metadata?.id ?? (status === RecordingStatus.STOPPING ? lifecycleOwner?.id : null);
        const sessionId = backend.is_recording ? activeId ?? null : null;
        setState(prev => {
          if (
            prev.status === status &&
            prev.sessionId === sessionId &&
            prev.sessionMode === (backend.recording_mode ?? 'live') &&
            prev.isRecording === backend.is_recording &&
            prev.isPaused === backend.is_paused &&
              prev.isActive === backend.is_active
          ) return prev;
          return {
            ...prev, status, sessionId,
            sessionMode: backend.recording_mode ?? 'live',
            isRecording: backend.is_recording,
            isPaused: backend.is_paused,
            isActive: backend.is_active,
          };
        });
        setElapsedSeconds(Math.floor(backend.active_duration ?? 0));
      } catch {
        if (active) console.error('Could not synchronize recording state.');
      } finally {
        syncing = false;
      }
    };
    const subscribe = async (subscription: Promise<() => void>) => {
      try {
        const unsubscribe = await subscription;
        if (active) unsubscribers.push(unsubscribe);
        else unsubscribe();
      } catch {
        if (active) console.error('Could not subscribe to recording state changes.');
      }
    };
    // Pause/Resume invalidates earlier state polls, but canonical identity work
    // still belongs to the same producer until its pair or lifecycle changes.
    const currentStart = (candidate: StartCheck) => active &&
      candidate.phase === lifecycleRevision.current && sameIdentity(lifecycleOwner, candidate.identity);
    const failedStart = (candidate: StartCheck) => {
      if (!currentStart(candidate)) return;
      // Retain only the current failed candidate. It requires an explicit retry,
      // rather than entering the automatic newest-Started queue again.
      retryStart = candidate;
      setState(prev => ({ ...prev, verificationError: 'Could not verify the current recording. Retry status.' }));
    };
    const verifyStart = (): void => {
      if (!active || checkingStart || !queuedStart) return;
      const candidate = queuedStart;
      queuedStart = null;
      if (!currentStart(candidate)) return;
      checkingStart = true;
      void knowledgeService.liveSnapshot().then(snapshot => {
        if (!currentStart(candidate)) return;
        const canonical = recordingIdentity(snapshot.session_id, snapshot.recording_generation);
        if (!canonical || !sameIdentity(candidate.identity, canonical)) { failedStart(candidate); return; }
        retryStart = null;
        backendSession = canonical;
        revision++;
        lifecycleRevision.current++;
        lifecycleStatus.current = RecordingStatus.RECORDING;
        setState(prev => ({
          ...prev, sessionId: canonical.id, sessionMode: candidate.mode, isRecording: true,
          isActive: !prev.isPaused, status: RecordingStatus.RECORDING, statusMessage: undefined, verificationError: null,
        }));
        startPolling();
      }).catch(() => failedStart(candidate)).finally(() => {
        checkingStart = false;
        verifyStart();
      });
    };
    const invalidateStart = () => { retryStart = null; queuedStart = null; };
    const listeners = lifecycleListeners.current;
    listeners.add(invalidateStart);
    retryStartWork.current = () => {
      if (checkingStart || !retryStart || !currentStart(retryStart)) return;
      queuedStart = retryStart;
      retryStart = null;
      verifyStart();
    };
    // Register all events before the initial snapshot, including after a WebView reload.
    void Promise.all([
      subscribe(listen('recording-start-stopping', () => {
        // No session identity exists yet. Preserve startup admission until the
        // command settles; normal shutdown progress owns any captured prefix.
        if (active && lifecycleStatus.current === RecordingStatus.STARTING) {
          setState(prev => prev.status === RecordingStatus.STARTING
            ? { ...prev, statusMessage: 'Stopping recording…' } : prev);
        }
      })),
      subscribe(listen<{ identity?: { session_id: string; recording_generation: string }; stage: keyof typeof shutdownStages; chunks_remaining?: number; estimated_seconds_remaining?: number | null }>(
        'recording-shutdown-progress', ({ payload }) => {
          const identity = recordingIdentity(payload.identity?.session_id, payload.identity?.recording_generation);
          if (!active || !identity || !Object.hasOwn(shutdownStages, payload.stage) ||
            (stoppedGeneration && compareGeneration(identity.generation, stoppedGeneration) <= 0) ||
            (lifecycleOwner && !sameIdentity(lifecycleOwner, identity))) return;
          lifecycleOwner = identity;
          const stageMessage = payload.stage === 'processing_transcripts' && typeof payload.chunks_remaining === 'number' && payload.chunks_remaining > 0
            ? `Finishing live transcription (${payload.chunks_remaining} segments remaining)…` : shutdownStages[payload.stage];
          const estimate = payload.stage === 'processing_transcripts' ? drainEta(payload.estimated_seconds_remaining) : null;
          const message = estimate ? `${stageMessage} ${estimate}.` : stageMessage;
          if (lifecycleStatus.current !== RecordingStatus.STOPPING) setStatus(RecordingStatus.STOPPING, message);
          setState(prev => prev.statusMessage === message && prev.sessionId === identity.id ? prev : {
            ...prev, statusMessage: message, sessionId: identity.id,
          });
        }
      )),
      subscribe(recordingService.onRecordingStarted((mode, sessionId, generation, metadata) => {
        if (!active) return;
        const identity = recordingIdentity(sessionId, generation);
        if (!identity || (stoppedGeneration && compareGeneration(identity.generation, stoppedGeneration) <= 0)) return;
        if (lifecycleOwner) {
          const order = compareGeneration(identity.generation, lifecycleOwner.generation);
          if (order < 0 || (order === 0 && !sameIdentity(lifecycleOwner, identity))) return;
          if (order === 0 && (sameIdentity(backendSession, identity) || checkingStart || queuedStart)) return;
        }
        // Native generations order admitted producers independently of delivery
        // order. Only a canonical snapshot may promote the matching producer.
        const newProducer = !sameIdentity(lifecycleOwner, identity);
        lifecycleOwner = identity;
        if (newProducer) lifecycleRevision.current++;
        revision++;
        retryStart = null;
        setState(prev => prev.verificationError === null && !newProducer ? prev : {
          ...prev, verificationError: null, isPaused: newProducer ? false : prev.isPaused,
        });
        // The recovery cache needs this producer's identity, but a stopped
        // prefix must never be verified or displayed as a live recording.
        if (metadata?.startup_stopping) {
          queuedStart = null;
          if (lifecycleStatus.current !== RecordingStatus.STOPPING) {
            setStatus(RecordingStatus.STOPPING, 'Stopping recording…');
          }
          return;
        }
        queuedStart = { identity, mode, phase: lifecycleRevision.current };
        verifyStart();
      })),
      subscribe(recordingService.onRecordingStopped(payload => {
        if (!active) return;
        const identity = recordingIdentity(payload?.session_id, payload?.recording_generation);
        if (payload?.recording_generation != null && !identity) return;
        if (identity) {
          if (stoppedGeneration && compareGeneration(identity.generation, stoppedGeneration) <= 0) return;
          if (lifecycleOwner) {
            const order = compareGeneration(identity.generation, lifecycleOwner.generation);
            if (order < 0 || (order === 0 && !sameIdentity(lifecycleOwner, identity))) return;
          }
          lifecycleOwner = identity;
          stoppedGeneration = identity.generation;
        } else {
          // Compatibility for older unidentified events; identified native
          // events always use the ordered producer pair above.
          if (payload?.session_id && lifecycleOwner && payload.session_id !== lifecycleOwner.id) return;
          stoppedGeneration = lifecycleOwner?.generation ?? stoppedGeneration;
        }
        queuedStart = null;
        retryStart = null;
        revision++;
        const stopRevision = ++lifecycleRevision.current;
        const status = payload?.library_save_failed === undefined
          ? RecordingStatus.STOPPING
          : payload.library_save_failed ? RecordingStatus.ERROR : RecordingStatus.IDLE;
        lifecycleStatus.current = status;
        stopPolling();
        setElapsedSeconds(0);
        listeners.forEach(callback => callback(RecordingStatus.STOPPING));
        setState(prev => ({
            ...prev, status,
            statusMessage: payload?.library_save_failed ? payload.message : undefined,
            sessionId: null, isRecording: false, isPaused: false, isActive: false,
            verificationError: null,
        }));
        if (payload) stoppedListeners.current.forEach(callback => callback(payload,
          () => active && stopRevision === lifecycleRevision.current));
      })),
      subscribe(recordingService.onRecordingPaused(() => {
        if (!active) return;
        revision++;
        setState(prev => ({ ...prev, isPaused: true, isActive: false }));
      })),
      subscribe(recordingService.onRecordingResumed(() => {
        if (!active) return;
        revision++;
        setState(prev => ({ ...prev, isPaused: false, isActive: true }));
      })),
    ]).then(sync);
    return () => {
      active = false;
      retryStartWork.current = () => {};
      listeners.delete(invalidateStart);
      invalidateStart();
      stopPolling();
      unsubscribers.forEach(unsubscribe => unsubscribe());
    };
  }, [clearStopping, setStatus]);

  // NEW: Computed helpers from status
  useEffect(() => {
    let active = true;
    const subscription = listen<boolean>('recording-bookmark-result', ({ payload: saved }) => {
      if (!active) return;
      if (saved) toast.success('Bookmark saved');
      else toast.error('Could not add bookmark. Check that the recording is still running.');
    });
    void subscription.catch(() => {});
    return () => {
      active = false;
      void subscription.then(unlisten => unlisten()).catch(() => {});
    };
  }, []);

  const contextValue = useMemo(() => ({
    recordingMode, modeError, isSavingMode, setRecordingMode,
    floatingControlsVisible,
    ...state,
    setStatus, reconcileNothingToStop, subscribeLifecycle, subscribeStopped, retryVerification,
    isStarting: state.status === RecordingStatus.STARTING,
    isStopping: state.status === RecordingStatus.STOPPING,
    isProcessing: state.status === RecordingStatus.PROCESSING_TRANSCRIPTS,
    isSaving: state.status === RecordingStatus.SAVING,
  }), [state, setStatus, reconcileNothingToStop, subscribeLifecycle, subscribeStopped, retryVerification, recordingMode, modeError, isSavingMode, setRecordingMode, floatingControlsVisible]);

  return (
    <RecordingStateContext.Provider value={contextValue}>
      <RecordingElapsedContext.Provider value={elapsedSeconds}>
        {children}
      </RecordingElapsedContext.Provider>
    </RecordingStateContext.Provider>
  );
}
