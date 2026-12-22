# ClawScribe Architecture

ClawScribe is a local-first desktop meeting recorder built with Tauri 2, Rust,
Next.js, and local model runtimes. The supported product runtime is the Tauri
desktop app under `frontend/`. The legacy Python/FastAPI backend is no longer
part of the repository.

## Runtime Shape

```text
Next.js / React UI
        |
        | Tauri commands and events
        v
Rust app core
  - recording and import pipeline
  - local transcription engines
  - summary providers
  - Microsoft / Atlassian exports
  - updater, tray, settings, and credential storage
        |
        v
Local files, SQLite/settings, OS credential store, optional external providers
```

The app records from the local user session. It does not join meetings as a bot.
Meeting data is stored locally in a Meetily-compatible folder layout so older
recordings and migration paths continue to work.

## Main Modules

- `frontend/src/`: React UI, settings, meeting detail views, export dialogs,
  update UI, Teams/calendar panels, and client-side state.
- `frontend/src-tauri/src/audio/`: recording, import, audio conversion, device
  handling, and live transcription orchestration.
- `frontend/src-tauri/src/parakeet_engine/`: Parakeet ONNX model catalog,
  downloads, validation, and inference.
- `frontend/src-tauri/src/nemotron_engine/`: Nemotron 3.5 ASR streaming ONNX
  model catalog, feature extraction, DirectML/CPU loading, and RNN-T decoding.
- `frontend/src-tauri/src/summary/`: summary generation providers, including
  built-in/local, API-based, and Codex app-server paths.
- `frontend/src-tauri/src/exports/`: Microsoft Graph auth, calendar lookup,
  OneNote export, Planner/To Do task export, idempotency, and testable Graph
  transport.
- `frontend/src-tauri/src/exports/confluence.rs`: Confluence direct publish and
  credential handling.
- `frontend/src-tauri/src/teams_detection.rs`: local Windows Teams meeting
  detection using process/window evidence.
- `llama-helper/`: local summary sidecar helper used by built-in/local paths.

## Data Boundaries

ClawScribe has no analytics client or telemetry commands.
Recording, summary status and notification logs omit meeting names and
notification contents. Summary diagnostics use the meeting ID instead.

SQLite connections explicitly enable WAL, normal synchronous mode, foreign keys
and a five-second busy timeout. Legacy database transfers checkpoint first and
use a consistent SQLite snapshot so committed WAL data is retained.
Before pending migrations, startup writes a consistent database snapshot under
the app-data backups folder and retains the newest two. Fresh databases with no
user tables do not create an empty snapshot. After successful migrations, each
startup removes snapshots older than 14 days except the newest, which is the
only way back from the last update and is kept at any age. Deleted meeting data
can remain
longer while the app is closed or cleanup fails. A backup failure warns without
blocking startup; already-applied migrations do not create another copy.
The copy keeps every table, including rebuildable indexes, because the older
version that may open it cannot rebuild them. The start log records how long
the copy took and its size.

A failed open closes the pool and is classified for the startup dialog
(`database/setup.rs`). SQLx reports a ledger row this build does not carry as
`VersionMissing` before applying anything; a version above this build's newest
migration means a newer build wrote the database, and no copy is offered. Any
other migration error is a failed migration of this build; every other error
means the file cannot be opened. After a failed migration the dialog offers the
snapshot this process wrote just before running the migrations, never an older
one. Restoring reads the snapshot through SQLite (`quick_check`, then
`VACUUM INTO` a staged file), renames the live database and its SQLite sidecar
files to `meeting_minutes-failed-update-<time>.sqlite*` without replacing any
file, moves the staged copy into place without replacing a file, and restarts.
Any failure moves the renamed files back.

An opening failure can also start an isolated recovery profile with explicit user
consent. Startup prepares and migrates a fresh SQLite database in a new app
data folder, closes the pool, then atomically saves the active profile's UUID
beside the original app data directory and requests a restart. The UUID resolves
to a separate Tauri profile and recording roots. The recovery initializer
does not open or move the original database or its WAL. A missing database
with a SQLite recovery file is treated as a startup failure.

Background Teams detection returns matching candidates only. Unmatched browser
window titles are returned only when the settings diagnostics panel requests them.

- Transcription is local unless a user explicitly selects a cloud transcription
  provider.
- Hosted Whisper uses OpenAI-compatible file transcription. The official
  OpenAI endpoint currently limits uploads to 25 MB; larger uploads are reported
  as a size-limit fallback and transcribed locally.
- Azure Speech uses standard Fast Transcription without enhanced mode or an explicit
  model, including in Germany West Central. It uses its own Cognitive
  Services key or Azure Speech credential. Microsoft Graph sign-in/export
  scopes are not reused for Azure Speech.
- Azure Speech streams WAV, MP3, and FLAC from disk. Other supported media
  are converted to 16 kHz mono PCM16 WAV in an unnamed temporary file. The
  operating system removes it when its handle closes, including after a crash or
  kill, so no staging file persists and none is swept. Each upload attempt
  replays it from the start in 64 KiB positional reads. The 300 MB cap applies to
  the audio submitted to Azure. Cancelling stops local conversion or the
  multipart request and leaves the source audio intact.
- Azure word timestamps are preserved as real acoustic timing; phrase-only
  timing is never promoted to word timestamps. If Azure
  returns a combined-only or single-phrase transcript, ClawScribe can remap the
  cloud text onto the local VAD speech grid for readable rows, but those row
  timings are approximate and speaker diarization stays on the conservative
  path.
- The legacy `mai-transcribe` provider id and database/credential fields remain
  compatibility identifiers. Saved endpoints and keys are preserved; legacy MAI
  model choices resolve to standard Azure Speech and are never sent to Azure.
- Cloud transcription calls upload the whole recording file once. They are not
  split into per-VAD-segment provider calls.
- Summary generation can be local or external depending on the configured
  provider.
- Microsoft Graph is used after Microsoft sign-in for calendar, OneNote,
  Planner, To Do, and OneDrive or SharePoint.
- Confluence direct publish uses the configured server URL and PAT. Browser
  draft export remains available when SSO, proxy, or tenant policy blocks REST.
  Direct publishing uses the meeting export history to retain the page ID,
  account fingerprint, and draft revision. Repeats open the existing page for
  reviewed edits. Uncertain submissions stay held for reconciliation. The browser clipboard
  includes readable source times, nested lists, quotes, code, and task status.
- The optional [outbound webhook](integrations/webhook.md) sends saved meeting
  data to the configured automation endpoint.

### Diagnostics report

**Settings → Diagnostics → Save report** uses the last completed Diagnostics
snapshot. ClawScribe builds a separate, versioned JSON report from allowlisted
app and platform fields, CPU and memory capacity, audio device counts,
transcription and speaker separation status, and fixed failure categories.
The file is limited to 4 KiB.

The save command works offline with the report held in memory. The Tauri core
opens the native save dialog and writes the report atomically to the chosen
file. The webview receives the outcome of the save. The Diagnostics snapshot
also supplies the Codex row. **Open logs folder** resolves the platform log
directory in the core before opening it.

## Recording And Inference Lifetimes

On Windows, `audio/com_anchor.rs` initializes CPAL’s device enumerator on a
process-lifetime MTA thread before device access. This keeps its COM apartment
alive when microphone-monitor or reconnect worker threads exit.

`audio/inference.rs` serializes recording, batch, diarization and model-changing jobs and holds a
separate native-call permit inside the blocking task. Cancelling the async caller
cannot free a model that native code still uses. `audio/batch_audio.rs` normalizes
imports/retranscription to temporary PCM on disk, uses one continuous VAD state,
and reads one bounded speech segment for inference. Preparation needs temporary
disk capacity; it does not retain a full decoded meeting in RAM.

`audio/vad.rs` calls the pinned Silero model directly for each 30 ms frame and
owns one PCM history for endpointing. During confirmed speech, it retains less
than the segment cap of uncommitted PCM after each frame, plus any already
emitted samples needed to preserve the last 300 ms of pre-roll. Only the longer
of those two ranges is kept. Live caps are 3, 6, or 12 seconds by provider, and
the import and saved-meeting preparation cap is 60 seconds. At 16 kHz f32 mono,
the largest active history holds under 3.84 MB of PCM between frames, excluding
allocation slack, input buffering, and segments returned to callers. Forced
cuts advance an absolute sample cursor without resetting Silero's recurrent
state, so the natural endpoint or final flush emits only the remaining tail.

Imports own their newly created folder until the meeting database transaction
commits. Failed or cancelled imports remove that copy; the source file is kept.
The worker copies in 256 KiB blocks and checks cancellation between filesystem
operations. A single blocked filesystem operation can still delay cancellation.
The meeting transaction includes a pending folder update. It records metadata
publication before rebuilding the transcript file from saved rows. Repair checks
the owner marker, registered location and other meetings before writing files.
When `metadata.json` is absent, repair by folder and library deletion can use
the matching `.clawscribe-import-owner`. An existing metadata file must agree
with the owner marker.
Batch inference retries each failed segment once. Imports retain successful text
and mark persistent failures as incomplete.
Retranscription replaces the transcript only when every segment succeeds.

