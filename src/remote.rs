use crate::config::{home_dir, RemoteConfig};
use axum::http::HeaderMap;
use chrono::{DateTime, Duration as ChronoDuration, Utc};
use qrcode::{render::svg, QrCode};
use serde::Serialize;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufRead, BufReader, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::sync::RwLock;

pub const REMOTE_COOKIE_NAME: &str = "fw_remote";
const MAX_IP_FAILS: u32 = 5;
const IP_LOCKOUT_SECS: i64 = 15 * 60;
const GLOBAL_FAILS_FORCE_ROTATE: u32 = 10;

#[derive(Debug, Clone)]
struct IpFailRecord {
    fails: u32,
    locked_until: Option<DateTime<Utc>>,
}

#[derive(Debug, Clone)]
struct AuthState {
    pin: String,
    rotated_at: DateTime<Utc>,
    expires_at: DateTime<Utc>,
    rotation_hours: u64,
    active_sessions: HashSet<String>,
    ip_fails: HashMap<String, IpFailRecord>,
    global_fails: u32,
}

#[derive(Debug, Clone, Serialize)]
pub struct TunnelStatus {
    pub state: String, // "stopped" | "installing" | "starting" | "running" | "error"
    pub url: String,
    pub detail: String,
    pub cloudflared_installed: bool,
}

#[derive(Debug, Clone, Serialize)]
pub struct RemoteSnapshot {
    pub enabled: bool,
    pub rotation_hours: u64,
    pub allow_voice_chat: bool,
    pub allow_screen_view: bool,
    pub allow_device_control: bool,
    pub allow_shell_files: bool,
    pub pin: String,
    pub expires_at: DateTime<Utc>,
    pub expires_in_secs: i64,
    pub active_sessions: usize,
    pub tunnel: TunnelStatus,
    pub remote_url: String,
    pub qr_svg: String,
}

#[derive(Debug, Clone)]
pub enum UnlockResult {
    Ok { token: String, max_age_secs: i64 },
    InvalidPin { remaining_attempts: u32 },
    LockedOut { retry_after_secs: i64 },
    Disabled,
}

#[derive(Clone)]
pub struct RemoteManager {
    inner: Arc<RemoteInner>,
}

struct RemoteInner {
    cfg: RwLock<RemoteConfig>,
    auth: RwLock<AuthState>,
    tunnel_status: RwLock<TunnelStatus>,
    child: StdMutex<Option<Child>>,
    local_port: u16,
}

impl Drop for RemoteInner {
    fn drop(&mut self) {
        if let Ok(mut g) = self.child.lock() {
            if let Some(mut c) = g.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
    }
}

impl RemoteManager {
    pub fn new(initial: RemoteConfig, local_port: u16) -> Self {
        let hours = clamp_rotation_hours(initial.rotation_hours);
        let now = Utc::now();
        let auth = AuthState {
            pin: generate_csprng_pin(),
            rotated_at: now,
            expires_at: now + ChronoDuration::hours(hours as i64),
            rotation_hours: hours,
            active_sessions: HashSet::new(),
            ip_fails: HashMap::new(),
            global_fails: 0,
        };
        let installed = discover_cloudflared_bin().is_some();
        let mgr = Self {
            inner: Arc::new(RemoteInner {
                cfg: RwLock::new(initial.clone()),
                auth: RwLock::new(auth),
                tunnel_status: RwLock::new(TunnelStatus {
                    state: "stopped".to_string(),
                    url: String::new(),
                    detail: String::new(),
                    cloudflared_installed: installed,
                }),
                child: StdMutex::new(None),
                local_port,
            }),
        };
        if initial.enabled {
            mgr.start_tunnel_async();
        }
        mgr
    }

    pub async fn config(&self) -> RemoteConfig {
        self.inner.cfg.read().await.clone()
    }

    pub async fn is_enabled(&self) -> bool {
        self.inner.cfg.read().await.enabled
    }

    pub async fn ensure_rotation_fresh(&self) {
        let mut auth = self.inner.auth.write().await;
        let now = Utc::now();
        if now >= auth.expires_at {
            let hours = clamp_rotation_hours(auth.rotation_hours);
            auth.pin = generate_csprng_pin();
            auth.rotated_at = now;
            auth.expires_at = now + ChronoDuration::hours(hours as i64);
            auth.active_sessions.clear();
            auth.global_fails = 0;
        }
    }

