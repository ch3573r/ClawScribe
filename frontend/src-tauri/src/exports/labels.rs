//! Fixed wording that ClawScribe adds around a meeting's own content: export
//! header labels, the follow-up draft and the Codex fallback notes. German
//! meetings get German labels; every other language keeps English.

/// The language of the fixed labels around a meeting's content.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum LabelLanguage {
    #[default]
    English,
    German,
}

impl LabelLanguage {
    /// From a language code or name such as `de`, `de-AT` or `German`.
    pub(crate) fn from_code(code: Option<&str>) -> Self {
        match code.and_then(crate::summary::processor::language_name_from_code) {
            Some("German") => Self::German,
            _ => Self::English,
        }
    }

    /// The language the saved notes are written in. The notes are what an
    /// export carries, so their labels follow them, also for a translated
    /// summary or one generated before the language was recorded.
    pub(crate) fn of_text(text: &str) -> Self {
        let text = crate::summary::sources::strip_source_links(text);
        let detected = crate::summary::language_detection::detect_summary_language(&[text]);
        Self::from_code(detected.language.as_deref())
    }

    pub(crate) fn date(self) -> &'static str {
        self.pick("Date", "Datum")
    }

    pub(crate) fn duration(self) -> &'static str {
        self.pick("Duration", "Dauer")
    }

    pub(crate) fn attendees(self) -> &'static str {
        self.pick("Attendees", "Teilnehmende")
    }

    pub(crate) fn project_tags(self) -> &'static str {
        self.pick("Project tags", "Projekt-Tags")
    }

    pub(crate) fn bookmarks(self) -> &'static str {
        self.pick("Notes and bookmarks", "Notizen und Lesezeichen")
    }

    pub(crate) fn follow_up_subject(self) -> &'static str {
        self.pick("Follow-up", "Nachbereitung")
    }

    pub(crate) fn due(self) -> &'static str {
        self.pick("due", "fällig")
    }

    pub(crate) fn pick(self, english: &'static str, german: &'static str) -> &'static str {
        match self {
            Self::English => english,
            Self::German => german,
        }
    }
}

/// The language of a saved meeting's notes, `None` when it has none.
pub(crate) async fn saved_notes_language(
    pool: &sqlx::SqlitePool,
    meeting_id: &str,
) -> Option<LabelLanguage> {
    let markdown = crate::summary::sources::saved_result(pool, meeting_id)
        .await
        .ok()
        .flatten()
        .and_then(|result| {
            result
                .get("markdown")
                .and_then(serde_json::Value::as_str)
                .map(str::to_owned)
        });
    let markdown = markdown.filter(|text| !text.trim().is_empty())?;
    Some(
        tauri::async_runtime::spawn_blocking(move || LabelLanguage::of_text(&markdown))
            .await
            .unwrap_or_default(),
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn german_codes_and_german_notes_get_german_labels_and_others_english() {
        for code in ["de", "de-AT", "German", "DE_ch"] {
            assert_eq!(LabelLanguage::from_code(Some(code)), LabelLanguage::German);
        }
        for code in [None, Some("en"), Some("fr"), Some("unknown")] {
            assert_eq!(LabelLanguage::from_code(code), LabelLanguage::English);
        }
        assert_eq!(
            LabelLanguage::of_text(
                "## Zusammenfassung\n\nDas Team hat den Zeitplan für die Einführung besprochen und die nächsten Schritte festgelegt."
            ),
            LabelLanguage::German
        );
        assert_eq!(
            LabelLanguage::of_text(
                "## Summary\n\nThe team discussed the rollout schedule and agreed on the next steps."
            ),
            LabelLanguage::English
        );
        assert_eq!(LabelLanguage::of_text(""), LabelLanguage::English);
    }
}
