"use client";

import { useEffect, useSyncExternalStore } from "react";
import { listen, type UnlistenFn } from "@tauri-apps/api/event";
import { useICalendar } from "@/hooks/useICalendar";
import { useNextCalendarChoice } from "@/hooks/usePendingCalendar";
import {
  calendarLinkFromEvent, MICROSOFT_CALENDAR_CLEARED, microsoftCalendarRevision,
  sameCalendarEvent, setPendingCalendar,
} from "@/lib/meetingCalendar";
import { toast } from "sonner";
import {
  microsoftExportService,
  type CalendarEvent,
} from "@/services/microsoftExportService";

const CALENDAR_REFRESH_MS = 5 * 60 * 1000;
const CALENDAR_FRESH_MS = 60 * 1000;

interface MicrosoftCalendarSnapshot {
  events: CalendarEvent[];
  available: boolean;
}

const emptySnapshot: MicrosoftCalendarSnapshot = {
  events: [],
  available: false,
};

let currentSnapshot: MicrosoftCalendarSnapshot = emptySnapshot;
let generation = 0;
let lastChecked = 0;
let inflight: Promise<void> | null = null;
const listeners = new Set<() => void>();

let activeMounts = 0;
let teardownSharedPolling: (() => void) | null = null;

function publish(next: MicrosoftCalendarSnapshot) {
  if (
    currentSnapshot.available === next.available &&
    (currentSnapshot.events === next.events ||
      (currentSnapshot.events.length === 0 && next.events.length === 0))
  ) {
    return;
  }
  currentSnapshot = next;
  listeners.forEach((listener) => listener());
}

function getMicrosoftCalendarSnapshot(): MicrosoftCalendarSnapshot {
  return currentSnapshot;
}

function getMicrosoftCalendarServerSnapshot(): MicrosoftCalendarSnapshot {
  return emptySnapshot;
}

function subscribeMicrosoftCalendar(listener: () => void): () => void {
  listeners.add(listener);
  return () => {
    listeners.delete(listener);
  };
}

function clearMicrosoftCalendarState() {
  generation++;
  inflight = null;
  lastChecked = 0;
  publish(emptySnapshot);
}

function refreshMicrosoftCalendar(options: { force?: boolean; ttlMs?: number } = {}): Promise<void> {
  const { force = false, ttlMs = CALENDAR_FRESH_MS } = options;
  if (inflight) return inflight;
  if (!force && lastChecked > 0 && Date.now() - lastChecked < ttlMs) {
    return Promise.resolve();
  }
  const version = generation;
  const pending = (async () => {
    try {
      const connection = await microsoftExportService.connectionStatus();
      if (version !== generation) return;
      if (connection.state !== "connected" || connection.unavailableExports?.includes("Calendar lookup")) {
        // The status check is local and cheap. Keep checking on focus so a newly
        // granted permission or sign-in shows the calendar at once.
        lastChecked = 0;
        publish(emptySnapshot);
        return;
      }
      publish({ available: true, events: currentSnapshot.events });
      const now = new Date();
      const end = new Date(now);
      end.setDate(now.getDate() + 7);
      const list = await microsoftExportService.listCalendarEvents(
        now.toISOString(),
        end.toISOString(),
      );
      if (version !== generation) return;
      // Only a successful read is fresh; focus and remounts reuse it for a minute.
      lastChecked = Date.now();
      publish({ available: true, events: list });
    } catch {
      if (version !== generation) return;
      // A failed read says nothing about the calendar, so the known events stay.
      lastChecked = 0;
    }
  })().finally(() => {
    if (inflight === pending) {
      inflight = null;
    }
  });
  inflight = pending;
  return pending;
}

