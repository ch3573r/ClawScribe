# Antigravity

On Windows, Antigravity generates manual meeting summaries and chat replies
with Gemini through a separately installed CLI and your existing Google sign-in.
Summary and chat requests send the selected transcript and prompt context to
Gemini. ClawScribe manages no Google credentials. The provider is disabled on
macOS and Linux until sign-in and profile isolation can be verified there.

## Setup

1. Choose **Antigravity** under Advanced providers in **Settings → Summary**.
2. Use an existing CLI or choose **Install Antigravity** to download a verified
   copy from Google on Windows x64. See [Provider updates](provider-updates.md).
3. For a managed copy, choose **Sign in with Google**. ClawScribe opens
   `agy login` with the same temporary profile setup as the usage check and
   checks status when it finishes. For your own installation, copy the sign-in
   command into PowerShell and choose **Check again** afterwards. The command
   uses the full program path, so it works when `agy` is not on `PATH`. It runs
   `agy login` from version 1.5.28 and starts `agy` on earlier versions, which
   ask you to sign in on launch. Choose **Use Antigravity** when ready.
4. Leave **Model ID** empty for the CLI's default model or enter a known model ID.

Set **Advanced → Program path** to the direct executable. With the path blank,
ClawScribe searches absolute local `PATH` entries followed by the user's
`.local/bin` directory, `%LOCALAPPDATA%/agy/bin` and the managed tools folder.
Choose `agy.exe`. Use the direct path if the installation is reached through a link.

## Observed with Windows agy 1.5.16

**Check again** runs the CLI with `--version` and then `--print=/usage` with
`--output-format json`. The usage command completed with exit 0 and a JSON
object containing `status: SUCCESS` and `command.name: usage`. It started no
model turn and spent no model quota in the probe. ClawScribe shows the version
and readiness result. Other results are reported as follows:

| Result of the check | What Settings shows |
| --- | --- |
| The CLI says you are not signed in | **Not signed in to Antigravity** with a sign-in step |
| Connection or proxy failure | A connection error |
| Quota or rate limit | A usage limit error |
| Unrecognized output, unexplained failure or timeout | A check error with an optional sign-in step |

Settings shows fixed messages and never the CLI's own diagnostics. Automatic notes and reviewed personal excerpts need a
verifiable account at dispatch, which the usage result cannot provide.

For each generation the CLI accepts `--print=` first, then
`--input-format stream-json` and `--output-format stream-json`. A bare `--print`
consumes the following argument and fails in this invocation. ClawScribe
writes exactly one JSON line with `event: user` and a text block in
`message.content`, then closes stdin. The request keeps the transcript and
instructions off the command line. The selected model, when supplied, is
passed separately with `--model`. Model identifiers use up to 128 ASCII letters,
digits, periods, underscores and hyphens, beginning with a letter or digit.

The observed output started with an `init` event and emitted `step_update`
events before the `result`. ClawScribe reads the last result event and ignores
other stream events, including any that follow it. It accepts a response for a
successful process whose result status is `SUCCESS` and whose `finished_reason` is empty,
null, or absent. A timeout, interruption, or other termination reason rejects
the result. The probes observed exit 0 on success, 1 for invalid stream input,
and 2 for invalid usage. The CLI changelog describes exit 3 and an `AGY_ERROR`
JSON diagnostic for a model error or print timeout. ClawScribe maps failure
diagnostics to fixed messages and renders only the final response.

### Isolation and permissions

ClawScribe gives each CLI invocation its own temporary home and a separate
empty workspace. It sets `HOME` and `USERPROFILE` to the temporary home, sets
`AGY_CLI_DISABLE_AUTO_UPDATE=true`, and clears unrelated inherited environment
variables. In the Windows probe the credential store still supplied sign-in.
The CLI wrote its history into the temporary home and did not add files to the
real `.gemini` directory. `GEMINI_HOME` had no effect in the probe. The temporary
home also excluded the user's saved permissions, MCP settings, and plugins.
The probe using ClawScribe's arguments with `HOME` and `USERPROFILE` redirected
returned `SUCCESS` and created no files in the Antigravity, Google, or updater directories under
`%APPDATA%` and `%LOCALAPPDATA%`. The CLI inherits both Windows AppData paths.
ClawScribe also passes through `HTTP_PROXY`, `HTTPS_PROXY`, `NO_PROXY`, and
`ALL_PROXY` in either case, plus `NODE_EXTRA_CA_CERTS`, `SSL_CERT_FILE`,
`SSL_CERT_DIR`, `SystemDrive`, and `ProgramData` when present. The environment
allowlist excludes variables such as `GEMINI_API_KEY` and `NODE_OPTIONS`.

Generation uses `--sandbox`, `--disable-slash-commands`, `--print-timeout 300s`, and
the following session settings.

~~~json
{"permissions":{"deny":["command(*)","read_file(*)","write_file(*)","mcp(*)"]},"allowNonWorkspaceAccess":false}
~~~

The Windows probe confirmed that terminal execution, writes, and reads outside
the workspace were denied, including the same actions attempted by a subagent.
Slash command and skill expansion are disabled. The CLI reported that plan mode
has no effect alongside `--disable-slash-commands`, so ClawScribe omits plan mode.

The CLI still allows web search, subagents, messages, and scheduling. The
prompt asks for text only and directs the model to avoid tools. The tested
version rejected a `disabledTools` setting. MCP and browser and image tools
were absent in the probe. An accepted rule name alone does not establish that
the CLI enforces it. A pending schedule kept one probe alive until the print
timeout. ClawScribe also enforces a 300-second process
deadline, limits stdout to 8 MiB and stderr to 256 KiB, and removes the isolated
directories after the owned child has been stopped and reaped. Each directory
carries a marker file naming ClawScribe as its owner; at startup ClawScribe
removes marked directories left behind by a ClawScribe process that has ended,
and, if that process ID is in use again, once they are older than one hour.
On Windows the process supervisor uses a kill-on-close job for descendants.

### Still unverified

- The actual signed-out CLI response was not observed. ClawScribe recognizes
  common sign-in diagnostics. Any other response shows a check error with an
  optional sign-in step. Failures to start, supervise, or read the CLI version
  show a check error without one.
- Profile and credential-store behavior on macOS and Linux was not tested.
  Changing `HOME` can affect access to the macOS keychain. Linux libsecret can
  also need session-bus and runtime-directory access. Both platforms stay disabled.
- The fake CLI accepts long single-line inputs. The real CLI's maximum input
  line length remains unverified.
- The model listing command, `models --output-format json`, was identified and
  left unrun. ClawScribe uses the CLI default or the model ID you enter.
