use crate::agents::AgentRegistry;
use crate::config::{home_dir, Config};
use crate::conversations;
use crate::engine::{check_gate, is_safe_command, truncate, GatePolicy};
use crate::gatekeeper::PermissionGroup;
use crate::memory;
use crate::pulse::{self, PulseJob, PulseSchedule};
use crate::telegram;
use crate::voice::VoiceEngine;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolScope {
    MonitorOnly,
    Shared,
    AgentOnly,
}

pub struct ToolCatalogEntry {
    pub name: &'static str,
    pub scope: ToolScope,
    pub summary: &'static str,
}

/// Complete catalog of built-in tools with their role scope and short 1-line descriptions.
/// Only this compact directory is placed in the system prompt; full JSON schemas are loaded
/// on demand via `load_tools`.
pub const TOOL_CATALOG: &[ToolCatalogEntry] = &[
    // Monitor-only orchestration & user-facing capabilities
    ToolCatalogEntry {
        name: "speak",
        scope: ToolScope::MonitorOnly,
        summary: "Speak a short message aloud to the user during voice mode (only use when a spoken reply or clarification is actually helpful; stay silent for pure actions)",
    },
    ToolCatalogEntry {
        name: "spawn_agent",
        scope: ToolScope::MonitorOnly,
        summary: "Deploy a dedicated background agent named by its role (e.g. 'Search Agent', 'Repo Auditor'); auto-dissolves on completion unless kept alive",
    },
    ToolCatalogEntry {
        name: "list_agents",
        scope: ToolScope::MonitorOnly,
        summary: "Check live status, one-line reports, outputs, and memory suggestions from all agents",
    },
    ToolCatalogEntry {
        name: "message_agent",
        scope: ToolScope::MonitorOnly,
        summary: "Send a follow-up task to a kept-alive agent in its existing context",
    },
    ToolCatalogEntry {
        name: "dissolve_agent",
        scope: ToolScope::MonitorOnly,
        summary: "De-assign and dissolve an agent when its work is no longer needed",
    },
    ToolCatalogEntry {
        name: "rename_conversation",
        scope: ToolScope::MonitorOnly,
        summary: "Update the current (or specified) conversation title based on context or user request",
    },
    ToolCatalogEntry {
        name: "list_conversations",
        scope: ToolScope::MonitorOnly,
        summary: "List chat and voice conversations with turn counts, archive state, and summary status",
    },
    ToolCatalogEntry {
        name: "archive_conversation",
        scope: ToolScope::MonitorOnly,
        summary: "Archive or restore a conversation by ID without altering its messages",
    },
    ToolCatalogEntry {
        name: "delete_conversation",
        scope: ToolScope::MonitorOnly,
        summary: "Remove a broken, empty, or half-started conversation by ID",
    },
    ToolCatalogEntry {
        name: "set_conversation_kind",
        scope: ToolScope::MonitorOnly,
        summary: "Move a conversation between 'voice' and 'chat' groups (e.g. promote a voice thread)",
    },
    ToolCatalogEntry {
        name: "save_conversation_summary",
        scope: ToolScope::MonitorOnly,
        summary: "Store a concise bullet search summary on a conversation for fast future search",
    },
    ToolCatalogEntry {
        name: "memory_add",
        scope: ToolScope::MonitorOnly,
        summary: "Create a dated diary memory entry (Monitor-only write access)",
    },
    ToolCatalogEntry {
        name: "memory_edit",
        scope: ToolScope::MonitorOnly,
        summary: "Edit an existing dated diary memory entry by ID (Monitor-only)",
    },
    ToolCatalogEntry {
        name: "memory_delete",
        scope: ToolScope::MonitorOnly,
        summary: "Remove an outdated diary memory entry by ID (Monitor-only)",
    },
    ToolCatalogEntry {
        name: "write_file",
        scope: ToolScope::MonitorOnly,
        summary: "Create or overwrite a local file (requires permission approval)",
    },
    ToolCatalogEntry {
        name: "edit_file",
        scope: ToolScope::MonitorOnly,
        summary: "Patch exact text inside a local file (requires permission approval)",
    },
    ToolCatalogEntry {
        name: "mac_screen_act",
        scope: ToolScope::MonitorOnly,
        summary: "Control macOS cursor & input: move/hover (e.g. reveal hidden Dock), click, double_click, right_click, drag, scroll, type, hotkey, or open_url",
    },
    ToolCatalogEntry {
        name: "mac_dictate",
        scope: ToolScope::MonitorOnly,
        summary: "Live dictation & surgical focused-input editing (`inspect_field`, `insert`, `replace_all`, `replace_segment`, `replace_selection`, `undo_edit`)",
    },
    ToolCatalogEntry {
        name: "mac_browser",
        scope: ToolScope::MonitorOnly,
        summary: "Default-browser-first web search, URL opening, tab switching, address bar & in-page find",
    },
    ToolCatalogEntry {
        name: "safe_files",
        scope: ToolScope::MonitorOnly,
        summary: "Headless safe file manager (`list`, `stats`, `mkdir`, `move`, `rename`, `copy`, `reveal_in_finder`, Bin-only `trash`, `undo_last`)",
    },
    ToolCatalogEntry {
        name: "sandbox_tool",
        scope: ToolScope::MonitorOnly,
        summary: "Sandboxed micro-script builder (`~/.freewill/sandbox/`) with Finder visual preview, confirmation & APFS rollback",
    },
    ToolCatalogEntry {
        name: "mac_workspace",
        scope: ToolScope::MonitorOnly,
        summary: "Native macOS Calendar events, Reminders, Apple Notes & system alerts at the API level",
    },
    ToolCatalogEntry {
        name: "mac_mail",
        scope: ToolScope::MonitorOnly,
        summary: "Native Apple Mail inbox reading, search, drafting & confirmed sending at the API level",
    },
    ToolCatalogEntry {
        name: "mac_spotlight",
        scope: ToolScope::MonitorOnly,
        summary: "Official Apple Spotlight (`mdfind`) launcher & search: open any installed app, search installed apps, or search/open local files in milliseconds",
    },
    ToolCatalogEntry {
        name: "mac_system",
        scope: ToolScope::MonitorOnly,
        summary: "macOS controls: notifications, open apps, volume, dark mode, screenshot, clipboard, battery",
    },
    ToolCatalogEntry {
        name: "mac_personal",
        scope: ToolScope::MonitorOnly,
        summary: "User personal apps: Apple Calendar, Reminders, Notes, Music, Shortcuts, AppleScript",
    },
    ToolCatalogEntry {
        name: "schedule_pulse",
        scope: ToolScope::MonitorOnly,
        summary: "Create a recurring reminder or background check in Pulse",
    },
    ToolCatalogEntry {
        name: "list_pulse",
        scope: ToolScope::MonitorOnly,
        summary: "List all active Pulse schedules",
    },
    ToolCatalogEntry {
        name: "remove_pulse",
        scope: ToolScope::MonitorOnly,
        summary: "Remove a Pulse schedule by ID",
    },
    // Native Telegram capabilities (Monitor-only)
    ToolCatalogEntry {
        name: "telegram_send_voice",
        scope: ToolScope::MonitorOnly,
        summary: "Synthesize speech with Monitor's local voice and send a playable voice note on Telegram",
    },
    ToolCatalogEntry {
        name: "telegram_send_file",
        scope: ToolScope::MonitorOnly,
        summary: "Send any local file, photo, audio, or video from the user's Mac to Telegram",
    },
    ToolCatalogEntry {
        name: "telegram_send_screenshot",
        scope: ToolScope::MonitorOnly,
        summary: "Capture a fresh live screenshot of the user's Mac and send it as a photo on Telegram",
    },
    ToolCatalogEntry {
        name: "telegram_send_poll",
        scope: ToolScope::MonitorOnly,
        summary: "Create and send an interactive poll on Telegram",
    },
    ToolCatalogEntry {
        name: "telegram_react",
        scope: ToolScope::MonitorOnly,
        summary: "React to the latest Telegram message with an emoji (e.g. 👍, 🔥, ❤️, 😂, 👀)",
    },
    ToolCatalogEntry {
        name: "telegram_send_location",
        scope: ToolScope::MonitorOnly,
        summary: "Send a map location pin (or the Mac's current approximate location) on Telegram",
    },
    ToolCatalogEntry {
        name: "telegram_send_message",
        scope: ToolScope::MonitorOnly,
        summary: "Send an outbound text message to Telegram ONLY when explicitly asked by the user",
    },
    ToolCatalogEntry {
        name: "telegram_read_recent",
        scope: ToolScope::MonitorOnly,
        summary: "Read recent messages from the user's Telegram thread without sending anything to Telegram",
    },
    // Shared tools (available on demand to both Monitor and background agents)
    ToolCatalogEntry {
        name: "search_knowledge",
        scope: ToolScope::Shared,
        summary: "Fast ranked search across Memory Diary and Conversation Search Summaries (auto-falls back to full transcripts)",
    },
    ToolCatalogEntry {
        name: "read_conversation",
        scope: ToolScope::Shared,
        summary: "Read the full transcript and search summary of a specific conversation by ID",
    },
    ToolCatalogEntry {
        name: "memory_list",
        scope: ToolScope::Shared,
        summary: "List dated diary memory entries (read-only)",
    },
    ToolCatalogEntry {
        name: "memory_read",
        scope: ToolScope::Shared,
        summary: "Read the full contents of a dated memory entry by ID (read-only)",
    },
    ToolCatalogEntry {
        name: "read_file",
        scope: ToolScope::Shared,
        summary: "Read a local file from disk",
    },
    ToolCatalogEntry {
        name: "search_files",
        scope: ToolScope::Shared,
        summary: "Search local files by text or regex pattern",
    },
    ToolCatalogEntry {
        name: "run_shell",
        scope: ToolScope::Shared,
        summary: "Run shell commands (agents: read-only commands only; Monitor: full with approval)",
    },
    ToolCatalogEntry {
        name: "web_search",
        scope: ToolScope::Shared,
        summary: "Search the live web (DuckDuckGo Lite)",
    },
    ToolCatalogEntry {
        name: "web_fetch",
        scope: ToolScope::Shared,
        summary: "Fetch readable text from any HTTP/HTTPS URL",
    },
    ToolCatalogEntry {
        name: "github_cli",
        scope: ToolScope::Shared,
        summary: "Run GitHub CLI (`gh`) queries (agents: read-only `gh` only)",
    },
    ToolCatalogEntry {
        name: "mac_screen_see",
        scope: ToolScope::Shared,
        summary: "Inspect the current macOS screen text & element coordinates via Apple Vision OCR",
    },
    // Agent-only reporting channel back to Monitor
    ToolCatalogEntry {
        name: "report_to_monitor",
        scope: ToolScope::AgentOnly,
        summary: "Send a one-line live status update (and optional memory suggestion) directly to Monitor",
    },
];

