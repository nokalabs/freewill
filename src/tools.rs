use crate::agents::AgentRegistry;
use crate::config::{home_dir, Config};
use crate::engine::{check_gate, is_safe_command, truncate, GatePolicy};
use crate::pulse::{self, PulseJob, PulseSchedule};
use serde_json::{json, Value};
use std::fs;
use std::path::Path;
use std::process::{Command, Stdio};

/// Read-only / safe tool subset exposed to spawned background worker Agents.
pub fn worker_safe_tool_definitions() -> Vec<Value> {
    vec![
        def_run_shell(),
        def_read_file(),
        def_search_files(),
        def_web_search(),
        def_web_fetch(),
        def_github_cli(),
        def_mac_screen_see(),
    ]
}

/// Complete high-frequency tool suite available to Freewill.
pub fn tool_definitions() -> Vec<Value> {
    vec![
        def_spawn_agent(),
        def_list_agents(),
        def_stop_agent(),
        def_run_shell(),
        def_read_file(),
        def_write_file(),
        def_edit_file(),
        def_search_files(),
        def_web_search(),
        def_web_fetch(),
        def_github_cli(),
        def_mac_screen_see(),
        def_mac_screen_act(),
        def_mac_system(),
        def_mac_personal(),
        def_update_memory(),
        def_schedule_pulse(),
        def_list_pulse(),
        def_remove_pulse(),
    ]
}

pub async fn execute_worker_safe_tool(name: &str, args: &Value) -> String {
    match name {
        "run_shell" => {
            let cmd = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
            if !is_safe_command(cmd) {
                return format!("Blocked in background worker (non-safe command): `{cmd}`");
            }
            run_shell_raw(cmd)
        }
        "read_file" => tool_read_file(args),
        "search_files" => tool_search_files(args),
        "web_search" => tool_web_search(args).await,
        "web_fetch" => tool_web_fetch(args).await,
        "mac_screen_see" => tool_mac_screen_see(),
        "github_cli" => {
            let gh_args = args.get("args").and_then(|v| v.as_str()).unwrap_or("");
            if !is_safe_gh(gh_args) {
                return format!("Blocked in background worker (mutating gh command): `gh {gh_args}`");
            }
            run_shell_raw(&format!("gh {gh_args}"))
        }
        _ => format!("Tool `{name}` unavailable in worker scope"),
    }
}