Whisper, Parakeet, and Nemotron model construction also runs behind the native
permit on a blocking worker. Model switches release name-read guards before
unloading the previous model. Nemotron resolves language at the engine boundary
so live, import, and retranscription use the same system-locale Auto policy.
Unknown source language remains unset instead of being inferred from the engine
name. Whisper's text normalization collapses whitespace and preserves words.

Custom vocabulary is a local Tauri store preference (`custom_vocabulary.json`),
exposed by `get_custom_vocabulary` and `set_custom_vocabulary`. Settings → Transcription
→ Custom vocabulary has an opt-in switch, **Suggest words from my corrections**, kept in
webview storage and off by default. When it is on, a saved transcript correction or
find-and-replace that swaps words for a name or term (a capitalised word, a word with
a digit or inner capital, up to three words, not already in the list) shows a notice
offering to add that spelling. Nothing is written until the notice's **Add** is chosen,
the add goes through `set_custom_vocabulary` with its normal limits, and the
confirmation offers **Undo**. Set normalizes
whitespace at entry edges, removes empty and case-insensitive duplicate entries,
and rejects more than 500 unique entries, entries over 64 Unicode characters,
control characters, and entries without a letter or number. Matching is adapted
from Handy (MIT), using Unicode alphanumeric lowercase keys and character-based
Levenshtein distance over up to three source words. Single-character keys are
disabled; keys of 2–4 characters require equality. Keys of 5–7 characters allow
at most one edit with the same first character, excluding final-character
substitutions to keep names such as Maria and Mario distinct. Keys of 8 or more
characters use the normalized distance with threshold 0.18 and a cached Soundex
boost only for ASCII alphabetic keys, requiring at least six candidate characters.
Joins use the same key-length rules as single words. They never consume opening
punctuation on a non-first word or trailing punctuation before the last word.
A candidate equal to another listed key cannot be changed to a different key.
Possessive and exact plural endings are preserved; unchanged spellings produce
no edits. Matching does not transliterate or expand spoken ampersands.

The list also guides local recognition itself, before that correction
(`audio/phrase_bias.rs`). Parakeet and Nemotron decode greedily. When the best
token starts a word, the decoder also tries up to three listed terms whose first
token scores close to it, each on a copied decoder state. A term is kept only if
the model carries it to a word boundary and the summed score gap to the model's
own choices stays within a budget that grows with the term's length. A single
"s" may follow a term, and the longest finished term wins. Otherwise
the copy is dropped and the result is the one without a vocabulary. A finished
term is also dropped when the ordinary decoder has the same letters by then (the
correction below handles case and spacing), clearly more speech, or a later word
that fits the term better. A blank is
never overridden, so silence cannot produce a listed term. Whisper instead takes
the first 16 terms (at most 192 bytes) as its initial prompt. The engines reread
the saved list at most every three seconds, so an edit reaches a running
recording. An approved cloud upload
carries the list too: Azure Speech as `phraseList` (API version 2025-10-15 or
later), Hosted Whisper as `prompt` with the local Whisper limits. The connection
test in Settings does not send it. Its presence is part of the approved
destination fingerprint, so approvals from before this change must be renewed.

Live transcription snapshots the list for correction once and corrects before ingestion and
emission; import and retranscription correct stitched segments before database
and JSON writes, including whole-file cloud results. Empty lists bypass matching.
The same edit plan updates word anchors: joins merge source ranges, replacement
phrases estimate their internal boundaries, and mismatched provider anchors are
replaced with explicitly estimated segment timings. Segments without word
anchors remain without them. Original audio is unchanged; saved transcripts
change only through new transcription, retranscription, or explicit editing.
Unreadable or malformed vocabulary settings yield an empty list; invalid entries
are dropped and valid lists are capped at 500 entries. Recovery logs one sanitized
warning per read and emits no recording warning. Reads never rewrite the saved
file. Saves validate the new list independently and atomically replace the same
Tauri-store-compatible JSON file, so corrupt content cannot block editing.
Settings keep failed edits actionable without logging list or transcript contents.

`RecordingStateContext` subscribes before reading the initial recording snapshot,
restores polling for an active session after a reload, and permits one poll at a
time. Lifecycle events invalidate older polls. Cleanup also removes subscriptions
whose asynchronous registration finishes after the provider unmounts.

`audio/stream.rs` copies CPAL input into a bounded pool of reusable buffers.
Per-source workers run DSP and pass the capture position of each block to the
mixer. The mixer uses a pause-adjusted 48 kHz timeline for both inputs, with
bounded lookahead and silence where a source has no samples. Saving and live
speech detection receive the same mixed windows. A resampled source holds a
partial input block between packets; while it does, the mixer waits for that
source, and the worker flushes the block after 200 ms without packets, so
loopback that stops in silence is not cut when playback resumes.
`RecordingState::record_capture_loss` is the single place that counts lost
samples. Each counting site (handoff full, microphone gap, mixer queue full,
late at the mixer, mixer overflow) passes its place, source, position and
amount; the state merges adjacent losses, keeps up to 64 events in the capture
details, logs one sanitized line per event at most once a second, and raises a
live warning specific to the place. Other capture gaps use
`mark_capture_incomplete`, which the saved details report as
`other_capture_gaps`.

`audio/transcription/queue.rs` serves both live recognition and the retained
recording spool. Startup removes abandoned UUID-named temporary transcription
queues without following links; queues owned by a running session are retained. Bounded producer buffers feed independent disk workers so disk
latency does not block the mixer. `audio/audio_spool.rs` encodes final audio from
the available PCM spool in one pass with a duration-scaled deadline and recovers
it into AAC when the encoder is available, with WAV as the fallback if the encoder is missing or fails. New capture chunks carry absolute sample positions, and a stop
records the intended end. Both paths insert silence for known missing spans so
later audio keeps its transcript position. Older spools still recover in
sequence. Older builds can read new capture chunks and play them in sequence.
Both paths accept a readable temporary tail at the next sequence
position. Torn temporary writes record a gap without preventing spool cleanup;
unreadable published chunks retain their originals. Playback uses asset-protocol
byte ranges and an HTML audio element. The core grants access to each resolved
recording file individually. The speech worker delivers each completed decode directly to its
session's transcript saver before emitting the UI event. The saver accepts
remaining results during Stop's bounded drain and closes intake before final
publication. A coalescing worker writes transcript snapshots during recording
and silence. Transcript ingestion never waits for snapshot disk I/O. Native Stop
commits its finalized transcript and outcome to SQLite before announcing the
saved meeting. The recording ID in the original folder marker makes that handoff
idempotent. Interrupted recordings can finish a handoff after a crash or a
database error. The library records deleted recording IDs in the same transaction
as deletion, so retained folders and stale recovery cache entries stay out of
the recovery list. New
capture creates no checkpoint folder or periodic AAC encodes. The legacy
checkpoint reader and merge fallback remain available for older meetings. The
recovery dialog probes raw chunks (including a readable temporary tail), recovered
files, and legacy checkpoints without encoding the spool. Recovery attempts audio
before checking for recoverable content, so zero transcript rows do not block
audio-only meetings. A single native recovery operation verifies the folder and
its library ownership, computes the outcome, commits the meeting, then releases
safe-to-remove originals. It continues through cleanup if the webview closes.
New recovery saves can run alongside inference and capture on a different
recording folder. Repairs to saved meetings use the inference job slot.
A busy slot leaves the repair and its original files available for retry.
Cached live rows still provide transcript recovery when available. The webview
marks them saved only after the core returns success. A detached cache entry
uses a durable meeting ID so a retry after a lost response returns the same meeting.
Unsuccessful attempts retain the recovery entry and originals. A failed audio
rebuild reports its likely cause (low free space, or a recording too long for
the WAV fallback) and allows a transcript-only save on request. That save does
not encode again, leaves the capture files untouched, flags the meeting's audio
as failed, and the scan later offers the saved meeting for audio repair. The
startup disk scan visits each recording root newest first, unsaved folders
before saved ones, and reads a saved folder only while capture files remain. It
stays bounded in time and folders; an incomplete scan returns its reason and the
number of listed folders it did not check, and a wider, still bounded scan can
be requested. Roots that cannot be read are returned with a reason, except a
built-in default folder that does not exist. Final transcript, audio and
metadata writes are independent. Stopped duration and completion time are
persisted before encoding, using the existing error status until finalization
succeeds; capture gaps and artifact-save failures have
separate persistent flags. File warnings reflect final write results. Spool cleanup
requires published audio, complete raw encoding, and a saved outcome; independent
transcript/metadata failures do not retain redundant audio. Retranscription commits
the previous revision, replacement text, and pending recording-file update in one
SQLite transaction. It then publishes the transcript, metadata, and recording
status from committed data. A failed folder write leaves the new transcript usable
in the library. Retry file update on the meeting rebuilds the folder copy after a
restart, using the recorded provider, model, and source language.
Its audio resolver checks retained raw chunks and the saved outcome on a blocking
worker, even when reusing recovered audio, so older partial recoveries also set
the permanent capture-gap flag. Unreadable saved status is treated as unknown;
retained capture and database warnings still preserve gaps, and committed
retranscription rewrites the status file. After library save or committed retranscription,
fully readable recovered spools are released only after audio validation, a
presentation-duration check against all retained samples, and saved outcome status.
The check uses the same preferred recovery file as playback/retranscription; a
longer alternate file cannot authorize cleanup. Publishing a recovered format
removes the superseded recovery format only after the new file is safely written.
The core releases recovery files only from a registered meeting folder.
Incomplete chunks retain their originals.
`audio/background_save.rs` finishes a stopped recording's audio after Stop has
released the recording slot. Stop writes the transcript, stopped metadata and
an outcome with `audio_save_failed` set, then commits the meeting with that
flag: the state the recovery scan already lists as `unfinished_audio`. The
background task encodes the spool into `.audio-finalizing.mp4`, verifies that
its presentation duration covers every spooled sample, sets
`audio_save_failed = 0` only while the meeting still owns the folder, renames
the staged file to `audio.mp4`, writes the final outcome and status, and
removes the spool. The library update precedes the rename, so a crash at any
step leaves either that recoverable state or a finished meeting. A failed
encode, verification or rename restores the flag and keeps the spool. While a
folder is registered, recovery, discard, the recovery scan, playback and
retranscription refuse it with "The audio is still being saved."; the
`get_meetings_saving_audio` command lists the meetings, and
`recording-audio-finished` reports the result. Permanent deletion of the
folder and installing an update are refused until the save has finished. Automatic notes and the
recording-saved webhook start after the audio is attached. A Stop started by
quitting waits for its task within the exit guard's deadline; quitting while an
earlier recording's audio is saving ends the task and leaves the state above.
Each step logs its duration and sizes, never paths or names.