    pub async fn rotate_key_now(&self) -> String {
        let mut auth = self.inner.auth.write().await;
        let now = Utc::now();
        let hours = clamp_rotation_hours(auth.rotation_hours);
        auth.pin = generate_csprng_pin();
        auth.rotated_at = now;
        auth.expires_at = now + ChronoDuration::hours(hours as i64);
        auth.active_sessions.clear();
        auth.global_fails = 0;
        auth.pin.clone()
    }

    pub async fn revoke_session(&self, token: &str) {
        let mut auth = self.inner.auth.write().await;
        auth.active_sessions.remove(token);
    }

    pub async fn verify_session_cookie(&self, headers: &HeaderMap) -> bool {
        self.ensure_rotation_fresh().await;
        let Some(token) = extract_cookie(headers, REMOTE_COOKIE_NAME) else {
            return false;
        };
        let auth = self.inner.auth.read().await;
        auth.active_sessions.iter().any(|valid| constant_time_eq(valid.as_bytes(), token.as_bytes()))
    }

    pub async fn unlock_with_pin(&self, client_ip: &str, candidate: &str) -> UnlockResult {
        if !self.is_enabled().await {
            return UnlockResult::Disabled;
        }
        self.ensure_rotation_fresh().await;

        let clean: String = candidate.chars().filter(|c| c.is_ascii_digit()).collect();
        let mut auth = self.inner.auth.write().await;
        let now = Utc::now();

        if let Some(rec) = auth.ip_fails.get(client_ip) {
            if let Some(until) = rec.locked_until {
                if now < until {
                    return UnlockResult::LockedOut {
                        retry_after_secs: (until - now).num_seconds().max(1),
                    };
                }
            }
        }

        if clean.len() == 6 && constant_time_eq(auth.pin.as_bytes(), clean.as_bytes()) {
            auth.ip_fails.remove(client_ip);
            let token = generate_csprng_hex(32); // 256-bit opaque token
            auth.active_sessions.insert(token.clone());
            let max_age = (auth.expires_at - now).num_seconds().max(60);
            return UnlockResult::Ok {
                token,
                max_age_secs: max_age,
            };
        }

        // Wrong PIN: record failure, enforce per-IP lockout & global auto-rotation
        auth.global_fails = auth.global_fails.saturating_add(1);
        let rec = auth.ip_fails.entry(client_ip.to_string()).or_insert(IpFailRecord {
            fails: 0,
            locked_until: None,
        });
        if rec.locked_until.map(|u| now >= u).unwrap_or(false) {
            rec.fails = 0;
            rec.locked_until = None;
        }
        rec.fails = rec.fails.saturating_add(1);
        let remaining = MAX_IP_FAILS.saturating_sub(rec.fails);
        let locked_now = if rec.fails >= MAX_IP_FAILS {
            rec.locked_until = Some(now + ChronoDuration::seconds(IP_LOCKOUT_SECS));
            true
        } else {
            false
        };

        if auth.global_fails >= GLOBAL_FAILS_FORCE_ROTATE {
            let hours = clamp_rotation_hours(auth.rotation_hours);
            auth.pin = generate_csprng_pin();
            auth.rotated_at = now;
            auth.expires_at = now + ChronoDuration::hours(hours as i64);
            auth.active_sessions.clear();
            auth.global_fails = 0;
        }

        if locked_now {
            UnlockResult::LockedOut {
                retry_after_secs: IP_LOCKOUT_SECS,
            }
        } else {
            UnlockResult::InvalidPin {
                remaining_attempts: remaining,
            }
        }
    }

    pub async fn update_config(&self, next: RemoteConfig) {
        let hours = clamp_rotation_hours(next.rotation_hours);
        let mut normalized = next;
        normalized.rotation_hours = hours;

        let was_enabled = {
            let mut g = self.inner.cfg.write().await;
            let prev = g.enabled;
            *g = normalized.clone();
            prev
        };

        {
            let mut auth = self.inner.auth.write().await;
            if auth.rotation_hours != hours {
                auth.rotation_hours = hours;
                let max_exp = Utc::now() + ChronoDuration::hours(hours as i64);
                if auth.expires_at > max_exp {
                    auth.expires_at = max_exp;
                }
            }
            if !normalized.enabled {
                auth.active_sessions.clear();
            }
        }

        if normalized.enabled && !was_enabled {
            self.start_tunnel_async();
        } else if !normalized.enabled && was_enabled {
            self.stop_tunnel().await;
        }
    }

