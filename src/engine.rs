use crate::agents::AgentRegistry;
use crate::aiplug::{AiplugClient, AiplugToolCall, ChatMessage};
use crate::config::{home_dir, import_markdown_dir, load_memory_bundle, Config};
use crate::gatekeeper::ApprovalHub;
use crate::mcp::McpManager;
use crate::tools;
use crate::voice::VoiceEngine;
use anyhow::Result;
use chrono::Utc;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;

/// Read-only / safe commands that bypass Gatekeeper approval.
const SAFE_PREFIXES: &[&str] = &[
    "ls",
    "cat",
    "head",
    "tail",
    "wc",
    "find",
    "grep",
    "rg",
    "which",
    "pwd",
    "date",
    "whoami",
    "sw_vers",
    "uname",
    "df",
    "du",
    "pmset -g batt",
    "uptime",
    "git status",
    "git log",
    "git diff",
    "git branch",
    "git remote",
    "gh repo view",
    "gh repo list",
    "gh issue list",
    "gh pr list",
    "gh search",
    "cargo check",
    "cargo test",
    "brew list",
];

#[derive(Clone)]
pub enum GatePolicy {
    CliPrompt,
    AsyncQueue(ApprovalHub),
    TrustedAutopilot,
}

pub enum StreamEvent {
    Delta(String),
    Tool(String),
}

pub struct AgentSession {
    cfg: Config,
    client: AiplugClient,
    voice: VoiceEngine,
    agents: AgentRegistry,
    mcp: McpManager,
    messages: Vec<ChatMessage>,
    accumulated_tokens: usize,
}

impl AgentSession {
    pub fn new(cfg: Config, voice: VoiceEngine, agents: AgentRegistry) -> Result<Self> {
        let client = AiplugClient::from_config(&cfg);
        let mcp = McpManager::start(&cfg.mcp_servers);
        let mut session = Self {
            cfg,
            client,
            voice,
            agents,
            mcp,
            messages: Vec::new(),
            accumulated_tokens: 0,
        };
        session.reset_with_fresh_memory()?;
        Ok(session)
    }

    pub fn client(&self) -> &AiplugClient {
        &self.client
    }

    pub fn mcp_tool_count(&self) -> usize {
        self.mcp.tool_count()
    }

    pub fn reset_with_fresh_memory(&mut self) -> Result<()> {
        if let Some(planner) = &self.cfg.planner_dir {
            let p = Path::new(planner);
            if p.exists() {
                let _ = import_markdown_dir(p, "planner");
            }
        }
        let mem_bundle = load_memory_bundle()?;
        let sys = format!(
            "You are {} (the central executive intelligence of Freewill), running natively on Ghazi's macOS machine.\n\
             Keep replies concise, clear, and well-formatted in Markdown. When speaking in Live Voice, keep spoken answers tight and natural.\n\
             You can spawn concurrent background sub-agents (`spawn_agent`, `list_agents`, `stop_agent`) for multi-step research or repo tasks, \
             search the web (`web_search`, `web_fetch`), search/edit files, run GitHub CLI (`github_cli`), control macOS apps & system (`mac_system`, `mac_personal`), \
             and manage schedules (`schedule_pulse`).\n\n{}",
            self.cfg.coordinator_name, mem_bundle
        );
        self.messages = vec![ChatMessage {
            role: "system".to_string(),
            content: sys,
            tool_calls_req: None,
            tool_call_id: None,
            _unused: None,
        }];
        self.accumulated_tokens = 0;
        Ok(())
    }

    pub async fn turn(
        &mut self,
        user_input: &str,
        gate: &GatePolicy,
        speak_override: bool,
    ) -> Result<String> {
        self.turn_streaming(user_input, gate, speak_override, |_| {})
            .await
    }

    pub async fn turn_streaming<F>(
        &mut self,
        user_input: &str,
        gate: &GatePolicy,
        speak_override: bool,
        mut on_event: F,
    ) -> Result<String>
    where
        F: FnMut(StreamEvent),
    {
        self.voice.reset_turn();
        let should_speak = self.cfg.auto_speak_macos || speak_override;
        let effective_input = if should_speak {
            format!(
                "{user_input}\n\n[Voice mode active: reply in warm, natural spoken sentences like a close human thinking partner—use contractions, keep it conversational and concise, and avoid reading out markdown bullet lists or raw paths unless asked.]"
            )
        } else {
            user_input.to_string()
        };

        self.messages.push(ChatMessage {
            role: "user".to_string(),
            content: effective_input,
            tool_calls_req: None,
            tool_call_id: None,
            _unused: None,
        });

        let tool_defs = self.combined_tool_definitions();
        for _step in 0..10 {
            let mut sentence_buf = String::new();
            let voice_handle = self.voice.clone();

            let (assistant_msg, tokens) = self
                .client
                .chat_streaming(&self.messages, Some(&tool_defs), |delta| {
                    on_event(StreamEvent::Delta(delta.to_string()));
                    if should_speak {
                        sentence_buf.push_str(delta);
                        while let Some(idx) = find_sentence_break(&sentence_buf) {
                            let piece = sentence_buf[..=idx].trim().to_string();
                            sentence_buf.drain(..=idx);
                            if piece.len() >= 3 {
                                let vh = voice_handle.clone();
                                tokio::spawn(async move {
                                    vh.enqueue_sentence(&piece).await;
                                });
                            }
                        }
                    }
                })
                .await?;

            if should_speak && !sentence_buf.trim().is_empty() {
                let tail = sentence_buf.trim().to_string();
                self.voice.enqueue_sentence(&tail).await;
            }

            self.accumulated_tokens += tokens;
            let tool_calls = assistant_msg.tool_calls.clone().unwrap_or_default();
            let content_str = assistant_msg.content.clone().unwrap_or_default();

            let req_calls: Option<Vec<AiplugToolCall>> = if tool_calls.is_empty() {
                None
            } else {
                Some(
                    tool_calls
                        .iter()
                        .map(|tc| AiplugToolCall {
                            id: tc.id.clone(),
                            name: tc.function.name.clone(),
                            arguments: serde_json::from_str(&tc.function.arguments)
                                .unwrap_or_else(|_| json!({})),
                        })
                        .collect(),
                )
            };

            self.messages.push(ChatMessage {
                role: assistant_msg.role,
                content: content_str.clone(),
                tool_calls_req: req_calls,
                tool_call_id: None,
                _unused: None,
            });

            if tool_calls.is_empty() {
                if self.should_rebirth() {
                    let _ = self.rebirth_memory().await;
                }
                return Ok(content_str);
            }

            for tc in tool_calls {
                on_event(StreamEvent::Tool(tc.function.name.clone()));
                let args: Value = serde_json::from_str(&tc.function.arguments).unwrap_or(json!({}));
                let output = self.execute_tool(&tc.function.name, &args, gate).await;
                self.messages.push(ChatMessage {
                    role: "tool".to_string(),
                    content: output,
                    tool_calls_req: None,
                    tool_call_id: Some(tc.id),
                    _unused: None,
                });
            }
        }

        Ok("Stopped after maximum tool iterations.".to_string())
    }

