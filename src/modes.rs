//! On-Demand Focus Modes for Freewill.
//!
//! Instead of cramming lengthy instructions for writing, browsing, file organisation, and
//! script building into every single turn (which bloats small local models and causes
//! hallucinations), Monitor sees only a 4-line Focus Modes directory by default and calls
//! `enter_mode("<mode>")` on demand. Entering a mode injects ONLY that mode's focused
//! operational playbook + tools, replacing any previous mode cleanly, and `exit_mode`
//! unloads it immediately when done.

use serde::Serialize;
use std::collections::HashSet;

/// Tools that belong exclusively to a single Focus Mode. They are unloaded whenever the
/// Monitor switches or exits modes so two playbooks/toolsets never stack up in context.
pub const MODE_EXCLUSIVE_TOOLS: &[&str] = &["mac_dictate", "mac_browser", "safe_files", "sandbox_tool"];

/// Swaps the lazily loaded toolset for a mode change: drops every mode-exclusive tool,
/// then (when entering a mode) loads that mode's auto tools. Returns the tools just loaded.
pub fn apply_mode_tools(loaded: &mut HashSet<String>, mode: Option<FocusMode>) -> Vec<&'static str> {
    loaded.retain(|t| !MODE_EXCLUSIVE_TOOLS.contains(&t.as_str()));
    let Some(mode) = mode else {
        return Vec::new();
    };
    let tools = mode.auto_tools().to_vec();
    for t in &tools {
        loaded.insert((*t).to_string());
    }
    tools
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum FocusMode {
    Dictation,
    Browser,
    Files,
    Sandbox,
}

impl FocusMode {
    pub fn from_slug(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "dictation" | "write" | "writing" | "dictate" => Some(Self::Dictation),
            "browser" | "web" | "browsing" => Some(Self::Browser),
            "files" | "file" | "filesystem" | "finder" => Some(Self::Files),
            "sandbox" | "script" | "scripts" | "microtool" | "micro_tool" => Some(Self::Sandbox),
            _ => None,
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::Dictation => "dictation",
            Self::Browser => "browser",
            Self::Files => "files",
            Self::Sandbox => "sandbox",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Dictation => "Dictation & Live Writing Mode",
            Self::Browser => "Browser Navigation Mode",
            Self::Files => "Headless Safe Files Mode",
            Self::Sandbox => "Sandboxed Micro-Tool & Script Mode",
        }
    }

    /// Minimal toolset automatically loaded when entering this Focus Mode.
    pub fn auto_tools(self) -> &'static [&'static str] {
        match self {
            Self::Dictation => &["mac_dictate", "mac_screen_see", "mac_screen_act"],
            Self::Browser => &["mac_browser", "mac_screen_see", "mac_screen_act"],
            Self::Files => &["safe_files", "search_files", "read_file"],
            Self::Sandbox => &["sandbox_tool", "safe_files", "read_file"],
        }
    }

    /// Focused operational playbook loaded ONLY while this Focus Mode is active.
    pub fn playbook(self) -> &'static str {
        match self {
            Self::Dictation => "\
[ACTIVE FOCUS MODE: DICTATION & LIVE WRITING (`dictation`)]
Goal: Wispr-Flow-grade seamless writing, message/email reply targeting, grammar polish, and surgical in-field editing. Conversation is secondary—the crafted text inside the user's input box is priority #1.
1. Locate & focus the right input box:
   - First call `mac_dictate` (`action: \"inspect_field\"`) to check whether a text input is already focused and what text is inside it.
   - If the user says \"reply to this guy / reply to <name>\" in a chat app or email client (WhatsApp, Slack, Messages, Gmail, Mail, X, LinkedIn, etc.):
     a) Call `mac_screen_see` to check if that person/thread and reply input box are already visible on screen; if visible, click the thread/reply box via `mac_screen_act` and verify focus with `mac_dictate(inspect_field)`.
     b) If NOT visible on screen, use the app or site's search bar (`Cmd+K` / `Cmd+F` or click the visible Search box), type the person's name/subject, open their thread, and click into the message composer.
