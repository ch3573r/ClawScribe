/**
 * Find in a saved meeting's transcript. Matching is literal, case-insensitive
 * and Unicode aware (so "Über" matches "über"), and never builds a regular
 * expression from user input.
 *
 * German spellings find each other, by the same rule as the library search
 * (`knowledge/store/literal.rs`):
 * - base fold: ß is ss and ä, ö, ü are a, o, u, so "grosseren", "grösseren"
 *   and "GRÖSSEREN" find "größeren";
 * - spelled fold: ß is ss and umlauts stay; the query written with ae/oe/ue
 *   finds umlauts in the text and the other way round.
 * A plain letter in the query never stands for ae/oe/ue in the text, so "due"
 * keeps its exact meaning.
 */

export interface FindableSegment { id: string; text: string }

export const MAX_FIND_QUERY_LENGTH = 200;

type Fold = 'base' | 'spelled';

const UMLAUT_BASE: Record<string, string> = { 'ä': 'a', 'ö': 'o', 'ü': 'u' };
const BASE_UMLAUT: Record<string, string> = { a: 'ä', o: 'ö', u: 'ü' };

function foldChar(char: string, mode: Fold): string {
  let folded = '';
  for (const lower of char.toLowerCase()) {
    if (lower === 'ß') folded += 'ss';
    else if (mode === 'base' && UMLAUT_BASE[lower]) folded += UMLAUT_BASE[lower];
    else folded += lower;
  }
  return folded;
}

function fold(value: string, mode: Fold): string {
  let folded = '';
  for (const char of value) folded += foldChar(char, mode);
  return folded;
}

/** The folded text with, for each folded code unit, the source range it came from. */
function foldWithOffsets(text: string, mode: Fold): { folded: string; starts: number[]; ends: number[] } {
  let folded = '';
  const starts: number[] = [];
  const ends: number[] = [];
  let offset = 0;
  for (const char of text) {
    const part = foldChar(char, mode);
    folded += part;
    for (let index = 0; index < part.length; index++) { starts.push(offset); ends.push(offset + char.length); }
    offset += char.length;
  }
  return { folded, starts, ends };
}

/** The query spelled the other way: ae/oe/ue as umlauts, and umlauts as ae/oe/ue. */
function spellingVariants(spelled: string): string[] {
  let asUmlauts = '';
  for (let index = 0; index < spelled.length; index++) {
    const umlaut = BASE_UMLAUT[spelled[index]];
    if (umlaut && spelled[index + 1] === 'e') { asUmlauts += umlaut; index++; }
    else asUmlauts += spelled[index];
  }
  let asDigraphs = '';
  for (const char of spelled) asDigraphs += UMLAUT_BASE[char] ? `${UMLAUT_BASE[char]}e` : char;
  return [...new Set([asUmlauts, asDigraphs])].filter(variant => variant !== spelled);
}

export function normalizeFindQuery(query: string): string {
  return query.trim().replace(/\s+/g, ' ').slice(0, MAX_FIND_QUERY_LENGTH);
}

export interface FindRange { start: number; end: number }

/** Character ranges of every match of the query in the text, in order and without overlap. */
export function findRanges(text: string, query: string): FindRange[] {
  const normalized = normalizeFindQuery(query);
  const needle = fold(normalized, 'base');
  if (!needle) return [];
  const found: FindRange[] = [];
  const collect = (mode: Fold, pattern: string) => {
    const { folded, starts, ends } = foldWithOffsets(text, mode);
    for (let from = folded.indexOf(pattern); from >= 0; from = folded.indexOf(pattern, from + pattern.length)) {
      found.push({ start: starts[from], end: ends[from + pattern.length - 1] });
    }
  };
  collect('base', needle);
  for (const variant of spellingVariants(fold(normalized, 'spelled'))) collect('spelled', variant);
  found.sort((a, b) => a.start - b.start || a.end - b.end);
  const merged: FindRange[] = [];
  for (const range of found) {
    const last = merged[merged.length - 1];
    if (last && range.start < last.end) last.end = Math.max(last.end, range.end);
    else merged.push({ ...range });
  }
  return merged;
}

export interface TranscriptMatch { id: string; index: number; count: number }

/** Segments containing the query, in transcript order, with their position. */
export function findTranscriptMatches(segments: readonly FindableSegment[], query: string): TranscriptMatch[] {
  if (!normalizeFindQuery(query)) return [];
  const matches: TranscriptMatch[] = [];
  segments.forEach((segment, index) => {
    const count = findRanges(segment.text, query).length;
    if (count > 0) matches.push({ id: segment.id, index, count });
  });
  return matches;
}

/** The match after or before the current one, wrapping at the ends. */
export function stepMatch(current: number, total: number, direction: 1 | -1): number {
  if (total <= 0) return -1;
  if (current < 0 || current >= total) return direction === 1 ? 0 : total - 1;
  return (current + direction + total) % total;
}

export interface HighlightPart { text: string; match: boolean }

/** Split text into plain and matching parts for rendering with <mark>. */
export function splitForHighlight(text: string, query: string): HighlightPart[] {
  const ranges = findRanges(text, query);
  if (!ranges.length) return [{ text, match: false }];
  const parts: HighlightPart[] = [];
  let cursor = 0;
  for (const { start, end } of ranges) {
    if (start > cursor) parts.push({ text: text.slice(cursor, start), match: false });
    parts.push({ text: text.slice(start, end), match: true });
    cursor = end;
  }
  if (cursor < text.length) parts.push({ text: text.slice(cursor), match: false });
  return parts;
}
