//! Small literal-search results from current saved rows. No model or index counts.
use super::{display, folded_char, materialize, ReadContext, SelectedRow, TextBlob, READ_BYTES};
use crate::knowledge::{retrieval, types::*};
use serde::Serialize;
use sqlx::{Connection, FromRow, SqliteConnection, SqlitePool};
use std::{
    cell::Cell,
    collections::HashSet,
    sync::{atomic::AtomicBool, Arc},
    time::{Duration, Instant},
};

pub(crate) const MAX_QUERY_CHARS: usize = 256;
const MAX_ROWS: usize = 50_000;
const SCAN_BYTES: usize = 32 * 1024 * 1024;
const PAGE: usize = 128;
const CONTEXT_BYTES: usize = 100;
const APP_LIMIT: usize = 50;
static SEARCH_SLOT: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(1);

/// German spellings vary between speech engines and keyboards. Literal search
/// therefore compares two folds of the canonical lowercase text:
/// - the base fold, where ß is ss and ä, ö, ü are a, o, u, so "grosseren",
///   "grösseren" and "GRÖSSEREN" find "größeren";
/// - the spelled fold, where ß is ss and umlauts stay, compared with the query
///   written with ae/oe/ue as umlauts ("groesseren" finds "größeren") or with
///   umlauts written as ae/oe/ue ("größeren" finds "groesseren").
///
/// A plain base letter in the query never matches a two-letter spelling in the
/// text, so English words such as "due" or "true" keep their exact meaning.
#[derive(Clone, Copy, PartialEq)]
enum Fold {
    Spelled,
    Base,
}

fn push_folded(ch: char, fold: Fold, mut push: impl FnMut(char)) {
    for lower in folded_char(ch) {
        match lower {
            'ß' => {
                push('s');
                push('s');
            }
            'ä' if fold == Fold::Base => push('a'),
            'ö' if fold == Fold::Base => push('o'),
            'ü' if fold == Fold::Base => push('u'),
            other => push(other),
        }
    }
}

fn fold_text(text: &str, fold: Fold) -> String {
    let mut folded = String::with_capacity(text.len());
    for ch in text.chars() {
        push_folded(ch, fold, |lower| folded.push(lower));
    }
    folded
}

const fn umlaut(vowel: char) -> Option<char> {
    match vowel {
        'a' => Some('ä'),
        'o' => Some('ö'),
        'u' => Some('ü'),
        _ => None,
    }
}

const fn base_vowel(umlaut: char) -> Option<char> {
    match umlaut {
        'ä' => Some('a'),
        'ö' => Some('o'),
        'ü' => Some('u'),
        _ => None,
    }
}

/// One query term and the spellings that may stand for it.
#[derive(Clone, PartialEq)]
struct Term {
    /// The spelled fold of the query, used to choose the index anchor.
    spelled: String,
    /// Compared with the base fold of the text.
    base: String,
    /// Compared with the spelled fold of the text.
    variants: Vec<String>,
}

impl Term {
    fn new(term: &str) -> Option<Self> {
        let spelled = fold_text(term, Fold::Spelled);
        if spelled.is_empty() {
            return None;
        }
        let base = fold_text(term, Fold::Base);
        let mut digraphs_as_umlauts = String::with_capacity(spelled.len());
        let mut chars = spelled.chars().peekable();
        while let Some(ch) = chars.next() {
            match umlaut(ch) {
                Some(umlaut) if chars.peek() == Some(&'e') => {
                    chars.next();
                    digraphs_as_umlauts.push(umlaut);
                }
                _ => digraphs_as_umlauts.push(ch),
            }
        }
        let mut umlauts_as_digraphs = String::with_capacity(spelled.len() + 8);
        for ch in spelled.chars() {
            match base_vowel(ch) {
                Some(vowel) => {
                    umlauts_as_digraphs.push(vowel);
                    umlauts_as_digraphs.push('e');
                }
                None => umlauts_as_digraphs.push(ch),
            }
        }
        let mut variants = Vec::new();
        for variant in [digraphs_as_umlauts, umlauts_as_digraphs] {
            if variant != spelled && !variants.contains(&variant) {
                variants.push(variant);
            }
        }
        Some(Self {
            spelled,
            base,
            variants,
        })
    }
}

/// A text window folded both ways, with original UTF-8 offsets for each
/// folded byte. Case folds that expand a character keep their source range.
struct FoldedText {
    base: (String, Vec<(usize, usize)>),
    spelled: Option<(String, Vec<(usize, usize)>)>,
}

impl FoldedText {
    fn new(text: &str, spelled: bool) -> Self {
        Self {
            base: Self::fold(text, Fold::Base),
            spelled: spelled.then(|| Self::fold(text, Fold::Spelled)),
        }
    }

    fn fold(text: &str, fold: Fold) -> (String, Vec<(usize, usize)>) {
        let mut folded = String::with_capacity(text.len());
        let mut offsets = Vec::with_capacity(text.len());
        for (start, ch) in text.char_indices() {
            push_folded(ch, fold, |lower| {
                folded.push(lower);
                offsets.resize(
                    offsets.len() + lower.len_utf8(),
                    (start, start + ch.len_utf8()),
                );
            });
        }
        (folded, offsets)
    }

