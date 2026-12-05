use futures_util::StreamExt;
use once_cell::sync::Lazy;
use reqwest::{Client, Response};
use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::process::Command;
use std::sync::{LazyLock, Mutex};
use tauri::{command, AppHandle, Emitter, Runtime};
use tokio::time::{sleep, timeout, Duration};

const DEFAULT_OLLAMA_ENDPOINT: &str = "http://localhost:11434";

static DOWNLOADING_MODELS: Lazy<Mutex<HashSet<String>>> = Lazy::new(|| Mutex::new(HashSet::new()));

static OLLAMA_CLIENT: LazyLock<Client> = LazyLock::new(|| {
    Client::builder()
        .build()
        .expect("Ollama HTTP client configuration")
});

static OLLAMA_PULL_CLIENT: LazyLock<Client> = LazyLock::new(|| {
    Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .build()
        .expect("Ollama pull HTTP client configuration")
});

pub(crate) fn normalize_endpoint(endpoint: Option<&str>) -> String {
    endpoint
        .map(|url| url.trim().trim_end_matches('/'))
        .filter(|url| !url.is_empty())
        .unwrap_or(DEFAULT_OLLAMA_ENDPOINT)
        .to_owned()
}

struct ModelDownload<'a>(&'a str);

impl<'a> ModelDownload<'a> {
    fn acquire(model_name: &'a str) -> Result<Self, String> {
        let mut downloading = DOWNLOADING_MODELS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if !downloading.insert(model_name.to_owned()) {
            return Err(format!("Model {model_name} is already being downloaded"));
        }
        Ok(Self(model_name))
    }
}

impl Drop for ModelDownload<'_> {
    fn drop(&mut self) {
        // No lock is held while downloading. Dropping a cancelled future
        // releases the entry just like a normal return.
        DOWNLOADING_MODELS
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .remove(self.0);
    }
}

// Error categorization for better error handling and user feedback
#[derive(Debug)]
pub enum OllamaError {
    Timeout,
    NetworkError(String),
    InvalidEndpoint(String),
    ServerError(String),
    NoModelsFound,
    ParseError(String),
}

impl std::fmt::Display for OllamaError {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        match self {
            OllamaError::Timeout => write!(f, "Request timed out after 5 seconds. Please check if the Ollama server is running."),
            OllamaError::NetworkError(msg) => write!(f, "Network error: {}. Please check your connection and endpoint URL.", msg),
            OllamaError::InvalidEndpoint(msg) => write!(f, "Invalid endpoint: {}. Please check the URL format.", msg),
            OllamaError::ServerError(msg) => write!(f, "Ollama server error: {}", msg),
            OllamaError::NoModelsFound => write!(f, "No models found on the Ollama server. Please pull models using 'ollama pull <model>'."),
            OllamaError::ParseError(msg) => write!(f, "Failed to parse server response: {}", msg),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct OllamaModel {
    pub name: String,
    pub id: String,
    pub size: String,
    pub modified: String,
}

#[derive(Debug, Serialize, Deserialize)]
struct OllamaApiResponse {
    models: Vec<OllamaApiModel>,
}

#[derive(Debug, Serialize, Deserialize)]
struct OllamaApiModel {
    name: String,
    model: String,
    modified_at: String,
    size: i64,
}

// Helper function to check if endpoint is localhost
fn is_localhost_endpoint(endpoint: Option<&str>) -> bool {
    match endpoint.map(str::trim).filter(|url| !url.is_empty()) {
        None => true,
        Some(endpoint) => url::Url::parse(endpoint)
            .is_ok_and(|url| matches!(url.host_str(), Some("localhost" | "127.0.0.1" | "[::1]"))),
    }
}

// Helper function to validate endpoint URL format
fn validate_endpoint_url(url: &str) -> Result<(), OllamaError> {
    let url = url.trim();
    if url.is_empty() {
        return Ok(()); // Empty is valid (uses default)
    }

    // Check if URL starts with http:// or https://
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(OllamaError::InvalidEndpoint(
            "URL must start with http:// or https://".to_string(),
        ));
    }

