use super::llm_client::{canonical_provider, fixed_summary_endpoint, LLMProvider};
use super::openai_provider::{
    config_from_custom_openai, config_from_openai_api_key, OpenAICompatibleProcessingProvider,
    OpenAICompatibleProviderConfig,
};
use crate::database::repositories::setting::SettingsRepository;
use serde::Serialize;
use sha2::{Digest, Sha256};
use sqlx::SqlitePool;
use std::sync::Arc;
use tauri::{AppHandle, Runtime};
use url::{Host, Url};

pub(crate) type DispatchCheck = Arc<dyn Fn() -> Result<(), String> + Send + Sync>;

#[derive(Clone)]
pub(crate) struct AuthorizedRequest {
    pub request: AutomaticRequest,
    pub check: DispatchCheck,
}

// The executable request owns all provider inputs, including its credential.
// It is deliberately neither serializable nor printable.
#[derive(Clone)]
pub(crate) struct AutomaticRequest {
    pub provider: LLMProvider,
    pub model: String,
    pub execution: Execution,
}

#[derive(Clone)]
pub(crate) enum Execution {
    BuiltIn,
    Ollama {
        base: Url,
        client: reqwest::Client,
    },
    Standard {
        endpoint: Url,
        api_key: String,
        client: reqwest::Client,
    },
    Compatible(OpenAICompatibleProcessingProvider),
    /// A sign-in provider bound to the account its runtime reported. The route
    /// re-reads the account before every request it sends.
    SignIn {
        route: SignInRoute,
        account: SignedInAccount,
    },
}

/// A sign-in provider route whose every transcript-carrying request first
/// re-reads the signed-in account and stops unless it matches `required`.
#[derive(Clone)]
pub(crate) enum SignInRoute {
    Codex(super::codex_provider::CodexProcessingProvider),
    ClaudeCode(super::claude_code_provider::ClaudeCodeProvider),
}

/// The account a sign-in provider's own runtime reports. `hash` is compared;
/// `label` is shown to the owner. Neither is ever written to the log.
#[derive(Clone, PartialEq, Eq)]
pub(crate) struct SignedInAccount {
    pub hash: String,
    pub label: String,
}

impl std::fmt::Debug for SignedInAccount {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("SignedInAccount(..)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub(crate) enum AccountState {
    Identified(SignedInAccount),
    SignedOut,
    /// The runtime answered but did not identify the account.
    Unreadable,
}

/// Hash of the identity fields a runtime reported, in a fixed order.
pub(crate) fn account_hash(parts: &[&str]) -> String {
    let encoded = serde_json::to_vec(parts).expect("serializable account identity");
    format!("{:x}", Sha256::digest(encoded))
}

/// Shared prefix of every account refusal for automatic notes.
pub(crate) const ACCOUNT_PAUSED: &str = "Automatic notes are paused: ";

pub(crate) fn account_changed(provider: &str) -> String {
    format!("{ACCOUNT_PAUSED}{provider} is now signed in to a different account than the one you approved. Review it in Settings.")
}

pub(crate) fn account_signed_out(provider: &str) -> String {
    format!("{ACCOUNT_PAUSED}{provider} is signed out. Sign in to the account you approved, then check it in Settings.")
}

pub(crate) fn account_unreadable(provider: &str) -> String {
    format!("{ACCOUNT_PAUSED}ClawScribe could not read which account {provider} is signed in to. Review it in Settings.")
}

pub(crate) const ANTIGRAVITY_UNAVAILABLE: &str = "Automatic notes are unavailable with Antigravity because its CLI does not report which Google account is signed in. Generate notes from the saved meeting.";
const SIGN_IN_NEEDS_REVIEW: &str =
    "Automatic notes with a sign-in provider need its account review in Settings.";

impl SignInRoute {
    fn name(&self) -> &'static str {
        match self {
            Self::Codex(_) => "Codex",
            Self::ClaudeCode(_) => "Claude Code",
        }
    }

    /// Reads the account from the provider's runtime. Sends no meeting content.
    pub(crate) async fn read_account(&self) -> AccountState {
        match self {
            Self::Codex(provider) => provider.signed_in_account().await,
            Self::ClaudeCode(provider) => provider.signed_in_account().await,
        }
    }

