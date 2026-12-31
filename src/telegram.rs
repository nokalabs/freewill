use crate::agents::AgentRegistry;
use crate::aiplug::strip_leaked_markup;
use crate::config::{home_dir, Config};
use crate::conversations;
use crate::engine::{AgentSession, GatePolicy, StreamEvent, TurnChannel};
use crate::gatekeeper::ApprovalHub;
use crate::voice::VoiceEngine;
use anyhow::{bail, Context, Result};
use reqwest::multipart::{Form, Part};
use serde_json::{json, Value};
use std::path::Path;
use std::sync::{Arc, OnceLock, RwLock as StdRwLock};
use tokio::sync::{Mutex, RwLock};
use tokio::time::{sleep, Duration, Instant};

#[derive(Debug, Clone, Default)]
struct TelegramRuntimeState {
    last_chat_id: Option<i64>,
    last_message_id: Option<i64>,
    bot_token: Option<String>,
}

static TG_STATE: OnceLock<StdRwLock<TelegramRuntimeState>> = OnceLock::new();

fn tg_state() -> &'static StdRwLock<TelegramRuntimeState> {
    TG_STATE.get_or_init(|| StdRwLock::new(TelegramRuntimeState::default()))
}

pub fn record_incoming_context(token: &str, chat_id: i64, message_id: Option<i64>) {
    if let Ok(mut g) = tg_state().write() {
        g.bot_token = Some(token.to_string());
        g.last_chat_id = Some(chat_id);
        if message_id.is_some() {
            g.last_message_id = message_id;
        }
    }
}

pub fn resolve_target(cfg: &Config) -> Result<(String, i64, Option<i64>)> {
    let st = tg_state().read().ok().map(|g| g.clone()).unwrap_or_default();
    let token = cfg
        .telegram
        .bot_token
        .clone()
        .or(st.bot_token)
        .filter(|s| !s.trim().is_empty())
        .context("Telegram bot token is not configured in Settings -> Integrations.")?;
    let chat_id = st
        .last_chat_id
        .or(cfg.telegram.allowed_chat_id)
        .context("No Telegram chat ID known yet. Send a message to your bot on Telegram or set Allowed Chat ID in Settings -> Integrations.")?;
    Ok((token, chat_id, st.last_message_id))
}

