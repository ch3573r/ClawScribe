//! One-shot text through the user's Claude Code. No credential or login handling.
use super::cli_process::{self, ProcessMessages, ProcessOutput};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    ffi::OsStr,
    path::{Path, PathBuf},
    time::Duration,
};
use tauri::{AppHandle, Manager, Runtime};
use tokio::process::Command;
use tokio_util::sync::CancellationToken;

const TIMEOUT: Duration = Duration::from_secs(300);
const LOGIN: &str = "Claude Code is not signed in. Open Summary settings to sign in";
const NOT_INSTALLED: &str =
    "Claude Code was not found. Install it in Summary settings or update Program path";
pub(super) const INVALID_PROGRAM: &str =
    "Choose the Claude Code program: a local file named claude, claude.exe, claude.cmd or claude.bat";
const GENERIC_ERROR: &str = "Claude Code returned an error";

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClaudeCodeConfig {
    pub program_path: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum ClaudeCodeStatus {
    NotInstalled,
    NotSignedIn {
        command: String,
    },
    ManagedSignIn,
    Ready {
        version: String,
        plan: Option<String>,
    },
    Error {
        message: String,
    },
}

#[derive(Clone)]
pub(crate) struct ClaudeCodeProvider {
    config: ClaudeCodeConfig,
    /// When set, every generation first re-reads the signed-in account and
    /// refuses unless it has this identity hash.
    required_account: Option<String>,
}

pub(crate) fn normalize_model(model: &str) -> Result<&str, String> {
    match model.trim() {
        "" => Ok("sonnet"),
        "sonnet" => Ok("sonnet"),
        "opus" => Ok("opus"),
        "haiku" => Ok("haiku"),
        _ => Err("Choose sonnet, opus or haiku in Claude Code settings".into()),
    }
}

fn config_path(data: &Path) -> PathBuf {
    data.join("claude-code-config.json")
}
pub(crate) fn provider_from_data(data: &Path) -> Result<ClaudeCodeProvider, String> {
    let config = match std::fs::read(config_path(data)) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).map_err(|_| "Could not read Claude Code settings")?
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => ClaudeCodeConfig::default(),
        Err(_) => return Err("Could not read Claude Code settings".into()),
    };
    Ok(ClaudeCodeProvider {
        config,
        required_account: None,
    })
}
fn app_data<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map_err(|_| "App data directory unavailable".into())
}

#[tauri::command]
pub async fn claude_code_get_config<R: Runtime>(
    app: AppHandle<R>,
) -> Result<ClaudeCodeConfig, String> {
    Ok(provider_from_data(&app_data(&app)?)?.config)
}
#[tauri::command]
pub async fn claude_code_save_config<R: Runtime>(
    app: AppHandle<R>,
    config: ClaudeCodeConfig,
) -> Result<ClaudeCodeConfig, String> {
    let config = ClaudeCodeConfig {
        program_path: config
            .program_path
            .map(|path| path.trim().to_string())
            .filter(|path| !path.is_empty()),
    };
    // Only a path that passes validation is ever saved, so nothing that was not
    // validated can be run later.
    if config.program_path.is_some() {
        let checked = config.clone();
        tokio::task::spawn_blocking(move || resolve_program(&checked))
            .await
            .map_err(|_| "Could not save Claude Code settings")??;
    }
    let data = app_data(&app)?;
    std::fs::create_dir_all(&data).map_err(|_| "Could not save Claude Code settings")?;
    let mut file = tempfile::NamedTempFile::new_in(&data)
        .map_err(|_| "Could not save Claude Code settings")?;
    use std::io::Write;
    file.write_all(
        &serde_json::to_vec(&config).map_err(|_| "Could not save Claude Code settings")?,
    )
    .map_err(|_| "Could not save Claude Code settings")?;
    file.as_file()
        .sync_all()
        .map_err(|_| "Could not save Claude Code settings")?;
    let _route = super::automatic::ROUTE_CHANGE_LOCK.lock().await;
    // A validated replacement can also repair an unreadable saved config.
    if !provider_from_data(&data)
        .is_ok_and(|old| old.program_key() == config.program_path.as_deref())
    {
        super::automatic::invalidate_selected_provider(
            &app,
            super::llm_client::LLMProvider::ClaudeCode,
        )
        .await?;
    }
    file.persist(config_path(&data))
        .map_err(|_| "Could not save Claude Code settings")?;
    Ok(config)
}
/// Checks the saved configuration. A `config` argument from the webview is
/// ignored: running a program is only ever done for a path that was saved after
/// it passed validation, never for a draft.
#[tauri::command]
pub async fn claude_code_check_status<R: Runtime>(
    app: AppHandle<R>,
    config: Option<ClaudeCodeConfig>,
) -> Result<ClaudeCodeStatus, String> {
    let _ignored_draft = config;
    let provider = app_data(&app).and_then(|data| provider_from_data(&data));
    Ok(match provider {
        Ok(provider) => provider.status().await,
        Err(message) => ClaudeCodeStatus::Error { message },
    })
}

