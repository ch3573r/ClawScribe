"use client";

import { useCallback, useEffect, useRef, useState } from "react";
import { emit, listen, type UnlistenFn } from "@tauri-apps/api/event";
import {
  isOneNoteLargeLibraryError,
  microsoftExportService,
  type MicrosoftConnectionInfo,
  type NotebookInfo,
  type PlanInfo,
  type BucketInfo,
  type ToDoListInfo,
  type CalendarEvent,
} from "@/services/microsoftExportService";
import { clearMicrosoftCalendarLinks, microsoftCalendarRevision } from "@/lib/meetingCalendar";

export function useMicrosoftExport() {
  const [connection, setConnection] = useState<MicrosoftConnectionInfo>({
    state: "not_connected",
    userDisplayName: null,
    userEmail: null,
  });
  const [signingIn, setSigningIn] = useState(false);
  // True until the first status check answers, so no sign-in state is guessed.
  const [statusPending, setStatusPending] = useState(true);
  const [error, setError] = useState<string | null>(null);

  const [notebooks, setNotebooks] = useState<NotebookInfo[]>([]);
  const [plans, setPlans] = useState<PlanInfo[]>([]);
  const [buckets, setBuckets] = useState<BucketInfo[]>([]);
  const [todoLists, setToDoLists] = useState<ToDoListInfo[]>([]);
  const [oneNoteNotebookListingLimited, setOneNoteNotebookListingLimited] = useState(false);

  const [loadingNotebooks, setLoadingNotebooks] = useState(false);
  const [loadingPlans, setLoadingPlans] = useState(false);
  const [loadingBuckets, setLoadingBuckets] = useState(false);
  const [loadingToDoLists, setLoadingToDoLists] = useState(false);

  const [calendarEvents, setCalendarEvents] = useState<CalendarEvent[]>([]);
  const [currentMeeting, setCurrentMeeting] = useState<CalendarEvent | null>(null);
  const [loadingCalendar, setLoadingCalendar] = useState(false);

  const mountedRef = useRef(true);
  const statusRevisionRef = useRef(0);
  const notebooksRevisionRef = useRef(0);
  const plansRevisionRef = useRef(0);
  const bucketsRevisionRef = useRef(0);
  const todoListsRevisionRef = useRef(0);
  const calendarRevisionRef = useRef(0);
  // Counts sign-ins, sign-outs and account switches seen by this instance.
  const authEpochRef = useRef(0);
  // The plan whose buckets are loaded or loading.
  const bucketsPlanRef = useRef<string | null>(null);

  useEffect(() => {
    mountedRef.current = true;
    return () => {
      mountedRef.current = false;
    };
  }, []);

  const refreshStatus = useCallback(async () => {
    const revision = ++statusRevisionRef.current;
    try {
      const status = await microsoftExportService.connectionStatus();
      if (!mountedRef.current || revision !== statusRevisionRef.current) return;
      setConnection(status);
      setStatusPending(false);
      if (status.requestingPermissions) setSigningIn(true);
    } catch (e) {
      if (!mountedRef.current || revision !== statusRevisionRef.current) return;
      setStatusPending(false);
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  useEffect(() => {
    void refreshStatus();
  }, [refreshStatus]);

  useEffect(() => {
    let disposed = false;
    let unlisten: UnlistenFn | null = null;
    listen<{ state: string; userDisplayName?: string; userEmail?: string; error?: string }>(
      "microsoft-auth-complete",
      (event) => {
        if (disposed) return;
        setSigningIn(false);
        if (event.payload.error) {
          setError(event.payload.error);
        }
        // Invalidate any in-flight discovery reads from the previous auth state.
        authEpochRef.current++;
        notebooksRevisionRef.current++;
        plansRevisionRef.current++;
        bucketsRevisionRef.current++;
        todoListsRevisionRef.current++;
        calendarRevisionRef.current++;
        setLoadingNotebooks(false);
        setLoadingPlans(false);
        setLoadingBuckets(false);
        setLoadingToDoLists(false);
        setLoadingCalendar(false);
        void refreshStatus();
        setConnection({
          state: event.payload.state as MicrosoftConnectionInfo["state"],
          userDisplayName: event.payload.userDisplayName ?? null,
          userEmail: event.payload.userEmail ?? null,
        });
        // Any auth transition (sign-in, sign-out, account switch) invalidates
        // previously-loaded discovery data. Clear it everywhere so each panel
        // re-fetches fresh and never shows the prior account's notebooks/plans.
        setNotebooks([]);
        setPlans([]);
        setBuckets([]);
        setToDoLists([]);
        setOneNoteNotebookListingLimited(false);
        setCalendarEvents([]);
        setCurrentMeeting(null);
      },
    ).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlisten = fn;
      }
    }).catch(() => {});
    return () => {
      disposed = true;
      unlisten?.();
    };
  }, [refreshStatus]);

  const signIn = useCallback(async () => {
    setSigningIn(true);
    setError(null);
    const revision = ++statusRevisionRef.current;
    try {
      await microsoftExportService.signIn();
      if (!mountedRef.current || revision !== statusRevisionRef.current) return;
      setConnection((prev) => ({ ...prev, state: "connecting" }));
    } catch (e) {
      if (!mountedRef.current) return;
      setSigningIn(false);
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  const requestMissingPermissions = useCallback(async () => {
    setSigningIn(true);
    setError(null);
    try {
      await microsoftExportService.requestMissingPermissions();
    } catch (e) {
      if (!mountedRef.current) return;
      setSigningIn(false);
      setError(e instanceof Error ? e.message : String(e));
    }
  }, []);

  const cancelSignIn = useCallback(async () => {
    try {
      await microsoftExportService.cancelSignIn();
      if (!mountedRef.current) return;
      setSigningIn(false);
      setError(null);
      await refreshStatus();
    } catch (e) {
      if (!mountedRef.current) return;
      setError(e instanceof Error ? e.message : String(e));
    }
  }, [refreshStatus]);

  const signOut = useCallback(async () => {
    setError(null);
    // Invalidate old click handlers and pending calendar reads immediately, including
    // when the core ends the session but removing its stored credential later fails.
    clearMicrosoftCalendarLinks();
    authEpochRef.current++;
    statusRevisionRef.current++;
    notebooksRevisionRef.current++;
    plansRevisionRef.current++;
    bucketsRevisionRef.current++;
    todoListsRevisionRef.current++;
    calendarRevisionRef.current++;
    // The reads invalidated above no longer clear their own spinner, also when sign-out fails.
    setLoadingNotebooks(false);
    setLoadingPlans(false);
    setLoadingBuckets(false);
    setLoadingToDoLists(false);
    setLoadingCalendar(false);
    try {
      await microsoftExportService.signOut();
      setConnection({
        state: "not_connected",
        userDisplayName: null,
        userEmail: null,
      });
      setNotebooks([]);
      setPlans([]);
      setBuckets([]);
      setToDoLists([]);
      setOneNoteNotebookListingLimited(false);
      setCalendarEvents([]);
      setCurrentMeeting(null);
      // Broadcast so the OTHER hook instances (OneNote / Planner panels, which
      // each call this hook separately) also reset and don't show stale data.
      // Sign-in already broadcasts this event from the backend.
      await emit("microsoft-auth-complete", { state: "not_connected" });
    } catch (e) {
      if (!mountedRef.current) return;
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      // Also discard reads that started while sign-out was in flight.
      clearMicrosoftCalendarLinks();
    }
  }, []);

  const loadNotebooks = useCallback(async () => {
    const revision = ++notebooksRevisionRef.current;
    setLoadingNotebooks(true);
    try {
      const list = await microsoftExportService.listNotebooks();
      if (!mountedRef.current || revision !== notebooksRevisionRef.current) return;
      setNotebooks(list);
      setOneNoteNotebookListingLimited(false);
      setError(null);
    } catch (e) {
      if (!mountedRef.current || revision !== notebooksRevisionRef.current) return;
      if (isOneNoteLargeLibraryError(e)) {
        setNotebooks([]);
        setOneNoteNotebookListingLimited(true);
        setError(null);
      } else {
        setError(e instanceof Error ? e.message : String(e));
      }
    } finally {
      if (mountedRef.current && revision === notebooksRevisionRef.current) {
        setLoadingNotebooks(false);
      }
    }
  }, []);

  const loadPlans = useCallback(async () => {
    const revision = ++plansRevisionRef.current;
    setLoadingPlans(true);
    try {
      const list = await microsoftExportService.listPlans();
      if (!mountedRef.current || revision !== plansRevisionRef.current) return;
      setPlans(list);
    } catch (e) {
      if (!mountedRef.current || revision !== plansRevisionRef.current) return;
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (mountedRef.current && revision === plansRevisionRef.current) {
        setLoadingPlans(false);
      }
    }
  }, []);

  const loadBuckets = useCallback(async (planId: string) => {
    const revision = ++bucketsRevisionRef.current;
    bucketsPlanRef.current = planId;
    setLoadingBuckets(true);
    try {
      const list = await microsoftExportService.listBuckets(planId);
      if (!mountedRef.current || revision !== bucketsRevisionRef.current) return;
      setBuckets(list);
    } catch (e) {
      if (!mountedRef.current || revision !== bucketsRevisionRef.current) return;
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (mountedRef.current && revision === bucketsRevisionRef.current) {
        setLoadingBuckets(false);
      }
    }
  }, []);

  const loadToDoLists = useCallback(async () => {
    const revision = ++todoListsRevisionRef.current;
    setLoadingToDoLists(true);
    try {
      const list = await microsoftExportService.listToDoLists();
      if (!mountedRef.current || revision !== todoListsRevisionRef.current) return;
      setToDoLists(list);
    } catch (e) {
      if (!mountedRef.current || revision !== todoListsRevisionRef.current) return;
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (mountedRef.current && revision === todoListsRevisionRef.current) {
        setLoadingToDoLists(false);
      }
    }
  }, []);

  // Current/next meeting + the next 24h of events (with invited attendees).
  const loadCalendar = useCallback(async () => {
    const revision = microsoftCalendarRevision;
    const requestRevision = ++calendarRevisionRef.current;
    setLoadingCalendar(true);
    try {
      const status = await microsoftExportService.connectionStatus();
      if (!mountedRef.current || revision !== microsoftCalendarRevision || requestRevision !== calendarRevisionRef.current) return;
      if (status.state !== "connected" || status.unavailableExports?.includes("Calendar lookup")) {
        setCalendarEvents([]);
        setCurrentMeeting(null);
        return;
      }
      const now = new Date();
      const end = new Date(now.getTime() + 24 * 60 * 60 * 1000);
      const [events, current] = await Promise.all([
        microsoftExportService.listCalendarEvents(
          now.toISOString(),
          end.toISOString(),
        ),
        microsoftExportService.currentOrNextMeeting(),
      ]);
      if (!mountedRef.current || revision !== microsoftCalendarRevision || requestRevision !== calendarRevisionRef.current) return;
      setCalendarEvents(events);
      setCurrentMeeting(current);
    } catch (e) {
      if (!mountedRef.current || revision !== microsoftCalendarRevision || requestRevision !== calendarRevisionRef.current) return;
      setError(e instanceof Error ? e.message : String(e));
    } finally {
      if (mountedRef.current && requestRevision === calendarRevisionRef.current) {
        setLoadingCalendar(false);
      }
    }
  }, []);

  // Create a notebook, fold it into the list, and return it so the caller can
  // select it. Returns null on failure (error surfaced via `error`), and also
  // when the account changed or the view closed meanwhile: the caller saves the
  // result as an export destination, which must not outlive that account.
  const createNotebook = useCallback(
    async (displayName: string): Promise<NotebookInfo | null> => {
      const epoch = authEpochRef.current;
      const current = () => mountedRef.current && epoch === authEpochRef.current;
      setError(null);
      try {
        const nb = await microsoftExportService.createNotebook(displayName);
        if (!current()) return null;
        setNotebooks((prev) =>
          prev.some((n) => n.id === nb.id) ? prev : [...prev, nb],
        );
        setOneNoteNotebookListingLimited(false);
        return nb;
      } catch (e) {
        if (current()) setError(e instanceof Error ? e.message : String(e));
        return null;
      }
    },
    [],
  );

  const createBucket = useCallback(
    async (planId: string, name: string): Promise<BucketInfo | null> => {
      const epoch = authEpochRef.current;
      const plan = bucketsPlanRef.current;
      // Also stale once another plan is selected: its bucket list is shown now.
      const current = () =>
        mountedRef.current && epoch === authEpochRef.current && plan === bucketsPlanRef.current;
      setError(null);
      try {
        const bucket = await microsoftExportService.createBucket(planId, name);
        if (!current()) return null;
        setBuckets((prev) =>
          prev.some((b) => b.id === bucket.id) ? prev : [...prev, bucket],
        );
        return bucket;
      } catch (e) {
        if (current()) setError(e instanceof Error ? e.message : String(e));
        return null;
      }
    },
    [],
  );

  const createToDoList = useCallback(
    async (displayName: string): Promise<ToDoListInfo | null> => {
      const epoch = authEpochRef.current;
      const current = () => mountedRef.current && epoch === authEpochRef.current;
      setError(null);
      try {
        const list = await microsoftExportService.createToDoList(displayName);
        if (!current()) return null;
        setToDoLists((prev) =>
          prev.some((existing) => existing.id === list.id) ? prev : [...prev, list],
        );
        return list;
      } catch (e) {
        if (current()) setError(e instanceof Error ? e.message : String(e));
        return null;
      }
    },
    [],
  );

  return {
    connection,
    statusPending,
    signingIn,
    error,
    signIn,
    cancelSignIn,
    requestMissingPermissions,
    signOut,
    notebooks,
    plans,
    buckets,
    todoLists,
    loadingNotebooks,
    oneNoteNotebookListingLimited,
    loadingPlans,
    loadingBuckets,
    loadingToDoLists,
    loadNotebooks,
    loadPlans,
    loadBuckets,
    loadToDoLists,
    createNotebook,
    createBucket,
    createToDoList,
    refreshStatus,
    calendarEvents,
    currentMeeting,
    loadingCalendar,
    loadCalendar,
  };
}