/// Always-running Telegram loop with its OWN dedicated `AgentSession` (completely isolated from
/// the Mac UI session so Telegram never blocks, stalls, or cross-contaminates Mac chat).
/// Watches `cfg_lock` live — connects automatically the moment a Bot Token is saved (zero restart).
pub async fn run_telegram_loop(
    cfg_lock: Arc<RwLock<Config>>,
    agents: AgentRegistry,
    approvals: ApprovalHub,
    voice: VoiceEngine,
) {
    let init_cfg = cfg_lock.read().await.clone();
    let tg_agent = match AgentSession::new(init_cfg, voice.clone(), agents) {
        Ok(s) => Arc::new(Mutex::new(s)),
        Err(_) => return,
    };
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(35))
        .build()
        .unwrap_or_default();
    let mut offset: i64 = 0;
    let mut active_token = String::new();

    loop {
        let cur_cfg = {
            let g = cfg_lock.read().await;
            g.clone()
        };
        let tg_cfg = cur_cfg.telegram.clone();
        let Some(token) = tg_cfg
            .bot_token
            .as_deref()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(String::from)
        else {
            sleep(Duration::from_secs(2)).await;
            continue;
        };

        if token != active_token {
            active_token = token.clone();
            offset = 0;
            if let Ok(mut g) = tg_state().write() {
                g.bot_token = Some(token.clone());
                if g.last_chat_id.is_none() {
                    g.last_chat_id = tg_cfg.allowed_chat_id;
                }
            }
        }

        let base = format!("https://api.telegram.org/bot{token}");
        let updates_url = format!("https://api.telegram.org/bot{token}/getUpdates");
        let offset_str = offset.to_string();
        let Ok(resp) = http
            .get(&updates_url)
            .query(&[("timeout", "20"), ("offset", offset_str.as_str())])
            .send()
            .await
        else {
            sleep(Duration::from_secs(4)).await;
            continue;
        };
        let Ok(body) = resp.json::<Value>().await else {
            sleep(Duration::from_secs(4)).await;
            continue;
        };
        if !body.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
            sleep(Duration::from_secs(5)).await;
            continue;
        }

        let Some(items) = body.get("result").and_then(|r| r.as_array()) else {
            continue;
        };

        for item in items {
            if let Some(update_id) = item.get("update_id").and_then(|u| u.as_i64()) {
                offset = update_id + 1;
            }
            let Some(msg) = item.get("message") else {
                continue;
            };
            let Some(chat_id) = msg.pointer("/chat/id").and_then(|c| c.as_i64()) else {
                continue;
            };
            if let Some(allowed) = tg_cfg.allowed_chat_id {
                if chat_id != allowed {
                    continue;
                }
            }
            let message_id = msg.get("message_id").and_then(|m| m.as_i64());
            record_incoming_context(&token, chat_id, message_id);

            // Handle inline approvals immediately without waiting on Monitor lock
            if let Some(raw_txt) = msg.get("text").and_then(|t| t.as_str()) {
                let cmd = raw_txt.trim().to_lowercase();
                if cmd == "/approve" || cmd == "/deny" {
                    let ok = cmd == "/approve";
                    let note = match approvals.resolve_latest(ok).await {
                        Some(id) => format!("Request #{id}: {}", if ok { "allowed ✅" } else { "denied ❌" }),
                        None => "No pending permission request.".to_string(),
                    };
                    let _ = send_text(&http, &base, chat_id, &note).await;
                    continue;
                }
                if matches!(cmd.as_str(), "yes" | "allow" | "ok" | "no" | "deny" | "cancel")
                    && !approvals.list_pending().await.is_empty()
                {
                    let ok = matches!(cmd.as_str(), "yes" | "allow" | "ok");
                    if let Some(id) = approvals.resolve_latest(ok).await {
                        let _ = send_text(
                            &http,
                            &base,
                            chat_id,
                            &format!("Request #{id}: {}", if ok { "allowed ✅" } else { "denied ❌" }),
                        )
                        .await;
                        continue;
                    }
                }
            }

            // Spawn handler so getUpdates keeps receiving /approve or interrupts immediately
            let http_c = http.clone();
            let token_c = token.clone();
            let base_c = base.clone();
            let msg_c = msg.clone();
            let cfg_c = cur_cfg.clone();
            let agent_c = Arc::clone(&tg_agent);
            let approvals_c = approvals.clone();
            let voice_c = voice.clone();

            tokio::spawn(async move {
                handle_telegram_message(
                    http_c,
                    token_c,
                    base_c,
                    chat_id,
                    message_id,
                    msg_c,
                    cfg_c,
                    agent_c,
                    approvals_c,
                    voice_c,
                )
                .await;
            });
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn handle_telegram_message(
    http: reqwest::Client,
    token: String,
    base: String,
    chat_id: i64,
    message_id: Option<i64>,
    msg: Value,
    latest_cfg: Config,
    agent: Arc<Mutex<AgentSession>>,
    approvals: ApprovalHub,
    voice: VoiceEngine,
) {
    let mut display_user = String::new();
    let mut prompt_parts: Vec<String> = Vec::new();
    let mut is_voice_msg = false;

    if let Some(txt) = msg.get("text").and_then(|t| t.as_str()) {
        if !txt.trim().is_empty() {
            display_user = txt.trim().to_string();
            prompt_parts.push(txt.trim().to_string());
        }
    }

    let caption = msg
        .get("caption")
        .and_then(|c| c.as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(String::from);

    // 1. Incoming voice note or audio file -> decode via ffmpeg -> transcribe via local Whisper
    let audio_file_id = msg
        .pointer("/voice/file_id")
        .and_then(|f| f.as_str())
        .map(|id| (id.to_string(), "voice.ogg".to_string(), true))
        .or_else(|| {
            msg.pointer("/audio/file_id").and_then(|f| f.as_str()).map(|id| {
                let name = msg
                    .pointer("/audio/file_name")
                    .and_then(|n| n.as_str())
                    .unwrap_or("audio.mp3")
                    .to_string();
                (id.to_string(), name, true)
            })
        });

    if let Some((file_id, fname, _)) = audio_file_id {
        is_voice_msg = true;
        let _ = send_chat_action(&http, &base, chat_id, "typing").await;
        match download_telegram_file(&http, &token, &file_id).await {
            Ok((bytes, _)) => {
                let fallback = {
                    let guard = agent.lock().await;
                    guard.client().clone()
                };
                match voice
                    .transcribe_with_context(
                        bytes,
                        &fname,
                        &fallback,
                        latest_cfg.effective_monitor_name(),
                        &latest_cfg.user_name,
                    )
                    .await
                {
                    Ok(t) if !t.trim().is_empty() => {
                        let clean = t.trim().to_string();
                        display_user = format!("🎤 {clean}");
                        prompt_parts.push(format!(
                            "[Incoming Telegram voice message transcription]: {clean}"
                        ));
                    }
                    _ => {
                        let _ = send_text(
                            &http,
                            &base,
                            chat_id,
                            "I couldn't clearly hear that voice note — could you send it again?",
                        )
                        .await;
                        return;
                    }
                }
            }
            Err(e) => {
                let _ = send_text(&http, &base, chat_id, &format!("Could not download voice note: {e}")).await;
                return;
            }
        }
    }

    // 2. Incoming photo
    if let Some(photos) = msg.get("photo").and_then(|p| p.as_array()) {
        if let Some(best) = photos.last() {
            if let Some(file_id) = best.get("file_id").and_then(|f| f.as_str()) {
                if let Ok((bytes, ext)) = download_telegram_file(&http, &token, file_id).await {
                    if let Ok(saved) = save_inbox_file(&bytes, &format!("photo_{}.{ext}", chrono::Utc::now().timestamp_millis())) {
                        let cap = caption.clone().unwrap_or_default();
                        display_user = if cap.is_empty() {
                            format!("📷 Photo saved: {}", saved.display())
                        } else {
                            format!("📷 {cap}")
                        };
                        prompt_parts.push(format!(
                            "[Incoming Telegram photo saved at `{}`]{}",
                            saved.display(),
                            if cap.is_empty() { String::new() } else { format!(" Caption: {cap}") }
                        ));
                    }
                }
            }
        }
    }

    // 3. Incoming document / file
    if let Some(doc) = msg.get("document") {
        if let Some(file_id) = doc.get("file_id").and_then(|f| f.as_str()) {
            let orig_name = doc
                .get("file_name")
                .and_then(|n| n.as_str())
                .unwrap_or("attachment.bin");
            if let Ok((bytes, _)) = download_telegram_file(&http, &token, file_id).await {
                if let Ok(saved) = save_inbox_file(&bytes, orig_name) {
                    let cap = caption.clone().unwrap_or_default();
                    display_user = if cap.is_empty() {
                        format!("📎 {orig_name}")
                    } else {
                        format!("📎 {orig_name} — {cap}")
                    };
                    prompt_parts.push(format!(
                        "[Incoming Telegram file `{orig_name}` saved at `{}`]{}",
                        saved.display(),
                        if cap.is_empty() { String::new() } else { format!(" Caption: {cap}") }
                    ));
                }
            }
        }
    }

    // 4. Incoming location
    if let Some(loc) = msg.get("location") {
        let lat = loc.get("latitude").and_then(|v| v.as_f64()).unwrap_or(0.0);
        let lon = loc.get("longitude").and_then(|v| v.as_f64()).unwrap_or(0.0);
        display_user = format!("📍 Location ({lat:.5}, {lon:.5})");
        prompt_parts.push(format!("[Incoming Telegram location: latitude={lat}, longitude={lon}]"));
    }

    if prompt_parts.is_empty() {
        return;
    }

    // Record user turn immediately into today's day-based External Conversation
    let conv_id = conversations::get_or_create_daily_external("telegram")
        .map(|c| c.id)
        .unwrap_or_else(|_| "ext-telegram-today".to_string());
    let _ = conversations::append_turn(&conv_id, "user", &display_user);

    let voice_ready = voice.is_ready().await;
    let tg_hint = format!(
        "[Channel: Telegram | chat_id={chat_id}{}{} | Native Telegram tools are ready to call directly: `telegram_send_voice`, `telegram_send_file`, `telegram_send_screenshot`, `telegram_send_poll`, `telegram_react`, `telegram_send_location`. Feel free to use natural emojis, reactions, polls, files, screenshots, or voice notes when helpful.{}]",
        message_id.map(|m| format!(" | message_id={m}")).unwrap_or_default(),
        if is_voice_msg { " | user sent a voice note" } else { "" },
        if is_voice_msg && voice_ready {
            " Because the user sent a voice note and your local voice is ready, you may either reply in text OR call `telegram_send_voice` directly to send an audio voice note."
        } else if voice_ready {
            " Your local voice is ready — call `telegram_send_voice` directly whenever the user asks for a voice note."
        } else {
            ""
        }
    );
    let full_prompt = format!("{tg_hint}\n{}", prompt_parts.join("\n"));

    // Keep Telegram "typing..." indicator alive while Monitor thinks / runs tools
    let typing_http = http.clone();
    let typing_base = base.clone();
    let typing_task = tokio::spawn(async move {
        loop {
            let _ = send_chat_action(&typing_http, &typing_base, chat_id, "typing").await;
            sleep(Duration::from_secs(4)).await;
        }
    });

    // Live-streaming channel from Monitor -> Telegram (snappy sendMessage + 450ms editMessageText ticks)
    let (delta_tx, mut delta_rx) = tokio::sync::mpsc::unbounded_channel::<String>();
    let stream_http = http.clone();
    let stream_base = base.clone();
    let streamer_task = tokio::spawn(async move {
        let mut acc = String::new();
        let mut sent_msg_id: Option<i64> = None;
        let mut last_edit = Instant::now() - Duration::from_secs(2);
        let mut last_sent_text = String::new();
        let mut tick = tokio::time::interval(Duration::from_millis(450));
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Skip);

        loop {
            let mut flush_now = false;
            tokio::select! {
                maybe_chunk = delta_rx.recv() => {
                    match maybe_chunk {
                        Some(chunk) => {
                            acc.push_str(&chunk);
                            if sent_msg_id.is_none() && acc.trim().chars().count() >= 12 {
                                flush_now = true;
                            } else if last_edit.elapsed() >= Duration::from_millis(450) {
                                flush_now = true;
                            }
                        }
                        None => break,
                    }
                }
                _ = tick.tick() => {
                    if !acc.is_empty() && last_edit.elapsed() >= Duration::from_millis(450) {
                        flush_now = true;
                    }
                }
            }

            if !flush_now {
                continue;
            }
            let clean = strip_leaked_markup(&acc).trim().to_string();
            if clean.is_empty() || clean.eq_ignore_ascii_case("[silent]") || clean == last_sent_text {
                continue;
            }
            let mut preview: String = clean.chars().take(3900).collect();
            preview.push_str(" ▍");
            if let Some(mid) = sent_msg_id {
                let _ = edit_text(&stream_http, &stream_base, chat_id, mid, &preview).await;
                last_sent_text = clean;
                last_edit = Instant::now();
            } else if let Ok(mid) = send_text_returning_id(&stream_http, &stream_base, chat_id, &preview).await {
                sent_msg_id = Some(mid);
                last_sent_text = clean;
                last_edit = Instant::now();
            }
        }
        (sent_msg_id, last_sent_text)
    });

    let policy = GatePolicy::AsyncQueue(approvals);
    let reply = {
        let mut guard = agent.lock().await;
        // Sync latest config (provider switches, monitor name, etc.) without touching Mac UI's session
        let _ = guard.update_config(latest_cfg);
        // Load today's external conversation context so Monitor remembers today's Telegram thread
        if let Ok(conv) = conversations::load_conversation(&conv_id) {
            let prior: Vec<_> = conv
                .turns
                .iter()
                .take(conv.turns.len().saturating_sub(1))
                .cloned()
                .collect();
            let _ = guard.bind_conversation(&conv_id, &prior);
        }
        let tx = delta_tx.clone();
        guard.preload_tools(&[
            "telegram_send_voice",
            "telegram_send_screenshot",
            "telegram_send_file",
            "telegram_send_poll",
            "telegram_react",
            "telegram_send_location",
        ]);
        guard
            .turn_streaming_on_channel(&full_prompt, TurnChannel::Telegram, &policy, move |ev| {
                if let StreamEvent::Delta(d) = ev {
                    let _ = tx.send(d);
                }
            })
            .await
            .unwrap_or_else(|e| format!("Error: {e}"))
    };
    drop(delta_tx);
    typing_task.abort();

    let (streamed_msg_id, _last_sent) = streamer_task.await.unwrap_or((None, String::new()));
    let final_clean = strip_leaked_markup(&reply).trim().to_string();

    if !final_clean.is_empty() && !final_clean.eq_ignore_ascii_case("[silent]") {
        let chunks = split_telegram_text(&final_clean, 3950);
        if let Some(mid) = streamed_msg_id {
            if let Some(first) = chunks.first() {
                // Always finalize edit to strip the trailing `▍` streaming indicator
                let _ = edit_text(&http, &base, chat_id, mid, first).await;
            }
            for extra in chunks.iter().skip(1) {
                let _ = send_text(&http, &base, chat_id, extra).await;
            }
        } else {
            for part in &chunks {
                let _ = send_text(&http, &base, chat_id, part).await;
            }
        }
        let _ = conversations::append_turn(&conv_id, "assistant", &final_clean);
    } else {
        // Monitor completed via a Telegram tool (e.g. voice note / screenshot / reaction) with [silent]
        let _ = conversations::append_turn(&conv_id, "assistant", "_(Replied via Telegram media/action)_");
    }
}

fn split_telegram_text(text: &str, max_chars: usize) -> Vec<String> {
    let chars: Vec<char> = text.chars().collect();
    if chars.len() <= max_chars {
        return vec![text.to_string()];
    }
    let mut out = Vec::new();
    let mut i = 0;
    while i < chars.len() {
        let end = (i + max_chars).min(chars.len());
        out.push(chars[i..end].iter().collect());
        i = end;
    }
    out
}

fn save_inbox_file(bytes: &[u8], filename: &str) -> Result<std::path::PathBuf> {
    let dir = home_dir()?.join("telegram_inbox");
    std::fs::create_dir_all(&dir)?;
    let safe_name: String = filename
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_') { c } else { '_' })
        .collect();
    let dest = dir.join(if safe_name.is_empty() { "file.bin".to_string() } else { safe_name });
    std::fs::write(&dest, bytes)?;
    Ok(dest)
}

async fn send_chat_action(http: &reqwest::Client, base: &str, chat_id: i64, action: &str) -> Result<()> {
    let _ = http
        .post(format!("{base}/sendChatAction"))
        .json(&json!({ "chat_id": chat_id, "action": action }))
        .send()
        .await?;
    Ok(())
}

async fn send_text(http: &reqwest::Client, base: &str, chat_id: i64, text: &str) -> Result<()> {
    let _ = send_text_returning_id(http, base, chat_id, text).await?;
    Ok(())
}

fn escape_html_tg(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Converts standard Markdown (`**bold**`, `*italic*`, `~~strike~~`, `` `code` ``,
/// fenced code blocks, `# headings`, `> blockquotes`, `- bullets`, `[label](url)`)
/// into safe Telegram Bot API HTML (`parse_mode: "HTML"`).
pub fn markdown_to_telegram_html(md: &str) -> String {
    let mut out = String::with_capacity(md.len() + 32);
    let mut in_code_block = false;
    let mut code_buf = String::new();
    let lines: Vec<&str> = md.lines().collect();

    for (idx, raw_line) in lines.iter().enumerate() {
        let trimmed = raw_line.trim_start();
        if trimmed.starts_with("```") {
            if in_code_block {
                out.push_str("<pre><code>");
                out.push_str(&escape_html_tg(code_buf.trim_end_matches('\n')));
                out.push_str("</code></pre>");
                code_buf.clear();
                in_code_block = false;
                if idx + 1 < lines.len() {
                    out.push('\n');
                }
            } else {
                in_code_block = true;
                code_buf.clear();
            }
            continue;
        }
        if in_code_block {
            code_buf.push_str(raw_line);
            code_buf.push('\n');
            continue;
        }

        // Blockquotes (`> text`)
        if let Some(rest) = trimmed.strip_prefix("> ") {
            out.push_str("<blockquote>");
            out.push_str(&format_inline_md(rest));
            out.push_str("</blockquote>");
        } else if let Some(h) = strip_md_heading(trimmed) {
            out.push_str("<b>");
            out.push_str(&format_inline_md(h));
            out.push_str("</b>");
        } else if let Some(item) = trimmed.strip_prefix("- ").or_else(|| trimmed.strip_prefix("* ")) {
            out.push_str("• ");
            out.push_str(&format_inline_md(item));
        } else {
            out.push_str(&format_inline_md(raw_line));
        }

        if idx + 1 < lines.len() {
            out.push('\n');
        }
    }

    // Handle an unclosed code fence gracefully while streaming mid-block
    if in_code_block && !code_buf.is_empty() {
        out.push_str("<pre><code>");
        out.push_str(&escape_html_tg(code_buf.trim_end_matches('\n')));
        out.push_str("</code></pre>");
    }

    out
}

fn strip_md_heading(line: &str) -> Option<&str> {
    let hashes = line.bytes().take_while(|&b| b == b'#').count();
    if (1..=6).contains(&hashes) {
        line[hashes..].strip_prefix(' ').map(str::trim)
    } else {
        None
    }
}

fn format_inline_md(line: &str) -> String {
    let chars: Vec<char> = line.chars().collect();
    let n = chars.len();
    let mut out = String::with_capacity(line.len() + 16);
    let mut i = 0;

    while i < n {
        // Inline code: `...`
        if chars[i] == '`' {
            if let Some(end) = chars[i + 1..].iter().position(|&c| c == '`') {
                let inner: String = chars[i + 1..i + 1 + end].iter().collect();
                out.push_str("<code>");
                out.push_str(&escape_html_tg(&inner));
                out.push_str("</code>");
                i += end + 2;
                continue;
            }
        }
        // Markdown link: [label](https://...)
        if chars[i] == '[' {
            if let Some(close_br) = chars[i + 1..].iter().position(|&c| c == ']') {
                let after = i + 1 + close_br + 1;
                if after < n && chars[after] == '(' {
                    if let Some(close_p) = chars[after + 1..].iter().position(|&c| c == ')') {
                        let label: String = chars[i + 1..i + 1 + close_br].iter().collect();
                        let url: String = chars[after + 1..after + 1 + close_p].iter().collect();
                        if url.starts_with("http://") || url.starts_with("https://") {
                            out.push_str("<a href=\"");
                            out.push_str(&escape_html_tg(&url).replace('"', "&quot;"));
                            out.push_str("\">");
                            out.push_str(&escape_html_tg(&label));
                            out.push_str("</a>");
                            i = after + 1 + close_p + 1;
                            continue;
                        }
                    }
                }
            }
        }
        // Bold: **text** or __text__
        if i + 1 < n && ((chars[i] == '*' && chars[i + 1] == '*') || (chars[i] == '_' && chars[i + 1] == '_')) {
            let marker = chars[i];
            if let Some(rel_end) = find_double_marker(&chars[i + 2..], marker) {
                if rel_end > 0 {
                    let inner: String = chars[i + 2..i + 2 + rel_end].iter().collect();
                    out.push_str("<b>");
                    out.push_str(&format_inline_md(&inner));
                    out.push_str("</b>");
                    i += 2 + rel_end + 2;
                    continue;
                }
            }
        }
        // Strikethrough: ~~text~~
        if i + 1 < n && chars[i] == '~' && chars[i + 1] == '~' {
            if let Some(rel_end) = find_double_marker(&chars[i + 2..], '~') {
                if rel_end > 0 {
                    let inner: String = chars[i + 2..i + 2 + rel_end].iter().collect();
                    out.push_str("<s>");
                    out.push_str(&format_inline_md(&inner));
                    out.push_str("</s>");
                    i += 2 + rel_end + 2;
                    continue;
                }
            }
        }
        // Italic: *text* (avoid matching standalone `* ` or mid-word underscores)
        if chars[i] == '*' && i + 1 < n && chars[i + 1] != ' ' && chars[i + 1] != '*' {
            if let Some(rel_end) = chars[i + 1..].iter().position(|&c| c == '*') {
                if rel_end > 0 && chars[i + rel_end] != ' ' {
                    let inner: String = chars[i + 1..i + 1 + rel_end].iter().collect();
                    out.push_str("<i>");
                    out.push_str(&format_inline_md(&inner));
                    out.push_str("</i>");
                    i += rel_end + 2;
                    continue;
                }
            }
        }

        match chars[i] {
            '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"),
            '>' => out.push_str("&gt;"),
            c => out.push(c),
        }
        i += 1;
    }
    out
}

fn find_double_marker(slice: &[char], marker: char) -> Option<usize> {
    for j in 0..slice.len().saturating_sub(1) {
        if slice[j] == marker && slice[j + 1] == marker {
            return Some(j);
        }
    }
    None
}

async fn send_text_returning_id(
    http: &reqwest::Client,
    base: &str,
    chat_id: i64,
    text: &str,
) -> Result<i64> {
    let html = markdown_to_telegram_html(text);
    let resp = http
        .post(format!("{base}/sendMessage"))
        .json(&json!({ "chat_id": chat_id, "text": html, "parse_mode": "HTML" }))
        .send()
        .await?;
    let val: Value = resp.json().await.unwrap_or_default();
    if val.get("ok").and_then(|v| v.as_bool()).unwrap_or(false) {
        return Ok(val.pointer("/result/message_id").and_then(|m| m.as_i64()).unwrap_or(0));
    }
    // Safe plain-text fallback if a mid-stream fragment ever has invalid HTML
    let fallback = http
        .post(format!("{base}/sendMessage"))
        .json(&json!({ "chat_id": chat_id, "text": text }))
        .send()
        .await?;
    let fval: Value = fallback.json().await.unwrap_or_default();
    Ok(fval.pointer("/result/message_id").and_then(|m| m.as_i64()).unwrap_or(0))
}

async fn edit_text(
    http: &reqwest::Client,
    base: &str,
    chat_id: i64,
    message_id: i64,
    text: &str,
) -> Result<()> {
    if message_id <= 0 {
        return Ok(());
    }
    let html = markdown_to_telegram_html(text);
    let resp = http
        .post(format!("{base}/editMessageText"))
        .json(&json!({
            "chat_id": chat_id,
            "message_id": message_id,
            "text": html,
            "parse_mode": "HTML"
        }))
        .send()
        .await?;
    if !resp.status().is_success() {
        let _ = http
            .post(format!("{base}/editMessageText"))
            .json(&json!({
                "chat_id": chat_id,
                "message_id": message_id,
                "text": text
            }))
            .send()
            .await;
    }
    Ok(())
}

async fn download_telegram_file(
    http: &reqwest::Client,
    token: &str,
    file_id: &str,
) -> Result<(Vec<u8>, String)> {
    let meta: Value = http
        .get(format!("https://api.telegram.org/bot{token}/getFile?file_id={file_id}"))
        .send()
        .await?
        .json()
        .await?;
    let file_path = meta
        .pointer("/result/file_path")
        .and_then(|p| p.as_str())
        .context("Telegram getFile returned no file_path")?;
    let ext = Path::new(file_path)
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("bin")
        .to_string();
    let bytes = http
        .get(format!("https://api.telegram.org/file/bot{token}/{file_path}"))
        .send()
        .await?
        .bytes()
        .await?;
    Ok((bytes.to_vec(), ext))
}

// ---------------- Native Telegram Tool Executors for Monitor ----------------

pub fn tool_read_recent(limit: usize) -> String {
    let list = conversations::list_conversations().unwrap_or_default();
    let tg_convs: Vec<_> = list
        .into_iter()
        .filter(|c| c.kind == "external" && c.platform.as_deref() == Some("telegram"))
        .take(3)
        .collect();

    if tg_convs.is_empty() {
        return "No Telegram messages recorded yet.".to_string();
    }

    let mut lines = Vec::new();
    let mut remaining = limit;
    for meta in tg_convs {
        if remaining == 0 {
            break;
        }
        if let Ok(conv) = conversations::load_conversation(&meta.id) {
            let start = conv.turns.len().saturating_sub(remaining);
            for t in &conv.turns[start..] {
                lines.push(format!("[{} | {}]: {}", meta.title, t.role, t.content));
            }
            remaining = remaining.saturating_sub(conv.turns.len() - start);
        }
    }

    if lines.is_empty() {
        "Telegram thread exists, but has no messages yet.".to_string()
    } else {
        format!(
            "Recent Telegram messages (read-only — reply on your current channel unless asked to message Telegram):\n{}",
            lines.join("\n")
        )
    }
}

pub async fn tool_send_message(cfg: &Config, text: &str) -> String {
    if text.trim().is_empty() {
        return "Error: `text` is required.".to_string();
    }
    let (token, chat_id, _) = match resolve_target(cfg) {
        Ok(t) => t,
        Err(e) => return format!("Error: {e}"),
    };
    let http = reqwest::Client::new();
    let base = format!("https://api.telegram.org/bot{token}");
    for part in split_telegram_text(text.trim(), 3950) {
        if let Err(e) = send_text(&http, &base, chat_id, &part).await {
            return format!("Telegram sendMessage failed: {e}");
        }
    }
    if let Ok(conv) = conversations::get_or_create_daily_external("telegram") {
        let _ = conversations::append_turn(&conv.id, "assistant", text.trim());
    }
    "Sent message on Telegram. (Now confirm briefly to the user on your current channel.)".to_string()
}

pub async fn tool_send_voice(cfg: &Config, voice: &VoiceEngine, text: &str, caption: Option<&str>) -> String {
    if text.trim().is_empty() {
        return "Error: `text` is required to synthesize a voice note.".to_string();
    }
    if !voice.is_ready().await {
        return "Error: No local voice model is installed yet. Enable a voice in Settings -> Voice, or reply in text.".to_string();
    }
    let (token, chat_id, _) = match resolve_target(cfg) {
        Ok(t) => t,
        Err(e) => return format!("Error: {e}"),
    };
    let http = reqwest::Client::new();
    let base = format!("https://api.telegram.org/bot{token}");
    let _ = send_chat_action(&http, &base, chat_id, "record_voice").await;

    let ogg_bytes = match voice.synthesize_to_ogg_opus(text).await {
        Ok(b) => b,
        Err(e) => return format!("Voice synthesis failed: {e}"),
    };

    let part = match Part::bytes(ogg_bytes).file_name("reply.ogg").mime_str("audio/ogg") {
        Ok(p) => p,
        Err(e) => return format!("Multipart error: {e}"),
    };
    let mut form = Form::new()
        .text("chat_id", chat_id.to_string())
        .part("voice", part);
    if let Some(cap) = caption.map(str::trim).filter(|s| !s.is_empty()) {
        form = form.text("caption", cap.to_string());
    }
    match http.post(format!("{base}/sendVoice")).multipart(form).send().await {
        Ok(r) if r.status().is_success() => {
            if let Ok(conv) = conversations::get_or_create_daily_external("telegram") {
                let _ = conversations::append_turn(&conv.id, "assistant", &format!("🔊 [Voice note]: {}", text.trim()));
            }
            "Sent voice note on Telegram.".to_string()
        }
        Ok(r) => format!("Telegram sendVoice failed (HTTP {}): {}", r.status(), r.text().await.unwrap_or_default()),
        Err(e) => format!("Telegram sendVoice error: {e}"),
    }
}

pub async fn tool_send_file(cfg: &Config, path_str: &str, caption: Option<&str>) -> String {
    let expanded = if let Some(rest) = path_str.strip_prefix("~/") {
        dirs::home_dir()
            .map(|h| h.join(rest).to_string_lossy().to_string())
            .unwrap_or_else(|| path_str.to_string())
    } else {
        path_str.to_string()
    };
    let path = Path::new(&expanded);
    if !path.exists() {
        return format!("Error: file not found at `{expanded}`.");
    }
    let bytes = match std::fs::read(path) {
        Ok(b) => b,
        Err(e) => return format!("Error reading `{expanded}`: {e}"),
    };
    let (token, chat_id, _) = match resolve_target(cfg) {
        Ok(t) => t,
        Err(e) => return format!("Error: {e}"),
    };
    let fname = path
        .file_name()
        .and_then(|s| s.to_str())
        .unwrap_or("file.bin")
        .to_string();
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_lowercase();

    let (endpoint, field, action) = match ext.as_str() {
        "png" | "jpg" | "jpeg" | "webp" => ("sendPhoto", "photo", "upload_photo"),
        "mp4" | "mov" | "m4v" => ("sendVideo", "video", "upload_video"),
        "mp3" | "m4a" | "wav" | "flac" => ("sendAudio", "audio", "upload_voice"),
        _ => ("sendDocument", "document", "upload_document"),
    };

    let http = reqwest::Client::new();
    let base = format!("https://api.telegram.org/bot{token}");
    let _ = send_chat_action(&http, &base, chat_id, action).await;

    let part = Part::bytes(bytes).file_name(fname.clone());
    let mut form = Form::new()
        .text("chat_id", chat_id.to_string())
        .part(field, part);
    if let Some(cap) = caption.map(str::trim).filter(|s| !s.is_empty()) {
        form = form.text("caption", cap.to_string());
    }
    match http.post(format!("{base}/{endpoint}")).multipart(form).send().await {
        Ok(r) if r.status().is_success() => format!("Sent `{fname}` via Telegram ({endpoint})."),
        Ok(r) => format!("Telegram {endpoint} failed (HTTP {}): {}", r.status(), r.text().await.unwrap_or_default()),
        Err(e) => format!("Telegram {endpoint} error: {e}"),
    }
}

pub async fn tool_send_screenshot(cfg: &Config, caption: Option<&str>) -> String {
    let (token, chat_id, _) = match resolve_target(cfg) {
        Ok(t) => t,
        Err(e) => return format!("Error: {e}"),
    };
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(20))
        .build()
        .unwrap_or_default();
    let base = format!("https://api.telegram.org/bot{token}");
    let _ = send_chat_action(&http, &base, chat_id, "upload_photo").await;

    // 1. Prefer in-process NativeScreenBridge (/screenshot) so TCC Screen Recording matches Freewill.app
    let png_bytes = match http.get("http://127.0.0.1:3778/screenshot").send().await {
        Ok(resp) if resp.status().is_success() => resp.bytes().await.ok().map(|b| b.to_vec()),
        _ => None,
    };

    let png_bytes = match png_bytes {
        Some(b) if b.len() > 100 => b,
        _ => {
            // Fallback to macOS screencapture CLI
            let tmp = std::env::temp_dir().join(format!("fw_tg_shot_{}.png", chrono::Utc::now().timestamp_millis()));
            let ok = std::process::Command::new("/usr/sbin/screencapture")
                .args(["-x", "-m", &tmp.to_string_lossy()])
                .status()
                .map(|s| s.success())
                .unwrap_or(false);
            let data = if ok { std::fs::read(&tmp).ok() } else { None };
            let _ = std::fs::remove_file(&tmp);
            match data {
                Some(b) if b.len() > 100 => b,
                _ => {
                    return "Error: could not capture screenshot. Check Screen Recording permission for Freewill in System Settings -> Privacy & Security -> Screen Recording.".to_string();
                }
            }
        }
    };

    let part = match Part::bytes(png_bytes).file_name("screenshot.png").mime_str("image/png") {
        Ok(p) => p,
        Err(e) => return format!("Multipart error: {e}"),
    };
    let mut form = Form::new()
        .text("chat_id", chat_id.to_string())
        .part("photo", part);
    if let Some(cap) = caption.map(str::trim).filter(|s| !s.is_empty()) {
        form = form.text("caption", cap.to_string());
    }
    match http.post(format!("{base}/sendPhoto")).multipart(form).send().await {
        Ok(r) if r.status().is_success() => "Captured live Mac screenshot and sent to Telegram.".to_string(),
        Ok(r) => format!("Telegram sendPhoto failed (HTTP {}): {}", r.status(), r.text().await.unwrap_or_default()),
        Err(e) => format!("Telegram sendPhoto error: {e}"),
    }
}

pub async fn tool_send_poll(
    cfg: &Config,
    question: &str,
    options: &[String],
    is_anonymous: bool,
    allows_multiple: bool,
) -> String {
    if question.trim().is_empty() || options.len() < 2 {
        return "Error: `question` and at least 2 `options` are required for a Telegram poll.".to_string();
    }
    let (token, chat_id, _) = match resolve_target(cfg) {
        Ok(t) => t,
        Err(e) => return format!("Error: {e}"),
    };
    let http = reqwest::Client::new();
    let base = format!("https://api.telegram.org/bot{token}");
    let opts: Vec<Value> = options.iter().take(10).map(|o| json!({ "text": o })).collect();
    match http
        .post(format!("{base}/sendPoll"))
        .json(&json!({
            "chat_id": chat_id,
            "question": question.trim(),
            "options": opts,
            "is_anonymous": is_anonymous,
            "allows_multiple_answers": allows_multiple,
        }))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => format!("Sent poll \"{}\" with {} options on Telegram.", question.trim(), opts.len()),
        Ok(r) => format!("Telegram sendPoll failed (HTTP {}): {}", r.status(), r.text().await.unwrap_or_default()),
        Err(e) => format!("Telegram sendPoll error: {e}"),
    }
}

pub async fn tool_react(cfg: &Config, emoji: &str, message_id_override: Option<i64>) -> String {
    if emoji.trim().is_empty() {
        return "Error: `emoji` is required (e.g. \"👍\", \"🔥\", \"❤️\", \"😂\").".to_string();
    }
    let (token, chat_id, last_mid) = match resolve_target(cfg) {
        Ok(t) => t,
        Err(e) => return format!("Error: {e}"),
    };
    let Some(mid) = message_id_override.or(last_mid) else {
        return "Error: no recent Telegram message ID to react to.".to_string();
    };
    let http = reqwest::Client::new();
    let base = format!("https://api.telegram.org/bot{token}");
    match http
        .post(format!("{base}/setMessageReaction"))
        .json(&json!({
            "chat_id": chat_id,
            "message_id": mid,
            "reaction": [{ "type": "emoji", "emoji": emoji.trim() }]
        }))
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => format!("Reacted with {} on Telegram.", emoji.trim()),
        Ok(r) => format!("Telegram setMessageReaction failed (HTTP {}): {}", r.status(), r.text().await.unwrap_or_default()),
        Err(e) => format!("Telegram reaction error: {e}"),
    }
}

