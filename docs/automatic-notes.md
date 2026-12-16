# Automatic notes

ClawScribe can generate notes in the background after a recording is saved.
Enable **Summarize automatically** in **Settings → Summary**. Built-in AI and
Ollama on this PC can use the local preference. Older local preferences are
carried over once when the app first loads the setting.

Remote Ollama, OpenAI, OpenAI-compatible endpoints, OpenRouter, Claude,
and Groq require you to review the provider, model, and destination before
ClawScribe sends transcript text and notes context. The review identifies
unencrypted HTTP connections. Changes to the selected destination, model, or
provider require another review. Earlier external approvals must be renewed before
automatic notes can include the local meeting date and weekday, duration when
known, and title when permitted. Built-in AI and loopback Ollama keep their local
preferences.

Codex and Claude Code can run automatic notes after you approve the signed-in
account once. The review shows the account that the provider's own runtime
reports: for Codex the e-mail address and plan type from `account/read`, for
Claude Code the e-mail address and organization from `auth status --json`.
ClawScribe stores a hash of that identity with the approval and a short label
for Settings. Neither is written to the log, and the account check sends no
meeting text.

Before every automatic request ClawScribe reads the account again. A different
account, a change of Codex plan type, a signed-out provider, or an account that
the runtime does not identify stops the request before any meeting text is
sent, and the meeting shows why, for example "Automatic notes are paused: Codex
is now signed in to a different account than the one you approved." Review the
provider in Settings to approve the new account. Codex re-reads the account in
the same app-server session that receives the transcript. Claude Code reads it
with a separate `auth status` process immediately before each generation, so
a sign-in change in the moment between the two processes is not detected. A
Codex API-key sign-in reports no account identity, so automatic notes stay off
for it. Antigravity's usage check confirms sign-in without identifying the
Google account, so automatic notes stay unavailable for Antigravity. Manual
generation from a saved meeting is unchanged for all three.

A meeting set to **Keep on this PC** never sends automatic notes to an external
destination. With Built-in AI or Ollama on this PC its notes are generated as
usual; otherwise the meeting shows "Kept on this PC: no notes were requested
from" the provider. See [Keep on this PC](local-library.md#keep-on-this-pc).

During setup, downloading the Built-in AI notes model prepares manual notes.
Turn on **Generate notes automatically after transcription** to enable background
notes on that PC. You can stop model setup and use **Summary** settings later.

In the audio import dialog, **Generate a summary after transcription** applies
only to that import and uses the destination shown in the dialog. An approved
automatic notes setting selects the option by default. You can clear it for
the file or select it even when automatic notes are off. ClawScribe captures
the selected provider and destination when you begin the import. If an older
import approval no longer covers the external request, transcription can still
finish. Open the saved meeting to generate its summary manually.

Open the saved meeting to check progress or see why automatic notes were skipped.
Capture gaps stay visible in the meeting. Notes can cover the available speech
when the saved transcript is usable. A failed audio save or incomplete
transcription pauses automatic notes until repair. You can also review the
transcript and select **Generate summary** in the meeting.

After you transcribe a recorded meeting, including an audio-only recording,
ClawScribe checks the automatic setting and destination approval again. If the
recording-folder update fails, the transcript is saved in the library. Choose
**Retry file update** to finish publication. ClawScribe keeps existing notes.
If ClawScribe closes just after saving the recording files, the same profile
checks the transcript and current destination approval at the next startup.
When you restore a meeting from Trash, ClawScribe also checks its pending
retranscription notes and tries to resume eligible automatic notes for that
meeting. Meeting backups exclude the pending retranscription check.

ClawScribe can retry an interrupted background job once on startup when
automatic notes are still enabled and the same destination is approved. A
recording or transcription can pause automatic Built-in AI notes. They resume
when local inference is available, including after restarting ClawScribe when
the original approval is still valid. **Stop** cancels the current job, including
a paused job. If approval changes, or you restore a meeting with paused notes
from a backup, open the meeting and select **Retry summary** to generate notes
manually.

Summary generation uses a snapshot of the saved transcript. The prompt includes
the displayed local meeting date and weekday, measured duration when available,
and the title allowed by calendar privacy rules. Review the date on an import
before generating notes that depend on relative dates such as “next Tuesday.”
Correcting or replacing a passage during generation prevents publication of an
outdated result. The saved summary remains readable while its replacement runs.
If a provider fails after generating some excerpts, the meeting shows the
available partial notes while they still match the saved transcript.

ClawScribe budgets the request using documented limits for recognized direct API
models, the configured limit for compatible endpoints, or a bounded fallback.
When a provider reports a context or output limit, supported paths try once
with smaller excerpts and a concise final prompt. The saved result shows the
number of excerpts condensed, reduction passes, and any limit retry.

Providers that return structured notes (OpenAI, compatible endpoints and
Codex) write the report directly in the notes language. They are asked to write
the section headings and fillers such as "None noted." in that language too,
keep the template's section order, and give due dates as `YYYY-MM-DD`. Whether
a model follows that has not been measured. If such a provider returns no
report text, ClawScribe builds one from the structured fields with German
headings when the content is German and English otherwise.

Providers that translate from an English draft preserve each citation's tag
and order. If translation fails, ClawScribe saves the English notes. Select
**Retry translation** to reuse the draft with the same notes settings and
transcript. Editing the notes clears the draft. If the transcript or generation
settings changed, generate notes again.

The summary shows its recorded model and template. Editing the notes preserves
that information. **Transcript changed since generation** means a saved passage,
speaker label, or timestamp has changed since the displayed notes were generated.
Regenerating the notes updates their revision. Older notes may lack revision or
model information. **Follow-up email** shows the draft when the provider included
one in its original response.
