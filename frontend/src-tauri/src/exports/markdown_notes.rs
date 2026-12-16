//! Build exportable meeting content from a summary's **markdown**.
//!
//! ClawScribe persists meeting summaries as markdown, so per-meeting export
//! works from that text rather than a structured `MeetingNotesOutput`:
//!
//! - **OneNote** gets the *whole* summary rendered to sanitized XHTML
//!   (headings, lists, tables, emphasis preserved), so nothing is lost.
//! - **Planner** gets just the discrete action items parsed out of the
//!   "Action items" / "Tasks" / "Next steps" section, one task each.
//!
//! All rendering escapes text first, so no markup from the summary can inject
//! active content into the OneNote page.

use once_cell::sync::Lazy;
use regex::Regex;

use crate::exports::document::{is_table_delimiter, split_table_row};
use crate::exports::model::{ExportActionItem, MeetingExport};
use crate::exports::onenote::escape_xml;

/// Headings whose text marks an action-item / task list.
static ACTION_HEADING: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\b(action items?|action points?|actions|tasks?|to-?dos?|next steps?|follow[- ]?ups?|aufgaben|aktionspunkte|maßnahmen|nächste schritte|tâches|actions à mener|prochaines étapes|tareas|acciones|próximos pasos|tarefas|próximos passos|azioni|attività|prossimi passi|taken|volgende stappen|zadania|kolejne kroki|задачи|следующие шаги)\b|(?:アクションアイテム|次のステップ|行动项|待办事项|後續行動|다음 단계)")
        .expect("valid action heading regex")
});

pub(crate) fn is_action_heading(title: &str) -> bool {
    ACTION_HEADING.is_match(title)
}

/// An ISO-8601 date anywhere in a line (used for due-date extraction).
static ISO_DATE: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\b(\d{4})-(\d{2})-(\d{2})\b").expect("valid date regex"));

/// A German numeric date: `15.01.2027`, `15.1.2027`, `15.01.27`.
static NUMERIC_DATE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?:^|[^\p{L}\d.])(\d{1,2})\.\s?(\d{1,2})\.\s?(\d{4}|\d{2})(?:$|[^\d])")
        .expect("valid numeric date regex")
});

/// A date with a month name, day first: `15. Januar 2027`, `15. Jan. 2027`,
/// `15 January 2027`.
static DAY_MONTH_DATE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?:^|[^\p{L}\d])(\d{1,2})\.?\s*(\p{L}{3,})\.?\s+(\d{4})(?:$|[^\d])")
        .expect("valid month date regex")
});

/// A date with a month name, month first: `January 15, 2027`, `Jan 15 2027`.
static MONTH_DAY_DATE: Lazy<Regex> = Lazy::new(|| {
    Regex::new(
        r"(?:^|[^\p{L}])(\p{L}{3,})\.?\s+(\d{1,2})(?:st|nd|rd|th)?\.?,?\s+(\d{4})(?:$|[^\d])",
    )
    .expect("valid month-first date regex")
});

/// `@mention` owner hint. Names may hold any letters ("@Björn"); an `@`
/// inside a word, as in an e-mail address, is not a mention.
static MENTION: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?:^|[^\p{L}\p{N}._-])@([\p{L}\p{N}._-]{2,})").expect("valid mention regex")
});

fn month_number(name: &str) -> Option<u32> {
    let name = name.to_lowercase();
    Some(match name.trim_end_matches('.') {
        "januar" | "jänner" | "jaenner" | "jan" | "january" => 1,
        "februar" | "feber" | "feb" | "february" => 2,
        "märz" | "maerz" | "mär" | "mrz" | "march" | "mar" => 3,
        "april" | "apr" => 4,
        "mai" | "may" => 5,
        "juni" | "jun" | "june" => 6,
        "juli" | "jul" | "july" => 7,
        "august" | "aug" => 8,
        "september" | "sept" | "sep" => 9,
        "oktober" | "okt" | "october" | "oct" => 10,
        "november" | "nov" => 11,
        "dezember" | "dez" | "december" | "dec" => 12,
        _ => return None,
    })
}

fn iso_from_parts(year: &str, month: u32, day: &str) -> Option<String> {
    let year: i32 = year.parse().ok()?;
    // A two-digit year is in this century ("15.01.27" is 2027).
    let year = if year < 100 { 2000 + year } else { year };
    let date = chrono::NaiveDate::from_ymd_opt(year, month, day.parse().ok()?)?;
    Some(date.format("%Y-%m-%d").to_string())
}

/// Whether `value` is a real calendar date written as `YYYY-MM-DD`, the only
/// form sent to Planner and To Do.
pub(crate) fn is_iso_date(value: &str) -> bool {
    value.len() == 10
        && value.as_bytes()[4] == b'-'
        && value.as_bytes()[7] == b'-'
        && chrono::NaiveDate::parse_from_str(value, "%Y-%m-%d").is_ok()
}

/// The first calendar date in `text`, as `YYYY-MM-DD`. Besides ISO dates it
/// reads the German numeric forms and dates with an English or German month
/// name. A date without a year ("15.01.") is not a date here. A two-digit year
/// ("15.01.27") is read only when `short_year` is set, for a value that is
/// known to be a due date, so a version number in a task title is not.
pub(crate) fn find_due_date(text: &str, short_year: bool) -> Option<String> {
    let iso = ISO_DATE.captures_iter(text).find_map(|c| {
        let month = c[2].parse().ok()?;
        iso_from_parts(&c[1], month, &c[3])
    });
    iso.or_else(|| {
        NUMERIC_DATE.captures_iter(text).find_map(|c| {
            if c[3].len() == 2 && !short_year {
                return None;
            }
            let month = c[2].parse().ok()?;
            iso_from_parts(&c[3], month, &c[1])
        })
    })
    .or_else(|| {
        DAY_MONTH_DATE
            .captures_iter(text)
            .find_map(|c| iso_from_parts(&c[3], month_number(&c[2])?, &c[1]))
    })
    .or_else(|| {
        MONTH_DAY_DATE
            .captures_iter(text)
            .find_map(|c| iso_from_parts(&c[3], month_number(&c[1])?, &c[2]))
    })
}

/// Longest due text kept for review.
pub(crate) const DUE_TEXT_MAX_CHARS: usize = 120;

/// Reads an explicit due value (a table cell or a structured `due_date`). A
/// date becomes `YYYY-MM-DD`. Anything else that is not a placeholder, such as
/// "bis Freitag" or "KW 3", is returned as text for review and is never used
/// as a date.
pub(crate) fn due_value(cell: &str) -> (Option<String>, Option<String>) {
    let text = SOURCE_LINK.replace_all(cell, "");
    let text = text
        .trim()
        .trim_matches(|ch| matches!(ch, '*' | '_'))
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    if text.is_empty() || is_due_placeholder(&text) {
        return (None, None);
    }
    match find_due_date(&text, true) {
        Some(date) => (Some(date), None),
        None => (None, Some(text.chars().take(DUE_TEXT_MAX_CHARS).collect())),
    }
}

