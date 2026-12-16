use reqwest::{header, Client};
use serde::Serialize;
use std::path::PathBuf;
use std::time::Duration;
use tokio_util::sync::CancellationToken;
use tracing::info;

const REQUEST_TIMEOUT_DURATION: Duration = Duration::from_secs(300);

/// A saved-answer waiter may end before cleanup; the supervised operation owns
/// its native resources until cleanup actually finishes.
pub(crate) async fn supervise<T, F, Fut>(
    token: &CancellationToken,
    deadline: tokio::time::Instant,
    cleanup: Duration,
    operation: F,
) -> Result<T, String>
where
    T: Send + 'static,
    F: FnOnce(CancellationToken) -> Fut + Send + 'static,
    Fut: std::future::Future<Output = Result<T, String>> + Send + 'static,
{
    static OWNERS: once_cell::sync::Lazy<std::sync::Arc<tokio::sync::Semaphore>> =
        once_cell::sync::Lazy::new(|| std::sync::Arc::new(tokio::sync::Semaphore::new(16)));
    if token.is_cancelled() {
        return Err("Answer cancelled before dispatch".into());
    }
    if tokio::time::Instant::now() >= deadline {
        return Err("Answer deadline expired before dispatch".into());
    }
    let permit = tokio::select! {
        biased;
        _=token.cancelled()=>return Err("Answer cancelled while queued".into()),
        _=tokio::time::sleep_until(deadline)=>return Err("Answer deadline expired while queued".into()),
        permit=OWNERS.clone().acquire_owned()=>permit.map_err(|_|"Answer supervisor unavailable")?,
    };
    let owned_token = token.child_token();
    let cancellation_on_drop = owned_token.clone().drop_guard();
    let task_token = owned_token.clone();
    let mut task = tokio::spawn(async move {
        let _permit = permit;
        operation(task_token).await
    });
    let reason = tokio::select! {
        biased;
        _=token.cancelled()=>"Answer cancelled",
        _=tokio::time::sleep_until(deadline)=>"Answer deadline expired",
        result=&mut task=>{
            if token.is_cancelled() {return Err("Answer cancelled".into());}
            if tokio::time::Instant::now()>=deadline {return Err("Answer deadline expired".into());}
            cancellation_on_drop.disarm();
            return result.map_err(|_|"Answer operation failed")?;
        },
    };
    owned_token.cancel();
    // Dropping this JoinHandle detaches, never aborts, the resource owner. The
    // operation retains its permit and native exchange while cleanup continues.
    match tokio::time::timeout(cleanup, &mut task).await {
        Ok(_) => Err(reason.into()),
        Err(_) => Err(format!(
            "{reason}; cleanup is still quarantined pending actual resource release"
        )),
    }
}
/// Current Claude models think adaptively by default, and thinking counts toward
/// `max_tokens`; this cap leaves room for it while staying non-streaming.

// Generic structure for OpenAI-compatible API chat messages
#[derive(Debug, Serialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
}

// Generic structure for OpenAI-compatible API chat requests
#[derive(Debug, Serialize)]
pub struct ChatRequest {
    pub model: String,
    pub messages: Vec<ChatMessage>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub max_completion_tokens: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub temperature: Option<f32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub top_p: Option<f32>,
}

// Claude-specific request structure
#[derive(Debug, Serialize)]
pub struct ClaudeRequest {
    pub model: String,
    pub max_tokens: u32,
    pub system: String,
    pub messages: Vec<ChatMessage>,
}

/// LLM Provider enumeration for multi-provider support
#[derive(Debug, Clone, PartialEq)]
pub enum LLMProvider {
    OpenAI,
    Claude,
    ClaudeCode,
    Antigravity,
    Groq,
    Ollama,
    OpenRouter,
    BuiltInAI,
    OpenAICompatible,
    CustomOpenAI,
    Codex,
}

impl LLMProvider {
    /// Parse provider from string (case-insensitive)
    pub fn from_str(s: &str) -> Result<Self, String> {
        match s.to_lowercase().as_str() {
            "openai" => Ok(Self::OpenAI),
            "claude" => Ok(Self::Claude),
            "claude-code" => Ok(Self::ClaudeCode),
            "antigravity" => Ok(Self::Antigravity),
            "groq" => Ok(Self::Groq),
            "ollama" => Ok(Self::Ollama),
            "openrouter" => Ok(Self::OpenRouter),
            "builtin-ai" | "local-llama" | "localllama" => Ok(Self::BuiltInAI),
            "openai-compatible" | "api-key" => Ok(Self::OpenAICompatible),
            "custom-openai" => Ok(Self::CustomOpenAI),
            "codex" | "codex-login" | "codex-chatgpt" => Ok(Self::Codex),
            _ => Err(format!("Unsupported LLM provider: {}", s)),
        }
    }
}

pub(super) fn fixed_summary_endpoint(provider: &LLMProvider) -> Option<&'static str> {
    match provider {
        LLMProvider::OpenAI => Some("https://api.openai.com/v1/chat/completions"),
        LLMProvider::Groq => Some("https://api.groq.com/openai/v1/chat/completions"),
        LLMProvider::OpenRouter => Some("https://openrouter.ai/api/v1/chat/completions"),
        LLMProvider::Claude => Some("https://api.anthropic.com/v1/messages"),
        _ => None,
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SummaryDispatch<'a> {
    pub single_attempt: bool,
    pub ollama_context_tokens: Option<usize>,
    pub endpoint: Option<&'a url::Url>,
    pub check: Option<&'a super::request_config::DispatchCheck>,
    /// An approved automatic route bound to its account; replaces the saved one.
    pub claude_code: Option<&'a super::claude_code_provider::ClaudeCodeProvider>,
}

