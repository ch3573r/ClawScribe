//! Local follow-through over stable, user-reviewed meeting records.
use super::calendar::{self, CalendarLink};
use crate::{
    exports::{
        actions::{self, OpenSuggestion},
        commands::{exported_actions, ExportedActions},
        labels::LabelLanguage,
    },
    state::AppState,
};
use chrono::{Days, Local, NaiveDate};
use futures_util::TryStreamExt;
use serde::{Deserialize, Serialize};
use sqlx::{SqliteConnection, SqlitePool};
use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::{Path, PathBuf};
use tauri::{Emitter, Manager};

const READ_ERROR: &str = "Could not load meeting follow-ups.";
pub(crate) const EXPORTED_LOCKED: &str =
    "This task is now in Microsoft 365. Change or complete it there.";
const HISTORY_UNAVAILABLE: &str = "Could not check where this task was exported. Try again.";
/// Suggestion cache rows written per transaction.
const CACHE_BATCH: usize = 200;
/// Raise when the action parser changes, so cached suggestions are rebuilt.
const SUGGESTION_PARSER_VERSION: i64 = 1;
const WRITE_ERROR: &str = "Could not save changes for this series.";
const SERIES_REQUIRED: &str = "Review the linked recurring event first.";
const PAGE_SIZE: usize = 40;

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OpenAction {
    id: String,
    title: String,
    owner: Option<String>,
    due_date: Option<String>,
    /// The due value as written when it is not a date, for review only.
    #[serde(skip_serializing_if = "Option::is_none")]
    due_text: Option<String>,
    source_key: Option<String>,
    done: bool,
    /// An action item in the notes that is neither saved nor dismissed. Its
    /// `id` is the suggestion ID for the accept and dismiss commands.
    suggested: bool,
    /// Where this saved action was exported ("Planner", "Microsoft To Do").
    /// Such an action is changed and completed there, not here.
    exported_to: Vec<&'static str>,
}

impl From<actions::ReviewedAction> for OpenAction {
    fn from(action: actions::ReviewedAction) -> Self {
        Self {
            id: action.id,
            title: action.title,
            owner: action.owner,
            due_date: action.due_date,
            due_text: action.due_text,
            source_key: action.source_key,
            done: action.done,
            suggested: false,
            exported_to: Vec::new(),
        }
    }
}

impl From<OpenSuggestion> for OpenAction {
    fn from(suggestion: OpenSuggestion) -> Self {
        Self {
            id: suggestion.row_id(),
            title: suggestion.title,
            owner: suggestion.owner,
            due_date: suggestion.due_date,
            due_text: suggestion.due_text,
            source_key: suggestion.source_key,
            done: false,
            suggested: true,
            exported_to: Vec::new(),
        }
    }
}

/// Read the export history of each meeting off the async runtime. `None`
/// (no app data folder) means nothing was exported.
async fn load_exported(
    ledgers: Option<&Path>,
    meetings: Vec<String>,
) -> HashMap<String, Result<ExportedActions, String>> {
    let Some(root) = ledgers.map(Path::to_path_buf) else {
        return meetings
            .into_iter()
            .map(|id| (id, Ok(ExportedActions::new())))
            .collect();
    };
    tauri::async_runtime::spawn_blocking(move || {
        meetings
            .into_iter()
            .map(|id| {
                let exported = exported_actions(&root, &id);
                (id, exported)
            })
            .collect()
    })
    .await
    .unwrap_or_default()
}

fn ledger_root(app: &tauri::AppHandle) -> Option<PathBuf> {
    app.path().app_data_dir().ok()
}

fn mark_exported(action: &mut OpenAction, exported: Option<&Result<ExportedActions, String>>) {
    if let Some(Ok(exported)) = exported {
        action.exported_to = exported.get(&action.id).cloned().unwrap_or_default();
    }
}

