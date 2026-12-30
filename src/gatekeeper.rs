use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{oneshot, Mutex};
use tokio::time::{timeout, Duration};

/// High-level permission groups so Monitor asks ONCE per capability per conversation
/// instead of prompting on every single click, scroll, type, or command.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionGroup {
    Commands,
    Device,
    Files,
}

impl PermissionGroup {
    pub fn prompt_label(self) -> &'static str {
        match self {
            PermissionGroup::Commands => "run terminal commands in this conversation",
            PermissionGroup::Device => "control your Mac screen, cursor, typing, and apps in this conversation",
            PermissionGroup::Files => "create or edit files in this conversation",
        }
    }

    pub fn short_label(self) -> &'static str {
        match self {
            PermissionGroup::Commands => "Allow commands?",
            PermissionGroup::Device => "Allow device control?",
            PermissionGroup::Files => "Allow file edits?",
        }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct PendingApproval {
    pub id: u64,
    pub group: PermissionGroup,
    pub short_label: String,
    pub action: String,
    pub created_at: DateTime<Utc>,
}

struct Entry {
    info: PendingApproval,
    session_key: String,
    tx: oneshot::Sender<bool>,
}

/// Shared permission-request state for Web UI, macOS floating orb, and Telegram approvals.
#[derive(Clone)]
pub struct ApprovalHub {
    next_id: Arc<AtomicU64>,
    autopilot: Arc<AtomicBool>,
    pending: Arc<Mutex<HashMap<u64, Entry>>>,
    session_grants: Arc<Mutex<HashSet<(String, PermissionGroup)>>>,
}

impl ApprovalHub {
    pub fn new(initial_autopilot: bool) -> Self {
        Self {
            next_id: Arc::new(AtomicU64::new(1)),
            autopilot: Arc::new(AtomicBool::new(initial_autopilot)),
            pending: Arc::new(Mutex::new(HashMap::new())),
            session_grants: Arc::new(Mutex::new(HashSet::new())),
        }
    }

    pub fn is_autopilot(&self) -> bool {
        self.autopilot.load(Ordering::Relaxed)
    }

    pub fn set_autopilot(&self, enabled: bool) {
        self.autopilot.store(enabled, Ordering::Relaxed);
    }

    pub async fn list_pending(&self) -> Vec<PendingApproval> {
        let map = self.pending.lock().await;
        let mut items: Vec<_> = map.values().map(|e| e.info.clone()).collect();
        items.sort_by_key(|i| i.id);
        items
    }

    pub async fn request(&self, session_key: &str, group: PermissionGroup, detail: String) -> bool {
        if self.is_autopilot() {
            return true;
        }
        let grant_key = (session_key.to_string(), group);
        {
            let grants = self.session_grants.lock().await;
            if grants.contains(&grant_key) {
                return true;
            }
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        let info = PendingApproval {
            id,
            group,
            short_label: group.short_label().to_string(),
            action: format!("{} ({})", group.prompt_label(), detail),
            created_at: Utc::now(),
        };
        {
            let mut map = self.pending.lock().await;
            map.insert(
                id,
                Entry {
                    info,
                    session_key: session_key.to_string(),
                    tx,
                },
            );
        }
        match timeout(Duration::from_secs(90), rx).await {
            Ok(Ok(decision)) => {
                if decision {
                    let mut grants = self.session_grants.lock().await;
                    grants.insert(grant_key);
                }
                decision
            }
            _ => {
                let mut map = self.pending.lock().await;
                map.remove(&id);
                false
            }
        }
    }

    pub async fn resolve(&self, id: u64, approved: bool) -> bool {
        let entry = {
            let mut map = self.pending.lock().await;
            map.remove(&id)
        };
        if let Some(entry) = entry {
            if approved {
                let mut grants = self.session_grants.lock().await;
                grants.insert((entry.session_key, entry.info.group));
            }
            let _ = entry.tx.send(approved);
            true
        } else {
            false
        }
    }

    pub async fn resolve_latest(&self, approved: bool) -> Option<u64> {
        let entry = {
            let mut map = self.pending.lock().await;
            let latest_id = map.keys().max().copied()?;
            map.remove(&latest_id)
        };
        if let Some(entry) = entry {
            let id = entry.info.id;
            if approved {
                let mut grants = self.session_grants.lock().await;
                grants.insert((entry.session_key, entry.info.group));
            }
            let _ = entry.tx.send(approved);
            Some(id)
        } else {
            None
        }
    }
}
