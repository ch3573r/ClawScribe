use super::{defaults, storage, types::Template};
use once_cell::sync::Lazy;
use serde::Serialize;
use std::collections::BTreeSet;
use std::io::ErrorKind;
use std::path::{Path, PathBuf};
use std::sync::RwLock;
use tracing::warn;

static BUNDLED_TEMPLATES_DIR: Lazy<RwLock<Option<PathBuf>>> = Lazy::new(|| RwLock::new(None));
// Keep existing defaults, overrides, series settings and summary provenance addressable.
pub(super) const PSYCHIATRIC_ID: &str = "psychatric_session";
const PSYCHIATRIC_FILENAME: &str = "psychiatric_session.json";

#[derive(Serialize)]
pub struct TemplateInfo {
    pub id: String,
    pub name: String,
    pub description: String,
    pub personal: bool,
    pub bundled: bool,
}

pub fn set_bundled_templates_dir(path: PathBuf) {
    if let Ok(mut dir) = BUNDLED_TEMPLATES_DIR.write() {
        *dir = Some(path);
    }
}

pub(super) fn get_custom_templates_dir() -> Option<PathBuf> {
    if let Some(root) = crate::database::recovery::data_dir() {
        return Some(root.join("templates"));
    }
    Some(dirs::data_dir()?.join("ClawScribe").join("templates"))
}

pub(super) fn get_legacy_custom_templates_dir() -> Option<PathBuf> {
    if crate::database::recovery::data_dir().is_some() {
        return None;
    }
    Some(dirs::data_dir()?.join("Meetily").join("templates"))
}

pub(crate) fn custom_template_dirs() -> Vec<PathBuf> {
    [
        get_custom_templates_dir(),
        get_legacy_custom_templates_dir(),
    ]
    .into_iter()
    .flatten()
    .collect()
}

fn bundled_dir() -> Option<PathBuf> {
    BUNDLED_TEMPLATES_DIR.read().ok()?.clone()
}

fn read_template(directory: &Path, filename: &str, source: &str) -> Option<String> {
    match std::fs::read_to_string(directory.join(filename)) {
        Ok(content) => Some(content),
        Err(error) if error.kind() == ErrorKind::NotFound => None,
        Err(error) => {
            warn!(source, kind = ?error.kind(), "Could not read template file");
            None
        }
    }
}

fn read_bundled(directory: &Path, id: &str) -> Option<String> {
    if id == PSYCHIATRIC_ID {
        if let Some(template) = read_template(directory, PSYCHIATRIC_FILENAME, "bundled") {
            return Some(template);
        }
    } else if id == "psychiatric_session" {
        // The corrected filename is a resource only. A personal template
        // that already uses this ID still resolves independently.
        return None;
    }
    read_template(directory, &format!("{id}.json"), "bundled")
}

fn read_personal(id: &str, personal: Option<&Path>, legacy: Option<&Path>) -> Option<String> {
    let filename = format!("{id}.json");
    let content = match personal.and_then(|path| read_template(path, &filename, "personal")) {
        Some(content) if content == storage::REMOVED_TEMPLATE => None,
        Some(content) => Some(content),
        None => legacy.and_then(|path| read_template(path, &filename, "legacy")),
    }?;
    // A copy of a built-in template that nobody changed is not an override.
    // Reading it as one would keep its old wording after every update.
    let unchanged = serde_json::from_str::<Template>(&content)
        .is_ok_and(|template| defaults::is_unchanged_builtin(id, &template));
    (!unchanged).then_some(content)
}

pub fn get_template(id: &str) -> Result<Template, String> {
    storage::validate_id(id)?;
    let personal = read_personal(
        id,
        get_custom_templates_dir().as_deref(),
        get_legacy_custom_templates_dir().as_deref(),
    );
    let bundled = || {
        bundled_dir()
            .as_deref()
            .and_then(|path| read_bundled(path, id))
    };
    let content = personal
        .or_else(bundled)
        .or_else(|| defaults::get_builtin_template(id).map(str::to_owned))
        .ok_or("Template is no longer available")?;
    validate_and_parse_template(&content)
}