pub async fn execute_tool(
    name: &str,
    args: &Value,
    gate: &GatePolicy,
    cfg: &Config,
    agents: &AgentRegistry,
) -> String {
    match name {
        "spawn_agent" => {
            let agent_name = args
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("Worker")
                .to_string();
            let role = args
                .get("role")
                .and_then(|v| v.as_str())
                .unwrap_or("Researcher")
                .to_string();
            let task = args
                .get("task")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            if task.trim().is_empty() {
                return "Error: `task` is required".to_string();
            }
            let rec = agents.spawn_worker(cfg.clone(), agent_name, role, task).await;
            format!(
                "Spawned background agent `{}` (`{}` — {}). Check progress anytime via `list_agents`.",
                rec.id, rec.name, rec.role
            )
        }
        "list_agents" => {
            let list = agents.list().await;
            if list.is_empty() {
                return "No background agents spawned in this session.".to_string();
            }
            list.iter()
                .map(|r| {
                    let preview = if r.output.is_empty() {
                        r.current_step.clone()
                    } else {
                        truncate(&r.output, 900)
                    };
                    format!(
                        "- **{}** (`{}`, role: *{}*, status: `{:?}`): {}",
                        r.name, r.id, r.role, r.status, preview
                    )
                })
                .collect::<Vec<_>>()
                .join("\n\n")
        }
        "stop_agent" => {
            let id = args.get("id").and_then(|v| v.as_str()).unwrap_or("");
            if agents.stop(id).await {
                format!("Stopped `{id}`")
            } else {
                format!("Agent `{id}` was not active")
            }
        }
        "run_shell" => {
            let cmd = args.get("command").and_then(|v| v.as_str()).unwrap_or("");
            if cmd.is_empty() {
                return "Error: missing `command`".to_string();
            }
            if !check_gate(cmd, is_safe_command(cmd), gate).await {
                return format!("Denied by permission check: `{cmd}`");
            }
            run_shell_raw(cmd)
        }
        "read_file" => tool_read_file(args),
        "write_file" => {
            let path = expand_tilde(args.get("path").and_then(|v| v.as_str()).unwrap_or(""));
            let content = args.get("content").and_then(|v| v.as_str()).unwrap_or("");
            if !check_gate(&format!("write_file -> {path}"), is_in_freewill_home(&path), gate).await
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
            if !check_gate(&format!("edit_file -> {path}"), is_in_freewill_home(&path), gate).await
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
        "mac_screen_see" => tool_mac_screen_see(),
        "github_cli" => {
            let gh_args = args.get("args").and_then(|v| v.as_str()).unwrap_or("");
            let full = format!("gh {gh_args}");
            if !check_gate(&full, is_safe_gh(gh_args), gate).await {
                return format!("Denied by permission check: `{full}`");
            }
            run_shell_raw(&full)
        }
        "mac_system" => tool_mac_system(args, gate).await,
        "mac_personal" => tool_mac_personal(args, gate).await,
        "mac_screen_act" => tool_mac_screen_act(args, gate).await,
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
        _ => format!("Unknown tool: {name}"),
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

async fn tool_mac_system(args: &Value, gate: &GatePolicy) -> String {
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
            if !check_gate(&format!("screenshot -> {dest}"), false, gate).await {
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
            if !check_gate(&format!("open {value}"), false, gate).await {
                return "Denied by permission check".to_string();
            }
            match Command::new("open").arg(value).status() {
                Ok(_) => format!("Opened `{value}`"),
                Err(e) => format!("open error: {e}"),
            }
        }
        _ => format!("Unknown mac_system action `{action}`"),
    }
}

async fn tool_mac_personal(args: &Value, gate: &GatePolicy) -> String {
    let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
    let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");
    let title = args.get("title").and_then(|v| v.as_str()).unwrap_or("Note from Freewill");

    match action {
        "reminders_list" => run_osascript(
            "tell application \"Reminders\" to get name of reminders whose completed is false",
        ),
        "reminders_add" => {
            if !check_gate(&format!("Add Reminder: {text}"), false, gate).await {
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
            if !check_gate(&format!("Create Apple Note: {title}"), false, gate).await {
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
            if !check_gate(&format!("shortcuts run {text}"), false, gate).await {
                return "Denied by permission check".to_string();
            }
            match Command::new("shortcuts").args(["run", text]).output() {
                Ok(o) => String::from_utf8_lossy(&o.stdout).trim().to_string(),
                Err(e) => format!("shortcuts error: {e}"),
            }
        }
        "osascript" => {
            if !check_gate(&format!("osascript: {text}"), false, gate).await {
                return "Denied by permission check".to_string();
            }
            run_osascript(text)
        }
        _ => format!("Unknown mac_personal action `{action}`"),
    }
}

fn mac_ui_bin() -> String {
    dirs::home_dir()
        .map(|h| h.join(".cargo/bin/freewill-mac-ui"))
        .filter(|p| p.exists())
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| "freewill-mac-ui".to_string())
}

fn tool_mac_screen_see() -> String {
    match Command::new(mac_ui_bin()).arg("screen-elements").output() {
        Ok(o) => {
            let s = String::from_utf8_lossy(&o.stdout).to_string();
            if s.trim().is_empty() {
                "No visible screen text detected.".to_string()
            } else {
                truncate(&s, 7000)
            }
        }
        Err(e) => format!("freewill-mac-ui error: {e}"),
    }
}

async fn tool_mac_screen_act(args: &Value, gate: &GatePolicy) -> String {
    let action = args.get("action").and_then(|v| v.as_str()).unwrap_or("");
    let x = args.get("x").and_then(|v| v.as_i64()).unwrap_or(0);
    let y = args.get("y").and_then(|v| v.as_i64()).unwrap_or(0);
    let text = args.get("text").and_then(|v| v.as_str()).unwrap_or("");

    let desc = match action {
        "click" | "double_click" => format!("{action} screen at ({x}, {y})"),
        "type" => format!("type text on screen ({} chars)", text.len()),
        "hotkey" => format!("press hotkey `{text}`"),
        "open_url" => format!("open URL `{text}`"),
        _ => format!("mac_screen_act `{action}`"),
    };
    if !check_gate(&desc, false, gate).await {
        return format!("Denied by permission check: {desc}");
    }

    let bin = mac_ui_bin();
    let out = match action {
        "click" => Command::new(bin).args(["click", &x.to_string(), &y.to_string()]).output(),
        "double_click" => Command::new(bin).args(["double-click", &x.to_string(), &y.to_string()]).output(),
        "type" => Command::new(bin).args(["type", text]).output(),
        "hotkey" => Command::new(bin).args(["hotkey", text]).output(),
        "open_url" => Command::new("open").arg(text).output(),
        _ => return format!("Unknown mac_screen_act `{action}`"),
    };
    match out {
        Ok(o) => {
            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
            if s.is_empty() { "Done".to_string() } else { s }
        }
        Err(e) => format!("Screen action failed: {e}"),
    }
}

fn def_mac_screen_see() -> Value {
    json!({
        "name": "mac_screen_see",
        "description": "Inspect the live macOS screen using Apple Vision OCR: returns the frontmost app name and `[x, y] label` pixel coordinates for visible buttons, links, tabs, and fields on screen.",
        "parameters": { "type": "object", "properties": {} }
    })
}

fn def_mac_screen_act() -> Value {
    json!({
        "name": "mac_screen_act",
        "description": "Interact with apps and browsers on screen: open a URL, click or double-click at `[x, y]` coordinates returned by `mac_screen_see`, type text into the active input, or press keyboard shortcuts (`cmd+l`, `cmd+t`, `enter`, `tab`). Never enter passwords or bypass CAPTCHAs/2FA—pause and ask the user to complete sensitive auth steps.",
        "parameters": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["open_url", "click", "double_click", "type", "hotkey"]
                },
                "x": { "type": "integer", "description": "Screen X coordinate for click/double_click" },
                "y": { "type": "integer", "description": "Screen Y coordinate for click/double_click" },
                "text": { "type": "string", "description": "URL for open_url, text for type, or key combo like 'cmd+l' / 'enter' for hotkey" }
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
        "description": "Hand a dedicated task to a background agent that works while you keep talking to the user. Spawn several at once for independent tasks and stop them when no longer needed. Give each a short human first name (e.g. Maya, Arjun, Zoya) and a role. Each agent reports back to you in one line; the user sees them in the Active agents window.",
        "parameters": {
            "type": "object",
            "properties": {
                "name": { "type": "string", "description": "Short human first name, e.g. 'Maya'" },
                "role": { "type": "string", "description": "2-5 word role title, e.g. 'GitHub & Web Researcher'" },
                "task": { "type": "string", "description": "Complete task brief and expected output" }
            },
            "required": ["name", "role", "task"]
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

fn def_stop_agent() -> Value {
    json!({
        "name": "stop_agent",
        "description": "Stop a running background sub-agent by ID (e.g. 'agent-1').",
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

fn def_update_memory() -> Value {
    json!({
        "name": "update_memory",
        "description": "Save persistent Markdown memory into ~/.freewill/memory.md (or ~/.freewill/memory/<topic>.md).",
        "parameters": {
            "type": "object",
            "properties": {
                "markdown": { "type": "string" },
                "topic": { "type": "string" }
            },
            "required": ["markdown"]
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