    /// The same route, refusing every request unless the runtime still reports `account`.
    fn bound_to(self, account: &SignedInAccount) -> Self {
        match self {
            Self::Codex(provider) => Self::Codex(provider.requiring_account(&account.hash)),
            Self::ClaudeCode(provider) => {
                Self::ClaudeCode(provider.requiring_account(&account.hash))
            }
        }
    }
}

/// Builds a sign-in route from the app's saved provider settings.
pub(crate) trait SignInSource: Sync {
    fn route(&self, provider: &LLMProvider) -> Result<SignInRoute, String>;
}

struct AppSignIn<'a, R: Runtime>(&'a AppHandle<R>);

impl<R: Runtime> SignInSource for AppSignIn<'_, R> {
    fn route(&self, provider: &LLMProvider) -> Result<SignInRoute, String> {
        use tauri::Manager;
        match provider {
            LLMProvider::Codex => {
                super::codex_provider::provider_from_app(self.0).map(SignInRoute::Codex)
            }
            LLMProvider::ClaudeCode => {
                let data = self
                    .0
                    .path()
                    .app_data_dir()
                    .map_err(|_| "App data directory unavailable")?;
                super::claude_code_provider::provider_from_data(&data).map(SignInRoute::ClaudeCode)
            }
            _ => Err(SIGN_IN_NEEDS_REVIEW.into()),
        }
    }
}

#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DestinationReview {
    pub provider: &'static str,
    pub model: String,
    pub endpoint: Option<String>,
    pub external: bool,
    pub unencrypted: bool,
    pub fingerprint: String,
    pub approved: bool,
    /// For a sign-in provider: the account its runtime reports now.
    pub account: Option<String>,
    /// For a sign-in provider: the account the owner approved, if any.
    pub approved_account: Option<String>,
    #[serde(skip)]
    pub(crate) account_hash: Option<String>,
}

pub(crate) fn canonical_endpoint(raw: &str) -> Result<Url, String> {
    let endpoint = Url::parse(raw.trim()).map_err(|_| "Enter a valid summary endpoint URL.")?;
    if !matches!(endpoint.scheme(), "http" | "https") || endpoint.host().is_none() {
        return Err("The summary endpoint must use HTTP or HTTPS.".into());
    }
    if !endpoint.username().is_empty()
        || endpoint.password().is_some()
        || endpoint.query().is_some()
        || endpoint.fragment().is_some()
    {
        return Err(
            "Remove credentials, query parameters, and fragments from the summary endpoint URL."
                .into(),
        );
    }
    Ok(endpoint)
}

pub(crate) fn is_loopback(endpoint: &Url) -> bool {
    match endpoint.host() {
        Some(Host::Domain("localhost")) => true,
        Some(Host::Ipv4(ip)) => ip.is_loopback(),
        Some(Host::Ipv6(ip)) => ip.is_loopback(),
        _ => false,
    }
}

pub(super) fn direct_client() -> reqwest::ClientBuilder {
    reqwest::Client::builder()
        .no_proxy()
        .redirect(reqwest::redirect::Policy::none())
}

pub(crate) fn direct_loopback_client(endpoint: &Url) -> Result<reqwest::ClientBuilder, String> {
    if !is_loopback(endpoint) {
        return Err("The summary endpoint is not local.".into());
    }
    let client = direct_client();
    if endpoint.host() != Some(Host::Domain("localhost")) {
        return Ok(client);
    }
    // Keep the local exception local even if the OS resolver is changed.
    use std::net::{Ipv4Addr, Ipv6Addr, SocketAddr};
    let port = endpoint
        .port_or_known_default()
        .ok_or("The summary endpoint has no port.")?;
    Ok(client.resolve_to_addrs(
        "localhost",
        &[
            SocketAddr::new(Ipv4Addr::LOCALHOST.into(), port),
            SocketAddr::new(Ipv6Addr::LOCALHOST.into(), port),
        ],
    ))
}

async fn credential(pool: &SqlitePool, provider: &'static str) -> Result<String, String> {
    SettingsRepository::get_api_key(pool, provider)
        .await
        .map_err(|_| "Could not read the summary provider credential")?
        .filter(|key| !key.trim().is_empty())
        .ok_or_else(|| "Set the summary provider credential in Settings.".into())
}

