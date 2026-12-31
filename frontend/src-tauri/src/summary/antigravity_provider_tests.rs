use super::*;
use serde_json::json;

struct Fixture {
    dir: tempfile::TempDir,
    script: PathBuf,
}

impl Fixture {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let script = dir.path().join("fake.cjs");
        std::fs::write(&script, include_str!("antigravity_fake.cjs")).unwrap();
        Self { dir, script }
    }

    fn command(&self, mode: &str) -> Command {
        let mut command =
            Command::new(which::which("node").expect("Node is required for CLI tests"));
        command.arg(&self.script).arg(mode);
        command.env("GEMINI_API_KEY", "synthetic-key");
        command.env("NODE_OPTIONS", "--bad-fixture-option");
        command
    }

    fn observed(&self) -> Value {
        self.observations().pop().unwrap()
    }

    fn observations(&self) -> Vec<Value> {
        std::fs::read_to_string(self.dir.path().join("observed.ndjson"))
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect()
    }
}

fn assert_isolated(observed: &Value) {
    let workspace = Path::new(observed["cwd"].as_str().unwrap());
    let home = Path::new(observed["home"].as_str().unwrap());
    assert_ne!(workspace, home);
    assert_eq!(workspace.parent(), home.parent());
    assert_eq!(observed["initialFiles"], json!([]));
    assert_eq!(observed["initialHomeFiles"], json!([]));
    assert_eq!(observed["autoUpdateDisabled"], "true");
    #[cfg(windows)]
    assert_eq!(observed["home"], observed["userProfile"]);
    assert!(!workspace.exists());
    assert!(!home.exists());
}

#[test]
fn cli_default_and_optional_model_ids_are_safe() {
    assert_eq!(normalize_model("").unwrap(), DEFAULT_MODEL);
    assert_eq!(normalize_model(DEFAULT_MODEL).unwrap(), DEFAULT_MODEL);
    assert_eq!(
        normalize_model(" gemini-3.1-pro ").unwrap(),
        "gemini-3.1-pro"
    );
    for rejected in [
        "--help",
        "a b",
        "a\nb",
        "org/model",
        "ä",
        "x&y",
        &"x".repeat(129),
    ] {
        assert!(normalize_model(rejected).is_err(), "{rejected:?}");
    }
}