Shared stop ownership suppresses duplicate completion events. Quit waits on the
same native Stop with a deadline. The webview associates its cleanup with the
stopped recording ID. If a new recording starts, delayed work from the earlier
Stop leaves the new session's state and navigation alone.
`audio/outcome.rs` persists recording failures before the completion event;
meeting/transcript/outcome database writes share a transaction. New schema is
added through a migration; shipped migrations remain unchanged. The capture
details JSON carries total lost time, loss events and the longest system
silence; older rows lack these fields and still load. `set_capture_reviewed`
stores a per-meeting review time in `recording_outcomes.capture_reviewed_at`,
and `list_archive_rows` exposes the lost time, other gaps and review state.

`credentials.rs` supplies protected, provider-scoped references for legacy
settings columns. Optional providers can fail independently without preventing
local recording. `summary/context_budget.rs` bounds hierarchical reduction, and
`summary/chat_context.rs` selects question-relevant evidence from across the
meeting instead of silently discarding its middle.

### Parakeet worker process (opt-in beta)

With `set_parakeet_use_worker(true)`, `ParakeetEngine` keeps its model in a child
process instead of in the app. The child is the app executable started with
`--clawscribe-transcription-worker`, dispatched in `main.rs` before the Tauri
runtime. `parakeet_engine/worker` holds the framed stdin/stdout protocol, the
child loop and the supervisor.

- The supervisor owns at most one child, in a Windows job object that ends it
  with the app. Every call runs inside `inference::run`, so the native permit and
  the cancellation flag keep their meaning.
- A load has 180 seconds. A transcription has the larger of 20 seconds and four
  times the audio length. On a timeout, a crash, a malformed frame or
  cancellation the child is killed and reaped.
- After a crash or timeout the supervisor starts a new child, reloads the model
  and retries the segment once. A cancelled call is never retried.
- Panics before app logging starts and in headless worker processes write a
  sanitized report to `crash.log` in the app log folder. The supervisor notes
  when a child that it reaped left a report.
- A crash or timeout while DirectML was in use turns DirectML off for every
  later Parakeet load in this app session, in the child and in the app, and the
  beta settings page reports it.
- Unloading the model ends the child, which returns all of its memory. It needs
  no native permit.
- Whisper, Nemotron, voice activity detection, speaker detection and embeddings
  still run in the app process.

## Recording Modes And Meeting Review

`audio/recording_mode.rs` persists the next-session mode through the Tauri store.
Recording startup snapshots it into the manager and meeting metadata. Audio-only
mode always enables the recording saver, omits VAD/model validation and the live
recognition worker, and skips automatic summaries. Capture and the
retained audio spool use the existing paths. Later transcription uses the existing
reviewed retranscription flow and its configured local/cloud preference.
If model validation fails after capture opens and audio saving is enabled, the
session continues in audio-only mode with its captured prefix. A failed capture
source can be retried without reopening the other stream. The saved meeting
retains a capture-gap warning even when the missing source reconnects.

On first launch, **Record audio now** opens Home in audio-only mode without
starting a download. Live transcription setup requires an available speech
model. Local notes use a separate download action and save a local summary
provider only after the chosen model is available. Setup shows download progress
for each requested model when the engine reports a total size, and otherwise
shows a preparation message until the readiness check finishes. Completing setup with a
model deferred does not mark it downloaded. Completed installations keep
their existing mode and provider preferences.

The core resolves the live engine for both recording startup and Home.
Hosted file transcription uses a separate preference, and live recording
uses Parakeet when a supported hosted provider is configured. Home checks
model files before recording. Startup still validates that the engine can
load and returns distinct failures for missing, downloading, unusable, and
unsupported models. Home offers audio-only recording and routes to the
appropriate engine settings.

Calendar choices and attendance edits are staged by the native recording ID
in the local library database. Automatic matching uses the capture request
time and starts after native startup. The live session ID and an edit revision
guard each update. Native Stop closes edit admission and saves the calendar,
transcript, recording outcome, timestamped notes and note-sharing choice in one
transaction. Interrupted recording recovery uses the same handoff. Existing IDs
and library-local deletion records prevent duplicate registration.
If startup fails, the staged invitation is removed once the recorder confirms
its empty folder was deleted. Retained folders keep the draft for recovery.

The core wakes automatic notes after a live recording's transaction commits
and releases the recording job. Recovery can wake the same job after it
registers or repairs the saved recording. The summary worker reads the
committed calendar and notes under their existing review and consent rules.

`audio/device_monitor.rs` checks the recorded devices every five seconds (two
while one is missing). When the system audio preference is the default output
(Windows), the same pass reads the current default; a change to a listed device
is reported as `DefaultDeviceChanged`, which the health watch handles through
the disconnect path (gap marker, source marked missing) followed by an
immediate reconnect to the new default. Named devices and the microphone are
not switched. Device names in logs go through `audio/device_log.rs`, which
prints the kind and a six-digit FNV-1a hash of the name.

Home and Recording settings share one device inventory, refreshed on device
change, window focus, and manual recheck. Home distinguishes unavailable
preferred devices from an absent default system output, which permits
microphone-only recording. Device preferences are published to the UI after
the core saves them. Audio-only mode always saves audio and leaves the live
audio-saving and source attribution preferences in place.

`database/transcript_edits.rs` applies corrections with optimistic text checks in
one transaction. The first recognized text is retained in `original_transcript`;
a batch journal supports undo across restarts. Segment timing stays unchanged,
and edited word alignment is cleared until an undo restores it or transcription
rebuilds it. Active summary generation blocks corrections. Corrections, the file
retry, retranscription and speaker detection exclude each other per meeting
(`database/transcript_guard.rs`): a running job on that meeting refuses a
correction at once, and a correction in flight is waited for up to ten seconds.
A recording, indexing or a job on another meeting does not block corrections. Retranscription archives old correction batches instead of applying
undo to replacement segments. SQLite is authoritative. A durable pending marker
and visible retry preserve corrections if the atomic `transcripts.json` mirror
cannot be written. Existing migrations are immutable; the correction schema is
added by a new migration.

Retranscription warns when it will replace corrections. Restore previous
transcript swaps the current rows with the latest archived revision, preserving
every original ID and field. It archives the replaced version, retires old edit
batches, and queues the file mirror in one transaction. Active summaries block
restoration; regenerated notes are needed to refresh source links.

Each archived revision stores the provider, model, language and time that
produced its text, taken from the unpublished retry payload or the recording
folder's `metadata.json`. Restore rewrites `metadata.json` with the restored
text's own provenance. Revisions that never recorded one, including those
archived before this was stored, are marked `transcription_provenance: unknown`
and lose the provider, model, language and time fields instead of keeping the
newer revision's. The pending payload for the replaced text is superseded. Capture
gaps are never cleared, and the file-retry flag clears only after publication.
A meeting with no recording folder keeps no retry marker.

