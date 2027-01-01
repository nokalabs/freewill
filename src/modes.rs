//! On-Demand Specialist Skills for Freewill.
//!
//! Instead of cramming lengthy instructions for writing, browsing, file organisation,
//! script building, calendar/reminders/notes, and email into every single turn (which bloats
//! small local models and causes hallucinations), the assistant sees only a compact 6-line
//! Specialist Skills directory by default and calls `use_skill("<skill>")` on demand.
//! Activating a skill injects ONLY that skill's focused operational playbook + tools,
//! replacing any previous skill cleanly, and `exit_skill` unloads it immediately when done.

use serde::Serialize;
use std::collections::HashSet;

/// Tools that belong exclusively to a single Specialist Skill. They are unloaded whenever
/// the assistant switches or exits skills so two playbooks/toolsets never stack up in context.
pub const SKILL_EXCLUSIVE_TOOLS: &[&str] = &[
    "mac_dictate",
    "mac_browser",
    "safe_files",
    "sandbox_tool",
    "mac_workspace",
    "mac_mail",
];

/// Swaps the lazily loaded toolset for a skill change: drops every skill-exclusive tool,
/// then (when activating a skill) loads that skill's auto tools. Returns the tools just loaded.
pub fn apply_skill_tools(
    loaded: &mut HashSet<String>,
    skill: Option<SpecialistSkill>,
) -> Vec<&'static str> {
    loaded.retain(|t| !SKILL_EXCLUSIVE_TOOLS.contains(&t.as_str()));
    let Some(skill) = skill else {
        return Vec::new();
    };
    let tools = skill.auto_tools().to_vec();
    for t in &tools {
        loaded.insert((*t).to_string());
    }
    tools
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SpecialistSkill {
    Dictation,
    Browser,
    Files,
    Sandbox,
    Schedule,
    Mail,
}

impl SpecialistSkill {
    pub fn from_slug(s: &str) -> Option<Self> {
        match s.trim().to_ascii_lowercase().as_str() {
            "dictation" | "write" | "writing" | "dictate" => Some(Self::Dictation),
            "browser" | "web" | "browsing" => Some(Self::Browser),
            "files" | "file" | "filesystem" | "finder" => Some(Self::Files),
            "sandbox" | "script" | "scripts" | "microtool" | "micro_tool" => Some(Self::Sandbox),
            "schedule" | "calendar" | "reminders" | "notes" | "workspace" | "alerts" => {
                Some(Self::Schedule)
            }
            "mail" | "email" | "inbox" => Some(Self::Mail),
            _ => None,
        }
    }

