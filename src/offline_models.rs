use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::Arc;
use tokio::sync::RwLock;
use tokio::time::{sleep, Duration};

pub const OLLAMA_URL: &str = "http://127.0.0.1:11434";

#[derive(Debug, Clone, Serialize)]
pub struct OfflineModelPreset {
    pub id: &'static str,
    pub label: &'static str,
    pub size_label: &'static str,
    pub min_ram_gb: u64,
    pub min_disk_gb: u64,
    pub traits: &'static str,
    pub capabilities: &'static str,
}

/// Curated local Vision + Tool-Calling models powered by Ollama (via `aiplug`).
/// All three support native screenshot vision AND structured tool calling.
pub const OFFLINE_MODEL_CATALOG: &[OfflineModelPreset] = &[
    OfflineModelPreset {
        id: "qwen3-vl:2b",
        label: "Qwen3-VL 2B Fast",
        size_label: "~1.9 GB",
        min_ram_gb: 8,
        min_disk_gb: 3,
        traits: "Ultra-fast local screen vision, typing, and quick device actions.",
        capabilities: "Vision · Tools · Fast",
    },
    OfflineModelPreset {
        id: "qwen3-vl:4b",
        label: "Qwen3-VL 4B Balanced",
        size_label: "~3.3 GB",
        min_ram_gb: 12,
        min_disk_gb: 5,
        traits: "Sweet spot for local speed, accurate screen reading, and tool calling.",
        capabilities: "Vision · Tools · Thinking",
    },
    OfflineModelPreset {
        id: "qwen3-vl:8b",
        label: "Qwen3-VL 8B Pro",
        size_label: "~6.2 GB",
        min_ram_gb: 16,
        min_disk_gb: 8,
        traits: "Strongest local multimodal reasoning, coding, and complex screen tasks.",
        capabilities: "Vision · Tools · Pro",
    },
];

#[derive(Debug, Clone, Serialize, Default)]
pub struct OfflinePullStatus {
    pub state: String, // "idle" | "downloading" | "ready" | "error"
    pub percent: u8,
    pub detail: String,
    pub target_model: String,
}

impl OfflinePullStatus {
    pub fn idle() -> Self {
        Self {
            state: "idle".to_string(),
            percent: 0,
            detail: String::new(),
            target_model: String::new(),
        }
    }
}

pub fn discover_ollama_bin() -> Option<PathBuf> {
    if let Ok(home) = crate::config::home_dir() {
        let local_app = home.join("runtime/Ollama.app/Contents/Resources/ollama");
        if local_app.exists() {
            return Some(local_app);
        }
        let local_bin = home.join("runtime/ollama");
        if local_bin.exists() {
            return Some(local_bin);
        }
    }
    for p in [
        "/opt/homebrew/bin/ollama",
        "/usr/local/bin/ollama",
        "/Applications/Ollama.app/Contents/Resources/ollama",
    ] {
        if Path::new(p).exists() {
            return Some(PathBuf::from(p));
        }
    }
    Command::new("which")
        .arg("ollama")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim().to_string()))
        .filter(|p| p.exists())
}