/// Generates a summary using the specified LLM provider
///
/// # Arguments
/// * `client` - Reqwest HTTP client (reused for performance)
/// * `provider` - The LLM provider to use
/// * `model_name` - The specific model to use (e.g., "gpt-4", "claude-3-opus")
/// * `api_key` - API key for the provider (not needed for Ollama)
/// * `system_prompt` - System instructions for the LLM
/// * `user_prompt` - User query/content to process
/// * `ollama_endpoint` - Optional custom Ollama endpoint (defaults to localhost:11434)
/// * `custom_openai_endpoint` - Optional custom OpenAI-compatible endpoint
/// * `max_tokens` - Optional max tokens (for CustomOpenAI provider)
/// * `temperature` - Optional temperature (for CustomOpenAI provider)
/// * `top_p` - Optional top_p (for CustomOpenAI provider)
/// * `app_data_dir` - Optional app data directory (for BuiltInAI provider)
/// * `cancellation_token` - Optional token to cancel the request
///
/// # Returns
/// The generated summary text or an error message
pub(crate) async fn generate_summary(
    client: &Client,
    provider: &LLMProvider,
    model_name: &str,
    api_key: &str,
    system_prompt: &str,
    user_prompt: &str,
    ollama_endpoint: Option<&str>,
    custom_openai_endpoint: Option<&str>,
    allow_unencrypted: bool,
    max_tokens: Option<u32>,
    temperature: Option<f32>,
    top_p: Option<f32>,
    app_data_dir: Option<&PathBuf>,
    cancellation_token: Option<&CancellationToken>,
    dispatch: Option<SummaryDispatch<'_>>,
) -> Result<String, String> {
    // Check if cancelled before starting
    if let Some(token) = cancellation_token {
        if token.is_cancelled() {
            return Err("Summary generation was cancelled".to_string());
        }
    }

    // Handle BuiltInAI provider separately (uses local sidecar, no HTTP API)
    if provider == &LLMProvider::BuiltInAI {
        let app_data_dir = app_data_dir
            .ok_or_else(|| "app_data_dir is required for BuiltInAI provider".to_string())?;

        let check = dispatch.and_then(|route| route.check);
        return crate::summary::summary_engine::generate_with_builtin(
            app_data_dir,
            model_name,
            system_prompt,
            user_prompt,
            max_tokens,
            cancellation_token,
            check,
        )
        .await
        .map_err(|e| e.to_string());
    }

    if provider == &LLMProvider::ClaudeCode {
        let token = cancellation_token.cloned().unwrap_or_default();
        if let Some(check) = dispatch.and_then(|route| route.check) {
            check()?;
        }
        if let Some(bound) = dispatch.and_then(|route| route.claude_code) {
            return bound
                .generate(model_name, system_prompt, user_prompt, &token)
                .await;
        }
        if dispatch.is_some_and(|route| route.check.is_some()) {
            // An automatic request never falls back to the unbound saved route.
            return Err("The authorized summary request has an invalid transport".into());
        }
        let data = app_data_dir.ok_or("App data directory unavailable")?;
        return super::claude_code_provider::provider_from_data(data)?
            .generate(model_name, system_prompt, user_prompt, &token)
            .await;
    }
    if provider == &LLMProvider::Antigravity {
        let data = app_data_dir.ok_or("App data directory unavailable")?;
        let token = cancellation_token.cloned().unwrap_or_default();
        return super::antigravity_provider::provider_from_data(data)?
            .generate(model_name, system_prompt, user_prompt, &token)
            .await;
    }

    let (api_url, mut headers) = match provider {
        LLMProvider::ClaudeCode | LLMProvider::Antigravity => {
            unreachable!("CLI providers are handled before HTTP setup")
        }
        LLMProvider::OpenAI | LLMProvider::Groq | LLMProvider::OpenRouter => (
            fixed_summary_endpoint(provider)
                .expect("known provider")
                .to_string(),
            header::HeaderMap::new(),
        ),
        LLMProvider::Ollama => {
            let host = ollama_endpoint
                .map(|s| s.to_string())
                .unwrap_or_else(|| "http://localhost:11434".to_string());
            (
                format!("{}/api/chat", host.trim_end_matches('/')),
                header::HeaderMap::new(),
            )
        }
        LLMProvider::CustomOpenAI => {
            let endpoint = custom_openai_endpoint
                .ok_or_else(|| "Custom OpenAI endpoint not configured".to_string())?;
            (
                format!("{}/chat/completions", endpoint.trim_end_matches('/')),
                header::HeaderMap::new(),
            )
        }
        LLMProvider::OpenAICompatible => {
            let endpoint = custom_openai_endpoint
                .ok_or_else(|| "OpenAI-compatible endpoint not configured".to_string())?;
            (
                format!("{}/chat/completions", endpoint.trim_end_matches('/')),
                header::HeaderMap::new(),
            )
        }
        LLMProvider::Claude => {
            let mut header_map = header::HeaderMap::new();
            header_map.insert(
                "x-api-key",
                api_key
                    .parse()
                    .map_err(|_| "Invalid API key format".to_string())?,
            );
            header_map.insert(
                "anthropic-version",
                "2023-06-01"
                    .parse()
                    .map_err(|_| "Invalid anthropic version".to_string())?,
            );
            (
                fixed_summary_endpoint(provider)
                    .expect("known provider")
                    .to_string(),
                header_map,
            )
        }
        LLMProvider::BuiltInAI => {
            // This case is handled earlier with early returns
            unreachable!("BuiltInAI is handled before this match statement")
        }
        LLMProvider::Codex => {
            return Err(
                "Codex provider is handled by CodexProcessingProvider, not the HTTP LLM client"
                    .to_string(),
            );
        }
    };

    let api_url = dispatch
        .and_then(|route| route.endpoint)
        .map(url::Url::as_str)
        .unwrap_or(&api_url);

    // Add authorization header for non-Claude providers
    if provider != &LLMProvider::Claude {
        headers.insert(
            header::AUTHORIZATION,
            format!("Bearer {}", api_key)
                .parse()
                .map_err(|_| "Invalid authorization header".to_string())?,
        );
    }
    headers.insert(
        header::CONTENT_TYPE,
        "application/json"
            .parse()
            .map_err(|_| "Invalid content type".to_string())?,
    );

    // Build request body based on provider
    let output_tokens =
        super::context_budget::resolve(provider, model_name, None, max_tokens.map(|v| v as usize))
            .output_tokens as u32;
    let request_body = if provider == &LLMProvider::Ollama {
        let context = match dispatch {
            Some(route) => {
                if let Some(check) = route.check {
                    check()?;
                }
                // Automatic jobs probed the approved endpoint through their frozen client.
                route
                    .ollama_context_tokens
                    .ok_or("The approved Ollama context is unavailable.")?
            }
            None => super::context_budget::ollama_context(model_name, ollama_endpoint).await,
        };
        let budget = super::context_budget::input_budget(
            context,
            output_tokens as usize,
            system_prompt.len(),
        )?;
        if user_prompt.len() > budget {
            return Err(
                "Meeting request exceeds the configured Ollama context. Shorten the prompt.".into(),
            );
        }
        serde_json::json!({"model": model_name, "stream": false,
            "messages": [{"role": "system", "content": system_prompt}, {"role": "user", "content": user_prompt}],
            "options": {"num_ctx": context, "num_predict": output_tokens}})
    } else if provider != &LLMProvider::Claude {
        // For operator-managed OpenAI-compatible endpoints, apply optional parameters if provided.
        let (max_tokens_val, temperature_val, top_p_val) = if matches!(
            provider,
            LLMProvider::CustomOpenAI | LLMProvider::OpenAICompatible
        ) {
            (max_tokens, temperature, top_p)
        } else {
            (None, None, None)
        };
        let output_limit = max_tokens_val.unwrap_or(output_tokens);
        let completion_tokens_only = provider == &LLMProvider::OpenAI
            && super::openai_provider::is_openai_reasoning_model(model_name);

        serde_json::json!(ChatRequest {
            model: model_name.to_string(),
            messages: vec![
                ChatMessage {
                    role: "system".to_string(),
                    content: system_prompt.to_string(),
                },
                ChatMessage {
                    role: "user".to_string(),
                    content: user_prompt.to_string(),
                }
            ],
            max_tokens: (!completion_tokens_only).then_some(output_limit),
            max_completion_tokens: completion_tokens_only.then_some(output_limit),
            temperature: temperature_val,
            top_p: top_p_val,
        })
    } else {
        serde_json::json!(ClaudeRequest {
            system: system_prompt.to_string(),
            model: model_name.to_string(),
            max_tokens: output_tokens,
            messages: vec![ChatMessage {
                role: "user".to_string(),
                content: user_prompt.to_string(),
            }]
        })
    };

    info!(
        "🐞 LLM Request to {}: model={}",
        provider_name(provider),
        model_name
    );

    let response = super::http_retry::send(
        || async {
            let checked_client;
            let client = if matches!(
                provider,
                LLMProvider::CustomOpenAI | LLMProvider::OpenAICompatible
            ) {
                checked_client = crate::openai::secret_destination::secret_client(
                    if dispatch.is_some_and(|route| route.single_attempt) {
                        super::request_config::direct_client().http1_only()
                    } else {
                        Client::builder()
                    }
                    .timeout(REQUEST_TIMEOUT_DURATION),
                    api_url,
                    allow_unencrypted,
                )
                .await?;
                &checked_client
            } else {
                client
            };
            if let Some(check) = dispatch.and_then(|route| route.check) {
                check()?;
            }
            Ok(client
                .post(api_url)
                .headers(headers.clone())
                .json(&request_body)
                .timeout(REQUEST_TIMEOUT_DURATION))
        },
        cancellation_token,
        api_key,
        &[system_prompt, user_prompt],
        dispatch.is_some_and(|route| route.single_attempt),
    )
    .await?;
    parse_response(provider, response)
}