    pub fn slug(self) -> &'static str {
        match self {
            Self::Dictation => "dictation",
            Self::Browser => "browser",
            Self::Files => "files",
            Self::Sandbox => "sandbox",
            Self::Schedule => "schedule",
            Self::Mail => "mail",
        }
    }

    pub fn title(self) -> &'static str {
        match self {
            Self::Dictation => "Dictation & Live Writing Skill",
            Self::Browser => "Browser Navigation Skill",
            Self::Files => "Headless Safe Files Skill",
            Self::Sandbox => "Sandboxed Micro-Tool & Script Skill",
            Self::Schedule => "Calendar, Reminders, Notes & Alerts Skill",
            Self::Mail => "Apple Mail Skill",
        }
    }

    /// Minimal toolset automatically loaded when activating this Specialist Skill.
    pub fn auto_tools(self) -> &'static [&'static str] {
        match self {
            Self::Dictation => &["mac_dictate", "mac_screen_see", "mac_screen_act"],
            Self::Browser => &["mac_browser", "mac_screen_see", "mac_screen_act"],
            Self::Files => &["safe_files", "search_files", "read_file"],
            Self::Sandbox => &["sandbox_tool", "safe_files", "read_file"],
            Self::Schedule => &["mac_workspace"],
            Self::Mail => &["mac_mail"],
        }
    }

    /// Focused operational playbook loaded ONLY while this Specialist Skill is active.
    pub fn playbook(self) -> &'static str {
        match self {
            Self::Dictation => "\
[ACTIVE SPECIALISED SKILL: DICTATION & LIVE WRITING (`dictation`)]
Goal: Wispr-Flow-grade seamless writing and surgical editing ONLY of the user's dictated text.
1. STRICT CURSOR RESPECT (NEVER hijack the user's cursor!):
   - ALWAYS call `mac_dictate(action: \"inspect_field\")` first.
   - If the user ALREADY placed their cursor inside an input box (or `is_text_input` / `has_caret` is true), **NEVER call `mac_screen_act(click)`**! Keep the user's cursor right where they put it and insert directly with `mac_dictate`.
   - NEVER click random sidebars or guess between two editors (e.g. a code editor vs an AI prompt box in an IDE). If you are unsure which input box the user wants, briefly ask them to click into it rather than guessing.
   - Only click to open a thread when the user explicitly asks you to find someone in a chat/email app (e.g. \"find Rohan on WhatsApp and reply\").
2. NEVER TYPE YOUR OWN CONVERSATION INTO THE INPUT BOX:
   - The `text` passed to `mac_dictate` MUST contain **ONLY the user's dictated message/prompt words** (cleaned of filler words like \"um\"/\"uh\" and grammar-fixed). NEVER include your own commentary, acknowledgements, or chat replies (like \"Sure, I'll help you...\") inside `mac_dictate`!
   - If the user is only talking *to you* about setting up dictation (\"help me dictate this prompt\", \"wait, I'm putting my cursor here\"), do NOT call `mac_dictate(insert)` yet—just reply briefly (\"Ready whenever you are.\") and wait for their actual dictated words.
3. Surgical edits & zero auto-send:
   - Use `insert` for new text, `replace_all` for full rewrites, or `replace_segment` to edit start/middle/end without duplicating. Stay `[silent]` after inserting clean dictated text in voice mode. NEVER press Enter/Send unless explicitly told \"send it\". Call `exit_skill` when writing ends.",

            Self::Browser => "\
[ACTIVE SPECIALISED SKILL: BROWSER NAVIGATION (`browser`)]
Goal: Fast, spotless web searching, tab navigation, and visual interaction in whichever browser the user actually uses (default browser first).
1. Respect the user's browser & NEVER spam empty tabs:
   - Call `mac_browser` (`action: \"status\"`) first—it automatically detects the user's macOS default browser (Safari, Arc, Brave, Chrome, Firefox, Zen, Edge, etc.).
   - To open a website or search, call `mac_browser(open_url)` or `mac_browser(search)` DIRECTLY—**NEVER call `new_tab` first** (Safari/Chrome already open URLs in a new tab or reuse an empty tab automatically!).
2. NEVER double-press toggle keys (Play/Pause, Mute, Fullscreen):
   - For YouTube/media toggle keys (`space` or `k` to play/pause), press the key **EXACTLY ONCE** and stop! OCR cannot see SVG play/pause icons, so NEVER press `space`/`k` or click the video player a second time to \"check\" or \"confirm\"—that unpauses it!
3. Spotless visual clicking & forms:
   - Before clicking a link/button, rely on fresh `mac_screen_see` element IDs (`E1`.. AX ground-truth controls or `T1`.. Retina OCR text) and pass `element_id` to `mac_screen_act` for pixel-exact clicks/drags. Click ONCE, scroll smoothly (`dy: -420`), and pause for passwords, 2FA, or CAPTCHAs. Call `exit_skill` when browsing finishes.",

            Self::Files => "\
[ACTIVE SPECIALISED SKILL: SAFE FILES (`files`)]
Goal: Instant file browsing, moving, renaming, copying, and sorting—with zero permanent data loss and live Finder visibility on changes.
1. Fast reads in the background, visible changes in Finder:
   - Use `safe_files` (`list`, `stats`, `mkdir`, `move`, `rename`, `copy`) and `search_files`. Read-only listings run silently in milliseconds; whenever files are moved, renamed, copied, binned, or undone, Freewill brings the target folder to the front in Finder so the user watches the changes live.
2. Strict zero-permanent-deletion law (enforced by Freewill System Guard):
   - NEVER run `rm`, `unlink`, or permanent delete commands—they are blocked at the system level.
   - When the user asks to remove/delete files, ALWAYS list the exact file names/count clearly to the user first and ask for explicit verbal or written confirmation to move them to the **macOS Bin (Trash)**. Only after the user confirms in the next turn, call `safe_files` with `action: \"trash\"` and `user_confirmed: true`.
3. Everything is reversible:
   - Every `safe_files` batch (`move`, `rename`, `copy`, `trash`) is logged in Freewill's Undo Ledger—if the user says \"undo that\", call `safe_files` (`action: \"undo_last\"`) immediately. Call `exit_skill` when file work finishes.",

            Self::Sandbox => "\
[ACTIVE SPECIALISED SKILL: SANDBOXED MICRO-TOOLS & REVERSIBLE SCRIPTS (`sandbox`)]
Goal: Build and run custom micro-scripts inside `~/.freewill/sandbox/` for bulk tasks (e.g. sorting or bulk-renaming files by size, date, or type) safely, visibly, and reversibly.
1. Visual Finder bring-to-front + clear repeat-back BEFORE execution:
   - First call `sandbox_tool` (`action: \"stage\"`) with `target_dir`, `name`, `language` (`python`, `node`, or `sh`), and `code`. This stages the script inside `~/.freewill/sandbox/` (never polluting the user's project!), validates it against Freewill's System Guard (no `os.remove` / `rmtree` / `unlink` / `rm`!), AND automatically opens `target_dir` in **Finder at the front of the screen** so the user visually sees the exact directory!
   - If a task requires a capability or external tool you lack or cannot perform safely without risking data loss, state that clearly and stop—never guess or improvise risky mutations.
2. Confirm clearly, run visibly, and keep reversible:
   - Optionally run `sandbox_tool` (`action: \"dry_run\"`) if your script supports `--dry-run`, then repeat back in 1–2 plain sentences exactly what will change in `target_dir` and ask the user to confirm.
   - Once the user confirms, call `sandbox_tool` (`action: \"run\"`, `user_confirmed: true`). Freewill automatically snapshots APFS file inodes before running, brings Finder to the front so the user sees the live result, and returns a `run_id`.
   - If the user wants to revert the bulk change, call `sandbox_tool` (`action: \"rollback\"`, `run_id: \"...\"`) to restore every moved/renamed file to its original path. Call `exit_skill` when finished.",

            Self::Schedule => "\
[ACTIVE SPECIALISED SKILL: CALENDAR, REMINDERS, NOTES & ALERTS (`schedule`)]
Goal: Manage macOS Calendar events, Reminders, Apple Notes, and system notification alerts directly at the macOS API level—reading quietly in the background and bringing the app to the front on creates/updates so the user sees changes happen live.
1. Work directly via `mac_workspace`:
   - Calendar: `calendar_list` (inspect upcoming schedule for `days`), `calendar_create` (provide `title`, `start` as `YYYY-MM-DD HH:MM`, optional `duration_minutes`, `location`, `notes`, `alert_minutes`), and `calendar_delete` (only after explicit user confirmation with `user_confirmed: true`).
   - Reminders: `reminders_list`, `reminders_create` (`title`, optional `due` as `YYYY-MM-DD HH:MM`, `list`, `notes`, `priority`), and `reminders_complete`.
   - Notes: `notes_list`, `notes_read`, `notes_search`, `notes_create`, and `notes_append` (append cleanly without erasing existing notes).
   - Alerts: `notify` to display a native macOS notification banner.
2. Always resolve relative dates (\"tomorrow at 3pm\", \"next Tuesday\") against Today's date into exact `YYYY-MM-DD HH:MM` timestamps before calling `calendar_create` or `reminders_create`. Call `exit_skill` when finished.",

            Self::Mail => "\
[ACTIVE SPECIALISED SKILL: APPLE MAIL (`mail`)]
Goal: Read, search, summarise, draft, and send emails directly through macOS Apple Mail at the API level—reading quietly and bringing Mail to the front when opening drafts or sending after confirmation.
1. Fast headless reading & search via `mac_mail`:
   - Use `inbox`, `unread`, `search`, `read`, and `mark_read` to inspect emails cleanly and summarise what needs attention.
2. Safe drafting & explicit send confirmation:
   - Default to `draft` (`to`, `subject`, `body`, optional `cc`) so the user can review the message directly in Apple Mail.
   - NEVER call `send` with `user_confirmed: true` unless the user explicitly tells you to send the email after hearing/seeing the recipient, subject, and summary.
3. If the user's email lives in a web browser (e.g. Gmail in Safari/Chrome) rather than Apple Mail, switch to `use_skill(\"browser\")` or `use_skill(\"dictation\")` instead. Call `exit_skill` when finished.",
        }
    }
}

/// Compact 6-line directory included in the base system prompt (~110 tokens total).
pub fn compact_directory_for_prompt() -> &'static str {
    "- `dictation`: Live writing, chat/email reply finder, grammar polish & surgical in-field text editing.\n\
     - `browser`: Default-browser-first web search, tab navigation & spotless OCR clicking.\n\
     - `files`: Headless file browsing, moving, renaming & sorting (Bin-only deletion + undo ledger).\n\
     - `sandbox`: Sandboxed micro-script builder (`~/.freewill/sandbox/`) with front-of-screen Finder preview, repeat-back confirmation & 1-click rollback.\n\
     - `schedule`: Native macOS Calendar events, Reminders, Apple Notes & system alerts at API level.\n\
     - `mail`: Native Apple Mail inbox reading, search, drafting & confirmed sending at API level."
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn switching_skills_never_stacks_exclusive_tools() {
        let mut loaded: HashSet<String> = ["memory_read".to_string()].into_iter().collect();
        apply_skill_tools(&mut loaded, Some(SpecialistSkill::Dictation));
        assert!(loaded.contains("mac_dictate") && loaded.contains("mac_screen_act"));

        apply_skill_tools(&mut loaded, Some(SpecialistSkill::Schedule));
        assert!(loaded.contains("mac_workspace"));
        assert!(!loaded.contains("mac_dictate"), "dictation tool must unload on switch");

        apply_skill_tools(&mut loaded, Some(SpecialistSkill::Mail));
        assert!(loaded.contains("mac_mail"));
        assert!(!loaded.contains("mac_workspace"), "schedule tool must unload on switch");

        apply_skill_tools(&mut loaded, None);
        assert!(!loaded.contains("mac_mail"));
        assert!(loaded.contains("memory_read"), "unrelated tools stay loaded");
    }

    #[test]
    fn slugs_round_trip_and_playbooks_are_distinct() {
        for s in [
            SpecialistSkill::Dictation,
            SpecialistSkill::Browser,
            SpecialistSkill::Files,
            SpecialistSkill::Sandbox,
            SpecialistSkill::Schedule,
            SpecialistSkill::Mail,
        ] {
            assert_eq!(SpecialistSkill::from_slug(s.slug()), Some(s));
            assert!(s.playbook().contains(s.slug()));
        }
        assert_eq!(SpecialistSkill::from_slug("Calendar"), Some(SpecialistSkill::Schedule));
        assert_eq!(SpecialistSkill::from_slug("email"), Some(SpecialistSkill::Mail));
        assert_eq!(SpecialistSkill::from_slug("nonsense"), None);
    }
}