pub fn catalog_for_monitor(mcp_summaries: &[(String, String)]) -> String {
    let mut lines = Vec::new();
    for t in TOOL_CATALOG {
        if matches!(t.scope, ToolScope::MonitorOnly | ToolScope::Shared) {
            let tag = if t.scope == ToolScope::MonitorOnly { "Monitor-only" } else { "shared" };
            lines.push(format!("- `{}` ({tag}): {}", t.name, t.summary));
        }
    }
    for (name, desc) in mcp_summaries {
        lines.push(format!("- `{name}` (MCP): {desc}"));
    }
    lines.join("\n")
}

pub fn catalog_for_agent() -> String {
    TOOL_CATALOG
        .iter()
        .filter(|t| matches!(t.scope, ToolScope::Shared | ToolScope::AgentOnly))
        .map(|t| format!("- `{}`: {}", t.name, t.summary))
        .collect::<Vec<_>>()
        .join("\n")
}

pub fn can_agent_use(name: &str) -> bool {
    TOOL_CATALOG
        .iter()
        .any(|t| t.name == name && matches!(t.scope, ToolScope::Shared | ToolScope::AgentOnly))
}

pub fn can_monitor_use(name: &str) -> bool {
    TOOL_CATALOG
        .iter()
        .any(|t| t.name == name && matches!(t.scope, ToolScope::MonitorOnly | ToolScope::Shared))
}

/// Core minimal toolset loaded at the start of Monitor's conversation (lazy loading for everything else).
pub fn monitor_core_tools() -> Vec<Value> {
    vec![
        def_load_tools(),
        crate::mode_tools::def_mac_spotlight(),
        def_mac_screen_see(),
        def_mac_screen_act(),
        crate::mode_tools::def_use_skill(),
        crate::mode_tools::def_exit_skill(),
        def_spawn_agent(),
        def_list_agents(),
        def_dissolve_agent(),
        def_rename_conversation(),
    ]
}

/// Core minimal toolset loaded at the start of an Agent's task.
pub fn agent_core_tools() -> Vec<Value> {
    vec![def_load_tools(), def_report_to_monitor()]
}

/// Builds the active JSON tool schema list for Monitor from core + lazily loaded tool names.
pub fn build_monitor_active_tools(loaded: &HashSet<String>, mcp_defs: &[Value]) -> Vec<Value> {
    let mut out = monitor_core_tools();
    let mut seen: HashSet<String> = out
        .iter()
        .filter_map(|v| v.get("name").and_then(|n| n.as_str()).map(String::from))
        .collect();
    for name in loaded {
        if seen.contains(name) {
            continue;
        }
        if let Some(schema) = definition_by_name(name) {
            if can_monitor_use(name) {
                seen.insert(name.clone());
                out.push(schema);
            }
        } else if let Some(mcp_schema) = mcp_defs
            .iter()
            .find(|v| v.get("name").and_then(|n| n.as_str()) == Some(name.as_str()))
        {
            seen.insert(name.clone());
            out.push(mcp_schema.clone());
        }
    }
    out
}

/// Builds the active JSON tool schema list for an Agent from core + lazily loaded permitted tools.
pub fn build_agent_active_tools(loaded: &HashSet<String>) -> Vec<Value> {
    let mut out = agent_core_tools();
    let mut seen: HashSet<String> = out
        .iter()
        .filter_map(|v| v.get("name").and_then(|n| n.as_str()).map(String::from))
        .collect();
    for name in loaded {
        if seen.contains(name) || !can_agent_use(name) {
            continue;
        }
        if let Some(schema) = definition_by_name(name) {
            seen.insert(name.clone());
            out.push(schema);
        }
    }
    out
}

pub fn definition_by_name(name: &str) -> Option<Value> {
    match name {
        "load_tools" => Some(def_load_tools()),
        "speak" => Some(def_speak()),
        "spawn_agent" => Some(def_spawn_agent()),
        "list_agents" => Some(def_list_agents()),
        "message_agent" => Some(def_message_agent()),
        "dissolve_agent" | "stop_agent" => Some(def_dissolve_agent()),
        "report_to_monitor" | "report_to_will" => Some(def_report_to_monitor()),
        "search_knowledge" => Some(def_search_knowledge()),
        "read_conversation" => Some(def_read_conversation()),
        "rename_conversation" => Some(def_rename_conversation()),
        "list_conversations" => Some(def_list_conversations()),
        "archive_conversation" => Some(def_archive_conversation()),
        "delete_conversation" => Some(def_delete_conversation()),
        "set_conversation_kind" => Some(def_set_conversation_kind()),
        "save_conversation_summary" => Some(def_save_conversation_summary()),
        "memory_list" => Some(def_memory_list()),
        "memory_read" => Some(def_memory_read()),
        "memory_add" => Some(def_memory_add()),
        "memory_edit" => Some(def_memory_edit()),
        "memory_delete" => Some(def_memory_delete()),
        "run_shell" => Some(def_run_shell()),
        "read_file" => Some(def_read_file()),
        "write_file" => Some(def_write_file()),
        "edit_file" => Some(def_edit_file()),
        "search_files" => Some(def_search_files()),
        "web_search" => Some(def_web_search()),
        "web_fetch" => Some(def_web_fetch()),
        "github_cli" => Some(def_github_cli()),
        "mac_screen_see" => Some(def_mac_screen_see()),
        "mac_screen_act" => Some(def_mac_screen_act()),
        "mac_spotlight" => Some(crate::mode_tools::def_mac_spotlight()),
        "mac_dictate" => Some(crate::mode_tools::def_mac_dictate()),
        "mac_browser" => Some(crate::mode_tools::def_mac_browser()),
        "safe_files" => Some(crate::mode_tools::def_safe_files()),
        "sandbox_tool" => Some(crate::mode_tools::def_sandbox_tool()),
        "mac_workspace" => Some(crate::mode_tools::def_mac_workspace()),
        "mac_mail" => Some(crate::mode_tools::def_mac_mail()),
        "use_skill" | "enter_mode" => Some(crate::mode_tools::def_use_skill()),
        "exit_skill" | "exit_mode" => Some(crate::mode_tools::def_exit_skill()),
        "mac_system" => Some(def_mac_system()),
        "mac_personal" => Some(def_mac_personal()),
        "schedule_pulse" => Some(def_schedule_pulse()),
        "list_pulse" => Some(def_list_pulse()),
        "remove_pulse" => Some(def_remove_pulse()),
        "telegram_send_voice" => Some(def_telegram_send_voice()),
        "telegram_send_file" => Some(def_telegram_send_file()),
        "telegram_send_screenshot" => Some(def_telegram_send_screenshot()),
        "telegram_send_poll" => Some(def_telegram_send_poll()),
        "telegram_react" => Some(def_telegram_react()),
        "telegram_send_location" => Some(def_telegram_send_location()),
        "telegram_send_message" => Some(def_telegram_send_message()),
        "telegram_read_recent" => Some(def_telegram_read_recent()),
        _ => None,
    }
}

pub async fn execute_worker_safe_tool(name: &str, args: &Value) -> String {
    match name {
        "search_knowledge" => tool_search_knowledge(args),
        "read_conversation" => tool_read_conversation(args),
        "memory_list" => tool_memory_list(args),
        "memory_read" => tool_memory_read(args),
        "run_shell" => {
            let cmd = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
            if !is_safe_command(cmd) {
                return format!("Blocked in background agent (read-only shell only): `{cmd}`");
            }
            run_shell_raw(cmd)
        }
        "read_file" => tool_read_file(args),
        "search_files" => tool_search_files(args),
        "web_search" => tool_web_search(args).await,
        "web_fetch" => tool_web_fetch(args).await,
        "mac_screen_see" => tool_mac_screen_see(args).await,
        "github_cli" => {
            let gh_args = args.get("args").and_then(|v| v.as_str()).unwrap_or("");
            if !is_safe_gh(gh_args) {
                return format!("Blocked in background agent (read-only gh only): `gh {gh_args}`");
            }
            run_shell_raw(&format!("gh {gh_args}"))
        }
        _ => format!("Tool `{name}` is restricted to Monitor only and unavailable in agent scope."),
    }
}

