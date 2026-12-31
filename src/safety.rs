//! System-level data safety guard, macOS Bin (Trash) routing, and reversible undo ledger.
//!
//! Enforced in Rust below the LLM layer so neither Monitor, background agents, shell commands,
//! nor sandboxed micro-scripts can perform irreversible deletions or system rewiring—even if
//! Autopilot is enabled.

use crate::config::home_dir;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

const PROTECTED_SYSTEM_PREFIXES: &[&str] = &[
    "/System",
    "/Library",
    "/usr",
    "/bin",
    "/sbin",
    "/etc",
    "/private/etc",
    "/var/root",
];

/// Hard system-level check for shell commands (`run_shell` & `osascript`).
/// Returns `Err(reason)` whenever a command attempts permanent deletion or system rewiring.
pub fn check_shell_command_safety(cmd: &str) -> std::result::Result<(), String> {
    let trimmed = cmd.trim();
    if trimmed.is_empty() {
        return Ok(());
    }
    let lower = trimmed.to_ascii_lowercase();

    // 1. Block privilege escalation and disk/partition destruction unconditionally
    for forbidden in [
        "sudo ",
        "su -",
        "doas ",
        "mkfs",
        "diskutil erase",
        "diskutil partitiondisk",
        "diskutil apfs delete",
        "dd if=",
        "csrutil ",
        "nvram ",
        "launchctl unload /system",
        "chmod -r 000",
        "chown -r ",
        "empty trash",
        "emptytrash",
    ] {
        if lower.contains(forbidden) {
            return Err(format!(
                "Blocked by Freewill System Guard: `{forbidden}` is a privileged or destructive system command. Freewill never modifies system integrity or escalates privileges."
            ));
        }
    }

    // 2. Block irreversible git wipe commands unless user runs them manually in their own terminal
    for git_wipe in ["git reset --hard", "git clean -f", "git clean -df", "git clean -xf"] {
        if lower.contains(git_wipe) {
            return Err(format!(
                "Blocked by Freewill System Guard: `{git_wipe}` permanently discards uncommitted user work. Stash or back up changes instead."
            ));
        }
    }

    // 3. Block permanent file deletion (`rm`, `unlink`, `shred`, `srm`, `find ... -delete`)
    // Only allow internal `/tmp/freewill-*` scratch cleanup if ever needed.
    let segments: Vec<&str> = trimmed
        .split(|c| matches!(c, ';' | '&' | '|' | '\n'))
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();

    let mut runs_interpreter = false;
    for seg in segments {
        let seg_low = seg.to_ascii_lowercase();
        let first_tok = seg_low.split_whitespace().next().unwrap_or("");
        let bin_name = Path::new(first_tok)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(first_tok);

        if matches!(bin_name, "rm" | "unlink" | "shred" | "srm" | "rmdir") {
            let only_tmp_scratch = seg
                .split_whitespace()
                .skip(1)
                .filter(|a| !a.starts_with('-'))
                .all(|a| {
                    let clean = a.trim_matches(|c| c == '"' || c == '\'');
                    clean.starts_with("/tmp/freewill-")
                })
                && seg.split_whitespace().skip(1).any(|a| !a.starts_with('-'));

            if !only_tmp_scratch {
                return Err(
                    "Blocked by Freewill System Guard: permanent deletion (`rm` / `unlink` / `rmdir`) is forbidden at the system level. Use `safe_files` with `action: \"trash\"` (moves recoverably to macOS Bin) after explicit user confirmation."
                        .to_string(),
                );
            }
        }

        if bin_name == "find" && (seg_low.contains(" -delete") || seg_low.contains("exec rm")) {
            return Err(
                "Blocked by Freewill System Guard: `find -delete` / `exec rm` permanently deletes files. Use `safe_files` (`action: \"trash\"`) after user confirmation instead."
                    .to_string(),
            );
        }

        if matches!(
            bin_name,
            "python" | "python3" | "node" | "ruby" | "perl" | "osascript"
        ) {
            runs_interpreter = true;
        }
    }

    // Block inline one-liners in python/node/ruby/perl that call permanent file unlink/rmtree.
    // Checked on the whole command because inline code itself contains `;` separators.
    if (runs_interpreter || lower.contains("do shell script")) && contains_destructive_script_call(&lower) {
        return Err(
            "Blocked by Freewill System Guard: inline script contains permanent deletion (`remove`/`unlink`/`rmtree`/`rmSync`). Move unwanted files to macOS Bin via `safe_files(action: \"trash\")` instead."
                .to_string(),
        );
    }

    // 4. Block redirecting/overwriting shell startup & SSH credential files via shell redirection
    for sensitive in [
        ".zshrc",
        ".bashrc",
        ".zprofile",
        ".bash_profile",
        "/.ssh/",
        "/.gnupg/",
    ] {
        if lower.contains(sensitive) && (lower.contains('>') || lower.contains("tee ")) {
            return Err(format!(
                "Blocked by Freewill System Guard: modifying `{sensitive}` via shell redirection is blocked to protect user environment and credentials."
            ));
        }
    }

    Ok(())
}

