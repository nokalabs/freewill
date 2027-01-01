use crate::agents::AgentRegistry;
use crate::aiplug::AiplugClient;
use crate::config::{load_config, load_memory_bundle, save_config, Config, RemoteConfig};
use crate::conversations;
use crate::engine::{AgentSession, GatePolicy, StreamEvent, TurnChannel, DEFAULT_SYSTEM_PROMPT};
use crate::gatekeeper::ApprovalHub;
use crate::hardware::SystemProfile;
use crate::memory;
use crate::offline_models::{
    self, OfflinePullStatus, OFFLINE_MODEL_CATALOG,
};
use crate::pulse;
use crate::remote::{self, RemoteManager, UnlockResult, REMOTE_COOKIE_NAME, REMOTE_LOCK_HTML};
use crate::tools::{ToolScope, TOOL_CATALOG};
use crate::updater::UpdateManager;
use crate::voice::{is_voice_installed, VoiceEngine, VOICE_CATALOG};
use anyhow::Result;
use axum::{
    body::Body,
    extract::{Multipart, Path, State},
    http::{header, HeaderMap, Request, StatusCode},
    middleware::{self, Next},
    response::{
        sse::{Event, KeepAlive, Sse},
        Html, IntoResponse, Redirect, Response,
    },
    routing::{delete, get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::convert::Infallible;
use std::process::{Child, Command, Stdio};
use std::sync::{Arc, Mutex as StdMutex};
use tokio::sync::{mpsc, Mutex, RwLock};
use tokio::time::{sleep, Duration};
use tokio_stream::wrappers::ReceiverStream;

const UI_HTML: &str = include_str!("ui.html");
const REMOTE_UI_HTML: &str = include_str!("remote_ui.html");
const REMOTE_ICON_SVG: &str = include_str!("../assets/freewill-logo.svg");
const MARKED_JS: &str = include_str!("vendor_marked.js");

pub type SharedAgent = Arc<Mutex<AgentSession>>;

/// Manages a background `caffeinate -s` child process on macOS so the Mac can stay awake
/// on AC power / closed lid when the user enables "Keep Mac awake" in Advanced settings.
#[derive(Clone)]
pub struct KeepAwakeHandle {
    child: Arc<StdMutex<Option<Child>>>,
}

impl KeepAwakeHandle {
    pub fn new() -> Self {
        Self {
            child: Arc::new(StdMutex::new(None)),
        }
    }

    pub fn set(&self, enabled: bool) {
        let Ok(mut guard) = self.child.lock() else { return };
        if enabled {
            if let Some(c) = guard.as_mut() {
                if c.try_wait().ok().flatten().is_none() {
                    return; // already running
                }
            }
            if let Ok(proc) = Command::new("caffeinate")
                .args(["-s"])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn()
            {
                *guard = Some(proc);
            }
        } else if let Some(mut c) = guard.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }

    pub fn is_active(&self) -> bool {
        let Ok(mut guard) = self.child.lock() else { return false };
        if let Some(c) = guard.as_mut() {
            if c.try_wait().ok().flatten().is_none() {
                return true;
            }
            *guard = None;
        }
        false
    }
}

#[derive(Clone)]
pub struct AppState {
    pub cfg: Arc<RwLock<Config>>,
    pub system: SystemProfile,
    pub agent: SharedAgent,
    pub remote_agent: SharedAgent,
    pub agents: AgentRegistry,
    pub approvals: ApprovalHub,
    pub voice: VoiceEngine,
    pub keep_awake: KeepAwakeHandle,
    pub pulse_tx: mpsc::Sender<pulse::PulseTrigger>,
    pub offline_pull: Arc<RwLock<OfflinePullStatus>>,
    pub remote: RemoteManager,
    pub updater: UpdateManager,
}

#[derive(Deserialize)]
struct RemoteUnlockReq {
    pin: String,
}

#[derive(Deserialize)]
struct RemoteConfigReq {
    enabled: bool,
    #[serde(default = "default_rot_h")]
    rotation_hours: u64,
    #[serde(default = "default_true")]
    allow_voice_chat: bool,
    #[serde(default = "default_true")]
    allow_screen_view: bool,
    #[serde(default)]
    allow_device_control: bool,
    #[serde(default)]
    allow_shell_files: bool,
}

fn default_rot_h() -> u64 {
    3
}
fn default_true() -> bool {
    true
}

#[derive(Deserialize)]
struct OfflineSelectReq {
    model: String,
    #[serde(default)]
    download_only: bool,
}

#[derive(Deserialize)]
struct ChatReq {
    #[serde(default)]
    conversation_id: Option<String>,
    message: String,
    #[serde(default)]
    speak: bool,
}

#[derive(Serialize)]
struct ChatResp {
    reply: Option<String>,
    transcript: Option<String>,
    error: Option<String>,
}

#[derive(Deserialize)]
struct ArchiveReq {
    archived: bool,
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct AiplugModelReq {
    provider: String,
    #[serde(default)]
    api_key: String,
    #[serde(default)]
    model: String,
    /// Make this provider the active one (default). Adding or editing a spare provider passes false.
    #[serde(default = "yes")]
    activate: bool,
}

#[derive(Deserialize)]
struct AiplugRemoveReq {
    provider: String,
}

#[derive(Deserialize, Default)]
struct CreateConvReq {
    #[serde(default)]
    kind: Option<String>,
}

#[derive(Deserialize)]
struct AdvancedSettingsReq {
    #[serde(default)]
    system_prompt: Option<String>,
    #[serde(default)]
    keep_awake: Option<bool>,
    #[serde(default)]
    chat_thinking: Option<bool>,
}

#[derive(Deserialize)]
struct MemoryEntryReq {
    #[serde(default)]
    date: Option<String>,
    #[serde(default)]
    title: String,
    #[serde(default)]
    content: String,
    #[serde(default)]
    tags: Vec<String>,
    #[serde(default)]
    tier: Option<String>,
}

#[derive(Deserialize)]
struct DecisionReq {
    approved: bool,
}

#[derive(Deserialize)]
struct SpeakPromptReq {
    text: String,
}

#[derive(Deserialize)]
struct MacPermReq {
    kind: String,
}

#[derive(Deserialize)]
struct AutopilotReq {
    enabled: bool,
}

#[derive(Deserialize)]
struct GeneralSettingsReq {
    user_name: String,
    #[serde(default)]
    monitor_name: String,
    #[serde(default)]
    complete_onboarding: bool,
}

#[derive(Deserialize)]
struct VoiceSettingsReq {
    voice_id: String,
    tts_speed: f32,
    #[serde(default)]
    wake_phrase: String,
    #[serde(default)]
    wake_enabled: Option<bool>,
    #[serde(default)]
    download_assets: bool,
    #[serde(default)]
    download_only: bool,
}

#[derive(Deserialize)]
struct OrbPositionReq {
    orb_position: String,
}

#[derive(Deserialize)]
struct OfflineDeleteReq {
    model: String,
}

#[derive(Deserialize)]
struct VoiceDeleteReq {
    voice_id: String,
}

#[derive(Deserialize)]
struct SpeechPackReq {
    pack_id: String,
    #[serde(default = "default_true")]
    enable_on_complete: bool,
}

#[derive(Deserialize)]
struct SpeechAutoDetectReq {
    enabled: bool,
}

#[derive(Deserialize)]
struct TelegramSettingsReq {
    bot_token: String,
    allowed_chat_id: Option<i64>,
}

#[derive(Deserialize)]
struct SpawnAgentReq {
    name: String,
    role: String,
    task: String,
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(|| async { Html(UI_HTML) }))
        .route("/remote", get(|| async { Html(REMOTE_UI_HTML) }))
        .route(
            "/remote/manifest.webmanifest",
            get(|| async {
                let mut headers = HeaderMap::new();
                headers.insert(
                    header::CONTENT_TYPE,
                    "application/manifest+json; charset=utf-8".parse().unwrap(),
                );
                let manifest = json!({
                    "name": "Freewill Remote",
                    "short_name": "Freewill",
                    "start_url": "/remote",
                    "scope": "/",
                    "display": "standalone",
                    "background_color": "#0a0a0c",
                    "theme_color": "#0a0a0c",
                    "icons": [{
                        "src": "/remote/icon.svg",
                        "sizes": "any",
                        "type": "image/svg+xml",
                        "purpose": "any maskable"
                    }]
                });
                (headers, manifest.to_string())
            }),
        )
        .route(
            "/remote/icon.svg",
            get(|| async {
                let mut headers = HeaderMap::new();
                headers.insert(header::CONTENT_TYPE, "image/svg+xml".parse().unwrap());
                (headers, REMOTE_ICON_SVG)
            }),
        )
        .route(
            "/api/remote/state",
            get(|State(st): State<AppState>| async move { Json(st.remote.snapshot().await) }),
        )
        .route(
            "/api/remote/config",
            post(|State(st): State<AppState>, Json(req): Json<RemoteConfigReq>| async move {
                let next = RemoteConfig {
                    enabled: req.enabled,
                    rotation_hours: remote::clamp_rotation_hours(req.rotation_hours),
                    allow_voice_chat: req.allow_voice_chat,
                    allow_screen_view: req.allow_screen_view,
                    allow_device_control: req.allow_device_control,
                    allow_shell_files: req.allow_shell_files,
                };
                let mut disk_cfg = load_config().unwrap_or_default();
                disk_cfg.remote = next.clone();
                let _ = save_config(&disk_cfg);
                {
                    let mut g = st.cfg.write().await;
                    g.remote = next.clone();
                }
                st.remote.update_config(next).await;
                Json(st.remote.snapshot().await)
            }),
        )
        .route(
            "/api/remote/rotate",
            post(|State(st): State<AppState>| async move {
                let _ = st.remote.rotate_key_now().await;
                Json(st.remote.snapshot().await)
            }),
        )
        .route(
            "/api/remote/reconnect",
            post(|State(st): State<AppState>| async move {
                st.remote.reconnect_tunnel().await;
                Json(st.remote.snapshot().await)
            }),
        )
        .route(
            "/api/updates/state",
            get(|State(st): State<AppState>| async move {
                Json(st.updater.snapshot().await)
            }),
        )
        .route(
            "/api/updates/check",
            post(|State(st): State<AppState>| async move {
                Json(st.updater.check_now(false).await)
            }),
        )
        .route(
            "/api/updates/install",
            post(|State(st): State<AppState>| async move {
                Json(st.updater.start_install().await)
            }),
        )
        .route(
            "/api/remote/unlock",
            post(|State(st): State<AppState>, headers: HeaderMap, Json(req): Json<RemoteUnlockReq>| async move {
                let ip = remote::client_ip_from_headers(&headers);
                match st.remote.unlock_with_pin(&ip, &req.pin).await {
                    UnlockResult::Ok { token, max_age_secs } => {
                        let secure_attr = if remote::is_remote_request(&headers) { "; Secure" } else { "" };
                        let cookie = format!(
                            "{REMOTE_COOKIE_NAME}={token}; HttpOnly{secure_attr}; SameSite=Strict; Path=/; Max-Age={max_age_secs}"
                        );
                        let mut resp_headers = HeaderMap::new();
                        if let Ok(hv) = cookie.parse() {
                            resp_headers.insert(header::SET_COOKIE, hv);
                        }
                        (StatusCode::OK, resp_headers, Json(json!({ "ok": true }))).into_response()
                    }
                    UnlockResult::InvalidPin { remaining_attempts } => (
                        StatusCode::UNAUTHORIZED,
                        Json(json!({
                            "ok": false,
                            "error": format!("Invalid key ({remaining_attempts} attempts left).")
                        })),
                    )
                        .into_response(),
                    UnlockResult::LockedOut { retry_after_secs } => (
                        StatusCode::TOO_MANY_REQUESTS,
                        Json(json!({
                            "ok": false,
                            "error": format!("Too many attempts. Locked for {} min.", (retry_after_secs + 59) / 60)
                        })),
                    )
                        .into_response(),
                    UnlockResult::Disabled => (
                        StatusCode::FORBIDDEN,
                        Json(json!({ "ok": false, "error": "Remote access is disabled on this Mac." })),
                    )
                        .into_response(),
                }
            }),
        )
        .route(
            "/api/remote/logout",
            post(|State(st): State<AppState>, headers: HeaderMap| async move {
                if let Some(tok) = remote::extract_cookie(&headers, REMOTE_COOKIE_NAME) {
                    st.remote.revoke_session(&tok).await;
                }
                let mut resp_headers = HeaderMap::new();
                if let Ok(hv) = format!("{REMOTE_COOKIE_NAME}=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0").parse() {
                    resp_headers.insert(header::SET_COOKIE, hv);
                }
                (StatusCode::OK, resp_headers, Json(json!({ "ok": true }))).into_response()
            }),
        )
        .route(
            "/api/remote/capabilities",
            get(|State(st): State<AppState>| async move {
                let cfg = st.cfg.read().await.clone();
                let rcfg = st.remote.config().await;
                let voice_ready = st.voice.is_ready().await;
                let expires_in_secs = st.remote.expires_in_secs().await;
                Json(json!({
                    "monitor_name": cfg.effective_monitor_name(),
                    "allow_voice_chat": rcfg.allow_voice_chat,
                    "allow_screen_view": rcfg.allow_screen_view,
                    "allow_device_control": rcfg.allow_device_control,
                    "allow_shell_files": rcfg.allow_shell_files,
                    "voice_ready": voice_ready,
                    "expires_in_secs": expires_in_secs,
                }))
            }),
        )
        .route(
            "/api/remote/screen",
            get(|| async move {
                let http = reqwest::Client::builder()
                    .timeout(Duration::from_secs(6))
                    .build()
                    .unwrap_or_default();
                let png = match http.get("http://127.0.0.1:3778/screenshot").send().await {
                    Ok(r) if r.status().is_success() => r.bytes().await.ok().map(|b| b.to_vec()),
                    _ => None,
                };
                let png = match png {
                    Some(b) if b.len() > 100 => Some(b),
                    _ => {
                        let tmp = std::env::temp_dir().join(format!("fw_rem_shot_{}.png", chrono::Utc::now().timestamp_millis()));
                        let ok = Command::new("/usr/sbin/screencapture")
                            .args(["-x", "-m", &tmp.to_string_lossy()])
                            .status()
                            .map(|s| s.success())
                            .unwrap_or(false);
                        let data = if ok { std::fs::read(&tmp).ok() } else { None };
                        let _ = std::fs::remove_file(&tmp);
                        data.filter(|b| b.len() > 100)
                    }
                };
                match png {
                    Some(bytes) => {
                        let mut headers = HeaderMap::new();
                        headers.insert(header::CONTENT_TYPE, "image/png".parse().unwrap());
                        headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
                        (StatusCode::OK, headers, bytes).into_response()
                    }
                    None => (StatusCode::SERVICE_UNAVAILABLE, "Screen capture unavailable").into_response(),
                }
            }),
        )
        .route(
            "/api/screen/preview",
            get(|| async move {
                let path = match crate::config::home_dir() {
                    Ok(r) => r.join("runtime").join("screen_preview.png"),
                    Err(_) => return (StatusCode::NOT_FOUND, "Preview not found").into_response(),
                };
                match std::fs::read(&path) {
                    Ok(bytes) if bytes.len() > 64 => {
                        let mut headers = HeaderMap::new();
                        headers.insert(header::CONTENT_TYPE, "image/png".parse().unwrap());
                        headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
                        (StatusCode::OK, headers, bytes).into_response()
                    }
                    _ => (StatusCode::NOT_FOUND, "Preview not found").into_response(),
                }
            }),
        )
        .route(
            "/vendor/marked.min.js",
            get(|| async {
                let mut headers = HeaderMap::new();
                headers.insert(
                    header::CONTENT_TYPE,
                    "application/javascript; charset=utf-8".parse().unwrap(),
                );
                (headers, MARKED_JS).into_response()
            }),
        )
        .route("/healthz", get(|| async { Json(json!({ "ok": true })) }))
        .route(
            "/api/conversations",
            get(|State(st): State<AppState>| async move {
                let mut list = conversations::list_conversations().unwrap_or_default();
                if !list.iter().any(|c| !c.archived && c.kind == "chat") {
                    let cfg = st.cfg.read().await.clone();
                    let greeting = cfg.initial_greeting();
                    if let Ok(c) = conversations::create_conversation(
                        Some("New conversation"),
                        "chat",
                        Some(&greeting),
                    ) {
                        list.insert(
                            0,
                            conversations::ConversationMeta {
                                id: c.id,
                                title: c.title,
                                kind: c.kind,
                                platform: c.platform,
                                updated_at: c.updated_at,
                                turn_count: c.turns.len(),
                                user_turns: 0,
                                archived: false,
                                has_summary: false,
                                needs_summary: false,
                            },
                        );
                    }
                }
                Json(list)
            }),
        )
        .route(
            "/api/conversations",
            post(|State(st): State<AppState>, body: Option<Json<CreateConvReq>>| async move {
                let kind = body
                    .and_then(|Json(b)| b.kind)
                    .unwrap_or_else(|| "chat".to_string());
                let cfg = st.cfg.read().await.clone();
                let greeting = if kind == "voice" {
                    None
                } else {
                    Some(cfg.initial_greeting())
                };
                match conversations::create_conversation(None, &kind, greeting.as_deref()) {
                    Ok(c) => Json(json!(c)),
                    Err(e) => Json(json!({ "error": e.to_string() })),
                }
            }),
        )
        .route(
            "/api/conversations/{id}",
            get(|Path(id): Path<String>| async move {
                match conversations::load_conversation(&id) {
                    Ok(c) => Json(json!(c)),
                    Err(e) => Json(json!({ "error": e.to_string() })),
                }
            }),
        )
        .route(
            "/api/conversations/{id}/archive",
            post(|Path(id): Path<String>, Json(req): Json<ArchiveReq>| async move {
                let ok = conversations::set_archived(&id, req.archived).unwrap_or(false);
                Json(json!({ "ok": ok }))
            }),
        )
        .route(
            "/api/conversations/{id}",
            delete(|Path(id): Path<String>| async move {
                let ok = conversations::delete_conversation(&id).unwrap_or(false);
                Json(json!({ "deleted": ok }))
            }),
        )
        .route(
            "/api/runtime",
            get(|State(st): State<AppState>| async move {
                let cfg = st.cfg.read().await.clone();
                // NEVER lock `st.agent` here — active LLM/tool turns must never stall the UI or Settings!
                let client = AiplugClient::from_config(&cfg);
                let (aiplug_info, vst, dl_status, speech_dl) = tokio::join!(
                    client.runtime_info(),
                    st.voice.current_settings(),
                    st.voice.download_progress(),
                    st.voice.asr.download_progress(),
                );
                let transports = list_aiplug_transports(&cfg);
                let voice_ready = !vst.voice_id.trim().is_empty() && is_voice_installed(&vst.voice_id);

                let best_voice = "aria_en";

                let voices: Vec<Value> = VOICE_CATALOG
                    .iter()
                    .map(|v| {
                        let (supported, reason) = st.system.supports(
                            v.min_ram_gb,
                            v.min_disk_gb,
                            v.requires_apple_silicon,
                        );
                        let is_downloading =
                            dl_status.state == "downloading" && dl_status.target_voice == v.id;
                        let installed = !is_downloading && is_voice_installed(v.id);
                        json!({
                            "id": v.id,
                            "label": v.label,
                            "engine": v.engine,
                            "hf_repo": v.hf_repo,
                            "languages": v.languages,
                            "gender": v.gender,
                            "tier": v.tier,
                            "supports_hindi": v.supports_hindi,
                            "traits": v.traits,
                            "size_label": v.size_label,
                            "min_ram_gb": v.min_ram_gb,
                            "installed": installed,
                            "downloading": is_downloading,
                            "recommended": v.id == best_voice,
                            "supported": supported,
                            "disabled_reason": reason,
                        })
                    })
                    .collect();

                let (enabled_speech_packs, speech_auto_detect) =
                    st.voice.asr.current_preferences().await;
                let speech_packs: Vec<Value> = crate::asr::SPEECH_PACKS
                    .iter()
                    .map(|p| {
                        let is_dl =
                            speech_dl.state == "downloading" && speech_dl.target_pack == p.id;
                        let installed = !is_dl && crate::asr::is_pack_installed(p.id);
                        let enabled = installed && enabled_speech_packs.iter().any(|x| x == p.id);
                        json!({
                            "id": p.id,
                            "label": p.label,
                            "languages_label": p.languages_label,
                            "primary_lang": p.primary_lang,
                            "codes": p.codes,
                            "size_label": p.size_label,
                            "recommended": p.recommended,
                            "installed": installed,
                            "enabled": enabled,
                            "downloading": is_dl,
                        })
                    })
                    .collect();

                let tool_catalog: Vec<Value> = TOOL_CATALOG
                    .iter()
                    .map(|t| {
                        let scope = match t.scope {
                            ToolScope::MonitorOnly => "monitor",
                            ToolScope::Shared => "shared",
                            ToolScope::AgentOnly => "agent",
                        };
                        json!({
                            "name": t.name,
                            "scope": scope,
                            "summary": t.summary,
                        })
                    })
                    .collect();

                Json(json!({
                    "onboarded": cfg.onboarded,
                    "user_name": cfg.user_name,
                    "monitor_name": cfg.effective_monitor_name(),
                    "wake_enabled": cfg.wake_enabled,
                    "wake_phrase": cfg.wake_phrase,
                    "keep_awake": cfg.keep_awake,
                    "keep_awake_active": st.keep_awake.is_active(),
                    "chat_thinking": cfg.chat_thinking,
                    "system_prompt": cfg.system_prompt.clone().unwrap_or_default(),
                    "default_system_prompt": DEFAULT_SYSTEM_PROMPT,
                    "tool_catalog": tool_catalog,
                    "auto_allow": st.approvals.is_autopilot(),
                    "system": st.system,
                    "aiplug": aiplug_info,
                    "aiplug_transports": transports,
                    "stt": st.voice.local_model_label(),
                    "voice_id": vst.voice_id,
                    "voice_ready": voice_ready,
                    "tts_speed": vst.speed,
                    "orb_position": cfg.orb_position,
                    "voices": voices,
                    "download": dl_status,
                    "speech_packs": speech_packs,
                    "speech_auto_detect": speech_auto_detect,
                    "speech_lid_installed": crate::asr::is_lid_installed(),
                    "speech_download": speech_dl,
                    "telegram_configured": cfg.telegram.bot_token.is_some(),
                    "telegram_chat_id": cfg.telegram.allowed_chat_id,
                    "mcp_count": cfg.mcp_servers.len(),
                    "mcp_servers": cfg.mcp_servers.iter().map(|m| json!({
                        "name": m.name,
                        "command": m.command,
                    })).collect::<Vec<_>>(),
                }))
            }),
        )
        .route(
            "/api/offline-models/state",
            get(|State(st): State<AppState>| async move {
                let cfg = st.cfg.read().await.clone();
                let ollama_installed = offline_models::discover_ollama_bin().is_some();
                let ollama_running = offline_models::is_ollama_running().await;
                let installed_set = if ollama_running {
                    offline_models::list_installed_models().await
                } else {
                    std::collections::HashSet::new()
                };
                let dl = st.offline_pull.read().await.clone();
                let transports = tokio::task::spawn_blocking(move || list_aiplug_transports(&cfg))
                    .await
                    .unwrap_or_else(|_| json!([]));
                let active_ollama_model = transports
                    .as_array()
                    .and_then(|arr| {
                        arr.iter().find(|t| {
                            t.get("name").and_then(|n| n.as_str()) == Some("ollama")
                                && t.get("active").and_then(|a| a.as_str()) == Some("*")
                        })
                    })
                    .and_then(|t| t.get("model").and_then(|m| m.as_str()))
                    .unwrap_or("")
                    .to_string();

                // Realistic local-speed recommendations leaving headroom for macOS + Whisper + TTS:
                // <16 GB -> 2B Fast, 16-23 GB -> 4B Balanced, 24+ GB -> 8B Pro
                let best_offline = if st.system.ram_gb >= 24 && st.system.supports(16, 8, false).0 {
                    "qwen3-vl:8b-instruct"
                } else if st.system.ram_gb >= 16 && st.system.supports(12, 5, false).0 {
                    "qwen3-vl:4b-instruct"
                } else {
                    "qwen3-vl:2b-instruct"
                };

                let models: Vec<Value> = OFFLINE_MODEL_CATALOG
                    .iter()
                    .map(|m| {
                        let (supported, reason) = st.system.supports(m.min_ram_gb, m.min_disk_gb, false);
                        let is_dl = dl.state == "downloading" && dl.target_model == m.id;
                        let installed = !is_dl && installed_set.contains(m.id);
                        json!({
                            "id": m.id,
                            "label": m.label,
                            "size_label": m.size_label,
                            "min_ram_gb": m.min_ram_gb,
                            "traits": m.traits,
                            "capabilities": m.capabilities,
                            "installed": installed,
                            "downloading": is_dl,
                            "active": active_ollama_model == m.id && installed,
                            "recommended": m.id == best_offline,
                            "supported": supported,
                            "disabled_reason": reason,
                        })
                    })
                    .collect();

                Json(json!({
                    "ollama_installed": ollama_installed,
                    "ollama_running": ollama_running,
                    "active_model": active_ollama_model,
                    "download": dl,
                    "models": models,
                }))
            }),
        )
        .route(
            "/api/offline-models/progress",
            get(|State(st): State<AppState>| async move {
                Json(st.offline_pull.read().await.clone())
            }),
        )
        .route(
            "/api/offline-models/delete",
            post(|State(st): State<AppState>, Json(req): Json<OfflineDeleteReq>| async move {
                let model = req.model.trim().to_string();
                if model.is_empty() {
                    return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "Missing model" }))).into_response();
                }
                let dl = st.offline_pull.read().await.clone();
                if dl.state == "downloading" && dl.target_model == model {
                    return (StatusCode::CONFLICT, Json(json!({ "ok": false, "error": "Model is currently downloading" }))).into_response();
                }
                let cfg = st.cfg.read().await.clone();
                let transports = tokio::task::spawn_blocking(move || list_aiplug_transports(&cfg))
                    .await
                    .unwrap_or_else(|_| json!([]));
                let active_ollama_model = transports
                    .as_array()
                    .and_then(|arr| {
                        arr.iter().find(|t| {
                            t.get("name").and_then(|n| n.as_str()) == Some("ollama")
                                && t.get("active").and_then(|a| a.as_str()) == Some("*")
                        })
                    })
                    .and_then(|t| t.get("model").and_then(|m| m.as_str()))
                    .unwrap_or("");
                if active_ollama_model == model {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "ok": false, "error": "Cannot delete the currently active model. Switch to another model first." })),
                    )
                        .into_response();
                }
                match offline_models::delete_offline_model(&model).await {
                    Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))).into_response(),
                    Err(e) => (StatusCode::INTERNAL_SERVER_ERROR, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
                }
            }),
        )
        .route(
            "/api/voice/delete",
            post(|State(st): State<AppState>, Json(req): Json<VoiceDeleteReq>| async move {
                let vid = req.voice_id.trim().to_string();
                if vid.is_empty() {
                    return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "Missing voice_id" }))).into_response();
                }
                let dl = st.voice.download_progress().await;
                if dl.state == "downloading" && dl.target_voice == vid {
                    return (StatusCode::CONFLICT, Json(json!({ "ok": false, "error": "Voice model is currently downloading" }))).into_response();
                }
                let active_vid = st.cfg.read().await.voice_id.clone();
                if active_vid.trim() == vid {
                    return (
                        StatusCode::BAD_REQUEST,
                        Json(json!({ "ok": false, "error": "Cannot delete the currently active voice. Switch to another voice or Text only first." })),
                    )
                        .into_response();
                }
                let res = tokio::task::spawn_blocking(move || crate::voice::delete_voice_assets(&vid, &active_vid))
                    .await
                    .unwrap_or_else(|e| Err(anyhow::anyhow!(e.to_string())));
                match res {
                    Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))).into_response(),
                    Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
                }
            }),
        )
        .route(
            "/api/speech/progress",
            get(|State(st): State<AppState>| async move {
                Json(st.voice.asr.download_progress().await)
            }),
        )
        .route(
            "/api/speech/download",
            post(|State(st): State<AppState>, Json(req): Json<SpeechPackReq>| async move {
                let pid = req.pack_id.trim().to_string();
                if crate::asr::pack_by_id(&pid).is_none() {
                    return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "Unknown speech pack" }))).into_response();
                }
                if crate::asr::is_pack_installed(&pid) {
                    return (StatusCode::OK, Json(json!({ "ok": true, "downloading": false }))).into_response();
                }
                st.voice.asr.start_pack_download(pid, Arc::clone(&st.cfg), req.enable_on_complete);
                (StatusCode::OK, Json(json!({ "ok": true, "downloading": true }))).into_response()
            }),
        )
        .route(
            "/api/speech/toggle",
            post(|State(st): State<AppState>, Json(req): Json<SpeechPackReq>| async move {
                let pid = req.pack_id.trim().to_string();
                if crate::asr::pack_by_id(&pid).is_none() {
                    return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "Unknown speech pack" }))).into_response();
                }
                if !crate::asr::is_pack_installed(&pid) {
                    return (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": "Download this language pack first." }))).into_response();
                }
                let mut disk_cfg = load_config().unwrap_or_default();
                let mut packs = disk_cfg.speech_packs.clone();
                if let Some(idx) = packs.iter().position(|x| x == &pid) {
                    if packs.len() <= 1 && !disk_cfg.speech_auto_detect {
                        return (
                            StatusCode::BAD_REQUEST,
                            Json(json!({ "ok": false, "error": "Keep at least one speech language pack enabled (or enable Auto-detect)." })),
                        )
                            .into_response();
                    }
                    packs.remove(idx);
                } else {
                    packs.push(pid);
                }
                disk_cfg.speech_packs = packs.clone();
                let auto_detect = disk_cfg.speech_auto_detect;
                let _ = save_config(&disk_cfg);
                *st.cfg.write().await = disk_cfg;
                st.voice.asr.update_preferences(packs.clone(), auto_detect).await;
                (StatusCode::OK, Json(json!({ "ok": true, "speech_packs": packs }))).into_response()
            }),
        )
        .route(
            "/api/speech/auto-detect",
            post(|State(st): State<AppState>, Json(req): Json<SpeechAutoDetectReq>| async move {
                let mut disk_cfg = load_config().unwrap_or_default();
                disk_cfg.speech_auto_detect = req.enabled;
                let packs = disk_cfg.speech_packs.clone();
                let _ = save_config(&disk_cfg);
                *st.cfg.write().await = disk_cfg;
                st.voice.asr.update_preferences(packs, req.enabled).await;
                Json(json!({ "ok": true, "speech_auto_detect": req.enabled }))
            }),
        )
        .route(
            "/api/speech/delete",
            post(|State(st): State<AppState>, Json(req): Json<SpeechPackReq>| async move {
                let pid = req.pack_id.trim().to_string();
                let dl = st.voice.asr.download_progress().await;
                if dl.state == "downloading" && dl.target_pack == pid {
                    return (StatusCode::CONFLICT, Json(json!({ "ok": false, "error": "Language pack is currently downloading." }))).into_response();
                }
                match st.voice.asr.delete_pack(&pid).await {
                    Ok(()) => (StatusCode::OK, Json(json!({ "ok": true }))).into_response(),
                    Err(e) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": e.to_string() }))).into_response(),
                }
            }),
        )
        .route(
            "/api/offline-models/select",
            post(|State(st): State<AppState>, Json(req): Json<OfflineSelectReq>| async move {
                let model = req.model.trim().to_string();
                if model.is_empty() {
                    return Json(json!({ "ok": false, "message": "Model ID is required" }));
                }
                // If Ollama is already installed & running and the model is already pulled, activate immediately.
                if offline_models::discover_ollama_bin().is_some() && offline_models::ensure_ollama_running().await {
                    let installed = offline_models::list_installed_models().await;
                    if installed.contains(&model) {
                        let cfg = st.cfg.read().await.clone();
                        let m_clone = model.clone();
                        let res = tokio::task::spawn_blocking(move || {
                            configure_aiplug_provider(&cfg, "ollama", "", &m_clone, true)
                        })
                        .await
                        .unwrap_or_else(|_| json!({ "ok": false, "message": "internal error" }));
                        let _ = Command::new("pkill").args(["-f", "aiplug.*serve"]).status();
                        sleep(Duration::from_millis(250)).await;
                        let client = {
                            let cfg2 = st.cfg.read().await.clone();
                            crate::aiplug::AiplugClient::from_config(&cfg2)
                        };
                        let _ = client.ensure_online().await;
                        let warm_model = model.clone();
                        tokio::spawn(async move {
                            offline_models::prewarm_ollama_model(&warm_model).await;
                        });
                        return Json(json!({
                            "ok": res.get("ok").and_then(|v| v.as_bool()).unwrap_or(false),
                            "downloading": false,
                            "message": res.get("message").and_then(|v| v.as_str()).unwrap_or("Activated")
                        }));
                    }
                }

                // Otherwise auto-install Ollama (if missing), start it, pull the model with live progress.
                // When `download_only` is true (Settings download button), leave the active provider
                // untouched so the user explicitly enables the model via its checkmark once downloaded.
                let cfg_snap = st.cfg.read().await.clone();
                let pull_lock = Arc::clone(&st.offline_pull);
                let activate_after = !req.download_only;
                offline_models::start_model_pull(model.clone(), pull_lock, move |ready_model| {
                    if activate_after {
                        tokio::task::spawn_blocking(move || {
                            let _ = configure_aiplug_provider(&cfg_snap, "ollama", "", &ready_model, true);
                            let _ = Command::new("pkill").args(["-f", "aiplug.*serve"]).status();
                        });
                    }
                });
                Json(json!({ "ok": true, "downloading": true }))
            }),
        )
        .route(
            "/api/aiplug/state",
            get(|State(st): State<AppState>| async move {
                let cfg = st.cfg.read().await.clone();
                // Never lock `st.agent` — read local config + fast gateway ping directly.
                let client = AiplugClient::from_config(&cfg);
                let info = client.runtime_info().await;
                let gateway_ok = info.get("ok").and_then(|v| v.as_bool()).unwrap_or(false);
                Json(aiplug_state(&cfg, gateway_ok))
            }),
        )
        .route(
            "/api/aiplug/test",
            post(|State(st): State<AppState>, Json(req): Json<AiplugRemoveReq>| async move {
                let cfg = st.cfg.read().await.clone();
                let slug = req.provider.trim().to_string();
                let (ok, msg) = tokio::task::spawn_blocking(move || {
                    if slug.is_empty() {
                        return (false, "Provider name is required".to_string());
                    }
                    run_aiplug_cli(&cfg, &["transport", "test", &slug])
                })
                .await
                .unwrap_or((false, "internal error".to_string()));
                Json(json!({ "ok": ok, "message": msg }))
            }),
        )
        .route(
            "/api/aiplug/connect",
            post(|State(st): State<AppState>, Json(req): Json<AiplugModelReq>| async move {
                let cfg = st.cfg.read().await.clone();
                let cfg2 = cfg.clone();
                let res = tokio::task::spawn_blocking(move || {
                    configure_aiplug_provider(&cfg2, &req.provider, &req.api_key, &req.model, req.activate)
                })
                .await
                .unwrap_or_else(|_| json!({ "ok": false, "message": "internal error" }));
                let _ = Command::new("pkill").args(["-f", "aiplug.*serve"]).status();
                sleep(Duration::from_millis(250)).await;
                let client = {
                    let g = st.agent.lock().await;
                    g.client().clone()
                };
                let _ = client.ensure_online().await;
                Json(res)
            }),
        )
        .route(
            "/api/aiplug/remove",
            post(|State(st): State<AppState>, Json(req): Json<AiplugRemoveReq>| async move {
                let cfg = st.cfg.read().await.clone();
                let slug = req.provider.trim().to_string();
                let (ok, msg) = tokio::task::spawn_blocking(move || {
                    run_aiplug_cli(&cfg, &["transport", "remove", &slug, "--yes"])
                })
                .await
                .unwrap_or((false, "internal error".to_string()));
                let _ = Command::new("pkill").args(["-f", "aiplug.*serve"]).status();
                sleep(Duration::from_millis(250)).await;
                let client = {
                    let g = st.agent.lock().await;
                    g.client().clone()
                };
                let _ = client.ensure_online().await;
                Json(json!({ "ok": ok, "message": msg }))
            }),
        )
        .route(
            "/api/settings/general",
            post(|State(st): State<AppState>, Json(req): Json<GeneralSettingsReq>| async move {
                let mut disk_cfg = load_config().unwrap_or_default();
                if !req.user_name.trim().is_empty() {
                    disk_cfg.user_name = req.user_name.trim().to_string();
                }
                if !req.monitor_name.trim().is_empty() {
                    let prev_default_wake = format!("hey {}", disk_cfg.monitor_name.trim().to_lowercase());
                    let next_monitor = req.monitor_name.trim().to_string();
                    if disk_cfg.wake_phrase.trim().is_empty()
                        || disk_cfg.wake_phrase.trim().eq_ignore_ascii_case(&prev_default_wake)
                        || req.complete_onboarding
                    {
                        disk_cfg.wake_phrase = format!("hey {}", next_monitor.to_lowercase());
                    }
                    disk_cfg.monitor_name = next_monitor;
                }
                if req.complete_onboarding {
                    disk_cfg.onboarded = true;
                }
                let _ = save_config(&disk_cfg);
                {
                    let mut g = st.cfg.write().await;
                    *g = disk_cfg.clone();
                }
                {
                    let mut ag = st.agent.lock().await;
                    let _ = ag.update_config(disk_cfg.clone());
                }
                {
                    let mut rag = st.remote_agent.lock().await;
                    let _ = rag.update_config(disk_cfg);
                }
                Json(json!({ "ok": true }))
            }),
        )
        .route(
            "/api/settings/orb",
            post(|State(st): State<AppState>, Json(req): Json<OrbPositionReq>| async move {
                let pos = match req.orb_position.trim() {
                    "bottom-left" => "bottom-left",
                    "top-right" => "top-right",
                    "top-left" => "top-left",
                    _ => "bottom-right",
                }
                .to_string();
                let mut disk_cfg = load_config().unwrap_or_default();
                disk_cfg.orb_position = pos.clone();
                let _ = save_config(&disk_cfg);
                *st.cfg.write().await = disk_cfg;
                Json(json!({ "ok": true, "orb_position": pos }))
            }),
        )
        .route(
            "/api/settings/voice",
            post(|State(st): State<AppState>, Json(req): Json<VoiceSettingsReq>| async move {
                let mut disk_cfg = load_config().unwrap_or_default();
                let target_id = req.voice_id.trim().to_string();
                let already_installed = target_id.is_empty() || is_voice_installed(&target_id);
                let speed = req.tts_speed.clamp(0.7, 1.4);

                // Always persist wake phrase / wake enabled / speed immediately.
                disk_cfg.tts_speed = speed;
                if let Some(we) = req.wake_enabled {
                    disk_cfg.wake_enabled = we;
                }
                if !req.wake_phrase.trim().is_empty() {
                    disk_cfg.wake_phrase = req.wake_phrase.trim().to_lowercase();
                }

                // NEVER mark a voice active/enabled before its weights are completely downloaded on disk.
                if already_installed {
                    disk_cfg.voice_id = target_id.clone();
                    let _ = save_config(&disk_cfg);
                    {
                        let mut g = st.cfg.write().await;
                        *g = disk_cfg;
                    }
                    st.voice.update_settings(target_id.clone(), speed).await;
                    {
                        let mut ag = st.agent.lock().await;
                        ag.refresh_system_prompt(&target_id);
                    }
                    {
                        let mut rag = st.remote_agent.lock().await;
                        rag.refresh_system_prompt(&target_id);
                    }
                    Json(json!({ "ok": true, "downloading": false }))
                } else {
                    let _ = save_config(&disk_cfg);
                    {
                        let mut g = st.cfg.write().await;
                        *g = disk_cfg;
                    }
                    if req.download_assets {
                        st.voice.start_selective_download(
                            target_id,
                            speed,
                            Arc::clone(&st.cfg),
                            !req.download_only,
                        );
                    }
                    Json(json!({ "ok": true, "downloading": true }))
                }
            }),
        )
        .route(
            "/api/settings/integrations",
            post(|State(st): State<AppState>, Json(req): Json<TelegramSettingsReq>| async move {
                let mut disk_cfg = load_config().unwrap_or_default();
                if !req.bot_token.trim().is_empty() {
                    disk_cfg.telegram.bot_token = Some(req.bot_token.trim().to_string());
                }
                disk_cfg.telegram.allowed_chat_id = req.allowed_chat_id;
                let _ = save_config(&disk_cfg);
                {
                    let mut g = st.cfg.write().await;
                    *g = disk_cfg;
                }
                Json(json!({ "ok": true }))
            }),
        )
        .route(
            "/api/settings/advanced",
            post(|State(st): State<AppState>, Json(req): Json<AdvancedSettingsReq>| async move {
                let mut disk_cfg = load_config().unwrap_or_default();
                if let Some(prompt_raw) = req.system_prompt {
                    let trimmed = prompt_raw.trim().to_string();
                    disk_cfg.system_prompt =
                        if trimmed.is_empty() || trimmed == DEFAULT_SYSTEM_PROMPT.trim() {
                            None
                        } else {
                            Some(trimmed)
                        };
                }
                if let Some(awake) = req.keep_awake {
                    disk_cfg.keep_awake = awake;
                    st.keep_awake.set(awake);
                }
                if let Some(ct) = req.chat_thinking {
                    disk_cfg.chat_thinking = ct;
                }
                let _ = save_config(&disk_cfg);
                {
                    let mut g = st.cfg.write().await;
                    *g = disk_cfg.clone();
                }
                {
                    let mut ag = st.agent.lock().await;
                    let _ = ag.update_config(disk_cfg.clone());
                }
                {
                    let mut rag = st.remote_agent.lock().await;
                    let _ = rag.update_config(disk_cfg);
                }
                Json(json!({
                    "ok": true,
                    "keep_awake": st.keep_awake.is_active(),
                }))
            }),
        )
        .route(
            "/api/onboarding/progress",
            get(|State(st): State<AppState>| async move {
                Json(st.voice.download_progress().await)
            }),
        )
        .route(
            "/api/voice/sample/{voice_id}",
            get(|State(st): State<AppState>, Path(voice_id): Path<String>| async move {
                match st.voice.sample_audio_bytes(&voice_id).await {
                    Ok(bytes) => {
                        let mut headers = HeaderMap::new();
                        headers.insert(header::CONTENT_TYPE, "audio/wav".parse().unwrap());
                        (StatusCode::OK, headers, bytes).into_response()
                    }
                    Err(e) => (StatusCode::BAD_GATEWAY, e.to_string()).into_response(),
                }
            }),
        )
        .route(
            "/api/voice/chunk/{id}",
            get(|State(st): State<AppState>, Path(id): Path<u64>| async move {
                match st.voice.read_chunk_bytes(id).await {
                    Some(bytes) => {
                        let mut headers = HeaderMap::new();
                        headers.insert(header::CONTENT_TYPE, "audio/wav".parse().unwrap());
                        (StatusCode::OK, headers, bytes).into_response()
                    }
                    None => (StatusCode::NOT_FOUND, "Chunk expired").into_response(),
                }
            }),
        )
        .route(
            "/api/agents",
            get(|State(st): State<AppState>| async move {
                let list = st.agents.list().await;
                let active = st.agents.active_count().await;
                Json(json!({
                    "active_count": active,
                    "agents": list,
                }))
            }),
        )
        .route(
            "/api/agents",
            post(|State(st): State<AppState>, Json(req): Json<SpawnAgentReq>| async move {
                let cfg = st.cfg.read().await.clone();
                let rec = st
                    .agents
                    .spawn_worker(cfg, req.name, req.role, req.task, true)
                    .await;
                Json(rec)
            }),
        )
        .route(
            "/api/agents/{id}/stop",
            post(|State(st): State<AppState>, Path(id): Path<String>| async move {
                let dissolved = st.agents.dissolve(&id).await;
                Json(json!({ "stopped": dissolved, "dissolved": dissolved }))
            }),
        )
        .route(
            "/api/memory",
            get(|| async { load_memory_bundle().unwrap_or_default() }),
        )
        .route(
            "/api/memory/tiers",
            get(|| async {
                let view = memory::list_tiers().unwrap_or(memory::MemoryTiersView {
                    core: Vec::new(),
                    recent: Vec::new(),
                    archives: Vec::new(),
                });
                Json(view)
            }),
        )
        .route(
            "/api/memory/housekeeping",
            post(|State(st): State<AppState>| async move {
                match memory::run_housekeeping() {
                    Ok(rep) => {
                        let _ = pulse::append_log(&pulse::PulseLogEntry {
                            timestamp: chrono::Utc::now(),
                            job_id: "manual-memory-housekeeping".to_string(),
                            system: true,
                            task: "3-tier memory housekeeping (dedupe & 7-day cold archive)".to_string(),
                            tools_used: vec!["memory_housekeeping".to_string()],
                            summary: format!(
                                "Merged {} overlapping entries, archived {} entries older than 7d into {} cold file(s) (Core: {}, Recent: {}).",
                                rep.merged_count,
                                rep.archived_count,
                                rep.archive_files_touched,
                                rep.remaining_core,
                                rep.remaining_recent
                            ),
                        });
                        {
                            let mut ag = st.agent.lock().await;
                            let _ = ag.reset_with_fresh_memory();
                        }
                        {
                            let mut rag = st.remote_agent.lock().await;
                            let _ = rag.reset_with_fresh_memory();
                        }
                        Json(json!({ "ok": true, "report": rep }))
                    }
                    Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
                }
            }),
        )
        .route(
            "/api/memory/entries",
            get(|| async {
                let list = memory::list_entries().unwrap_or_default();
                Json(list)
            }),
        )
        .route(
            "/api/memory/entries",
            post(|State(st): State<AppState>, Json(req): Json<MemoryEntryReq>| async move {
                if req.title.trim().is_empty() || req.content.trim().is_empty() {
                    return Json(json!({ "ok": false, "error": "Title and content are required" }));
                }
                match memory::add_entry_smart(
                    req.date.as_deref(),
                    &req.title,
                    &req.content,
                    req.tags,
                    req.tier.as_deref(),
                ) {
                    Ok((entry, outcome)) => {
                        {
                            let mut ag = st.agent.lock().await;
                            let _ = ag.reset_with_fresh_memory();
                        }
                        {
                            let mut rag = st.remote_agent.lock().await;
                            let _ = rag.reset_with_fresh_memory();
                        }
                        let status = match outcome {
                            memory::AddOutcome::Created => "created",
                            memory::AddOutcome::MergedIntoExisting => "merged",
                            memory::AddOutcome::DuplicateSkipped => "duplicate",
                        };
                        Json(json!({ "ok": true, "entry": entry, "outcome": status }))
                    }
                    Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
                }
            }),
        )
        .route(
            "/api/memory/entries/{id}",
            post(|State(st): State<AppState>, Path(id): Path<String>, Json(req): Json<MemoryEntryReq>| async move {
                let tags = if req.tags.is_empty() { None } else { Some(req.tags) };
                let title = if req.title.trim().is_empty() { None } else { Some(req.title.as_str()) };
                let content = if req.content.trim().is_empty() { None } else { Some(req.content.as_str()) };
                match memory::edit_entry(&id, req.date.as_deref(), title, content, tags, req.tier.as_deref()) {
                    Ok(Some(entry)) => {
                        {
                            let mut ag = st.agent.lock().await;
                            let _ = ag.reset_with_fresh_memory();
                        }
                        {
                            let mut rag = st.remote_agent.lock().await;
                            let _ = rag.reset_with_fresh_memory();
                        }
                        Json(json!({ "ok": true, "entry": entry }))
                    }
                    Ok(None) => Json(json!({ "ok": false, "error": "Entry not found" })),
                    Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
                }
            }),
        )
        .route(
            "/api/memory/entries/{id}/archive",
            post(|State(st): State<AppState>, Path(id): Path<String>| async move {
                match memory::archive_entry(&id) {
                    Ok(Some(filename)) => {
                        {
                            let mut ag = st.agent.lock().await;
                            let _ = ag.reset_with_fresh_memory();
                        }
                        {
                            let mut rag = st.remote_agent.lock().await;
                            let _ = rag.reset_with_fresh_memory();
                        }
                        Json(json!({ "ok": true, "filename": filename }))
                    }
                    Ok(None) => Json(json!({ "ok": false, "error": "Entry not found" })),
                    Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
                }
            }),
        )
        .route(
            "/api/memory/entries/{id}",
            delete(|State(st): State<AppState>, Path(id): Path<String>| async move {
                let ok = memory::delete_entry(&id).unwrap_or(false);
                if ok {
                    {
                        let mut ag = st.agent.lock().await;
                        let _ = ag.reset_with_fresh_memory();
                    }
                    {
                        let mut rag = st.remote_agent.lock().await;
                        let _ = rag.reset_with_fresh_memory();
                    }
                }
                Json(json!({ "deleted": ok }))
            }),
        )
        .route(
            "/api/memory/archives/{filename}/preview",
            post(|Path(filename): Path<String>| async move {
                match memory::open_archive_in_preview(&filename) {
                    Ok(path) => Json(json!({ "ok": true, "path": path })),
                    Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
                }
            }),
        )
        .route(
            "/api/memory/archives/{filename}",
            delete(|State(st): State<AppState>, Path(filename): Path<String>| async move {
                let ok = memory::delete_archive(&filename).unwrap_or(false);
                if ok {
                    {
                        let mut ag = st.agent.lock().await;
                        let _ = ag.reset_with_fresh_memory();
                    }
                    {
                        let mut rag = st.remote_agent.lock().await;
                        let _ = rag.reset_with_fresh_memory();
                    }
                }
                Json(json!({ "deleted": ok }))
            }),
        )
        .route(
            "/api/schedules",
            get(|| async {
                let _ = pulse::ensure_system_jobs();
                let st = pulse::load_state().unwrap_or_default();
                let logs = pulse::list_logs(40).unwrap_or_default();
                Json(json!({
                    "jobs": st.jobs,
                    "logs": logs,
                }))
            }),
        )
        .route(
            "/api/schedules/{id}/run",
            post(|State(st): State<AppState>, Path(id): Path<String>| async move {
                let state = pulse::load_state().unwrap_or_default();
                if let Some(job) = state.jobs.into_iter().find(|j| j.id == id) {
                    let task_label = job
                        .prompt
                        .as_deref()
                        .or(job.command.as_deref())
                        .unwrap_or(&job.id)
                        .chars()
                        .take(96)
                        .collect();
                    let prompt = format!(
                        "[Pulse:{}] task: {}",
                        job.id,
                        job.prompt.unwrap_or_default()
                    );
                    let _ = st
                        .pulse_tx
                        .send(pulse::PulseTrigger {
                            job_id: job.id,
                            system: job.system,
                            task_label,
                            prompt,
                        })
                        .await;
                    return Json(json!({ "triggered": true }));
                }
                Json(json!({ "triggered": false }))
            }),
        )
        .route(
            "/api/schedules/{id}",
            delete(|Path(id): Path<String>| async move {
                let ok = pulse::remove_job(&id).unwrap_or(false);
                Json(json!({ "removed": ok }))
            }),
        )
        .route(
            "/api/voice/state",
            get(|State(st): State<AppState>| async move {
                let active_agents = st.agents.active_count().await;
                let vst = st.voice.current_settings().await;
                Json(json!({
                    "speaking": st.voice.is_speaking(),
                    "local_whisper": st.voice.has_local_whisper(),
                    "voice_id": vst.voice_id,
                    "voice_ready": !vst.voice_id.trim().is_empty() && is_voice_installed(&vst.voice_id),
                    "speed": vst.speed,
                    "active_agents": active_agents,
                }))
            }),
        )
        .route(
            "/api/voice/interrupt",
            post(|State(st): State<AppState>| async move {
                st.voice.interrupt().await;
                Json(json!({ "interrupted": true }))
            }),
        )
        .route(
            "/api/voice/speak-prompt",
            post(|State(st): State<AppState>, Json(req): Json<SpeakPromptReq>| async move {
                let gen = st.voice.begin_turn();
                match st.voice.synthesize_chunk_for_turn(&req.text, gen).await {
                    Ok(Some(id)) => Json(json!({ "ok": true, "url": format!("/api/voice/chunk/{id}") })),
                    Ok(None) => Json(json!({ "ok": false })),
                    Err(e) => Json(json!({ "ok": false, "error": e.to_string() })),
                }
            }),
        )
        .route(
            "/api/permissions/mac",
            get(|| async move {
                let http = reqwest::Client::builder()
                    .timeout(Duration::from_secs(3))
                    .build()
                    .unwrap_or_default();
                if let Ok(resp) = http
                    .get(format!("{}/status", crate::tools::NATIVE_BRIDGE_URL))
                    .send()
                    .await
                {
                    if let Ok(val) = resp.json::<Value>().await {
                        return Json(val);
                    }
                }
                let bin = crate::tools::mac_ui_bin();
                let res = tokio::task::spawn_blocking(move || {
                    Command::new(bin)
                        .arg("status")
                        .output()
                        .ok()
                        .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok())
                        .unwrap_or_else(|| json!({ "accessibility": false, "screen_recording": false }))
                })
                .await
                .unwrap_or_else(|_| json!({ "accessibility": false, "screen_recording": false }));
                Json(res)
            }),
        )
        .route(
            "/api/permissions/mac/grant",
            post(|Json(req): Json<MacPermReq>| async move {
                let http = reqwest::Client::builder()
                    .timeout(Duration::from_secs(4))
                    .build()
                    .unwrap_or_default();
                if let Ok(resp) = http
                    .post(format!("{}/grant", crate::tools::NATIVE_BRIDGE_URL))
                    .json(&json!({ "kind": req.kind }))
                    .send()
                    .await
                {
                    if let Ok(val) = resp.json::<Value>().await {
                        return Json(val);
                    }
                }
                let bin = crate::tools::mac_ui_bin();
                let arg = match req.kind.as_str() {
                    "screen_recording" => "prompt-screen-recording",
                    "microphone" => "prompt-microphone",
                    "automation" => "prompt-automation",
                    "files_access" => "prompt-files-access",
                    _ => "prompt-accessibility",
                };
                let res = tokio::task::spawn_blocking(move || {
                    Command::new(bin)
                        .arg(arg)
                        .output()
                        .ok()
                        .and_then(|o| serde_json::from_slice::<Value>(&o.stdout).ok())
                        .unwrap_or_else(|| json!({ "ok": true }))
                })
                .await
                .unwrap_or_else(|_| json!({ "ok": true }));
                Json(res)
            }),
        )
        .route(
            "/api/voice/transcribe",
            post(|State(st): State<AppState>, mut mp: Multipart| async move {
                let mut audio = Vec::new();
                let mut fname = "speech.wav".to_string();
                while let Ok(Some(field)) = mp.next_field().await {
                    if let Some(n) = field.file_name() {
                        fname = n.to_string();
                    }
                    if let Ok(bytes) = field.bytes().await {
                        audio = bytes.to_vec();
                        break;
                    }
                }
                if audio.is_empty() {
                    return Json(json!({ "text": "", "error": "empty audio" }));
                }
                // CRITICAL: NEVER lock `st.agent` here! During tool permission prompts,
                // `/api/chat/stream` holds `st.agent` while waiting for vocal "yes"/"no" approval.
                let (fallback, mon_name, usr_name) = {
                    let cfg = st.cfg.read().await.clone();
                    (
                        crate::aiplug::AiplugClient::from_config(&cfg),
                        cfg.effective_monitor_name().to_string(),
                        cfg.user_name.clone(),
                    )
                };
                match st
                    .voice
                    .transcribe_with_context(audio, &fname, &fallback, &mon_name, &usr_name)
                    .await
                {
                    Ok(text) => Json(json!({ "text": text })),
                    Err(e) => Json(json!({ "text": "", "error": e.to_string() })),
                }
            }),
        )
        .route(
            "/api/approvals",
            get(|State(st): State<AppState>| async move {
                let pending = st.approvals.list_pending().await;
                Json(json!({
                    "autopilot": st.approvals.is_autopilot(),
                    "pending": pending,
                }))
            }),
        )
        .route(
            "/api/approvals/{id}",
            post(
                |State(st): State<AppState>, Path(id): Path<u64>, Json(req): Json<DecisionReq>| async move {
                    let ok = st.approvals.resolve(id, req.approved).await;
                    Json(json!({ "resolved": ok }))
                },
            ),
        )
        .route(
            "/api/autopilot",
            post(|State(st): State<AppState>, Json(req): Json<AutopilotReq>| async move {
                st.approvals.set_autopilot(req.enabled);
                Json(json!({ "autopilot": st.approvals.is_autopilot() }))
            }),
        )
        .route(
            "/api/reset",
            post(|State(st): State<AppState>| async move {
                let mut guard = st.agent.lock().await;
                let res = guard.reset_with_fresh_memory();
                Json(json!({ "ok": res.is_ok() }))
            }),
        )
        .route(
            "/api/chat",
            post(|State(st): State<AppState>, Json(req): Json<ChatReq>| async move {
                let policy = GatePolicy::AsyncQueue(st.approvals.clone());
                let mut guard = st.agent.lock().await;
                if let Some(ref cid) = req.conversation_id {
                    if let Ok(conv) = conversations::load_conversation(cid) {
                        let _ = guard.bind_conversation(cid, &conv.turns);
                    }
                }
                match guard.turn(&req.message, &policy, req.speak).await {
                    Ok(reply) => {
                        let clean_reply = strip_emotion_tags_display(&reply);
                        if let Some(ref cid) = req.conversation_id {
                            let _ = conversations::append_exchange(cid, &req.message, &clean_reply);
                        }
                        Json(ChatResp {
                            reply: Some(clean_reply),
                            transcript: None,
                            error: None,
                        })
                    }
                    Err(e) => Json(ChatResp {
                        reply: None,
                        transcript: None,
                        error: Some(e.to_string()),
                    }),
                }
            }),
        )
        .route(
            "/api/chat/stream",
            post(|State(st): State<AppState>, headers: HeaderMap, Json(req): Json<ChatReq>| async move {
                let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(128);
                let is_remote = remote::is_remote_request(&headers);
                let policy = if is_remote {
                    let rcfg = st.remote.config().await;
                    GatePolicy::RemoteScoped {
                        hub: st.approvals.clone(),
                        allow_device: rcfg.allow_device_control,
                        allow_shell_files: rcfg.allow_shell_files,
                    }
                } else {
                    GatePolicy::AsyncQueue(st.approvals.clone())
                };
                // Dedicated parallel sessions: Mac Desktop and Mobile Remote never block or cross-pollinate each other!
                let agent = if is_remote {
                    Arc::clone(&st.remote_agent)
                } else {
                    Arc::clone(&st.agent)
                };
                let channel = match (is_remote, req.speak) {
                    (false, true) => TurnChannel::MacVoice,
                    (false, false) => TurnChannel::MacChat,
                    (true, true) => TurnChannel::RemoteVoice,
                    (true, false) => TurnChannel::RemoteChat,
                };
                let conv_id = req.conversation_id.clone();
                let user_msg = req.message.clone();
                // Atomically supersede any older voice turn BEFORE waiting on `agent.lock()` so
                // an interrupted/in-flight stream unwinds immediately and no stale `/api/voice/interrupt`
                // can ever cancel this brand-new request.
                let turn_gen = if req.speak {
                    Some(st.voice.begin_turn())
                } else {
                    None
                };
                let voice_handle = st.voice.clone();

                tokio::spawn(async move {
                    let mut guard = agent.lock().await;
                    if tx.is_closed()
                        || turn_gen
                            .map(|g| voice_handle.is_turn_cancelled(g))
                            .unwrap_or(false)
                    {
                        return;
                    }
                    if let Some(ref cid) = conv_id {
                        if let Ok(conv) = conversations::load_conversation(cid) {
                            let _ = guard.bind_conversation(cid, &conv.turns);
                        }
                    }

                    let tx_events = tx.clone();
                    let tx_cancel = tx.clone();
                    let result = guard
                        .turn_streaming_with_cancel(
                            &req.message,
                            channel,
                            &policy,
                            turn_gen,
                            move || tx_cancel.is_closed(),
                            move |ev| {
                                let payload = match ev {
                                    StreamEvent::Delta(d) => json!({ "type": "delta", "delta": d }),
                                    StreamEvent::Tool(t) => json!({ "type": "tool", "name": t }),
                                    StreamEvent::AudioChunk { id, text } => {
                                        json!({
                                            "type": "audio",
                                            "url": format!("/api/voice/chunk/{id}"),
                                            "text": strip_emotion_tags_display(&text)
                                        })
                                    }
                                };
                                let _ = tx_events.try_send(Ok(Event::default().data(payload.to_string())));
                            },
                        )
                        .await;

                    if tx.is_closed()
                        || turn_gen
                            .map(|g| voice_handle.is_turn_cancelled(g))
                            .unwrap_or(false)
                    {
                        return;
                    }

                    match result {
                        Ok(full) => {
                            let clean_full = strip_emotion_tags_display(&full);
                            let mut title = None;
                            if let Some(ref cid) = conv_id {
                                if let Ok(updated) = conversations::append_exchange(cid, &user_msg, &clean_full) {
                                    title = Some(updated.title);
                                }
                            }
                            let done = json!({ "type": "done", "reply": clean_full, "title": title });
                            let _ = tx.send(Ok(Event::default().data(done.to_string()))).await;
                        }
                        Err(e) => {
                            let err = json!({ "type": "error", "error": e.to_string() });
                            let _ = tx.send(Ok(Event::default().data(err.to_string()))).await;
                        }
                    }
                });

                Sse::new(ReceiverStream::new(rx)).keep_alive(KeepAlive::default())
            }),
        )
        .layer(middleware::from_fn_with_state(state.clone(), remote_auth_middleware))
        .with_state(state)
}