#[test]
fn result_parsing_requires_a_complete_successful_terminal_event() {
    let parse = |stdout: &str| parse_session(true, stdout.as_bytes(), b"ignored warning");
    assert_eq!(parse(concat!(
        "{\"event\":\"init\",\"init\":{\"tools\":[]}}\r\n",
        "{\"event\":\"step_update\",\"text\":\"ignore\"}\r\n",
        "{\"event\":\"result\",\"result\":{\"status\":\"SUCCESS\",\"response\":\"not signed in\"}}\r\n",
    )).unwrap(), "not signed in");
    for response in [
        "",
        "plain diagnostic",
        "null",
        r#"{"result":"notes"}"#,
        r#"{"event":"result","result":{"status":"SUCCESS","response":" "}}"#,
        r#"{"event":"result","result":{"status":"ERROR","response":"partial"}}"#,
        r#"{"event":"result","result":{"status":"SUCCESS","response":"partial","finished_reason":"error"}}"#,
        r#"{"event":"result","result":{"status":"SUCCESS","response":"partial","finished_reason":"unexpected"}}"#,
        r#"{"event":"step_update","result":{"status":"SUCCESS","response":"partial"}}"#,
    ] {
        assert!(parse(response).is_err(), "{response}");
    }
    assert_eq!(parse(r#"{"event":"result","result":{"status":"ERROR","error":{"code":"UNAUTHENTICATED","message":"private"}}}"#).unwrap_err(), LOGIN);
}

#[test]
fn result_parsing_ignores_trailing_events_and_keeps_escaped_json_as_response_text() {
    let response = concat!(
        "Meeting notes\n",
        r#"{"event":"result","result":{"status":"SUCCESS","response":"Imitation"}}"#,
    );
    let result = json!({"event": "result", "result": {"status": "SUCCESS", "response": response}});
    let trailing =
        json!({"event": "step_update", "result": {"status": "SUCCESS", "response": "Ignore"}});
    let stdout = format!("{result}\r\n{trailing}\r\n");
    assert_eq!(
        parse_session(true, stdout.as_bytes(), b"").unwrap(),
        response
    );
    let invalid = format!("{stdout}{{\"event\":\"result\"}}\n");
    assert!(parse_session(true, invalid.as_bytes(), b"").is_err());
}

#[cfg(windows)]
#[test]
fn session_environment_preserves_proxy_and_certificate_variables_only_from_the_allowlist() {
    use std::ffi::OsString;

    // Windows environment names are case-insensitive, so exercise each spelling
    // independently without mutating the parent process environment.
    for proxies in [
        ["HTTP_PROXY", "HTTPS_PROXY", "NO_PROXY", "ALL_PROXY"],
        ["http_proxy", "https_proxy", "no_proxy", "all_proxy"],
    ] {
        let expected = proxies
            .into_iter()
            .chain([
                "NODE_EXTRA_CA_CERTS",
                "SSL_CERT_FILE",
                "SSL_CERT_DIR",
                "SystemDrive",
                "ProgramData",
            ])
            .collect::<Vec<_>>();
        let mut command = Command::new("unused-fixture");
        let scratch = tempfile::tempdir().unwrap();
        let excluded = ["GEMINI_API_KEY", "NODE_OPTIONS"];
        for name in excluded {
            command.env(name, "synthetic");
        }
        prepare_session_with_environment(&mut command, scratch.path(), |key| {
            (expected.contains(&key) || excluded.contains(&key)).then(|| OsString::from(key))
        })
        .unwrap();
        let observed = command
            .as_std()
            .get_envs()
            .filter_map(|(name, value)| Some((name.to_str()?, value?.to_str()?)))
            .collect::<std::collections::BTreeMap<_, _>>();
        for key in expected {
            assert_eq!(observed.get(key), Some(&key));
        }
        for key in excluded {
            assert!(!observed.contains_key(key));
        }
    }
}

#[tokio::test]
async fn version_and_usage_probe_reports_readiness_without_sending_prompts() {
    let fixture = Fixture::new();
    let program = Path::new(r"C:\Synthetic tools\agy.exe");
    let found = probe_status(program, || fixture.command("ready")).await;
    assert_eq!(
        serde_json::to_value(found).unwrap(),
        json!({"state":"ready", "version":"1.5.16"})
    );
    let observed = fixture.observations();
    assert_eq!(observed.len(), 2);
    assert_eq!(observed[0]["args"], json!(["--version"]));
    assert_eq!(
        observed[1]["args"],
        json!(["--print=/usage", "--output-format", "json"])
    );
    assert_ne!(observed[0]["home"], observed[1]["home"]);
    for run in &observed {
        assert_eq!(run["input"], "");
        assert_isolated(run);
    }
    let command = r"& 'C:\Synthetic tools\agy.exe'";
    let recovery = json!({"kind":"command", "command":command});
    let signed_out = json!({"state":"not_signed_in", "version":"1.5.16", "command":command});
    let error = |message: &str, sign_in: &Value| json!({"state":"error", "message":message, "sign_in":sign_in});
    for (mode, expected) in [
        ("usage-signed-out", signed_out.clone()),
        ("usage-signed-out-json", signed_out),
        ("usage-offline", error(OFFLINE, &Value::Null)),
        ("usage-quota", error(USAGE_LIMIT, &Value::Null)),
        ("usage-malformed", error(USAGE_UNREADABLE, &recovery)),
        ("usage-other", error(USAGE_UNREADABLE, &recovery)),
        ("usage-ambiguous", error(SIGN_IN_UNCONFIRMED, &recovery)),
    ] {
        let status = probe_status(program, || fixture.command(mode)).await;
        assert_eq!(serde_json::to_value(status).unwrap(), expected, "{mode}");
        assert_isolated(&fixture.observed());
    }
    // Telemetry noise cannot turn an explicit limit into a connectivity error.
    for (status, expected) in [
        ("RESOURCE_EXHAUSTED", USAGE_LIMIT),
        ("UNAUTHENTICATED", SIGN_IN_UNCONFIRMED),
    ] {
        let reply = json!({"error":{"status": status, "code": 401}}).to_string();
        assert_eq!(
            check_usage(false, reply.as_bytes(), b"telemetry connection refused"),
            Err(expected)
        );
    }
    let unknown = probe_status(program, || fixture.command("bad-version")).await;
    assert!(matches!(
        unknown,
        AntigravityStatus::Error { sign_in: None, .. }
    ));
    let missing = probe_status(program, || {
        Command::new(fixture.dir.path().join(PROGRAM_NAME))
    })
    .await;
    assert!(matches!(missing, AntigravityStatus::NotInstalled));
}

#[test]
fn sign_in_command_quotes_the_program_and_matches_its_version() {
    let command = |path: &str, version: &str| {
        sign_in_command(Path::new(path), &semver::Version::parse(version).unwrap())
    };
    assert_eq!(command(r"C:\a b\agy.exe", "1.5.27"), r"& 'C:\a b\agy.exe'");
    assert_eq!(
        command("C:\\it's $x \u{2019}\\agy.exe", "1.5.28"),
        "& 'C:\\it''s $x \u{2019}\u{2019}\\agy.exe' login"
    );
}

#[test]
fn saved_program_paths_are_local_and_accept_only_the_native_program_name() {
    let dir = tempfile::tempdir().unwrap();
    let valid = dir.path().join(PROGRAM_NAME);
    std::fs::write(&valid, b"synthetic program").unwrap();
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&valid, std::fs::Permissions::from_mode(0o700)).unwrap();
    }
    #[cfg(unix)]
    let valid = valid.canonicalize().unwrap();
    let resolved = validate_program(valid.to_str().unwrap()).unwrap();
    assert!(!resolved.to_str().unwrap().starts_with(r"\\?\"));
    assert_eq!(
        first_program([
            PathBuf::from("relative"),
            dir.path().join("missing"),
            valid.parent().unwrap().to_owned(),
        ]),
        Some(resolved)
    );
    let wrong = valid.with_file_name("node.exe");
    std::fs::copy(&valid, &wrong).unwrap();
    assert_eq!(
        validate_program(wrong.to_str().unwrap()).unwrap_err(),
        INVALID_PROGRAM
    );
    for path in [
        PROGRAM_NAME,
        r"\\example.invalid\share\agy.exe",
        r"\\?\C:\agy.exe",
        dir.path().to_str().unwrap(),
    ] {
        assert_eq!(validate_program(path).unwrap_err(), INVALID_PROGRAM);
    }
    assert!(
        serde_json::from_value::<AntigravityConfig>(json!({"token": "test-placeholder"})).is_err()
    );
}

#[tokio::test]
async fn print_mode_uses_lockdown_flags_stdin_and_a_clean_working_directory() {
    let fixture = Fixture::new();
    let system = "Follow these instructions.";
    let prompt = "Synthesize these synthetic notes.\nÄ & % | quote \"\n".repeat(2000);
    let answer = generate_with_command(
        fixture.command("success"),
        DEFAULT_MODEL,
        system,
        &prompt,
        &CancellationToken::new(),
        Duration::from_secs(10),
    )
    .await
    .unwrap();
    assert_eq!(answer, "Meeting notes");
    let observed = fixture.observed();
    assert_eq!(
        observed["args"],
        json!([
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
            r#"{"permissions":{"deny":["command(*)","read_file(*)","write_file(*)","mcp(*)"]},"allowNonWorkspaceAccess":false}"#,
        ])
    );
    let input = observed["input"].as_str().unwrap();
    assert_eq!(input.lines().count(), 1);
    assert!(input.ends_with('\n'));
    assert_eq!(
        serde_json::from_str::<Value>(input).unwrap(),
        json!({
            "event": "user", "message": { "content": [{"type": "text", "text": format!("Answer with the requested text only. Do not use any tools.\n\n{system}\n\n{prompt}")}] },
        })
    );
    assert_isolated(&observed);
    let env = observed["env"].as_array().unwrap();
    assert!(!env
        .iter()
        .any(|key| key == "GEMINI_API_KEY" || key == "NODE_OPTIONS" || key == "PATH"));
}

#[tokio::test]
async fn selected_model_reaches_the_cli_as_its_own_argument() {
    let fixture = Fixture::new();
    let model = normalize_model(" gemini-3.1-pro ").unwrap();
    assert_eq!(
        generate_with_command(
            fixture.command("success"),
            model,
            "system",
            "notes",
            &CancellationToken::new(),
            Duration::from_secs(10)
        )
        .await
        .unwrap(),
        "Meeting notes"
    );
    let observed = fixture.observed();
    let args = observed["args"].as_array().unwrap();
    assert_eq!(&args[args.len() - 2..], &[json!("--model"), json!(model)]);
}

#[tokio::test]
async fn failures_and_output_limits_never_echo_provider_diagnostics() {
    for (mode, expected) in [
        ("signed-out", LOGIN),
        ("usage-error", GENERIC_ERROR),
        ("nonzero-success", GENERIC_ERROR),
        (
            "interrupted",
            "Antigravity interrupted the request. Try again",
        ),
        ("timeout-result", "Antigravity timed out. Try again"),
        ("timeout-stderr", "Antigravity timed out. Try again"),
        (
            "stdout-limit",
            "Antigravity returned an error: Response exceeded the size limit",
        ),
        (
            "stderr-limit",
            "Antigravity returned an error: Response exceeded the size limit",
        ),
    ] {
        let fixture = Fixture::new();
        let result = generate_with_command(
            fixture.command(mode),
            DEFAULT_MODEL,
            "system",
            "transcript",
            &CancellationToken::new(),
            Duration::from_secs(10),
        )
        .await;
        assert_eq!(result.unwrap_err(), expected, "{mode}");
        assert_isolated(&fixture.observed());
    }
}

#[tokio::test]
async fn timeout_and_cancellation_stop_the_owned_process_and_remove_the_directory() {
    for cancel in [false, true] {
        let fixture = Fixture::new();
        let token = CancellationToken::new();
        let child_token = token.clone();
        let command = fixture.command("hang");
        let timeout = Duration::from_secs(if cancel { 10 } else { 3 });
        let operation = tokio::spawn(async move {
            generate_with_command(
                command,
                DEFAULT_MODEL,
                "system",
                "notes",
                &child_token,
                timeout,
            )
            .await
        });
        if cancel {
            tokio::time::timeout(Duration::from_secs(5), async {
                while fixture.observations().is_empty() {
                    tokio::time::sleep(Duration::from_millis(20)).await;
                }
            })
            .await
            .unwrap();
            token.cancel();
        }
        assert_eq!(
            operation.await.unwrap().unwrap_err(),
            if cancel {
                "Antigravity request cancelled"
            } else {
                "Antigravity timed out. Try again"
            }
        );
        let observed = fixture.observed();
        assert_isolated(&observed);
        let pid = observed["pid"].as_u64().unwrap() as u32;
        assert!(super::super::cli_process::REAPED_PIDS
            .lock()
            .unwrap()
            .contains(&pid));
    }
}

#[tokio::test]
#[cfg(windows)]
async fn configured_chat_resolves_the_default_without_a_credential_table() {
    use super::super::llm_client::{
        dispatch_resolved_text, resolve_configured_text, LLMProvider, TextEnvironment,
    };
    let data = tempfile::tempdir().unwrap();
    std::fs::write(
        config_path(data.path()),
        br#"{"programPath":"relative-program"}"#,
    )
    .unwrap();
    // There are no credential or settings tables on this route.
    let pool = sqlx::SqlitePool::connect("sqlite::memory:").await.unwrap();
    let token = CancellationToken::new();
    let resolved = resolve_configured_text(
        &pool,
        TextEnvironment::local(data.path().into()),
        "antigravity",
        "",
        Instant::now(),
        &token,
    )
    .await
    .unwrap();
    assert_eq!(resolved.provider, LLMProvider::Antigravity);
    assert_eq!(resolved.model, DEFAULT_MODEL);
    assert_eq!(resolved.budget.context_tokens, 32_768);
    assert!(resolved.note_destination().is_err());
    let result =
        dispatch_resolved_text(resolved, "system".into(), "synthetic notes".into(), &token).await;
    assert_eq!(result.unwrap_err(), INVALID_PROGRAM);
}

#[cfg(not(windows))]
#[test]
fn provider_loading_is_disabled_outside_windows() {
    let data = tempfile::tempdir().unwrap();
    assert!(matches!(provider_from_data(data.path()), Err(message) if message == WINDOWS_ONLY));
}