    pub async fn snapshot(&self) -> RemoteSnapshot {
        self.ensure_rotation_fresh().await;
        let cfg = self.inner.cfg.read().await.clone();
        let auth = self.inner.auth.read().await.clone();
        let mut tunnel = self.inner.tunnel_status.read().await.clone();
        tunnel.cloudflared_installed = discover_cloudflared_bin().is_some();

        let remote_url = if !tunnel.url.is_empty() {
            format!("{}/remote", tunnel.url.trim_end_matches('/'))
        } else {
            String::new()
        };
        let qr_svg = if !remote_url.is_empty() {
            render_qr_svg(&remote_url).unwrap_or_default()
        } else {
            String::new()
        };
        let expires_in_secs = (auth.expires_at - Utc::now()).num_seconds().max(0);

        RemoteSnapshot {
            enabled: cfg.enabled,
            rotation_hours: cfg.rotation_hours,
            allow_voice_chat: cfg.allow_voice_chat,
            allow_screen_view: cfg.allow_screen_view,
            allow_device_control: cfg.allow_device_control,
            allow_shell_files: cfg.allow_shell_files,
            pin: auth.pin,
            expires_at: auth.expires_at,
            expires_in_secs,
            active_sessions: auth.active_sessions.len(),
            tunnel,
            remote_url,
            qr_svg,
        }
    }

    pub async fn expires_in_secs(&self) -> i64 {
        self.ensure_rotation_fresh().await;
        let auth = self.inner.auth.read().await;
        (auth.expires_at - Utc::now()).num_seconds().max(0)
    }

    pub async fn stop_tunnel(&self) {
        if let Ok(mut g) = self.inner.child.lock() {
            if let Some(mut c) = g.take() {
                let _ = c.kill();
                let _ = c.wait();
            }
        }
        let mut st = self.inner.tunnel_status.write().await;
        st.state = "stopped".to_string();
        st.url.clear();
        st.detail.clear();
    }

