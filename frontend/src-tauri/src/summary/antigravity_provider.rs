//! One-shot Gemini text via the user's Antigravity CLI.
use super::cli_process::{self, ProcessMessages, ProcessOutput};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    ffi::OsString,
    io::Write,
    path::{Path, PathBuf},
    time::Duration,
};
use tauri::{AppHandle, Manager, Runtime};
use tokio::{process::Command, time::Instant};
use tokio_util::sync::CancellationToken;

const TIMEOUT: Duration = Duration::from_secs(300);
pub(super) const LOGIN: &str =
    "Antigravity is not signed in. Open a terminal and run agy to sign in";
pub(super) const WINDOWS_ONLY: &str = "Antigravity is available on Windows only.";
pub(super) const NOT_INSTALLED: &str =
    "Antigravity was not found. Install it in Summary settings or update Program path";
pub(super) const INVALID_PROGRAM: &str = "Choose the full path to a local Antigravity program";
const GENERIC_ERROR: &str = "Antigravity returned an error";
const UNREADABLE: &str = "Antigravity returned an unreadable response";
const TIMED_OUT: &str = "Antigravity timed out. Try again";
const INTERRUPTED: &str = "Antigravity interrupted the request. Try again";
pub(super) const USAGE_LIMIT: &str =
    "Antigravity usage limit reached. Try again after your limit resets";
pub(super) const MODEL_UNAVAILABLE: &str =
    "The selected Antigravity model is unavailable. Choose a different model";
pub(super) const DEFAULT_MODEL: &str = "antigravity-default";
const MESSAGES: ProcessMessages = ProcessMessages {
    name: "Antigravity",
    not_installed: NOT_INSTALLED,
    generic_error: GENERIC_ERROR,
};

// Observed Windows 1.5.16 policy for terminal, file, and MCP requests. Other
// agent tools can still be available. Keep the requested output text-only.
const SESSION_SETTINGS: &str = r#"{"permissions":{"deny":["command(*)","read_file(*)","write_file(*)","mcp(*)"]},"allowNonWorkspaceAccess":false}"#;
const TEXT_ONLY: &str = "Answer with the requested text only. Do not use any tools.";

#[derive(Clone, Default, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct AntigravityConfig {
    program_path: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum AntigravityStatus {
    NotInstalled,
    NotSignedIn { version: String },
    ManagedSignIn,
    Ready { version: String },
    Error { message: String },
}

#[derive(Clone)]
pub(crate) struct AntigravityProvider {
    config: AntigravityConfig,
}

pub(super) fn normalize_model(model: &str) -> Result<&str, String> {
    let model = model.trim();
    if model.is_empty() {
        return Ok(DEFAULT_MODEL);
    }
    if model.len() <= 128
        && model.starts_with(|ch: char| ch.is_ascii_alphanumeric())
        && model
            .bytes()
            .all(|ch| ch.is_ascii_alphanumeric() || matches!(ch, b'-' | b'_' | b'.'))
    {
        return Ok(model);
    }
    Err("Choose a valid model ID in Antigravity settings".into())
}

fn config_path(data: &Path) -> PathBuf {
    data.join("antigravity-config.json")
}

fn require_windows() -> Result<(), String> {
    if cfg!(windows) {
        Ok(())
    } else {
        Err(WINDOWS_ONLY.into())
    }
}