fn contains_destructive_script_call(lower_code: &str) -> bool {
    [
        "os.remove(",
        "os.unlink(",
        "os.rmdir(",
        "os.removedirs(",
        "shutil.rmtree(",
        ".unlink(",
        "fs.unlinksync(",
        "fs.unlink(",
        "fs.rmsync(",
        "fs.rm(",
        "fs.rmdirsync(",
        "fsp.rm(",
        "fsp.unlink(",
        "file.delete",
        "fileutils.rm_rf",
        "do shell script \"rm ",
        "subprocess.run([\"rm\"",
        "subprocess.call([\"rm\"",
        "os.system(\"rm ",
    ]
    .iter()
    .any(|pat| lower_code.contains(pat))
}

/// Validates a sandboxed micro-script's source code before it is allowed to execute.
pub fn check_script_source_safety(code: &str) -> std::result::Result<(), String> {
    let lower = code.to_ascii_lowercase();
    if contains_destructive_script_call(&lower) {
        return Err(
            "Blocked by Freewill System Guard: sandbox script contains permanent file deletion (`remove` / `unlink` / `rmtree` / `rmSync`). Scripts must only reorganise, rename, copy, or stage files—never permanently delete user data."
                .to_string(),
        );
    }
    for sys_call in [
        "sudo ",
        "diskutil ",
        "launchctl ",
        "csrutil ",
        "/system/",
        "/.ssh/",
        "/.gnupg/",
        ".zshrc",
        ".bashrc",
    ] {
        if lower.contains(sys_call) {
            return Err(format!(
                "Blocked by Freewill System Guard: sandbox script references restricted system or config target (`{sys_call}`)."
            ));
        }
    }
    Ok(())
}

/// Ensures a target filesystem path is inside user space and never touches macOS system directories,
/// SSH/GPG keys, or Freewill's signing keychain.
pub fn validate_user_mutable_path(path: &Path) -> std::result::Result<PathBuf, String> {
    let abs = if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir()
            .unwrap_or_else(|_| PathBuf::from("."))
            .join(path)
    };
    let norm = abs.to_string_lossy().to_string();

    for sys in PROTECTED_SYSTEM_PREFIXES {
        if norm == *sys || norm.starts_with(&format!("{sys}/")) {
            return Err(format!(
                "Blocked by Freewill System Guard: `{norm}` is a protected macOS system directory."
            ));
        }
    }
    if let Some(home) = dirs::home_dir() {
        for secret_rel in [".ssh", ".gnupg", ".freewill/signing", "Library/Keychains"] {
            let p = home.join(secret_rel);
            let ps = p.to_string_lossy();
            if norm == ps.as_ref() || norm.starts_with(&format!("{ps}/")) {
                return Err(format!(
                    "Blocked by Freewill System Guard: `{norm}` is a protected credential/keychain path."
                ));
            }
        }
    }
    Ok(abs)
}