pub async fn execute_tool(
    name: &str,
    args: &Value,
    gate: &GatePolicy,
    cfg: &Config,
    agents: &AgentRegistry,
    voice: &VoiceEngine,
    active_conv_id: Option<&str>,
) -> String {
    match name {
        "spawn_agent" => {
            let role = args
                .get("role")
                .and_then(|v| v.as_str())
                .unwrap_or("Research Agent")
                .to_string();
            let agent_name = args
                .get("name")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(String::from)
                .unwrap_or_else(|| role.clone());
            let task = args
                .get("task")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let auto_dissolve = args
                .get("auto_dissolve")
                .and_then(|v| v.as_bool())
                .unwrap_or(true);
            if task.trim().is_empty() {
                return "Error: `task` is required".to_string();
            }
            let rec = agents
                .spawn_worker(cfg.clone(), agent_name, role, task, auto_dissolve)
                .await;
            format!(
                "Deployed agent `{}` (`{}` — {}, auto_dissolve={}). Check progress anytime via `list_agents`.",
                rec.id, rec.name, rec.role, auto_dissolve
            )
        }
        "list_agents" => {
            let list = agents.list().await;
            if list.is_empty() {
                return "No agents spawned in this session.".to_string();
            }
            list.iter()
                .map(|r| {
                    let preview = if r.output.is_empty() {
                        r.current_step.clone()
                    } else {
                        truncate(&r.output, 900)
                    };
                    let sug = if r.memory_suggestions.is_empty() {
                        String::new()
                    } else {
                        format!(
                            "\n  - Memory suggestions (for Monitor to decide): {}",
                            r.memory_suggestions.join(" | ")
                        )
                    };
                    format!(
                        "- **{}** (`{}`, role: *{}*, status: `{:?}`): {}{}",
                        r.name, r.id, r.role, r.status, preview, sug
                    )
                })
                .collect::<Vec<_>>()
                .join("\n\n")
        }
        "message_agent" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
            let task = args.get("task").and_then(|v| v.as_str()).unwrap_or("");
            if id.is_empty() || task.trim().is_empty() {
                return "Error: `id` and `task` are required.".to_string();
            }
            match agents.send_followup(cfg.clone(), id, task.to_string()).await {
                Some(rec) => format!(
                    "Assigned follow-up task to `{}` ({}). Check progress via `list_agents`.",
                    rec.name, rec.id
                ),
                None => format!("Agent `{id}` not found or already dissolved."),
            }
        }
        "dissolve_agent" | "stop_agent" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
            if agents.dissolve(id).await {
                format!("Dissolved agent `{id}`.")
            } else {
                format!("Agent `{id}` not found.")
            }
        }
        "run_shell" => {
            let cmd = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
            if cmd.is_empty() {
                return "Error: missing `command`".to_string();
            }
            if let Err(blocked) = crate::safety::check_shell_command_safety(cmd) {
                return blocked;
            }
            if !check_gate(active_conv_id, PermissionGroup::Commands, cmd, is_safe_command(cmd), gate).await {
                return format!("Denied by permission check: `{cmd}`");
            }
            run_shell_raw(cmd)
        }
        "read_file" => tool_read_file(args),
        "write_file" => {
            let path = expand_tilde(args.get("path").and_then(|v| v.as_str()).unwrap_or(""));
            let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
            if !check_gate(active_conv_id, PermissionGroup::Files, &format!("write {path}"), is_in_freewill_home(&path), gate).await
            {
                return format!("Denied by permission check: write `{path}`");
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
            if !check_gate(active_conv_id, PermissionGroup::Files, &format!("edit {path}"), is_in_freewill_home(&path), gate).await
            {
                return format!("Denied by permission check: edit `{path}`");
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
        "search_files" => tool_search_files(args),
        "web_search" => tool_web_search(args).await,
        "web_fetch" => tool_web_fetch(args).await,
        "mac_screen_see" => tool_mac_screen_see(args).await,
        "github_cli" => {
            let gh_args = args.get("args").and_then(|v| v.as_str()).unwrap_or("");
            let full = format!("gh {gh_args}");
            if !check_gate(active_conv_id, PermissionGroup::Commands, &full, is_safe_gh(gh_args), gate).await {
                return format!("Denied by permission check: `{full}`");
            }
            run_shell_raw(&full)
        }
        "mac_system" => tool_mac_system(args, gate, active_conv_id).await,
        "mac_personal" => tool_mac_personal(args, gate, active_conv_id).await,
        "mac_screen_act" => tool_mac_screen_act(args, gate, active_conv_id).await,
        "mac_spotlight" => crate::mode_tools::tool_mac_spotlight(args, gate, active_conv_id).await,
        "mac_dictate" => crate::mode_tools::tool_mac_dictate(args, gate, active_conv_id).await,
        "mac_browser" => crate::mode_tools::tool_mac_browser(args, gate, active_conv_id).await,
        "safe_files" => crate::mode_tools::tool_safe_files(args, gate, active_conv_id).await,
        "sandbox_tool" => crate::mode_tools::tool_sandbox_tool(args, gate, active_conv_id).await,
        "mac_workspace" => crate::mode_tools::tool_mac_workspace(args, gate, active_conv_id).await,
        "mac_mail" => crate::mode_tools::tool_mac_mail(args, gate, active_conv_id).await,
        "search_knowledge" => tool_search_knowledge(args),
        "read_conversation" => tool_read_conversation(args),
        "rename_conversation" => {
            let target_id = args
                .get("id")
                .and_then(|v| v.as_str())
                .map(str::trim)
                .filter(|s| !s.is_empty() && *s != "current")
                .or(active_conv_id)
                .unwrap_or("");
            let title = args.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
            if target_id.is_empty() || title.is_empty() {
                return "Error: active conversation ID and non-empty `title` are required.".to_string();
            }
            match conversations::rename_conversation(target_id, title) {
                Ok(Some(c)) => format!("Renamed conversation `{}` to \"{}\".", c.id, c.title),
                Ok(None) => format!("Conversation `{target_id}` not found."),
                Err(e) => format!("Rename error: {e}"),
            }
        }
        "list_conversations" => {
            let include_archived = args
                .get("include_archived")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            match conversations::list_conversations() {
                Ok(list) => {
                    let filtered: Vec<_> = list
                        .into_iter()
                        .filter(|c| include_archived || !c.archived)
                        .collect();
                    serde_json::to_string_pretty(&filtered).unwrap_or_else(|_| "[]".to_string())
                }
                Err(e) => format!("Error listing conversations: {e}"),
            }
        }
        "archive_conversation" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
            let archived = args.get("archived").and_then(|v| v.as_bool()).unwrap_or(true);
            match conversations::set_archived(id, archived) {
                Ok(true) => format!(
                    "{} conversation `{id}`.",
                    if archived { "Archived" } else { "Restored" }
                ),
                Ok(false) => format!("Conversation `{id}` not found."),
                Err(e) => format!("Archive error: {e}"),
            }
        }
        "delete_conversation" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
            match conversations::delete_conversation(id) {
                Ok(true) => format!("Deleted conversation `{id}`."),
                Ok(false) => format!("Conversation `{id}` not found."),
                Err(e) => format!("Delete error: {e}"),
            }
        }
        "set_conversation_kind" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
            let kind = args.get("kind").and_then(|v| v.as_str()).unwrap_or("chat");
            match conversations::set_kind(id, kind) {
                Ok(true) => format!("Moved conversation `{id}` to `{kind}` group."),
                Ok(false) => format!("Conversation `{id}` not found."),
                Err(e) => format!("Move error: {e}"),
            }
        }
        "save_conversation_summary" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
            let summary = args.get("summary").and_then(|v| v.as_str()).unwrap_or("").trim();
            if id.is_empty() || summary.is_empty() {
                return "Error: `id` and `summary` are required.".to_string();
            }
            match conversations::set_search_summary(id, summary) {
                Ok(true) => format!("Saved search summary for `{id}`."),
                Ok(false) => format!("Conversation `{id}` not found."),
                Err(e) => format!("Summary error: {e}"),
            }
        }
        "memory_list" => tool_memory_list(args),
        "memory_read" => tool_memory_read(args),
        "memory_add" => {
            let title = args.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
            let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("").trim();
            let date = args.get("date").and_then(|v| v.as_str());
            let tier = args.get("tier").and_then(|v| v.as_str());
            let tags: Vec<String> = args
                .get("tags")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            if title.is_empty() || content.is_empty() {
                return "Error: `title` and `content` are required.".to_string();
            }
            match memory::add_entry_smart(date, title, content, tags, tier) {
                Ok((e, memory::AddOutcome::Created)) => {
                    format!("Added {} memory `{}` ({}) — {}", e.tier, e.id, e.date, e.title)
                }
                Ok((e, memory::AddOutcome::MergedIntoExisting)) => {
                    format!("Merged new details into existing {} memory `{}` ({}) — {}", e.tier, e.id, e.date, e.title)
                }
                Ok((e, memory::AddOutcome::DuplicateSkipped)) => {
                    format!("Already remembered in {} memory `{}` ({}) — {} (skipped duplicate).", e.tier, e.id, e.date, e.title)
                }
                Err(err) => format!("Memory add error: {err}"),
            }
        }
        "memory_edit" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
            let date = args.get("date").and_then(|v| v.as_str());
            let title = args.get("title").and_then(|v| v.as_str());
            let content = args.get("content").and_then(|v| v.as_str());
            let tier = args.get("tier").and_then(|v| v.as_str());
            let tags: Option<Vec<String>> = args.get("tags").and_then(|v| v.as_array()).map(|arr| {
                arr.iter().filter_map(|x| x.as_str().map(String::from)).collect()
            });
            if id.is_empty() {
                return "Error: `id` is required.".to_string();
            }
            if tier.map(|t| t.eq_ignore_ascii_case("archive") || t.eq_ignore_ascii_case("cold")).unwrap_or(false) {
                return match memory::archive_entry(id) {
                    Ok(Some(fname)) => format!("Moved memory `{id}` into Cold Archive `{fname}`."),
                    Ok(None) => format!("Memory entry `{id}` not found."),
                    Err(err) => format!("Memory archive error: {err}"),
                };
            }
            match memory::edit_entry(id, date, title, content, tags, tier) {
                Ok(Some(e)) => format!("Updated {} memory `{}` ({}) — {}", e.tier, e.id, e.date, e.title),
                Ok(None) => format!("Memory entry `{id}` not found."),
                Err(err) => format!("Memory edit error: {err}"),
            }
        }
        "memory_delete" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
            match memory::delete_entry(id) {
                Ok(true) => format!("Deleted diary memory `{id}`."),
                Ok(false) => format!("Memory entry `{id}` not found."),
                Err(err) => format!("Memory delete error: {err}"),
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
                system: false,
                last_run: None,
            };
            match pulse::add_job(job) {
                Ok(_) => format!("Scheduled pulse job `{id}`"),
                Err(e) => format!("Failed to save pulse job: {e}"),
            }
        }
        "list_pulse" => match pulse::load_state() {
            Ok(st) if st.jobs.is_empty() => "No pulse jobs scheduled.".to_string(),
            Ok(st) => serde_json::to_string_pretty(&st.jobs).unwrap_or_default(),
            Err(e) => format!("Error reading pulse jobs: {e}"),
        },
        "remove_pulse" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
            match pulse::remove_job(id) {
                Ok(true) => format!("Removed pulse job `{id}`"),
                Ok(false) => format!("Pulse job `{id}` not found"),
                Err(e) => format!("Error: {e}"),
            }
        }
        "telegram_send_voice" => {
            let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
            let caption = args.get("caption").and_then(|v| v.as_str());
            telegram::tool_send_voice(cfg, voice, text, caption).await
        }
        "telegram_send_file" => {
            let path = args.get("path").and_then(|v| v.as_str()).unwrap_or("");
            let caption = args.get("caption").and_then(|v| v.as_str());
            telegram::tool_send_file(cfg, path, caption).await
        }
        "telegram_send_screenshot" => {
            let caption = args.get("caption").and_then(|v| v.as_str());
            telegram::tool_send_screenshot(cfg, caption).await
        }
        "telegram_send_poll" => {
            let question = args.get("question").and_then(|v| v.as_str()).unwrap_or("");
            let options: Vec<String> = args
                .get("options")
                .and_then(|v| v.as_array())
                .map(|arr| arr.iter().filter_map(|x| x.as_str().map(String::from)).collect())
                .unwrap_or_default();
            let is_anonymous = args.get("is_anonymous").and_then(|v| v.as_bool()).unwrap_or(false);
            let allows_multiple = args.get("allows_multiple_answers").and_then(|v| v.as_bool()).unwrap_or(false);
            telegram::tool_send_poll(cfg, question, &options, is_anonymous, allows_multiple).await
        }
        "telegram_react" => {
            let emoji = args.get("emoji").and_then(|v| v.as_str()).unwrap_or("");
            let mid = args.get("message_id").and_then(|v| v.as_i64());
            telegram::tool_react(cfg, emoji, mid).await
        }
        "telegram_send_location" => {
            let lat = args.get("latitude").and_then(|v| v.as_f64());
            let lon = args.get("longitude").and_then(|v| v.as_f64());
            let title = args.get("title").and_then(|v| v.as_str());
            telegram::tool_send_location(cfg, lat, lon, title).await
        }
        "telegram_send_message" => {
            let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
            telegram::tool_send_message(cfg, text).await
        }
        "telegram_read_recent" => {
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(15)
                .clamp(1, 50) as usize;
            telegram::tool_read_recent(limit)
        }
        _ => format!("Unknown tool: {name}"),
    }
}

