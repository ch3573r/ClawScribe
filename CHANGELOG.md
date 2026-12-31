# Changelog

## 0.75.0-preview.2

- Open Settings → About → Provider updates to update or repair ClawScribe’s copies of Codex, Claude Code and Antigravity. See which copy is active and which tools still need attention, even after starting in the tray or skipping a release.
- Start sign-in for managed Claude Code and Antigravity from Summary settings. Antigravity distinguishes sign-in problems from connection errors, usage limits and inconclusive checks.
- Backups keep extracted text and citations when reference files are missing. Review affected meetings in the backup report. An older complete backup can restore the missing files, even for meetings already in your library.
- ClawScribe warns about failed or incomplete scheduled backups. It reserves a slot for a backup with all reference files when possible. Excluding audio takes priority after three new audio-free backups. Earlier builds cannot restore backups that omit missing reference files.
- To update from preview.1, enable **Include prereleases** in About. Both previews show 0.75.0 in Windows. Use the in-app updater or the NSIS setup installer. Stable stays on 0.73.1.
- Live provider sign-in and physical audio capture were not tested for this preview. See the [preview notes](https://github.com/ch3573r/ClawScribe/blob/v0.75.0-preview.2/docs/releases/0.75.0-preview.2.md).

## 0.75.0-preview.1

- Select Codex, Claude Code or Antigravity in Summary settings to check for a compatible CLI. If needed, choose Install to download a verified copy for ClawScribe. Your system PATH stays unchanged.
- Codex is no longer bundled. Check its setup after upgrading if you use it for automatic notes. ClawScribe keeps its separate Codex profile.
- About shows full preview numbers. This build can discover a later `preview.2` and the final stable release even when Windows reports `0.75.0` for all three. The updater also recognizes the planned move to Rismondo-Net.
- Windows GPU installers are built on standard GitHub-hosted runners and include dependency notices and the source for the bundled audio encoder.
- Stable stays on 0.73.1. Live provider sign-in, real-device recording and an installed upgrade between previews with the same Windows version remain untested. See the [preview notes](docs/releases/0.75.0-preview.1.md).

## 0.74.0-preview.1

- Custom vocabulary: Parakeet and Nemotron use the list while transcribing. Approved cloud uploads send it too: Azure Speech receives the whole list, Hosted Whisper the first terms. Uploads approved earlier must be approved again.
- Faster meeting search on large libraries, and meetings open with less to load.
- A failed refresh keeps the transcript, search results, calendar events and open actions on screen. A sidebar rename reaches the open meeting.
- Windows GPU prerelease for manual evaluation. Stable updates remain on 0.73.1. Runtime/updater version: 0.74.0. Not checked in a running installed app. See the [preview notes](docs/releases/0.74.0-preview.1.md).

## 0.73.1

- Stopping during startup closes capture and prevents call detection from automatically restarting the recording. Quit waits for finalization.
- Interrupted recording recovery compares the draft and folder transcripts. If they disagree, save a draft copy before recovering the folder version.
- Restoring a transcript revision also restores its completeness warning. Saving recovered notes keeps summary history without carrying over stale sources.
- Changing the selected Codex or Claude Code destination requires fresh approval for automatic notes. See the [release notes](docs/releases/0.73.1.md).

## 0.73.0-preview.1

- Recording: Stop frees the recorder before the audio is encoded and the meeting page shows that the audio is still being saved; audio is no longer lost when system playback resumes after silence; the recording follows a change of the Windows default output device; a failed live segment is tried once more; Stop says how much audio is missing.
- Privacy: new per-meeting switch Keep on this PC, which stops notes providers outside this PC, exports, webhooks, the local assistant and question routes for that meeting; automatic notes with Codex or Claude Code run after the reported account was approved once; interface fonts are bundled.
- Library: transcripts can be corrected during a recording; a failed start names the cause and can restore the copy made before the update; search finds umlaut names and German spellings; Open actions lists suggested actions with Accept and Dismiss, and tasks exported to Microsoft 365 are locked in the app.
- Meeting page, actions dialog and primary buttons reworked for contrast and layout. New capture smoke for real devices.
- Windows GPU prerelease for manual evaluation. Stable updates remain on 0.71.0. Runtime/updater version: 0.73.0. Not checked in a running installed app. See the [preview notes](docs/releases/0.73.0-preview.1.md).

## 0.72.1-preview.1

- A built-in summary template that was saved without a change no longer hides later improvements to that template. Earlier versions wrote such copies, which kept the old bullet wording, so 0.72.0-preview.1 showed no action item table for them.
- Saving a built-in template unchanged stores no copy. A template you really edited is kept as it is; use Reset template to get the new wording.
- The formatting example in the template editor is a multi-line field.
- Windows GPU prerelease for manual evaluation. Stable updates remain on 0.71.0. Runtime/updater version: 0.72.1. See the [preview notes](docs/releases/0.72.1-preview.1.md).

## 0.72.0-preview.1

- Action items are a Task, Owner, Due table again in the ten bundled templates with an action section; an unknown owner or date is an empty cell, and only tasks that remain after the meeting are listed. Existing summaries keep their bullets until regenerated.
- Fixes from a review of the whole codebase: the last audio chunk of a recording is no longer lost, a legacy database import cannot overwrite itself, an expired Microsoft sign-in cannot expire a newer one, and Ollama downloads report late errors.
- Less work while recording and on long meetings: Home no longer re-renders per live segment, the speaker timeline merges bars, voice detection and Parakeet decoding copy less.
- Withheld meeting titles are hidden from chat history in any letter case; Graph `Retry-After` waits are bounded; summary shortcuts stay inside the summary.
- Windows GPU prerelease for manual evaluation. Stable updates remain on 0.71.0. Runtime/updater version: 0.72.0. See the [preview notes](docs/releases/0.72.0-preview.1.md).

## 0.71.0

- Mark as task: tell the summary model that a transcript passage contains a task, in saved meetings (drafted with your summary model, edited and saved as an action linked to the passage) and live while recording (instant mark with Undo).
- Automatic drafts only use a verified local model; remote providers need an explicit "Draft with ..." click. Manual entry works without a model.
- Summaries list marked passages as action items without offering them again as suggestions; Review actions shows task details.
- Ten bundled summary templates reworked: one task line format with ISO due dates, "None noted." for empty sections, source citations, no tables or unknowable metadata; daily standup rebuilt, interview gains Next steps.
- Stable Windows GPU release; moves the stable channel from 0.67.0 and includes the 0.68.0 to 0.70.0 previews. Published without real-device acceptance. See the [release notes](docs/releases/0.71.0.md).

## 0.70.0-preview.1

- Antigravity (Gemini) summary and chat provider on Windows, through your own `agy` CLI and Google sign-in; each run is locked down and isolated from your Antigravity history.
- Speaker attribution: a breath or short noise on your microphone no longer labels a participant's sentence as "Me".
- Call detection prompt redesigned as a compact card; the prompt and floating recording controls use your interface font.
- The sidebar's Next up card no longer overflows the sidebar. Release builds reuse the passing native tests of the same commit.
- Windows GPU prerelease for manual evaluation. Stable updates remain on 0.67.0. Runtime/updater version: 0.70.0. See the [preview notes](docs/releases/0.70.0-preview.1.md).

## 0.69.0-preview.1

- Recording: Stop reports when nothing was recording and saves during a stalled device reconnect; capture processing runs off the audio thread with one shared clock, drift correction without clicks and silence for gaps; crashes leave a short log report.
- Import and Enhance: no stuck dialog, background jobs survive navigation, cloud uploads need destination approval, fallback uses your local engine, Hosted Whisper handles long meetings.
- Library: 30-day Trash, Archive search with Load more, passphrase-encrypted backups, optional missing-audio repair on restore, SRT and WebVTT export.
- Opt-in local speaker profiles, close-to-tray setting, launch at Windows sign-in.
- Security: per-file asset access, sanitized Microsoft sign-in errors, legacy token cleanup, bundled FFmpeg only, 18 unused commands removed.
- Windows GPU prerelease for manual evaluation. Stable updates remain on 0.67.0. Runtime/updater version: 0.69.0. See the [preview notes](docs/releases/0.69.0-preview.1.md).

## 0.68.2-preview.1

- Codex and OpenAI-compatible summaries list every explicit commitment as an action, including short first-person ones, name the speaker as owner only when the transcript identifies them, and keep each action's source tag so it links to its transcript passage.
- Faster release and development builds: parallel release code generation, no unused library outputs, no duplicate frontend build, and smaller dependency debug info.
- Windows GPU prerelease for manual evaluation. Stable updates remain on 0.67.0. Runtime/updater version: 0.68.2. Real-hardware testing listed for 0.68.1-preview.1 is still pending. See the [preview notes](docs/releases/0.68.2-preview.1.md).

## 0.68.1-preview.1

- The GPU build starts on PCs without a Vulkan runtime; Whisper checks Vulkan in a separate process first. Parakeet uses DirectML automatically after a safe startup check and falls back to CPU.
- Automatic notes pause and resume across exit instead of failing; the built-in AI helper is tied to ClawScribe's lifetime and restarts once after an idle exit.
- Faster recording and playback, a signal check, simpler onboarding, Google Meet join and record, and command-line pause, resume and bookmark.
- Meeting review gains citations, bookmarks, focused-pane Find and regeneration; speaker labelling, playback, meeting memory, chat, Live Assistance and follow-up emails are improved.
- Command palette, Settings search, Archive bulk actions, unified export metadata, Word formatting, five new summary templates, and upgraded recurring series, iCalendar relinking and local MCP server.
- Windows GPU prerelease for manual evaluation. Stable updates remain on 0.67.0. Runtime/updater version: 0.68.1. Real-hardware capture, no-Vulkan start, mixed-DPI and live Microsoft 365 testing are pending. See the [preview notes](docs/releases/0.68.1-preview.1.md).

## 0.68.0-preview.1

- Replace MAI-Transcribe with standard Azure Speech for optional import and Enhance transcription. Requests no longer enable enhanced mode or select a MAI model, allowing standard Speech resources such as Germany West Central to work.
- Keep saved Azure endpoints, regions, cloud opt-ins, and protected API keys. Existing MAI model settings resolve to standard Azure Speech automatically.
- Preserve Azure word timestamps when supplied, map language hints such as German to full locale codes, and keep approximate timing for combined-only responses.
- Remove the unsupported English translation option for Azure Speech. Use local Whisper when translating speech to English.
- Windows GPU prerelease for manual evaluation. Stable updates remain on 0.67.0; enable **Include prereleases** to discover this preview. Runtime/updater version: 0.68.0.
- Real dual-source capture, installed upgrade, real-speech Azure provider testing, and long-meeting acceptance have not been completed on this build. See the [preview notes](docs/releases/0.68.0-preview.1.md).

## 0.67.0

- Export a saved meeting as a Markdown file from **Export → Markdown (.md)**, with the summary, the edited transcript or both. It works offline.
- **Conversation** shows talk time, speaking pace, questions and your longest uninterrupted stretch during a recording. Everything is computed on this PC. The split between you and others needs **Label lines as Me or Participants**. Hide the readout under **Settings → Recording**.
- Send a finished meeting to your own automation with an optional webhook under **Settings → Webhook**. It is off by default, sends the summary and action items unless you also turn on the transcript, and can sign each request. See the [webhook guide](docs/integrations/webhook.md).
- The OpenClaw meeting handoff and the OpenClaw managed auth summary provider are removed. Use the webhook to send meetings to your own automation. If OpenClaw was your summary provider, choose another under **Settings → Summary**; automatic notes wait until you do.
- Notes generated on this PC show a reminder to check tasks, owners and dates against the transcript.
- Floating controls are a compact bar that closes when the recording has saved. A recording without live text no longer leaves the window open. A recording that needs review keeps it, with **Open ClawScribe** and **Dismiss**.
- The installers now include the Microsoft Visual C++ runtime. Earlier versions did not start on a Windows installation without it.
- See the [release notes](docs/releases/0.67.0.md) for upgrade steps and remaining validation.

## 0.66.1 preview

- Scrolling back in a live transcript holds your place. Return to the bottom or use **Jump to live transcript** to resume following. The Listening indicator has room above the recording controls.
- Saved citations keep the target passage visible as audio loads. Closing the source preview returns keyboard focus to the control that opened it.
- See the [Windows preview notes](docs/releases/0.66.1.md) for recording and local notes limitations.

## 0.66.0

- Recover interrupted transcripts when recording storage is offline. Recordings retain their identity through device reconnection, and saved meetings report audio gaps.
- Queue audio imports and schedule portable backups. Restore templates, reviewed series notes and eligible saved live answers with their meetings.
- Find and play matching transcript passages, review open actions across meetings and retry partial exports at their original destination.
- Keep saved notes during regeneration, retry a failed translation from the English draft and review expanded automatic-note sharing before it resumes.
- [Windows release notes](docs/releases/0.66.0.md).

## 0.65.1

- Floating controls open automatically when recording starts. Turn this off under **Settings → Recording → Capture**, or close the window for a single recording.
- Customize the ten saved-meeting player shortcuts under **Settings → Shortcuts**. The player help shows the saved keys. Playback shortcuts and global recording shortcuts reset independently.
- The stable Windows update includes **Join and record**, unified search, one-question review of selected personal notes, and the recording fixes in the 0.65.0 candidate.
- [Windows release notes](docs/releases/0.65.1.md).

## 0.65.0 (unpublished candidate)

- Choose **Join and record** from an upcoming Teams invitation. A saved calendar choice now expires five minutes after the event ends.
- Open floating controls during a recording to check both audio levels, add a timestamped note or bookmark, and stop recording.
- Search titles, transcripts, summaries, notes and bookmarks together. **Ask about these results** scopes a question to the matching meetings. Personal excerpts require a preview of the selected text and destination for each question.
- A capture gap remains visible while automatic notes can use a complete saved transcript. A successful retranscription can start approved notes, including after an audio-only recording.
- Recorded meetings use their capture start date through Stop and recovery. Local MCP meeting search finds mixed-case Unicode text, including German umlauts, across result pages.
- [Windows release notes](docs/releases/0.65.0.md).

## 0.64.1

- Windows recording uses the selected microphone and output. Stop shows save progress, and a new start request can wait for the previous save. Concurrent capture warnings stay visible.
- Summary references survive speaker naming. Chat citations and local search continue to resolve unchanged passages after edits elsewhere. Questions across a large library use bounded evidence.
- Editing notes preserves their generation details. Regenerated action suggestions and available follow-up emails are accessible from the saved meeting. Archive rows expose tag and delete controls.
- Browsing speech models keeps the active choice intact. Onboarding reports model progress, file transcription respects cloud opt-in, and hosted providers report rejected keys and catalog failures.
- [Windows preview notes and acceptance coverage](docs/releases/0.64.1.md).

## 0.64.0

- Start in audio-only mode without a model download. Recording Stop saves the meeting, calendar context, and live notes together. Recovery preserves partial audio and capture-gap warnings.
- Search titles and transcript passages from the sidebar or Archive, follow playback across transcript pages, and add timestamped notes. Summary use of those notes is opt-in.
- If a provider fails to answer a question in a saved conversation, you can retry the question.
- Review attendance and recurring-series templates. Automatic notes require approval for the selected external destination. Failed jobs can retain completed excerpts.
- Edit and track follow-up actions offline. Planner, Microsoft To Do, and OneNote exports retain their history across retries and library restores.
- Review Archive warnings, saved-audio sizes, and removal choices. Retranscription keeps the previous revision. Hosted MAI audio preparation streams from disk.
- Windows x64 installers and the opt-in preview updater use version 0.64.0. Real-device capture, installer interaction, and the two-hour comparison remain pending. See the [preview notes](docs/releases/0.64.0.md).

## 0.63.0

- A device reconnect no longer holds the lock that every recording action needs. Stop gives up after 20 seconds with a message when an audio driver does not answer, and a failed Stop is shown. When a reconnect fails for one source, the other keeps recording.
- A recording does not start when less than about 1.6 GB is free where recordings are saved, and a notice appears once when less than about 780 MB is left.
- Home shows real levels for the microphone and the meeting audio during a recording.
- Recovery also lists interrupted recordings found in the recording folders. Settings → General → Storage reopens the list.
- The interface no longer receives stored keys or tokens. A stored key is only sent to the address it was saved for; after changing that address the key has to be entered again.
- Files and folders are used when you chose them in a dialog that the core opened. The recordings folder is chosen with a folder dialog; a folder configured earlier stays in use, including on a network share.
- The Claude Code program must be a local file named claude, outside a project's node_modules folder. The Codex profile folder is chosen with a folder dialog.
- GPU use, the separate transcription process, cloud transcription, source labels and the transcription language are stored by the core and loaded before anything can record.
- A database that cannot be opened is reported in a dialog. A background summary shows as running on its meeting. A failed meeting list load shows an error with Retry.
- 65 unused commands and 27 unused interface files were removed.
- The Windows GPU installers and updater use version 0.63.0. Enable Include prereleases for this preview. Stable remains 0.5.58.
- Checked with automated tests, not in an installed build, with real audio devices or with real keys.

## 0.62.0

- A manually started recording now uses the title and the microphone and system-audio devices you chose. Before, they were dropped and the defaults were used.
- Starting a recording stops a running retranscription, import, speaker detection or PC test instead of failing. The previous transcript and speaker labels are kept. Speaker detection on long audio may need a second attempt.
- Stop in the sidebar works from every page. After a stop the app opens the new meeting only if Home is open; the automatic summary starts either way.
- Quit in the tray menu during a recording stops it and saves the meeting first, waiting up to two minutes. A capture failure is shown in a notice, and a capture failure while the speech model loads cancels the start.
- The random bars on Home during a recording are replaced by a still recording mark, and one elapsed-time clock is shown instead of two.
- Notices follow the light or dark theme and appear at the bottom right.
- Settings → Transcription has a language setting for Whisper and Nemotron. Parakeet and hosted transcription detect the language themselves.
- Translated summaries keep English working terms such as rollout or review. Not measured on real meetings.
- Settings → Appearance adds Inter, Geist and Source Serif 4, a separate transcript and summary font, any installed font by name, and a text size setting.
- The Windows GPU installers and updater use version 0.62.0. Enable Include prereleases for this preview. Stable remains 0.5.58.
- Checked with automated tests and page renders, not in an installed build with a real recording.

## 0.61.1

- With live transcription, audio capture starts while the speech model loads. Loading took 2 to 5 seconds on a test PC, and speech during that time was neither recorded nor transcribed. If the model cannot be loaded, the start is cancelled and the seconds captured so far are deleted.
- Parakeet dropped speech from quiet audio. Quiet segments are raised to a normal level before they are transcribed. Audio at a normal level is not changed.
- Known issue: with the Lightning model, a very short first speech segment can still come back empty in retranscription. The cause is not established.
- The Windows GPU installers and updater use version 0.61.1. Enable Include prereleases for this preview. Stable remains 0.5.58.
- Both changes were checked against recordings on a development PC, not in an installed build.

## 0.61.0

- Settings is reorganised into one page per topic. Add-ons is split into Microsoft 365, Calendars, Confluence and Assistant access, and the Beta switches moved to Transcription. Links to the old pages open the new ones.
- A Privacy page lists what stays on this PC and what leaves it, derived from the current settings, including OpenClaw handoff. Unreadable settings are shown as such.
- Call detection moved to Recording, next to a live microphone level. It recognises Teams calls whose controls are labelled Leave and Mute mic or Unmute mic.
- Parakeet models are shown in a table. Test this PC keeps its result for the model it measured.
- Summary settings and shortcuts apply as you change them. Choosing another summary provider only previews it until you choose Use. Live assistance moved to Summary.
- The sidebar shows the next timed calendar event and groups meetings by date. Diagnostics lists health with problems first.
- Calendar files and subscriptions can be up to 16 MiB. Descriptions, comments and attachments are dropped before a calendar is stored or shown.
- The Windows GPU installers and updater use version 0.61.0. Version numbers continue from 0.61.0. Enable Include prereleases for this preview. Stable remains 0.5.58.
- Every settings page in the installed app, call detection in a real Teams call, real calendar subscriptions, the signal check with real devices and updating an existing installation still need real-device acceptance.

## 0.5.60

- Import local iCalendar files or subscribe to a read-only HTTPS or webcal feed. Upcoming meetings combines these events with Microsoft meetings. Choose an event to prefill the next recording title and review the invitees. iCalendar works while signed out of Microsoft.
- Windows call detection supports Teams, Zoom, Webex and Google Meet. Optional automatic stop applies to the recording started for the detected call.
- With source attribution enabled, supported multilingual transcription models track microphone and system-audio languages separately. Test this PC measures an installed model on German and English speech samples.
- Enable local assistant access to let an MCP client search and read saved meeting information. Live assistance stays hidden when live transcript sharing is off.
- The Windows GPU installers and updater use version 0.5.60. Enable Include prereleases for this preview. Stable remains 0.5.58.
- Installed upgrade and update discovery, real calendar subscriptions, dual-source recording and playback, call start and stop on target devices, and two-hour meeting performance still need real-device acceptance.

## 0.5.59

- Speaker detection defaults to the NeMo TitaNet small voice model with a grouping threshold of 1.15, and fallback models are ordered by measured accuracy. On seven four-person AMI meetings the mean error in Auto fell from 54% to 23% and the detected speaker count from 10–114 to 3–9. Add an accuracy evaluation harness; evaluation audio, models and results stay outside the repository.
- Detect speakers is available without the Beta source attribution setting, and speaker labels show whenever a meeting has them.
- Rework speaker relabeling into "Who said this?" on a transcript row and rename or merge from the timeline. Names match existing speakers regardless of case; chips and lanes share one colour per speaker.
- Summary citations resolve to passages of at most 10 seconds (previously 45).
- The standard meeting template lists action items as bullets with owner and due date, which Planner and To Do export can read, and adds an Open questions section. Empty sections read "None noted." without a placeholder table.
- The playback strip and the active transcript row follow the accent colour. Chat and live assistance show a friendly model name with the full identifier in a tooltip.
- Semantic search model details open on click.
- Advance installer/runtime/updater version to 0.5.59 for a Windows GPU preview. Stage a draft, verify assets, then publish as a prerelease with latest=false. Stable remains 0.5.58.
- Nothing in this release has been run on an installed build. Speaker detection was measured on one English corpus only; German and two-person calls are not measured. Installed acceptance remains pending along with the checks carried over from 0.5.58.

## 0.5.58

- Rework meeting details. The title, date, segment count and tags sit in a header across the page; the playback strip shows the transcript segments and keeps speaker lanes when speaker labels (beta) are on; the transcript and summary toolbars are one row each with menus for the less common actions; segment editing is a pencil button on hover and focus; the Bookmarks row shows only when the meeting has bookmarks.
- Render the summary on the pane surface with section labels on their own line, theme-coloured links and mono timestamps. Context for the summary moved under the summary. Chat opens from a button there and docks beside the summary in windows 1280 px and wider.
- Simplify the Meetings list (one link per meeting with date and tags, one count, empty states with actions) and give Meeting memory a Choose meetings prompt.
- Add-ons: one Microsoft 365 card, a Change folder dialog for OneDrive, no status pills for normal states, and no endless retry after a failed OneDrive folder load. Microsoft product and Confluence icons use their product colours.
- Add Claude Code as an optional summary and meeting chat provider. It uses the Claude Code you installed and signed in to; ClawScribe does not bundle it, sign in for you or read its credentials. See `docs/auth/claude-code.md`.
- Replace browser alert and confirm dialogs with app notifications and dialogs. Make error text readable in the dark theme (1.89:1 to 8.87:1), use 2 px focus rings that reach 3:1 with every accent, and stop decorative animation under reduced motion.
- Advance installer/runtime/updater version to 0.5.58. Published on 2026-11-15 as the stable release (the first since 0.5.48) after the draft's assets were verified.
- Nothing in this release has been run on an installed build. The interface changes were checked in a browser against a mocked backend in the dark theme only, and a Claude Code summary has not been run end to end. It was published to stable without installed acceptance; those checks and the ones carried over from 0.5.57 and 0.5.56 remain open. See `docs/releases/0.5.58.md`.

## 0.5.57

- Improve live Parakeet transcription. Cut uninterrupted speech at a pause, allow live segments of up to 12 seconds (was 6, so text for nonstop speech can appear up to 12 seconds late), retry an audible segment that returns no text, and take speaker labels (beta) from each segment's own time range. Measured on two synthetic clips only: word errors 6 to 2 in English and 6 to 5 in German; not yet checked on real meetings.
- Add a custom vocabulary under transcription in Settings. Transcript words close to a listed entry are replaced by its spelling in live recording, import and retranscription. Entries of up to 4 characters match exactly only, possessive and plural endings are kept, and entries with umlauts work. It applies to new transcripts and retranscription.
- Add Run transcription in a separate process (beta, off by default). Parakeet runs in a child process that the app restarts, retrying the segment, if the speech model crashes or stops responding; after a GPU failure the rest of the session uses the CPU and the settings page says so. Parakeet only; Whisper and Nemotron are unchanged.
- Add Parakeet Ultra to the model catalog, a fine-tune of Parakeet v3 for 25 languages, as 8-bit and 16-bit downloads. Published German and English word error rates measured by others are 4.58 % and 4.26 % against 5.24 % and 4.83 % for Parakeet v3. The default model is unchanged and we have not run it yet.
- Launching the app again with --toggle-recording, --start-recording or --stop-recording controls the running instance.
- Update the bundled Codex app-server from 0.159.2 to 0.169.0. Build releases with link-time optimisation and stripped symbols.
- Advance installer/runtime/updater version to 0.5.57 for a Windows GPU preview. Stage a draft, verify assets, then publish as a prerelease with latest=false. Stable remains 0.5.48.
- Installed acceptance with real meeting audio remains pending: live Parakeet, custom vocabulary and the beta switch in light and dark themes, a recording with the separate process on (including GPU), Parakeet Ultra download and transcription, a Codex sign-in with one summary and one meeting chat, and the command-line flags, along with the 0.5.56 chat popup, focus and portal checks and exact-build recording, upgrade/update and two-hour live-assistance acceptance. See `docs/releases/0.5.57.md`.

## 0.5.56

- Keep the compact meeting chat conversation first. A slim Context control opens the meeting scope (a searchable, height-limited picker with project filters behind Filters) and the reference files with Add file; a paperclip beside the question field attaches a file with the existing local extraction, and selected files show as removable chips above it. Search mode moved to More options, and the empty chat offers three suggested questions that only fill the field. The Meeting memory page is unchanged.
- Stop a reference action that finishes after a scope change from cancelling an unrelated answer.
- Delete reference documents, including extracted text and original files, when their last meeting is deleted or detached, and keep unattached references out of portable backups. Startup removes orphaned references left by 0.5.53-0.5.55 when recording and imports are idle.
- Give each live transcript sharing switch its own label association when Home and Settings are open together.
- Advance installer/runtime/updater version to 0.5.56 for a Windows GPU preview. Stage a draft, verify assets, then publish as a prerelease with latest=false. Stable remains 0.5.48.
- Installed chat popup, light/dark/accent, focus and portal checks remain pending, along with exact-build recording, upgrade/update and two-hour live-assistance acceptance. See `docs/releases/0.5.56.md`.

## 0.5.55

- Add Attach file directly beside the Sources controls in Meeting memory. Use one explicitly selected eligible meeting as the destination; otherwise show a searchable meeting picker that respects project/date filters. Include the destination in the source selection after attachment without automatically selecting document excerpts or enabling sharing.
- Restore compact, non-modal meeting chat in the corner with collapsed question-scope controls, a fixed composer and one history scrollbar. Reuse unchanged Markdown/citation history while typing instead of rebuilding it on each keystroke; installed typing latency remains unmeasured.
- Clarify reference consent as Use selected references for answers and identify the configured provider separately. Files are extracted locally; reference sharing remains off by default per conversation and is available with the selected answer provider, not only Codex.
- Advance installer/runtime/updater version to 0.5.55 for a Windows GPU preview. Stage a draft, verify assets, then publish as a prerelease with latest=false. Stable remains 0.5.48.
- Installed light/dark/accent, focus/portal/citation, attachment cancellation and typing checks remain pending, along with exact-build recording, upgrade/update and two-hour live-assistance acceptance. Existing live-assistance limitations remain; see `docs/releases/0.5.55.md`.

## 0.5.54

- Add manual live assistance during recording: ask a question, summarize so far or list open questions using the latest ten minutes of finalized speech and explicitly selected saved references. Show the configured provider, latest finalized time, transcription lag and cited evidence.
- Add remembered live transcript sharing, off by default, independent of reference-document sharing for each recording. Keep one active request with a 30-second deadline; Cancel and first Stop invalidate requests without waiting on the provider. Live messages remain in memory and clear on Stop.
- Bind recording and assistance state to an ordered native producer identity. Reject delayed events and replies from earlier recordings, recover failed status checks through Retry status, and preserve Pause/Resume state during recovery. Report oversized answers without deleting prior messages.
- Keep audio-only and Built-in AI unavailable for live assistance during capture, with saved-meeting alternatives. Do not introduce automatic provider requests or another capture pipeline.
- Disclose a bounded overlap of at most two recording-context metadata reads and a sharing-control label-association issue when Home and Settings are rendered together. Installed provider/UI/citation, exact-build recording/update and comparable two-hour performance acceptance remain pending. See `docs/releases/0.5.54.md`.
- Advance installer/runtime/updater version to 0.5.54 for a Windows GPU preview. Stage a draft, verify assets, then publish as a prerelease with latest=false. Stable remains 0.5.48.

## 0.5.53

- Add locally parsed PDF, DOCX, text and Markdown reference attachments. Extraction uses a short-lived, cancelable Windows child with bounded input/text/decompression, a 512 MiB process-memory limit and real page/paragraph anchors. Scanned/encrypted PDFs and malformed inputs fail visibly; OCR is not included.
- Include explicitly selected documents in keyword and optional semantic meeting-memory retrieval. Distinguish written reference material from spoken evidence in prompts and citation previews. External answers require owner-specific reference sharing, off by default; revocation cancels active document-context requests.
- Extend portable archives to version 2 with original reference files and canonical blocks. Preserve version-1 restore and existing citations; validate hashes and paths, remap collisions and roll back failed publication. Derived indexes, model files and sharing permissions are excluded.
- Align Settings microphone tests with Windows recording fallback and show the actual opened endpoint. Clear a stale system-audio silence warning once system audio arrives without hiding other recording warnings.
- Advance installer/runtime/updater version to 0.5.53 for a Windows GPU preview. Stage a draft, verify uploaded assets, then publish as a prerelease with latest=false. Stable remains 0.5.48. Live assistance remains planned for Phase 3.
- Installed document/provider/citation/backup, light/dark/focus/narrow-layout, exact-build dual-source capture, upgrade/update and sustained-device acceptance remain pending before stable promotion. Identical file hashes with conflicting canonical extraction must restore into a separate library. See `docs/releases/0.5.53.md`.

## 0.5.52

- Apply shared UI controls, semantic theme colors and sentence-case labels across shared components, Settings, Home and recording, Meeting details, Onboarding, and import/backup screens. Preserve application behavior and layout.
- Add success, warning, error and info color families; replace arbitrary status backgrounds, borders, text and Home status rings. Give Home overlays a named color while preserving their existing opacity.
- Consolidate Tailwind/PostCSS configuration into TypeScript/MJS, preserving application fonts, sidebar/chart colors, accordion animations and autoprefixer. Align component tooling with the canonical config.
- Reduce all 68 UI-conventions baseline entries to zero. Keep meeting-memory search, answers and cited conversations from 0.5.51.
- Advance installer/runtime/updater version to 0.5.52 for a Windows GPU preview. Stage a draft, verify uploaded assets, then publish as a prerelease with latest=false. Stable remains 0.5.48.
- Installed light/dark/accent, focus and narrow-layout review of the changed screens remains pending. Recording, upgrade, retrieval/chat/citation/playback, update discovery and sustained-device acceptance remain pending before stable promotion. See `docs/releases/0.5.52.md`.

## 0.5.51

- Improve cross-meeting answer coverage: include complete selected transcripts when the configured provider's context budget permits, otherwise reserve up to three available matches per selected meeting before filling by rank. A meeting with no matches receives clearly labeled, non-citable saved-summary overview context.
- Raise the shared evidence-map limit to 1024. An additive SQLite migration preserves existing knowledge data, indexes and triggers, and older backups retain their citations.
- Render answer markdown and clickable numbered source chips, with source title/time tooltips and separate question-context chips. Clear accepted questions, restore failed questions, and simplify saved conversations into one menu with friendly model names.
- Make Meeting memory chat full-width with a pinned input and compact shared source/project/date controls. Put transcript search in an optional section and default to semantic plus keyword search when the semantic index is ready.
- Split local search settings into Semantic search and Index cards, show transfer/index progress with shared controls, and offer pause/retry/verify/rebuild actions only where they apply. Enforce shared controls and theme tokens in CI against the existing UI debt baseline.
- Advance installer/runtime/updater version to 0.5.51 for a Windows GPU preview. Stage a draft, verify uploaded assets, then publish as a prerelease with latest=false. Stable remains 0.5.48; enable **Include prereleases** after publication or install manually.
- Installed broad-question coverage across two real meetings, markdown/citation interaction, scrolling, keyboard focus and light/dark layouts at 1000 px remain pending. Recording, upgrade, offline/provider/citation/playback, update-discovery and endurance acceptance also remain pending before stable promotion. See `docs/releases/0.5.51.md`.

## 0.5.50

- Fix Meetings scrolling after the meeting-memory controls extended the page beyond the window. Constrain the page to the content area's height so saved meetings and expanded content remain reachable.
- Open Meetings on the archive, with a separate Meeting memory tab, searchable source picker and selected chips. Start a saved conversation automatically on the first question.
- Fix “Knowledge source changed” when asking about ready meetings whose indexing jobs had already completed. Preserve source revision, generation and deletion checks.
- Show model download bytes, file and integrity stage independently of index progress. Offer healthy-file verification, persistent cancellation and retry feedback, and explain the pinned local E5 ONNX model.
- Retain meeting-memory search, optional local semantic retrieval, saved library chat, and cited transcript/audio navigation from 0.5.49. Knowledge settings and expanded chat inside individual meetings are also included; document attachments and live assistance remain planned.
- Advance the installer/runtime/updater version to 0.5.50 for a Windows GPU preview. Stable remains 0.5.48; enable **Include prereleases** after publication or install manually. Existing 0.5.49 assets remain unchanged. Published NSIS and MSI installers must include Tauri updater signatures; Windows publisher signing is separate.
- Exact-build installed tabs/scrolling, model progress, chat, offline/provider/citation/playback, recording/upgrade/update discovery and endurance acceptance remain pending. Frontend/native checks, installer preflight, independent review and artifact integrity are separate publication gates. See `docs/releases/0.5.50.md`.

## 0.5.49

- Add memory across saved meetings: keyword search without a model download, optional local multilingual E5 semantic retrieval, and explicit selected-meeting/project/date scopes. Local embeddings run on CPU; recording takes priority over background indexing and active transcript reads.
- Add durable library conversations using the configured summary provider, with bounded selected context and request-specific citations. Expanded meeting chat uses a separate library conversation; returning to meeting-only mode restores its existing history. Answers display the actual provider, model and retrieval mode.
- Preview cited sources, reveal the canonical transcript line and seek saved audio. Corrections, deletion and restore label old evidence stale or historical. Short-answer question context is shown separately from literal model citations. Late replies/navigation cannot replace a newer owner or scope; failed playback and recovered status reads are visible.
- Advance installer/runtime/updater version to 0.5.49 for a Windows GPU preview. Stable remains 0.5.48; enable **Include prereleases** after publication or install manually. Draft candidates are excluded. Published NSIS and MSI installers must include Tauri updater signatures; Windows publisher signing is separate.
- Automated feature validation passed frontend typecheck/build and 250 tests, plus native Windows GPU checks, 92 knowledge tests and seven conversation backup tests. The fixed CPU Qwen3.5 4B answer evaluation passed 12 required assertions; the 10,000-meeting retrieval fixture hit 27/30 expected results. These are bounded evidence, not blanket answer quality or installed acceptance. Exact-build offline/provider failure/citation/focus/playback, recording/upgrade/update discovery and endurance checks remain pending. Documents and live assistance remain the follow-up plan. See `docs/releases/0.5.49.md`.

## 0.5.48

- Update the optional Advanced: Codex app-server provider from Codex 0.157.0 to 0.159.2, whose catalog includes GPT-6.1 Sol (`gpt-6.1-sol`). Choose **Check bundled runtime** in Summary settings after upgrading to refresh models. Saved model selections are preserved; model access depends on the signed-in account and workspace.
- Add GPT-6.1 Sol to the OpenAI API fallback model choices. The Codex picker continues to use the live, paginated runtime catalog.
- Windows preflight and installer builds now verify the actual staged Codex executable and its GPT-6.1 Sol catalog using a fresh keyring-only profile, including signed-out account/logout checks. Runtime package and executable hashes, About attribution, and build metadata are synchronized.
- Promote the verified 0.5.48 Windows GPU preview to Stable with its existing installers, signatures, tag, and updater manifest unchanged. Older stable installations can discover 0.5.48; installations already on the preview receive no successive update for the same numeric version. Draft candidates are excluded from updates.
- Automated validation for the runtime update passed 227 frontend tests, 628 native app tests (three exclusions), five helper tests, and the signed-out Codex runtime smoke. The owner confirmed the full installed-build acceptance checklist, including GPT-6.1 summaries/chat, dual-source playback, Stop and a second recording, retained meetings, editing, save recovery, keyboard/scaling/live-follow, factual accuracy, sustained notebook use and update discovery. Updater signatures do not provide Windows publisher signing, and a Vulkan loader remains required. See `docs/releases/0.5.48.md`.

## 0.5.47

- Saved meetings with audio but no transcript now show **No transcript yet** with **Transcribe now** instead of the home screen's welcome text. The dialog says Transcribe and Start Transcription for a first transcript and skips the replace warning; Generate Summary waits until a transcript exists.
- Summaries and Copy transcript work again for meetings with more than 1,000 transcript lines. Transcripts are read in pages, and a failed page stops the action instead of using a partial transcript.
- The playback timeline covers the whole meeting rather than only the transcript lines loaded so far. Every meeting with saved audio gets a playback bar, including audio-only meetings and meetings with speaker attribution turned off.
- Exports: the Timestamps option also removes source times from the summary, and Speaker labels is hidden for summary-only exports. Markdown tables export as real tables to Word and OneDrive DOCX, OneNote, and Confluence. Word export uses a Word icon.
- The Meetings page filters by several project tags at once (match any or all) or shows untagged meetings.
- The sidebar shows each meeting's date instead of "Recent meeting" and can be resized by dragging its edge; the width is remembered. Recording controls and status messages stay centred under the content.
- The recording bar's bookmark control is a round icon button that matches Pause and Stop.
- Advance installer/runtime/updater version to 0.5.47 with Whisper Vulkan and ONNX/sherpa DirectML. The verified draft build was published unchanged to Stable after owner-confirmed real-device acceptance. See `docs/releases/0.5.47.md` for validation and signing caveats.

## 0.5.46

- Codex summaries now enforce the meeting output format; a meeting without a suggested follow-up email no longer fails.
- Project tags can be picked from existing tags or created in a searchable list.
- Transcription settings keep showing a saved Microsoft AI or Cloud Whisper engine and explain that it is used for Import and Enhance, while live recordings transcribe on this device.

- Recover interrupted recordings even without transcripts. The recovery dialog recognizes raw capture audio instead of incorrectly showing "No audio". Keep originals until recovered audio is complete, fall back to WAV if compression fails, preserve capture-gap warnings, and allow retranscription when recording status is damaged.
- Make long-meeting summaries more reliable with provider-aware context and output budgets, bounded reduction, clearer retry and failure states, and support for reasoning models and custom endpoints. Improve source citations and preserve useful partial chat output without duplicate assistant messages; generated notes still require review.
- Save meeting titles and summaries automatically, preserve drafts across navigation, confirm replacement of edited notes, and offer Restore previous summary. Quit waits briefly for pending edits and offers an explicit discard choice if they cannot be saved.
- Restore the previous transcript after retranscription or speaker detection. Preserve correction history when applying speaker labels, block conflicting edits, and keep a successful database save when its file copy needs retry.
- Make speaker detection safer for long recordings with bounded decoding memory, cancellation from the dialog or background toolbar, and a clear wait before recording can start. The current native step may take several minutes to finish after cancellation.
- Verify model downloads against pinned revisions, expected sizes, and SHA-256 hashes before use. Open external links only through validated destinations and supported URL schemes.
- Guard meeting deletion and remove saved transcript recovery copies promptly while retaining unsaved recovery data. Clean abandoned queue folders and bookmarks only when their recordings are no longer recoverable. Store summary context with the meeting so it survives library backup and restore.
- Preserve SQLite WAL data during database transfers and take consistent snapshots before pending migrations. Restored meetings whose recovery files were excluded from the archive now explain that recovery must happen on the original computer.
- Fix the Windows audio-device crash that could follow a short-lived monitoring or enumeration thread. Keep live transcription failure notices to one per recording and display live timestamps in local time.
- Advance installer/runtime/updater version to 0.5.46 with Whisper Vulkan and ONNX/sherpa DirectML. The verified draft build was published unchanged to Stable after real-device acceptance. See `docs/releases/0.5.46.md` for validation and signing caveats.

## 0.5.45

- Preserve recording continuity when live transcription, disk queueing, or device delivery degrades. Keep bounded capture buffers and recoverable raw audio, freeze duration at Stop, and prevent duplicate stop/save operations and duplicate saved meetings.
- Encode final audio once with a duration-scaled deadline, avoiding repeated AAC padding between chunks. Save transcript, metadata, and warning status independently; write stopped metadata before encoding so a crash cannot leave the folder marked as recording.
- Recover readable temporary audio tails. A torn temporary tail records a capture gap without retaining the entire successfully encoded raw spool; unreadable published chunks and failed-save originals remain available. Keep legacy checkpoint recovery while removing the unused checkpoint writer and empty checkpoint folders.
- Allow automatic notes when only capture-gap or recording-file warnings remain. Successful retranscription clears repaired audio/transcription warnings, clears file warnings only after both file rewrites succeed, and preserves permanent capture-gap information. Keep summary status polling active across meeting updates, and surface failed automatic generation.
- Back up libraries containing missing recording folders or unfinished recovery files with explicit incomplete-meeting reports. Skip existing meetings before extracting restore audio, preserve older version-1 archives with missing optional tables, and avoid orphaned restored recordings.
- Use recording offsets for transcript export timestamps, with a legacy timestamp fallback. Unify Word, OneDrive, OneNote, and Confluence export content options; fix local Word dates and native Save As permissions. Stabilize tag loading and bookmark refresh/retry behavior, and dispatch title-bar gestures once.
- Include the project tags, live/saved bookmarks, local Word export, and additive portable backups introduced after stable 0.5.41, plus resumable model downloads, HE-AAC timing fixes, reasoning-tag filtering, and portable Windows CPU build settings.
- Advance installer/runtime/updater version to 0.5.45 with Whisper Vulkan and ONNX/sherpa DirectML. Stage installers as a draft for real-device acceptance; drafts do not change the stable updater. Stable publication makes this version available to older installations without opting into previews.
- Automated validation covers 114 frontend tests and 401 native tests (two ignored), including partial saves, legacy recovery, temporary tails, and stopped metadata. Real-device acceptance and installed-app update discovery must be completed separately; see `docs/releases/0.5.45.md`. Tauri updater signatures do not provide Windows publisher signing, and a Vulkan loader remains required.

## 0.5.44

- Fix the missing Tauri Save As permission that caused local Word export and backup creation to fail with an ACL error. File-picker permissions remain limited to the local main window; restore retains its existing Open permission.
- Add a regression check against the shipped desktop capability so mocked browser dialogs cannot hide a missing file-picker permission.
- Fix duplicate title-bar drag and double-click maximize actions. Window controls keep their dedicated actions.
- Advance runtime/updater version to `0.5.44` for a Windows GPU preview. Draft builds are excluded from update discovery; once published, enable **Include prereleases** or install manually. Stable remains `0.5.41`.
- Real-device recording, graphical install/upgrade and file-picker acceptance, Word desktop rendering, and installed-app update discovery remain unverified. See `docs/releases/0.5.44.md`.

## 0.5.43

- Add local Word document export for summaries, full saved transcripts, or both. Optional speaker labels and timestamps, a Save As dialog, and offline DOCX generation require neither Microsoft sign-in nor Word installed. Basic headings, bullets, and paragraphs are preserved; advanced editor formatting is not.
- Add project tags to saved meetings and project/untagged filters to the Meetings archive and transcript search. Tags persist locally and refresh across views.
- Add portable ZIP backup and additive restore for saved meeting data, recordings, notes, summaries, chat, correction history, tags, bookmarks, and recording-folder export history. Existing meeting IDs are skipped. Restore validates archive entries and commits database inserts together. Provider credentials, models, UI preferences, browser-stored meeting context, and unfinished recovery spools are excluded. Archives are not encrypted.
- Add live recording bookmarks and a saved-meeting bookmark panel with labels, playback seeking, renaming, and removal. Live timestamps exclude pauses; markers persist in SQLite and attach to the saved recording folder.
- Add regression coverage for archive round-tripping, duplicate skipping, unsafe paths, rollback, migration preservation, tag filtering, and bookmark cleanup. Frontend and Windows GPU preflight gates run before preview packaging.
- Publish runtime/updater version `0.5.43` as a preview, newer than `0.5.42`. Enable **Include prereleases** or install manually; the stable channel stays on `0.5.41`.
- Real-device dual-source capture, installed-app bookmark timing, Word desktop rendering, large-library restore, graphical install/upgrade, and installed-app update discovery remain unverified. This preview does not assert capture-smoke confirmation or stable readiness. See `docs/releases/0.5.43.md`.

## 0.5.42

- Publish a Windows GPU prerelease with runtime/updater version `0.5.42`, newer than `0.5.41`. Enable **Include prereleases** to discover it; stable remains `0.5.41`.
- Adapt selected Meetily 0.4.1 reliability fixes. This is not a wholesale merge of that release.
- Resume interrupted Whisper and Parakeet downloads from `.partial` files after checking server byte ranges. Keep completed Parakeet files on retry, keep Whisper partial files on cancel, and mark a model available only after validation. Cancellation is per model and waits for the download to close its files.
- Use the decoder's actual sample rate for HE-AAC imports so duration and timestamps survive conversion to 16 kHz.
- Remove complete `<think>`/`<thinking>` blocks, including uppercase and attribute variants, and fail generation on unfinished or stray reasoning tags. Check Codex structured output the same way, reject saving edited summaries with reasoning tags, and hide affected saved notes behind a regeneration message without deleting them.
- Trim the voice-activity detector's padded final frame to the real end of the recording, including when a long segment splits during that flush.
- Build Rust code for `x86-64-v2` and Whisper's CPU code without build-machine tuning or AVX-512; AVX2 stays enabled. Bundling and native tests fail on a host-tuned Whisper build cache, and the release workflow removes such caches left on the build machine before building.
- Pass 74 frontend tests and 325 Windows native tests in the GPU preflight, including new download, HE-AAC decoder, and VAD flush suites. A real resumed download, real HE-AAC recordings, and Whisper CPU behavior on other CPUs remain unverified, along with the real-device capture, install/upgrade, and notebook performance acceptance listed for earlier previews. This preview does not assert capture-smoke confirmation or stable readiness.

## 0.5.41

- Publish a Windows GPU prerelease with runtime/updater version `0.5.41`, newer than `0.5.40`. Enable **Include prereleases** to discover it; stable remains `0.5.38`.
- Promote the unchanged, verified 0.5.41 installers to the stable channel at the repository owner's request. This is not a claim that real-device acceptance passed.
- Fix HTTP 400 errors with current OpenAI models: GPT-5+ and o-series requests use `max_completion_tokens` and omit temperature/top-p. Other compatible endpoints keep `max_tokens` and configured sampling.
- Raise the Claude output cap from 2,048 to 16,000 tokens because current Claude models think by default and thinking counts toward the cap.
- Replace retired or shut-down model suggestions for Claude, OpenAI and Groq with current models, and skip image, transcription, live-voice and text-to-speech models in live model lists.
- Show the live Codex model catalog, following every page, instead of a built-in list that hid newer models. Bundle Codex app-server `0.157.0`, which adds GPT-6 Astra, Sol and Luna; the optional Codex voice host is not bundled.
- Pass 70 frontend tests and 296 Windows native tests in the GPU preflight. Live OpenAI/Anthropic requests, a signed-in Codex turn on the new runtime, and summary quality with the newly listed models remain unverified, along with the real-device capture, install/upgrade, and notebook performance acceptance listed for 0.5.40. This preview does not assert capture-smoke confirmation or stable readiness.

## 0.5.40

- Publish a Windows GPU prerelease with runtime/updater version `0.5.40`, newer than `0.5.39`. Enable **Include prereleases** to discover it; stable remains `0.5.38`.
- Preserve legitimate Whisper words, repetitions, and short German answers. Fix Whisper/Parakeet model-switch deadlocks, move speech-model loading off async workers, and avoid redundant batch PCM copies.
- Cancel hosted import/retranscription requests without starting local fallback. Resolve Nemotron Auto consistently from the system locale and avoid falsely labeling Parakeet Auto as English.
- Discard stale meeting, summary, source-page, and recording-poll results. Finish transcript animations, preserve edits made during saves, and avoid rewriting notes for title-only changes. Automatic summaries wait for saved notes and a configured provider.
- Share configured summary requests across chat and reviewed task polishing. Bound API response memory, keep cancellation active through response bodies, reject explicitly truncated/refused output, and preserve all Claude text blocks.
- Prevent duplicate summary jobs and stale cancellation updates. Serialize local sidecar request/reply exchanges and scan only appended output plus stop-marker overlap, retaining Unicode boundaries and discarding text after the earliest marker.
- Add a transcript paging index and consistent database snapshots. A synthetic 150,000-row count/page benchmark improved from median 12.813 ms to 0.342 ms; this is database paging, not transcription speed.
- Checkpoint each Microsoft export attempt and result. Block exports when history is invalid/unavailable, require review for unknown submissions, and preserve OneNote sections when a page may have been created. Remove sensitive provider diagnostics from reviewed paths.
- Pass 70 frontend tests and 293 Windows native tests in the GPU preflight, and restore full-workspace Rust formatting checks. Installer publication additionally requires native build/tests and downloaded signature/checksum verification.
- Real dual-source recording, graphical install/upgrade and installed-app update discovery, multilingual model quality, accessibility, and sustained notebook performance remain unconfirmed. MAI conversion and diarization can still use full-file memory; running native/conversion work may finish after cancellation. This preview does not assert capture-smoke confirmation or stable readiness. Updater signatures are separate from Windows publisher signing; the Vulkan loader remains a startup prerequisite.

## 0.5.39

- Publish a Windows GPU prerelease for manual evaluation and the opt-in **Include prereleases** update channel. Runtime version `0.5.39` advances beyond `0.5.38`; stable users remain on `0.5.38`.
- Add **Record now, transcribe later**: audio-only recording always saves audio, skips live recognition, and offers **Transcribe** on the saved meeting.
- Edit transcript passages, preview literal find-and-replace across a meeting, and undo corrections while retaining original recognition and segment timing. Failed recording-file synchronization remains visible and retryable.
- Find and replace summary text while preserving formatting and source links. Save corrected notes without a later title change restoring an older summary.
- Request summary links to supporting transcript passages. Inspect the source, reveal it in the transcript, or play its audio; flag references made stale by corrections. Citation coverage and factual support still require review.
- Create and edit summary templates and persist a default, with optional per-meeting selection. Structured summary providers retain export fields while rendering the selected template.
- Require native regressions for audio-only preservation, transcript edit/undo persistence, source references, and template storage/rendering. Publish detached updater signatures for both installers.
- Real microphone/system-audio recording, graphical installation/upgrade, model-generated citation quality, and sustained notebook performance remain unconfirmed. This preview does not assert capture-smoke confirmation or stable readiness. Updater signatures are separate from Windows publisher signing; the Vulkan loader remains a startup prerequisite.

## 0.5.38

- Publish version `0.5.38` to the stable update channel so installed `0.5.36` and `0.5.37` builds can discover it. The new prerelease option becomes available after upgrading.
- Add a persistent **Include prereleases** switch in Preferences and About. Stable remains the default; opting in applies to startup, manual, and tray checks without automatically installing anything.
- Select the newest eligible numeric Windows version across stable and preview releases. Ignore drafts and incomplete uploads, preserve signature verification, and never downgrade when leaving previews.
- Install the exact checked release, share concurrent checks, invalidate stale results when switching channels, and allow immediate retries after network or GitHub rate-limit errors.
- Show clear no-update results, preview labels, accessible controls, and download progress. Check recording state before download and installation, and release downloaded resources after failures.
- Include the recording recovery, bounded import/retranscription, transcript preservation, credential protection, and meeting-notes improvements from the 0.5.37 preview.
- Windows security policy can still block installer execution; updater signatures are separate from Authenticode signing. Real dual-source capture, graphical installation/upgrade, native UI scaling, multilingual accuracy, and sustained i5/8 GB performance remain unconfirmed. Long-recording diarization is still memory intensive.

## 0.5.37

- Publish a Windows GPU preview for manual installation and real-device testing. Runtime version `0.5.37` advances beyond `0.5.36`; this prerelease does not advance the stable automatic-update channel.
- Preserve captured audio in a recovery spool while encoding, drain accepted saver work at stop, and retain recoverable audio after encoder or finalization failure.
- Bound capture buffering, move native inference off the async executor, and make cancellation and incomplete-transcription outcomes visible and persistent. Automatic notes wait when recovery is needed.
- Prepare long imports and retranscription on disk, processing bounded speech segments instead of retaining the entire decoded recording in memory. Prevent competing local jobs from changing active models.
- Preserve existing transcripts when retranscription returns empty or incomplete text, and retain the prior transcript revision after a successful replacement. Let SQLite recover committed WAL data without deleting its transaction history.
- Migrate provider credentials to provider-isolated OS credential storage with an encrypted Windows fallback; remove sensitive content from reviewed diagnostic paths.
- Budget long-meeting summaries across providers, reject failed or incomplete reductions, and retrieve question-relevant chat excerpts from throughout the transcript.
- Show unavailable confidence honestly, preserve short utterances, and improve recording warnings, smaller-window layouts, onboarding labels, and progress accessibility.
- Respect Microsoft Graph `Retry-After` delays and preserve the designated local Windows build/storage policy.
- Real microphone/system-audio capture, graphical installation/upgrade, multilingual quality, native UI scaling, and sustained i5/8 GB performance still need acceptance testing. Long-recording diarization remains memory intensive; an active Parakeet native call may finish after cancellation. Updater signatures are separate from Windows publisher signing.

## 0.5.36

- Fix native Windows test execution by explicitly loading the same staged sherpa/ONNX runtime DLLs as the installer; keep tests mandatory and run them against release-profile code.
- Preserve all transcript content at summary chunk boundaries, including Unicode.
- Reject failed or empty summary chunks rather than silently publishing incomplete notes.
- Ground summaries in stated facts, distinguish proposals from decisions, and retain uncertainty.
- Preserve meaningful multilingual words in the transcript display.
- Improve live-follow scrolling, user interruption, cleanup, and reduced-motion navigation.
- Add a visible jump-to-live control and accessible timestamp playback buttons.
- Preserve custom speaker input on failed saves, show an actionable error, and prevent duplicate submissions.
- Detect physical RAM instead of assuming 8 GB; cap Windows Whisper threads conservatively on 8 GB notebooks.
- Bound diagnostic logging and flush quiet batches without dropping audio.
- Include the previously unreleased token-storage encryption and short-utterance preservation fixes.
- Make Windows build failures fatal, require both current-version installers, and run native regression tests before staging release assets.
- Support draft Windows releases without changing the stable updater or bypassing the real audio-capture publication gate.

## 0.5.35

- Reworked Home into a focused capture workspace with a clearer recording
  console, an explicit microphone-to-transcription signal path, recent
  meetings, and faster access to import and configuration actions.
- Fixed preferred microphone and system-audio devices staying stale on Home
  after they were changed in Settings. Home and recording startup now consume
  the same shared device state immediately after the backend accepts a change.
- Made long recordings more resilient under transcription load. Live speech
  segments are staged in a memory-bounded, disk-backed queue, queue progress is
  reported during stop, and the app preserves the recording and warns clearly
  if queued transcription cannot be written or fully drained.
- Reduced peak memory and steady-state overhead by removing redundant audio
  buffer copies during import, retranscription, and hosted-provider retries;
  limiting decoder preallocation from untrusted media metadata; and removing
  high-frequency no-change logging/state updates.
- Updated the bundled Codex app-server to `0.144.1`, made `gpt-5.6-sol` the
  default Advanced Codex summary model, and populated the summary model picker
  from the runtime's live model catalog with reasoning-effort choices.
- Fixed meeting chat occasionally showing a Codex answer twice when streamed
  deltas and the completed response snapshot both carried the same output.
- Improved transcription language selection with system-locale defaults and
  clearer explicit-language behavior, including German.
- Upgraded the UI runtime to supported Next.js 15 / React 19 releases and added
  release guards for public-repository safety, immutable version tags, and
  repeatable pnpm 10 builds.
- `latest.json` advertises runtime version `0.5.35`, so installed `0.5.34`
  clients can discover this update.

## 0.5.34

- Fixed `0.5.33` failing to open the meeting database on machines whose
  database was stamped by builds with different migration-file line endings
  ("migration was previously applied but has been modified"). The app now
  reconciles stored migration checksums that match the same SQL under either
  line-ending convention, while genuinely modified migrations still fail.
- The release workflow now force-refreshes migration files after checkout so
  every build embeds the canonical LF migration bytes regardless of runner
  workspace history.
- `latest.json` advertises runtime version `0.5.34`, so installed `0.5.33`
  clients can discover this update.

## 0.5.33

- Convert audio formats Azure MAI-Transcribe does not accept (for example
  M4A/MP4 recordings) to 16 kHz mono WAV locally before cloud upload, so
  retranscription of voice files no longer fails with a misleading
  API-key error.
- Preflight MAI-Transcribe uploads against Azure's 300 MB limit and classify
  provider rejections honestly: size and duration limits report as
  `upload_too_large`, unsupported formats use a new `unsupported_media`
  fallback toast, and the provider's error detail is kept in logs for
  diagnosis instead of being discarded.
- Fixed meeting-screen playback jank on slower systems: the playback clock no
  longer re-renders the whole meeting page 60 times per second, transcript
  rows only re-render when their highlight changes, and the speaker timeline
  reconciles only the playhead per tick instead of every segment bar.
- Load meeting audio over binary IPC instead of a JSON number array, removing
  a multi-second UI stall when opening meetings with large recordings.
- `latest.json` advertises runtime version `0.5.33`, so installed `0.5.32`
  clients can discover this update.

## 0.5.32

- Preflight OpenAI Hosted Whisper retranscription uploads against the 25 MB
  request limit, so oversized recordings skip the doomed cloud call and switch
  to local transcription with the `upload_too_large` category.
- Classify provider error bodies that mention maximum file or content size as
  `upload_too_large` even when the HTTP status is not 413.
- Reworded cloud fallback toasts to say ClawScribe is switching to local
  transcription, avoiding a premature success claim before fallback completes.
- `latest.json` advertises runtime version `0.5.32`, so installed `0.5.31`
  clients can discover this update.

## 0.5.31

- Added an in-app hosted transcription provider smoke test in Settings ->
  Transcription, so Hosted Whisper and MAI credentials can be checked against a
  selected audio file before running a full retranscription.
- Fixed the Test button by granting the desktop file-picker permission and
  routing picker/provider failures through visible toast errors instead of
  failing silently before the backend command runs.
- Documented the hosted transcription smoke-test flow, including the CLI
  live-smoke environment variables and the in-app audio-file picker.
- `latest.json` advertises runtime version `0.5.31`, so installed `0.5.30`
  clients can discover this update.

## 0.5.30

- Clarified the auto speaker-diarization significant-speaker threshold as a
  capped threshold rather than a minimum, matching the behavior shipped in
  `0.5.29`.
- Added a long-meeting regression test so brief but real speakers are preserved
  as meaningful diarization lanes instead of being treated as micro-lanes when
  a dominant speaker lasts several minutes.
- `latest.json` advertises runtime version `0.5.30`, so installed `0.5.29`
  clients can discover this update.

## 0.5.29

- Added beta-gated cloud transcription providers for whole-file retranscription:
  Hosted Whisper through OpenAI-compatible file transcription and
  MAI-Transcribe 1.5 through Azure Speech Fast Transcription.
- Kept cloud transcription opt-in with explicit consent, separate provider
  credentials, and local fallback notifications when cloud requests fail.
- Preserved the diarization provenance invariant: Hosted Whisper word timings
  are treated as real when returned by the provider, while MAI sentence-level
  timing never emits fabricated word timestamps.
- Added the OpenAI-compatible 25 MB upload-size fallback so oversized cloud
  uploads report a size-limit fallback instead of misleading users toward API
  key troubleshooting.
- Remapped collapsed MAI output onto the local VAD speech grid when Azure
  returns combined-only or single-phrase transcripts, while keeping row timing
  approximate and speaker diarization on the conservative path.
- Stabilized the diarization release gate so unreliable speaker mappings are
  rejected before they overwrite useful labels.
- `latest.json` advertises runtime version `0.5.29`, so installed `0.5.28`
  clients can discover this update.

## 0.5.28

- Fixed interrupted recording recovery so checkpoint-temp audio can still be
  found and restored.
- Centralized audio-recovery lookup so meeting and recording flows use the same
  recovered-audio path.
- Restored meeting audio actions after recording completes.
- Gated source attribution on saved audio so transcripts do not claim an audio
  source before one exists.
- Made toast notifications and the recording CTA theme-aware.
- Cleared stale diarization labels when speaker mapping is rerun in overwrite
  mode and a segment no longer has diarization coverage.
- Recovered compact diarization speaker hints that land in word-timestamp gaps
  by anchoring them to the nearest word.
- Flushed checkpoint-temp audio through a writable handle on Windows before
  rename so interrupted-recording recovery files are durable.
- `latest.json` advertises runtime version `0.5.28`, so installed `0.5.27`
  clients can discover this update.

## 0.5.27

- Kept retranscription and speaker-diarization benchmark dialogs mounted while
  transcripts refresh after processing, so completion stats stay visible instead
  of disappearing behind a full-page reload.
- Preserved existing transcript rows during post-processing refreshes to avoid
  blank flashes while the updated transcript is reloaded.
- Restored readable contrast for the retranscribe warning callout in dark mode.
- Stitched short batch-transcription fragments back into readable transcript
  rows while keeping word timestamps non-mutating for speaker-diarization
  splitting.
- Added the final local diarization recovery attempts for compact interjections,
  short speaker islands, weak mappings, and dominant-host explicit counts.
- `latest.json` advertises runtime version `0.5.27`, so installed `0.5.26`
  clients can discover this update.

## 0.5.26

- Added diarization mapping diagnostics to speaker-detection profiles so support
  payloads can show timestamp eligibility, prepared turn counts, and split-block
  reasons when speaker labels look wrong.
- Removed the redundant top-level Add-ons sidebar item now that Add-ons lives
  under Settings.
- Kept Settings in the sidebar footer, including the collapsed icon rail, so it
  stays with the recording/import controls instead of duplicating primary
  navigation.
- Neutralized dark-mode shell colors from blue-black to charcoal while keeping
  the Claw cyan/blue accent for active states, recording controls, and primary
  actions.
- `latest.json` advertises runtime version `0.5.26`, so installed `0.5.25`
  clients can discover this update.

## 0.5.25

- Redacted copied diagnostics so exported support payloads no longer include
  local account names, email addresses, home-folder paths, or endpoint hosts.
- Recovered Auto speaker diarization when clustering over-fragments into
  micro-lanes by rerunning with the meaningful speaker count instead of saving
  unreliable labels or failing immediately.
- Improved short speaker-turn splitting for Parakeet transcripts by using real
  word timestamps to split brief interjections that were previously swallowed by
  longer transcript rows.
- Tracked word-timestamp provenance so real ASR anchors can use fine-grained
  speaker splits while estimated timestamps stay on the conservative path.
- Clarified Settings -> Add-ons copy and labels, including Confluence/Calendar
  discoverability and clearer Teams auto-record/status wording.
- `latest.json` advertises runtime version `0.5.25`, so installed `0.5.24`
  clients can discover this update.

## 0.5.24

- Added a Diagnostics health snapshot with model, audio, storage, runtime, and
  speaker-diarization status so troubleshooting no longer depends on scattered
  logs.
- Let the speaker diarization progress dialog continue in the background while
  the run remains active, then return to the result/error state when processing
  finishes.
- Prevented English speaker-diarization retries from falling through to the
  Mandarin `zh-cn` embedding model, so English meetings stay on English
  speaker embeddings.
- Made failed diarization non-destructive: collapsed, low-confidence, or
  zero-speaker mappings now return an error without clearing existing speaker
  labels.
- Treat zero mapped transcript speakers as a failure instead of a successful
  completion with `0` speakers.
- Made the speaker diarization benchmark window reliable by returning the
  completion payload from the Tauri command as well as emitting the existing
  completion event.
- `latest.json` advertises runtime version `0.5.24`, so installed `0.5.23`
  clients can discover this update.

## 0.5.23

- Preserved Parakeet token timestamps through live transcription, import, and
  retranscription paths so speaker-turn splitting can use real word anchors when
  available.
- Tightened import and retranscription VAD redemption so transcript rows are
  less likely to bridge speaker handoffs before diarization runs.
- Blocked unreliable Auto diarization from saving over-fragmented generated
  speaker labels, while preserving user-renamed speaker labels.
- Moved speaker diarization progress into the same dialog-style workflow used
  for import and retranscription, including percent, stage, and status details
  while speaker detection runs.
- Kept the speaker diarization completion window open with benchmark stats for
  audio length, processing time, realtime speed, provider, embedding model,
  detected speakers, speaker turns, and updated transcript rows.
- Removed the outdated "Current workflow" callout from About.
- `latest.json` advertises runtime version `0.5.23`, so installed `0.5.22`
  clients can discover this update.

## 0.5.22

- Stopped explicit multi-speaker diarization from silently saving collapsed
  labels when most transcript time maps back to one speaker.
- Added a mapping-quality gate for explicit speaker counts, including dominant
  speaker share diagnostics in diarization profiles.
- Added automatic fallback across alternate speaker embedding models when the
  requested speaker count collapses with the default embedding.
- Return a clear error instead of writing bad labels if every embedding still
  collapses, so users can retry with different speaker settings without
  corrupting the transcript.
- `latest.json` advertises runtime version `0.5.22`, so installed `0.5.21`
  clients can discover this update.

## 0.5.21

- Prevented a diarization mapping collapse where sherpa found multiple speaker
  lanes but overlapping turns caused the transcript labels to flatten to one
  speaker.
- Added an overlap-to-midpoint mapping fallback for diarization and an
  actionable hard error when an explicitly requested multi-speaker run would
  otherwise save fake one-speaker labels.
- Kept the retranscription benchmark dialog open after completion so users can
  see audio length, processing time, realtime speed, model, language, and
  segment count.
- Added a speaker-diarization completion dialog with audio length, processing
  time, realtime speed, provider, embedding model, turn count, detected
  speakers, and updated transcript rows.
- `latest.json` advertises runtime version `0.5.21`, so installed `0.5.20`
  clients can discover this update.

## 0.5.20

- Improved speaker diarization accuracy by preserving sherpa speaker turns
  instead of forcing short clips into a fixed speaker count or smoothing away
  short speaker changes.
- Added an explicit speaker-count control for meeting diarization so two-, three-,
  and larger-speaker recordings can be rerun without relying only on clustering
  auto-detection.
- Switched the default diarization embedding to the English WeSpeaker/CAM++
  model while keeping the legacy Chinese 3D-Speaker model available when the
  meeting language calls for it.
- Split transcript rows at diarization speaker changes using persisted word
  timestamps when available, so one long ASR segment can be assigned across
  multiple speakers.
- Made diarization model selection source-language aware for Whisper, Parakeet,
  and Nemotron by persisting the transcription source-language hint in recording,
  import, and retranscription metadata.
- `latest.json` advertises runtime version `0.5.20`, so installed `0.5.19`
  clients can discover this update.

## 0.5.19

- Added crash-safe recording checkpoints that flush every 10 seconds, write via
  atomic temp files, and recover from the ordered checkpoint files that actually
  exist on disk.
- Added audio device hot-swap handling so an unplugged or disconnected input
  enters a reconnecting state instead of killing the active recording session.
- Added transcript word-anchor persistence as a playback foundation. Current
  anchors are estimated from segment timing and text weight, not exact ASR word
  alignment, so they are intended for navigation/highlighting rather than
  quote-boundary certification.
- Added a speaker-lane waveform timeline and click-to-seek playback from both
  the timeline and transcript rows.
- Smoothed diarization transcript labels so adjacent fragments with the same
  speaker read more naturally after speaker-turn processing.
- Restricted meeting audio resolution to folders already registered in the
  local meetings database before scanning for playable files.
- `latest.json` advertises runtime version `0.5.19`, so installed `0.5.18`
  clients can discover this update.

## 0.5.18

- Added OneDrive and SharePoint file export for meeting summaries, producing a
  DOCX and optional PDF with transcript content included.
- Added a OneDrive destination panel in Settings -> Add-ons with root-folder
  selection, SharePoint/OneDrive folder-link resolution, subfolder creation,
  PDF toggle, and optional organization-scoped sharing links.
- Added pinned SHA-256 and byte-size validation for downloaded diarization
  models, with invalid cached managed models quarantined before redownload.
- Added a diarization embedding-model catalog for A/B checks against English
  and multilingual speaker embeddings while preserving the current default.
- Hardened Microsoft To Do list creation by reusing an existing normalized
  list name and blocking duplicate create requests from rapid clicks.
- Added Windows release build metrics so GPU release runs publish sherpa
  runtime, cache hit/miss, sherpa staging time, and build elapsed time.
- `latest.json` advertises runtime version `0.5.18`, so installed `0.5.17`
  clients can discover this update.

## 0.5.17

- Added speaker-diarization profiling for DirectML builds: each run now logs
  structured provider decisions, CPU vs DirectML probe timings, full-run
  timings, turn counts, and bundled sherpa/ONNX runtime DLL presence.
- Writes a per-run speaker-diarization profile JSON under the app data logs
  directory so problematic runs can be inspected after the UI toast disappears.
- Treats DirectML as an adaptive candidate for sherpa diarization instead of a
  blind default: ClawScribe probes DirectML against CPU and only keeps DirectML
  when it is measurably faster on the current machine.
- Enables sherpa debug mode for DirectML diarization attempts by default, with
  `CLAWSCRIBE_SHERPA_DIARIZATION_DEBUG` available as an override.
- Hardened Microsoft To Do export by URL-encoding Graph list/task IDs, creating
  tasks with the minimal title payload first, and patching notes/due dates
  after the task exists.
- `latest.json` advertises runtime version `0.5.17`, so installed `0.5.16`
  clients can discover this update.

## 0.5.16

- Added a DirectML speaker-diarization runtime for Windows GPU builds by
  compiling the pinned `sherpa-onnx` runtime with DirectML enabled, while
  keeping a CPU fallback when DirectML is unavailable.
- Kept speaker diarization resilient across build variants with a
  process-level DirectML-unavailable latch and per-run fallback messaging.
- Refined speaker-turn splitting so transcript rows are split at sentence
  boundaries instead of being cut through mid-sentence fragments.
- Added Microsoft To Do list creation in Settings -> Add-ons, so users without
  an existing To Do list can create and select one without leaving ClawScribe.
- `latest.json` advertises runtime version `0.5.16`, so installed `0.5.15`
  clients can discover this update.

## 0.5.15

- Improved speaker diarization mapping so a single transcript row can be split
  when speaker turns change inside it, instead of assigning the whole row to the
  dominant speaker.
- Preserved transcript text while splitting speaker turns by slicing contiguous
  word ranges and keeping recording-relative timing on the generated rows.
- Made the Source attribution (Me / Participants) beta switch control the saved
  meeting screen as well as live recording: when disabled, speaker labels,
  label-edit controls, and the Speakers action are hidden.
- Kept stored speaker labels intact when Source attribution is off, so
  re-enabling the switch restores the review state without losing metadata.
- Matched transcript copy and summary-generation input to the Source attribution
  setting so hidden labels are not still injected into exported or regenerated
  text.
- `latest.json` advertises runtime version `0.5.15`, so installed `0.5.14`
  clients can discover this update.

## 0.5.14

- Fixed Meeting details toolbar wrapping at narrower desktop widths so action
  buttons no longer overflow the meeting title or summary metadata.
- Tightened meeting toolbar responsiveness by switching secondary labels to
  icon-only buttons below wide desktop layouts while preserving tooltips.
- Hardened speaker diarization for short imported clips by compacting sparse
  sherpa cluster IDs before they become visible labels.
- Added an automatic retry for short auto-diarization runs that split a clip
  into too many speakers, using a two-speaker clustering hint for that fallback.
- Improved speaker-detection feedback with persistent progress toasts, audio
  duration-aware status text, streamed model-download progress, and download
  timeouts.
- `latest.json` advertises runtime version `0.5.14`, so installed `0.5.13`
  clients can discover this update.

## 0.5.13

- Added local speaker diarization for saved transcripts using `sherpa-onnx`
  pyannote segmentation, 3D-Speaker embeddings, and fast clustering.
- Added a Speakers workflow for reviewing and applying speaker labels across
  transcript rows before copying transcripts or regenerating summaries.
- Downloaded diarization models on first use instead of bundling them in the
  installer, keeping the Windows package size controlled.
- Bundled the required `sherpa-onnx` Windows runtime DLLs during release builds
  so installed clients can run diarization outside the development environment.
- Preserved speaker labels through import, retranscription, reload, recovery,
  copied transcripts, and OpenClaw handoff artifacts.
- Kept the Windows release artifact on the Vulkan + DirectML build path while
  using CPU execution for the current `sherpa-onnx` diarization backend.
- `latest.json` advertises runtime version `0.5.13`, so installed `0.5.12`
  clients can discover this update.

## 0.5.12

- Added Microsoft To Do export for reviewed personal action items, including
  To Do list selection, editable task titles and notes, and duplicate
  protection.
- Improved Planner export review so task notes are editable and export stays
  disabled until candidate tasks are loaded.
- Added speaker-label review for saved meeting transcripts, with per-row
  edits, custom labels, and apply-to-matching-row updates that feed copied
  transcripts and regenerated summaries.
- Preserved speaker attribution as structured metadata in new recording
  artifacts and OpenClaw transcript markdown instead of baking labels into
  transcript text.
- Polished the Meetings archive with saved timestamps and newest, oldest, and
  title sorting.
- Removed stale beta-page copy now that Import Audio and Retranscribe are
  production workflows.
- `latest.json` advertises runtime version `0.5.12`, so installed `0.5.11`
  clients can discover this update.

## 0.5.11

- Refined the Windows chrome and app shell with a thinner custom top bar,
  sharper corners, and a less rounded desktop layout.
- Overhauled integration iconography so add-ons such as Microsoft 365,
  Confluence, Jira, OpenClaw, OneNote, and Planner present as distinct
  product destinations instead of generic placeholders.
- Updated recording storage defaults and labels to use ClawScribe paths while
  continuing to honor the configured recording location.
- Cleaned out the unused legacy Python/FastAPI backend and removed stale
  frontend filesystem access.
- Added runtime cleanup guardrails, expanded frontend helper validation, and
  kept the Windows Vulkan + DirectML artifact path working.
- Resolved small meeting-workflow TODOs by adding system-audio capture state,
  enabling microphone testing, and wiring summary search from the meeting
  summary overflow menu.
- `latest.json` advertises runtime version `0.5.11`, so installed `0.5.10`
  clients can discover this update.

## 0.5.10

- Reworked the custom Windows titlebar into a quiet app-shell drag region:
  branding now lives in the sidebar, while only the native window controls stay
  in the top-right corner.
- Added a Meetings overview page and renamed the old Meeting Notes navigation
  entry to Meetings so saved recordings have a clearer home.
- Rebalanced the collapsed icon rail with primary navigation at the top,
  recording/import actions at the bottom, and a compact status/version footer.
- Polished the Home dashboard, Settings surfaces, Add-ons readiness cards, and
  Meeting details layout for denser desktop use.
- Graduated Import Audio and Retranscribe from beta into the production meeting
  workflow, including cancel/error handling and safer retranscribe warnings.
- Improved recording start feedback so the app acknowledges capture initiation
  immediately while the backend finishes setup.
- Preserved the `latest.json` updater path with runtime version `0.5.10`, so
  installed `0.5.9` clients can discover this update.

## 0.5.0-alpha.2

- Prepared the corrective productization QA/build metadata pass.
- Preserved upstream Meetily Community Edition `0.4.0` attribution.
- Replaced the generated ClawScribe icon set with Alex's supplied app icon.
- Routed summary regeneration through the same user-provided context field as
  first-time summary generation.
- Routed that regeneration context through OpenAI-compatible, OpenClaw, and
  Codex app-server providers, not only the built-in summary path.
- Switched ChatGPT sign-in URL opening away from `cmd /C start`, opened
  device-code verification URLs automatically on Windows, and regenerated icon
  assets with transparent corners.
- Added a Settings → Add-ons tab that exposes Teams detection status, OpenClaw
  handoff, OneNote export, Planner export, and Advanced Codex app-server state.

## 0.5.0-alpha.1

- Productized the fork as ClawScribe.
- Preserved upstream Meetily Community Edition `0.4.0` attribution in About, NOTICE, and UPSTREAM docs.
- Updated package, Tauri, and Cargo product versions to `0.5.0-alpha.1`.
- Updated product-visible UI strings, window metadata, tray tooltip, and notification titles to ClawScribe.
- Documented intentional remaining Meetily references for compatibility and provenance.
