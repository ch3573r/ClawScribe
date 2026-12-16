"use client";

import { useCallback, useEffect, useState } from "react";
import { fetchRecoveryCandidates, type ScanCoverage } from "@/hooks/useTranscriptRecovery";

/**
 * How many interrupted recordings there are right now (browser data and the
 * core's scan of the recording folders), and whether a scan should be retried.
 * The caller can defer the scan during recording startup or shutdown.
 * `scanAgain` runs the wider scan (up to 30 seconds) after an incomplete one.
 */
export function useInterruptedRecordings(enabled: boolean) {
  const [count, setCount] = useState(0);
  const [keptCount, setKeptCount] = useState(0);
  const [loading, setLoading] = useState(false);
  const [scanFailed, setScanFailed] = useState(false);
  const [hasUnverifiedFolders, setHasUnverifiedFolders] = useState(false);
  const [waitingForAudio, setWaitingForAudio] = useState(false);
  const [coverage, setCoverage] = useState<ScanCoverage | null>(null);
  const [request, setRequest] = useState({ tick: 0, thorough: false });

  useEffect(() => {
    if (!enabled) {
      setCount(0);
      setKeptCount(0);
      setLoading(false);
      setScanFailed(false);
      setHasUnverifiedFolders(false);
      setWaitingForAudio(false);
      setCoverage(null);
      return;
    }
    let active = true;
    setLoading(true);
    setCount(0);
    setKeptCount(0);
    fetchRecoveryCandidates(request.thorough ? { thorough: true } : {})
      .then(({ candidates, keptCount: kept, scanFailed: failed, scan }) => {
        if (active) {
          setCount(candidates.length);
          setKeptCount(kept);
          setScanFailed(failed);
          setHasUnverifiedFolders(candidates.some(candidate => candidate.folderUnverified));
          setWaitingForAudio(scan.waitingForAudio === true);
          setCoverage(failed ? null : {
            truncated: scan.truncated, incomplete: scan.incomplete ?? null, unreachableRoots: scan.unreachableRoots ?? [],
          });
        }
      })
      .catch(() => { if (active) setScanFailed(true); })
      .finally(() => { if (active) setLoading(false); });
    return () => { active = false; };
  }, [enabled, request]);

  const refresh = useCallback(() => setRequest(previous => ({ tick: previous.tick + 1, thorough: false })), []);
  const scanAgain = useCallback(() => setRequest(previous => ({ tick: previous.tick + 1, thorough: true })), []);
  return {
    count, keptCount, loading, scanFailed, hasUnverifiedFolders, waitingForAudio, coverage,
    thoroughScanning: loading && request.thorough, refresh, scanAgain,
  };
}
