# Codex setup

Select **Codex** in Summary settings. On Windows x64 ClawScribe searches local
program folders, npm package layouts and absolute PATH entries for a native
`codex.exe` signed by OpenAI. Windows verifies the executable and its publisher
using cached trust information. Store aliases, remote paths, links, scripts
and shell shims are excluded. Your existing CLI keeps its own update process. npm layouts must be at least
0.169.0. ClawScribe rejects local executables with adjacent DLLs. Once installed,
a verified managed copy takes precedence over external copies.

If no suitable CLI is available, choose **Install Codex**. The download goes
directly to ClawScribe from npm. It uses no package manager or install scripts.
ClawScribe checks the archive and each selected file before activating the
versioned copy under its local app data directory. It excludes the optional
voice host. The installer contains no Codex sidecar. Upgrading from a bundled
version may require this step before automatic notes resume.

A verified managed 0.169.0 installation remains usable during the upgrade.
See [Provider updates](auth/provider-updates.md) for notifications and repair.

## Managed Windows download

| Field | Value |
| --- | --- |
| Runtime | Codex app-server |
| Version | `0.180.0` |
| Target | `x86_64-pc-windows-msvc` |
| Source package | `@openai/codex@0.180.0-win32-x64` |
| Source URL | `https://registry.npmjs.org/@openai/codex/-/codex-0.180.0-win32-x64.tgz` |
| Source SHA256 | `a268036769577a16341c3adfa83671ad659d18e955f8293ef803ef8ada7774ed` |
| Runtime SHA256 | `1ced3037c27ab68bd7e53e7ef5801293fea743ec7474b6318d2788c8d0bbf9a2` |
| License | Apache-2.0 |

The download and file pins live in `frontend/src-tauri/src/summary/codex_provider/runtime.rs`
and its parent module. Discovery and installation never select the provider
for you. Sign in with ChatGPT through ClawScribe to refresh the live model list.

## Auth And State

ClawScribe defaults to an isolated `CODEX_HOME` for the CLI:

```text
%APPDATA%\ClawScribe\codex
```

The provider does not reuse the user's normal `~/.codex` profile or standalone
Codex CLI sign-in. Existing-user session mode is disabled; legacy mode flags are
normalized to the isolated profile.

## Protocol

The provider uses Codex app-server over stdio JSONL:

1. Start the verified CLI with `app-server`.
2. Send `initialize`.
3. Send `initialized`.
4. Use `account/read`, `account/login/start`, and `account/logout` for auth.
5. Use `model/list` to populate the Summary model picker.
6. Use `thread/start` and `turn/start` for meeting processing. Meeting turns send
   `outputSchema` to constrain the final message; raw prompts do not.
7. Retry JSON-RPC overload errors with bounded backoff.
8. Convert auth failures to a typed re-auth prompt.

Secrets, auth headers, token-looking values, and transcript content are redacted
or omitted from debug logs by default.

Summary threads and turns explicitly set their scratch working directory,
read-only sandbox and `never` approval policy. Shell and unified execution are
disabled through thread configuration; server approval requests are declined.
The compatibility baseline follows the [0.169.0 thread protocol](https://github.com/openai/codex/blob/rust-v0.169.0/codex-rs/app-server-protocol/schema/json/v2/ThreadStartParams.json)
and [turn protocol](https://github.com/openai/codex/blob/rust-v0.169.0/codex-rs/app-server-protocol/schema/json/v2/TurnStartParams.json).

Each run owns a temporary scratch folder for prompts and transcript input.
Cleanup runs after success, failure, or cancellation and retries transient removal
failures. Output documents and processing logs are saved in the meeting's
recording folder, or app data `meeting-outputs/<id>` when it has no recording
folder. Meeting deletion removes app-data outputs and legacy scratch runs.
Review and retry any failed cleanup under **Meetings → Archive → Storage**.
Outputs inside a recording folder follow the recording-file deletion choice and
its ownership guards. Keeping that folder keeps those outputs.

The isolated profile requires `cli_auth_credentials_store = "keyring"`, supported
by the [0.169.0 credential-storage implementation](https://github.com/openai/codex/blob/rust-v0.169.0/codex-rs/login/src/auth/storage.rs).
Existing isolated profiles receive this setting while retaining other configuration.
Users with an older file-based sign-in sign in once again; the old `auth.json`
is removed only after a keyring-backed account is available. Keyring failures
do not fall back to plaintext.
When that legacy file is present and the account is signed out, the sign-in
message explains the move to Windows Credential Manager. The check uses only
file existence, without reading the old credentials.