fn tool_search_knowledge(args: &Value) -> String {
    let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("").trim();
    let deep = args.get("deep").and_then(|v| v.as_bool()).unwrap_or(false);
    if query.is_empty() {
        return "Error: `query` is required.".to_string();
    }

    // Tier-prioritised memory search: 1. Recent (7d) -> 2. Core (pinned) -> 3. Cold Archive (.md)
    let mut all_hits: Vec<conversations::SearchHit> = memory::search_tiered(query, 8)
        .into_iter()
        .map(|h| conversations::SearchHit {
            source: format!("memory:{}", h.tier),
            id: h.id,
            title: h.title,
            date: h.date,
            score: h.score,
            snippet: h.snippet,
        })
        .collect();
    if let Ok(conv_hits) = conversations::search_conversations(query, deep, 6) {
        all_hits.extend(conv_hits);
    }

    all_hits.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| b.date.cmp(&a.date)));
    all_hits.truncate(10);

    if all_hits.is_empty() {
        return format!("No matches found for `{query}` across Recent, Core, Cold Archives, or conversations.");
    }
    all_hits
        .iter()
        .map(|h| {
            format!(
                "- [{}] `{}` ({}) **{}** (score {}): {}",
                h.source, h.id, h.date, h.title, h.score, h.snippet
            )
        })
        .collect::<Vec<_>>()
        .join("\n")
}

fn tool_read_conversation(args: &Value) -> String {
    let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
    if id.is_empty() {
        return "Error: `id` is required.".to_string();
    }
    match conversations::load_conversation(id) {
        Ok(c) => {
            let mut out = format!(
                "# {} (`{}`, kind: {}, archived: {})\n",
                c.title, c.id, c.kind, c.archived
            );
            if let Some(sum) = c.search_summary.as_deref().filter(|s| !s.is_empty()) {
                out.push_str(&format!("\n## Search Summary\n{sum}\n"));
            }
            out.push_str("\n## Transcript\n");
            for t in &c.turns {
                out.push_str(&format!("- **[{}]**: {}\n", t.role, t.content));
            }
            truncate(&out, 9000)
        }
        Err(e) => format!("Could not read conversation `{id}`: {e}"),
    }
}

fn tool_memory_list(args: &Value) -> String {
    let tier = args
        .get("tier")
        .and_then(|v| v.as_str())
        .unwrap_or("all")
        .trim()
        .to_ascii_lowercase();
    let query = args
        .get("query")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim()
        .to_ascii_lowercase();
    let limit = args
        .get("limit")
        .and_then(|v| v.as_u64())
        .unwrap_or(20)
        .clamp(1, 40) as usize;

    let Ok(view) = memory::list_tiers() else {
        return "Memory list error.".to_string();
    };
    let mut lines: Vec<String> = Vec::new();
    let matches_q = |hay: &str| query.is_empty() || hay.to_ascii_lowercase().contains(&query);

    if matches!(tier.as_str(), "all" | "core" | "pinned") {
        let core: Vec<_> = view
            .core
            .iter()
            .filter(|e| matches_q(&format!("{} {} {}", e.title, e.tags.join(" "), e.content)))
            .take(limit)
            .collect();
        if !core.is_empty() {
            lines.push("## Core Memory (pinned)".to_string());
            for e in core {
                let tags = if e.tags.is_empty() { String::new() } else { format!(" [{}]", e.tags.join(", ")) };
                lines.push(format!("- `{}` ({}) **{}**{}", e.id, e.date, e.title, tags));
            }
        }
    }
    if matches!(tier.as_str(), "all" | "recent") {
        let recent: Vec<_> = view
            .recent
            .iter()
            .filter(|e| matches_q(&format!("{} {} {}", e.title, e.tags.join(" "), e.content)))
            .take(limit)
            .collect();
        if !recent.is_empty() {
            lines.push("## Recent Memory (last 7 days)".to_string());
            for e in recent {
                let tags = if e.tags.is_empty() { String::new() } else { format!(" [{}]", e.tags.join(", ")) };
                lines.push(format!("- `{}` ({}) **{}**{}", e.id, e.date, e.title, tags));
            }
        }
    }
    if matches!(tier.as_str(), "all" | "archive" | "cold") {
        let archs: Vec<_> = view
            .archives
            .iter()
            .filter(|a| matches_q(&format!("{} {} {}", a.filename, a.headline, a.topic)))
            .take(limit)
            .collect();
        if !archs.is_empty() {
            lines.push("## Cold Archives".to_string());
            for a in archs {
                lines.push(format!(
                    "- `{}` ({}, {} entries) — {}",
                    a.filename, a.period, a.entry_count, a.headline
                ));
            }
        }
    }
    if lines.is_empty() {
        return "No matching memory entries found.".to_string();
    }
    lines.join("\n")
}

fn tool_memory_read(args: &Value) -> String {
    let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("").trim();
    if id.is_empty() {
        return "Error: `id` is required.".to_string();
    }
    if id.ends_with(".md") {
        return match memory::read_archive(id) {
            Ok(raw) => truncate(&raw, 7000),
            Err(e) => format!("Cold archive `{id}` not found: {e}"),
        };
    }
    match memory::get_entry(id) {
        Ok(Some(e)) => format!(
            "# {} ({})\nID: `{}` | Tier: {}\n\n{}",
            e.title, e.date, e.id, e.tier, e.content
        ),
        Ok(None) => format!("Memory entry `{id}` not found."),
        Err(e) => format!("Memory read error: {e}"),
    }
}

fn tool_read_file(args: &Value) -> String {
    let path = expand_tilde(args.get("path").and_then(|v| v.as_str()).unwrap_or(""));
    match fs::read_to_string(&path) {
        Ok(content) => truncate(&content, 10_000),
        Err(e) => format!("Read error ({path}): {e}"),
    }
}

