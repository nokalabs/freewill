use crate::config::home_dir;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Duration, Local, NaiveDate, Utc};
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

pub const RECENT_WINDOW_DAYS: i64 = 7;
const MAX_ENTRY_CONTENT_CHARS: usize = 1200;

fn default_recent_tier() -> String {
    "recent".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MemoryEntry {
    pub id: String,
    pub date: String, // YYYY-MM-DD
    pub title: String,
    pub content: String,
    #[serde(default)]
    pub tags: Vec<String>,
    /// `"core"` (always-active pinned facts) or `"recent"` (rolling 7-day active diary).
    #[serde(default = "default_recent_tier")]
    pub tier: String,
    /// Number of times this entry has been reinforced/merged across sessions (auto-pins to Core at >= 2).
    #[serde(default)]
    pub merge_count: u32,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ArchiveSummary {
    pub filename: String,
    pub path: String,
    pub headline: String,
    pub topic: String,
    pub period: String,
    pub entry_count: usize,
    pub size_bytes: u64,
    pub updated_at: String,
}

#[derive(Debug, Clone, Serialize)]
pub struct MemoryTiersView {
    pub core: Vec<MemoryEntry>,
    pub recent: Vec<MemoryEntry>,
    pub archives: Vec<ArchiveSummary>,
}

#[derive(Debug, Clone, Serialize)]
pub struct HousekeepingReport {
    pub merged_count: usize,
    pub archived_count: usize,
    pub archive_files_touched: usize,
    pub remaining_core: usize,
    pub remaining_recent: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AddOutcome {
    Created,
    MergedIntoExisting,
    DuplicateSkipped,
}

#[derive(Debug, Clone)]
pub struct TieredSearchHit {
    pub tier: String, // "recent" | "core" | "archive"
    pub id: String,
    pub title: String,
    pub date: String,
    pub score: usize,
    pub snippet: String,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
struct DiaryStore {
    entries: Vec<MemoryEntry>,
}

fn diary_path() -> Result<PathBuf> {
    Ok(home_dir()?.join("memory_entries.json"))
}

pub fn archive_dir() -> Result<PathBuf> {
    let dir = home_dir()?.join("memory_archive");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn normalize_tier(raw: Option<&str>) -> String {
    match raw.map(str::trim).map(str::to_ascii_lowercase).as_deref() {
        Some("core") | Some("pinned") => "core".to_string(),
        _ => "recent".to_string(),
    }
}

fn clamp_content(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.chars().count() <= MAX_ENTRY_CONTENT_CHARS {
        trimmed.to_string()
    } else {
        let mut out: String = trimmed.chars().take(MAX_ENTRY_CONTENT_CHARS).collect();
        out.push('…');
        out
    }
}

fn normalize_tags(tags: Vec<String>) -> Vec<String> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for t in tags {
        let clean: String = t
            .trim()
            .to_lowercase()
            .chars()
            .filter(|c| c.is_alphanumeric() || *c == '-' || *c == '_' || *c == ' ')
            .collect();
        if !clean.is_empty() && seen.insert(clean.clone()) {
            out.push(clean);
        }
    }
    out
}

fn token_set(s: &str) -> HashSet<String> {
    s.to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 3)
        .map(String::from)
        .collect()
}

fn jaccard_similarity(a: &HashSet<String>, b: &HashSet<String>) -> f64 {
    if a.is_empty() || b.is_empty() {
        return 0.0;
    }
    let inter = a.intersection(b).count() as f64;
    let union = a.union(b).count() as f64;
    if union == 0.0 {
        0.0
    } else {
        inter / union
    }
}

fn entry_is_core(e: &MemoryEntry) -> bool {
    e.tier.eq_ignore_ascii_case("core")
}

fn is_evergreen_tag(tags: &[String]) -> bool {
    tags.iter().any(|t| {
        matches!(
            t.as_str(),
            "profile" | "core" | "pinned" | "preference" | "preferences" | "identity" | "standing-rule"
        )
    })
}

fn infer_legacy_tier(e: &mut MemoryEntry) -> bool {
    if e.tier == "core" {
        return false;
    }
    let is_profile = is_evergreen_tag(&e.tags) || e.title.eq_ignore_ascii_case("About You");
    if is_profile {
        e.tier = "core".to_string();
        return true;
    }
    if e.tier.trim().is_empty() {
        e.tier = "recent".to_string();
        return true;
    }
    false
}

fn load_store() -> Result<DiaryStore> {
    let path = diary_path()?;
    if !path.exists() {
        let seeded = seed_initial_diary()?;
        save_store(&seeded)?;
        return Ok(seeded);
    }
    let raw = fs::read_to_string(path)?;
    let mut store: DiaryStore = serde_json::from_str(&raw).unwrap_or_default();
    let mut migrated = false;
    for e in &mut store.entries {
        if infer_legacy_tier(e) {
            migrated = true;
        }
    }
    if migrated {
        let _ = save_store(&store);
    }
    Ok(store)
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
/// so existing notes become clean, dated, editable diary entries.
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
                content: clamp_content(trimmed),
                tags: vec!["profile".to_string()],
                tier: "core".to_string(),
                merge_count: 0,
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
                    content: clamp_content(trimmed),
                    tags: vec!["planner".to_string(), stem],
                    tier: "recent".to_string(),
                    merge_count: 0,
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

pub fn list_tiers() -> Result<MemoryTiersView> {
    let entries = list_entries()?;
    let mut core = Vec::new();
    let mut recent = Vec::new();
    for e in entries {
        if entry_is_core(&e) {
            core.push(e);
        } else {
            recent.push(e);
        }
    }
    let archives = list_archives().unwrap_or_default();
    Ok(MemoryTiersView {
        core,
        recent,
        archives,
    })
}

pub fn get_entry(id: &str) -> Result<Option<MemoryEntry>> {
    let store = load_store()?;
    Ok(store.entries.into_iter().find(|e| e.id == id))
}

/// Smartly merges new text lines into existing content without repeating identical facts.
/// Returns `Some(merged)` if new information was added, or `None` if everything was already present.
fn merge_unique_content(existing: &str, incoming: &str) -> Option<String> {
    let exist_lower = existing.to_lowercase();
    let new_lines: Vec<&str> = incoming
        .lines()
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .filter(|l| {
            let norm = l.trim_start_matches(|c: char| c == '-' || c == '*' || c == ' ').to_lowercase();
            norm.len() >= 3 && !exist_lower.contains(&norm)
        })
        .collect();
    if new_lines.is_empty() {
        return None;
    }
    let mut combined = existing.trim().to_string();
    combined.push('\n');
    for line in new_lines {
        if line.starts_with('-') || line.starts_with('*') {
            combined.push_str(line);
        } else {
            combined.push_str("- ");
            combined.push_str(line);
        }
        combined.push('\n');
    }
    Some(clamp_content(&combined))
}

/// Finds an existing active entry that covers the same topic/fact (exact title match or high token overlap).
fn find_duplicate_index(
    entries: &[MemoryEntry],
    title: &str,
    content: &str,
    tags: &[String],
    target_tier: &str,
) -> Option<usize> {
    let t_norm = title.trim().to_lowercase();
    let incoming_tokens = token_set(&format!("{title} {} {content}", tags.join(" ")));
    let incoming_title_tokens = token_set(title);

    let mut best: Option<(usize, f64)> = None;
    for (i, e) in entries.iter().enumerate() {
        // Exact title match (especially within the same tier) always merges cleanly.
        if e.title.trim().to_lowercase() == t_norm && !t_norm.is_empty() {
            return Some(i);
        }
        let e_tokens = token_set(&format!("{} {} {}", e.title, e.tags.join(" "), e.content));
        let sim = jaccard_similarity(&incoming_tokens, &e_tokens);
        let title_sim = jaccard_similarity(&incoming_title_tokens, &token_set(&e.title));
        let same_tier_bonus = if e.tier == target_tier { 0.05 } else { 0.0 };
        let combined = sim.max(title_sim * 0.9) + same_tier_bonus;
        if combined >= 0.52 && best.map(|(_, s)| combined > s).unwrap_or(true) {
            best = Some((i, combined));
        }
    }
    best.map(|(idx, _)| idx)
}

/// Adds a memory entry with smart deduplication & merging so repeated facts never bloat memory.
pub fn add_entry_smart(
    date: Option<&str>,
    title: &str,
    content: &str,
    tags: Vec<String>,
    tier: Option<&str>,
) -> Result<(MemoryEntry, AddOutcome)> {
    let mut store = load_store()?;
    let now = Utc::now();
    let date_str = date
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from)
        .unwrap_or_else(|| Local::now().format("%Y-%m-%d").to_string());
    let clean_title = title.trim().to_string();
    let clean_content = clamp_content(content);
    let clean_tags = normalize_tags(tags);
    let target_tier = if tier.is_none() && is_evergreen_tag(&clean_tags) {
        "core".to_string()
    } else {
        normalize_tier(tier)
    };
    let current_core_count = store.entries.iter().filter(|e| entry_is_core(e)).count();

    if let Some(idx) = find_duplicate_index(
        &store.entries,
        &clean_title,
        &clean_content,
        &clean_tags,
        &target_tier,
    ) {
        let existing = &mut store.entries[idx];
        let mut changed = false;
        existing.merge_count = existing.merge_count.saturating_add(1);
        if (target_tier == "core"
            || is_evergreen_tag(&clean_tags)
            || (existing.merge_count >= 2 && current_core_count < 12))
            && existing.tier != "core"
        {
            existing.tier = "core".to_string();
            changed = true;
        }
        for tg in clean_tags {
            if !existing.tags.contains(&tg) {
                existing.tags.push(tg);
                changed = true;
            }
        }
        if let Some(merged) = merge_unique_content(&existing.content, &clean_content) {
            existing.content = merged;
            existing.date = date_str;
            existing.updated_at = now;
            let cloned = existing.clone();
            save_store(&store)?;
            return Ok((cloned, AddOutcome::MergedIntoExisting));
        } else if changed {
            existing.updated_at = now;
            let cloned = existing.clone();
            save_store(&store)?;
            return Ok((cloned, AddOutcome::MergedIntoExisting));
        } else {
            let cloned = existing.clone();
            save_store(&store)?;
            return Ok((cloned, AddOutcome::DuplicateSkipped));
        }
    }

    let id = format!("mem-{}", now.timestamp_millis());
    let entry = MemoryEntry {
        id,
        date: date_str,
        title: clean_title,
        content: clean_content,
        tags: clean_tags,
        tier: target_tier,
        merge_count: 0,
        created_at: now,
        updated_at: now,
    };
    store.entries.push(entry.clone());
    save_store(&store)?;
    Ok((entry, AddOutcome::Created))
}

pub fn add_entry(
    date: Option<&str>,
    title: &str,
    content: &str,
    tags: Vec<String>,
) -> Result<MemoryEntry> {
    let (entry, _) = add_entry_smart(date, title, content, tags, Some("recent"))?;
    Ok(entry)
}

pub fn edit_entry(
    id: &str,
    date: Option<&str>,
    title: Option<&str>,
    content: Option<&str>,
    tags: Option<Vec<String>>,
    tier: Option<&str>,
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
        entry.content = clamp_content(c);
    }
    if let Some(tg) = tags {
        entry.tags = normalize_tags(tg);
    }
    if let Some(tr) = tier {
        entry.tier = normalize_tier(Some(tr));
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

fn sanitize_slug(s: &str) -> String {
    let slug: String = s
        .to_lowercase()
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    let collapsed = slug
        .split('-')
        .filter(|p| !p.is_empty())
        .collect::<Vec<_>>()
        .join("-");
    if collapsed.is_empty() {
        "general".to_string()
    } else {
        collapsed.chars().take(28).collect()
    }
}

fn classify_topic(entry: &MemoryEntry) -> String {
    if let Some(first_tag) = entry.tags.first() {
        return sanitize_slug(first_tag);
    }
    let hay = format!("{} {}", entry.title, entry.content).to_lowercase();
    for (topic, keywords) in [
        ("work", &["project", "roadmap", "release", "client", "deploy", "github", "repo"][..]),
        ("personal", &["family", "health", "trip", "birthday", "home", "reminder"][..]),
        ("preferences", &["prefer", "always", "never", "default", "style", "voice"][..]),
        ("finance", &["invoice", "budget", "payment", "price", "sponsor", "billing"][..]),
    ] {
        if keywords.iter().any(|k| hay.contains(k)) {
            return topic.to_string();
        }
    }
    "general".to_string()
}

fn archive_period(date_str: &str) -> String {
    if date_str.len() >= 7 {
        date_str[..7].to_string()
    } else {
        Local::now().format("%Y-%m").to_string()
    }
}

fn title_case_slug(slug: &str) -> String {
    slug.split('-')
        .filter(|w| !w.is_empty())
        .map(|w| {
            let mut chs = w.chars();
            match chs.next() {
                Some(first) => format!("{}{}", first.to_uppercase(), chs.as_str()),
                None => String::new(),
            }
        })
        .collect::<Vec<_>>()
        .join(" ")
}

/// Appends/merges an entry into its topic-grouped Cold Archive `.md` file with a crisp summary headline,
/// deduplicating if the same title/snippet was already archived into that file.
fn append_to_cold_archive(entry: &MemoryEntry) -> Result<String> {
    let dir = archive_dir()?;
    let topic = classify_topic(entry);
    let period = archive_period(&entry.date);
    let filename = format!("{period}-{topic}.md");
    let path = dir.join(&filename);

    let existing = fs::read_to_string(&path).unwrap_or_default();
    let section_header = format!("## {} — {}", entry.date, entry.title);

    // Deduplicate against already-archived sections in this cold file
    let existing_lower = existing.to_lowercase();
    let first_meaningful = entry
        .content
        .lines()
        .map(str::trim)
        .find(|l| l.len() >= 12)
        .unwrap_or(entry.content.trim())
        .to_lowercase();
    if existing_lower.contains(&section_header.to_lowercase())
        && (first_meaningful.is_empty() || existing_lower.contains(&first_meaningful))
    {
        return Ok(filename);
    }

    let mut body_sections: Vec<String> = Vec::new();
    let mut titles: Vec<String> = Vec::new();
    if !existing.is_empty() {
        // Preserve existing `## ...` sections
        let mut current = String::new();
        let mut in_sections = false;
        for line in existing.lines() {
            if line.starts_with("## ") {
                if in_sections && !current.trim().is_empty() {
                    body_sections.push(current.trim().to_string());
                }
                in_sections = true;
                current = format!("{line}\n");
                let t = line
                    .trim_start_matches("## ")
                    .split(" — ")
                    .nth(1)
                    .unwrap_or(line.trim_start_matches("## "))
                    .trim();
                if !t.is_empty() {
                    titles.push(t.to_string());
                }
            } else if in_sections {
                current.push_str(line);
                current.push('\n');
            }
        }
        if in_sections && !current.trim().is_empty() {
            body_sections.push(current.trim().to_string());
        }
    }

    let mut new_sec = format!("{section_header}\n");
    if !entry.tags.is_empty() {
        new_sec.push_str(&format!("*Tags: {}*\n", entry.tags.join(", ")));
    }
    new_sec.push('\n');
    new_sec.push_str(entry.content.trim());
    body_sections.push(new_sec);
    if !titles.iter().any(|t| t.eq_ignore_ascii_case(&entry.title)) {
        titles.push(entry.title.clone());
    }

    let topic_pretty = title_case_slug(&topic);
    let headline_topics: Vec<String> = titles.iter().take(4).cloned().collect();
    let more_suffix = if titles.len() > 4 {
        format!(" (+{} more)", titles.len() - 4)
    } else {
        String::new()
    };
    let headline = format!(
        "{topic_pretty} ({period}): {}{more_suffix}",
        headline_topics.join(", ")
    );

    let now_iso = Utc::now().to_rfc3339();
    let mut full = format!(
        "# {headline}\n\
         <!-- freewill-archive topic={topic} period={period} entries={} updated={now_iso} -->\n\n\
         > Archived {} memory entries for **{topic_pretty}** ({period}).\n\n",
        body_sections.len(),
        body_sections.len()
    );
    full.push_str(&body_sections.join("\n\n---\n\n"));
    full.push('\n');

    fs::write(&path, full)?;
    Ok(filename)
}

/// Immediately moves a single active entry (Recent or Core) into Cold Archive storage.
pub fn archive_entry(id: &str) -> Result<Option<String>> {
    let mut store = load_store()?;
    let Some(pos) = store.entries.iter().position(|e| e.id == id) else {
        return Ok(None);
    };
    let entry = store.entries.remove(pos);
    let filename = append_to_cold_archive(&entry)?;
    save_store(&store)?;
    Ok(Some(filename))
}

/// Automatic memory housekeeping (called by Pulse & on-demand from Memory UI):
/// 1. Deduplicates/merges overlapping entries within Core and Recent.
/// 2. Moves Recent entries older than 7 days into topic-grouped Cold Archive `.md` files
///    with crisp summary headlines (never touching pinned Core entries).
pub fn run_housekeeping() -> Result<HousekeepingReport> {
    let mut store = load_store()?;
    let cutoff = (Local::now().date_naive() - Duration::days(RECENT_WINDOW_DAYS))
        .format("%Y-%m-%d")
        .to_string();

    // Sort newest first so merges keep fresh dates/titles
    store
        .entries
        .sort_by(|a, b| b.date.cmp(&a.date).then_with(|| b.updated_at.cmp(&a.updated_at)));

    let mut deduped: Vec<MemoryEntry> = Vec::with_capacity(store.entries.len());
    let mut merged_count = 0usize;

    for e in store.entries {
        if let Some(idx) = find_duplicate_index(&deduped, &e.title, &e.content, &e.tags, &e.tier) {
            let target = &mut deduped[idx];
            if e.tier == "core" {
                target.tier = "core".to_string();
            }
            for tg in e.tags {
                if !target.tags.contains(&tg) {
                    target.tags.push(tg);
                }
            }
            if let Some(merged) = merge_unique_content(&target.content, &e.content) {
                target.content = merged;
            }
            merged_count += 1;
        } else {
            deduped.push(e);
        }
    }

    let mut kept: Vec<MemoryEntry> = Vec::new();
    let mut archived_count = 0usize;
    let mut touched: HashSet<String> = HashSet::new();

    for e in deduped {
        let is_old_recent = !entry_is_core(&e)
            && NaiveDate::parse_from_str(&e.date, "%Y-%m-%d")
                .map(|d| d.format("%Y-%m-%d").to_string() < cutoff)
                .unwrap_or(false);
        if is_old_recent {
            if let Ok(fname) = append_to_cold_archive(&e) {
                touched.insert(fname);
                archived_count += 1;
                continue;
            }
        }
        kept.push(e);
    }

    let remaining_core = kept.iter().filter(|e| entry_is_core(e)).count();
    let remaining_recent = kept.len() - remaining_core;
    store.entries = kept;
    save_store(&store)?;

    Ok(HousekeepingReport {
        merged_count,
        archived_count,
        archive_files_touched: touched.len(),
        remaining_core,
        remaining_recent,
    })
}

fn safe_archive_path(filename: &str) -> Result<PathBuf> {
    let clean = filename.trim();
    if clean.is_empty()
        || clean.contains('/')
        || clean.contains('\\')
        || clean.contains("..")
        || !clean.ends_with(".md")
    {
        bail!("Invalid archive filename");
    }
    Ok(archive_dir()?.join(clean))
}

fn parse_archive_meta(path: &Path) -> Option<ArchiveSummary> {
    let filename = path.file_name()?.to_string_lossy().to_string();
    let meta = fs::metadata(path).ok()?;
    let raw = fs::read_to_string(path).ok()?;
    let headline = raw
        .lines()
        .find(|l| l.starts_with("# "))
        .map(|l| l.trim_start_matches("# ").trim().to_string())
        .unwrap_or_else(|| filename.trim_end_matches(".md").to_string());

    let mut topic = "general".to_string();
    let mut period = String::new();
    let mut updated_at = String::new();
    let mut entry_count = raw.lines().filter(|l| l.starts_with("## ")).count();

    if let Some(comment) = raw.lines().find(|l| l.starts_with("<!-- freewill-archive")) {
        for part in comment.split_whitespace() {
            if let Some(v) = part.strip_prefix("topic=") {
                topic = v.to_string();
            } else if let Some(v) = part.strip_prefix("period=") {
                period = v.to_string();
            } else if let Some(v) = part.strip_prefix("entries=") {
                if let Ok(n) = v.parse::<usize>() {
                    entry_count = n;
                }
            } else if let Some(v) = part.strip_prefix("updated=") {
                updated_at = v.trim_end_matches("-->").to_string();
            }
        }
    }
    if period.is_empty() && filename.len() >= 7 {
        period = filename[..7].to_string();
    }

    Some(ArchiveSummary {
        filename,
        path: path.to_string_lossy().to_string(),
        headline,
        topic,
        period,
        entry_count: entry_count.max(1),
        size_bytes: meta.len(),
        updated_at,
    })
}

pub fn list_archives() -> Result<Vec<ArchiveSummary>> {
    let dir = archive_dir()?;
    let mut out = Vec::new();
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let p = e.path();
            if p.extension().and_then(|s| s.to_str()) == Some("md") {
                if let Some(summary) = parse_archive_meta(&p) {
                    out.push(summary);
                }
            }
        }
    }
    out.sort_by(|a, b| b.period.cmp(&a.period).then_with(|| a.filename.cmp(&b.filename)));
    Ok(out)
}

pub fn read_archive(filename: &str) -> Result<String> {
    let path = safe_archive_path(filename)?;
    fs::read_to_string(&path).with_context(|| format!("Reading archive {}", path.display()))
}

pub fn delete_archive(filename: &str) -> Result<bool> {
    let path = safe_archive_path(filename)?;
    if !path.exists() {
        return Ok(false);
    }
    fs::remove_file(&path)?;
    Ok(true)
}

/// Opens a Cold Archive `.md` file natively in macOS Quick Look Preview (`qlmanage -p`).
pub fn open_archive_in_preview(filename: &str) -> Result<String> {
    let path = safe_archive_path(filename)?;
    if !path.exists() {
        bail!("Archive file not found: {filename}");
    }
    std::process::Command::new("/usr/bin/qlmanage")
        .args(["-p", &path.to_string_lossy()])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .with_context(|| format!("Failed opening macOS Preview for {}", path.display()))?;
    Ok(path.to_string_lossy().to_string())
}

/// Tier-aware search across Freewill memory strictly prioritised as:
/// 1. Recent (last 7 days) — fastest recovery of current context (+6 boost)
/// 2. Core (pinned evergreen facts) — lasting profile/preferences (+4 boost)
/// 3. Cold Archive (`memory_archive/*.md`) — historical rolled-up files (+1 boost)
pub fn search_tiered(query: &str, max_hits: usize) -> Vec<TieredSearchHit> {
    let terms: Vec<String> = query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 2)
        .map(String::from)
        .collect();
    if terms.is_empty() {
        return Vec::new();
    }

    let score_fn = |hay: &str| -> usize {
        let mut s = 0usize;
        for t in &terms {
            if hay.contains(t.as_str()) {
                s += 2;
            }
        }
        s
    };

    let mut hits: Vec<TieredSearchHit> = Vec::new();

    if let Ok(entries) = list_entries() {
        // 1. Recent first
        for e in entries.iter().filter(|e| !entry_is_core(e)) {
            let hay = format!("{} {} {} {}", e.date, e.title, e.tags.join(" "), e.content).to_lowercase();
            let base = score_fn(&hay);
            if base > 0 {
                hits.push(TieredSearchHit {
                    tier: "recent".to_string(),
                    id: e.id.clone(),
                    title: e.title.clone(),
                    date: e.date.clone(),
                    score: base + 6,
                    snippet: e.content.chars().take(220).collect::<String>().replace('\n', " "),
                });
            }
        }
        // 2. Core second
        for e in entries.iter().filter(|e| entry_is_core(e)) {
            let hay = format!("{} {} {} {}", e.date, e.title, e.tags.join(" "), e.content).to_lowercase();
            let base = score_fn(&hay);
            if base > 0 {
                hits.push(TieredSearchHit {
                    tier: "core".to_string(),
                    id: e.id.clone(),
                    title: e.title.clone(),
                    date: e.date.clone(),
                    score: base + 4,
                    snippet: e.content.chars().take(220).collect::<String>().replace('\n', " "),
                });
            }
        }
    }

    // 3. Cold Archives last
    if let Ok(archives) = list_archives() {
        let mut seen_files: HashMap<String, bool> = HashMap::new();
        for arch in archives {
            if seen_files.insert(arch.filename.clone(), true).is_some() {
                continue;
            }
            if let Ok(raw) = read_archive(&arch.filename) {
                let hay = format!("{} {} {}", arch.headline, arch.topic, raw).to_lowercase();
                let base = score_fn(&hay);
                if base > 0 {
                    // Find best matching line snippet inside the archive
                    let snippet = raw
                        .lines()
                        .find(|line| {
                            let ll = line.to_lowercase();
                            terms.iter().any(|t| ll.contains(t.as_str()))
                        })
                        .unwrap_or(&arch.headline)
                        .chars()
                        .take(220)
                        .collect::<String>();
                    hits.push(TieredSearchHit {
                        tier: "archive".to_string(),
                        id: arch.filename,
                        title: arch.headline,
                        date: arch.period,
                        score: base + 1,
                        snippet,
                    });
                }
            }
        }
    }

    hits.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| b.date.cmp(&a.date)));
    hits.truncate(max_hits);
    hits
}

