# Provider updates on Windows x64

Open **Settings → About → Provider updates** or choose **Provider updates**
in Summary settings with Codex, Claude Code or Antigravity selected. Only
copies installed by ClawScribe appear here, and every version shown belongs to
one of those copies. Each row says which installation ClawScribe uses:

- **In use**: ClawScribe runs its own copy. Update it here.
- **System copy**: ClawScribe runs a tool you installed yourself. Update it
  through its original installer or package manager. The panel does not show
  its version or offer updates for the unused ClawScribe copy.
- **Could not confirm**: ClawScribe could not tell which copy it would run.
  You can still update the ClawScribe copy.

With automatic update checks enabled, ClawScribe checks local file metadata
once per session, shortly after startup. If the window is hidden in the tray
or minimized, the check waits until you open it. A notification appears when
a copy in use has an update, or when a ClawScribe copy cannot run and no
system copy is known to replace it. **Settings → About** shows how many tools
need attention after the notification closes. The startup check does not look
for a system Codex, so it can ask you to review a broken ClawScribe copy even
if you use your own. Opening the panel verifies both the managed Codex copy
and any fallback it needs. If a network folder comes first on the Claude Code
search path, the panel leaves the source unconfirmed to avoid contacting it.
An invalid saved Program path must be corrected or cleared in Summary settings.
Paths inside ClawScribe's tools folder use the newest verified managed copy.

Choose **Review** in the notification to verify the files. You can also open
the panel manually with automatic checks off. The startup check can miss
damage that leaves file sizes and folders unchanged. Opening the panel runs
full verification. Neither check runs a CLI, signs you in or contacts a
vendor.

- **Update** downloads the version approved for this ClawScribe release.
- **Repair** downloads a fresh copy if no recognized copy passes verification.
  This includes copies from older ClawScribe releases with an unknown version.
  ClawScribe prefers its own verified Codex over a system copy, so repairing
  Codex switches to the repaired copy. Claude Code and Antigravity keep using
  a system copy when one is available.
- **Check again** repeats verification, including after a failed download.

ClawScribe checks the download before activating it. A previous verified copy
can still run if the new download fails. Older version folders remain on disk
and use additional space. The installer leaves system tools and PATH alone.

Sign-in is separate from installation. Follow the instructions for
[Codex](../codex-runtime.md), [Claude Code](claude-code.md) or
[Antigravity](antigravity.md) in Summary settings. The managed Claude Code
and Antigravity sign-in windows time out after ten minutes. Retry from
Settings if the process closes before you finish.

## Maintaining the approved versions

The **Provider version review** workflow checks vendor metadata weekly or on
manual dispatch. A newer release or a failed lookup marks the run as failed.
Review the job summary in GitHub Actions. Notifications depend on your
Actions notification settings. The workflow never downloads executables or
edits the repository. Desktop users see newly approved versions after they
install a ClawScribe release containing those versions.

1. Check vendor release notes, package integrity and Windows publisher
   signatures. Review protocol, credential storage and licensing changes.
2. Update the version, URL, sizes and digests in
   `frontend/src-tauri/src/summary/cli_install.rs` or `codex_provider.rs` and
   `codex_provider/runtime.rs`. Keep the prior verified files and their actual
   directory layout in the fallback definitions. Update download sizes in
   `InstallProvider.tsx` and the relevant provider documentation.
3. Put vendor downloads named `claude.exe`, `agy.exe` and `codex.tgz` in a
   temporary directory outside the checkout. Set `CLAWSCRIBE_CLI_FIXTURES`
   to that directory. Run
   `cargo test --locked -p clawscribe --features windows-gpu --lib verify_release_cli_fixtures -- --ignored`
   to verify the binaries and extracted Codex files against the new pins.
4. Run provider and UI tests. Check sign-in, model selection, summaries,
   meeting chat, an upgrade from the prior version and recovery after a failed
   download before release.
