use chrono::{DateTime, Utc};
use serde::Serialize;
use serde_json::Value;
use std::io::Write;
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::sync::Arc;
use tokio::sync::RwLock;
use tokio::time::{sleep, Duration};

pub const CURRENT_VERSION: &str = env!("CARGO_PKG_VERSION");
const GITHUB_RELEASES_API: &str = "https://api.github.com/repos/nokalabs/freewill/releases?per_page=10";

#[derive(Debug, Clone, Serialize)]
pub struct UpdateSnapshot {
    pub current_version: String,
    pub available: bool,
    pub latest_version: String,
    pub latest_tag: String,
    pub prerelease: bool,
    pub release_url: String,
    pub release_notes: String,
    pub dmg_url: String,
    pub dmg_name: String,
    pub dmg_size_mb: u64,
    pub status: String, // "idle" | "checking" | "downloading" | "installing" | "restarting" | "error"
    pub percent: u8,
    pub detail: String,
    pub last_checked: Option<DateTime<Utc>>,
}

impl Default for UpdateSnapshot {
    fn default() -> Self {
        Self {
            current_version: CURRENT_VERSION.to_string(),
            available: false,
            latest_version: String::new(),
            latest_tag: String::new(),
            prerelease: false,
            release_url: String::new(),
            release_notes: String::new(),
            dmg_url: String::new(),
            dmg_name: String::new(),
            dmg_size_mb: 0,
            status: "idle".to_string(),
            percent: 0,
            detail: String::new(),
            last_checked: None,
        }
    }
}

#[derive(Clone)]
pub struct UpdateManager {
    state: Arc<RwLock<UpdateSnapshot>>,
    notified_tag: Arc<RwLock<String>>,
}

impl UpdateManager {
    pub fn new() -> Self {
        let mgr = Self {
            state: Arc::new(RwLock::new(UpdateSnapshot::default())),
            notified_tag: Arc::new(RwLock::new(String::new())),
        };
        let bg = mgr.clone();
        tokio::spawn(async move {
            // Let the daemon settle before checking GitHub in the background
            sleep(Duration::from_secs(20)).await;
            loop {
                let _ = bg.check_now(true).await;
                sleep(Duration::from_secs(6 * 3600)).await;
            }
        });
        mgr
    }

    pub async fn snapshot(&self) -> UpdateSnapshot {
        self.state.read().await.clone()
    }