/// Cancellation covers the entire operation, including a response body that may
/// arrive long after its HTTP headers. Dropping the future closes its request.
pub(crate) async fn with_cancellation<T>(
    token: Option<&CancellationToken>,
    operation: impl std::future::Future<Output = Result<T, String>>,
) -> Result<T, String> {
    if let Some(token) = token {
        tokio::select! {
            biased;
            _ = token.cancelled() => Err("Summary generation was cancelled".into()),
            result = operation => result,
        }
    } else {
        operation.await
    }
}

/// Bound provider responses before JSON parsing; summaries must not allocate an
/// unlimited response from a misconfigured endpoint.
pub(crate) async fn read_response_json(
    mut response: reqwest::Response,
) -> Result<serde_json::Value, String> {
    const MAX_RESPONSE_BYTES: usize = 8 * 1024 * 1024;
    let mut body = Vec::new();
    while let Some(chunk) = response
        .chunk()
        .await
        .map_err(|error| format!("Failed to read LLM response: {}", error.without_url()))?
    {
        if body.len().saturating_add(chunk.len()) > MAX_RESPONSE_BYTES {
            return Err(
                "LLM response exceeded the 8 MiB limit. Reduce the output limit and retry.".into(),
            );
        }
        body.extend_from_slice(&chunk);
    }
    serde_json::from_slice(&body).map_err(|_| "Invalid LLM response JSON".into())
}

pub(crate) fn parse_response(
    provider: &LLMProvider,
    response: serde_json::Value,
) -> Result<String, String> {
    let reason = match provider {
        LLMProvider::Claude => response.get("stop_reason"),
        LLMProvider::Ollama => response.get("done_reason"),
        _ => response.pointer("/choices/0/finish_reason"),
    }
    .and_then(serde_json::Value::as_str);
    if matches!(
        reason,
        Some("length" | "max_tokens" | "model_context_window_exceeded")
    ) {
        return Err(super::context_budget::MODEL_LIMIT.into());
    }
    if matches!(
        reason,
        Some("content_filter" | "refusal" | "tool_calls" | "function_call")
    ) {
        return Err(
            "The model did not complete a text response. Check provider settings and retry.".into(),
        );
    }
    let content = match provider {
        LLMProvider::Claude => response
            .get("content")
            .and_then(serde_json::Value::as_array)
            .map(|blocks| {
                blocks
                    .iter()
                    .filter_map(|block| block.get("text").and_then(serde_json::Value::as_str))
                    .collect::<Vec<_>>()
                    .join("\n")
            }),
        LLMProvider::Ollama => response
            .pointer("/message/content")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
        _ => response
            .pointer("/choices/0/message/content")
            .and_then(serde_json::Value::as_str)
            .map(str::to_string),
    };
    let text = content
        .map(|text| text.trim().to_string())
        .filter(|text| !text.is_empty())
        .ok_or_else(|| "The model returned no usable text response.".to_string())?;
    super::processor::require_summary_markdown(&text, "Model response")
}

/// Helper function to get provider name for logging
pub(crate) fn provider_name(provider: &LLMProvider) -> &str {
    match provider {
        LLMProvider::OpenAI => "OpenAI",
        LLMProvider::Claude => "Claude",
        LLMProvider::ClaudeCode => "Claude Code",
        LLMProvider::Antigravity => "Antigravity",
        LLMProvider::Groq => "Groq",
        LLMProvider::Ollama => "Ollama",
        LLMProvider::BuiltInAI => "Built-in AI",
        LLMProvider::OpenRouter => "OpenRouter",
        LLMProvider::OpenAICompatible => "OpenAI-compatible",
        LLMProvider::CustomOpenAI => "Custom OpenAI",
        LLMProvider::Codex => "Codex",
    }
}

/// Public metadata identifies the backend-normalized dispatched configuration.
#[derive(Debug, Clone, serde::Serialize, serde::Deserialize)]
pub struct ConfiguredTextReply {
    pub text: String,
    pub provider: String,
    pub model: String,
}