    url::Url::parse(url)
        .map(|_| ())
        .map_err(|_| OllamaError::InvalidEndpoint("URL must include a valid host".to_owned()))
}

#[command]
pub async fn get_ollama_models(endpoint: Option<String>) -> Result<Vec<OllamaModel>, String> {
    // Validate endpoint format if provided
    if let Some(ref ep) = endpoint {
        if let Err(e) = validate_endpoint_url(ep) {
            return Err(e.to_string());
        }
    }

    // Add timeout wrapper (5 seconds max)
    match timeout(
        Duration::from_secs(5),
        get_models_via_http_with_retry(endpoint.as_deref()),
    )
    .await
    {
        Ok(Ok(models)) => {
            if models.is_empty() {
                Err(OllamaError::NoModelsFound.to_string())
            } else {
                Ok(models)
            }
        }
        Ok(Err(http_err)) => {
            // Only fallback to CLI if endpoint is localhost/empty
            if is_localhost_endpoint(endpoint.as_deref()) {
                tokio::task::spawn_blocking(get_models_via_cli)
                    .await
                    .unwrap_or_else(|_| Err("The Ollama CLI task stopped unexpectedly.".into()))
                    .map_err(|cli_err| format!("{http_err}\n\nAlso tried CLI: {cli_err}"))
            } else {
                Err(http_err)
            }
        }
        Err(_) => Err(OllamaError::Timeout.to_string()),
    }
}

// HTTP request with retry logic and exponential backoff
async fn get_models_via_http_with_retry(
    endpoint: Option<&str>,
) -> Result<Vec<OllamaModel>, String> {
    const MAX_RETRIES: u32 = 2;
    const INITIAL_BACKOFF_MS: u64 = 300;

    let mut last_error = String::new();

    for attempt in 0..=MAX_RETRIES {
        match get_models_via_http_async(endpoint).await {
            Ok(models) => return Ok(models),
            Err(e) => {
                last_error = e.clone();

                // Don't retry on certain errors
                if e.contains("Invalid endpoint") || e.contains("404") {
                    return Err(e);
                }

                // If not the last attempt, wait with exponential backoff
                if attempt < MAX_RETRIES {
                    let backoff_duration = INITIAL_BACKOFF_MS * 2_u64.pow(attempt);
                    sleep(Duration::from_millis(backoff_duration)).await;
                }
            }
        }
    }

    Err(format!(
        "Failed after {} retries: {}",
        MAX_RETRIES, last_error
    ))
}

async fn get_models_via_http_async(endpoint: Option<&str>) -> Result<Vec<OllamaModel>, String> {
    let base_url = normalize_endpoint(endpoint);
    let url = format!("{base_url}/api/tags");

    let response = OLLAMA_CLIENT
        .get(&url)
        .timeout(Duration::from_secs(3)) // Per-request timeout
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                OllamaError::NetworkError("Connection timed out".to_string()).to_string()
            } else if e.is_connect() {
                OllamaError::NetworkError(format!(
                    "Cannot connect to {}. Please check if the server is running.",
                    base_url
                ))
                .to_string()
            } else {
                OllamaError::NetworkError(e.to_string()).to_string()
            }
        })?;

    if !response.status().is_success() {
        return Err(OllamaError::ServerError(format!(
            "HTTP {}: Server returned an error",
            response.status()
        ))
        .to_string());
    }

    let api_response: OllamaApiResponse = response
        .json()
        .await
        .map_err(|e| OllamaError::ParseError(e.to_string()).to_string())?;

    Ok(api_response
        .models
        .into_iter()
        .map(|m| OllamaModel {
            name: m.name,
            id: m.model,
            size: format_size(m.size),
            modified: m.modified_at,
        })
        .collect())
}