fn open_actions(raw: Option<&str>) -> Result<impl Iterator<Item = OpenAction>, String> {
    let actions = raw.map(actions::decode).transpose()?.unwrap_or_default();
    Ok(actions
        .into_iter()
        .filter(|action| !action.done)
        .map(Into::into))
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct ActionFilters {
    search: Option<String>,
    #[serde(default)]
    status: ActionStatus,
    owner: Option<String>,
    due_from: Option<String>,
    due_to: Option<String>,
    series: Option<String>,
    /// Leave out saved actions that were exported to Microsoft 365.
    hide_exported: Option<bool>,
}

#[derive(Default, Deserialize)]
#[serde(rename_all = "camelCase")]
enum ActionStatus {
    #[default]
    Open,
    Overdue,
    DueSoon,
    Completed,
}

impl ActionStatus {
    fn matches(&self, done: bool, due: Option<NaiveDate>, today: NaiveDate) -> bool {
        match self {
            Self::Completed => done,
            Self::Open => !done,
            Self::Overdue => !done && due.is_some_and(|due| due < today),
            Self::DueSoon => {
                !done
                    && due.is_some_and(|due| {
                        due >= today
                            && today
                                .checked_add_days(Days::new(7))
                                .is_none_or(|end| due <= end)
                    })
            }
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct ActionRow {
    meeting_id: String,
    meeting_title: String,
    created_at: String,
    action: OpenAction,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct SeriesChoice {
    id: String,
    label: String,
    created_at: String,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct OpenActionsPage {
    rows: Vec<ActionRow>,
    series: Vec<SeriesChoice>,
    has_more: bool,
    skipped_meetings: usize,
    /// Meetings on this page whose export history could not be read. Their
    /// saved actions show no destination and cannot be changed here.
    export_history_unavailable: usize,
}

#[derive(sqlx::FromRow)]
struct MeetingRow {
    id: String,
    title: String,
    created_at: String,
    calendar_link: Option<String>,
    reviewed_actions: Option<String>,
    /// The cached open suggestions, when present.
    #[sqlx(default)]
    suggestions: Option<String>,
    /// The saved summary result, selected only when the cache has no row.
    #[sqlx(default)]
    notes: Option<String>,
}

/// The open suggestions of a meeting row: from the cache, else parsed from the
/// notes. A parsed list is returned as the second value for the cache.
fn row_suggestions(
    suggestions: Option<&str>,
    notes: Option<&str>,
    reviewed: Option<&str>,
) -> (Vec<OpenSuggestion>, Option<String>) {
    if let Some(cached) = suggestions {
        return (serde_json::from_str(cached).unwrap_or_default(), None);
    }
    let Some(notes) = notes else {
        return (Vec::new(), None);
    };
    match actions::open_suggestions(notes, reviewed) {
        Ok(parsed) => {
            let encoded = serde_json::to_string(&parsed).ok();
            (parsed, encoded)
        }
        Err(_) => (Vec::new(), None),
    }
}

struct CacheFill {
    meeting_id: String,
    reviewed: Option<String>,
    notes: String,
    suggestions: String,
}

/// Store parsed suggestions, each only while the notes and saved actions it
/// was parsed from are still current. A failed write only costs a parse later.
async fn fill_cache(pool: &SqlitePool, fills: Vec<CacheFill>) {
    for batch in fills.chunks(CACHE_BATCH) {
        let Ok(mut tx) = pool.begin_with("BEGIN IMMEDIATE").await else {
            return;
        };
        for fill in batch {
            let stored = sqlx::query(
                "INSERT OR REPLACE INTO meeting_action_suggestions
                     (meeting_id, parser_version, suggestions)
                 SELECT ?1, ?5, ?2 WHERE EXISTS (
                     SELECT 1 FROM meetings m JOIN summary_processes s ON s.meeting_id = m.id
                     WHERE m.id = ?1 AND m.reviewed_actions IS ?3 AND s.result IS ?4)",
            )
            .bind(&fill.meeting_id)
            .bind(&fill.suggestions)
            .bind(&fill.reviewed)
            .bind(&fill.notes)
            .bind(SUGGESTION_PARSER_VERSION)
            .execute(&mut *tx)
            .await;
            if stored.is_err() {
                return;
            }
        }
        if tx.commit().await.is_err() {
            return;
        }
    }
}

impl MeetingRow {
    fn calendar(&self) -> Option<CalendarLink> {
        calendar::decode(self.calendar_link.as_deref()?)
            .ok()
            .flatten()
    }
}

fn parse_date(raw: Option<&str>) -> Result<Option<NaiveDate>, String> {
    raw.map(|date| {
        if date.len() == 10 {
            if let Ok(date) = NaiveDate::parse_from_str(date, "%Y-%m-%d") {
                return Ok(date);
            }
        }
        Err("Use a valid due date.".into())
    })
    .transpose()
}

async fn list(
    pool: &SqlitePool,
    ledgers: Option<&Path>,
    filters: ActionFilters,
    page: u32,
    today: NaiveDate,
) -> Result<OpenActionsPage, String> {
    let from = parse_date(filters.due_from.as_deref())?;
    let to = parse_date(filters.due_to.as_deref())?;
    if matches!((from, to), (Some(from), Some(to)) if from > to) {
        return Err("Choose an end date on or after the start date.".into());
    }
    let owner = filters.owner.as_deref().unwrap_or("").trim().to_lowercase();
    let search = filters.search.as_deref().unwrap_or("").trim();
    if owner.chars().count() > 160
        || search.chars().count() > 255
        || filters.series.as_ref().is_some_and(|id| id.len() > 512)
    {
        return Err("Invalid action filter.".into());
    }
    let search = search.to_lowercase();
    // Saved actions, cached suggestions, and the notes of meetings whose
    // suggestions are not cached yet. Only those notes are parsed.
    let mut meetings = sqlx::query_as::<_, MeetingRow>(
        "SELECT m.id, m.title, m.created_at, m.calendar_link, m.reviewed_actions,
                c.suggestions, CASE WHEN c.meeting_id IS NULL THEN s.result END AS notes
         FROM active_meetings m
         LEFT JOIN meeting_action_suggestions c ON c.meeting_id = m.id AND c.parser_version = ?
         LEFT JOIN summary_processes s ON s.meeting_id = m.id
         WHERE (m.reviewed_actions IS NOT NULL AND m.reviewed_actions != '[]')
            OR (c.meeting_id IS NULL AND s.result IS NOT NULL)
            OR c.suggestions != '[]'
         ORDER BY julianday(m.created_at) DESC, m.id",
    )
    .bind(SUGGESTION_PARSER_VERSION)
    .fetch(pool);
    let mut series = BTreeMap::new();
    let mut rows = Vec::new();
    let mut skipped_meetings = 0;
    let mut fills = Vec::new();
    let keep = |title: &str, owner_name: Option<&str>, due: Option<NaiveDate>, meeting: bool| {
        (meeting
            || title.to_lowercase().contains(&search)
            || owner_name.is_some_and(|name| name.to_lowercase().contains(&search)))
            && (owner.is_empty()
                || owner_name.is_some_and(|name| name.to_lowercase().contains(&owner)))
            && !from.is_some_and(|from| due.is_none_or(|due| due < from))
            && !to.is_some_and(|to| due.is_none_or(|due| due > to))
    };
    while let Some(meeting) = meetings.try_next().await.map_err(|_| READ_ERROR)? {
        let Ok(actions) = actions::decode(meeting.reviewed_actions.as_deref().unwrap_or("[]"))
        else {
            skipped_meetings += 1;
            continue;
        };
        let (suggestions, parsed) = row_suggestions(
            meeting.suggestions.as_deref(),
            meeting.notes.as_deref(),
            meeting.reviewed_actions.as_deref(),
        );
        if let (Some(suggestions), Some(notes)) = (parsed, meeting.notes.as_ref()) {
            fills.push(CacheFill {
                meeting_id: meeting.id.clone(),
                reviewed: meeting.reviewed_actions.clone(),
                notes: notes.clone(),
                suggestions,
            });
        }
        if actions.is_empty() && suggestions.is_empty() {
            continue;
        }
        let calendar = meeting.calendar();
        let key = calendar
            .as_ref()
            .and_then(CalendarLink::reviewed_series_key);
        let series_id = key.map(|key| serde_json::json!(key).to_string());
        if let Some(id) = series_id.as_ref() {
            series.entry(id.clone()).or_insert_with(|| SeriesChoice {
                id: id.clone(),
                label: calendar
                    .as_ref()
                    .and_then(CalendarLink::subject)
                    .unwrap_or(&meeting.title)
                    .to_owned(),
                created_at: meeting.created_at.clone(),
            });
        }
        if filters.series.is_some() && filters.series != series_id {
            continue;
        }
        let meeting_matches = search.is_empty() || meeting.title.to_lowercase().contains(&search);
        let row = |action: OpenAction| ActionRow {
            meeting_id: meeting.id.clone(),
            meeting_title: meeting.title.clone(),
            created_at: meeting.created_at.clone(),
            action,
        };
        for action in actions {
            let due = parse_date(action.due_date.as_deref())?;
            if filters.status.matches(action.done, due, today)
                && keep(&action.title, action.owner.as_deref(), due, meeting_matches)
            {
                rows.push((due, row(action.into())));
            }
        }
        // Suggestions follow the saved actions of their meeting. They are
        // never completed: a checked item in the notes is not suggested.
        if !matches!(filters.status, ActionStatus::Completed) {
            for suggestion in suggestions {
                let due = parse_date(suggestion.due_date.as_deref()).ok().flatten();
                if filters.status.matches(false, due, today)
                    && keep(
                        &suggestion.title,
                        suggestion.owner.as_deref(),
                        due,
                        meeting_matches,
                    )
                {
                    rows.push((due, row(suggestion.into())));
                }
            }
        }
    }
    drop(meetings);
    fill_cache(pool, fills).await;
    // Preserve meeting recency and stored action order for equal dates.
    rows.sort_by_key(|(due, _)| (due.is_none(), *due));
    let mut exported = HashMap::new();
    if filters.hide_exported == Some(true) {
        let ids = saved_row_meetings(rows.iter().map(|(_, row)| row));
        exported = load_exported(ledgers, ids).await;
        rows.retain(|(_, row)| {
            row.action.suggested
                || !matches!(exported.get(&row.meeting_id), Some(Ok(map)) if map.contains_key(&row.action.id))
        });
    }
    let offset = (page as usize).saturating_mul(PAGE_SIZE).min(rows.len());
    let has_more = rows.len() - offset > PAGE_SIZE;
    let mut rows: Vec<ActionRow> = rows
        .into_iter()
        .skip(offset)
        .take(PAGE_SIZE)
        .map(|(_, row)| row)
        .collect();
    let missing: Vec<_> = saved_row_meetings(rows.iter())
        .into_iter()
        .filter(|id| !exported.contains_key(id))
        .collect();
    exported.extend(load_exported(ledgers, missing).await);
    let mut unavailable = HashSet::new();
    for row in rows.iter_mut().filter(|row| !row.action.suggested) {
        let history = exported.get(&row.meeting_id);
        if matches!(history, Some(Err(_))) {
            unavailable.insert(row.meeting_id.clone());
        }
        mark_exported(&mut row.action, history);
    }
    let mut series: Vec<_> = series.into_values().collect();
    series.sort_by(|a, b| {
        a.label
            .cmp(&b.label)
            .then(a.created_at.cmp(&b.created_at))
            .then(a.id.cmp(&b.id))
    });
    Ok(OpenActionsPage {
        rows,
        series,
        has_more,
        skipped_meetings,
        export_history_unavailable: unavailable.len(),
    })
}

/// The distinct meetings of the saved (not suggested) rows.
fn saved_row_meetings<'a>(rows: impl Iterator<Item = &'a ActionRow>) -> Vec<String> {
    let mut seen = HashSet::new();
    rows.filter(|row| !row.action.suggested && seen.insert(row.meeting_id.as_str()))
        .map(|row| row.meeting_id.clone())
        .collect()
}

#[tauri::command]
pub(crate) async fn list_open_reviewed_actions(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    filters: ActionFilters,
    page: u32,
) -> Result<OpenActionsPage, String> {
    list(
        state.db_manager.pool(),
        ledger_root(&app).as_deref(),
        filters,
        page,
        Local::now().date_naive(),
    )
    .await
}

/// Change a saved action from Open actions. An action exported to Microsoft
/// 365 is changed and completed there, so it is refused here.
async fn edit_open(
    pool: &SqlitePool,
    ledgers: Option<&Path>,
    meeting_id: &str,
    edit: actions::ReviewedActionEdit,
) -> Result<actions::ReviewedAction, String> {
    let exported = load_exported(ledgers, vec![meeting_id.to_owned()])
        .await
        .remove(meeting_id)
        .unwrap_or_else(|| Err(HISTORY_UNAVAILABLE.into()))
        .map_err(|_| HISTORY_UNAVAILABLE)?;
    if exported.contains_key(edit.action_id()) {
        return Err(EXPORTED_LOCKED.into());
    }
    actions::edit_actions(pool, meeting_id, vec![edit])
        .await?
        .pop()
        .ok_or_else(|| READ_ERROR.into())
}

#[tauri::command]
pub(crate) async fn edit_open_reviewed_action(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    meeting_id: String,
    edit: actions::ReviewedActionEdit,
) -> Result<actions::ReviewedAction, String> {
    let action = edit_open(
        state.db_manager.pool(),
        ledger_root(&app).as_deref(),
        &meeting_id,
        edit,
    )
    .await?;
    let _ = app.emit("reviewed-actions-changed", &meeting_id);
    Ok(action)
}

#[derive(Clone, Copy, Serialize, Deserialize, sqlx::Type)]
#[serde(rename_all = "lowercase")]
#[sqlx(type_name = "TEXT", rename_all = "lowercase")]
enum Destination {
    Planner,
    Todo,
    Email,
}

#[derive(Serialize, Deserialize, sqlx::FromRow)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub(crate) struct SeriesPreferences {
    language: Option<String>,
    include_approved_notes: bool,
    destination: Option<Destination>,
}

impl Default for SeriesPreferences {
    fn default() -> Self {
        Self {
            language: None,
            include_approved_notes: true,
            destination: None,
        }
    }
}

async fn preferences(
    conn: &mut SqliteConnection,
    key: (&str, &str),
) -> Result<SeriesPreferences, String> {
    sqlx::query_as(
        "SELECT summary_language AS language, include_approved_notes, destination
         FROM recurring_meeting_preferences WHERE source_id = ? AND series_id = ?",
    )
    .bind(key.0)
    .bind(key.1)
    .fetch_optional(conn)
    .await
    .map(|row| row.unwrap_or_default())
    .map_err(|_| READ_ERROR.into())
}

pub(crate) async fn summary_language(
    pool: &SqlitePool,
    link: &CalendarLink,
) -> Result<Option<String>, String> {
    let Some(key) = link.reviewed_series_key() else {
        return Ok(None);
    };
    let mut conn = pool.acquire().await.map_err(|_| READ_ERROR)?;
    Ok(preferences(&mut conn, key).await?.language)
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct BriefOccurrence {
    meeting_id: String,
    title: String,
    starts_at: String,
    approved_notes: Option<String>,
    actions: Vec<OpenAction>,
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub(crate) struct SeriesReview {
    subject: Option<String>,
    review_token: String,
    preferences: SeriesPreferences,
    template_id: Option<String>,
    approved_notes: String,
    prior_occurrences: Vec<BriefOccurrence>,
}

async fn meeting_row(conn: &mut SqliteConnection, meeting_id: &str) -> Result<MeetingRow, String> {
    sqlx::query_as(
        "SELECT id, title, created_at, calendar_link, reviewed_actions FROM active_meetings WHERE id = ?",
    )
    .bind(meeting_id)
    .fetch_optional(conn)
    .await
    .map_err(|_| READ_ERROR)?
    .ok_or_else(|| "Meeting no longer exists.".into())
}

async fn series_review(
    pool: &SqlitePool,
    ledgers: Option<&Path>,
    meeting_id: &str,
) -> Result<Option<SeriesReview>, String> {
    let mut tx = pool.begin().await.map_err(|_| READ_ERROR)?;
    let target = meeting_row(&mut tx, meeting_id).await?;
    let Some(link) = target.calendar() else {
        return Ok(None);
    };
    let Some(key) = link.reviewed_series_key() else {
        return Ok(None);
    };
    let preferences = preferences(&mut tx, key).await?;
    let template_id = calendar::series_template_for(&mut tx, key).await?;
    let approved_notes: Option<String> = sqlx::query_scalar(
        "SELECT approved_notes FROM approved_series_notes
         WHERE meeting_id = ? AND source_id = ? AND series_id = ? AND event_id = ?",
    )
    .bind(meeting_id)
    .bind(key.0)
    .bind(key.1)
    .bind(link.event_id())
    .fetch_optional(&mut *tx)
    .await
    .map_err(|_| READ_ERROR)?;
    let prior_occurrences = prior_occurrences(
        &mut tx,
        &link,
        key,
        meeting_id,
        preferences.include_approved_notes,
        ledgers,
    )
    .await?;
    tx.commit().await.map_err(|_| READ_ERROR)?;
    Ok(Some(SeriesReview {
        subject: link.subject().map(str::to_owned),
        review_token: review_token(&link, key),
        preferences,
        template_id,
        approved_notes: approved_notes.unwrap_or_default(),
        prior_occurrences,
    }))
}

async fn prior_occurrences(
    conn: &mut SqliteConnection,
    link: &CalendarLink,
    key: (&str, &str),
    excluded_id: &str,
    include_approved_notes: bool,
    ledgers: Option<&Path>,
) -> Result<Vec<BriefOccurrence>, String> {
    let mut prior_occurrences = Vec::new();
    if let Some(before) = link.start_time() {
        // Filter the account/source and series before collecting evidence, then
        // validate each CalendarLink and compare real occurrence timestamps.
        type Candidate = (
            String,
            String,
            String,
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let mut candidates = sqlx::query_as::<_, Candidate>(
            "WITH candidates AS (
               SELECT id, title, reviewed_actions, CASE WHEN json_valid(calendar_link)
                   THEN calendar_link ELSE NULL END AS link
               FROM active_meetings WHERE id != ?
             )
             SELECT m.id, m.title, m.link, m.reviewed_actions, n.approved_notes, c.suggestions,
                    CASE WHEN c.meeting_id IS NULL THEN s.result END
             FROM candidates m LEFT JOIN approved_series_notes n ON n.meeting_id = m.id
                 AND n.source_id = ? AND n.series_id = ? AND n.event_id = json_extract(m.link, '$.eventId')
             LEFT JOIN meeting_action_suggestions c ON c.meeting_id = m.id
                 AND c.parser_version = ?
             LEFT JOIN summary_processes s ON s.meeting_id = m.id
             WHERE json_extract(m.link, '$.seriesId') = ?
                 AND CASE WHEN json_extract(m.link, '$.source') = 'ical'
                    THEN json_extract(m.link, '$.sourceId') ELSE 'microsoft' END = ?
             ORDER BY julianday(json_extract(m.link, '$.start')) DESC, m.id",
        )
        .bind(excluded_id).bind(key.0).bind(key.1).bind(SUGGESTION_PARSER_VERSION).bind(key.1).bind(key.0)
        .fetch(conn);
        let mut events = HashSet::from([link.event_id().to_owned()]);
        while let Some((id, title, stored, raw_actions, note, cached, notes)) =
            candidates.try_next().await.map_err(|_| READ_ERROR)?
        {
            let Some(prior) = calendar::decode(&stored).ok().flatten() else {
                continue;
            };
            let Some(starts) = prior.start_time().filter(|starts| *starts < before) else {
                continue;
            };
            if prior.reviewed_series_key() != Some(key) {
                continue;
            }
            // Saved open actions first, then the suggestions of the notes.
            let actions: Vec<_> = open_actions(raw_actions.as_deref())
                .ok()
                .into_iter()
                .flatten()
                .chain(
                    row_suggestions(cached.as_deref(), notes.as_deref(), raw_actions.as_deref())
                        .0
                        .into_iter()
                        .map(OpenAction::from),
                )
                .collect();
            let approved_notes = include_approved_notes.then_some(note).flatten();
            if (actions.is_empty() && approved_notes.is_none())
                || !events.insert(prior.event_id().to_owned())
            {
                continue;
            }
            prior_occurrences.push(BriefOccurrence {
                meeting_id: id,
                title,
                starts_at: chrono::DateTime::<chrono::Utc>::from_timestamp_millis(starts)
                    .ok_or(READ_ERROR)?
                    .to_rfc3339(),
                approved_notes,
                actions,
            });
            if prior_occurrences.len() == 8 {
                break;
            }
        }
    }
    let meetings = prior_occurrences
        .iter()
        .filter(|occurrence| occurrence.actions.iter().any(|action| !action.suggested))
        .map(|occurrence| occurrence.meeting_id.clone())
        .collect();
    let exported = load_exported(ledgers, meetings).await;
    for occurrence in &mut prior_occurrences {
        for action in occurrence.actions.iter_mut().filter(|a| !a.suggested) {
            mark_exported(action, exported.get(&occurrence.meeting_id));
        }
    }
    Ok(prior_occurrences)
}

#[tauri::command]
pub(crate) async fn get_upcoming_series_brief(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    event: CalendarLink,
) -> Result<Vec<BriefOccurrence>, String> {
    let link = event.normalized()?;
    let Some(key) = link.series_key() else {
        return Ok(Vec::new());
    };
    let mut tx = state
        .db_manager
        .pool()
        .begin()
        .await
        .map_err(|_| READ_ERROR)?;
    let settings = preferences(&mut tx, key).await?;
    prior_occurrences(
        &mut tx,
        &link,
        key,
        "",
        settings.include_approved_notes,
        ledger_root(&app).as_deref(),
    )
    .await
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct DraftRecipient {
    email: String,
    name: Option<String>,
}

#[derive(Serialize)]
pub(crate) struct FollowUpDraft {
    recipients: Vec<DraftRecipient>,
    subject: String,
    body: String,
}

fn is_mailbox(email: &str) -> bool {
    let Some((local, domain)) = email.split_once('@') else {
        return false;
    };
    email.len() <= 254
        && !local.is_empty()
        && local.len() <= 64
        && local.split('.').all(|part| {
            !part.is_empty()
                && part
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, b'_' | b'-' | b'+'))
        })
        && domain.split('.').all(|part| {
            !part.is_empty()
                && part.len() <= 63
                && !part.starts_with('-')
                && !part.ends_with('-')
                && part.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
        && domain.contains('.')
}

fn draft_recipients(link: Option<&CalendarLink>) -> Vec<DraftRecipient> {
    let mut seen = HashSet::new();
    link.into_iter()
        .flat_map(CalendarLink::confirmed_emails)
        .filter(|(email, _)| is_mailbox(email) && seen.insert(email.to_ascii_lowercase()))
        .map(|(email, name)| DraftRecipient {
            email: email.into(),
            name: name.map(str::to_owned),
        })
        .collect()
}

#[tauri::command]
pub(crate) async fn get_reviewed_follow_up_draft(
    state: tauri::State<'_, AppState>,
    meeting_id: String,
) -> Result<FollowUpDraft, String> {
    follow_up_draft(state.db_manager.pool(), &meeting_id).await
}

/// The language of the fixed words in a follow-up draft: the series' chosen
/// summary language, else the language of the saved notes, else that of the
/// action titles.
async fn draft_language(
    pool: &SqlitePool,
    meeting_id: &str,
    link: Option<&CalendarLink>,
    actions: &[OpenAction],
) -> LabelLanguage {
    if let Some(link) = link {
        if let Ok(Some(code)) = summary_language(pool, link).await {
            return LabelLanguage::from_code(Some(&code));
        }
    }
    if let Some(language) = crate::exports::labels::saved_notes_language(pool, meeting_id).await {
        return language;
    }
    let titles = actions
        .iter()
        .map(|action| action.title.as_str())
        .collect::<Vec<_>>()
        .join(". ");
    tauri::async_runtime::spawn_blocking(move || LabelLanguage::of_text(&titles))
        .await
        .unwrap_or_default()
}

async fn follow_up_draft(pool: &SqlitePool, meeting_id: &str) -> Result<FollowUpDraft, String> {
    let meeting = {
        let mut conn = pool.acquire().await.map_err(|_| READ_ERROR)?;
        meeting_row(&mut conn, meeting_id).await?
    };
    let calendar = meeting.calendar();
    let recipients = draft_recipients(calendar.as_ref());
    let title: String = meeting
        .title
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(190)
        .collect();
    let actions: Vec<_> = open_actions(meeting.reviewed_actions.as_deref())?.collect();
    let language = draft_language(pool, meeting_id, calendar.as_ref(), &actions).await;
    let mut body = String::new();
    for action in actions {
        let due = match (action.due_date, action.due_text) {
            (Some(date), _) => format!(" ({} {date})", language.due()),
            (None, Some(text)) => format!(" ({}: {text})", language.due()),
            (None, None) => String::new(),
        };
        let line = format!(
            "- {}{}{due}\n",
            action.title,
            action
                .owner
                .map(|owner| format!(" — {owner}"))
                .unwrap_or_default(),
        );
        if body.len() + line.len() > 3_000 {
            break;
        }
        body.push_str(&line);
    }
    Ok(FollowUpDraft {
        recipients,
        subject: format!("{}: {title}", language.follow_up_subject()),
        body,
    })
}

/// A typed address limited to characters that cannot add mailto headers or
/// further recipients (no `?`, `&`, `,`, `;`, whitespace or percent escapes).
fn is_plain_email(address: &str) -> bool {
    let Some((local, domain)) = address.split_once('@') else {
        return false;
    };
    let label_ok = |label: &str| {
        !label.is_empty()
            && label.len() <= 63
            && !label.starts_with('-')
            && !label.ends_with('-')
            && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
    };
    address.len() <= 254
        && !local.is_empty()
        && local.len() <= 64
        && !local.starts_with('.')
        && !local.ends_with('.')
        && !local.contains("..")
        && local
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || "._+'-".contains(c))
        && domain.contains('.')
        && domain.split('.').all(label_ok)
}

fn compose_uri(
    allowed: &[DraftRecipient],
    recipients: &[String],
    manual: &[String],
    subject: &str,
    body: &str,
) -> Result<String, String> {
    let mut unique = HashSet::new();
    if recipients.len() + manual.len() > 25
        || !recipients.iter().all(|email| {
            unique.insert(email.to_ascii_lowercase())
                && allowed.iter().any(|person| person.email == *email)
        })
    {
        return Err("Select up to 25 currently confirmed attendee addresses.".into());
    }
    if !manual.iter().all(|email| is_plain_email(email)) {
        return Err("Enter valid email addresses separated by commas or semicolons.".into());
    }
    let recipients: Vec<String> = recipients
        .iter()
        .cloned()
        .chain(
            manual
                .iter()
                .filter(|email| unique.insert(email.to_ascii_lowercase()))
                .cloned(),
        )
        .collect();
    if subject.trim().is_empty()
        || subject.chars().count() > 220
        || subject.chars().any(char::is_control)
        || body.trim().is_empty()
        || body.len() > 8_000
        || body.contains('\0')
    {
        return Err("Review the subject and body before opening your email client.".into());
    }
    let to = recipients
        .iter()
        .map(|address| address.replace('+', "%2B"))
        .collect::<Vec<_>>()
        .join(",");
    let body = body
        .replace("\r\n", "\n")
        .replace('\r', "\n")
        .replace('\n', "\r\n");
    let headers = url::form_urlencoded::Serializer::new(String::new())
        .append_pair("subject", subject)
        .append_pair("body", &body)
        .finish()
        .replace('+', "%20");
    let uri = format!("mailto:{to}?{headers}");
    if uri.len() > 8_000 {
        return Err(
            "This draft is too long for the email client handoff. Copy the draft or shorten it."
                .into(),
        );
    }
    Ok(uri)
}

#[tauri::command]
pub(crate) async fn open_reviewed_follow_up_draft(
    state: tauri::State<'_, AppState>,
    meeting_id: String,
    recipients: Vec<String>,
    manual_recipients: Option<Vec<String>>,
    subject: String,
    body: String,
) -> Result<(), String> {
    // The draft goes to the mail client, which can send it: an export.
    super::local_only::ensure_may_leave(state.db_manager.pool(), &meeting_id).await?;
    let link = calendar::read(state.db_manager.pool(), &meeting_id).await?;
    let uri = compose_uri(
        &draft_recipients(link.as_ref()),
        &recipients,
        manual_recipients.as_deref().unwrap_or_default(),
        &subject,
        &body,
    )?;
    tauri::async_runtime::spawn_blocking(move || crate::external_url::open_mail_draft(&uri))
        .await
        .map_err(|_| "Could not open your default email client.")?
}

#[tauri::command]
pub(crate) async fn get_meeting_series_review(
    app: tauri::AppHandle,
    state: tauri::State<'_, AppState>,
    meeting_id: String,
) -> Result<Option<SeriesReview>, String> {
    series_review(
        state.db_manager.pool(),
        ledger_root(&app).as_deref(),
        &meeting_id,
    )
    .await
}

#[tauri::command]
pub(crate) async fn get_meeting_series_preferences(
    state: tauri::State<'_, AppState>,
    meeting_id: String,
) -> Result<Option<SeriesPreferences>, String> {
    let mut conn = state
        .db_manager
        .pool()
        .acquire()
        .await
        .map_err(|_| READ_ERROR)?;
    let meeting = meeting_row(&mut conn, &meeting_id).await?;
    let Some(link) = meeting.calendar() else {
        return Ok(None);
    };
    let Some(key) = link.reviewed_series_key() else {
        return Ok(None);
    };
    preferences(&mut conn, key).await.map(Some)
}

#[tauri::command]
pub(crate) async fn save_meeting_series_review(
    state: tauri::State<'_, AppState>,
    meeting_id: String,
    preferences: SeriesPreferences,
    approved_notes: String,
    review_token: String,
    template_id: Option<String>,
) -> Result<(), String> {
    save_series_review(
        state.db_manager.pool(),
        &meeting_id,
        preferences,
        &approved_notes,
        &review_token,
        template_id.as_deref(),
    )
    .await
}

fn review_token(link: &CalendarLink, key: (&str, &str)) -> String {
    use sha2::{Digest, Sha256};
    let identity = serde_json::json!([key.0, key.1, link.event_id(), link.start_time()]);
    format!("{:x}", Sha256::digest(identity.to_string()))
}

async fn save_series_review(
    pool: &SqlitePool,
    meeting_id: &str,
    preferences: SeriesPreferences,
    approved_notes: &str,
    token: &str,
    template_id: Option<&str>,
) -> Result<(), String> {
    if preferences
        .language
        .as_deref()
        .is_some_and(|code| crate::summary::processor::language_name_from_code(code).is_none())
    {
        return Err("Choose a supported summary language.".into());
    }
    let approved_notes = approved_notes.trim();
    if approved_notes.chars().count() > 2_000 || approved_notes.contains('\0') {
        return Err("Keep approved notes within 2,000 characters.".into());
    }
    let mut tx = pool
        .begin_with("BEGIN IMMEDIATE")
        .await
        .map_err(|_| WRITE_ERROR)?;
    let link = meeting_row(&mut tx, meeting_id)
        .await?
        .calendar()
        .ok_or(SERIES_REQUIRED)?;
    let key = link.reviewed_series_key().ok_or(SERIES_REQUIRED)?;
    if review_token(&link, key) != token {
        return Err("The linked event changed. Reopen the series to review it.".into());
    }
    // A review saved by an older caller omitted the template. An empty ID
    // represents an explicit choice to use the default template.
    if let Some(template_id) = template_id {
        let selected = (!template_id.is_empty()).then_some(template_id);
        calendar::save_series_template_for(&mut tx, key, selected).await?;
    }
    sqlx::query("INSERT INTO recurring_meeting_preferences VALUES (?, ?, ?, ?, ?)
        ON CONFLICT(source_id, series_id) DO UPDATE SET
            summary_language = excluded.summary_language,
            include_approved_notes = excluded.include_approved_notes, destination = excluded.destination")
        .bind(key.0).bind(key.1).bind(preferences.language)
        .bind(preferences.include_approved_notes).bind(preferences.destination)
        .execute(&mut *tx).await.map_err(|_| WRITE_ERROR)?;
    if approved_notes.is_empty() {
        sqlx::query("DELETE FROM approved_series_notes WHERE meeting_id = ?")
            .bind(meeting_id)
            .execute(&mut *tx)
            .await
            .map_err(|_| WRITE_ERROR)?;
    } else {
        sqlx::query("INSERT INTO approved_series_notes VALUES (?, ?, ?, ?, ?)
            ON CONFLICT(meeting_id) DO UPDATE SET source_id = excluded.source_id,
                series_id = excluded.series_id, event_id = excluded.event_id, approved_notes = excluded.approved_notes")
            .bind(meeting_id).bind(key.0).bind(key.1).bind(link.event_id()).bind(approved_notes)
            .execute(&mut *tx).await.map_err(|_| WRITE_ERROR)?;
    }
    tx.commit().await.map_err(|_| WRITE_ERROR.into())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[tokio::test]
    async fn action_search_limits_input_characters_before_case_expansion() {
        let pool = crate::database::transcript_edits::tests::fixture().await;
        let today = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
        let filters = |length| ActionFilters {
            search: Some("İ".repeat(length)),
            ..Default::default()
        };
        assert!(list(&pool, None, filters(255), 1, today).await.is_ok());
        assert_eq!(
            list(&pool, None, filters(256), 1, today)
                .await
                .err()
                .as_deref(),
            Some("Invalid action filter.")
        );
    }

    fn action(id: u128, title: &str, done: bool) -> serde_json::Value {
        json!({
            "id": uuid::Uuid::from_u128(id).to_string(), "title": title, "owner": "Änne",
            "dueDate": "2026-12-01", "done": done, "sourceKey": "12ab"
        })
    }

    async fn occurrence(pool: &SqlitePool, id: &str, scope: &str, start: &str, reviewed: bool) {
        let event = json!({
            "source": "microsoft", "seriesId": format!("graph:v1:{}", scope.repeat(64)),
            "eventId": id, "subject":"Same subject", "start": start, "reviewed": reviewed,
        });
        let actions = json!([action(1, id, false), action(2, "Completed", true)]).to_string();
        sqlx::query(
            "INSERT INTO meetings(id,title,created_at,updated_at,calendar_link,reviewed_actions)
            VALUES (?1,'Synthetic meeting',?2,?2,?3,?4)",
        )
        .bind(id)
        .bind(start)
        .bind(event.to_string())
        .bind(actions)
        .execute(pool)
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn a_brief_includes_only_earlier_reviewed_occurrences_in_its_account_series() {
        let pool = crate::database::transcript_edits::tests::fixture().await;
        for (id, scope, starts, reviewed) in [
            ("target", "a", "2026-11-20T10:00:00+01:00", true),
            ("prior", "a", "2026-11-20T08:00:00Z", true),
            ("unreviewed", "a", "2026-11-19T10:00:00Z", false),
            ("other-account", "b", "2026-11-19T10:00:00Z", true),
            ("equal", "a", "2026-11-20T09:00:00Z", true),
            ("future", "a", "2026-11-21T09:00:00Z", true),
        ] {
            occurrence(&pool, id, scope, starts, reviewed).await;
        }
        let prior = series_review(&pool, None, "prior").await.unwrap().unwrap();
        save_series_review(
            &pool,
            "prior",
            SeriesPreferences {
                language: Some("de".into()),
                include_approved_notes: true,
                destination: Some(Destination::Todo),
            },
            "Reviewed decision",
            &prior.review_token,
            Some("standard_meeting"),
        )
        .await
        .unwrap();

        let result = series_review(&pool, None, "target").await.unwrap().unwrap();
        assert_eq!(result.preferences.language.as_deref(), Some("de"));
        assert_eq!(result.template_id.as_deref(), Some("standard_meeting"));
        assert_eq!(result.prior_occurrences.len(), 1);
        let evidence = &result.prior_occurrences[0];
        assert_eq!(evidence.meeting_id, "prior");
        assert_eq!(
            evidence.approved_notes.as_deref(),
            Some("Reviewed decision")
        );
        assert_eq!(evidence.actions.len(), 1);
        assert_eq!(evidence.actions[0].source_key.as_deref(), Some("12ab"));
        assert!(series_review(&pool, None, "unreviewed")
            .await
            .unwrap()
            .is_none());
        for (id, expected) in [("target", Some("de")), ("unreviewed", None)] {
            let link = calendar::read(&pool, id).await.unwrap().unwrap();
            assert_eq!(
                summary_language(&pool, &link).await.unwrap().as_deref(),
                expected
            );
        }
        assert!(series_review(&pool, None, "other-account")
            .await
            .unwrap()
            .unwrap()
            .preferences
            .language
            .is_none());
        let other = calendar::read(&pool, "other-account")
            .await
            .unwrap()
            .unwrap()
            .encoded()
            .unwrap();
        sqlx::query("UPDATE meetings SET calendar_link = ? WHERE id = 'target'")
            .bind(other)
            .execute(&pool)
            .await
            .unwrap();
        assert!(save_series_review(
            &pool,
            "target",
            result.preferences,
            "Old review",
            &result.review_token,
            None,
        )
        .await
        .is_err());
    }

    #[tokio::test]
    async fn series_review_preserves_an_omitted_template_and_clears_an_explicit_default() {
        let pool = crate::database::transcript_edits::tests::fixture().await;
        occurrence(&pool, "saved", "a", "2026-11-20T10:00:00Z", true).await;
        for (change, expected) in [
            (Some("daily_standup"), Some("daily_standup")),
            (None, Some("daily_standup")),
            (Some(""), None),
        ] {
            let review = series_review(&pool, None, "saved").await.unwrap().unwrap();
            save_series_review(
                &pool,
                "saved",
                review.preferences,
                "",
                &review.review_token,
                change,
            )
            .await
            .unwrap();
            let saved = series_review(&pool, None, "saved").await.unwrap().unwrap();
            assert_eq!(saved.template_id.as_deref(), expected);
        }
    }

    #[tokio::test]
    async fn open_actions_match_unicode_owner_and_inclusive_due_dates_in_the_selected_series() {
        let pool = crate::database::transcript_edits::tests::fixture().await;
        occurrence(&pool, "included", "a", "2026-11-20T10:00:00Z", true).await;
        occurrence(&pool, "other-account", "b", "2026-11-20T10:00:00Z", true).await;
        occurrence(&pool, "unreviewed", "a", "2026-11-20T10:00:00Z", false).await;
        let page = list(
            &pool,
            None,
            ActionFilters {
                owner: Some("äNn".into()),
                due_from: Some("2026-12-01".into()),
                due_to: Some("2026-12-01".into()),
                series: Some(
                    json!(["microsoft", format!("graph:v1:{}", "a".repeat(64))]).to_string(),
                ),
                ..Default::default()
            },
            0,
            NaiveDate::from_ymd_opt(2026, 11, 25).unwrap(),
        )
        .await
        .unwrap();
        assert_eq!(page.rows.len(), 1);
        assert_eq!(page.rows[0].meeting_id, "included");
        assert_eq!(page.series.len(), 2);
    }

    #[tokio::test]
    async fn filters_and_due_order_apply_before_pagination() {
        let pool = crate::database::transcript_edits::tests::fixture().await;
        let today = NaiveDate::from_ymd_opt(2026, 11, 25).unwrap();
        occurrence(&pool, "first", "a", "2026-11-20T10:00:00Z", true).await;
        occurrence(&pool, "older", "a", "2026-11-19T10:00:00Z", true).await;
        let mut actions: Vec<_> = (3..=43).map(|id| action(id, "Due soon", false)).collect();
        let mut undated = action(44, "Undated", false);
        undated["dueDate"] = serde_json::Value::Null;
        actions.push(undated);
        let mut overdue = action(45, "Überfällig", false);
        overdue["dueDate"] = json!("2026-11-24");
        let mut late = action(46, "Later", false);
        late["dueDate"] = json!("2026-12-03");
        for (meeting, actions) in [
            ("first", actions),
            ("older", vec![overdue, late, action(2, "Completed", true)]),
        ] {
            sqlx::query("UPDATE meetings SET reviewed_actions = ? WHERE id = ?")
                .bind(json!(actions).to_string())
                .bind(meeting)
                .execute(&pool)
                .await
                .unwrap();
        }
        let first = list(&pool, None, ActionFilters::default(), 0, today)
            .await
            .unwrap();
        assert_eq!(first.rows.first().unwrap().action.title, "Überfällig");
        assert!(first.has_more);
        let second = list(&pool, None, ActionFilters::default(), 1, today)
            .await
            .unwrap();
        assert_eq!(second.rows.last().unwrap().action.title, "Undated");
        assert!(!second.has_more);
        for (status, search, title) in [
            (ActionStatus::Overdue, "ÜBER", "Überfällig"),
            (ActionStatus::DueSoon, "änne", "Due soon"),
            (ActionStatus::Completed, "synthetic meeting", "Completed"),
        ] {
            let result = list(
                &pool,
                None,
                ActionFilters {
                    status,
                    search: Some(search.into()),
                    ..Default::default()
                },
                0,
                today,
            )
            .await
            .unwrap();
            assert!(!result.rows.is_empty());
            assert!(result.rows.iter().all(|row| row.action.title == title));
        }
    }

    #[test]
    fn draft_uses_only_confirmed_addresses_and_encodes_headers_as_data() {
        let link = calendar::decode(
            &json!({
                "eventId":"meeting-draft", "attendees":[
                    {"email":"present+project@example.com","attendance":"present"},
                    {"email":"absent@example.com","attendance":"absent"},
                    {"email":"unknown@example.com","attendance":"unreviewed"},
                    {"email":"injection@example.com?bcc=evil@example.com","attendance":"present"}
                ],
            })
            .to_string(),
        )
        .unwrap()
        .unwrap();
        let allowed = draft_recipients(Some(&link));
        let selected = vec!["present+project@example.com".to_string()];
        assert_eq!(allowed.len(), 1);
        // Ad-hoc meetings may open a draft with no recipients.
        assert!(compose_uri(&allowed, &[], &[], "Subject", "Body")
            .unwrap()
            .starts_with("mailto:?subject="));
        let manual = compose_uri(
            &allowed,
            &[],
            &["guest.name+team@example.org".into()],
            "Subject",
            "Body",
        )
        .unwrap();
        assert!(manual.starts_with("mailto:guest.name%2Bteam@example.org?"));
        for injected in [
            "a@example.com?bcc=x@example.com",
            "a@example.com,b@example.com",
            "a b@example.com",
            "a%40@example.com",
            "a@example",
            "a@-example.com",
            "",
        ] {
            assert!(
                compose_uri(&allowed, &[], &[injected.into()], "Subject", "Body").is_err(),
                "{injected}"
            );
        }
        assert!(compose_uri(
            &allowed,
            &["absent@example.com".into()],
            &[],
            "Subject",
            "Body"
        )
        .is_err());
        assert!(compose_uri(&allowed, &selected, &[], "Subject\r\nBcc: injected", "Body").is_err());
        let url = compose_uri(
            &allowed,
            &selected,
            &[],
            "Review & decide",
            "Line one\nBcc: harmless",
        )
        .unwrap();
        assert_eq!(url, "mailto:present%2Bproject@example.com?subject=Review%20%26%20decide&body=Line%20one%0D%0ABcc%3A%20harmless");
    }

    #[tokio::test]
    async fn the_follow_up_draft_uses_the_language_of_the_saved_notes() {
        let pool = crate::database::transcript_edits::tests::fixture().await;
        let actions = json!([
            {"id": uuid::Uuid::from_u128(1).to_string(), "title": "Angebot senden", "owner": "Björn",
             "dueDate": "2027-01-15", "done": false, "sourceKey": null, "legacyAction": null},
            {"id": uuid::Uuid::from_u128(2).to_string(), "title": "Bericht schreiben", "owner": null,
             "dueDate": null, "dueText": "bis Freitag", "done": false, "sourceKey": null, "legacyAction": null}
        ]);
        for (id, notes) in [
            ("german", "## Zusammenfassung\n\nDas Team hat den Zeitplan für die Einführung besprochen und die nächsten Schritte festgelegt."),
            ("english", "## Summary\n\nThe team discussed the rollout schedule and agreed on the next steps."),
        ] {
            sqlx::query("INSERT INTO meetings(id,title,created_at,updated_at,reviewed_actions) VALUES (?1,'Planung',CURRENT_TIMESTAMP,CURRENT_TIMESTAMP,?2)")
                .bind(id).bind(actions.to_string()).execute(&pool).await.unwrap();
            sqlx::query("INSERT INTO summary_processes (meeting_id, status, created_at, updated_at, result) VALUES (?1, 'completed', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, ?2)")
                .bind(id).bind(json!({"markdown": notes}).to_string()).execute(&pool).await.unwrap();
        }
        let german = follow_up_draft(&pool, "german").await.unwrap();
        assert_eq!(german.subject, "Nachbereitung: Planung");
        assert_eq!(
            german.body,
            "- Angebot senden — Björn (fällig 2027-01-15)\n- Bericht schreiben (fällig: bis Freitag)\n"
        );
        let english = follow_up_draft(&pool, "english").await.unwrap();
        assert_eq!(english.subject, "Follow-up: Planung");
        assert_eq!(
            english.body,
            "- Angebot senden — Björn (due 2027-01-15)\n- Bericht schreiben (due: bis Freitag)\n"
        );
    }

    const THREE_ITEMS: &str = "## Action items\n\n| Task | Owner | Due |\n| --- | --- | --- |\n| Angebot senden | Björn | 2027-01-15 |\n| Bericht schreiben | Jürgen | bis Freitag |\n| Plan abstimmen | | |";

    async fn meeting_with_notes(pool: &SqlitePool, id: &str, created: &str, markdown: &str) {
        sqlx::query(
            "INSERT INTO meetings(id,title,created_at,updated_at) VALUES (?1,'Notes meeting',?2,?2)",
        )
        .bind(id)
        .bind(created)
        .execute(pool)
        .await
        .unwrap();
        sqlx::query("INSERT INTO summary_processes (meeting_id, status, created_at, updated_at, result) VALUES (?1, 'completed', ?2, ?2, ?3)")
            .bind(id).bind(created).bind(json!({"markdown": markdown}).to_string())
            .execute(pool).await.unwrap();
    }

    fn today() -> NaiveDate {
        NaiveDate::from_ymd_opt(2026, 12, 16).unwrap()
    }

    async fn rows_of(pool: &SqlitePool, meeting: &str) -> Vec<OpenAction> {
        list(pool, None, ActionFilters::default(), 0, today())
            .await
            .unwrap()
            .rows
            .into_iter()
            .filter(|row| row.meeting_id == meeting)
            .map(|row| row.action)
            .collect()
    }

    async fn cached(pool: &SqlitePool, meeting: &str) -> Option<String> {
        sqlx::query_scalar(
            "SELECT suggestions FROM meeting_action_suggestions WHERE meeting_id = ?",
        )
        .bind(meeting)
        .fetch_optional(pool)
        .await
        .unwrap()
    }

    fn shape(action: &OpenAction) -> (String, Option<String>, Option<String>, Option<String>) {
        (
            action.title.clone(),
            action.owner.clone(),
            action.due_date.clone(),
            action.due_text.clone(),
        )
    }

    #[tokio::test]
    async fn notes_without_saved_actions_list_suggestions_and_accepting_one_keeps_the_others() {
        let pool = crate::database::transcript_edits::tests::fixture().await;
        meeting_with_notes(&pool, "notes", "2026-12-10T10:00:00Z", THREE_ITEMS).await;
        let rows = rows_of(&pool, "notes").await;
        assert_eq!(rows.len(), 3);
        assert!(rows
            .iter()
            .all(|row| row.suggested && !row.done && row.exported_to.is_empty()));
        // Owner and Due come from the action table; a due value that is not a
        // date stays as text.
        assert_eq!(
            rows.iter().map(shape).collect::<Vec<_>>(),
            [
                (
                    "Angebot senden".into(),
                    Some("Björn".into()),
                    Some("2027-01-15".into()),
                    None
                ),
                (
                    "Bericht schreiben".into(),
                    Some("Jürgen".into()),
                    None,
                    Some("bis Freitag".into())
                ),
                ("Plan abstimmen".into(), None, None, None),
            ]
        );
        assert!(
            cached(&pool, "notes").await.is_some(),
            "the parse is cached"
        );
        // A row from another parser version is ignored and rebuilt.
        sqlx::query("UPDATE meeting_action_suggestions SET parser_version = 0, suggestions = '[]'")
            .execute(&pool)
            .await
            .unwrap();
        assert_eq!(rows_of(&pool, "notes").await.len(), 3);
        let version: i64 =
            sqlx::query_scalar("SELECT parser_version FROM meeting_action_suggestions")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert_eq!(version, SUGGESTION_PARSER_VERSION);
        let json = serde_json::to_value(&rows[1]).unwrap();
        assert_eq!(json["suggested"], true);
        assert_eq!(json["dueText"], "bis Freitag");
        assert_eq!(json["exportedTo"], json!([]));

        let accepted = actions::accept_suggestion(&pool, "notes", &rows[1].id)
            .await
            .unwrap();
        assert_eq!(accepted.title, "Bericht schreiben");
        assert_eq!(accepted.owner.as_deref(), Some("Jürgen"));
        assert_eq!(accepted.due_text.as_deref(), Some("bis Freitag"));
        assert!(accepted.legacy_action.is_some());
        assert!(
            cached(&pool, "notes").await.is_none(),
            "saving drops the cache row"
        );
        let after = rows_of(&pool, "notes").await;
        assert_eq!(after.len(), 3);
        let saved: Vec<_> = after.iter().filter(|row| !row.suggested).collect();
        assert_eq!(saved.len(), 1);
        assert_eq!(saved[0].id, accepted.id);
        let still: Vec<_> = after.iter().filter(|row| row.suggested).collect();
        assert_eq!(
            still
                .iter()
                .map(|row| (row.id.clone(), shape(row)))
                .collect::<Vec<_>>(),
            [&rows[0], &rows[2]]
                .iter()
                .map(|row| (row.id.clone(), shape(row)))
                .collect::<Vec<_>>(),
            "the other suggestions are unchanged"
        );
        assert_eq!(
            actions::accept_suggestion(&pool, "notes", &rows[1].id)
                .await
                .unwrap_err(),
            actions::SUGGESTION_GONE
        );
        // The completed view lists only saved actions.
        let completed = list(
            &pool,
            None,
            ActionFilters {
                status: ActionStatus::Completed,
                ..Default::default()
            },
            0,
            today(),
        )
        .await
        .unwrap();
        assert!(completed.rows.iter().all(|row| !row.action.suggested));
    }

    #[tokio::test]
    async fn a_dismissed_suggestion_stays_gone_after_reload_and_unrelated_changes() {
        let pool = crate::database::transcript_edits::tests::fixture().await;
        meeting_with_notes(&pool, "notes", "2026-12-10T10:00:00Z", THREE_ITEMS).await;
        let rows = rows_of(&pool, "notes").await;
        actions::dismiss_suggestion(&pool, "notes", &rows[0].id)
            .await
            .unwrap();
        let expected: Vec<_> = rows[1..].iter().map(shape).collect();
        let shapes = |rows: Vec<OpenAction>| rows.iter().map(shape).collect::<Vec<_>>();
        assert_eq!(shapes(rows_of(&pool, "notes").await), expected);
        // A reload reads the cached list.
        assert!(cached(&pool, "notes").await.is_some());
        assert_eq!(shapes(rows_of(&pool, "notes").await), expected);
        // Unrelated changes: a new title, then a saved action edited elsewhere.
        sqlx::query("UPDATE meetings SET title = 'Renamed' WHERE id = 'notes'")
            .execute(&pool)
            .await
            .unwrap();
        let accepted = actions::accept_suggestion(&pool, "notes", &rows[2].id)
            .await
            .unwrap();
        let edit = serde_json::from_value(json!({
            "id": accepted.id, "owner": {"from": null, "to": "Dana"}
        }))
        .unwrap();
        actions::edit_actions(&pool, "notes", vec![edit])
            .await
            .unwrap();
        let after = rows_of(&pool, "notes").await;
        assert_eq!(
            after
                .iter()
                .filter(|row| row.suggested)
                .map(shape)
                .collect::<Vec<_>>(),
            [shape(&rows[1])]
        );
        assert!(after.iter().all(|row| row.title != "Angebot senden"));
        // The Actions dialog honors the same dismissal.
        let raw: String =
            sqlx::query_scalar("SELECT reviewed_actions FROM meetings WHERE id='notes'")
                .fetch_one(&pool)
                .await
                .unwrap();
        let summary: String =
            sqlx::query_scalar("SELECT result FROM summary_processes WHERE meeting_id='notes'")
                .fetch_one(&pool)
                .await
                .unwrap();
        let open = actions::open_suggestions(&summary, Some(&raw)).unwrap();
        assert_eq!(
            open.iter().map(|s| s.title.as_str()).collect::<Vec<_>>(),
            ["Bericht schreiben"]
        );
        // Regenerated notes keep the dismissal while the title is the same,
        // and a reworded item is a new suggestion.
        sqlx::query("UPDATE summary_processes SET result = ? WHERE meeting_id = 'notes'")
            .bind(json!({"markdown": "## Action items\n- Angebot senden\n- Angebot an Kunden senden\n- Bericht schreiben"}).to_string())
            .execute(&pool)
            .await
            .unwrap();
        assert!(
            cached(&pool, "notes").await.is_none(),
            "new notes drop the cache row"
        );
        let titles: Vec<_> = rows_of(&pool, "notes")
            .await
            .into_iter()
            .filter(|row| row.suggested)
            .map(|row| row.title)
            .collect();
        assert_eq!(titles, ["Angebot an Kunden senden", "Bericht schreiben"]);
        // Deleting the meeting removes its dismissals with its row, and the cache.
        assert!(cached(&pool, "notes").await.is_some());
        sqlx::query("DELETE FROM summary_processes WHERE meeting_id = 'notes'")
            .execute(&pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM meetings WHERE id = 'notes'")
            .execute(&pool)
            .await
            .unwrap();
        let left: i64 = sqlx::query_scalar("SELECT count(*) FROM meeting_action_suggestions")
            .fetch_one(&pool)
            .await
            .unwrap();
        assert_eq!(left, 0);
    }

    #[tokio::test]
    async fn deleting_a_meeting_with_cached_suggestions_removes_the_cache_row() {
        let pool = crate::database::transcript_edits::tests::fixture().await;
        meeting_with_notes(&pool, "notes", "2026-12-10T10:00:00Z", THREE_ITEMS).await;
        rows_of(&pool, "notes").await;
        assert!(cached(&pool, "notes").await.is_some());
        sqlx::query("DELETE FROM meetings WHERE id = 'notes'")
            .execute(&pool)
            .await
            .unwrap();
        assert!(cached(&pool, "notes").await.is_none());
    }

    #[tokio::test]
    async fn suggestions_follow_the_same_filters_and_paging() {
        let pool = crate::database::transcript_edits::tests::fixture().await;
        meeting_with_notes(&pool, "notes", "2026-12-10T10:00:00Z", THREE_ITEMS).await;
        let filtered = |filters| list(&pool, None, filters, 0, today());
        let by_owner = filtered(ActionFilters {
            owner: Some("jürg".into()),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(by_owner.rows.len(), 1);
        assert_eq!(by_owner.rows[0].action.title, "Bericht schreiben");
        let due = filtered(ActionFilters {
            due_from: Some("2027-01-01".into()),
            due_to: Some("2027-01-31".into()),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(due.rows.len(), 1);
        assert_eq!(due.rows[0].action.title, "Angebot senden");
        let search = filtered(ActionFilters {
            search: Some("PLAN".into()),
            ..Default::default()
        })
        .await
        .unwrap();
        assert_eq!(search.rows.len(), 1);
        // 41 suggestions page like saved actions.
        let many: String = (1..=41).map(|n| format!("\n- Aufgabe {n}")).collect();
        meeting_with_notes(
            &pool,
            "many",
            "2026-12-11T10:00:00Z",
            &format!("## Action items{many}"),
        )
        .await;
        let first = filtered(ActionFilters::default()).await.unwrap();
        assert_eq!(first.rows.len(), PAGE_SIZE);
        assert!(first.has_more);
        let second = list(&pool, None, ActionFilters::default(), 1, today())
            .await
            .unwrap();
        assert_eq!(second.rows.len(), 44 - PAGE_SIZE);
    }

    #[tokio::test]
    async fn the_series_brief_lists_suggestions_after_saved_actions() {
        let pool = crate::database::transcript_edits::tests::fixture().await;
        occurrence(&pool, "target", "a", "2026-11-20T10:00:00Z", true).await;
        occurrence(&pool, "prior", "a", "2026-11-13T10:00:00Z", true).await;
        sqlx::query("INSERT INTO summary_processes (meeting_id, status, created_at, updated_at, result) VALUES ('prior', 'completed', CURRENT_TIMESTAMP, CURRENT_TIMESTAMP, ?)")
            .bind(json!({"markdown": "## Action items\n- Raum buchen @Jürgen\n- Agenda teilen"}).to_string())
            .execute(&pool).await.unwrap();
        let review = series_review(&pool, None, "target").await.unwrap().unwrap();
        let actions = &review.prior_occurrences[0].actions;
        assert_eq!(
            actions
                .iter()
                .map(|a| (a.title.as_str(), a.suggested))
                .collect::<Vec<_>>(),
            [
                ("prior", false),
                ("Raum buchen @Jürgen", true),
                ("Agenda teilen", true)
            ]
        );
        assert_eq!(actions[1].owner.as_deref(), Some("Jürgen"));
    }

    fn write_export(root: &Path, meeting: &str, action_id: &str, status: &str) {
        let mut ledger = crate::exports::ledger::ExportLedger::new(meeting);
        let key =
            crate::exports::ledger::task_key("planner:tenant:user:plan", meeting, action_id, "");
        ledger.entries.insert(
            key,
            // A failed create has no remote task ID.
            serde_json::from_value(if status == "succeeded" {
                json!({"status": status, "resourceId": "task-1", "attempts": 1})
            } else {
                json!({"status": status, "attempts": 1})
            })
            .unwrap(),
        );
        ledger
            .save(&crate::exports::ledger::meeting_dir(root, meeting))
            .unwrap();
    }

    #[tokio::test]
    async fn an_exported_action_is_listed_with_its_destination_and_refuses_changes() {
        let pool = crate::database::transcript_edits::tests::fixture().await;
        occurrence(&pool, "exported", "a", "2026-11-20T10:00:00Z", true).await;
        let saved = actions::decode(
            &sqlx::query_scalar::<_, String>(
                "SELECT reviewed_actions FROM meetings WHERE id='exported'",
            )
            .fetch_one(&pool)
            .await
            .unwrap(),
        )
        .unwrap();
        let (open, done) = (&saved[0], &saved[1]);
        let mut other = done.clone();
        other.id = uuid::Uuid::from_u128(3).to_string();
        other.done = false;
        other.title = "Not exported".into();
        let raw = json!([open, done, other]).to_string();
        sqlx::query("UPDATE meetings SET reviewed_actions = ? WHERE id = 'exported'")
            .bind(raw)
            .execute(&pool)
            .await
            .unwrap();
        let root = tempfile::tempdir().unwrap();
        write_export(root.path(), "exported", &open.id, "succeeded");
        let page = list(
            &pool,
            Some(root.path()),
            ActionFilters::default(),
            0,
            today(),
        )
        .await
        .unwrap();
        assert_eq!(page.rows.len(), 2);
        let row = page
            .rows
            .iter()
            .find(|row| row.action.id == open.id)
            .unwrap();
        assert_eq!(row.action.exported_to, ["Planner"]);
        assert_eq!(
            serde_json::to_value(&row.action).unwrap()["exportedTo"],
            json!(["Planner"])
        );
        assert!(page
            .rows
            .iter()
            .any(|row| row.action.id == other.id && row.action.exported_to.is_empty()));
        assert_eq!(page.export_history_unavailable, 0);

        let hidden = list(
            &pool,
            Some(root.path()),
            ActionFilters {
                hide_exported: Some(true),
                ..Default::default()
            },
            0,
            today(),
        )
        .await
        .unwrap();
        assert_eq!(hidden.rows.len(), 1);
        assert_eq!(hidden.rows[0].action.id, other.id);

        let edit = |value: serde_json::Value| serde_json::from_value(value).unwrap();
        for change in [
            json!({"id": open.id, "done": {"from": false, "to": true}}),
            json!({"id": open.id, "title": {"from": open.title, "to": "Changed"}}),
        ] {
            assert_eq!(
                edit_open(&pool, Some(root.path()), "exported", edit(change))
                    .await
                    .unwrap_err(),
                EXPORTED_LOCKED
            );
        }
        let changed = edit_open(
            &pool,
            Some(root.path()),
            "exported",
            edit(json!({"id": other.id, "done": {"from": false, "to": true}})),
        )
        .await
        .unwrap();
        assert!(changed.done);
        // A failed export does not lock the action.
        write_export(root.path(), "exported", &open.id, "failed");
        assert!(edit_open(
            &pool,
            Some(root.path()),
            "exported",
            edit(json!({"id": open.id, "done": {"from": false, "to": true}})),
        )
        .await
        .is_ok());
        // Unreadable history fails closed.
        std::fs::write(
            crate::exports::ledger::meeting_dir(root.path(), "exported").join("exports.json"),
            "not json",
        )
        .unwrap();
        assert_eq!(
            edit_open(
                &pool,
                Some(root.path()),
                "exported",
                edit(json!({"id": open.id, "done": {"from": true, "to": false}})),
            )
            .await
            .unwrap_err(),
            HISTORY_UNAVAILABLE
        );
    }

    /// Open actions on a synthetic library of 2,000 meetings whose notes each
    /// hold five action items. Run with `--ignored --nocapture`.
    #[tokio::test]
    #[ignore = "performance measurement"]
    async fn open_actions_timing_on_a_large_synthetic_library() {
        use std::time::Instant;
        let folder = tempfile::tempdir().unwrap();
        let options = sqlx::sqlite::SqliteConnectOptions::new()
            .filename(folder.path().join("library.sqlite"))
            .create_if_missing(true)
            .journal_mode(sqlx::sqlite::SqliteJournalMode::Wal)
            .synchronous(sqlx::sqlite::SqliteSynchronous::Normal)
            .foreign_keys(true);
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options)
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let filler = "The team reviewed the rollout schedule and the open risks. ".repeat(40);
        let mut tx = pool.begin().await.unwrap();
        for n in 0..2000u32 {
            let id = format!("meeting-{n:04}");
            let created = format!("2026-{:02}-{:02}T10:00:00Z", 1 + n % 12, 1 + n % 28);
            let rows: String = (1..=5)
                .map(|k| {
                    format!(
                        "| Aufgabe {k} aus Besprechung {n} | Björn {k} | 2027-01-{:02} |\n",
                        k + 10
                    )
                })
                .collect();
            let markdown = format!(
                "## Summary\n\n{filler}\n\n## Action items\n\n| Task | Owner | Due |\n| --- | --- | --- |\n{rows}\n## Decisions\n\n- Proceed."
            );
            sqlx::query(
                "INSERT INTO meetings(id,title,created_at,updated_at) VALUES (?1,?2,?3,?3)",
            )
            .bind(&id)
            .bind(format!("Synthetic meeting {n}"))
            .bind(&created)
            .execute(&mut *tx)
            .await
            .unwrap();
            sqlx::query("INSERT INTO summary_processes (meeting_id, status, created_at, updated_at, result) VALUES (?1,'completed',?2,?2,?3)")
                .bind(&id).bind(&created).bind(json!({"markdown": markdown}).to_string())
                .execute(&mut *tx).await.unwrap();
        }
        tx.commit().await.unwrap();
        let run = |filters: ActionFilters| {
            let pool = pool.clone();
            async move {
                let started = Instant::now();
                let page = list(&pool, None, filters, 0, today()).await.unwrap();
                (
                    started.elapsed().as_secs_f64() * 1000.0,
                    page.rows.len(),
                    page.has_more,
                )
            }
        };
        let median = |mut values: Vec<f64>| {
            values.sort_by(f64::total_cmp);
            values[values.len() / 2]
        };
        // Before: the previous query read saved actions only, so it listed
        // none of these items.
        let mut before = Vec::new();
        for _ in 0..7 {
            let started = Instant::now();
            let found: Vec<MeetingRow> = sqlx::query_as(
                "SELECT id, title, created_at, calendar_link, reviewed_actions FROM active_meetings
                 WHERE reviewed_actions IS NOT NULL AND reviewed_actions != '[]'
                 ORDER BY julianday(created_at) DESC, id",
            )
            .fetch_all(&pool)
            .await
            .unwrap();
            assert!(found.is_empty());
            before.push(started.elapsed().as_secs_f64() * 1000.0);
        }
        println!(
            "before (saved actions only, 0 rows), median of 7: {:.1} ms",
            median(before)
        );
        let (cold, rows, more) = run(ActionFilters::default()).await;
        assert_eq!((rows, more), (PAGE_SIZE, true));
        println!("cold load (parses 2,000 notes, fills the cache): {cold:.1} ms");
        let mut warm = Vec::new();
        for _ in 0..7 {
            warm.push(run(ActionFilters::default()).await.0);
        }
        println!("warm load (cache), median of 7: {:.1} ms", median(warm));
        let mut searched = Vec::new();
        for _ in 0..7 {
            searched.push(
                run(ActionFilters {
                    search: Some("aufgabe 3".into()),
                    ..Default::default()
                })
                .await
                .0,
            );
        }
        println!(
            "warm load with search, median of 7: {:.1} ms",
            median(searched)
        );
        let mut uncached = Vec::new();
        for _ in 0..3 {
            sqlx::query("DELETE FROM meeting_action_suggestions")
                .execute(&pool)
                .await
                .unwrap();
            uncached.push(run(ActionFilters::default()).await.0);
        }
        println!(
            "parse every meeting on each load (no cache), median of 3: {:.1} ms",
            median(uncached)
        );
        // One meeting's notes change: only that meeting is parsed again.
        sqlx::query("UPDATE summary_processes SET result = json_set(result, '$.markdown', json_extract(result, '$.markdown') || ' ') WHERE meeting_id = 'meeting-0001'")
            .execute(&pool)
            .await
            .unwrap();
        let (one, _, _) = run(ActionFilters::default()).await;
        println!("load after one meeting's notes changed: {one:.1} ms");
    }
}
