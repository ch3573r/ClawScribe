'use client';

import { useState, useEffect, useRef, useCallback } from 'react';
import { motion } from 'framer-motion';
import { useSidebar } from '@/components/Sidebar/SidebarProvider';
import { usePermissionCheck } from '@/hooks/usePermissionCheck';
import { useRecordingState, RecordingStatus } from '@/contexts/RecordingStateContext';
import { useTranscriptMeta } from '@/contexts/TranscriptContext';
import { useTranscriptionConfig } from '@/contexts/ConfigContext';
import { useLiveAssistanceOwner } from '@/contexts/LiveAssistanceContext';
import { StatusOverlays } from '@/app/_components/StatusOverlays';
import { SettingsModals } from './_components/SettingsModal';
import { TranscriptPanel } from './_components/TranscriptPanel';
import { LiveAssistanceDock } from '@/components/LiveAssistanceDock';
import { HomeDashboard } from '@/components/HomeDashboard';
import { RecordingControls } from '@/components/RecordingControls';
import { ActiveRecordingTitle } from './_components/ActiveRecordingTitle';
import { KeepOnThisPcNote, KeepOnThisPcSwitch } from '@/components/KeepOnThisPc';
import { useMeetingLocalOnly } from '@/hooks/useMeetingLocalOnly';
import { useActiveRecordingId } from '@/hooks/useActiveRecordingId';
import { useModalState } from '@/hooks/useModalState';
import { useRecordingStart } from '@/hooks/useRecordingStart';
import { useTranscriptRecovery } from '@/hooks/useTranscriptRecovery';
import { describeRecoveryResult, RECOVERY_OPEN_ALL, RECOVERY_OPEN_EVENT, RECOVERY_OPEN_REQUEST } from '@/lib/interruptedRecordings';
import { TranscriptRecovery } from '@/components/TranscriptRecovery';
import { toast } from 'sonner';
import { useRouter } from 'next/navigation';
import { LIVE_MODEL_FAILURE_MESSAGE, transcriptionSettingsPath } from '@/lib/start-error';
import { Button } from '@/components/ui/button';
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from '@/components/ui/dialog';