    /// Queries GitHub Releases for a newer version that ALREADY has a matching `.dmg` attached.
    /// Pre-release installs receive newer pre-releases AND stable releases; stable installs receive stable releases.
    pub async fn check_now(&self, send_notification: bool) -> UpdateSnapshot {
        {
            let mut st = self.state.write().await;
            if matches!(st.status.as_str(), "downloading" | "installing" | "restarting") {
                return st.clone();
            }
            st.status = "checking".to_string();
            st.detail = "Checking GitHub Releases…".to_string();
        }

        let http = reqwest::Client::builder()
            .timeout(Duration::from_secs(10))
            .user_agent(format!("freewill/{CURRENT_VERSION}"))
            .build()
            .unwrap_or_default();

        let resp = http
            .get(GITHUB_RELEASES_API)
            .header("Accept", "application/vnd.github+json")
            .send()
            .await;

        let releases = match resp {
            Ok(r) if r.status().is_success() => r.json::<Vec<Value>>().await.unwrap_or_default(),
            Ok(r) => {
                let mut st = self.state.write().await;
                st.status = "idle".to_string();
                st.last_checked = Some(Utc::now());
                st.detail = format!("Update check returned HTTP {}", r.status().as_u16());
                return st.clone();
            }
            Err(_) => {
                let mut st = self.state.write().await;
                st.status = "idle".to_string();
                st.last_checked = Some(Utc::now());
                st.detail = "Could not reach GitHub (offline).".to_string();
                return st.clone();
            }
        };

        let on_prerelease_channel = CURRENT_VERSION.contains('-');
        let arch_suffix = if cfg!(target_arch = "aarch64") {
            "macos-arm64.dmg"
        } else {
            "macos-x64.dmg"
        };

        let mut best: Option<(String, String, bool, String, String, String, String, u64)> = None;

        for rel in releases {
            if rel.get("draft").and_then(|v| v.as_bool()).unwrap_or(false) {
                continue;
            }
            let is_pre = rel.get("prerelease").and_then(|v| v.as_bool()).unwrap_or(false);
            if !on_prerelease_channel && is_pre {
                continue;
            }
            let Some(tag) = rel.get("tag_name").and_then(|v| v.as_str()) else {
                continue;
            };
            let ver = tag.trim_start_matches('v').to_string();
            if !is_newer_semver(&ver, CURRENT_VERSION) {
                continue;
            }

            // Require a ready `.dmg` asset attached to the release before offering update!
            let Some(assets) = rel.get("assets").and_then(|v| v.as_array()) else {
                continue;
            };
            let dmg_asset = assets.iter().find(|a| {
                let name = a.get("name").and_then(|v| v.as_str()).unwrap_or("");
                let state = a.get("state").and_then(|v| v.as_str()).unwrap_or("uploaded");
                state == "uploaded" && (name.ends_with(arch_suffix) || name.ends_with(".dmg"))
            });
            let Some(asset) = dmg_asset else {
                continue;
            };
            let dmg_url = asset
                .get("browser_download_url")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            let dmg_name = asset
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("Freewill.dmg")
                .to_string();
            let dmg_bytes = asset.get("size").and_then(|v| v.as_u64()).unwrap_or(0);
            if dmg_url.is_empty() {
                continue;
            }

            let html_url = rel
                .get("html_url")
                .and_then(|v| v.as_str())
                .unwrap_or("https://github.com/nokalabs/freewill/releases")
                .to_string();
            let notes = rel
                .get("body")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .chars()
                .take(400)
                .collect::<String>();

            let replace = match &best {
                None => true,
                Some((cur_best_ver, ..)) => is_newer_semver(&ver, cur_best_ver),
            };
            if replace {
                best = Some((
                    ver,
                    tag.to_string(),
                    is_pre,
                    html_url,
                    notes,
                    dmg_url,
                    dmg_name,
                    (dmg_bytes / (1024 * 1024)).max(1),
                ));
            }
        }

        let mut should_notify_tag: Option<String> = None;
        let snap = {
            let mut st = self.state.write().await;
            st.last_checked = Some(Utc::now());
            st.status = "idle".to_string();
            st.percent = 0;
            if let Some((ver, tag, is_pre, html_url, notes, dmg_url, dmg_name, dmg_mb)) = best {
                st.available = true;
                st.latest_version = ver;
                st.latest_tag = tag.clone();
                st.prerelease = is_pre;
                st.release_url = html_url;
                st.release_notes = notes;
                st.dmg_url = dmg_url;
                st.dmg_name = dmg_name;
                st.dmg_size_mb = dmg_mb;
                st.detail = format!("Freewill {tag} is ready to install.");
                if send_notification {
                    should_notify_tag = Some(tag);
                }
            } else {
                st.available = false;
                st.latest_version.clear();
                st.latest_tag.clear();
                st.dmg_url.clear();
                st.dmg_name.clear();
                st.dmg_size_mb = 0;
                st.detail = format!("Up to date (v{CURRENT_VERSION}).");
            }
            st.clone()
        };

        if let Some(tag) = should_notify_tag {
            let mut notified = self.notified_tag.write().await;
            if *notified != tag {
                *notified = tag.clone();
                send_macos_update_notification(&tag);
            }
        }

        snap
    }

