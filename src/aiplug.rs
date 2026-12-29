use crate::config::Config;
use anyhow::{bail, Context, Result};
use reqwest::multipart::{Form, Part};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::path::Path;
use std::process::{Command, Stdio};
use tokio::time::{sleep, Duration};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ChatMessage {
    pub role: String,
    pub content: String,
    #[serde(rename = "toolCalls", skip_serializing_if = "Option::is_none")]
    pub tool_calls_req: Option<Vec<AiplugToolCall>>,
    #[serde(rename = "toolCallId", skip_serializing_if = "Option::is_none")]
    pub tool_call_id: Option<String>,
    #[serde(rename = "tool_calls", skip_deserializing, skip_serializing)]
    pub _unused: Option<()>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct AiplugToolCall {
    pub id: String,
    pub name: String,
    pub arguments: Value,
}

#[derive(Debug, Clone, Deserialize)]
pub struct WireResponseMessage {
    pub role: String,
    pub content: Option<String>,
    pub tool_calls: Option<Vec<ToolCall>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ToolCall {
    pub id: String,
    #[serde(rename = "type")]
    pub kind: String,
    pub function: FunctionCall,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FunctionCall {
    pub name: String,
    pub arguments: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Usage {
    #[serde(alias = "totalTokens")]
    pub total_tokens: Option<usize>,
}

#[derive(Debug, Clone, Deserialize)]
struct ChatCompletionResponse {
    choices: Vec<Choice>,
    usage: Option<Usage>,
}

#[derive(Debug, Clone, Deserialize)]
struct Choice {
    message: WireResponseMessage,
}

#[derive(Clone)]
pub struct AiplugClient {
    http: reqwest::Client,
    base_url: String,
    default_model: Option<String>,
    aiplug_entry: Option<String>,
    auto_start: bool,
}

impl AiplugClient {
    pub fn from_config(cfg: &Config) -> Self {
        Self {
            http: reqwest::Client::new(),
            base_url: cfg.aiplug_url.trim_end_matches('/').to_string(),
            default_model: cfg.model.clone(),
            aiplug_entry: cfg.aiplug_entry.clone(),
            auto_start: cfg.auto_start_aiplug,
        }
    }

    pub async fn health(&self) -> Result<bool> {
        let url = format!("{}/healthz", self.base_url);
        match self.http.get(&url).send().await {
            Ok(resp) => Ok(resp.status().is_success()),
            Err(_) => Ok(false),
        }
    }

    /// Ensures `aiplug serve` is reachable on `base_url`, spawning it automatically if offline.
    pub async fn ensure_online(&self) -> Result<()> {
        if self.health().await.unwrap_or(false) {
            return Ok(());
        }
        if !self.auto_start {
            bail!(
                "aiplug gateway is offline at {}. Start it with `aiplug serve`.",
                self.base_url
            );
        }

        let port = self
            .base_url
            .rsplit(':')
            .next()
            .and_then(|p| p.trim_end_matches('/').parse::<u16>().ok())
            .unwrap_or(3711);

        let spawned = if let Some(entry) = &self.aiplug_entry {
            if Path::new(entry).exists() {
                Command::new("node")
                    .arg(entry)
                    .arg("serve")
                    .arg(format!("--port={port}"))
                    .arg("--host=127.0.0.1")
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn()
                    .is_ok()
            } else {
                false
            }
        } else {
            false
        };

        if !spawned {
            let _ = Command::new("aiplug")
                .arg("serve")
                .arg(format!("--port={port}"))
                .arg("--host=127.0.0.1")
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
                .or_else(|_| {
                    Command::new("npx")
                        .args(["--yes", "aiplug", "serve", &format!("--port={port}"), "--host=127.0.0.1"])
                        .stdin(Stdio::null())
                        .stdout(Stdio::null())
                        .stderr(Stdio::null())
                        .spawn()
                });
        }

        for _ in 0..20 {
            sleep(Duration::from_millis(200)).await;
            if self.health().await.unwrap_or(false) {
                return Ok(());
            }
        }

        bail!(
            "Could not auto-start aiplug at {}. Check `aiplug status`.",
            self.base_url
        )
    }

    pub async fn chat(
        &self,
        messages: &[ChatMessage],
        tools: Option<&Value>,
    ) -> Result<(WireResponseMessage, usize)> {
        self.ensure_online().await?;
        let url = format!("{}/v1/chat/completions", self.base_url);
        let mut body = serde_json::json!({
            "messages": messages,
        });
        if let Some(model) = &self.default_model {
            body["model"] = Value::String(model.clone());
        }
        if let Some(t) = tools {
            if t.as_array().map(|a| !a.is_empty()).unwrap_or(false) {
                body["tools"] = t.clone();
            }
        }

        let resp = self
            .http
            .post(&url)
            .json(&body)
            .send()
            .await
            .with_context(|| format!("Failed calling aiplug at {}", self.base_url))?;

        let status = resp.status();
        let raw = resp.text().await?;
        if !status.is_success() {
            bail!("aiplug returned HTTP {}: {}", status, raw);
        }

        let parsed: ChatCompletionResponse =
            serde_json::from_str(&raw).with_context(|| format!("Invalid JSON from aiplug: {raw}"))?;
        let first = parsed
            .choices
            .into_iter()
            .next()
            .context("aiplug returned empty choices")?;
        let tokens = parsed
            .usage
            .and_then(|u| u.total_tokens)
            .unwrap_or_else(|| estimate_tokens(messages));
        Ok((first.message, tokens))
    }

    pub async fn transcribe(&self, audio_bytes: Vec<u8>, filename: &str) -> Result<String> {
        self.ensure_online().await?;
        let url = format!("{}/v1/audio/transcriptions", self.base_url);
        let part = Part::bytes(audio_bytes).file_name(filename.to_string());
        let form = Form::new().part("file", part);
        let resp = self.http.post(&url).multipart(form).send().await?;
        let status = resp.status();
        let raw = resp.text().await?;
        if !status.is_success() {
            bail!("Transcription error ({status}): {raw}");
        }
        let val: Value = serde_json::from_str(&raw).unwrap_or(Value::String(raw));
        Ok(val
            .get("text")
            .and_then(|t| t.as_str())
            .unwrap_or_default()
            .to_string())
    }
}

fn estimate_tokens(messages: &[ChatMessage]) -> usize {
    messages.iter().map(|m| m.content.len() / 4).sum()
}