2. Polish & insert seamlessly:
   - Clean up spoken filler words (\"um\", \"uh\", false starts), fix grammar, spelling, and punctuation automatically, and match the medium's natural tone (concise & warm for chat; clear paragraphs & greeting/sign-off for email).
   - Insert instantly via `mac_dictate` (`action: \"insert\"` for empty/cursor insertion, `\"replace_all\"` for full rewrites, or `\"replace_segment\"` to surgically edit the start, middle, or end of existing field text without duplicating anything!).
   - In live voice mode, stay `[silent]` after inserting clean dictated text so writing feels instant. ONLY speak up briefly (1 short question) if a proper noun's spelling, recipient identity, or ambiguous phrasing genuinely needs the user's confirmation.
3. Never auto-send: NEVER press Enter/Send to transmit an email or chat message unless the user explicitly commands \"send it\" / \"hit send\". Call `exit_mode` once the user moves on from writing.",

            Self::Browser => "\
[ACTIVE FOCUS MODE: BROWSER NAVIGATION (`browser`)]
Goal: Fast, spotless web searching, tab navigation, and visual interaction in whichever browser the user actually uses (default browser first).
1. Respect the user's browser:
   - Call `mac_browser` (`action: \"status\"`) first—it automatically detects the user's macOS default browser (Safari, Arc, Brave, Chrome, Firefox, Zen, Edge, etc.) and any currently open browser tab/URL. Never hardcode Chrome if another browser is default, unless the user explicitly names a specific browser.
2. Fast navigation before pixel-clicking:
   - Prefer deterministic `mac_browser` actions (`open_url`, `search`, `new_tab`, `switch_tab`, `focus_address_bar`, `find_on_page`, `back`, `reload`) to jump straight to pages, tabs, or in-page matches.
3. Spotless visual clicking & forms:
   - Before clicking any page element, call `mac_screen_see` to get fresh `[x, y]` Apple Vision OCR coordinates (never reuse coordinates from before a scroll or page load!).
   - Click via `mac_screen_act`, scroll smoothly (`dy: -420`) when content is below the fold, and re-check `mac_screen_see` if a modal/dropdown opens. Pause and ask the user for passwords, 2FA, or CAPTCHAs. Call `exit_mode` when browsing finishes.",

            Self::Files => "\
[ACTIVE FOCUS MODE: HEADLESS SAFE FILES (`files`)]
Goal: Instant headless file browsing, moving, renaming, copying, and sorting—with zero permanent data loss.
1. Work headlessly without opening Finder (unless asked or confirming a bulk visual change):
   - Use `safe_files` (`list`, `stats`, `mkdir`, `move`, `rename`, `copy`) and `search_files` to inspect and organise directories directly in milliseconds.
2. Strict zero-permanent-deletion law (enforced by Freewill System Guard):
   - NEVER run `rm`, `unlink`, or permanent delete commands—they are blocked at the system level.
   - When the user asks to remove/delete files, ALWAYS list the exact file names/count clearly to the user first and ask for explicit verbal or written confirmation to move them to the **macOS Bin (Trash)**. Only after the user confirms in the next turn, call `safe_files` with `action: \"trash\"` and `user_confirmed: true`.
3. Everything is reversible:
   - Every `safe_files` batch (`move`, `rename`, `copy`, `trash`) is logged in Freewill's Undo Ledger—if the user says \"undo that\", call `safe_files` (`action: \"undo_last\"`) immediately. Call `exit_mode` when file work finishes.",

            Self::Sandbox => "\
[ACTIVE FOCUS MODE: SANDBOXED MICRO-TOOLS & REVERSIBLE SCRIPTS (`sandbox`)]
Goal: Build and run custom micro-scripts inside `~/.freewill/sandbox/` for bulk tasks (e.g. sorting or bulk-renaming files by size, date, or type) safely, visibly, and reversibly.
1. Visual Finder bring-to-front + clear repeat-back BEFORE execution:
   - First call `sandbox_tool` (`action: \"stage\"`) with `target_dir`, `name`, `language` (`python`, `node`, or `sh`), and `code`. This stages the script inside `~/.freewill/sandbox/` (never polluting the user's project!), validates it against Freewill's System Guard (no `os.remove` / `rmtree` / `unlink` / `rm`!), AND automatically opens `target_dir` in **Finder at the front of the screen** so the user visually sees the exact directory!
   - If a task requires a capability or external tool you lack or cannot perform safely without risking data loss, state that clearly and stop—never guess or improvise risky mutations.
2. Confirm clearly, run visibly, and keep reversible:
   - Optionally run `sandbox_tool` (`action: \"dry_run\"`) if your script supports `--dry-run`, then repeat back in 1–2 plain sentences exactly what will change in `target_dir` and ask the user to confirm.
   - Once the user confirms, call `sandbox_tool` (`action: \"run\"`, `user_confirmed: true`). Freewill automatically snapshots APFS file inodes before running, brings Finder to the front so the user sees the live result, and returns a `run_id`.
   - If the user wants to revert the bulk change, call `sandbox_tool` (`action: \"rollback\"`, `run_id: \"...\"`) to restore every moved/renamed file to its original path. Call `exit_mode` when finished.",
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_modes_never_stacks_exclusive_tools() {
        let mut loaded: HashSet<String> = ["memory_read".to_string()].into_iter().collect();
        apply_mode_tools(&mut loaded, Some(FocusMode::Dictation));
        assert!(loaded.contains("mac_dictate") && loaded.contains("mac_screen_act"));

        apply_mode_tools(&mut loaded, Some(FocusMode::Files));
        assert!(loaded.contains("safe_files"));
        assert!(!loaded.contains("mac_dictate"), "dictation tool must unload on switch");

        apply_mode_tools(&mut loaded, None);
        assert!(!loaded.contains("safe_files"));
        assert!(loaded.contains("memory_read"), "unrelated tools stay loaded");
    }

    #[test]
    fn slugs_round_trip_and_playbooks_are_distinct() {
        for m in [FocusMode::Dictation, FocusMode::Browser, FocusMode::Files, FocusMode::Sandbox] {
            assert_eq!(FocusMode::from_slug(m.slug()), Some(m));
            assert!(m.playbook().contains(m.slug()));
        }
        assert_eq!(FocusMode::from_slug("Writing"), Some(FocusMode::Dictation));
        assert_eq!(FocusMode::from_slug("nonsense"), None);
    }
}

/// Compact 5-line directory included in the base system prompt (~75 tokens total).
pub fn compact_directory_for_prompt() -> &'static str {
    "- `dictation`: Live writing, chat/email reply finder, grammar polish & surgical in-field text editing.\n\
     - `browser`: Default-browser-first web search, tab navigation & spotless OCR clicking.\n\
     - `files`: Headless file browsing, moving, renaming & sorting (Bin-only deletion + undo ledger).\n\
     - `sandbox`: Sandboxed micro-script builder (`~/.freewill/sandbox/`) with front-of-screen Finder preview, repeat-back confirmation & 1-click rollback."
}