fn is_due_placeholder(value: &str) -> bool {
    is_owner_placeholder(value)
        || matches!(
            value.trim().trim_end_matches('.').to_lowercase().as_str(),
            "no date"
                | "no due date"
                | "not set"
                | "tba"
                | "kein datum"
                | "kein termin"
                | "keine"
                | "keiner"
                | "ohne"
                | "k. a"
                | "k.a"
                | "ka"
        )
}

/// Leading bullet / number marker on a list item.
static BULLET: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\s*(?:[-*+]|\d+[.)])\s+").expect("valid bullet regex"));

/// Leading task-list checkbox, e.g. `[ ]` / `[x]`.
static CHECKBOX: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\s*\[[ xX]\]\s*").expect("valid checkbox regex"));

/// A clock timestamp like `12:34`, `01:02:03`, optionally bracketed/parenthesized.
static CLOCK: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"\s*[\[(]?\b\d{1,2}:\d{2}(?::\d{2})?\b[\])]?\s*").expect("valid clock regex")
});

/// Match spans in the original text. A bold span can contain a whole code span.
static INLINE_SPAN: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"`([^`]+)`|\*\*((?:[^*`]+|`[^`]+`)+)\*\*").expect("valid inline span regex")
});

/// A whole line that is just a bold label, e.g. `**Action items**` or
/// `**Decisions:**` — summaries often use these instead of `#` headings.
static BOLD_HEADING: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"^\*\*([^*]+?)\*\*:?$").expect("valid bold heading regex"));

static INLINE_CODE: Lazy<Regex> = Lazy::new(|| Regex::new(r"`([^`]+)`").expect("valid code regex"));

fn heading_level(line: &str) -> Option<(u8, &str)> {
    let trimmed = line.trim_start();
    if !trimmed.starts_with('#') {
        return None;
    }
    let hashes = trimmed.chars().take_while(|c| *c == '#').count();
    if hashes == 0 || hashes > 6 {
        return None;
    }
    let rest = trimmed[hashes..].trim_start();
    Some((hashes as u8, rest))
}

fn bullet_text(line: &str) -> Option<String> {
    BULLET
        .find(line)
        .map(|m| line[m.end()..].trim().to_string())
        .filter(|s| !s.is_empty())
}

/// Apply inline emphasis to an already XML-escaped string.
fn inline_xhtml(escaped: &str) -> String {
    INLINE_SPAN
        .replace_all(escaped, |span: &regex::Captures<'_>| match span.get(1) {
            Some(code) => format!("<code>{}</code>", code.as_str()),
            None => format!(
                "<b>{}</b>",
                INLINE_CODE.replace_all(&span[2], "<code>$1</code>")
            ),
        })
        .into_owned()
}

/// Render a markdown summary into a sanitized XHTML fragment suitable for a
/// OneNote page body. Supports headings, unordered/ordered lists, bold, inline
/// code, tables, and paragraphs. Everything else is treated as paragraph text.
pub fn markdown_to_xhtml(markdown: &str) -> String {
    let mut out = String::new();
    let mut in_list = false;
    let mut paragraph: Vec<String> = Vec::new();

    let flush_paragraph = |out: &mut String, paragraph: &mut Vec<String>| {
        if !paragraph.is_empty() {
            out.push_str("<p>");
            out.push_str(&paragraph.join("<br/>"));
            out.push_str("</p>");
            paragraph.clear();
        }
    };
    let close_list = |out: &mut String, in_list: &mut bool| {
        if *in_list {
            out.push_str("</ul>");
            *in_list = false;
        }
    };

    let mut lines = markdown.lines().peekable();
    while let Some(raw) = lines.next() {
        let line = raw.trim_end();

        if line.trim().is_empty() {
            flush_paragraph(&mut out, &mut paragraph);
            close_list(&mut out, &mut in_list);
            continue;
        }

        if line.trim().starts_with('|') {
            let header = split_table_row(line);
            if lines
                .peek()
                .is_some_and(|next| is_table_delimiter(next, header.len()))
            {
                flush_paragraph(&mut out, &mut paragraph);
                close_list(&mut out, &mut in_list);
                lines.next();
                out.push_str("<table><tbody><tr>");
                for cell in &header {
                    out.push_str(&format!("<th>{}</th>", inline_xhtml(&escape_xml(cell))));
                }
                out.push_str("</tr>");
                while lines
                    .peek()
                    .is_some_and(|next| next.trim().starts_with('|'))
                {
                    let mut row = split_table_row(lines.next().unwrap());
                    row.resize(header.len(), String::new());
                    out.push_str("<tr>");
                    for cell in row {
                        out.push_str(&format!("<td>{}</td>", inline_xhtml(&escape_xml(&cell))));
                    }
                    out.push_str("</tr>");
                }
                out.push_str("</tbody></table>");
                continue;
            }
        }

        if let Some((level, text)) = heading_level(line) {
            flush_paragraph(&mut out, &mut paragraph);
            close_list(&mut out, &mut in_list);
            // Page title is <h1>; map summary headings to h2..h4.
            let tag = match level {
                1 => "h2",
                2 => "h3",
                _ => "h4",
            };
            out.push_str(&format!(
                "<{tag}>{}</{tag}>",
                inline_xhtml(&escape_xml(text))
            ));
            continue;
        }

        if let Some(item) = bullet_text(line) {
            flush_paragraph(&mut out, &mut paragraph);
            if !in_list {
                out.push_str("<ul>");
                in_list = true;
            }
            out.push_str(&format!("<li>{}</li>", inline_xhtml(&escape_xml(&item))));
            continue;
        }

        close_list(&mut out, &mut in_list);
        paragraph.push(inline_xhtml(&escape_xml(line.trim())));
    }

    flush_paragraph(&mut out, &mut paragraph);
    close_list(&mut out, &mut in_list);
    out
}

/// An action found in a summary, awaiting local review.
pub(crate) struct ActionSuggestion {
    pub action: ExportActionItem,
    pub done: bool,
    pub source_key: Option<String>,
    /// The due value as written when it is not a calendar date, for review.
    pub due_text: Option<String>,
}

static SOURCE_LINK: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"\[[^\]\n]*\]\(#clawscribe-source-([0-9a-f]{1,64})\)").unwrap());