    /// Every (folded text, pattern) pair that may contain the term.
    fn pairs<'a>(
        &'a self,
        term: &'a Term,
    ) -> impl Iterator<Item = (&'a (String, Vec<(usize, usize)>), &'a str)> + 'a {
        std::iter::once((&self.base, term.base.as_str())).chain(
            self.spelled
                .iter()
                .flat_map(|spelled| term.variants.iter().map(move |v| (spelled, v.as_str()))),
        )
    }

    fn first(&self, term: &Term) -> Option<(usize, usize)> {
        self.pairs(term)
            .filter_map(|((folded, offsets), pattern)| {
                folded
                    .find(pattern)
                    .map(|index| (offsets[index].0, offsets[index + pattern.len() - 1].1))
            })
            .min()
    }

    fn contains(&self, term: &Term) -> bool {
        self.pairs(term)
            .any(|((folded, _), pattern)| folded.contains(pattern))
    }

    fn all(&self, term: &Term, ranges: &mut Vec<(usize, usize)>) {
        for ((folded, offsets), pattern) in self.pairs(term) {
            ranges.extend(
                folded
                    .match_indices(pattern)
                    .map(|(index, _)| (offsets[index].0, offsets[index + pattern.len() - 1].1)),
            );
        }
    }
}

#[derive(Clone)]
pub(super) struct LiteralQuery {
    patterns: Vec<Term>,
    archive: bool,
}

impl LiteralQuery {
    fn new(query: &str, archive: bool) -> Result<Self, KnowledgeError> {
        let mut text = query.trim();
        if text.chars().take(MAX_QUERY_CHARS + 1).count() > MAX_QUERY_CHARS {
            return Err(KnowledgeError::InvalidInput);
        }
        let mut patterns = Vec::new();
        while let Some(first) = text.chars().next() {
            let (term, rest) = if archive {
                let closers: &[char] = match first {
                    '"' => &['"'],
                    '„' => &['“', '”', '"'],
                    '“' => &['”', '"'],
                    _ => &[],
                };
                if !closers.is_empty() {
                    let after_open = &text[first.len_utf8()..];
                    let Some(phrase) = after_open.split_once(closers) else {
                        text = after_open.trim_start();
                        continue;
                    };
                    phrase
                } else {
                    text.split_once(char::is_whitespace).unwrap_or((text, ""))
                }
            } else {
                (text, "")
            };
            if let Some(pattern) = Term::new(term.trim()) {
                if !patterns.contains(&pattern) {
                    patterns.push(pattern);
                }
            }
            text = rest.trim_start();
        }
        Ok(Self { patterns, archive })
    }

    pub(super) fn archive(query: &str) -> Result<Self, KnowledgeError> {
        Self::new(query, true)
    }

    pub(super) fn is_empty(&self) -> bool {
        self.patterns.is_empty()
    }

    fn folded(&self, text: &str) -> FoldedText {
        FoldedText::new(
            text,
            self.patterns.iter().any(|term| !term.variants.is_empty()),
        )
    }

    fn record(&self, text: &str, start: usize, found: &mut [Option<(usize, usize)>]) {
        let folded = self.folded(text);
        for (pattern, position) in self.patterns.iter().zip(found) {
            if position.is_none() {
                *position = folded
                    .first(pattern)
                    .map(|(first, last)| (start + first, start + last));
            }
        }
    }

    pub(super) fn find(&self, text: &str) -> Option<(usize, usize)> {
        let mut found = vec![None; self.patterns.len()];
        self.record(text, 0, &mut found);
        Self::context(&found)
    }

    pub(super) fn matches(&self, text: &str) -> bool {
        let folded = self.folded(text);
        self.patterns.iter().all(|pattern| folded.contains(pattern))
    }

    // Prefer a window with several terms when they're nearby. A distant term
    // still qualifies the row, without yielding an unbounded excerpt.
    fn context(found: &[Option<(usize, usize)>]) -> Option<(usize, usize)> {
        if found.iter().any(Option::is_none) {
            return None;
        }
        let (start, first_end) = found.iter().flatten().min().copied()?;
        let end = found
            .iter()
            .flatten()
            .filter(|(next, _)| *next <= first_end + CONTEXT_BYTES)
            .map(|(_, end)| *end)
            .max()
            .unwrap_or(first_end);
        Some((start, end))
    }

    fn scan(
        &self,
        blob: &TextBlob<'_>,
        context: &ReadContext,
    ) -> Result<Option<(usize, usize)>, KnowledgeError> {
        let mut found = vec![None; self.patterns.len()];
        let mut start = 0;
        while start < blob.len {
            let (_, text) = blob.window(start, READ_BYTES, false, context)?;
            if text.is_empty() {
                break;
            }
            self.record(&text, start, &mut found);
            if let Some(span) = Self::context(&found) {
                return Ok(Some(span));
            }
            if start + text.len() == blob.len {
                break;
            }
            // Keep the same overlap as the legacy literal scanner.
            let mut advance = text.len().saturating_sub(4096);
            while !text.is_char_boundary(advance) {
                advance += 1;
            }
            if advance == 0 {
                return Err(KnowledgeError::InvalidInput);
            }
            start += advance;
        }
        Ok(None)
    }