fn tool_search_files(args: &Value) -> String {
    let pattern = args.get("pattern").and_then(|v| v.as_str()).unwrap_or("");
    let path = expand_tilde(args.get("path").and_then(|v| v.as_str()).unwrap_or("."));
    if pattern.is_empty() {
        return "Error: `pattern` is required".to_string();
    }
    let out = Command::new("rg")
        .args(["-n", "--max-count=40", pattern, &path])
        .output()
        .or_else(|_| {
            Command::new("grep")
                .args(["-rnI", "--exclude-dir=node_modules", "--exclude-dir=.git", "--exclude-dir=target", pattern, &path])
                .output()
        });
    match out {
        Ok(o) => {
            let s = String::from_utf8_lossy(&o.stdout).to_string();
            if s.trim().is_empty() {
                "No matches found.".to_string()
            } else {
                truncate(&s, 6000)
            }
        }
        Err(e) => format!("Search error: {e}"),
    }
}

async fn tool_web_search(args: &Value) -> String {
    let q = args.get("query").and_then(|v| v.as_str()).unwrap_or("").trim();
    if q.is_empty() {
        return "Error: `query` required".to_string();
    }
    let client = reqwest::Client::builder()
        .user_agent("Mozilla/5.0 (Macintosh; Intel Mac OS X 14_0) AppleWebKit/537.36")
        .build()
        .unwrap_or_default();
    let resp = client
        .post("https://lite.duckduckgo.com/lite/")
        .form(&[("q", q)])
        .send()
        .await;
    match resp {
        Ok(r) => match r.text().await {
            Ok(html) => truncate(&html_to_readable(&html), 5500),
            Err(e) => format!("Read error: {e}"),
        },
        Err(e) => format!("Search request failed: {e}"),
    }
}

async fn tool_web_fetch(args: &Value) -> String {
    let url = args.get("url").and_then(|v| v.as_str()).unwrap_or("").trim();
    if url.is_empty() {
        return "Error: `url` required".to_string();
    }
    let client = reqwest::Client::builder()
        .user_agent("Freewill/0.1 (+https://github.com/nokalabs/freewill)")
        .build()
        .unwrap_or_default();
    match client.get(url).send().await {
        Ok(r) => match r.text().await {
            Ok(body) => {
                if body.trim_start().starts_with('<') {
                    truncate(&html_to_readable(&body), 8000)
                } else {
                    truncate(&body, 8000)
                }
            }
            Err(e) => format!("Body error: {e}"),
        },
        Err(e) => format!("Fetch failed: {e}"),
    }
}

async fn tool_mac_system(args: &Value, gate: &GatePolicy, session_id: Option<&str>) -> String {
    let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
    let value = args.get("value").and_then(|v| v.as_str()).unwrap_or("");
    let title = args.get("title").and_then(|v| v.as_str()).unwrap_or("Freewill");

    match action {
        "battery" => run_shell_raw("pmset -g batt"),
        "system_info" => run_shell_raw("sw_vers && uptime && df -h /"),
        "spotlight_find" => {
            if value.is_empty() {
                return "Provide `value` query for Spotlight".to_string();
            }
            match Command::new("mdfind").args(["-name", value]).output() {
                Ok(o) => truncate(&String::from_utf8_lossy(&o.stdout), 4000),
                Err(e) => format!("mdfind error: {e}"),
            }
        }
        "volume_get" => run_osascript("output volume of (get volume settings)"),
        "volume_set" => {
            let vol: u32 = value.parse().unwrap_or(50).min(100);
            run_osascript(&format!("set volume output volume {vol}"))
        }
        "dark_mode_toggle" => run_osascript(
            "tell application \"System Events\" to tell appearance preferences to set dark mode to not dark mode",
        ),
        "screenshot" => {
            let dest = if value.is_empty() {
                let ts = chrono::Utc::now().format("%Y%m%d-%H%M%S");
                format!("/tmp/freewill-screen-{ts}.png")
            } else {
                expand_tilde(value)
            };
            if !check_gate(session_id, PermissionGroup::Device, &format!("screenshot -> {dest}"), false, gate).await {
                return "Denied by permission check".to_string();
            }
            match Command::new("screencapture").args(["-x", &dest]).status() {
                Ok(_) => format!("Saved screenshot to {dest}"),
                Err(e) => format!("screencapture failed: {e}"),
            }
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
        "notify" => run_osascript(&format!(
            "display notification {:?} with title {:?}",
            value, title
        )),
        "open" => {
            let trimmed = value.trim();
            if trimmed.is_empty() {
                return "Error: provide an app name, URL, or file path in `value`".to_string();
            }
            if !check_gate(session_id, PermissionGroup::Device, &format!("open {trimmed}"), false, gate).await {
                return "Denied by permission check".to_string();
            }
            let is_url_or_path = trimmed.contains("://")
                || trimmed.starts_with('/')
                || trimmed.starts_with('~')
                || Path::new(trimmed).exists();
            let out = if is_url_or_path {
                let target = if trimmed.starts_with('~') {
                    expand_tilde(trimmed)
                } else {
                    trimmed.to_string()
                };
                Command::new("open").arg(target).output()
            } else {
                Command::new("open").args(["-a", trimmed]).output()
            };
            match out {
                Ok(o) if o.status.success() => {
                    let stdout = String::from_utf8_lossy(&o.stdout).trim().to_string();
                    if stdout.is_empty() {
                        format!("Opened `{trimmed}` (exit 0, now active)")
                    } else {
                        stdout
                    }
                }
                Ok(o) => {
                    let err = String::from_utf8_lossy(&o.stderr).trim().to_string();
                    let stdout = String::from_utf8_lossy(&o.stdout).trim().to_string();
                    let detail = if !err.is_empty() { err } else { stdout };
                    format!("Error: failed to open `{trimmed}`: {detail}")
                }
                Err(e) => format!("Error: failed to run `open`: {e}"),
            }
        }
        _ => format!("Unknown mac_system action `{action}`"),
    }
}

async fn tool_mac_personal(args: &Value, gate: &GatePolicy, session_id: Option<&str>) -> String {
    let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
    let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
    let title = args.get("title").and_then(|v| v.as_str()).unwrap_or("Note from Freewill");

    match action {
        "reminders_list" => run_osascript(
            "tell application \"Reminders\" to get name of reminders whose completed is false",
        ),
        "reminders_add" => {
            if !check_gate(session_id, PermissionGroup::Device, &format!("Add Reminder: {text}"), false, gate).await {
                return "Denied by permission check".to_string();
            }
            run_osascript(&format!(
                "tell application \"Reminders\" to make new reminder with properties {{name:{:?}}}",
                text
            ))
        }
        "calendar_today" => run_osascript(
            "tell application \"Calendar\" to get summary of events of calendars whose start date ≥ (current date) - 1 * days and start date ≤ (current date) + 2 * days",
        ),
        "notes_create" => {
            if !check_gate(session_id, PermissionGroup::Device, &format!("Create Apple Note: {title}"), false, gate).await {
                return "Denied by permission check".to_string();
            }
            run_osascript(&format!(
                "tell application \"Notes\" to make new note at folder \"Notes\" with properties {{name:{:?}, body:{:?}}}",
                title, text
            ))
        }
        "music_status" => run_osascript(
            "tell application \"Music\" to if player state is playing then get (name of current track) & \" — \" & (artist of current track) else return \"Not playing\"",
        ),
        "music_play_pause" => run_osascript("tell application \"Music\" to playpause"),
        "shortcut" => {
            if !check_gate(session_id, PermissionGroup::Commands, &format!("shortcuts run {text}"), false, gate).await {
                return "Denied by permission check".to_string();
            }
            match Command::new("shortcuts").args(["run", text]).output() {
                Ok(o) => String::from_utf8_lossy(&o.stdout).trim().to_string(),
                Err(e) => format!("shortcuts error: {e}"),
            }
        }
        "osascript" => {
            if let Err(blocked) = crate::safety::check_shell_command_safety(text) {
                return blocked;
            }
            if !check_gate(session_id, PermissionGroup::Commands, &format!("osascript: {text}"), false, gate).await {
                return "Denied by permission check".to_string();
            }
            run_osascript(text)
        }
        _ => format!("Unknown mac_personal action `{action}`"),
    }
}

pub const NATIVE_BRIDGE_URL: &str = "http://127.0.0.1:3778";

pub fn mac_ui_bin() -> String {
    if let Some(home) = dirs::home_dir() {
        let cargo_bin = home.join(".cargo/bin/freewill-mac-ui");
        if cargo_bin.exists() {
            return cargo_bin.to_string_lossy().to_string();
        }
    }
    "freewill-mac-ui".to_string()
}

fn percent_encode_qs(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for b in s.bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.' | b'~') {
            out.push(b as char);
        } else {
            out.push_str(&format!("%{:02X}", b));
        }
    }
    out
}