/// Fail closed on unknown auth shapes; account identifiers are deliberately ignored.
fn parse_auth_status(value: &Value, version: String) -> Result<ClaudeCodeStatus, String> {
    if ["loggedIn", "authenticated"].iter().any(|key| {
        value
            .get(*key)
            .map(|value| !value.is_boolean())
            .unwrap_or(false)
    }) {
        return Err(
            "Could not determine Claude Code sign-in status. Update Claude Code and check again"
                .into(),
        );
    }
    let flags: Vec<bool> = ["loggedIn", "authenticated"]
        .iter()
        .filter_map(|key| value.get(*key).and_then(Value::as_bool))
        .collect();
    if flags.is_empty() {
        return Err(
            "Could not determine Claude Code sign-in status. Update Claude Code and check again"
                .into(),
        );
    }
    if flags.iter().any(|flag| !flag) {
        return Ok(ClaudeCodeStatus::NotSignedIn {
            command: String::new(),
        });
    }
    // Only subscription labels, never arbitrary strings that could contain an account ID.
    let plan = value
        .get("subscriptionType")
        .or_else(|| value.get("plan"))
        .and_then(Value::as_str)
        .and_then(|plan| match plan.to_ascii_lowercase().as_str() {
            "free" => Some("Free"),
            "pro" => Some("Pro"),
            "max" => Some("Max"),
            "team" => Some("Team"),
            "enterprise" => Some("Enterprise"),
            _ => None,
        })
        .map(str::to_string);
    Ok(ClaudeCodeStatus::Ready { version, plan })
}

/// The account identity `auth status --json` reports: sign-in method, API
/// provider, e-mail and organization ID. Unknown shapes, a signed-out status or
/// a status without an e-mail or organization ID are never treated as an account.
fn claude_account_identity(value: &Value) -> super::request_config::AccountState {
    use super::request_config::{account_hash, AccountState, SignedInAccount};
    match parse_auth_status(value, String::new()) {
        Ok(ClaudeCodeStatus::Ready { .. }) => {}
        Ok(ClaudeCodeStatus::NotSignedIn { .. }) => return AccountState::SignedOut,
        _ => return AccountState::Unreadable,
    }
    let field = |key: &str| {
        value
            .get(key)
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|text| !text.is_empty() && text.len() <= 512)
    };
    let email = field("email").map(str::to_lowercase);
    let organization = field("orgId");
    if email.is_none() && organization.is_none() {
        return AccountState::Unreadable;
    }
    let hash = account_hash(&[
        "claude-code",
        field("authMethod").unwrap_or_default(),
        field("apiProvider").unwrap_or_default(),
        email.as_deref().unwrap_or_default(),
        organization.unwrap_or_default(),
    ]);
    let label = match (email, field("orgName")) {
        (Some(email), Some(org)) => format!("{email} ({org})"),
        (Some(email), None) => email,
        (None, Some(org)) => org.to_owned(),
        (None, None) => "Claude Code account".to_owned(),
    };
    AccountState::Identified(SignedInAccount { hash, label })
}

fn parse_version(bytes: &[u8]) -> Result<String, String> {
    let text = std::str::from_utf8(bytes).map_err(|_| GENERIC_ERROR)?;
    let version = text.split_whitespace().next().unwrap_or("");
    if version.len() > 64
        || version.split('.').count() != 3
        || !version
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()))
    {
        return Err("Could not read Claude Code version. Check Program path".into());
    }
    Ok(version.into())
}

