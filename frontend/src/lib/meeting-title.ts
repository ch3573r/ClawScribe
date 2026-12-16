// Recordings without a calendar event are stored as "Meeting DD_MM_YY_HH_MM_SS".
// The stored title also names the meeting's folder, so it stays as it is; only
// what the user reads is formatted as a local date and time.

const DEFAULT_TITLE = /^Meeting (\d{2})_(\d{2})_(\d{2})_(\d{2})_(\d{2})_(\d{2})$/;

/** The date and time a default title encodes, or null for any other title. */
export function defaultTitleDate(title: string): Date | null {
  const match = DEFAULT_TITLE.exec(title.trim());
  if (!match) return null;
  const [day, month, year, hour, minute, second] = match.slice(1).map(Number);
  const date = new Date(2000 + year, month - 1, day, hour, minute, second);
  // Reject impossible values such as 31_02 instead of rolling them over.
  const valid = date.getDate() === day && date.getMonth() === month - 1 && date.getHours() === hour
    && date.getMinutes() === minute && date.getSeconds() === second;
  return valid ? date : null;
}

/** A title to show: default titles read as "Meeting" plus the local date and time. */
export function displayMeetingTitle(title: string, locale?: string): string {
  const date = defaultTitleDate(title);
  if (!date) return title;
  return `Meeting ${new Intl.DateTimeFormat(locale, { dateStyle: "medium", timeStyle: "short" }).format(date)}`;
}