fn get_models_via_cli() -> Result<Vec<OllamaModel>, String> {
    let output = Command::new("ollama").arg("list").output().map_err(|e| {
        OllamaError::NetworkError(format!("Ollama CLI not found or not in PATH: {}", e)).to_string()
    })?;

    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(OllamaError::ServerError(format!("Ollama CLI error: {}", stderr)).to_string());
    }

    let output_str = String::from_utf8_lossy(&output.stdout);
    let mut models = Vec::new();

    // Skip the header line
    for line in output_str.lines().skip(1) {
        let parts: Vec<&str> = line.split_whitespace().collect();
        if parts.len() >= 4 {
            models.push(OllamaModel {
                name: parts[0].to_string(),
                id: parts[1].to_string(),
                size: format!("{} {}", parts[2], parts[3]),
                modified: parts[4..].join(" "),
            });
        }
    }

    if models.is_empty() {
        return Err(OllamaError::NoModelsFound.to_string());
    }

    Ok(models)
}

fn format_size(size: i64) -> String {
    if size < 1024 {
        format!("{} B", size)
    } else if size < 1024 * 1024 {
        format!("{:.1} KB", size as f64 / 1024.0)
    } else if size < 1024 * 1024 * 1024 {
        format!("{:.1} MB", size as f64 / (1024.0 * 1024.0))
    } else {
        format!("{:.1} GB", size as f64 / (1024.0 * 1024.0 * 1024.0))
    }
}

#[derive(Debug, Serialize, Deserialize)]
pub struct DownloadProgress {
    pub status: String,
    pub completed: u64,
    pub total: u64,
}

#[command]
pub async fn pull_ollama_model<R: Runtime>(
    app_handle: AppHandle<R>,
    model_name: String,
    endpoint: Option<String>,
) -> Result<(), String> {
    pull_model(&model_name, endpoint.as_deref(), |event, payload| {
        let _ = app_handle.emit(event, payload);
    })
    .await
}

async fn pull_model(
    model_name: &str,
    endpoint: Option<&str>,
    emit: impl Fn(&str, serde_json::Value),
) -> Result<(), String> {
    // Validate what the user entered: normalising first would turn "///" into
    // the default endpoint or an empty base URL.
    validate_endpoint_url(endpoint.unwrap_or_default()).map_err(|error| error.to_string())?;
    let base_url = normalize_endpoint(endpoint);
    let _download = ModelDownload::acquire(model_name)?;

    let result = download_model(model_name, &base_url, |progress| {
        emit(
            "ollama-model-download-progress",
            serde_json::json!({ "modelName": model_name, "progress": progress }),
        );
    })
    .await;
    match &result {
        Ok(()) => {
            emit(
                "ollama-model-download-complete",
                serde_json::json!({ "modelName": model_name }),
            );
            log::info!("Ollama model {model_name} downloaded successfully");
        }
        Err(error) => emit(
            "ollama-model-download-error",
            serde_json::json!({ "modelName": model_name, "error": error }),
        ),
    }
    result
}

async fn pull_error_detail(mut response: Response) -> Option<String> {
    const MAX_BODY_BYTES: usize = 8 * 1024;
    const MAX_MESSAGE_CHARS: usize = 240;

    if response
        .content_length()
        .is_some_and(|length| length > MAX_BODY_BYTES as u64)
    {
        return None;
    }
    let mut body = Vec::new();
    while let Some(chunk) = response.chunk().await.ok()? {
        if body.len().saturating_add(chunk.len()) > MAX_BODY_BYTES {
            return None;
        }
        body.extend_from_slice(&chunk);
    }

    #[derive(Deserialize)]
    struct PullError {
        error: String,
    }
    let error: PullError = serde_json::from_slice(&body).ok()?;
    let normalized = error.error.split_whitespace().collect::<Vec<_>>().join(" ");
    let mut chars = normalized.chars();
    let mut detail: String = chars.by_ref().take(MAX_MESSAGE_CHARS).collect();
    if chars.next().is_some() {
        detail.pop();
        detail.push('…');
    }
    (!detail.is_empty()).then_some(detail)
}

