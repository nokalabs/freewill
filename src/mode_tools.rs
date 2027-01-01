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
 * 0. APPLE SPOTLIGHT APP & FILE SEARCH / LAUNCH (`mac_spotlight`)
 * ========================================================================= */

fn list_installed_mac_apps() -> Vec<PathBuf> {
    let mut seen = std::collections::HashSet::new();
    let mut apps = Vec::new();

    // 1. Official Apple Spotlight query (`mdfind`) indexes every installed app bundle across macOS
    if let Ok(out) = Command::new("/usr/bin/mdfind")
        .arg("kMDItemContentType == 'com.apple.application-bundle'")
        .output()
    {
        if out.status.success() {
            for line in String::from_utf8_lossy(&out.stdout).lines() {
                let p = PathBuf::from(line.trim());
                let s = p.to_string_lossy().to_string();
                // Skip nested helper .app bundles inside another .app/Contents/...
                if s.contains(".app/Contents/") || s.contains("/Library/Caches/") {
                    continue;
                }
                if p.exists() && seen.insert(s) {
                    apps.push(p);
                }
            }
        }
    }

    // 2. Direct fallback scan of standard macOS Applications folders
    let mut dirs_to_scan = vec![
        PathBuf::from("/Applications"),
        PathBuf::from("/System/Applications"),
        PathBuf::from("/System/Applications/Utilities"),
    ];
    if let Some(h) = dirs::home_dir() {
        dirs_to_scan.push(h.join("Applications"));
    }
    for dir in dirs_to_scan {
        if let Ok(rd) = fs::read_dir(&dir) {
            for e in rd.flatten() {
                let p = e.path();
                if p.extension().and_then(|x| x.to_str()) == Some("app") {
                    let s = p.to_string_lossy().to_string();
                    if seen.insert(s) {
                        apps.push(p);
                    }
                }
            }
        }
    }
    apps
}

fn score_app_match(app_path: &Path, query_low: &str) -> u32 {
    let stem = app_path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if stem.is_empty() || query_low.is_empty() {
        return 0;
    }
    let q_clean = query_low
        .trim()
        .trim_end_matches(".app")
        .trim_end_matches(" app")
        .trim();
    if q_clean.is_empty() {
        return 0;
    }

    // Singular/plural tolerance (e.g. "calculators" -> "calculator")
    let q_sing = q_clean.strip_suffix('s').unwrap_or(q_clean);

    let mut score = if stem == q_clean || stem == q_sing {
        100
    } else if stem.starts_with(q_clean) || stem.starts_with(q_sing) {
        82
    } else if stem.contains(q_clean) || stem.contains(q_sing) {
        68
    } else {
        // Multi-word / acronym match (e.g. "vs code" -> "visual studio code")
        let q_words: Vec<&str> = q_clean.split_whitespace().collect();
        let stem_words: Vec<&str> = stem.split_whitespace().collect();
        let acronym: String = stem_words
            .iter()
            .filter_map(|w| w.chars().next())
            .collect();
        if !acronym.is_empty() && (acronym == q_clean || q_clean.starts_with(&acronym)) {
            74
        } else if q_words.len() >= 2
            && q_words.iter().all(|qw| {
                stem.contains(qw)
                    || stem_words
                        .iter()
                        .any(|sw| sw.starts_with(qw))
                    || acronym.contains(qw)
            })
        {
            72
        } else {
            0
        }
    };

    if score > 0 {
        let p_str = app_path.to_string_lossy();
        if p_str.starts_with("/Applications/") || p_str.starts_with("/System/Applications/") {
            score += 10;
        }
    }
    score
}

fn find_best_mac_apps(query: &str, apps: &[PathBuf]) -> Vec<(u32, PathBuf)> {
    let q_low = query.trim().to_ascii_lowercase();
    let mut ranked: Vec<(u32, PathBuf)> = apps
        .iter()
        .filter_map(|p| {
            let sc = score_app_match(p, &q_low);
            if sc > 0 {
                Some((sc, p.clone()))
            } else {
                None
            }
        })
        .collect();
    ranked.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
    ranked
}

