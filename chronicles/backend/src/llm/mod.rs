//! The connection to the model. Knows nothing about the game.

use anyhow::{anyhow, bail, Result};
use reqwest::{Client, StatusCode};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::time::Duration;

pub mod agents;
pub mod executor;
pub mod packet;
pub mod prompt;
pub mod turn;

const ANTHROPIC_VERSION: &str = "2023-06-01";
const DEFAULT_URL: &str = "https://api.anthropic.com";
pub const DEFAULT_STORYTELLER: &str = "claude-opus-5-6";
pub const DEFAULT_BACKGROUND: &str = "claude-haiku-5-5";

/// Room for the model's thinking, a full shop and the prose.
const MAX_TOKENS: u32 = 16_000;
/// Used once if a reply is still cut off.
const MAX_TOKENS_RETRY: u32 = 32_000;
const REQUEST_TIMEOUT: Duration = Duration::from_secs(300);
const MAX_RETRIES: u32 = 3;

#[derive(Clone)]
pub struct LlmClient {
    client: Client,
    url: String,
    api_key: String,
    /// Writes the story.
    storyteller: String,
    /// Runs the background agents.
    background: String,
}

/// One call to the model.
pub struct Request<'a> {
    pub system: Value,
    pub messages: &'a [Value],
    pub tools: &'a [Value],
    /// Keeps the tools in the prompt, so the cache still matches, but stops the
    /// model from calling them.
    pub forbid_tools: bool,
    /// Makes the reply JSON that follows this schema.
    pub schema: Option<Value>,
}

#[derive(Debug, Deserialize)]
pub struct Reply {
    /// Blocks exactly as they arrived. Thinking blocks are only accepted back
    /// unchanged, so these are never rebuilt from parts.
    pub content: Vec<Value>,
    pub stop_reason: Option<String>,
    #[serde(default)]
    pub usage: Value,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolUse {
    pub id: String,
    pub name: String,
    pub input: Value,
}

impl Reply {
    pub fn text(&self) -> String {
        self.content.iter()
            .filter(|b| b["type"] == "text")
            .filter_map(|b| b["text"].as_str())
            .collect::<String>()
    }

    pub fn tool_uses(&self) -> Vec<ToolUse> {
        self.content.iter()
            .filter(|b| b["type"] == "tool_use")
            .filter_map(|b| serde_json::from_value(b.clone()).ok())
            .collect()
    }
}

pub fn user(text: &str) -> Value {
    json!({"role": "user", "content": [{"type": "text", "text": text}]})
}

pub fn assistant(text: &str) -> Value {
    json!({"role": "assistant", "content": [{"type": "text", "text": text}]})
}

impl LlmClient {
    pub fn new(api_key: String, storyteller: String, background: String, base_url: Option<String>) -> Self {
        let base = base_url.unwrap_or_else(|| DEFAULT_URL.to_string());
        Self {
            client: Client::builder()
                .timeout(REQUEST_TIMEOUT)
                .connect_timeout(Duration::from_secs(15))
                .build()
                .expect("the HTTP client settings are valid"),
            url: format!("{}/v1/messages", base.trim_end_matches('/')),
            api_key,
            storyteller,
            background,
        }
    }

    pub async fn storyteller(&self, request: Request<'_>) -> Result<Reply> {
        self.complete(&self.storyteller, request).await
    }

    /// Asks a background agent for JSON. Background agents never get tools, so
    /// they can propose changes but not make them.
    pub async fn background_json(&self, system: &str, messages: &[Value], schema: Value) -> Result<(Value, Reply)> {
        let reply = self.complete(&self.background, Request {
            system: json!(system),
            messages,
            tools: &[],
            forbid_tools: false,
            schema: Some(schema),
        }).await?;
        let value = serde_json::from_str(&reply.text())
            .map_err(|e| anyhow!("The background model did not return valid JSON: {e}"))?;
        Ok((value, reply))
    }

    async fn complete(&self, model: &str, request: Request<'_>) -> Result<Reply> {
        let mut body = json!({
            "model": model,
            "max_tokens": MAX_TOKENS,
            "system": request.system,
            "messages": request.messages,
        });
        if !request.tools.is_empty() {
            body["tools"] = json!(request.tools);
            if request.forbid_tools {
                body["tool_choice"] = json!({"type": "none"});
            }
        }
        if let Some(schema) = request.schema {
            body["output_config"] = json!({"format": {"type": "json_schema", "schema": schema}});
        }

        let mut reply = self.send(&body).await?;
        if reply.stop_reason.as_deref() == Some("max_tokens") {
            // A cut-off reply can hold half a tool call or half a summary, so
            // none of it is used.
            tracing::warn!("Reply was cut off at {} tokens, asking again with more room", MAX_TOKENS);
            body["max_tokens"] = json!(MAX_TOKENS_RETRY);
            reply = self.send(&body).await?;
        }
        tracing::debug!("{} stopped with {:?}, usage {}", model, reply.stop_reason, reply.usage);

        match reply.stop_reason.as_deref() {
            Some("end_turn" | "tool_use" | "stop_sequence") => Ok(reply),
            Some("refusal") => bail!("The model declined to continue this scene. Try wording the action differently."),
            Some("max_tokens") => bail!("The model's reply was too long to finish"),
            other => bail!("The model stopped early ({})", other.unwrap_or("no reason given")),
        }
    }

    /// Sends the request, waiting and trying again when the API is busy.
    async fn send(&self, body: &Value) -> Result<Reply> {
        let mut attempt = 0;
        loop {
            attempt += 1;
            let result = self.client.post(&self.url)
                .header("x-api-key", &self.api_key)
                .header("anthropic-version", ANTHROPIC_VERSION)
                .json(body)
                .send().await;

            let (error, wait) = match result {
                Ok(response) if response.status().is_success() => return Ok(response.json().await?),
                Ok(response) => {
                    let status = response.status();
                    let wait = response.headers().get("retry-after")
                        .and_then(|v| v.to_str().ok()).and_then(|v| v.parse().ok());
                    let error = anyhow!("Anthropic API error {}: {}", status, response.text().await.unwrap_or_default());
                    if !(status == StatusCode::TOO_MANY_REQUESTS || status == StatusCode::REQUEST_TIMEOUT
                        || status.is_server_error())
                    {
                        return Err(error);
                    }
                    (error, wait)
                }
                // A timed-out call may already have used minutes, so do not repeat it.
                Err(e) if e.is_timeout() && !e.is_connect() => return Err(anyhow!("The model took too long to answer")),
                Err(e) => (anyhow!("Could not reach the model: {}", e.without_url()), None),
            };
            if attempt > MAX_RETRIES {
                return Err(error);
            }
            let wait = wait.unwrap_or(1u64 << (attempt - 1)).min(30);
            tracing::warn!("{error}. Trying again in {wait}s");
            tokio::time::sleep(Duration::from_secs(wait)).await;
        }
    }
}
