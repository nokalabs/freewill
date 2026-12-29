use crate::config::home_dir;
use anyhow::Result;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use std::fs;
use std::path::PathBuf;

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
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
    #[serde(default)]
    pub archived: bool,
    pub turns: Vec<SavedTurn>,
}

#[derive(Debug, Clone, Serialize)]
pub struct ConversationMeta {
    pub id: String,
    pub title: String,
    pub updated_at: DateTime<Utc>,
    pub turn_count: usize,
    pub archived: bool,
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
                items.push(ConversationMeta {
                    id: c.id,
                    title: c.title,
                    updated_at: c.updated_at,
                    turn_count: c.turns.len(),
                    archived: c.archived,
                });
            }
        }
    }
    items.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
    Ok(items)
}

pub fn create_conversation(title: Option<&str>) -> Result<Conversation> {
    let now = Utc::now();
    let id = format!("chat-{}", now.timestamp_millis());
    let conv = Conversation {
        id: id.clone(),
        title: title.unwrap_or("New conversation").to_string(),
        created_at: now,
        updated_at: now,
        archived: false,
        turns: Vec::new(),
    };
    save_conversation(&conv)?;
    Ok(conv)
}

pub fn load_conversation(id: &str) -> Result<Conversation> {
    let path = conv_path(id)?;
    if !path.exists() {
        let now = Utc::now();
        let conv = Conversation {
            id: id.to_string(),
            title: "New conversation".to_string(),
            created_at: now,
            updated_at: now,
            archived: false,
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

pub fn append_exchange(id: &str, user_msg: &str, assistant_msg: &str) -> Result<Conversation> {
    let mut conv = load_conversation(id)?;
    let now = Utc::now();
    if conv.turns.is_empty() && (conv.title == "New conversation" || conv.title.is_empty()) {
        conv.title = derive_title(user_msg);
    }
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

pub fn delete_conversation(id: &str) -> Result<bool> {
    let path = conv_path(id)?;
    if path.exists() {
        fs::remove_file(path)?;
        Ok(true)
    } else {
        Ok(false)
    }
}

fn derive_title(first_msg: &str) -> String {
    let line = first_msg.lines().next().unwrap_or("New conversation").trim();
    let cleaned: String = line.chars().take(42).collect();
    if cleaned.is_empty() {
        "New conversation".to_string()
    } else if line.chars().count() > 42 {
        format!("{cleaned}…")
    } else {
        cleaned
    }
}