impl AutomaticRequest {
    /// Resolves the saved route. A sign-in provider is resolved only through
    /// [`Self::resolve_app`], which reads its account.
    #[cfg(test)]
    pub async fn resolve(pool: &SqlitePool) -> Result<Self, String> {
        Self::resolve_with(pool, None).await
    }

    /// Resolves the saved route and, for Codex or Claude Code, reads the
    /// account the runtime reports now. Signed out or unidentified: refused.
    pub async fn resolve_app<R: Runtime>(
        app: &AppHandle<R>,
        pool: &SqlitePool,
    ) -> Result<Self, String> {
        Self::resolve_with(pool, Some(&AppSignIn(app))).await
    }

    pub(crate) async fn resolve_with(
        pool: &SqlitePool,
        sign_in: Option<&dyn SignInSource>,
    ) -> Result<Self, String> {
        let settings = SettingsRepository::get_model_config(pool)
            .await
            .map_err(|_| "Could not read the summary model settings")?
            .ok_or("Choose a summary model in Settings.")?;
        let provider = LLMProvider::from_str(&settings.provider)
            .map_err(|_| "Automatic notes cannot identify this provider's destination.")?;
        let mut model = settings.model.trim().to_owned();
        let execution = match provider {
            LLMProvider::BuiltInAI => {
                model = super::summary_engine::models::get_model_by_name(&model)
                    .ok_or("Choose a Built-in AI summary model in Settings.")?
                    .name;
                Execution::BuiltIn
            }
            LLMProvider::Ollama => {
                let endpoint = settings
                    .ollama_endpoint
                    .as_deref()
                    .map(str::trim)
                    .filter(|url| !url.is_empty())
                    .unwrap_or("http://localhost:11434");
                let base = canonical_endpoint(endpoint)?;
                let client = if is_loopback(&base) {
                    direct_loopback_client(&base)?
                } else {
                    direct_client()
                };
                let client = client
                    .build()
                    .map_err(|_| "Could not initialize the Ollama connection")?;
                Execution::Ollama { base, client }
            }
            LLMProvider::OpenAI => Self::compatible(config_from_openai_api_key(
                Some(credential(pool, "openai").await?),
                model.clone(),
            ))?,
            LLMProvider::OpenAICompatible | LLMProvider::CustomOpenAI => {
                let configured = SettingsRepository::get_custom_openai_config(pool)
                    .await
                    .map_err(|_| "Could not read the compatible summary provider settings")?;
                let config = match configured {
                    Some(mut config) => {
                        config.endpoint = canonical_endpoint(&config.endpoint)?.into();
                        config_from_custom_openai(config)
                    }
                    None if provider == LLMProvider::OpenAICompatible => {
                        config_from_openai_api_key(
                            Some(credential(pool, "openai").await?),
                            model.clone(),
                        )
                    }
                    None => return Err("Set the compatible summary endpoint in Settings.".into()),
                };
                Self::compatible(config)?
            }
            LLMProvider::Claude | LLMProvider::Groq | LLMProvider::OpenRouter => {
                let endpoint = canonical_endpoint(
                    fixed_summary_endpoint(&provider)
                        .ok_or("Automatic notes cannot identify this provider's destination.")?,
                )?;
                let api_key = credential(pool, canonical_provider(&provider)).await?;
                let client = direct_client()
                    .build()
                    .map_err(|_| "Could not initialize the summary provider connection")?;
                Execution::Standard {
                    endpoint,
                    api_key,
                    client,
                }
            }
            LLMProvider::Codex | LLMProvider::ClaudeCode => {
                let route = sign_in.ok_or(SIGN_IN_NEEDS_REVIEW)?.route(&provider)?;
                match &route {
                    SignInRoute::Codex(codex) => model = codex.config.model.trim().to_owned(),
                    SignInRoute::ClaudeCode(_) => {
                        model = super::claude_code_provider::normalize_model(&model)?.to_owned()
                    }
                }
                let account = match route.read_account().await {
                    AccountState::Identified(account) => account,
                    AccountState::SignedOut => return Err(account_signed_out(route.name())),
                    AccountState::Unreadable => return Err(account_unreadable(route.name())),
                };
                Execution::SignIn {
                    route: route.bound_to(&account),
                    account,
                }
            }
            // The CLI's usage check confirms sign-in but names no account.
            LLMProvider::Antigravity => return Err(ANTIGRAVITY_UNAVAILABLE.into()),
        };
        if let Execution::Compatible(compatible) = &execution {
            model = compatible.text_settings().0.to_owned();
        }
        if model.is_empty() {
            return Err("Choose a summary model in Settings.".into());
        }
        Ok(Self {
            provider,
            model,
            execution,
        })
    }