pub async fn tool_mac_spotlight(
    args: &Value,
    gate: &GatePolicy,
    session_id: Option<&str>,
) -> String {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("open_app");
    let query = args
        .get("query")
        .or_else(|| args.get("name"))
        .or_else(|| args.get("app"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();

    match action {
        "open_app" => {
            if query.is_empty() {
                return "Error: provide `query` (application name, e.g. `Calculator`, `Safari`, `VS Code`).".to_string();
            }
            let apps = tokio::task::spawn_blocking(list_installed_mac_apps)
                .await
                .unwrap_or_default();
            let ranked = find_best_mac_apps(query, &apps);
            let Some((_, best_path)) = ranked.first() else {
                // Fall back once to `/usr/bin/open -a <query>` in case Spotlight index is rebuilding
                let desc = format!("open app `{query}`");
                if !check_gate(session_id, PermissionGroup::Device, &desc, true, gate).await {
                    return format!("Denied by permission check: {desc}");
                }
                if let Ok(o) = Command::new("/usr/bin/open").args(["-a", query]).output() {
                    if o.status.success() {
                        return format!("Opened `{query}`.");
                    }
                }
                return format!(
                    "No installed macOS application matching `{query}` was found via Spotlight."
                );
            };

            let app_label = best_path
                .file_stem()
                .and_then(|s| s.to_str())
                .unwrap_or(query);
            let desc = format!("open {app_label}");
            if !check_gate(session_id, PermissionGroup::Device, &desc, true, gate).await {
                return format!("Denied by permission check: {desc}");
            }

            match Command::new("/usr/bin/open").arg(best_path).output() {
                Ok(o) if o.status.success() => {
                    format!("Opened {} (`{}`).", app_label, best_path.display())
                }
                Ok(o) => format!(
                    "Error opening `{}`: {}",
                    best_path.display(),
                    String::from_utf8_lossy(&o.stderr).trim()
                ),
                Err(e) => format!("Error launching `{}`: {e}", best_path.display()),
            }
        }

        "search_apps" => {
            let apps = tokio::task::spawn_blocking(list_installed_mac_apps)
                .await
                .unwrap_or_default();
            let list: Vec<PathBuf> = if query.is_empty() {
                apps.into_iter().take(40).collect()
            } else {
                find_best_mac_apps(query, &apps)
                    .into_iter()
                    .take(25)
                    .map(|(_, p)| p)
                    .collect()
            };
            if list.is_empty() {
                return format!("No installed apps found matching `{query}`.");
            }
            let lines: Vec<String> = list
                .iter()
                .map(|p| {
                    let nm = p.file_stem().and_then(|s| s.to_str()).unwrap_or("App");
                    format!("- {nm} (`{}`)", p.display())
                })
                .collect();
            format!("Installed apps via Spotlight ({}):\n{}", lines.len(), lines.join("\n"))
        }

        "search_files" => {
            if query.is_empty() {
                return "Error: `query` is required for `search_files`.".to_string();
            }
            let folder_raw = args.get("folder").and_then(|v| v.as_str()).unwrap_or("~");
            let scope_dir = expand_tilde(folder_raw);
            let kind = args
                .get("kind")
                .and_then(|v| v.as_str())
                .unwrap_or("any")
                .to_ascii_lowercase();
            let limit = args
                .get("limit")
                .and_then(|v| v.as_u64())
                .unwrap_or(20)
                .clamp(1, 50) as usize;

            let q_owned = query.to_string();
            let scope_owned = scope_dir.clone();
            let kind_owned = kind.clone();
            let out = tokio::task::spawn_blocking(move || {
                let safe_q = q_owned.replace('\'', "").replace('"', "");
                let kind_clause = match kind_owned.as_str() {
                    "pdf" => " && kMDItemContentType == 'com.adobe.pdf'",
                    "image" | "images" | "photo" => " && kMDItemContentTypeTree == 'public.image'",
                    "folder" | "directory" => " && kMDItemContentType == 'public.folder'",
                    "doc" | "document" => " && (kMDItemContentTypeTree == 'public.text' || kMDItemContentType == 'com.adobe.pdf')",
                    _ => "",
                };
                let expr = format!("kMDItemFSName == '*{safe_q}*'cd{kind_clause}");
                let mut cmd = Command::new("/usr/bin/mdfind");
                if Path::new(&scope_owned).exists() {
                    cmd.args(["-onlyin", &scope_owned]);
                }
                cmd.arg(&expr);
                cmd.output()
            })
            .await;

            let Ok(Ok(o)) = out else {
                return "Error running Apple Spotlight (`mdfind`).".to_string();
            };
            let mut results = Vec::new();
            for line in String::from_utf8_lossy(&o.stdout).lines() {
                let p = line.trim();
                if p.is_empty()
                    || p.contains("/node_modules/")
                    || p.contains("/.git/")
                    || p.contains("/target/")
                    || p.contains("/Library/Caches/")
                    || p.contains("/.Trash/")
                {
                    continue;
                }
                let sz = fs::metadata(p)
                    .map(|m| if m.is_dir() { "folder".to_string() } else { human_bytes(m.len()) })
                    .unwrap_or_default();
                results.push(format!("- `{p}` ({sz})"));
                if results.len() >= limit {
                    break;
                }
            }
            if results.is_empty() {
                format!("Spotlight found no files matching `{query}` in `{scope_dir}`.")
            } else {
                format!(
                    "Spotlight results for `{query}` ({} match(es)):\n{}",
                    results.len(),
                    results.join("\n")
                )
            }
        }

        "open_file" => {
            if query.is_empty() {
                return "Error: `query` (file path or filename) is required for `open_file`.".to_string();
            }
            let expanded = PathBuf::from(expand_tilde(query));
            let target = if expanded.exists() {
                expanded
            } else {
                // Spotlight lookup in user home
                let q_owned = query.replace('\'', "").replace('"', "");
                let home = dirs::home_dir()
                    .map(|h| h.to_string_lossy().to_string())
                    .unwrap_or_else(|| "/Users".to_string());
                let found = tokio::task::spawn_blocking(move || {
                    let expr = format!("kMDItemFSName == '*{q_owned}*'cd");
                    Command::new("/usr/bin/mdfind")
                        .args(["-onlyin", &home, &expr])
                        .output()
                        .ok()
                        .and_then(|o| {
                            String::from_utf8_lossy(&o.stdout)
                                .lines()
                                .find(|l| {
                                    !l.contains("/node_modules/")
                                        && !l.contains("/.git/")
                                        && !l.contains("/Library/Caches/")
                                        && !l.contains("/.Trash/")
                                })
                                .map(PathBuf::from)
                        })
                })
                .await
                .ok()
                .flatten();
                match found {
                    Some(p) => p,
                    None => return format!("Spotlight could not find any file matching `{query}`."),
                }
            };
            let desc = format!("open `{}`", target.display());
            if !check_gate(session_id, PermissionGroup::Device, &desc, false, gate).await {
                return format!("Denied by permission check: {desc}");
            }
            match Command::new("/usr/bin/open").arg(&target).output() {
                Ok(o) if o.status.success() => format!("Opened `{}`.", target.display()),
                Ok(o) => format!(
                    "Error opening `{}`: {}",
                    target.display(),
                    String::from_utf8_lossy(&o.stderr).trim()
                ),
                Err(e) => format!("Error opening `{}`: {e}", target.display()),
            }
        }

        _ => format!("Unknown `mac_spotlight` action `{action}`."),
    }
}

pub fn def_mac_spotlight() -> Value {
    json!({
        "name": "mac_spotlight",
        "description": "Official macOS Spotlight (`mdfind`) app launcher & instant file/application search. Use `open_app` immediately whenever the user asks to open any macOS app (Calculator, Safari, VS Code, WhatsApp, Notes, Settings, etc.), `search_apps` to list installed apps, `search_files` to find any local file in milliseconds, or `open_file` to open a file.",
        "parameters": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["open_app", "search_apps", "search_files", "open_file"]
                },
                "query": { "type": "string", "description": "App name, filename, or search term (e.g. `Calculator`, `VS Code`, `invoice`)" },
                "folder": { "type": "string", "description": "Optional scope folder for `search_files` (defaults to `~`)" },
                "kind": { "type": "string", "enum": ["any", "pdf", "image", "doc", "folder"], "description": "Optional file kind filter for `search_files`" },
                "limit": { "type": "integer", "description": "Max Spotlight results (default 20)" }
            },
            "required": ["action", "query"]
        }
    })
}

#[cfg(test)]
mod spotlight_tests {
    use super::*;

