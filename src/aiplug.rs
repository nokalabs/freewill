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

    pub async fn runtime_info(&self) -> Value {
        let _ = self.ensure_online().await;
        let url = format!("{}/healthz", self.base_url);
        if let Ok(resp) = self.http.get(&url).send().await {
            if let Ok(val) = resp.json::<Value>().await {
                return val;
            }
        }
        serde_json::json!({ "ok": false })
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
        self.chat_streaming_with_thinking(messages, tools, false, |_| {})
            .await
    }

    pub async fn chat_with_thinking(
        &self,
        messages: &[ChatMessage],
        tools: Option<&Value>,
        thinking: bool,
    ) -> Result<(WireResponseMessage, usize)> {
        self.chat_streaming_with_thinking(messages, tools, thinking, |_| {})
            .await
    }

    pub async fn chat_streaming_with_thinking<F>(
        &self,
        messages: &[ChatMessage],
        tools: Option<&Value>,
        thinking: bool,
        on_delta: F,
    ) -> Result<(WireResponseMessage, usize)>
    where
        F: FnMut(&str),
    {
        self.chat_streaming_with_abort(messages, tools, thinking, None, || false, on_delta)
            .await
    }

    /// Streams text deltas live via SSE from `aiplug` (`stream: true`), invoking `on_delta`
    /// as each text chunk arrives while assembling any tool calls.
    /// Immediately aborts the upstream HTTP stream when `should_abort()` returns `true`
    /// so user voice barge-in stops LLM generation and frees the session lock in milliseconds.
    pub async fn chat_streaming_with_abort<F, A>(
        &self,
        messages: &[ChatMessage],
        tools: Option<&Value>,
        thinking: bool,
        max_tokens: Option<u32>,
        mut should_abort: A,
        mut on_delta: F,
    ) -> Result<(WireResponseMessage, usize)>
    where
        F: FnMut(&str),
        A: FnMut() -> bool,
    {
        self.ensure_online().await?;
        let url = format!("{}/v1/chat/completions", self.base_url);
        let mut body = serde_json::json!({
            "messages": messages,
            "stream": true,
            "thinking": thinking,
        });
        if let Some(mt) = max_tokens {
            body["max_tokens"] = Value::Number(serde_json::Number::from(mt));
        }
        if let Some(model) = &self.default_model {
            body["model"] = Value::String(model.clone());
        }
        if let Some(t) = tools {
            if t.as_array().map(|a| !a.is_empty()).unwrap_or(false) {
                body["tools"] = t.clone();
            }
        }

        for attempt in 0..2 {
            let mut resp = self
                .http
                .post(&url)
                .json(&body)
                .send()
                .await
                .with_context(|| format!("Failed calling aiplug at {}", self.base_url))?;

            let status = resp.status();
            if !status.is_success() {
                let raw = resp.text().await.unwrap_or_default();
                if attempt == 0
                    && (raw.contains("fetch failed") || raw.contains("ECONNREFUSED"))
                    && crate::offline_models::discover_ollama_bin().is_some()
                    && !crate::offline_models::is_ollama_running().await
                {
                    if crate::offline_models::ensure_ollama_running().await {
                        continue;
                    }
                }
                bail!("aiplug returned HTTP {}: {}", status, raw);
            }

            let mut buffer = String::new();
            let mut full_content = String::new();
            let mut sanitizer = StreamSanitizer::new();
            let mut tool_calls: Vec<ToolCall> = Vec::new();
            let mut total_tokens: Option<usize> = None;
            let mut retry_ollama = false;

            while let Some(chunk) = resp.chunk().await? {
                if should_abort() {
                    drop(resp);
                    bail!("interrupted");
                }
                buffer.push_str(&String::from_utf8_lossy(&chunk));
                while let Some(pos) = buffer.find('\n') {
                    let line = buffer[..pos].trim().to_string();
                    buffer.drain(..=pos);
                    let Some(data) = line.strip_prefix("data:") else {
                        continue;
                    };
                    let payload = data.trim();
                    if payload.is_empty() || payload == "[DONE]" {
                        continue;
                    }
                    let Ok(val) = serde_json::from_str::<Value>(payload) else {
                        continue;
                    };
                    if let Some(err_msg) = val.pointer("/error/message").and_then(|m| m.as_str()) {
                        if attempt == 0
                            && full_content.is_empty()
                            && (err_msg.contains("fetch failed") || err_msg.contains("ECONNREFUSED"))
                            && crate::offline_models::discover_ollama_bin().is_some()
                            && !crate::offline_models::is_ollama_running().await
                        {
                            if crate::offline_models::ensure_ollama_running().await {
                                retry_ollama = true;
                                break;
                            }
                        }
                        bail!("aiplug stream error: {err_msg}");
                    }
                    if let Some(tok) = val
                        .pointer("/usage/totalTokens")
                        .or_else(|| val.pointer("/usage/total_tokens"))
                        .and_then(|v| v.as_u64())
                    {
                        total_tokens = Some(tok as usize);
                    }
                    if let Some(delta_txt) = val
                        .pointer("/choices/0/delta/content")
                        .and_then(|c| c.as_str())
                    {
                        if !delta_txt.is_empty() {
                            let clean = sanitizer.push(delta_txt);
                            if !clean.is_empty() {
                                full_content.push_str(&clean);
                                on_delta(&clean);
                            }
                        }
                    }
                    if let Some(arr) = val
                        .pointer("/choices/0/delta/tool_calls")
                        .and_then(|t| t.as_array())
                    {
                        for tc in arr {
                            let id = tc
                                .get("id")
                                .and_then(|v| v.as_str())
                                .unwrap_or("call")
                                .to_string();
                            let name = tc
                                .pointer("/function/name")
                                .and_then(|v| v.as_str())
                                .unwrap_or("")
                                .to_string();
                            let arguments = tc
                                .pointer("/function/arguments")
                                .and_then(|v| v.as_str())
                                .unwrap_or("{}")
                                .to_string();
                            if !name.is_empty() {
                                tool_calls.push(ToolCall {
                                    id,
                                    kind: "function".to_string(),
                                    function: FunctionCall { name, arguments },
                                });
                            }
                        }
                    }
                }
                if retry_ollama {
                    break;
                }
            }
            if retry_ollama {
                continue;
            }

            let tail = sanitizer.finish();
            if !tail.is_empty() {
                full_content.push_str(&tail);
                on_delta(&tail);
            }

            let tokens = total_tokens.unwrap_or_else(|| estimate_tokens(messages) + full_content.len() / 4);
            let msg = WireResponseMessage {
                role: "assistant".to_string(),
                content: if full_content.is_empty() {
                    None
                } else {
                    Some(full_content)
                },
                tool_calls: if tool_calls.is_empty() {
                    None
                } else {
                    Some(tool_calls)
                },
            };
            return Ok((msg, tokens));
        }
        bail!("aiplug request failed after Ollama startup retry")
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

/// Strips leaked model-internal tool/thinking markup tokens during streaming (e.g. MiniMax's
/// `]<]minimax[>[`, `<minimax:tool_call>...</minimax:tool_call>`, `<invoke ...>...</invoke>`,
/// `<parameter ...>...</parameter>`, `<think>...</think>`) without hurting normal text.
pub fn strip_leaked_markup(input: &str) -> String {
    let mut s = input.to_string();
    for (open, close) in [
        ("<think>", "</think>"),
        ("<minimax:tool_call>", "</minimax:tool_call>"),
        ("<tool_call>", "</tool_call>"),
        ("<invoke", "</invoke>"),
        ("<parameter", "</parameter>"),
    ] {
        while let Some(start) = s.find(open) {
            if let Some(rel_end) = s[start..].find(close) {
                s.replace_range(start..start + rel_end + close.len(), "");
            } else {
                // Unclosed leaked tag: strip from tag start to end of line or end of string
                let end = s[start..]
                    .find('\n')
                    .map(|n| start + n)
                    .unwrap_or(s.len());
                s.replace_range(start..end, "");
            }
        }
    }
    // Strip broken MiniMax delimiter tokens like `]<]minimax[>[`, `[<]minimax[>[`, etc.
    loop {
        if let Some(pos) = s.find("minimax") {
            let prefix_start = s[..pos]
                .rfind(|c: char| !matches!(c, ']' | '[' | '<' | '>' | ':' | '/' | ' '))
                .map(|i| i + 1)
                .unwrap_or(0);
            let after_end = s[pos + 7..]
                .find(|c: char| !matches!(c, ']' | '[' | '<' | '>' | ':' | '/' | '_' | 'a'..='z' | 'A'..='Z'))
                .map(|i| pos + 7 + i)
                .unwrap_or(s.len());
            let slice = &s[prefix_start..after_end];
            if slice.contains('[') || slice.contains(']') || slice.contains('<') || slice.contains('>') {
                s.replace_range(prefix_start..after_end, "");
                continue;
            }
        }
        break;
    }
    s
}

struct StreamSanitizer {
    pending: String,
    in_hidden_tag: Option<&'static str>,
}

impl StreamSanitizer {
    fn new() -> Self {
        Self {
            pending: String::new(),
            in_hidden_tag: None,
        }
    }

    fn push(&mut self, chunk: &str) -> String {
        self.pending.push_str(chunk);
        self.drain(false)
    }

    fn finish(&mut self) -> String {
        self.drain(true)
    }

    fn drain(&mut self, flush: bool) -> String {
        let mut out = String::new();
        loop {
            if let Some(close_tag) = self.in_hidden_tag {
                if let Some(pos) = self.pending.find(close_tag) {
                    self.pending.drain(..pos + close_tag.len());
                    self.in_hidden_tag = None;
                    continue;
                }
                if flush {
                    self.pending.clear();
                    self.in_hidden_tag = None;
                }
                break;
            }

            // Strip any complete MiniMax bracket garbage immediately if present at start or middle
            let cleaned = strip_leaked_markup(&self.pending);
            if cleaned.len() != self.pending.len() {
                self.pending = cleaned;
            }

            // Detect start of multi-chunk hidden XML blocks
            let hidden_openers: [(&str, &str); 5] = [
                ("<think>", "</think>"),
                ("<minimax:tool_call>", "</minimax:tool_call>"),
                ("<tool_call>", "</tool_call>"),
                ("<invoke", "</invoke>"),
                ("<parameter", "</parameter>"),
            ];
            let mut earliest: Option<(usize, &'static str)> = None;
            for (open, close) in hidden_openers {
                if let Some(idx) = self.pending.find(open) {
                    if earliest.map(|(e, _)| idx < e).unwrap_or(true) {
                        earliest = Some((idx, close));
                    }
                }
            }
            if let Some((idx, close)) = earliest {
                out.push_str(&self.pending[..idx]);
                self.pending.drain(..idx);
                self.in_hidden_tag = Some(close);
                continue;
            }

            if flush {
                out.push_str(&strip_leaked_markup(&self.pending));
                self.pending.clear();
                break;
            }

            // Hold back a small tail if it could be the beginning of `<invoke`, `<think`, `]<]minimax`
            let mut hold_from = self.pending.len();
            let tail_start = self.pending.len().saturating_sub(24);
            let mut safe_start = tail_start;
            while safe_start < self.pending.len() && !self.pending.is_char_boundary(safe_start) {
                safe_start += 1;
            }
            for (rel, ch) in self.pending[safe_start..].char_indices() {
                if matches!(ch, '<' | ']' | '[') {
                    let cand = &self.pending[safe_start + rel..];
                    let maybe_markup = cand.starts_with("]<")
                        || cand.starts_with("[<")
                        || cand.starts_with("]min")
                        || cand.starts_with("<inv")
                        || cand.starts_with("<min")
                        || cand.starts_with("<thi")
                        || cand.starts_with("<too")
                        || cand.starts_with("<par")
                        || cand.len() <= 4;
                    if maybe_markup {
                        hold_from = safe_start + rel;
                        break;
                    }
                }
            }
            if hold_from > 0 {
                out.push_str(&self.pending[..hold_from]);
                self.pending.drain(..hold_from);
            }
            break;
        }
        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn strips_minimax_leaked_markup() {
        let leaked = "Checking now. ]<]minimax[>[\n]<]minimax[>[<invoke name=\"mac_system_only_check]<]minimax[>[]<]minimax[>[\n]<]minimax[>[ Done.";
        let cleaned = strip_leaked_markup(leaked);
        assert!(!cleaned.contains("minimax"));
        assert!(!cleaned.contains("<invoke"));
        assert!(cleaned.contains("Checking now."));
        assert!(cleaned.contains("Done."));

        let mut san = StreamSanitizer::new();
        let mut assembled = String::new();
        for ch in leaked.chars() {
            assembled.push_str(&san.push(&ch.to_string()));
        }
        assembled.push_str(&san.finish());
        assert!(!assembled.contains("minimax"));
        assert!(!assembled.contains("<invoke"));
        assert!(assembled.contains("Checking now."));
        assert!(assembled.contains("Done."));
    }
}