fn map_error(reason: &str) -> String {
    let reason = reason.to_ascii_lowercase();
    if reason.contains("context window exceeded") || reason.contains("context_length_exceeded") {
        super::context_budget::MODEL_LIMIT.into()
    } else if reason.contains("rate limit")
        || reason.contains("usage limit")
        || reason.contains("rate_limit")
    {
        "Claude Code plan limit reached. Wait for your limit to reset or check your Claude plan"
            .into()
    } else if (reason.contains("authenticat")
        || reason.contains("login")
        || reason.contains("sign-in")
        || reason.contains("oauth"))
        && reason.contains("expired")
    {
        "Claude Code sign-in expired. Open Summary settings to sign in".into()
    } else if reason.contains("authenticat")
        || reason.contains("login")
        || reason.contains("not logged in")
        || reason.contains("not signed in")
    {
        LOGIN.into()
    } else if reason.contains("model")
        && (reason.contains("invalid") || reason.contains("not found"))
    {
        "Claude Code returned an error: The selected model is unavailable".into()
    } else {
        GENERIC_ERROR.into()
    }
}

fn parse_result(bytes: &[u8]) -> Result<String, String> {
    let value: Value = serde_json::from_slice(bytes)
        .map_err(|_| "Claude Code returned an error: Invalid response")?;
    let result = match &value {
        Value::Array(messages) => messages
            .iter()
            .rev()
            .find(|item| item.get("type").and_then(Value::as_str) == Some("result")),
        Value::Object(_) if value.get("type").and_then(Value::as_str) == Some("result") => {
            Some(&value)
        }
        _ => None,
    }
    .ok_or("Claude Code returned an empty result")?;
    if matches!(
        result.get("stop_reason").and_then(Value::as_str),
        Some("max_tokens" | "model_context_window_exceeded")
    ) {
        return Err(super::context_budget::MODEL_LIMIT.into());
    }
    if result.get("is_error").and_then(Value::as_bool) == Some(true) {
        let reason = result
            .get("result")
            .and_then(Value::as_str)
            .or_else(|| result.get("error").and_then(Value::as_str))
            .unwrap_or("");
        return Err(map_error(reason));
    }
    if result.get("subtype").and_then(Value::as_str) != Some("success") {
        return Err(GENERIC_ERROR.into());
    }
    result
        .get("result")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|text| !text.is_empty())
        .map(str::to_string)
        .ok_or_else(|| "Claude Code returned an empty result".into())
}

fn generation_args(model: &str, system_file: &str, persistence: bool) -> Vec<String> {
    let mut args = vec![
        "-p",
        "--output-format",
        "json",
        "--model",
        model,
        "--tools",
        "",
        "--disable-slash-commands",
    ];
    if persistence {
        args.push("--no-session-persistence");
    }
    args.extend([
        "--strict-mcp-config",
        "--permission-mode",
        "dontAsk",
        "--settings",
        r#"{"disableAllHooks":true}"#,
        "--system-prompt-file",
        system_file,
    ]);
    args.into_iter().map(str::to_string).collect()
}

fn unsupported_persistence(stderr: &str) -> bool {
    let text = stderr.to_ascii_lowercase();
    text.contains("--no-session-persistence")
        && (text.contains("unknown option") || text.contains("unrecognized option"))
}

fn secret_environment_key(key: &OsStr) -> bool {
    let name = key.to_string_lossy().to_ascii_uppercase();
    matches!(
        name.as_str(),
        "ANTHROPIC_API_KEY"
            | "ANTHROPIC_AUTH_TOKEN"
            | "ANTHROPIC_BASE_URL"
            | "CLAUDE_CODE_OAUTH_TOKEN"
            | "CLAUDECODE"
    ) || name.starts_with("CLAUDE_CODE_")
}
fn scrub_environment(command: &mut Command) {
    let mut keys: Vec<_> = std::env::vars_os()
        .map(|(key, _)| key)
        .chain(
            command
                .as_std()
                .get_envs()
                .map(|(key, _)| key.to_os_string()),
        )
        .filter(|key| secret_environment_key(key))
        .collect();
    keys.extend(
        [
            "ANTHROPIC_API_KEY",
            "ANTHROPIC_AUTH_TOKEN",
            "ANTHROPIC_BASE_URL",
            "CLAUDE_CODE_OAUTH_TOKEN",
            "CLAUDECODE",
        ]
        .iter()
        .map(|key| std::ffi::OsString::from(*key)),
    );
    for key in keys {
        command.env_remove(key);
    }
}