pub(crate) struct TextEnvironment {
    pub app_data_dir: PathBuf,
    pub codex: Option<super::codex_provider::CodexAppServerProvider>,
}
impl TextEnvironment {
    pub fn local(app_data_dir: PathBuf) -> Self {
        Self {
            app_data_dir,
            codex: None,
        }
    }
    pub fn from_app<R: tauri::Runtime>(
        app: &tauri::AppHandle<R>,
        provider: &LLMProvider,
    ) -> Result<Self, String> {
        use tauri::Manager;
        let mut environment = Self::local(
            app.path()
                .app_data_dir()
                .map_err(|_| "App data directory unavailable")?,
        );
        if *provider == LLMProvider::Codex {
            environment.codex = Some(super::codex_provider::provider_from_app(app)?);
        }
        Ok(environment)
    }
}
// Never serialize or Debug this credential-bearing execution snapshot.
pub(crate) struct ResolvedText {
    pub provider: LLMProvider,
    pub model: String,
    pub deadline: tokio::time::Instant,
    pub budget: super::context_budget::ModelBudget,
    execution: TextExecution,
}
enum TextExecution {
    ClaudeCode(super::claude_code_provider::ClaudeCodeProvider),
    Antigravity(super::antigravity_provider::AntigravityProvider),
    Compatible(super::openai_provider::OpenAICompatibleProcessingProvider),
    Codex(super::codex_provider::CodexAppServerProvider),
    Generic {
        api_key: String,
        ollama_endpoint: Option<String>,
        app_data_dir: PathBuf,
    },
}
pub(crate) fn canonical_provider(provider: &LLMProvider) -> &'static str {
    match provider {
        LLMProvider::OpenAI => "openai",
        LLMProvider::Claude => "claude",
        LLMProvider::ClaudeCode => "claude-code",
        LLMProvider::Antigravity => "antigravity",
        LLMProvider::Groq => "groq",
        LLMProvider::Ollama => "ollama",
        LLMProvider::OpenRouter => "openrouter",
        LLMProvider::BuiltInAI => "builtin-ai",
        LLMProvider::OpenAICompatible => "openai-compatible",
        LLMProvider::CustomOpenAI => "custom-openai",
        LLMProvider::Codex => "codex",
    }
}
pub(crate) async fn resolve_configured_text(
    pool: &sqlx::SqlitePool,
    environment: TextEnvironment,
    provider_name: &str,
    model_name: &str,
    started: tokio::time::Instant,
    token: &CancellationToken,
) -> Result<ResolvedText, String> {
    use super::openai_provider::{
        config_from_custom_openai, config_from_openai_api_key, OpenAICompatibleProcessingProvider,
    };
    use crate::database::repositories::setting::SettingsRepository;
    if token.is_cancelled() {
        return Err("Answer cancelled before configuration".into());
    }
    let provider = LLMProvider::from_str(provider_name)?;
    // Configuration lookup has a short independent failure bound. Elapsed setup
    // remains charged to the original absolute request deadline below.
    let resolution = async {
        let mut provider = provider;
        let mut model = model_name.to_string();
        let mut duration = REQUEST_TIMEOUT_DURATION;
        let mut context = None;
        let mut output = None;
        let execution = if provider == LLMProvider::ClaudeCode {
            model = super::claude_code_provider::normalize_model(&model)?.to_string();
            TextExecution::ClaudeCode(super::claude_code_provider::provider_from_data(
                &environment.app_data_dir,
            )?)
        } else if provider == LLMProvider::Antigravity {
            model = super::antigravity_provider::normalize_model(&model)?.to_owned();
            TextExecution::Antigravity(super::antigravity_provider::provider_from_data(
                &environment.app_data_dir,
            )?)
        } else if provider == LLMProvider::Codex {
            let codex = environment
                .codex
                .ok_or("Bundled Codex configuration unavailable")?;
            model = codex.config.model.clone();
            duration = Duration::from_secs(codex.config.timeout_seconds.max(30));
            TextExecution::Codex(codex)
        } else if matches!(
            provider,
            LLMProvider::CustomOpenAI | LLMProvider::OpenAICompatible
        ) {
            let configured = SettingsRepository::get_custom_openai_config(pool)
                .await
                .map_err(|_| "Failed to read compatible provider configuration")?;
            let mut config = match configured {
                Some(config) => config_from_custom_openai(config),
                None if provider == LLMProvider::OpenAICompatible => {
                    let key = SettingsRepository::get_api_key(pool, "openai")
                        .await
                        .map_err(|_| "Failed to read OpenAI credential")?
                        .filter(|key| !key.trim().is_empty())
                        .ok_or("OpenAI API key or compatible endpoint is required")?;
                    provider = LLMProvider::OpenAI;
                    config_from_openai_api_key(Some(key), model.clone())
                }
                None => return Err("No OpenAI-compatible configuration found".into()),
            };
            config.model = model;
            let compatible = OpenAICompatibleProcessingProvider::new(config)?;
            let (actual, seconds, window, tokens) = compatible.text_settings();
            model = actual.to_string();
            duration = Duration::from_secs(seconds);
            context = Some(window);
            output = tokens.map(|value| value as usize);
            TextExecution::Compatible(compatible)
        } else {
            let mut api_key = String::new();
            let mut ollama_endpoint = None;
            match provider {
                LLMProvider::BuiltInAI => {
                    model = super::summary_engine::models::get_model_by_name(&model)
                        .ok_or("Unknown Built-in AI model")?
                        .name;
                    duration = Duration::from_secs(900);
                }
                LLMProvider::Ollama => {
                    ollama_endpoint = SettingsRepository::get_model_config(pool)
                        .await
                        .map_err(|_| "Failed to read local provider settings")?
                        .and_then(|setting| setting.ollama_endpoint);
                }
                _ => {
                    api_key = SettingsRepository::get_api_key(pool, canonical_provider(&provider))
                        .await
                        .map_err(|_| "Failed to read provider credential")?
                        .filter(|key| !key.is_empty())
                        .ok_or("Provider credential is unavailable")?;
                }
            }
            TextExecution::Generic {
                api_key,
                ollama_endpoint,
                app_data_dir: environment.app_data_dir,
            }
        };
        let deadline = started
            .checked_add(duration)
            .ok_or("Invalid provider timeout")?;
        if tokio::time::Instant::now() >= deadline {
            return Err("Answer deadline expired during configuration".into());
        }
        let budget = super::context_budget::resolve(&provider, &model, context, output);
        Ok(ResolvedText {
            provider,
            model,
            deadline,
            budget,
            execution,
        })
    };
    tokio::select! {
        biased;
        _=token.cancelled()=>Err("Answer cancelled during configuration".into()),
        result=tokio::time::timeout(Duration::from_secs(1),resolution)=>result.map_err(|_|"Provider configuration lookup timed out")?,
    }
}

pub(crate) const LOCAL_ONLY_DRAFT_BLOCKED: &str =
    "Automatic task drafts cannot use the saved provider because its destination is not verified as local.";

/// Only these providers can resolve to a loopback destination; the endpoint is
/// still checked after resolution. The generic OpenAI-compatible provider can
/// fall back to the OpenAI key slot, so it always needs an explicit click.
fn can_be_local(provider: &LLMProvider) -> bool {
    matches!(
        provider,
        LLMProvider::BuiltInAI | LLMProvider::Ollama | LLMProvider::CustomOpenAI
    )
}

#[cfg(test)]
mod local_only_tests {
    use super::*;

    #[test]
    fn only_endpoint_providers_can_be_local() {
        for name in ["codex", "claude-code", "antigravity", "openai", "claude", "groq", "openrouter", "openai-compatible"] {
            let provider = LLMProvider::from_str(name).unwrap();
            assert!(!can_be_local(&provider), "{name} must never auto-draft");
        }
        for name in ["builtin-ai", "ollama", "custom-openai"] {
            let provider = LLMProvider::from_str(name).unwrap();
            assert!(can_be_local(&provider), "{name} may be local");
        }
    }
}