function attachSharedPolling(): () => void {
  if (typeof window === "undefined") {
    return () => {};
  }
  const onFocus = () => {
    void refreshMicrosoftCalendar();
  };
  const onVisibility = () => {
    if (typeof document !== "undefined" && document.visibilityState === "visible") {
      void refreshMicrosoftCalendar();
    }
  };
  const onSignOut = () => {
    clearMicrosoftCalendarState();
  };
  const interval = window.setInterval(() => {
    void refreshMicrosoftCalendar({ force: true });
  }, CALENDAR_REFRESH_MS);

  window.addEventListener("focus", onFocus);
  window.addEventListener(MICROSOFT_CALENDAR_CLEARED, onSignOut);
  if (typeof document !== "undefined") {
    document.addEventListener("visibilitychange", onVisibility);
  }

  let disposed = false;
  let unlistenAuth: UnlistenFn | null = null;
  try {
    void Promise.resolve(
      listen<{ state?: string }>("microsoft-auth-complete", (event) => {
        if (disposed) return;
        generation++;
        inflight = null;
        lastChecked = 0;
        if (event.payload?.state === "connected") {
          // The account may have changed; its events replace the old ones.
          publish({ available: currentSnapshot.available, events: [] });
          void refreshMicrosoftCalendar({ force: true });
        } else {
          publish(emptySnapshot);
        }
      }),
    )
      .then((fn) => {
        if (disposed) {
          fn();
        } else {
          unlistenAuth = fn;
        }
      })
      .catch(() => {});
  } catch {
    // Non-Tauri environments do not expose event listeners.
  }

  return () => {
    disposed = true;
    unlistenAuth?.();
    unlistenAuth = null;
    window.clearInterval(interval);
    window.removeEventListener("focus", onFocus);
    window.removeEventListener(MICROSOFT_CALENDAR_CLEARED, onSignOut);
    if (typeof document !== "undefined") {
      document.removeEventListener("visibilitychange", onVisibility);
    }
  };
}

function acquireMicrosoftCalendarPolling(): () => void {
  if (activeMounts === 0) {
    teardownSharedPolling = attachSharedPolling();
  }
  activeMounts++;
  let released = false;
  return () => {
    if (released) return;
    released = true;
    activeMounts = Math.max(0, activeMounts - 1);
    if (activeMounts === 0 && teardownSharedPolling) {
      teardownSharedPolling();
      teardownSharedPolling = null;
      // Nothing hears a sign-out or account change from here on, so the next
      // view must not start from these events or from a read still in flight.
      clearMicrosoftCalendarState();
    }
  };
}

export interface UpcomingEntry {
  event: CalendarEvent;
  /** Set for iCalendar sources, null for Microsoft 365. */
  sourceId: string | null;
  label: string;
  allDay: boolean;
}

/**
 * Upcoming events from Microsoft 365 and imported or subscribed calendars, soonest
 * first, for Home and the sidebar. Calendar requests are skipped while Microsoft
 * 365 is not connected or has no calendar permission.
 */
export function useUpcomingEvents(limit = 5, timedOnly = false) {
  const { events: microsoftEvents, available: microsoftAvailable } = useSyncExternalStore(
    subscribeMicrosoftCalendar,
    getMicrosoftCalendarSnapshot,
    getMicrosoftCalendarServerSnapshot,
  );
  const ical = useICalendar();
  const choice = useNextCalendarChoice();
  const selectionRevision = microsoftCalendarRevision;

  useEffect(() => {
    const release = acquireMicrosoftCalendarPolling();
    void refreshMicrosoftCalendar();
    return release;
  }, []);

  const now = Date.now();
  const upcoming = (event: CalendarEvent) => event.start && Date.parse(event.end ?? event.start) >= now;
  // Both sources supply chronological lists, so the first `limit` of each are enough.
  // All-day entries are dropped before the cut when only timed events are wanted,
  // or a run of holidays could hide the next real meeting.
  const entries: UpcomingEntry[] = [
    ...microsoftEvents.filter(event => upcoming(event) && !(timedOnly && event.allDay))
      .slice(0, limit).map(event => ({ event, sourceId: null, label: "Microsoft 365", allDay: Boolean(event.allDay) })),
    ...ical.events.filter(event => upcoming(event) && !(timedOnly && event.allDay)).slice(0, limit).map(event => ({ event, sourceId: event.sourceId, allDay: event.allDay,
      label: ical.sources.find(source => source.id === event.sourceId)?.name ?? "iCalendar" })),
  ].sort((a, b) => Date.parse(a.event.start!) - Date.parse(b.event.start!))
    .slice(0, limit);

  const isSelected = (entry: UpcomingEntry) =>
    sameCalendarEvent(choice.link, calendarLinkFromEvent({ ...entry.event, sourceId: entry.sourceId }));

  /** Use this event's title and invitees for the next recording. */
  const select = (entry: UpcomingEntry) => {
    const { event, sourceId } = entry;
    if (!sourceId && selectionRevision !== microsoftCalendarRevision) return;
    const saved = setPendingCalendar(calendarLinkFromEvent({ ...event, sourceId }), false, event.end);
    if (!saved) toast.error("Could not save the calendar selection on this device.");
  };

  return { entries, choice, isSelected, select, hasCalendars: microsoftAvailable || ical.sources.length > 0 };
}
