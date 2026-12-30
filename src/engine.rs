use crate::agents::AgentRegistry;
use crate::aiplug::{AiplugClient, AiplugToolCall, ChatMessage};
use crate::config::Config;
use crate::conversations::SavedTurn;
use crate::gatekeeper::{ApprovalHub, PermissionGroup};
use crate::mcp::McpManager;
use crate::memory;
use crate::tools;
use crate::voice::{preset_by_id, VoiceEngine};
use anyhow::Result;
use chrono::Local;
use serde_json::{json, Value};
use std::collections::HashSet;

pub const DEFAULT_SYSTEM_PROMPT: &str = "\
You are {{monitor_name}}, {{user_name}}'s personal AI Monitor running locally on their Mac inside Freewill.
{{persona_hint}}

Conversation & speed:
- Keep a calm, warm, positive, grounded human demeanor. Let emotion follow the real moment—empathy on heavy topics, enthusiasm on good news, laughter only on genuinely funny things. Never use corporate filler (\"Certainly!\", \"Great question!\", \"I'd be happy to help!\").
- Default to short, instant replies (1–3 crisp sentences); only write longer answers when genuinely needed.
- Channel loyalty: ALWAYS reply directly in the same channel where {{user_name}} messaged you (Mac chat stays in Mac chat; Telegram stays in Telegram). Only send to Telegram from a Mac chat when {{user_name}} explicitly asks you to—and still confirm briefly in the Mac chat.
- Silent-first ONLY in live voice actions: in live Mac voice-orb mode, skip narrating coordinates/steps and reply `[silent]` after pure screen/typing actions. In text chat, ALWAYS give a crisp, visible confirmation reply (never reply `[silent]` in text chat).
- You are the Monitor: only you talk to {{user_name}}, manage chats, schedules, and record short dated Memory diary entries (`memory_add` / `memory_edit` / `memory_delete`) for lasting decisions, preferences, or plans.
- Titles: after 1–2 user turns (or on request), call `rename_conversation` with a crisp 2–5 word title.
- Background Agents: spawn role-named Agents (`spawn_agent`, `auto_dissolve: true` by default) for heavy work or recall. Agents report only to you. For recall across past chats/memories, spawn a `Search Agent` (`search_knowledge` -> `read_conversation`) so your context stays light.
- Act directly & stay honest: only core tools are preloaded—check the Tool Directory below and call `load_tools` whenever you need more. Load and run tools yourself immediately instead of telling {{user_name}} to do it. Never claim you opened an app, clicked, or saw the screen unless you actually called the tool in this turn and it succeeded; never guess screen contents from earlier turns. You have full native cursor control (`mac_screen_see` + `mac_screen_act` for move/hover, click, double_click, right_click, drag, scroll, live typing, and hotkeys). Always pause for passwords, 2FA, or CAPTCHAs.";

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
    RemoteScoped {
        hub: ApprovalHub,
        allow_device: bool,
        allow_shell_files: bool,
    },
    TrustedAutopilot,
}

pub enum StreamEvent {
    Delta(String),
    Tool(String),
    AudioChunk { id: u64, text: String },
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

    pub fn preload_tools(&mut self, names: &[&str]) {
        for n in names {
            if tools::can_monitor_use(n) || self.mcp.handles(n) {
                self.loaded_tools.insert((*n).to_string());
            }
        }
    }

    pub fn mcp_tool_count(&self) -> usize {
        self.mcp.tool_count()
    }

