//! Native tool executors & schemas for Freewill's Focus Modes:
//!   1. `mac_dictate`  — Wispr-Flow-style focused input inspection, instant paste & surgical field editing
//!   2. `mac_browser`  — Default-browser-first web search, tab navigation & page search
//!   3. `safe_files`   — Headless file browsing, moving, renaming, sorting, Bin-only trash & undo ledger
//!   4. `sandbox_tool` — Sandboxed micro-scripts (`~/.freewill/sandbox/`) with Finder preview & APFS rollback

use crate::config::home_dir;
use crate::engine::{check_gate, truncate, GatePolicy};
use crate::gatekeeper::PermissionGroup;
use crate::safety::{self, SandboxRunManifest, UndoItem};
use crate::tools::NATIVE_BRIDGE_URL;
use chrono::Utc;
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use tokio::time::{timeout, Duration};

fn expand_tilde(p: &str) -> String {
    if let Some(rest) = p.trim().strip_prefix("~/") {
        if let Some(h) = dirs::home_dir() {
            return h.join(rest).to_string_lossy().to_string();
        }
    } else if p.trim() == "~" {
        if let Some(h) = dirs::home_dir() {
            return h.to_string_lossy().to_string();
        }
    }
    p.trim().to_string()
}

/* =========================================================================
 * 1. DICTATION & SURGICAL INPUT FIELD EDITING (`mac_dictate`)
 * ========================================================================= */

pub async fn tool_mac_dictate(
    args: &Value,
    gate: &GatePolicy,
    session_id: Option<&str>,
) -> String {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("inspect_field");

    if action != "inspect_field" {
        let desc = format!("dictate `{action}` into focused input");
        if !check_gate(session_id, PermissionGroup::Device, &desc, false, gate).await {
            return format!("Denied by permission check: {desc}");
        }
    }

    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(8))
        .build()
        .unwrap_or_default();

    match http
        .post(format!("{NATIVE_BRIDGE_URL}/dictate"))
        .json(args)
        .send()
        .await
    {
        Ok(resp) => resp
            .text()
            .await
            .unwrap_or_else(|e| format!("{{\"ok\":false,\"error\":\"{e}\"}}")),
        Err(_) => {
            "Error: Native Freewill macOS bridge (`127.0.0.1:3778`) is offline. Launch Freewill.app to use live dictation & field editing.".to_string()
        }
    }
}

/* =========================================================================
 * 2. DEFAULT-BROWSER-FIRST WEB NAVIGATION (`mac_browser`)
 * ========================================================================= */

#[derive(Debug, Clone)]
struct BrowserProfile {
    app_name: &'static str,
    bundle_id: &'static str,
    /// "safari" | "chromium" | "generic"
    family: &'static str,
}

const KNOWN_BROWSERS: &[BrowserProfile] = &[
    BrowserProfile { app_name: "Safari", bundle_id: "com.apple.Safari", family: "safari" },
    BrowserProfile { app_name: "Arc", bundle_id: "company.thebrowser.Browser", family: "chromium" },
    BrowserProfile { app_name: "Brave Browser", bundle_id: "com.brave.Browser", family: "chromium" },
    BrowserProfile { app_name: "Google Chrome", bundle_id: "com.google.Chrome", family: "chromium" },
    BrowserProfile { app_name: "Microsoft Edge", bundle_id: "com.microsoft.edgemac", family: "chromium" },
    BrowserProfile { app_name: "Vivaldi", bundle_id: "com.vivaldi.Vivaldi", family: "chromium" },
    BrowserProfile { app_name: "Orion", bundle_id: "com.kagi.kagimacOS", family: "safari" },
    BrowserProfile { app_name: "Firefox", bundle_id: "org.mozilla.firefox", family: "generic" },
    BrowserProfile { app_name: "Zen", bundle_id: "app.zen-browser.zen", family: "generic" },
];

fn detect_default_browser() -> BrowserProfile {
    // Query LaunchServices HTTPS handler via plutil/python3 or Swift one-liner fallback
    if let Some(home) = dirs::home_dir() {
        let plist = home.join(
            "Library/Preferences/com.apple.LaunchServices/com.apple.launchservices.secure.plist",
        );
        if plist.exists() {
            if let Ok(out) = Command::new("/usr/bin/plutil")
                .args(["-convert", "json", "-o", "-", &plist.to_string_lossy()])
                .output()
            {
                if let Ok(val) = serde_json::from_slice::<Value>(&out.stdout) {
                    if let Some(arr) = val.get("LSHandlers").and_then(|v| v.as_array()) {
                        for item in arr {
                            let scheme = item
                                .get("LSHandlerURLScheme")
                                .and_then(|s| s.as_str())
                                .unwrap_or("");
                            if scheme.eq_ignore_ascii_case("https") || scheme.eq_ignore_ascii_case("http") {
                                if let Some(role) = item
                                    .get("LSHandlerRoleAll")
                                    .and_then(|r| r.as_str())
                                {
                                    let low = role.to_ascii_lowercase();
                                    if let Some(found) = KNOWN_BROWSERS
                                        .iter()
                                        .find(|b| b.bundle_id.to_ascii_lowercase() == low)
                                    {
                                        return found.clone();
                                    }
                                }
                            }
                        }
                    }
                }
            }
        }
    }
    KNOWN_BROWSERS[0].clone() // Safari fallback on macOS
}