pub fn parse_action_items(markdown: &str) -> Vec<ExportActionItem> {
    parse_action_suggestions(markdown)
        .into_iter()
        .filter(|item| !item.done)
        .map(|item| item.action)
        .collect()
}

pub(crate) fn parse_action_suggestions(markdown: &str) -> Vec<ActionSuggestion> {
    let mut items = Vec::new();
    let mut in_action_section = false;
    let mut lines = markdown.lines().peekable();
    while let Some(raw) = lines.next() {
        let line = raw.trim();
        if let Some((_, text)) = heading_level(line) {
            in_action_section = is_action_heading(text);
            continue;
        }
        if let Some(caps) = BOLD_HEADING.captures(line) {
            in_action_section = is_action_heading(&caps[1]);
            continue;
        }
        if !in_action_section || line.is_empty() {
            continue;
        }
        if let Some(text) = bullet_text(line) {
            if let Some(item) = action_suggestion(&text, None, None, None) {
                items.push(item);
            }
            continue;
        }
        if line.contains('|') {
            let cells = split_table_row(line);
            if lines
                .peek()
                .is_some_and(|next| is_table_delimiter(next, cells.len()))
            {
                lines.next();
                let headers: Vec<_> = cells
                    .iter()
                    .map(|cell| cell.trim_matches('*').trim().to_lowercase())
                    .collect();
                let column = |names: &[&str]| {
                    headers
                        .iter()
                        .position(|header| names.contains(&header.as_str()))
                };
                let status = column(STATUS_HEADERS);
                let mut owner = column(OWNER_HEADERS);
                let mut due = column(DUE_HEADERS);
                let free = |index: usize, taken: [Option<usize>; 3]| {
                    !taken.contains(&Some(index))
                        && !OTHER_HEADERS.contains(&headers[index].as_str())
                };
                // A translated or reworded header row still heads the
                // template's Task | Owner | Due table, so fall back to the
                // column order instead of dropping every task. Columns that
                // are clearly something else (a number, a priority, notes)
                // are never read as task, owner or date.
                let task = column(TASK_HEADERS).or_else(|| {
                    (0..headers.len()).find(|index| free(*index, [owner, due, status]))
                });
                if headers.len() == 3 && task == Some(0) {
                    if owner.is_none() && free(1, [task, due, status]) {
                        owner = Some(1);
                    }
                    if due.is_none() && free(2, [task, owner, status]) {
                        due = Some(2);
                    }
                }
                while lines.peek().is_some_and(|next| {
                    !next.trim().is_empty()
                        && next.contains('|')
                        && heading_level(next).is_none()
                        && bullet_text(next).is_none()
                }) {
                    let mut row = split_table_row(lines.next().unwrap());
                    // A short row has empty cells, not missing columns.
                    if row.len() < headers.len() {
                        row.resize(headers.len(), String::new());
                    }
                    let cell = |index: Option<usize>| {
                        index.and_then(|index| row.get(index)).map(String::as_str)
                    };
                    if let Some(text) = cell(task) {
                        if let Some(mut item) =
                            table_action_suggestion(text, cell(owner), cell(due), cell(status))
                        {
                            if item.source_key.is_none() {
                                item.source_key = row.iter().find_map(|text| source_key(text));
                            }
                            items.push(item);
                        }
                    }
                }
                continue;
            }
        }
        // Prose ends the action list.
        in_action_section = false;
    }

    for (index, item) in items.iter_mut().enumerate() {
        item.action.local_action_id = format!("action-{}", index + 1);
    }
    items
}

pub(super) fn source_key(text: &str) -> Option<String> {
    SOURCE_LINK
        .captures(text)
        .map(|captures| captures[1].to_owned())
}

/// A task written as one line: a bullet, or a structured item. An owner or due
/// date may sit in the text, where it is read and cut from the title.
pub(super) fn action_suggestion(
    text: &str,
    owner: Option<&str>,
    due: Option<&str>,
    status: Option<&str>,
) -> Option<ActionSuggestion> {
    suggestion(text, owner, due, status, false)
}

/// A task from a table row. Where the table has an owner or due column, that
/// cell decides, also when it is empty, and the Task cell is kept whole.
pub(super) fn table_action_suggestion(
    text: &str,
    owner: Option<&str>,
    due: Option<&str>,
    status: Option<&str>,
) -> Option<ActionSuggestion> {
    suggestion(text, owner, due, status, true)
}

fn suggestion(
    text: &str,
    owner: Option<&str>,
    due: Option<&str>,
    status: Option<&str>,
    columns_decide: bool,
) -> Option<ActionSuggestion> {
    let without_sources = SOURCE_LINK.replace_all(text, "");
    let inline_owner = !(columns_decide && owner.is_some());
    let inline_due = !(columns_decide && due.is_some());
    let task = clean_task_text(&without_sources, inline_owner, inline_due);
    if task.is_empty() || matches!(task.as_str(), "-" | "–" | "—") {
        return None;
    }
    let owner = owner
        .map(owner_cell)
        .filter(|name| !is_owner_placeholder(name));
    let owner = if inline_owner {
        owner
            .or_else(|| mention(&without_sources))
            .or_else(|| extract_labeled_owner(&without_sources))
    } else {
        owner
    };
    let (due_date, due_text) = match due {
        Some(cell) => due_value(cell),
        None => (find_due_date(&without_sources, false), None),
    };
    let done = matches!(text.get(..3), Some("[x]" | "[X]"))
        || status.is_some_and(|value| {
            matches!(
                value.trim().to_lowercase().as_str(),
                "done"
                    | "completed"
                    | "erledigt"
                    | "abgeschlossen"
                    | "terminé"
                    | "completado"
                    | "concluído"
                    | "completato"
            )
        });
    Some(ActionSuggestion {
        action: ExportActionItem {
            local_action_id: String::new(),
            task,
            owner,
            due_date,
            details: None,
            legacy_action: None,
        },
        done,
        source_key: source_key(text),
        due_text,
    })
}

/// The `@` that starts a mention, as in "@Jürgen"; not the one of an address.
static MENTION_AT: Lazy<Regex> =
    Lazy::new(|| Regex::new(r"(^|[^\p{L}\p{N}._-])@(\p{L})").expect("valid mention regex"));

/// An explicit owner (a table cell or a structured `owner`) without emphasis
/// markers or the `@` of a mention: "**Björn**" and "@Jürgen" name Björn and
/// Jürgen.
fn owner_cell(cell: &str) -> String {
    let text = SOURCE_LINK.replace_all(cell, "");
    let text = text
        .trim()
        .trim_matches(|ch| matches!(ch, '*' | '_' | '`'))
        .trim();
    MENTION_AT
        .replace_all(text, "${1}${2}")
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
}

