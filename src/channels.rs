use crate::config::{load_memory_bundle, TelegramConfig};
use crate::engine::{AgentSession, GatePolicy, StreamEvent};
use crate::gatekeeper::ApprovalHub;
use crate::pulse;
use crate::voice::VoiceEngine;
use anyhow::Result;
use axum::{
    extract::{Multipart, Path, State},
    response::{
        sse::{Event, KeepAlive, Sse},
        Html,
    },
    routing::{get, post},
    Json, Router,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::convert::Infallible;
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};
use tokio::time::{sleep, Duration};
use tokio_stream::wrappers::ReceiverStream;

const UI_HTML: &str = include_str!("ui.html");

pub type SharedAgent = Arc<Mutex<AgentSession>>;

#[derive(Clone)]
pub struct AppState {
    pub agent: SharedAgent,
    pub approvals: ApprovalHub,
    pub voice: VoiceEngine,
}

#[derive(Deserialize)]
struct ChatReq {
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
struct DecisionReq {
    approved: bool,
}

#[derive(Deserialize)]
struct AutopilotReq {
    enabled: bool,
}

pub fn build_router(state: AppState) -> Router {
    Router::new()
        .route("/", get(|| async { Html(UI_HTML) }))
        .route("/healthz", get(|| async { Json(json!({ "ok": true })) }))
        .route(
            "/api/memory",
            get(|| async { load_memory_bundle().unwrap_or_default() }),
        )
        .route(
            "/api/pulse",
            get(|| async {
                let st = pulse::load_state().unwrap_or_default();
                Json(st)
            }),
        )
        .route(
            "/api/voice/state",
            get(|State(st): State<AppState>| async move {
                Json(json!({
                    "speaking": st.voice.is_speaking(),
                    "local_whisper": st.voice.has_local_whisper(),
                    "stt_engine": st.voice.local_model_label(),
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
                let fallback = {
                    let guard = st.agent.lock().await;
                    guard.client().clone()
                };
                match st.voice.transcribe(audio, &fname, &fallback).await {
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
                match guard.turn(&req.message, &policy, req.speak).await {
                    Ok(reply) => Json(ChatResp {
                        reply: Some(reply),
                        transcript: None,
                        error: None,
                    }),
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
            post(|State(st): State<AppState>, Json(req): Json<ChatReq>| async move {
                let (tx, rx) = mpsc::channel::<Result<Event, Infallible>>(128);
                let policy = GatePolicy::AsyncQueue(st.approvals.clone());
                let agent = Arc::clone(&st.agent);

                tokio::spawn(async move {
                    let mut guard = agent.lock().await;
                    let tx_events = tx.clone();
                    let result = guard
                        .turn_streaming(&req.message, &policy, req.speak, move |ev| {
                            let payload = match ev {
                                StreamEvent::Delta(d) => json!({ "type": "delta", "delta": d }),
                                StreamEvent::Tool(t) => json!({ "type": "tool", "name": t }),
                            };
                            let _ = tx_events.try_send(Ok(Event::default().data(payload.to_string())));
                        })
                        .await;

                    match result {
                        Ok(full) => {
                            let done = json!({ "type": "done", "reply": full });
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
        .with_state(state)
}

/// Lightweight Telegram Bot long-polling loop supporting text, voice notes (via local Whisper!), and `/approve` `/deny`.
pub async fn run_telegram_loop(
    tg: TelegramConfig,
    agent: SharedAgent,
    approvals: ApprovalHub,
    voice: VoiceEngine,
) -> Result<()> {
    let Some(token) = tg.bot_token else {
        return Ok(());
    };
    let http = reqwest::Client::new();
    let base = format!("https://api.telegram.org/bot{token}");
    let mut offset: i64 = 0;

    loop {
        let url = format!("{base}/getUpdates?timeout=25&offset={offset}");
        let Ok(resp) = http.get(&url).send().await else {
            sleep(Duration::from_secs(5)).await;
            continue;
        };
        let Ok(body) = resp.json::<Value>().await else {
            sleep(Duration::from_secs(5)).await;
            continue;
        };

        if let Some(items) = body.get("result").and_then(|r| r.as_array()) {
            for item in items {
                if let Some(uid) = item.get("update_id").and_then(|u| u.as_i64()) {
                    offset = uid + 1;
                }
                let Some(msg) = item.get("message") else { continue };
                let Some(chat_id) = msg.pointer("/chat/id").and_then(|c| c.as_i64()) else {
                    continue;
                };
                if let Some(allowed) = tg.allowed_chat_id {
                    if chat_id != allowed {
                        continue;
                    }
                }

                let mut input = msg.get("text").and_then(|t| t.as_str()).map(String::from);

                if let Some(ref txt) = input {
                    let cmd = txt.trim();
                    if cmd == "/approve" || cmd == "/deny" {
                        let ok = cmd == "/approve";
                        let note = match approvals.resolve_latest(ok).await {
                            Some(id) => format!(
                                "Gatekeeper #{id}: {}",
                                if ok { "approved" } else { "denied" }
                            ),
                            None => "No pending Gatekeeper request.".to_string(),
                        };
                        let _ = send_tg(&http, &base, chat_id, &note).await;
                        continue;
                    }
                }

                if input.is_none() {
                    if let Some(file_id) = msg.pointer("/voice/file_id").and_then(|f| f.as_str()) {
                        if let Ok(bytes) = download_telegram_file(&http, &token, file_id).await {
                            let fallback = {
                                let guard = agent.lock().await;
                                guard.client().clone()
                            };
                            if let Ok(t) = voice.transcribe(bytes, "voice.ogg", &fallback).await {
                                if !t.is_empty() {
                                    input = Some(t);
                                }
                            }
                        }
                    }
                }

                if let Some(prompt) = input {
                    let agent_clone = Arc::clone(&agent);
                    let approvals_clone = approvals.clone();
                    let http_clone = http.clone();
                    let base_clone = base.clone();
                    tokio::spawn(async move {
                        let policy = GatePolicy::AsyncQueue(approvals_clone);
                        let reply = {
                            let mut guard = agent_clone.lock().await;
                            guard
                                .turn(&prompt, &policy, false)
                                .await
                                .unwrap_or_else(|e| format!("Error: {e}"))
                        };
                        let _ = send_tg(&http_clone, &base_clone, chat_id, &reply).await;
                    });
                }
            }
        }
    }
}

async fn send_tg(http: &reqwest::Client, base: &str, chat_id: i64, text: &str) -> Result<()> {
    let _ = http
        .post(format!("{base}/sendMessage"))
        .json(&json!({ "chat_id": chat_id, "text": text }))
        .send()
        .await?;
    Ok(())
}

async fn download_telegram_file(
    http: &reqwest::Client,
    token: &str,
    file_id: &str,
) -> Result<Vec<u8>> {
    let meta: Value = http
        .get(format!(
            "https://api.telegram.org/bot{token}/getFile?file_id={file_id}"
        ))
        .send()
        .await?
        .json()
        .await?;
    let file_path = meta
        .pointer("/result/file_path")
        .and_then(|p| p.as_str())
        .unwrap_or_default();
    let bytes = http
        .get(format!(
            "https://api.telegram.org/file/bot{token}/{file_path}"
        ))
        .send()
        .await?
        .bytes()
        .await?;
    Ok(bytes.to_vec())
}
