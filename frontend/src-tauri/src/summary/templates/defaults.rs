//! Embedded default templates using compile-time inclusion
//!
//! These templates are bundled into the binary and serve as fallbacks
//! when custom templates are not available.
use super::types::Template;
use sha2::{Digest, Sha256};

/// Daily standup template for engineering/product teams
pub const DAILY_STANDUP: &str = include_str!("../../../templates/daily_standup.json");

/// Standard meeting notes template
pub const STANDARD_MEETING: &str = include_str!("../../../templates/standard_meeting.json");

const BUILTIN_TEMPLATES: &[(&str, &str)] = &[
    ("daily_standup", DAILY_STANDUP),
    ("standard_meeting", STANDARD_MEETING),
    (
        "one_on_one",
        include_str!("../../../templates/one_on_one.json"),
    ),
    (
        "customer_discovery",
        include_str!("../../../templates/customer_discovery.json"),
    ),
    (
        "technical_design_review",
        include_str!("../../../templates/technical_design_review.json"),
    ),
    (
        "interview",
        include_str!("../../../templates/interview.json"),
    ),
    (
        "executive_brief",
        include_str!("../../../templates/executive_brief.json"),
    ),
    (
        "project_sync",
        include_str!("../../../templates/project_sync.json"),
    ),
    (
        "retrospective",
        include_str!("../../../templates/retrospective.json"),
    ),
    (
        "sales_marketing_client_call",
        include_str!("../../../templates/sales_marketing_client_call.json"),
    ),
    (
        super::loader::PSYCHIATRIC_ID,
        include_str!("../../../templates/psychiatric_session.json"),
    ),
];

/// Fingerprints of every earlier wording of the built-in templates.
///
/// Saving a built-in template without a change used to write a personal copy
/// of it. Such a copy then hid every later improvement to that template. A
/// personal file that still matches one of these is therefore not treated as
/// an override.
///
/// The list grows with every change to a template file: releases up to
/// 0.72.0-preview.1 still wrote such copies, and a restored backup can bring
/// one back, so the wording a template has today must be listed here on the
/// day it is replaced. The test `a_changed_template_must_retire_its_old_wording`
/// fails until that is done.
const EARLIER_VERSIONS: &[(&str, &str)] = &[
    (
        "customer_discovery",
        "ae040033f905f04d9e114ee9dcc9d99968ed08b5cfd01efb976975d103cb6a05",
    ),
    (
        "customer_discovery",
        "cbf6c76e10dd45a67bea615963c2b4bc01d8fb0e77a279f05882e9988495c0fd",
    ),
    (
        "daily_standup",
        "3209017192ad83b6876ba15f71c75c94fd76cdf81fb42aed1d83522a6b5b3842",
    ),
    (
        "daily_standup",
        "50e2c9eed97841d59c40caf2a30f85bab2a05b06f4ea30d2d78dbeafd671cc41",
    ),
    (
        "daily_standup",
        "454b7aa08574c4b1491c21e232c30a244c29965bf9f690460eb3630eb02bddf8",
    ),
    (
        "executive_brief",
        "154cbddcdbfa138d07151400d04782561a0656fcdecfea0861736322ea464cb8",
    ),
    (
        "executive_brief",
        "d3a423281d36c5f387a72c0334a9b99bff392d9bfc18dac562a0c556b3e1aa87",
    ),
    (
        "interview",
        "658d0381eab8f4306f26a216ae50dc34b0bdc7587a5f249ce1b0201b192b1158",
    ),
    (
        "interview",
        "747af5996b00492b97e11179bfb7a4334e2c2b5a58f3ddf93543417067d8296b",
    ),
    (
        "one_on_one",
        "9c1159c2cbf5f6ea5394c6430a2c3dbf5b28282d7fd6e4f08dc3c827d8ff7947",
    ),
    (
        "one_on_one",
        "2964f485216a52995c496e3adf5b7ddcd03a80aca29f439aaa18ceb52397cd59",
    ),
    (
        "project_sync",
        "6f4c2126d7879c85cc768c8a277620be1aff1acac591757c86a84509f7d6d2b5",
    ),
    (
        "project_sync",
        "8f84d06e3395010b6071703d51d2fdad4f655fbe2270d98d18b7181e022f57fa",
    ),
    (
        "project_sync",
        "44a559b6a5d67fbe7b3e9f62da0a6ee777f41a421245c3c61f92c31eb377e1ec",
    ),
    (
        "retrospective",
        "b4094c6c97eb5a8145130146041a50819a3b8e41272404a32137a2f972eaf815",
    ),
    (
        "retrospective",
        "ed5df7a741c5a9f8c99a804d3ee3a26a60e437d256a07368bef55753c6cb2e84",
    ),
    (
        "retrospective",
        "3148d6c32e40c1683c6afc359cf9342964964e39c34e8cc594c9fffe62fb6481",
    ),
    (
        "sales_marketing_client_call",
        "831ad50141d6101a437204bc53838993a3be7913b230becdcf11120c931c702b",
    ),
    (
        "sales_marketing_client_call",
        "c46664bc3b941c0e820e2d000fc084d0cb31895004b509aa15f36f8f9a4afb46",
    ),
    (
        "sales_marketing_client_call",
        "591e2c1b68960342799f1ba08afdb4b24bd2f0fc27e7c21e377a6d41b76c77c6",
    ),
    (
        "standard_meeting",
        "cffb84cab70e96cf85671fa16a8f8955098a0df1433a1f448b62b6eaff304597",
    ),
    (
        "standard_meeting",
        "df5c67b2bce34382f499f0d98ff3414a24095030850f45947dd9559171eee584",
    ),
    (
        "standard_meeting",
        "ea20d766ef3fe88d5151f69f69291c5374ad1289224de51901b8b49f259924f4",
    ),
    (
        "technical_design_review",
        "09ef7c9478389818f018598986bf013cba08b1c718e730c8adf6f4553b4d5cc2",
    ),
    (
        "technical_design_review",
        "510b15e2d8c12245ba8480535bf94255c50aea035ebdad9c2c1dbe123150b3f8",
    ),
];