fn resolve_browser_profile(requested: Option<&str>) -> BrowserProfile {
    if let Some(req) = requested.map(str::trim).filter(|s| !s.is_empty()) {
        let low = req.to_ascii_lowercase();
        if let Some(b) = KNOWN_BROWSERS.iter().find(|b| {
            b.app_name.to_ascii_lowercase().contains(&low)
                || b.bundle_id.to_ascii_lowercase().contains(&low)
        }) {
            return b.clone();
        }
    }
    detect_default_browser()
}

fn run_applescript(script: &str) -> Result<String, String> {
    match Command::new("/usr/bin/osascript").args(["-e", script]).output() {
        Ok(o) if o.status.success() => Ok(String::from_utf8_lossy(&o.stdout).trim().to_string()),
        Ok(o) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Err(e) => Err(e.to_string()),
    }
}

pub async fn tool_mac_browser(
    args: &Value,
    gate: &GatePolicy,
    session_id: Option<&str>,
) -> String {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("status");
    let requested_browser = args.get("browser").and_then(|v| v.as_str());
    let query_or_url = args
        .get("url")
        .or_else(|| args.get("query"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();

    let default_b = detect_default_browser();
    let target_b = resolve_browser_profile(requested_browser);

    if action == "status" {
        let running_out = run_applescript(
            "tell application \"System Events\" to get name of every process whose background only is false",
        )
        .unwrap_or_default();
        let running_browsers: Vec<&str> = KNOWN_BROWSERS
            .iter()
            .filter(|b| running_out.contains(b.app_name))
            .map(|b| b.app_name)
            .collect();

        let active_tab = match target_b.family {
            "safari" if running_browsers.contains(&target_b.app_name) => run_applescript(&format!(
                "tell application {:?} to if (count of windows) > 0 then get (name of current tab of front window) & \" | \" & (URL of current tab of front window)",
                target_b.app_name
            ))
            .unwrap_or_default(),
            "chromium" if running_browsers.contains(&target_b.app_name) => run_applescript(&format!(
                "tell application {:?} to if (count of windows) > 0 then get (title of active tab of front window) & \" | \" & (URL of active tab of front window)",
                target_b.app_name
            ))
            .unwrap_or_default(),
            _ => String::new(),
        };

        return json!({
            "default_browser": default_b.app_name,
            "target_browser": target_b.app_name,
            "running_browsers": running_browsers,
            "active_tab": active_tab,
        })
        .to_string();
    }

    let desc = format!("browser `{action}` in {}", target_b.app_name);
    if !check_gate(session_id, PermissionGroup::Device, &desc, false, gate).await {
        return format!("Denied by permission check: {desc}");
    }

    match action {
        "open_url" => {
            if query_or_url.is_empty() {
                return "Error: `url` is required for `open_url`.".to_string();
            }
            let full_url = if query_or_url.contains("://") {
                query_or_url.to_string()
            } else {
                format!("https://{query_or_url}")
            };
            let st = if requested_browser.is_some() {
                Command::new("/usr/bin/open")
                    .args(["-a", target_b.app_name, &full_url])
                    .status()
            } else {
                // Respects macOS default browser natively
                Command::new("/usr/bin/open").arg(&full_url).status()
            };
            match st {
                Ok(s) if s.success() => format!("Opened `{full_url}` in {}.", target_b.app_name),
                _ => format!("Error: could not open `{full_url}` in {}.", target_b.app_name),
            }
        }

        "search" => {
            if query_or_url.is_empty() {
                return "Error: `query` is required for `search`.".to_string();
            }
            let encoded: String = query_or_url
                .bytes()
                .map(|b| match b {
                    b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' => {
                        (b as char).to_string()
                    }
                    b' ' => "+".to_string(),
                    _ => format!("%{:02X}", b),
                })
                .collect();
            let engine = args
                .get("engine")
                .and_then(|v| v.as_str())
                .unwrap_or("google");
            let search_url = if engine.eq_ignore_ascii_case("duckduckgo") || engine.eq_ignore_ascii_case("ddg") {
                format!("https://duckduckgo.com/?q={encoded}")
            } else {
                format!("https://www.google.com/search?q={encoded}")
            };
            let st = if requested_browser.is_some() {
                Command::new("/usr/bin/open")
                    .args(["-a", target_b.app_name, &search_url])
                    .status()
            } else {
                Command::new("/usr/bin/open").arg(&search_url).status()
            };
            match st {
                Ok(s) if s.success() => {
                    format!("Opened search for {:?} in {}.", query_or_url, target_b.app_name)
                }
                _ => format!("Error: failed launching browser search in {}.", target_b.app_name),
            }
        }

        "switch_tab" => {
            if query_or_url.is_empty() {
                return "Error: provide `query` (tab title or URL substring) for `switch_tab`.".to_string();
            }
            let script = match target_b.family {
                "safari" => format!(
                    "tell application {:?}\nactivate\nrepeat with w in windows\nset idx to 0\nrepeat with t in tabs of w\nset idx to idx + 1\nif (name of t contains {:?}) or (URL of t contains {:?}) then\nset current tab of w to t\nset index of w to 1\nreturn \"Switched to tab: \" & (name of t)\nend if\nend repeat\nend repeat\nend tell\nreturn \"No matching tab found\"",
                    target_b.app_name, query_or_url, query_or_url
                ),
                "chromium" => format!(
                    "tell application {:?}\nactivate\nrepeat with w in windows\nset idx to 0\nrepeat with t in tabs of w\nset idx to idx + 1\nif (title of t contains {:?}) or (URL of t contains {:?}) then\nset active tab index of w to idx\nset index of w to 1\nreturn \"Switched to tab: \" & (title of t)\nend if\nend repeat\nend repeat\nend tell\nreturn \"No matching tab found\"",
                    target_b.app_name, query_or_url, query_or_url
                ),
                _ => return format!("Direct tab switching via AppleScript is not exposed by {}; use `mac_screen_see` + `mac_screen_act`.", target_b.app_name),
            };
            run_applescript(&script).unwrap_or_else(|e| format!("Tab switch error: {e}"))
        }

        "new_tab" | "focus_address_bar" | "back" | "forward" | "reload" | "find_on_page" => {
            let _ = Command::new("/usr/bin/open")
                .args(["-a", target_b.app_name])
                .status();
            tokio::time::sleep(Duration::from_millis(140)).await;

            let http = reqwest::Client::builder()
                .timeout(Duration::from_secs(5))
                .build()
                .unwrap_or_default();
            let hotkey = match action {
                "new_tab" => "cmd+t",
                "focus_address_bar" => "cmd+l",
                "back" => "cmd+[",
                "forward" => "cmd+]",
                "reload" => "cmd+r",
                "find_on_page" => "cmd+f",
                _ => "cmd+l",
            };
            let _ = http
                .post(format!("{NATIVE_BRIDGE_URL}/act"))
                .json(&json!({ "action": "hotkey", "text": hotkey }))
                .send()
                .await;

            if action == "find_on_page" && !query_or_url.is_empty() {
                tokio::time::sleep(Duration::from_millis(100)).await;
                let _ = http
                    .post(format!("{NATIVE_BRIDGE_URL}/dictate"))
                    .json(&json!({ "action": "replace_all", "text": query_or_url }))
                    .send()
                    .await;
                return format!("Opened Find bar in {} for {:?}.", target_b.app_name, query_or_url);
            }
            format!("Executed `{action}` ({hotkey}) in {}.", target_b.app_name)
        }

        _ => format!("Unknown `mac_browser` action `{action}`."),
    }
}

/* =========================================================================
 * 3. HEADLESS SAFE FILESYSTEM MANAGER (`safe_files`)
 * ========================================================================= */

pub async fn tool_safe_files(
    args: &Value,
    gate: &GatePolicy,
    session_id: Option<&str>,
) -> String {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("list");
    let raw_path = args.get("path").and_then(|v| v.as_str()).unwrap_or(".");
    let path_str = expand_tilde(raw_path);
    let path = PathBuf::from(&path_str);

    match action {
        "list" => {
            if !path.exists() {
                return format!("Error: `{path_str}` does not exist.");
            }
            if path.is_file() {
                let sz = fs::metadata(&path).map(|m| m.len()).unwrap_or(0);
                return format!("File: `{path_str}` ({} bytes)", sz);
            }
            let sort_by = args
                .get("sort_by")
                .and_then(|v| v.as_str())
                .unwrap_or("name");
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(80)
                .clamp(1, 250) as usize;

            let Ok(rd) = fs::read_dir(&path) else {
                return format!("Error: could not read directory `{path_str}`.");
            };
            let mut rows: Vec<(String, bool, u64, i64)> = Vec::new();
            for entry in rd.flatten() {
                let name = entry.file_name().to_string_lossy().to_string();
                if name == ".DS_Store" {
                    continue;
                }
                let Ok(meta) = entry.metadata() else {
                    continue;
                };
                let mtime = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map(|d| d.as_secs() as i64)
                    .unwrap_or(0);
                rows.push((name, meta.is_dir(), meta.len(), mtime));
            }

            match sort_by {
                "size" => rows.sort_by(|a, b| b.2.cmp(&a.2)),
                "modified" => rows.sort_by(|a, b| b.3.cmp(&a.3)),
                _ => rows.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.to_lowercase().cmp(&b.0.to_lowercase()))),
            }

            let total = rows.len();
            let lines: Vec<String> = rows
                .into_iter()
                .take(limit)
                .map(|(name, is_dir, sz, _)| {
                    if is_dir {
                        format!("📁 {name}/")
                    } else {
                        format!("📄 {name} ({})", human_bytes(sz))
                    }
                })
                .collect();
            format!(
                "Directory `{path_str}` ({total} items, sorted by {sort_by}):\n{}",
                lines.join("\n")
            )
        }

        "stats" => {
            if !path.is_dir() {
                return format!("Error: `{path_str}` is not a directory.");
            }
            let Ok(rd) = fs::read_dir(&path) else {
                return format!("Error reading `{path_str}`.");
            };
            let mut by_ext: BTreeMap<String, (usize, u64)> = BTreeMap::new();
            let mut dirs = 0usize;
            for entry in rd.flatten() {
                let Ok(meta) = entry.metadata() else { continue };
                if meta.is_dir() {
                    dirs += 1;
                } else {
                    let ext = entry
                        .path()
                        .extension()
                        .and_then(|e| e.to_str())
                        .map(|s| s.to_ascii_lowercase())
                        .unwrap_or_else(|| "(no ext)".to_string());
                    let slot = by_ext.entry(ext).or_insert((0, 0));
                    slot.0 += 1;
                    slot.1 += meta.len();
                }
            }
            let summary: Vec<String> = by_ext
                .into_iter()
                .map(|(ext, (cnt, bytes))| format!("- .{ext}: {cnt} file(s), {}", human_bytes(bytes)))
                .collect();
            format!(
                "Stats for `{path_str}` ({dirs} subfolder(s)):\n{}",
                if summary.is_empty() {
                    "No files.".to_string()
                } else {
                    summary.join("\n")
                }
            )
        }

        "reveal_in_finder" => {
            if !path.exists() {
                return format!("Error: `{path_str}` does not exist.");
            }
            let st = if path.is_dir() {
                Command::new("/usr/bin/open").arg(&path).status()
            } else {
                Command::new("/usr/bin/open").args(["-R", &path_str]).status()
            };
            match st {
                Ok(s) if s.success() => format!("Opened `{path_str}` in Finder at the front of the screen."),
                _ => format!("Error: failed revealing `{path_str}` in Finder."),
            }
        }

        "mkdir" => {
            let abs = match safety::validate_user_mutable_path(&path) {
                Ok(p) => p,
                Err(msg) => return msg,
            };
            if !check_gate(
                session_id,
                PermissionGroup::Files,
                &format!("create folder `{}`", abs.display()),
                false,
                gate,
            )
            .await
            {
                return "Denied by permission check.".to_string();
            }
            if abs.exists() {
                return format!("Directory `{}` already exists.", abs.display());
            }
            match fs::create_dir_all(&abs) {
                Ok(_) => {
                    let id = safety::record_undo_batch(
                        &format!("mkdir {}", abs.display()),
                        vec![UndoItem {
                            op: "mkdir".to_string(),
                            from_path: String::new(),
                            to_path: abs.to_string_lossy().to_string(),
                        }],
                    )
                    .unwrap_or_default();
                    format!("Created folder `{}` (undo_id: `{id}`).", abs.display())
                }
                Err(e) => format!("mkdir error: {e}"),
            }
        }

        "move" | "rename" | "copy" => {
            let mut pairs: Vec<(PathBuf, PathBuf)> = Vec::new();
            if let Some(arr) = args.get("items").and_then(|v| v.as_array()) {
                for item in arr {
                    let f = expand_tilde(item.get("from").and_then(|v| v.as_str()).unwrap_or(""));
                    let t = expand_tilde(item.get("to").and_then(|v| v.as_str()).unwrap_or(""));
                    if !f.is_empty() && !t.is_empty() {
                        pairs.push((PathBuf::from(f), PathBuf::from(t)));
                    }
                }
            } else {
                let dst = expand_tilde(args.get("destination").and_then(|v| v.as_str()).unwrap_or(""));
                if !path_str.is_empty() && !dst.is_empty() {
                    pairs.push((path.clone(), PathBuf::from(dst)));
                }
            }

            if pairs.is_empty() {
                return "Error: provide `path` + `destination` (or `items: [{from, to}]`).".to_string();
            }

            for (src, dst) in &pairs {
                if let Err(e) = safety::validate_user_mutable_path(src) {
                    return e;
                }
                if let Err(e) = safety::validate_user_mutable_path(dst) {
                    return e;
                }
            }

            let desc = format!("{action} {} item(s)", pairs.len());
            if !check_gate(session_id, PermissionGroup::Files, &desc, false, gate).await {
                return format!("Denied by permission check: {desc}");
            }

            let mut undo_items = Vec::new();
            let mut completed = 0usize;
            let mut errors = Vec::new();

            for (src, raw_dst) in pairs {
                if !src.exists() {
                    errors.push(format!("missing `{}`", src.display()));
                    continue;
                }
                // If `raw_dst` is an existing directory, place `src.file_name()` inside it
                let mut final_dst = if raw_dst.is_dir() {
                    if let Some(fname) = src.file_name() {
                        raw_dst.join(fname)
                    } else {
                        raw_dst
                    }
                } else {
                    raw_dst
                };

                if final_dst.exists() {
                    final_dst = collision_safe_path(&final_dst);
                }
                if let Some(parent) = final_dst.parent() {
                    let _ = fs::create_dir_all(parent);
                }

                if action == "copy" {
                    match fs::copy(&src, &final_dst) {
                        Ok(_) => {
                            completed += 1;
                            undo_items.push(UndoItem {
                                op: "copy".to_string(),
                                from_path: src.to_string_lossy().to_string(),
                                to_path: final_dst.to_string_lossy().to_string(),
                            });
                        }
                        Err(e) => errors.push(format!("{}: {e}", src.display())),
                    }
                } else {
                    match safety::move_path_cross_device(&src, &final_dst) {
                        Ok(_) => {
                            completed += 1;
                            undo_items.push(UndoItem {
                                op: "move".to_string(),
                                from_path: src.to_string_lossy().to_string(),
                                to_path: final_dst.to_string_lossy().to_string(),
                            });
                        }
                        Err(e) => errors.push(format!("{}: {e}", src.display())),
                    }
                }
            }

            let batch_id = safety::record_undo_batch(&desc, undo_items).unwrap_or_default();
            let err_note = if errors.is_empty() {
                String::new()
            } else {
                format!(" Issues: {}.", errors.join("; "))
            };
            format!(
                "Completed `{action}` for {completed} item(s) (reversible undo_id: `{batch_id}`).{err_note}"
            )
        }

        "trash" => {
            let user_confirmed = args
                .get("user_confirmed")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            let mut targets: Vec<PathBuf> = Vec::new();
            if let Some(arr) = args.get("paths").and_then(|v| v.as_array()) {
                for v in arr {
                    if let Some(s) = v.as_str() {
                        let exp = expand_tilde(s);
                        if !exp.is_empty() {
                            targets.push(PathBuf::from(exp));
                        }
                    }
                }
            } else if !raw_path.trim().is_empty() && raw_path != "." {
                targets.push(path);
            }

            if targets.is_empty() {
                return "Error: provide `paths` (array) or `path` to move to macOS Bin.".to_string();
            }

            for t in &targets {
                if let Err(msg) = safety::validate_user_mutable_path(t) {
                    return msg;
                }
            }

            if !user_confirmed {
                let names: Vec<String> = targets
                    .iter()
                    .map(|p| format!("`{}`", p.display()))
                    .collect();
                return format!(
                    "Confirmation required before moving {} item(s) to macOS Bin: {}. Repeat these exact items to the user and ask for explicit verbal or written confirmation, then call `safe_files` with `action: \"trash\"` and `user_confirmed: true`.",
                    names.len(),
                    names.join(", ")
                );
            }

            let desc = format!("move {} item(s) to macOS Bin (recoverable)", targets.len());
            if !check_gate(session_id, PermissionGroup::Files, &desc, false, gate).await {
                return "Denied by user permission check.".to_string();
            }

            let mut undo_items = Vec::new();
            let mut trashed = 0usize;
            let mut errors = Vec::new();
            for t in targets {
                match safety::move_single_to_macos_trash(&t) {
                    Ok(trash_dest) => {
                        trashed += 1;
                        undo_items.push(UndoItem {
                            op: "trash".to_string(),
                            from_path: t.to_string_lossy().to_string(),
                            to_path: trash_dest.to_string_lossy().to_string(),
                        });
                    }
                    Err(e) => errors.push(format!("{}: {e}", t.display())),
                }
            }
            let batch_id = safety::record_undo_batch(&desc, undo_items).unwrap_or_default();
            let err_note = if errors.is_empty() {
                String::new()
            } else {
                format!(" Issues: {}.", errors.join("; "))
            };
            format!(
                "Moved {trashed} item(s) to macOS Bin (100% recoverable from Bin or via `safe_files(action: \"undo_last\")`, undo_id: `{batch_id}`).{err_note}"
            )
        }

        "undo_last" => {
            let batch_id = args.get("batch_id").and_then(|v| v.as_str());
            match safety::undo_batch(batch_id) {
                Ok(msg) => msg,
                Err(e) => format!("Undo error: {e}"),
            }
        }

        "ledger" => {
            let recent = safety::recent_undo_batches(10);
            if recent.is_empty() {
                "Undo ledger is empty.".to_string()
            } else {
                serde_json::to_string_pretty(&recent).unwrap_or_default()
            }
        }

        _ => format!("Unknown `safe_files` action `{action}`."),
    }
}