/// Hard server-side security gate for every non-localhost request arriving over Cloudflare Tunnel.
/// Unauthenticated remote visitors receive ONLY the standalone 6-digit PIN Lock Screen HTML
/// (or 401 JSON on /api/*) — zero app code, conversations, or settings ever leave the Mac.
async fn remote_auth_middleware(
    State(st): State<AppState>,
    req: Request<Body>,
    next: Next,
) -> Response {
    if !remote::is_remote_request(req.headers()) {
        return next.run(req).await;
    }

    let path = req.uri().path().to_string();

    if !st.remote.is_enabled().await {
        return (StatusCode::FORBIDDEN, "Remote access is disabled on this Mac.").into_response();
    }

    // Only PWA metadata and the unlock endpoint are reachable before PIN authentication
    if path == "/remote/manifest.webmanifest"
        || path == "/remote/icon.svg"
        || path == "/api/remote/unlock"
    {
        return next.run(req).await;
    }

    if !st.remote.verify_session_cookie(req.headers()).await {
        if !path.starts_with("/api/") {
            let mut headers = HeaderMap::new();
            headers.insert(header::CACHE_CONTROL, "no-store".parse().unwrap());
            return (StatusCode::OK, headers, Html(REMOTE_LOCK_HTML)).into_response();
        }
        return (StatusCode::UNAUTHORIZED, Json(json!({ "error": "locked" }))).into_response();
    }

    // Strict allowlist for authenticated remote visitors:
    // ONLY the minimal mobile `/remote` UI and its scoped APIs are reachable.
    // Full desktop UI (`/`), Settings, Library, Active Agents, Memory, Pulse, and MCP are NEVER served.
    if !path.starts_with("/api/") {
        if path == "/remote" || path == "/vendor/marked.min.js" {
            return next.run(req).await;
        }
        return Redirect::temporary("/remote").into_response();
    }

    let method = req.method().clone();
    let is_conv_route = path == "/api/conversations"
        || (path.starts_with("/api/conversations/")
            && !path["/api/conversations/".len()..].contains('/'));
    let is_approval_route = path == "/api/approvals" || path.starts_with("/api/approvals/");
    let api_allowed = path == "/api/remote/capabilities"
        || path == "/api/remote/logout"
        || path == "/api/remote/screen"
        || path == "/api/chat/stream"
        || path == "/api/voice/transcribe"
        || path == "/api/voice/interrupt"
        || path == "/api/voice/speak"
        || path.starts_with("/api/voice/chunk/")
        || (is_conv_route && (method == axum::http::Method::GET || method == axum::http::Method::POST))
        || is_approval_route;

    if !api_allowed {
        return (
            StatusCode::FORBIDDEN,
            Json(json!({ "error": "Restricted to local Mac" })),
        )
            .into_response();
    }

    // Enforce granular remote capabilities server-side
    let rcfg = st.remote.config().await;
    if path == "/api/remote/screen" && !rcfg.allow_screen_view {
        return (StatusCode::FORBIDDEN, "Screen view disabled for Remote").into_response();
    }
    if (path == "/api/chat/stream" || path.starts_with("/api/voice/")) && !rcfg.allow_voice_chat {
        return (StatusCode::FORBIDDEN, "Voice & chat disabled for Remote").into_response();
    }

    next.run(req).await
}