export default function Home() {
  // Local page state (not moved to contexts)
  const [showRecoveryDialog, setShowRecoveryDialog] = useState(false);
  const recoveryDialogOpen = useRef(false);
  useEffect(() => { recoveryDialogOpen.current = showRecoveryDialog; }, [showRecoveryDialog]);

  // Use contexts for state management
  // Subscribes to title and presence only, so Home does not re-render per live segment.
  const { meetingTitle, setActiveRecordingTitle, hasTranscripts, recordingBinding } = useTranscriptMeta();
  const { transcriptModelConfig, selectedDevices } = useTranscriptionConfig();
  const recordingState = useRecordingState();
  const liveAssistance = useLiveAssistanceOwner();

  // Extract status from global state
  const { status, isRecording, isStarting, isStopping, isProcessing, isSaving } = recordingState;
  // Keep on this PC is stored under the ID the saved meeting will have. Only an ID
  // that belongs to the current session is used (from the start event, or from the
  // core's state after a reload); otherwise the switch is hidden.
  const keepRecordingId = useActiveRecordingId(isRecording, recordingState.sessionId, recordingBinding);
  const recordingLocalOnly = useMeetingLocalOnly(keepRecordingId);

  // Hooks
  const { hasMicrophone } = usePermissionCheck();
  const { sidebarOffset, isSidebarResizing, refetchMeetings, liveReadiness, nextMeetingTitle, setNextMeetingTitle,
    setIsMeetingActive, recordingActionReason } = useSidebar();
  const { modals, messages, showModal, hideModal, modelStartFailure, dismissModelStartFailure } = useModalState(transcriptModelConfig);
  const handleTranscriptionError = useCallback((message: string) => {
    showModal('errorAlert', message);
  }, [showModal]);
  const isRecordingDisabled = isStarting || isStopping || isProcessing || isSaving;
  const recordingBusy = useRef(false);
  useEffect(() => { recordingBusy.current = isRecording || isRecordingDisabled; }, [isRecording, isRecordingDisabled]);
  const { handleRecordingStart } = useRecordingStart(setIsMeetingActive);
  const startFromHome = async () => {
    if (recordingActionReason) return;
    if (await handleRecordingStart(nextMeetingTitle)) {
      setNextMeetingTitle(current => current === nextMeetingTitle ? '' : current);
    }
  };

  // Recovery hook
  const {
    recoverableMeetings,
    isLoading: isRecoveryScanning,
    scanFailed: recoveryScanFailed,
    hasUnverifiedFolders,
    scanCoverage: recoveryScanCoverage,
    isThoroughScan: recoveryThoroughScan,
    checkForRecoverableTranscripts,
    keepRecoverableMeeting,
    recoverMeeting,
    loadMeetingTranscripts,
    saveOfflineTranscript,
    deleteRecoverableMeeting
  } = useTranscriptRecovery();

  const router = useRouter();

  // Startup recovery check
  useEffect(() => {
    const performStartupChecks = async () => {
      try {
        // Offer recovery automatically when idle. An open dialog owns its scan.
        if (recoveryDialogOpen.current || recordingState.isRecording ||
          status === RecordingStatus.STARTING ||
          status === RecordingStatus.STOPPING ||
          status === RecordingStatus.PROCESSING_TRANSCRIPTS ||
          status === RecordingStatus.SAVING) {
          return;
        }

        // Recovery copies that have not been saved are never expired by age.
        await checkForRecoverableTranscripts();
      } catch (error) {
        console.error('Failed to perform startup checks:', error);
      }
    };

    performStartupChecks();
  }, [checkForRecoverableTranscripts, recordingState.isRecording, status]);

  // Settings > General and the failed audio save notice can ask for the dialog
  // ("Interrupted recordings"). A user-requested scan can also find older
  // recordings during capture.
  useEffect(() => {
    const openRequested = () => {
      let requested: string | null = null;
      try {
        requested = sessionStorage.getItem(RECOVERY_OPEN_REQUEST);
        sessionStorage.removeItem(RECOVERY_OPEN_REQUEST);
      } catch {
        return;
      }
      if (!requested) return;
      // "Show kept" also lists the recordings the user asked not to be asked about.
      setShowRecoveryDialog(true);
      void checkForRecoverableTranscripts({ includeKept: requested === RECOVERY_OPEN_ALL });
    };
    openRequested();
    if (typeof window === 'undefined') return;
    window.addEventListener(RECOVERY_OPEN_EVENT, openRequested);
    return () => window.removeEventListener(RECOVERY_OPEN_EVENT, openRequested);
  }, [checkForRecoverableTranscripts]);

  // Watch for recoverable meetings changes and show dialog once per session
  useEffect(() => {
    // Only show dialog if we have meetings and haven't shown it yet this session
    // A scan that stopped early may have missed a recording: say so once.
    if (recoverableMeetings.length > 0 || recoveryScanFailed || recoveryScanCoverage?.truncated) {
      const shownThisSession = sessionStorage.getItem('recovery_dialog_shown');
      if (!shownThisSession) {
        setShowRecoveryDialog(true);
        sessionStorage.setItem('recovery_dialog_shown', 'true');
      }
    }
  }, [recoverableMeetings, recoveryScanFailed, recoveryScanCoverage]);

  // Leaving Home cancels the pending jump to the recovered meeting.
  const openRecovered = useRef<ReturnType<typeof setTimeout> | undefined>(undefined);
  const onHome = useRef(true);
  useEffect(() => {
    onHome.current = true;
    return () => { onHome.current = false; clearTimeout(openRecovered.current); };
  }, []);

  // Handle recovery with toast notifications and navigation
  const handleRecovery = async (meetingId: string, options?: import('@/hooks/useTranscriptRecovery').RecoverOptions) => {
    const result = await recoverMeeting(meetingId, options);

    if (result.success) {
      const notice = describeRecoveryResult(result);
      toast.success(notice.title, {
        description: notice.description,
        action: result.meetingId ? {
          label: 'View meeting',
          onClick: () => {
            router.push(`/meeting-details?id=${result.meetingId}`);
          }
        } : undefined,
        duration: 10000,
      });

      // Refresh sidebar to show the newly recovered meeting
      await refetchMeetings();

      if (result.remainingCount === 0) {
        setShowRecoveryDialog(false);
        sessionStorage.removeItem('recovery_dialog_shown');

        if (result.meetingId && !recordingBusy.current && onHome.current) {
          clearTimeout(openRecovered.current);
          openRecovered.current = setTimeout(() => {
            if (!recordingBusy.current) router.push(`/meeting-details?id=${result.meetingId}`);
          }, 2000);
        }
      }
    }
  };

  const handleDialogClose = () => {
    setShowRecoveryDialog(false);
    // Keep a failed or incomplete scan dismissed for this session. Settings can reopen it.
    if (recoverableMeetings.length === 0 && !recoveryScanFailed && !recoveryScanCoverage?.truncated) {
      sessionStorage.removeItem('recovery_dialog_shown');
    }
  };

  // Computed values using global status
  const isProcessingStop = status === RecordingStatus.PROCESSING_TRANSCRIPTS || isProcessing;
  const isRecordingOrStarting = recordingState.isRecording || isStarting;

  return (
    <motion.div
      initial={{ opacity: 0, y: 20 }}
      animate={{ opacity: 1, y: 0 }}
      transition={{ duration: 0.3, ease: 'easeOut' }}
      className="flex h-full flex-col bg-background"
    >
      {/* All Modals supported*/}
      <SettingsModals
        modals={modals}
        messages={messages}
        onClose={hideModal}
      />
      <Dialog open={modelStartFailure !== null} onOpenChange={open => { if (!open) dismissModelStartFailure(); }}>
        <DialogContent>
          <DialogHeader>
            <DialogTitle>Live transcription couldn’t start</DialogTitle>
            <DialogDescription>{modelStartFailure && LIVE_MODEL_FAILURE_MESSAGE[modelStartFailure]}</DialogDescription>
          </DialogHeader>
          {recordingState.modeError && <p role="alert" className="text-sm text-destructive">{recordingState.modeError}</p>}
          <DialogFooter>
            <Button variant="outline" onClick={() => {
              dismissModelStartFailure();
              router.push(transcriptionSettingsPath(liveReadiness.data?.provider));
            }}>Transcription settings</Button>
            <Button disabled={recordingState.isSavingMode} onClick={async () => {
              if (await recordingState.setRecordingMode('audio_only')) dismissModelStartFailure();
            }}>Use audio-only mode</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>

      {/* Recovery Dialog */}
      <TranscriptRecovery
        isOpen={showRecoveryDialog}
        recordingActive={isRecording}
        onClose={handleDialogClose}
        recoverableMeetings={recoverableMeetings}
        isScanning={isRecoveryScanning}
        scanFailed={recoveryScanFailed}
        hasUnverifiedFolders={hasUnverifiedFolders}
        scanCoverage={recoveryScanCoverage}
        isThoroughScan={recoveryThoroughScan}
        onRetryScan={() => { void checkForRecoverableTranscripts(); }}
        onScanAgain={() => { void checkForRecoverableTranscripts({ thorough: true }); }}
        onRecover={handleRecovery}
        onDelete={deleteRecoverableMeeting}
        onKeep={keepRecoverableMeeting}
        onLoadPreview={loadMeetingTranscripts}
        onSaveOfflineTranscript={saveOfflineTranscript}
      />
      <div className="flex flex-1 overflow-hidden">
        {isRecordingOrStarting || hasTranscripts || isProcessingStop || isStopping ? (
          <>
            <div className="flex min-h-0 min-w-0 flex-1 flex-col">
              {isRecording && recordingState.sessionId && !isRecordingDisabled && (
                <div className="flex shrink-0 flex-col items-center gap-1 border-b border-border bg-card px-4 py-2">
                  <div className="flex flex-wrap items-center justify-center gap-x-4 gap-y-1">
                    <ActiveRecordingTitle key={recordingState.sessionId} sessionId={recordingState.sessionId} onSaved={setActiveRecordingTitle} />
                    {keepRecordingId && <KeepOnThisPcSwitch control={recordingLocalOnly} id="recording-keep-on-this-pc" />}
                  </div>
                  {keepRecordingId && <KeepOnThisPcNote control={recordingLocalOnly} id="recording-keep-on-this-pc" className="text-center" />}
                </div>
              )}
              <LiveAssistanceDock
                sessionId={isRecording && !isStopping && !isProcessingStop && recordingState.sessionMode === 'live' ? recordingState.sessionId : null}
                verificationError={isRecordingOrStarting && !isStopping ? recordingState.verificationError : null}
                onRetryStatus={() => { recordingState.retryVerification(); void liveAssistance.refresh(); }}>
                <TranscriptPanel isProcessingStop={isProcessingStop} isStopping={isStopping} />
              </LiveAssistanceDock>
            </div>

            {/* Floating pause/stop controls for the active recording. Hidden once
                we move into transcript processing/saving (StatusOverlays take over). */}
            {(hasMicrophone || isRecording) && !recordingState.floatingControlsVisible &&
              status !== RecordingStatus.PROCESSING_TRANSCRIPTS &&
              status !== RecordingStatus.SAVING && (
                <div className="fixed bottom-12 left-0 right-0 z-10 pointer-events-none">
                  <div
                    className={`flex justify-center ${isSidebarResizing ? '' : 'transition-[margin] duration-300'}`}
                    style={{ marginLeft: sidebarOffset }}
                  >
                    <div className="pointer-events-auto rounded-full border border-border shadow-lg">
                      <RecordingControls
                        variant="floating"
                        isRecording={recordingState.isRecording}
                        onRecordingStart={startFromHome}
                        onStopInitiated={() => recordingState.setStatus(RecordingStatus.STOPPING)}
                        onTranscriptionError={handleTranscriptionError}
                        isRecordingDisabled={isRecordingDisabled || (!isRecording && Boolean(recordingActionReason))}
                        startDisabledReason={recordingActionReason}
                        isParentProcessing={isProcessingStop}
                        selectedDevices={selectedDevices}
                        meetingName={meetingTitle}
                      />
                    </div>
                  </div>
                </div>
              )}

            <StatusOverlays
              isProcessing={status === RecordingStatus.PROCESSING_TRANSCRIPTS && !recordingState.isRecording}
              isSaving={status === RecordingStatus.SAVING}
            />
          </>
        ) : (
          <HomeDashboard
            isRecording={recordingState.isRecording}
            isProcessingStop={isProcessingStop}
            isRecordingDisabled={isRecordingDisabled}
            meetingName={meetingTitle}
            onRecordingStart={startFromHome}
            onStopInitiated={() => recordingState.setStatus(RecordingStatus.STOPPING)}
            onTranscriptionError={handleTranscriptionError}
          />
        )}
      </div>
    </motion.div>
  );
}