`summary/sources.rs` prepares summaries from the complete saved transcript and
annotates passages with stable content-derived source links. Reduction prompts
retain links alongside their facts. Completed results store the cited source
identities and fingerprints. Resolving a link is scoped to the meeting and checks
the current text, timing and speaker. Stale or missing segments cannot silently
seek another passage. The UI loads the cited page without skipping sequential
pagination. Source identity checks establish which passage was cited, not whether
the passage entails the model's claim. Legacy summaries remain readable without
references; regeneration requests sources.

Generation groups consecutive rows into passages of roughly 45 seconds or 800
characters and labels each with a short source tag. Before persistence, known
tags become the existing source links using server-owned timestamps; unknown
tags are removed. Passage references retain all transcript IDs and a combined
fingerprint. Resolution still supports older single-row references and marks a
passage stale if any included row changes.

Transcript pages use indexed `(meeting_id, audio_start_time, id)` ordering and
read the count and rows in one database snapshot. The UI fetches metadata and the
first page concurrently; navigation and refetches invalidate earlier responses,
including source-page requests. A synchronous loading guard coalesces duplicate
page requests. Transcript animation tracks the last segment's identity and text,
so refreshing the surrounding array cannot leave an utterance partly hidden.

User template edits are validated and atomically stored as personal JSON files
in the existing template directory. Overrides take precedence over bundled
versions. Deleting a personal template removes it from selection. Resetting a
customized built-in template restores the bundled version. ClawScribe records
removals in its own storage when the template came from a legacy Meetily profile.
The bundled `psychiatric_session.json` resource retains the shipped template ID
`psychatric_session`. The default template uses `summary_preferences.json` and
falls back to `standard_meeting` when the saved template is unavailable. A series
with a missing template uses the current default. Shared template events refresh
Settings and meeting selectors. Structured providers return a template-shaped
`notes_markdown` alongside their existing export fields; old stored outputs use
the standard renderer. Manual summary saves retain source identities and
invalidate the English generation cache. Summary replacement edits inline text,
preserves block IDs/formatting/link destinations, checks its preview snapshot,
and uses the editor's normal undo and save flow.

Meeting saves write only dirty content, preserve later edits while a write is in
flight, and report title failures without claiming success. Summary loads are
scoped to the current meeting. Both the meeting view and the automatic worker
submit a saved meeting ID. The core reads the canonical transcript and its
revision in one snapshot, then checks that revision again when saving notes. The
legacy raw-text command still accepts its original request shape. Automatic
recording summaries require a core-owned opt-in and a configured Built-in AI
model. The import form can explicitly request the same local summary after
releasing the transcription slot. The worker uses saved per-meeting context and
language and emits a notes-ready notification after the result commits, subject
to notification preferences. It records a skip reason when disabled or when
the saved transcript or model needs review. API summary response readers enforce an 8 MiB limit, reject
reported output truncation, and keep cancellation active while reading the body.
Chat and reviewed task polishing share provider configuration resolution.

Summary HTTP providers make at most three attempts for connection failures and
HTTP 408, 429, 500, 502, 503, 504 or 529. Backoff is cancellable, honors
Retry-After up to 60 seconds, and never restarts a full response timeout.
Reported `insufficient_quota` and Retry-After values above 60 seconds are not retried.
Provider error messages are bounded and redact credentials and input echoes.

Built-in summary models use pinned Hugging Face revisions with exact byte sizes
and SHA-256 hashes. Transfers resume from `.partial` files and verify integrity
before promotion to the final filename. Readiness caches successful verification
for an unchanged file; a complete verified model needs no network request.

Speech and speaker-detection downloads use the immutable revisions, exact sizes
and SHA-256 hashes in `speech-model-pins.json`. The shared transfer verifies before
publishing a file. Existing files are hashed on a blocking worker; verification
receipts cache unchanged size, modification time and expected hash across starts.
Changed or mismatched files require verification or re-download before loading.
The default Parakeet v3 Hugging Face mirror is byte-identical to the previous
four-file download. SmoothQuant retains the original export filenames from the
last pinned revision before upstream reorganized those files.

Codex output documents and their processing log live in the meeting folder, or
app data `meeting-outputs/<id>` when no recording folder is set.
Temporary prompt/transcript run files are removed on success, failure or
cancellation. Meeting deletion removes legacy run files, and startup retries
orphan cleanup without blocking local recording.

Meeting deletion defaults to removing recording files after the database commit.
File deletion requires an unshared, marked ClawScribe folder within configured
or supported default recording locations, or app-data restored-recordings, with
no links or junctions in its path.
Users can retain recording files. Export ledgers and temporary Codex runs are
removed either way; any retained folder is reported without undoing database deletion.

Codex meeting turns send `outputSchema`; raw prompts do not. Summary and chat
threads use an ephemeral scratch working directory,
read-only sandbox, no approval escalation, and disabled shell tools. Every turn
reapplies the sandbox and approval policy; unexpected server approval requests
are declined. These overrides also cover legacy home-mode configurations.

Generated headings replace only untouched recording titles or “New Meeting”.
Regeneration preserves manual names and ignores template title placeholders.

Saving a generated summary retries three times with short delays. A persistent
save failure marks the run failed with a regeneration message.

Summary cancellation follows the job token rather than provider error wording.
Startup marks unfinished summary rows failed with an interruption message and
restores the previous saved result, allowing transcript corrections again.

Starting a recording cancels Built-in AI summary jobs before stopping the helper,
with a recording-specific message and the previous summary retained. Other
providers continue independently.
Import, retranscription and speaker detection use the same cancellation path
with an operation-specific explanation before reclaiming the local helper.

The local helper serializes model switches and requests under one exchange lock.
Cancelling a queued request leaves the current generation intact; cancelling the
owner stops the helper before another request can acquire the lock.

Release builds resolve the local summary helper only by exact packaged filenames
beside the executable or in its resource directory. Environment overrides and
workspace lookup are available only in debug builds.

### Summary context budgets

ClawScribe selects the planning budget by provider and model. A compatible
endpoint can use the same model name with different limits.

| Provider or model | Context tokens used for planning |
| --- | --- |
| OpenAI GPT-5.4, GPT-5.5 and listed GPT-5.6/6 Sol or Luna models | 1,050,000 |
| OpenAI GPT-4.1, Mini and Nano | 1,047,576 |
| OpenAI GPT-4o and GPT-4o mini | 128,000 |
| Groq Llama 3.3 70B Versatile and GPT-OSS 120B | 131,072 |
| Claude API models in the catalog | 1,000,000 for the listed Fable 5.2, Opus 5/5.5, Sonnet/Haiku 5.5 and Opus/Sonnet 4.6 models. 200,000 for the listed 4.5 models. |
| Other cloud models, including OpenRouter | Configured context, or 32,768 by default |
| Custom OpenAI-compatible endpoints | Configured context, or 8,192 by default |
| Ollama and Built-in AI | Configured Ollama context or local model registry, capped at 16,384. The fallback is 8,192. |
| Bundled Codex | 500,000 for GPT-6.1 Sol, otherwise 32,768 |
| Claude Code | 200,000 |

