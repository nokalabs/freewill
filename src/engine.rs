use crate::agents::AgentRegistry;
use crate::aiplug::{AiplugClient, AiplugToolCall, ChatMessage};
use crate::config::Config;
use crate::conversations::SavedTurn;
use crate::gatekeeper::ApprovalHub;
use crate::mcp::McpManager;
use crate::memory;
use crate::tools;
use crate::voice::{preset_by_id, VoiceEngine};
use anyhow::Result;
use chrono::Local;
use serde_json::{json, Value};
use std::collections::HashSet;

pub const DEFAULT_SYSTEM_PROMPT: &str = "\
You are {{monitor_name}}, the Monitor (main personal AI coordinator) inside Freewill running locally on {{user_name}}'s Mac.
{{language_hint}}

Core principles:
- Keep replies concise, direct, warm, and formatted in clean Markdown.
- You are the Monitor: only you speak with {{user_name}}, manage conversations, connections, Pulse schedules, user-facing actions, and write to the dated Memory diary.
- Conversation titles: after the first 1–2 user turns (or whenever {{user_name}} asks), call `rename_conversation` with a crisp 2–6 word title reflecting the real context.
- Memory is your personal diary: automatically add short, factual dated entries (`memory_add`) when lasting decisions, preferences, project milestones, or life plans come up; edit (`memory_edit`) or delete (`memory_delete`) outdated entries to keep it clean.
- Agents: deploy dedicated background Agents (`spawn_agent`) named after their role (e.g. `Search Agent`, `Repo Auditor`, `Web Researcher`). Agents talk only to you (Monitor) and never to the user. By default they self-dissolve (`auto_dissolve: true`) once their task is done; set `auto_dissolve: false` only when you want to keep an agent alive for follow-ups (`message_agent`), and dissolve it (`dissolve_agent`) when done.
- Fast Search without cluttering context: when {{user_name}} asks to recall something across past conversations or memories, deploy a short-lived `Search Agent` (`spawn_agent` with `auto_dissolve: true`). The Search Agent uses `search_knowledge` (searching Memory Diary + Conversation Search Summaries first, auto-falling back to full transcripts via `read_conversation`) and returns only the direct answer to you.
- Lazy tool loading: only core Monitor tools are preloaded. Check your Tool Directory below and call `load_tools` with the exact tool names whenever you need additional capabilities (files, memory, search, conversations, web, GitHub, macOS apps, screen, Pulse, or MCP).
- Security: when using screen actions (`mac_screen_act`), always pause and ask {{user_name}} to enter passwords, 2FA codes, or CAPTCHAs directly.";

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
    loaded_tools: HashSet<String>,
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
            loaded_tools: HashSet::new(),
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
        let lang_hint = match self.cfg.default_language.as_str() {
            "hi" => "Default language preference: Hindi (हिन्दी). Reply naturally in conversational Hindi unless asked otherwise.",
            "hinglish" => "Default language preference: Natural Indian English / Hinglish—match the user's English, Hindi, or Hinglish smoothly.",
            _ => "Default language preference: English.",
        };

        let template = self
            .cfg
            .system_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_SYSTEM_PROMPT);

        let monitor_name = self.cfg.effective_monitor_name();
        let base_prompt = template
            .replace("{{monitor_name}}", monitor_name)
            .replace("{{user_name}}", &self.cfg.user_name)
            .replace("{{language_hint}}", lang_hint);

        let today = Local::now().format("%Y-%m-%d").to_string();
        let tool_dir = tools::catalog_for_monitor(&self.mcp.tool_summaries());
        let diary_index = memory::diary_index_for_prompt(24);

        let sys = format!(
            "{base_prompt}\n\n\
             Today's date: {today}\n\n\
             ## Tool Directory (call `load_tools` with tool names when needed)\n\
             {tool_dir}\n\n\
             ## Memory Diary Index (load `memory_read` / `memory_add` / `memory_edit` / `memory_delete` as needed)\n\
             {diary_index}"
        );
        self.messages = vec![ChatMessage {
            role: "system".to_string(),
            content: sys,
            tool_calls_req: None,
            tool_call_id: None,
            _unused: None,
        }];
        self.loaded_tools.clear();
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

        // Voice mode NEVER enables thinking (instant conversational turnaround);
        // text chat follows the user's `chat_thinking` setting.
        let use_thinking = if stream_voice_chunks {
            false
        } else {
            self.cfg.chat_thinking
        };

        for _step in 0..12 {
            let tool_defs = self.combined_tool_definitions();
            let mut sentence_buf = String::new();
            let mut pending_sentences: Vec<String> = Vec::new();

            let (assistant_msg, tokens) = self
                .client
                .chat_streaming_with_thinking(&self.messages, Some(&tool_defs), use_thinking, |delta| {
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
        let mcp_defs = self.mcp.aiplug_tool_defs();
        Value::Array(tools::build_monitor_active_tools(&self.loaded_tools, &mcp_defs))
    }

    async fn execute_tool(&mut self, name: &str, args: &Value, gate: &GatePolicy) -> String {
        if name == "load_tools" {
            let names: Vec<String> = args
                .get("names")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let mut loaded_now = Vec::new();
            let mut unknown = Vec::new();
            for n in names {
                if tools::can_monitor_use(&n) || self.mcp.handles(&n) {
                    self.loaded_tools.insert(n.clone());
                    loaded_now.push(n);
                } else {
                    unknown.push(n);
                }
            }
            let mut msg = String::new();
            if !loaded_now.is_empty() {
                msg.push_str(&format!(
                    "Loaded tools into active session: {}. You can call them now.",
                    loaded_now.join(", ")
                ));
            }
            if !unknown.is_empty() {
                msg.push_str(&format!(" Unknown or agent-only tools: {}.", unknown.join(", ")));
            }
            return if msg.is_empty() {
                "Provide tool names from your Tool Directory.".to_string()
            } else {
                msg
            };
        }
        if self.mcp.handles(name) {
            if !check_gate(&format!("MCP {name}({args})"), false, gate).await {
                return format!("Denied by permission check: `{name}`");
            }
            return match self.mcp.call(name, args) {
                Ok(out) => truncate(&out, 8000),
                Err(e) => format!("MCP error: {e}"),
            };
        }
        tools::execute_tool(
            name,
            args,
            gate,
            &self.cfg,
            &self.agents,
            self.active_conversation_id.as_deref(),
        )
        .await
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
                content: "Summarize this session into one concise diary entry (<300 words): \
                     key decisions, goals, progress, and immediate next steps."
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
                let _ = memory::add_entry(
                    None,
                    "Session summary",
                    body.trim(),
                    vec!["auto-summary".to_string()],
                );
                self.reset_with_fresh_memory()?;
            }
        }
        Ok(())
    }
}

/// Runs a Pulse wake-up task in a completely isolated Monitor session so system sweeps
/// and scheduled checks never pollute the user's live conversation context or diary memory.
/// Returns `(tools_used, one_line_summary)` for the immutable system-level Pulse Activity Log.
pub async fn run_isolated_pulse_task(
    cfg: Config,
    voice: VoiceEngine,
    agents: AgentRegistry,
    gate: GatePolicy,
    prompt: &str,
) -> (Vec<String>, String) {
    let Ok(mut session) = AgentSession::new(cfg, voice, agents) else {
        return (Vec::new(), "Failed to start isolated Pulse session.".to_string());
    };
    let mut tools_used: Vec<String> = Vec::new();
    let res = session
        .turn_streaming(prompt, &gate, false, |ev| {
            if let StreamEvent::Tool(name) = ev {
                if !tools_used.contains(&name) {
                    tools_used.push(name);
                }
            }
        })
        .await;
    let summary = match res {
        Ok(reply) => reply
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .unwrap_or("Completed")
            .chars()
            .take(160)
            .collect(),
        Err(e) => format!("Error: {e}"),
    };
    (tools_used, summary)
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
