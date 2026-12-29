# Codex App-Server Auth

Codex is an advanced ClawScribe provider.

Provider order:

1. OpenAI / OpenAI-compatible API key
2. Advanced: Codex app-server

Normal ClawScribe meeting processing must work without any Codex runtime.

For the separate provider that uses a user's own Claude Code installation,
see [Claude Code setup and limitations](claude-code.md). Its authentication and
process protocol are independent of the optional Codex runtime.

## Boundary

ClawScribe must not implement DIY OpenAI/Codex OAuth, copy Codex tokens, shape
private Codex backend traffic, or depend on a global `codex.exe`.

The supported boundary is the official Codex app-server runtime:

- verified local CLI or a pinned managed copy
- JSON-RPC over stdio / JSONL
- isolated ClawScribe `CODEX_HOME`
- app-server account/thread/turn RPC methods

ClawScribe must not launch or suggest:

- `%LOCALAPPDATA%\Microsoft\WindowsApps\codex.exe`
- Microsoft Store app internals
- user-browsed Codex executables
- unverified executables or shell shims from `PATH`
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
resolve verified CLI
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

## Installation

See [Codex setup](../codex-runtime.md) for executable discovery and the optional download.