Reasoning models and the Claude providers default to 16,000 output tokens.
Other models default to 4,096 for Built-in AI and Codex, or 2,048 elsewhere.
The default is capped at a quarter of the context with a 1,024-token floor for
that cap. A configured output budget takes precedence, subject to the cataloged
model's output limit. Provider references include the [OpenAI API model
catalog](https://developers.openai.com/api/docs/models), the [Codex default for
GPT-6.1 Sol](https://developers.openai.com/api/docs/models/gpt-6.1-sol), and
[Anthropic's model limits](https://platform.claude.com/docs/en/models/overview).

The local helper receives the resolved local context.
After reserving output tokens and 256 tokens, planning converts the remainder
to three UTF-8 bytes per token and subtracts prompt overhead in bytes. Extraction
pieces use their short prompt and at most 1,024 output tokens for non-reasoning
models, or 8,000 for reasoning models (never more than the resolved output limit).
The final report reserves its full template. Structured OpenAI requests carry
the schema once, with an inline schema only for strict-JSON fallback.

Summary status polling has one shared timer owner across meetings. Starting or
finishing one poll keeps other meetings' polls alive; stopped or replaced requests
cannot publish late responses. Missing jobs and completed jobs without saved
content surface retry errors. Status checks do not overlap or expire after a fixed
number of polls. Native status events refresh the open meeting, and a reopened
meeting attaches to the persisted job. The local path retries a failed excerpt
once and keeps successful excerpts in local recovery metadata if the run fails.
An incomplete excerpt set never replaces a complete summary or reaches exports.

Import records the selected, file-modified, or import timestamp as the meeting
date and preserves the import time and chosen date source in meeting metadata.
The core import queue uses the existing single-job transcription slot, yields
to recording, and keeps running through dialog close and navigation. It saves
item status and meeting IDs locally. An active queue blocks update installation
through result publication. Starting a recording can interrupt a running
import before it starts saving, and queued files wait for recording to finish.
After restart, interrupted items with a committed meeting reopen that meeting.
An interrupted cancellation stays cancelled, and other unfinished items need
their original files again. A damaged queue file is preserved in app settings
and a fresh queue accepts new files. Deleting a meeting prunes its completed
import entry. Source paths and picker grants stay in memory. Hosted imports
and retranscription require explicit approval of the selected destination.
The approved fingerprint is checked against current settings and the upload
path checks the cloud opt-in again immediately before sending audio. When
cloud transcription falls back locally, both paths prefer the configured
installed model, then the default Parakeet model, then another installed model.
Retranscription acknowledges a job after it owns the inference slot and returns
the provider and model used for the saved transcript in the completion event.
The core retains the latest run status, and an app-wide listener reports results
across meeting navigation. A recreated window reads the status to restore
progress and cancellation controls for an active run.

## Microsoft Export Persistence

`exports/commands.rs` serializes export owners so separate dialogs cannot race
on the same local history. `exports/ledger.rs` validates the meeting/schema and
atomically checkpoints pending attempts before remote page/task creation, then
checkpoints each result. File writes run on blocking workers. A history read or
write failure stops export instead of disabling duplicate protection.

An interrupted pending attempt becomes `unknown_after_submit` on reload and
cannot be automatically replayed. A failed checkpoint after submission also
requires destination review. This prevents blind retries; it cannot establish
whether Microsoft accepted a request whose response was lost. OneNote cleanup
retains a new section when a page is confirmed or may have been created. See
[Microsoft export recovery](integrations/microsoft-graph.md#export-history-and-recovery).

## Compatibility Boundaries

Some internal names, folders, and environment variables still use Meetily names.
That is intentional compatibility debt for existing recordings and deployments,
not product branding.

Windows is the primary release target. Linux/macOS build paths may exist because
of the upstream Tauri app and model libraries, but release validation currently
focuses on Windows installers and GPU paths.

Microsoft sign-in keeps partially granted sessions connected. Missing permissions
and unavailable exports are shown in Settings; only “Request missing permissions”
opens a consent flow. A declined request retains the session. Without offline
access, sign-in lasts only for the current app run. Export commands check their
required permissions before Graph calls. If a permission is missing, one token
refresh checks for newly approved scopes before reporting it unavailable. Missing
permissions trigger at most one forced refresh per scope per hour; signing in or
requesting missing permissions resets that limit. Calendar views skip calendar
requests when connection status reports Calendar lookup unavailable.

Credential-bearing integration endpoints require HTTPS, loopback HTTP, or an explicit
private-network HTTP opt-in. Legacy private HTTP settings migrate on load. HTTP
requests validate and pin DNS results and disable redirects and proxies. Public
HTTP destinations are rejected on save/send even with the opt-in. Rejected saved
settings remain editable and show an attention message. Tailscale's shared address
range and MagicDNS names are accepted as local, with the same DNS pinning checks.
Settings responses carry `destination_problem` (camelCase for Confluence); this
diagnostic is recomputed on load and is not saved as configuration.
Confluence credentials include their saved origin and cannot be reused against a
different origin; older unbound PATs must be saved again before use.
Confluence status includes its saved base URL and HTTP opt-in, so settings can
restore both without reaching the server or overwriting an edited destination.

Microsoft sign-in has one active flow. Cancel stops its loopback listener and
prevents late completion from restoring a session. Listener polling and bounded
connection reads release the port after cancellation or timeout.

Microsoft refresh results are committed under the session lock only when the
sign-in generation is unchanged and the connection is still active. Sign-out
invalidates that generation and clears memory and persisted credentials under
the same lock, so an in-flight refresh cannot restore a signed-out account.

Microsoft authentication HTTP calls time out after 30 seconds.

A Microsoft token fallback save removes the older keychain entry so the next
load cannot prefer stale credentials over the encrypted fallback.

Microsoft refreshes persist only changes to refresh tokens, account metadata,
tenant, or granted scopes; access-token-only changes stay in memory.

### Summary edits and previous version

Meeting title and summary edits autosave after two seconds of inactivity. Pending
revisions remain owned by a shared draft queue across navigation; leaving a meeting
flushes that queue. Closing the window flushes edits, and quitting waits for pending
writes for up to five seconds. A failed save or timeout opens one native dialog
with Quit (discard pending edits) and Keep ClawScribe open. Choosing Keep preserves
the drafts; stale callbacks cannot complete a later quit attempt. Failed writes
retain the draft and offer retry. Summary generation blocks
edit writes, and regeneration asks before replacing a result marked `user_edited_at`.
A generated replacement removes that marker and retains one `previous_result` with
its timestamp. Restore atomically swaps current and previous results when generation
is idle. These columns are independent of `result_backup`, whose failure and
interruption recovery behavior is unchanged.

Per-meeting summary context is stored in `meetings.summary_context`. Startup
migrates legacy browser-storage values without replacing existing database
context and removes each legacy value only after persistence succeeds. Library
archives include the column; older archives omit it and restore with empty
context. Deleting the meeting removes its context.

Live-transcript IndexedDB copies are removed after SQLite save and library
deletion. Startup cleanup runs once from the root layout and removes only aged
saved copies; unsaved recovery data never expires automatically.

Live bookmarks use the durable recording ID from the folder marker. The meeting
insert attaches pending bookmarks in the same SQLite transaction. Legacy
folder-based bookmarks still attach by path and are cleaned up at startup when
the folder is gone. Per-meeting summary consent is stored in SQLite and included
in library backups. The shared core summary context reads consent and notes in
one query.
Pending notes and consent for an unsaved recording are retained across missing
or moved folders. Storage settings can explicitly remove the reviewed metadata
for one recording ID. The library transaction rechecks the identity, pending
state, and absence of a saved meeting before removing it.

Restored recording outcomes retain whether recovery files were excluded from the
archive. Those meetings direct recovery to the original computer; they do not
recommend retranscribing unavailable audio. Older archives default this flag to false.

Portable archive version 3 writes the four transcript tables to separate
bounded record streams from the same SQLite snapshot as the manifest. Restore
checks the stream entries and reads their rows into the import transaction
with the same schema and meeting ownership checks used by earlier versions.
Custom templates and vocabulary use create-only publication with rollback on
import failure. Calendar series defaults use conflict-safe database inserts.
Daily backups share the manual archive and audio/export locks. Retention uses
a profile-local index and checks file identity before removing a prior ZIP.

A meeting restored without its recording files has no folder to publish to. Its
archived pending file-sync rows are not imported and its file-retry flag is
cleared, because the retry could never finish. Capture gaps and other recorded
outcomes are restored as archived. The restore report lists the meeting as
having unavailable saved audio, independent of those flags.

## Local Knowledge Embedding Foundation

Semantic search is off by default. With the saved opt-in enabled, startup and
repeated enable calls register the local model path without reading the model
files. The first semantic query or indexing input that needs the model checks
the pinned sizes and SHA-256 hashes on the blocking worker before loading ONNX
or the tokenizer. The check yields to foreground work between 64 KiB reads.
Its CPU ONNX model and SHA-256 manifest live under `knowledge/`; explicit
downloads use the existing resumable transfer registry.
The embedding-space identity includes the model revision, both artifact hashes,
tokenizer version, prefixes, pooling version, and CPU loading policy. The session
loads the exact float32 artifact with graph optimization and weight prepacking,
and without the CPU memory arena, whose reserve would exceed the worker memory
gate. It is constructed before the tokenizer to avoid overlapping retained
tokenizer allocations with transient model loading. The loading-policy text
still names the earlier unoptimized session: both produce the same vectors
within rounding, and a new text would index every library again. Inference handles one input
at a time with two intra-op threads and sequential graph execution. Inputs are
bounded to 1,024 UTF-8 bytes for questions and 512 model tokens including
prefix/special tokens for both queries and passages; oversized inputs fail
rather than truncate. The indexing layer separately limits chunk bodies to
320 tokenizer tokens with 48 body tokens of overlap.

Knowledge calls own the shared job and native permits until the blocking call
returns. Foreground recording/import claims cancel knowledge first and prevent
new knowledge claims while waiting up to two seconds; local-summary preemption
retains its existing behavior. Index notifications coalesce by source revision
in a 32-entry queue; a full queue reports busy so persistent indexing can retry.
The resident model unloads after 60 seconds idle. A successful integrity check
stays in memory for that activation, including across idle reloads. Disabling
semantic search or exiting discards it. This proof assumes the files stay
unchanged within the activation. Explicit verification or repair suspends model
use, rehashes installed files even when their sizes match, and replaces the
in-memory proof on success. A failed check leaves index jobs available for
retry after repair. Provider/inference errors carry categories only, without
source text or raw native responses.

The manual knowledge input of the summary regression workflow runs on the
configured trusted runner, using an exact reviewed commit. Ordinary regression
runs never download embedding models. Its acceptance option independently
computes PyTorch/model-card reference vectors from pinned artifacts, then tests
ONNX parity, peak incremental process memory and cold/warm recording preemption.
Synthetic fixtures and reference scripts are public; models, reference vectors,
Python environments, and benchmark output stay on the runner. The acceptance
gate must pass on the designated runner before dependent indexing work proceeds.
This foundation does not expose semantic search to users.

The tokenizer is pinned to Apache-2.0 `tokenizers = 0.21.4` with default/network
features disabled and the Rust regex implementation selected. ORT stays at the
existing locked `2.0.0-rc.10`. Dependency validation uses the supported stable
runner toolchain: the repository's declared Rust 1.77 floor is already older
than ORT's Rust 1.81 and existing `time`/`serde_with` Rust 1.88 requirements.
This change does not claim compatibility with Rust 1.77.

### Canonical knowledge indexing and retrieval

The knowledge backend uses an additive SQLite migration to seed a stable source
for every saved meeting, including empty meetings. Canonical transcript changes
advance the source revision, immediately invalidate semantic publication and
coalesce one durable job. Speaker, timing, row identity/order and moves between
meetings participate in invalidation. SQLite FTS5 projects only the changed row
inside the existing transaction; model tokenization and inference run in the
background. FTS deletion is explicit because virtual tables do not inherit
ordinary foreign-key cascades.
The FTS physical row ID matches the canonical SQLite transcript row ID, so
per-row updates and deletions use point lookups rather than scanning the full
FTS table. A `scope` column holds one token per meeting (`m` followed by the
lowercase hex of the meeting ID) with weight 0 in the configured rank, so a
question about up to 32 meetings is matched and ranked inside the index. Larger
scopes take the best ranked rows from the index first and widen the ranked read
until 64 in-scope rows are found or the matches run out. Removing a meeting
source deletes its remaining rows through that column. Migration
`20261216120000` rebuilds the table in place for up to 100,000 transcript rows;
larger libraries are filled after start in 5,000-row write transactions with a
progress marker in `knowledge_settings`, so an interrupted fill resumes and
never adds a row twice. Evidence identities continue to use canonical transcript IDs and
spans, independently of that physical projection.

FTS indexes current speaker labels in their own column. Speaker-only hits return
real transcript spans with visible speaker metadata; semantic bodies remain
canonical transcript text. Speaker renames invalidate both lexical and semantic
generations. Document sources have separate attachment ownership and canonical
extracted blocks. The same bounded reader and worker index both source kinds.

One worker starts after the installed database pool is available, across normal,
fresh and legacy-import initialization. It polls durable jobs even if a bounded
notification was dropped. Publication and cleanup compare both source revision
and indexing generation under a write transaction. Reindexing the same revision
therefore supersedes older work. Recording contention, disabled indexing,
cancellation and superseded jobs do not consume the three real-failure attempts.
The worker borrows the existing scheduler tokenizer inside bounded calls; it
does not retain a second tokenizer or a handle across recording backoff.
During a meeting rebuild, the last 64 distinct complete short passages (up to
96 UTF-8 bytes each) can share a vector when the text bytes match exactly.
Each occurrence has its own canonical chunk, fingerprint, position and rank.
A vector alias points to an owned vector from the same source, revision,
generation and embedding space. Existing per-row vectors remain readable.
Rebuilding an index preserves the source revision and citation identities.

Keyword evidence uses exact canonical UTF-8 windows of at most 2,048 bytes with
at most 128 bytes of overlap. Semantic bodies use at most 320 model tokens and
48-token overlap, with prefixes/special tokens separately checked against 512.
Evidence identities hash source/revision, canonical row/span and a fingerprint
including current speaker and time metadata. They do not depend on derived
cache rows. Titles and meeting dates are joined from current metadata.
FTS selection carries the original source, revision and generation into
materialization; a moved or replaced row is rejected as superseded. Canonical
row pages contain IDs only. Bodies and complete speaker/timing metadata use
16 KiB incremental SQLite reads, with hashing and keyword matching on one
bounded blocking reader. Each reader owns its connection, read transaction,
locked handle and BLOBs until completion or acknowledged cancellation, and
releases them before model inference or writes. Connection acquisition, identity
lookup and locked-handle setup check cancellation/foreground priority at
five-millisecond intervals while pending. Shared inference admission is acquired
only for synchronous native work after setup, and is released before transaction
completion awaits. Setup cancellation follows SQLx ownership/rollback; an active
BLOB still closes in its owning blocking worker. Active background reads register
their cancellation token with foreground priority under the same lock as job
admission. The worker-owned guard retains that marker until the shared job permit
is released, even if the async waiter is aborted. Recording's existing bounded
preemption wait therefore recognizes active readers as well as embeddings;
another user recording still receives an immediate busy response. Recording prevents background
reads and preempts them between windows; keyword reads remain available.

The reusable canonical reader is `knowledge::store`: carry a `SelectedRow`
(source, owner, revision and generation) from scoped selection, then use
`locate` for a keyword span or `materialize` for a known canonical span. Each
call rechecks that identity within its own read transaction; callers must
still recheck their frozen scope before persisting an answer. Background
indexing uses `row_ids_page` (32 IDs) and `body_window` (16,384 bytes).
No caller receives a database handle or retains one across provider work.

A keyword scan retains one 16,384-byte UTF-8 input, a folded-string capacity
of at most 49,152 bytes and an offset-map capacity of at most 49,152 pairs
(786,432 bytes on the supported 64-bit runtime), independently of row length.
Its 4,096-byte scan overlap covers the bounded query across read boundaries.
Hashing retains one 16,384-byte metadata input plus the passage; JSON escaping
streams directly into SHA-256. Display strings add at most 3,072 bytes per
passage. Indexing can temporarily retain both a passage and its inference
input copy (at most 32,768 bytes combined); tokenizer/model allocations are
separate existing runtime costs. These bounds cover canonical content and
metadata buffers, not SQLite's cache, canonical IDs, frozen scope lists or
the already bounded candidate/vector collections.

The native boundary uses the existing resolved SQLx 0.8.6 and libsqlite3-sys
0.30.1, now pinned exactly as required by
[SQLx's locked-handle API](https://docs.rs/sqlx/0.8.6/sqlx/sqlite/struct.LockedSqliteHandle.html#method.as_raw_handle).
[SQLite incremental BLOB reads](https://www.sqlite.org/c3ref/blob_open.html)
also support TEXT values and avoid whole-value copies from SQL substring/cast
expressions. BLOB handles close before their SQLx guards and transactions.
No SQLite or model runtime version changes accompany this dependency edge.

Archive literal search (`knowledge/store/literal.rs`) finds candidates through
contentless trigram indexes of titles and transcripts and confirms each on the
canonical text. The check compares two folds of the Unicode-lowercase text: a
base fold (ß as ss, ä/ö/ü as a/o/u) against the same fold of each term, and a
spelled fold (ß as ss, umlauts kept) against the term with ae/oe/ue written as
umlauts or umlauts written as ae/oe/ue. Highlights map folded matches back to
canonical byte offsets. The index anchor for each term is an FTS5 expression of
up to eight spellings of its most selective stretch; anchors of all terms are
combined with AND. Anchors use only characters that SQLite's trigram tokenizer
folds exactly like the app (a test checks every case pair against the bundled
SQLite); others, and terms under three characters, fall back to the bounded scan.

Display speaker, title and date strings are each capped at 1,024 UTF-8 bytes,
with `metadata_truncated` explicitly marking incomplete previews. Complete
canonical metadata is streamed into the existing evidence fingerprint format;
internal ordering and scope checks use authoritative values. Answer prompts
must label incomplete metadata rather than infer facts from clipped labels.

Library scope requires selected meeting IDs, project/date/untagged constraints,
or explicit `all_meetings`. Unicode-lowercase tag equality and Any/All/Untagged
semantics match the library. Scope resolves before ranking and can be frozen and
rechecked on a caller-owned SQLite transaction. A frozen scope never acquires
new meetings. Explicit document UUIDs are separately frozen and checked against
attachments belonging to these meetings before ranking and before delivery.
Live scopes use recording-owned finalized segments through a separate ephemeral
answer branch; archive search does not accept Live scopes.

`knowledge_search` accepts a scope, query, document IDs and `keyword`/`hybrid`
mode. It returns actual mode, index status and canonical passages. Questions are
limited to 1,024 UTF-8 bytes. Quoted lexical queries and a local cosine scan each
retain at most 64 candidates. SQLite finds the eligible sources once. One blocking
worker then steps through the published vectors of each source on a single
connection and scores them in place, without copying rows; dropping the request
stops the scan. The build gives each SQLite connection its own page cache (see
the root `.cargo/config.toml`). Materialization still
rechecks scope and canonical fingerprints. RRF uses constant 60 and returns at most 12 passages.
When multiple current indexed sources are eligible, the semantic heap keeps
at most three candidates per source. A sole eligible source retains all 64
slots. This limits single-source crowding without merging or deleting stored
passages; lexical selection retains its full budget. Actual hybrid mode requires
current vectors inside the selected scope.
Lexical rank transfers to a published semantic chunk only when that chunk
covers the complete match. Containment deduplication stays within one source
revision and preserves distinct dated meetings. Missing models or recording
contention return keyword results with a visible fallback reason.

Run `node scripts/benchmark-meeting-retrieval.mjs` to compare SQLite query
plans and vector reads before and after the change, with 240 synthetic meetings
and 144,060 candidate rows. The benchmark also checks vector alias backfill and
the number of embedding inputs a rebuild can avoid for repeated short rows.
Real model inference and installed-app playback are checked separately.
The saved semantic opt-in is distinct from runtime readiness. Settings show
installation and verification separately. Index status distinguishes a pending
or active check from a failed check. Once the worker discovers missing or
invalid files, semantic requests fall back with `model_unavailable`.

The command surface also includes `knowledge_index_status`, `knowledge_reindex`,
`knowledge_cancel_index`, `knowledge_model_enable`, `knowledge_model_status`,
`knowledge_model_download` and `knowledge_model_cancel_download`. Semantic
enablement is an explicit persisted preference, initially off; a missing model
never triggers an automatic download. These backend commands precede the
meeting-intelligence UI and do not change the existing archive search UI.

The guarded manual workflow has a separate retrieval-acceptance switch. It runs
production indexing and end-to-end searches over 10,000 distinct synthetic
passages and 30 fixed English/German queries, including nonlexical paraphrases,
cross-language questions, identifiers and project/date conflicts. It reports
bulk insertion/coalescing, indexing time, process-memory growth, top-five recall
and warm p95. Models and measurements remain local to the designated runner.

### Local reference ingestion

The document commands stage an explicitly selected PDF, DOCX, TXT or Markdown
file under an app-owned generated ID. Original filesystem paths are neither
stored in the database nor returned in attachment metadata. Extraction starts
in an early application child mode, before Tauri plugins or the single-instance
guard, and requires a parent handshake after Windows Job Object assignment.
The hidden child has a 512 MiB process-memory limit and a 10-second extraction
deadline. Cancellation, recording preemption and abandoned callers terminate
and reap the child before its recording admission lease is released.

Inputs are limited to 25 MiB, extracted UTF-8 text and the IPC envelope to
2 MiB each, PDFs to 500 actual pages, DOCX decompression to 32 MiB and each XML
part to 5 MiB. JSON anchor overhead can require splitting a document near the
text limit. Encrypted PDFs and PDFs without a text layer fail visibly; OCR is
unavailable. DOCX table paragraphs retain their document-order anchors,
including the positions of empty paragraphs. XML DTDs are rejected and external
relationships are never fetched. Extraction uses pinned MIT-licensed
`lopdf` 0.34.0 and `quick-xml` 0.37.5 with the existing ZIP implementation.

Canonical originals, extracted blocks and meeting attachment relations are
separate from derived search chunks. Database publication occurs only after
successful extraction and staging. Failed/cancelled imports remove the
unpublished copy. Identical content is shared across attachments; detaching one
meeting preserves the document, while explicit deletion removes its source and
uses the existing dependent-conversation invalidation triggers. The ingestion
command queues indexing; document retrieval and UI selection use the same
canonical source identities.

`frontend/scripts/test-reference-documents.ps1` executes the actual production
document modules in a small test driver on the designated runner. It builds a
local child from the same dispatcher, so timeout, cancellation, memory limits,
real PDF pages, DOCX tables and database upgrades are exercised without linking
the unrelated desktop/transcription stack for every test iteration. The full
native checks still compile and test the application integration.

### Saved conversations and canonical citations

`knowledge_ask` accepts a globally unique request UUID, a durable meeting or
library owner, and the same explicit scope used by search. The backend resolves
the configured provider/model, freezes the selected meeting IDs, and saves one
user turn before generation. A completed retry with identical inputs returns
the same assistant message; reusing an identity with different inputs fails.
Cancelled or invalidated requests cannot accept late output. Startup marks
interrupted requests without automatically resubmitting them.

Prompts contain bounded JSON sections for the question, eligible prior turns,
transcript evidence, and explicitly selected reference documents. Live answers
use their recording-scoped branch described below. Small
selections can use complete canonical rows to retain short replies and dated
contradictions: at most eight meetings, fewer than 32 rows per meeting, 64 rows
overall, and 2,048 bytes per complete row. Larger selections retain bounded
search results. Context limits can still omit whole rows; answers must qualify
incomplete evidence. Source text and metadata are untrusted data. Clipped
metadata is explicitly marked incomplete.

### Recording-scoped live assistance backend

Both recording start paths allocate a fresh UUID and increasing native recording
generation within the app process after admission and validation. The manager
and transcription producer capture the same pair before emission. Generation
metadata uses a
canonical positive decimal u64 string so JavaScript never rounds its ordering;
checked exhaustion rejects startup without retiring an existing producer.
Start/Stop events, recording-state reload metadata and live snapshots carry the
pair. Stop captures its own pair before cancellation and drain, rather than
reading a later producer when the stopped event is emitted.
Producer ingestion preserves partial/final status: only non-empty finalized
segments enter live context, including short, low-confidence responses. A failed
start clears only its own session. The snapshot comes from the backend manager,
with finalized-through recording time, transcript availability, and capture or
transcription backlog/incompleteness. Context is a fixed window (not a setting)
of up to ten minutes of recording time ending at the finalized-through time,
capped at 1,024 segments and 256 KiB; segment bodies are at most 2,048 UTF-8
bytes. The window is shorter early in a recording or when a cap applies; capacity
truncation is disclosed.

`knowledge_ask` accepts matching Live owner/scope IDs and one request UUID. It
permits one request per recording in flight, limits setup through delivery to
30 seconds, and uses the configured text-provider adapter. Built-in AI is
unavailable during capture and suggests asking after recording. Live retrieval
is lexical: it loads no local embedding or answer model. Optional
`live_reference_scope` must name saved meeting IDs explicitly; document IDs use
the existing canonical attachment and evidence checks. Selected evidence is
rechecked before dispatch and delivery. Replies include `live_context` with
the snapshot's session ID, finalized-through time and incomplete status; prompts
must not describe delayed finalized text as the current moment.

Live text sharing is a remembered setting, off by default, exposed by
`knowledge_live_sharing` and `knowledge_set_live_sharing`. Serialized persistence
and consent revisions prevent stale reads from reversing revocation. A failed
write remains visible and disables sharing for the current app session. Document
sharing stays separate and in memory for each Live owner. These permissions are
not part of portable archives. Every dispatch and delivery rechecks consent.

The first Stop transition invalidates the live session and signals request
cancellation synchronously. Stop never awaits provider cleanup, knowledge
configuration, index work, or live history persistence. The existing provider
supervisor retains resources until actual cleanup completes. Producer IDs and
request validation discard old results after Stop or another recording starts.
Live requests and bounded conversation history are held in memory and cleared
on Stop. An explicit save accepts the current native session and its completed
answer ID. It saves the answer, provider, finalized-through time, and cited
live excerpts as a recording note under the durable recording ID. The recording
handoff attaches those notes in the transaction that saves the meeting. Related
saved documents and transcripts are stored as locators and checked at access.
Background indexing pauses during capture, and the existing recording admission
gate preempts document extraction and blocks local inference.

`LiveAssistanceProvider` is mounted once in the root layout, inside shared
recording/configuration providers and outside route lifetimes. Its production
`createLiveAssistanceStore` owns the two recording event listeners, one metadata
poll lane, explicit requests, reference selection and consent. Route/panel
subscribers use `useSyncExternalStore`; they add no transcript listener. The
store reads `knowledge_live_snapshot`, retains only finalized-through and
availability/incomplete metadata, and submits native session/scope identifiers,
never frontend transcript bodies. Snapshot, reference and consent operations
have separate guarded revisions; late session/request replies are rejected.

The recording context exposes a synchronous lifecycle subscription. Calling
`setStatus(STOPPING)` clears the Live owner before a React render or the eventual
`recording-stopped` event. It abandons pending UI work and sends cancellation
without awaiting it. Unmount releases listeners, including registrations that
finish after cleanup. UI history is capped at 32 answers and 64 KiB serialized;
it is cleared at Stop and never written to durable history.

The recording context and live store share exact decimal generation validation
and order native producers before handling Stop. Delayed events and captured
older snapshots cannot replace the current owner while canonical validation is
pending. Promotion requires a matching snapshot UUID and generation. Each owner
retains bounded current/validated identities, one stopped generation and one
coalesced newer candidate; it does not accumulate retired UUIDs or pending checks.
The live store shares one snapshot invocation lane across event checks, polls
and reloads. Current native Stop clears its pending adoption synchronously even
before the recording context's callback. The context's first Stop subscription
also clears assistance immediately. Duplicate starts preserve the current pause
state, and later canonical reloads can recover a fresh producer.

The collapsible Home panel sits within the existing transcript scroll view,
preserving recording controls and the global recording health banner. Ask,
Summarize the last 10 minutes and List open questions are manual actions with one flight and
Cancel. Current metadata stays visible while collapsed; each answer retains its
own finalized-through/incomplete snapshot and actual provider. Saved meetings
and documents require explicit selection. The remembered live-transcript switch
is shared with Memory settings; document sharing is scoped to the active session.
Built-in AI and audio-only states explain how to continue in the saved meeting.
Sources resolve through the existing canonical evidence API and expire with
their live context. No new capture path, embedding lane or automatic request is
introduced.

Installed provider, navigation, visual/keyboard, dual-source recording and
comparable two-hour enabled/disabled performance acceptance with Live assistance
remain pending. Helper/native regressions do not establish those physical checks.

Each request owns its ordered `[K1]` evidence map. Generated answers are asked to
use independent tags, such as `[K1][K3]`. The backend also recognizes comma
groups (`[K3, K1]`) and ascending inclusive ranges (`[K1-K4]`), with optional
whitespace around tokens. Each ordinal must have one to three digits, no
leading zero, and an entry in that request's map. Groups are bounded to 64
entries and 1,024 bytes. Mixed comma/range syntax, nested brackets, malformed
groups and groups with any unknown ordinal are rejected as a whole. Unknown
tags never become links. The answer text and original map order are preserved;
renderers must use this grammar and the backend's `cited_tags` allowlist, then
resolve each link before navigation.

Short replies may carry explicit preceding-question context. Before dispatch,
the backend verifies both complete canonical rows are already selected, share
the frozen meeting and source revision, and are immediate neighbors in canonical
`timestamp,id` order. The predecessor must end in `?`; the nonempty reply must
be at most 64 UTF-8 bytes and must not itself end in `?`. Partial, stale,
unselected and nonadjacent rows cannot establish the relation. This is positional
context, not a new factual decision or additional retrieved evidence.

The optional `EvidenceDisplay.preceding_question_tag` persists that one
request-local ordinal with the original evidence snapshot. `cited_tags` and raw
answer content remain exactly the literal model citations and text. The reply's
`context_links` separately exposes `{kind: "preceding_question", cited_tag,
context_tag}` for a cited reply. Render the additional link visibly as preceding
question context and resolve its original map entry, alongside literal links;
do not imply that the model emitted it. Old history defaults to no context
relation. Read/restore reject invalid bounds, self-links, chains, cross-source
or revision relations and invalid spans. Restored context remains historical
and cannot promote a stale reference to current navigation.

`knowledge_resolve_evidence` reads the current bounded canonical passage
and checks source revision, content/metadata fingerprint, transcript ID, exact
UTF-8 span and audio offset. Only a current result supplies a navigation target.
The additive `navigation` field supplies `meeting_id`, `transcript_id`, the
current `transcript_index`, and nullable recording-relative `start_seconds`.
The position lookup uses the paginator's `audio_start_time,id` ordering and
rechecks source revision/generation in the scalar query. Stale/missing/invalid
results have no navigation target. The UI never derives a page from rank,
timestamp, historical IDs, or UTF-8 byte offsets.

The meeting-memory frontend has one native wrapper (`knowledgeService`) and
one generation owner per search/conversation surface (`useKnowledgeSearch`).
Meeting-only chat uses its meeting owner. Expanded chat explicitly creates or
selects a durable library owner; toggling back restores the meeting history and
retains the selected library owner for the next expansion. Owner changes invalidate
pending work before late results can enter the new view. All-meetings mode clears
the frontend ID restriction while retaining project/date/untagged filters and the
UI's saved selection. The backend still intersects explicit ID restrictions.
Synchronous pending guards retain a UUID through answer and durable-history
reconciliation. Scope, owner, query cancellation, and unmount invalidate awaited
search, ask, history, clear, resolver, route, reveal and player stages. The
meeting route receives a bounded ephemeral token with no transcript content or
file paths in its URL, then re-resolves before using the existing paginated
reveal/player callbacks. Group menus preserve the raw displayed citation group
and every original ordinal. Literal links require the backend allowlist;
separately labeled context links validate both map entries and resolve both
canonical references independently. Dismissing an evidence preview returns focus
to the citation or search result that opened it. Meeting memory scrolls the
sources and conversation together with the composer below. When the card has
22 rem or less of vertical space, the header, sources, conversation and
composer share one scrollport. At short heights the meeting detail view
scrolls its header and playback strip with the review panes, keeping a cited
transcript row reachable. The production-export browser test exercises short
and tall layouts. Native installed clicks remain a manual acceptance gate.
Derived chunk IDs and SQLite rowids are never citation identities. Saved title,
date and speaker labels describe the original answer snapshot. Editing a title
or meeting date advances the source revision, invalidates pending answers and
requeues semantic indexing; keyword retrieval remains available during rebuild.

Prior turns enter a new prompt only when their frozen scope is contained in the
current selection and every source dependency is current. Historical tags are
neutralized so they cannot refer to the new request's map. Normalized dependency
rows cover inherited context as well as newly selected evidence. Source checks
run immediately before dispatch, during generation, and within the final write
transaction. Deleting a source redacts dependent turns before removing its
associations. Clearing a meeting removes legacy and new history together and
signals its pending requests to stop.

Configured text generation uses one absolute deadline across setup, queueing,
retries and reads: HTTP 300 seconds or the compatible endpoint's configured
duration, bundled Codex's configured duration with its 30-second minimum, and
Built-in AI 900 seconds. The existing text helper delegates to the cancellable
path. Reply metadata names the backend-normalized dispatched provider and model;
it does not claim to observe a gateway's internal model routing.

A bounded supervisor retains each operation when its caller disappears. Stop
signals cancellation without requiring the UI to await cleanup. Cleanup has a
separate five-second reporting allowance; expiry reports quarantine and does
not release a live child's exchange or inference admission. The local helper
rejects reuse while quarantined. Codex cleanup owns only that request's child
and bounded readers. Ownership ends after actual reap; runtime pins, executable
discovery and credential/profile boundaries remain unchanged.

Version 1 portable archives include authoritative owner, request, message,
evidence and dependency rows in dependency order. They omit semantic caches.
Restored citations preserve their canonical identities but are explicitly
historical, even if newly created source revision counters match their old
values. Readable restored history is excluded from future prompts until fresh
evidence is established. Source counters are never rewritten to make a
historical reference appear current.

These native conversation commands precede the meeting-intelligence UI. The
guarded answer-acceptance workflow uses a fixed invented corpus, an isolated
validation profile and the catalog-pinned Built-in AI model. Its bounded public
synthetic step summary contains actual first-attempt answers and prompt/evidence
records for factual review. Ordinary diagnostics contain outcome metadata only;
model binaries and generated evaluation files are not uploaded or committed.

The manual synthetic answer review job has narrowly scoped Check Run write
permission. It publishes bounded batches of the invented fixture, exact prompts,
actual responses and canonical resolutions for independent factual review, and
keeps the same report in its step summary. Ordinary validation jobs remain
read-only. Reports are neutral until factual review; they are never diagnostic
logs, repository files, Actions artifacts or cache entries.

Completed identical requests validate the saved immutable inputs and return their
original answer before resolving current provider settings or credentials.
Cancellation signals the active operation immediately, before database access.
Terminal status persistence shares the existing overall cleanup allowance; if
storage remains busy, the caller receives a cleanup error and the bounded
request registry retains ownership until that write finishes. Caller drop uses
the same retained cancellation ownership.

Answer instructions distinguish an established action from an unassigned owner
or missing deadline, require original and replacement source citations when
comparing dated changes, and pair short answers with their question anchors.
A later incomplete reopening cannot establish suspension or a replacement
outcome. Actual-provider factual review remains separate from structural
citation and persistence checks.

## Reference document context and portable archives

Selected documents supplement a saved meeting or frozen library scope; an
attachment outside the selected meetings is rejected. Keyword candidates share
the global 64-row budget across transcript and document FTS projections.
Semantic candidates use the existing vector scan, global heap and source
balancing. Answers additionally reserve bounded matches for selected references
so transcript matches cannot silently erase document context.

Document evidence carries actual page/paragraph anchors and a canonical block ID
and UTF-8 byte span. Materialization uses the existing 16 KiB incremental reader;
its fingerprint includes original metadata, anchors and selected text. Resolution
works without derived chunks and returns a document preview, never transcript or
audio navigation. Reference import time is labeled `added_at` in prompts and is
not treated as the meeting date or a statement in the document.

`knowledge_document_permissions` persists explicit permission per saved
conversation owner. It defaults off, is excluded from backups, and is required
for every non-Built-in AI provider, including configurable Ollama endpoints.
Disabling permission signals active owner requests; dispatch, generation
monitoring and final persistence also recheck it. Prior turns are eligible only
while their selected document dependencies and revisions remain inside the new
frozen scope. Saved history remains readable after deselection.

Archive version 2 adds original-file references and canonical document metadata,
blocks and attachments. Originals use generated relative names, bounded streaming
copying and SHA-256 verification before publication. Restore preserves independent
attachment ownership, safely remaps conflicting identities and leaves restored
citations historical. Original-file publication is guarded through the actual
transaction outcome; rollback removes only newly published files. Derived caches,
models, credentials and sharing permissions are never portable archive content.
Version 1 archives remain readable.
