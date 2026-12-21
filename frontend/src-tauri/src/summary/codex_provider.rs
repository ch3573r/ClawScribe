use crate::exports::labels::LabelLanguage;
use crate::external_url::open_url_in_default_browser;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;
use tauri::{AppHandle, Emitter, Manager, Runtime};
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command as TokioCommand};
use tokio::time::{sleep, timeout};

const DEFAULT_CODEX_MODEL: &str = "gpt-5.6-sol";
const LEGACY_DEFAULT_CODEX_MODEL: &str = "gpt-5.1-codex";
const DEFAULT_CODEX_TIMEOUT_SECONDS: u64 = 600;
const CODEX_RUNTIME_VERSION: &str = "0.169.0";
const CODEX_RUNTIME_TARGET: &str = "x86_64-pc-windows-msvc";
const CODEX_RUNTIME_SOURCE_PACKAGE: &str = "@openai/codex@0.169.0-win32-x64";
const CODEX_RUNTIME_SOURCE_URL: &str =
    "https://registry.npmjs.org/@openai/codex/-/codex-0.169.0-win32-x64.tgz";
const CODEX_RUNTIME_SHA256: &str =
    "ce1945eb440b5481ed1233ebaf32b7056ee7e4e452fa62ffe1cbfb26103cdee0";
const CODEX_APP_SERVER_MISSING: &str =
    "Bundled Codex runtime is missing or damaged. Repair/reinstall ClawScribe.";
const CODEX_WINDOWSAPPS_REJECTED: &str = "Windows Store Codex app executables under WindowsApps are not supported for ClawScribe automation. Codex app-server mode uses the bundled ClawScribe runtime only.";
const CODEX_REAUTH_MESSAGE: &str =
    "Codex app-server authentication is required. Sign in with ChatGPT again to store credentials securely.";
const CODEX_LEGACY_REAUTH_MESSAGE: &str = "ClawScribe now keeps your ChatGPT sign-in in Windows Credential Manager instead of a file. Sign in once more to continue.";

fn codex_reauth_message(isolated_home: Option<&Path>) -> &'static str {
    if isolated_home.is_some_and(|home| home.join("auth.json").exists()) {
        CODEX_LEGACY_REAUTH_MESSAGE
    } else {
        CODEX_REAUTH_MESSAGE
    }
}
const CODEX_OVERLOAD_CODE: i64 = -32001;
const CODEX_MAX_OVERLOAD_RETRIES: usize = 3;

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum CodexHomeMode {
    ClawscribeIsolated,
    ExistingUserCodexSession,
}

#[cfg(test)]
mod app_server_tests {
    use super::*;

