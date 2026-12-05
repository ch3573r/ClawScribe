'use client';

import React, { useEffect, useRef, useState, useCallback } from 'react';
import { listen } from '@tauri-apps/api/event';
import { toast } from 'sonner';
import { X, Check, ArrowBigDownDash } from 'lucide-react';
import { getDownloadTotalMb } from '@/lib/onboarding-summary-model';

interface DownloadProgress {
  modelName: string;
  displayName: string;
  progress: number;
  downloadedMb: number;
  totalMb: number;
  speedMbps: number;
  status: 'downloading' | 'completed' | 'error' | 'cancelled';
  unitLabel?: string;
  error?: string;
}

// Categorize error messages for better user experience
function categorizeError(error: string): string {
  const lowerError = error.toLowerCase();

  if (lowerError.includes('network') ||
    lowerError.includes('connection') ||
    lowerError.includes('timeout') ||
    lowerError.includes('failed to start download')) {
    return 'Network error - Check your internet connection';
  }

  if (lowerError.includes('status:') || lowerError.includes('http')) {
    return 'Server error - Download temporarily unavailable';
  }

  if (lowerError.includes('disk') ||
    lowerError.includes('write') ||
    lowerError.includes('file')) {
    return 'Storage error - Check available disk space';
  }

  if (lowerError.includes('invalid') || lowerError.includes('validation')) {
    return 'File validation failed - Please retry download';
  }

  // Fallback to original error
  return error;
}

// Custom toast component for download progress
function DownloadToastContent({ download }: { download: DownloadProgress }) {
  const isComplete = download.status === 'completed';
  const hasError = download.status === 'error';
  const isCancelled = download.status === 'cancelled';
  const unitLabel = download.unitLabel ?? 'MB';

  return (
    <div className="flex items-center gap-3 w-full max-w-sm bg-card rounded-lg shadow-lg border border-border p-3 relative">

      {/* Icon */}
      <div className={`flex-shrink-0 w-8 h-8 rounded-full flex items-center justify-center ${isComplete ? 'bg-[hsl(var(--theme-success-bg))]' : hasError ? 'bg-[hsl(var(--theme-error-bg))]' : isCancelled ? 'bg-muted' : 'bg-muted'
        }`}>
        {isComplete ? (
          <Check className="w-4 h-4 text-[hsl(var(--theme-success-fg))]" />
        ) : hasError ? (
          <X className="w-4 h-4 text-[hsl(var(--theme-error-fg))]" />
        ) : isCancelled ? (
          <X className="w-4 h-4 text-muted-foreground" />
        ) : (
          <ArrowBigDownDash className="size-5 text-muted-foreground " />
        )}
      </div>

      {/* Content */}
      <div className="flex-1 min-w-0">
        <div className="flex items-center justify-between gap-2 mb-1">
          <p className="text-sm font-medium text-foreground truncate">
            {download.displayName}
          </p>
        </div>

        {hasError ? (
          <p className="text-xs text-[hsl(var(--theme-error-fg))]">{download.error || 'Download failed'}</p>
        ) : isComplete ? (
          <p className="text-xs text-[hsl(var(--theme-success-fg))]">Download complete</p>
        ) : isCancelled ? (
          <p className="text-xs text-muted-foreground">Download cancelled</p>
        ) : (
          <>
            {/* Progress bar */}
            <div className="w-full h-1.5 bg-secondary rounded-full overflow-hidden mb-1.5">
              <div
                className="h-full bg-primary rounded-full transition-all duration-300"
                style={{ width: `${download.progress}%` }}
              />
            </div>

            {/* Progress text */}
            <div className="flex items-center justify-between text-xs text-muted-foreground">
              <span>
                {download.downloadedMb.toFixed(1)} / {download.totalMb.toFixed(1)} {unitLabel}
              </span>
              <span className="flex items-center gap-1">
                {download.speedMbps > 0 && (
                  <span>{download.speedMbps.toFixed(1)} {unitLabel}/s</span>
                )}
                <span className="text-foreground font-medium">
                  {Math.round(download.progress)}%
                </span>
              </span>
            </div>
          </>
        )}
      </div>
    </div>
  );
}