/// Compact 3-tier index injected into Monitor's system prompt so Core + Recent (7d) are always
/// immediately visible without ever flooding context, while Cold Archives stay on disk until searched.
pub fn diary_index_for_prompt(limit: usize) -> String {
    let view = match list_tiers() {
        Ok(v) => v,
        Err(_) => return "No memory entries yet.".to_string(),
    };
    if view.core.is_empty() && view.recent.is_empty() && view.archives.is_empty() {
        return "No memory entries yet.".to_string();
    }

    let fmt_line = |e: &MemoryEntry| -> String {
        let preview: String = e
            .content
            .lines()
            .map(str::trim)
            .find(|l| !l.is_empty() && !l.starts_with('#'))
            .unwrap_or("")
            .chars()
            .take(68)
            .collect();
        format!("- `{}` ({}) {}: {}", e.id, e.date, e.title, preview)
    };

    let mut sections: Vec<String> = Vec::new();

    if !view.core.is_empty() {
        let core_cap = 8usize;
        let mut lines = vec!["### Core Memory (always active)".to_string()];
        for e in view.core.iter().take(core_cap) {
            lines.push(fmt_line(e));
        }
        if view.core.len() > core_cap {
            lines.push(format!("- …plus {} more Core entries.", view.core.len() - core_cap));
        }
        sections.push(lines.join("\n"));
    }

    if !view.recent.is_empty() {
        let recent_cap = limit.clamp(6, 12);
        let mut lines = vec!["### Recent Memory (last 7 days)".to_string()];
        for e in view.recent.iter().take(recent_cap) {
            lines.push(fmt_line(e));
        }
        if view.recent.len() > recent_cap {
            lines.push(format!(
                "- …plus {} more Recent entries (use `search_knowledge` or `memory_list`).",
                view.recent.len() - recent_cap
            ));
        }
        sections.push(lines.join("\n"));
    }

    if !view.archives.is_empty() {
        let sample: Vec<String> = view
            .archives
            .iter()
            .take(3)
            .map(|a| format!("`{}` ({})", a.filename, a.entry_count))
            .collect();
        sections.push(format!(
            "### Cold Archives ({} files on disk — searched automatically by `search_knowledge`)\n- {}",
            view.archives.len(),
            sample.join(", ")
        ));
    }

    sections.join("\n\n")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn merge_unique_content_deduplicates_repeating_facts() {
        let existing = "Prefers British English in docs and replies.\nUses Safari as default browser.";
        assert!(merge_unique_content(existing, "Prefers British English in docs and replies.").is_none());
        let merged = merge_unique_content(existing, "Prefers British English in docs and replies.\nLikes Aria 4-bit voice.")
            .expect("should merge new line");
        assert!(merged.contains("Likes Aria 4-bit voice."));
        assert_eq!(merged.matches("British English").count(), 1);
    }

    #[test]
    fn safe_archive_path_rejects_traversal() {
        assert!(safe_archive_path("../secret.md").is_err());
        assert!(safe_archive_path("foo/bar.md").is_err());
        assert!(safe_archive_path("notes.txt").is_err());
        assert!(safe_archive_path("2027-01-work.md").is_ok());
    }
}
