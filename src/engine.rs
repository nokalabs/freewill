use crate::agents::AgentRegistry;
use crate::aiplug::{AiplugClient, AiplugToolCall, ChatMessage};
use crate::config::{home_dir, load_memory_bundle, Config};
use crate::conversations::SavedTurn;
use crate::gatekeeper::ApprovalHub;
use crate::mcp::McpManager;
use crate::tools;
use crate::voice::{preset_by_id, VoiceEngine};
use anyhow::Result;
use chrono::Utc;
use serde_json::{json, Value};
use std::fs;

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
    AudioChunk(u64),
}

pub struct AgentSession {
    cfg: Config,
    client: AiplugClient,
    voice: VoiceEngine,
    agents: AgentRegistry,
    mcp: McpManager,
    active_conversation_id: Option<String>,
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
            active_conversation_id: None,
            messages: Vec::new(),
            accumulated_tokens: 0,
        };
        session.reset_with_fresh_memory()?;
        Ok(session)
    }

    /// Switches the active session context to a specific conversation's saved turns.
    pub fn bind_conversation(&mut self, conv_id: &str, saved_turns: &[SavedTurn]) -> Result<()> {
        if self.active_conversation_id.as_deref() == Some(conv_id) && self.messages.len() > 1 {
            return Ok(());
        }
        self.reset_with_fresh_memory()?;
        self.active_conversation_id = Some(conv_id.to_string());
        // Hydrate recent turns (last 24 messages) so conversation context resumes seamlessly
        let start = saved_turns.len().saturating_sub(24);
        for t in &saved_turns[start..] {
            self.messages.push(ChatMessage {
                role: t.role.clone(),
                content: t.content.clone(),
                tool_calls_req: None,
                tool_call_id: None,
                _unused: None,
            });
        }
        Ok(())
    }

    pub fn client(&self) -> &AiplugClient {
        &self.client
    }

    pub fn update_config(&mut self, cfg: Config) -> Result<()> {
        self.client = AiplugClient::from_config(&cfg);
        self.cfg = cfg;
        self.reset_with_fresh_memory()
    }

    pub fn mcp_tool_count(&self) -> usize {
        self.mcp.tool_count()
    }

    pub fn reset_with_fresh_memory(&mut self) -> Result<()> {
        let mem_bundle = load_memory_bundle()?;
        let lang_hint = match self.cfg.default_language.as_str() {
            "hi" => "Default language preference: Hindi (हिन्दी). Reply naturally in conversational Hindi unless asked otherwise.",
            "hinglish" => "Default language preference: Natural Indian English / Hinglish—match the user's English, Hindi, or Hinglish smoothly.",
            _ => "Default language preference: English.",
        };

        let sys = format!(
            "You are Freewill, a fast, natural personal AI assistant running locally on {}'s Mac. The user may also call you \"Monitor\".\n\
             {}\n\
             Keep replies concise, genuine, and formatted in clean Markdown.\n\
             You can spawn background agents (`spawn_agent`, `list_agents`, `stop_agent`), search the web (`web_search`, `web_fetch`), \
             inspect and click apps/browsers on screen (`mac_screen_see`, `mac_screen_act` — always pause and ask the user to handle passwords, 2FA, or CAPTCHAs directly), \
             control macOS apps & system (`mac_system`, `mac_personal`), run GitHub/code tools, and schedule tasks (`schedule_pulse`).\n\n{}",
            self.cfg.user_name, lang_hint, mem_bundle
        );
        self.messages = vec![ChatMessage {
            role: "system".to_string(),
            content: sys,
            tool_calls_req: None,
            tool_call_id: None,
            _unused: None,
        }];
        self.active_conversation_id = None;
        self.accumulated_tokens = 0;
        Ok(())
    }

    pub async fn turn(
        &mut self,
        user_input: &str,
        gate: &GatePolicy,
        speak_cli: bool,
    ) -> Result<String> {
        let reply = self.turn_streaming(user_input, gate, false, |_| {}).await?;
        if speak_cli && !reply.is_empty() {
            self.voice.speak_local_cli(&reply).await;
        }
        Ok(reply)
    }

    pub async fn turn_streaming<F>(
        &mut self,
        user_input: &str,
        gate: &GatePolicy,
        stream_voice_chunks: bool,
        mut on_event: F,
    ) -> Result<String>
    where
        F: FnMut(StreamEvent) + Send,
    {
        self.voice.reset_turn();
        let vst = self.voice.current_settings().await;
        let preset = preset_by_id(&vst.voice_id);

        let effective_input = if stream_voice_chunks {
            let emotion_cue = if preset.engine == "chatterbox_mtl" {
                "Speak with warm human emotion and natural pauses. When talking in Hindi, write it in Devanagari script so it is pronounced naturally; English words can stay in English."
            } else if preset.engine == "chatterbox_turbo" {
                "You may weave subtle inline human expressions like [chuckle], [laugh], or [sigh] and natural fillers like 'umm' or 'hmm' sparingly when it fits the emotion."
            } else {
                "Speak with warm human emotion, natural pauses, occasional natural fillers ('hmm', 'umm', 'अच्छा'), and zero robotic bullet-list reading."
            };
            format!(
                "{user_input}\n\n[Live voice conversation: reply in short, warm, natural spoken prose like a real human talking out loud. {emotion_cue}]"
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
            let mut pending_sentences: Vec<String> = Vec::new();

            let (assistant_msg, tokens) = self
                .client
                .chat_streaming(&self.messages, Some(&tool_defs), |delta| {
                    on_event(StreamEvent::Delta(delta.to_string()));
                    if stream_voice_chunks {
                        sentence_buf.push_str(delta);
                        while let Some(idx) = find_sentence_break(&sentence_buf) {
                            let piece = sentence_buf[..=idx].trim().to_string();
                            sentence_buf.drain(..=idx);
                            if piece.len() >= 3 {
                                pending_sentences.push(piece);
                            }
                        }
                    }
                })
                .await?;

            if stream_voice_chunks && !sentence_buf.trim().is_empty() {
                pending_sentences.push(sentence_buf.trim().to_string());
            }

            if stream_voice_chunks {
                for sentence in pending_sentences {
                    if self.voice.is_interrupted() {
                        break;
                    }
                    if let Ok(Some(chunk_id)) = self.voice.synthesize_chunk(&sentence).await {
                        on_event(StreamEvent::AudioChunk(chunk_id));
                    }
                }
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
        let mut arr = tools::tool_definitions();
        arr.extend(self.mcp.aiplug_tool_defs());
        Value::Array(arr)
    }

    async fn execute_tool(&mut self, name: &str, args: &Value, gate: &GatePolicy) -> String {
        if self.mcp.handles(name) {
            if !check_gate(&format!("MCP {name}({args})"), false, gate).await {
                return format!("Denied by permission check: `{name}`");
            }
            return match self.mcp.call(name, args) {
                Ok(out) => truncate(&out, 8000),
                Err(e) => format!("MCP error: {e}"),
            };
        }
        tools::execute_tool(name, args, gate, &self.cfg, &self.agents).await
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
                content: "Summarize this session into concise markdown working memory (<800 words): \
                     decisions, goals, progress, and immediate next steps."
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
            print!("\n[Permission] Allow `{action_desc}`? [y/N]: ");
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
        if matches!(ch, '.' | '?' | '!' | '।') {
            let rest = &buf[idx + ch.len_utf8()..];
            if rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\n') {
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
    fn safe_command_filter() {
        assert!(is_safe_command("git status"));
        assert!(is_safe_command("ls -la /tmp"));
        assert!(is_safe_command("gh pr list"));
        assert!(!is_safe_command("ls && rm -rf /tmp/foo"));
        assert!(!is_safe_command("rm -rf /tmp/foo"));
    }
}