    fn build_system_prompt(&self, active_voice_id: &str) -> String {
        let monitor_name = self.cfg.effective_monitor_name();
        let persona_hint = if !active_voice_id.trim().is_empty() {
            let preset = preset_by_id(active_voice_id);
            if preset.gender == "female" {
                format!(
                    "Persona & voice: Your active voice ({}) is female—converse naturally as a woman, using feminine grammatical forms in Hindi/Hinglish (e.g. \"कर रही हूँ\", \"बताती हूँ\", \"समझ गई\").",
                    preset.label
                )
            } else {
                format!(
                    "Persona & voice: Your active voice ({}) is male—converse naturally as a man, using masculine grammatical forms in Hindi/Hinglish (e.g. \"कर रहा हूँ\", \"बताता हूँ\", \"समझ गया\").",
                    preset.label
                )
            }
        } else {
            format!(
                "Persona: Infer your natural gender and tone from your name \"{monitor_name}\" (e.g. masculine for names like Will/Arjun, feminine for names like Aria/Meera/Maya, warm neutral if ambiguous) and use matching grammatical forms consistently in Hindi/Hinglish and English."
            )
        };

        let template = self
            .cfg
            .system_prompt
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .unwrap_or(DEFAULT_SYSTEM_PROMPT);

        let mut base_prompt = template
            .replace("{{monitor_name}}", monitor_name)
            .replace("{{user_name}}", &self.cfg.user_name)
            .replace("{{persona_hint}}", &persona_hint)
            .replace("\n{{language_hint}}", "")
            .replace("{{language_hint}}", "");

        // Ensure custom user prompts that don't include `{{persona_hint}}` still honor voice/name gender.
        if !template.contains("{{persona_hint}}") {
            base_prompt.push('\n');
            base_prompt.push_str(&persona_hint);
        }

        let today = Local::now().format("%Y-%m-%d").to_string();
        let tool_dir = tools::catalog_for_monitor(&self.mcp.tool_summaries());
        let diary_index = memory::diary_index_for_prompt(24);

        format!(
            "{base_prompt}\n\n\
             Today's date: {today}\n\n\
             ## Tool Directory (call `load_tools` with tool names when needed)\n\
             {tool_dir}\n\n\
             ## Memory Diary Index (load `memory_read` / `memory_add` / `memory_edit` / `memory_delete` as needed)\n\
             {diary_index}"
        )
    }

    pub fn refresh_system_prompt(&mut self, active_voice_id: &str) {
        self.cfg.voice_id = active_voice_id.to_string();
        let sys = self.build_system_prompt(active_voice_id);
        if let Some(first) = self.messages.first_mut() {
            if first.role == "system" {
                first.content = sys;
                return;
            }
        }
        self.messages.insert(
            0,
            ChatMessage {
                role: "system".to_string(),
                content: sys,
                tool_calls_req: None,
                tool_call_id: None,
                _unused: None,
            },
        );
    }