    fn compatible(config: OpenAICompatibleProviderConfig) -> Result<Execution, String> {
        let endpoint = canonical_endpoint(&config.base_url)?;
        crate::openai::secret_destination::validate_secret_destination(
            endpoint.as_str(),
            config.allow_unencrypted,
        )?;
        OpenAICompatibleProcessingProvider::new_direct(config).map(Execution::Compatible)
    }

    /// The account a sign-in route was resolved for.
    pub(crate) fn account(&self) -> Option<&SignedInAccount> {
        match &self.execution {
            Execution::SignIn { account, .. } => Some(account),
            _ => None,
        }
    }

    /// Whether this route stays on this PC: the built-in model, or Ollama or
    /// a custom endpoint at a loopback address. Only such a route may serve
    /// a meeting kept on this PC.
    pub(crate) fn stays_on_this_pc(&self) -> bool {
        match &self.execution {
            Execution::BuiltIn => true,
            Execution::Ollama { base, .. } => is_loopback(base),
            Execution::Compatible(provider) => {
                self.provider == LLMProvider::CustomOpenAI
                    && canonical_endpoint(&provider.destination().0)
                        .is_ok_and(|endpoint| is_loopback(&endpoint))
            }
            Execution::Standard { .. } | Execution::SignIn { .. } => false,
        }
    }