async fn tool_mac_screen_see(args: &Value) -> String {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("inspect")
        .trim()
        .to_ascii_lowercase();

    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(12))
        .build()
        .unwrap_or_default();

    if action == "preview" {
        match http
            .post(format!("{NATIVE_BRIDGE_URL}/screen-preview"))
            .json(args)
            .send()
            .await
        {
            Ok(resp) => {
                if let Ok(val) = resp.json::<Value>().await {
                    if val.get("ok").and_then(|v| v.as_bool()) == Some(true) {
                        let url = val.get("url").and_then(|v| v.as_str()).unwrap_or("");
                        let path = val.get("path").and_then(|v| v.as_str()).unwrap_or("");
                        let eid = val.get("element_id").and_then(|v| v.as_str()).unwrap_or("");
                        let role = val.get("role").and_then(|v| v.as_str()).unwrap_or("Region");
                        let label = val.get("label").and_then(|v| v.as_str()).unwrap_or("");
                        let center = val
                            .get("center")
                            .and_then(|v| v.as_array())
                            .map(|a| {
                                format!(
                                    "({}, {})",
                                    a.first().and_then(|x| x.as_i64()).unwrap_or(0),
                                    a.get(1).and_then(|x| x.as_i64()).unwrap_or(0)
                                )
                            })
                            .unwrap_or_default();
                        let bounds = val
                            .get("bounds")
                            .and_then(|v| v.as_array())
                            .map(|a| {
                                format!(
                                    "[{}, {}, {}x{}]",
                                    a.first().and_then(|x| x.as_i64()).unwrap_or(0),
                                    a.get(1).and_then(|x| x.as_i64()).unwrap_or(0),
                                    a.get(2).and_then(|x| x.as_i64()).unwrap_or(0),
                                    a.get(3).and_then(|x| x.as_i64()).unwrap_or(0)
                                )
                            })
                            .unwrap_or_default();
                        return format!(
                            "Preview captured (pixel-calibrated Retina crop with cyan element box & red click crosshair).\n\
                             Target: {} [{}] \"{}\" | Exact centre: {} | Bounds: {}\n\
                             File: {}\n\
                             To display this preview inline in Freewill chat, include: ![Element preview]({})\n\
                             To send on Telegram, pass `{}` to `telegram_send_file`.",
                            if eid.is_empty() { "region" } else { eid },
                            role,
                            label,
                            center,
                            bounds,
                            path,
                            url,
                            path
                        );
                    }
                    let err = val
                        .get("error")
                        .and_then(|v| v.as_str())
                        .unwrap_or("Preview capture failed");
                    return format!("Error: {err}");
                }
            }
            Err(e) => return format!("Error: native screen preview unavailable: {e}"),
        }
    }

    // Prefer the in-process ScreenCaptureKit + Accessibility + Retina Vision OCR bridge inside `Freewill.app`
    // so Screen Recording & Accessibility belong to one single signed app (`freewill`).
    let query = args
        .get("query")
        .and_then(|v| v.as_str())
        .map(str::trim)
        .unwrap_or("");
    let url = if query.is_empty() {
        format!("{NATIVE_BRIDGE_URL}/screen-elements")
    } else {
        format!(
            "{NATIVE_BRIDGE_URL}/screen-elements?query={}",
            percent_encode_qs(query)
        )
    };
    if let Ok(resp) = http.get(url).send().await {
        if let Ok(txt) = resp.text().await {
            if !txt.trim().is_empty() {
                return truncate(&txt, 9000);
            }
        }
    }
    match Command::new(mac_ui_bin()).arg("screen-elements").output() {
        Ok(o) => {
            let s = String::from_utf8_lossy(&o.stdout).to_string();
            if s.trim().is_empty() {
                "No visible screen text detected.".to_string()
            } else {
                truncate(&s, 9000)
            }
        }
        Err(e) => format!("freewill-mac-ui error: {e}"),
    }
}

async fn tool_mac_screen_act(args: &Value, gate: &GatePolicy, session_id: Option<&str>) -> String {
    let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
    let element_id = args
        .get("element_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let target_element_id = args
        .get("target_element_id")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let x = args.get("x").and_then(|v| v.as_i64()).unwrap_or(0);
    let y = args.get("y").and_then(|v| v.as_i64()).unwrap_or(0);
    let x2 = args.get("x2").and_then(|v| v.as_i64()).unwrap_or(x);
    let y2 = args.get("y2").and_then(|v| v.as_i64()).unwrap_or(y);
    let dx = args.get("dx").and_then(|v| v.as_i64()).unwrap_or(0);
    let dy = args.get("dy").and_then(|v| v.as_i64()).unwrap_or(-320);
    let dwell_ms = args.get("dwell_ms").and_then(|v| v.as_i64()).unwrap_or(220);
    let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");

    let target_lbl = if !element_id.is_empty() {
        format!("element {element_id}")
    } else {
        format!("({x}, {y})")
    };
    let desc = match action {
        "move" | "hover" => format!("move cursor to {target_lbl}"),
        "click" => format!("click {target_lbl}"),
        "double_click" => format!("double-click {target_lbl}"),
        "right_click" => format!("right-click {target_lbl}"),
        "drag" => {
            let dest_lbl = if !target_element_id.is_empty() {
                format!("element {target_element_id}")
            } else {
                format!("({x2}, {y2})")
            };
            format!("drag from {target_lbl} to {dest_lbl}")
        }
        "scroll" => format!("scroll screen (dx={dx}, dy={dy})"),
        "type" => format!("type text on screen ({} chars)", text.len()),
        "hotkey" => format!("press hotkey `{text}`"),
        "open_url" => format!("open URL `{text}`"),
        _ => format!("mac_screen_act `{action}`"),
    };
    if !check_gate(session_id, PermissionGroup::Device, &desc, false, gate).await {
        return format!("Denied by permission check: {desc}");
    }

    // Route through `Freewill.app` in-process native bridge first so Accessibility applies cleanly.
    let http = reqwest::Client::builder()
        .timeout(std::time::Duration::from_secs(10))
        .build()
        .unwrap_or_default();
    if let Ok(resp) = http
        .post(format!("{NATIVE_BRIDGE_URL}/act"))
        .json(args)
        .send()
        .await
    {
        if let Ok(txt) = resp.text().await {
            if !txt.trim().is_empty() {
                return txt;
            }
        }
    }

    let bin = mac_ui_bin();
    let out = match action {
        "move" | "hover" => Command::new(bin)
            .args(["move", &x.to_string(), &y.to_string(), &dwell_ms.to_string()])
            .output(),
        "click" => Command::new(bin)
            .args(["click", &x.to_string(), &y.to_string()])
            .output(),
        "double_click" => Command::new(bin)
            .args(["double-click", &x.to_string(), &y.to_string()])
            .output(),
        "right_click" => Command::new(bin)
            .args(["right-click", &x.to_string(), &y.to_string()])
            .output(),
        "drag" => Command::new(bin)
            .args([
                "drag",
                &x.to_string(),
                &y.to_string(),
                &x2.to_string(),
                &y2.to_string(),
            ])
            .output(),
        "scroll" => {
            let mut cmd = Command::new(bin);
            cmd.args(["scroll", &dx.to_string(), &dy.to_string()]);
            if args.get("x").is_some() && args.get("y").is_some() {
                cmd.args([&x.to_string(), &y.to_string()]);
            }
            cmd.output()
        }
        "type" => Command::new(bin).args(["type", text]).output(),
        "hotkey" => Command::new(bin).args(["hotkey", text]).output(),
        "open_url" => Command::new("open").arg(text).output(),
        _ => return format!("Unknown mac_screen_act `{action}`"),
    };
    match out {
        Ok(o) => {
            let stdout = String::from_utf8_lossy(&o.stdout).trim().to_string();
            let stderr = String::from_utf8_lossy(&o.stderr).trim().to_string();
            if !o.status.success() {
                let detail = if !stdout.is_empty() { stdout } else { stderr };
                format!("Error: screen action `{action}` failed: {detail}")
            } else if stdout.is_empty() {
                "Done".to_string()
            } else {
                stdout
            }
        }
        Err(e) => format!("Screen action failed: {e}"),
    }
}

fn def_speak() -> Value {
    json!({
        "name": "speak",
        "description": "Speak a short message aloud to the user during voice mode. Voice synthesis adds latency, so ONLY call `speak` when a spoken answer, feedback, or clarification is genuinely helpful. For pure device actions (opening apps/URLs, clicking, scrolling, typing), do NOT speak—just run the action tools silently.",
        "parameters": {
            "type": "object",
            "properties": {
                "text": { "type": "string", "description": "Short natural spoken words to say aloud" }
            },
            "required": ["text"]
        }
    })
}

fn def_mac_screen_see() -> Value {
    json!({
        "name": "mac_screen_see",
        "description": "Inspect the live macOS screen using ground-truth Accessibility UI geometry (0px error) + Retina accurate Vision OCR. Returns element IDs (`E1`.. for interactive buttons/menus/tabs/inputs, `T1`.. for visible text) with exact `@(x, y)` centres and `[x,y WxH]` bounds. Also supports `action=\"preview\"` to capture a pixel-calibrated Retina crop with target box and red crosshair for any `element_id` or `(x, y)`.",
        "parameters": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["inspect", "preview"],
                    "description": "`inspect` (default) lists live screen elements with IDs and coordinates; `preview` captures a calibrated zoomed PNG crop with crosshair around `element_id` or `(x, y)`."
                },
                "query": {
                    "type": "string",
                    "description": "Optional search filter for `inspect` (e.g. 'Search', 'Play', 'Close') to return matching elements cleanly."
                },
                "element_id": {
                    "type": "string",
                    "description": "Element ID from a recent `inspect` (e.g. 'E4' or 'T12') for `preview`."
                },
                "x": { "type": "integer", "description": "Optional logical screen X centre for `preview` when not using `element_id`." },
                "y": { "type": "integer", "description": "Optional logical screen Y centre for `preview` when not using `element_id`." },
                "width": { "type": "integer", "description": "Optional target box width in logical points for `preview` (default 96)." },
                "height": { "type": "integer", "description": "Optional target box height in logical points for `preview` (default 44)." },
                "padding": { "type": "integer", "description": "Context margin around target in logical points for `preview` (default 110)." }
            }
        }
    })
}