/* ---------------- Reversible File Operations & Undo Ledger ---------------- */

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoItem {
    /// "move" | "copy" | "mkdir" | "trash"
    pub op: String,
    pub from_path: String,
    pub to_path: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct UndoBatch {
    pub id: String,
    pub timestamp: DateTime<Utc>,
    pub description: String,
    pub items: Vec<UndoItem>,
    #[serde(default)]
    pub undone: bool,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct UndoLedger {
    batches: Vec<UndoBatch>,
}

fn ledger_path() -> Result<PathBuf> {
    Ok(home_dir()?.join("undo_ledger.json"))
}

fn load_ledger() -> UndoLedger {
    let Ok(p) = ledger_path() else {
        return UndoLedger::default();
    };
    fs::read_to_string(p)
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_default()
}

fn save_ledger(ledger: &UndoLedger) -> Result<()> {
    let p = ledger_path()?;
    if let Some(parent) = p.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(p, serde_json::to_string_pretty(ledger)?)?;
    Ok(())
}

pub fn record_undo_batch(description: &str, items: Vec<UndoItem>) -> Result<String> {
    if items.is_empty() {
        return Ok(String::new());
    }
    let mut ledger = load_ledger();
    let id = format!("undo-{}", Utc::now().timestamp_millis());
    ledger.batches.push(UndoBatch {
        id: id.clone(),
        timestamp: Utc::now(),
        description: description.to_string(),
        items,
        undone: false,
    });
    if ledger.batches.len() > 60 {
        let drop_n = ledger.batches.len() - 60;
        ledger.batches.drain(0..drop_n);
    }
    save_ledger(&ledger)?;
    Ok(id)
}

pub fn recent_undo_batches(limit: usize) -> Vec<UndoBatch> {
    let ledger = load_ledger();
    ledger.batches.into_iter().rev().take(limit).collect()
}

/// Reverses the most recent (or specified) file operation batch—including restoring items from macOS Bin!
pub fn undo_batch(target_id: Option<&str>) -> Result<String> {
    let mut ledger = load_ledger();
    let idx = if let Some(id) = target_id.map(str::trim).filter(|s| !s.is_empty()) {
        ledger
            .batches
            .iter()
            .rposition(|b| b.id == id && !b.undone)
            .with_context(|| format!("No active undo batch `{id}` found"))?
    } else {
        ledger
            .batches
            .iter()
            .rposition(|b| !b.undone)
            .context("No recent file operations to undo")?
    };

    let batch = ledger.batches[idx].clone();
    let mut restored = 0usize;
    let mut notes = Vec::new();

    // Replay in reverse order so nested moves/mkdirs unwind cleanly
    for item in batch.items.iter().rev() {
        match item.op.as_str() {
            "move" | "trash" => {
                let cur = Path::new(&item.to_path);
                let orig = Path::new(&item.from_path);
                if cur.exists() && !orig.exists() {
                    if let Some(parent) = orig.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    if move_path_cross_device(cur, orig).is_ok() {
                        restored += 1;
                    } else {
                        notes.push(format!("Could not restore `{}`", orig.display()));
                    }
                } else if orig.exists() {
                    notes.push(format!("Skipped `{}` (original path already exists)", orig.display()));
                }
            }
            "copy" => {
                let copied = Path::new(&item.to_path);
                if copied.exists() {
                    // Never permanently delete even a copy—move the copy to ~/.Trash cleanly!
                    if let Ok(trash_dest) = move_single_to_macos_trash(copied) {
                        restored += 1;
                        let _ = trash_dest;
                    }
                }
            }
            "mkdir" => {
                let dir = Path::new(&item.to_path);
                if dir.is_dir() && fs::read_dir(dir).map(|mut d| d.next().is_none()).unwrap_or(false) {
                    let _ = fs::remove_dir(dir);
                    restored += 1;
                }
            }
            _ => {}
        }
    }

    ledger.batches[idx].undone = true;
    save_ledger(&ledger)?;

    let extra = if notes.is_empty() {
        String::new()
    } else {
        format!(" ({})", notes.join("; "))
    };
    Ok(format!(
        "Reverted batch `{}` ({}): {} item(s) restored{extra}.",
        batch.id, batch.description, restored
    ))
}

pub fn move_path_cross_device(src: &Path, dst: &Path) -> Result<()> {
    if fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    if src.is_dir() {
        let st = std::process::Command::new("/usr/bin/ditto")
            .args([&src.to_string_lossy().to_string(), &dst.to_string_lossy().to_string()])
            .status()?;
        if !st.success() {
            bail!("ditto copy failed across volumes");
        }
        bail!("Cross-volume directory move copied safely; source left intact rather than unlinking");
    } else {
        fs::copy(src, dst)?;
        fs::remove_file(src)?;
        Ok(())
    }
}

/// Moves a file or folder into the user's macOS Bin (`~/.Trash`) with collision-safe naming,
/// returning the exact destination path inside `~/.Trash` so it is 100% recoverable via Finder OR `undo_batch`!
pub fn move_single_to_macos_trash(src: &Path) -> Result<PathBuf> {
    if !src.exists() {
        bail!("Path does not exist: {}", src.display());
    }
    let home = dirs::home_dir().context("Could not resolve user home directory")?;
    let trash_dir = home.join(".Trash");
    fs::create_dir_all(&trash_dir)?;

    let file_name = src
        .file_name()
        .and_then(|n| n.to_str())
        .unwrap_or("item")
        .to_string();
    let mut candidate = trash_dir.join(&file_name);
    if candidate.exists() {
        let stem = src
            .file_stem()
            .and_then(|s| s.to_str())
            .unwrap_or("item");
        let ext = src
            .extension()
            .and_then(|e| e.to_str())
            .map(|e| format!(".{e}"))
            .unwrap_or_default();
        let stamp = chrono::Local::now().format("%H-%M-%S-%3f");
        candidate = trash_dir.join(format!("{stem} {stamp}{ext}"));
    }

    move_path_cross_device(src, &candidate)?;
    Ok(candidate)
}

/* ---------------- Sandbox Directory Snapshot & Rollback ---------------- */

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct FileFingerprint {
    pub rel_path: String,
    pub size: u64,
    pub mtime_secs: i64,
    /// Stable inode on macOS APFS (`st_ino`) lets us track renamed/moved files across subdirectories 1:1!
    pub inode: u64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SandboxRunManifest {
    pub run_id: String,
    pub timestamp: DateTime<Utc>,
    pub target_dir: String,
    pub script_path: String,
    pub summary: String,
    pub before: Vec<FileFingerprint>,
    #[serde(default)]
    pub rolled_back: bool,
}

pub fn snapshot_directory(root: &Path, max_entries: usize) -> Result<Vec<FileFingerprint>> {
    let mut out = Vec::new();
    collect_fingerprints(root, root, &mut out, max_entries)?;
    Ok(out)
}

fn collect_fingerprints(
    base: &Path,
    cur: &Path,
    out: &mut Vec<FileFingerprint>,
    max_entries: usize,
) -> Result<()> {
    if out.len() >= max_entries || !cur.is_dir() {
        return Ok(());
    }
    for entry in fs::read_dir(cur)?.flatten() {
        if out.len() >= max_entries {
            break;
        }
        let p = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if name == ".DS_Store" || name == ".git" || name == "node_modules" || name == "target" {
            continue;
        }
        let Ok(meta) = fs::symlink_metadata(&p) else {
            continue;
        };
        if meta.is_dir() {
            collect_fingerprints(base, &p, out, max_entries)?;
        } else if meta.is_file() {
            let rel = p
                .strip_prefix(base)
                .unwrap_or(&p)
                .to_string_lossy()
                .to_string();
            #[cfg(unix)]
            let inode = {
                use std::os::unix::fs::MetadataExt;
                meta.ino()
            };
            #[cfg(not(unix))]
            let inode = 0u64;
            let mtime_secs = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            out.push(FileFingerprint {
                rel_path: rel,
                size: meta.len(),
                mtime_secs,
                inode,
            });
        }
    }
    Ok(())
}

/// Rolls back a sandbox script's directory reorganisation by matching APFS inodes (`st_ino`)
/// from the `after` tree back to their exact `before` relative paths, and cleaning up newly empty folders!
pub fn rollback_sandbox_run(run_id: &str) -> Result<String> {
    let manifest_path = home_dir()?
        .join("sandbox/runs")
        .join(format!("{run_id}.json"));
    if !manifest_path.exists() {
        bail!("Sandbox run `{run_id}` not found");
    }
    let mut manifest: SandboxRunManifest =
        serde_json::from_str(&fs::read_to_string(&manifest_path)?)?;
    if manifest.rolled_back {
        return Ok(format!("Sandbox run `{run_id}` was already rolled back."));
    }

    let root = PathBuf::from(&manifest.target_dir);
    if !root.is_dir() {
        bail!("Target directory `{}` no longer exists", root.display());
    }

    let after = snapshot_directory(&root, 10_000)?;
    let mut after_by_inode: HashMap<u64, PathBuf> = HashMap::new();
    for f in &after {
        if f.inode != 0 {
            after_by_inode.insert(f.inode, root.join(&f.rel_path));
        }
    }

    let before_inodes: std::collections::HashSet<u64> =
        manifest.before.iter().filter(|f| f.inode != 0).map(|f| f.inode).collect();

    let mut moved_back = 0usize;
    for orig in &manifest.before {
        if orig.inode == 0 {
            continue;
        }
        let orig_abs = root.join(&orig.rel_path);
        if let Some(cur_abs) = after_by_inode.get(&orig.inode) {
            if cur_abs != &orig_abs && cur_abs.exists() && !orig_abs.exists() {
                if let Some(parent) = orig_abs.parent() {
                    let _ = fs::create_dir_all(parent);
                }
                if fs::rename(cur_abs, &orig_abs).is_ok() {
                    moved_back += 1;
                }
            }
        }
    }

    // Move any newly generated files (not present before the script ran) safely to macOS Bin
    let mut trashed_new = 0usize;
    for f in &after {
        if f.inode != 0 && !before_inodes.contains(&f.inode) {
            let p = root.join(&f.rel_path);
            if p.exists() && move_single_to_macos_trash(&p).is_ok() {
                trashed_new += 1;
            }
        }
    }

    remove_empty_subdirs(&root);

    manifest.rolled_back = true;
    fs::write(&manifest_path, serde_json::to_string_pretty(&manifest)?)?;

    Ok(format!(
        "Rolled back sandbox run `{run_id}` in `{}`: restored {moved_back} moved/renamed file(s) to original paths, moved {trashed_new} newly created file(s) to macOS Bin.",
        root.display()
    ))
}

fn remove_empty_subdirs(root: &Path) {
    let Ok(entries) = fs::read_dir(root) else {
        return;
    };
    for e in entries.flatten() {
        let p = e.path();
        if p.is_dir() {
            remove_empty_subdirs(&p);
            let is_empty = fs::read_dir(&p)
                .map(|rd| {
                    rd.flatten()
                        .all(|x| x.file_name().to_string_lossy() == ".DS_Store")
                })
                .unwrap_or(false);
            if is_empty {
                let _ = fs::remove_file(p.join(".DS_Store"));
                let _ = fs::remove_dir(&p);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn blocks_permanent_deletions_and_allows_safe_commands() {
        assert!(check_shell_command_safety("rm -rf ~/Downloads/old").is_err());
        assert!(check_shell_command_safety("ls -la && unlink foo.txt").is_err());
        assert!(check_shell_command_safety("find . -name '*.tmp' -delete").is_err());
        assert!(check_shell_command_safety("python3 -c 'import os; os.remove(\"a\")'").is_err());
        assert!(check_shell_command_safety("sudo chmod 777 /etc").is_err());
        assert!(check_shell_command_safety("git reset --hard HEAD~1").is_err());

        assert!(check_shell_command_safety("tell application \"Finder\" to empty trash").is_err());
        assert!(check_shell_command_safety("do shell script \"rm -rf ~/x\"").is_err());

        assert!(check_shell_command_safety("ls -la ~/Downloads").is_ok());
        assert!(check_shell_command_safety("git status && cargo test").is_ok());
        assert!(check_shell_command_safety("rm -f /tmp/freewill-scratch.txt").is_ok());

        assert!(check_script_source_safety("import shutil\nshutil.rmtree(target)").is_err());
        assert!(check_script_source_safety("import os\nos.rename('a.txt', 'b.txt')").is_ok());
    }
}