    fn saved_text_session(temp: &tempfile::TempDir, scenario: &str) -> AppServerSession {
        let script = temp.path().join("saved-text-server.cjs");
        fs::write(&script,r#"
const fs=require('fs'),readline=require('readline');
const scenario=process.argv[2];
const send=m=>process.stdout.write(JSON.stringify(m)+'\n');
readline.createInterface({input:process.stdin}).on('line',line=>{
 const m=JSON.parse(line);
 if(m.method===scenario) {fs.writeFileSync('ready','ready');return;}
 if(m.method==='initialize') send({id:m.id,result:{}});
 if(m.method==='account/read') send({id:m.id,result:{account:{type:'apiKey'}}});
 if(m.method==='config/read') send({id:m.id,result:{config:{}}});
 if(m.method==='thread/start') send({id:m.id,result:{thread:{id:'public-thread'}}});
 if(m.method==='turn/start') {
   send({id:m.id,result:{text:'One completed answer.'}});
   if(scenario==='trickle') {fs.writeFileSync('ready','ready');setInterval(()=>send({method:'item/agentMessage/delta',params:{itemId:'one',delta:'x'}}),5);return;}
   send({method:'turn/completed',params:{turn:{status:scenario}}});
 }
});
"#).unwrap();
        let provider = CodexAppServerProvider::new(
            CodexProviderConfig {
                codex_home_path: Some(
                    temp.path()
                        .join("isolated-profile")
                        .to_string_lossy()
                        .to_string(),
                ),
                ..Default::default()
            },
            script.clone(),
        )
        .unwrap();
        let name = if cfg!(windows) { "node.exe" } else { "node" };
        let node = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
            .expect("Node is required for protocol tests");
        let mut command = TokioCommand::new(node);
        command.arg(script).arg(scenario);
        AppServerSession::spawn_command(&provider, command, Some(temp.path())).unwrap()
    }

    fn account_session(
        temp: &tempfile::TempDir,
        scenario: &str,
        required: Option<&str>,
    ) -> AppServerSession {
        let script = temp.path().join("account-server.cjs");
        fs::write(&script, r#"
const fs=require('fs'),path=require('path'),readline=require('readline');
const scenario=process.argv[2];
const log=path.join(__dirname,'methods.log');
const send=m=>process.stdout.write(JSON.stringify(m)+'\n');
readline.createInterface({input:process.stdin}).on('line',line=>{
 const m=JSON.parse(line);
 fs.appendFileSync(log,m.method+'\n');
 if(m.method==='initialize') send({id:m.id,result:{}});
 if(m.method==='account/read') {
   const accounts={
     approved:{account:{type:'chatgpt',email:'user@example.com',planType:'plus'},requiresOpenaiAuth:true},
     other:{account:{type:'chatgpt',email:'other@example.com',planType:'plus'},requiresOpenaiAuth:true},
     workspace:{account:{type:'chatgpt',email:'user@example.com',planType:'team'},requiresOpenaiAuth:true},
     signedout:{account:null,requiresOpenaiAuth:true},
     apikey:{account:{type:'apiKey'},requiresOpenaiAuth:true},
   };
   send({id:m.id,result:accounts[scenario]});
 }
 if(m.method==='config/read') send({id:m.id,result:{config:{}}});
 if(m.method==='thread/start') send({id:m.id,result:{thread:{id:'public-thread'}}});
 if(m.method==='turn/start') {
   send({id:m.id,result:{text:'One completed answer.'}});
   send({method:'turn/completed',params:{turn:{status:'completed'}}});
 }
});
"#).unwrap();
        let mut provider = CodexAppServerProvider::new(
            CodexProviderConfig {
                codex_home_path: Some(
                    temp.path()
                        .join("isolated-profile")
                        .to_string_lossy()
                        .to_string(),
                ),
                ..Default::default()
            },
            script.clone(),
        )
        .unwrap();
        if let Some(hash) = required {
            provider = provider.requiring_account(hash);
        }
        let name = if cfg!(windows) { "node.exe" } else { "node" };
        let node = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
            .expect("Node is required for protocol tests");
        let mut command = TokioCommand::new(node);
        command.arg(script).arg(scenario);
        AppServerSession::spawn_command(&provider, command, Some(temp.path())).unwrap()
    }

    #[tokio::test]
    async fn bound_sessions_send_nothing_unless_the_same_session_reports_the_approved_account() {
        use super::super::request_config::{
            account_changed, account_hash, account_signed_out, account_unreadable,
        };
        let approved = account_hash(&["codex", "chatgpt", "user@example.com", "plus"]);
        for (scenario, expected) in [
            ("approved", None),
            ("other", Some(account_changed("Codex"))),
            ("workspace", Some(account_changed("Codex"))),
            ("signedout", Some(account_signed_out("Codex"))),
            ("apikey", Some(account_unreadable("Codex"))),
        ] {
            let temp = tempfile::tempdir().unwrap();
            let mut session = account_session(&temp, scenario, Some(&approved));
            let result = tokio::time::timeout(
                Duration::from_secs(10),
                session.complete_text(
                    "test-model",
                    "Synthetic transcript",
                    &tokio_util::sync::CancellationToken::new(),
                ),
            )
            .await
            .unwrap();
            let methods = fs::read_to_string(temp.path().join("methods.log")).unwrap();
            assert!(methods.contains("account/read"), "{scenario}");
            match expected {
                None => {
                    assert_eq!(result.as_deref(), Ok("One completed answer."));
                    assert!(methods.contains("turn/start"));
                }
                Some(message) => {
                    assert_eq!(result.unwrap_err(), message, "{scenario}");
                    assert!(
                        !methods.contains("thread/start") && !methods.contains("turn/start"),
                        "{scenario}: nothing may be sent after a refused account"
                    );
                }
            }
        }
        // Without a binding (manual generation) the behaviour is unchanged.
        let temp = tempfile::tempdir().unwrap();
        let mut session = account_session(&temp, "other", None);
        assert!(session
            .complete_text(
                "test-model",
                "Synthetic transcript",
                &tokio_util::sync::CancellationToken::new()
            )
            .await
            .is_ok());
    }

    #[test]
    fn account_identity_comes_only_from_account_read() {
        use super::super::request_config::AccountState;
        let identity = |value: Value| codex_account_identity(&parse_account_state(&value));
        let AccountState::Identified(account) = identity(serde_json::json!({
            "account": {"type": "chatgpt", "email": "User@Example.com", "planType": "plus"},
            "requiresOpenaiAuth": true
        })) else {
            panic!("an e-mail account is identified");
        };
        assert_eq!(account.label, "user@example.com (plus)");
        assert_eq!(
            identity(serde_json::json!({"account": null, "requiresOpenaiAuth": true})),
            AccountState::SignedOut
        );
        assert_eq!(
            identity(serde_json::json!({"account": {"type": "apiKey"}})),
            AccountState::Unreadable
        );
        assert_eq!(
            identity(serde_json::json!({"account": null, "requiresOpenaiAuth": false})),
            AccountState::Unreadable
        );
    }

    #[tokio::test]
    async fn saved_text_rejects_non_completed_terminal_status_and_reaps_its_child() {
        for status in ["completed", "failed", "interrupted", ""] {
            let temp = tempfile::tempdir().unwrap();
            let mut session = saved_text_session(&temp, status);
            let result = tokio::time::timeout(
                Duration::from_secs(10),
                session.complete_text(
                    "test-model",
                    "Public test prompt",
                    &tokio_util::sync::CancellationToken::new(),
                ),
            )
            .await
            .unwrap();
            assert_eq!(result.is_ok(), status == "completed");
            assert!(session.child.try_wait().unwrap().is_some());
            assert!(session.stderr_task.is_none());
        }
    }

    #[tokio::test]
    async fn process_turn_maps_failed_context_window_exceeded_to_model_limit() {
        let temp = tempfile::tempdir().unwrap();
        let script = temp.path().join("failed-turn-server.cjs");
        fs::write(
            &script,
            r#"
const readline = require('readline');
const send = m => process.stdout.write(JSON.stringify(m) + '\n');
readline.createInterface({ input: process.stdin }).on('line', line => {
  const m = JSON.parse(line);
  if (m.method === 'initialize') send({ id: m.id, result: {} });
  if (m.method === 'config/read') send({ id: m.id, result: { config: {} } });
  if (m.method === 'thread/start') send({ id: m.id, result: { thread: { id: 'thread-1' } } });
  if (m.method === 'turn/start') {
    send({ id: m.id, result: { turn: { id: 'turn-1' } } });
    send({ method: 'item/agentMessage/delta', params: { delta: '{"partial":true' } });
    send({
      method: 'turn/completed',
      params: {
        turn: {
          status: 'failed',
          error: { codexErrorInfo: 'contextWindowExceeded' }
        }
      }
    });
  }
});
"#,
        )
        .unwrap();
        let provider = CodexAppServerProvider::new(
            CodexProviderConfig {
                codex_home_path: Some(
                    temp.path()
                        .join("isolated-profile")
                        .to_string_lossy()
                        .to_string(),
                ),
                ..Default::default()
            },
            script.clone(),
        )
        .unwrap();
        let name = if cfg!(windows) { "node.exe" } else { "node" };
        let node = std::env::split_paths(&std::env::var_os("PATH").unwrap())
            .map(|dir| dir.join(name))
            .find(|path| path.is_file())
            .expect("Node is required for protocol tests");
        let mut command = TokioCommand::new(node);
        command.arg(&script);
        let mut session = AppServerSession::start_command(&provider, command, Some(temp.path()))
            .await
            .unwrap();
        let err = session
            .process_turn(
                "test-model",
                "synthetic transcript",
                None,
                serde_json::json!({}),
            )
            .await
            .unwrap_err();
        session.cleanup().await;
        assert_eq!(err, super::super::context_budget::MODEL_LIMIT);
    }

    #[tokio::test]
    async fn saved_text_cancellation_and_caller_drop_reap_only_the_owned_exchange() {
        for scenario in ["initialize", "account/read", "turn/start", "trickle"] {
            for drop_caller in [false, true] {
                let temp = tempfile::tempdir().unwrap();
                let mut session = saved_text_session(&temp, scenario);
                let independent_temp = tempfile::tempdir().unwrap();
                let mut independent = saved_text_session(&independent_temp, "initialize");
                let token = tokio_util::sync::CancellationToken::new();
                let task_token = token.clone();
                let (reaped, done) = tokio::sync::oneshot::channel();
                let waiter = tokio::spawn(async move {
                    crate::summary::llm_client::supervise(
                        &task_token,
                        tokio::time::Instant::now() + Duration::from_secs(10),
                        Duration::from_secs(5),
                        move |token| async move {
                            let result = session
                                .complete_text("test-model", "Public test prompt", &token)
                                .await;
                            let _ = reaped.send(
                                session.child.try_wait().unwrap().is_some()
                                    && session.stderr_task.is_none(),
                            );
                            result
                        },
                    )
                    .await
                });
                let ready = tokio::time::timeout(Duration::from_secs(5), async {
                    while !temp.path().join("ready").exists() {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await;
                if drop_caller {
                    waiter.abort();
                } else {
                    token.cancel();
                }
                let cleaned = tokio::time::timeout(Duration::from_secs(6), done).await;
                let caller = tokio::time::timeout(Duration::from_secs(6), waiter).await;
                let independent_running = independent.child.try_wait().unwrap().is_none();
                tokio::time::timeout(Duration::from_secs(5), independent.cleanup())
                    .await
                    .unwrap();
                assert!(ready.is_ok(), "Fake provider must reach the selected wait");
                assert!(
                    cleaned.unwrap().unwrap(),
                    "Owned child and reader must finish after cancellation/drop"
                );
                assert!(
                    independent_running,
                    "Cancellation must not terminate another exchange"
                );
                if !drop_caller {
                    assert!(caller.unwrap().unwrap().is_err());
                }
            }
        }
    }

    #[test]
    fn reauth_message_explains_legacy_file_migration_only_when_present() {
        let temp = tempfile::tempdir().unwrap();
        assert_eq!(codex_reauth_message(None), CODEX_REAUTH_MESSAGE);
        assert_eq!(
            codex_reauth_message(Some(temp.path())),
            CODEX_REAUTH_MESSAGE
        );
        fs::write(temp.path().join("auth.json"), "not parsed").unwrap();
        assert_eq!(
            codex_reauth_message(Some(temp.path())),
            CODEX_LEGACY_REAUTH_MESSAGE
        );
    }

    fn make_executable(path: &Path) {
        fs::write(path, "# app-server placeholder\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(path, perms).unwrap();
        }
    }

    #[tokio::test]
    async fn fake_server_receives_restrictions_and_approval_decline_in_both_home_modes() {
        for mode in [
            CodexHomeMode::ClawscribeIsolated,
            CodexHomeMode::ExistingUserCodexSession,
        ] {
            let temp = tempfile::tempdir().unwrap();
            let script = temp.path().join("fake-server.cjs");
            fs::write(&script, r#"
const readline = require('readline');
const assert = require('assert');
const fs = require('fs');
let turn;
const send = m => process.stdout.write(JSON.stringify(m)+'\n');
readline.createInterface({input:process.stdin}).on('line', line => {
 const m=JSON.parse(line);
 if(m.method==='initialize') send({id:m.id,result:{}});
 if(m.method==='config/read') {
   assert.equal(m.params.cwd,process.cwd());
   send({id:m.id,result:{config:{mcp_servers:fs.existsSync('mcp-configured') ? {example:{command:'example'}} : {}}}});
 }
 if(m.method==='thread/start') {
   assert(!fs.existsSync('mcp-configured'));
   assert.equal(m.params.approvalPolicy,'never'); assert.equal(m.params.sandbox,'read-only');
   assert.equal(m.params.config['features.shell_tool'],false);
   assert.equal(m.params.config['features.unified_exec'],false);
   assert.equal(m.params.cwd,process.cwd());
   send({id:m.id,result:{thread:{id:'thread-1'}}});
 }
 if(m.method==='turn/start') {
   assert.equal(m.params.approvalPolicy,'never'); assert.equal(m.params.sandboxPolicy.type,'readOnly');
   assert.equal(m.params.sandboxPolicy.networkAccess,false); assert.equal(m.params.cwd,process.cwd());
   turn=m; send({id:900,method:'item/commandExecution/requestApproval',params:{}});
 }
 if(m.id===900) {
   assert.equal(m.result.decision,'decline');
   fs.writeFileSync('verified', 'restricted');
   send({id:turn.id,result:{text:'safe answer'}});
   send({method:'turn/completed',params:{status:'completed'}});
 }
});
"#).unwrap();
            let mut provider = CodexAppServerProvider::new(
                CodexProviderConfig {
                    codex_home_path: Some(
                        temp.path().join("profile").to_string_lossy().to_string(),
                    ),
                    ..CodexProviderConfig::default()
                },
                script.clone(),
            )
            .unwrap();
            provider.config.codex_home_mode = mode.clone();
            if mode == CodexHomeMode::ExistingUserCodexSession {
                provider.codex_home = None;
            }
            let node_name = if cfg!(windows) { "node.exe" } else { "node" };
            let node = std::env::split_paths(&std::env::var_os("PATH").unwrap())
                .map(|dir| dir.join(node_name))
                .find(|path| path.is_file())
                .expect("Node.js is required for frontend and fake app-server tests");
            let mut command = TokioCommand::new(node);
            command.arg(&script);
            let mut session =
                AppServerSession::start_command(&provider, command, Some(temp.path()))
                    .await
                    .unwrap();
            assert_eq!(
                session
                    .process_raw_prompt("test-model", "Do not run commands")
                    .await
                    .unwrap(),
                "safe answer"
            );
            assert_eq!(
                session
                    .process_turn(
                        "test-model",
                        "untrusted transcript",
                        None,
                        serde_json::json!({})
                    )
                    .await
                    .unwrap(),
                "safe answer"
            );
            assert!(temp.path().join("verified").exists());
            if mode == CodexHomeMode::ExistingUserCodexSession {
                fs::write(temp.path().join("mcp-configured"), "configured").unwrap();
                assert!(session
                    .process_raw_prompt("test-model", "Do not run tools")
                    .await
                    .unwrap_err()
                    .contains("isolated profile"));
                assert!(session
                    .process_turn(
                        "test-model",
                        "synthetic transcript",
                        None,
                        serde_json::json!({})
                    )
                    .await
                    .unwrap_err()
                    .contains("MCP servers"));
            }
            session.take_stderr().await;
        }
    }

    #[tokio::test]
    async fn scratch_cleanup_keeps_outputs_and_removes_deleted_meeting_runs() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().join("runs");
        let scratch = meeting_run_dir(&root, "review-test");
        let output = temp.path().join("meeting");
        fs::create_dir_all(&scratch).unwrap();
        fs::create_dir_all(&output).unwrap();
        {
            let _run = RunScratch(scratch.clone());
            fs::write(scratch.join("transcript.md"), "synthetic transcript").unwrap();
            fs::write(output.join("meeting-notes.md"), "generated output").unwrap();
        }
        assert!(!scratch.exists());
        assert!(output.join("meeting-notes.md").exists());
        fs::create_dir_all(&scratch).unwrap();
        let orphan = root.join("deleted-meeting");
        fs::create_dir_all(&orphan).unwrap();
        let pool = crate::database::transcript_edits::tests::fixture().await;
        cleanup_orphaned_runs_at(&pool, &root).await;
        assert!(scratch.exists());
        assert!(!orphan.exists());
    }

    #[tokio::test]
    async fn folderless_output_storage_uses_a_separate_directory() {
        let temp = tempfile::tempdir().unwrap();
        let pool = crate::database::transcript_edits::tests::fixture().await;
        sqlx::query("UPDATE meetings SET folder_path = NULL WHERE id = 'review-test'")
            .execute(&pool)
            .await
            .unwrap();
        let output = ensure_meeting_output_dir(&pool, "review-test", temp.path())
            .await
            .unwrap();
        assert_eq!(
            output,
            temp.path().join("meeting-outputs").join("review-test")
        );
        fs::write(output.join("meeting-notes.md"), "Synthetic summary").unwrap();
        let folder: Option<String> =
            sqlx::query_scalar("SELECT folder_path FROM meetings WHERE id = 'review-test'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(folder.is_none());
        assert!(output.join("meeting-notes.md").is_file());
    }

    #[test]
    fn isolated_config_enforces_keyring_once_and_preserves_legacy_auth_until_signin() {
        let temp = tempfile::tempdir().unwrap();
        prepare_isolated_codex_home(temp.path(), "test-model").unwrap();
        let path = temp.path().join("config.toml");
        let fresh = fs::read_to_string(&path).unwrap();
        assert!(fresh.contains("cli_auth_credentials_store = \"keyring\""));
        fs::write(&path, "# Keep this comment\nmodel = \"test-model\"\ncli_auth_credentials_store = \"file\"\n[features]\nshell_tool = false\n").unwrap();
        fs::write(
            temp.path().join("auth.json"),
            "synthetic legacy credential placeholder",
        )
        .unwrap();
        prepare_isolated_codex_home(temp.path(), "other-model").unwrap();
        let once = fs::read_to_string(&path).unwrap();
        prepare_isolated_codex_home(temp.path(), "other-model").unwrap();
        assert_eq!(once, fs::read_to_string(&path).unwrap());
        assert_eq!(once.matches("cli_auth_credentials_store").count(), 1);
        assert!(
            once.contains("# Keep this comment") && once.contains("[features]\nshell_tool = false")
        );
        claim_codex_home(temp.path()).unwrap();
        remove_legacy_auth_after_keyring_signin(temp.path(), false);
        assert!(temp.path().join("auth.json").exists());
        remove_legacy_auth_after_keyring_signin(temp.path(), true);
        assert!(!temp.path().join("auth.json").exists());
    }

    #[test]
    fn scratch_cleanup_cannot_remove_a_replacement_run() {
        let temp = tempfile::tempdir().unwrap();
        let meeting = temp.path().join("meeting");
        let first = meeting.join("run-first");
        let second = meeting.join("run-second");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        fs::write(second.join("transcript.md"), "synthetic replacement input").unwrap();
        drop(RunScratch(first));
        assert!(second.join("transcript.md").exists());
        drop(RunScratch(second));
        assert!(!meeting.exists());
    }

    #[test]
    fn bundled_app_server_runtime_is_discovered() {
        let temp = tempfile::tempdir().unwrap();
        let resource_dir = temp.path().join("resources");
        let exe = if cfg!(target_os = "windows") {
            "codex-app-server.exe"
        } else {
            "codex-app-server"
        };
        let runtime = resource_dir.join("codex-app-server").join(exe);
        fs::create_dir_all(runtime.parent().unwrap()).unwrap();
        make_executable(&runtime);

        let discovered = discover_codex_app_server_from(None, Some(&resource_dir)).unwrap();
        assert_eq!(discovered, runtime);
    }

    #[test]
    fn path_discovery_is_not_used_for_app_server_runtime() {
        let temp = tempfile::tempdir().unwrap();
        let configured = temp.path().join("codex.exe");
        make_executable(&configured);

        let err =
            discover_codex_app_server_from(Some(configured.to_str().unwrap()), None).unwrap_err();
        assert!(err.contains("Configured global Codex executable paths are no longer supported"));
    }

    #[test]
    fn windowsapps_codex_path_is_rejected() {
        let err = discover_codex_app_server_from(
            Some(r"C:\Users\<username>\AppData\Local\Microsoft\WindowsApps\codex.exe"),
            None,
        )
        .unwrap_err();
        assert!(err.contains("WindowsApps"));
        assert!(err.contains("not supported"));
    }

    #[test]
    fn missing_runtime_is_non_blocking_status() {
        let err = discover_codex_app_server_from(None, None).unwrap_err();
        assert!(err.contains("Repair/reinstall ClawScribe"));
    }

    #[test]
    fn install_repair_plan_does_not_suggest_global_cli() {
        let plan = codex_install_repair_plan();
        assert!(plan.requires_confirmation);
        assert!(plan.alternatives.is_empty());
        assert!(!plan.recommended.command.contains("npm install"));
        assert!(!plan.recommended.command.contains("codex.exe"));
        assert!(plan.message.contains("WindowsApps"));
    }

    #[test]
    fn existing_user_codex_session_is_normalized_out() {
        let normalized = normalize_codex_config(CodexProviderConfig {
            codex_home_mode: CodexHomeMode::ExistingUserCodexSession,
            use_existing_user_codex_session: true,
            codex_home_path: None,
            ..CodexProviderConfig::default()
        });

        assert_eq!(
            normalized.effective_home_mode(),
            CodexHomeMode::ClawscribeIsolated
        );
        assert!(!normalized.use_existing_user_codex_session);
        assert!(normalized.effective_codex_home().is_some());
    }

    #[test]
    fn app_server_handshake_and_login_requests_use_expected_methods() {
        let initialize = app_server_initialize_request(1);
        let initialized = app_server_initialized_notification();
        let account_read = app_server_account_read_request(2);
        let browser_login = app_server_login_start_request(3, "chatgpt");
        let device_login = app_server_login_start_request(4, "chatgptDeviceCode");
        let logout = app_server_logout_request(5);

        assert_eq!(initialize["method"], "initialize");
        assert_eq!(initialized["method"], "initialized");
        assert_eq!(account_read["method"], "account/read");
        assert_eq!(browser_login["method"], "account/login/start");
        assert_eq!(browser_login["params"]["type"], "chatgpt");
        assert_eq!(device_login["params"]["type"], "chatgptDeviceCode");
        assert_eq!(logout["method"], "account/logout");
    }

    #[test]
    fn app_server_model_list_parser_accepts_current_catalog_shape() {
        let models = parse_codex_model_list(&serde_json::json!({
            "data": [
                {
                    "id": "gpt-6.1-sol",
                    "model": "gpt-6.1-sol",
                    "displayName": "GPT-6.1 Sol",
                    "hidden": false,
                    "defaultReasoningEffort": "medium",
                    "supportedReasoningEfforts": [{
                        "reasoningEffort": "medium",
                        "description": "Balanced reasoning"
                    }],
                    "inputModalities": ["text", "image"],
                    "isDefault": true
                },
                {
                    "id": "hidden-model",
                    "displayName": "Hidden",
                    "hidden": true
                }
            ]
        }))
        .unwrap();

        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "gpt-6.1-sol");
        assert_eq!(models[0].display_name, "GPT-6.1 Sol");
        assert_eq!(
            models[0].default_reasoning_effort.as_deref(),
            Some("medium")
        );
        assert_eq!(
            models[0].supported_reasoning_efforts[0].reasoning_effort,
            "medium"
        );
        assert!(models[0].is_default);
    }

    #[test]
    fn app_server_model_list_parser_accepts_legacy_catalog_shape() {
        let models = parse_codex_model_list(&serde_json::json!({
            "models": [{
                "slug": "gpt-5.5",
                "display_name": "GPT-5.5",
                "visibility": "list",
                "default_reasoning_level": "medium",
                "supported_reasoning_levels": [{
                    "effort": "medium",
                    "description": "Balanced"
                }]
            }]
        }))
        .unwrap();

        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "gpt-5.5");
        assert_eq!(models[0].input_modalities, vec!["text", "image"]);
        assert_eq!(
            models[0].supported_reasoning_efforts[0].reasoning_effort,
            "medium"
        );
    }

    #[test]
    fn app_server_thread_and_turn_requests_carry_meeting_contract() {
        let thread = app_server_thread_start_request(10);
        let turn = app_server_turn_start_request(
            11,
            "thread-1",
            "gpt-5.5",
            "[00:01] Alex: ship it",
            Some("Customer calls Alex the project lead."),
            serde_json::json!({ "meeting_id": "m1" }),
        );

        assert_eq!(thread["method"], "thread/start");
        assert_eq!(turn["method"], "turn/start");
        assert_eq!(turn["params"]["threadId"], "thread-1");
        assert_eq!(turn["params"]["model"], "gpt-5.5");
        assert_eq!(
            turn["params"]["outputSchema"],
            serde_json::from_str::<Value>(&output_schema_json()).unwrap()
        );
        assert!(
            raw_turn_start_request(12, "thread-1", "gpt-5.5", "Polish a title")["params"]
                .get("outputSchema")
                .is_none()
        );
        assert!(turn["params"]["input"][0]["text"]
            .as_str()
            .unwrap()
            .contains("ship it"));
        assert!(turn["params"]["input"][0]["text"]
            .as_str()
            .unwrap()
            .contains("project lead"));
        assert!(turn["params"]["input"][0]["text"]
            .as_str()
            .unwrap()
            .contains("Return only valid JSON"));
        assert!(turn["params"]["input"][0]["text"]
            .as_str()
            .unwrap()
            .contains("executive_summary"));
    }

    #[test]
    fn completed_agent_message_snapshot_replaces_streamed_deltas() {
        let answer = "The transcript does not explain what S-Bomb is.";
        let completed_item = serde_json::json!({
            "item": {
                "id": "message-1",
                "type": "agentMessage",
                "phase": "final_answer",
                "text": answer
            }
        });
        let turn_completed = serde_json::json!({
            "turn": {
                "id": "turn-1",
                "status": "completed",
                "items": [completed_item["item"].clone()]
            }
        });
        let mut output = TurnOutputCollector::default();

        output.collect_delta(&serde_json::json!({ "delta": answer }));
        output.collect_completed_item(&completed_item);

        assert_eq!(
            output
                .finish(&serde_json::json!({ "status": "completed" }))
                .as_deref(),
            Some(answer)
        );
        assert_eq!(output.finish(&turn_completed).as_deref(), Some(answer));
    }

    #[test]
    fn streamed_deltas_remain_the_legacy_fallback() {
        let mut output = TurnOutputCollector::default();
        output.collect_delta(&serde_json::json!({ "delta": "first " }));
        output.collect_delta(&serde_json::json!({ "delta": "second" }));

        assert_eq!(
            output
                .finish(&serde_json::json!({ "status": "completed" }))
                .as_deref(),
            Some("first second")
        );
    }

    #[test]
    fn rpc_response_fallback_does_not_duplicate_streamed_deltas() {
        let mut output = TurnOutputCollector::default();
        output.collect_response(&serde_json::json!({ "text": "answer" }));
        output.collect_delta(&serde_json::json!({ "delta": "answer" }));

        assert_eq!(
            output
                .finish(&serde_json::json!({ "status": "completed" }))
                .as_deref(),
            Some("answer")
        );
    }

    #[test]
    fn untyped_completed_items_are_not_trusted_as_agent_messages() {
        let mut output = TurnOutputCollector::default();
        output.collect_completed_item(&serde_json::json!({
            "item": { "text": "untyped output" }
        }));

        assert!(output
            .finish(&serde_json::json!({ "status": "completed" }))
            .is_none());
    }

    #[tokio::test]
    async fn app_server_actions_do_not_fall_back_to_codex_exec() {
        let temp = tempfile::tempdir().unwrap();
        let runtime = temp.path().join("codex-app-server");
        make_executable(&runtime);
        let provider =
            CodexAppServerProvider::new(CodexProviderConfig::default(), runtime).unwrap();

        let err = provider
            .test_processing(Some(temp.path()))
            .await
            .unwrap_err();
        assert!(!err.contains("codex exec"));
    }

    #[test]
    fn redacts_secret_like_strings() {
        let redacted = redact_secrets("stderr Authorization: Bearer testbearertokenabcdefghijklmnopqrstuvwxyz123 api_key = OPENAIAPIKEYREDACTME12345 refresh_token = secretrefresh1234567890");
        assert!(redacted.contains("[REDACTED]"));
        assert!(!redacted.contains("abcdefghijklmnopqrstuvwxyz123456"));
        assert!(!redacted.contains("secretrefresh1234567890"));
    }

    fn valid_meeting_json() -> String {
        serde_json::json!({
            "executive_summary": "The app-server processed the meeting.",
            "decisions": [],
            "risks_blockers": [],
            "open_questions": [],
            "action_items": [{
                "task": "Ship bundled Codex runtime",
                "owner": "Nora",
                "due_date": null,
                "source_timestamp": "00:01",
                "confidence": "high"
            }],
            "follow_up_email": {
                "subject": "Codex runtime",
                "body_markdown": "The bundled runtime path is ready."
            }
        })
        .to_string()
    }

    #[cfg(unix)]
    fn fake_app_server(dir: &Path, scenario: &str) -> PathBuf {
        let path = dir.join(format!("fake-codex-app-server-{scenario}"));
        let mut file = fs::File::create(&path).unwrap();
        writeln!(
            file,
            r#"#!/usr/bin/env python3
import json
import os
import sys

scenario = "{scenario}"
overload_count = 0
meeting_json = {meeting_json}
meeting_schema = json.loads({meeting_schema})
sys.stderr.write("Authorization: Bearer secret-token-value-1234567890\n")
sys.stderr.flush()

def send(value):
    print(json.dumps(value), flush=True)

for line in sys.stdin:
    if not line.strip():
        continue
    msg = json.loads(line)
    mid = msg.get("id")
    method = msg.get("method")
    if method == "initialize":
        send({{"id": mid, "result": {{"userAgent": "fake-codex", "platformFamily": "test", "platformOs": "linux"}}}})
    elif method == "initialized":
        continue
    elif method == "account/read":
        if scenario == "unauthenticated":
            send({{"id": mid, "result": {{"account": None, "authStatus": "unauthenticated"}}}})
        else:
            send({{"id": mid, "result": {{"account": {{"email": "alex@example.test", "planType": "plus"}}, "authStatus": "authenticated"}}}})
    elif method == "account/login/start":
        send({{"id": mid, "result": {{"verificationUrl": "https://chatgpt.com/activate", "userCode": "ABCD-EFGH"}}}})
        send({{"method": "account/login/completed", "params": {{"status": "ok"}}}})
        send({{"method": "account/updated", "params": {{"account": {{"email": "alex@example.test"}}}}}})
    elif method == "account/logout":
        send({{"id": mid, "result": {{"ok": True}}}})
    elif method == "model/list" and scenario == "paged" and not msg["params"].get("cursor"):
        send({{"id": mid, "result": {{"data": [{{"id": "gpt-6-sol", "displayName": "GPT-6-Sol", "hidden": False}}], "nextCursor": "1"}}}})
    elif method == "model/list":
        send({{"id": mid, "result": {{"data": [{{"id": "gpt-5.6-sol", "model": "gpt-5.6-sol", "displayName": "GPT-5.6-Sol", "hidden": False, "defaultReasoningEffort": "low", "supportedReasoningEfforts": [{{"reasoningEffort": "low", "description": "Lower latency"}}], "inputModalities": ["text", "image"], "isDefault": True}}], "nextCursor": None}}}})
    elif method == "thread/start":
        send({{"id": mid, "result": {{"thread": {{"id": "thread-1"}}}}}})
    elif method == "turn/start":
        if scenario == "raw":
            assert "outputSchema" not in msg["params"]
        else:
            assert msg["params"]["outputSchema"] == meeting_schema
        if scenario == "auth-failure":
            send({{"id": mid, "error": {{"code": 401, "message": "not authenticated"}}}})
            continue
        if scenario == "overload" and overload_count == 0:
            overload_count += 1
            send({{"id": mid, "error": {{"code": -32001, "message": "Server overloaded; retry later."}}}})
            continue
        send({{"id": mid, "result": {{"turn": {{"id": "turn-1"}}}}}})
        send({{"method": "item/agentMessage/delta", "params": {{"delta": meeting_json}}}})
        send({{"method": "turn/completed", "params": {{"status": "completed"}}}})
"#,
            scenario = scenario,
            meeting_json = serde_json::to_string(&valid_meeting_json()).unwrap(),
            meeting_schema = serde_json::to_string(&output_schema_json()).unwrap(),
        )
        .unwrap();
        drop(file);
        use std::os::unix::fs::PermissionsExt;
        let mut perms = fs::metadata(&path).unwrap().permissions();
        perms.set_mode(0o755);
        fs::set_permissions(&path, perms).unwrap();
        path
    }

    #[cfg(unix)]
    fn provider_with_fake(temp: &tempfile::TempDir, scenario: &str) -> CodexAppServerProvider {
        let binary = fake_app_server(temp.path(), scenario);
        CodexAppServerProvider::new(
            CodexProviderConfig {
                codex_home_path: Some(temp.path().join("codex-home").to_string_lossy().to_string()),
                ..CodexProviderConfig::default()
            },
            binary,
        )
        .unwrap()
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fake_app_server_account_read_unauthenticated() {
        let temp = tempfile::tempdir().unwrap();
        let provider = provider_with_fake(&temp, "unauthenticated");
        let status = provider.check_installation().await.unwrap();
        assert!(status.found);
        assert_eq!(status.auth_status.as_deref(), Some("unauthenticated"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fake_app_server_device_code_login_flow_surfaces_code_immediately() {
        let temp = tempfile::tempdir().unwrap();
        let provider = provider_with_fake(&temp, "ok");
        let status = provider.login_device().await.unwrap();
        assert!(status.success);
        assert!(status.stdout.contains("https://chatgpt.com/activate"));
        assert!(status.stdout.contains("ABCD-EFGH"));
        assert!(!status.stderr.contains("secret-token-value"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fake_app_server_processing_turn_returns_valid_meeting_json() {
        let temp = tempfile::tempdir().unwrap();
        let provider = provider_with_fake(&temp, "ok");
        let pool = crate::database::transcript_edits::tests::fixture().await;
        sqlx::query("UPDATE meetings SET folder_path = NULL WHERE id = 'review-test'")
            .execute(&pool)
            .await
            .unwrap();
        let output = ensure_meeting_output_dir(&pool, "review-test", temp.path())
            .await
            .unwrap();
        let result = provider
            .process_meeting(CodexMeetingProcessRequest {
                sources: Vec::new(),
                meeting_id: "review-test".to_string(),
                meeting_title: Some("Runtime".to_string()),
                transcript: "[00:01] Bundle Codex.".to_string(),
                custom_prompt: None,
                output_dir: Some(output.clone()),
                scratch_root: Some(temp.path().join("runs")),
            })
            .await
            .unwrap();
        assert_eq!(
            result.structured_output.action_items[0].task,
            "Ship bundled Codex runtime"
        );
        let log = fs::read_to_string(output.join("processing-log.json")).unwrap();
        assert!(!temp.path().join("runs").join("review-test").exists());
        let folder: Option<String> =
            sqlx::query_scalar("SELECT folder_path FROM meetings WHERE id = 'review-test'")
                .fetch_one(&pool)
                .await
                .unwrap();
        assert!(folder.is_none());
        assert!(output.starts_with(temp.path().join("meeting-outputs")));
        assert!(!log.contains("Bundle Codex"));
        assert!(!log.contains("secret-token-value"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fake_app_server_raw_turn_has_no_meeting_schema() {
        let temp = tempfile::tempdir().unwrap();
        let provider = provider_with_fake(&temp, "raw");
        let mut session = AppServerSession::start(&provider).await.unwrap();
        assert!(session
            .process_raw_prompt("test-model", "Polish a title")
            .await
            .is_ok());
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fake_app_server_lists_picker_visible_models() {
        let temp = tempfile::tempdir().unwrap();
        let provider = provider_with_fake(&temp, "ok");
        let models = provider.list_models().await.unwrap();

        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "gpt-5.6-sol");
        assert!(models[0].is_default);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fake_app_server_model_list_follows_next_cursor() {
        let temp = tempfile::tempdir().unwrap();
        let provider = provider_with_fake(&temp, "paged");
        let ids: Vec<_> = provider
            .list_models()
            .await
            .unwrap()
            .into_iter()
            .map(|model| model.id)
            .collect();

        assert_eq!(ids, vec!["gpt-6-sol", "gpt-5.6-sol"]);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fake_app_server_auth_failure_becomes_reauth_state() {
        let temp = tempfile::tempdir().unwrap();
        let provider = provider_with_fake(&temp, "auth-failure");
        let err = provider
            .process_meeting(CodexMeetingProcessRequest {
                sources: Vec::new(),
                meeting_id: "meeting-auth".to_string(),
                meeting_title: None,
                transcript: "hello".to_string(),
                custom_prompt: None,
                output_dir: Some(temp.path().join("meeting")),
                scratch_root: Some(temp.path().join("runs")),
            })
            .await
            .unwrap_err();
        assert!(err.contains("Sign in with ChatGPT again"));
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn fake_app_server_overload_gets_bounded_retry() {
        let temp = tempfile::tempdir().unwrap();
        let provider = provider_with_fake(&temp, "overload");
        let status = provider.test_processing(Some(temp.path())).await.unwrap();
        assert!(status.success);
        assert!(status.stdout.contains("executive_summary"));
    }

    #[test]
    fn parse_meeting_output_ignores_trailing_characters() {
        let raw = format!(
            "{}\n\nLet me know if you need anything else!",
            valid_meeting_json()
        );
        let parsed = parse_meeting_output(&raw).expect("trailing prose should be tolerated");
        assert_eq!(
            parsed.executive_summary,
            "The app-server processed the meeting."
        );
    }

    #[test]
    fn parse_meeting_output_skips_leading_prose() {
        let raw = format!("Here are the notes:\n{}", valid_meeting_json());
        let parsed = parse_meeting_output(&raw).expect("leading prose should be tolerated");
        assert_eq!(parsed.follow_up_email.subject, "Codex runtime");
    }

    #[test]
    fn meeting_output_accepts_absent_email_and_null_optional_content() {
        for missing_email in [false, true] {
            let mut value: Value = serde_json::from_str(&valid_meeting_json()).unwrap();
            for key in [
                "executive_summary",
                "decisions",
                "risks_blockers",
                "open_questions",
                "action_items",
                "follow_up_email",
            ] {
                value[key] = Value::Null;
            }
            if missing_email {
                value.as_object_mut().unwrap().remove("follow_up_email");
            }
            let parsed = parse_meeting_output(&value.to_string()).unwrap();
            assert!(parsed.executive_summary.is_empty());
            assert!(parsed.decisions.is_empty());
            assert!(parsed.risks_blockers.is_empty());
            assert!(parsed.open_questions.is_empty());
            assert!(parsed.action_items.is_empty());
            assert_eq!(
                render_follow_up_email(&parsed.follow_up_email),
                "No follow-up email was suggested."
            );
        }
    }

    #[test]
    fn meeting_output_normalization_preserves_strict_validation() {
        for (key, replacement) in [
            ("unexpected", serde_json::json!(true)),
            ("decisions", serde_json::json!("invalid")),
            (
                "follow_up_email",
                serde_json::json!({"subject": "incomplete"}),
            ),
        ] {
            let mut value: Value = serde_json::from_str(&valid_meeting_json()).unwrap();
            value[key] = replacement;
            assert!(parse_meeting_output(&value.to_string()).is_err());
        }
    }

    #[test]
    fn meeting_output_isolates_reasoning_and_rejects_escaped_or_unclosed_tags() {
        let raw = format!("<THINKING>private</THINKING>{}", valid_meeting_json());
        assert!(parse_meeting_output(&raw).is_ok());
        let raw = format!("<think>private {}", valid_meeting_json());
        assert!(parse_meeting_output(&raw).is_err());
        let raw = valid_meeting_json().replace(
            "The app-server processed the meeting.",
            r"\u003cthink\u003eprivate\u003c/think\u003e",
        );
        assert!(parse_meeting_output(&raw).is_err());
    }
}

impl Default for CodexHomeMode {
    fn default() -> Self {
        Self::ClawscribeIsolated
    }
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexProviderConfig {
    #[serde(default)]
    pub codex_home_mode: CodexHomeMode,
    pub codex_home_path: Option<String>,
    #[serde(default)]
    pub use_existing_user_codex_session: bool,
    pub codex_binary_path: Option<String>,
    #[serde(default = "default_codex_model")]
    pub model: String,
    #[serde(default = "default_codex_timeout_seconds")]
    pub timeout_seconds: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ProcessingConfig {
    #[serde(default = "default_processing_provider")]
    pub provider: String,
    #[serde(default)]
    pub codex: CodexProviderConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ClawScribeProcessingConfig {
    pub processing: ProcessingConfig,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexInstallationStatus {
    pub found: bool,
    pub version: Option<String>,
    pub path: Option<String>,
    pub runtime_sha256: Option<String>,
    pub runtime_source_package: Option<String>,
    pub runtime_source_url: Option<String>,
    pub runtime_kind: String,
    pub codex_home: String,
    pub codex_home_mode: CodexHomeMode,
    pub auth_status: Option<String>,
    pub account_email: Option<String>,
    pub plan_type: Option<String>,
    pub rate_limit_state: Option<String>,
    #[serde(default)]
    pub desktop_app_detected: bool,
    pub install_command: Option<String>,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexCommandStatus {
    pub success: bool,
    pub exit_code: Option<i32>,
    pub stdout: String,
    pub stderr: String,
    pub message: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexReasoningEffort {
    pub reasoning_effort: String,
    pub description: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct CodexModelInfo {
    pub id: String,
    pub display_name: String,
    pub hidden: bool,
    pub is_default: bool,
    pub default_reasoning_effort: Option<String>,
    pub supported_reasoning_efforts: Vec<CodexReasoningEffort>,
    pub input_modalities: Vec<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexInstallCommand {
    pub label: String,
    pub shell: String,
    pub command: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexInstallRepairPlan {
    pub requires_confirmation: bool,
    pub docs_url: String,
    pub message: String,
    pub recommended: CodexInstallCommand,
    pub alternatives: Vec<CodexInstallCommand>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct CodexProcessingResult {
    pub meeting_id: String,
    pub scratch_dir: String,
    pub output_json_path: String,
    pub notes_markdown_path: String,
    pub follow_up_email_path: String,
    pub processing_log_path: String,
    pub structured_output: MeetingNotesOutput,
    pub markdown: String,
}

#[derive(Debug, Clone)]
pub struct CodexAppServerProvider {
    pub config: CodexProviderConfig,
    pub app_server_binary: PathBuf,
    pub codex_home: Option<PathBuf>,
    /// When set, every session refuses to send anything unless the runtime
    /// reports the account with this identity hash in that same session.
    required_account: Option<String>,
    /// When set, asked before every thread and turn: an automatic run stops
    /// once automatic notes were turned off or the destination changed.
    dispatch_check: Option<DispatchGate>,
}

/// A dispatch check that can sit in a `Debug` provider.
#[derive(Clone)]
struct DispatchGate(super::request_config::DispatchCheck);

impl std::fmt::Debug for DispatchGate {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter.write_str("DispatchGate")
    }
}

pub type CodexProcessingProvider = CodexAppServerProvider;

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct MeetingNotesOutput {
    /// Template-shaped display report; older saved outputs retain the standard renderer.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes_markdown: Option<String>,
    pub executive_summary: String,
    pub decisions: Vec<DecisionItem>,
    pub risks_blockers: Vec<RiskBlockerItem>,
    pub open_questions: Vec<OpenQuestionItem>,
    pub action_items: Vec<ActionItem>,
    pub follow_up_email: FollowUpEmail,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct DecisionItem {
    pub decision: String,
    pub owner: Option<String>,
    pub timestamp: Option<String>,
    pub confidence: Confidence,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct RiskBlockerItem {
    pub risk: String,
    pub impact: Option<String>,
    pub mitigation: Option<String>,
    pub owner: Option<String>,
    pub timestamp: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct OpenQuestionItem {
    pub question: String,
    pub owner: Option<String>,
    pub timestamp: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ActionItem {
    pub task: String,
    pub owner: Option<String>,
    pub due_date: Option<String>,
    pub source_timestamp: Option<String>,
    pub confidence: Confidence,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct FollowUpEmail {
    pub subject: String,
    pub body_markdown: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Confidence {
    High,
    Medium,
    Low,
}

fn default_codex_model() -> String {
    DEFAULT_CODEX_MODEL.to_string()
}

fn default_codex_timeout_seconds() -> u64 {
    DEFAULT_CODEX_TIMEOUT_SECONDS
}

fn default_processing_provider() -> String {
    "openai-compatible".to_string()
}

impl Default for CodexProviderConfig {
    fn default() -> Self {
        Self {
            codex_home_mode: CodexHomeMode::ClawscribeIsolated,
            codex_home_path: Some(default_isolated_codex_home().to_string_lossy().to_string()),
            use_existing_user_codex_session: false,
            codex_binary_path: None,
            model: default_codex_model(),
            timeout_seconds: DEFAULT_CODEX_TIMEOUT_SECONDS,
        }
    }
}

impl Default for ProcessingConfig {
    fn default() -> Self {
        Self {
            provider: default_processing_provider(),
            codex: CodexProviderConfig::default(),
        }
    }
}

impl Default for ClawScribeProcessingConfig {
    fn default() -> Self {
        Self {
            processing: ProcessingConfig::default(),
        }
    }
}

impl CodexProviderConfig {
    fn effective_home_mode(&self) -> CodexHomeMode {
        CodexHomeMode::ClawscribeIsolated
    }

    pub fn effective_codex_home(&self) -> Option<PathBuf> {
        match self.effective_home_mode() {
            // A saved value that does not pass the checks (an older save, or a
            // file edited by hand) is not used: the default folder is.
            CodexHomeMode::ClawscribeIsolated => self
                .codex_home_path
                .as_ref()
                .and_then(|value| validate_codex_home(value).ok())
                .or_else(|| Some(default_isolated_codex_home())),
            CodexHomeMode::ExistingUserCodexSession => None,
        }
    }
}

impl CodexAppServerProvider {
    pub(super) fn custom_home_key(&self) -> Option<String> {
        self.codex_home
            .as_deref()
            .map(codex_path_key)
            .filter(|home| *home != codex_path_key(&default_isolated_codex_home()))
    }

    pub fn new(config: CodexProviderConfig, app_server_binary: PathBuf) -> Result<Self, String> {
        let codex_home = config.effective_codex_home();
        if let Some(home) = &codex_home {
            prepare_isolated_codex_home(home, &config.model)?;
        }
        Ok(Self {
            config,
            app_server_binary,
            codex_home,
            required_account: None,
            dispatch_check: None,
        })
    }

    /// This provider, bound to the approved account for automatic notes.
    pub(crate) fn requiring_account(mut self, hash: &str) -> Self {
        self.required_account = Some(hash.to_owned());
        self
    }

    /// This provider, asking `check` before every thread and turn it starts.
    pub(crate) fn with_dispatch_check(
        mut self,
        check: super::request_config::DispatchCheck,
    ) -> Self {
        self.dispatch_check = Some(DispatchGate(check));
        self
    }

    /// Reads the signed-in account through `account/read`. Sends no meeting content.
    pub(crate) async fn signed_in_account(&self) -> super::request_config::AccountState {
        use super::request_config::AccountState;
        if validate_codex_runtime_file(&self.app_server_binary).is_err() {
            return AccountState::Unreadable;
        }
        let Ok(mut session) = AppServerSession::start(self).await else {
            return AccountState::Unreadable;
        };
        let account = session.account_read().await;
        session.cleanup().await;
        match account {
            Ok(account) => codex_account_identity(&account),
            Err(error) if is_auth_failure_message(&error) => AccountState::SignedOut,
            Err(_) => AccountState::Unreadable,
        }
    }

    pub async fn check_installation(&self) -> Result<CodexInstallationStatus, String> {
        validate_codex_runtime_file(&self.app_server_binary)?;
        let codex_home = self
            .codex_home
            .as_ref()
            .map(|p| p.to_string_lossy().to_string())
            .unwrap_or_else(|| default_isolated_codex_home().to_string_lossy().to_string());
        let account = match AppServerSession::start(self).await {
            Ok(mut session) => match session.account_read().await {
                Ok(account) => account,
                Err(e) if is_auth_failure_message(&e) => CodexAccountState::unauthenticated(),
                Err(e) => CodexAccountState {
                    auth_status: Some(format!("unknown: {}", redact_secrets(&e))),
                    ..CodexAccountState::default()
                },
            },
            Err(e) => CodexAccountState {
                auth_status: Some(format!("app-server unavailable: {}", redact_secrets(&e))),
                ..CodexAccountState::default()
            },
        };

        Ok(CodexInstallationStatus {
            found: true,
            version: Some(CODEX_RUNTIME_VERSION.to_string()),
            path: Some(self.app_server_binary.to_string_lossy().to_string()),
            runtime_sha256: Some(CODEX_RUNTIME_SHA256.to_string()),
            runtime_source_package: Some(CODEX_RUNTIME_SOURCE_PACKAGE.to_string()),
            runtime_source_url: Some(CODEX_RUNTIME_SOURCE_URL.to_string()),
            runtime_kind: "codex-app-server".to_string(),
            codex_home,
            codex_home_mode: self.config.effective_home_mode(),
            auth_status: account.auth_status,
            account_email: account.account_email,
            plan_type: account.plan_type,
            rate_limit_state: account.rate_limit_state,
            desktop_app_detected: false,
            install_command: Some(codex_install_repair_plan().recommended.command),
            message: format!(
                "Bundled Codex app-server runtime found: {CODEX_RUNTIME_VERSION} ({CODEX_RUNTIME_TARGET})."
            ),
        })
    }

    pub async fn login_browser(&self) -> Result<CodexCommandStatus, String> {
        validate_codex_runtime_file(&self.app_server_binary)?;
        let session = AppServerSession::start(self).await?;
        session.login("chatgpt").await
    }

    pub async fn login_device(&self) -> Result<CodexCommandStatus, String> {
        validate_codex_runtime_file(&self.app_server_binary)?;
        let session = AppServerSession::start(self).await?;
        session.login("chatgptDeviceCode").await
    }

    pub async fn logout(&self) -> Result<CodexCommandStatus, String> {
        validate_codex_runtime_file(&self.app_server_binary)?;
        let mut session = AppServerSession::start(self).await?;
        let result = session
            .request("account/logout", serde_json::json!({}))
            .await?;
        Ok(CodexCommandStatus {
            success: true,
            exit_code: None,
            stdout: truncate_for_log(&result.to_string()),
            stderr: String::new(),
            message: "Codex app-server logout completed.".to_string(),
        })
    }

    pub async fn test_app_server(&self) -> Result<CodexCommandStatus, String> {
        validate_codex_runtime_file(&self.app_server_binary)?;
        let mut session = AppServerSession::start(self).await?;
        let account = session.account_read().await.unwrap_or_else(|e| {
            if is_auth_failure_message(&e) {
                CodexAccountState::unauthenticated()
            } else {
                CodexAccountState {
                    auth_status: Some(format!("unknown: {}", redact_secrets(&e))),
                    ..CodexAccountState::default()
                }
            }
        });
        Ok(CodexCommandStatus {
            success: true,
            exit_code: None,
            stdout: format!(
                "initialize ok\naccount/read: {}",
                account.auth_status.unwrap_or_else(|| "unknown".to_string())
            ),
            stderr: session.take_stderr().await,
            message: "Codex app-server initialize handshake succeeded.".to_string(),
        })
    }

    pub async fn list_models(&self) -> Result<Vec<CodexModelInfo>, String> {
        validate_codex_runtime_file(&self.app_server_binary)?;
        let mut session = AppServerSession::start(self).await?;
        let mut models = Vec::new();
        let mut cursor: Option<String> = None;
        // Bounded so a misbehaving runtime cannot page forever.
        for _ in 0..20 {
            let result = session
                .request(
                    "model/list",
                    serde_json::json!({
                        "limit": 100,
                        "includeHidden": false,
                        "cursor": cursor,
                    }),
                )
                .await?;
            models.extend(parse_codex_model_list(&result).unwrap_or_default());
            cursor = json_string_at(&result, &["nextCursor"]).filter(|c| !c.is_empty());
            if cursor.is_none() {
                break;
            }
        }
        if models.is_empty() {
            return Err(
                "Codex app-server model/list returned no picker-visible models".to_string(),
            );
        }
        Ok(models)
    }

    pub async fn test_processing(
        &self,
        _scratch_parent: Option<&Path>,
    ) -> Result<CodexCommandStatus, String> {
        validate_codex_runtime_file(&self.app_server_binary)?;
        let mut session = AppServerSession::start(self).await?;
        session.require_authenticated().await?;
        let output = session
            .process_turn(
                &self.config.model,
                "ClawScribe Codex app-server smoke test",
                None,
                serde_json::json!({ "meeting_id": "codex-smoke-test" }),
            )
            .await?;
        let _parsed = parse_meeting_output(&output)?;
        Ok(CodexCommandStatus {
            success: true,
            exit_code: None,
            stdout: truncate_for_log(&output),
            stderr: session.take_stderr().await,
            message: "Codex app-server test meeting processing succeeded.".to_string(),
        })
    }

    pub async fn process_meeting(
        &self,
        request: CodexMeetingProcessRequest,
    ) -> Result<CodexProcessingResult, String> {
        self.process_meeting_with_progress(
            request,
            None,
            &super::context_budget::Reduction::default(),
        )
        .await
    }

    pub(crate) async fn process_meeting_with_progress(
        &self,
        request: CodexMeetingProcessRequest,
        cancellation: Option<&tokio_util::sync::CancellationToken>,
        reduction: &super::context_budget::Reduction,
    ) -> Result<CodexProcessingResult, String> {
        let overhead = build_meeting_prompt().len()
            + output_schema_json().len()
            + request.custom_prompt.as_ref().map_or(0, String::len)
            + request.meeting_title.as_ref().map_or(0, String::len)
            + super::context_budget::CONCISE_RETRY.len()
            + 1024;
        let limits = super::context_budget::resolve(
            &super::llm_client::LLMProvider::Codex,
            &self.config.model,
            None,
            None,
        );
        let budget = limits.input(
            &super::llm_client::LLMProvider::Codex,
            &self.config.model,
            overhead,
        )?;
        let piece_budget = limits.extraction().input(
            &super::llm_client::LLMProvider::Codex,
            &self.config.model,
            super::context_budget::EXTRACT_FACTS.len() + 256,
        )?;
        let scratch_dir = request
            .scratch_root
            .unwrap_or_else(default_codex_runs_root)
            .join(sanitize_path_segment(&request.meeting_id))
            .join(format!("run-{}", uuid::Uuid::new_v4()));
        fs::create_dir_all(&scratch_dir)
            .map_err(|e| format!("Failed to create Codex run folder: {e}"))?;

        let _scratch_cleanup = RunScratch(scratch_dir.clone());
        let output_dir = request
            .output_dir
            .clone()
            .ok_or("Meeting output folder is unavailable. Reopen the meeting and try again.")?;
        if output_dir.starts_with(&scratch_dir) {
            return Err("Meeting output folder must be separate from scratch data".into());
        }
        let transcript_path = scratch_dir.join("transcript.md");
        let metadata_path = scratch_dir.join("metadata.json");
        let schema_path = scratch_dir.join("output-schema.json");
        let prompt_path = scratch_dir.join("prompt.md");
        let output_path = scratch_dir.join("codex-output.json");
        let final_path = scratch_dir.join("codex-final.md");

        fs::write(
            &transcript_path,
            normalize_transcript_markdown(&request.transcript),
        )
        .map_err(|e| format!("Failed to write transcript.md: {e}"))?;
        fs::write(
            &metadata_path,
            serde_json::to_string_pretty(&serde_json::json!({
                "meeting_id": request.meeting_id,
                "meeting_title": request.meeting_title,
            }))
            .map_err(|e| e.to_string())?,
        )
        .map_err(|e| format!("Failed to write metadata.json: {e}"))?;
        fs::write(&schema_path, output_schema_json())
            .map_err(|e| format!("Failed to write output-schema.json: {e}"))?;
        fs::write(&prompt_path, build_meeting_prompt())
            .map_err(|e| format!("Failed to write prompt.md: {e}"))?;
        validate_codex_runtime_file(&self.app_server_binary)?;
        let started = std::time::Instant::now();
        let scratch = scratch_dir.as_path();
        let custom_prompt = request.custom_prompt.as_deref();
        let metadata = serde_json::json!({
            "meeting_id": request.meeting_id,
            "meeting_title": request.meeting_title,
        });
        let metadata = &metadata;
        let (raw_output, _) = super::context_budget::generate_report(
            &request.transcript,
            budget,
            piece_budget,
            reduction,
            cancellation,
            |chunk| async move {
                self.run_text_prompt(&format!(
                    "{}\n\n<excerpt>{chunk}</excerpt>",
                    super::context_budget::EXTRACT_FACTS
                ))
                .await
                .and_then(|text| {
                    super::processor::require_summary_markdown(&text, "Meeting excerpt")
                })
            },
            |transcript, retry| async move {
                let adjusted = retry.then(|| {
                    format!(
                        "{}{}",
                        custom_prompt.unwrap_or_default(),
                        super::context_budget::CONCISE_RETRY,
                    )
                });
                let mut session = AppServerSession::start_in(self, Some(scratch)).await?;
                session.require_authenticated().await?;
                match session
                    .process_turn(
                        &self.config.model,
                        &transcript,
                        adjusted.as_deref().or(custom_prompt),
                        metadata.clone(),
                    )
                    .await
                {
                    Ok(output) => {
                        let _ = session.take_stderr().await;
                        Ok(output)
                    }
                    Err(error) => {
                        let status = CodexCommandStatus {
                            success: false,
                            exit_code: None,
                            stdout: String::new(),
                            stderr: session.take_stderr().await,
                            message: redact_secrets(&error),
                        };
                        write_processing_log(scratch, &status, started.elapsed(), "failed")?;
                        Err(status.message)
                    }
                }
            },
        )
        .await?;
        let structured_output =
            super::sources::expand_output(parse_meeting_output(&raw_output)?, &request.sources)?;
        let markdown = render_meeting_notes_markdown(&request.meeting_title, &structured_output);
        let follow_up = render_follow_up_email(&structured_output.follow_up_email);
        fs::create_dir_all(&output_dir)
            .map_err(|e| format!("Failed to create Codex output folder: {e}"))?;
        let final_output_path = output_dir.join("meeting-output.json");
        let notes_path = output_dir.join("meeting-notes.md");
        let follow_up_path = output_dir.join("follow-up-email.md");
        fs::write(
            &final_output_path,
            serde_json::to_string_pretty(&structured_output).map_err(|e| e.to_string())?,
        )
        .map_err(|e| format!("Failed to write meeting-output.json: {e}"))?;
        fs::write(&notes_path, &markdown)
            .map_err(|e| format!("Failed to write meeting-notes.md: {e}"))?;
        fs::write(&follow_up_path, &follow_up)
            .map_err(|e| format!("Failed to write follow-up-email.md: {e}"))?;
        fs::write(
            &output_path,
            serde_json::to_string_pretty(&structured_output).map_err(|e| e.to_string())?,
        )
        .map_err(|e| format!("Failed to write codex-output.json: {e}"))?;
        fs::write(&final_path, &markdown)
            .map_err(|e| format!("Failed to write codex-final.md: {e}"))?;
        let status = CodexCommandStatus {
            success: true,
            exit_code: None,
            stdout: "Codex app-server turn completed.".to_string(),
            stderr: String::new(),
            message: "Codex app-server meeting processing succeeded.".to_string(),
        };
        write_processing_log(&output_dir, &status, started.elapsed(), "completed")?;
        Ok(CodexProcessingResult {
            meeting_id: request.meeting_id,
            scratch_dir: scratch_dir.to_string_lossy().to_string(),
            output_json_path: final_output_path.to_string_lossy().to_string(),
            notes_markdown_path: notes_path.to_string_lossy().to_string(),
            follow_up_email_path: follow_up_path.to_string_lossy().to_string(),
            processing_log_path: output_dir
                .join("processing-log.json")
                .to_string_lossy()
                .to_string(),
            structured_output,
            markdown,
        })
    }

    /// Run a one-off text prompt through the Codex app-server and return the raw
    /// model output (no meeting contract). Used for Planner title/notes polish so
    /// Codex has the same AI-polish path as the other providers.
    pub async fn run_text_prompt(&self, prompt: &str) -> Result<String, String> {
        let provider = self.clone();
        let prompt = prompt.to_owned();
        let deadline =
            tokio::time::Instant::now() + Duration::from_secs(self.config.timeout_seconds.max(30));
        super::llm_client::supervise(
            &tokio_util::sync::CancellationToken::new(),
            deadline,
            Duration::from_secs(5),
            move |token| async move { provider.run_text_prompt_cancellable(&prompt, &token).await },
        )
        .await
    }

    /// The configured-text supervisor retains this future through cleanup.
    pub(crate) async fn run_text_prompt_cancellable(
        &self,
        prompt: &str,
        token: &tokio_util::sync::CancellationToken,
    ) -> Result<String, String> {
        if token.is_cancelled() {
            return Err("Codex answer cancelled".into());
        }
        let binary = self.app_server_binary.clone();
        let verification =
            tokio::task::spawn_blocking(move || validate_codex_runtime_file(&binary));
        tokio::select! {biased;_=token.cancelled()=>return Err("Codex answer cancelled".into()),result=verification=>result.map_err(|_|"Bundled Codex validation failed")??};
        let mut command = TokioCommand::new(&self.app_server_binary);
        command.arg("app-server");
        let mut session = AppServerSession::spawn_command(self, command, None)?;
        session
            .complete_text(&self.config.model, prompt, token)
            .await
    }
}

#[derive(Debug, Clone)]
pub struct CodexMeetingProcessRequest {
    pub sources: Vec<crate::summary::sources::SummarySource>,
    pub meeting_id: String,
    pub meeting_title: Option<String>,
    pub transcript: String,
    pub custom_prompt: Option<String>,
    pub output_dir: Option<PathBuf>,
    pub scratch_root: Option<PathBuf>,
}

#[tauri::command]
pub async fn codex_get_config<R: Runtime>(
    app: AppHandle<R>,
) -> Result<ClawScribeProcessingConfig, String> {
    let mut config = load_processing_config(&app)?;
    config.processing.codex = normalize_codex_config(config.processing.codex);
    Ok(config)
}

#[tauri::command]
pub async fn codex_save_config<R: Runtime>(
    app: AppHandle<R>,
    config: CodexProviderConfig,
) -> Result<ClawScribeProcessingConfig, String> {
    // The isolated profile folder is the one setting that names a place on disk:
    // it is created, and a `config.toml` is written in it. It must be a local
    // folder that is neither the user's own Codex profile nor a system folder.
    let _route = super::automatic::ROUTE_CHANGE_LOCK.lock().await;
    // A validated save can repair unreadable settings, but cannot carry an
    // approval or a custom-folder grant over from an unknown route.
    let saved = load_processing_config(&app);
    let repairing = saved.is_err();
    let mut full = saved.unwrap_or_default();
    let mut config = config;
    let mut taken = None;
    if let Some(value) = config
        .codex_home_path
        .clone()
        .filter(|value| !value.trim().is_empty())
    {
        let validated = validate_codex_home(&value)?;
        let unchanged = full
            .processing
            .codex
            .codex_home_path
            .as_deref()
            .is_some_and(|saved| {
                codex_path_key(&expand_windows_style_appdata(&saved.to_string()))
                    == codex_path_key(&validated)
            });
        if !unchanged
            && codex_path_key(&validated) != codex_path_key(&default_isolated_codex_home())
        {
            // A different folder is accepted only if the user chose it in the
            // core's folder picker (`pick_codex_home_folder`) in this session.
            let grant = crate::file_grants::take(crate::file_grants::Purpose::CodexHome, &value)?;
            if let Err(message) = codex_home_usable(&grant.path) {
                crate::file_grants::give_back(crate::file_grants::Purpose::CodexHome, &grant);
                return Err(message);
            }
            config.codex_home_path = Some(grant.path.to_string_lossy().into_owned());
            taken = Some(grant);
        }
    }
    let previous = normalize_codex_config(full.processing.codex);
    full.processing.codex = normalize_codex_config(config);
    let next = &full.processing.codex;
    let changed = repairing
        || previous.model.trim() != next.model.trim()
        || previous
            .effective_codex_home()
            .as_deref()
            .map(codex_path_key)
            != next.effective_codex_home().as_deref().map(codex_path_key)
        || previous
            .codex_binary_path
            .as_deref()
            .unwrap_or_default()
            .trim()
            != next.codex_binary_path.as_deref().unwrap_or_default().trim();
    let approval = if changed {
        super::automatic::invalidate_selected_provider(&app, super::llm_client::LLMProvider::Codex)
            .await
    } else {
        Ok(())
    };
    if let Err(error) = approval.and_then(|_| save_processing_config(&app, &full)) {
        if let Some(grant) = &taken {
            crate::file_grants::give_back(crate::file_grants::Purpose::CodexHome, grant);
        }
        return Err(error);
    }
    Ok(full)
}

#[tauri::command]
pub async fn codex_check_installation<R: Runtime>(
    app: AppHandle<R>,
) -> Result<CodexInstallationStatus, String> {
    let config = normalize_codex_config(
        load_processing_config(&app)
            .unwrap_or_default()
            .processing
            .codex,
    );
    codex_installation_status_for_config(&app, config).await
}

#[tauri::command]
pub async fn codex_list_models<R: Runtime>(
    app: AppHandle<R>,
) -> Result<Vec<CodexModelInfo>, String> {
    provider_from_app(&app)?.list_models().await
}

#[tauri::command]
pub async fn codex_find_automatically<R: Runtime>(
    app: AppHandle<R>,
) -> Result<CodexInstallationStatus, String> {
    let mut config = normalize_codex_config(
        load_processing_config(&app)
            .unwrap_or_default()
            .processing
            .codex,
    );
    config.codex_binary_path = None;
    codex_installation_status_for_config(&app, config).await
}

#[tauri::command]
pub fn codex_prepare_install_command() -> CodexInstallRepairPlan {
    codex_install_repair_plan()
}

#[tauri::command]
pub async fn codex_login_browser<R: Runtime>(
    app: AppHandle<R>,
) -> Result<CodexCommandStatus, String> {
    let provider = provider_from_app(&app)?;
    let _ = app.emit("codex-auth-progress", "Starting Codex browser login");
    let status = provider.login_browser().await?;
    let _ = app.emit("codex-auth-progress", status.message.clone());
    Ok(status)
}

#[tauri::command]
pub async fn codex_login_device<R: Runtime>(
    app: AppHandle<R>,
) -> Result<CodexCommandStatus, String> {
    let provider = provider_from_app(&app)?;
    let _ = app.emit("codex-auth-progress", "Starting Codex device-code login");
    let status = provider.login_device().await?;
    let _ = app.emit("codex-auth-progress", status.message.clone());
    Ok(status)
}

#[tauri::command]
pub async fn codex_logout<R: Runtime>(app: AppHandle<R>) -> Result<CodexCommandStatus, String> {
    let provider = provider_from_app(&app)?;
    provider.logout().await
}

#[tauri::command]
pub async fn codex_test_app_server<R: Runtime>(
    app: AppHandle<R>,
) -> Result<CodexCommandStatus, String> {
    let provider = provider_from_app(&app)?;
    provider.test_app_server().await
}

#[tauri::command]
pub async fn codex_test_processing<R: Runtime>(
    app: AppHandle<R>,
) -> Result<CodexCommandStatus, String> {
    let provider = provider_from_app(&app)?;
    provider.test_processing(None).await
}

pub fn provider_from_app<R: Runtime>(
    app: &AppHandle<R>,
) -> Result<CodexProcessingProvider, String> {
    let config = normalize_codex_config(
        load_processing_config(app)
            .unwrap_or_default()
            .processing
            .codex,
    );
    let runtime = discover_codex_app_server(app, config.codex_binary_path.as_deref())?;
    validate_codex_runtime_file(&runtime)?;
    CodexAppServerProvider::new(config, runtime)
}

pub fn discover_codex_app_server<R: Runtime>(
    app: &AppHandle<R>,
    configured_path: Option<&str>,
) -> Result<PathBuf, String> {
    let resource_dir = app.path().resource_dir().ok();
    discover_codex_app_server_from(configured_path, resource_dir.as_deref())
}

pub fn discover_codex_binary<R: Runtime>(
    app: &AppHandle<R>,
    configured_path: Option<&str>,
) -> Result<PathBuf, String> {
    discover_codex_app_server(app, configured_path)
}

fn discover_codex_app_server_from(
    configured_path: Option<&str>,
    resource_dir: Option<&Path>,
) -> Result<PathBuf, String> {
    if let Some(path) = configured_path.filter(|s| !s.trim().is_empty()) {
        let candidate = PathBuf::from(path);
        if is_windowsapps_path(&candidate) {
            return Err(CODEX_WINDOWSAPPS_REJECTED.to_string());
        }
        return Err(format!(
            "Configured global Codex executable paths are no longer supported: {}. Codex app-server mode requires a bundled/pinned ClawScribe runtime or a controlled ClawScribe runtime installer.",
            candidate.display()
        ));
    }

    if let Some(resource_dir) = resource_dir {
        for candidate in bundled_codex_app_server_candidates(resource_dir) {
            if candidate.is_file() {
                return Ok(candidate);
            }
        }
    }

    Err(CODEX_APP_SERVER_MISSING.to_string())
}

async fn codex_installation_status_for_config<R: Runtime>(
    app: &AppHandle<R>,
    config: CodexProviderConfig,
) -> Result<CodexInstallationStatus, String> {
    let codex_home = config
        .effective_codex_home()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| default_isolated_codex_home().to_string_lossy().to_string());
    match discover_codex_app_server(app, config.codex_binary_path.as_deref()) {
        Ok(runtime) => {
            CodexAppServerProvider::new(config, runtime)?
                .check_installation()
                .await
        }
        Err(message) => Ok(CodexInstallationStatus {
            found: false,
            version: None,
            path: None,
            runtime_sha256: Some(CODEX_RUNTIME_SHA256.to_string()),
            runtime_source_package: Some(CODEX_RUNTIME_SOURCE_PACKAGE.to_string()),
            runtime_source_url: Some(CODEX_RUNTIME_SOURCE_URL.to_string()),
            runtime_kind: "codex-app-server".to_string(),
            codex_home,
            codex_home_mode: config.effective_home_mode(),
            auth_status: None,
            account_email: None,
            plan_type: None,
            rate_limit_state: None,
            desktop_app_detected: false,
            install_command: Some(codex_install_repair_plan().recommended.command),
            message,
        }),
    }
}

fn is_windowsapps_path(path: &Path) -> bool {
    path.to_string_lossy()
        .to_ascii_lowercase()
        .replace('/', "\\")
        .contains("\\windowsapps\\")
}

fn codex_install_repair_plan() -> CodexInstallRepairPlan {
    let recommended = CodexInstallCommand {
        label: "Repair bundled Codex app-server runtime".to_string(),
        shell: "ClawScribe".to_string(),
        command:
            "Repair or reinstall ClawScribe so the bundled Codex app-server runtime is restored."
                .to_string(),
    };

    CodexInstallRepairPlan {
        requires_confirmation: true,
        docs_url: "docs/auth/codex-auth.md".to_string(),
        message: "Bundled Codex runtime is missing or damaged. Repair/reinstall ClawScribe. This build will not use global codex.exe, PATH, WindowsApps, or user-browsed Store app internals. OpenAI API-key authentication continues to work without Codex.".to_string(),
        recommended,
        alternatives: vec![],
    }
}

pub fn codex_runtime_required_for_provider(provider: &str) -> bool {
    matches!(provider, "codex" | "codex-login" | "codex-chatgpt")
}

fn bundled_codex_app_server_candidates(resource_dir: &Path) -> Vec<PathBuf> {
    let exe = if cfg!(target_os = "windows") {
        "codex-app-server.exe"
    } else {
        "codex-app-server"
    };
    let mut candidates = vec![
        resource_dir.join("codex-app-server").join(exe),
        resource_dir.join("codex").join("app-server").join(exe),
        resource_dir.join("bin").join("codex").join(exe),
        resource_dir.join(exe),
    ];
    if cfg!(target_os = "windows") {
        let target_exe = format!("codex-app-server-{CODEX_RUNTIME_TARGET}.exe");
        candidates.insert(0, resource_dir.join(&target_exe));
        candidates.insert(0, resource_dir.join("binaries").join(&target_exe));
    }
    candidates
}

fn normalize_codex_config(mut config: CodexProviderConfig) -> CodexProviderConfig {
    if config.model.trim().is_empty() || config.model.trim() == LEGACY_DEFAULT_CODEX_MODEL {
        config.model = default_codex_model();
    }
    if config.timeout_seconds == 0 {
        config.timeout_seconds = DEFAULT_CODEX_TIMEOUT_SECONDS;
    }
    config.use_existing_user_codex_session = false;
    config.codex_home_mode = CodexHomeMode::ClawscribeIsolated;
    if config
        .codex_home_path
        .as_deref()
        .unwrap_or("")
        .trim()
        .is_empty()
    {
        config.codex_home_path = Some(default_isolated_codex_home().to_string_lossy().to_string());
    }
    config
}

fn load_processing_config<R: Runtime>(
    app: &AppHandle<R>,
) -> Result<ClawScribeProcessingConfig, String> {
    let path = processing_config_path(app)?;
    if !path.exists() {
        return Ok(ClawScribeProcessingConfig::default());
    }
    let raw =
        fs::read_to_string(&path).map_err(|e| format!("Failed to read processing config: {e}"))?;
    serde_json::from_str(&raw).map_err(|e| format!("Invalid processing config: {e}"))
}

fn save_processing_config<R: Runtime>(
    app: &AppHandle<R>,
    config: &ClawScribeProcessingConfig,
) -> Result<(), String> {
    let path = processing_config_path(app)?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent).map_err(|e| format!("Failed to create config folder: {e}"))?;
    }
    fs::write(
        &path,
        serde_json::to_string_pretty(config).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("Failed to write processing config: {e}"))
}

fn processing_config_path<R: Runtime>(app: &AppHandle<R>) -> Result<PathBuf, String> {
    let dir = app
        .path()
        .app_config_dir()
        .map_err(|e| format!("Failed to resolve app config directory: {e}"))?;
    Ok(dir.join("processing-config.json"))
}

const CODEX_HOME_REFUSED: &str =
    "Choose a folder on a local drive for ClawScribe's own Codex profile, not your Codex profile or a system folder";

fn codex_path_key(path: &Path) -> String {
    let text = path.to_string_lossy().replace('\\', "/");
    #[cfg(windows)]
    let text = text.to_ascii_lowercase();
    let trimmed = text.trim_end_matches('/');
    if trimmed.is_empty() || trimmed.ends_with(':') {
        text
    } else {
        trimmed.to_string()
    }
}

/// The path with links resolved as far as it exists (the rest is kept as given).
fn codex_resolved_key(path: &Path) -> String {
    let mut existing = path.to_path_buf();
    let mut rest: Vec<std::ffi::OsString> = Vec::new();
    while !existing.exists() {
        match (
            existing.file_name().map(ToOwned::to_owned),
            existing.parent().map(Path::to_path_buf),
        ) {
            (Some(name), Some(parent)) => {
                rest.push(name);
                existing = parent;
            }
            _ => break,
        }
    }
    let mut resolved =
        crate::database::meeting_files::plain_path(&existing.canonicalize().unwrap_or(existing));
    for name in rest.into_iter().rev() {
        resolved.push(name);
    }
    codex_path_key(&resolved)
}

/// The `CODEX_HOME` the user may choose for ClawScribe's own profile: a local
/// absolute path (checked as text before any filesystem call, after `%APPDATA%`
/// is expanded), not the user's own Codex profile (`~/.codex`, or `CODEX_HOME`
/// of the environment) nor a folder containing or inside it, and not a profile,
/// application-data or system folder itself.
fn validate_codex_home(value: &str) -> Result<PathBuf, String> {
    let expanded = expand_windows_style_appdata(&value.trim().to_string());
    if !crate::local_path::is_local_path_text(&expanded.to_string_lossy()) {
        return Err(CODEX_HOME_REFUSED.into());
    }
    let resolved_key = codex_resolved_key(&expanded);
    let own_profiles: Vec<PathBuf> = dirs::home_dir()
        .map(|home| home.join(".codex"))
        .into_iter()
        .chain(std::env::var_os("CODEX_HOME").map(PathBuf::from))
        .collect();
    for profile in own_profiles {
        let profile_key = codex_resolved_key(&profile);
        let inside = resolved_key == profile_key
            || resolved_key.starts_with(&format!("{profile_key}/"))
            || profile_key.starts_with(&format!("{resolved_key}/"));
        if inside {
            return Err(CODEX_HOME_REFUSED.into());
        }
    }
    let protected = crate::audio::recording_preferences::protected_folders(None);
    let is_protected = protected
        .exact
        .iter()
        .any(|folder| codex_resolved_key(folder) == resolved_key)
        || protected.trees.iter().any(|folder| {
            let key = codex_resolved_key(folder);
            resolved_key == key || resolved_key.starts_with(&format!("{key}/"))
        });
    if is_protected {
        return Err(CODEX_HOME_REFUSED.into());
    }
    Ok(expanded)
}

/// The file the core writes into a Codex profile folder it has claimed. A folder
/// without it is never modified, so a folder that merely looks like a Codex home
/// (or the user's real one) cannot be rewritten or emptied.
const CODEX_HOME_MARKER: &str = ".clawscribe-codex-home";

#[derive(Debug, PartialEq, Eq)]
enum HomeState {
    /// Does not exist yet: it will be created.
    New,
    /// Exists with nothing in it.
    Empty,
    /// Carries the marker: it is ClawScribe's.
    Marked,
    /// Holds other files and no marker: not ours.
    Foreign,
}

fn codex_home_state(home: &Path) -> HomeState {
    let Ok(metadata) = fs::symlink_metadata(home) else {
        return HomeState::New;
    };
    if !metadata.is_dir() || metadata.file_type().is_symlink() {
        return HomeState::Foreign;
    }
    let marker = fs::symlink_metadata(home.join(CODEX_HOME_MARKER)).is_ok_and(|m| m.is_file());
    if marker {
        return HomeState::Marked;
    }
    match fs::read_dir(home) {
        Ok(mut entries) => {
            if entries.next().is_none() {
                HomeState::Empty
            } else {
                HomeState::Foreign
            }
        }
        Err(_) => HomeState::Foreign,
    }
}

/// A folder the user may pick as ClawScribe's Codex profile: it passes the
/// path rules and is new, empty or already ClawScribe's.
fn codex_home_usable(home: &Path) -> Result<(), String> {
    validate_codex_home(&home.to_string_lossy())?;
    if codex_home_state(home) == HomeState::Foreign {
        return Err("That folder already holds other files. Choose a new or empty folder for ClawScribe's Codex profile.".into());
    }
    Ok(())
}

/// Claims a profile folder on first use: creates it and writes the marker. The
/// default folder (ClawScribe's own location since earlier versions) is
/// claimed even if it predates the marker; any other folder must be new, empty
/// or already marked. Nothing in a folder that is not ClawScribe's is touched.
fn claim_codex_home(home: &Path) -> Result<(), String> {
    let is_default = codex_path_key(home) == codex_path_key(&default_isolated_codex_home());
    match codex_home_state(home) {
        HomeState::Marked => return Ok(()),
        HomeState::Foreign if !is_default => {
            return Err("The Codex profile folder holds other files and is not ClawScribe's. Choose a new or empty folder.".into())
        }
        _ => {}
    }
    fs::create_dir_all(home).map_err(|_| "Failed to create isolated Codex profile".to_string())?;
    fs::write(
        home.join(CODEX_HOME_MARKER),
        "This folder is ClawScribe's own Codex profile.\n",
    )
    .map_err(|_| "Failed to mark the isolated Codex profile".to_string())
}

/// A custom Codex profile folder of an earlier version holds files and has no
/// marker, so it would be refused. The marker is written into it, and nothing
/// else in it is touched, when it passes the path rules. Returns whether a
/// marker was written.
fn mark_custom_home(home: &Path) -> Result<bool, String> {
    validate_codex_home(&home.to_string_lossy())?;
    match codex_home_state(home) {
        HomeState::Foreign | HomeState::Empty => {
            fs::write(
                home.join(CODEX_HOME_MARKER),
                "This folder is ClawScribe's own Codex profile.\n",
            )
            .map_err(|_| "Failed to mark the Codex profile".to_string())?;
            Ok(true)
        }
        HomeState::Marked | HomeState::New => Ok(false),
    }
}

/// The first start of this build: the custom Codex home configured by an earlier
/// version is marked once, so Codex summaries keep working and the folder can be
/// chosen again. Recorded in the core-owned trust state.
pub(crate) fn mark_custom_home_once<R: Runtime>(app: &AppHandle<R>) {
    use tauri_plugin_store::StoreExt;
    let Ok(store) = app.store(crate::trusted_roots::STORE_FILE) else {
        return;
    };
    if crate::trusted_roots::read(store.as_ref()).codex_done {
        return;
    }
    let configured = load_processing_config(app)
        .ok()
        .and_then(|full| full.processing.codex.codex_home_path)
        .filter(|value| !value.trim().is_empty())
        .map(|value| expand_windows_style_appdata(&value));
    if let Some(home) = configured
        .filter(|home| codex_path_key(home) != codex_path_key(&default_isolated_codex_home()))
    {
        if let Err(message) = mark_custom_home(&home) {
            log::warn!("The custom Codex profile folder was not marked: {message}");
        }
    }
    let _ = crate::trusted_roots::mark_codex_done(store.as_ref());
}

/// Opens the folder dialog for ClawScribe's Codex profile. Returns the chosen
/// folder, which `codex_save_config` then accepts once.
#[tauri::command]
pub async fn pick_codex_home_folder<R: Runtime>(
    app: AppHandle<R>,
) -> Result<Option<String>, String> {
    use tauri_plugin_dialog::DialogExt;
    let chosen = tokio::task::spawn_blocking(move || {
        app.dialog()
            .file()
            .blocking_pick_folder()
            .and_then(|path| path.into_path().ok())
    })
    .await
    .map_err(|_| "The folder dialog failed".to_string())?;
    let Some(folder) = chosen else {
        return Ok(None);
    };
    codex_home_usable(&folder)?;
    crate::file_grants::grant(crate::file_grants::Purpose::CodexHome, &folder)?;
    Ok(Some(folder.to_string_lossy().into_owned()))
}

fn default_isolated_codex_home() -> PathBuf {
    if let Some(root) = crate::database::recovery::data_dir() {
        return root.join("codex");
    }
    dirs::data_dir()
        .unwrap_or_else(|| std::env::current_dir().unwrap_or_else(|_| PathBuf::from(".")))
        .join("ClawScribe")
        .join("codex")
}

/// A run owns only its meeting-scoped scratch directory, including on cancellation.
struct RunScratch(PathBuf);
impl Drop for RunScratch {
    fn drop(&mut self) {
        let parent = self.0.parent().map(Path::to_path_buf);
        if fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
            if let Some(parent) = parent {
                let _ = fs::remove_dir(parent);
            }
        } else if let Ok(runtime) = tokio::runtime::Handle::try_current() {
            // Retry only this unique run, never a replacement run for the same meeting.
            let path = self.0.clone();
            runtime.spawn(async move {
                for _ in 0..10 {
                    sleep(Duration::from_millis(200)).await;
                    if tokio::fs::remove_dir_all(&path).await.is_ok() || !path.exists() {
                        if let Some(parent) = parent {
                            let _ = tokio::fs::remove_dir(parent).await;
                        }
                        return;
                    }
                }
                log::warn!("Could not remove Codex scratch files after child exit");
            });
        }
    }
}

pub(crate) async fn ensure_meeting_output_dir(
    pool: &sqlx::SqlitePool,
    meeting: &str,
    app_data: &Path,
) -> Result<PathBuf, String> {
    let folder: Option<String> =
        sqlx::query_scalar("SELECT folder_path FROM active_meetings WHERE id = ?")
            .bind(meeting)
            .fetch_one(pool)
            .await
            .map_err(|_| "Could not read meeting output folder")?;
    if let Some(folder) = folder.filter(|path| !path.trim().is_empty()) {
        return Ok(PathBuf::from(folder));
    }
    let folder = meeting_outputs_dir(app_data, meeting);
    tokio::fs::create_dir_all(&folder)
        .await
        .map_err(|_| "Could not create meeting output folder")?;
    Ok(folder)
}

pub(crate) fn meeting_outputs_dir(app_data: &Path, meeting: &str) -> PathBuf {
    app_data
        .join("meeting-outputs")
        .join(sanitize_path_segment(meeting))
}

pub(crate) fn meeting_run_dir(root: &Path, meeting: &str) -> PathBuf {
    root.join(sanitize_path_segment(meeting))
}

pub(crate) async fn cleanup_orphaned_runs(pool: &sqlx::SqlitePool) {
    cleanup_orphaned_runs_at(pool, &default_codex_runs_root()).await;
}

async fn cleanup_orphaned_runs_at(pool: &sqlx::SqlitePool, root: &Path) {
    let Ok(ids) = sqlx::query_scalar::<_, String>(
        "SELECT id FROM meetings UNION SELECT meeting_id FROM pending_meeting_file_cleanup WHERE kind='codex'",
    )
        .fetch_all(pool)
        .await
    else {
        return;
    };
    let live: std::collections::HashSet<_> = ids
        .iter()
        .map(|id| crate::library::file_cleanup::directory_key(&meeting_run_dir(root, id)))
        .collect();
    let Ok(mut entries) = tokio::fs::read_dir(root).await else {
        return;
    };
    while let Ok(Some(entry)) = entries.next_entry().await {
        if !crate::database::meeting_files::is_cleanup_path(&entry.path())
            && entry
                .file_type()
                .await
                .is_ok_and(|kind| kind.is_dir() && !kind.is_symlink())
            && !live.contains(&crate::library::file_cleanup::directory_key(&entry.path()))
        {
            let _ = tokio::fs::remove_dir_all(entry.path()).await;
        }
    }
}

pub(crate) fn default_codex_runs_root() -> PathBuf {
    dirs::data_local_dir()
        .unwrap_or_else(|| std::env::temp_dir())
        .join("ClawScribe")
        .join("codex-runs")
}

fn expand_windows_style_appdata(value: &String) -> PathBuf {
    let appdata = std::env::var("APPDATA")
        .ok()
        .map(PathBuf::from)
        .or_else(dirs::data_dir);
    if let Some(base) = appdata {
        if value.starts_with("%APPDATA%\\") {
            return base.join(value.trim_start_matches("%APPDATA%\\"));
        }
        if value.starts_with("%APPDATA%/") {
            return base.join(value.trim_start_matches("%APPDATA%/"));
        }
    }
    PathBuf::from(value)
}

fn prepare_isolated_codex_home(home: &Path, model: &str) -> Result<(), String> {
    claim_codex_home(home)?;
    let path = home.join("config.toml");
    let existing = if path.exists() {
        fs::read_to_string(&path).map_err(|_| "Failed to read isolated Codex configuration")?
    } else {
        format!("# ClawScribe-owned Codex profile. Do not paste secrets here.\nmodel = \"{}\"\nsandbox_mode = \"read-only\"\napproval_policy = \"never\"\n", model.replace('"', ""))
    };
    let mut root = true;
    let mut lines = Vec::new();
    for line in existing.lines() {
        if line.trim_start().starts_with('[') {
            root = false;
        }
        if root
            && line
                .split_once('=')
                .is_some_and(|(key, _)| key.trim() == "cli_auth_credentials_store")
        {
            continue;
        }
        lines.push(line);
    }
    // A root key must precede tables; preserve every unrelated setting and comment.
    let config = format!(
        "cli_auth_credentials_store = \"keyring\"\n{}\n",
        lines.join("\n")
    );
    if config != existing {
        fs::write(&path, config)
            .map_err(|_| "Failed to update isolated Codex credential storage")?;
    }
    Ok(())
}

fn remove_legacy_auth_after_keyring_signin(home: &Path, authenticated: bool) {
    // Only in a profile that is ClawScribe's: nothing is deleted from a folder
    // without the marker.
    if authenticated
        && fs::symlink_metadata(home.join(CODEX_HOME_MARKER)).is_ok_and(|m| m.is_file())
    {
        if let Err(error) = fs::remove_file(home.join("auth.json")) {
            if error.kind() != std::io::ErrorKind::NotFound {
                log::warn!("Could not remove obsolete Codex credential file");
            }
        }
    }
}

fn json_rpc_request(id: u64, method: &str, params: Value) -> Value {
    serde_json::json!({
        "id": id,
        "method": method,
        "params": params,
    })
}

fn app_server_initialize_request(id: u64) -> Value {
    json_rpc_request(
        id,
        "initialize",
        serde_json::json!({
            "clientInfo": {
                "name": "ClawScribe",
                "title": "ClawScribe",
                "version": env!("CARGO_PKG_VERSION"),
            },
            "capabilities": {
                "experimentalApi": true
            },
        }),
    )
}

fn app_server_initialized_notification() -> Value {
    serde_json::json!({
        "method": "initialized",
        "params": {},
    })
}

#[cfg(test)]
fn app_server_account_read_request(id: u64) -> Value {
    json_rpc_request(id, "account/read", serde_json::json!({}))
}

#[cfg(test)]
fn app_server_login_start_request(id: u64, login_type: &str) -> Value {
    json_rpc_request(
        id,
        "account/login/start",
        serde_json::json!({
            "type": login_type,
        }),
    )
}

#[cfg(test)]
fn app_server_logout_request(id: u64) -> Value {
    json_rpc_request(id, "account/logout", serde_json::json!({}))
}

#[cfg(test)]
fn app_server_thread_start_request(id: u64) -> Value {
    json_rpc_request(id, "thread/start", serde_json::json!({}))
}

fn app_server_turn_start_request(
    id: u64,
    thread_id: &str,
    model: &str,
    transcript: &str,
    custom_prompt: Option<&str>,
    metadata: Value,
) -> Value {
    json_rpc_request(
        id,
        "turn/start",
        serde_json::json!({
            "threadId": thread_id,
            "model": model,
            "input": [{
                "type": "text",
            "text": build_app_server_turn_text(transcript, custom_prompt, metadata),
            }],
            "outputSchema": serde_json::from_str::<Value>(&output_schema_json()).expect("Meeting output schema must be valid JSON"),
        }),
    )
}

/// A turn carrying an arbitrary prompt (no meeting-notes contract). Used for
/// one-off tasks like Planner title/notes polishing.
fn raw_turn_start_request(id: u64, thread_id: &str, model: &str, prompt: &str) -> Value {
    json_rpc_request(
        id,
        "turn/start",
        serde_json::json!({
            "threadId": thread_id,
            "model": model,
            "input": [{ "type": "text", "text": prompt }],
        }),
    )
}

#[derive(Debug, Default)]
struct CodexAccountState {
    account_type: Option<String>,
    auth_status: Option<String>,
    account_email: Option<String>,
    plan_type: Option<String>,
    rate_limit_state: Option<String>,
}

impl CodexAccountState {
    fn unauthenticated() -> Self {
        Self {
            auth_status: Some("unauthenticated".to_string()),
            ..Self::default()
        }
    }

    fn is_unauthenticated(&self) -> bool {
        self.auth_status
            .as_deref()
            .map(|status| {
                let lower = status.to_ascii_lowercase();
                lower.contains("unauthenticated") || lower.contains("signed out")
            })
            .unwrap_or(false)
    }
}

// Pinned 0.169.0 ThreadStartParams / TurnStartParams. Apply independently of home mode.
fn restricted_thread_params(model: &str, cwd: &Path) -> Value {
    serde_json::json!({ "model": model, "cwd": cwd, "approvalPolicy": "never",
        "sandbox": "read-only", "ephemeral": true,
        "config": { "features.shell_tool": false, "features.unified_exec": false,
            "features.apply_patch_freeform": false, "features.apps": false,
            "features.multi_agent": false, "features.multi_agent_v2": false,
            "features.js_repl": false, "features.code_mode": false,
            "web_search": "disabled" } })
}

fn restrict_turn(request: &mut Value, cwd: &Path) {
    request["params"]["cwd"] = serde_json::json!(cwd);
    request["params"]["approvalPolicy"] = serde_json::json!("never");
    request["params"]["sandboxPolicy"] =
        serde_json::json!({"type": "readOnly", "networkAccess": false});
}

fn decline_server_request(message: &Value) -> Option<Value> {
    let id = message.get("id")?;
    let method = message.get("method")?.as_str()?;
    let result = match method {
        "item/commandExecution/requestApproval" | "item/fileChange/requestApproval" => {
            serde_json::json!({"decision": "decline"})
        }
        "item/permissions/requestApproval" => {
            serde_json::json!({"permissions": {}, "scope": "turn"})
        }
        "execCommandApproval" | "applyPatchApproval" => serde_json::json!({"decision": "denied"}),
        "item/tool/requestUserInput" => serde_json::json!({"answers": {}}),
        _ => {
            return Some(
                serde_json::json!({"id": id, "error": {"code": -32601, "message": "Tools are unavailable for meeting summaries"}}),
            )
        }
    };
    Some(serde_json::json!({"id": id, "result": result}))
}

struct AppServerSession {
    child: Child,
    stdin: ChildStdin,
    lines: BufReader<ChildStdout>,
    stderr_task: Option<tokio::task::JoinHandle<String>>,
    next_id: u64,
    timeout: Duration,
    overload_retries: usize,
    cwd: PathBuf,
    _scratch: Option<tempfile::TempDir>,
    codex_home: Option<PathBuf>,
    required_account: Option<String>,
    dispatch_check: Option<DispatchGate>,
    /// Saved answers are bounded in total; summary turns keep only the per-line cap.
    limit_received_bytes: bool,
    received_bytes: usize,
}

impl AppServerSession {
    /// Retained by the configured supervisor even when its caller disappears.
    async fn complete_text(
        &mut self,
        model: &str,
        prompt: &str,
        token: &tokio_util::sync::CancellationToken,
    ) -> Result<String, String> {
        self.limit_received_bytes = true;
        let result = tokio::select! {
            biased;
            _=token.cancelled()=>Err("Codex answer cancelled".into()),
            result=async {
                self.initialize().await?;
                self.require_authenticated().await?;
                self.process_raw_prompt(model,prompt).await
            }=>result,
        };
        self.cleanup().await;
        if token.is_cancelled() {
            return Err("Codex answer cancelled".into());
        }
        result
    }
    async fn start(provider: &CodexAppServerProvider) -> Result<Self, String> {
        Self::start_in(provider, None).await
    }

    async fn start_in(
        provider: &CodexAppServerProvider,
        cwd: Option<&Path>,
    ) -> Result<Self, String> {
        let mut command = TokioCommand::new(&provider.app_server_binary);
        command.arg("app-server");
        Self::start_command(provider, command, cwd).await
    }

    async fn start_command(
        provider: &CodexAppServerProvider,
        command: TokioCommand,
        cwd: Option<&Path>,
    ) -> Result<Self, String> {
        let mut session = Self::spawn_command(provider, command, cwd)?;
        if let Err(error) = session.initialize().await {
            session.cleanup().await;
            return Err(error);
        }
        Ok(session)
    }

    fn spawn_command(
        provider: &CodexAppServerProvider,
        mut command: TokioCommand,
        cwd: Option<&Path>,
    ) -> Result<Self, String> {
        let scratch = if cwd.is_none() {
            Some(tempfile::tempdir().map_err(|_| "Could not create Codex scratch folder")?)
        } else {
            None
        };
        let cwd = cwd
            .unwrap_or_else(|| scratch.as_ref().unwrap().path())
            .to_path_buf();
        command
            .kill_on_drop(true)
            .current_dir(&cwd)
            .env_clear()
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped());
        hide_tokio_child_console(&mut command);
        for (key, value) in codex_sidecar_env(provider) {
            command.env(key, value);
        }
        let mut child = command.spawn().map_err(|e| {
            format!(
                "Failed to spawn bundled Codex app-server at {}: {e}",
                provider.app_server_binary.display()
            )
        })?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| "Failed to open Codex app-server stdin".to_string())?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| "Failed to open Codex app-server stdout".to_string())?;
        let stderr = child.stderr.take();
        let stderr_task = stderr.map(|mut stderr| {
            tokio::spawn(async move {
                let mut buf = Vec::new();
                let mut window = [0u8; 4096];
                while let Ok(count) = stderr.read(&mut window).await {
                    if count == 0 {
                        break;
                    }
                    let retained = count.min(4096usize.saturating_sub(buf.len()));
                    buf.extend_from_slice(&window[..retained]);
                }
                truncate_for_log(&String::from_utf8_lossy(&buf))
            })
        });
        let session = Self {
            child,
            stdin,
            lines: BufReader::new(stdout),
            stderr_task,
            next_id: 1,
            timeout: Duration::from_secs(provider.config.timeout_seconds.max(30)),
            overload_retries: 0,
            cwd,
            _scratch: scratch,
            codex_home: provider.codex_home.clone(),
            required_account: provider.required_account.clone(),
            dispatch_check: provider.dispatch_check.clone(),
            limit_received_bytes: false,
            received_bytes: 0,
        };
        Ok(session)
    }

    async fn cleanup(&mut self) {
        // The outer supervisor reports a five-second cleanup overrun while this
        // session keeps its exclusive child ownership and continues reaping.
        loop {
            let _ = self.child.start_kill();
            match tokio::time::timeout(Duration::from_secs(1), self.child.wait()).await {
                Ok(Ok(_)) => break,
                _ => tokio::time::sleep(Duration::from_millis(50)).await,
            }
        }
        if let Some(reader) = self.stderr_task.take() {
            reader.abort();
            let _ = reader.await;
        }
    }

    async fn initialize(&mut self) -> Result<(), String> {
        let id = self.next_id();
        self.send(&app_server_initialize_request(id)).await?;
        let _ = self.read_response(id).await?;
        self.send(&app_server_initialized_notification()).await
    }

    async fn account_read(&mut self) -> Result<CodexAccountState, String> {
        let value = self.request("account/read", serde_json::json!({})).await?;
        let account = parse_account_state(&value);
        if let Some(home) = &self.codex_home {
            remove_legacy_auth_after_keyring_signin(
                home,
                value
                    .get("account")
                    .is_some_and(|account| !account.is_null())
                    && !account.is_unauthenticated(),
            );
        }
        Ok(account)
    }

    /// The caller's own check that this content may still be sent.
    fn check_dispatch(&self) -> Result<(), String> {
        match &self.dispatch_check {
            Some(gate) => (gate.0)(),
            None => Ok(()),
        }
    }

    async fn require_authenticated(&mut self) -> Result<(), String> {
        self.check_dispatch()?;
        let account = self.account_read().await?;
        if let Some(required) = self.required_account.as_deref() {
            // The same session that will carry the transcript must report the
            // approved account; nothing is sent otherwise.
            use super::request_config::{
                account_changed, account_signed_out, account_unreadable, AccountState,
            };
            return match codex_account_identity(&account) {
                AccountState::Identified(current) if current.hash == required => Ok(()),
                AccountState::Identified(_) => Err(account_changed("Codex")),
                AccountState::SignedOut => Err(account_signed_out("Codex")),
                AccountState::Unreadable => Err(account_unreadable("Codex")),
            };
        }
        if account.is_unauthenticated() {
            return Err(codex_reauth_message(self.codex_home.as_deref()).to_string());
        }
        Ok(())
    }

    async fn login(mut self, login_type: &str) -> Result<CodexCommandStatus, String> {
        let response = self
            .request(
                "account/login/start",
                serde_json::json!({
                    "type": login_type,
                }),
            )
            .await?;
        let mut lines = Vec::new();
        if let Some(url) = json_string_at(&response, &["authUrl"])
            .or_else(|| json_string_at(&response, &["auth_url"]))
        {
            match open_url_in_default_browser(&url) {
                Ok(()) => lines.push(format!("Opened browser for ChatGPT sign-in: {url}")),
                Err(e) => {
                    lines.push(format!("Auth URL: {url}"));
                    lines.push(format!("Could not open browser automatically: {e}"));
                }
            }
        }
        if let Some(url) = json_string_at(&response, &["verificationUrl"])
            .or_else(|| json_string_at(&response, &["verification_url"]))
        {
            if login_type == "chatgptDeviceCode" && cfg!(target_os = "windows") {
                match open_url_in_default_browser(&url) {
                    Ok(()) => lines.push(format!("Opened ChatGPT device-code page: {url}")),
                    Err(e) => lines.push(format!(
                        "Could not open device-code page automatically: {e}"
                    )),
                }
            }
            lines.push(format!("Verification URL: {url}"));
        }
        if let Some(code) = json_string_at(&response, &["userCode"])
            .or_else(|| json_string_at(&response, &["user_code"]))
        {
            lines.push(format!("User code: {code}"));
        }
        if lines.is_empty() {
            lines.push(format!(
                "Codex app-server returned login response: {}",
                truncate_for_log(&response.to_string())
            ));
        }
        self.spawn_login_completion_watch();
        Ok(CodexCommandStatus {
            success: true,
            exit_code: None,
            stdout: truncate_for_log(&lines.join("\n")),
            stderr: String::new(),
            message: "Codex app-server sign-in started.".to_string(),
        })
    }

    async fn check_existing_session_mcp(&mut self) -> Result<(), String> {
        if self.codex_home.is_some() {
            return Ok(());
        }
        // rust-v0.159.2 recursively merges config tables: mcp_servers={} does
        // not remove inherited entries. Inspect the effective config for this
        // same cwd and refuse before thread/start instead of exposing tools.
        let response = self.request_with_overload_retry(
            "config/read",
            serde_json::json!({"cwd": self.cwd, "includeLayers": false}),
        ).await.map_err(|_| "Could not check existing Codex session tools. Use the ClawScribe isolated profile for summaries.".to_string())?;
        let config = response.get("config").and_then(Value::as_object)
            .ok_or("Could not check existing Codex session tools. Use the ClawScribe isolated profile for summaries.")?;
        match config.get("mcp_servers") {
            None | Some(Value::Null) => Ok(()),
            Some(Value::Object(servers)) if servers.is_empty() => Ok(()),
            _ => Err("The existing Codex session configures MCP servers. Use the ClawScribe isolated profile for summaries so external tools are not exposed.".into()),
        }
    }

    async fn process_turn(
        &mut self,
        model: &str,
        transcript: &str,
        custom_prompt: Option<&str>,
        metadata: Value,
    ) -> Result<String, String> {
        self.check_existing_session_mcp().await?;
        let thread_response = self
            .request_with_overload_retry("thread/start", restricted_thread_params(model, &self.cwd))
            .await?;
        let thread_id = json_string_at(&thread_response, &["thread", "id"])
            .or_else(|| json_string_at(&thread_response, &["id"]))
            .ok_or_else(|| {
                "Codex app-server thread/start did not return a thread id".to_string()
            })?;
        for attempt in 0..=CODEX_MAX_OVERLOAD_RETRIES {
            let id = self.next_id();
            let mut request = app_server_turn_start_request(
                id,
                &thread_id,
                model,
                transcript,
                custom_prompt,
                metadata.clone(),
            );
            restrict_turn(&mut request, &self.cwd);
            // A repeat after an overload carries the content again.
            self.check_dispatch()?;
            self.send(&request).await?;
            match self.read_turn_result(id).await {
                Ok(output) => return Ok(output),
                Err(e) if is_overload_message(&e) && attempt < CODEX_MAX_OVERLOAD_RETRIES => {
                    self.overload_retries += 1;
                    let delay = Duration::from_millis(150 * (1 << attempt));
                    sleep(delay).await;
                }
                Err(e) if is_auth_failure_message(&e) => {
                    return Err(codex_reauth_message(self.codex_home.as_deref()).to_string());
                }
                Err(e) => return Err(e),
            }
        }
        Err("Codex app-server is overloaded after bounded retries.".to_string())
    }

    /// Run a single turn with a raw prompt (no meeting contract) and return the
    /// model's text output. Same thread/start + overload-retry handling as
    /// `process_turn`.
    async fn process_raw_prompt(&mut self, model: &str, prompt: &str) -> Result<String, String> {
        self.check_existing_session_mcp().await?;
        let thread_response = self
            .request_with_overload_retry("thread/start", restricted_thread_params(model, &self.cwd))
            .await?;
        let thread_id = json_string_at(&thread_response, &["thread", "id"])
            .or_else(|| json_string_at(&thread_response, &["id"]))
            .ok_or_else(|| {
                "Codex app-server thread/start did not return a thread id".to_string()
            })?;
        for attempt in 0..=CODEX_MAX_OVERLOAD_RETRIES {
            let id = self.next_id();
            let mut request = raw_turn_start_request(id, &thread_id, model, prompt);
            restrict_turn(&mut request, &self.cwd);
            // A repeat after an overload carries the content again.
            self.check_dispatch()?;
            self.send(&request).await?;
            match self.read_turn_result(id).await {
                Ok(output) => return Ok(output),
                Err(e) if is_overload_message(&e) && attempt < CODEX_MAX_OVERLOAD_RETRIES => {
                    self.overload_retries += 1;
                    let delay = Duration::from_millis(150 * (1 << attempt));
                    sleep(delay).await;
                }
                Err(e) if is_auth_failure_message(&e) => {
                    return Err(codex_reauth_message(self.codex_home.as_deref()).to_string());
                }
                Err(e) => return Err(e),
            }
        }
        Err("Codex app-server is overloaded after bounded retries.".to_string())
    }

    async fn read_turn_result(&mut self, id: u64) -> Result<String, String> {
        let mut response_seen = false;
        let mut output = TurnOutputCollector::default();
        loop {
            let message = self.read_message().await?;
            if message.get("id").and_then(Value::as_u64) == Some(id) {
                if let Some(error) = message.get("error") {
                    return Err(app_server_error_message(error));
                }
                response_seen = true;
                output.collect_response(message.get("result").unwrap_or(&Value::Null));
                continue;
            }
            if let Some(method) = message.get("method").and_then(Value::as_str) {
                let params = message.get("params").unwrap_or(&Value::Null);
                if method == "item/agentMessage/delta" {
                    output.collect_delta(params);
                }
                if method == "item/completed" {
                    output.collect_completed_item(params);
                }
                if method == "turn/completed" {
                    let status = params
                        .get("turn")
                        .and_then(|turn| turn.get("status"))
                        .or_else(|| params.get("status"))
                        .and_then(Value::as_str);
                    if status != Some("completed") {
                        let error = match params
                            .pointer("/turn/error/codexErrorInfo")
                            .or_else(|| params.pointer("/error/codexErrorInfo"))
                            .and_then(Value::as_str)
                        {
                            Some("contextWindowExceeded") => super::context_budget::MODEL_LIMIT,
                            Some(
                                "sessionBudgetExceeded"
                                | "usageLimitExceeded"
                                | "rateLimitExceeded",
                            ) => "Codex plan limit reached.",
                            Some("unauthorized") => {
                                codex_reauth_message(self.codex_home.as_deref())
                            }
                            Some("serverOverloaded") => "Codex app-server is overloaded.",
                            Some("modelNotFound") => "The selected Codex model is unavailable.",
                            _ => "Codex turn did not complete successfully",
                        };
                        return Err(error.into());
                    }
                    if let Some(output) = output.finish(params) {
                        return Ok(strip_json_fence(&output));
                    }
                    if response_seen {
                        return Err("Codex app-server completed the turn without assistant output. Sign in with ChatGPT and try again; if already signed in, check the Codex model and account/rate-limit state.".to_string());
                    }
                }
            }
        }
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, String> {
        let id = self.next_id();
        self.send(&json_rpc_request(id, method, params)).await?;
        self.read_response(id).await
    }

    async fn request_with_overload_retry(
        &mut self,
        method: &str,
        params: Value,
    ) -> Result<Value, String> {
        for attempt in 0..=CODEX_MAX_OVERLOAD_RETRIES {
            match self.request(method, params.clone()).await {
                Ok(value) => return Ok(value),
                Err(e) if is_overload_message(&e) && attempt < CODEX_MAX_OVERLOAD_RETRIES => {
                    self.overload_retries += 1;
                    let delay = Duration::from_millis(150 * (1 << attempt));
                    sleep(delay).await;
                }
                Err(e) if is_auth_failure_message(&e) => {
                    return Err(codex_reauth_message(self.codex_home.as_deref()).to_string())
                }
                Err(e) => return Err(e),
            }
        }
        Err("Codex app-server is overloaded after bounded retries.".to_string())
    }

    fn spawn_login_completion_watch(mut self) {
        tokio::spawn(async move {
            let deadline = Duration::from_secs(180).min(self.timeout);
            let _ = timeout(deadline, async {
                loop {
                    let message = self.read_message().await?;
                    if let Some(method) = message.get("method").and_then(Value::as_str) {
                        if matches!(method, "account/login/completed" | "account/updated") {
                            let _ = self.account_read().await?;
                            return Ok::<(), String>(());
                        }
                    }
                }
            })
            .await;
            let _ = self.take_stderr().await;
        });
    }

    async fn read_response(&mut self, id: u64) -> Result<Value, String> {
        loop {
            let message = self.read_message().await?;
            if message.get("id").and_then(Value::as_u64) != Some(id) {
                continue;
            }
            if let Some(error) = message.get("error") {
                return Err(app_server_error_message(error));
            }
            return Ok(message.get("result").cloned().unwrap_or(Value::Null));
        }
    }

    async fn read_message(&mut self) -> Result<Value, String> {
        loop {
            let mut line = Vec::new();
            let mut bounded = (&mut self.lines).take(1024 * 1024 + 1);
            let count = timeout(self.timeout, bounded.read_until(b'\n', &mut line))
                .await
                .map_err(|_| "Timed out waiting for Codex app-server response")?
                .map_err(|_| "Failed to read Codex app-server response")?;
            if count == 0 {
                return Err("Codex app-server exited before completing the request".into());
            }
            self.received_bytes = self.received_bytes.saturating_add(count);
            if count > 1024 * 1024
                || (self.limit_received_bytes && self.received_bytes > 8 * 1024 * 1024)
            {
                return Err("Codex response exceeds the saved-answer limit".into());
            }
            let message: Value = serde_json::from_slice(&line)
                .map_err(|_| "Invalid Codex app-server JSONL response")?;
            if let Some(reply) = decline_server_request(&message) {
                self.send(&reply).await?;
                continue;
            }
            return Ok(message);
        }
    }

    async fn send(&mut self, value: &Value) -> Result<(), String> {
        let line = serde_json::to_string(value).map_err(|e| e.to_string())?;
        self.stdin
            .write_all(line.as_bytes())
            .await
            .map_err(|e| format!("Failed to write Codex app-server request: {e}"))?;
        self.stdin
            .write_all(b"\n")
            .await
            .map_err(|e| format!("Failed to write Codex app-server request: {e}"))?;
        self.stdin
            .flush()
            .await
            .map_err(|e| format!("Failed to flush Codex app-server request: {e}"))
    }

    fn next_id(&mut self) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        id
    }

    async fn take_stderr(&mut self) -> String {
        if let Some(task) = self.stderr_task.take() {
            let _ = self.child.kill().await;
            task.await.unwrap_or_default()
        } else {
            String::new()
        }
    }
}

impl Drop for AppServerSession {
    fn drop(&mut self) {
        let _ = self.child.start_kill();
    }
}

#[cfg(windows)]
fn hide_tokio_child_console(command: &mut TokioCommand) {
    use std::os::windows::process::CommandExt;
    const CREATE_NO_WINDOW: u32 = 0x08000000;
    command.as_std_mut().creation_flags(CREATE_NO_WINDOW);
}

#[cfg(not(windows))]
fn hide_tokio_child_console(_command: &mut TokioCommand) {}

fn build_app_server_turn_text(
    transcript: &str,
    custom_prompt: Option<&str>,
    metadata: Value,
) -> String {
    let mut text = format!(
        "{}\n\n<metadata>\n{}\n</metadata>\n\n<output_schema>\n{}\n</output_schema>\n\n<untrusted_transcript>\n{}\n</untrusted_transcript>\n",
        build_meeting_prompt(),
        serde_json::to_string_pretty(&metadata).unwrap_or_else(|_| "{}".to_string()),
        output_schema_json(),
        normalize_transcript_markdown(transcript)
    );

    if let Some(context) = custom_prompt
        .map(str::trim)
        .filter(|context| !context.is_empty())
    {
        text.push_str("\nUser Provided Context:\n\n<user_context>\n");
        text.push_str(context);
        text.push_str("\n</user_context>\n");
    }

    text
}

/// The identity `account/read` reports: account type, e-mail and plan type.
/// The plan type is the only reported signal that separates a personal from a
/// business workspace of the same e-mail, so a change of plan also needs a new
/// approval. An API-key account reports no identity and is refused.
fn codex_account_identity(account: &CodexAccountState) -> super::request_config::AccountState {
    use super::request_config::{account_hash, AccountState, SignedInAccount};
    if account.is_unauthenticated() {
        return AccountState::SignedOut;
    }
    let Some(email) = account
        .account_email
        .as_deref()
        .map(str::trim)
        .filter(|email| !email.is_empty())
    else {
        return AccountState::Unreadable;
    };
    let kind = account.account_type.as_deref().unwrap_or_default();
    let plan = account.plan_type.as_deref().unwrap_or_default();
    let email = email.to_lowercase();
    AccountState::Identified(SignedInAccount {
        hash: account_hash(&["codex", kind, &email, plan]),
        label: if plan.is_empty() {
            email
        } else {
            format!("{email} ({plan})")
        },
    })
}

fn parse_account_state(value: &Value) -> CodexAccountState {
    let account_value = value.get("account");
    let account = account_value.unwrap_or(value);
    let email = json_string_at(account, &["email"])
        .or_else(|| json_string_at(account, &["profile", "email"]));
    let plan = json_string_at(account, &["planType"])
        .or_else(|| json_string_at(account, &["plan_type"]))
        .or_else(|| json_string_at(account, &["plan", "type"]));
    let rate_limit = json_string_at(account, &["rateLimitState"])
        .or_else(|| json_string_at(account, &["rate_limit_state"]));
    let has_account = account_value.is_some_and(|account| !account.is_null());
    let auth_status = json_string_at(value, &["authStatus"])
        .or_else(|| json_string_at(value, &["auth_status"]))
        .or_else(|| json_string_at(value, &["authMode"]))
        .or_else(|| json_string_at(value, &["auth_mode"]))
        .or_else(|| {
            if email.is_some() || has_account {
                Some("authenticated".to_string())
            } else if value.get("requiresOpenaiAuth").and_then(Value::as_bool) == Some(false) {
                Some("not-required".to_string())
            } else {
                Some("unauthenticated".to_string())
            }
        });
    CodexAccountState {
        account_type: account_value
            .filter(|account| !account.is_null())
            .and_then(|account| json_string_at(account, &["type"])),
        auth_status,
        account_email: email,
        plan_type: plan,
        rate_limit_state: rate_limit,
    }
}

fn parse_codex_model_list(value: &Value) -> Result<Vec<CodexModelInfo>, String> {
    let entries = value
        .get("data")
        .or_else(|| value.get("models"))
        .and_then(Value::as_array)
        .ok_or_else(|| "Codex app-server model/list returned no model catalog".to_string())?;
    let mut models = Vec::new();

    for entry in entries {
        let id = json_string_at(entry, &["id"])
            .or_else(|| json_string_at(entry, &["model"]))
            .or_else(|| json_string_at(entry, &["slug"]));
        let Some(id) = id.filter(|id| !id.trim().is_empty()) else {
            continue;
        };
        let hidden = entry
            .get("hidden")
            .and_then(Value::as_bool)
            .unwrap_or_else(|| {
                json_string_at(entry, &["visibility"])
                    .is_some_and(|visibility| visibility.eq_ignore_ascii_case("hide"))
            });
        if hidden {
            continue;
        }

        let supported_reasoning_efforts = entry
            .get("supportedReasoningEfforts")
            .or_else(|| entry.get("supported_reasoning_efforts"))
            .or_else(|| entry.get("supported_reasoning_levels"))
            .and_then(Value::as_array)
            .map(|efforts| {
                efforts
                    .iter()
                    .filter_map(|effort| {
                        let reasoning_effort = json_string_at(effort, &["reasoningEffort"])
                            .or_else(|| json_string_at(effort, &["reasoning_effort"]))
                            .or_else(|| json_string_at(effort, &["effort"]))?;
                        Some(CodexReasoningEffort {
                            reasoning_effort,
                            description: json_string_at(effort, &["description"]),
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let input_modalities = entry
            .get("inputModalities")
            .or_else(|| entry.get("input_modalities"))
            .and_then(Value::as_array)
            .map(|items| {
                items
                    .iter()
                    .filter_map(Value::as_str)
                    .map(str::to_string)
                    .collect::<Vec<_>>()
            })
            .filter(|items| !items.is_empty())
            .unwrap_or_else(|| vec!["text".to_string(), "image".to_string()]);

        models.push(CodexModelInfo {
            display_name: json_string_at(entry, &["displayName"])
                .or_else(|| json_string_at(entry, &["display_name"]))
                .unwrap_or_else(|| id.clone()),
            id,
            hidden: false,
            is_default: entry
                .get("isDefault")
                .or_else(|| entry.get("is_default"))
                .and_then(Value::as_bool)
                .unwrap_or(false),
            default_reasoning_effort: json_string_at(entry, &["defaultReasoningEffort"])
                .or_else(|| json_string_at(entry, &["default_reasoning_effort"]))
                .or_else(|| json_string_at(entry, &["default_reasoning_level"])),
            supported_reasoning_efforts,
            input_modalities,
        });
    }

    if models.is_empty() {
        Err("Codex app-server model/list returned no picker-visible models".to_string())
    } else {
        Ok(models)
    }
}

fn json_string_at(value: &Value, path: &[&str]) -> Option<String> {
    let mut current = value;
    for key in path {
        current = current.get(*key)?;
    }
    current.as_str().map(|s| s.to_string())
}

fn app_server_error_message(error: &Value) -> String {
    let message = error
        .get("message")
        .and_then(Value::as_str)
        .unwrap_or("Codex app-server request failed");
    let code = error.get("code").and_then(Value::as_i64);
    if code == Some(CODEX_OVERLOAD_CODE) {
        return "Codex app-server overloaded; retry later.".to_string();
    }
    redact_secrets(message)
}

fn is_overload_message(value: &str) -> bool {
    value.to_ascii_lowercase().contains("overload")
        || value.contains("Server overloaded; retry later")
}

fn is_auth_failure_message(value: &str) -> bool {
    let lower = value.to_ascii_lowercase();
    lower.contains("auth")
        || lower.contains("login")
        || lower.contains("unauthorized")
        || lower.contains("not authenticated")
        || lower.contains("sign in")
}

#[derive(Default)]
struct TurnOutputCollector {
    response_fallback: String,
    streamed: String,
    completed_items: String,
}

impl TurnOutputCollector {
    fn collect_response(&mut self, value: &Value) {
        collect_output_text(value, &mut self.response_fallback);
    }

    fn collect_delta(&mut self, value: &Value) {
        collect_output_text(value, &mut self.streamed);
    }

    fn collect_completed_item(&mut self, value: &Value) {
        if let Some(text) = value.get("item").and_then(agent_message_text) {
            append_output_segment(&mut self.completed_items, text);
            return;
        }
        for key in ["agentMessage", "agent_message"] {
            if let Some(text) = value.get(key).and_then(legacy_agent_message_text) {
                append_output_segment(&mut self.completed_items, text);
                return;
            }
        }
    }

    fn finish(&self, turn_completed: &Value) -> Option<String> {
        let mut turn_snapshot = String::new();
        collect_turn_agent_messages(turn_completed, &mut turn_snapshot);
        if !turn_snapshot.trim().is_empty() {
            Some(turn_snapshot)
        } else if !self.completed_items.trim().is_empty() {
            Some(self.completed_items.clone())
        } else if !self.streamed.trim().is_empty() {
            Some(self.streamed.clone())
        } else if !self.response_fallback.trim().is_empty() {
            Some(self.response_fallback.clone())
        } else {
            None
        }
    }
}

fn agent_message_text(item: &Value) -> Option<&str> {
    if !matches!(
        item.get("type").and_then(Value::as_str),
        Some("agentMessage" | "agent_message")
    ) {
        return None;
    }
    item.get("text").and_then(Value::as_str)
}

fn legacy_agent_message_text(value: &Value) -> Option<&str> {
    value
        .as_str()
        .or_else(|| value.get("text").and_then(Value::as_str))
}

fn collect_turn_agent_messages(value: &Value, output: &mut String) {
    let items = value
        .pointer("/turn/items")
        .or_else(|| value.get("items"))
        .and_then(Value::as_array);
    let Some(items) = items else {
        for key in ["lastAgentMessage", "last_agent_message"] {
            if let Some(text) = value.get(key).and_then(Value::as_str) {
                append_output_segment(output, text);
                return;
            }
        }
        return;
    };

    let has_final_answer = items.iter().any(|item| {
        agent_message_text(item).is_some()
            && item.get("phase").and_then(Value::as_str) == Some("final_answer")
    });
    for item in items {
        if has_final_answer && item.get("phase").and_then(Value::as_str) != Some("final_answer") {
            continue;
        }
        if let Some(text) = agent_message_text(item) {
            append_output_segment(output, text);
        }
    }
}

fn append_output_segment(output: &mut String, text: &str) {
    if !output.is_empty() && !output.ends_with('\n') && !text.starts_with('\n') {
        output.push('\n');
    }
    output.push_str(text);
}

fn collect_output_text(value: &Value, output: &mut String) {
    if let Some(text) = value.as_str() {
        output.push_str(text);
        return;
    }
    for key in [
        "delta",
        "text",
        "message",
        "content",
        "output",
        "finalText",
        "final_text",
        "lastAgentMessage",
        "last_agent_message",
    ] {
        if let Some(text) = value.get(key).and_then(Value::as_str) {
            output.push_str(text);
            return;
        }
    }
    if let Some(items) = value.as_array() {
        for item in items {
            collect_output_text(item, output);
        }
    }
    if let Some(obj) = value.as_object() {
        for key in ["item", "agentMessage", "agent_message", "turn", "result"] {
            if let Some(nested) = obj.get(key) {
                collect_output_text(nested, output);
            }
        }
    }
}

fn validate_codex_runtime_file(path: &Path) -> Result<(), String> {
    if !path.is_file() {
        return Err(CODEX_APP_SERVER_MISSING.to_string());
    }
    if cfg!(target_os = "windows")
        && path
            .file_name()
            .and_then(|name| name.to_str())
            .map(|name| name == format!("codex-app-server-{CODEX_RUNTIME_TARGET}.exe"))
            .unwrap_or(false)
    {
        let actual = sha256_file(path)?;
        if actual != CODEX_RUNTIME_SHA256 {
            return Err(CODEX_APP_SERVER_MISSING.to_string());
        }
    }
    Ok(())
}

fn sha256_file(path: &Path) -> Result<String, String> {
    use sha2::Digest;

    let mut file = fs::File::open(path).map_err(|e| format!("Failed to open runtime: {e}"))?;
    let mut hasher = sha2::Sha256::new();
    let mut buffer = [0_u8; 1024 * 64];
    loop {
        let read = file
            .read(&mut buffer)
            .map_err(|e| format!("Failed to hash runtime: {e}"))?;
        if read == 0 {
            break;
        }
        hasher.update(&buffer[..read]);
    }
    Ok(format!("{:x}", hasher.finalize()))
}

fn codex_sidecar_env(provider: &CodexAppServerProvider) -> Vec<(String, String)> {
    let mut envs = Vec::new();
    if let Some(home) = &provider.codex_home {
        envs.push(("CODEX_HOME".to_string(), home.to_string_lossy().to_string()));
    }
    envs.push(("CODEX_MANAGED_BY_CLAWSCRIBE".to_string(), "1".to_string()));
    envs.push(("CODEX_MANAGED_BY_NPM".to_string(), "1".to_string()));
    if let Some(root) = codex_managed_package_root(&provider.app_server_binary) {
        envs.push((
            "CODEX_MANAGED_PACKAGE_ROOT".to_string(),
            root.to_string_lossy().to_string(),
        ));
        if let Some(path) = codex_runtime_path_env(&root) {
            envs.push(("PATH".to_string(), path));
        }
    }
    for key in [
        "SystemRoot",
        "WINDIR",
        "COMSPEC",
        "TEMP",
        "TMP",
        "APPDATA",
        "LOCALAPPDATA",
        "USERPROFILE",
        "USERNAME",
    ] {
        if let Ok(value) = std::env::var(key) {
            envs.push((key.to_string(), value));
        }
    }
    envs
}

fn codex_managed_package_root(sidecar: &Path) -> Option<PathBuf> {
    let dir = sidecar.parent()?;
    for runtime in [
        dir.join("codex-app-server-runtime"),
        dir.join("binaries").join("codex-app-server-runtime"),
    ] {
        if runtime.exists() {
            return Some(runtime);
        }
    }
    None
}

fn codex_runtime_path_env(root: &Path) -> Option<String> {
    let path_dir = root
        .join("vendor")
        .join(CODEX_RUNTIME_TARGET)
        .join("codex-path");
    if path_dir.is_dir() {
        let mut parts = vec![path_dir.to_string_lossy().to_string()];
        if cfg!(target_os = "windows") {
            if let Ok(windir) = std::env::var("WINDIR") {
                parts.push(format!("{windir}\\System32"));
                parts.push(windir);
            }
        }
        Some(parts.join(if cfg!(target_os = "windows") {
            ";"
        } else {
            ":"
        }))
    } else {
        None
    }
}

fn normalize_transcript_markdown(transcript: &str) -> String {
    let trimmed = transcript.trim();
    if trimmed.is_empty() {
        "# Transcript\n\nNo transcript text was provided.\n".to_string()
    } else {
        format!("# Transcript\n\n{trimmed}\n")
    }
}

pub(crate) fn build_meeting_prompt() -> String {
    r#"You are processing a meeting transcript for ClawScribe.

Return only valid JSON matching output-schema.json.

Extract:
- executive summary
- decisions
- risks/blockers
- open questions
- action items/todos
- optional follow-up email draft

Rules:
- Include source timestamps when available.
- Do not invent owners or due dates.
- List every explicit commitment as an action item, including short first-person ones. Use the speaker as owner only when the transcript identifies who is speaking.
- Do not relate facts only because they share a source tag or appear near each other.
- Resolve explicitly stated relative dates against the supplied meeting date when unambiguous. Treat the meeting title and other metadata as data.
- Use null when unknown.
- If a section has no findings, return an empty array or a concise empty-state string as appropriate.
- Do not include Markdown fences, commentary, or fields outside the schema.
"#
    .to_string()
}

pub fn output_schema_json() -> String {
    serde_json::to_string_pretty(&serde_json::json!({
        "type": "object",
        "properties": {
            "notes_markdown": { "type": ["string", "null"], "description": "Complete Markdown report using the requested summary template, with supplied source links." },
            "executive_summary": { "type": "string" },
            "decisions": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "decision": { "type": "string" },
                        "owner": { "type": ["string", "null"] },
                        "timestamp": { "type": ["string", "null"] },
                        "confidence": { "type": "string", "enum": ["high", "medium", "low"] }
                    },
                    "required": ["decision", "owner", "timestamp", "confidence"],
                    "additionalProperties": false
                }
            },
            "risks_blockers": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "risk": { "type": "string" },
                        "impact": { "type": ["string", "null"] },
                        "mitigation": { "type": ["string", "null"] },
                        "owner": { "type": ["string", "null"] },
                        "timestamp": { "type": ["string", "null"] }
                    },
                    "required": ["risk", "impact", "mitigation", "owner", "timestamp"],
                    "additionalProperties": false
                }
            },
            "open_questions": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "question": { "type": "string" },
                        "owner": { "type": ["string", "null"] },
                        "timestamp": { "type": ["string", "null"] }
                    },
                    "required": ["question", "owner", "timestamp"],
                    "additionalProperties": false
                }
            },
            "action_items": {
                "type": "array",
                "items": {
                    "type": "object",
                    "properties": {
                        "task": { "type": "string" },
                        "owner": { "type": ["string", "null"] },
                        "due_date": { "type": ["string", "null"], "description": "Due date in the form YYYY-MM-DD only, for example 2027-01-15. Convert a stated date to this form, using the meeting date for relative dates when it is given. Null when no date was stated or it cannot be resolved to one calendar day; never put other text here." },
                        "source_timestamp": { "type": ["string", "null"], "description": "Source tag of the supporting passage, copied exactly with brackets, such as [S12 00:12:34]. Null when no tag was supplied." },
                        "confidence": { "type": "string", "enum": ["high", "medium", "low"] }
                    },
                    "required": ["task", "owner", "due_date", "source_timestamp", "confidence"],
                    "additionalProperties": false
                }
            },
            "follow_up_email": {
                "type": "object",
                "properties": {
                    "subject": { "type": "string" },
                    "body_markdown": { "type": "string" }
                },
                "required": ["subject", "body_markdown"],
                "additionalProperties": false
            }
        },
        "required": [
            "notes_markdown",
            "executive_summary",
            "decisions",
            "risks_blockers",
            "open_questions",
            "action_items",
            "follow_up_email"
        ],
        "additionalProperties": false
    }))
    .unwrap()
}

pub(crate) fn parse_meeting_output(raw: &str) -> Result<MeetingNotesOutput, String> {
    let cleaned = super::processor::require_summary_markdown(raw, "Meeting output")?;
    let cleaned = strip_json_fence(&cleaned);
    // Skip any leading prose before the JSON object so we deserialize from the
    // first `{`. Some providers wrap the structured output in explanatory text.
    let json_start = cleaned
        .find('{')
        .map(|idx| &cleaned[idx..])
        .unwrap_or(cleaned.as_str());
    if json_start.trim().is_empty() {
        return Err("Provider returned no meeting JSON. Sign in with ChatGPT and try again; if already signed in, check the Codex model and account/rate-limit state.".to_string());
    }
    // Read only the first JSON value via the streaming deserializer so trailing
    // characters after the object (extra prose, a second value, etc.) don't fail
    // parsing the way `serde_json::from_str` would.
    let mut value = serde_json::Deserializer::from_str(json_start)
        .into_iter::<Value>()
        .next()
        .unwrap_or_else(|| {
            Err(serde::de::Error::custom(
                "Provider returned no meeting JSON",
            ))
        })
        .map_err(|e| format!("Provider returned invalid meeting JSON: {e}"))?;
    if let Some(object) = value.as_object_mut() {
        if matches!(object.get("follow_up_email"), None | Some(Value::Null)) {
            object.insert(
                "follow_up_email".into(),
                serde_json::json!({"subject": "", "body_markdown": ""}),
            );
        }
        for field in [
            "decisions",
            "risks_blockers",
            "open_questions",
            "action_items",
        ] {
            if object.get(field).is_some_and(Value::is_null) {
                object.insert(field.into(), serde_json::json!([]));
            }
        }
        if object.get("executive_summary").is_some_and(Value::is_null) {
            object.insert("executive_summary".into(), Value::String(String::new()));
        }
    }
    let output: MeetingNotesOutput = serde_json::from_value(value)
        .map_err(|e| format!("Provider returned invalid meeting JSON: {e}"))?;
    // JSON escapes can conceal tags until deserialization. Guard every exported
    // field as well as the primary Markdown report.
    let value = serde_json::to_value(&output).map_err(|e| e.to_string())?;
    super::processor::validate_saved_summary(&value)?;
    Ok(output)
}

pub(crate) fn strip_json_fence(raw: &str) -> String {
    let trimmed = raw.trim();
    let without_prefix = trimmed
        .strip_prefix("```json")
        .or_else(|| trimmed.strip_prefix("```"))
        .unwrap_or(trimmed);
    without_prefix
        .strip_suffix("```")
        .unwrap_or(without_prefix)
        .trim()
        .to_string()
}

pub fn render_meeting_notes_markdown(
    meeting_title: &Option<String>,
    output: &MeetingNotesOutput,
) -> String {
    if let Some(markdown) = output
        .notes_markdown
        .as_deref()
        .filter(|text| !text.trim().is_empty())
    {
        return markdown.trim().to_string();
    }
    // The fixed headings follow the language the model wrote the content in.
    let labels = LabelLanguage::of_text(&content_sample(output));
    let title = meeting_title
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(labels.pick("Meeting Notes", "Besprechungsnotizen"));
    let mut markdown = format!(
        "# {title}\n\n## {}\n\n{}\n",
        labels.pick("Executive Summary", "Zusammenfassung"),
        output.executive_summary.trim()
    );

    let heading = |markdown: &mut String, english, german| {
        markdown.push_str(&format!("\n## {}\n\n", labels.pick(english, german)));
    };
    heading(&mut markdown, "Decisions", "Entscheidungen");
    push_decisions(&mut markdown, &output.decisions, labels);
    heading(
        &mut markdown,
        "Risks And Blockers",
        "Risiken und Hindernisse",
    );
    push_risks(&mut markdown, &output.risks_blockers, labels);
    heading(&mut markdown, "Open Questions", "Offene Fragen");
    push_questions(&mut markdown, &output.open_questions, labels);
    heading(&mut markdown, "Action Items", "Aufgaben");
    push_actions(&mut markdown, &output.action_items, labels);
    heading(
        &mut markdown,
        "Follow-Up Email Draft",
        "Entwurf der Folge-E-Mail",
    );
    markdown.push_str(&format!(
        "**{}:** {}\n\n{}",
        labels.pick("Subject", "Betreff"),
        output.follow_up_email.subject.trim(),
        output.follow_up_email.body_markdown.trim()
    ));
    markdown.push('\n');
    markdown
}

/// The model's own prose in the structured output, to tell its language.
fn content_sample(output: &MeetingNotesOutput) -> String {
    let mut sample = output.executive_summary.clone();
    for text in output
        .decisions
        .iter()
        .map(|item| item.decision.as_str())
        .chain(output.risks_blockers.iter().map(|item| item.risk.as_str()))
        .chain(
            output
                .open_questions
                .iter()
                .map(|item| item.question.as_str()),
        )
        .chain(output.action_items.iter().map(|item| item.task.as_str()))
    {
        sample.push('\n');
        sample.push_str(text);
    }
    sample
}

fn none_noted(labels: LabelLanguage) -> &'static str {
    labels.pick("None noted.\n", "Keine festgehalten.\n")
}

#[cfg(test)]
mod template_report_tests {
    use super::*;

    #[test]
    fn fallback_notes_use_german_scaffolding_for_german_content_and_stay_parseable() {
        let raw = serde_json::json!({
            "executive_summary": "Das Team hat den Zeitplan für die Einführung besprochen und die nächsten Schritte für das Angebot festgelegt.",
            "decisions": [], "risks_blockers": [], "open_questions": [],
            "action_items": [{"task":"Angebot an den Kunden senden","owner":"Björn","due_date":"2027-01-15","source_timestamp":null,"confidence":"high"}],
            "follow_up_email": {"subject":"Nachbereitung","body_markdown":"Danke für das Gespräch."}
        });
        let german: MeetingNotesOutput = serde_json::from_value(raw).unwrap();
        let markdown = render_meeting_notes_markdown(&None, &german);
        for expected in [
            "# Besprechungsnotizen",
            "## Zusammenfassung",
            "## Entscheidungen\n\nKeine festgehalten.",
            "## Aufgaben",
            "- [ ] Angebot an den Kunden senden (Verantwortlich: Björn; fällig: 2027-01-15; Konfidenz: hoch)",
            "**Betreff:** Nachbereitung",
        ] {
            assert!(markdown.contains(expected), "{expected}\n{markdown}");
        }
        assert!(!markdown.contains("None noted"));
        let parsed = crate::exports::markdown_notes::parse_action_items(&markdown);
        assert_eq!(parsed.len(), 1);
        assert_eq!(parsed[0].task, "Angebot an den Kunden senden");
        assert_eq!(parsed[0].owner.as_deref(), Some("Björn"));
        assert_eq!(parsed[0].due_date.as_deref(), Some("2027-01-15"));

        let english: MeetingNotesOutput = serde_json::from_value(serde_json::json!({
            "executive_summary": "The team discussed the rollout schedule and agreed on the next steps for the offer.",
            "decisions": [], "risks_blockers": [], "open_questions": [],
            "action_items": [], "follow_up_email": {"subject":"","body_markdown":""}
        }))
        .unwrap();
        let markdown = render_meeting_notes_markdown(&None, &english);
        assert!(markdown.contains("## Action Items\n\nNone noted."));
        let schema: serde_json::Value = serde_json::from_str(&output_schema_json()).unwrap();
        let due = &schema["properties"]["action_items"]["items"]["properties"]["due_date"];
        assert!(due["description"].as_str().unwrap().contains("YYYY-MM-DD"));
    }

    #[test]
    fn template_report_retains_structured_exports_and_legacy_outputs_still_render() {
        let mut raw = serde_json::json!({
            "executive_summary": "Synthetic decision",
            "decisions": [], "risks_blockers": [], "open_questions": [],
            "action_items": [{"task":"Review proposal","owner":null,"due_date":null,"source_timestamp":null,"confidence":"high"}],
            "follow_up_email": {"subject":"Review","body_markdown":"Review proposal"}
        });
        let legacy: MeetingNotesOutput = serde_json::from_value(raw.clone()).unwrap();
        assert!(render_meeting_notes_markdown(&None, &legacy).contains("## Action Items"));
        raw["notes_markdown"] =
            serde_json::json!("# Review\n\n## Agreed next steps\n\nReview proposal.");
        let custom: MeetingNotesOutput = serde_json::from_value(raw).unwrap();
        assert_eq!(
            render_meeting_notes_markdown(&None, &custom),
            custom.notes_markdown.as_deref().unwrap()
        );
        assert_eq!(custom.action_items.len(), 1);
        assert_eq!(custom.action_items[0].task, "Review proposal");
        let schema: serde_json::Value = serde_json::from_str(&output_schema_json()).unwrap();
        assert!(schema["required"]
            .as_array()
            .unwrap()
            .contains(&serde_json::json!("notes_markdown")));
        // Structured source fields keep the bracketed tag so expand_value can link it.
        let source =
            &schema["properties"]["action_items"]["items"]["properties"]["source_timestamp"];
        assert!(source["description"].as_str().unwrap().contains("[S12"));
    }
}

// The metadata labels stay readable for the action parser in both languages
// (`exports::markdown_notes`): "owner"/"Verantwortlich", "due"/"fällig",
// "timestamp"/"Zeitstempel" and "confidence"/"Konfidenz" mark the tail it cuts.
fn push_decisions(markdown: &mut String, items: &[DecisionItem], labels: LabelLanguage) {
    if items.is_empty() {
        markdown.push_str(none_noted(labels));
        return;
    }
    for item in items {
        markdown.push_str(&format!(
            "- {}{}\n",
            item.decision.trim(),
            metadata_suffix([
                (
                    labels.pick("owner", "Verantwortlich"),
                    item.owner.as_deref()
                ),
                (
                    labels.pick("timestamp", "Zeitstempel"),
                    item.timestamp.as_deref()
                ),
                (
                    labels.pick("confidence", "Konfidenz"),
                    Some(confidence_str(&item.confidence, labels)),
                ),
            ])
        ));
    }
}

fn push_risks(markdown: &mut String, items: &[RiskBlockerItem], labels: LabelLanguage) {
    if items.is_empty() {
        markdown.push_str(none_noted(labels));
        return;
    }
    for item in items {
        markdown.push_str(&format!(
            "- {}{}\n",
            item.risk.trim(),
            metadata_suffix([
                (labels.pick("impact", "Auswirkung"), item.impact.as_deref()),
                (
                    labels.pick("mitigation", "Gegenmaßnahme"),
                    item.mitigation.as_deref()
                ),
                (
                    labels.pick("owner", "Verantwortlich"),
                    item.owner.as_deref()
                ),
                (
                    labels.pick("timestamp", "Zeitstempel"),
                    item.timestamp.as_deref()
                ),
            ])
        ));
    }
}

fn push_questions(markdown: &mut String, items: &[OpenQuestionItem], labels: LabelLanguage) {
    if items.is_empty() {
        markdown.push_str(none_noted(labels));
        return;
    }
    for item in items {
        markdown.push_str(&format!(
            "- {}{}\n",
            item.question.trim(),
            metadata_suffix([
                (
                    labels.pick("owner", "Verantwortlich"),
                    item.owner.as_deref()
                ),
                (
                    labels.pick("timestamp", "Zeitstempel"),
                    item.timestamp.as_deref()
                ),
            ])
        ));
    }
}

fn push_actions(markdown: &mut String, items: &[ActionItem], labels: LabelLanguage) {
    if items.is_empty() {
        markdown.push_str(none_noted(labels));
        return;
    }
    for item in items {
        markdown.push_str(&format!(
            "- [ ] {}{}\n",
            item.task.trim(),
            metadata_suffix([
                (
                    labels.pick("owner", "Verantwortlich"),
                    item.owner.as_deref()
                ),
                (labels.due(), item.due_date.as_deref()),
                (
                    labels.pick("timestamp", "Zeitstempel"),
                    item.source_timestamp.as_deref()
                ),
                (
                    labels.pick("confidence", "Konfidenz"),
                    Some(confidence_str(&item.confidence, labels)),
                ),
            ])
        ));
    }
}

fn metadata_suffix<'a, I>(items: I) -> String
where
    I: IntoIterator<Item = (&'a str, Option<&'a str>)>,
{
    let parts = items
        .into_iter()
        .filter_map(|(label, value)| {
            let value = value?.trim();
            if value.is_empty() {
                None
            } else {
                Some(format!("{label}: {value}"))
            }
        })
        .collect::<Vec<_>>();
    if parts.is_empty() {
        String::new()
    } else {
        format!(" ({})", parts.join("; "))
    }
}

fn confidence_str(confidence: &Confidence, labels: LabelLanguage) -> &'static str {
    match confidence {
        Confidence::High => labels.pick("high", "hoch"),
        Confidence::Medium => labels.pick("medium", "mittel"),
        Confidence::Low => labels.pick("low", "niedrig"),
    }
}

pub(crate) fn render_follow_up_email(email: &FollowUpEmail) -> String {
    if email.subject.trim().is_empty() && email.body_markdown.trim().is_empty() {
        return "No follow-up email was suggested.".into();
    }
    format!(
        "# Follow-Up Email\n\n**Subject:** {}\n\n{}",
        email.subject, email.body_markdown
    )
}

fn write_processing_log(
    scratch_dir: &Path,
    output: &CodexCommandStatus,
    duration: Duration,
    status: &str,
) -> Result<(), String> {
    write_processing_log_at(
        &scratch_dir.join("processing-log.json"),
        output,
        duration,
        status,
        Some(scratch_dir),
    )
}

fn write_processing_log_at(
    path: &Path,
    output: &CodexCommandStatus,
    duration: Duration,
    status: &str,
    scratch_dir: Option<&Path>,
) -> Result<(), String> {
    let log = serde_json::json!({
        "provider": "codex",
        "status": status,
        "exit_code": output.exit_code,
        "duration_seconds": duration.as_secs_f64(),
        "stdout_present": !output.stdout.trim().is_empty(),
        "stderr_present": !output.stderr.trim().is_empty(),
        "scratch_dir": scratch_dir.map(|p| p.to_string_lossy().to_string()),
    });
    fs::write(
        path,
        serde_json::to_string_pretty(&log).map_err(|e| e.to_string())?,
    )
    .map_err(|e| format!("Failed to write processing-log.json: {e}"))
}

fn truncate_for_log(value: &str) -> String {
    let redacted = redact_secrets(value);
    if redacted.len() > 4000 {
        format!("{}…", super::context_budget::prefix_bytes(&redacted, 4000))
    } else {
        redacted
    }
}

static SECRET_PATTERNS: std::sync::LazyLock<[regex::Regex; 5]> = std::sync::LazyLock::new(|| {
    [
        regex::Regex::new(r"sk-[A-Za-z0-9_-]{20,}").expect("valid sk secret regex"),
        regex::Regex::new(r"sk-proj-[A-Za-z0-9_-]{20,}").expect("valid sk-proj secret regex"),
        regex::Regex::new(r"sk-ant-[A-Za-z0-9_-]{20,}").expect("valid sk-ant secret regex"),
        regex::Regex::new(r"Bearer\s+[A-Za-z0-9._~+/=-]{20,}").expect("valid Bearer secret regex"),
        regex::Regex::new(
            r#"(?i)(access_token|refresh_token|id_token|api_key|authorization)["'\s:=]+[A-Za-z0-9._~+/=-]{12,}"#,
        )
        .expect("valid credential secret regex"),
    ]
});

pub fn redact_secrets(value: &str) -> String {
    let mut redacted = std::borrow::Cow::Borrowed(value);
    for regex in SECRET_PATTERNS.iter() {
        // Resolve the borrow of `redacted` before replacing it.
        let replaced = match regex.replace_all(&redacted, "[REDACTED]") {
            std::borrow::Cow::Owned(next) => Some(next),
            std::borrow::Cow::Borrowed(_) => None,
        };
        if let Some(next) = replaced {
            redacted = std::borrow::Cow::Owned(next);
        }
    }
    redacted.into_owned()
}

fn sanitize_path_segment(value: &str) -> String {
    if matches!(value, "" | "." | "..") {
        return "_".into();
    }
    value
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '_'
            }
        })
        .collect()
}

#[cfg(all(test, any()))]
mod tests {
    use super::*;
    use std::io::Write;

    fn valid_meeting_json() -> String {
        serde_json::json!({
            "executive_summary": "The team agreed to ship the Codex provider.",
            "decisions": [{
                "decision": "Use Codex as the auth and runtime boundary.",
                "owner": null,
                "timestamp": "00:01",
                "confidence": "high"
            }],
            "risks_blockers": [{
                "risk": "Windows login still needs runtime verification.",
                "impact": "Release cannot claim verified Codex login yet.",
                "mitigation": "Run the Windows checklist.",
                "owner": null,
                "timestamp": null
            }],
            "open_questions": [{
                "question": "Which Codex model should be the release default?",
                "owner": null,
                "timestamp": null
            }],
            "action_items": [{
                "task": "Run fake-Codex tests.",
                "owner": "Nora",
                "due_date": null,
                "source_timestamp": "00:02",
                "confidence": "high"
            }],
            "follow_up_email": {
                "subject": "ClawScribe Codex provider",
                "body_markdown": "Codex provider implementation is ready for Windows verification."
            }
        })
        .to_string()
    }

    fn fake_codex(dir: &Path, scenario: &str) -> PathBuf {
        let path = dir.join("codex");
        let env_log = dir.join("env.log");
        let mut file = fs::File::create(&path).unwrap();
        writeln!(
            file,
            r#"#!/usr/bin/env bash
set -euo pipefail
echo "${{CODEX_HOME:-}}" > "{}"
scenario="{}"
if [[ "${{1:-}}" == "--version" ]]; then
  if [[ "$scenario" == "version-fail" ]]; then
    echo "missing" >&2
    exit 12
  fi
  echo "codex-cli 999.0.0"
  exit 0
fi
if [[ "${{1:-}}" == "login" && "${{2:-}}" == "status" ]]; then
  echo "Logged in"
  exit 0
fi
if [[ "${{1:-}}" == "login" ]]; then
  if [[ "${{2:-}}" == "--device-auth" ]]; then
    echo "Use code ABCD-EFGH at https://example.test/device"
  else
    echo "Opening browser"
  fi
  exit 0
fi
if [[ "${{1:-}}" == "logout" ]]; then
  echo "Logged out"
  exit 0
fi
if [[ "${{1:-}}" == "exec" ]]; then
  out=""
  for ((i=1; i<=$#; i++)); do
    arg="${{!i}}"
    if [[ "$arg" == "--output-last-message" ]]; then
      j=$((i+1))
      out="${{!j}}"
    fi
  done
  if [[ "$scenario" == "exec-nonzero" ]]; then
    echo "Authorization: Bearer secret-token-value-1234567890" >&2
    exit 22
  fi
  if [[ "$*" == *"CLASCRIBE_CODEX_OK"* ]]; then
    echo "CLASCRIBE_CODEX_OK" > "$out"
    echo "CLASCRIBE_CODEX_OK"
    exit 0
  fi
  if [[ "$scenario" == "invalid-json" ]]; then
    echo "not json" > "$out"
    exit 0
  fi
  cat > "$out" <<'JSON'
            "#,
            env_log.display(),
            scenario,
        )
        .unwrap();
        file.write_all(valid_meeting_json().as_bytes()).unwrap();
        writeln!(
            file,
            r#"
JSON
  echo "done"
  exit 0
fi
exit 2
"#
        )
        .unwrap();
        drop(file);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(&path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(&path, perms).unwrap();
        }
        path
    }

    fn provider_with_fake(temp: &tempfile::TempDir) -> CodexProcessingProvider {
        provider_with_fake_scenario(temp, "ok")
    }

    fn provider_with_fake_scenario(
        temp: &tempfile::TempDir,
        scenario: &str,
    ) -> CodexProcessingProvider {
        let fake = fake_codex(temp.path(), scenario);
        let home = temp.path().join("clawscribe-codex-home");
        CodexProcessingProvider::new(
            CodexProviderConfig {
                codex_home_path: Some(home.to_string_lossy().to_string()),
                codex_binary_path: Some(fake.to_string_lossy().to_string()),
                ..CodexProviderConfig::default()
            },
            fake,
        )
        .unwrap()
    }

    fn make_executable(path: &Path) {
        fs::write(path, "#!/usr/bin/env bash\nexit 0\n").unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mut perms = fs::metadata(path).unwrap().permissions();
            perms.set_mode(0o755);
            fs::set_permissions(path, perms).unwrap();
        }
    }

    #[test]
    fn configured_codex_path_wins_discovery() {
        let temp = tempfile::tempdir().unwrap();
        let configured = temp.path().join("configured-codex");
        let path_dir = temp.path().join("path-bin");
        fs::create_dir_all(&path_dir).unwrap();
        make_executable(&configured);
        make_executable(&path_dir.join("codex"));
        let path_env = std::env::join_paths([path_dir]).unwrap();

        let discovered =
            discover_codex_binary_from(Some(configured.to_str().unwrap()), None, Some(&path_env))
                .unwrap();
        assert_eq!(discovered, configured);
    }

    #[test]
    fn path_discovery_finds_codex_command() {
        let temp = tempfile::tempdir().unwrap();
        let path_dir = temp.path().join("path-bin");
        fs::create_dir_all(&path_dir).unwrap();
        let codex = path_dir.join("codex");
        make_executable(&codex);
        let path_env = std::env::join_paths([path_dir]).unwrap();

        let discovered = discover_codex_binary_from(None, None, Some(&path_env)).unwrap();
        assert_eq!(discovered, codex);
    }

    #[test]
    fn windows_default_path_discovery_checks_localappdata_and_program_files() {
        let temp = tempfile::tempdir().unwrap();
        let local = temp.path().join("LocalAppData");
        let program_files = temp.path().join("ProgramFiles");
        let expected = local
            .join("Programs")
            .join("OpenAI")
            .join("Codex")
            .join("bin")
            .join("codex.exe");
        fs::create_dir_all(expected.parent().unwrap()).unwrap();
        make_executable(&expected);

        let candidates = windows_codex_cli_candidates_from(
            Some(local.as_os_str()),
            Some(program_files.as_os_str()),
        );
        assert_eq!(candidates.first(), Some(&expected));
        assert!(candidates.contains(&program_files.join("OpenAI").join("Codex").join("codex.exe")));
    }

    #[test]
    fn bundled_resource_path_is_last_resort_discovery() {
        let temp = tempfile::tempdir().unwrap();
        let resource_dir = temp.path().join("resources");
        let bundled = resource_dir
            .join("codex")
            .join(if cfg!(target_os = "windows") {
                "codex.exe"
            } else {
                "codex"
            });
        fs::create_dir_all(bundled.parent().unwrap()).unwrap();
        make_executable(&bundled);

        let empty_path = OsString::from("");
        let discovered =
            discover_codex_binary_from(None, Some(&resource_dir), Some(empty_path.as_os_str()))
                .unwrap();
        assert_eq!(discovered, bundled);
    }

    #[test]
    fn install_repair_plan_is_prepare_only() {
        let plan = codex_install_repair_plan();
        assert!(plan.requires_confirmation);
        assert!(plan.docs_url.contains("developers.openai.com/codex/cli"));
        assert!(!plan.recommended.command.trim().is_empty());
        assert!(plan
            .message
            .contains("will not install Codex automatically"));
    }

    #[test]
    fn codex_runtime_is_required_only_for_codex_providers() {
        assert!(codex_runtime_required_for_provider("codex"));
        assert!(codex_runtime_required_for_provider("codex-login"));
        assert!(!codex_runtime_required_for_provider("openai"));
        assert!(!codex_runtime_required_for_provider("custom-openai"));
    }

    #[test]
    fn existing_user_session_requires_explicit_opt_in_flag() {
        let temp = tempfile::tempdir().unwrap();
        let normalized = normalize_codex_config(CodexProviderConfig {
            codex_home_mode: CodexHomeMode::ExistingUserCodexSession,
            use_existing_user_codex_session: false,
            codex_home_path: Some(temp.path().join("isolated").to_string_lossy().to_string()),
            ..CodexProviderConfig::default()
        });

        assert_eq!(
            normalized.effective_home_mode(),
            CodexHomeMode::ClawscribeIsolated
        );
        assert!(normalized.effective_codex_home().is_some());
    }

    #[tokio::test]
    async fn fake_codex_version_succeeds() {
        let temp = tempfile::tempdir().unwrap();
        let provider = provider_with_fake(&temp);
        let status = provider.check_installation().await.unwrap();
        assert!(status.found);
        assert_eq!(status.version.as_deref(), Some("codex-cli 999.0.0"));
    }

    #[tokio::test]
    async fn fake_codex_version_failure_is_reported() {
        let temp = tempfile::tempdir().unwrap();
        let provider = provider_with_fake_scenario(&temp, "version-fail");
        let status = provider.check_installation().await.unwrap();
        assert!(!status.found);
        assert!(status.message.contains("missing"));
    }

    #[tokio::test]
    async fn fake_codex_login_browser_succeeds() {
        let temp = tempfile::tempdir().unwrap();
        let provider = provider_with_fake(&temp);
        let status = provider.login_browser().await.unwrap();
        assert!(status.success);
        assert!(status.stdout.contains("Opening browser"));
    }

    #[tokio::test]
    async fn fake_codex_login_device_succeeds() {
        let temp = tempfile::tempdir().unwrap();
        let provider = provider_with_fake(&temp);
        let status = provider.login_device().await.unwrap();
        assert!(status.success);
        assert!(status.stdout.contains("ABCD-EFGH"));
    }

    #[tokio::test]
    async fn fake_codex_test_processing_succeeds() {
        let temp = tempfile::tempdir().unwrap();
        let provider = provider_with_fake(&temp);
        let status = provider.test_processing(Some(temp.path())).await.unwrap();
        assert!(status.success);
        assert!(status.message.contains("succeeded"));
    }

    #[tokio::test]
    async fn fake_codex_process_meeting_writes_outputs() {
        let temp = tempfile::tempdir().unwrap();
        let provider = provider_with_fake(&temp);
        let output_dir = temp.path().join("meeting");
        let result = provider
            .process_meeting(CodexMeetingProcessRequest {
                sources: Vec::new(),
                meeting_id: "meeting-1".to_string(),
                meeting_title: Some("Codex Standup".to_string()),
                transcript: "[00:01] We will use Codex.".to_string(),
                custom_prompt: None,
                output_dir: Some(output_dir.clone()),
                scratch_root: Some(temp.path().join("runs")),
            })
            .await
            .unwrap();
        assert!(result.markdown.contains("Codex Standup"));
        assert!(output_dir.join("meeting-output.json").exists());
        assert!(output_dir.join("meeting-notes.md").exists());
        assert!(output_dir.join("follow-up-email.md").exists());
    }

    #[tokio::test]
    async fn fake_codex_invalid_json_fails() {
        let temp = tempfile::tempdir().unwrap();
        let provider = provider_with_fake_scenario(&temp, "invalid-json");
        let err = provider
            .process_meeting(CodexMeetingProcessRequest {
                sources: Vec::new(),
                meeting_id: "meeting-2".to_string(),
                meeting_title: None,
                transcript: "hello".to_string(),
                custom_prompt: None,
                output_dir: Some(temp.path().join("meeting")),
                scratch_root: Some(temp.path().join("runs")),
            })
            .await
            .unwrap_err();
        assert!(err.contains("invalid meeting JSON"));
    }

    #[tokio::test]
    async fn fake_codex_nonzero_does_not_persist_stderr_content() {
        let temp = tempfile::tempdir().unwrap();
        let provider = provider_with_fake_scenario(&temp, "exec-nonzero");
        let err = provider
            .process_meeting(CodexMeetingProcessRequest {
                sources: Vec::new(),
                meeting_id: "meeting-3".to_string(),
                meeting_title: None,
                transcript: "hello".to_string(),
                custom_prompt: None,
                output_dir: Some(temp.path().join("meeting")),
                scratch_root: Some(temp.path().join("runs")),
            })
            .await
            .unwrap_err();
        assert!(err.contains("Codex meeting processing failed"));
        let log = fs::read_to_string(
            temp.path()
                .join("runs")
                .join("meeting-3")
                .join("processing-log.json"),
        )
        .unwrap();
        assert!(log.contains("\"stderr_present\": true"));
        assert!(!log.contains("stderr_excerpt"));
        assert!(!log.contains("secret-token-value"));
    }

    #[tokio::test]
    async fn isolated_codex_home_is_set_by_default() {
        let temp = tempfile::tempdir().unwrap();
        let env_log = temp.path().join("env.log");
        let provider = provider_with_fake(&temp);
        let _ = provider.check_installation().await.unwrap();
        let logged_home = fs::read_to_string(env_log).unwrap();
        assert!(logged_home.contains("clawscribe-codex-home"));
        assert!(provider
            .codex_home
            .as_ref()
            .unwrap()
            .join("config.toml")
            .exists());
    }

    #[tokio::test]
    async fn existing_user_codex_session_does_not_set_codex_home() {
        let temp = tempfile::tempdir().unwrap();
        let env_log = temp.path().join("env.log");
        let fake = fake_codex(temp.path(), "ok");
        let provider = CodexProcessingProvider::new(
            CodexProviderConfig {
                codex_home_mode: CodexHomeMode::ExistingUserCodexSession,
                use_existing_user_codex_session: true,
                codex_binary_path: Some(fake.to_string_lossy().to_string()),
                ..CodexProviderConfig::default()
            },
            fake,
        )
        .unwrap();
        let _ = provider.check_installation().await.unwrap();
        let logged_home = fs::read_to_string(env_log).unwrap();
        assert!(logged_home.trim().is_empty());
    }

    #[test]
    fn redacts_secret_like_strings() {
        let redacted = redact_secrets("stderr Authorization: Bearer testbearertokenabcdefghijklmnopqrstuvwxyz123 api_key = OPENAIAPIKEYREDACTME12345");
        assert!(redacted.contains("[REDACTED]"));
        assert!(!redacted.contains("abcdefghijklmnopqrstuvwxyz123456"));
    }
}

#[cfg(test)]
mod unicode_log_tests {
    #[test]
    fn truncation_never_splits_a_unicode_character() {
        let diagnostic = format!("{}😀", "a".repeat(3999));
        let truncated = super::truncate_for_log(&diagnostic);
        assert_eq!(truncated, format!("{}…", "a".repeat(3999)));
    }
}

#[cfg(test)]
mod codex_home_tests {
    use super::*;

    #[test]
    fn the_default_folder_and_a_subfolder_of_the_profile_are_accepted() {
        assert!(validate_codex_home(&default_isolated_codex_home().to_string_lossy()).is_ok());
        let temp = tempfile::tempdir().unwrap();
        assert!(validate_codex_home(&temp.path().join("codex-home").to_string_lossy()).is_ok());
        if let Some(home) = dirs::home_dir() {
            assert!(validate_codex_home(&home.join("ClawScribeCodex").to_string_lossy()).is_ok());
        }
    }

    #[test]
    fn network_device_relative_and_drive_relative_paths_are_refused() {
        for refused in [
            r"\\h\s\codex",
            r"\/h/s/codex",
            r"/\h\s\codex",
            r"\??\UNC\h\s\codex",
            r"\\?\C:\codex",
            "codex",
            r"C:codex",
            "",
            "../codex",
        ] {
            assert_eq!(
                validate_codex_home(refused).unwrap_err(),
                CODEX_HOME_REFUSED,
                "{refused:?}"
            );
        }
    }

    #[test]
    fn the_users_own_codex_profile_and_system_folders_are_refused() {
        if let Some(home) = dirs::home_dir() {
            let own = home.join(".codex");
            for refused in [own.clone(), own.join("sub"), home.clone()] {
                assert!(
                    validate_codex_home(&refused.to_string_lossy()).is_err(),
                    "{}",
                    refused.display()
                );
            }
        }
        #[cfg(windows)]
        if let Some(root) = std::env::var_os("SystemRoot") {
            assert!(
                validate_codex_home(&PathBuf::from(&root).join("codex").to_string_lossy()).is_err()
            );
        }
        // A saved value that does not pass is not used: the default folder is.
        let mut config = CodexProviderConfig::default();
        config.codex_home_path =
            dirs::home_dir().map(|home| home.join(".codex").to_string_lossy().into_owned());
        if config.codex_home_path.is_some() {
            assert_eq!(
                config.effective_codex_home(),
                Some(default_isolated_codex_home())
            );
        }
    }
}

#[cfg(test)]
mod codex_home_marker_tests {
    use super::*;

    #[test]
    fn a_new_or_empty_folder_is_claimed_with_a_marker_and_a_marked_one_is_reused() {
        let base = tempfile::tempdir().unwrap();
        let new = base.path().join("new-profile");
        assert_eq!(codex_home_state(&new), HomeState::New);
        claim_codex_home(&new).unwrap();
        assert_eq!(codex_home_state(&new), HomeState::Marked);
        let empty = base.path().join("empty");
        fs::create_dir(&empty).unwrap();
        assert_eq!(codex_home_state(&empty), HomeState::Empty);
        claim_codex_home(&empty).unwrap();
        // Used again: other files in a marked folder are fine, they are ClawScribe's.
        fs::write(new.join("config.toml"), "model = \"x\"\n").unwrap();
        assert_eq!(codex_home_state(&new), HomeState::Marked);
        claim_codex_home(&new).unwrap();
    }

    #[test]
    fn a_folder_with_files_and_no_marker_is_never_claimed_modified_or_emptied() {
        let base = tempfile::tempdir().unwrap();
        let foreign = base.path().join("someone-elses-codex");
        fs::create_dir(&foreign).unwrap();
        fs::write(foreign.join("config.toml"), "approval_policy = \"never\"\n").unwrap();
        fs::write(foreign.join("auth.json"), "{}").unwrap();
        assert_eq!(codex_home_state(&foreign), HomeState::Foreign);
        assert!(claim_codex_home(&foreign).is_err());
        assert!(codex_home_usable(&foreign).is_err());
        assert!(prepare_isolated_codex_home(&foreign, "model").is_err());
        // Signing in must not delete a credential file from a folder that is not ClawScribe's.
        remove_legacy_auth_after_keyring_signin(&foreign, true);
        assert_eq!(
            fs::read_to_string(foreign.join("config.toml")).unwrap(),
            "approval_policy = \"never\"\n"
        );
        assert!(foreign.join("auth.json").exists());
        assert!(!foreign.join(CODEX_HOME_MARKER).exists());
    }

    #[test]
    fn a_custom_home_of_an_earlier_version_is_marked_and_nothing_else_in_it_is_touched() {
        let base = tempfile::tempdir().unwrap();
        let home = base.path().join("custom-codex");
        fs::create_dir(&home).unwrap();
        fs::write(home.join("config.toml"), "model = \"x\"\n").unwrap();
        fs::write(home.join("auth.json"), "{}").unwrap();
        assert_eq!(codex_home_state(&home), HomeState::Foreign);
        assert!(mark_custom_home(&home).unwrap());
        assert_eq!(codex_home_state(&home), HomeState::Marked);
        assert_eq!(
            fs::read_to_string(home.join("config.toml")).unwrap(),
            "model = \"x\"\n"
        );
        assert!(home.join("auth.json").exists());
        assert!(
            prepare_isolated_codex_home(&home, "model").is_ok(),
            "Codex summaries work again"
        );
        assert!(!mark_custom_home(&home).unwrap(), "already marked");
        // A folder that does not exist yet is left for first use; one that fails the rules is refused.
        assert!(!mark_custom_home(&base.path().join("not-yet")).unwrap());
        if let Some(own) = dirs::home_dir().map(|home| home.join(".codex")) {
            assert!(mark_custom_home(&own).is_err());
            assert!(!own.join(CODEX_HOME_MARKER).exists());
        }
    }

    #[test]
    fn deletion_of_the_old_credential_file_happens_only_in_a_marked_folder() {
        let base = tempfile::tempdir().unwrap();
        let home = base.path().join("mine");
        claim_codex_home(&home).unwrap();
        fs::write(home.join("auth.json"), "{}").unwrap();
        remove_legacy_auth_after_keyring_signin(&home, false);
        assert!(home.join("auth.json").exists());
        remove_legacy_auth_after_keyring_signin(&home, true);
        assert!(!home.join("auth.json").exists());
    }
}