/// A destination that the one-attempt transport can pin to the reviewed request.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
pub(crate) struct NoteDestination {
    pub provider: &'static str,
    pub model: String,
    pub endpoint: Option<String>,
    pub organization: Option<String>,
    pub project: Option<String>,
    allow_unencrypted: bool,
}
impl ResolvedText {
    pub(crate) fn note_destination(&self) -> Result<NoteDestination, String> {
        let (raw, allow_unencrypted, org, project) = match &self.execution {
            TextExecution::Compatible(compatible) => compatible.destination(),
            TextExecution::Generic { ollama_endpoint, .. } => {
                let url = match self.provider {
                    LLMProvider::BuiltInAI => String::new(),
                    LLMProvider::Ollama => format!("{}/api/chat", ollama_endpoint.as_deref().unwrap_or("http://localhost:11434").trim_end_matches('/')),
                    _ => fixed_summary_endpoint(&self.provider).ok_or("Cannot verify this provider endpoint")?.into(),
                };
                (url, false, None, None)
            }
            _ => return Err("This provider manages its own connection. Deselect personal excerpts or choose a provider with a verifiable endpoint.".into()),
        };
        let endpoint = if self.provider == LLMProvider::BuiltInAI {
            None
        } else {
            Some(super::request_config::canonical_endpoint(&raw)?.to_string())
        };
        Ok(NoteDestination {
            provider: canonical_provider(&self.provider),
            model: self.model.clone(),
            endpoint,
            organization: org.map(str::to_owned),
            project: project.map(str::to_owned),
            allow_unencrypted,
        })
    }

    fn loopback_endpoint(&self) -> Result<Option<url::Url>, String> {
        if self.provider == LLMProvider::BuiltInAI {
            return Ok(None);
        }
        self.note_destination()
            .ok()
            .and_then(|destination| destination.endpoint)
            .and_then(|endpoint| super::request_config::canonical_endpoint(&endpoint).ok())
            .filter(super::request_config::is_loopback)
            .map(Some)
            .ok_or_else(|| LOCAL_ONLY_DRAFT_BLOCKED.into())
    }

    /// Whether the route that will be dialed stays on this PC: the built-in
    /// model, or Ollama or a custom endpoint whose resolved endpoint is a
    /// loopback address. Every other route counts as leaving the PC.
    pub(crate) fn stays_on_this_pc(&self) -> bool {
        can_be_local(&self.provider) && self.loopback_endpoint().is_ok()
    }
}

enum TextDispatch {
    Configured,
    Reviewed(
        NoteDestination,
        futures_util::future::BoxFuture<'static, Result<(), String>>,
    ),
    LocalOnly,
    /// The configured route when it is on this PC: dialed directly like
    /// `LocalOnly`, with the normal retries.
    OnThisPc,
}

impl TextDispatch {
    fn for_permission(allow_remote: bool) -> Self {
        if allow_remote {
            Self::Configured
        } else {
            Self::LocalOnly
        }
    }
}

pub(crate) async fn dispatch_resolved_text(
    resolved: ResolvedText,
    system: String,
    user: String,
    token: &CancellationToken,
) -> Result<ConfiguredTextReply, String> {
    // A route on this PC is dialed directly: no proxy, no redirect and
    // `localhost` pinned to this PC. Meetings kept on this PC rely on it.
    let dispatch = if resolved.stays_on_this_pc() {
        TextDispatch::OnThisPc
    } else {
        TextDispatch::Configured
    };
    dispatch_text(resolved, system, user, token, dispatch).await
}

pub(crate) async fn dispatch_reviewed_text(
    resolved: ResolvedText,
    system: String,
    user: String,
    token: &CancellationToken,
    destination: &NoteDestination,
    preflight: futures_util::future::BoxFuture<'static, Result<(), String>>,
) -> Result<ConfiguredTextReply, String> {
    if &resolved.note_destination()? != destination {
        return Err("The destination changed. Review this question again.".into());
    }
    dispatch_text(
        resolved,
        system,
        user,
        token,
        TextDispatch::Reviewed(destination.clone(), preflight),
    )
    .await
}

async fn dispatch_text(
    resolved: ResolvedText,
    system: String,
    user: String,
    token: &CancellationToken,
    dispatch: TextDispatch,
) -> Result<ConfiguredTextReply, String> {
    let deadline = resolved.deadline;
    supervise(token, deadline, Duration::from_secs(5), move |token| async move {
        let (endpoint, single_attempt, local_only) = match dispatch {
            TextDispatch::Configured => (None, false, false),
            TextDispatch::Reviewed(destination, verify) => {
                tokio::select! {
                    biased;
                    _ = token.cancelled() => return Err("Answer cancelled".into()),
                    result = verify => result?,
                }
                let endpoint = destination.endpoint.as_deref()
                    .map(super::request_config::canonical_endpoint).transpose()?;
                // A reviewed route on this PC may carry a meeting kept on this PC,
                // so it is pinned to this PC like every other local route.
                (endpoint, true, resolved.stays_on_this_pc())
            }
            // Check the frozen execution destination before any provider can send data.
            TextDispatch::LocalOnly => (resolved.loopback_endpoint()?, true, true),
            TextDispatch::OnThisPc => (resolved.loopback_endpoint()?, false, true),
        };
        let text = match resolved.execution {
            TextExecution::ClaudeCode(provider) => provider.generate(&resolved.model, &system, &user, &token).await?,
            TextExecution::Antigravity(provider) => provider.generate(&resolved.model, &system, &user, &token).await?,
            TextExecution::Compatible(provider) => {
                let provider = if local_only && single_attempt { provider.into_loopback()? }
                    else if local_only { provider.into_direct_loopback()? }
                    else if single_attempt { provider.into_reviewed()? } else { provider };
                tokio::select! {
                    biased;
                    _ = token.cancelled() => return Err("Answer cancelled".into()),
                    result = provider.send_text_prompt_cancellable(&system, &user, &token) => result?,
                }
            }
            TextExecution::Codex(provider) => provider.run_text_prompt_cancellable(&format!("{system}\n\n{user}"), &token).await?,
            TextExecution::Generic { api_key, ollama_endpoint, app_data_dir } => {
                let client = match (local_only, endpoint.as_ref()) {
                    (true, Some(url)) => super::request_config::direct_loopback_client(url)?
                        .http1_only().build().map_err(|_| "Cannot initialize direct connection")?,
                    _ if single_attempt => super::request_config::direct_client()
                        .http1_only().build().map_err(|_| "Cannot initialize direct connection")?,
                    _ => Client::new(),
                };
                // A single attempt uses the context resolved with the route and
                // sends no metadata request of its own.
                let route = single_attempt.then_some(SummaryDispatch {
                    single_attempt: true,
                    endpoint: endpoint.as_ref(),
                    ollama_context_tokens: Some(resolved.budget.context_tokens),
                    check: None,
                    claude_code: None,
                });
                let operation = generate_summary(
                    &client, &resolved.provider, &resolved.model, &api_key, &system, &user,
                    ollama_endpoint.as_deref(), None, false,
                    None, None, None, Some(&app_data_dir), Some(&token), route,
                );
                if resolved.provider == LLMProvider::BuiltInAI {
                    operation.await?
                } else {
                    tokio::select! {
                        biased;
                        _ = token.cancelled() => return Err("Answer cancelled".into()),
                        result = operation => result?,
                    }
                }
            }
        };
        if token.is_cancelled() { return Err("Answer cancelled".into()); }
        Ok(ConfiguredTextReply { text, provider: canonical_provider(&resolved.provider).into(), model: resolved.model })
    }).await
}