/// Strips inline vocal/emotion cues AND any leaked model-internal tool/XML markup from
/// displayed/saved text while leaving vocal cues intact in the live TTS speech script.
fn strip_emotion_tags_display(text: &str) -> String {
    let text = crate::voice::strip_meta_stage_tags(&crate::aiplug::strip_leaked_markup(text));
    const CUE_WORDS: &[&str] = &[
        "laugh", "laughs", "laughing", "chuckle", "chuckles", "chuckling", "giggle", "giggles",
        "sigh", "sighs", "sighing", "gasp", "gasps", "cough", "coughs", "groan", "sniff",
        "shush", "clear throat", "clears throat", "smile", "smiles", "smiling", "exhale",
        "inhale", "pause", "warmly", "softly",
    ];
    let mut out = String::with_capacity(text.len());
    let chars: Vec<char> = text.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '[' {
            if let Some(rel_end) = chars[i + 1..].iter().position(|c| *c == ']') {
                let inner: String = chars[i + 1..i + 1 + rel_end].iter().collect();
                let low = inner.trim().to_lowercase();
                let is_cue = CUE_WORDS
                    .iter()
                    .any(|w| low == *w || low.ends_with(&format!(" {w}")) || low.starts_with(&format!("{w} ")));
                if is_cue {
                    i += rel_end + 2;
                    // Collapse extra space left behind after removing the cue
                    if out.ends_with(' ') && i < chars.len() && chars[i] == ' ' {
                        i += 1;
                    }
                    continue;
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out.trim().to_string()
}

fn run_aiplug_cli(cfg: &Config, args: &[&str]) -> (bool, String) {
    let out = if let Some(entry) = &cfg.aiplug_entry {
        Command::new("node").arg(entry).args(args).output()
    } else {
        Command::new("aiplug").args(args).output()
    };
    match out {
        Ok(o) => {
            let s = String::from_utf8_lossy(&o.stdout).trim().to_string();
            let e = String::from_utf8_lossy(&o.stderr).trim().to_string();
            (o.status.success(), if s.is_empty() { e } else { s })
        }
        Err(e) => (false, e.to_string()),
    }
}

/// Fast sub-millisecond read of `~/.config/aiplug/config.json` (avoids spawning a ~400ms Node VM
/// on every UI/Settings request); falls back to `aiplug transport list --json` only if missing.
fn list_aiplug_transports(cfg: &Config) -> Value {
    if let Some(home) = dirs::home_dir() {
        let cfg_path = home.join(".config/aiplug/config.json");
        if let Ok(raw) = std::fs::read_to_string(&cfg_path) {
            if let Ok(val) = serde_json::from_str::<Value>(&raw) {
                let active_slug = val.get("active").and_then(|v| v.as_str()).unwrap_or("");
                if let Some(map) = val.get("transports").and_then(|v| v.as_object()) {
                    let arr: Vec<Value> = map
                        .iter()
                        .map(|(name, t)| {
                            let model = t.get("model").and_then(|v| v.as_str()).unwrap_or("");
                            let base_url = t.get("baseURL").and_then(|v| v.as_str()).unwrap_or("");
                            let api_key = t.get("apiKey").and_then(|v| v.as_str()).unwrap_or("");
                            json!({
                                "name": name,
                                "model": model,
                                "baseURL": base_url,
                                "apiKey": if api_key.is_empty() { "" } else { "****" },
                                "active": if name == active_slug { "*" } else { "" },
                            })
                        })
                        .collect();
                    return Value::Array(arr);
                }
            }
        }
    }
    let (ok, raw) = run_aiplug_cli(cfg, &["transport", "list", "--json"]);
    if ok {
        serde_json::from_str(&raw).unwrap_or_else(|_| json!([]))
    } else {
        json!([])
    }
}

fn is_local_provider(slug: &str) -> bool {
    matches!(slug, "ollama" | "lm-studio" | "llama-cpp" | "llamafile" | "vllm" | "localai")
}

/// Returns configured aiplug providers instantly from local config + gateway health
/// without wasting a remote LLM network call on every Settings tab open.
fn aiplug_state(cfg: &Config, gateway_ok: bool) -> Value {
    let list = list_aiplug_transports(cfg);
    let providers: Vec<Value> = list
        .as_array()
        .cloned()
        .unwrap_or_default()
        .iter()
        .map(|t| {
            let name = t.get("name").and_then(|n| n.as_str()).unwrap_or("");
            let has_key = t
                .get("apiKey")
                .and_then(|k| k.as_str())
                .map(|k| !k.is_empty())
                .unwrap_or(false);
            let model = t.get("model").and_then(|m| m.as_str()).unwrap_or("");
            let configured_ok = !model.is_empty() && (has_key || is_local_provider(name));
            json!({
                "name": name,
                "model": model,
                "has_key": has_key,
                "configured_ok": configured_ok,
                "active": t.get("active").and_then(|a| a.as_str()) == Some("*"),
            })
        })
        .collect();
    let active = providers
        .iter()
        .find(|p| p.get("active").and_then(|a| a.as_bool()) == Some(true))
        .cloned();
    let working = active
        .as_ref()
        .map(|a| gateway_ok && a.get("configured_ok").and_then(|v| v.as_bool()).unwrap_or(false))
        .unwrap_or(false);
    json!({ "providers": providers, "active": active, "working": working })
}

/// Validates inputs strictly BEFORE adding or testing remotely.
/// - New providers require a model name and (for cloud providers) an API key, and MUST pass
///   `aiplug transport test` or they are rolled back and never left in the list.
/// - Existing providers update only supplied fields (changing model alone preserves the saved key).
fn configure_aiplug_provider(cfg: &Config, provider: &str, api_key: &str, model: &str, activate: bool) -> Value {
    let slug = provider.trim();
    let clean_key = api_key.trim();
    let clean_model = model.trim();
    if slug.is_empty() {
        return json!({ "ok": false, "message": "Choose a provider." });
    }
    let configured = list_aiplug_transports(cfg)
        .as_array()
        .map(|a| a.iter().any(|t| t.get("name").and_then(|n| n.as_str()) == Some(slug)))
        .unwrap_or(false);

    if !configured {
        if clean_model.is_empty() {
            return json!({ "ok": false, "message": "Enter a model name before adding." });
        }
        if !is_local_provider(slug) && clean_key.is_empty() {
            return json!({ "ok": false, "message": "Enter an API key before adding." });
        }

        let key_flag = format!("--api-key={clean_key}");
        let model_flag = format!("--model={clean_model}");
        let mut args = vec!["transport", "add", slug, "--yes", &model_flag];
        if !clean_key.is_empty() {
            args.push(&key_flag);
        }
        let (added, add_msg) = run_aiplug_cli(cfg, &args);
        if !added {
            return json!({ "ok": false, "message": add_msg });
        }

        // Verify connection before committing to the saved list; roll back if it fails
        let (tested, test_msg) = run_aiplug_cli(cfg, &["transport", "test", slug]);
        if !tested {
            let _ = run_aiplug_cli(cfg, &["transport", "remove", slug, "--yes"]);
            return json!({
                "ok": false,
                "message": format!("Connection test failed (not added): {test_msg}")
            });
        }

        if activate {
            let _ = run_aiplug_cli(cfg, &["transport", "use", slug, "--yes"]);
        }
        return json!({ "ok": true, "message": "Verified and added" });
    }

    // Existing configured provider: update only supplied fields (model-only keeps saved key)
    let key_flag = format!("--api-key={clean_key}");
    let model_flag = format!("--model={clean_model}");
    let mut args = vec!["transport", "update", slug];
    if !clean_key.is_empty() {
        args.push(&key_flag);
    }
    if !clean_model.is_empty() {
        args.push(&model_flag);
    }
    if args.len() > 3 {
        let (done, msg) = run_aiplug_cli(cfg, &args);
        if !done {
            return json!({ "ok": false, "message": msg });
        }
    }
    if activate {
        let _ = run_aiplug_cli(cfg, &["transport", "use", slug, "--yes"]);
    }
    json!({ "ok": true, "message": "Saved" })
}
