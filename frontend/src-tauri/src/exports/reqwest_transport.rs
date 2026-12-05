//! Real reqwest-backed [`GraphTransport`] for live Microsoft Graph calls.

use std::sync::LazyLock;
use std::time::Duration;

use async_trait::async_trait;

use crate::exports::transport::{
    GraphBinaryRequest, GraphBinaryResponse, GraphRequest, GraphResponse, GraphTransport,
    TransportError,
};

static GRAPH_CLIENT: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .expect("failed to create reqwest client")
});

static GRAPH_CLIENT_NO_REDIRECTS: LazyLock<reqwest::Client> = LazyLock::new(|| {
    reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .timeout(Duration::from_secs(30))
        .build()
        .expect("failed to create reqwest client")
});

/// Upper bound for a server-requested wait. Graph throttling windows are
/// minutes at most; anything longer fails the attempt as throttled instead.
const MAX_RETRY_AFTER_SECS: u64 = 600;

fn parse_retry_after(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    let value = headers
        .get(reqwest::header::RETRY_AFTER)?
        .to_str()
        .ok()?
        .trim();
    if value.is_empty() {
        return None;
    }
    value
        .parse::<u64>()
        .ok()
        .or_else(|| {
            chrono::DateTime::parse_from_rfc2822(value)
                .ok()
                .map(|date| {
                    date.with_timezone(&chrono::Utc)
                        .signed_duration_since(chrono::Utc::now())
                        .num_seconds()
                        .max(0) as u64
                })
        })
        // A header value (or a skewed local clock against an HTTP-date) must
        // not be able to park an export behind an effectively endless sleep.
        .map(|seconds| seconds.min(MAX_RETRY_AFTER_SECS))
}

pub struct ReqwestGraphTransport {
    client: reqwest::Client,
}

impl ReqwestGraphTransport {
    pub fn new() -> Self {
        Self {
            client: GRAPH_CLIENT.clone(),
        }
    }

    pub(super) fn without_redirects() -> Self {
        Self {
            client: GRAPH_CLIENT_NO_REDIRECTS.clone(),
        }
    }
}

#[async_trait]
impl GraphTransport for ReqwestGraphTransport {
    async fn send(
        &self,
        request: &GraphRequest,
        bearer_token: &str,
    ) -> Result<GraphResponse, TransportError> {
        let method = reqwest::Method::from_bytes(request.method.as_bytes())
            .map_err(|e| TransportError::Network(format!("invalid method: {e}")))?;

        let mut builder = self
            .client
            .request(method, &request.url)
            .header("Authorization", format!("Bearer {bearer_token}"))
            .header("client-request-id", &request.correlation_id);

        if !request.body.is_empty() {
            builder = builder
                .header("Content-Type", &request.content_type)
                .body(request.body.clone());
        }

        for (name, value) in &request.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }

        let resp = builder
            .send()
            .await
            .map_err(|e| TransportError::Network(e.to_string()))?;

        let status = resp.status().as_u16();
        let retry_after = parse_retry_after(resp.headers());

        let body = resp
            .text()
            .await
            .map_err(|e| TransportError::Network(e.to_string()))?;

        let parsed_error = serde_json::from_str::<serde_json::Value>(&body).ok();
        let error_code = parsed_error
            .as_ref()
            .and_then(|v| v.get("error")?.get("code")?.as_str().map(String::from));
        let error_message = parsed_error
            .as_ref()
            .and_then(|v| v.get("error")?.get("message")?.as_str().map(String::from));

        Ok(GraphResponse {
            status,
            retry_after_secs: retry_after,
            error_code,
            error_message,
            body,
        })
    }

    async fn send_binary(
        &self,
        request: &GraphBinaryRequest,
        bearer_token: Option<&str>,
    ) -> Result<GraphBinaryResponse, TransportError> {
        let method = reqwest::Method::from_bytes(request.method.as_bytes())
            .map_err(|e| TransportError::Network(format!("invalid method: {e}")))?;

        let mut builder = self
            .client
            .request(method, &request.url)
            .header("client-request-id", &request.correlation_id);

        if let Some(token) = bearer_token {
            if !token.is_empty() {
                builder = builder.header("Authorization", format!("Bearer {token}"));
            }
        }

        if !request.body.is_empty() {
            builder = builder
                .header("Content-Type", &request.content_type)
                .body(request.body.clone());
        }

        for (name, value) in &request.headers {
            builder = builder.header(name.as_str(), value.as_str());
        }

        let resp = builder
            .send()
            .await
            .map_err(|e| TransportError::Network(e.to_string()))?;

        let status = resp.status().as_u16();
        let retry_after = parse_retry_after(resp.headers());

        let body = resp
            .bytes()
            .await
            .map_err(|e| TransportError::Network(e.to_string()))?
            .to_vec();

        let parsed_error = serde_json::from_slice::<serde_json::Value>(&body).ok();
        let error_code = parsed_error
            .as_ref()
            .and_then(|v| v.get("error")?.get("code")?.as_str().map(String::from));
        let error_message = parsed_error
            .as_ref()
            .and_then(|v| v.get("error")?.get("message")?.as_str().map(String::from));

        Ok(GraphBinaryResponse {
            status,
            retry_after_secs: retry_after,
            error_code,
            error_message,
            body,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use reqwest::header::{HeaderMap, HeaderValue, RETRY_AFTER};

    #[test]
    fn parse_retry_after_handles_integers_whitespace_and_http_dates() {
        let mut headers = HeaderMap::new();
        assert_eq!(parse_retry_after(&headers), None);

        headers.insert(RETRY_AFTER, HeaderValue::from_static("120"));
        assert_eq!(parse_retry_after(&headers), Some(120));

        headers.insert(RETRY_AFTER, HeaderValue::from_static("  45  "));
        assert_eq!(parse_retry_after(&headers), Some(45));

        headers.insert(RETRY_AFTER, HeaderValue::from_static("0"));
        assert_eq!(parse_retry_after(&headers), Some(0));

        // Past RFC 2822 HTTP-date clamps to 0 seconds.
        headers.insert(
            RETRY_AFTER,
            HeaderValue::from_static("Wed, 21 Oct 2015 07:28:00 GMT"),
        );
        assert_eq!(parse_retry_after(&headers), Some(0));

        // Future RFC 2822 HTTP-date resolves to positive remaining seconds.
        let future = (chrono::Utc::now() + chrono::Duration::seconds(120)).to_rfc2822();
        headers.insert(RETRY_AFTER, HeaderValue::from_str(&future).unwrap());
        let parsed = parse_retry_after(&headers).expect("future RFC 2822 date should parse");
        assert!((100..=125).contains(&parsed), "unexpected delay: {parsed}");

        headers.insert(RETRY_AFTER, HeaderValue::from_static("not-a-date"));
        assert_eq!(parse_retry_after(&headers), None);

        // Oversized values and far-future dates are bounded, never slept in full.
        headers.insert(
            RETRY_AFTER,
            HeaderValue::from_static("18446744073709551615"),
        );
        assert_eq!(parse_retry_after(&headers), Some(MAX_RETRY_AFTER_SECS));
        headers.insert(
            RETRY_AFTER,
            HeaderValue::from_static("31 Dec 9999 23:59:59 GMT"),
        );
        assert_eq!(parse_retry_after(&headers), Some(MAX_RETRY_AFTER_SECS));
    }
}
