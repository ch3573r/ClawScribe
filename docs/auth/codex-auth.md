# Codex App-Server Auth

Codex is an advanced ClawScribe provider.

Provider order:

1. OpenAI / OpenAI-compatible API key
2. Advanced: Codex app-server

Normal ClawScribe meeting processing must work without any Codex runtime.

For the separate provider that uses a user's own Claude Code installation,
see [Claude Code setup and limitations](claude-code.md). Its authentication and
process protocol are independent of the bundled Codex runtime.

## Boundary

ClawScribe must not implement DIY OpenAI/Codex OAuth, copy Codex tokens, shape
private Codex backend traffic, or depend on a global `codex.exe`.

The supported boundary is the official Codex app-server runtime:

- bundled/pinned platform-specific runtime
- JSON-RPC over stdio / JSONL
- isolated ClawScribe `CODEX_HOME`
- app-server account/thread/turn RPC methods

ClawScribe must not launch or suggest:

- `%LOCALAPPDATA%\Microsoft\WindowsApps\codex.exe`
- Microsoft Store app internals
- user-browsed Codex executables
- `codex` from `PATH`
- the user's normal `~/.codex` profile

## Provider Shape

```json
{
  "processing": {
    "provider": "codex",
    "codex": {
      "codexHomeMode": "clawscribe-isolated",
      "codexHomePath": "%APPDATA%\\ClawScribe\\codex",
      "useExistingUserCodexSession": false,
      "model": "gpt-5.6-sol",
      "timeoutSeconds": 600
    }
  }
}
```

`useExistingUserCodexSession` is retained only for backward config
compatibility. Runtime normalization forces an isolated ClawScribe-owned
`CODEX_HOME`.

## App-Server Flow

Startup:

```text
resolve bundled/pinned runtime
start Codex app-server with stdio transport
send initialize
send initialized
send account/read
send model/list for picker-visible Summary models
```

Login:

```text
account/login/start { "type": "chatgpt" }
```

The UI opens the returned `authUrl` in the default browser.

Device-code login:

```text
account/login/start { "type": "chatgptDeviceCode" }
```

The UI must surface `verificationUrl` and `userCode` when the device-code flow
returns them, then listen for:

- `account/login/completed`
- `account/updated`
- progress notifications
- auth failures
- rate-limit or overload events

Logout:

```text
account/logout
```

Meeting processing:

```text
thread/start
turn/start
```

Codex remains a Summary provider. It is not offered as a transcription engine;
the transcription model picker continues to manage Whisper, Parakeet,
Nemotron, Hosted Whisper, and Azure Speech independently.

Each meeting must use a fresh thread/turn. The only meeting content sent to
Codex is the normalized transcript, metadata, and strict output instructions.

Automatic notes bind each app-server session to the account the owner
approved. After `initialize`, the session sends `account/read`; when the
reported account type, e-mail address, and plan type do not hash to the
approved identity, the session stops before `thread/start`. API-key accounts
report no e-mail address and cannot be approved for automatic notes.

## Output Contract

Codex app-server output must match the other providers:

- `meeting-output.json`
- `meeting-notes.md`
- `follow-up-email.md`
- `processing-log.json`

Malformed structured output must fail loudly. Never silently accept malformed
JSON.

## Security

- Use isolated `%APPDATA%\ClawScribe\codex` by default.
- Do not read or write the user's global `~/.codex`.
- Do not share auth state with standalone Codex CLI.
- Prefer OS credential storage if the app-server runtime supports it.
- Redact access tokens, refresh tokens, bearer strings, auth files, API keys,
  and full command environments from logs and UI output.

## Packaging

The Codex provider is valid only when ClawScribe can resolve its own pinned
app-server runtime. If the bundled runtime is missing or its SHA256 does not
match, Settings must show:

```text
Bundled Codex runtime is missing or damaged. Repair/reinstall ClawScribe.
```

with a controlled repair/install action. OpenAI API-key authentication must remain
fully usable when the Codex runtime is missing.

Pinned runtime metadata is recorded in [../codex-runtime.md](../codex-runtime.md)
and in Windows release `BUILD-METADATA.txt`.

## Current Implementation Status

The product-facing implementation is `Advanced: Codex app-server`.
CLI discovery, WindowsApps suggestions, user-browsed `codex.exe`, global
`PATH`, existing-user Codex sessions, and `codex exec` fallback are disabled for
the provider surface.