pub async fn tool_send_location(
    cfg: &Config,
    lat: Option<f64>,
    lon: Option<f64>,
    title: Option<&str>,
) -> String {
    let (token, chat_id, _) = match resolve_target(cfg) {
        Ok(t) => t,
        Err(e) => return format!("Error: {e}"),
    };
    let http = reqwest::Client::builder()
        .timeout(Duration::from_secs(10))
        .build()
        .unwrap_or_default();

    let (latitude, longitude, label) = match (lat, lon) {
        (Some(la), Some(lo)) => (la, lo, title.unwrap_or("Shared location").to_string()),
        _ => match resolve_device_location(&http).await {
            Ok((la, lo, city)) => (la, lo, title.map(String::from).unwrap_or(city)),
            Err(e) => return format!("Could not resolve Mac location: {e}"),
        },
    };

    let base = format!("https://api.telegram.org/bot{token}");
    let res = if !label.is_empty() && title.is_some() {
        http.post(format!("{base}/sendVenue"))
            .json(&json!({
                "chat_id": chat_id,
                "latitude": latitude,
                "longitude": longitude,
                "title": label,
                "address": format!("{latitude:.5}, {longitude:.5}")
            }))
            .send()
            .await
    } else {
        http.post(format!("{base}/sendLocation"))
            .json(&json!({
                "chat_id": chat_id,
                "latitude": latitude,
                "longitude": longitude
            }))
            .send()
            .await
    };

    match res {
        Ok(r) if r.status().is_success() => format!("Sent location pin ({latitude:.5}, {longitude:.5} — {label}) on Telegram."),
        Ok(r) => format!("Telegram sendLocation failed (HTTP {}): {}", r.status(), r.text().await.unwrap_or_default()),
        Err(e) => format!("Telegram sendLocation error: {e}"),
    }
}