async fn download_model(
    model_name: &str,
    base_url: &str,
    report_progress: impl Fn(u8),
) -> Result<(), String> {
    let url = format!("{}/api/pull", base_url.trim_end_matches('/'));

    let payload = serde_json::json!({
        "name": model_name,
        "stream": true
    });

    let response = OLLAMA_PULL_CLIENT
        .post(&url)
        .json(&payload)
        .timeout(Duration::from_secs(600)) // 10 minutes timeout for pulling
        .send()
        .await
        .map_err(|e| {
            if e.is_timeout() {
                format!("Download timed out. The model may be large, please try using the Ollama CLI: ollama pull {}", model_name)
            } else if e.is_connect() {
                "Cannot connect to the Ollama server. Check if it is running.".to_owned()
            } else {
                format!("Failed to download model: {}", e.without_url())
            }
        })?;

    if !response.status().is_success() {
        let status = response.status();
        let detail = timeout(Duration::from_secs(3), pull_error_detail(response))
            .await
            .ok()
            .flatten();
        return Err(match detail {
            Some(detail) => format!("Failed to pull model (HTTP {status}). {detail}"),
            None => format!("Failed to pull model (HTTP {status})."),
        });
    }

    // Process the streaming response (NDJSON). Lines are split on raw bytes so
    // a multi-byte character spanning two chunks is never decoded in halves.
    const MAX_LINE_BYTES: usize = 1024 * 1024;
    let mut stream = response.bytes_stream();
    let mut buffer: Vec<u8> = Vec::new();
    let mut last_progress = 0u8;

    loop {
        let chunk = stream
            .next()
            .await
            .transpose()
            .map_err(|error| format!("Failed to read stream: {}", error.without_url()))?;
        let finished = chunk.is_none();
        match chunk {
            Some(chunk) => buffer.extend_from_slice(&chunk),
            // The last event may arrive without a trailing newline.
            None => buffer.push(b'\n'),
        }

        let mut consumed = 0;
        while let Some(offset) = buffer[consumed..].iter().position(|byte| *byte == b'\n') {
            let progress = parse_pull_line(&buffer[consumed..consumed + offset])?;
            consumed += offset + 1;
            // Ollama reports per-layer progress, which can restart at zero.
            if let Some(progress) = progress.filter(|progress| *progress > last_progress) {
                log::info!("Ollama download progress for {}: {}%", model_name, progress);
                report_progress(progress);
                last_progress = progress;
            }
        }
        buffer.drain(..consumed);

        if finished {
            return Ok(());
        }
        if buffer.len() > MAX_LINE_BYTES {
            return Err("Ollama sent an oversized progress line.".to_owned());
        }
    }
}