// Hook to manage download progress toasts
export function useDownloadProgressToast() {
  const [downloads, setDownloads] = useState<Map<string, DownloadProgress>>(new Map());
  const downloadsRef = useRef<Map<string, DownloadProgress>>(new Map());
  const cleanupTimersRef = useRef<Map<string, ReturnType<typeof setTimeout>>>(new Map());

  const clearCleanupTimer = useCallback((modelName: string) => {
    const existingTimer = cleanupTimersRef.current.get(modelName);
    if (existingTimer !== undefined) {
      clearTimeout(existingTimer);
      cleanupTimersRef.current.delete(modelName);
    }
  }, []);

  const showDownloadToast = useCallback((download: DownloadProgress) => {
    const toastId = `download-${download.modelName}`;

    // Determine duration based on status
    const getDuration = () => {
      switch (download.status) {
        case 'completed': return 3000;      // 3 seconds
        case 'cancelled': return 5000;      // 5 seconds
        case 'error': return 10000;         // 10 seconds
        case 'downloading': return Infinity; // Manual dismiss only
      }
    };

    toast.custom(
      () => <DownloadToastContent download={download} />,
      {
        position: 'top-right',
        id: toastId,
        duration: getDuration(),
      }
    );
  }, []);

  const updateDownload = useCallback((modelName: string, data: Partial<DownloadProgress>) => {
    clearCleanupTimer(modelName);
    const existing = downloadsRef.current.get(modelName) || {
      modelName,
      displayName: modelName,
      progress: 0,
      downloadedMb: 0,
      totalMb: 0,
      speedMbps: 0,
      status: 'downloading' as const,
    };

    const nextDownload: DownloadProgress = { ...existing, ...data };
    const updated = new Map(downloadsRef.current);
    updated.set(modelName, nextDownload);
    downloadsRef.current = updated;
    setDownloads(updated);
    showDownloadToast(nextDownload);
  }, [clearCleanupTimer, showDownloadToast]);

  const cleanupDownload = useCallback((modelName: string, delay: number = 4000) => {
    clearCleanupTimer(modelName);
    // Remove download from map after delay (allows toast to show and auto-dismiss)
    const timer = setTimeout(() => {
      cleanupTimersRef.current.delete(modelName);
      if (!downloadsRef.current.has(modelName)) return;
      const updated = new Map(downloadsRef.current);
      updated.delete(modelName);
      downloadsRef.current = updated;
      setDownloads(updated);
    }, delay);
    cleanupTimersRef.current.set(modelName, timer);
  }, [clearCleanupTimer]);

  // Clear all pending cleanup timers on unmount
  useEffect(() => {
    const timers = cleanupTimersRef.current;
    return () => {
      timers.forEach((timer) => clearTimeout(timer));
      timers.clear();
    };
  }, []);

  // Listen to Parakeet download events
  useEffect(() => {
    let disposed = false;
    const unlisteners: (() => void)[] = [];
    const register = (subscription: Promise<() => void>) => {
      void subscription.then((fn) => {
        if (disposed) {
          fn();
        } else {
          unlisteners.push(fn);
        }
      }).catch(() => {});
    };

    register(listen<{
      modelName: string;
      progress: number;
      downloaded_mb?: number;
      total_mb?: number;
      speed_mbps?: number;
      status?: string;
    }>('parakeet-model-download-progress', (event) => {
      if (disposed) return;
      const { modelName, progress, downloaded_mb, total_mb, speed_mbps, status } = event.payload;

      const downloadData: DownloadProgress = {
        modelName,
        displayName: 'Transcription Model (Parakeet)',
        progress,
        downloadedMb: downloaded_mb ?? 0,
        totalMb: total_mb ?? 670,
        speedMbps: speed_mbps ?? 0,
        status: status === 'cancelled'
          ? 'cancelled'
          : status === 'completed' || progress >= 100
          ? 'completed'
          : 'downloading',
      };

      updateDownload(modelName, downloadData);

      // Clean up cancelled downloads after delay to auto-dismiss toast
      if (downloadData.status === 'cancelled') {
        cleanupDownload(modelName, 6000); // 5s toast + 1s buffer
      }
    }));

    register(listen<{ modelName: string }>(
      'parakeet-model-download-complete',
      (event) => {
        if (disposed) return;
        const { modelName } = event.payload;
        const downloadData: DownloadProgress = {
          modelName,
          displayName: 'Transcription Model (Parakeet)',
          progress: 100,
          downloadedMb: 670,
          totalMb: 670,
          speedMbps: 0,
          status: 'completed',
        };
        updateDownload(modelName, downloadData);
        // Clean up after 4 seconds (completion toast duration is 3s + 1s buffer)
        cleanupDownload(modelName, 4000);
      }
    ));

    register(listen<{ modelName: string; error: string }>(
      'parakeet-model-download-error',
      (event) => {
        if (disposed) return;
        const { modelName, error } = event.payload;
        const downloadData: DownloadProgress = {
          modelName,
          displayName: 'Transcription Model (Parakeet)',
          progress: 0,
          downloadedMb: 0,
          totalMb: 670,
          speedMbps: 0,
          status: 'error',
          error: categorizeError(error),
        };
        updateDownload(modelName, downloadData);
        // Clean up after 11 seconds (error toast duration is 10s + 1s buffer)
        cleanupDownload(modelName, 11000);
      }
    ));

    return () => {
      disposed = true;
      unlisteners.forEach((fn) => fn());
    };
  }, [updateDownload, cleanupDownload]);

  // Listen to Built-in AI summary model download events
  useEffect(() => {
    let disposed = false;
    let unlistenFn: (() => void) | null = null;
    void listen<{
      model: string;
      progress: number;
      downloaded_mb?: number;
      total_mb?: number;
      speed_mbps?: number;
      status: string;
      error?: string;
    }>('builtin-ai-download-progress', (event) => {
      if (disposed) return;
      const { model, progress, downloaded_mb, total_mb, speed_mbps, status, error } = event.payload;

      const downloadData: DownloadProgress = {
        modelName: model,
        displayName: `Summary Model (${model})`,
        progress: progress ?? 0,
        downloadedMb: downloaded_mb ?? 0,
        totalMb: getDownloadTotalMb(total_mb, model),
        speedMbps: speed_mbps ?? 0,
        unitLabel: 'MiB',
        status: status === 'completed' || progress >= 100
          ? 'completed'
          : status === 'cancelled'
            ? 'cancelled'
            : status === 'error'
              ? 'error'
              : 'downloading',
        error: status === 'error' ? categorizeError(error || 'Download failed') : undefined,
      };

      updateDownload(model, downloadData);

      // Clean up finished downloads after delay to prevent endless toasts
      if (downloadData.status === 'completed') {
        cleanupDownload(model, 4000);  // 3s toast + 1s buffer
      } else if (downloadData.status === 'error') {
        cleanupDownload(model, 11000); // 10s toast + 1s buffer
      } else if (downloadData.status === 'cancelled') {
        cleanupDownload(model, 6000);  // 5s toast + 1s buffer
      }
    }).then((fn) => {
      if (disposed) {
        fn();
      } else {
        unlistenFn = fn;
      }
    }).catch(() => {});

    return () => {
      disposed = true;
      unlistenFn?.();
    };
  }, [updateDownload, cleanupDownload]);

  return { downloads };
}

// Component to initialize download toast listeners at app level
export function DownloadProgressToastProvider() {
  useDownloadProgressToast();
  return null;
}
