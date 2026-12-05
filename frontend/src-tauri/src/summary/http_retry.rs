//! Bounded, cancellable retries shared by summary HTTP providers.
use rand::Rng;
use reqwest::{header::HeaderMap, RequestBuilder};
use serde_json::Value;
use std::{collections::HashSet, future::Future, sync::LazyLock, time::Duration};
use tokio_util::sync::CancellationToken;

const ECHO_WINDOW_CHARS: usize = 24;

static BEARER_TOKEN_REGEX: LazyLock<regex::Regex> = LazyLock::new(|| {
    regex::Regex::new(r#"(?i)\bBearer\s+[^\s,;"'<>]+"#).expect("valid Bearer token regex")
});

fn char_windows(text: &str, width: usize) -> impl Iterator<Item = &str> {
    let mut starts = text.char_indices();
    let mut ends = text.char_indices();
    let mut next_end = width.checked_sub(1).and_then(|skip| ends.nth(skip));
    std::iter::from_fn(move || {
        let (end_idx, end_ch) = next_end?;
        let (start_idx, _) = starts.next()?;
        next_end = ends.next();
        Some(&text[start_idx..end_idx + end_ch.len_utf8()])
    })
}

fn contains_prompt_echo(message: &str, prompts: &[&str]) -> bool {
    if message.is_empty() || prompts.is_empty() {
        return false;
    }
    let mut message_windows: Option<HashSet<&str>> = None;
    for prompt in prompts {
        if prompt.is_empty() {
            continue;
        }
        let mut prompt_windows = char_windows(prompt, ECHO_WINDOW_CHARS).peekable();
        if prompt_windows.peek().is_none() {
            if message.contains(*prompt) {
                return true;
            }
            continue;
        }
        let windows = message_windows
            .get_or_insert_with(|| char_windows(message, ECHO_WINDOW_CHARS).collect());
        if windows.is_empty() {
            continue;
        }
        if prompt_windows.any(|window| windows.contains(window)) {
            return true;
        }
    }
    false
}

fn retry_after(headers: &HeaderMap) -> Option<Duration> {
    let value = headers.get(reqwest::header::RETRY_AFTER)?.to_str().ok()?;
    let seconds = value.parse::<u64>().ok().or_else(|| {
        chrono::DateTime::parse_from_rfc2822(value)
            .ok()
            .map(|date| {
                (date.with_timezone(&chrono::Utc) - chrono::Utc::now())
                    .num_seconds()
                    .max(0) as u64
            })
    })?;
    Some(Duration::from_secs(seconds))
}

fn safe_message(value: &Value, secret: &str, prompts: &[&str]) -> Option<String> {
    let message = value
        .pointer("/error/message")
        .and_then(Value::as_str)
        .or_else(|| value.get("error").and_then(Value::as_str))?;
    // Providers sometimes quote the rejected input. Never display those echoes.
    if contains_prompt_echo(message, prompts) {
        return None;
    }
    let message = if secret.is_empty() {
        message.to_owned()
    } else {
        message.replace(secret, "[redacted]")
    };
    let message = super::codex_provider::redact_secrets(&message);
    let message = BEARER_TOKEN_REGEX
        .replace_all(&message, "Bearer [redacted]")
        .into_owned();
    Some(message.chars().take(300).collect())
}

async fn error_message(
    mut response: reqwest::Response,
    secret: &str,
    prompts: &[&str],
) -> (String, bool) {
    let status = response.status().as_u16();
    let mut body = Vec::new();
    while let Ok(Some(chunk)) = response.chunk().await {
        if body.len() + chunk.len() > 64 * 1024 {
            break;
        }
        body.extend_from_slice(&chunk);
    }
    let value = serde_json::from_slice::<Value>(&body).ok();
    if value.as_ref().is_some_and(|value| {
        matches!(
            value.pointer("/error/code").and_then(Value::as_str),
            Some(
                "context_length_exceeded"
                    | "context_window_exceeded"
                    | "model_context_window_exceeded"
            )
        )
    }) {
        return (super::context_budget::MODEL_LIMIT.into(), false);
    }
    let quota_exhausted = value.as_ref().is_some_and(|value| {
        ["/error/code", "/error/type"]
            .iter()
            .any(|path| value.pointer(path).and_then(Value::as_str) == Some("insufficient_quota"))
    });
    let detail = value
        .as_ref()
        .and_then(|value| safe_message(value, secret, prompts));
    let message = match detail {
        Some(message) if !message.is_empty() => {
            format!("Summary provider HTTP {status}: {message}")
        }
        _ => format!("Summary provider HTTP {status}. Check provider settings and retry."),
    };
    (message, quota_exhausted)
}

pub(super) async fn send<F, Fut>(
    mut request: F,
    token: Option<&CancellationToken>,
    secret: &str,
    prompts: &[&str],
    single_attempt: bool,
) -> Result<Value, String>
where
    F: FnMut() -> Fut,
    Fut: Future<Output = Result<RequestBuilder, String>>,
{
    super::llm_client::with_cancellation(token, async {
        for attempt in 0..3 {
            let (error, retryable, delay) = match request().await?.send().await {
                Ok(response) if response.status().is_success() => {
                    return super::llm_client::read_response_json(response).await;
                }
                Ok(response) => {
                    let retryable = matches!(
                        response.status().as_u16(),
                        408 | 429 | 500 | 502 | 503 | 504 | 529
                    );
                    let delay = retry_after(response.headers());
                    if let Some(delay) = delay.filter(|delay| delay.as_secs() > 60) {
                        return Err(format!("Summary provider is rate-limited; it asks to retry in about {} minutes.", delay.as_secs().div_ceil(60)));
                    }
                    let (error, quota_exhausted) = error_message(response, secret, prompts).await;
                    (
                        error,
                        retryable && !quota_exhausted,
                        delay,
                    )
                }
                Err(error) => {
                    // A full response timeout must not restart a costly generation.
                    let retryable = error.is_connect() && !error.is_timeout();
                    let message = if error.is_timeout() {
                        "Summary provider request timed out. For slow or local models, increase Timeout in provider settings."
                    } else {
                        "Could not connect to the summary provider"
                    };
                    (message.to_string(), retryable, None)
                }
            };
            if single_attempt || !retryable || attempt == 2 {
                return Err(error);
            }
            let jitter = rand::thread_rng().gen_range(0..250);
            tokio::time::sleep(
                delay.unwrap_or(Duration::from_secs(2 << attempt)) + Duration::from_millis(jitter),
            )
            .await;
        }
        unreachable!()
    })
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        atomic::{AtomicUsize, Ordering},
        Arc,
    };
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    async fn server(responses: Vec<String>) -> (String, Arc<AtomicUsize>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let count = Arc::new(AtomicUsize::new(0));
        let calls = count.clone();
        tokio::spawn(async move {
            for response in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut bytes = [0; 4096];
                socket.read(&mut bytes).await.unwrap();
                calls.fetch_add(1, Ordering::SeqCst);
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });
        (url, count)
    }

    fn response(status: u16, headers: &str, body: &str) -> String {
        format!("HTTP/1.1 {status} Test\r\nContent-Length: {}\r\nConnection: close\r\n{headers}\r\n{body}", body.len())
    }

    #[tokio::test]
    async fn quota_and_long_retry_delays_do_not_retry() {
        for field in ["code", "type"] {
            let body = serde_json::json!({"error": {field: "insufficient_quota", "message": "Quota exhausted"}}).to_string();
            let (url, count) =
                server(vec![response(429, "", &body), response(200, "", "{}")]).await;
            let client = reqwest::Client::new();
            assert!(
                send(|| async { Ok(client.get(&url)) }, None, "", &[], false)
                    .await
                    .unwrap_err()
                    .contains("Quota exhausted")
            );
            assert_eq!(count.load(Ordering::SeqCst), 1);
        }
        let (url, count) = server(vec![
            response(429, "Retry-After: 3600\r\n", "{}"),
            response(200, "", "{}"),
        ])
        .await;
        let client = reqwest::Client::new();
        let error = send(|| async { Ok(client.get(&url)) }, None, "", &[], false)
            .await
            .unwrap_err();
        assert!(error.contains("60 minutes"));
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn throttled_request_retries_and_honors_retry_after() {
        let (url, count) = server(vec![
            response(429, "Retry-After: 1\r\n", r#"{"error":{"message":"Busy"}}"#),
            response(200, "", "{}"),
        ])
        .await;
        let client = reqwest::Client::new();
        let start = std::time::Instant::now();
        send(|| async { Ok(client.get(&url)) }, None, "", &[], false)
            .await
            .unwrap();
        assert!(start.elapsed() >= Duration::from_secs(1));
        assert_eq!(count.load(Ordering::SeqCst), 2);
    }

    #[tokio::test]
    async fn bad_request_surfaces_redacted_message_without_retry() {
        let (url, count) = server(vec![response(
            400,
            "",
            r#"{"error":{"message":"Invalid model; key demo-secret; Bearer short-token"}}"#,
        )])
        .await;
        let client = reqwest::Client::new();
        let error = send(
            || async { Ok(client.get(&url)) },
            None,
            "demo-secret",
            &[],
            false,
        )
        .await
        .unwrap_err();
        assert!(error.contains("Invalid model"));
        assert!(!error.contains("demo-secret") && !error.contains("short-token"));
        assert_eq!(count.load(Ordering::SeqCst), 1);
    }

    #[tokio::test]
    async fn cancellation_interrupts_backoff() {
        let (url, count) = server(vec![response(503, "Retry-After: 60\r\n", "{}")]).await;
        let token = CancellationToken::new();
        let cancel = token.clone();
        let client = reqwest::Client::new();
        tokio::spawn(async move {
            while count.load(Ordering::SeqCst) == 0 {
                tokio::task::yield_now().await;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
            cancel.cancel();
        });
        let result = tokio::time::timeout(
            Duration::from_secs(1),
            send(
                || async { Ok(client.get(&url)) },
                Some(&token),
                "",
                &[],
                false,
            ),
        )
        .await
        .unwrap();
        assert!(result.unwrap_err().contains("cancelled"));
    }

    #[test]
    fn request_echo_is_suppressed_and_dates_are_bounded() {
        let prompt = "Synthetic confidential meeting transcript content";
        assert!(safe_message(
            &serde_json::json!({"error": format!("Bad input: {prompt}")}),
            "",
            &[prompt]
        )
        .is_none());
        let mut headers = HeaderMap::new();
        headers.insert(
            reqwest::header::RETRY_AFTER,
            (chrono::Utc::now() + chrono::Duration::days(1))
                .to_rfc2822()
                .parse()
                .unwrap(),
        );
        assert!(retry_after(&headers).unwrap() > Duration::from_secs(60));
    }

    #[test]
    fn safe_message_suppresses_ascii_utf8_and_short_prompt_echoes() {
        // Exact 24-char ASCII echo from a longer prompt.
        let ascii_prompt = "Prefix before 0123456789abcdef01234567 and suffix after";
        assert!(safe_message(
            &serde_json::json!({"error": {"message": "Rejected near: 0123456789abcdef01234567"}}),
            "",
            &[ascii_prompt]
        )
        .is_none());

        // 24-char multibyte UTF-8 echo (German umlauts, sharp s, emoji).
        let utf8_fragment = "Besprechung: Öffnung für Grüße 🚀";
        assert!(utf8_fragment.chars().count() >= ECHO_WINDOW_CHARS);
        let utf8_prompt = format!("Einleitung — {utf8_fragment} — Abschluss");
        let echoed_24: String = utf8_fragment.chars().take(ECHO_WINDOW_CHARS).collect();
        assert!(safe_message(
            &serde_json::json!({"error": {"message": format!("Invalid input '{echoed_24}'")}}),
            "",
            &[utf8_prompt.as_str()]
        )
        .is_none());

        // Short (< 24-char) prompt echo is still suppressed cleanly.
        let short_prompt = "geheimes Wort";
        assert!(short_prompt.chars().count() < ECHO_WINDOW_CHARS);
        assert!(safe_message(
            &serde_json::json!({"error": "Input contained geheimes Wort"}),
            "",
            &[short_prompt]
        )
        .is_none());
        assert_eq!(
            safe_message(
                &serde_json::json!({"error": "Unrelated provider error"}),
                "",
                &[short_prompt]
            )
            .as_deref(),
            Some("Unrelated provider error")
        );

        // Non-echoing large transcript completes quickly and preserves safe error text.
        let large_transcript =
            "Participant discussed quarterly roadmap milestones and scheduling. ".repeat(4000);
        let kept = safe_message(
            &serde_json::json!({"error": {"message": "Model not available in region"}}),
            "",
            &[large_transcript.as_str()],
        );
        assert_eq!(kept.as_deref(), Some("Model not available in region"));
    }
}