/// SHA-256 over the wording of a template, independent of JSON layout.
///
/// Every string is fed as its byte length (eight bytes, little endian) and
/// its UTF-8 bytes. An absent optional field is the byte 0, a present one the
/// byte 1 followed by the string.
fn fingerprint(template: &Template) -> String {
    fn text(hasher: &mut Sha256, value: &str) {
        hasher.update((value.len() as u64).to_le_bytes());
        hasher.update(value.as_bytes());
    }
    fn optional(hasher: &mut Sha256, value: Option<&str>) {
        match value {
            Some(value) => {
                hasher.update([1]);
                text(hasher, value);
            }
            None => hasher.update([0]),
        }
    }
    let mut hasher = Sha256::new();
    text(&mut hasher, &template.name);
    text(&mut hasher, &template.description);
    for section in &template.sections {
        text(&mut hasher, &section.title);
        text(&mut hasher, &section.instruction);
        text(&mut hasher, &section.format);
        optional(&mut hasher, section.item_format.as_deref());
        optional(&mut hasher, section.example_item_format.as_deref());
    }
    format!("{:x}", hasher.finalize())
}

/// True when `template` has the same wording as the built-in template `id`.
pub(super) fn matches_builtin(id: &str, template: &Template) -> bool {
    get_builtin_template(id)
        .and_then(|content| serde_json::from_str::<Template>(content).ok())
        .is_some_and(|builtin| fingerprint(&builtin) == fingerprint(template))
}

/// True when `template` is the built-in template `id` in its current or an
/// earlier wording, which means nobody changed it.
pub(super) fn is_unchanged_builtin(id: &str, template: &Template) -> bool {
    let mark = fingerprint(template);
    EARLIER_VERSIONS
        .iter()
        .any(|&(key, earlier)| key == id && earlier == mark)
        || matches_builtin(id, template)
}

/// Get a built-in template by identifier
///
/// # Arguments
/// * `id` - Template identifier (e.g., "daily_standup", "standard_meeting")
///
/// # Returns
/// The template JSON content if found, None otherwise
pub fn get_builtin_template(id: &str) -> Option<&'static str> {
    BUILTIN_TEMPLATES
        .iter()
        .find_map(|&(key, content)| (key == id).then_some(content))
}

