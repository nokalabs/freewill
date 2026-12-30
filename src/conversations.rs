use crate::config::home_dir;
use anyhow::Result;
use chrono::{DateTime, Local, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

fn default_kind() -> String {
    "chat".to_string()
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SavedTurn {
    pub role: String, // "user" | "assistant"
    pub content: String,
    pub timestamp: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Conversation {
    pub id: String,
    pub title: String,
    #[serde(default = "default_kind")]
    pub kind: String, // "chat" | "voice" | "external"
    #[serde(default)]
    pub platform: Option<String>, // e.g. Some("telegram") for external conversations
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub archived: bool,
    #[serde(default)]
    pub search_summary: Option<String>,
    #[serde(default)]
    pub summarized_turn_count: usize,
    pub turns: Vec<SavedTurn>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConversationMeta {
    pub id: String,
    pub title: String,
    pub kind: String,
    pub platform: Option<String>,
    pub updated_at: DateTime<Utc>,
    pub turn_count: usize,
    pub user_turns: usize,
    pub archived: bool,
    pub has_summary: bool,
    pub needs_summary: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct SearchHit {
    pub source: String, // "memory" | "conversation_summary" | "conversation_full"
    pub id: String,
    pub title: String,
    pub date: String,
    pub score: usize,
    pub snippet: String,
}

fn conv_dir() -> Result<PathBuf> {
    let dir = home_dir()?.join("conversations");
    fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn conv_path(id: &str) -> Result<PathBuf> {
    let safe: String = id
        .chars()
        .filter(|c| c.is_ascii_alphanumeric() || *c == '-' || *c == '_')
        .collect();
    Ok(conv_dir()?.join(format!("{safe}.json")))
}

pub fn list_conversations() -> Result<Vec<ConversationMeta>> {
    let dir = conv_dir()?;
    let mut items = Vec::new();
    for entry in fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(c) = serde_json::from_str::<Conversation>(&raw) {
                let user_turns = c.turns.iter().filter(|t| t.role == "user").count();
                let has_summary = c
                    .search_summary
                    .as_deref()
                    .map(|s| !s.trim().is_empty())
                    .unwrap_or(false);
                let needs_summary = user_turns >= 2 && c.summarized_turn_count < c.turns.len();
                items.push(ConversationMeta {
                    id: c.id,
                    title: c.title,
                    kind: c.kind,
                    platform: c.platform,
                    updated_at: c.updated_at,
                    turn_count: c.turns.len(),
                    user_turns,
                    archived: c.archived,
                    has_summary,
                    needs_summary,
                });
            }
        }
    }
    items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(items)
}

pub fn create_conversation(
    title: Option<&str>,
    kind: &str,
    greeting: Option<&str>,
) -> Result<Conversation> {
    let now = Utc::now();
    let norm_kind = if kind == "voice" { "voice" } else { "chat" };
    let prefix = if norm_kind == "voice" { "voice" } else { "chat" };
    let id = format!("{prefix}-{}", now.timestamp_millis());
    let mut turns = Vec::new();
    if let Some(g) = greeting.map(str::trim).filter(|s| !s.is_empty()) {
        turns.push(SavedTurn {
            role: "assistant".to_string(),
            content: g.to_string(),
            timestamp: now,
        });
    }
    let default_title = if norm_kind == "voice" {
        "Voice session"
    } else {
        "New conversation"
    };
    let conv = Conversation {
        id: id.clone(),
        title: title.unwrap_or(default_title).to_string(),
        kind: norm_kind.to_string(),
        platform: None,
        created_at: now,
        updated_at: now,
        archived: false,
        search_summary: None,
        summarized_turn_count: 0,
        turns,
    };
    save_conversation(&conv)?;
    Ok(conv)
}

pub fn load_conversation(id: &str) -> Result<Conversation> {
    let path = conv_path(id)?;
    if !path.exists() {
        let now = Utc::now();
        let kind = if id.starts_with("voice-") {
            "voice"
        } else if id.starts_with("ext-") {
            "external"
        } else {
            "chat"
        };
        let platform = if id.starts_with("ext-") {
            id.split('-').nth(1).map(String::from)
        } else {
            None
        };
        let conv = Conversation {
            id: id.to_string(),
            title: if kind == "voice" {
                "Voice session".to_string()
            } else {
                "New conversation".to_string()
            },
            kind: kind.to_string(),
            platform,
            created_at: now,
            updated_at: now,
            archived: false,
            search_summary: None,
            summarized_turn_count: 0,
            turns: Vec::new(),
        };
        save_conversation(&conv)?;
        return Ok(conv);
    }
    let raw = fs::read_to_string(path)?;
    Ok(serde_json::from_str(&raw)?)
}

pub fn save_conversation(conv: &Conversation) -> Result<()> {
    let path = conv_path(&conv.id)?;
    fs::write(path, serde_json::to_string_pretty(conv)?)?;
    Ok(())
}

/// Returns today's day-based External Conversation for an integration (e.g. `telegram`, `whatsapp`).
pub fn get_or_create_daily_external(platform: &str) -> Result<Conversation> {
    let plat = platform.trim().to_lowercase();
    let local_now = Local::now();
    let date_slug = local_now.format("%Y-%m-%d").to_string();
    let id = format!("ext-{plat}-{date_slug}");
    let path = conv_path(&id)?;
    if path.exists() {
        let mut conv = load_conversation(&id)?;
        if conv.kind != "external" || conv.platform.is_none() {
            conv.kind = "external".to_string();
            conv.platform = Some(plat);
            let _ = save_conversation(&conv);
        }
        return Ok(conv);
    }
    let now = Utc::now();
    let conv = Conversation {
        id,
        title: local_now.format("%b %-d, %Y").to_string(),
        kind: "external".to_string(),
        platform: Some(plat),
        created_at: now,
        updated_at: now,
        archived: false,
        search_summary: None,
        summarized_turn_count: 0,
        turns: Vec::new(),
    };
    save_conversation(&conv)?;
    Ok(conv)
}

pub fn append_turn(id: &str, role: &str, content: &str) -> Result<Conversation> {
    let mut conv = load_conversation(id)?;
    conv.turns.push(SavedTurn {
        role: role.to_string(),
        content: content.to_string(),
        timestamp: Utc::now(),
    });
    conv.updated_at = Utc::now();
    save_conversation(&conv)?;
    Ok(conv)
}

pub fn append_exchange(id: &str, user_msg: &str, assistant_msg: &str) -> Result<Conversation> {
    let mut conv = load_conversation(id)?;
    let now = Utc::now();
    conv.turns.push(SavedTurn {
        role: "user".to_string(),
        content: user_msg.to_string(),
        timestamp: now,
    });
    conv.turns.push(SavedTurn {
        role: "assistant".to_string(),
        content: assistant_msg.to_string(),
        timestamp: Utc::now(),
    });
    conv.updated_at = Utc::now();
    save_conversation(&conv)?;
    Ok(conv)
}

pub fn rename_conversation(id: &str, title: &str) -> Result<Option<Conversation>> {
    let path = conv_path(id)?;
    if !path.exists() {
        return Ok(None);
    }
    let clean = title.trim();
    if clean.is_empty() {
        return Ok(None);
    }
    let mut conv = load_conversation(id)?;
    conv.title = clean.chars().take(64).collect();
    conv.updated_at = Utc::now();
    save_conversation(&conv)?;
    Ok(Some(conv))
}

pub fn set_kind(id: &str, kind: &str) -> Result<bool> {
    let path = conv_path(id)?;
    if !path.exists() {
        return Ok(false);
    }
    let mut conv = load_conversation(id)?;
    conv.kind = if kind == "voice" {
        "voice".to_string()
    } else {
        "chat".to_string()
    };
    save_conversation(&conv)?;
    Ok(true)
}

pub fn set_archived(id: &str, archived: bool) -> Result<bool> {
    let path = conv_path(id)?;
    if !path.exists() {
        return Ok(false);
    }
    let mut conv = load_conversation(id)?;
    conv.archived = archived;
    save_conversation(&conv)?;
    Ok(true)
}

pub fn set_search_summary(id: &str, summary: &str) -> Result<bool> {
    let path = conv_path(id)?;
    if !path.exists() {
        return Ok(false);
    }
    let mut conv = load_conversation(id)?;
    conv.search_summary = Some(summary.trim().to_string());
    conv.summarized_turn_count = conv.turns.len();
    save_conversation(&conv)?;
    Ok(true)
}

pub fn delete_conversation(id: &str) -> Result<bool> {
    let path = conv_path(id)?;
    if path.exists() {
        fs::remove_file(path)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

/// Fast two-tier ranked keyword search across all conversation search summaries first,
/// automatically falling back to full conversation transcripts when summaries yield < 2 hits
/// (or when `deep` is true).
pub fn search_conversations(query: &str, deep: bool, limit: usize) -> Result<Vec<SearchHit>> {
    let terms: Vec<String> = query
        .to_lowercase()
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.len() >= 2)
        .map(String::from)
        .collect();
    if terms.is_empty() {
        return Ok(Vec::new());
    }

    let dir = conv_dir()?;
    let mut convs = Vec::new();
    for entry in fs::read_dir(dir)? {
        let Ok(entry) = entry else { continue };
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) != Some("json") {
            continue;
        }
        if let Ok(raw) = fs::read_to_string(&path) {
            if let Ok(c) = serde_json::from_str::<Conversation>(&raw) {
                convs.push(c);
            }
        }
    }

    // Tier 1: Search titles + precomputed search summaries (ultra-fast, compact)
    let mut hits = Vec::new();
    for c in &convs {
        let summary_text = c.search_summary.as_deref().unwrap_or("");
        let hay = format!("{} {}", c.title, summary_text).to_lowercase();
        let score = score_terms(&hay, &terms);
        if score > 0 {
            let snippet = if summary_text.is_empty() {
                format!("Title match ({} turns, unsummarized)", c.turns.len())
            } else {
                summary_text.chars().take(260).collect()
            };
            hits.push(SearchHit {
                source: "conversation_summary".to_string(),
                id: c.id.clone(),
                title: c.title.clone(),
                date: c.updated_at.format("%Y-%m-%d").to_string(),
                score,
                snippet,
            });
        }
    }

    // Tier 2 fallback: Scan full conversation transcripts if Tier 1 had < 2 hits or `deep` requested
    if deep || hits.len() < 2 {
        let existing_ids: std::collections::HashSet<String> =
            hits.iter().map(|h| h.id.clone()).collect();
        for c in &convs {
            if !deep && existing_ids.contains(&c.id) {
                continue;
            }
            let mut best_score = 0usize;
            let mut best_excerpt = String::new();
            let mut total_score = 0usize;
            for t in &c.turns {
                let lower = t.content.to_lowercase();
                let s = score_terms(&lower, &terms);
                if s > 0 {
                    total_score += s;
                    if s > best_score {
                        best_score = s;
                        let snippet: String = t.content.chars().take(240).collect();
                        best_excerpt = format!("[{}]: {}", t.role, snippet.replace('\n', " "));
                    }
                }
            }
            if total_score > 0 {
                hits.push(SearchHit {
                    source: "conversation_full".to_string(),
                    id: c.id.clone(),
                    title: c.title.clone(),
                    date: c.updated_at.format("%Y-%m-%d").to_string(),
                    score: total_score,
                    snippet: best_excerpt,
                });
            }
        }
    }

    hits.sort_by(|a, b| b.score.cmp(&a.score).then_with(|| b.date.cmp(&a.date)));
    hits.truncate(limit);
    Ok(hits)
}

pub fn score_terms(haystack_lower: &str, terms: &[String]) -> usize {
    let mut score = 0usize;
    for term in terms {
        let count = haystack_lower.matches(term.as_str()).count();
        if count > 0 {
            score += 3 + count.min(4);
        }
    }
    score
}