fn mention(text: &str) -> Option<String> {
    let name = MENTION.captures(text)?[1]
        .trim_end_matches(['.', '-', '_'])
        .to_owned();
    (name.chars().count() >= 2).then_some(name)
}

const TASK_HEADERS: &[&str] = &[
    "task",
    "tasks",
    "action",
    "actions",
    "action item",
    "action items",
    "next step",
    "next steps",
    "to-do",
    "todo",
    "follow-up",
    "item",
    "deliverable",
    "work item",
    "description",
    "aufgabe",
    "aufgaben",
    "aktion",
    "aktionspunkt",
    "maßnahme",
    "maßnahmen",
    "nächster schritt",
    "tâche",
    "tâches",
    "tarea",
    "tareas",
    "acción",
    "acciones",
    "tarefa",
    "tarefas",
    "ação",
    "ações",
    "attività",
    "azione",
    "azioni",
    "taak",
    "taken",
    "actie",
    "zadanie",
    "zadania",
    "задача",
    "задачи",
    "タスク",
    "任务",
    "任務",
    "작업",
];
const OWNER_HEADERS: &[&str] = &[
    "owner",
    "owners",
    "assignee",
    "assigned to",
    "responsible",
    "who",
    "verantwortlich",
    "verantwortlicher",
    "verantwortliche",
    "zuständig",
    "zuständigkeit",
    "wer",
    "responsable",
    "propriétaire",
    "assigné à",
    "encargado",
    "propietario",
    "responsável",
    "proprietário",
    "responsabile",
    "proprietario",
    "assegnatario",
    "eigenaar",
    "verantwoordelijke",
    "właściciel",
    "odpowiedzialny",
    "ответственный",
    "владелец",
    "担当者",
    "担当",
    "负责人",
    "負責人",
    "담당자",
];
const DUE_HEADERS: &[&str] = &[
    "due",
    "due date",
    "deadline",
    "by",
    "when",
    "fällig",
    "fällig am",
    "fällig bis",
    "fälligkeit",
    "fälligkeitsdatum",
    "frist",
    "termin",
    "bis",
    "échéance",
    "date limite",
    "date d'échéance",
    "fecha límite",
    "fecha de vencimiento",
    "vencimiento",
    "plazo",
    "prazo",
    "data limite",
    "data de vencimento",
    "scadenza",
    "data di scadenza",
    "termijn",
    "vervaldatum",
    "срок",
    "期限",
    "期日",
    "截止日期",
    "到期日",
    "마감일",
    "기한",
];
const STATUS_HEADERS: &[&str] = &["status", "state", "estado", "statut", "stato"];
/// Headers of columns that are never the task, the owner or the due date.
const OTHER_HEADERS: &[&str] = &[
    "#",
    "no",
    "no.",
    "nr",
    "nr.",
    "id",
    "pos",
    "pos.",
    "priority",
    "prio",
    "notes",
    "note",
    "comment",
    "comments",
    "remarks",
    "details",
    "description",
    "source",
    "sources",
    "reference",
    "references",
    "timestamp",
    "time",
    "type",
    "category",
    "impact",
    "success metric",
    "priorität",
    "notiz",
    "notizen",
    "bemerkung",
    "bemerkungen",
    "kommentar",
    "quelle",
    "kategorie",
    "typ",
    "priorité",
    "remarques",
    "commentaire",
    "prioridad",
    "prioridade",
    "priorità",
    "notas",
];

static OWNER_LABEL: Lazy<Regex> = Lazy::new(|| {
    Regex::new(r"(?i)\b(?:owner|assigned to|verantwortlich|zuständig|responsable|responsável|responsabile)\s*:").unwrap()
});

fn extract_labeled_owner(text: &str) -> Option<String> {
    let after = &text[OWNER_LABEL.find(text)?.start()..];
    let value = after.split(':').nth(1)?.trim();
    // Stop at common separators.
    let value = value
        .split(['|', '–', '—', '(', '[', ';'])
        .next()
        .unwrap_or(value)
        .trim();
    (!is_owner_placeholder(value)).then(|| value.to_owned())
}

fn is_owner_placeholder(value: &str) -> bool {
    let value = value.trim().trim_end_matches('.').trim_end().to_lowercase();
    value.chars().all(|ch| matches!(ch, '-' | '–' | '—'))
        || matches!(
            value.as_str(),
            "unassigned"
                | "not assigned"
                | "not specified"
                | "no owner"
                | "n/a"
                | "tbd"
                | "none"
                | "unknown"
                | "nobody"
                | "nicht zugewiesen"
                | "nicht angegeben"
                | "offen"
                | "unbekannt"
                | "niemand"
                | "non assigné"
                | "non spécifié"
                | "sin asignar"
                | "no especificado"
                | "non assegnato"
                | "non specificato"
                | "não atribuído"
                | "não especificado"
        )
}

/// Strip trailing owner/due annotations so the task title reads cleanly.
fn clean_task_text(text: &str, inline_owner: bool, inline_due: bool) -> String {
    // Drop a leading task-list checkbox ("[ ]"/"[x]") and any clock timestamps
    // so they don't end up in the Planner task title.
    let without_checkbox = CHECKBOX.replace(text, "");
    let without_clock = CLOCK.replace_all(&without_checkbox, " ");
    let mut t = without_clock
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ");
    // Drop a trailing "(...)" or "[...]" annotation if it looks like metadata.
    // Besides owner/due hints we also strip transcript provenance like
    // "(timestamp: …; confidence: low)" that can leak into the summary text,
    // so it never ends up in a Planner task title.
    if let Some(pos) = t.rfind(" (") {
        let tail = &t[pos..].to_lowercase();
        if tail.contains("timestamp")
            || tail.contains("confidence")
            || tail.contains("zeitstempel:")
            || tail.contains("konfidenz:")
            || inline_owner && (tail.contains("owner") || tail.contains('@'))
            || inline_due
                && (tail.contains("due") || tail.contains("fällig:") || ISO_DATE.is_match(tail))
        {
            t.truncate(pos);
        }
    }
    // Drop an inline "Owner: …; Due: …" tail, the form the standard template
    // asks for, so only the task itself becomes the title.
    if inline_owner {
        if let Some(label) = OWNER_LABEL.find(&t).filter(|label| label.start() > 0) {
            t.truncate(label.start());
        }
    }
    t.trim()
        .trim_end_matches(['-', '–', '—', ':', '('])
        .trim()
        .to_string()
}

/// Whether the summary contains at least one parsed action item.
pub fn has_action_items(markdown: &str) -> bool {
    !parse_action_items(markdown).is_empty()
}