    pub fn review(&self) -> DestinationReview {
        let (endpoint, external, policy, organization, project) = match &self.execution {
            Execution::BuiltIn => (None, false, "builtin", None, None),
            Execution::Ollama { base, .. } => (
                Some(base.clone()),
                !is_loopback(base),
                "direct-ollama",
                None,
                None,
            ),
            Execution::Standard { endpoint, .. } => {
                (Some(endpoint.clone()), true, "direct-https", None, None)
            }
            Execution::Compatible(provider) => {
                let (url, allow_unencrypted, organization, project) = provider.destination();
                let policy = if allow_unencrypted {
                    "direct-lan-http"
                } else {
                    "direct-secure"
                };
                (
                    Some(Url::parse(&url).expect("validated compatible endpoint")),
                    true,
                    policy,
                    organization,
                    project,
                )
            }
            Execution::SignIn { route, .. } => (
                None,
                true,
                match route {
                    SignInRoute::Codex(_) => "codex-app-server",
                    SignInRoute::ClaudeCode(_) => "claude-code-cli",
                },
                None,
                None,
            ),
        };
        let provider = canonical_provider(&self.provider);
        let account = self.account();
        // A broader outbound payload requires a new approval for the same route.
        // Keep existing local imports and interrupted local jobs eligible.
        let version = if external {
            "automatic-summary-v3"
        } else {
            "automatic-summary-v2"
        };
        let identity = serde_json::to_vec(&(
            version,
            provider,
            &self.model,
            endpoint
                .as_ref()
                .map(|url| url.as_str().trim_end_matches('/')),
            policy,
            organization,
            project,
        ))
        .expect("serializable request identity");
        // A dialog opened before a custom profile/program change cannot approve
        // the new route even if it reports the same account. Only the digest
        // leaves this function. Preserve existing default-route approvals.
        let identity = if let Execution::SignIn { route, account } = &self.execution {
            let custom = match route {
                SignInRoute::Codex(provider) => provider.custom_home_key(),
                SignInRoute::ClaudeCode(provider) => provider.program_key().map(str::to_owned),
            };
            let mut parts = vec![
                serde_json::from_slice::<serde_json::Value>(&identity)
                    .expect("request identity is JSON"),
                serde_json::Value::String(account.hash.clone()),
            ];
            if let Some(path) = custom {
                parts.push(serde_json::Value::String(path));
            }
            serde_json::to_vec(&parts).expect("serializable request identity")
        } else {
            identity
        };
        DestinationReview {
            provider,
            model: self.model.clone(),
            endpoint: endpoint
                .as_ref()
                .map(|url| url.as_str().trim_end_matches('/').to_owned()),
            external,
            unencrypted: endpoint.as_ref().is_some_and(|url| url.scheme() == "http"),
            fingerprint: format!("{:x}", Sha256::digest(identity)),
            approved: false,
            account: account.map(|account| account.label.clone()),
            approved_account: None,
            account_hash: account.map(|account| account.hash.clone()),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn retired_summary_provider_is_unset_in_settings_and_automatic_notes() {
        let pool = SqlitePool::connect("sqlite::memory:").await.unwrap();
        sqlx::migrate!("./migrations").run(&pool).await.unwrap();
        for provider in ["openclaw", "OpenClaw-Managed"] {
            SettingsRepository::save_model_config(&pool, provider, "legacy", "large-v3", None)
                .await
                .unwrap();
            let settings =
                crate::api::api::model_config_view(&crate::credentials::platform_store(), &pool)
                    .await
                    .unwrap();
            assert!(settings.is_none());
            assert_eq!(
                AutomaticRequest::resolve(&pool).await.err().as_deref(),
                Some("Choose a summary model in Settings.")
            );
        }
        SettingsRepository::save_model_config(&pool, "ollama", "new-model", "large-v3", None)
            .await
            .unwrap();
        assert_eq!(
            AutomaticRequest::resolve(&pool).await.unwrap().provider,
            LLMProvider::Ollama
        );
    }

    fn ollama(url: &str) -> DestinationReview {
        AutomaticRequest {
            provider: LLMProvider::Ollama,
            model: "synthetic-model".into(),
            execution: Execution::Ollama {
                base: canonical_endpoint(url).unwrap(),
                client: direct_client().build().unwrap(),
            },
        }
        .review()
    }

    #[test]
    fn only_loopback_ollama_is_local_and_the_entire_route_is_bound_to_consent() {
        assert!(!ollama("http://LOCALHOST:11434").external);
        assert!(!ollama("http://127.2.3.4:11434").external);
        assert!(!ollama("http://[::1]:11434").external);
        assert!(ollama("http://localhost.example.com:11434").external);
        assert!(ollama("http://localhost.:11434").external);
        let first = ollama("https://models.example.com/path");
        assert_eq!(
            first.fingerprint,
            ollama("https://MODELS.example.com:443/path/").fingerprint
        );
        assert_ne!(
            first.fingerprint,
            ollama("https://models.example.com/Path").fingerprint
        );
        assert_ne!(
            first.fingerprint,
            ollama("https://models.example.org/path").fingerprint
        );
        assert_eq!(
            first.endpoint.as_deref(),
            Some("https://models.example.com/path")
        );
    }

    fn compatible(provider: LLMProvider, url: &str) -> AutomaticRequest {
        let config = serde_json::from_value(serde_json::json!({
            "baseUrl": url,
            "model": "synthetic-model",
        }))
        .unwrap();
        AutomaticRequest {
            provider,
            model: "synthetic-model".into(),
            execution: AutomaticRequest::compatible(config).unwrap(),
        }
    }

    #[test]
    fn only_a_custom_endpoint_on_this_pc_may_serve_a_kept_meeting() {
        let custom = |url| compatible(LLMProvider::CustomOpenAI, url).stays_on_this_pc();
        assert!(custom("http://localhost:8080/v1"));
        assert!(custom("http://127.0.0.1:8080/v1"));
        assert!(!custom("https://gateway.example.com/v1"));
        assert!(!custom("https://localhost.example.com/v1"));
        // Only the custom endpoint is a route the owner can point at this PC.
        assert!(!compatible(LLMProvider::OpenAI, "http://localhost:8080/v1").stays_on_this_pc());
        let ollama = |url: &str| AutomaticRequest {
            provider: LLMProvider::Ollama,
            model: "synthetic-model".into(),
            execution: Execution::Ollama {
                base: canonical_endpoint(url).unwrap(),
                client: direct_client().build().unwrap(),
            },
        };
        assert!(ollama("http://localhost:11434").stays_on_this_pc());
        assert!(!ollama("https://models.example.com").stays_on_this_pc());
    }

    #[test]
    fn automatic_urls_refuse_credentials_queries_and_fragments() {
        for url in [
            "https://user@models.example.com",
            "https://models.example.com?token=example",
            "http://localhost/#route",
        ] {
            assert!(canonical_endpoint(url).is_err());
        }
    }
}
