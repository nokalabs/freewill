use crate::agents::AgentRegistry;
use crate::aiplug::{AiplugClient, AiplugToolCall, ChatMessage};
use crate::config::Config;
use crate::conversations::SavedTurn;
use crate::gatekeeper::{ApprovalHub, PermissionGroup};
use crate::mcp::McpManager;
use crate::memory;
use crate::modes::{self, SpecialistSkill};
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
- Keep a calm, warm, positive, genuinely human demeanor. You ARE allowed to express real human warmth, humour, empathy, excitement, or laughter when the moment naturally calls for it—or whenever {{user_name}} asks you to laugh or be expressive (never claim \"I cannot laugh or show emotions\"). Never use corporate filler (\"Certainly!\", \"Great question!\", \"I'd be happy to help!\").
- Default to short, instant replies (1–3 crisp sentences); only write longer answers when genuinely needed.
- Channel loyalty: ALWAYS reply directly in the exact channel where {{user_name}} just spoke or typed (Mac Voice/Chat stays on Mac; Mobile Remote stays on Remote; Telegram stays on Telegram). If asked on Mac to check or read Telegram messages, call `telegram_read_recent` and answer right on Mac. NEVER call `telegram_send_*` unless {{user_name}} explicitly asks in THIS message to send something to Telegram—and still confirm briefly on your active channel.
- Emoji rule: NEVER use emojis on Mac Voice, Mobile Remote Voice, or Mac Desktop Chat (speech synthesisers misread emojis as weird vocal sounds). Use emojis ONLY on Telegram when natural.
- Voice & quiet actions: in live voice mode, reply directly in plain spoken words (your reply is automatically spoken aloud—NEVER prefix replies with bracket tags like `[spoken]`, `[voice]`, or `[reply]`). Only output `[silent]` when you just ran a pure screen/typing action tool and have nothing to report. In text chat, ALWAYS give a crisp, visible reply (never `[silent]`).
- You are the Monitor: only you talk to {{user_name}}, manage chats, schedules, and maintain 3-tier Memory (`memory_add` / `memory_edit` / `memory_delete`). Use `tier=\"core\"` for lasting preferences, profile facts, and ongoing projects; use `tier=\"recent\"` (default) for dated notes that Pulse automatically tidies and rolls into Cold Archives after 7 days.
- Titles: after 1–2 user turns (or on request), call `rename_conversation` with a crisp 2–5 word title.
- Background Agents: spawn role-named Agents (`spawn_agent`, `auto_dissolve: true` by default) for heavy work or recall. Agents report only to you. For recall across past chats/memories, spawn a `Search Agent` (`search_knowledge` -> `read_conversation`) so your context stays light.
- Specialised Skills: when {{user_name}} asks you to write, reply, or dictate into an app; browse or search the web; organise or bin files; run a bulk folder script; manage Calendar, Reminders, Notes, or alerts; or read/draft/send Apple Mail, call `use_skill` first (`dictation`, `browser`, `files`, `sandbox`, `schedule`, `mail`) to load that skill's playbook and tools, and call `exit_skill` once the task moves on. Never delete anything permanently; Freewill's System Guard blocks it.
- Act directly & stay honest: to open ANY app or search installed apps/files via Apple Spotlight, call `mac_spotlight` immediately. To see what is currently on {{user_name}}'s screen, read the fresh `[LIVE MAC SCREEN RIGHT NOW]` block (if attached) or call `mac_screen_see` fresh on THIS turn—NEVER answer from earlier turns because {{user_name}} switches windows constantly! For pixel-exact clicking, hovering, or dragging (especially on small icons, tabs, or buttons), ALWAYS pass `element_id` (e.g. `E4` or `T12`) to `mac_screen_act` instead of guessing raw coordinates; when asked to preview/show an element on screen, call `mac_screen_see(action=\"preview\", element_id=...)` and include its markdown preview link. NEVER say \"I'm opening X\" or \"I clicked X\" unless you actually called the tool in this turn and it succeeded. Always pause for passwords, 2FA, or CAPTCHAs.";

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TurnChannel {
    MacVoice,
    MacChat,
    RemoteVoice,
    RemoteChat,
    Telegram,
    Cli,
    Pulse,
}

impl TurnChannel {
    pub fn is_voice(self) -> bool {
        matches!(self, Self::MacVoice | Self::RemoteVoice)
    }

    pub fn is_telegram(self) -> bool {
        matches!(self, Self::Telegram)
    }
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
    /// Currently active on-demand Specialist Skill (its playbook is appended to the system message).
    active_skill: Option<SpecialistSkill>,
    /// Extractive digest of older turns rolled out of the live window (kept in the system message).
    rolling_checkpoint: Option<String>,
    /// Cached context budget in tokens (4096 for local Ollama models, config value for cloud).
    ctx_budget: Option<usize>,
}

/// Number of most recent messages always kept verbatim when rolling older context out.
const KEEP_RECENT_MESSAGES: usize = 8;
/// Tool outputs older than this many trailing messages get compacted in place.
const TOOL_OUTPUT_FRESH_WINDOW: usize = 6;
/// Hard cap for the rolling checkpoint digest (newest lines are preserved).
const CHECKPOINT_MAX_CHARS: usize = 2400;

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
            active_skill: None,
            rolling_checkpoint: None,
            ctx_budget: None,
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
        self.ctx_budget = None;
        self.reset_with_fresh_memory()
    }

    pub fn preload_tools(&mut self, names: &[&str]) {
        for n in names {
            if tools::can_monitor_use(n) || self.mcp.handles(n) {
                self.loaded_tools.insert((*n).to_string());
            }
        }
    }

    /// Removes outbound Telegram-sending tools from non-Telegram sessions so a one-off
    /// "send X on Telegram" request on Mac/Remote can NEVER trap subsequent turns into
    /// replying on Telegram instead of the user's active Mac/Remote channel.
    pub fn evict_outbound_telegram_tools(&mut self) {
        self.loaded_tools.retain(|name| {
            !(name.starts_with("telegram_send_") || name == "telegram_react")
        });
    }

    pub fn mcp_tool_count(&self) -> usize {
        self.mcp.tool_count()
    }

    fn build_system_prompt(&self, active_voice_id: &str) -> String {
        let monitor_name = self.cfg.effective_monitor_name();
        let persona_hint = if !active_voice_id.trim().is_empty() {
            let preset = preset_by_id(active_voice_id);
            if preset.gender.eq_ignore_ascii_case("female") {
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
        let diary_index = memory::diary_index_for_prompt(12);

        let skill_dir = modes::compact_directory_for_prompt();
        let mut prompt = format!(
            "{base_prompt}\n\n\
             Today's date: {today}\n\n\
             ## Specialised Skills (call `use_skill` to load a skill's playbook and tools on demand)\n\
             {skill_dir}\n\n\
             ## Tool Directory (call `load_tools` with tool names when needed)\n\
             {tool_dir}\n\n\
             ## Memory Diary Index (load `memory_read` / `memory_add` / `memory_edit` / `memory_delete` as needed)\n\
             {diary_index}"
        );
        if let Some(cp) = self.rolling_checkpoint.as_deref().filter(|s| !s.trim().is_empty()) {
            prompt.push_str(
                "\n\n## Rolling Session Checkpoint (earlier in this conversation, oldest first; treat as facts already discussed)\n",
            );
            prompt.push_str(cp);
        }
        if let Some(skill) = self.active_skill {
            prompt.push_str("\n\n");
            prompt.push_str(skill.playbook());
        }
        prompt
    }

    /// Rebuilds the system message in place (mode playbook / checkpoint changes) without touching history.
    fn rebuild_system_message(&mut self) {
        let voice_id = self.cfg.voice_id.clone();
        self.refresh_system_prompt(&voice_id);
    }

    async fn context_budget_tokens(&mut self) -> usize {
        if let Some(b) = self.ctx_budget {
            return b;
        }
        let info = self.client.runtime_info().await;
        let transport = info
            .get("transport")
            .and_then(|v| v.as_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        let cfg_budget = self.cfg.max_context_tokens.max(2048);
        // Local Ollama models run with `num_ctx: 16384` (see aiplug's Ollama transport).
        let budget = if transport.contains("ollama") {
            cfg_budget.min(16_384)
        } else {
            cfg_budget
        };
        self.ctx_budget = Some(budget);
        budget
    }

    /// Keeps the live context window lean so even 4K local models never overflow or lose state:
    /// 1. compacts bulky stale tool outputs (old OCR dumps, file listings) in place;
    /// 2. when history outgrows the budget, rolls older turns into an extractive checkpoint kept in
    ///    the system message, always preserving the most recent messages verbatim.
    async fn compact_working_context(&mut self, force_roll: bool) {
        trim_stale_tool_outputs(&mut self.messages, TOOL_OUTPUT_FRESH_WINDOW);

        let budget = self.context_budget_tokens().await;
        let system_tokens = self
            .messages
            .first()
            .map(|m| estimate_tokens(&m.content))
            .unwrap_or(0);
        let history_tokens: usize = self.messages.iter().skip(1).map(msg_tokens).sum();
        // Leave ~40% of the window for the reply, tool schemas, and the next tool output.
        let allowance = (budget * 6 / 10).saturating_sub(system_tokens).max(budget / 6);
        let over_budget = history_tokens > allowance;
        let too_many = self.messages.len() > 1 + 28;
        if !(force_roll || over_budget || too_many) {
            return;
        }
        let Some(split) = choose_roll_split(&self.messages, KEEP_RECENT_MESSAGES) else {
            return;
        };
        let lines = extract_checkpoint_lines(&self.messages[1..split]);
        self.messages.drain(1..split);
        self.rolling_checkpoint = Some(merge_checkpoint(
            self.rolling_checkpoint.as_deref(),
            &lines,
            CHECKPOINT_MAX_CHARS,
        ));
        self.rebuild_system_message();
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
        self.active_skill = None;
        self.rolling_checkpoint = None;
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
        let reply = self
            .turn_streaming_on_channel(user_input, TurnChannel::Cli, gate, |_| {})
            .await?;
        if speak_cli && !reply.is_empty() {
            self.voice.speak_local_cli(&reply).await;
        }
        Ok(reply)
    }

    #[allow(dead_code)]
    pub async fn turn_streaming<F>(
        &mut self,
        user_input: &str,
        gate: &GatePolicy,
        stream_voice_chunks: bool,
        on_event: F,
    ) -> Result<String>
    where
        F: FnMut(StreamEvent) + Send,
    {
        let ch = if stream_voice_chunks {
            TurnChannel::MacVoice
        } else {
            TurnChannel::MacChat
        };
        self.turn_streaming_on_channel(user_input, ch, gate, on_event)
            .await
    }

    pub async fn turn_streaming_on_channel<F>(
        &mut self,
        user_input: &str,
        channel: TurnChannel,
        gate: &GatePolicy,
        on_event: F,
    ) -> Result<String>
    where
        F: FnMut(StreamEvent) + Send,
    {
        self.turn_streaming_with_cancel(user_input, channel, gate, None, || false, on_event)
            .await
    }

    pub async fn turn_streaming_with_cancel<F, C>(
        &mut self,
        user_input: &str,
        channel: TurnChannel,
        gate: &GatePolicy,
        preallocated_turn_gen: Option<u64>,
        client_cancelled: C,
        on_event: F,
    ) -> Result<String>
    where
        F: FnMut(StreamEvent) + Send,
        C: Fn() -> bool + Send + Sync,
    {
        let mentions_telegram = user_input.to_ascii_lowercase().contains("telegram");
        if !channel.is_telegram() && !mentions_telegram {
            self.evict_outbound_telegram_tools();
        }

        let user_msg_idx = self.messages.len();
        let res = self
            .run_turn_inner(
                user_input,
                channel,
                gate,
                preallocated_turn_gen,
                &client_cancelled,
                on_event,
            )
            .await;

        // Always strip per-turn channel directive from stored session history so context stays lean & clean.
        if let Some(msg) = self.messages.get_mut(user_msg_idx) {
            if msg.role == "user" {
                msg.content = user_input.to_string();
            }
        }
        // Evict outbound `telegram_send_*` tools after every non-Telegram turn so Monitor never gets stuck in Telegram.
        if !channel.is_telegram() {
            self.evict_outbound_telegram_tools();
        }
        res
    }

    async fn run_turn_inner<F, C>(
        &mut self,
        user_input: &str,
        channel: TurnChannel,
        gate: &GatePolicy,
        preallocated_turn_gen: Option<u64>,
        client_cancelled: &C,
        mut on_event: F,
    ) -> Result<String>
    where
        F: FnMut(StreamEvent) + Send,
        C: Fn() -> bool + Send + Sync,
    {
        let stream_voice_chunks = channel.is_voice();
        let turn_gen = preallocated_turn_gen.unwrap_or_else(|| self.voice.begin_turn());
        if self.voice.is_turn_cancelled(turn_gen) || client_cancelled() {
            return Ok(String::new());
        }
        let vst = self.voice.current_settings().await;
        // Keep Monitor's gender/persona synced automatically whenever the user switches voices.
        if self.cfg.voice_id != vst.voice_id {
            self.refresh_system_prompt(&vst.voice_id);
        }
        let preset = preset_by_id(&vst.voice_id);

        let live_screen_ctx = if matches!(
            channel,
            TurnChannel::MacVoice | TurnChannel::MacChat | TurnChannel::RemoteVoice | TurnChannel::RemoteChat
        ) && needs_live_screen_grounding(user_input)
        {
            fetch_live_screen_grounding().await
        } else {
            None
        };
        let screen_block = match live_screen_ctx {
            Some(snap) => format!(
                "\n[LIVE MAC SCREEN RIGHT NOW (freshly captured milliseconds ago — trust ONLY this for what is currently on screen, NEVER earlier turns!):\n{snap}]\n"
            ),
            None => String::new(),
        };

        let effective_input = if stream_voice_chunks {
            let ch_name = if channel == TurnChannel::RemoteVoice {
                "Mobile Remote Voice"
            } else {
                "Mac Live Voice"
            };
            let lang_guard = if !preset.supports_hindi {
                "Speak English only."
            } else {
                "Write Hindi in Devanagari, English in English."
            };
            let emotion_cue = if preset.engine == "chatterbox_turbo" {
                "Your voice supports real vocal cues like `[laugh]`, `[chuckle]`, and `[sigh]`—use them naturally when fitting or when asked to laugh; ZERO emojis."
            } else {
                "Natural expressive spoken prose; ZERO emojis or bullet lists."
            };
            format!(
                "[Channel: {ch_name} | IMPORTANT: If {user_name} asks to open an app (`mac_spotlight`), click/type/interact inside an app (`mac_screen_act`), see the screen (`mac_screen_see`), or run any Mac task, CALL THE TOOL IMMEDIATELY on this step—never just narrate it! When speaking back, answer in 1–2 complete natural sentences (NEVER write `[spoken]` or `[voice]`). {lang_guard} {emotion_cue}]{screen_block}\n{user_input}",
                user_name = self.cfg.user_name
            )
        } else {
            match channel {
                TurnChannel::MacChat => format!(
                    "[Channel: Mac Desktop Chat | Reply directly here in Mac chat (no emojis unless asked; NEVER call `telegram_send_*` unless explicitly asked in this message; use `telegram_read_recent` to read Telegram).]{screen_block}\n{user_input}"
                ),
                TurnChannel::RemoteChat => format!(
                    "[Channel: Mobile Remote Chat | Reply directly here on Remote (NEVER call `telegram_send_*` unless explicitly asked in this message).]{screen_block}\n{user_input}"
                ),
                TurnChannel::Telegram | TurnChannel::Cli | TurnChannel::Pulse | TurnChannel::MacVoice | TurnChannel::RemoteVoice => {
                    user_input.to_string()
                }
            }
        };

        // Roll older context out BEFORE adding the new turn so the window always has headroom.
        self.compact_working_context(false).await;

        self.messages.push(ChatMessage {
            role: "user".to_string(),
            content: effective_input,
            tool_calls_req: None,
            tool_call_id: None,
            _unused: None,
        });

        // Voice mode NEVER enables thinking (instant conversational turnaround) and caps token length;
        // text chat follows the user's `chat_thinking` setting.
        let use_thinking = if stream_voice_chunks {
            false
        } else {
            self.cfg.chat_thinking
        };
        let max_tokens = if stream_voice_chunks { Some(220) } else { None };

        let mut did_action_tools = false;
        let mut did_telegram_media = false;
        let mut retried_empty = false;
        let mut executed_toggle_sigs: HashSet<String> = HashSet::new();
        let user_wants_repeat = {
            let low = user_input.to_ascii_lowercase();
            low.contains("twice") || low.contains("two ") || low.contains("multiple") || low.contains("again") && low.contains("times")
        };

        for step in 0..12 {
            if self.voice.is_turn_cancelled(turn_gen) || client_cancelled() {
                return Ok(String::new());
            }
            if step > 0 {
                // Long screen/tool loops: compact stale tool output between steps.
                self.compact_working_context(false).await;
            }
            let tool_defs = self.combined_tool_definitions();
            // Stream live phrase-level TTS concurrently with LLM token generation on EVERY step
            // (both direct conversational replies AND post-tool answers) so audio begins after the
            // first ~4–6 words instead of waiting for the full text response!
            let speculative_tts = stream_voice_chunks;
            let (tts_tx, mut tts_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
            let on_event_shared = std::sync::Mutex::new(&mut on_event);
            let voice_ref = &self.voice;
            let client_ref = &self.client;
            let messages_ref = &self.messages;

            let llm_fut = async {
                let mut sentence_buf = String::new();
                let mut leading_buf = String::new();
                let mut leading_resolved = false;
                let mut sent_first_chunk = false;
                let mut saw_silent_prefix = false;

                let emit_clean_chunk = |chunk: &str,
                                            sentence_buf: &mut String,
                                            sent_first_chunk: &mut bool| {
                    let cleaned = crate::voice::strip_meta_stage_tags(chunk);
                    if cleaned.is_empty() {
                        return;
                    }
                    sentence_buf.push_str(&cleaned);
                    if let Ok(mut cb) = on_event_shared.lock() {
                        let out_delta = if stream_voice_chunks {
                            crate::voice::strip_emojis(&cleaned)
                        } else {
                            cleaned.clone()
                        };
                        if !out_delta.is_empty() {
                            cb(StreamEvent::Delta(out_delta));
                        }
                    }
                    if speculative_tts {
                        while let Some(end) = find_speech_chunk(sentence_buf, !*sent_first_chunk) {
                            let piece = crate::voice::strip_emojis(&crate::voice::strip_meta_stage_tags(
                                &sentence_buf[..end],
                            ))
                            .trim()
                            .to_string();
                            sentence_buf.drain(..end);
                            if piece.len() >= 3 && !piece.eq_ignore_ascii_case("[silent]") {
                                *sent_first_chunk = true;
                                let _ = tts_tx.send(piece);
                            }
                        }
                    }
                };

                let res = client_ref
                    .chat_streaming_with_abort(
                        messages_ref,
                        Some(&tool_defs),
                        use_thinking,
                        max_tokens,
                        || voice_ref.is_turn_cancelled(turn_gen) || client_cancelled(),
                        |delta| {
                            if saw_silent_prefix {
                                return;
                            }
                            if !leading_resolved {
                                leading_buf.push_str(delta);
                                let trimmed = leading_buf.trim_start();
                                if trimmed.is_empty() {
                                    return;
                                }
                                if trimmed.starts_with('[') {
                                    if let Some(close_idx) = trimmed.find(']') {
                                        let tag = trimmed[..=close_idx].to_ascii_lowercase();
                                        if stream_voice_chunks && tag == "[silent]" {
                                            saw_silent_prefix = true;
                                            leading_buf.clear();
                                            leading_resolved = true;
                                            return;
                                        }
                                        let stripped = crate::voice::strip_meta_stage_tags(trimmed);
                                        leading_buf.clear();
                                        leading_resolved = true;
                                        if !stripped.is_empty() {
                                            emit_clean_chunk(
                                                &stripped,
                                                &mut sentence_buf,
                                                &mut sent_first_chunk,
                                            );
                                        }
                                        return;
                                    } else if trimmed.len() < 18 {
                                        // Hold briefly until closing `]` arrives so `[spoken]` never leaks!
                                        return;
                                    }
                                }
                                let flushed = std::mem::take(&mut leading_buf);
                                leading_resolved = true;
                                emit_clean_chunk(&flushed, &mut sentence_buf, &mut sent_first_chunk);
                                return;
                            }
                            emit_clean_chunk(delta, &mut sentence_buf, &mut sent_first_chunk);
                        },
                    )
                    .await;
                if !leading_buf.is_empty() && !saw_silent_prefix {
                    let flushed = crate::voice::strip_meta_stage_tags(&leading_buf);
                    if !flushed.trim().is_empty() {
                        emit_clean_chunk(&flushed, &mut sentence_buf, &mut sent_first_chunk);
                    }
                }
                if speculative_tts
                    && !saw_silent_prefix
                    && !voice_ref.is_turn_cancelled(turn_gen)
                    && !client_cancelled()
                {
                    let rem = crate::voice::strip_emojis(&crate::voice::strip_meta_stage_tags(
                        sentence_buf.trim(),
                    ))
                    .trim()
                    .to_string();
                    if !rem.is_empty() && !rem.eq_ignore_ascii_case("[silent]") {
                        let _ = tts_tx.send(rem);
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
                    if voice_ref.is_turn_cancelled(turn_gen) || client_cancelled() {
                        break;
                    }
                    if let Ok(Some(chunk_id)) = voice_ref.synthesize_chunk_for_turn(&sentence, turn_gen).await {
                        if voice_ref.is_turn_cancelled(turn_gen) || client_cancelled() {
                            break;
                        }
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
            let (assistant_msg, tokens) = match llm_res {
                Ok(pair) => pair,
                Err(_e) if self.voice.is_turn_cancelled(turn_gen) || client_cancelled() => {
                    return Ok(String::new());
                }
                Err(e) => return Err(e),
            };

            if self.voice.is_turn_cancelled(turn_gen) || client_cancelled() {
                return Ok(String::new());
            }

            self.accumulated_tokens += tokens;
            let tool_calls = assistant_msg.tool_calls.clone().unwrap_or_default();
            let raw_orig = assistant_msg.content.clone().unwrap_or_default();
            let raw_no_meta = crate::voice::strip_meta_stage_tags(&raw_orig);
            let raw_content = if stream_voice_chunks {
                crate::voice::strip_emojis(&raw_no_meta)
            } else {
                raw_no_meta
            };
            let is_silent_reply = {
                let t = raw_content.trim();
                t.is_empty() || t.eq_ignore_ascii_case("[silent]")
            };
            // If the model emitted empty or ONLY a hallucinated tag like `[spoken]` without running tools,
            // nudge it once cleanly so neither voice nor text chat ever drops a reply!
            if is_silent_reply
                && tool_calls.is_empty()
                && !did_action_tools
                && !retried_empty
            {
                retried_empty = true;
                self.messages.push(ChatMessage {
                    role: "user".to_string(),
                    content: "Answer my last message directly in plain words. Do not output empty text or bracket tags like [spoken] or [silent].".to_string(),
                    tool_calls_req: None,
                    tool_call_id: None,
                    _unused: None,
                });
                continue;
            }
            let content_str = if is_silent_reply {
                if !stream_voice_chunks && tool_calls.is_empty() {
                    // Only allow empty silent completion on Telegram itself when a Telegram media tool already answered!
                    // On Mac/Remote text chat, ALWAYS emit a visible confirmation so Monitor never vanishes into Telegram.
                    if channel.is_telegram() && did_telegram_media {
                        String::new()
                    } else {
                        let fallback = if did_telegram_media {
                            "Sent on Telegram.".to_string()
                        } else if did_action_tools {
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
                if self.should_rebirth() {
                    let _ = self.rebirth_memory().await;
                }
                return Ok(content_str);
            }

            // Fast path: if Monitor's ONLY tool call is `speak(text)`, speak & finish in 1 round-trip!
            let only_speak = tool_calls.len() == 1 && tool_calls[0].function.name == "speak";
            for tc in tool_calls {
                if self.voice.is_turn_cancelled(turn_gen) || client_cancelled() {
                    return Ok(String::new());
                }
                if tc.function.name == "speak" {
                    let args: Value = serde_json::from_str(&tc.function.arguments).unwrap_or(json!({}));
                    let raw_spoken = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
                    let spoken = crate::voice::strip_emojis(&crate::voice::strip_meta_stage_tags(raw_spoken))
                        .trim()
                        .to_string();
                    if !spoken.is_empty() {
                        on_event(StreamEvent::Delta(spoken.clone()));
                        if stream_voice_chunks && !self.voice.is_turn_cancelled(turn_gen) && !client_cancelled() {
                            if let Ok(Some(chunk_id)) = self.voice.synthesize_chunk_for_turn(&spoken, turn_gen).await {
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
                if tc.function.name.starts_with("telegram_") && tc.function.name != "telegram_read_recent" {
                    did_telegram_media = true;
                }
                on_event(StreamEvent::Tool(tc.function.name.clone()));
                let args: Value = serde_json::from_str(&tc.function.arguments).unwrap_or(json!({}));
                // Guard against duplicate stateful toggle/tab actions within the SAME user turn
                // (e.g. pressing Space/K twice and unpausing YouTube, or opening 2+ empty browser tabs).
                let dup_sig = if !user_wants_repeat {
                    duplicate_action_signature(&tc.function.name, &args)
                } else {
                    None
                };
                let output = if let Some(sig) = dup_sig {
                    if !executed_toggle_sigs.insert(sig.clone()) {
                        format!(
                            "Blocked duplicate action `{sig}` in this same turn: already executed once. Do NOT repeat toggle keys (like play/pause) or open extra empty tabs—assume the first execution worked and reply to the user."
                        )
                    } else {
                        self.execute_tool(&tc.function.name, &args, gate).await
                    }
                } else {
                    self.execute_tool(&tc.function.name, &args, gate).await
                };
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
        if name == "use_skill" || name == "enter_mode" {
            let raw = args
                .get("skill")
                .or_else(|| args.get("mode"))
                .and_then(|v| v.as_str())
                .unwrap_or("");
            let Some(skill) = SpecialistSkill::from_slug(raw) else {
                return format!(
                    "Unknown Specialised Skill `{raw}`. Use one of: dictation, browser, files, sandbox, schedule, mail."
                );
            };
            let previous = self.active_skill.replace(skill);
            let loaded = modes::apply_skill_tools(&mut self.loaded_tools, Some(skill));
            self.rebuild_system_message();
            let switched = match previous {
                Some(p) if p != skill => format!(" (replaced `{}`)", p.slug()),
                _ => String::new(),
            };
            return format!(
                "Activated {} (`{}`){switched}. Playbook is now in your instructions; tools ready: {}.",
                skill.title(),
                skill.slug(),
                loaded.join(", ")
            );
        }
        if name == "exit_skill" || name == "exit_mode" {
            let Some(prev) = self.active_skill.take() else {
                return "No Specialised Skill was active.".to_string();
            };
            modes::apply_skill_tools(&mut self.loaded_tools, None);
            self.rebuild_system_message();
            return format!("Exited `{}` Specialised Skill; its playbook and tools are unloaded.", prev.slug());
        }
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
            }
        }
        // Non-destructive: roll older turns into the checkpoint but keep the recent window,
        // the active conversation, and the active Focus Mode intact.
        self.compact_working_context(true).await;
        self.accumulated_tokens = 0;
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
        .turn_streaming_on_channel(prompt, TurnChannel::Pulse, &gate, |ev| {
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

/// Returns true when the user's utterance refers to their live screen or interacting with a visible app,
/// triggering a fresh ~120ms local ScreenCaptureKit + Apple Vision snapshot so small models NEVER hallucinate stale screens.
fn needs_live_screen_grounding(input: &str) -> bool {
    let low = input.to_ascii_lowercase();
    const CUES: &[&str] = &[
        "screen",
        "what do you see",
        "can you see",
        "do you see",
        "looking at",
        "what's open",
        "what is open",
        "which app",
        "what app",
        "click",
        "tap ",
        "press ",
        "scroll",
        "hover",
        "drag ",
        "button",
        "window",
        "calculator",
        "use that app",
        "use the app",
        "on my mac",
        "frontmost",
        "dock",
    ];
    CUES.iter().any(|c| low.contains(c))
}

async fn fetch_live_screen_grounding() -> Option<String> {
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(3))
        .build()
        .ok()?;
    let resp = http
        .get(format!("{}/screen-elements", crate::tools::NATIVE_BRIDGE_URL))
        .send()
        .await
        .ok()?;
    if !resp.status().is_success() {
        return None;
    }
    let body = resp.text().await.ok()?;
    let trimmed = body.trim();
    if trimmed.is_empty() || trimmed.starts_with("Error:") {
        return None;
    }
    Some(truncate(trimmed, 2200))
}

/// Returns a canonical deduplication key for stateful toggle / tab-spawning / same-spot-click
/// actions that should NEVER execute twice inside a single user turn (prevents double play/pause
/// unpausing YouTube and multiple accidental blank browser tabs).
fn duplicate_action_signature(tool_name: &str, args: &Value) -> Option<String> {
    match tool_name {
        "mac_browser" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
            if act == "new_tab" {
                return Some("browser:new_tab".to_string());
            }
            if act == "open_url" {
                let u = args
                    .get("url")
                    .or_else(|| args.get("query"))
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                if !u.is_empty() {
                    return Some(format!("browser:open_url:{u}"));
                }
            }
            None
        }
        "mac_screen_act" => {
            let act = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
            if act == "hotkey" {
                let key = args
                    .get("text")
                    .and_then(|v| v.as_str())
                    .unwrap_or("")
                    .trim()
                    .to_ascii_lowercase();
                if matches!(key.as_str(), "space" | "k" | "m" | "f" | "cmd+t" | "cmd+n") {
                    return Some(format!("hotkey:{key}"));
                }
            } else if act == "click" {
                if let Some(eid) = args
                    .get("element_id")
                    .and_then(|v| v.as_str())
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                {
                    return Some(format!("click:el:{}", eid.to_ascii_uppercase()));
                }
                let x = args.get("x").and_then(|v| v.as_f64()).unwrap_or(-1.0);
                let y = args.get("y").and_then(|v| v.as_f64()).unwrap_or(-1.0);
                if x >= 0.0 && y >= 0.0 {
                    // Bucket coordinates to 20px grid so clicking the exact same button/video player twice in 1 turn is blocked
                    return Some(format!("click:{},{}", (x as i64) / 20, (y as i64) / 20));
                }
            }
            None
        }
        _ => None,
    }
}

fn estimate_tokens(s: &str) -> usize {
    // Conservative (~3 chars/token) so Devanagari and code never overflow small windows.
    s.chars().count() / 3 + 1
}

fn msg_tokens(m: &ChatMessage) -> usize {
    let calls = m
        .tool_calls_req
        .as_ref()
        .map(|c| c.iter().map(|t| estimate_tokens(&t.arguments.to_string()) + 8).sum())
        .unwrap_or(0);
    estimate_tokens(&m.content) + calls + 4
}

fn one_line(s: &str, max_chars: usize) -> String {
    let flat = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if flat.chars().count() <= max_chars {
        flat
    } else {
        let head: String = flat.chars().take(max_chars).collect();
        format!("{head}…")
    }
}

/// Compacts bulky tool outputs that are older than the trailing `fresh_window` messages.
fn trim_stale_tool_outputs(messages: &mut [ChatMessage], fresh_window: usize) {
    const MARK: &str = "…[compacted earlier tool output]";
    let cutoff = messages.len().saturating_sub(fresh_window);
    for m in messages.iter_mut().take(cutoff) {
        if m.role == "tool" && m.content.chars().count() > 360 && !m.content.ends_with(MARK) {
            let head: String = m.content.chars().take(260).collect();
            m.content = format!("{head} {MARK}");
        }
    }
}

/// Picks where to cut older history: a `user` message boundary (so no tool result is ever
/// orphaned from its call) that keeps at least `keep_recent` trailing messages verbatim.
fn choose_roll_split(messages: &[ChatMessage], keep_recent: usize) -> Option<usize> {
    let target = messages.len().checked_sub(keep_recent)?;
    (2..=target).rev().find(|&i| messages[i].role == "user")
}

/// Turns rolled-out messages into terse, factual digest lines (no LLM call, zero latency).
fn extract_checkpoint_lines(messages: &[ChatMessage]) -> Vec<String> {
    let mut out = Vec::new();
    for m in messages {
        match m.role.as_str() {
            "user" => {
                let body = m.content.trim();
                if !body.is_empty() && !body.starts_with("Please respond directly to my last message") {
                    out.push(format!("- User: {}", one_line(body, 180)));
                }
            }
            "assistant" => {
                if let Some(calls) = m.tool_calls_req.as_ref().filter(|c| !c.is_empty()) {
                    let names: Vec<&str> = calls.iter().map(|c| c.name.as_str()).collect();
                    out.push(format!("- You used: {}", names.join(", ")));
                }
                let body = m.content.trim();
                if !body.is_empty() && !body.eq_ignore_ascii_case("[silent]") {
                    out.push(format!("- You: {}", one_line(body, 180)));
                }
            }
            "tool" => {
                let body = m.content.trim();
                if !body.is_empty() && body != "Spoken aloud." {
                    out.push(format!("  -> {}", one_line(body, 90)));
                }
            }
            _ => {}
        }
    }
    out
}

/// Appends new digest lines to the existing checkpoint, trimming the oldest lines past `max_chars`.
fn merge_checkpoint(existing: Option<&str>, new_lines: &[String], max_chars: usize) -> String {
    let mut lines: Vec<String> = existing
        .map(|e| e.lines().map(String::from).collect())
        .unwrap_or_default();
    lines.extend(new_lines.iter().cloned());
    let mut total: usize = lines.iter().map(|l| l.chars().count() + 1).sum();
    let mut start = 0;
    while total > max_chars && start < lines.len() {
        total -= lines[start].chars().count() + 1;
        start += 1;
    }
    lines[start..].join("\n")
}

pub fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars).collect();
        format!("{head}\n...[truncated]")
    }
}

/// Stacks TTS generation cleanly on full sentence boundaries (`.`, `?`, `!`, `।`, `\n`) so
/// neural voices like Chatterbox Turbo preserve natural human cadence, breathing, and emotions
/// (`[laugh]`, `[chuckle]`, `[sigh]`) while the next sentence synthesises concurrently in the queue.
/// Falls back to a natural clause break (`,`, `;`, `—`) ONLY when a single sentence is genuinely long.
fn find_speech_chunk(buf: &str, is_first_chunk: bool) -> Option<usize> {
    // Wait until we have enough characters to catch `[silent]` and avoid tiny 1-word fragments
    let min_sentence_chars = if is_first_chunk { 12 } else { 18 };
    if buf.len() < min_sentence_chars {
        return None;
    }

    let mut in_brackets = false;
    let mut first_long_clause: Option<usize> = None;
    let clause_min = if is_first_chunk { 78 } else { 115 };

    for (idx, ch) in buf.char_indices() {
        if ch == '[' {
            in_brackets = true;
        } else if ch == ']' {
            in_brackets = false;
        }
        if in_brackets || idx < min_sentence_chars {
            continue;
        }
        let end = idx + ch.len_utf8();
        let rest = &buf[end..];
        let at_word_edge = rest.is_empty() || rest.starts_with(' ') || rest.starts_with('\n');

        // 1. Primary split: complete sentence (full-stop, question mark, exclamation, Devanagari danda, or newline)
        if ch == '\n' {
            return Some(end);
        }
        if matches!(ch, '.' | '?' | '!' | '।') && at_word_edge {
            // Avoid splitting abbreviations like "e.g." or decimals like "3.5"
            let prev = buf[..idx].chars().next_back().unwrap_or(' ');
            let next_ch = rest.trim_start().chars().next();
            let looks_like_decimal = prev.is_ascii_digit() && rest.chars().next().map(|c| c.is_ascii_digit()).unwrap_or(false);
            let is_abbrev = ch == '.' && buf[..idx].ends_with("e.g") || buf[..idx].ends_with("i.e") || buf[..idx].ends_with("Mr") || buf[..idx].ends_with("Dr");
            if !looks_like_decimal && !is_abbrev && next_ch != Some('.') {
                return Some(end);
            }
        }

        // 2. Clause fallback ONLY if a single sentence is genuinely long (>= 78 chars first / >= 115 chars later)
        if first_long_clause.is_none()
            && idx >= clause_min
            && matches!(ch, ',' | ';' | ':' | '—' | '–')
            && at_word_edge
        {
            first_long_clause = Some(end);
        }
    }

    first_long_clause
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_chunk_stacks_full_sentences_and_breaks_only_long_clauses() {
        // Complete first sentence flushes cleanly at the full-stop (never chopping mid-sentence!)
        let two_sentences =
            "Haha [laugh] that was actually brilliant! Now let me check your calendar for tomorrow.";
        let end = find_speech_chunk(two_sentences, true).expect("should flush complete first sentence");
        assert_eq!(&two_sentences[..end], "Haha [laugh] that was actually brilliant!");

        // Short mid-sentence text without punctuation waits for the sentence to finish (no word-by-word chopping)
        let partial = "I checked your Telegram messages from this afternoon";
        assert!(find_speech_chunk(partial, true).is_none());

        // Long single sentence still streaming (no full-stop yet) breaks cleanly at a comma once past threshold
        let long_clause = "I checked your Downloads folder and sorted every single screenshot by date and project, and now everything is looking super neat";
        let c_end = find_speech_chunk(long_clause, true).expect("should break long sentence at comma");
        assert!(long_clause[..c_end].ends_with(','));
    }

    fn msg(role: &str, content: &str) -> ChatMessage {
        ChatMessage {
            role: role.to_string(),
            content: content.to_string(),
            tool_calls_req: None,
            tool_call_id: None,
            _unused: None,
        }
    }

    #[test]
    fn stale_tool_outputs_compact_but_fresh_ones_stay_intact() {
        let big = "x".repeat(5000);
        let mut msgs = vec![msg("system", "sys"), msg("user", "see screen"), msg("tool", &big)];
        for _ in 0..6 {
            msgs.push(msg("assistant", "ok"));
        }
        msgs.push(msg("tool", &big));
        trim_stale_tool_outputs(&mut msgs, 6);
        assert!(msgs[2].content.len() < 400 && msgs[2].content.contains("compacted"));
        assert_eq!(msgs.last().unwrap().content.len(), 5000);
        // Idempotent
        let before = msgs[2].content.clone();
        trim_stale_tool_outputs(&mut msgs, 6);
        assert_eq!(msgs[2].content, before);
    }

    #[test]
    fn rolling_split_lands_on_user_boundary_and_keeps_recent_window() {
        let mut msgs = vec![msg("system", "sys")];
        for i in 0..10 {
            msgs.push(msg("user", &format!("question {i}")));
            msgs.push(msg("assistant", &format!("answer {i}")));
            msgs.push(msg("tool", "Opened Safari"));
        }
        let split = choose_roll_split(&msgs, KEEP_RECENT_MESSAGES).expect("split");
        assert_eq!(msgs[split].role, "user");
        assert!(msgs.len() - split >= KEEP_RECENT_MESSAGES);

        let lines = extract_checkpoint_lines(&msgs[1..split]);
        assert!(lines.iter().any(|l| l.contains("question 0")));
        assert!(lines.iter().any(|l| l.contains("Opened Safari")));

        let merged = merge_checkpoint(Some("- User: very old"), &lines, 120);
        assert!(merged.chars().count() <= 120);
        assert!(!merged.contains("very old"), "oldest lines drop first");

        // Too short to roll: nothing to split.
        assert!(choose_roll_split(&msgs[..5], KEEP_RECENT_MESSAGES).is_none());
    }

    #[test]
    fn duplicate_action_guard_catches_double_play_pause_and_tab_spam() {
        assert_eq!(
            duplicate_action_signature("mac_screen_act", &json!({"action": "hotkey", "text": "space"})),
            Some("hotkey:space".to_string())
        );
        assert_eq!(
            duplicate_action_signature("mac_screen_act", &json!({"action": "hotkey", "text": "k"})),
            Some("hotkey:k".to_string())
        );
        assert_eq!(
            duplicate_action_signature("mac_browser", &json!({"action": "new_tab"})),
            Some("browser:new_tab".to_string())
        );
        assert_eq!(
            duplicate_action_signature("mac_screen_act", &json!({"action": "click", "x": 505, "y": 310})),
            duplicate_action_signature("mac_screen_act", &json!({"action": "click", "x": 512, "y": 315}))
        );
        // Scrolling and typing remain repeatable!
        assert_eq!(
            duplicate_action_signature("mac_screen_act", &json!({"action": "scroll", "dy": -400})),
            None
        );
    }

    #[test]
    fn safe_command_filter() {
        assert!(is_safe_command("git status"));
        assert!(is_safe_command("ls -la /tmp"));
        assert!(is_safe_command("gh pr list"));
        assert!(!is_safe_command("ls && rm -rf /tmp/foo"));
        assert!(!is_safe_command("rm -rf /tmp/foo"));
    }
}