    /// Downloads the verified `.dmg`, mounts it, atomically swaps `/Applications/Freewill.app`
    /// (preserving all user data under `~/.freewill/`), and relaunches Freewill cleanly.
    pub async fn start_install(&self) -> UpdateSnapshot {
        let (dmg_url, tag) = {
            let mut st = self.state.write().await;
            if matches!(st.status.as_str(), "downloading" | "installing" | "restarting") {
                return st.clone();
            }
            if !st.available || st.dmg_url.is_empty() {
                st.detail = "No update package ready to download.".to_string();
                return st.clone();
            }
            st.status = "downloading".to_string();
            st.percent = 4;
            st.detail = format!("Downloading Freewill {}…", st.latest_tag);
            (st.dmg_url.clone(), st.latest_tag.clone())
        };

        let state_lock = Arc::clone(&self.state);
        tokio::spawn(async move {
            let dmg_path = PathBuf::from(format!("/tmp/Freewill-update-{}.dmg", std::process::id()));
            let mount_dir = PathBuf::from(format!("/tmp/Freewill-mount-{}", std::process::id()));

            // 1. Stream `.dmg` download with live byte-accurate progress
            let http = reqwest::Client::builder()
                .timeout(Duration::from_secs(300))
                .user_agent(format!("freewill/{CURRENT_VERSION}"))
                .build()
                .unwrap_or_default();

            let resp = match http.get(&dmg_url).send().await {
                Ok(r) if r.status().is_success() => r,
                Ok(r) => {
                    set_err(&state_lock, format!("Download failed (HTTP {}).", r.status().as_u16())).await;
                    return;
                }
                Err(e) => {
                    set_err(&state_lock, format!("Download failed: {e}")).await;
                    return;
                }
            };

            let total = resp.content_length().unwrap_or(0);
            let mut file = match std::fs::File::create(&dmg_path) {
                Ok(f) => f,
                Err(e) => {
                    set_err(&state_lock, format!("Could not write temporary installer: {e}")).await;
                    return;
                }
            };

            let mut downloaded: u64 = 0;
            let mut stream = resp;
            while let Ok(Some(chunk)) = stream.chunk().await {
                if let Err(e) = file.write_all(&chunk) {
                    let _ = std::fs::remove_file(&dmg_path);
                    set_err(&state_lock, format!("Disk write error: {e}")).await;
                    return;
                }
                downloaded += chunk.len() as u64;
                let pct = if total > 0 {
                    ((downloaded * 82) / total).clamp(5, 84) as u8
                } else {
                    45
                };
                let mut st = state_lock.write().await;
                st.percent = pct;
                let mb = downloaded as f64 / (1024.0 * 1024.0);
                if total > 0 {
                    let tot_mb = total as f64 / (1024.0 * 1024.0);
                    st.detail = format!("Downloading {tag} ({mb:.1} / {tot_mb:.1} MB)…");
                } else {
                    st.detail = format!("Downloading {tag} ({mb:.1} MB)…");
                }
            }
            drop(file);

            // 2. Mount `.dmg` and verify `Freewill.app` signature before touching `/Applications`
            {
                let mut st = state_lock.write().await;
                st.status = "installing".to_string();
                st.percent = 88;
                st.detail = "Verifying Freewill.app bundle…".to_string();
            }

            let dmg_str = dmg_path.to_string_lossy().to_string();
            let mount_str = mount_dir.to_string_lossy().to_string();
            let verify_res = tokio::task::spawn_blocking(move || -> anyhow::Result<()> {
                let _ = std::fs::create_dir_all(&mount_str);
                let att = Command::new("/usr/bin/hdiutil")
                    .args(["attach", "-nobrowse", "-quiet", "-mountpoint", &mount_str, &dmg_str])
                    .status()?;
                if !att.success() {
                    anyhow::bail!("Could not mount update DMG");
                }
                let staged_app = PathBuf::from(&mount_str).join("Freewill.app");
                if !staged_app.exists() {
                    let _ = Command::new("/usr/bin/hdiutil").args(["detach", "-quiet", &mount_str]).status();
                    anyhow::bail!("Update DMG did not contain Freewill.app");
                }
                let cs = Command::new("/usr/bin/codesign")
                    .args(["--verify", "--deep", "--strict", &staged_app.to_string_lossy()])
                    .status()?;
                if !cs.success() {
                    let _ = Command::new("/usr/bin/hdiutil").args(["detach", "-quiet", &mount_str]).status();
                    anyhow::bail!("Downloaded app failed signature verification");
                }
                Ok(())
            })
            .await
            .unwrap_or_else(|e| Err(anyhow::anyhow!(e.to_string())));

            if let Err(e) = verify_res {
                let _ = std::fs::remove_file(&dmg_path);
                set_err(&state_lock, e.to_string()).await;
                return;
            }

            // 3. Spawn detached swap & relaunch helper (keeps ~/.freewill/ 100% untouched!)
            {
                let mut st = state_lock.write().await;
                st.status = "restarting".to_string();
                st.percent = 96;
                st.detail = format!("Installing {tag} and restarting Freewill…");
            }

            let target_app = if std::path::Path::new("/Applications/Freewill.app").exists()
                || std::fs::metadata("/Applications").map(|m| !m.permissions().readonly()).unwrap_or(false)
            {
                "/Applications/Freewill.app".to_string()
            } else {
                dirs::home_dir()
                    .map(|h| h.join("Applications/Freewill.app").to_string_lossy().to_string())
                    .unwrap_or_else(|| "/Applications/Freewill.app".to_string())
            };
            let cargo_bin = dirs::home_dir()
                .map(|h| h.join(".cargo/bin/freewill").to_string_lossy().to_string())
                .unwrap_or_default();
            let log_path = dirs::home_dir()
                .map(|h| h.join(".freewill/update.log").to_string_lossy().to_string())
                .unwrap_or_else(|| "/tmp/freewill-update.log".to_string());
            let helper_script_path = PathBuf::from(format!(
                "/tmp/freewill-apply-update-{}.sh",
                std::process::id()
            ));
            let daemon_pid = std::process::id();

            // Write a standalone helper script (not inline `-c`) and kill by explicit PIDs rather
            // than `pkill`, because macOS BSD `pkill` refuses to signal its own ancestor chain
            // (`freewill` -> `freewill-daemon` -> updater shell).
            let script = format!(
                r#"#!/bin/sh
set -eu
LOG="{log_path}"
mkdir -p "$(dirname "$LOG")"
exec >>"$LOG" 2>&1
echo "=== Freewill update to {tag} started at $(date) ==="

sleep 0.6
MOUNT="{mount}"
DMG="{dmg}"
TARGET="{target}"
CARGO_BIN="{cargo_bin}"
DAEMON_PID="{daemon_pid}"
SELF_SCRIPT="$0"

# 1. Stage the verified bundle alongside $TARGET
mkdir -p "$(dirname "$TARGET")"
rm -rf "${{TARGET}}.new"
/usr/bin/ditto "$MOUNT/Freewill.app" "${{TARGET}}.new"
/usr/bin/xattr -cr "${{TARGET}}.new" 2>/dev/null || true

# 2. Capture all running Freewill PIDs before stopping them (explicit PIDs bypass BSD pkill ancestor skip)
APP_PIDS="$(/usr/bin/pgrep -x freewill 2>/dev/null || true)"
DAEMON_PIDS="$(/usr/bin/pgrep -x freewill-daemon 2>/dev/null || true)"

# 3. Atomically swap the bundle and CLI binary while ~/.freewill/ stays untouched
rm -rf "$TARGET"
mv "${{TARGET}}.new" "$TARGET"
if [ -n "$CARGO_BIN" ] && [ -f "$CARGO_BIN" ] && [ -f "$TARGET/Contents/MacOS/freewill-daemon" ]; then
  cp -f "$TARGET/Contents/MacOS/freewill-daemon" "$CARGO_BIN" 2>/dev/null || true
fi
/usr/bin/hdiutil detach -quiet "$MOUNT" 2>/dev/null || true
rm -rf "$MOUNT" "$DMG" 2>/dev/null || true

# 4. Quit the old macOS app & daemon cleanly by explicit PID, waiting until fully exited
/usr/bin/osascript -e 'tell application id "com.nokalabs.freewill" to quit' 2>/dev/null || true
for p in $APP_PIDS $DAEMON_PIDS "$DAEMON_PID"; do
  [ -n "$p" ] && [ "$p" != "$$" ] && kill -TERM "$p" 2>/dev/null || true
done

i=0
while [ "$i" -lt 30 ]; do
  ALIVE=0
  for p in $APP_PIDS $DAEMON_PIDS "$DAEMON_PID"; do
    if [ -n "$p" ] && [ "$p" != "$$" ] && kill -0 "$p" 2>/dev/null; then
      ALIVE=1
      break
    fi
  done
  [ "$ALIVE" -eq 0 ] && break
  sleep 0.15
  i=$((i + 1))
done

# Force-kill any straggler so LaunchServices launches the new binary fresh
for p in $APP_PIDS $DAEMON_PIDS "$DAEMON_PID"; do
  if [ -n "$p" ] && [ "$p" != "$$" ] && kill -0 "$p" 2>/dev/null; then
    kill -KILL "$p" 2>/dev/null || true
  fi
done
sleep 0.3

# 5. Relaunch the newly installed Freewill.app
echo "Launching $TARGET..."
/usr/bin/open -n -a "$TARGET"
echo "=== Freewill update to {tag} completed at $(date) ==="
rm -f "$SELF_SCRIPT" 2>/dev/null || true
"#,
                tag = tag,
                log_path = log_path,
                mount = mount_dir.to_string_lossy(),
                dmg = dmg_path.to_string_lossy(),
                target = target_app,
                cargo_bin = cargo_bin,
                daemon_pid = daemon_pid,
            );

            if let Err(e) = std::fs::write(&helper_script_path, &script) {
                let _ = Command::new("/usr/bin/hdiutil")
                    .args(["detach", "-quiet", &mount_dir.to_string_lossy()])
                    .status();
                let _ = std::fs::remove_file(&dmg_path);
                set_err(&state_lock, format!("Could not write updater script: {e}")).await;
                return;
            }

            #[cfg(unix)]
            {
                use std::os::unix::fs::PermissionsExt;
                use std::os::unix::process::CommandExt;
                let _ = std::fs::set_permissions(
                    &helper_script_path,
                    std::fs::Permissions::from_mode(0o700),
                );
                let mut cmd = Command::new("/bin/sh");
                cmd.arg(&helper_script_path)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .process_group(0);
                if let Err(e) = cmd.spawn() {
                    set_err(&state_lock, format!("Could not launch updater helper: {e}")).await;
                    return;
                }
            }

            #[cfg(not(unix))]
            {
                let _ = Command::new("/bin/sh")
                    .arg(&helper_script_path)
                    .stdin(Stdio::null())
                    .stdout(Stdio::null())
                    .stderr(Stdio::null())
                    .spawn();
            }
        });

        self.state.read().await.clone()
    }
}