/// A [`MeetingExport`] for OneNote: the whole summary as rendered XHTML, with no
/// duplicated structured sections (the rendered summary already contains them).
pub fn meeting_export_for_onenote(
    meeting_id: impl Into<String>,
    title: impl Into<String>,
    created_at: Option<String>,
    markdown: &str,
) -> MeetingExport {
    let markdown = crate::summary::sources::strip_source_links(markdown);
    let markdown = markdown.as_str();
    let html = markdown_to_xhtml(markdown);
    MeetingExport {
        meeting_id: meeting_id.into(),
        title: title.into(),
        created_at,
        executive_summary: plain_excerpt(markdown),
        decisions: Vec::new(),
        action_items: Vec::new(),
        transcript_excerpt: None,
        summary_html: Some(html),
        metadata: Default::default(),
    }
}

/// A [`MeetingExport`] for Planner: parsed action items only.
pub fn meeting_export_for_planner(
    meeting_id: impl Into<String>,
    title: impl Into<String>,
    created_at: Option<String>,
    markdown: &str,
) -> MeetingExport {
    let actions = parse_action_items(markdown);
    let markdown = crate::summary::sources::strip_source_links(markdown);
    let markdown = markdown.as_str();
    MeetingExport {
        meeting_id: meeting_id.into(),
        title: title.into(),
        created_at,
        executive_summary: plain_excerpt(markdown),
        decisions: Vec::new(),
        action_items: actions,
        transcript_excerpt: None,
        summary_html: None,
        metadata: Default::default(),
    }
}

/// A short plain-text excerpt (markers stripped) for fallback contexts.
fn plain_excerpt(markdown: &str) -> String {
    let text: String = markdown
        .lines()
        .map(|l| {
            let l = l.trim();
            let l = l.trim_start_matches('#').trim_start();
            BULLET.replace(l, "").into_owned()
        })
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    text.chars().take(800).collect()
}

#[cfg(test)]
mod tests {
    #[test]
    fn en_dash_separates_task_and_owner_without_altering_existing_formats() {
        let actions = super::parse_action_items("## Action items\n- Send the plan – Owner: Dana; Due: 2026-12-07\n- Send a copy. Owner: Dana – deputy; Due: 2026-12-07\n- Book a room — Owner: –; Due: Not specified");
        assert_eq!(actions.len(), 3);
        assert_eq!(actions[0].task, "Send the plan");
        assert_eq!(actions[0].owner.as_deref(), Some("Dana"));
        assert_eq!(actions[0].due_date.as_deref(), Some("2026-12-07"));
        assert_eq!(actions[1].task, "Send a copy.");
        assert_eq!(actions[1].owner.as_deref(), Some("Dana"));
        assert_eq!(actions[2].owner, None);
    }

    #[test]
    fn owner_placeholders_do_not_change_existing_task_titles() {
        let markdown = "## Action items\n- Send the plan. Owner: Not specified; Due: 2026-12-01\n- Review the plan. Zuständig: Nicht zugewiesen; Due: Not specified\n- Confirm the plan — Owner: Dana; Due: 2026-12-01";
        let actions = super::parse_action_items(markdown);
        assert_eq!(
            actions
                .iter()
                .map(|row| row.task.as_str())
                .collect::<Vec<_>>(),
            ["Send the plan.", "Review the plan.", "Confirm the plan"]
        );
        assert_eq!(
            actions
                .iter()
                .map(|row| row.owner.as_deref())
                .collect::<Vec<_>>(),
            [None, None, Some("Dana")]
        );
    }
    use super::*;

    #[test]
    fn fallback_export_excludes_completed_tasks_with_their_original_positions_reserved() {
        let markdown = "## Action items\n- [x] Already sent\n- [ ] Send the revised draft";
        let open = parse_action_items(markdown);
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].task, "Send the revised draft");
        assert_eq!(open[0].local_action_id, "action-2");
    }

    #[test]
    fn parses_localized_lists_and_project_sync_tables() {
        let markdown = "## Aufgaben\n- [x] Bericht senden [00:01:18](#clawscribe-source-abc123)\n\n## Entscheidungen\n- Kein Auftrag\n\n## Próximos pasos\n| **Responsable** | **Tarea** | **Fecha límite** | **Estado** |\n| --- | --- | --- | --- |\n| Éva | Enviar informe | 2026-11-20 | Completado |\n\n## Action Items\n| **Owner** | **Task** | **Due Date** | **Priority** | **Status** |\n| --- | --- | --- | --- | --- |\n| Dana | Send draft | 2026-11-22 | High | Open |";
        let suggestions = parse_action_suggestions(markdown);
        assert_eq!(
            suggestions
                .iter()
                .map(|item| (item.action.task.as_str(), item.done))
                .collect::<Vec<_>>(),
            [
                ("Bericht senden", true),
                ("Enviar informe", true),
                ("Send draft", false)
            ]
        );
        assert_eq!(suggestions[1].action.owner.as_deref(), Some("Éva"));
        assert_eq!(
            suggestions[2].action.due_date.as_deref(),
            Some("2026-11-22")
        );
        let open = parse_action_items(markdown);
        assert_eq!(open.len(), 1);
        assert_eq!(open[0].local_action_id, "action-3");
    }

    #[test]
    fn xhtml_tables_escape_cells_and_close_surrounding_blocks() {
        let table = "| **Name** | Note |\n| :--- | ---: |\n| Ana | <script>alert(1)</script> |\n| Ben | left \\| right | extra |\n| Sam |";
        let expected = "<table><tbody><tr><th><b>Name</b></th><th>Note</th></tr><tr><td>Ana</td><td>&lt;script&gt;alert(1)&lt;/script&gt;</td></tr><tr><td>Ben</td><td>left | right</td></tr><tr><td>Sam</td><td></td></tr></tbody></table>";
        assert_eq!(markdown_to_xhtml(table), expected);
        assert_eq!(
            markdown_to_xhtml(&format!("Before\n{table}\n\nAfter")),
            format!("<p>Before</p>{expected}<p>After</p>")
        );
        assert_eq!(
            markdown_to_xhtml(&format!("- Before\n{table}")),
            format!("<ul><li>Before</li></ul>{expected}")
        );
        assert_eq!(
            markdown_to_xhtml("| not a table |"),
            "<p>| not a table |</p>"
        );
        assert!(!markdown_to_xhtml("| Name |\n| -x- |").contains("<table>"));
        assert!(markdown_to_xhtml("| Name |\n| -- |\n| Dana |").contains("<table>"));
    }

    #[test]
    fn export_sources_keep_readable_times_without_internal_links() {
        let markdown =
            "## Action items\n- Send draft to finance [00:12:34](#clawscribe-source-abc123)";
        let planner = meeting_export_for_planner("meeting", "Notes", None, markdown);
        assert_eq!(planner.action_items[0].task, "Send draft to finance");
        assert!(has_action_items(markdown));
        let onenote = meeting_export_for_onenote("meeting", "Notes", None, markdown);
        let html = onenote.summary_html.unwrap();
        assert!(html.contains("(00:12:34)"));
        assert!(!html.contains("clawscribe-source"));
        assert!(!onenote.executive_summary.contains("clawscribe-source"));
    }

    const SAMPLE: &str = "\
# Meeting Summary