    #[test]
    fn fuzzy_app_matcher_finds_calculator_and_vscode() {
        let apps = vec![
            PathBuf::from("/Applications/Safari.app"),
            PathBuf::from("/Applications/Visual Studio Code.app"),
            PathBuf::from("/System/Applications/Calculator.app"),
            PathBuf::from("/Applications/WhatsApp.app"),
        ];
        assert_eq!(
            find_best_mac_apps("Calculator", &apps)[0].1,
            PathBuf::from("/System/Applications/Calculator.app")
        );
        assert_eq!(
            find_best_mac_apps("calculators", &apps)[0].1,
            PathBuf::from("/System/Applications/Calculator.app")
        );
        assert_eq!(
            find_best_mac_apps("VS Code", &apps)[0].1,
            PathBuf::from("/Applications/Visual Studio Code.app")
        );
        assert_eq!(
            find_best_mac_apps("WhatsApp", &apps)[0].1,
            PathBuf::from("/Applications/WhatsApp.app")
        );
    }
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
        // Guard against pasting Monitor's own conversational chatter into the user's input box!
        if matches!(action, "insert" | "replace_all" | "replace_selection") {
            let txt = args
                .get("text")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .trim();
            let low = txt.to_ascii_lowercase();
            const CHATTER_PREFIXES: &[&str] = &[
                "sure, i'll",
                "sure, let me",
                "got it, i'll",
                "got it —",
                "i'm here to help",
                "i can help you dictate",
                "here is your",
                "here's your",
                "let me write",
                "i'll type that",
                "okay, i'll dictate",
            ];
            if CHATTER_PREFIXES.iter().any(|p| low.starts_with(p)) {
                return "Blocked: `text` looks like your own conversational reply instead of the user's dictated content. Pass ONLY the exact words the user wants written into their input box (zero assistant commentary).".to_string();
            }
        }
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
            // If Safari/Chromium is already front/running on a blank/Start Page tab, reuse THAT tab
            // instead of spawning a second tab and leaving an empty tab behind!
            let reused = match target_b.family {
                "safari" => run_applescript(&format!(
                    "tell application {:?}\nif running and (count of windows) > 0 then\nset curUrl to \"\"\ntry\nset curUrl to URL of current tab of front window\nend try\nif curUrl is \"\" or curUrl is missing value or curUrl starts with \"favorites://\" or curUrl is \"about:blank\" then\nset URL of current tab of front window to {:?}\nactivate\nreturn \"REUSED\"\nend if\nend if\nend tell\nreturn \"NEW\"",
                    target_b.app_name, full_url
                ))
                .ok()
                .map(|s| s == "REUSED")
                .unwrap_or(false),
                "chromium" => run_applescript(&format!(
                    "tell application {:?}\nif running and (count of windows) > 0 then\nset curUrl to \"\"\ntry\nset curUrl to URL of active tab of front window\nend try\nif curUrl is \"\" or curUrl is \"about:blank\" or curUrl starts with \"chrome://newtab\" or curUrl starts with \"brave://newtab\" then\nset URL of active tab of front window to {:?}\nactivate\nreturn \"REUSED\"\nend if\nend if\nend tell\nreturn \"NEW\"",
                    target_b.app_name, full_url
                ))
                .ok()
                .map(|s| s == "REUSED")
                .unwrap_or(false),
                _ => false,
            };
            if reused {
                return format!("Opened `{full_url}` in the active empty tab of {}.", target_b.app_name);
            }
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
                    if let Some(parent) = abs.parent() {
                        let _ = Command::new("/usr/bin/open").arg(parent).status();
                    }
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

