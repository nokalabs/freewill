use chrono::{DateTime, Utc};
use serde::Serialize;
use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{oneshot, Mutex};
use tokio::time::{timeout, Duration};

#[derive(Debug, Clone, Serialize)]
pub struct PendingApproval {
    pub id: u64,
    pub action: String,
    pub created_at: DateTime<Utc>,
}

struct Entry {
    info: PendingApproval,
    tx: oneshot::Sender<bool>,
}

/// Shared permission-request state for Web UI, macOS Menu Bar app, and Telegram approvals.
#[derive(Clone)]
pub struct ApprovalHub {
    next_id: Arc<AtomicU64>,
    autopilot: Arc<AtomicBool>,
    pending: Arc<Mutex<HashMap<u64, Entry>>>,
}

impl ApprovalHub {
    pub fn new(initial_autopilot: bool) -> Self {
        Self {
            next_id: Arc::new(AtomicU64::new(1)),
            autopilot: Arc::new(AtomicBool::new(initial_autopilot)),
            pending: Arc::new(Mutex::new(HashMap::new())),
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

    pub async fn request(&self, action: String) -> bool {
        if self.is_autopilot() {
            return true;
        }
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        let info = PendingApproval {
            id,
            action,
            created_at: Utc::now(),
        };
        {
            let mut map = self.pending.lock().await;
            map.insert(id, Entry { info, tx });
        }
        match timeout(Duration::from_secs(90), rx).await {
            Ok(Ok(decision)) => decision,
            _ => {
                let mut map = self.pending.lock().await;
                map.remove(&id);
                false
            }
        }
    }

    pub async fn resolve(&self, id: u64, approved: bool) -> bool {
        let mut map = self.pending.lock().await;
        if let Some(entry) = map.remove(&id) {
            let _ = entry.tx.send(approved);
            true
        } else {
            false
        }
    }

    pub async fn resolve_latest(&self, approved: bool) -> Option<u64> {
        let mut map = self.pending.lock().await;
        let latest_id = map.keys().max().copied()?;
        if let Some(entry) = map.remove(&latest_id) {
            let _ = entry.tx.send(approved);
            Some(latest_id)
        } else {
            None
        }
    }
}
