# Claude Code

Uses the Claude Code you installed and signed in to. Your Claude plan's limits apply.

Claude Code is an optional summary and meeting-chat provider. It is separate from
the existing Claude API-key provider. Claude Code sends the selected meeting text
to its service; this provider is not offline inference.

## Setup

1. Choose **Claude Code** in Summary settings. Use an existing installation or
   choose **Install Claude Code** on Windows x64 to download the verified
   Anthropic executable into ClawScribe’s local tools folder.
2. For a managed copy, choose **Sign in with Claude Code**. ClawScribe opens
   `claude auth login` in a separate window and checks status after it finishes.
3. For an external installation, run the exact sign-in command shown in
   Settings in PowerShell on Windows or a terminal on macOS and Linux.
   Select **Check again**.
4. When ready, choose **Sonnet** (default), **Opus**, or **Haiku**. Claude Code
   resolves these aliases for your account. Save settings before generating notes
   or chat.

Claude Code handles credentials. ClawScribe never asks for a Claude token or
reads Claude credential files or the keychain. It downloads the optional CLI
separately. See [Provider updates](provider-updates.md) for updates and repairs.
This integration is not endorsed by Anthropic.

## Program discovery and status

The program is found through `PATH`, respecting supported Windows `PATHEXT`
executable/shim extensions in order, then the native installer location
`%USERPROFILE%\.local\bin\claude.exe` on Windows or `~/.local/bin/claude` on macOS
and Linux. ClawScribe then checks its verified managed copies. Empty and relative PATH entries are skipped to avoid launching a
program from an incidental working directory. Under
**Advanced → Program path**, the full path to an existing program overrides
discovery. Windows accepts `.exe`, `.com`, `.cmd`, and `.bat` files; macOS and
Linux require an executable file. Leave it empty to restore discovery. Invalid
paths show an error. Advanced settings are also available when the program is
missing so a mistaken path can be repaired.

**Check again** runs only `--version` (10-second limit) and `auth status --json`
(15-second limit). It does not generate text. Status shows the version and a
recognized plan label, never an email or account identifier. The separate
account review for automatic notes reads `email`, `orgId`, `orgName`,
`authMethod`, and `apiProvider` from the same JSON, stores only a hash and a
display label, and repeats the check before each automatic generation. A
status without an e-mail address or organization ID is not treated as an
account. Whether every Claude Code version reports these fields has not been
verified against a real installation. Unknown auth JSON
fails closed. The parser currently accepts explicit `loggedIn` or `authenticated`
booleans at the top level; a false flag wins if they conflict. Optional
`subscriptionType` or `plan` labels are restricted to known subscription names.

Claude Code still loads your own memory files (`CLAUDE.md` in your profile) and
user settings, which can influence summaries. ClawScribe does not read or change
these files or settings.

## Execution and limitations

- Text only. Sonnet, Opus, and Haiku use a 200,000-token context allowance and
  reserve 16,000 tokens for output because the CLI resolves the alias and sets
  the generation limit. Transcript chunking, language processing, and chat evidence
  budgets continue to apply. There are no user file or audio attachments, tools,
  slash commands, hooks, or MCP tools.
- Each request uses print mode with JSON output. The user prompt goes through
  stdin; system instructions are written as UTF-8 to a file in the request's
  temporary directory and passed with `--system-prompt-file`. Process arguments
  contain only fixed options, the allowed model alias, and the temporary file
  path. Neither prompt is placed on the command line, including for long prompts.
- Each child starts in a fresh temporary directory containing only that system
  prompt file and a small marker file that names ClawScribe as its owner.
  ClawScribe removes the directory after the child has been reaped. At startup
  it also removes marked directories left behind by a ClawScribe process that
  has ended, for example after a crash. If that process ID is in use again, the
  directory is removed once it is older than one hour.
  The directory is not an OS sandbox.
- Claude Code does not receive ClawScribe's saved Anthropic API key. Inherited
  `ANTHROPIC_API_KEY`, `ANTHROPIC_AUTH_TOKEN`, `ANTHROPIC_BASE_URL`,
  `CLAUDE_CODE_OAUTH_TOKEN`, `CLAUDECODE`, and every `CLAUDE_CODE_*` variable are
  removed, case-insensitively. The rest of the environment is retained.
- Requests time out after 300 seconds, including a compatibility retry. Cancel
  kills and reaps the owned child. Windows processes are hidden and assigned to
  a kill-on-close job so their descendants are terminated too. After the direct
  child exits, output pipes get up to two seconds to drain; a descendant holding
  a pipe open cannot postpone the result until the request timeout.
- Windows `.cmd` and `.bat` shims use the system `cmd.exe` with AutoRun and delayed
  expansion disabled. Arguments are individually encoded, including empty tools,
  JSON, quotes, percent signs, and paths with spaces. Shim paths containing shell
  expansion characters are rejected. Paths with spaces and non-ASCII text are
  supported. Both prompt texts retain their line breaks and special characters
  through native executables and command shims.
- If an older CLI reports that `--no-session-persistence` is unknown, ClawScribe
  retries once without that option. That version may retain its own session data.
  Upgrade Claude Code to retain the intended no-session-persistence behavior.
- Plan limits and expired sign-in are detected conservatively from explicit error
  results and failure diagnostics, never from successful model output;
  other errors use fixed sanitized messages. CLI output and meeting text are
  never added to diagnostic messages or logs. Output buffers have finite limits.

ClawScribe does not bypass Claude plan limits. To repair sign-in, repeat the
sign-in step for your installation. An unknown status shows a check error.
