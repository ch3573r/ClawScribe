use reqwest::Client;
use serde::{Deserialize, Serialize};
use std::sync::LazyLock;
use std::time::Duration;
use tauri::command;

const OPENROUTER_MODELS_URL: &str = "https://openrouter.ai/api/v1/models";

// Same limits as the blocking client this replaced: a 30 second total timeout
// and the default redirect policy. The request carries no credentials.
static OPENROUTER_CLIENT: LazyLock<Client> = LazyLock::new(|| {
    Client::builder()
        .timeout(Duration::from_secs(30))
        .build()
        .expect("OpenRouter HTTP client configuration")
});

#[derive(Debug, Serialize, Deserialize)]
pub struct OpenRouterModel {
    pub id: String,
    pub name: String,
    pub context_length: Option<u32>,
    pub prompt_price: Option<String>,
    pub completion_price: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OpenRouterApiModel {
    id: String,
    name: Option<String>,
    context_length: Option<u32>,
    #[serde(default)]
    top_provider: Option<TopProvider>,
    #[serde(default)]
    pricing: Option<Pricing>,
}

#[derive(Debug, Deserialize, Default)]
struct TopProvider {
    context_length: Option<u32>,
}

#[derive(Debug, Deserialize, Default)]
struct Pricing {
    prompt: Option<String>,
    completion: Option<String>,
}

#[derive(Debug, Deserialize)]
struct OpenRouterResponse {
    data: Vec<OpenRouterApiModel>,
}

async fn fetch_openrouter_models(
    client: &Client,
    url: &str,
) -> Result<Vec<OpenRouterModel>, String> {
    let response = client.get(url).send().await.map_err(|e| {
        if e.is_timeout() {
            "Failed to make HTTP request: request timed out".to_string()
        } else {
            format!("Failed to make HTTP request: {}", e.without_url())
        }
    })?;

    if !response.status().is_success() {
        return Err(format!(
            "HTTP request failed with status: {}",
            response.status()
        ));
    }

    let api_response: OpenRouterResponse = response
        .json()
        .await
        .map_err(|e| format!("Failed to parse JSON response: {}", e.without_url()))?;

    let models = api_response
        .data
        .into_iter()
        .map(|m| OpenRouterModel {
            id: m.id,
            name: m.name.unwrap_or_else(|| "Unknown".to_string()),
            context_length: m
                .top_provider
                .as_ref()
                .and_then(|tp| tp.context_length)
                .or(m.context_length),
            prompt_price: m.pricing.as_ref().and_then(|p| p.prompt.clone()),
            completion_price: m.pricing.as_ref().and_then(|p| p.completion.clone()),
        })
        .collect();

    Ok(models)
}

#[command]
pub async fn get_openrouter_models() -> Result<Vec<OpenRouterModel>, String> {
    fetch_openrouter_models(&OPENROUTER_CLIENT, OPENROUTER_MODELS_URL).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    #[tokio::test]
    async fn fetch_openrouter_models_times_out_on_stalled_server() {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            let (_stream, _) = listener.accept().await.unwrap();
            std::future::pending::<()>().await;
        });

        let client = Client::builder()
            .timeout(Duration::from_millis(50))
            .redirect(reqwest::redirect::Policy::none())
            .build()
            .unwrap();
        let error = fetch_openrouter_models(&client, &format!("http://{addr}"))
            .await
            .unwrap_err();
        assert!(error.contains("timed out"), "{error}");
        server.abort();
    }

    #[tokio::test]
    async fn fetch_openrouter_models_parses_catalog_and_reports_http_errors() {
        let body = serde_json::json!({
            "data": [{
                "id": "openai/gpt-4o",
                "name": "GPT-4o",
                "context_length": 128000,
                "pricing": { "prompt": "0.000005", "completion": "0.000015" }
            }]
        })
        .to_string();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server = tokio::spawn(async move {
            for response in [
                format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                ),
                "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n".to_string(),
            ] {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut req = [0u8; 4096];
                let _ = socket.read(&mut req).await;
                socket.write_all(response.as_bytes()).await.unwrap();
            }
        });

        let client = Client::builder()
            .timeout(Duration::from_secs(2))
            .build()
            .unwrap();
        let url = format!("http://{addr}");
        let models = fetch_openrouter_models(&client, &url).await.unwrap();
        assert_eq!(models.len(), 1);
        assert_eq!(models[0].id, "openai/gpt-4o");
        assert_eq!(models[0].context_length, Some(128000));

        let err = fetch_openrouter_models(&client, &url).await.unwrap_err();
        assert!(err.contains("503"), "{err}");
        server.await.unwrap();
    }
}