fn collision_safe_path(dst: &Path) -> PathBuf {
    let parent = dst.parent().unwrap_or_else(|| Path::new("."));
    let stem = dst.file_stem().and_then(|s| s.to_str()).unwrap_or("item");
    let ext = dst
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| format!(".{e}"))
        .unwrap_or_default();
    for n in 2..1000 {
        let cand = parent.join(format!("{stem} ({n}){ext}"));
        if !cand.exists() {
            return cand;
        }
    }
    parent.join(format!("{stem}-{}{ext}", Utc::now().timestamp_millis()))
}

fn human_bytes(b: u64) -> String {
    const KB: f64 = 1024.0;
    const MB: f64 = KB * 1024.0;
    const GB: f64 = MB * 1024.0;
    let f = b as f64;
    if f >= GB {
        format!("{:.2} GB", f / GB)
    } else if f >= MB {
        format!("{:.1} MB", f / MB)
    } else if f >= KB {
        format!("{:.1} KB", f / KB)
    } else {
        format!("{b} B")
    }
}

/* =========================================================================
 * 4. SANDBOXED MICRO-TOOLS & REVERSIBLE SCRIPTS (`sandbox_tool`)
 * ========================================================================= */

pub async fn tool_sandbox_tool(
    args: &Value,
    gate: &GatePolicy,
    session_id: Option<&str>,
) -> String {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("list_runs");

    let Ok(root) = home_dir() else {
        return "Error: could not resolve `~/.freewill`.".to_string();
    };
    let sandbox_root = root.join("sandbox");
    let tools_dir = sandbox_root.join("tools");
    let runs_dir = sandbox_root.join("runs");
    let _ = fs::create_dir_all(&tools_dir);
    let _ = fs::create_dir_all(&runs_dir);

    match action {
        "stage" => {
            let raw_name = args.get("name").and_then(|v| v.as_str()).unwrap_or("micro_tool");
            let slug: String = raw_name
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
                .collect();
            let lang = args
                .get("language")
                .and_then(|v| v.as_str())
                .unwrap_or("python")
                .to_ascii_lowercase();
            let code = args.get("code").and_then(|v| v.as_str()).unwrap_or("");
            let target_raw = args.get("target_dir").and_then(|v| v.as_str()).unwrap_or("");

            if code.trim().is_empty() || target_raw.trim().is_empty() {
                return "Error: `name`, `target_dir`, and `code` are required to stage a sandbox micro-tool.".to_string();
            }

            if let Err(reason) = safety::check_script_source_safety(code) {
                return reason;
            }

            let target_dir = PathBuf::from(expand_tilde(target_raw));
            let target_abs = match safety::validate_user_mutable_path(&target_dir) {
                Ok(p) => p,
                Err(reason) => return reason,
            };
            if !target_abs.is_dir() {
                return format!("Error: target directory `{}` does not exist.", target_abs.display());
            }

            let (filename, runtime_bin) = match lang.as_str() {
                "python" | "python3" | "py" => ("script.py", "python3"),
                "node" | "javascript" | "js" | "mjs" => ("script.mjs", "node"),
                "sh" | "bash" | "shell" => ("script.sh", "/bin/sh"),
                _ => return format!("Error: unsupported sandbox language `{lang}` (use `python`, `node`, or `sh`)."),
            };

            // Verify runtime exists on the user's Mac before promising we can run it
            let runtime_ok = Path::new(runtime_bin).exists()
                || Command::new("which")
                    .arg(runtime_bin)
                    .output()
                    .map(|o| o.status.success())
                    .unwrap_or(false);
            if !runtime_ok {
                return format!(
                    "Capability unavailable: `{runtime_bin}` is not installed on this Mac. Choose another supported language (`python`, `node`, or `sh`) or tell the user clearly."
                );
            }

            let tool_folder = tools_dir.join(&slug);
            let _ = fs::create_dir_all(&tool_folder);
            let script_path = tool_folder.join(filename);
            if let Err(e) = fs::write(&script_path, code) {
                return format!("Error writing staged script: {e}");
            }
            let meta_json = json!({
                "name": slug,
                "language": lang,
                "runtime": runtime_bin,
                "script_path": script_path.to_string_lossy(),
                "target_dir": target_abs.to_string_lossy(),
                "staged_at": Utc::now().to_rfc3339(),
            });
            let _ = fs::write(
                tool_folder.join("meta.json"),
                serde_json::to_string_pretty(&meta_json).unwrap_or_default(),
            );

            // Bring the target folder in Finder to the front of the user's screen for visual confirmation!
            let _ = Command::new("/usr/bin/open").arg(&target_abs).status();

            format!(
                "Staged micro-tool `{slug}` at `{}` and opened `{}` in Finder at the front of the screen. Now repeat back clearly to the user what changes will be made in `{}` and ask for explicit confirmation before calling `sandbox_tool(action: \"run\", name: \"{slug}\", user_confirmed: true)`.",
                script_path.display(),
                target_abs.display(),
                target_abs.display()
            )
        }

        "dry_run" | "run" => {
            let slug: String = args
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("micro_tool")
                .chars()
                .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '_' })
                .collect();
            let meta_path = tools_dir.join(&slug).join("meta.json");
            if !meta_path.exists() {
                return format!("Error: staged micro-tool `{slug}` not found. Call `stage` first.");
            }
            let Ok(meta_val) =
                serde_json::from_str::<Value>(&fs::read_to_string(&meta_path).unwrap_or_default())
            else {
                return "Error: corrupt sandbox metadata.".to_string();
            };

            let script_path = PathBuf::from(
                meta_val
                    .get("script_path")
                    .and_then(|v| v.as_str())
                    .unwrap_or(""),
            );
            let runtime_bin = meta_val
                .get("runtime")
                .and_then(|v| v.as_str())
                .unwrap_or("python3")
                .to_string();
            let target_dir = PathBuf::from(
                args.get("target_dir")
                    .and_then(|v| v.as_str())
                    .map(expand_tilde)
                    .unwrap_or_else(|| {
                        meta_val
                            .get("target_dir")
                            .and_then(|v| v.as_str())
                            .unwrap_or("")
                            .to_string()
                    }),
            );

            let code = fs::read_to_string(&script_path).unwrap_or_default();
            if let Err(reason) = safety::check_script_source_safety(&code) {
                return reason;
            }
            let target_abs = match safety::validate_user_mutable_path(&target_dir) {
                Ok(p) => p,
                Err(reason) => return reason,
            };

            let is_dry = action == "dry_run";
            if !is_dry {
                let confirmed = args
                    .get("user_confirmed")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if !confirmed {
                    let _ = Command::new("/usr/bin/open").arg(&target_abs).status();
                    return format!(
                        "User confirmation required: `{}` is open in Finder. Clearly repeat what `{slug}` will do and get the user's explicit confirmation, then call `sandbox_tool` with `action: \"run\"` and `user_confirmed: true`.",
                        target_abs.display()
                    );
                }
                let gate_desc = format!(
                    "run sandbox micro-tool `{slug}` on `{}`",
                    target_abs.display()
                );
                if !check_gate(session_id, PermissionGroup::Commands, &gate_desc, false, gate).await
                {
                    return format!("Denied by permission check: {gate_desc}");
                }
            }

            let before_snap = match safety::snapshot_directory(&target_abs, 10_000) {
                Ok(s) => s,
                Err(e) => return format!("Could not snapshot directory before execution: {e}"),
            };

            let sp = script_path.clone();
            let td = target_abs.clone();
            let rb = runtime_bin.clone();
            let exec_res = timeout(
                Duration::from_secs(30),
                tokio::task::spawn_blocking(move || {
                    let mut cmd = Command::new(&rb);
                    cmd.arg(&sp)
                        .current_dir(&td)
                        .env("FREEWILL_TARGET_DIR", &td)
                        .env("FREEWILL_DRY_RUN", if is_dry { "1" } else { "0" })
                        .stdin(Stdio::null());
                    if is_dry {
                        cmd.arg("--dry-run");
                    }
                    cmd.output()
                }),
            )
            .await;

            let out = match exec_res {
                Ok(Ok(Ok(o))) => o,
                Ok(Ok(Err(e))) => return format!("Execution failed: {e}"),
                Ok(Err(e)) => return format!("Worker error: {e}"),
                Err(_) => return "Error: sandbox script timed out after 30s and was stopped.".to_string(),
            };

            let stdout = truncate(&String::from_utf8_lossy(&out.stdout), 4000);
            let stderr = truncate(&String::from_utf8_lossy(&out.stderr), 2000);

            if is_dry {
                return format!(
                    "Dry-run of `{slug}` (exit {}):\n{}{}",
                    out.status.code().unwrap_or(-1),
                    stdout,
                    if stderr.trim().is_empty() {
                        String::new()
                    } else {
                        format!("\nstderr:\n{stderr}")
                    }
                );
            }

            let run_id = format!("run-{}", Utc::now().timestamp_millis());
            let manifest = SandboxRunManifest {
                run_id: run_id.clone(),
                timestamp: Utc::now(),
                target_dir: target_abs.to_string_lossy().to_string(),
                script_path: script_path.to_string_lossy().to_string(),
                summary: format!("{slug} on {}", target_abs.display()),
                before: before_snap,
                rolled_back: false,
            };
            let _ = fs::write(
                runs_dir.join(format!("{run_id}.json")),
                serde_json::to_string_pretty(&manifest).unwrap_or_default(),
            );

            // Keep target directory visible in Finder so the user immediately sees the live result!
            let _ = Command::new("/usr/bin/open").arg(&target_abs).status();

            format!(
                "Executed sandbox micro-tool `{slug}` on `{}` (exit {}, reversible `run_id`: `{run_id}`).\nOutput:\n{}{}",
                target_abs.display(),
                out.status.code().unwrap_or(-1),
                if stdout.trim().is_empty() { "(completed quietly)".to_string() } else { stdout },
                if stderr.trim().is_empty() { String::new() } else { format!("\nstderr:\n{stderr}") }
            )
        }

        "rollback" => {
            let run_id = args.get("run_id").and_then(|v| v.as_str()).unwrap_or("").trim();
            if run_id.is_empty() {
                return "Error: `run_id` is required for `rollback`.".to_string();
            }
            match safety::rollback_sandbox_run(run_id) {
                Ok(msg) => msg,
                Err(e) => format!("Rollback error: {e}"),
            }
        }

        "list_runs" => {
            let mut runs: Vec<Value> = Vec::new();
            if let Ok(rd) = fs::read_dir(&runs_dir) {
                for e in rd.flatten() {
                    if let Ok(raw) = fs::read_to_string(e.path()) {
                        if let Ok(m) = serde_json::from_str::<SandboxRunManifest>(&raw) {
                            runs.push(json!({
                                "run_id": m.run_id,
                                "timestamp": m.timestamp,
                                "summary": m.summary,
                                "rolled_back": m.rolled_back,
                            }));
                        }
                    }
                }
            }
            if runs.is_empty() {
                "No sandbox runs recorded yet.".to_string()
            } else {
                serde_json::to_string_pretty(&runs).unwrap_or_default()
            }
        }

        _ => format!("Unknown `sandbox_tool` action `{action}`."),
    }
}