/// Compatibility entry point for existing meeting chat and reviewed task polish.
pub(crate) async fn generate_configured_text<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &tauri::State<'_, crate::state::AppState>,
    model: &str,
    model_name: &str,
    system: &str,
    user: &str,
) -> Result<String, String> {
    generate_configured_text_cancellable(
        app,
        state,
        model,
        model_name,
        system,
        user,
        true,
        &CancellationToken::new(),
    )
    .await
    .map(|reply| reply.text)
}
pub(crate) async fn generate_configured_text_cancellable<R: tauri::Runtime>(
    app: &tauri::AppHandle<R>,
    state: &tauri::State<'_, crate::state::AppState>,
    model: &str,
    model_name: &str,
    system: &str,
    user: &str,
    allow_remote: bool,
    token: &CancellationToken,
) -> Result<ConfiguredTextReply, String> {
    let started = tokio::time::Instant::now();
    if token.is_cancelled() {
        return Err("Answer cancelled before configuration".into());
    }
    let provider = LLMProvider::from_str(model)?;
    // Providers that can never be loopback are refused before any setup runs.
    if !allow_remote && !can_be_local(&provider) {
        return Err(LOCAL_ONLY_DRAFT_BLOCKED.into());
    }
    let environment = TextEnvironment::from_app(app, &provider)?;
    let resolved = resolve_configured_text(
        state.db_manager.pool(),
        environment,
        model,
        model_name,
        started,
        token,
    )
    .await?;
    dispatch_text(
        resolved,
        system.into(),
        user.into(),
        token,
        TextDispatch::for_permission(allow_remote),
    )
    .await
}
#[cfg(test)]
mod response_tests {
    use super::*;
    use serde_json::json;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn config_pool(endpoint: &str) -> sqlx::SqlitePool {
        let pool = sqlx::sqlite::SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await
            .unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        let config = super::super::CustomOpenAIConfig {
            destination_problem: None,
            allow_unencrypted: false,
            endpoint: endpoint.into(),
            api_key: None,
            model: "saved-model".into(),
            timeout_seconds: Some(1),
            organization: Some("public-organization".into()),
            project: Some("public-project".into()),
            max_tokens: Some(512),
            context_window: Some(8192),
            temperature: None,
            top_p: None,
        };
        crate::database::repositories::setting::SettingsRepository::save_custom_openai_config(
            &pool, &config,
        )
        .await
        .unwrap();
        pool
    }

    async fn read_test_request(socket: &mut tokio::net::TcpStream) -> String {
        tokio::time::timeout(Duration::from_secs(5), async {
            let mut data = Vec::new();
            let mut chunk = [0u8; 4096];
            loop {
                let count = socket.read(&mut chunk).await.unwrap();
                assert!(count > 0);
                data.extend_from_slice(&chunk[..count]);
                assert!(data.len() < 16384);
                let request = String::from_utf8_lossy(&data);
                if let Some(end) = request.find("\r\n\r\n") {
                    let length = request[..end]
                        .lines()
                        .find_map(|line| {
                            line.to_ascii_lowercase()
                                .strip_prefix("content-length:")
                                .map(|n| n.trim().parse::<usize>().unwrap())
                        })
                        .unwrap_or(0);
                    if data.len() >= end + 4 + length {
                        return request.to_string();
                    }
                }
            }
        })
        .await
        .unwrap()
    }

    #[tokio::test]
    async fn local_only_drafts_reject_saved_remote_and_suffixed_localhost_routes() {
        use crate::database::repositories::setting::SettingsRepository;
        let pool = config_pool("https://gateway.example.com/v1").await;
        let dir = tempfile::tempdir().unwrap();
        let token = CancellationToken::new();
        for ollama in [
            "http://gateway.example.com:11434",
            "http://server.localhost:11434",
        ] {
            SettingsRepository::save_model_config(
                &pool,
                "ollama",
                "test-model",
                "test-model",
                Some(ollama),
            )
            .await
            .unwrap();
            let resolved = resolve_configured_text(
                &pool,
                TextEnvironment::local(dir.path().into()),
                "ollama",
                "test-model",
                tokio::time::Instant::now(),
                &token,
            )
            .await
            .unwrap();
            assert_eq!(
                resolved.loopback_endpoint().unwrap_err(),
                LOCAL_ONLY_DRAFT_BLOCKED
            );
            let error = dispatch_text(
                resolved,
                "system".into(),
                "synthetic passage".into(),
                &token,
                TextDispatch::for_permission(false),
            )
            .await
            .unwrap_err();
            assert_eq!(error, LOCAL_ONLY_DRAFT_BLOCKED);
        }
        let resolved = resolve_configured_text(
            &pool,
            TextEnvironment::local(dir.path().into()),
            "custom-openai",
            "test-model",
            tokio::time::Instant::now(),
            &token,
        )
        .await
        .unwrap();
        assert_eq!(
            resolved.loopback_endpoint().unwrap_err(),
            LOCAL_ONLY_DRAFT_BLOCKED
        );
        let error = dispatch_text(
            resolved,
            "system".into(),
            "synthetic passage".into(),
            &token,
            TextDispatch::for_permission(false),
        )
        .await
        .unwrap_err();
        assert_eq!(error, LOCAL_ONLY_DRAFT_BLOCKED);
    }

