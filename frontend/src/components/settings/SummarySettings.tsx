"use client";

import { Fragment, useEffect, useRef, useState } from "react";
import { SummaryModelSettings } from "@/components/SummaryModelSettings";
import { SummaryLanguageSettings } from "@/components/SummaryLanguageSettings";
import { SummaryTemplateSettings } from "@/components/SummaryTemplateSettings";
import { LiveSharingSetting } from "@/components/LiveTranscriptSharing";
import { SettingsCard, SettingsColumns, SettingsRow } from "@/components/ui/settings-layout";
import { Switch } from "@/components/ui/switch";
import { Button } from "@/components/ui/button";
import { Dialog, DialogContent, DialogDescription, DialogFooter, DialogHeader, DialogTitle } from "@/components/ui/dialog";
import { ProviderDataAside } from "@/components/settings/summary-provider-parts";
import { providerLabel } from "@/components/settings/provider-data";
import { useSummaryConfig } from "@/contexts/ConfigContext";
import { useSummaryDestination, type SummaryDestination } from "@/hooks/useSummaryDestination";
import { ACCOUNT_PAUSED_NOTE, CHECKING_DESTINATION, accountChanged, automaticNotesDescription, destinationReviewRows } from "@/components/settings/summary-destination-review";

/**
 * The Summary page: provider and model, summary defaults and live assistance,
 * with what the selected provider receives beside them. Nothing here has a Save
 * button; each control saves as it changes.
 */
export function SummarySettings() {
  const { modelConfig, isAutoSummary, automaticSummaryBusy, toggleIsAutoSummary } = useSummaryConfig();
  const { destination, error, loading, refresh } = useSummaryDestination(true, modelConfig, isAutoSummary);
  const [review, setReview] = useState<SummaryDestination | null>(null);
  // The open review was replaced by a newer destination, for example after a refused stale approval.
  const [reviewChanged, setReviewChanged] = useState(false);
  const autoSwitch = useRef<HTMLButtonElement>(null);

  function openReview(value: SummaryDestination | null) {
    setReviewChanged(false);
    setReview(value);
  }

  // An open review always shows the current destination; the account is part of it.
  useEffect(() => {
    if (!review || !destination || destination.fingerprint === review.fingerprint) return;
    setReview(destination);
    setReviewChanged(true);
  }, [destination, review]);

  async function changeAutomaticSummary(enabled: boolean) {
    if (enabled && destination?.external) {
      openReview(destination);
    } else if (!enabled || destination) {
      await toggleIsAutoSummary(enabled, destination?.fingerprint);
    }
  }

  async function approveDestination() {
    if (!review) return;
    if (await toggleIsAutoSummary(true, review.fingerprint)) openReview(null);
    // A refusal (for example a changed account) reloads the review in place.
    refresh();
  }

  const reviewRequired = isAutoSummary && destination?.external && !destination.approved;
  const reviewIsCurrent = review !== null && destination?.fingerprint === review.fingerprint;
  return (
    <SettingsColumns aside={<ProviderDataAside provider={modelConfig.provider} ollamaEndpoint={modelConfig.ollamaEndpoint} customEndpoint={modelConfig.customOpenAIEndpoint} />}>
      <SummaryModelSettings />
      <SettingsCard>
        <SettingsRow title="Summarize automatically" htmlFor="summary-auto"
          description={automaticNotesDescription({ destination, error, isAutoSummary })}>
          {error ? <Button variant="outline" size="sm" onClick={refresh}>Check again</Button>
            : reviewRequired && <Button variant="outline" size="sm" disabled={automaticSummaryBusy} onClick={() => openReview(destination)}>
              {accountChanged(destination) ? "Review account" : "Review destination"}
            </Button>}
          <Switch ref={autoSwitch} id="summary-auto" checked={isAutoSummary} aria-busy={loading}
            disabled={automaticSummaryBusy || (!isAutoSummary && !destination)} onCheckedChange={changeAutomaticSummary} />
        </SettingsRow>
        <SummaryLanguageSettings />
        <SummaryTemplateSettings />
      </SettingsCard>
      <LiveSharingSetting />
      <Dialog open={review !== null} onOpenChange={open => { if (!open) openReview(null); }}>
        <DialogContent onCloseAutoFocus={event => {
          event.preventDefault();
          autoSwitch.current?.focus();
        }}>
          <DialogHeader>
            <DialogTitle>Allow automatic notes with {review && providerLabel(review.provider)}?</DialogTitle>
            <DialogDescription>ClawScribe will send the saved transcript and notes context to this destination. The context includes the local meeting date and weekday, duration when known, and title when permitted.</DialogDescription>
          </DialogHeader>
          {review && <div className="space-y-2 text-sm">
            <dl className="grid grid-cols-[auto_minmax(0,1fr)] gap-x-4 gap-y-1">
              {destinationReviewRows(review).map(row => <Fragment key={row.label}>
                <dt className="text-muted-foreground">{row.label}</dt>
                <dd className="break-all">{row.value}</dd>
              </Fragment>)}
            </dl>
            {accountChanged(review) && <p>{ACCOUNT_PAUSED_NOTE}</p>}
            {review.unencrypted && <p className="text-warning-foreground">This connection uses unencrypted HTTP.</p>}
            {error ? <p role="alert" className="text-destructive">{error}</p>
              : loading ? <p role="status" className="text-muted-foreground">{CHECKING_DESTINATION}</p>
              : reviewChanged && <p role="status">The destination changed. Check it again before allowing automatic notes.</p>}
          </div>}
          <DialogFooter>
            <Button variant="outline" onClick={() => openReview(null)}>Cancel</Button>
            <Button disabled={automaticSummaryBusy || !reviewIsCurrent} onClick={approveDestination}>Allow automatic notes</Button>
          </DialogFooter>
        </DialogContent>
      </Dialog>
    </SettingsColumns>
  );
}