fn def_mac_screen_act() -> Value {
    json!({
        "name": "mac_screen_act",
        "description": "Full macOS cursor & keyboard control. ALWAYS prefer passing `element_id` (e.g. 'E4' or 'T12' from `mac_screen_see`) for pixel-exact 0px targeting on buttons, links, inputs, and drags; use raw `(x, y)` logical coordinates only for unlabelled canvas/arbitrary spots. Supports move/hover, click, double_click, right_click, drag (`element_id` -> `target_element_id` or `(x,y)` -> `(x2,y2)`), scroll, type, hotkey, and open_url. Never enter passwords or bypass CAPTCHAs/2FA—pause and ask the user.",
        "parameters": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["open_url", "move", "hover", "click", "double_click", "right_click", "drag", "scroll", "type", "hotkey"]
                },
                "element_id": { "type": "string", "description": "Preferred pixel-exact target ID from `mac_screen_see` (e.g. 'E4' or 'T12') for click/double_click/right_click/hover/move/drag start." },
                "target_element_id": { "type": "string", "description": "Preferred pixel-exact destination element ID for `drag`." },
                "x": { "type": "integer", "description": "Logical screen X coordinate (fallback when `element_id` is not used, optional for scroll)" },
                "y": { "type": "integer", "description": "Logical screen Y coordinate (fallback when `element_id` is not used, optional for scroll)" },
                "x2": { "type": "integer", "description": "End X coordinate for drag (when not using `target_element_id`)" },
                "y2": { "type": "integer", "description": "End Y coordinate for drag (when not using `target_element_id`)" },
                "dx": { "type": "integer", "description": "Horizontal scroll pixels (positive=left, negative=right)" },
                "dy": { "type": "integer", "description": "Vertical scroll pixels (positive=up, negative=down; default -320)" },
                "dwell_ms": { "type": "integer", "description": "Milliseconds to hover after moving cursor (default 220)" },
                "text": { "type": "string", "description": "URL for open_url, text for type, or key combo like 'cmd+l' / 'enter' / 'down' for hotkey" }
            },
            "required": ["action"]
        }
    })
}

fn run_osascript(script: &str) -> String {
    match Command::new("osascript").arg("-e").arg(script).output() {
        Ok(out) => {
            let s = String::from_utf8_lossy(&out.stdout).trim().to_string();
            if s.is_empty() {
                let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
                if err.is_empty() { "OK".to_string() } else { err }
            } else {
                s
            }
        }
        Err(e) => format!("osascript error: {e}"),
    }
}

fn run_shell_raw(cmd: &str) -> String {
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

fn is_safe_gh(gh_args: &str) -> bool {
    let t = gh_args.trim();
    if t.contains("&&") || t.contains(';') || t.contains('|') || t.contains('>') || t.contains('`') {
        return false;
    }
    ["pr list", "pr view", "pr status", "issue list", "issue view", "repo list", "repo view", "search ", "status"]
        .iter()
        .any(|p| t == *p || t.starts_with(p))
}

fn html_to_readable(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let mut in_tag = false;
    let mut in_script_or_style = false;
    let lower = html.to_lowercase();
    let bytes = html.as_bytes();
    let lbytes = lower.as_bytes();
    let mut i = 0;

    while i < bytes.len() {
        if !in_tag && (lbytes[i..].starts_with(b"<script") || lbytes[i..].starts_with(b"<style")) {
            in_script_or_style = true;
        }
        if in_script_or_style && (lbytes[i..].starts_with(b"</script>") || lbytes[i..].starts_with(b"</style>")) {
            in_script_or_style = false;
        }
        let ch = bytes[i] as char;
        if ch == '<' {
            in_tag = true;
            out.push(' ');
        } else if ch == '>' {
            in_tag = false;
        } else if !in_tag && !in_script_or_style {
            out.push(ch);
        }
        i += 1;
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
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

/* ---------------- Tool Schemas ---------------- */

fn def_spawn_agent() -> Value {
    json!({
        "name": "spawn_agent",
        "description": "Deploy a dedicated background agent named after its role (e.g. 'Search Agent', 'Repo Auditor', 'Web Researcher'). Agents talk only to Monitor and report back in one line. Set `auto_dissolve: true` (default) so one-shot agents self-dissolve upon completion, or `false` to keep the agent alive for follow-ups.",
        "parameters": {
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "Role-based display name, e.g. 'Search Agent' or 'Repo Auditor'" },
                "role": { "type": "string", "description": "2-4 word role title, e.g. 'Memory & Chat Search'" },
                "task": { "type": "string", "description": "Strict task brief and expected concise answer" },
                "auto_dissolve": { "type": "boolean", "description": "If true (default), agent self-dissolves once it reports its answer to Monitor; if false, stays Idle until Monitor dissolves it." }
            },
            "required": ["name", "role", "task"]
        }
    })
}

fn def_search_knowledge() -> Value {
    json!({
        "name": "search_knowledge",
        "description": "Fast ranked search across Memory Diary entries and Conversation Search Summaries, automatically falling back to full conversation transcripts when summaries have few matches (or when deep=true).",
        "parameters": {
            "type": "object",
            "properties": {
                "query": { "type": "string", "description": "Keywords, topic, project name, or question terms" },
                "deep": { "type": "boolean", "description": "Force scanning full transcripts in addition to summaries" }
            },
            "required": ["query"]
        }
    })
}

fn def_read_conversation() -> Value {
    json!({
        "name": "read_conversation",
        "description": "Read the full transcript and search summary of a specific conversation by ID.",
        "parameters": {
            "type": "object",
            "properties": { "id": { "type": "string" } },
            "required": ["id"]
        }
    })
}

fn def_rename_conversation() -> Value {
    json!({
        "name": "rename_conversation",
        "description": "Set or update the conversation title based on context or user request. Omit `id` (or pass 'current') to rename the active conversation.",
        "parameters": {
            "type": "object",
            "properties": {
                "id": { "type": "string", "description": "Optional conversation ID (defaults to active conversation)" },
                "title": { "type": "string", "description": "Short, clear 2-6 word title" }
            },
            "required": ["title"]
        }
    })
}

fn def_list_conversations() -> Value {
    json!({
        "name": "list_conversations",
        "description": "List conversations (chat and voice groups) with turn counts, archive state, and whether a search summary is needed.",
        "parameters": {
            "type": "object",
            "properties": {
                "include_archived": { "type": "boolean" }
            }
        }
    })
}

fn def_archive_conversation() -> Value {
    json!({
        "name": "archive_conversation",
        "description": "Archive (or restore) a conversation by ID without altering its turns.",
        "parameters": {
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "archived": { "type": "boolean", "description": "Defaults to true" }
            },
            "required": ["id"]
        }
    })
}

fn def_delete_conversation() -> Value {
    json!({
        "name": "delete_conversation",
        "description": "Permanently remove a broken, empty, or half-started conversation by ID.",
        "parameters": {
            "type": "object",
            "properties": { "id": { "type": "string" } },
            "required": ["id"]
        }
    })
}

fn def_set_conversation_kind() -> Value {
    json!({
        "name": "set_conversation_kind",
        "description": "Move a conversation between 'voice' and 'chat' groups (e.g. promote a useful voice thread to 'chat').",
        "parameters": {
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "kind": { "type": "string", "enum": ["chat", "voice"] }
            },
            "required": ["id", "kind"]
        }
    })
}

fn def_save_conversation_summary() -> Value {
    json!({
        "name": "save_conversation_summary",
        "description": "Save a concise bullet-point search summary on a conversation so future Search Agents can find facts without reading full transcripts.",
        "parameters": {
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "summary": { "type": "string", "description": "3-5 crisp bullet points covering topics, decisions, people, and keywords" }
            },
            "required": ["id", "summary"]
        }
    })
}

fn def_list_agents() -> Value {
    json!({
        "name": "list_agents",
        "description": "List background agents with their one-line status reports and final output.",
        "parameters": { "type": "object", "properties": {} }
    })
}

fn def_load_tools() -> Value {
    json!({
        "name": "load_tools",
        "description": "Load the full parameter schema of one or more tools from your Tool Directory so you can call them on the next step.",
        "parameters": {
            "type": "object",
            "properties": {
                "names": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "Exact tool names from your Tool Directory"
                }
            },
            "required": ["names"]
        }
    })
}

fn def_message_agent() -> Value {
    json!({
        "name": "message_agent",
        "description": "Send a follow-up task to an existing kept-alive agent by ID.",
        "parameters": {
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "task": { "type": "string", "description": "Clear follow-up task brief" }
            },
            "required": ["id", "task"]
        }
    })
}

fn def_dissolve_agent() -> Value {
    json!({
        "name": "dissolve_agent",
        "description": "Stop and dissolve a background agent by ID when you no longer need it in this conversation.",
        "parameters": {
            "type": "object",
            "properties": { "id": { "type": "string" } },
            "required": ["id"]
        }
    })
}

fn def_report_to_monitor() -> Value {
    json!({
        "name": "report_to_monitor",
        "description": "Report a concise one-line status update to Monitor. Optionally include a memory_suggestion for Monitor to decide whether to save in the memory diary.",
        "parameters": {
            "type": "object",
            "properties": {
                "status_line": { "type": "string", "description": "Single crisp line describing current progress or finding" },
                "memory_suggestion": { "type": "string", "description": "Optional brief fact or decision you suggest Monitor save to memory" }
            },
            "required": ["status_line"]
        }
    })
}

fn def_memory_list() -> Value {
    json!({
        "name": "memory_list",
        "description": "List compact paginated memory headers across tiers (Core, Recent 7d, Cold Archives) without flooding context.",
        "parameters": {
            "type": "object",
            "properties": {
                "tier": { "type": "string", "enum": ["all", "recent", "core", "archive"], "description": "Filter by memory tier (default 'all')" },
                "query": { "type": "string", "description": "Optional keyword filter" },
                "limit": { "type": "integer", "description": "Max entries per tier (default 20, max 40)" }
            }
        }
    })
}

fn def_memory_read() -> Value {
    json!({
        "name": "memory_read",
        "description": "Read the full Markdown body of a memory entry by ID or a Cold Archive file by filename (e.g. '2027-01-work.md').",
        "parameters": {
            "type": "object",
            "properties": { "id": { "type": "string" } },
            "required": ["id"]
        }
    })
}