    pub fn start_tunnel_async(&self) {
        let inner = Arc::clone(&self.inner);
        tokio::spawn(async move {
            {
                let mut st = inner.tunnel_status.write().await;
                if st.state == "installing" || st.state == "starting" || st.state == "running" {
                    return;
                }
                st.state = "starting".to_string();
                st.url.clear();
                st.detail = "Checking Cloudflare Tunnel runtime…".to_string();
            }

            let bin = match discover_cloudflared_bin() {
                Some(p) => Some(p),
                None => {
                    {
                        let mut st = inner.tunnel_status.write().await;
                        st.state = "installing".to_string();
                        st.detail = "Installing cloudflared automatically (one-time, zero signup)…".to_string();
                    }
                    ensure_cloudflared_installed().await
                }
            };

            // If user toggled Remote off while installing, abort cleanly
            if !inner.cfg.read().await.enabled {
                let mut st = inner.tunnel_status.write().await;
                st.state = "stopped".to_string();
                st.detail.clear();
                return;
            }

            let Some(cf_bin) = bin else {
                let mut st = inner.tunnel_status.write().await;
                st.state = "error".to_string();
                st.detail = "Could not install cloudflared automatically. Check your internet connection and toggle again.".to_string();
                return;
            };

            {
                let mut st = inner.tunnel_status.write().await;
                st.state = "starting".to_string();
                st.cloudflared_installed = true;
                st.detail = "Opening encrypted Cloudflare HTTPS tunnel…".to_string();
            }

            // Kill any stale child first
            if let Ok(mut g) = inner.child.lock() {
                if let Some(mut old) = g.take() {
                    let _ = old.kill();
                    let _ = old.wait();
                }
            }

            let target = format!("http://127.0.0.1:{}", inner.local_port);
            let spawned = Command::new(&cf_bin)
                .args(["tunnel", "--url", &target, "--no-autoupdate"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::piped())
                .spawn();

            let mut child = match spawned {
                Ok(c) => c,
                Err(e) => {
                    let mut st = inner.tunnel_status.write().await;
                    st.state = "error".to_string();
                    st.detail = format!("Failed starting cloudflared: {e}");
                    return;
                }
            };

            let stderr = child.stderr.take();
            if let Ok(mut g) = inner.child.lock() {
                *g = Some(child);
            }

            // Read cloudflared stderr on a blocking thread to capture the live `https://*.trycloudflare.com` URL
            if let Some(err_pipe) = stderr {
                let inner_bg = Arc::clone(&inner);
                tokio::task::spawn_blocking(move || {
                    let reader = BufReader::new(err_pipe);
                    let mut found_url = false;
                    for line in reader.lines().map_while(Result::ok) {
                        if !found_url {
                            if let Some(url) = extract_trycloudflare_url(&line) {
                                found_url = true;
                                let mut st = inner_bg.tunnel_status.blocking_write();
                                st.state = "running".to_string();
                                st.url = url;
                                st.detail = "Live encrypted HTTPS tunnel".to_string();
                            }
                        }
                    }
                    // Process exited
                    let enabled = inner_bg.cfg.blocking_read().enabled;
                    let mut st = inner_bg.tunnel_status.blocking_write();
                    if enabled && st.state != "stopped" {
                        st.state = "error".to_string();
                        if st.url.is_empty() {
                            st.detail = "Cloudflare tunnel closed before assigning a URL. Toggle off and on to retry.".to_string();
                        } else {
                            st.detail = "Tunnel disconnected. Toggle off and on to reconnect.".to_string();
                        }
                        st.url.clear();
                    }
                });
            }
        });
    }
}

pub fn clamp_rotation_hours(h: u64) -> u64 {
    match h {
        1 => 1,
        6 => 6,
        _ => 3,
    }
}

/// Detects whether an HTTP request arrived via an external/tunnel host rather than local loopback.
pub fn is_remote_request(headers: &HeaderMap) -> bool {
    for h in [
        "cf-connecting-ip",
        "cf-ray",
        "x-forwarded-for",
        "x-forwarded-host",
        "x-real-ip",
        "forwarded",
    ] {
        if headers.contains_key(h) {
            return true;
        }
    }
    if let Some(host) = headers.get("host").and_then(|v| v.to_str().ok()) {
        let bare = host.split(':').next().unwrap_or("").trim().to_ascii_lowercase();
        if !bare.is_empty() && bare != "127.0.0.1" && bare != "localhost" && bare != "[::1]" {
            return true;
        }
    }
    false
}

pub fn client_ip_from_headers(headers: &HeaderMap) -> String {
    if let Some(ip) = headers.get("cf-connecting-ip").and_then(|v| v.to_str().ok()) {
        return ip.trim().to_string();
    }
    if let Some(xff) = headers.get("x-forwarded-for").and_then(|v| v.to_str().ok()) {
        if let Some(first) = xff.split(',').next() {
            return first.trim().to_string();
        }
    }
    "remote".to_string()
}

pub fn extract_cookie(headers: &HeaderMap, name: &str) -> Option<String> {
    let raw = headers.get("cookie")?.to_str().ok()?;
    for part in raw.split(';') {
        let kv = part.trim();
        if let Some((k, v)) = kv.split_once('=') {
            if k.trim() == name {
                let val = v.trim();
                if !val.is_empty() {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

fn os_random_bytes(buf: &mut [u8]) {
    if let Ok(mut f) = File::open("/dev/urandom") {
        if f.read_exact(buf).is_ok() {
            return;
        }
    }
    // Fallback mixing high-res clock if /dev/urandom is somehow unavailable
    let mut seed = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_nanos() as u64)
        .unwrap_or(0x9e3779b97f4a7c15);
    for b in buf.iter_mut() {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        *b = (seed & 0xff) as u8;
    }
}

/// Cryptographically uniform 6-digit PIN (`000000`..=`999999`) using rejection sampling from OS CSPRNG.
pub fn generate_csprng_pin() -> String {
    let limit = (u32::MAX / 1_000_000) * 1_000_000;
    loop {
        let mut bytes = [0u8; 4];
        os_random_bytes(&mut bytes);
        let val = u32::from_be_bytes(bytes);
        if val < limit {
            return format!("{:06}", val % 1_000_000);
        }
    }
}

pub fn generate_csprng_hex(num_bytes: usize) -> String {
    let mut buf = vec![0u8; num_bytes];
    os_random_bytes(&mut buf);
    let mut out = String::with_capacity(num_bytes * 2);
    for b in buf {
        out.push_str(&format!("{b:02x}"));
    }
    out
}

fn constant_time_eq(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    let mut diff = 0u8;
    for (&x, &y) in a.iter().zip(b.iter()) {
        diff |= x ^ y;
    }
    diff == 0
}

pub fn render_qr_svg(data: &str) -> Result<String, String> {
    let code = QrCode::new(data.as_bytes()).map_err(|e| e.to_string())?;
    let svg_str = code
        .render::<svg::Color>()
        .min_dimensions(180, 180)
        .quiet_zone(true)
        .dark_color(svg::Color("#0a0a0c"))
        .light_color(svg::Color("#ffffff"))
        .build();
    Ok(svg_str)
}

fn extract_trycloudflare_url(line: &str) -> Option<String> {
    let start = line.find("https://")?;
    let rest = &line[start..];
    let end = rest
        .find(|c: char| c.is_whitespace() || matches!(c, '|' | '"' | '\'' | '<' | '>'))
        .unwrap_or(rest.len());
    let candidate = rest[..end].trim_end_matches('/');
    if candidate.contains(".trycloudflare.com") {
        Some(candidate.to_string())
    } else {
        None
    }
}

pub fn discover_cloudflared_bin() -> Option<PathBuf> {
    if let Ok(home) = home_dir() {
        let local = home.join("runtime/cloudflared");
        if local.exists() {
            return Some(local);
        }
    }
    for p in ["/opt/homebrew/bin/cloudflared", "/usr/local/bin/cloudflared"] {
        if Path::new(p).exists() {
            return Some(PathBuf::from(p));
        }
    }
    Command::new("which")
        .arg("cloudflared")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| PathBuf::from(String::from_utf8_lossy(&o.stdout).trim().to_string()))
        .filter(|p| p.exists())
}

async fn ensure_cloudflared_installed() -> Option<PathBuf> {
    if let Some(p) = discover_cloudflared_bin() {
        return Some(p);
    }
    tokio::task::spawn_blocking(move || -> Option<PathBuf> {
        let root = home_dir().ok()?;
        let rt = root.join("runtime");
        let _ = std::fs::create_dir_all(&rt);

        // 1. Direct official Cloudflare macOS release tarball (fast, ~15 MB, zero Homebrew wait!)
        let arch = if cfg!(target_arch = "aarch64") { "arm64" } else { "amd64" };
        let url = format!(
            "https://github.com/cloudflare/cloudflared/releases/latest/download/cloudflared-darwin-{arch}.tgz"
        );
        let tgz = rt.join("cloudflared.tgz");
        let dl_ok = Command::new("curl")
            .args(["-sfL", &url, "-o", &tgz.to_string_lossy()])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if dl_ok {
            let untar_ok = Command::new("tar")
                .args(["-xzf", &tgz.to_string_lossy(), "-C", &rt.to_string_lossy()])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            let _ = std::fs::remove_file(&tgz);
            let bin = rt.join("cloudflared");
            if untar_ok && bin.exists() {
                let _ = Command::new("chmod").args(["+x", &bin.to_string_lossy()]).status();
                return Some(bin);
            }
        }

        // 2. Fallback to Homebrew
        if let Some(brew) = ["/opt/homebrew/bin/brew", "/usr/local/bin/brew"]
            .iter()
            .find(|p| Path::new(p).exists())
        {
            let _ = Command::new(brew)
                .args(["install", "cloudflared"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .status();
            return discover_cloudflared_bin();
        }
        None
    })
    .await
    .ok()
    .flatten()
}

/// Minimal standalone Lock Screen HTML served to unauthenticated remote visitors.
/// ZERO app scripts, ZERO user info, ZERO conversation data ever leave the server before unlock.
pub const REMOTE_LOCK_HTML: &str = r##"<!doctype html>
<html lang="en">
<head>
  <meta charset="utf-8" />
  <meta name="viewport" content="width=device-width, initial-scale=1, maximum-scale=1, user-scalable=no, viewport-fit=cover" />
  <meta name="theme-color" content="#0a0a0c" />
  <meta name="apple-mobile-web-app-capable" content="yes" />
  <meta name="apple-mobile-web-app-status-bar-style" content="black-translucent" />
  <link rel="manifest" href="/remote/manifest.webmanifest" />
  <link rel="icon" type="image/svg+xml" href="/remote/icon.svg" />
  <title>Freewill Remote</title>
  <style>
    :root { color-scheme: dark; --bg: #0a0a0c; --panel: #131317; --surface: #1b1b22; --fg: #ededf0; --muted: #8e8e98; --ease: cubic-bezier(0.22, 1, 0.36, 1); }
    * { box-sizing: border-box; -webkit-tap-highlight-color: transparent; }
    html, body { margin: 0; height: 100%; background: var(--bg); color: var(--fg); font-family: -apple-system, BlinkMacSystemFont, "SF Pro Text", sans-serif; -webkit-font-smoothing: antialiased; }
    body { display: grid; place-items: center; padding: 24px; }
    .card { width: min(360px, 100%); background: var(--panel); border-radius: 24px; padding: 34px 26px 28px; display: flex; flex-direction: column; align-items: center; text-align: center; }
    .mark { width: 42px; height: 29px; margin-bottom: 18px; color: var(--fg); }
    h1 { margin: 0 0 6px; font-size: 20px; font-weight: 600; letter-spacing: -0.025em; }
    p { margin: 0 0 24px; font-size: 13px; color: var(--muted); line-height: 1.5; }
    .pin-input {
      width: 100%; height: 54px; border: 0; border-radius: 14px; background: var(--surface); color: var(--fg);
      font-family: "SF Mono", ui-monospace, Menlo, monospace; font-size: 26px; font-weight: 600; letter-spacing: 0.32em;
      text-align: center; padding: 0 12px 0 20px; outline: none; transition: background 180ms var(--ease);
    }
    .pin-input:focus { background: #22222c; }
    .btn {
      margin-top: 14px; width: 100%; height: 46px; border: 0; border-radius: 13px; background: var(--fg); color: var(--bg);
      font-family: inherit; font-size: 14.5px; font-weight: 600; cursor: pointer;
      transition: opacity 180ms var(--ease), scale 150ms var(--ease);
    }
    .btn:active { scale: 0.98; }
    .btn:disabled { opacity: 0.4; cursor: default; }
    .msg { min-height: 20px; margin-top: 14px; font-size: 12.5px; color: #f87171; }
    .foot { margin-top: 18px; font-size: 11.5px; color: var(--muted); }
  </style>
</head>
<body>
  <main class="card">
    <svg class="mark" viewBox="0 0 64 44" fill="none" aria-hidden="true">
      <path d="M5.00 22.00 C5.75 21.65 8.00 21.08 9.50 19.93 C11.00 18.77 12.50 16.61 14.00 15.07 C15.50 13.53 17.00 11.53 18.50 10.69 C20.00 9.84 21.50 9.40 23.00 10.00 C24.50 10.60 26.00 12.27 27.50 14.27 C29.00 16.27 30.50 19.42 32.00 22.00 C33.50 24.58 35.00 27.73 36.50 29.73 C38.00 31.73 39.50 33.40 41.00 34.00 C42.50 34.60 44.00 34.16 45.50 33.31 C47.00 32.47 48.50 30.47 50.00 28.93 C51.50 27.39 53.00 25.23 54.50 24.07 C56.00 22.92 58.25 22.35 59.00 22.00" stroke="currentColor" stroke-width="5.0" stroke-linecap="round" stroke-linejoin="round"/>
      <path d="M5.00 22.00 C5.75 22.35 8.00 22.92 9.50 24.07 C11.00 25.23 12.50 27.39 14.00 28.93 C15.50 30.47 17.00 32.47 18.50 33.31 C20.00 34.16 21.50 34.60 23.00 34.00 C24.50 33.40 26.00 31.73 27.50 29.73 C29.00 27.73 30.50 24.58 32.00 22.00 C33.50 19.42 35.00 16.27 36.50 14.27 C38.00 12.27 39.50 10.60 41.00 10.00 C42.50 9.40 44.00 9.84 45.50 10.69 C47.00 11.53 48.50 13.53 50.00 15.07 C51.50 16.61 53.00 18.77 54.50 19.93 C56.00 21.08 58.25 21.65 59.00 22.00" stroke="currentColor" stroke-opacity="0.5" stroke-width="5.0" stroke-linecap="round" stroke-linejoin="round"/>
    </svg>
    <h1>Unlock Freewill</h1>
    <p>Enter the 6-digit security key shown in Settings → Remote on your Mac.</p>
    <input id="pin" class="pin-input" type="tel" inputmode="numeric" pattern="[0-9]*" maxlength="6" autocomplete="one-time-code" placeholder="••••••" autofocus />
    <button id="go" class="btn" type="button" disabled>Unlock Remote</button>
    <div id="msg" class="msg" role="alert"></div>
    <div class="foot">Protected by rotating session key</div>
  </main>
  <script>
    const pin = document.getElementById('pin');
    const go = document.getElementById('go');
    const msg = document.getElementById('msg');
    async function submit() {
      const code = pin.value.replace(/\D/g, '').slice(0, 6);
      if (code.length !== 6) return;
      go.disabled = true;
      msg.textContent = '';
      try {
        const r = await fetch('/api/remote/unlock', {
          method: 'POST',
          headers: { 'Content-Type': 'application/json' },
          body: JSON.stringify({ pin: code })
        });
        const d = await r.json().catch(() => ({}));
        if (r.ok && d.ok) {
          location.replace('/remote');
          return;
        }
        msg.textContent = d.error || 'Incorrect key.';
        pin.value = '';
        pin.focus();
      } catch (_) {
        msg.textContent = 'Connection error. Try again.';
      }
      go.disabled = pin.value.replace(/\D/g, '').length !== 6;
    }
    pin.addEventListener('input', () => {
      const digits = pin.value.replace(/\D/g, '').slice(0, 6);
      if (pin.value !== digits) pin.value = digits;
      go.disabled = digits.length !== 6;
      if (digits.length === 6) submit();
    });
    pin.addEventListener('keydown', (e) => { if (e.key === 'Enter') submit(); });
    go.onclick = submit;
  </script>
</body>
</html>"##;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn csprng_pin_is_six_digits_and_varied() {
        let a = generate_csprng_pin();
        let b = generate_csprng_pin();
        assert_eq!(a.len(), 6);
        assert!(a.chars().all(|c| c.is_ascii_digit()));
        assert_ne!(a, b);
    }

    #[test]
    fn detects_remote_headers() {
        let mut local = HeaderMap::new();
        local.insert("host", "127.0.0.1:3777".parse().unwrap());
        assert!(!is_remote_request(&local));

        let mut cf = HeaderMap::new();
        cf.insert("host", "127.0.0.1:3777".parse().unwrap());
        cf.insert("cf-connecting-ip", "203.0.113.5".parse().unwrap());
        assert!(is_remote_request(&cf));
    }

    #[test]
    fn qr_svg_renders_cleanly() {
        let svg = render_qr_svg("https://demo-test.trycloudflare.com/remote").unwrap();
        assert!(svg.contains("<svg"));
        assert!(svg.contains("</svg>"));
    }

    #[tokio::test]
    async fn lockout_and_rotation_invalidate_sessions() {
        let mut cfg = RemoteConfig::default();
        cfg.enabled = true;
        let mgr = RemoteManager::new(cfg, 3777);
        let snap = mgr.snapshot().await;

        // 5 bad tries trigger lockout
        for i in 0..4 {
            match mgr.unlock_with_pin("1.2.3.4", "000000").await {
                UnlockResult::InvalidPin { remaining_attempts } => assert_eq!(remaining_attempts, 4 - i),
                other => panic!("expected InvalidPin, got {other:?}"),
            }
        }
        assert!(matches!(
            mgr.unlock_with_pin("1.2.3.4", "000000").await,
            UnlockResult::LockedOut { .. }
        ));

        // Valid unlock from another IP works, then rotation invalidates it immediately
        let token = match mgr.unlock_with_pin("5.6.7.8", &snap.pin).await {
            UnlockResult::Ok { token, .. } => token,
            other => panic!("expected Ok, got {other:?}"),
        };
        let mut hdrs = HeaderMap::new();
        hdrs.insert("cookie", format!("{REMOTE_COOKIE_NAME}={token}").parse().unwrap());
        assert!(mgr.verify_session_cookie(&hdrs).await);

        let _ = mgr.rotate_key_now().await;
        assert!(!mgr.verify_session_cookie(&hdrs).await);
    }
}