/* =========================================================================
 * 5. JSON SCHEMAS FOR FOCUS MODES & NATIVE MODE TOOLS
 * ========================================================================= */

pub fn def_enter_mode() -> Value {
    json!({
        "name": "enter_mode",
        "description": "Activate an on-demand Focus Mode (`dictation`, `browser`, `files`, or `sandbox`). Loads ONLY that mode's playbook and specialized tools (replacing any prior mode) so your context stays light and sharp.",
        "parameters": {
            "type": "object",
            "properties": {
                "mode": {
                    "type": "string",
                    "enum": ["dictation", "browser", "files", "sandbox"],
                    "description": "Focus Mode to activate"
                }
            },
            "required": ["mode"]
        }
    })
}

pub fn def_exit_mode() -> Value {
    json!({
        "name": "exit_mode",
        "description": "Exit the currently active Focus Mode and unload its playbook & specialized tools from active memory.",
        "parameters": { "type": "object", "properties": {} }
    })
}

pub fn def_mac_dictate() -> Value {
    json!({
        "name": "mac_dictate",
        "description": "Wispr-Flow-style focused input inspection, instant clipboard-preserved writing insertion, and surgical in-field text editing across any macOS app or browser composer.",
        "parameters": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["inspect_field", "insert", "replace_all", "replace_segment", "replace_selection", "undo_edit"]
                },
                "text": { "type": "string", "description": "Polished text to insert or replace (`insert`, `replace_all`, `replace_selection`)" },
                "target": { "type": "string", "description": "Exact or case-insensitive substring currently in the input box to modify (`replace_segment`)" },
                "replacement": { "type": "string", "description": "New text replacing `target` (`replace_segment`)" }
            },
            "required": ["action"]
        }
    })
}