pub(super) fn provider_from_data(data: &Path) -> Result<AntigravityProvider, String> {
    require_windows()?;
    let config = match std::fs::read(config_path(data)) {
        Ok(bytes) => {
            serde_json::from_slice(&bytes).map_err(|_| "Could not read Antigravity settings")?
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => AntigravityConfig::default(),
        Err(_) => return Err("Could not read Antigravity settings".into()),
    };
    Ok(AntigravityProvider { config })
}

fn app_data<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, String> {
    app.path()
        .app_data_dir()
        .map_err(|_| "App data directory unavailable".into())
}

#[tauri::command]
pub async fn antigravity_get_config<R: Runtime>(
    app: AppHandle<R>,
) -> Result<AntigravityConfig, String> {
    Ok(provider_from_data(&app_data(&app)?)?.config)
}

#[tauri::command]
pub async fn antigravity_save_config<R: Runtime>(
    app: AppHandle<R>,
    mut config: AntigravityConfig,
) -> Result<AntigravityConfig, String> {
    const SAVE_ERROR: &str = "Could not save Antigravity settings";
    require_windows()?;
    let data = app_data(&app)?;
    config.program_path = config
        .program_path
        .map(|path| path.trim().to_owned())
        .filter(|path| !path.is_empty());
    tokio::task::spawn_blocking(move || {
        if let Some(path) = &config.program_path {
            validate_program(path)?;
        }
        std::fs::create_dir_all(&data).map_err(|_| SAVE_ERROR)?;
        let mut file = tempfile::NamedTempFile::new_in(&data).map_err(|_| SAVE_ERROR)?;
        serde_json::to_writer(&mut file, &config).map_err(|_| SAVE_ERROR)?;
        file.flush()
            .and_then(|_| file.as_file().sync_all())
            .map_err(|_| SAVE_ERROR)?;
        file.persist(config_path(&data)).map_err(|_| SAVE_ERROR)?;
        Ok(config)
    })
    .await
    .map_err(|_| SAVE_ERROR)?
}

#[tauri::command]
pub async fn antigravity_check_status<R: Runtime>(
    app: AppHandle<R>,
) -> Result<AntigravityStatus, String> {
    let data = app_data(&app)?;
    let program = tokio::task::spawn_blocking(move || {
        let provider = provider_from_data(&data)?;
        resolve_program(&provider.config)
    })
    .await
    .map_err(|_| "Could not check Antigravity")?;
    Ok(match program {
        Ok(Some(path)) => match probe_status(|| Command::new(&path)).await {
            AntigravityStatus::NotSignedIn { .. }
                if super::cli_install::AGY.path().as_ref() == Some(&path) =>
            {
                AntigravityStatus::ManagedSignIn
            }
            status => status,
        },
        Ok(None) => AntigravityStatus::NotInstalled,
        Err(message) => AntigravityStatus::Error { message },
    })
}

const PROGRAM_NAME: &str = "agy.exe";

fn program_file(path: &Path) -> bool {
    let Some(name) = path.file_name().and_then(|name| name.to_str()) else {
        return false;
    };
    #[cfg(windows)]
    let correct_name = name.eq_ignore_ascii_case(PROGRAM_NAME);
    #[cfg(not(windows))]
    let correct_name = name == PROGRAM_NAME;
    if !correct_name {
        return false;
    }
    let Ok(metadata) = path.symlink_metadata() else {
        return false;
    };
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        if metadata.permissions().mode() & 0o111 == 0 {
            return false;
        }
    }
    metadata.is_file() && !crate::local_path::is_link(&metadata)
}

fn validate_program(path: &str) -> Result<PathBuf, String> {
    if !crate::local_path::is_local_path_text(path) {
        return Err(INVALID_PROGRAM.into());
    }
    let path = Path::new(path);
    // A junction can point to a network share even on a local drive.
    crate::local_path::require_unlinked_directory(path.parent().ok_or(INVALID_PROGRAM)?)
        .map_err(|_| INVALID_PROGRAM)?;
    if !program_file(path) {
        return Err(INVALID_PROGRAM.into());
    }
    let resolved = path.canonicalize().map_err(|_| INVALID_PROGRAM)?;
    if !crate::local_path::is_local_canonical(&resolved) || !program_file(&resolved) {
        return Err(INVALID_PROGRAM.into());
    }
    Ok(resolved)
}

fn resolve_program(config: &AntigravityConfig) -> Result<Option<PathBuf>, String> {
    if let Some(path) = config
        .program_path
        .as_deref()
        .map(str::trim)
        .filter(|path| !path.is_empty())
    {
        return validate_program(path).map(Some);
    }
    let path = std::env::var_os("PATH").unwrap_or_default();
    let home = std::env::var_os(if cfg!(windows) { "USERPROFILE" } else { "HOME" });
    let fallback = home
        .map(PathBuf::from)
        .map(|path| path.join(".local").join("bin"));
    Ok(std::env::split_paths(&path)
        .chain(fallback)
        .chain(dirs::data_local_dir().map(|dir| dir.join("agy/bin")))
        .map(|dir| dir.join(PROGRAM_NAME))
        .filter_map(|path| validate_program(path.to_str()?).ok())
        .next()
        .or_else(|| super::cli_install::AGY.installed()))
}

