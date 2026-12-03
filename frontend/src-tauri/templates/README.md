# Meeting summary templates

## Bundled templates

| Template | Sections |
| --- | --- |
| `customer_discovery.json` | Customer context; Goals and pain points; Requirements and open questions; Next steps |
| `daily_standup.json` | Team updates; Blockers; Action items; Decisions; Parking lot |
| `executive_brief.json` | Executive takeaway; Decisions and impact; Risks and escalations; Action items |
| `interview.json` | Interview focus; Questions and responses; Examples and observations; Questions to revisit; Next steps |
| `one_on_one.json` | Check-in; Feedback and support; Action items; Topics to revisit |
| `project_sync.json` | Attendees; Milestones and status; Progress summary; Top risks and mitigations; Key decisions; Action items; Related documents |
| `psychiatric_session.json` | Session Metadata; AI Session Summary; Subjective (S); Objective (O); Assessment (A); Plan (P); Medications; Diagnoses (DSM/ICD); Safety & Risk Management; Next Appointment; Audit Trail |
| `retrospective.json` | Sprint; Start doing; Stop doing; Continue doing; Action items; Notes and votes |
| `sales_marketing_client_call.json` | Attendees; Client goals and success criteria; Agreed deliverables; Commercial terms discussed; Risks and concerns; Next steps |
| `standard_meeting.json` | Summary; Key decisions; Action items; Open questions; Discussion highlights |
| `technical_design_review.json` | Review scope; Options and trade-offs; Decisions and rationale; Action items; Open risks |

## Template Structure

Each template JSON file follows this schema:

```json
{
  "name": "Template Name",
  "description": "Brief description of the template's purpose",
  "sections": [
    {
      "title": "Section Title",
      "instruction": "Instructions for the LLM on what to extract/include",
      "format": "paragraph|list|string",
      "item_format": "Optional: Markdown bullet or table format for list items"
    }
  ]
}
```

## Custom Templates

Users can add custom templates to the application data directory:

- **macOS**: `~/Library/Application Support/ClawScribe/templates/`
- **Windows**: `%APPDATA%\ClawScribe\templates\`
- **Linux**: `~/.config/ClawScribe/templates/`

Custom templates override built-in templates with the same template ID. The
bundled `psychiatric_session.json` resource uses the shipped
`psychatric_session` ID, so personal overrides use `psychatric_session.json`.
Existing `Meetily/templates` directories are read as a legacy fallback. When
you delete or reset a legacy template in Settings, ClawScribe hides it in its
own profile.

## Template Fields

### Root Level
- `name` (required): Display name for the template
- `description` (required): Brief explanation of the template's use case
- `sections` (required): Array of section definitions

### Section Object
- `title` (required): Section heading text
- `instruction` (required): LLM guidance for this section
- `format` (required): One of `"paragraph"`, `"list"`, or `"string"`
- `item_format` (optional): Markdown formatting hint for list items (e.g., table structure)
- `example_item_format` (optional): Alternative formatting hint

## Usage in Code

Templates are loaded using the `templates` module:

```rust
use crate::summary::templates;

// Get a specific template
let template = templates::get_template("daily_standup")?;

// List available templates
let available = templates::list_templates();

// Validate custom template JSON
let custom_json = std::fs::read_to_string("custom.json")?;
let validated = templates::validate_and_parse_template(&custom_json)?;
```