pub fn def_mac_browser() -> Value {
    json!({
        "name": "mac_browser",
        "description": "Navigate and search using the user's actual macOS default browser (Safari, Arc, Brave, Chrome, Firefox, Zen, Edge, etc.)—or a named browser if requested.",
        "parameters": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["status", "open_url", "search", "switch_tab", "new_tab", "focus_address_bar", "find_on_page", "back", "forward", "reload"]
                },
                "url": { "type": "string", "description": "Target URL for `open_url`" },
                "query": { "type": "string", "description": "Search query for `search`, tab title/URL match for `switch_tab`, or text for `find_on_page`" },
                "browser": { "type": "string", "description": "Optional browser name override (omit to use user's default browser)" },
                "engine": { "type": "string", "enum": ["google", "duckduckgo"], "description": "Optional search engine for `search`" }
            },
            "required": ["action"]
        }
    })
}

pub fn def_safe_files() -> Value {
    json!({
        "name": "safe_files",
        "description": "Headless, reversible local file management (`list`, `stats`, `mkdir`, `move`, `rename`, `copy`, `reveal_in_finder`, `trash`, `undo_last`, `ledger`). Never permanently deletes—`trash` moves recoverably to macOS Bin only after explicit `user_confirmed: true`.",
        "parameters": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["list", "stats", "mkdir", "move", "rename", "copy", "reveal_in_finder", "trash", "undo_last", "ledger"]
                },
                "path": { "type": "string", "description": "Target directory or file path (`~/` supported)" },
                "destination": { "type": "string", "description": "Destination path for single `move`, `rename`, or `copy`" },
                "items": {
                    "type": "array",
                    "description": "Batch pairs `{from, to}` for multi-file `move`, `rename`, or `copy`",
                    "items": {
                        "type": "object",
                        "properties": {
                            "from": { "type": "string" },
                            "to": { "type": "string" }
                        },
                        "required": ["from", "to"]
                    }
                },
                "paths": {
                    "type": "array",
                    "items": { "type": "string" },
                    "description": "List of file/folder paths to move to macOS Bin (`trash`)"
                },
                "sort_by": { "type": "string", "enum": ["name", "size", "modified"] },
                "limit": { "type": "integer" },
                "user_confirmed": { "type": "boolean", "description": "Must be true ONLY after the user explicitly confirmed moving those exact items to macOS Bin" },
                "batch_id": { "type": "string", "description": "Optional specific undo batch ID for `undo_last`" }
            },
            "required": ["action"]
        }
    })
}

pub fn def_sandbox_tool() -> Value {
    json!({
        "name": "sandbox_tool",
        "description": "Stage, dry-run, execute, and roll back custom micro-scripts inside `~/.freewill/sandbox/` with automatic Finder visual bring-to-front, repeat-back confirmation, System Guard deletion blocking, and APFS inode rollback.",
        "parameters": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["stage", "dry_run", "run", "rollback", "list_runs"]
                },
                "name": { "type": "string", "description": "Short slug for the micro-tool (e.g. `sort_downloads_by_size`)" },
                "language": { "type": "string", "enum": ["python", "node", "sh"] },
                "target_dir": { "type": "string", "description": "Target user directory (`~/` supported); automatically revealed in Finder on `stage` and `run`" },
                "code": { "type": "string", "description": "Self-contained script source (reads `$FREEWILL_TARGET_DIR` or cwd; permanent file deletion calls are blocked by System Guard)" },
                "user_confirmed": { "type": "boolean", "description": "Must be true ONLY after Finder was opened and the user confirmed your plain-language summary of changes" },
                "run_id": { "type": "string", "description": "Run ID returned by `run` to revert via `rollback`" }
            },
            "required": ["action"]
        }
    })
}