    pub(super) fn highlights(&self, text: &str) -> Vec<(usize, usize)> {
        if !self.archive {
            return Vec::new();
        }
        let folded = self.folded(text);
        let mut ranges = Vec::new();
        for pattern in &self.patterns {
            folded.all(pattern, &mut ranges);
        }
        ranges.sort_unstable();
        let mut merged: Vec<(usize, usize)> = Vec::new();
        for (start, end) in ranges {
            if let Some(last) = merged.last_mut().filter(|last| start < last.1) {
                last.1 = last.1.max(end);
            } else {
                merged.push((start, end));
            }
        }
        merged
    }
}

/// Keep natural boundaries when a clipped edge is near whitespace. The byte
/// range still refers to the exact saved source for citation and consent checks.
pub(super) fn trim_window(
    text: &str,
    clipped_start: bool,
    clipped_end: bool,
    matched: (usize, usize),
) -> (usize, usize) {
    let start = if clipped_start {
        text[..matched.0]
            .find(char::is_whitespace)
            .filter(|start| *start <= 24)
            .unwrap_or(0)
    } else {
        0
    };
    let end = if clipped_end {
        text[matched.1..]
            .rfind(char::is_whitespace)
            .map(|end| matched.1 + end)
            .filter(|end| text.len() - end <= 24)
            .unwrap_or(text.len())
    } else {
        text.len()
    };
    let trimmed = text[start..end].trim_start();
    let start = end - trimmed.len();
    (start, start + trimmed.trim_end().len())
}

pub(super) struct Budget {
    deadline: Instant,
    remaining: Cell<usize>,
}

impl Budget {
    pub(super) fn charge(&self, bytes: usize) -> Result<(), KnowledgeError> {
        let remaining = self.remaining.get();
        if remaining < bytes || Instant::now() >= self.deadline {
            return Err(KnowledgeError::Busy);
        }
        self.remaining.set(remaining - bytes);
        Ok(())
    }
}

/// The read-only meeting-list tool pages in meeting order and shares the
/// desktop matcher, including its Unicode folding and incremental blob reads.
pub(crate) struct MeetingMatcher {
    query: LiteralQuery,
    context: ReadContext,
    rows_left: usize,
}

impl MeetingMatcher {
    pub(crate) fn new(query: &str) -> Self {
        Self {
            query: LiteralQuery {
                patterns: Term::new(query).into_iter().collect(),
                archive: false,
            },
            context: ReadContext {
                cancelled: Arc::new(AtomicBool::new(false)),
                background: false,
                literal_budget: Some(Budget {
                    deadline: Instant::now() + Duration::from_secs(10),
                    remaining: Cell::new(SCAN_BYTES),
                }),
            },
            rows_left: MAX_ROWS,
        }
    }