pub fn validate_and_parse_template(content: &str) -> Result<Template, String> {
    let template: Template = serde_json::from_str(content).map_err(|error| {
        format!(
            "Could not parse template JSON at line {}, column {}",
            error.line(),
            error.column()
        )
    })?;
    template.validate()?;
    Ok(template)
}

fn ids_in(directory: Option<&Path>, bundled: bool) -> Vec<String> {
    let Some(directory) = directory else {
        return Vec::new();
    };
    let entries = match std::fs::read_dir(directory) {
        Ok(entries) => entries,
        Err(error) if error.kind() == ErrorKind::NotFound => return Vec::new(),
        Err(error) => {
            warn!(bundled, kind = ?error.kind(), "Could not list templates");
            return Vec::new();
        }
    };
    entries
        .flatten()
        .filter_map(|entry| {
            let filename = entry.file_name();
            let filename = filename.to_str()?;
            let id = if bundled && filename == PSYCHIATRIC_FILENAME {
                PSYCHIATRIC_ID
            } else {
                filename.strip_suffix(".json")?
            };
            storage::validate_id(id).ok()?;
            Some(id.to_owned())
        })
        .collect()
}

pub fn list_templates() -> Vec<TemplateInfo> {
    let bundled = bundled_dir();
    let personal = get_custom_templates_dir();
    let legacy = get_legacy_custom_templates_dir();
    let mut bundled_ids: BTreeSet<_> = ids_in(bundled.as_deref(), true).into_iter().collect();
    bundled_ids.extend(
        defaults::list_builtin_template_ids()
            .into_iter()
            .map(str::to_owned),
    );
    let mut ids = bundled_ids.clone();
    ids.extend(ids_in(personal.as_deref(), false));
    ids.extend(ids_in(legacy.as_deref(), false));
    ids.into_iter()
        .filter_map(|id| {
            let personal_content = read_personal(&id, personal.as_deref(), legacy.as_deref());
            let is_personal = personal_content.is_some();
            let is_bundled = bundled_ids.contains(&id);
            let content = personal_content
                .or_else(|| bundled.as_deref().and_then(|path| read_bundled(path, &id)))
                .or_else(|| defaults::get_builtin_template(&id).map(str::to_owned))?;
            match validate_and_parse_template(&content) {
                Ok(template) => Some(TemplateInfo {
                    id,
                    name: template.name,
                    description: template.description,
                    personal: is_personal,
                    bundled: is_bundled,
                }),
                Err(_) => {
                    warn!(
                        personal = is_personal,
                        bundled = is_bundled,
                        "Ignored an invalid summary template"
                    );
                    None
                }
            }
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bundled_templates_with_tasks_use_a_heading_the_action_parser_recognizes() {
        use crate::exports::markdown_notes::is_action_heading;
        const TASK_FORMAT: &str = "| Task | Owner | Due |\n| --- | --- | --- |\n| Task in one sentence with its source tag | Name, or leave empty | YYYY-MM-DD, or leave empty |";
        const EMPTY_CELL_GUIDANCE: &str = "Leave the Owner cell empty when no owner is named and leave the Due cell empty when no date is stated or unambiguously resolvable as YYYY-MM-DD; do not write \"Unassigned\", \"Not specified\", or a dash.";
        const POST_MEETING_GUIDANCE: &str =
            "Include only tasks that remain to be done after the meeting, not things done during it.";

        let directory = Path::new(env!("CARGO_MANIFEST_DIR")).join("templates");
        let ids = ids_in(Some(&directory), true);
        assert!(ids.iter().any(|id| id == "daily_standup"));
        for id in &ids {
            let content = read_bundled(&directory, id).unwrap();
            assert_eq!(
                defaults::get_builtin_template(id),
                Some(content.as_str()),
                "Missing or different fallback for {id}"
            );
            let template = validate_and_parse_template(&content)
                .unwrap_or_else(|error| panic!("Invalid bundled template {id}: {error}"));
            let has_tasks = template
                .sections
                .iter()
                .any(|section| is_action_heading(&section.title));
            assert_eq!(
                has_tasks,
                id != PSYCHIATRIC_ID,
                "Unexpected task-section support in {id}"
            );
            if !has_tasks {
                continue;
            }
            for section in template.sections {
                assert!(
                    !section.instruction.trim_end().ends_with('.'),
                    "Trailing period in {id}/{}",
                    section.title
                );
                assert!(
                    section.instruction.contains("source tag"),
                    "Missing citation guidance in {id}/{}",
                    section.title
                );
                if is_action_heading(&section.title) {
                    assert_eq!(
                        section.item_format.as_deref(),
                        Some(TASK_FORMAT),
                        "Wrong task format in {id}"
                    );
                    assert!(
                        section.instruction.contains(EMPTY_CELL_GUIDANCE),
                        "Missing empty-cell guidance in {id}/{}",
                        section.title
                    );
                    assert!(
                        section.instruction.contains(POST_MEETING_GUIDANCE),
                        "Missing post-meeting task guidance in {id}/{}",
                        section.title
                    );
                    assert!(
                        section
                            .instruction
                            .contains("Put the supplied source tag at the end of the Task cell."),
                        "Missing task-cell source tag guidance in {id}/{}",
                        section.title
                    );
                    assert!(
                        section
                            .instruction
                            .contains("Write \"None noted.\" without a table if none were agreed"),
                        "Missing empty-table guidance in {id}/{}",
                        section.title
                    );
                    if id == "standard_meeting" {
                        assert!(
                            section
                                .instruction
                                .contains("Do not list open questions here."),
                            "Missing open-questions exclusion in standard_meeting"
                        );
                    }
                } else {
                    assert!(
                        section
                            .instruction
                            .contains("Write \"None noted.\" without a bullet if"),
                        "Missing empty-state guidance in {id}/{}",
                        section.title
                    );
                    assert!(
                        !section
                            .item_format
                            .as_ref()
                            .or(section.example_item_format.as_ref())
                            .is_some_and(|format| format.contains('|')),
                        "Table in non-action section {id}/{}",
                        section.title
                    );
                }
            }
        }
    }

    #[test]
    fn daily_standup_action_items_use_the_action_parser() {
        let template = validate_and_parse_template(defaults::DAILY_STANDUP).unwrap();
        assert_eq!(
            template
                .sections
                .iter()
                .map(|section| section.title.as_str())
                .collect::<Vec<_>>(),
            [
                "Team updates",
                "Blockers",
                "Action items",
                "Decisions",
                "Parking lot"
            ]
        );
        let bullet_items = crate::exports::markdown_notes::parse_action_items(
            "**Action items**\n\n- Confirm the new date — Owner: Dana; Due: 2026-12-07",
        );
        assert_eq!(bullet_items.len(), 1);
        assert_eq!(bullet_items[0].owner.as_deref(), Some("Dana"));
        assert_eq!(bullet_items[0].due_date.as_deref(), Some("2026-12-07"));

        let table_items = crate::exports::markdown_notes::parse_action_items(
            "**Action items**\n\n| Task | Owner | Due |\n| --- | --- | --- |\n| Confirm the new date [00:01:05](#clawscribe-source-abc123) | Dana | 2026-12-07 |\n| Share release checklist | | |",
        );
        assert_eq!(table_items.len(), 2);
        assert_eq!(table_items[0].task, "Confirm the new date");
        assert_eq!(table_items[0].owner.as_deref(), Some("Dana"));
        assert_eq!(table_items[0].due_date.as_deref(), Some("2026-12-07"));
        assert_eq!(table_items[1].task, "Share release checklist");
        assert_eq!(table_items[1].owner, None);
        assert_eq!(table_items[1].due_date, None);
    }

    #[test]
    fn personal_files_with_new_built_in_ids_still_load_as_overrides() {
        let personal = tempfile::tempdir().unwrap();
        for id in [
            "one_on_one",
            "customer_discovery",
            "technical_design_review",
            "interview",
            "executive_brief",
        ] {
            let bundled = defaults::get_builtin_template(id).unwrap();
            let mut custom: serde_json::Value = serde_json::from_str(bundled).unwrap();
            custom["name"] = serde_json::json!("Personal meeting notes");
            std::fs::write(
                personal.path().join(format!("{id}.json")),
                custom.to_string(),
            )
            .unwrap();

            let content = read_personal(id, Some(personal.path()), None)
                .or_else(|| defaults::get_builtin_template(id).map(str::to_owned))
                .unwrap();
            assert_eq!(
                validate_and_parse_template(&content).unwrap().name,
                "Personal meeting notes"
            );
        }
    }

    #[test]
    fn an_unchanged_copy_of_a_built_in_template_does_not_hide_its_updates() {
        use defaults::tests::STANDARD_MEETING_2026_11;
        let personal = tempfile::tempdir().unwrap();
        let legacy = tempfile::tempdir().unwrap();
        let filename = "standard_meeting.json";
        let read = || {
            read_personal(
                "standard_meeting",
                Some(personal.path()),
                Some(legacy.path()),
            )
        };

        // Saved by an earlier version without a change, in either folder.
        std::fs::write(legacy.path().join(filename), STANDARD_MEETING_2026_11).unwrap();
        assert!(read().is_none());
        std::fs::write(personal.path().join(filename), STANDARD_MEETING_2026_11).unwrap();
        assert!(read().is_none());
        // A copy of the current wording is no override either.
        std::fs::write(personal.path().join(filename), defaults::STANDARD_MEETING).unwrap();
        assert!(read().is_none());

        // One changed word makes it the user's template again.
        let changed = STANDARD_MEETING_2026_11.replace("Key Decisions", "Decisions");
        std::fs::write(personal.path().join(filename), &changed).unwrap();
        assert_eq!(read().as_deref(), Some(changed.as_str()));
        // The old wording under a personal identifier is left alone.
        std::fs::write(
            personal.path().join("custom-review.json"),
            STANDARD_MEETING_2026_11,
        )
        .unwrap();
        assert!(read_personal("custom-review", Some(personal.path()), None).is_some());
    }

    #[test]
    fn corrected_bundled_filename_uses_the_shipped_id() {
        let dir = tempfile::tempdir().unwrap();
        let content = include_str!("../../../templates/psychiatric_session.json");
        std::fs::write(dir.path().join(PSYCHIATRIC_FILENAME), content).unwrap();
        assert_eq!(ids_in(Some(dir.path()), true), [PSYCHIATRIC_ID]);
        assert_eq!(
            read_bundled(dir.path(), PSYCHIATRIC_ID).as_deref(),
            Some(content)
        );
        assert!(read_bundled(dir.path(), "psychiatric_session").is_none());
        assert!(validate_and_parse_template(content).is_ok());
    }

    #[test]
    fn removing_a_legacy_override_restores_the_bundled_fallback() {
        let personal = tempfile::tempdir().unwrap();
        let legacy = tempfile::tempdir().unwrap();
        let filename = "standard_meeting.json";
        let mut changed: serde_json::Value =
            serde_json::from_str(defaults::STANDARD_MEETING).unwrap();
        changed["name"] = serde_json::json!("Team meeting notes");
        std::fs::write(legacy.path().join(filename), changed.to_string()).unwrap();
        assert!(read_personal(
            "standard_meeting",
            Some(personal.path()),
            Some(legacy.path())
        )
        .is_some());
        std::fs::write(personal.path().join(filename), storage::REMOVED_TEMPLATE).unwrap();
        assert!(read_personal(
            "standard_meeting",
            Some(personal.path()),
            Some(legacy.path())
        )
        .is_none());
    }
}
