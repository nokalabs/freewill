use crate::config::home_dir;
use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub id: String,
    pub date: String, // YYYY-MM-DD
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct DiaryStore {
    entries: Vec<MemoryEntry>,
}

fn diary_path() -> Result<PathBuf> {
    Ok(home_dir()?.join("memory_entries.json"))
}

fn load_store() -> Result<DiaryStore> {
    let path = diary_path()?;
    if !path.exists() {
        let seeded = seed_initial_diary()?;
        save_store(&seeded)?;
        return Ok(seeded);
    }
    let raw = fs::read_to_string(path)?;
    Ok(serde_json::from_str(&raw).unwrap_or_default())
}

fn save_store(store: &DiaryStore) -> Result<()> {
    let path = diary_path()?;
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, serde_json::to_string_pretty(store)?)?;
    Ok(())
}

/// Seeds the diary once from any existing private markdown notes under `~/.freewill/memory/`
/// so existing plans become clean, dated, editable diary entries.
fn seed_initial_diary() -> Result<DiaryStore> {
    let root = home_dir()?;
    let today = Local::now().format("%Y-%m-%d").to_string();
    let now = Utc::now();
    let mut entries = Vec::new();
    let mut seq = 1u64;

    if let Ok(profile) = fs::read_to_string(root.join("profile.md")) {
        let trimmed = profile.trim();
        if !trimmed.is_empty() {
            entries.push(MemoryEntry {
                id: format!("mem-{seq}"),
                date: today.clone(),
                title: "About You".to_string(),
                content: trimmed.to_string(),
                tags: vec!["profile".to_string()],
                created_at: now,
                updated_at: now,
            });
            seq += 1;
        }
    }

    let planner_dir = root.join("memory/planner");
    if planner_dir.exists() {
        if let Ok(rd) = fs::read_dir(&planner_dir) {
            let mut files: Vec<_> = rd.filter_map(|e| e.ok()).map(|e| e.path()).collect();
            files.sort();
            for p in files {
                if p.extension().and_then(|s| s.to_str()) != Some("md") {
                    continue;
                }
                let Ok(text) = fs::read_to_string(&p) else {
                    continue;
                };
                let trimmed = text.trim();
                if trimmed.is_empty() {
                    continue;
                }
                let stem = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("note")
                    .to_string();
                let title = trimmed
                    .lines()
                    .next()
                    .map(|l| l.trim_start_matches('#').trim().to_string())
                    .filter(|s| !s.is_empty())
                    .unwrap_or_else(|| stem.clone());
                entries.push(MemoryEntry {
                    id: format!("mem-{seq}"),
                    date: today.clone(),
                    title,
                    content: trimmed.to_string(),
                    tags: vec!["planner".to_string(), stem],
                    created_at: now,
                    updated_at: now,
                });
                seq += 1;
            }
        }
    }

    Ok(DiaryStore { entries })
}

pub fn list_entries() -> Result<Vec<MemoryEntry>> {
    let mut store = load_store()?;
    store
        .entries
        .sort_by(|a, b| b.date.cmp(&a.date).then_with(|| b.updated_at.cmp(&a.updated_at)));
    Ok(store.entries)
}

pub fn get_entry(id: &str) -> Result<Option<MemoryEntry>> {
    let store = load_store()?;
    Ok(store.entries.into_iter().find(|e| e.id == id))
}

pub fn add_entry(
    date: Option<&str>,
    title: &str,
    content: &str,
    tags: Vec<String>,
) -> Result<MemoryEntry> {
    let mut store = load_store()?;
    let now = Utc::now();
    let date_str = date
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| Local::now().format("%Y-%m-%d").to_string());
    let id = format!("mem-{}", now.timestamp_millis());
    let entry = MemoryEntry {
        id,
        date: date_str,
        title: title.trim().to_string(),
        content: content.trim().to_string(),
        tags: tags
            .into_iter()
            .map(|t| t.trim().to_lowercase())
            .filter(|t| !t.is_empty())
            .collect(),
        created_at: now,
        updated_at: now,
    };
    store.entries.push(entry.clone());
    save_store(&store)?;
    Ok(entry)
}

pub fn edit_entry(
    id: &str,
    date: Option<&str>,
    title: Option<&str>,
    content: Option<&str>,
    tags: Option<Vec<String>>,
) -> Result<Option<MemoryEntry>> {
    let mut store = load_store()?;
    let Some(entry) = store.entries.iter_mut().find(|e| e.id == id) else {
        return Ok(None);
    };
    if let Some(d) = date.map(str::trim).filter(|s| !s.is_empty()) {
        entry.date = d.to_string();
    }
    if let Some(t) = title.map(str::trim).filter(|s| !s.is_empty()) {
        entry.title = t.to_string();
    }
    if let Some(c) = content.map(str::trim).filter(|s| !s.is_empty()) {
        entry.content = c.to_string();
    }
    if let Some(tg) = tags {
        entry.tags = tg
            .into_iter()
            .map(|x| x.trim().to_lowercase())
            .filter(|x| !x.is_empty())
            .collect();
    }
    entry.updated_at = Utc::now();
    let updated = entry.clone();
    save_store(&store)?;
    Ok(Some(updated))
}

pub fn delete_entry(id: &str) -> Result<bool> {
    let mut store = load_store()?;
    let before = store.entries.len();
    store.entries.retain(|e| e.id != id);
    if store.entries.len() == before {
        return Ok(false);
    }
    save_store(&store)?;
    Ok(true)
}

/// Compact index of Monitor's diary entries injected into the system prompt so Monitor knows
/// what exists and can call `memory_read` / `search_knowledge` on demand without slowing local models.
pub fn diary_index_for_prompt(limit: usize) -> String {
    let entries = list_entries().unwrap_or_default();
    if entries.is_empty() {
        return "No memory entries yet.".to_string();
    }
    let shown = entries.len().min(limit);
    let mut lines: Vec<String> = entries
        .iter()
        .take(shown)
        .map(|e| {
            let preview: String = e
                .content
                .lines()
                .map(str::trim)
                .find(|l| !l.is_empty() && !l.starts_with('#'))
                .unwrap_or("")
                .chars()
                .take(72)
                .collect();
            format!("- `{}` ({}) {}: {}", e.id, e.date, e.title, preview)
        })
        .collect();
    if entries.len() > shown {
        lines.push(format!(
            "- …plus {} older entries (use `search_knowledge` or `memory_list` on demand).",
            entries.len() - shown
        ));
    }
    lines.join("\n")
}