We aligned on the **Q3 roadmap** and cleared two blockers.

## Decisions
- Adopt plan A
- Ship the beta on 2026-07-01

## Action Items
- Send the proposal to Contoso (due 2026-06-20) @alex
- Owner: Sam — Draft the migration plan
- Review designs

## Notes
Some closing thoughts.";

    #[test]
    fn renders_headings_lists_and_bold_escaped() {
        let html = markdown_to_xhtml(SAMPLE);
        assert!(html.contains("<h2>Meeting Summary</h2>"));
        assert!(html.contains("<h3>Decisions</h3>"));
        assert!(html.contains("<b>Q3 roadmap</b>"));
        assert!(html.contains("<ul><li>Adopt plan A</li>"));
        // No raw markdown markers leak through as headings.
        assert!(!html.contains("## Decisions"));
    }

    #[test]
    fn xhtml_escapes_dangerous_text() {
        let html = markdown_to_xhtml("- <script>alert(1)</script>");
        assert!(!html.contains("<script>"));
        assert!(html.contains("&lt;script&gt;"));
    }

    #[test]
    fn parses_the_standard_template_action_list() {
        let items = parse_action_items(
            "**Action Items**\n- Send the budget to finance. Owner: Dana; Due: 2026-06-20 [00:01:18](#clawscribe-source-abc123)\n- Find out who approves the contract. Owner: Unassigned; Due: Not specified\n\n**Open Questions**\n- Who signs?",
        );
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].task, "Send the budget to finance.");
        assert_eq!(items[0].owner.as_deref(), Some("Dana"));
        assert_eq!(items[0].due_date.as_deref(), Some("2026-06-20"));
        assert_eq!(items[1].task, "Find out who approves the contract.");
        assert!(items[1].owner.is_none() && items[1].due_date.is_none());
        assert!(parse_action_items("## Action Items\nNone noted.\n").is_empty());
    }

    #[test]
    fn code_spans_keep_literal_emphasis_markers() {
        assert_eq!(
            inline_xhtml("Check `**kwargs` and `**options` with **care**."),
            "Check <code>**kwargs</code> and <code>**options</code> with <b>care</b>."
        );
    }

    #[test]
    fn parses_action_items_with_owner_and_due() {
        let items = parse_action_items(SAMPLE);
        assert_eq!(items.len(), 3);
        assert!(items.iter().all(|i| !i.local_action_id.is_empty()));

        let proposal = &items[0];
        assert!(proposal.task.starts_with("Send the proposal to Contoso"));
        assert_eq!(proposal.owner.as_deref(), Some("alex"));
        assert_eq!(proposal.due_date.as_deref(), Some("2026-06-20"));

        assert_eq!(items[1].owner.as_deref(), Some("Sam"));
        assert!(items[2].owner.is_none());
        assert!(items[2].due_date.is_none());
    }

    #[test]
    fn decisions_section_is_not_treated_as_actions() {
        // "Ship the beta on 2026-07-01" lives under Decisions, not Action Items.
        let items = parse_action_items(SAMPLE);
        assert!(items.iter().all(|i| !i.task.contains("Ship the beta")));
    }

    #[test]
    fn bold_pseudo_heading_bounds_the_action_list() {
        // Summaries that use **bold** labels instead of `#` headings must still
        // stop the action list at the next (non-action) bold label.
        let md = "\
**Action Items**
- Do the thing @bob
- Email the client

**Decisions**
- Adopt plan B
- Hire two engineers";
        let items = parse_action_items(md);
        assert_eq!(items.len(), 2);
        assert!(items.iter().any(|i| i.task.starts_with("Do the thing")));
        assert!(items.iter().all(|i| !i.task.contains("Adopt plan B")));
        assert!(items.iter().all(|i| !i.task.contains("Hire two engineers")));
    }

    #[test]
    fn prose_after_the_list_ends_the_section() {
        let md = "\
## Next Steps
- File the report

Separately, the team also reviewed the budget and noted:
- This is commentary, not a task";
        let items = parse_action_items(md);
        assert_eq!(items.len(), 1);
        assert!(items[0].task.starts_with("File the report"));
    }

    #[test]
    fn strips_transcript_provenance_from_task_title() {
        let md = "\
## Action Items
- Follow up with the vendor (timestamp: ; confidence: low)
- Send notes (timestamp: 12:03; confidence: high)";
        let items = parse_action_items(md);
        assert_eq!(items.len(), 2);
        assert_eq!(items[0].task, "Follow up with the vendor");
        assert_eq!(items[1].task, "Send notes");
    }

    #[test]
    fn has_action_items_detects_presence_and_absence() {
        assert!(has_action_items(SAMPLE));
        assert!(!has_action_items("# Summary\n\nNo tasks here, just prose."));
    }

    #[test]
    fn parses_new_three_column_action_table_with_empty_cells_citations_and_escaped_pipes() {
        let markdown = "\
**Action items**

| Task | Owner | Due |
| --- | --- | --- |
| Send the budget to finance [00:01:18](#clawscribe-source-abc123) | Dana | 2026-12-07 |
| Compare plan A \\| plan B [00:02:37](#clawscribe-source-def456) | | |
|   | Alex | 2026-12-09 |
| Review 2026-01-01 log | | |

**Open questions**
- Who signs off?";

        let suggestions = parse_action_suggestions(markdown);
        assert_eq!(suggestions.len(), 3);

        assert_eq!(suggestions[0].action.task, "Send the budget to finance");
        assert_eq!(suggestions[0].action.owner.as_deref(), Some("Dana"));
        assert_eq!(
            suggestions[0].action.due_date.as_deref(),
            Some("2026-12-07")
        );
        assert_eq!(suggestions[0].source_key.as_deref(), Some("abc123"));
        assert!(!suggestions[0].done);

        assert_eq!(suggestions[1].action.task, "Compare plan A | plan B");
        assert_eq!(suggestions[1].action.owner, None);
        assert_eq!(suggestions[1].action.due_date, None);
        assert_eq!(suggestions[1].source_key.as_deref(), Some("def456"));

        assert_eq!(suggestions[2].action.task, "Review 2026-01-01 log");
        assert_eq!(suggestions[2].action.owner, None);
        assert_eq!(suggestions[2].action.due_date, None);
        assert_eq!(suggestions[2].source_key, None);

        assert!(parse_action_suggestions("**Action items**\n\nNone noted.\n").is_empty());
        assert!(parse_action_items("**Action items**\n\nNone noted.\n").is_empty());

        let onenote = meeting_export_for_onenote("m1", "Notes", None, markdown);
        let html = onenote.summary_html.unwrap();
        assert!(html.contains("<table><tbody><tr><th>Task</th><th>Owner</th><th>Due</th></tr>"));
        assert!(html.contains(
            "<td>Send the budget to finance (00:01:18)</td><td>Dana</td><td>2026-12-07</td>"
        ));
        assert!(html.contains("<td>Compare plan A | plan B (00:02:37)</td><td></td><td></td>"));
        assert!(!html.contains("clawscribe-source"));
    }

    #[test]
    fn owner_placeholders_in_table_cells_become_none() {
        let markdown = "\
## Action items

| Task | Owner | Due |
| --- | --- | --- |
| Task 1 | n/a | |
| Task 2 | N/A. | |
| Task 3 | TBD | |
| Task 4 | None | |
| Task 5 | Unknown | |
| Task 6 | Nobody | |
| Task 7 | Offen | |
| Task 8 | Unbekannt | |
| Task 9 | Niemand | |
| Task 10 | - | |
| Task 11 | Dana | 2026-12-10 |";
        let items = parse_action_items(markdown);
        assert_eq!(items.len(), 11);
        for item in &items[..10] {
            assert_eq!(item.owner, None, "expected None owner for {}", item.task);
            assert_eq!(item.due_date, None);
        }
        assert_eq!(items[10].owner.as_deref(), Some("Dana"));
        assert_eq!(items[10].due_date.as_deref(), Some("2026-12-10"));
    }

    #[test]
    fn a_translated_or_reworded_action_table_keeps_its_tasks_by_column_order() {
        for header in [
            "| Taak | Verantwoordelijke | Deadline |",
            "| Zadanie | Osoba | Do kiedy |",
            "| 作業項目 | 担当 | 締め切り |",
            "| **What** | **Person** | **Until** |",
            "| Aufgaben | Verantwortlicher | Fällig bis |",
        ] {
            let markdown = format!(
                "## Action items\n{header}\n| --- | --- | --- |\n| Send the plan | Dana | 2026-12-07 |\n| Book a room | | |"
            );
            let actions = super::parse_action_items(&markdown);
            assert_eq!(actions.len(), 2, "{header}");
            assert_eq!(actions[0].task, "Send the plan", "{header}");
            assert_eq!(actions[0].owner.as_deref(), Some("Dana"), "{header}");
            assert_eq!(
                actions[0].due_date.as_deref(),
                Some("2026-12-07"),
                "{header}"
            );
            assert_eq!(actions[1].task, "Book a room", "{header}");
            assert!(actions[1].owner.is_none() && actions[1].due_date.is_none());
        }
        // Recognised columns keep their place when the order differs.
        let actions = super::parse_action_items(
            "## Action items\n| Owner | Task | Due |\n| --- | --- | --- |\n| Dana | Send the plan | 2026-12-07 |",
        );
        assert_eq!(actions[0].task, "Send the plan");
        assert_eq!(actions[0].owner.as_deref(), Some("Dana"));
        // A delimiter as narrow as a two-letter header is still a table.
        let actions = super::parse_action_items(
            "## Action items\n| Task | Owner | By |\n| ---- | ----- | -- |\n| Send the plan | | |",
        );
        assert_eq!(actions.len(), 1);
        assert_eq!(actions[0].task, "Send the plan");
    }

    #[test]
    fn action_table_cells_decide_owner_and_due_and_the_task_text_stays_whole() {
        let actions = super::parse_action_items(concat!(
            "## Action items\n| Task | Owner | Due |\n| --- | --- | --- |\n",
            "| Confirm product owner: Platform team | | |\n",
            "| Send invoice to billing@contoso.example | | |\n",
            "| Review Q1 log (2026-01-01) | Dana | |\n",
            "| Review 2026-01-01 log |\n",
            "| Send budget | Dana [00:02:37](#clawscribe-source-abc123) | 2026-12-07 |\n",
            "| Check access | [00:03:10](#clawscribe-source-abc124) | |\n",
            "| Ask finance | Nicht angegeben | -- |",
        ));
        let rows: Vec<_> = actions
            .iter()
            .map(|action| {
                (
                    action.task.as_str(),
                    action.owner.as_deref(),
                    action.due_date.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            rows,
            [
                ("Confirm product owner: Platform team", None, None),
                ("Send invoice to billing@contoso.example", None, None),
                ("Review Q1 log (2026-01-01)", Some("Dana"), None),
                ("Review 2026-01-01 log", None, None),
                ("Send budget", Some("Dana"), Some("2026-12-07")),
                ("Check access", None, None),
                ("Ask finance", None, None),
            ]
        );
        // The citation in another cell still identifies the row.
        let suggestions = super::parse_action_suggestions(
            "## Action items\n| Task | Owner | Due |\n| --- | --- | --- |\n| Check access | [00:03:10](#clawscribe-source-abc124) | |",
        );
        assert_eq!(suggestions[0].source_key.as_deref(), Some("abc124"));
        // Bullets keep their inline owner, date and trimmed title.
        let bullets = super::parse_action_items(
            "## Action items\n- Send the plan (owner: @dana, due 2026-12-07)\n- Confirm scope. Owner: Platform team; Due: 2026-12-08",
        );
        assert_eq!(bullets[0].task, "Send the plan");
        assert_eq!(bullets[0].owner.as_deref(), Some("dana"));
        assert_eq!(bullets[0].due_date.as_deref(), Some("2026-12-07"));
        assert_eq!(bullets[1].task, "Confirm scope.");
        assert_eq!(bullets[1].owner.as_deref(), Some("Platform team"));
        assert_eq!(bullets[1].due_date.as_deref(), Some("2026-12-08"));
    }

    #[test]
    fn column_order_never_turns_another_column_into_owner_due_or_task() {
        let parse = |table: &str| super::parse_action_items(&format!("## Action items\n{table}"));
        let actions = parse(
            "| Task | Priority | Due |\n| --- | --- | --- |\n| Ship patch | High | 2026-12-07 |",
        );
        assert_eq!(actions[0].owner, None);
        assert_eq!(actions[0].due_date.as_deref(), Some("2026-12-07"));
        let actions = parse("| Task | Owner | Notes |\n| --- | --- | --- |\n| Ship patch | Dana | agreed 2026-12-07 |");
        assert_eq!(actions[0].owner.as_deref(), Some("Dana"));
        assert_eq!(actions[0].due_date, None);
        let actions = parse("| # | Deliverable | Owner | Due |\n| --- | --- | --- | --- |\n| 1 | Send the plan | Dana | 2026-12-07 |");
        assert_eq!(actions[0].task, "Send the plan");
        assert_eq!(actions[0].owner.as_deref(), Some("Dana"));
        let actions = parse("| Team member | Deliverable | Due date |\n| --- | --- | --- |\n| Dana | Send the plan | 2026-12-07 |");
        assert_eq!(actions[0].task, "Send the plan");
        assert_eq!(actions[0].owner, None);
        let actions = parse(
            "| Nr. | Aufgabenbeschreibung | Wer |\n| --- | --- | --- |\n| 1 | Plan senden | Dana |",
        );
        assert_eq!(actions[0].task, "Plan senden");
        assert_eq!(actions[0].owner.as_deref(), Some("Dana"));
        // A translated template table whose headers are only partly known.
        let actions = parse("| Aufgabe | Verantwortliche Person | Bis wann |\n| --- | --- | --- |\n| Plan senden | Dana | 2026-12-07 |");
        assert_eq!(actions[0].owner.as_deref(), Some("Dana"));
        assert_eq!(actions[0].due_date.as_deref(), Some("2026-12-07"));
    }

    #[test]
    fn a_line_of_dashes_without_a_pipe_is_not_a_table_delimiter() {
        for markdown in ["| Note |\n-", "| Note |\n--", "| Note |\n---"] {
            assert!(
                !markdown_to_xhtml(markdown).contains("<table>"),
                "{markdown}"
            );
        }
        assert!(markdown_to_xhtml("| Note |\n| - |\n| Dana |").contains("<table>"));
        assert!(super::parse_action_items("## Action items\nReview A |\n-\n").is_empty());
        let placeholders = super::parse_action_items(
            "## Action items\n| Task | Owner | Due |\n| - | - | - |\n| Ask finance | -- | |\n| Send draft | K. A. | |",
        );
        assert_eq!(placeholders[0].owner, None);
        assert_eq!(placeholders[1].owner.as_deref(), Some("K. A."));
    }

    #[test]
    fn german_due_dates_become_iso_and_other_due_text_stays_for_review() {
        let markdown = "## Aufgaben\n| Aufgabe | Verantwortlich | Fällig |\n| --- | --- | --- |\n\
            | Angebot senden | Björn | 15.01.2027 |\n\
            | Vertrag prüfen | Jürgen | 15.1.2027 |\n\
            | Rechnung stellen | Dana | 15.01.27 |\n\
            | Termin buchen | Dana | 15. Januar 2027 |\n\
            | Raum reservieren | Dana | 15. Jan. 2027 |\n\
            | Bericht schreiben | Dana | bis Freitag |\n\
            | Plan abstimmen | Dana | KW 3 |\n\
            | Liste senden | Dana | 30.02.2027 |\n\
            | Notiz ablegen | Dana | - |\n\
            | Datei teilen | Dana | offen |";
        let rows = parse_action_suggestions(markdown);
        let fields: Vec<_> = rows
            .iter()
            .map(|row| {
                (
                    row.action.owner.as_deref(),
                    row.action.due_date.as_deref(),
                    row.due_text.as_deref(),
                )
            })
            .collect();
        assert_eq!(
            fields,
            [
                (Some("Björn"), Some("2027-01-15"), None),
                (Some("Jürgen"), Some("2027-01-15"), None),
                (Some("Dana"), Some("2027-01-15"), None),
                (Some("Dana"), Some("2027-01-15"), None),
                (Some("Dana"), Some("2027-01-15"), None),
                (Some("Dana"), None, Some("bis Freitag")),
                (Some("Dana"), None, Some("KW 3")),
                (Some("Dana"), None, Some("30.02.2027")),
                (Some("Dana"), None, None),
                (Some("Dana"), None, None),
            ]
        );
        assert_eq!(rows[0].action.task, "Angebot senden");
    }

    #[test]
    fn inline_dates_and_unicode_mentions_are_read_without_reading_versions_or_mail_addresses() {
        let actions = parse_action_items(
            "## Action items\n\
             - Angebot senden @Björn bis 15.01.2027\n\
             - Ask @Jürgen. Due: January 15, 2027\n\
             - Upgrade to v2.1.27 by Friday\n\
             - Send invoice to billing@contoso.example\n\
             - Review the plan 15. März 2027",
        );
        let fields: Vec<_> = actions
            .iter()
            .map(|row| (row.owner.as_deref(), row.due_date.as_deref()))
            .collect();
        assert_eq!(
            fields,
            [
                (Some("Björn"), Some("2027-01-15")),
                (Some("Jürgen"), Some("2027-01-15")),
                (None, None),
                (None, None),
                (None, Some("2027-03-15")),
            ]
        );
        // Unchanged titles keep the identity of earlier reviews.
        assert_eq!(actions[0].task, "Angebot senden @Björn bis 15.01.2027");
    }

    #[test]
    fn owner_cells_drop_emphasis_and_mention_signs_and_keep_umlauts() {
        let markdown = "## Action items\n\n| Task | Owner | Due |\n| --- | --- | --- |\n| Send budget | **Björn** | 15.01.2027 |\n| Check status | @Jürgen | KW 3 |\n| Plan | @Björn, @Jürgen | |\n| Invoice | billing@contoso.example | |";
        let rows: Vec<_> = parse_action_suggestions(markdown)
            .into_iter()
            .map(|row| (row.action.owner, row.action.due_date, row.due_text))
            .collect();
        assert_eq!(
            rows,
            [
                (Some("Björn".into()), Some("2027-01-15".into()), None),
                (Some("Jürgen".into()), None, Some("KW 3".into())),
                (Some("Björn, Jürgen".into()), None, None),
                (Some("billing@contoso.example".into()), None, None),
            ]
        );
    }

    #[test]
    fn german_fallback_metadata_is_cut_from_the_task_title() {
        let actions = parse_action_items(
            "## Aufgaben\n- [ ] Angebot senden (Verantwortlich: Björn; fällig: 2027-01-15; Konfidenz: hoch)\n- [ ] Plan prüfen (Zeitstempel: [S1]; Konfidenz: mittel)",
        );
        assert_eq!(actions[0].task, "Angebot senden");
        assert_eq!(actions[0].owner.as_deref(), Some("Björn"));
        assert_eq!(actions[0].due_date.as_deref(), Some("2027-01-15"));
        assert_eq!(actions[1].task, "Plan prüfen");
    }
}