    pub(crate) fn matches(
        &mut self,
        handle: &mut sqlx::sqlite::LockedSqliteHandle<'_>,
        rowid: i64,
        title: bool,
    ) -> Result<bool, KnowledgeError> {
        self.rows_left = self.rows_left.checked_sub(1).ok_or(KnowledgeError::Busy)?;
        self.context.literal_budget.as_ref().unwrap().charge(0)?;
        let (table, column) = if title {
            (c"meetings", c"title")
        } else {
            (c"transcripts", c"transcript")
        };
        let blob = TextBlob::open(handle, table, column, rowid)?;
        Ok(self.query.scan(&blob, &self.context)?.is_some())
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct TitleHit {
    pub id: String,
    pub title: String,
    pub date: String,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub highlights: Vec<(usize, usize)>,
}

#[derive(Debug, Serialize)]
pub(crate) struct TranscriptHit {
    pub meeting_id: String,
    pub transcript_id: String,
    pub title: String,
    pub date: String,
    pub text: String,
    pub timestamp: String,
    pub speaker: Option<String>,
    pub start_seconds: Option<f64>,
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub highlights: Vec<(usize, usize)>,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    clipped_start: bool,
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    clipped_end: bool,
    #[serde(skip)]
    selected: SelectedRow,
    #[serde(skip)]
    span: TextSpan,
}

#[derive(Default, Serialize)]
pub(crate) struct LiteralHits {
    pub titles: Vec<TitleHit>,
    pub passages: Vec<TranscriptHit>,
    pub limited: bool,
}

#[derive(Serialize)]
pub(crate) struct LinkedPassage {
    #[serde(flatten)]
    pub hit: TranscriptHit,
    pub evidence: EvidenceRef,
}

#[derive(Serialize)]
pub(crate) struct LinkedHits {
    pub titles: Vec<TitleHit>,
    pub passages: Vec<LinkedPassage>,
    pub limited: bool,
}

#[derive(FromRow)]
struct Candidate {
    rowid: i64,
    meeting_id: String,
    meeting_rowid: i64,
    transcript_id: Option<String>,
    speaker_present: bool,
    start_seconds: Option<f64>,
    revision: Option<i64>,
    generation: Option<i64>,
}

/// Characters whose lowercase form SQLite's trigram tokenizer folds exactly like
/// the app does, so a phrase of them is a necessary condition for a match.
/// The index expands the two letters whose lowercase contains ASCII (dotted I
/// and Kelvin sign). Newer Unicode letters, dotless i, long s and the German
/// letters handled as spelling units below are left out. The test
/// `anchor_letters_fold_like_the_bundled_sqlite` checks every case pair.
fn anchor_char(ch: char) -> bool {
    match ch {
        '\0' => false,
        _ if ch.is_ascii() => true,
        'ß' | 'ä' | 'ö' | 'ü' | 'ı' | 'ſ' | 'ŉ' | 'ƛ' | 'ϳ' => false,
        _ => matches!(ch as u32, 0xE0..=0x24F | 0x370..=0x4FF) && ch.is_lowercase(),
    }
}

/// Spellings of one part of the query that the text may contain instead.
/// `None` marks a character that cannot be part of an index anchor.
fn anchor_units(spelled: &str) -> Vec<Option<Vec<String>>> {
    let chars: Vec<char> = spelled.chars().collect();
    let mut units = Vec::new();
    let mut index = 0;
    while index < chars.len() {
        let ch = chars[index];
        if let Some(umlaut) = umlaut(ch) {
            if chars.get(index + 1) == Some(&'e') {
                // Typed ae/oe/ue: the text may hold the digraph or the umlaut.
                units.push(Some(vec![
                    format!("{ch}e"),
                    format!("{umlaut}e"),
                    umlaut.to_string(),
                ]));
                index += 2;
            } else {
                units.push(Some(vec![ch.to_string(), umlaut.to_string()]));
                index += 1;
            }
        } else if let Some(vowel) = base_vowel(ch) {
            units.push(Some(vec![
                ch.to_string(),
                vowel.to_string(),
                format!("{vowel}e"),
            ]));
            index += 1;
        } else if ch == 's' {
            // ß folds to ss. Between other letters one s stays s and two may
            // be ss or ß. At the edge of the term one s may be half of a ß.
            let run = chars[index..].iter().take_while(|&&c| c == 's').count();
            let inner = index > 0 && index + run < chars.len();
            units.push(match run {
                1 if inner => Some(vec!["s".into()]),
                1 => Some(vec!["s".into(), "ß".into()]),
                2 if inner => Some(vec!["ss".into(), "ß".into()]),
                _ => None,
            });
            index += run;
        } else {
            units.push(anchor_char(ch).then(|| vec![ch.to_string()]));
            index += 1;
        }
    }
    units
}

const MAX_ANCHOR_SPELLINGS: usize = 8;

/// A necessary condition for a term as an FTS5 trigram expression: the
/// longest stretch of the term whose possible spellings are few, each at least
/// three characters long. Exact Unicode folding and offsets stay canonical.
fn indexed_anchor(term: &Term) -> Option<(usize, String)> {
    let units = anchor_units(&term.spelled);
    let mut best: Option<(usize, usize, usize, usize)> = None;
    for first in 0..units.len() {
        let (mut spellings, mut shortest) = (1, 0);
        for (last, unit) in units.iter().enumerate().skip(first) {
            let Some(unit) = unit else { break };
            spellings *= unit.len();
            if spellings > MAX_ANCHOR_SPELLINGS {
                break;
            }
            shortest += unit.iter().map(|s| s.chars().count()).min().unwrap_or(0);
            if shortest >= 3
                && best.is_none_or(|(length, count, _, _)| {
                    shortest > length || (shortest == length && spellings < count)
                })
            {
                best = Some((shortest, spellings, first, last + 1));
            }
        }
    }
    let (length, _, first, end) = best?;
    let mut phrases = vec![String::new()];
    for unit in units[first..end].iter().flatten() {
        phrases = phrases
            .iter()
            .flat_map(|prefix| unit.iter().map(move |part| format!("{prefix}{part}")))
            .collect();
    }
    let expression = phrases
        .iter()
        .map(|phrase| format!("\"{}\"", phrase.replace('"', "\"\"")))
        .collect::<Vec<_>>()
        .join(" OR ");
    Some((length, format!("({expression})")))
}

/// Every term must occur in a matching row, so each anchored term narrows the
/// candidates. The most selective terms come first.
fn query_expression(query: &LiteralQuery) -> Option<String> {
    let mut anchors: Vec<_> = query.patterns.iter().filter_map(indexed_anchor).collect();
    anchors.sort_by(|a, b| b.0.cmp(&a.0));
    anchors.dedup_by(|a, b| a.1 == b.1);
    (!anchors.is_empty()).then(|| {
        anchors
            .into_iter()
            .map(|(_, expression)| expression)
            .collect::<Vec<_>>()
            .join(" AND ")
    })
}

pub(crate) async fn available_anchor(
    conn: &mut SqliteConnection,
    query: &str,
) -> Result<Option<String>, KnowledgeError> {
    query_anchor(conn, &LiteralQuery::new(query, false)?).await
}

async fn query_anchor(
    conn: &mut SqliteConnection,
    query: &LiteralQuery,
) -> Result<Option<String>, KnowledgeError> {
    let anchor = query_expression(query);
    if anchor.is_some() && !sqlx::query_scalar::<_, bool>(
        "SELECT count(*)=2 FROM sqlite_schema WHERE type='table' AND name IN ('knowledge_title_literal','knowledge_transcript_literal')"
    ).fetch_one(conn).await? { return Ok(None); }
    Ok(anchor)
}

pub(crate) async fn search_transcript_terms(
    conn: &mut SqliteConnection,
    query: &str,
    scope: Option<&KnowledgeScope>,
    limit: usize,
) -> Result<LiteralHits, KnowledgeError> {
    search_query(
        conn,
        &LiteralQuery::archive(query)?,
        scope,
        limit,
        false,
        false,
    )
    .await
}

async fn search_query(
    conn: &mut SqliteConnection,
    query: &LiteralQuery,
    scope: Option<&KnowledgeScope>,
    limit: usize,
    titles: bool,
    one_per_meeting: bool,
) -> Result<LiteralHits, KnowledgeError> {
    let mut hits = LiteralHits::default();
    if query.is_empty() {
        return Ok(hits);
    }
    let mut tx = conn.begin().await?;
    // The standalone read-only tool can open a library before desktop migration.
    let anchor = query_anchor(&mut tx, query).await?;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    let allowed = match scope {
        Some(scope) => match tokio::time::timeout_at(
            deadline,
            retrieval::freeze_scope_rows(&mut tx, scope, Some(MAX_ROWS as i64)),
        )
        .await
        {
            Ok(Ok(scope)) if scope.meeting_ids.is_empty() => return Ok(hits),
            Ok(Ok(scope)) => Some(
                serde_json::to_string(&scope.meeting_ids).map_err(|_| KnowledgeError::Storage)?,
            ),
            Ok(Err(error)) if error != KnowledgeError::Busy => return Err(error),
            _ => {
                hits.limited = true;
                return Ok(hits);
            }
        },
        None => None,
    };
    let context = ReadContext {
        cancelled: Arc::new(AtomicBool::new(false)),
        background: false,
        literal_budget: Some(Budget {
            deadline: deadline.into_std(),
            remaining: Cell::new(SCAN_BYTES),
        }),
    };
    let mut seen = HashSet::new();
    for title in [true, false] {
        if title && !titles {
            continue;
        }
        let (mut before, mut rows_read) = (None, 0);
        loop {
            if rows_read >= MAX_ROWS || context.literal_budget.as_ref().unwrap().charge(0).is_err()
            {
                hits.limited = true;
                break;
            }
            let page = PAGE.min(MAX_ROWS - rows_read);
            // Separate title and passage bounds keep a busy transcript from hiding title matches.
            // Keyset batching reads metadata only and avoids building an unbounded result set.
            let (columns, tables, rowid) = if title {
                (
                    "m.rowid,m.id AS meeting_id,m.rowid AS meeting_rowid,NULL AS transcript_id,
                  0 AS speaker_present,NULL AS start_seconds,NULL AS revision,NULL AS generation",
                    "active_meetings m",
                    "m.rowid",
                )
            } else {
                ("t.rowid,m.id AS meeting_id,m.rowid AS meeting_rowid,t.id AS transcript_id,
                  t.speaker IS NOT NULL AS speaker_present,t.audio_start_time AS start_seconds,s.revision,s.generation",
                 "transcripts t JOIN active_meetings m ON m.id=t.meeting_id LEFT JOIN knowledge_sources s ON s.meeting_id=m.id", "t.rowid")
            };
            let statement = if anchor.is_some() {
                let index = if title {
                    "knowledge_title_literal"
                } else {
                    "knowledge_transcript_literal"
                };
                format!("SELECT {columns} FROM {index}(?4) hit CROSS JOIN {tables}
                    WHERE {rowid}=hit.rowid AND hit.rowid<=?1 AND (?2 IS NULL OR m.id IN(SELECT value FROM json_each(?2)))
                    ORDER BY hit.rowid DESC LIMIT ?3")
            } else {
                format!("SELECT {columns} FROM {tables} WHERE {rowid}<=?1 AND (?2 IS NULL OR m.id IN(SELECT value FROM json_each(?2)))
                    ORDER BY {rowid} DESC LIMIT ?3")
            };
            let mut statement = sqlx::query_as(&statement)
                .bind(before.unwrap_or(i64::MAX))
                .bind(allowed.as_deref())
                .bind(page as i64);
            if let Some(expression) = &anchor {
                statement = statement.bind(expression);
            }
            let rows: Vec<Candidate> =
                match tokio::time::timeout_at(deadline, statement.fetch_all(&mut *tx)).await {
                    Ok(rows) => rows?,
                    Err(_) => {
                        hits.limited = true;
                        return Ok(hits);
                    }
                };
            if rows.is_empty() {
                break;
            }
            before = rows.last().and_then(|row| row.rowid.checked_sub(1));
            let end = rows.len() < page || before.is_none();
            rows_read += rows.len();
            let mut handle = tx.lock_handle().await?;
            match collect(
                &mut handle,
                rows,
                query,
                &context,
                &mut hits,
                &mut seen,
                limit,
                title,
                one_per_meeting,
            ) {
                Ok(true) | Err(KnowledgeError::Busy) => {
                    hits.limited = true;
                    break;
                }
                Ok(false) if end => break,
                Ok(false) => {}
                Err(error) => return Err(error),
            }
            drop(handle);
            tokio::task::yield_now().await;
        }
    }
    tx.commit().await?;
    Ok(hits)
}

#[allow(clippy::too_many_arguments)]
fn collect(
    handle: &mut sqlx::sqlite::LockedSqliteHandle<'_>,
    rows: Vec<Candidate>,
    query: &LiteralQuery,
    context: &ReadContext,
    hits: &mut LiteralHits,
    seen: &mut HashSet<String>,
    limit: usize,
    title: bool,
    one_per_meeting: bool,
) -> Result<bool, KnowledgeError> {
    for row in rows {
        if !title && one_per_meeting && seen.contains(&row.meeting_id) {
            continue;
        }
        if title {
            let matches = {
                let blob = TextBlob::open(handle, c"meetings", c"title", row.meeting_rowid)?;
                query.scan(&blob, context)?.is_some()
            };
            if matches {
                if hits.titles.len() == limit {
                    return Ok(true);
                }
                let title = display(handle, c"meetings", c"title", row.meeting_rowid, context)?.0;
                hits.titles.push(TitleHit {
                    id: row.meeting_id,
                    highlights: query.highlights(&title),
                    title,
                    date: display(
                        handle,
                        c"meetings",
                        c"created_at",
                        row.meeting_rowid,
                        context,
                    )?
                    .0,
                });
            }
            continue;
        }
        let (start_byte, text, clipped_start, clipped_end) = {
            let blob = TextBlob::open(handle, c"transcripts", c"transcript", row.rowid)?;
            let Some((start, end)) = query.scan(&blob, context)? else {
                continue;
            };
            if hits.passages.len() == limit {
                return Ok(true);
            }
            let begin = start.saturating_sub(CONTEXT_BYTES);
            let length = end.saturating_add(CONTEXT_BYTES) - begin;
            let (offset, text) = blob.window(begin, length, true, context)?;
            if query.archive {
                let (first, last) = trim_window(
                    &text,
                    offset > 0,
                    offset + text.len() < blob.len,
                    (start - offset, end - offset),
                );
                let start = offset + first;
                (
                    start,
                    text[first..last].to_owned(),
                    start > 0,
                    offset + last < blob.len,
                )
            } else {
                (offset, text, false, false)
            }
        };
        let id = row.transcript_id.ok_or(KnowledgeError::Storage)?;
        let span = TextSpan {
            transcript_id: id.clone(),
            start_byte,
            end_byte: start_byte + text.len(),
        };
        let speaker = if row.speaker_present {
            Some(display(handle, c"transcripts", c"speaker", row.rowid, context)?.0)
        } else {
            None
        };
        let selected = SelectedRow {
            transcript_id: id.clone(),
            source_id: format!("meeting:{}", row.meeting_id),
            meeting_id: row.meeting_id.clone(),
            revision: row.revision.unwrap_or_default(),
            generation: row.generation.unwrap_or_default(),
        };
        if one_per_meeting {
            seen.insert(row.meeting_id.clone());
        }
        hits.passages.push(TranscriptHit {
            meeting_id: row.meeting_id,
            transcript_id: id,
            title: display(handle, c"meetings", c"title", row.meeting_rowid, context)?.0,
            date: display(
                handle,
                c"meetings",
                c"created_at",
                row.meeting_rowid,
                context,
            )?
            .0,
            timestamp: display(handle, c"transcripts", c"timestamp", row.rowid, context)?.0,
            speaker,
            start_seconds: row.start_seconds,
            highlights: query.highlights(&text),
            clipped_start,
            clipped_end,
            text,
            selected,
            span,
        });
    }
    Ok(false)
}

pub(super) async fn linked_query(
    pool: &SqlitePool,
    query: LiteralQuery,
    scope: Option<&KnowledgeScope>,
    one_per_meeting: bool,
) -> Result<LinkedHits, KnowledgeError> {
    let hits = desktop_query(pool, query, scope, true, one_per_meeting).await?;
    let mut result = LinkedHits {
        titles: hits.titles,
        passages: Vec::new(),
        limited: hits.limited,
    };
    // The existing resolver checks this same canonical identity again on arrival.
    // Skip hits invalidated between the bounded search snapshot and this read.
    let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
    for hit in hits.passages {
        match tokio::time::timeout_at(
            deadline,
            materialize(pool, &hit.selected, hit.span.clone(), false),
        )
        .await
        {
            Ok(Ok(passage)) => result.passages.push(LinkedPassage {
                hit,
                evidence: passage.evidence,
            }),
            Ok(Err(KnowledgeError::Superseded)) => {}
            Ok(Err(error)) => return Err(error),
            Err(_) => {
                result.limited = true;
                break;
            }
        }
    }
    Ok(result)
}

pub(crate) async fn desktop(
    pool: &SqlitePool,
    query: &str,
    scope: Option<&KnowledgeScope>,
    titles: bool,
    one_per_meeting: bool,
) -> Result<LiteralHits, KnowledgeError> {
    desktop_query(
        pool,
        LiteralQuery::new(query, false)?,
        scope,
        titles,
        one_per_meeting,
    )
    .await
}

async fn desktop_query(
    pool: &SqlitePool,
    query: LiteralQuery,
    scope: Option<&KnowledgeScope>,
    titles: bool,
    one_per_meeting: bool,
) -> Result<LiteralHits, KnowledgeError> {
    let permit = search_permit().await?;
    let mut conn = tokio::time::timeout(Duration::from_secs(3), pool.acquire())
        .await
        .map_err(|_| KnowledgeError::Busy)??;
    let runtime = tokio::runtime::Handle::current();
    let scope = scope.cloned();
    tokio::task::spawn_blocking(move || {
        let _permit = permit;
        runtime.block_on(search_query(
            &mut conn,
            &query,
            scope.as_ref(),
            APP_LIMIT,
            titles,
            one_per_meeting,
        ))
    })
    .await
    .map_err(|_| KnowledgeError::Storage)?
}

pub(crate) async fn search_permit() -> Result<tokio::sync::SemaphorePermit<'static>, KnowledgeError>
{
    tokio::time::timeout(Duration::from_secs(5), SEARCH_SLOT.acquire())
        .await
        .map_err(|_| KnowledgeError::Busy)?
        .map_err(|_| KnowledgeError::Storage)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::knowledge::evidence::{resolve, EvidenceStatus};

    async fn search(pool: &SqlitePool, query: &str) -> Result<LinkedHits, KnowledgeError> {
        linked_query(pool, LiteralQuery::new(query, false)?, None, false).await
    }

    #[tokio::test]
    async fn searches_literal_unicode_and_resolves_a_verified_late_segment() {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        sqlx::raw_sql(
            "INSERT INTO meetings(id,title,created_at,updated_at) VALUES
                ('fixture','Öffnung 50%_', '2024-02-01','2024-02-01'),
                ('title-only','Öffnung 50%_', '2024-02-02','2024-02-02');
             WITH RECURSIVE sequence(n) AS (SELECT 0 UNION ALL SELECT n+1 FROM sequence WHERE n<205)
             INSERT INTO transcripts(id,meeting_id,transcript,timestamp,audio_start_time)
                SELECT printf('row-%03d',n),'fixture','Ordinary fixture text','00:00',n FROM sequence",
        ).execute(&pool).await.unwrap();
        let text = format!(
            "{}📘İ ÄPFEL 50%_ τέλος {}",
            "界".repeat(5_460),
            "ö".repeat(110)
        );
        sqlx::query("UPDATE transcripts SET transcript=? WHERE id='row-205'")
            .bind(&text)
            .execute(&pool)
            .await
            .unwrap();

        let results = search(&pool, "äpfel 50%_").await.unwrap();
        assert!(results.titles.is_empty());
        assert_eq!(results.passages.len(), 1);
        let hit = &results.passages[0];
        assert!(hit.hit.text.contains("📘İ ÄPFEL 50%_ τέλος"));
        assert!(hit.hit.text.len() <= 220);
        assert!(!results.limited);
        assert_eq!(search(&pool, "öFFNUNG 50%_").await.unwrap().titles.len(), 2);
        assert_eq!(
            search(&pool, "i\u{307} äpfel")
                .await
                .unwrap()
                .passages
                .len(),
            1
        );
        assert_eq!(search(&pool, "ΤΈΛΟΣ").await.unwrap().passages.len(), 1);
        assert!(search(&pool, "50%X").await.unwrap().passages.is_empty());
        assert!(matches!(
            search(&pool, &"📘".repeat(MAX_QUERY_CHARS + 1)).await,
            Err(KnowledgeError::InvalidInput)
        ));

        let target = resolve(&pool, &hit.evidence).await.unwrap();
        assert_eq!(target.status, EvidenceStatus::Current);
        let navigation = target.navigation.unwrap();
        assert_eq!(navigation.transcript_index, 205);
        assert_eq!(navigation.transcript_id, "row-205");
        sqlx::query("UPDATE transcripts SET transcript='Replacement' WHERE id='row-205'")
            .execute(&pool)
            .await
            .unwrap();
        let stale = resolve(&pool, &hit.evidence).await.unwrap();
        assert_eq!(stale.status, EvidenceStatus::Stale);
        assert!(stale.navigation.is_none());
    }

    async fn library() -> SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        pool
    }

    async fn archive(pool: &SqlitePool, query: &str) -> LiteralHits {
        let mut conn = pool.acquire().await.unwrap();
        search_transcript_terms(&mut conn, query, None, 50)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn german_spellings_find_the_same_passage() {
        let pool = library().await;
        sqlx::raw_sql(
            "INSERT INTO meetings(id,title,created_at,updated_at) VALUES
                ('umlauts','Review','2024-02-01','2024-02-01'),
                ('digraphs','Review','2024-02-02','2024-02-02'),
                ('english','Review','2024-02-03','2024-02-03');
             INSERT INTO transcripts(id,meeting_id,transcript,timestamp) VALUES
                ('u','umlauts','Wir prüfen die Verfügbarkeit der größeren Anlage.','00:00'),
                ('d','digraphs','Die groesseren Maschinen laufen.','00:00'),
                ('e','english','We trust Dumont with the blunt numbers.','00:00');",
        )
        .execute(&pool)
        .await
        .unwrap();
        for query in [
            "größeren",
            "grösseren",
            "groesseren",
            "GRÖSSEREN",
            "grosseren",
        ] {
            let hits = archive(&pool, query).await;
            assert!(
                hits.passages.iter().any(|hit| hit.transcript_id == "u"),
                "{query} must find größeren"
            );
            assert!(!hits.limited, "{query}");
        }
        // Umlauts written as digraphs in the text are found by the umlaut spelling.
        for query in ["größeren", "GRÖSSEREN", "groesseren"] {
            let hits = archive(&pool, query).await;
            assert!(
                hits.passages.iter().any(|hit| hit.transcript_id == "d"),
                "{query}"
            );
        }
        let hits = archive(&pool, "verfugbarkeit").await;
        assert_eq!(hits.passages.len(), 1);
        let hit = &hits.passages[0];
        let (start, end) = hit.highlights[0];
        assert_eq!(&hit.text[start..end], "Verfügbarkeit");
        let hits = archive(&pool, "\"Verfuegbarkeit der groesseren\"").await;
        assert_eq!(hits.passages.len(), 1);
        let hit = &hits.passages[0];
        let (start, end) = hit.highlights[0];
        assert_eq!(&hit.text[start..end], "Verfügbarkeit der größeren");
        // A plain letter never stands for a two-letter spelling in the text.
        for query in ["true", "due", "blue"] {
            assert!(archive(&pool, query).await.passages.is_empty(), "{query}");
        }
        assert!(archive(&pool, "grossere maschine")
            .await
            .passages
            .is_empty());
    }

    #[tokio::test]
    async fn an_umlaut_name_in_the_oldest_meeting_is_found_past_the_scan_cap() {
        let pool = library().await;
        sqlx::raw_sql(
            "INSERT INTO meetings(id,title,created_at,updated_at) VALUES
                ('oldest','Kickoff','2023-01-01','2023-01-01'),
                ('newer','Weekly','2024-01-01','2024-01-01');
             INSERT INTO transcripts(id,meeting_id,transcript,timestamp) VALUES
                ('name','oldest','Özgür und Jörg haben zugestimmt.','00:00');
             WITH RECURSIVE n(i) AS (SELECT 1 UNION ALL SELECT i+1 FROM n WHERE i<51000)
             INSERT INTO transcripts(id,meeting_id,transcript,timestamp)
                SELECT 'filler-' || i,'newer','Ordinary words without the name','00:01' FROM n;",
        )
        .execute(&pool)
        .await
        .unwrap();
        for query in ["Özgür", "ÖZGÜR", "ozgur", "jörg", "Joerg", "JÖRG"] {
            let hits = archive(&pool, query).await;
            assert_eq!(hits.passages.len(), 1, "{query}");
            assert_eq!(hits.passages[0].meeting_id, "oldest");
            assert!(
                !hits.limited,
                "{query} must not read the newest rows up to the cap"
            );
        }
    }

    #[test]
    fn anchors_cover_every_spelling_of_a_term() {
        let anchor = |query: &str| indexed_anchor(&Term::new(query).unwrap()).map(|a| a.1);
        assert_eq!(
            anchor("Jörg").as_deref(),
            Some(r#"("jörg" OR "jorg" OR "joerg")"#)
        );
        assert_eq!(
            anchor("Joerg").as_deref(),
            Some(r#"("joerg" OR "jöerg" OR "jörg")"#)
        );
        assert_eq!(
            anchor("söder").as_deref(),
            Some(r#"("söder" OR "soder" OR "soeder" OR "ßöder" OR "ßoder" OR "ßoeder")"#)
        );
        // Two characters cannot form a trigram anchor.
        assert_eq!(anchor("KI"), None);
        // A leading s may be the second half of ß.
        assert_eq!(anchor("sen").as_deref(), Some(r#"("sen" OR "ßen")"#));
        assert!(anchor("Straße").unwrap().contains("\"straße\""));
        assert!(anchor("Strasse").unwrap().contains("\"straße\""));
        // A run of three s has no fixed spelling and splits the term.
        assert_eq!(anchor("abc sss xyz").as_deref(), Some(r#"(" xyz")"#));
    }

    /// Every letter the anchor uses must match all of its uppercase and other
    /// forms in the bundled SQLite trigram index, as the app's folding does.
    #[tokio::test]
    async fn anchor_letters_fold_like_the_bundled_sqlite() {
        let pool = library().await;
        let mut pairs = Vec::new();
        for code in 0..=0x10FFFFu32 {
            let Some(ch) = char::from_u32(code) else {
                continue;
            };
            let lower: Vec<char> = folded_char(ch).collect();
            if lower.len() != 1 {
                assert_eq!(ch, 'İ', "only dotted I expands, and the index replaces it");
                continue;
            }
            let letter = lower[0];
            if anchor_char(letter) || matches!(letter, 'ä' | 'ö' | 'ü' | 'ß') {
                pairs.push((ch, letter));
            }
        }
        let mut tx = pool.begin().await.unwrap();
        for (ch, _) in &pairs {
            sqlx::query(
                "INSERT INTO meetings(id,title,created_at,updated_at) VALUES (?,?,'2024','2024')",
            )
            .bind(format!("fold-{}", *ch as u32))
            .bind(format!("q{ch}q"))
            .execute(&mut *tx)
            .await
            .unwrap();
        }
        let mut missed = Vec::new();
        for (ch, letter) in &pairs {
            let found: bool = sqlx::query_scalar(
                "SELECT EXISTS(SELECT 1 FROM knowledge_title_literal(?1) hit JOIN meetings m ON m.rowid=hit.rowid WHERE m.id=?2)",
            )
            .bind(format!("\"q{}q\"", letter.to_string().replace('"', "\"\"")))
            .bind(format!("fold-{}", *ch as u32))
            .fetch_one(&mut *tx)
            .await
            .unwrap();
            if !found {
                missed.push(format!("U+{:04X}->U+{:04X}", *ch as u32, *letter as u32));
            }
        }
        tx.rollback().await.unwrap();
        assert!(pairs.len() > 500);
        assert!(missed.is_empty(), "{missed:?}");
    }
}
