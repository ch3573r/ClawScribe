# OneNote Export

ClawScribe exports meeting notes to OneNote through Microsoft Graph delegated
auth. The current product path intentionally avoids depending on section
listing because Microsoft Graph can fail section enumeration on large
OneDrive/SharePoint libraries.

## Current UX

1. User signs in to Microsoft.
2. User selects a saved section or selects a notebook for a new section.
3. User chooses summary, full transcript, or both, with optional speaker labels
   and timestamps for a new section. Resume uses the original title and options.
4. ClawScribe writes editable OneNote pages into that section. To revise a saved
   export, choose **Update exported page**, edit or review the prepared content,
   and confirm the update.
5. Local export metadata prevents accidental duplicate exports.

The section name is generated from the meeting title/date and sanitized for
OneNote constraints. This keeps exports predictable without requiring a section
picker.

The page header lists the date, duration, reviewed attendees and project tags.
Its labels follow the language of the saved notes: German notes get German
labels ("Datum", "Dauer", "Teilnehmende", "Projekt-Tags"), every other
language English. Dates keep the `YYYY-MM-DD HH:MM` form. The label language
does not count as a content change for duplicate protection.

## Why Section Listing Is Avoided

Graph can return:

```text
access_denied 10008:
One or more of the document libraries ... contains more than 5,000 OneNote items
```

That limit applies to the backing document library scan. A notebook with only a
few visible sections can still fail if the library contains too many OneNote
items overall. Filtering or `$expand=sections` does not reliably bypass the
scan.

Reliable operations:

- create a section in a known notebook
- create pages in a known section
- reuse a previously known section ID

Unreliable on over-limit libraries:

- list all sections for a notebook
- require section listing before export

## Graph Shape

Notebook discovery/creation and section/page creation use Microsoft Graph under
the signed-in user's delegated permissions.

Representative page create call:

```http
POST https://graph.microsoft.com/v1.0/me/onenote/sections/{section-id}/pages
Content-Type: application/xhtml+xml
Authorization: Bearer <access-token>
```

The payload is editable XHTML, not an image snapshot. That keeps exported notes
usable in OneNote.

## Page Content

The notes page should include:

- meeting title
- created/exported metadata
- invited-attendee checklist when available
- summary
- decisions
- action items
- transcript pages or transcript chunks when needed

OneNote HTML constraints:

- UTF-8 encoded XHTML
- supported semantic HTML only
- no JavaScript/forms
- no private local file paths unless explicitly intended
- transcript split across pages when payload size requires it

## Idempotency

OneNote page creation is not naturally idempotent. ClawScribe saves an attempt
before each page create and checkpoints the result immediately afterwards.
Matching re-exports skip confirmed pages; unavailable or invalid local history
blocks export instead of disabling duplicate protection.

The section ID is saved before ClawScribe submits any pages. **Resume export**
uses that ID, skips pages already created, and requires the same export content.
**Update exported page** checks that the saved page belongs to the saved section.
It replaces a single, nested ClawScribe content block for this meeting when Graph
returns its generated element ID. Legacy pages and layouts without that block get
a separate revision in the same section. An unconfirmed in-place update can only
be retried on the verified block or resolved against the revision it attempted.
For a section or page with an unknown outcome, inspect OneNote and use **Resolve
outcome** in **Export history**. See
[export history and recovery](microsoft-graph.md#export-history-and-recovery).

The ledger stores:

- destination IDs
- page IDs / URLs
- section and page titles
- sanitized error codes
- dedupe keys
- timestamps

This history is included in portable backups. Keep it private along with the
meeting notes.

## Error Handling

- `401`: token expired or invalid; prompt reconnect.
- `403`: consent missing, tenant blocked, or access denied.
- `404`: notebook/section/page destination no longer visible.
- `413`: split pages or export summary-only.
- `429`: respect `Retry-After` and avoid duplicate page creation.
- `507`: target section is full; create/use another section.
- `10008`: do not retry section listing; use create-new/saved-ID flow.

Graph failures must leave local meeting artifacts intact.

## Review Rules

- Do not reintroduce required section listing.
- Do not silently export without user action.
- Do not log tokens or full auth callback URLs.
- Keep Microsoft auth independent from summary-provider auth.
- Keep notebook creation optional; exporting to an existing notebook must remain
  the normal path.
