use crate::aiplug::{AiplugClient, AiplugToolCall, ChatMessage};
use crate::config::{home_dir, import_markdown_dir, load_memory_bundle, Config};
use crate::gatekeeper::ApprovalHub;
use crate::mcp::McpManager;
use crate::pulse::{self, PulseJob, PulseSchedule};
use crate::voice::VoiceEngine;
use anyhow::Result;
use chrono::Utc;
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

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
    /// Interactive terminal confirmation (`[y/N]`) for non-safe commands.
    CliPrompt,
    /// Live async approval queue (Web UI / Mac Menu Bar / Telegram `/approve`), or auto-pass when Autopilot is toggled on.
    AsyncQueue(ApprovalHub),
    /// Full hands-free machine autopilot.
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
    mcp: McpManager,
    messages: Vec<ChatMessage>,
    accumulated_tokens: usize,
}

impl AgentSession {
    pub fn new(cfg: Config, voice: VoiceEngine) -> Result<Self> {
        let client = AiplugClient::from_config(&cfg);
        let mcp = McpManager::start(&cfg.mcp_servers);
        let mut session = Self {
            cfg,
            client,
            voice,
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
            "You are {}, a blazing-fast local personal AI autopilot running natively on Ghazi's macOS machine.\n\
             Keep answers concise, sharp, and action-oriented. Use your tools to inspect or edit files, \
             run commands, manage macOS apps/notifications/clipboard/shortcuts, schedule background Pulse jobs, \
             and keep working memory up to date.\n\n{}",
            self.cfg.agent_name, mem_bundle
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

    /// Streams tokens live and speaks completed sentences immediately as they stream in,
    /// allowing human barge-in (`VoiceEngine::interrupt`) mid-response.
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

        self.messages.push(ChatMessage {
            role: "user".to_string(),
            content: user_input.to_string(),
            tool_calls_req: None,
            tool_call_id: None,
            _unused: None,
        });

        let tools = self.combined_tool_definitions();
        for _step in 0..10 {
            let mut sentence_buf = String::new();
            let mut ready_sentences: Vec<String> = Vec::new();
            let voice_handle = self.voice.clone();

            let (assistant_msg, tokens) = self
                .client
                .chat_streaming(&self.messages, Some(&tools), |delta| {
                    on_event(StreamEvent::Delta(delta.to_string()));
                    if should_speak {
                        sentence_buf.push_str(delta);
                        while let Some(idx) = find_sentence_break(&sentence_buf) {
                            let piece = sentence_buf[..=idx].trim().to_string();
                            sentence_buf.drain(..=idx);
                            if piece.len() >= 3 {
                                ready_sentences.push(piece.clone());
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
        let mut arr = builtin_tool_definitions();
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

        match name {
            "run_shell" => {
                let cmd = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
                if cmd.is_empty() {
                    return "Error: missing `command`".to_string();
                }
                if !check_gate(cmd, is_safe_command(cmd), gate).await {
                    return format!("Denied by Gatekeeper: `{cmd}`");
                }
                match Command::new("sh").arg("-c").arg(cmd).output() {
                    Ok(out) => {
                        let mut combined = String::from_utf8_lossy(&out.stdout).to_string();
                        let err = String::from_utf8_lossy(&out.stderr);
                        if !err.trim().is_empty() {
                            combined.push_str("\n[stderr]\n");
                            combined.push_str(&err);
                        }
                        if combined.trim().is_empty() {
                            format!("(exit {})", out.status.code().unwrap_or(0))
                        } else {
                            truncate(&combined, 6000)
                        }
                    }
                    Err(e) => format!("Execution failed: {e}"),
                }
            }
            "read_file" => {
                let path = expand_tilde(args.get("path").and_then(|v| v.as_str()).unwrap_or(""));
                match fs::read_to_string(&path) {
                    Ok(content) => truncate(&content, 10_000),
                    Err(e) => format!("Read error ({path}): {e}"),
                }
            }
            "write_file" => {
                let path = expand_tilde(args.get("path").and_then(|v| v.as_str()).unwrap_or(""));
                let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
                if !check_gate(&format!("write_file -> {path}"), is_in_freewill_home(&path), gate).await {
                    return format!("Denied by Gatekeeper: write `{path}`");
                }
                if let Some(parent) = Path::new(&path).parent() {
                    let _ = fs::create_dir_all(parent);
                }
                match fs::write(&path, content) {
                    Ok(_) => format!("Wrote {} bytes to {path}", content.len()),
                    Err(e) => format!("Write error: {e}"),
                }
            }
            "edit_file" => {
                let path = expand_tilde(args.get("path").and_then(|v| v.as_str()).unwrap_or(""));
                let target = args.get("target").and_then(|v| v.as_str()).unwrap_or("");
                let replacement = args.get("replacement").and_then(|v| v.as_str()).unwrap_or("");
                if target.is_empty() {
                    return "Error: `target` must not be empty".to_string();
                }
                if !check_gate(&format!("edit_file -> {path}"), is_in_freewill_home(&path), gate).await {
                    return format!("Denied by Gatekeeper: edit `{path}`");
                }
                let Ok(existing) = fs::read_to_string(&path) else {
                    return format!("Could not read `{path}`");
                };
                if !existing.contains(target) {
                    return format!("Target snippet not found in `{path}`");
                }
                let updated = existing.replacen(target, replacement, 1);
                match fs::write(&path, updated) {
                    Ok(_) => format!("Edited `{path}`"),
                    Err(e) => format!("Write error: {e}"),
                }
            }
            "update_memory" => {
                let content = args.get("markdown").and_then(|v| v.as_str()).unwrap_or("");
                let topic = args.get("topic").and_then(|v| v.as_str());
                let Ok(root) = home_dir() else {
                    return "Could not resolve ~/.freewill".to_string();
                };
                let dest = if let Some(t) = topic {
                    let clean: String = t
                        .chars()
                        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
                        .collect();
                    root.join("memory").join(format!("{clean}.md"))
                } else {
                    root.join("memory.md")
                };
                if let Some(p) = dest.parent() {
                    let _ = fs::create_dir_all(p);
                }
                match fs::write(&dest, content) {
                    Ok(_) => format!("Saved memory to {}", dest.display()),
                    Err(e) => format!("Write error: {e}"),
                }
            }
            "schedule_pulse" => {
                let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("job");
                let prompt = args.get("prompt").and_then(|v| v.as_str()).map(String::from);
                let command = args.get("command").and_then(|v| v.as_str()).map(String::from);
                let cron = args.get("cron").and_then(|v| v.as_str());
                let interval_secs = args.get("interval_secs").and_then(|v| v.as_u64());
                let schedule = if let Some(expr) = cron {
                    PulseSchedule::Cron {
                        expr: expr.to_string(),
                    }
                } else {
                    PulseSchedule::Interval {
                        seconds: interval_secs.unwrap_or(3600),
                    }
                };
                let job = PulseJob {
                    id: id.to_string(),
                    schedule,
                    command,
                    prompt,
                    alert_agent: true,
                    last_run: None,
                };
                match pulse::add_job(job) {
                    Ok(_) => format!("Scheduled pulse job `{id}`"),
                    Err(e) => format!("Failed to save pulse job: {e}"),
                }
            }
            "mac_control" => {
                let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
                let value = args.get("value").and_then(|v| v.as_str()).unwrap_or("");
                let title = args.get("title").and_then(|v| v.as_str()).unwrap_or("Freewill");
                match action {
                    "speak" => {
                        speak_macos(value);
                        "Speaking via macOS voice".to_string()
                    }
                    "notify" => {
                        let script = format!(
                            "display notification {:?} with title {:?}",
                            value, title
                        );
                        let _ = Command::new("osascript").arg("-e").arg(script).output();
                        "Notification sent".to_string()
                    }
                    "clipboard_get" => Command::new("pbpaste")
                        .output()
                        .map(|o| truncate(&String::from_utf8_lossy(&o.stdout), 4000))
                        .unwrap_or_else(|e| format!("pbpaste error: {e}")),
                    "clipboard_set" => {
                        if let Ok(mut child) = Command::new("pbcopy").stdin(Stdio::piped()).spawn() {
                            if let Some(mut stdin) = child.stdin.take() {
                                use std::io::Write;
                                let _ = stdin.write_all(value.as_bytes());
                            }
                            let _ = child.wait();
                            "Copied to clipboard".to_string()
                        } else {
                            "Failed running pbcopy".to_string()
                        }
                    }
                    "open" => {
                        if !check_gate(&format!("open {value}"), false, gate).await {
                            return "Denied by Gatekeeper".to_string();
                        }
                        match Command::new("open").arg(value).status() {
                            Ok(_) => format!("Opened `{value}`"),
                            Err(e) => format!("open error: {e}"),
                        }
                    }
                    "shortcut" => {
                        if !check_gate(&format!("shortcuts run {value}"), false, gate).await {
                            return "Denied by Gatekeeper".to_string();
                        }
                        match Command::new("shortcuts").args(["run", value]).output() {
                            Ok(o) => String::from_utf8_lossy(&o.stdout).trim().to_string(),
                            Err(e) => format!("shortcuts error: {e}"),
                        }
                    }
                    "osascript" => {
                        if !check_gate(&format!("osascript: {value}"), false, gate).await {
                            return "Denied by Gatekeeper".to_string();
                        }
                        match Command::new("osascript").arg("-e").arg(value).output() {
                            Ok(out) => {
                                let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
                                if s.is_empty() {
                                    String::from_utf8_lossy(&out.stderr).trim().to_string()
                                } else {
                                    s
                                }
                            }
                            Err(e) => format!("osascript error: {e}"),
                        }
                    }
                    _ => format!("Unknown mac_control action `{action}`"),
                }
            }
            _ => format!("Unknown tool: {name}"),
        }
    }

    fn should_rebirth(&self) -> bool {
        let limit = (self.cfg.max_context_tokens * self.cfg.rebirth_threshold_pct) / 100;
        self.accumulated_tokens >= limit
    }

    /// 80% rule from memoryblock: distill session into ~/.freewill/memory.md and reset context.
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

fn is_in_freewill_home(path: &str) -> bool {
    home_dir()
        .ok()
        .and_then(|h| h.to_str().map(|s| path.starts_with(s)))
        .unwrap_or(false)
}

fn expand_tilde(path: &str) -> String {
    if let Some(rest) = path.strip_prefix("~/") {
        if let Some(h) = dirs::home_dir() {
            return h.join(rest).to_string_lossy().to_string();
        }
    }
    path.to_string()
}

async fn check_gate(action_desc: &str, is_safe: bool, gate: &GatePolicy) -> bool {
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

pub fn speak_macos(text: &str) {
    let clean = text.replace(['*', '`', '#'], "");
    let _ = Command::new("say").arg(truncate(&clean, 600)).spawn();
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

fn truncate(s: &str, max_chars: usize) -> String {
    if s.chars().count() <= max_chars {
        s.to_string()
    } else {
        let head: String = s.chars().take(max_chars).collect();
        format!("{head}\n...[truncated]")
    }
}

fn builtin_tool_definitions() -> Vec<Value> {
    vec![
        json!({
            "name": "run_shell",
            "description": "Execute a local shell command on macOS (read-only commands auto-run; mutating commands go through Gatekeeper).",
            "parameters": {
                "type": "object",
                "properties": {
                    "command": { "type": "string" }
                },
                "required": ["command"]
            }
        }),
        json!({
            "name": "read_file",
            "description": "Read a local UTF-8 file from disk (`~/` is supported).",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" }
                },
                "required": ["path"]
            }
        }),
        json!({
            "name": "write_file",
            "description": "Create or overwrite a UTF-8 file on disk.",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "content": { "type": "string" }
                },
                "required": ["path", "content"]
            }
        }),
        json!({
            "name": "edit_file",
            "description": "Replace an exact target snippet inside an existing file.",
            "parameters": {
                "type": "object",
                "properties": {
                    "path": { "type": "string" },
                    "target": { "type": "string" },
                    "replacement": { "type": "string" }
                },
                "required": ["path", "target", "replacement"]
            }
        }),
        json!({
            "name": "update_memory",
            "description": "Save persistent markdown memory into ~/.freewill/memory.md (or ~/.freewill/memory/<topic>.md when `topic` is given).",
            "parameters": {
                "type": "object",
                "properties": {
                    "markdown": { "type": "string" },
                    "topic": { "type": "string", "description": "Optional note slug, e.g. 'goals' or 'today'" }
                },
                "required": ["markdown"]
            }
        }),
        json!({
            "name": "schedule_pulse",
            "description": "Schedule a recurring background reminder, shell check, or briefing in PulseEngine (cron or interval_secs).",
            "parameters": {
                "type": "object",
                "properties": {
                    "id": { "type": "string" },
                    "prompt": { "type": "string" },
                    "command": { "type": "string", "description": "Optional lightweight shell command whose output feeds the alert" },
                    "cron": { "type": "string", "description": "5-field UTC cron expression, e.g. '30 3 * * *'" },
                    "interval_secs": { "type": "integer" }
                },
                "required": ["id", "prompt"]
            }
        }),
        json!({
            "name": "mac_control",
            "description": "Native macOS device control: speak text aloud, send desktop notifications, read/write clipboard, open apps/URLs, run Shortcuts, or execute AppleScript.",
            "parameters": {
                "type": "object",
                "properties": {
                    "action": {
                        "type": "string",
                        "enum": ["speak", "notify", "clipboard_get", "clipboard_set", "open", "shortcut", "osascript"]
                    },
                    "value": { "type": "string", "description": "Text, app/URL, Shortcut name, or AppleScript source" },
                    "title": { "type": "string", "description": "Optional notification title" }
                },
                "required": ["action"]
            }
        }),
    ]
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