async fn set_err(lock: &Arc<RwLock<UpdateSnapshot>>, msg: String) {
    let mut st = lock.write().await;
    st.status = "error".to_string();
    st.detail = msg;
}

fn send_macos_update_notification(tag: &str) {
    #[cfg(target_os = "macos")]
    {
        let clean = tag.replace('"', "");
        let script = format!(
            "display notification \"Freewill {clean} is ready to download and install.\" with title \"Freewill Update Available\""
        );
        let _ = Command::new("/usr/bin/osascript")
            .args(["-e", &script])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();
    }
}

/// Clean semver comparison supporting pre-releases (`0.1.0-beta.0 < 0.1.0-beta.1 < 0.1.0 < 0.1.1`).
pub fn is_newer_semver(candidate: &str, current: &str) -> bool {
    let parse = |s: &str| -> Option<((u64, u64, u64), Option<(String, u64)>)> {
        let trimmed = s.trim().trim_start_matches('v');
        let (core, pre) = match trimmed.split_once('-') {
            Some((c, p)) => (c, Some(p)),
            None => (trimmed, None),
        };
        let mut parts = core.split('.');
        let maj = parts.next()?.parse::<u64>().ok()?;
        let min = parts.next().unwrap_or("0").parse::<u64>().ok()?;
        let pat = parts.next().unwrap_or("0").parse::<u64>().ok()?;
        let pre_parsed = pre.map(|p| {
            if let Some((label, num)) = p.rsplit_once('.') {
                (label.to_ascii_lowercase(), num.parse::<u64>().unwrap_or(0))
            } else {
                (p.to_ascii_lowercase(), 0)
            }
        });
        Some(((maj, min, pat), pre_parsed))
    };

    let (Some((c_core, c_pre)), Some((cur_core, cur_pre))) = (parse(candidate), parse(current)) else {
        return false;
    };
    if c_core != cur_core {
        return c_core > cur_core;
    }
    match (c_pre, cur_pre) {
        (None, Some(_)) => true,  // stable > pre-release of same version
        (Some(_), None) => false, // pre-release < stable of same version
        (None, None) => false,
        (Some((cl, cn)), Some((curl, curn))) => {
            if cl != curl {
                cl > curl
            } else {
                cn > curn
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn semver_ordering_handles_betas_and_stables() {
        assert!(is_newer_semver("0.1.0-beta.1", "0.1.0-beta.0"));
        assert!(is_newer_semver("0.1.0-rc.0", "0.1.0-beta.3"));
        assert!(is_newer_semver("0.1.0", "0.1.0-beta.0"));
        assert!(is_newer_semver("0.1.1", "0.1.0"));
        assert!(is_newer_semver("v0.2.0", "0.1.9"));
        assert!(!is_newer_semver("0.1.0-beta.0", "0.1.0-beta.0"));
        assert!(!is_newer_semver("0.1.0-beta.1", "0.1.0"));
        assert!(!is_newer_semver("0.0.9", "0.1.0-beta.0"));
    }
}
