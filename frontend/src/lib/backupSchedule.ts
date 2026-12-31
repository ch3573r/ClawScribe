import { invoke } from '@tauri-apps/api/core';
import { listen } from '@tauri-apps/api/event';

export interface ScheduleStatus {
  enabled: boolean;
  exclude_audio: boolean;
  running: boolean;
  destination: string | null;
  last_success: number | null;
  last_backup_audio_excluded: boolean;
  last_error: string | null;
  incomplete_meetings: number;
  missing_documents: number;
  last_complete: number | null;
  skipped_template_items: number;
  omitted_saved_live_answers: number;
}

type Observer = (status: ScheduleStatus | null, error: string) => void;
const observers = new Set<Observer>();
let subscription: Promise<() => void> | undefined;
let lastStatus: ScheduleStatus | null = null;
let revision = 0;

export async function refreshBackupSchedule() {
  const request = ++revision;
  let error = '';
  try {
    const status = await invoke<ScheduleStatus>('scheduled_backup_status');
    if (request === revision) lastStatus = status;
  } catch {
    error = 'Could not check the scheduled backup. Open backup settings and try again.';
  }
  if (request === revision) {
    for (const observer of observers) observer(lastStatus, error);
  }
}

// The app-wide warning and the backup dialog share one native listener.
export function observeBackupSchedule(observer: Observer) {
  observers.add(observer);
  if (!subscription) {
    const refresh = () => { if (subscription === pending) void refreshBackupSchedule(); };
    const pending = listen('backup-schedule-changed', refresh);
    subscription = pending;
    void pending.then(refresh, refresh);
  } else {
    if (lastStatus) observer(lastStatus, '');
    void refreshBackupSchedule();
  }
  return () => {
    observers.delete(observer);
    if (!observers.size) {
      revision++;
      lastStatus = null;
      void subscription?.then(stop => stop(), () => {});
      subscription = undefined;
    }
  };
}