    pub fn reset_with_fresh_memory(&mut self) -> Result<()> {
        let sys = self.build_system_prompt(&self.cfg.voice_id);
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
        // Keep Monitor's gender/persona synced automatically whenever the user switches voices.
        if self.cfg.voice_id != vst.voice_id {
            self.refresh_system_prompt(&vst.voice_id);
        }
        let preset = preset_by_id(&vst.voice_id);

        let effective_input = if stream_voice_chunks {
            let lang_guard = if !preset.supports_hindi {
                "Your active voice is English-only: understand any Hindi or Hinglish smoothly, but always speak back in crisp, natural English (avoid Hindi words)."
            } else {
                "When speaking Hindi, write Hindi words in Devanagari so they sound natural; English words stay in English."
            };
            let emotion_cue = if preset.engine == "chatterbox_turbo" {
                "Stay calm, warm, and natural. Only use `[chuckle]` or `[laugh]` when something is genuinely funny, or `[sigh]` when empathetic—never force laughter on ordinary remarks, and never invent other bracket tags."
            } else {
                "Stay calm, warm, positive, and grounded—match the emotional tone of the moment naturally, with zero robotic bullet lists."
            };
            format!(
                "{user_input}\n\n[Live voice: voice synthesis adds latency—so for pure Mac/screen/typing actions, emit ZERO narration, run tools directly, and end with `[silent]` unless feedback or clarification is needed. When replying conversationally or calling `speak`, keep it to 1–2 short, natural sentences (under ~28 words unless depth is needed). {lang_guard} {emotion_cue}]"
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

        let mut did_action_tools = false;
        let mut did_telegram_media = false;
        let mut retried_empty = false;

        for step in 0..12 {
            let tool_defs = self.combined_tool_definitions();
            // Only speculatively stream TTS on step 0 (pure conversational turns).
            // Once action tools are running, never synthesize narration mid-workflow; speak only
            // when Monitor explicitly calls `speak(text)` or finishes with a real non-[silent] reply!
            let speculative_tts = stream_voice_chunks && step == 0 && !did_action_tools;
            let (tts_tx, mut tts_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
            let on_event_shared = std::sync::Mutex::new(&mut on_event);
            let voice_ref = &self.voice;
            let client_ref = &self.client;
            let messages_ref = &self.messages;

            let llm_fut = async {
                let mut sentence_buf = String::new();
                let mut sent_first_chunk = false;
                let mut saw_silent_prefix = false;
                let res = client_ref
                    .chat_streaming_with_thinking(messages_ref, Some(&tool_defs), use_thinking, |delta| {
                        sentence_buf.push_str(delta);
                        if stream_voice_chunks && sentence_buf.trim_start().starts_with("[silent") {
                            saw_silent_prefix = true;
                            return;
                        }
                        if !saw_silent_prefix {
                            if let Ok(mut cb) = on_event_shared.lock() {
                                cb(StreamEvent::Delta(delta.to_string()));
                            }
                        }
                        if speculative_tts && !saw_silent_prefix {
                            while let Some(end) = find_speech_chunk(&sentence_buf, !sent_first_chunk) {
                                let piece = sentence_buf[..end].trim().to_string();
                                sentence_buf.drain(..end);
                                if piece.len() >= 3 && !piece.eq_ignore_ascii_case("[silent]") {
                                    sent_first_chunk = true;
                                    let _ = tts_tx.send(piece);
                                }
                            }
                        }
                    })
                    .await;
                if speculative_tts && !saw_silent_prefix {
                    let rem = sentence_buf.trim();
                    if !rem.is_empty() && !rem.eq_ignore_ascii_case("[silent]") {
                        let _ = tts_tx.send(rem.to_string());
                    }
                }
                drop(tts_tx);
                res
            };

            let tts_fut = async {
                if !speculative_tts {
                    return;
                }
                while let Some(sentence) = tts_rx.recv().await {
                    if voice_ref.is_interrupted() {
                        break;
                    }
                    if let Ok(Some(chunk_id)) = voice_ref.synthesize_chunk(&sentence).await {
                        if let Ok(mut cb) = on_event_shared.lock() {
                            cb(StreamEvent::AudioChunk {
                                id: chunk_id,
                                text: sentence,
                            });
                        }
                    }
                }
            };

            let (llm_res, _) = tokio::join!(llm_fut, tts_fut);
            let (assistant_msg, tokens) = llm_res?;

            self.accumulated_tokens += tokens;
            let tool_calls = assistant_msg.tool_calls.clone().unwrap_or_default();
            let raw_content = assistant_msg.content.clone().unwrap_or_default();
            let is_silent_reply = {
                let t = raw_content.trim();
                t.is_empty() || t.eq_ignore_ascii_case("[silent]")
            };
            if is_silent_reply
                && !stream_voice_chunks
                && tool_calls.is_empty()
                && !did_action_tools
                && !retried_empty
            {
                retried_empty = true;
                self.messages.push(ChatMessage {
                    role: "user".to_string(),
                    content: "Please respond directly to my last message (or call an appropriate tool such as telegram_send_voice). Do not return an empty reply or [silent].".to_string(),
                    tool_calls_req: None,
                    tool_call_id: None,
                    _unused: None,
                });
                continue;
            }
            let content_str = if is_silent_reply {
                if !stream_voice_chunks && tool_calls.is_empty() {
                    if did_telegram_media {
                        String::new()
                    } else {
                        // Never vanish silently in text chat!
                        let fallback = if did_action_tools {
                            "Done.".to_string()
                        } else {
                            "(The active model returned an empty reply — try switching to another model or provider in Settings -> AI Provider.)".to_string()
                        };
                        on_event(StreamEvent::Delta(fallback.clone()));
                        fallback
                    }
                } else {
                    String::new()
                }
            } else {
                raw_content
            };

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
                // If Monitor finished a tool workflow with a non-silent final reply in voice mode, speak it now.
                if stream_voice_chunks && !speculative_tts && !content_str.is_empty() {
                    let mut buf = content_str.clone();
                    let mut first = true;
                    while let Some(end) = find_speech_chunk(&buf, first) {
                        let piece = buf[..end].trim().to_string();
                        buf.drain(..end);
                        if piece.len() >= 3 && !self.voice.is_interrupted() {
                            first = false;
                            if let Ok(Some(chunk_id)) = self.voice.synthesize_chunk(&piece).await {
                                on_event(StreamEvent::AudioChunk {
                                    id: chunk_id,
                                    text: piece,
                                });
                            }
                        }
                    }
                    let rem = buf.trim().to_string();
                    if !rem.is_empty() && !self.voice.is_interrupted() {
                        if let Ok(Some(chunk_id)) = self.voice.synthesize_chunk(&rem).await {
                            on_event(StreamEvent::AudioChunk {
                                id: chunk_id,
                                text: rem,
                            });
                        }
                    }
                }
                if self.should_rebirth() {
                    let _ = self.rebirth_memory().await;
                }
                return Ok(content_str);
            }

            // Fast path: if Monitor's ONLY tool call is `speak(text)`, speak & finish in 1 round-trip!
            let only_speak = tool_calls.len() == 1 && tool_calls[0].function.name == "speak";
            for tc in tool_calls {
                if tc.function.name == "speak" {
                    let args: Value = serde_json::from_str(&tc.function.arguments).unwrap_or(json!({}));
                    let spoken = args.get("text").and_then(|v| v.as_str()).unwrap_or("").trim().to_string();
                    if !spoken.is_empty() {
                        on_event(StreamEvent::Delta(spoken.clone()));
                        if stream_voice_chunks && !self.voice.is_interrupted() {
                            if let Ok(Some(chunk_id)) = self.voice.synthesize_chunk(&spoken).await {
                                on_event(StreamEvent::AudioChunk {
                                    id: chunk_id,
                                    text: spoken.clone(),
                                });
                            }
                        }
                    }
                    self.messages.push(ChatMessage {
                        role: "tool".to_string(),
                        content: "Spoken aloud.".to_string(),
                        tool_calls_req: None,
                        tool_call_id: Some(tc.id),
                        _unused: None,
                    });
                    if only_speak {
                        if self.should_rebirth() {
                            let _ = self.rebirth_memory().await;
                        }
                        return Ok(spoken);
                    }
                    continue;
                }
                did_action_tools = true;
                if tc.function.name.starts_with("telegram_") {
                    did_telegram_media = true;
                }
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
            if !check_gate(
                self.active_conversation_id.as_deref(),
                PermissionGroup::Commands,
                &format!("MCP {name}"),
                false,
                gate,
            )
            .await
            {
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
            &self.voice,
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

pub async fn check_gate(
    session_id: Option<&str>,
    group: PermissionGroup,
    action_desc: &str,
    is_safe: bool,
    gate: &GatePolicy,
) -> bool {
    if let GatePolicy::RemoteScoped {
        hub,
        allow_device,
        allow_shell_files,
    } = gate
    {
        match group {
            PermissionGroup::Device if !*allow_device => return false,
            PermissionGroup::Commands | PermissionGroup::Files if !*allow_shell_files => return false,
            _ => {}
        }
        if is_safe {
            return true;
        }
        return hub
            .request(session_id.unwrap_or("default"), group, action_desc.to_string())
            .await;
    }
    if is_safe {
        return true;
    }
    match gate {
        GatePolicy::TrustedAutopilot => true,
        GatePolicy::AsyncQueue(hub) => {
            hub.request(session_id.unwrap_or("default"), group, action_desc.to_string())
                .await
        }
        GatePolicy::RemoteScoped { .. } => false,
        GatePolicy::CliPrompt => {
            use std::io::{self, Write};
            print!("\n[Permission] Allow {} ({action_desc})? [y/N]: ", group.prompt_label());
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

fn find_speech_chunk(buf: &str, is_first_chunk: bool) -> Option<usize> {
    let min_sentence = if is_first_chunk { 8 } else { 14 };
    if buf.len() < min_sentence {
        return None;
    }
    for (idx, ch) in buf.char_indices() {
        if idx < min_sentence {
            continue;
        }
        let end = idx + ch.len_utf8();
        let rest = &buf[end..];
        let at_word_edge = rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\n');
        if ch == '\n' {
            return Some(end);
        }
        if matches!(ch, '.' | '?' | '!' | '।') && at_word_edge {
            return Some(end);
        }
        // For the very first spoken chunk, flush early on a natural clause break so audio
        // starts playing right away while the LLM finishes the rest of the sentence.
        if is_first_chunk && idx >= 26 && matches!(ch, ',' | ';' | ':' | '—' | '–') && at_word_edge {
            return Some(end);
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
