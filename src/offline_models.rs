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
    pub expected_mb: u64,
    pub min_ram_gb: u64,
    pub min_disk_gb: u64,
    pub traits: &'static str,
    pub capabilities: &'static str,
}

/// Curated local Vision + Tool-Calling Instruct models powered by Ollama (via `aiplug`).
/// Uses `-instruct` checkpoints (instant responses without hidden thinking-token stalls)
/// and supports native screenshot vision + structured tool calling.
pub const OFFLINE_MODEL_CATALOG: &[OfflineModelPreset] = &[
    OfflineModelPreset {
        id: "qwen3-vl:2b-instruct",
        label: "Qwen3-VL 2B Fast",
        size_label: "~1.9 GB",
        expected_mb: 1900,
        min_ram_gb: 8,
        min_disk_gb: 3,
        traits: "Ultra-fast local screen vision, typing, and quick device actions.",
        capabilities: "Vision · Tools · Fast",
    },
    OfflineModelPreset {
        id: "qwen3-vl:4b-instruct",
        label: "Qwen3-VL 4B Balanced",
        size_label: "~3.3 GB",
        expected_mb: 3300,
        min_ram_gb: 12,
        min_disk_gb: 5,
        traits: "Sweet spot for instant local speed, accurate screen reading, and tool calling.",
        capabilities: "Vision · Tools · Balanced",
    },
    OfflineModelPreset {
        id: "qwen3-vl:8b-instruct",
        label: "Qwen3-VL 8B Pro",
        size_label: "~6.2 GB",
        expected_mb: 6200,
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

/// Deletes a downloaded local Ollama model from disk (`DELETE /api/delete`, falling back to `ollama rm`).
pub async fn delete_offline_model(model: &str) -> anyhow::Result<()> {
    let target = model.trim().to_string();
    if target.is_empty() {
        anyhow::bail!("Missing model id");
    }
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(15))
        .build()
        .unwrap_or_default();
    if let Ok(resp) = http
        .delete(format!("{OLLAMA_URL}/api/delete"))
        .json(&json!({ "name": target }))
        .send()
        .await
    {
        if resp.status().is_success() {
            return Ok(());
        }
    }
    let bin = discover_ollama_bin()
        .ok_or_else(|| anyhow::anyhow!("Ollama binary not found on this Mac"))?;
    let target_clone = target.clone();
    let out = tokio::task::spawn_blocking(move || {
        Command::new(bin)
            .args(["rm", &target_clone])
            .stdin(Stdio::null())
            .output()
    })
    .await??;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        anyhow::bail!("Failed deleting {target}: {}", if err.is_empty() { "ollama rm failed".to_string() } else { err });
    }
    Ok(())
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
        .env("OLLAMA_FLASH_ATTENTION", "1")
        .env("OLLAMA_KEEP_ALIVE", "45m")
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

/// Pre-loads an Ollama model into Apple Silicon Unified Memory (`keep_alive: "45m"`)
/// in the background so the user's first message responds immediately without a 4s cold load.
pub async fn prewarm_ollama_model(model: &str) {
    let m = model.trim();
    if m.is_empty() || !is_ollama_running().await {
        return;
    }
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(45))
        .build()
        .unwrap_or_default();
    let _ = http
        .post(format!("{OLLAMA_URL}/api/chat"))
        .json(&json!({
            "model": m,
            "messages": [],
            "keep_alive": "45m"
        }))
        .send()
        .await;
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

        // Track every blob layer by digest (Ollama pulls vision projector + model weights separately),
        // summing across all layers with an expected total floor so the MB counter never shrinks or jumps.
        let expected_bytes: u64 = OFFLINE_MODEL_CATALOG
            .iter()
            .find(|m| m.id == model_id)
            .map(|m| m.expected_mb * 1024 * 1024)
            .unwrap_or(0);
        let mut layers: std::collections::HashMap<String, (u64, u64)> = std::collections::HashMap::new();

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
                    let digest = val
                        .get("digest")
                        .and_then(|d| d.as_str())
                        .unwrap_or("main")
                        .to_string();
                    if total > 0 {
                        let entry = layers.entry(digest).or_insert((0, total));
                        entry.0 = entry.0.max(completed);
                        entry.1 = entry.1.max(total);
                    }
                    let sum_completed: u64 = layers.values().map(|(c, _)| *c).sum();
                    let sum_total: u64 = layers.values().map(|(_, t)| *t).sum::<u64>().max(expected_bytes);

                    let mut st = status_lock.write().await;
                    if sum_total > 0 && sum_completed > 0 {
                        let pct = (((sum_completed as f64 / sum_total as f64) * 95.0) as u8).clamp(4, 98);
                        st.percent = st.percent.max(pct);
                        st.detail = format!(
                            "Downloading {model_id} — {} / {} MB ({}%)",
                            sum_completed / (1024 * 1024),
                            sum_total / (1024 * 1024),
                            st.percent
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
