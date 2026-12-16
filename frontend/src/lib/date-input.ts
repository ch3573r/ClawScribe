// Calendar date helpers for the shared date control. Values stay ISO
// (YYYY-MM-DD) and are read as local calendar days, never as UTC instants.

export interface CalendarDay {
  iso: string;
  day: number;
  inMonth: boolean;
}

export function toIsoDate(date: Date): string {
  const pad = (value: number) => String(value).padStart(2, "0");
  return `${date.getFullYear()}-${pad(date.getMonth() + 1)}-${pad(date.getDate())}`;
}

/** A local date for a valid ISO calendar day, or null. */
export function parseIsoDate(value: string | null | undefined): Date | null {
  const match = /^(\d{4})-(\d{2})-(\d{2})$/.exec(value ?? "");
  if (!match) return null;
  const [year, month, day] = match.slice(1).map(Number);
  const date = new Date(year, month - 1, day);
  return date.getFullYear() === year && date.getMonth() === month - 1 && date.getDate() === day ? date : null;
}

/** Moves an ISO day by whole days or months; months clamp to the last day. */
export function shiftIsoDate(value: string, days: number, months = 0): string {
  const date = parseIsoDate(value) ?? new Date();
  if (months) {
    const target = new Date(date.getFullYear(), date.getMonth() + months, 1);
    const last = new Date(target.getFullYear(), target.getMonth() + 1, 0).getDate();
    target.setDate(Math.min(date.getDate(), last));
    return toIsoDate(target);
  }
  return toIsoDate(new Date(date.getFullYear(), date.getMonth(), date.getDate() + days));
}

/** The first weekday (0 = Sunday) for the interface locale, Monday when unknown. */
export function firstDayOfWeek(locale?: string): number {
  try {
    const info = new Intl.Locale(locale ?? Intl.DateTimeFormat().resolvedOptions().locale) as Intl.Locale & {
      weekInfo?: { firstDay: number };
      getWeekInfo?: () => { firstDay: number };
    };
    const firstDay = info.getWeekInfo?.().firstDay ?? info.weekInfo?.firstDay;
    if (firstDay) return firstDay % 7;
  } catch { /* Fall back below. */ }
  return 1;
}

/** Six weeks covering the month, starting on the locale's first weekday. */
export function monthGrid(year: number, month: number, weekStart: number): CalendarDay[] {
  const first = new Date(year, month, 1);
  const offset = (first.getDay() - weekStart + 7) % 7;
  return Array.from({ length: 42 }, (_, index) => {
    const date = new Date(year, month, 1 - offset + index);
    return { iso: toIsoDate(date), day: date.getDate(), inMonth: date.getMonth() === month };
  });
}
