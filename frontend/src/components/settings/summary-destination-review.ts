import { providerLabel } from "@/components/settings/provider-data";

/** What `get_automatic_summary_destination` reports. Account labels are personal data: never log them. */
export interface DestinationReviewFacts {
  provider: string;
  model: string;
  endpoint: string | null;
  external: boolean;
  approved: boolean;
  /** For Codex and Claude Code: the account the provider reports now. */
  account?: string | null;
  /** For Codex and Claude Code: the account that was approved, if any. */
  approvedAccount?: string | null;
}

export const CHECKING_DESTINATION = "Checking the summary provider…";
export const ACCOUNT_PAUSED_NOTE = "Automatic notes are paused until you approve the new account.";
const DEFAULT_DESCRIPTION = "Generate notes with your selected summary provider after a recording is saved.";
const REVIEW_REQUIRED = "Review what ClawScribe sends before automatic notes can run.";

/** True when a sign-in provider now reports another account than the approved one. */
export function accountChanged(review: DestinationReviewFacts | null | undefined): boolean {
  return Boolean(review?.account && review.approvedAccount && review.approvedAccount !== review.account);
}

/** Plain rows for the review: provider, model, and the account or address. */
export function destinationReviewRows(review: DestinationReviewFacts): { label: string; value: string }[] {
  const rows = [
    { label: "Provider", value: providerLabel(review.provider) },
    { label: "Model", value: review.model },
  ];
  if (review.account) {
    if (accountChanged(review)) {
      rows.push({ label: "Approved", value: review.approvedAccount! }, { label: "Signed in now", value: review.account });
    } else {
      rows.push({ label: "Account", value: review.account });
    }
  } else if (review.endpoint) {
    rows.push({ label: "Address", value: review.endpoint });
  }
  return rows;
}

/** The description under "Summarize automatically" in Settings. */
export function automaticNotesDescription({ destination, error, isAutoSummary }: {
  destination: DestinationReviewFacts | null; error: string | null; isAutoSummary: boolean;
}): string {
  if (error) return error;
  if (!destination) return CHECKING_DESTINATION;
  if (isAutoSummary && accountChanged(destination)) {
    return `Approved: ${destination.approvedAccount}. Signed in now: ${destination.account}. ${ACCOUNT_PAUSED_NOTE}`;
  }
  if (isAutoSummary && destination.external && !destination.approved) return REVIEW_REQUIRED;
  if (isAutoSummary && destination.account) {
    return `Generates notes with ${providerLabel(destination.provider)} after a recording is saved. Signed in as ${destination.account}.`;
  }
  return DEFAULT_DESCRIPTION;
}

/** The import dialog's line for "Generate a summary for each meeting". */
export function importSummaryDescription(destination: DestinationReviewFacts): string {
  const label = providerLabel(destination.provider);
  if (!destination.external) return `Generates summaries locally with ${label}.`;
  const where = destination.account
    ? `${label}, signed in as ${destination.account}`
    : destination.endpoint ? `${label} (${destination.endpoint})` : label;
  const changed = accountChanged(destination) ? ` This is not the account approved for automatic notes.` : "";
  return `Sends the transcripts and notes context to ${where}. The context includes each meeting’s local date and weekday, duration when known, and title when permitted.${changed}`;
}