async fn resolve_device_location(http: &reqwest::Client) -> Result<(f64, f64, String)> {
    // Fast network/IP geolocation (works reliably even with lid closed without CoreLocation prompts)
    if let Ok(resp) = http.get("https://ipinfo.io/json").send().await {
        if let Ok(val) = resp.json::<Value>().await {
            if let Some(loc) = val.get("loc").and_then(|v| v.as_str()) {
                let mut parts = loc.split(',');
                if let (Some(la), Some(lo)) = (
                    parts.next().and_then(|s| s.trim().parse::<f64>().ok()),
                    parts.next().and_then(|s| s.trim().parse::<f64>().ok()),
                ) {
                    let city = val.get("city").and_then(|v| v.as_str()).unwrap_or("Mac Location");
                    let region = val.get("region").and_then(|v| v.as_str()).unwrap_or("");
                    let label = if region.is_empty() { city.to_string() } else { format!("{city}, {region}") };
                    return Ok((la, lo, label));
                }
            }
        }
    }
    bail!("Network location lookup unavailable")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn converts_markdown_to_telegram_html() {
        let md = "## Plan\n- **Bold** and *italic* and `x < 5 & y > 2`\n> Note with [Link](https://nokalabs.com)\n```rust\nlet a = 1 < 2;\n```";
        let html = markdown_to_telegram_html(md);
        assert!(html.contains("<b>Plan</b>"));
        assert!(html.contains("• <b>Bold</b> and <i>italic</i> and <code>x &lt; 5 &amp; y &gt; 2</code>"));
        assert!(html.contains("<blockquote>Note with <a href=\"https://nokalabs.com\">Link</a></blockquote>"));
        assert!(html.contains("<pre><code>let a = 1 &lt; 2;</code></pre>"));
    }
}