/// Automatically installs Ollama on macOS if missing (via Homebrew if present, otherwise
/// downloading the official Ollama.app zip into `~/.freewill/runtime/` with zero sudo).
pub async fn ensure_ollama_installed(status_lock: &Arc<RwLock<OfflinePullStatus>>) -> bool {
    if discover_ollama_bin().is_some() {
        return true;
    }
    {
        let mut st = status_lock.write().await;
        st.percent = 4;
        st.detail = "Installing Ollama runtime automatically…".to_string();
    }
    let ok = tokio::task::spawn_blocking(move || -> bool {
        // 1. Prefer Homebrew if available on this Mac
        let brew = ["/opt/homebrew/bin/brew", "/usr/local/bin/brew"]
            .iter()
            .find(|p| Path::new(p).exists())
            .copied();
        if let Some(brew_bin) = brew {
            if let Ok(st) = Command::new(brew_bin)
                .args(["install", "ollama"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status()
            {
                if st.success() && discover_ollama_bin().is_some() {
                    return true;
                }
            }
        }
        // 2. Zero-dependency fallback: download official macOS Ollama bundle into ~/.freewill/runtime/
        let Ok(root) = crate::config::home_dir() else {
            return false;
        };
        let rt_dir = root.join("runtime");
        let _ = std::fs::create_dir_all(&rt_dir);
        let zip_path = rt_dir.join("Ollama-darwin.zip");
        let dl_ok = Command::new("curl")
            .args([
                "-sfL",
                "https://ollama.com/download/Ollama-darwin.zip",
                "-o",
                &zip_path.to_string_lossy(),
            ])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if !dl_ok {
            return false;
        }
        let unzip_ok = Command::new("ditto")
            .args(["-xk", &zip_path.to_string_lossy(), &rt_dir.to_string_lossy()])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        let _ = std::fs::remove_file(&zip_path);
        unzip_ok && discover_ollama_bin().is_some()
    })
    .await
    .unwrap_or(false);

    ok
}

pub async fn is_ollama_running() -> bool {
    let http = reqwest::Client::builder()
        .timeout(Duration::from_millis(600))
        .build()
        .unwrap_or_default();
    http.get(format!("{OLLAMA_URL}/api/tags"))
        .send()
        .await
        .map(|r| r.status().is_success())
        .unwrap_or(false)
}

pub async fn ensure_ollama_running() -> bool {
    if is_ollama_running().await {
        return true;
    }
    let Some(bin) = discover_ollama_bin() else {
        return false;
    };
    let _ = Command::new(bin)
        .arg("serve")
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn();
    for _ in 0..20 {
        sleep(Duration::from_millis(200)).await;
        if is_ollama_running().await {
            return true;
        }
    }
    false
}

pub async fn list_installed_models() -> HashSet<String> {
    let mut set = HashSet::new();
    let http = reqwest::Client::builder()
        .timeout(Duration::from_millis(900))
        .build()
        .unwrap_or_default();
    if let Ok(resp) = http.get(format!("{OLLAMA_URL}/api/tags")).send().await {
        if let Ok(val) = resp.json::<Value>().await {
            if let Some(arr) = val.get("models").and_then(|m| m.as_array()) {
                for m in arr {
                    if let Some(name) = m.get("name").and_then(|n| n.as_str()) {
                        set.insert(name.to_string());
                    }
                }
            }
        }
    }
    set
}

pub fn start_model_pull<F>(
    model_id: String,
    status_lock: Arc<RwLock<OfflinePullStatus>>,
    on_complete: F,
) where
    F: FnOnce(String) + Send + 'static,
{
    tokio::spawn(async move {
        {
            let mut st = status_lock.write().await;
            if st.state == "downloading" && st.target_model == model_id {
                return;
            }
            st.state = "downloading".to_string();
            st.percent = 3;
            st.target_model = model_id.clone();
            st.detail = format!("Starting Ollama & pulling {model_id}…");
        }

        if !ensure_ollama_installed(&status_lock).await || !ensure_ollama_running().await {
            let mut st = status_lock.write().await;
            st.state = "error".to_string();
            st.detail = "Could not install or start Ollama automatically. Check your internet connection and retry.".to_string();
            return;
        }

        let http = reqwest::Client::new();
        let resp = http
            .post(format!("{OLLAMA_URL}/api/pull"))
            .json(&json!({ "name": model_id, "stream": true }))
            .send()
            .await;

        let mut resp = match resp {
            Ok(r) if r.status().is_success() => r,
            Ok(r) => {
                let mut st = status_lock.write().await;
                st.state = "error".to_string();
                st.detail = format!("Ollama pull failed (HTTP {})", r.status());
                return;
            }
            Err(e) => {
                let mut st = status_lock.write().await;
                st.state = "error".to_string();
                st.detail = format!("Ollama pull error: {e}");
                return;
            }
        };

        let mut buf = String::new();
        while let Ok(Some(chunk)) = resp.chunk().await {
            buf.push_str(&String::from_utf8_lossy(&chunk));
            while let Some(nl) = buf.find('\n') {
                let line = buf[..nl].trim().to_string();
                buf.drain(..=nl);
                if line.is_empty() {
                    continue;
                }
                if let Ok(val) = serde_json::from_str::<Value>(&line) {
                    if let Some(err) = val.get("error").and_then(|e| e.as_str()) {
                        let mut st = status_lock.write().await;
                        st.state = "error".to_string();
                        st.detail = err.to_string();
                        return;
                    }
                    let status_txt = val.get("status").and_then(|s| s.as_str()).unwrap_or("Downloading");
                    let completed = val.get("completed").and_then(|v| v.as_u64()).unwrap_or(0);
                    let total = val.get("total").and_then(|v| v.as_u64()).unwrap_or(0);
                    let mut st = status_lock.write().await;
                    if total > 0 {
                        let pct = (((completed as f64 / total as f64) * 95.0) as u8).clamp(4, 98);
                        st.percent = pct;
                        st.detail = format!(
                            "Downloading {model_id} — {} / {} MB ({pct}%)",
                            completed / (1024 * 1024),
                            total / (1024 * 1024)
                        );
                    } else {
                        st.detail = format!("{model_id}: {status_txt}");
                    }
                }
            }
        }

        let installed = list_installed_models().await;
        if installed.contains(&model_id) {
            on_complete(model_id.clone());
            let mut st = status_lock.write().await;
            st.state = "ready".to_string();
            st.percent = 100;
            st.detail = format!("{model_id} downloaded and enabled.");
        } else {
            let mut st = status_lock.write().await;
            st.state = "error".to_string();
            st.detail = format!("Could not verify {model_id} after pull.");
        }
    });
}