/// One NDJSON pull event: `Err` for a reported failure, otherwise the layer
/// progress in percent when the event carries one. Unparseable lines are skipped.
fn parse_pull_line(line: &[u8]) -> Result<Option<u8>, String> {
    let Ok(json) = serde_json::from_slice::<serde_json::Value>(line) else {
        return Ok(None);
    };
    if let Some(error) = json.get("error").and_then(|v| v.as_str()) {
        return Err(format!("Ollama error: {error}"));
    }
    let (Some(completed), Some(total)) = (
        json.get("completed").and_then(|v| v.as_u64()),
        json.get("total").and_then(|v| v.as_u64()),
    ) else {
        return Ok(None);
    };
    if total == 0 {
        return Ok(None);
    }
    Ok(Some(
        (u128::from(completed.min(total)) * 100 / u128::from(total)) as u8,
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    use tokio::net::{TcpListener, TcpSocket};

    #[test]
    fn cli_fallback_accepts_only_loopback_hosts() {
        for endpoint in [
            None,
            Some(""),
            Some("http://localhost:11434"),
            Some("https://LOCALHOST:11434"),
            Some("http://127.0.0.1:11434"),
            Some("http://[::1]:11434"),
        ] {
            assert!(is_localhost_endpoint(endpoint), "{endpoint:?}");
        }
        for endpoint in [
            "http://localhost.example.com",
            "https://example.com/127.0.0.1?host=localhost",
            "https://localhost@example.com",
            "http://[2001:db8::1]:11434",
            "not a localhost URL",
        ] {
            assert!(!is_localhost_endpoint(Some(endpoint)), "{endpoint}");
        }
    }

    async fn serve_pull_response(response: String) -> (String, tokio::task::JoinHandle<()>) {
        serve_pull_bytes(response.into_bytes()).await
    }

    async fn serve_pull_bytes(response: Vec<u8>) -> (String, tokio::task::JoinHandle<()>) {
        let listener = TcpListener::bind("127.0.0.1:0").await.unwrap();
        let endpoint = format!("http://{}", listener.local_addr().unwrap());
        let server = tokio::spawn(async move {
            let (mut socket, _) = listener.accept().await.unwrap();
            let mut request = [0; 4096];
            socket.read(&mut request).await.unwrap();
            socket.write_all(&response).await.unwrap();
        });
        (endpoint, server)
    }

    fn http_response(status: &str, body: &str) -> String {
        format!(
            "HTTP/1.1 {status}\r\nConnection: close\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
    }

    #[tokio::test]
    async fn pull_can_retry_after_connection_failure() {
        let socket = TcpSocket::new_v4().unwrap();
        socket.bind("127.0.0.1:0".parse().unwrap()).unwrap();
        let endpoint = format!("http://{}", socket.local_addr().unwrap());

        for _ in 0..2 {
            let error = pull_model("test-retry", Some(&endpoint), |_, _| {})
                .await
                .unwrap_err();
            assert!(error.contains("Cannot connect"), "{error}");
        }
    }

    #[tokio::test]
    async fn pull_rejects_invalid_endpoints() {
        for endpoint in ["file:///ollama", "http://"] {
            let error = pull_model("test-endpoint", Some(endpoint), |_, _| {})
                .await
                .unwrap_err();
            assert!(error.starts_with("Invalid endpoint"), "{error}");
        }
    }

    #[tokio::test]
    async fn pull_does_not_follow_redirects() {
        let (target, target_server) = serve_pull_response(http_response("200 OK", "")).await;
        let (endpoint, server) = serve_pull_response(format!(
            "HTTP/1.1 307 Temporary Redirect\r\nConnection: close\r\nContent-Length: 0\r\nLocation: {target}/api/pull\r\n\r\n"
        ))
        .await;
        let result = pull_model("test-redirect", Some(&endpoint), |_, _| {}).await;
        server.await.unwrap();
        target_server.abort();
        assert!(result.unwrap_err().contains("HTTP 307"));
    }

    #[tokio::test]
    async fn pull_surfaces_a_truncated_json_error_in_the_toast_event() {
        let cause = "pull model manifest: file does not exist";
        let body = serde_json::json!({ "error": format!("{cause} {}", "ö".repeat(300)) });
        let (endpoint, server) = serve_pull_response(http_response(
            "500 Internal Server Error",
            &body.to_string(),
        ))
        .await;
        let toast = RefCell::new(None);
        let error = pull_model("test-http-error", Some(&endpoint), |event, payload| {
            if event == "ollama-model-download-error" {
                toast.replace(payload["error"].as_str().map(str::to_owned));
            }
        })
        .await
        .unwrap_err();
        server.await.unwrap();
        assert!(error.contains(cause), "{error}");
        assert!(error.ends_with('…'));
        assert!(error.chars().count() < 300);
        assert_eq!(toast.into_inner().as_deref(), Some(error.as_str()));
    }

    #[tokio::test]
    async fn pull_falls_back_to_http_status_when_the_error_body_is_oversized() {
        let body = serde_json::json!({ "error": "x".repeat(9000) }).to_string();
        let response = format!(
            "HTTP/1.1 500 Internal Server Error\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n{:x}\r\n{body}\r\n0\r\n\r\n",
            body.len(),
        );
        let (endpoint, server) = serve_pull_response(response).await;
        let error = pull_model("test-large-http-error", Some(&endpoint), |_, _| {})
            .await
            .unwrap_err();
        server.await.unwrap();
        assert_eq!(
            error,
            "Failed to pull model (HTTP 500 Internal Server Error)."
        );
    }

    #[tokio::test]
    async fn pull_progress_stays_monotonic_when_a_new_layer_starts() {
        let body = concat!(
            "{\"completed\":60,\"total\":100}\n",
            "{\"completed\":5,\"total\":100}\n",
            "{\"completed\":75,\"total\":100}\n",
            "{\"completed\":100,\"total\":100}\n",
            "{\"status\":\"success\"}\n",
        );
        let (endpoint, server) = serve_pull_response(http_response("200 OK", body)).await;

        let progress = RefCell::new(Vec::new());
        pull_model("test-progress", Some(&endpoint), |event, payload| {
            if event == "ollama-model-download-progress" {
                progress
                    .borrow_mut()
                    .push(payload["progress"].as_u64().unwrap());
            }
        })
        .await
        .unwrap();
        server.await.unwrap();
        assert_eq!(progress.into_inner(), [60, 75, 100]);
    }

    #[tokio::test]
    async fn pull_reports_a_final_error_line_without_trailing_newline() {
        let body = "{\"completed\":50,\"total\":100}\n{\"error\":\"pull failed: disk full\"}";
        let (endpoint, server) = serve_pull_response(http_response("200 OK", body)).await;
        let events = RefCell::new(Vec::new());
        let error = pull_model("test-eof-error", Some(&endpoint), |event, _| {
            events.borrow_mut().push(event.to_owned());
        })
        .await
        .unwrap_err();
        server.await.unwrap();
        assert_eq!(error, "Ollama error: pull failed: disk full");
        assert!(!events
            .into_inner()
            .iter()
            .any(|event| event == "ollama-model-download-complete"));
    }

    #[tokio::test]
    async fn pull_keeps_multibyte_text_split_across_chunks() {
        let line = "{\"error\":\"Datenträger voll\"}\n".as_bytes();
        let split = line.iter().position(|byte| *byte >= 0x80).unwrap() + 1;
        let mut response =
            b"HTTP/1.1 200 OK\r\nConnection: close\r\nTransfer-Encoding: chunked\r\n\r\n".to_vec();
        for part in [&line[..split], &line[split..]] {
            response.extend_from_slice(format!("{:x}\r\n", part.len()).as_bytes());
            response.extend_from_slice(part);
            response.extend_from_slice(b"\r\n");
        }
        response.extend_from_slice(b"0\r\n\r\n");
        let (endpoint, server) = serve_pull_bytes(response).await;
        let error = pull_model("test-split-utf8", Some(&endpoint), |_, _| {})
            .await
            .unwrap_err();
        server.await.unwrap();
        assert_eq!(error, "Ollama error: Datenträger voll");
    }

    #[test]
    fn endpoints_are_normalized_before_use() {
        assert_eq!(normalize_endpoint(None), DEFAULT_OLLAMA_ENDPOINT);
        assert_eq!(normalize_endpoint(Some("  ")), DEFAULT_OLLAMA_ENDPOINT);
        assert_eq!(
            normalize_endpoint(Some(" http://gateway.local:11434// ")),
            "http://gateway.local:11434"
        );
        assert_eq!(normalize_endpoint(Some(" /// ")), DEFAULT_OLLAMA_ENDPOINT);
    }

    #[tokio::test]
    async fn pull_rejects_an_endpoint_without_a_scheme_before_any_request() {
        for endpoint in ["///", "gateway.local:11434"] {
            let error = pull_model("fixture-model", Some(endpoint), |_, _| {
                panic!("no download event for a rejected endpoint")
            })
            .await
            .unwrap_err();
            assert!(error.contains("http://"), "unexpected error: {error}");
        }
    }
}