fn prepare_session(command: &mut Command, scratch: &Path) -> Result<(), String> {
    prepare_session_with_environment(command, scratch, |name| std::env::var_os(name))
}

fn prepare_session_with_environment(
    command: &mut Command,
    scratch: &Path,
    mut inherit: impl FnMut(&str) -> Option<OsString>,
) -> Result<(), String> {
    let home = scratch.join("home");
    let workspace = scratch.join("workspace");
    std::fs::create_dir(&home)
        .and_then(|_| std::fs::create_dir(&workspace))
        .map_err(|_| "Could not prepare an isolated Antigravity session")?;
    command.env_clear();
    #[cfg(windows)]
    let names = [
        "SystemRoot",
        "SystemDrive",
        "WINDIR",
        "APPDATA",
        "LOCALAPPDATA",
        "ProgramData",
        "TEMP",
        "TMP",
    ];
    #[cfg(not(windows))]
    let names = ["TMPDIR", "LANG", "LC_ALL"];
    let network = [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "NO_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "no_proxy",
        "all_proxy",
        "NODE_EXTRA_CA_CERTS",
        "SSL_CERT_FILE",
        "SSL_CERT_DIR",
    ];
    for name in names.into_iter().chain(network) {
        if let Some(value) = inherit(name) {
            command.env(name, value);
        }
    }
    command
        .current_dir(workspace)
        .env("HOME", &home)
        .env("USERPROFILE", &home)
        .env("AGY_CLI_DISABLE_AUTO_UPDATE", "true");
    Ok(())
}

async fn run_isolated(
    command: Command,
    input: String,
    token: CancellationToken,
    timeout: Duration,
) -> Result<ProcessOutput, String> {
    let scratch = super::cli_scratch::create(super::cli_scratch::ANTIGRAVITY_PREFIX)
        .map_err(|_| "Could not prepare an isolated Antigravity session")?;
    cli_process::run(
        MESSAGES,
        command,
        prepare_session,
        scratch,
        input,
        token,
        Instant::now() + timeout,
    )
    .await
}

async fn probe_status(make_command: impl Fn() -> Command) -> AntigravityStatus {
    let result = async {
        let token = CancellationToken::new();
        let mut command = make_command();
        command.arg("--version");
        let output = run_isolated(
            command,
            String::new(),
            token.clone(),
            Duration::from_secs(10),
        )
        .await?;
        let version = [&output.stdout, &output.stderr]
            .into_iter()
            .filter(|_| output.status.success())
            .filter_map(|bytes| std::str::from_utf8(bytes).ok().map(str::trim))
            .filter(|text| text.len() <= 40)
            .find_map(|text| semver::Version::parse(text).ok())
            .ok_or("Could not read the Antigravity version. Check Program path")?
            .to_string();

        let mut command = make_command();
        command.args(["--print=/usage", "--output-format", "json"]);
        let output = run_isolated(command, String::new(), token, Duration::from_secs(15)).await?;
        let usage = serde_json::from_slice::<Value>(&output.stdout).ok();
        if output.status.success()
            && usage.is_some_and(|value| {
                value.get("status").and_then(Value::as_str) == Some("SUCCESS")
                    && value.pointer("/command/name").and_then(Value::as_str) == Some("usage")
            })
        {
            Ok(AntigravityStatus::Ready { version })
        } else {
            Ok(AntigravityStatus::NotSignedIn { version })
        }
    }
    .await;
    match result {
        Ok(status) => status,
        Err(message) if message == NOT_INSTALLED => AntigravityStatus::NotInstalled,
        Err(message) => AntigravityStatus::Error { message },
    }
}

impl AntigravityProvider {
    pub(super) async fn generate(
        &self,
        model: &str,
        system: &str,
        prompt: &str,
        token: &CancellationToken,
    ) -> Result<String, String> {
        let model = normalize_model(model)?;
        let config = self.config.clone();
        let program = tokio::task::spawn_blocking(move || resolve_program(&config))
            .await
            .map_err(|_| GENERIC_ERROR)??
            .ok_or(NOT_INSTALLED)?;
        generate_with_command(Command::new(program), model, system, prompt, token, TIMEOUT).await
    }
}