    fn combined_tool_definitions(&self) -> Value {
        let mut arr = tools::cortex_tool_definitions();
        arr.extend(self.mcp.aiplug_tool_defs());
        Value::Array(arr)
    }

    async fn execute_tool(&mut self, name: &str, args: &Value, gate: &GatePolicy) -> String {
        if self.mcp.handles(name) {
            if !check_gate(&format!("MCP {name}({args})"), false, gate).await {
                return format!("Denied by Gatekeeper: `{name}`");
            }
            return match self.mcp.call(name, args) {
                Ok(out) => truncate(&out, 8000),
                Err(e) => format!("MCP error: {e}"),
            };
        }
        tools::execute_cortex_tool(name, args, gate, &self.cfg, &self.agents).await
    }

    fn should_rebirth(&self) -> bool {
        let limit = (self.cfg.max_context_tokens * self.cfg.rebirth_threshold_pct) / 100;
        self.accumulated_tokens >= limit
    }

    async fn rebirth_memory(&mut self) -> Result<()> {
        let transcript: String = self
            .messages
            .iter()
            .skip(1)
            .map(|m| format!("[{}]: {}", m.role, truncate(&m.content, 400)))
            .collect::<Vec<_>>()
            .join("\n");

        let prompt = vec![
            ChatMessage {
                role: "system".to_string(),
                content: "Distill this session into concise markdown working memory (<800 words): \
                     locked decisions, current goals, progress, and immediate next actions."
                    .to_string(),
                tool_calls_req: None,
                tool_call_id: None,
                _unused: None,
            },
            ChatMessage {
                role: "user".to_string(),
                content: transcript,
                tool_calls_req: None,
                tool_call_id: None,
                _unused: None,
            },
        ];

        if let Ok((summary, _)) = self.client.chat(&prompt, None).await {
            if let Some(body) = summary.content {
                let path = home_dir()?.join("memory.md");
                let doc = format!(
                    "# Working Memory\n\n> Auto-distilled: {}\n\n{}\n",
                    Utc::now().to_rfc3339(),
                    body.trim()
                );
                fs::write(path, doc)?;
                self.reset_with_fresh_memory()?;
            }
        }
        Ok(())
    }
}

pub fn is_safe_command(cmd: &str) -> bool {
    let trimmed = cmd.trim();
    if trimmed.contains("&&")
        || trimmed.contains(';')
        || trimmed.contains('|')
        || trimmed.contains('>')
        || trimmed.contains('`')
        || trimmed.contains("$(")
    {
        return false;
    }
    SAFE_PREFIXES
        .iter()
        .any(|p| trimmed == *p || trimmed.starts_with(&format!("{p} ")))
}

pub async fn check_gate(action_desc: &str, is_safe: bool, gate: &GatePolicy) -> bool {
    if is_safe {
        return true;
    }
    match gate {
        GatePolicy::TrustedAutopilot => true,
        GatePolicy::AsyncQueue(hub) => hub.request(action_desc.to_string()).await,
        GatePolicy::CliPrompt => {
            use std::io::{self, Write};
            print!("\n[Gatekeeper] Approve `{action_desc}`? [y/N]: ");
            let _ = io::stdout().flush();
            let mut line = String::new();
            if io::stdin().read_line(&mut line).is_ok() {
                matches!(line.trim().to_lowercase().as_str(), "y" | "yes")
            } else {
                false
            }
        }
    }
}

pub fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars).collect();
        format!("{head}\n...[truncated]")
    }
}

fn find_sentence_break(buf: &str) -> Option<usize> {
    if buf.len() < 18 {
        return None;
    }
    for (idx, ch) in buf.char_indices() {
        if idx < 12 {
            continue;
        }
        if ch == '\n' {
            return Some(idx);
        }
        if matches!(ch, '.' | '?' | '!') {
            let rest = &buf[idx + ch.len_utf8()..];
            if rest.starts_with(' ') || rest.starts_with('\n') {
                return Some(idx);
            }
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gatekeeper_safe_command_filter() {
        assert!(is_safe_command("git status"));
        assert!(is_safe_command("ls -la /tmp"));
        assert!(is_safe_command("gh pr list"));
        assert!(!is_safe_command("ls && rm -rf /tmp/foo"));
        assert!(!is_safe_command("rm -rf /tmp/foo"));
    }
}
