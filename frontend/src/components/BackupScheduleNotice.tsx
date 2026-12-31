'use client';

import { useEffect } from 'react';
import { useRouter } from 'next/navigation';
import { toast } from 'sonner';
import { observeBackupSchedule } from '@/lib/backupSchedule';

const noticeId = 'scheduled-backup-problem';

export function BackupScheduleNotice() {
  const router = useRouter();
  useEffect(() => {
    let shown = '';
    const stop = observeBackupSchedule((status, error) => {
      if (!error && status?.running) return;
      const title = error ? 'Could not check scheduled backups'
        : !status?.enabled ? ''
        : status.last_error ? 'Scheduled backup needs attention'
        : status.missing_documents ? 'Scheduled backup is missing reference files'
        : status.incomplete_meetings ? 'Scheduled backup has incomplete audio'
        : '';
      // The scheduler may retry the same failure for hours. Don't repeatedly
      // interrupt the user or expose a path, meeting title or raw error.
      const key = title ? title + (status?.last_success ?? '') : '';
      if (key === shown) return;
      shown = key;
      if (!title) {
        toast.dismiss(noticeId);
        return;
      }
      toast.warning(title, {
        id: noticeId,
        duration: Infinity,
        description: 'Review Backup and restore in Settings → General.',
        action: {
          label: 'Settings',
          onClick: () => {
            if (window.location.pathname.replace(/\/$/, '') === '/settings') {
              window.dispatchEvent(new CustomEvent('open-settings-tab', { detail: 'general' }));
            } else router.push('/settings?tab=general');
          },
        },
      });
    });
    return () => { stop(); toast.dismiss(noticeId); };
  }, [router]);
  return null;
}