/// The names the program may have. Case does not matter on Windows.
fn is_program_name(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(OsStr::to_str) else {
        return false;
    };
    #[cfg(windows)]
    {
        ["claude.exe", "claude.cmd", "claude.bat", "claude"]
            .iter()
            .any(|allowed| name.eq_ignore_ascii_case(allowed))
    }
    #[cfg(not(windows))]
    {
        name == "claude"
    }
}

/// A `.cmd` or `.bat` shim that sits inside a `node_modules` folder: a
/// project-local shim (`<project>/node_modules/.bin/claude.cmd`) that whoever
/// controls the project controls. A global npm install puts its shim in the npm
/// prefix folder itself (for example `%APPDATA%/npm/claude.cmd`), which has no
/// `node_modules` component, so it is told apart by that component alone.
fn is_project_local_shim(path: &Path) -> bool {
    let is_script = path
        .extension()
        .and_then(OsStr::to_str)
        .is_some_and(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"));
    is_script
        && path.components().any(|component| {
            matches!(component, std::path::Component::Normal(name) if name.to_str().is_some_and(|name| name.eq_ignore_ascii_case("node_modules")))
        })
}

/// A configured program path: local text (checked before any filesystem call),
/// a file called claude (claude.exe, claude.cmd, claude.bat), existing, a
/// regular file, and still on a local disk once resolved.
fn validate_program_path(configured: &str) -> Result<PathBuf, String> {
    if !crate::local_path::is_local_path_text(configured) {
        return Err(INVALID_PROGRAM.into());
    }
    let path = Path::new(configured);
    if !is_program_name(path) || !is_program_file(path) || is_project_local_shim(path) {
        return Err(INVALID_PROGRAM.into());
    }
    let resolved = std::fs::canonicalize(path).map_err(|_| INVALID_PROGRAM.to_string())?;
    // A link may not turn it into a different program or a remote one.
    if !crate::local_path::is_local_canonical(&resolved)
        || !is_program_name(&resolved)
        || !is_program_file(&resolved)
        || is_project_local_shim(&resolved)
    {
        return Err(INVALID_PROGRAM.into());
    }
    Ok(resolved)
}

fn resolve_program(config: &ClaudeCodeConfig) -> Result<Option<PathBuf>, String> {
    let candidate = discover_external(config, std::env::var_os("PATH"), home_directory(), false)?;
    Ok(super::cli_install::CLAUDE.resolve(candidate))
}

/// The program that takes precedence over the managed copy, from the saved
/// settings and file metadata only. Nothing is run, hashed or looked up on a
/// network path. An error means the program in use is not known.
pub(super) fn external_program(app: &AppHandle<impl Runtime>) -> Result<Option<PathBuf>, String> {
    let provider = provider_from_data(&app_data(app)?)?;
    discover_external(
        &provider.config,
        std::env::var_os("PATH"),
        home_directory(),
        true,
    )
}

fn home_directory() -> Option<PathBuf> {
    std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" }).map(PathBuf::from)
}

/// Everything that runs ahead of the managed copy, in order. `local_only`
/// stops with an error at the first network folder: what it holds decides
/// which program runs, and only asking the server would tell.
fn discover_external(
    config: &ClaudeCodeConfig,
    path: Option<std::ffi::OsString>,
    home: Option<PathBuf>,
    local_only: bool,
) -> Result<Option<PathBuf>, String> {
    if let Some(configured) = config
        .program_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
    {
        return validate_program_path(configured).map(Some);
    }
    let check = |dir: &Path| {
        if local_only
            && !dir
                .to_str()
                .is_some_and(crate::local_path::is_local_path_text)
        {
            return Err("A network folder was not checked for Claude Code".to_string());
        }
        Ok(())
    };
    for dir in path
        .iter()
        .flat_map(std::env::split_paths)
        .filter(|dir| dir.is_absolute())
    {
        check(&dir)?;
        if let Some(found) = program_candidates(&dir.join("claude"))
            .into_iter()
            .find(|path| is_program_file(path) && !is_project_local_shim(path))
        {
            return Ok(std::fs::canonicalize(found).ok());
        }
    }
    let name = if cfg!(windows) {
        "claude.exe"
    } else {
        "claude"
    };
    let Some(home) = home.filter(|home| home.is_absolute()) else {
        return Ok(None);
    };
    check(&home)?;
    Ok(Some(home.join(".local").join("bin").join(name))
        .filter(|path| is_program_file(path))
        .and_then(|path| std::fs::canonicalize(path).ok()))
}

#[cfg(all(test, windows))]
#[test]
fn inventory_discovery_follows_precedence_without_asking_a_network_folder() {
    let temp = tempfile::tempdir().unwrap();
    let [first, share, home] = ["first", "share", "home"].map(|name| temp.path().join(name));
    let home_bin = home.join(".local").join("bin");
    for dir in [&first, &share, &home_bin] {
        std::fs::create_dir_all(dir).unwrap();
        std::fs::write(dir.join("claude.exe"), "x").unwrap();
    }
    crate::local_path::mark_remote_for_tests(&share);
    let find = |dirs: &[&PathBuf], local_only| {
        discover_external(
            &ClaudeCodeConfig::default(),
            Some(std::env::join_paths(dirs).unwrap()),
            Some(home.clone()),
            local_only,
        )
    };
    let program = |dir: &Path| Some(dir.join("claude.exe").canonicalize().unwrap());
    assert_eq!(find(&[&first, &share], true).unwrap(), program(&first));
    assert!(find(&[&share, &first], true).is_err());
    assert_eq!(find(&[&share, &first], false).unwrap(), program(&share));
    assert_eq!(find(&[], true).unwrap(), program(&home_bin));
    std::fs::remove_file(home_bin.join("claude.exe")).unwrap();
    assert_eq!(find(&[], true).unwrap(), None);
    // An unusable saved path never falls back to another copy.
    let config = ClaudeCodeConfig {
        program_path: Some(temp.path().join("claude.exe").display().to_string()),
    };
    assert!(discover_external(&config, None, Some(home), true).is_err());
}
fn is_program_file(path: &Path) -> bool {
    if !path.is_file() {
        return false;
    }
    #[cfg(windows)]
    {
        path.extension()
            .and_then(OsStr::to_str)
            .map(|ext| ["exe", "com", "cmd", "bat"].contains(&ext.to_ascii_lowercase().as_str()))
            .unwrap_or(false)
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::metadata(path)
            .map(|metadata| metadata.permissions().mode() & 0o111 != 0)
            .unwrap_or(false)
    }
}
fn program_candidates(path: &Path) -> Vec<PathBuf> {
    #[cfg(windows)]
    {
        // Restrict PATHEXT to executable forms we can safely launch; retain its order.
        if path.extension().is_some() {
            return vec![path.to_path_buf()];
        }
        let extensions = std::env::var("PATHEXT").unwrap_or_else(|_| ".COM;.EXE;.BAT;.CMD".into());
        return extensions
            .split(';')
            .filter(|ext| {
                [".exe", ".com", ".cmd", ".bat"].contains(&ext.to_ascii_lowercase().as_str())
            })
            .map(|ext| path.with_extension(ext.trim_start_matches('.')))
            .collect();
    }
    #[cfg(not(windows))]
    vec![path.to_path_buf()]
}

fn program_command(program: &Path, args: &[String]) -> Result<Command, String> {
    #[cfg(windows)]
    if program
        .extension()
        .and_then(OsStr::to_str)
        .map(|ext| ext.eq_ignore_ascii_case("cmd") || ext.eq_ignore_ascii_case("bat"))
        .unwrap_or(false)
    {
        let program = program
            .to_str()
            .ok_or("Claude Code Program path is not supported")?;
        // cmd cannot use the verbatim prefix produced by canonicalize().
        let program = program
            .strip_prefix(r"\\?\UNC\")
            .map(|rest| format!(r"\\{rest}"))
            .unwrap_or_else(|| program.strip_prefix(r"\\?\").unwrap_or(program).to_string());
        if program
            .chars()
            .any(|ch| ['"', '\r', '\n', '%', '!'].contains(&ch))
        {
            return Err(
                "Choose a Claude Code Program path without shell expansion characters".into(),
            );
        }
        let interpreter = std::env::var_os("SystemRoot")
            .map(PathBuf::from)
            .ok_or("Windows command interpreter unavailable")?
            // cmd misparses its own command line when started through a path
            // that contains a forward slash.
            .join("System32")
            .join("cmd.exe");
        let encoded = args
            .iter()
            .map(|arg| batch_argument(arg))
            .collect::<Result<Vec<_>, _>>()?;
        let mut command = Command::new(interpreter);
        command.args(["/d", "/s", "/e:on", "/v:off", "/c"]);
        // Each raw argument is separately encoded for cmd, never interpolated as shell syntax.
        // /s removes exactly the outer pair. The final space is inside that pair.
        command.raw_arg(format!("\"\"{program}\""));
        for arg in encoded {
            command.raw_arg(arg);
        }
        command.raw_arg("\"");
        return Ok(command);
    }
    let mut command = Command::new(program);
    command.env("DISABLE_AUTOUPDATER", "1");
    command.args(args);
    Ok(command)
}

#[cfg(windows)]
fn batch_argument(arg: &str) -> Result<String, String> {
    if arg.chars().any(|ch| ['\0', '\r', '\n'].contains(&ch)) {
        return Err("Claude Code received an unsupported argument".into());
    }
    // Only fixed flags, the model alias and file paths reach this encoder.
    // Percent expansion is neutralized; delayed expansion is off. Quotes are doubled for cmd
    // and its CRT consumer, including backslashes immediately before a quote.
    let mut encoded = String::from("\"");
    let mut slashes = 0;
    for ch in arg.chars() {
        if ch == '\\' {
            slashes += 1;
        } else {
            if ch == '"' {
                encoded.extend(std::iter::repeat('\\').take(slashes));
                encoded.push('"');
            }
            if ch == '%' {
                encoded.push_str("%%cd:~,");
            }
            slashes = 0;
        }
        encoded.push(ch);
    }
    encoded.extend(std::iter::repeat('\\').take(slashes));
    encoded.push('"');
    Ok(encoded)
}

impl ClaudeCodeProvider {
    pub(super) fn program_key(&self) -> Option<&str> {
        self.config
            .program_path
            .as_deref()
            .map(str::trim)
            .filter(|path| !path.is_empty())
    }

    /// This provider, bound to the approved account for automatic notes.
    pub(crate) fn requiring_account(mut self, hash: &str) -> Self {
        self.required_account = Some(hash.to_owned());
        self
    }

    async fn resolve(&self) -> Result<Option<PathBuf>, String> {
        let config = self.config.clone();
        tokio::task::spawn_blocking(move || resolve_program(&config))
            .await
            .map_err(|_| "Could not check Claude Code")?
    }

    /// Reads the signed-in account with `auth status --json`. Sends no meeting content.
    pub(crate) async fn signed_in_account(&self) -> super::request_config::AccountState {
        use super::request_config::AccountState;
        let Ok(Some(program)) = self.resolve().await else {
            return AccountState::Unreadable;
        };
        let Ok(auth) = self
            .probe(
                &program,
                &["auth", "status", "--json"],
                Duration::from_secs(15),
            )
            .await
        else {
            return AccountState::Unreadable;
        };
        let Ok(value) = serde_json::from_slice::<Value>(&auth.stdout) else {
            return AccountState::Unreadable;
        };
        match claude_account_identity(&value) {
            AccountState::Identified(_) if !auth.status.success() => AccountState::Unreadable,
            state => state,
        }
    }

    async fn require_account(&self) -> Result<(), String> {
        use super::request_config::{
            account_changed, account_signed_out, account_unreadable, AccountState,
        };
        let Some(required) = self.required_account.as_deref() else {
            return Ok(());
        };
        match self.signed_in_account().await {
            AccountState::Identified(current) if current.hash == required => Ok(()),
            AccountState::Identified(_) => Err(account_changed("Claude Code")),
            AccountState::SignedOut => Err(account_signed_out("Claude Code")),
            AccountState::Unreadable => Err(account_unreadable("Claude Code")),
        }
    }

    pub async fn status(&self) -> ClaudeCodeStatus {
        // Both saved settings and the UI's draft config use this validation.
        let program = match self.resolve().await {
            Ok(Some(program)) => program,
            Ok(None) => return ClaudeCodeStatus::NotInstalled,
            Err(message) => return ClaudeCodeStatus::Error { message },
        };
        let result = async {
            let version = self
                .probe(&program, &["--version"], Duration::from_secs(10))
                .await?;
            if !version.status.success() {
                return Err(map_error(&String::from_utf8_lossy(&version.stderr)));
            }
            let version = parse_version(&version.stdout)?;
            let auth = self
                .probe(
                    &program,
                    &["auth", "status", "--json"],
                    Duration::from_secs(15),
                )
                .await?;
            let value = serde_json::from_slice(&auth.stdout)
                .map_err(|_| map_error(&String::from_utf8_lossy(&auth.stderr)))?;
            let status = parse_auth_status(&value, version)?;
            if matches!(status, ClaudeCodeStatus::NotSignedIn { .. }) {
                if super::cli_install::CLAUDE.is_managed(&program) {
                    return Ok(ClaudeCodeStatus::ManagedSignIn);
                }
                #[cfg(windows)]
                let executable = super::cli_install::powershell_program(&program);
                #[cfg(not(windows))]
                let executable = format!("'{}'", program.to_string_lossy().replace('\'', "'\\''"));
                return Ok(ClaudeCodeStatus::NotSignedIn {
                    command: format!("{executable} auth login"),
                });
            }
            if matches!(status, ClaudeCodeStatus::Ready { .. }) && !auth.status.success() {
                return Err(map_error(&String::from_utf8_lossy(&auth.stderr)));
            }
            Ok(status)
        }
        .await;
        result.unwrap_or_else(|message| ClaudeCodeStatus::Error { message })
    }
    async fn probe(
        &self,
        program: &Path,
        args: &[&str],
        timeout: Duration,
    ) -> Result<ProcessOutput, String> {
        let command = program_command(
            program,
            &args.iter().map(|arg| arg.to_string()).collect::<Vec<_>>(),
        )?;
        let scratch = scratch()?;
        run_process(
            command,
            scratch,
            String::new(),
            CancellationToken::new(),
            tokio::time::Instant::now() + timeout,
        )
        .await
    }
    pub(crate) async fn generate(
        &self,
        model: &str,
        system: &str,
        prompt: &str,
        token: &CancellationToken,
    ) -> Result<String, String> {
        let model = normalize_model(model)?;
        if token.is_cancelled() {
            return Err("Claude Code request cancelled".into());
        }
        let program = self.resolve().await?.ok_or(NOT_INSTALLED)?;
        // Checked in a separate process just before the generation starts.
        self.require_account().await?;
        if token.is_cancelled() {
            return Err("Claude Code request cancelled".into());
        }
        let deadline = tokio::time::Instant::now() + TIMEOUT;
        for persistence in [true, false] {
            let scratch = scratch()?;
            let system_file = scratch.path().join("system-prompt.txt");
            tokio::fs::write(&system_file, system.as_bytes())
                .await
                .map_err(|_| "Could not prepare Claude Code system instructions")?;
            let system_file = system_file
                .to_str()
                .ok_or("Claude Code working directory path is not supported")?;
            let command =
                program_command(&program, &generation_args(model, system_file, persistence))?;
            let output =
                run_process(command, scratch, prompt.into(), token.clone(), deadline).await?;
            let stderr = String::from_utf8_lossy(&output.stderr);
            if persistence && unsupported_persistence(&stderr) {
                continue;
            }
            if !output.status.success() {
                // Some versions return a structured auth/limit error even on nonzero exit.
                if let Err(error) = parse_result(&output.stdout) {
                    if error != GENERIC_ERROR
                        && !error.contains("Invalid response")
                        && !error.contains("empty result")
                    {
                        return Err(error);
                    }
                }
                return Err(map_error(&stderr));
            }
            return parse_result(&output.stdout);
        }
        Err(GENERIC_ERROR.into())
    }
}

fn scratch() -> Result<tempfile::TempDir, String> {
    super::cli_scratch::create(super::cli_scratch::CLAUDE_CODE_PREFIX)
        .map_err(|_| "Could not prepare Claude Code working directory".into())
}
async fn run_process(
    command: Command,
    scratch: tempfile::TempDir,
    input: String,
    token: CancellationToken,
    deadline: tokio::time::Instant,
) -> Result<ProcessOutput, String> {
    cli_process::run(
        ProcessMessages {
            name: "Claude Code",
            not_installed: NOT_INSTALLED,
            generic_error: GENERIC_ERROR,
        },
        command,
        |command, _| {
            scrub_environment(command);
            Ok(())
        },
        scratch,
        input,
        token,
        deadline,
    )
    .await
}

#[cfg(test)]
use super::cli_process::REAPED_PIDS;
#[cfg(test)]
use tokio::io::AsyncWriteExt;

#[cfg(test)]
async fn read_bounded(
    reader: impl tokio::io::AsyncRead + Unpin,
    limit: usize,
    bytes: &mut Vec<u8>,
) -> Result<(), String> {
    cli_process::read_bounded(GENERIC_ERROR, reader, limit, bytes).await
}

#[cfg(test)]
#[path = "claude_code_provider_tests.rs"]
pub(crate) mod tests;