fn generation_args(model: &str) -> Vec<&str> {
    let mut args = vec![
        "--print=",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--sandbox",
        "--disable-slash-commands",
        "--print-timeout",
        "300s",
        "--settings",
        SESSION_SETTINGS,
    ];
    if model != DEFAULT_MODEL {
        args.extend(["--model", model]);
    }
    args
}

async fn generate_with_command(
    mut command: Command,
    model: &str,
    system: &str,
    prompt: &str,
    token: &CancellationToken,
    timeout: Duration,
) -> Result<String, String> {
    command.args(generation_args(model));
    let event = serde_json::json!({
        "event": "user",
        "message": { "content": [{ "type": "text", "text": format!("{TEXT_ONLY}\n\n{system}\n\n{prompt}") }] },
    });
    let output = run_isolated(command, format!("{event}\n"), token.clone(), timeout).await?;
    parse_session(output.status.success(), &output.stdout, &output.stderr)
}

fn map_error(diagnostic: &str) -> Option<&'static str> {
    let text = diagnostic.to_ascii_lowercase();
    if [
        "not signed in",
        "not logged in",
        "unauthenticated",
        "not authenticated",
        "authentication required",
        "failed to authenticate",
        "login required",
    ]
    .iter()
    .any(|message| text.contains(message))
    {
        Some(LOGIN)
    } else if ["rate limit", "resource_exhausted", "quota exceeded"]
        .iter()
        .any(|message| text.contains(message))
    {
        Some(USAGE_LIMIT)
    } else if ["unknown model", "model not found", "model is unavailable"]
        .iter()
        .any(|message| text.contains(message))
    {
        Some(MODEL_UNAVAILABLE)
    } else if ["print_timeout", "print timeout", "timed out"]
        .iter()
        .any(|message| text.contains(message))
    {
        Some(TIMED_OUT)
    } else {
        None
    }
}

fn error_details(value: &Value) -> Option<&'static str> {
    value.as_str().and_then(map_error).or_else(|| {
        ["code", "message", "finished_reason"]
            .into_iter()
            .filter_map(|key| value.get(key).and_then(Value::as_str))
            .find_map(map_error)
    })
}

#[derive(Deserialize)]
#[serde(tag = "event", rename_all = "snake_case")]
enum StreamEvent {
    Result {
        result: PrintResult,
    },
    #[serde(other)]
    Other,
}

#[derive(Deserialize)]
struct PrintResult {
    status: String,
    response: Option<String>,
    finished_reason: Option<String>,
    error: Option<Value>,
}

fn terminal_result(stdout: &[u8]) -> Option<PrintResult> {
    // Trailing events can follow the result. Deserialize whole lines so an
    // escaped event inside a response can never be mistaken for an envelope.
    for line in stdout.rsplit(|byte| *byte == b'\n') {
        if line.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        if let StreamEvent::Result { result } = serde_json::from_slice(line).ok()? {
            return Some(result);
        }
    }
    None
}

fn parse_session(success: bool, stdout: &[u8], stderr: &[u8]) -> Result<String, String> {
    let terminal = terminal_result(stdout);
    if let Some(result) = &terminal {
        let reason = result.finished_reason.as_deref().unwrap_or_default();
        match reason {
            "" if success && result.status == "SUCCESS" => {
                return result
                    .response
                    .as_deref()
                    .map(str::trim)
                    .filter(|text| !text.is_empty())
                    .map(str::to_owned)
                    .ok_or_else(|| UNREADABLE.into());
            }
            "print_timeout" => return Err(TIMED_OUT.into()),
            "interrupted" => return Err(INTERRUPTED.into()),
            _ => {}
        }
        if let Some(error) = result.error.as_ref().and_then(error_details) {
            return Err(error.into());
        }
    }
    let stderr = String::from_utf8_lossy(stderr);
    let diagnostic = stderr
        .lines()
        .rev()
        .filter_map(|line| line.strip_prefix("AGY_ERROR:"))
        .filter_map(|json| serde_json::from_str::<Value>(json).ok())
        .find_map(|value| error_details(&value))
        .or_else(|| map_error(&stderr));
    let fallback = if success && terminal.is_none() {
        UNREADABLE
    } else {
        GENERIC_ERROR
    };
    Err(diagnostic.unwrap_or(fallback).into())
}

#[cfg(test)]
#[path = "antigravity_provider_tests.rs"]
mod tests;