    #[tokio::test]
    async fn local_only_text_uses_direct_loopback_transport_without_redirects() {
        use crate::database::repositories::setting::SettingsRepository;
        for (provider, path) in [
            ("ollama", "/api/chat"),
            ("custom-openai", "/v1/chat/completions"),
        ] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let redirected = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let base = format!("http://localhost:{}", listener.local_addr().unwrap().port());
            let pool = config_pool(&format!("{base}/v1")).await;
            SettingsRepository::save_model_config(
                &pool,
                provider,
                "test-model",
                "test-model",
                Some(&base),
            )
            .await
            .unwrap();
            let dir = tempfile::tempdir().unwrap();
            let token = CancellationToken::new();
            let resolved = resolve_configured_text(
                &pool,
                TextEnvironment::local(dir.path().into()),
                provider,
                "test-model",
                tokio::time::Instant::now(),
                &token,
            )
            .await
            .unwrap();
            assert_eq!(resolved.loopback_endpoint().unwrap().unwrap().path(), path);
            let location = format!("http://{}/redirected", redirected.local_addr().unwrap());
            let server = async {
                let (mut socket, _) = listener.accept().await.unwrap();
                let request = read_test_request(&mut socket).await;
                assert!(request.starts_with(&format!("POST {path} HTTP/1.1")));
                assert!(request.contains("synthetic passage"));
                socket.write_all(format!("HTTP/1.1 307 Redirect\r\nLocation: {location}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n").as_bytes()).await.unwrap();
            };
            let send = dispatch_text(
                resolved,
                "system".into(),
                "synthetic passage".into(),
                &token,
                TextDispatch::for_permission(false),
            );
            let ((), reply) =
                tokio::time::timeout(Duration::from_secs(5), async { tokio::join!(server, send) })
                    .await
                    .unwrap();
            assert!(reply.is_err());
            assert!(
                tokio::time::timeout(Duration::from_millis(40), redirected.accept())
                    .await
                    .is_err()
            );
        }
    }

    #[tokio::test]
    async fn configured_compatible_dispatch_uses_normalized_frozen_settings() {
        for (input, actual) in [("  public-model  ", "public-model"), ("   ", "gpt-4o-mini")] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let endpoint = format!("http://{}/v1", listener.local_addr().unwrap());
            let pool = config_pool(&endpoint).await;
            let dir = tempfile::tempdir().unwrap();
            let resolved = resolve_configured_text(
                &pool,
                TextEnvironment::local(dir.path().into()),
                "api-key",
                input,
                tokio::time::Instant::now(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            assert_eq!(resolved.model, actual);
            assert_eq!(resolved.budget.context_tokens, 8192);
            sqlx::query(
                "UPDATE settings SET customOpenAIConfig=NULL,model='changed-after-resolution'",
            )
            .execute(&pool)
            .await
            .unwrap();
            let server = tokio::spawn(async move {
                let (mut socket, _) =
                    tokio::time::timeout(Duration::from_secs(5), listener.accept())
                        .await
                        .unwrap()
                        .unwrap();
                let request = read_test_request(&mut socket).await;
                let body = r#"{"choices":[{"message":{"content":"Public completed answer."},"finish_reason":"stop"}]}"#;
                socket.write_all(format!("HTTP/1.1 200 OK\r\nContent-Length: {}\r\nContent-Type: application/json\r\nConnection: close\r\n\r\n{body}",body.len()).as_bytes()).await.unwrap();
                request
            });
            let response = dispatch_resolved_text(
                resolved,
                "Public system".into(),
                "Public question".into(),
                &CancellationToken::new(),
            )
            .await;
            let request = tokio::time::timeout(Duration::from_secs(5), server)
                .await
                .unwrap()
                .unwrap();
            let response = response.unwrap();
            assert_eq!(response.provider, "openai-compatible");
            assert_eq!(response.model, actual);
            assert_eq!(response.text, "Public completed answer.");
            assert!(request
                .to_ascii_lowercase()
                .contains("openai-organization: public-organization"));
            assert!(request
                .to_ascii_lowercase()
                .contains("openai-project: public-project"));
            let body: serde_json::Value =
                serde_json::from_str(request.split_once("\r\n\r\n").unwrap().1).unwrap();
            assert_eq!(body["model"], actual);
            assert!(body.get("response_format").is_none());
        }
    }

    #[tokio::test]
    async fn reviewed_transport_requires_the_same_route_and_makes_one_http_attempt() {
        for status in [307, 503] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let redirected = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let pool = config_pool(&format!("http://{}/v1", listener.local_addr().unwrap())).await;
            let dir = tempfile::tempdir().unwrap();
            let token = CancellationToken::new();
            let resolve = || {
                resolve_configured_text(
                    &pool,
                    TextEnvironment::local(dir.path().into()),
                    "custom-openai",
                    "test-model",
                    tokio::time::Instant::now(),
                    &token,
                )
            };
            let resolved = resolve().await.unwrap();
            let destination = resolved.note_destination().unwrap();
            let mut changed = destination.clone();
            changed.model = "different-model".into();
            assert!(dispatch_reviewed_text(
                resolved,
                "system".into(),
                "synthetic excerpt".into(),
                &token,
                &changed,
                Box::pin(async { Ok(()) })
            )
            .await
            .is_err());
            let resolved = resolve().await.unwrap();
            assert!(dispatch_reviewed_text(
                resolved,
                "system".into(),
                "synthetic excerpt".into(),
                &token,
                &destination,
                Box::pin(async { Err("Source changed".into()) })
            )
            .await
            .is_err());
            let url = format!("http://{}/other", redirected.local_addr().unwrap());
            let server = async {
                let (mut socket, _) = listener.accept().await.unwrap();
                let request = read_test_request(&mut socket).await;
                assert!(request.contains("synthetic excerpt"));
                socket.write_all(format!("HTTP/1.1 {status} Test\r\nLocation: {url}\r\nContent-Length: 2\r\nConnection: close\r\n\r\n{{}}").as_bytes()).await.unwrap();
            };
            let resolved = resolve().await.unwrap();
            let send = dispatch_reviewed_text(
                resolved,
                "system".into(),
                "synthetic excerpt".into(),
                &token,
                &destination,
                Box::pin(async { Ok(()) }),
            );
            let ((), result) =
                tokio::time::timeout(Duration::from_secs(2), async { tokio::join!(server, send) })
                    .await
                    .unwrap();
            assert!(result.is_err());
            for socket in [&listener, &redirected] {
                assert!(
                    tokio::time::timeout(Duration::from_millis(40), socket.accept())
                        .await
                        .is_err()
                );
            }
        }
    }

    #[tokio::test]
    async fn configured_deadline_covers_success_error_trickles_and_retry_backoff() {
        for status in [200, 400, 503] {
            let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
            let pool = config_pool(&format!("http://{}/v1", listener.local_addr().unwrap())).await;
            let dir = tempfile::tempdir().unwrap();
            let mut resolved = resolve_configured_text(
                &pool,
                TextEnvironment::local(dir.path().into()),
                "custom-openai",
                "public-model",
                tokio::time::Instant::now(),
                &CancellationToken::new(),
            )
            .await
            .unwrap();
            let (sent, headers) = tokio::sync::oneshot::channel();
            let server = tokio::spawn(async move {
                let (mut socket, _) =
                    tokio::time::timeout(Duration::from_secs(5), listener.accept())
                        .await
                        .unwrap()
                        .unwrap();
                let _ = read_test_request(&mut socket).await;
                let response = if status == 503 {
                    "HTTP/1.1 503 Busy\r\nContent-Length: 2\r\nRetry-After: 60\r\n\r\n{}"
                        .to_string()
                } else {
                    format!("HTTP/1.1 {status} Test\r\nContent-Length: 100000\r\n\r\n{{")
                };
                let _ = socket.write_all(response.as_bytes()).await;
                let _ = sent.send(());
                loop {
                    tokio::time::sleep(Duration::from_millis(10)).await;
                    if socket.write_all(b" ").await.is_err() {
                        break;
                    }
                }
            });
            resolved.deadline = tokio::time::Instant::now() + Duration::from_millis(300);
            let result = tokio::time::timeout(
                Duration::from_secs(2),
                dispatch_resolved_text(
                    resolved,
                    "Public system".into(),
                    "Public question".into(),
                    &CancellationToken::new(),
                ),
            )
            .await;
            let reached = tokio::time::timeout(Duration::from_secs(1), headers).await;
            server.abort();
            let _ = server.await;
            assert!(reached.is_ok(), "Provider must reach response handling");
            assert!(result.unwrap().unwrap_err().contains("deadline"));
        }
    }

    struct LifetimeFlag(std::sync::Arc<std::sync::atomic::AtomicBool>);
    impl Drop for LifetimeFlag {
        fn drop(&mut self) {
            self.0.store(false, std::sync::atomic::Ordering::SeqCst);
        }
    }

    #[tokio::test]
    async fn saved_answer_precancel_never_dispatches() {
        let token = CancellationToken::new();
        token.cancel();
        let dispatched = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false));
        let observed = dispatched.clone();
        let result = supervise(
            &token,
            tokio::time::Instant::now() + Duration::from_secs(1),
            Duration::from_millis(20),
            move |_| async move {
                observed.store(true, std::sync::atomic::Ordering::SeqCst);
                Ok(())
            },
        )
        .await;
        assert!(result.is_err());
        assert!(!dispatched.load(std::sync::atomic::Ordering::SeqCst));
    }

    #[tokio::test]
    async fn saved_answer_deadline_retains_owner_past_cleanup_allowance() {
        let owner = std::sync::Arc::new(std::sync::atomic::AtomicBool::new(true));
        let observed = owner.clone();
        let release = CancellationToken::new();
        let child_release = release.clone();
        let result = supervise(
            &CancellationToken::new(),
            tokio::time::Instant::now() + Duration::from_millis(20),
            Duration::from_millis(20),
            move |token| async move {
                let _owner = LifetimeFlag(observed);
                token.cancelled().await;
                child_release.cancelled().await;
                Ok(())
            },
        )
        .await;
        assert!(result.unwrap_err().contains("cleanup"));
        assert!(
            owner.load(std::sync::atomic::Ordering::SeqCst),
            "Timeout must not release native ownership"
        );
        release.cancel();
        tokio::time::timeout(Duration::from_secs(1), async {
            while owner.load(std::sync::atomic::Ordering::SeqCst) {
                tokio::task::yield_now().await;
            }
        })
        .await
        .unwrap();
    }

    #[tokio::test]
    async fn dropping_saved_answer_waiter_signals_owned_cleanup() {
        let entered = CancellationToken::new();
        let started = entered.clone();
        let cleaned = CancellationToken::new();
        let finished = cleaned.clone();
        let task = tokio::spawn(async move {
            supervise(
                &CancellationToken::new(),
                tokio::time::Instant::now() + Duration::from_secs(30),
                Duration::from_millis(20),
                move |token| async move {
                    started.cancel();
                    token.cancelled().await;
                    finished.cancel();
                    Ok(())
                },
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(1), entered.cancelled())
            .await
            .expect("The supervised operation must start before its caller can be dropped");
        task.abort();
        tokio::time::timeout(Duration::from_secs(1), cleaned.cancelled())
            .await
            .unwrap();
    }

    #[test]
    fn incomplete_outputs_are_never_reported_as_complete() {
        for (provider, response) in [
            (
                LLMProvider::OpenAICompatible,
                json!({"choices":[{"message":{"content":"A partial decision"},"finish_reason":"length"}]}),
            ),
            (
                LLMProvider::Claude,
                json!({"content":[{"text":"A partial decision"}],"stop_reason":"max_tokens"}),
            ),
            (
                LLMProvider::Ollama,
                json!({"message":{"content":"A partial decision"},"done_reason":"length"}),
            ),
        ] {
            assert!(parse_response(&provider, response)
                .unwrap_err()
                .contains("before finishing"));
        }
    }

    #[test]
    fn claude_keeps_every_text_block_without_exposing_thinking() {
        assert_eq!(
            parse_response(
                &LLMProvider::Claude,
                json!({
                    "content":[{"type":"thinking","thinking":"private reasoning"},
                        {"type":"text","text":"Decision: postpone."},
                        {"type":"text","text":"Owner: not specified."}],
                    "stop_reason":"end_turn"
                })
            )
            .unwrap(),
            "Decision: postpone.\nOwner: not specified."
        );
    }

    #[test]
    fn compatible_endpoints_may_omit_finish_reason_but_not_content() {
        assert_eq!(
            parse_response(
                &LLMProvider::CustomOpenAI,
                json!({
                    "choices":[{"message":{"content":"  Complete answer  "}}]
                })
            )
            .unwrap(),
            "Complete answer"
        );
        assert!(parse_response(
            &LLMProvider::CustomOpenAI,
            json!({
                "choices":[{"message":{"content":null},"finish_reason":"stop"}]
            })
        )
        .is_err());
    }

    #[tokio::test]
    async fn automatic_ollama_excerpts_reuse_the_approved_context_without_another_probe() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let client = Client::builder().no_proxy().build().unwrap();
        let revoked: crate::summary::request_config::DispatchCheck =
            std::sync::Arc::new(|| Err(crate::summary::automatic::REVIEW_REQUIRED.into()));
        for check in [None, Some(&revoked)] {
            let dispatch = SummaryDispatch {
                single_attempt: false,
                endpoint: None,
                ollama_context_tokens: Some(128),
                check,
                claude_code: None,
            };
            // The tiny frozen context rejects the request locally. A second model
            // probe would connect to the listener and wait for an HTTP response.
            let result = tokio::time::timeout(
                Duration::from_secs(2),
                generate_summary(
                    &client,
                    &LLMProvider::Ollama,
                    "synthetic",
                    "",
                    "prompt",
                    "question",
                    Some(&endpoint),
                    None,
                    false,
                    None,
                    None,
                    None,
                    None,
                    None,
                    Some(dispatch),
                ),
            )
            .await
            .unwrap()
            .unwrap_err();
            if check.is_some() {
                assert_eq!(result, crate::summary::automatic::REVIEW_REQUIRED);
            } else {
                assert!(result.contains("context is too small"), "{result}");
            }
            assert!(
                matches!(listener.accept(), Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
            );
        }
    }

    #[tokio::test]
    async fn cancellation_aborts_a_body_after_response_headers_arrive() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let (headers_tx, headers_rx) = tokio::sync::oneshot::channel();
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0u8; 4096];
            socket.read(&mut request).await.unwrap();
            socket.write_all(b"HTTP/1.1 200 OK\r\nContent-Length: 1024\r\nContent-Type: application/json\r\n\r\n{").await.unwrap();
            headers_tx.send(()).unwrap();
            std::future::pending::<()>().await;
        });
        let token = CancellationToken::new();
        let cancel = token.clone();
        let request = tokio::spawn(async move {
            generate_summary(
                &Client::new(),
                &LLMProvider::CustomOpenAI,
                "test",
                "",
                "system",
                "question",
                None,
                Some(&endpoint),
                false,
                None,
                None,
                None,
                None,
                Some(&token),
                None,
            )
            .await
        });
        tokio::time::timeout(Duration::from_secs(5), headers_rx)
            .await
            .unwrap()
            .unwrap();
        // Let reqwest consume the headers; the response body remains incomplete.
        tokio::time::sleep(Duration::from_millis(25)).await;
        cancel.cancel();
        let result = tokio::time::timeout(Duration::from_secs(2), request).await;
        server.abort();
        assert!(result.unwrap().unwrap().unwrap_err().contains("cancelled"));
    }
}