fn def_memory_add() -> Value {
    json!({
        "name": "memory_add",
        "description": "Save a concise factual memory entry (Monitor-only). Automatically deduplicates & merges overlapping entries so memory stays clean. Use `tier=\"core\"` only for evergreen profile/preferences/active projects; use `tier=\"recent\"` (default) for dated notes that auto-archive after 7 days.",
        "parameters": {
            "type": "object",
            "properties": {
                "date": { "type": "string", "description": "Optional YYYY-MM-DD date (defaults to today)" },
                "title": { "type": "string", "description": "Short descriptive title" },
                "content": { "type": "string", "description": "Concise Markdown summary of what to remember (keep under 600 chars)" },
                "tags": { "type": "array", "items": { "type": "string" } },
                "tier": { "type": "string", "enum": ["recent", "core"], "description": "'recent' (7-day active diary, default) or 'core' (always-active pinned fact)" }
            },
            "required": ["title", "content"]
        }
    })
}

fn def_memory_edit() -> Value {
    json!({
        "name": "memory_edit",
        "description": "Edit an existing memory entry by ID, promote/demote its tier ('core' or 'recent'), or pass `tier=\"archive\"` to move it to Cold Archive immediately (Monitor-only).",
        "parameters": {
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "date": { "type": "string" },
                "title": { "type": "string" },
                "content": { "type": "string" },
                "tags": { "type": "array", "items": { "type": "string" } },
                "tier": { "type": "string", "enum": ["recent", "core", "archive"] }
            },
            "required": ["id"]
        }
    })
}

fn def_memory_delete() -> Value {
    json!({
        "name": "memory_delete",
        "description": "Delete an outdated memory entry by ID (Monitor-only).",
        "parameters": {
            "type": "object",
            "properties": { "id": { "type": "string" } },
            "required": ["id"]
        }
    })
}

fn def_run_shell() -> Value {
    json!({
        "name": "run_shell",
        "description": "Execute a shell command on macOS (read-only commands auto-run; mutating commands need your approval).",
        "parameters": {
            "type": "object",
            "properties": { "command": { "type": "string" } },
            "required": ["command"]
        }
    })
}

fn def_read_file() -> Value {
    json!({
        "name": "read_file",
        "description": "Read a local UTF-8 file (`~/` supported).",
        "parameters": {
            "type": "object",
            "properties": { "path": { "type": "string" } },
            "required": ["path"]
        }
    })
}

fn def_write_file() -> Value {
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
    })
}

fn def_edit_file() -> Value {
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
    })
}

fn def_search_files() -> Value {
    json!({
        "name": "search_files",
        "description": "Fast recursive code/text search across files using ripgrep (`rg`) or `grep`.",
        "parameters": {
            "type": "object",
            "properties": {
                "pattern": { "type": "string" },
                "path": { "type": "string", "description": "Directory or file path (`~/` supported)" }
            },
            "required": ["pattern", "path"]
        }
    })
}

fn def_web_search() -> Value {
    json!({
        "name": "web_search",
        "description": "Search the live web (DuckDuckGo Lite, zero API key required) for current documentation, packages, news, or facts.",
        "parameters": {
            "type": "object",
            "properties": { "query": { "type": "string" } },
            "required": ["query"]
        }
    })
}

fn def_web_fetch() -> Value {
    json!({
        "name": "web_fetch",
        "description": "Fetch any HTTP/HTTPS URL (webpage, JSON API, README, or llms.txt) and extract clean readable text.",
        "parameters": {
            "type": "object",
            "properties": { "url": { "type": "string" } },
            "required": ["url"]
        }
    })
}

fn def_github_cli() -> Value {
    json!({
        "name": "github_cli",
        "description": "Run authenticated GitHub CLI (`gh`) operations such as `pr list`, `issue list`, `repo view`, or `search repos`.",
        "parameters": {
            "type": "object",
            "properties": { "args": { "type": "string", "description": "Arguments passed to `gh`, e.g. `pr list --repo mgks/GitHubTree`" } },
            "required": ["args"]
        }
    })
}

fn def_mac_system() -> Value {
    json!({
        "name": "mac_system",
        "description": "Everyday macOS system tools: battery status, disk/uptime info, Spotlight file search, volume get/set, dark mode toggle, screenshot, clipboard, notifications, or opening apps/URLs.",
        "parameters": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["battery", "system_info", "spotlight_find", "volume_get", "volume_set", "dark_mode_toggle", "screenshot", "clipboard_get", "clipboard_set", "notify", "open"]
                },
                "value": { "type": "string", "description": "Query, volume 0-100, screenshot path, clipboard text, notification body, or app/URL" },
                "title": { "type": "string" }
            },
            "required": ["action"]
        }
    })
}

fn def_mac_personal() -> Value {
    json!({
        "name": "mac_personal",
        "description": "Interact with macOS personal apps: Apple Reminders (list/add), Calendar (today/upcoming events), Notes (create note), Music (status/play-pause), Shortcuts, or custom AppleScript.",
        "parameters": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["reminders_list", "reminders_add", "calendar_today", "notes_create", "music_status", "music_play_pause", "shortcut", "osascript"]
                },
                "text": { "type": "string", "description": "Reminder text, note body, Shortcut name, or AppleScript code" },
                "title": { "type": "string", "description": "Optional note title" }
            },
            "required": ["action"]
        }
    })
}

fn def_schedule_pulse() -> Value {
    json!({
        "name": "schedule_pulse",
        "description": "Schedule a recurring background reminder, shell check, or briefing in PulseEngine (cron or interval_secs).",
        "parameters": {
            "type": "object",
            "properties": {
                "id": { "type": "string" },
                "prompt": { "type": "string" },
                "command": { "type": "string" },
                "cron": { "type": "string" },
                "interval_secs": { "type": "integer" }
            },
            "required": ["id", "prompt"]
        }
    })
}

fn def_list_pulse() -> Value {
    json!({
        "name": "list_pulse",
        "description": "List all scheduled background Pulse jobs.",
        "parameters": { "type": "object", "properties": {} }
    })
}

fn def_remove_pulse() -> Value {
    json!({
        "name": "remove_pulse",
        "description": "Remove a scheduled background Pulse job by ID.",
        "parameters": {
            "type": "object",
            "properties": { "id": { "type": "string" } },
            "required": ["id"]
        }
    })
}

fn def_telegram_send_voice() -> Value {
    json!({
        "name": "telegram_send_voice",
        "description": "Speak text using Monitor's local voice and send it as a playable Telegram voice note.",
        "parameters": {
            "type": "object",
            "properties": {
                "text": { "type": "string", "description": "Natural spoken message to synthesize into a voice note" },
                "caption": { "type": "string", "description": "Optional short caption under the voice note" }
            },
            "required": ["text"]
        }
    })
}

fn def_telegram_send_file() -> Value {
    json!({
        "name": "telegram_send_file",
        "description": "Send any local file, image, audio, or video from the Mac to Telegram.",
        "parameters": {
            "type": "object",
            "properties": {
                "path": { "type": "string", "description": "Absolute or ~/ path to the file on the Mac" },
                "caption": { "type": "string", "description": "Optional caption" }
            },
            "required": ["path"]
        }
    })
}

fn def_telegram_send_screenshot() -> Value {
    json!({
        "name": "telegram_send_screenshot",
        "description": "Capture a fresh live screenshot of the Mac screen and send it to Telegram as a photo.",
        "parameters": {
            "type": "object",
            "properties": {
                "caption": { "type": "string", "description": "Optional caption" }
            }
        }
    })
}

fn def_telegram_send_poll() -> Value {
    json!({
        "name": "telegram_send_poll",
        "description": "Send an interactive poll on Telegram.",
        "parameters": {
            "type": "object",
            "properties": {
                "question": { "type": "string" },
                "options": { "type": "array", "items": { "type": "string" }, "description": "2 to 10 poll choices" },
                "is_anonymous": { "type": "boolean" },
                "allows_multiple_answers": { "type": "boolean" }
            },
            "required": ["question", "options"]
        }
    })
}

fn def_telegram_react() -> Value {
    json!({
        "name": "telegram_react",
        "description": "React to the latest Telegram message with a Telegram reaction emoji (e.g. 👍, 🔥, ❤️, 😂, 👀, 🎉).",
        "parameters": {
            "type": "object",
            "properties": {
                "emoji": { "type": "string" },
                "message_id": { "type": "integer", "description": "Optional specific message_id (defaults to latest incoming message)" }
            },
            "required": ["emoji"]
        }
    })
}

fn def_telegram_send_location() -> Value {
    json!({
        "name": "telegram_send_location",
        "description": "Send a Telegram map location pin. Omit latitude/longitude to send the Mac's current approximate location.",
        "parameters": {
            "type": "object",
            "properties": {
                "latitude": { "type": "number" },
                "longitude": { "type": "number" },
                "title": { "type": "string", "description": "Optional venue/place title" }
            }
        }
    })
}

fn def_telegram_send_message() -> Value {
    json!({
        "name": "telegram_send_message",
        "description": "Send an outbound text message to the user on Telegram ONLY when the user explicitly asks to message Telegram. Never call this to answer a Mac or Mobile Remote turn unless explicitly asked.",
        "parameters": {
            "type": "object",
            "properties": {
                "text": { "type": "string" }
            },
            "required": ["text"]
        }
    })
}

fn def_telegram_read_recent() -> Value {
    json!({
        "name": "telegram_read_recent",
        "description": "Read the most recent messages in the user's Telegram conversation thread (read-only; sends nothing to Telegram). Use this when asked on Mac or Remote to check or read recent Telegram messages.",
        "parameters": {
            "type": "object",
            "properties": {
                "limit": { "type": "integer", "description": "Number of recent turns to read (default 15, max 50)" }
            }
        }
    })
}