            // Bring the target folder in Finder to the front so the user watches files update live
            if let Some((first_src, first_dst)) = pairs.first() {
                let reveal_dir = if first_dst.is_dir() {
                    Some(first_dst.as_path())
                } else {
                    first_dst.parent().or_else(|| first_src.parent())
                };
                if let Some(dir) = reveal_dir {
                    if dir.exists() {
                        let _ = Command::new("/usr/bin/open").arg(dir).status();
                    }
                }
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

            // Bring the folder in Finder to the front so the user sees confirmed items move to Bin live
            if let Some(parent) = targets.first().and_then(|p| p.parent()) {
                if parent.exists() {
                    let _ = Command::new("/usr/bin/open").arg(parent).status();
                }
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
            let reveal_dir = safety::recent_undo_batches(10)
                .into_iter()
                .find(|b| !b.undone && batch_id.map(|id| b.id == id).unwrap_or(true))
                .and_then(|b| b.items.first().cloned())
                .and_then(|it| {
                    let p = if !it.from_path.is_empty() {
                        PathBuf::from(it.from_path)
                    } else {
                        PathBuf::from(it.to_path)
                    };
                    p.parent().map(Path::to_path_buf)
                });
            match safety::undo_batch(batch_id) {
                Ok(msg) => {
                    if let Some(dir) = reveal_dir.filter(|d| d.exists()) {
                        let _ = Command::new("/usr/bin/open").arg(dir).status();
                    }
                    msg
                }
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
            let manifest_target = runs_dir
                .join(format!("{run_id}.json"))
                .exists()
                .then(|| fs::read_to_string(runs_dir.join(format!("{run_id}.json"))).ok())
                .flatten()
                .and_then(|raw| serde_json::from_str::<SandboxRunManifest>(&raw).ok())
                .map(|m| PathBuf::from(m.target_dir));
            match safety::rollback_sandbox_run(run_id) {
                Ok(msg) => {
                    if let Some(dir) = manifest_target.filter(|d| d.is_dir()) {
                        let _ = Command::new("/usr/bin/open").arg(dir).status();
                    }
                    msg
                }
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
 * 5. NATIVE MACOS CALENDAR, REMINDERS, NOTES & ALERTS (`mac_workspace`)
 * ========================================================================= */

async fn run_applescript_argv(script: &'static str, argv: Vec<String>) -> Result<String, String> {
    let res = timeout(
        Duration::from_secs(12),
        tokio::task::spawn_blocking(move || {
            let mut cmd = Command::new("/usr/bin/osascript");
            cmd.args(["-e", script, "--"]);
            for a in &argv {
                cmd.arg(a);
            }
            cmd.output()
        }),
    )
    .await;

    match res {
        Ok(Ok(Ok(o))) if o.status.success() => {
            Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
        }
        Ok(Ok(Ok(o))) => Err(String::from_utf8_lossy(&o.stderr).trim().to_string()),
        Ok(Ok(Err(e))) => Err(e.to_string()),
        Ok(Err(e)) => Err(e.to_string()),
        Err(_) => Err("AppleScript request timed out (check Automation / Calendar / Reminders permissions in Settings -> Permissions).".to_string()),
    }
}

/// Parses `YYYY-MM-DD HH:MM` or `YYYY-MM-DD` into `(year, month, day, hour, minute)` strings.
fn parse_iso_datetime(raw: &str) -> Result<(String, String, String, String, String), String> {
    let clean = raw.trim().replace('T', " ");
    let mut parts = clean.split_whitespace();
    let date_part = parts.next().unwrap_or("");
    let time_part = parts.next().unwrap_or("09:00");
    let d: Vec<&str> = date_part.split('-').collect();
    if d.len() != 3 {
        return Err(format!("Expected date as `YYYY-MM-DD` or `YYYY-MM-DD HH:MM`, got `{raw}`."));
    }
    let year: u32 = d[0].parse().map_err(|_| format!("Invalid year in `{raw}`"))?;
    let month: u32 = d[1].parse().map_err(|_| format!("Invalid month in `{raw}`"))?;
    let day: u32 = d[2].parse().map_err(|_| format!("Invalid day in `{raw}`"))?;
    let t: Vec<&str> = time_part.split(':').collect();
    let hour: u32 = t.first().and_then(|s| s.parse().ok()).unwrap_or(9);
    let min: u32 = t.get(1).and_then(|s| s.parse().ok()).unwrap_or(0);
    if !(1..=12).contains(&month) || !(1..=31).contains(&day) || hour > 23 || min > 59 {
        return Err(format!("Date/time out of range in `{raw}`."));
    }
    Ok((
        year.to_string(),
        month.to_string(),
        day.to_string(),
        hour.to_string(),
        min.to_string(),
    ))
}

pub async fn tool_mac_workspace(
    args: &Value,
    gate: &GatePolicy,
    session_id: Option<&str>,
) -> String {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("calendar_list");
    let title = args.get("title").and_then(|v| v.as_str()).unwrap_or("").trim();
    let body = args
        .get("body")
        .or_else(|| args.get("notes"))
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim();
    let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("").trim();

    match action {
        "calendar_list" => {
            let days = args
                .get("days")
                .and_then(|v| v.as_i64())
                .unwrap_or(7)
                .clamp(1, 60);
            const SCRIPT: &str = r#"on run argv
set dayCount to (item 1 of argv) as integer
set startD to (current date) - (6 * hours)
set endD to (current date) + (dayCount * days)
set outLines to {}
tell application "Calendar"
    repeat with cal in calendars
        set calName to name of cal
        try
            set evs to (every event of cal whose start date ≥ startD and start date ≤ endD)
            repeat with ev in evs
                set locStr to ""
                try
                    set locVal to location of ev
                    if locVal is not missing value then set locStr to " @ " & (locVal as text)
                end try
                set end of outLines to "[" & calName & "] " & (summary of ev) & " | " & ((start date of ev) as text) & " -> " & ((end date of ev) as text) & locStr
            end repeat
        end try
    end repeat
end tell
if (count of outLines) is 0 then return "No calendar events in the next " & dayCount & " day(s)."
set AppleScript's text item delimiters to linefeed
return outLines as text
end run"#;
            match run_applescript_argv(SCRIPT, vec![days.to_string()]).await {
                Ok(out) => truncate(&out, 4500),
                Err(e) => format!("Calendar error: {e}"),
            }
        }

        "calendar_create" => {
            let start_raw = args.get("start").and_then(|v| v.as_str()).unwrap_or("").trim();
            if title.is_empty() || start_raw.is_empty() {
                return "Error: `title` and `start` (`YYYY-MM-DD HH:MM`) are required for `calendar_create`.".to_string();
            }
            let (yr, mo, dy, hr, mn) = match parse_iso_datetime(start_raw) {
                Ok(v) => v,
                Err(e) => return format!("Error: {e}"),
            };
            let dur = args
                .get("duration_minutes")
                .and_then(|v| v.as_i64())
                .unwrap_or(60)
                .clamp(5, 1440);
            let alert_mins = args
                .get("alert_minutes")
                .and_then(|v| v.as_i64())
                .unwrap_or(15)
                .clamp(0, 1440);
            let cal_name = args.get("calendar").and_then(|v| v.as_str()).unwrap_or("").trim();
            let loc = args.get("location").and_then(|v| v.as_str()).unwrap_or("").trim();

            let desc = format!("create Calendar event `{title}` at {start_raw}");
            if !check_gate(session_id, PermissionGroup::Device, &desc, false, gate).await {
                return format!("Denied by permission check: {desc}");
            }

            const SCRIPT: &str = r#"on run argv
set evTitle to item 1 of argv
set yr to (item 2 of argv) as integer
set mo to (item 3 of argv) as integer
set dy to (item 4 of argv) as integer
set hr to (item 5 of argv) as integer
set mn to (item 6 of argv) as integer
set durMins to (item 7 of argv) as integer
set alertMins to (item 8 of argv) as integer
set calName to item 9 of argv
set evLoc to item 10 of argv
set evNotes to item 11 of argv

set startD to current date
set day of startD to 1
set year of startD to yr
set month of startD to mo
set day of startD to dy
set time of startD to (hr * hours) + (mn * minutes)
set endD to startD + (durMins * minutes)

tell application "Calendar"
    set targetCal to missing value
    if calName is not "" then
        repeat with c in calendars
            if (name of c) is calName then
                set targetCal to c
                exit repeat
            end if
        end repeat
    end if
    if targetCal is missing value then
        repeat with c in calendars
            if writable of c then
                set targetCal to c
                exit repeat
            end if
        end repeat
    end if
    if targetCal is missing value then error "No writable Calendar found."
    activate
    view calendar at startD
    tell targetCal
        set newEv to make new event with properties {summary:evTitle, start date:startD, end date:endD, location:evLoc, description:evNotes}
        if alertMins > 0 then
            make new display alarm at end of display alarms of newEv with properties {trigger interval:(-alertMins)}
        end if
    end tell
    return "Created Calendar event \"" & evTitle & "\" in [" & (name of targetCal) & "] for " & (startD as text)
end tell
end run"#;
            match run_applescript_argv(
                SCRIPT,
                vec![
                    title.to_string(),
                    yr,
                    mo,
                    dy,
                    hr,
                    mn,
                    dur.to_string(),
                    alert_mins.to_string(),
                    cal_name.to_string(),
                    loc.to_string(),
                    body.to_string(),
                ],
            )
            .await
            {
                Ok(out) => out,
                Err(e) => format!("Calendar create error: {e}"),
            }
        }

        "calendar_delete" => {
            if title.is_empty() {
                return "Error: `title` is required for `calendar_delete`.".to_string();
            }
            let confirmed = args
                .get("user_confirmed")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            if !confirmed {
                return format!(
                    "Confirmation required before removing Calendar event `{title}`. Confirm with the user, then call `mac_workspace` with `action: \"calendar_delete\"`, `title: \"{title}\"`, and `user_confirmed: true`."
                );
            }
            let desc = format!("delete Calendar event `{title}`");
            if !check_gate(session_id, PermissionGroup::Device, &desc, false, gate).await {
                return format!("Denied by permission check: {desc}");
            }
            const SCRIPT: &str = r#"on run argv
set targetTitle to item 1 of argv
tell application "Calendar"
    repeat with c in calendars
        if writable of c then
            set matches to (every event of c whose summary is targetTitle)
            if (count of matches) > 0 then
                activate
                set evDate to start date of item 1 of matches
                view calendar at evDate
                delete item 1 of matches
                return "Deleted Calendar event \"" & targetTitle & "\" from [" & (name of c) & "]."
            end if
        end if
    end repeat
end tell
return "No matching Calendar event named \"" & targetTitle & "\" found."
end run"#;
            match run_applescript_argv(SCRIPT, vec![title.to_string()]).await {
                Ok(out) => out,
                Err(e) => format!("Calendar delete error: {e}"),
            }
        }

        "reminders_list" => {
            let list_name = args.get("list").and_then(|v| v.as_str()).unwrap_or("").trim();
            let include_done = args
                .get("include_completed")
                .and_then(|v| v.as_bool())
                .unwrap_or(false);
            const SCRIPT: &str = r#"on run argv
set filterList to item 1 of argv
set incDone to (item 2 of argv) is "true"
set outLines to {}
tell application "Reminders"
    repeat with l in lists
        set lName to name of l
        if filterList is "" or lName is filterList then
            if incDone then
                set rems to reminders of l
            else
                set rems to (reminders of l whose completed is false)
            end if
            repeat with r in rems
                set dueTxt to ""
                try
                    set dVal to due date of r
                    if dVal is not missing value then set dueTxt to " (due: " & (dVal as text) & ")"
                end try
                set doneMark to ""
                if completed of r then set doneMark to "[done] "
                set end of outLines to "[" & lName & "] " & doneMark & (name of r) & dueTxt
                if (count of outLines) ≥ 60 then exit repeat
            end repeat
        end if
        if (count of outLines) ≥ 60 then exit repeat
    end repeat
end tell
if (count of outLines) is 0 then return "No matching reminders."
set AppleScript's text item delimiters to linefeed
return outLines as text
end run"#;
            match run_applescript_argv(
                SCRIPT,
                vec![list_name.to_string(), include_done.to_string()],
            )
            .await
            {
                Ok(out) => truncate(&out, 4000),
                Err(e) => format!("Reminders error: {e}"),
            }
        }

        "reminders_create" => {
            if title.is_empty() {
                return "Error: `title` is required for `reminders_create`.".to_string();
            }
            let list_name = args.get("list").and_then(|v| v.as_str()).unwrap_or("").trim();
            let due_raw = args.get("due").and_then(|v| v.as_str()).unwrap_or("").trim();
            let (has_due, yr, mo, dy, hr, mn) = if due_raw.is_empty() {
                (
                    "false".to_string(),
                    "0".to_string(),
                    "0".to_string(),
                    "0".to_string(),
                    "0".to_string(),
                    "0".to_string(),
                )
            } else {
                match parse_iso_datetime(due_raw) {
                    Ok((y, m, d, h, mi)) => ("true".to_string(), y, m, d, h, mi),
                    Err(e) => return format!("Error: {e}"),
                }
            };
            let priority_num = match args
                .get("priority")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase()
                .as_str()
            {
                "high" => "1",
                "medium" => "5",
                "low" => "9",
                _ => "0",
            };

            let desc = format!("create Reminder `{title}`");
            if !check_gate(session_id, PermissionGroup::Device, &desc, false, gate).await {
                return format!("Denied by permission check: {desc}");
            }

            const SCRIPT: &str = r#"on run argv
set rTitle to item 1 of argv
set rNotes to item 2 of argv
set listName to item 3 of argv
set hasDue to (item 4 of argv) is "true"
set yr to (item 5 of argv) as integer
set mo to (item 6 of argv) as integer
set dy to (item 7 of argv) as integer
set hr to (item 8 of argv) as integer
set mn to (item 9 of argv) as integer
set prio to (item 10 of argv) as integer

tell application "Reminders"
    set targetList to default list
    if listName is not "" then
        repeat with l in lists
            if (name of l) is listName then
                set targetList to l
                exit repeat
            end if
        end repeat
    end if
    activate
    try
        show targetList
    end try
    tell targetList
        if hasDue then
            set dueD to current date
            set day of dueD to 1
            set year of dueD to yr
            set month of dueD to mo
            set day of dueD to dy
            set time of dueD to (hr * hours) + (mn * minutes)
            make new reminder with properties {name:rTitle, body:rNotes, due date:dueD, remind me date:dueD, priority:prio}
            return "Created Reminder \"" & rTitle & "\" in [" & (name of targetList) & "] due " & (dueD as text)
        else
            make new reminder with properties {name:rTitle, body:rNotes, priority:prio}
            return "Created Reminder \"" & rTitle & "\" in [" & (name of targetList) & "]."
        end if
    end tell
end tell
end run"#;
            match run_applescript_argv(
                SCRIPT,
                vec![
                    title.to_string(),
                    body.to_string(),
                    list_name.to_string(),
                    has_due,
                    yr,
                    mo,
                    dy,
                    hr,
                    mn,
                    priority_num.to_string(),
                ],
            )
            .await
            {
                Ok(out) => out,
                Err(e) => format!("Reminders create error: {e}"),
            }
        }

        "reminders_complete" => {
            if title.is_empty() {
                return "Error: `title` is required for `reminders_complete`.".to_string();
            }
            let desc = format!("mark Reminder `{title}` completed");
            if !check_gate(session_id, PermissionGroup::Device, &desc, false, gate).await {
                return format!("Denied by permission check: {desc}");
            }
            const SCRIPT: &str = r#"on run argv
set needle to item 1 of argv
tell application "Reminders"
    repeat with l in lists
        set rems to (reminders of l whose completed is false)
        repeat with r in rems
            if (name of r) contains needle then
                activate
                try
                    show l
                end try
                set completed of r to true
                return "Completed Reminder \"" & (name of r) & "\"."
            end if
        end repeat
    end repeat
end tell
return "No incomplete Reminder matching \"" & needle & "\" found."
end run"#;
            match run_applescript_argv(SCRIPT, vec![title.to_string()]).await {
                Ok(out) => out,
                Err(e) => format!("Reminders complete error: {e}"),
            }
        }

        "notes_list" => {
            let limit = args
                .get("limit")
                .and_then(|v| v.as_i64())
                .unwrap_or(20)
                .clamp(1, 50);
            const SCRIPT: &str = r#"on run argv
set maxN to (item 1 of argv) as integer
set outLines to {}
tell application "Notes"
    set allNotes to notes
    set nCount to count of allNotes
    if nCount > maxN then set nCount to maxN
    repeat with i from 1 to nCount
        set nt to item i of allNotes
        set fName to ""
        try
            set fName to name of container of nt
        end try
        set end of outLines to "[" & fName & "] " & (name of nt) & " (modified: " & ((modification date of nt) as text) & ")"
    end repeat
end tell
if (count of outLines) is 0 then return "No Apple Notes found."
set AppleScript's text item delimiters to linefeed
return outLines as text
end run"#;
            match run_applescript_argv(SCRIPT, vec![limit.to_string()]).await {
                Ok(out) => truncate(&out, 4000),
                Err(e) => format!("Notes list error: {e}"),
            }
        }

        "notes_read" => {
            let target = if !title.is_empty() { title } else { query };
            if target.is_empty() {
                return "Error: `title` is required for `notes_read`.".to_string();
            }
            const SCRIPT: &str = r#"on run argv
set needle to item 1 of argv
tell application "Notes"
    repeat with nt in notes
        if (name of nt) contains needle then
            return "Title: " & (name of nt) & linefeed & linefeed & (plaintext of nt)
        end if
    end repeat
end tell
return "No Apple Note matching \"" & needle & "\" found."
end run"#;
            match run_applescript_argv(SCRIPT, vec![target.to_string()]).await {
                Ok(out) => truncate(&out, 4500),
                Err(e) => format!("Notes read error: {e}"),
            }
        }

        "notes_search" => {
            let target = if !query.is_empty() { query } else { title };
            if target.is_empty() {
                return "Error: `query` is required for `notes_search`.".to_string();
            }
            const SCRIPT: &str = r#"on run argv
set needle to item 1 of argv
set outLines to {}
tell application "Notes"
    repeat with nt in notes
        set nm to name of nt
        set txt to plaintext of nt
        if (nm contains needle) or (txt contains needle) then
            set end of outLines to "- " & nm
            if (count of outLines) ≥ 20 then exit repeat
        end if
    end repeat
end tell
if (count of outLines) is 0 then return "No Apple Notes matching \"" & needle & "\"."
set AppleScript's text item delimiters to linefeed
return outLines as text
end run"#;
            match run_applescript_argv(SCRIPT, vec![target.to_string()]).await {
                Ok(out) => truncate(&out, 3000),
                Err(e) => format!("Notes search error: {e}"),
            }
        }

        "notes_create" => {
            if title.is_empty() {
                return "Error: `title` is required for `notes_create`.".to_string();
            }
            let folder = args
                .get("folder")
                .and_then(|v| v.as_str())
                .unwrap_or("Notes")
                .trim();
            let desc = format!("create Apple Note `{title}`");
            if !check_gate(session_id, PermissionGroup::Device, &desc, false, gate).await {
                return format!("Denied by permission check: {desc}");
            }
            const SCRIPT: &str = r#"on run argv
set nTitle to item 1 of argv
set nBody to item 2 of argv
set fName to item 3 of argv
tell application "Notes"
    set targetFolder to folder "Notes"
    try
        if fName is not "" then set targetFolder to folder fName
    end try
    set newNote to make new note at targetFolder with properties {name:nTitle, body:("<div><b>" & nTitle & "</b></div><div>" & nBody & "</div>")}
    activate
    try
        show newNote
    end try
    return "Created Apple Note \"" & nTitle & "\" in [" & (name of targetFolder) & "]."
end tell
end run"#;
            match run_applescript_argv(
                SCRIPT,
                vec![title.to_string(), body.to_string(), folder.to_string()],
            )
            .await
            {
                Ok(out) => out,
                Err(e) => format!("Notes create error: {e}"),
            }
        }

        "notes_append" => {
            if title.is_empty() || body.is_empty() {
                return "Error: `title` and `body` are required for `notes_append`.".to_string();
            }
            let desc = format!("append to Apple Note `{title}`");
            if !check_gate(session_id, PermissionGroup::Device, &desc, false, gate).await {
                return format!("Denied by permission check: {desc}");
            }
            const SCRIPT: &str = r#"on run argv
set needle to item 1 of argv
set extra to item 2 of argv
tell application "Notes"
    repeat with nt in notes
        if (name of nt) contains needle then
            activate
            try
                show nt
            end try
            set body of nt to (body of nt) & "<div>" & extra & "</div>"
            return "Appended text to Apple Note \"" & (name of nt) & "\"."
        end if
    end repeat
end tell
return "No Apple Note matching \"" & needle & "\" found."
end run"#;
            match run_applescript_argv(SCRIPT, vec![title.to_string(), body.to_string()]).await {
                Ok(out) => out,
                Err(e) => format!("Notes append error: {e}"),
            }
        }

        "notify" => {
            let n_title = if title.is_empty() { "Freewill" } else { title };
            let subtitle = args.get("subtitle").and_then(|v| v.as_str()).unwrap_or("").trim();
            const SCRIPT: &str = r#"on run argv
set nTitle to item 1 of argv
set nSub to item 2 of argv
set nBody to item 3 of argv
if nSub is not "" then
    display notification nBody with title nTitle subtitle nSub
else
    display notification nBody with title nTitle
end if
return "Notification displayed."
end run"#;
            match run_applescript_argv(
                SCRIPT,
                vec![n_title.to_string(), subtitle.to_string(), body.to_string()],
            )
            .await
            {
                Ok(out) => out,
                Err(e) => format!("Notify error: {e}"),
            }
        }

        _ => format!("Unknown `mac_workspace` action `{action}`."),
    }
}

/* =========================================================================
 * 6. NATIVE APPLE MAIL API TOOL (`mac_mail`)
 * ========================================================================= */

pub async fn tool_mac_mail(
    args: &Value,
    gate: &GatePolicy,
    session_id: Option<&str>,
) -> String {
    let action = args
        .get("action")
        .and_then(|v| v.as_str())
        .unwrap_or("inbox");
    let limit = args
        .get("limit")
        .and_then(|v| v.as_i64())
        .unwrap_or(15)
        .clamp(1, 40);
    let query = args.get("query").and_then(|v| v.as_str()).unwrap_or("").trim();

    match action {
        "inbox" | "unread" => {
            let unread_only = action == "unread";
            const SCRIPT: &str = r#"on run argv
set maxN to (item 1 of argv) as integer
set unreadOnly to (item 2 of argv) is "true"
set outLines to {}
tell application "Mail"
    if unreadOnly then
        set msgs to (every message of inbox whose read status is false)
    else
        set msgs to messages of inbox
    end if
    set nCount to count of msgs
    if nCount > maxN then set nCount to maxN
    repeat with i from 1 to nCount
        set m to item i of msgs
        set flagStr to "READ"
        if not (read status of m) then set flagStr to "UNREAD"
        set end of outLines to "[" & i & "] [" & flagStr & "] " & (sender of m) & " | " & (subject of m) & " (" & ((date received of m) as text) & ")"
    end repeat
end tell
if (count of outLines) is 0 then
    if unreadOnly then return "No unread messages in Apple Mail inbox."
    return "Apple Mail inbox is empty."
end if
set AppleScript's text item delimiters to linefeed
return outLines as text
end run"#;
            match run_applescript_argv(
                SCRIPT,
                vec![limit.to_string(), unread_only.to_string()],
            )
            .await
            {
                Ok(out) => truncate(&out, 4500),
                Err(e) => format!("Apple Mail error: {e}"),
            }
        }

        "search" => {
            if query.is_empty() {
                return "Error: `query` is required for `mac_mail(search)`.".to_string();
            }
            const SCRIPT: &str = r#"on run argv
set needle to item 1 of argv
set maxN to (item 2 of argv) as integer
set outLines to {}
tell application "Mail"
    set msgs to messages of inbox
    set scanCap to count of msgs
    if scanCap > 250 then set scanCap to 250
    repeat with i from 1 to scanCap
        set m to item i of msgs
        set subj to subject of m
        set snd to sender of m
        if (subj contains needle) or (snd contains needle) then
            set flagStr to "READ"
            if not (read status of m) then set flagStr to "UNREAD"
            set end of outLines to "[" & i & "] [" & flagStr & "] " & snd & " | " & subj & " (" & ((date received of m) as text) & ")"
            if (count of outLines) ≥ maxN then exit repeat
        end if
    end repeat
end tell
if (count of outLines) is 0 then return "No inbox messages matching \"" & needle & "\"."
set AppleScript's text item delimiters to linefeed
return outLines as text
end run"#;
            match run_applescript_argv(SCRIPT, vec![query.to_string(), limit.to_string()]).await {
                Ok(out) => truncate(&out, 4500),
                Err(e) => format!("Apple Mail search error: {e}"),
            }
        }

        "read" => {
            let idx = args.get("index").and_then(|v| v.as_i64()).unwrap_or(0);
            if idx <= 0 && query.is_empty() {
                return "Error: provide `index` (1-based inbox position) or `query` (subject substring) for `read`.".to_string();
            }
            const SCRIPT: &str = r#"on run argv
set idx to (item 1 of argv) as integer
set needle to item 2 of argv
tell application "Mail"
    set targetMsg to missing value
    set msgs to messages of inbox
    if idx > 0 and idx ≤ (count of msgs) then
        set targetMsg to item idx of msgs
    else if needle is not "" then
        set scanCap to count of msgs
        if scanCap > 200 then set scanCap to 200
        repeat with i from 1 to scanCap
            set m to item i of msgs
            if (subject of m contains needle) or (sender of m contains needle) then
                set targetMsg to m
                exit repeat
            end if
        end repeat
    end if
    if targetMsg is missing value then return "No matching email found."
    return "From: " & (sender of targetMsg) & linefeed & "Subject: " & (subject of targetMsg) & linefeed & "Date: " & ((date received of targetMsg) as text) & linefeed & linefeed & (content of targetMsg)
end tell
end run"#;
            match run_applescript_argv(SCRIPT, vec![idx.to_string(), query.to_string()]).await {
                Ok(out) => truncate(&out, 4500),
                Err(e) => format!("Apple Mail read error: {e}"),
            }
        }

        "mark_read" => {
            let idx = args.get("index").and_then(|v| v.as_i64()).unwrap_or(0);
            if idx <= 0 && query.is_empty() {
                return "Error: provide `index` or `query` for `mark_read`.".to_string();
            }
            let desc = format!("mark email as read in Apple Mail");
            if !check_gate(session_id, PermissionGroup::Device, &desc, false, gate).await {
                return format!("Denied by permission check: {desc}");
            }
            const SCRIPT: &str = r#"on run argv
set idx to (item 1 of argv) as integer
set needle to item 2 of argv
tell application "Mail"
    set msgs to messages of inbox
    if idx > 0 and idx ≤ (count of msgs) then
        set m to item idx of msgs
        set read status of m to true
        return "Marked \"" & (subject of m) & "\" as read."
    else if needle is not "" then
        set scanCap to count of msgs
        if scanCap > 200 then set scanCap to 200
        repeat with i from 1 to scanCap
            set m to item i of msgs
            if (subject of m contains needle) or (sender of m contains needle) then
                set read status of m to true
                return "Marked \"" & (subject of m) & "\" as read."
            end if
        end repeat
    end if
end tell
return "No matching email found."
end run"#;
            match run_applescript_argv(SCRIPT, vec![idx.to_string(), query.to_string()]).await {
                Ok(out) => out,
                Err(e) => format!("Apple Mail mark_read error: {e}"),
            }
        }

        "draft" | "send" => {
            let to = args.get("to").and_then(|v| v.as_str()).unwrap_or("").trim();
            let cc = args.get("cc").and_then(|v| v.as_str()).unwrap_or("").trim();
            let subject = args.get("subject").and_then(|v| v.as_str()).unwrap_or("").trim();
            let body = args.get("body").and_then(|v| v.as_str()).unwrap_or("").trim();
            if to.is_empty() || subject.is_empty() {
                return format!("Error: `to` and `subject` are required for `{action}`.");
            }
            let do_send = action == "send";
            if do_send {
                let confirmed = args
                    .get("user_confirmed")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if !confirmed {
                    return format!(
                        "Confirmation required before sending email via Apple Mail to `{to}` with subject \"{subject}\". Repeat the recipient, subject, and short summary to the user, then call `mac_mail(action: \"send\", ..., user_confirmed: true)`."
                    );
                }
            }
            let desc = if do_send {
                format!("send Apple Mail email to {to} (\"{subject}\")")
            } else {
                format!("open Apple Mail draft to {to} (\"{subject}\")")
            };
            if !check_gate(session_id, PermissionGroup::Device, &desc, false, gate).await {
                return format!("Denied by permission check: {desc}");
            }

            const SCRIPT: &str = r#"on run argv
set toAddr to item 1 of argv
set ccAddr to item 2 of argv
set subj to item 3 of argv
set bodyTxt to item 4 of argv
set doSend to (item 5 of argv) is "true"
tell application "Mail"
    set msg to make new outgoing message with properties {subject:subj, content:bodyTxt, visible:(not doSend)}
    tell msg
        make new to recipient at end of to recipients with properties {address:toAddr}
        if ccAddr is not "" then
            make new cc recipient at end of cc recipients with properties {address:ccAddr}
        end if
    end tell
    if doSend then
        activate
        send msg
        return "Sent email to " & toAddr & " with subject \"" & subj & "\"."
    else
        activate
        return "Opened Apple Mail draft to " & toAddr & " with subject \"" & subj & "\" for your review."
    end if
end tell
end run"#;
            match run_applescript_argv(
                SCRIPT,
                vec![
                    to.to_string(),
                    cc.to_string(),
                    subject.to_string(),
                    body.to_string(),
                    do_send.to_string(),
                ],
            )
            .await
            {
                Ok(out) => out,
                Err(e) => format!("Apple Mail {action} error: {e}"),
            }
        }

        _ => format!("Unknown `mac_mail` action `{action}`."),
    }
}

/* =========================================================================
 * 7. JSON SCHEMAS FOR SPECIALIST SKILLS & NATIVE SKILL TOOLS
 * ========================================================================= */

pub fn def_use_skill() -> Value {
    json!({
        "name": "use_skill",
        "description": "Activate an on-demand Specialised Skill (`dictation`, `browser`, `files`, `sandbox`, `schedule`, or `mail`). Loads ONLY that skill's playbook and specialised tools (replacing any prior skill) so context stays lean and accurate.",
        "parameters": {
            "type": "object",
            "properties": {
                "skill": {
                    "type": "string",
                    "enum": ["dictation", "browser", "files", "sandbox", "schedule", "mail"],
                    "description": "Specialised Skill to activate"
                }
            },
            "required": ["skill"]
        }
    })
}

pub fn def_exit_skill() -> Value {
    json!({
        "name": "exit_skill",
        "description": "Exit the currently active Specialised Skill and unload its playbook & specialised tools from active memory.",
        "parameters": { "type": "object", "properties": {} }
    })
}

pub fn def_mac_workspace() -> Value {
    json!({
        "name": "mac_workspace",
        "description": "Direct API-level control of macOS Calendar, Reminders, Apple Notes, and system notification alerts without opening or clicking app windows.",
        "parameters": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": [
                        "calendar_list",
                        "calendar_create",
                        "calendar_delete",
                        "reminders_list",
                        "reminders_create",
                        "reminders_complete",
                        "notes_list",
                        "notes_read",
                        "notes_search",
                        "notes_create",
                        "notes_append",
                        "notify"
                    ]
                },
                "title": { "type": "string", "description": "Event summary, reminder name, note title, or notification title" },
                "body": { "type": "string", "description": "Note body, event notes, reminder notes, or notification message" },
                "start": { "type": "string", "description": "Event start date/time as `YYYY-MM-DD HH:MM` (24-hour) or `YYYY-MM-DD`" },
                "duration_minutes": { "type": "integer", "description": "Calendar event duration in minutes (default 60)" },
                "alert_minutes": { "type": "integer", "description": "Minutes before event to trigger a Calendar alert (default 15, 0 for none)" },
                "calendar": { "type": "string", "description": "Optional Calendar name (defaults to first writable calendar)" },
                "location": { "type": "string", "description": "Optional Calendar event location" },
                "days": { "type": "integer", "description": "Number of upcoming days for `calendar_list` (default 7)" },
                "due": { "type": "string", "description": "Optional Reminder due date/time as `YYYY-MM-DD HH:MM`" },
                "list": { "type": "string", "description": "Optional Reminders list name" },
                "priority": { "type": "string", "enum": ["high", "medium", "low"] },
                "include_completed": { "type": "boolean", "description": "Include completed items in `reminders_list`" },
                "folder": { "type": "string", "description": "Optional Apple Notes folder (default `Notes`)" },
                "query": { "type": "string", "description": "Search query for `notes_search` or `notes_read`" },
                "subtitle": { "type": "string", "description": "Optional notification subtitle" },
                "limit": { "type": "integer", "description": "Max items to return" },
                "user_confirmed": { "type": "boolean", "description": "Required `true` for `calendar_delete` only after explicit user confirmation" }
            },
            "required": ["action"]
        }
    })
}

pub fn def_mac_mail() -> Value {
    json!({
        "name": "mac_mail",
        "description": "Direct API-level control of macOS Apple Mail: inspect inbox/unread emails, search, read plain text, mark read, open reviewable drafts, and send emails only after explicit confirmation.",
        "parameters": {
            "type": "object",
            "properties": {
                "action": {
                    "type": "string",
                    "enum": ["inbox", "unread", "search", "read", "mark_read", "draft", "send"]
                },
                "query": { "type": "string", "description": "Sender or subject keyword for `search`, `read`, or `mark_read`" },
                "index": { "type": "integer", "description": "1-based inbox index returned by `inbox`/`unread` for `read` or `mark_read`" },
                "limit": { "type": "integer", "description": "Max messages to list (default 15, max 40)" },
                "to": { "type": "string", "description": "Recipient email address for `draft` or `send`" },
                "cc": { "type": "string", "description": "Optional CC email address" },
                "subject": { "type": "string", "description": "Email subject line" },
                "body": { "type": "string", "description": "Email body text" },
                "user_confirmed": { "type": "boolean", "description": "Must be `true` for `send` ONLY after repeating recipient, subject, and summary and receiving explicit user confirmation" }
            },
            "required": ["action"]
        }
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