/// List all built-in template identifiers
pub fn list_builtin_template_ids() -> Vec<&'static str> {
    BUILTIN_TEMPLATES.iter().map(|&(id, _)| id).collect()
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;

    #[test]
    fn test_builtin_templates_are_valid() {
        for id in list_builtin_template_ids() {
            let result = super::super::loader::validate_and_parse_template(
                get_builtin_template(id).unwrap(),
            );
            assert!(
                result.is_ok(),
                "Built-in template '{}' contains invalid JSON: {:?}",
                id,
                result.err()
            );
        }
    }

    #[test]
    fn meeting_specific_templates_keep_evidence_in_their_instructions() {
        for (id, name) in [
            ("one_on_one", "1:1 check-in"),
            ("customer_discovery", "Customer / discovery call"),
            ("technical_design_review", "Technical / design review"),
            ("interview", "Interview"),
            ("executive_brief", "Executive brief"),
        ] {
            assert!(list_builtin_template_ids().contains(&id));
            let template = super::super::loader::validate_and_parse_template(
                get_builtin_template(id).unwrap(),
            )
            .unwrap();
            assert_eq!(template.name, name);
            assert!(template.to_section_instructions().contains("source tag"));
        }
    }

    /// The standard template as shipped from 2026-11-16 until 0.71.0, in the
    /// layout the template editor wrote to disk.
    pub(in super::super) const STANDARD_MEETING_2026_11: &str = r#"{
  "name": "Standard Meeting Notes",
  "description": "A standard template for general meetings, focusing on key outcomes and actions.",
  "sections": [
    {
      "title": "Summary",
      "instruction": "Provide a brief, one-paragraph executive summary of the entire meeting.",
      "format": "paragraph"
    },
    {
      "title": "Key Decisions",
      "instruction": "List the most important decisions made during the meeting.",
      "format": "list"
    },
    {
      "title": "Action Items",
      "instruction": "List every task someone agreed to do or said needs doing, with its owner and due date. Use \"Unassigned\" when no owner is named and \"Not specified\" when no date is given. Do not list open questions here.",
      "format": "list",
      "item_format": "- Task in one sentence. Owner: name or Unassigned; Due: date or Not specified"
    },
    {
      "title": "Open Questions",
      "instruction": "List questions raised that were left unanswered and points the participants said still need to be found out or clarified.",
      "format": "list"
    },
    {
      "title": "Discussion Highlights",
      "instruction": "Summarize the main topics of discussion, key arguments, and important insights.",
      "format": "paragraph"
    }
  ]
}"#;

    #[test]
    fn earlier_wordings_are_recognized_and_never_include_the_current_one() {
        let earlier: Template = serde_json::from_str(STANDARD_MEETING_2026_11).unwrap();
        assert_eq!(
            fingerprint(&earlier),
            "df5c67b2bce34382f499f0d98ff3414a24095030850f45947dd9559171eee584"
        );
        assert!(is_unchanged_builtin("standard_meeting", &earlier));
        assert!(!matches_builtin("standard_meeting", &earlier));
        // The same wording under another identifier is somebody's own template.
        assert!(!is_unchanged_builtin("daily_standup", &earlier));
        assert!(!is_unchanged_builtin("custom-review", &earlier));

        let mut edited = earlier.clone();
        edited.sections[2].instruction.push_str(" Keep it short.");
        assert!(!is_unchanged_builtin("standard_meeting", &edited));

        for &(id, mark) in EARLIER_VERSIONS {
            let current: Template =
                serde_json::from_str(get_builtin_template(id).expect(id)).unwrap();
            assert_ne!(
                fingerprint(&current),
                mark,
                "{id} lists its current wording"
            );
            assert_eq!(mark.len(), 64, "{id}");
        }
        for id in list_builtin_template_ids() {
            let current: Template =
                serde_json::from_str(get_builtin_template(id).unwrap()).unwrap();
            assert!(matches_builtin(id, &current), "{id}");
            assert!(is_unchanged_builtin(id, &current), "{id}");
        }
    }

    /// The wording every built-in template has today.
    const CURRENT_VERSIONS: &[(&str, &str)] = &[
        (
            "customer_discovery",
            "7f3a43e28d15f3bc03473a5838917e56a43ddcb5b0d56322f0406cb87f00e651",
        ),
        (
            "daily_standup",
            "e95571b25b2c41b93ec108e33dc4da2d0df38effad4b2fe83b800d8a3021ef2a",
        ),
        (
            "executive_brief",
            "ab0582f4dd7f6fd2aa14620643ec997359da84b55c026bf3f7896f5d49347045",
        ),
        (
            "interview",
            "0237850d92151ff8ab3a9db395e1d3498bccc475d1c3873a8f5bcbe8f7daa868",
        ),
        (
            "one_on_one",
            "4262b82b42cd4f2f4445260f3c00d77bc797c6ec52c7d615f9def5dfe25993fe",
        ),
        (
            "project_sync",
            "be7a1efc55ad4cd37760308bf030f7f0a0e71d3bdf8ef5ff5a855cb8f0f4ff5f",
        ),
        (
            super::super::loader::PSYCHIATRIC_ID,
            "548917c414fcf9d49ff3366ce6a4caf54b05d4159c3cdbe69387b620568be48a",
        ),
        (
            "retrospective",
            "34e42b5714ea81d8e5c54ce8a804cd14c51e83a3f6c7747a2dcd9bc204acb6ca",
        ),
        (
            "sales_marketing_client_call",
            "d6ec4b395bbea0f34fbec7aa7066a3c4e43c2628cf9488b945d1de8a07f18b09",
        ),
        (
            "standard_meeting",
            "acbda227166e05df944a04f57226e97ec520df921c65530ad22692f19a6dabc8",
        ),
        (
            "technical_design_review",
            "5701675c1bd996fb2ffd23e8eae1e03e127b81a7afb8713767289f98097a3c1c",
        ),
    ];

    #[test]
    fn a_changed_template_must_retire_its_old_wording() {
        let mut pinned: Vec<&str> = CURRENT_VERSIONS.iter().map(|&(id, _)| id).collect();
        let mut builtin = list_builtin_template_ids();
        pinned.sort_unstable();
        builtin.sort_unstable();
        assert_eq!(pinned, builtin, "pin every built-in template exactly once");

        for &(id, mark) in CURRENT_VERSIONS {
            let current: Template =
                serde_json::from_str(get_builtin_template(id).expect(id)).unwrap();
            assert_eq!(
                fingerprint(&current),
                mark,
                "The wording of {id} changed. Copies of the old wording exist on \
                 users' machines and would hide this change: add the value pinned \
                 here to EARLIER_VERSIONS, then pin the new one."
            );
        }
    }

    #[test]
    fn test_get_builtin_template() {
        assert!(get_builtin_template("daily_standup").is_some());
        assert!(get_builtin_template("standard_meeting").is_some());
        assert!(get_builtin_template("nonexistent").is_none());
    }
}
