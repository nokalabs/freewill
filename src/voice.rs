use crate::aiplug::AiplugClient;
use crate::config::Config;
use anyhow::{bail, Result};
use reqwest::multipart::{Form, Part};
use serde_json::Value;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::Mutex;
use tokio::time::{sleep, Duration};

/// Manages local Apple Silicon `whisper-server` (zero-cloud STT) + interruptible neural TTS queue.
#[derive(Clone)]
pub struct VoiceEngine {
    http: reqwest::Client,
    whisper_url: String,
    whisper_bin: Option<PathBuf>,
    whisper_model: Option<PathBuf>,
    tts_voice: String,
    speaking: Arc<AtomicBool>,
    interrupted: Arc<AtomicBool>,
    active_tts: Arc<Mutex<Option<Child>>>,
    speech_queue: Arc<Mutex<Vec<String>>>,
    draining: Arc<AtomicBool>,
}

impl VoiceEngine {
    pub fn from_config(cfg: &Config) -> Self {
        let whisper_bin = cfg
            .whisper_server_bin
            .as_ref()
            .map(PathBuf::from)
            .filter(|p| p.exists())
            .or_else(discover_whisper_bin);

        let whisper_model = cfg
            .whisper_model_path
            .as_ref()
            .map(PathBuf::from)
            .filter(|p| p.exists())
            .or_else(discover_whisper_model);

        Self {
            http: reqwest::Client::new(),
            whisper_url: format!("http://127.0.0.1:{}", cfg.whisper_port),
            whisper_bin,
            whisper_model,
            tts_voice: cfg.tts_voice.clone(),
            speaking: Arc::new(AtomicBool::new(false)),
            interrupted: Arc::new(AtomicBool::new(false)),
            active_tts: Arc::new(Mutex::new(None)),
            speech_queue: Arc::new(Mutex::new(Vec::new())),
            draining: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn has_local_whisper(&self) -> bool {
        self.whisper_bin.is_some() && self.whisper_model.is_some()
    }

    pub fn local_model_label(&self) -> String {
        match (&self.whisper_bin, &self.whisper_model) {
            (Some(_), Some(m)) => m
                .file_name()
                .map(|n| format!("local whisper.cpp ({})", n.to_string_lossy()))
                .unwrap_or_else(|| "local whisper.cpp".to_string()),
            _ => "aiplug /v1/audio/transcriptions".to_string(),
        }
    }

    pub fn is_speaking(&self) -> bool {
        self.speaking.load(Ordering::Relaxed)
    }

    /// Immediately cuts off any in-flight or queued speech (human barge-in).
    pub async fn interrupt(&self) {
        self.interrupted.store(true, Ordering::Relaxed);
        {
            let mut q = self.speech_queue.lock().await;
            q.clear();
        }
        {
            let mut guard = self.active_tts.lock().await;
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        self.speaking.store(false, Ordering::Relaxed);
    }

    /// Prepares for a fresh assistant turn (clears previous interrupt flag).
    pub fn reset_turn(&self) {
        self.interrupted.store(false, Ordering::Relaxed);
    }

    /// Enqueues a sentence/clause to be spoken sequentially without overlapping.
    pub async fn enqueue_sentence(&self, text: &str) {
        if self.interrupted.load(Ordering::Relaxed) {
            return;
        }
        let cleaned = clean_for_speech(text);
        if cleaned.is_empty() {
            return;
        }
        {
            let mut q = self.speech_queue.lock().await;
            q.push(cleaned);
        }
        if self
            .draining
            .compare_exchange(false, true, Ordering::SeqCst, Ordering::SeqCst)
            .is_ok()
        {
            let engine = self.clone();
            tokio::spawn(async move {
                engine.drain_speech_loop().await;
            });
        }
    }

    async fn drain_speech_loop(&self) {
        loop {
            if self.interrupted.load(Ordering::Relaxed) {
                let mut q = self.speech_queue.lock().await;
                q.clear();
                break;
            }
            let next = {
                let mut q = self.speech_queue.lock().await;
                if q.is_empty() {
                    None
                } else {
                    Some(q.remove(0))
                }
            };
            let Some(sentence) = next else {
                break;
            };

            self.speaking.store(true, Ordering::Relaxed);
            let spawned = Command::new("say")
                .args(["-v", &self.tts_voice, "-r", "192", &sentence])
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(Stdio::null())
                .spawn();

            if let Ok(child) = spawned {
                {
                    let mut guard = self.active_tts.lock().await;
                    *guard = Some(child);
                }
                loop {
                    sleep(Duration::from_millis(35)).await;
                    let mut guard = self.active_tts.lock().await;
                    let Some(c) = guard.as_mut() else {
                        break;
                    };
                    if let Ok(Some(_)) = c.try_wait() {
                        *guard = None;
                        break;
                    }
                }
            }
        }
        self.speaking.store(false, Ordering::Relaxed);
        self.draining.store(false, Ordering::SeqCst);
    }

    async fn whisper_online(&self) -> bool {
        match self.http.get(&self.whisper_url).send().await {
            Ok(r) => r.status().is_success() || r.status().as_u16() == 404,
            Err(_) => false,
        }
    }

    pub async fn ensure_whisper_server(&self) -> Result<bool> {
        if !self.has_local_whisper() {
            return Ok(false);
        }
        if self.whisper_online().await {
            return Ok(true);
        }
        let (Some(bin), Some(model)) = (&self.whisper_bin, &self.whisper_model) else {
            return Ok(false);
        };
        let port = self
            .whisper_url
            .rsplit(':')
            .next()
            .unwrap_or("3712")
            .to_string();

        let _ = Command::new(bin)
            .args([
                "--host",
                "127.0.0.1",
                "--port",
                &port,
                "-m",
                &model.to_string_lossy(),
                "-nt",
                "-t",
                "4",
            ])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn();

        for _ in 0..30 {
            sleep(Duration::from_millis(150)).await;
            if self.whisper_online().await {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Transcribes WAV/audio bytes using local Metal `whisper-server` first, falling back to `aiplug`.
    pub async fn transcribe(
        &self,
        audio_bytes: Vec<u8>,
        filename: &str,
        aiplug_fallback: &AiplugClient,
    ) -> Result<String> {
        let wav_bytes = if filename.ends_with(".wav") {
            audio_bytes.clone()
        } else {
            convert_to_wav_16k(&audio_bytes).unwrap_or_else(|_| audio_bytes.clone())
        };

        if self.ensure_whisper_server().await.unwrap_or(false) {
            let url = format!("{}/inference", self.whisper_url);
            let part = Part::bytes(wav_bytes)
                .file_name("speech.wav")
                .mime_str("audio/wav")?;
            let form = Form::new()
                .part("file", part)
                .text("response_format", "json")
                .text("temperature", "0.0");

            if let Ok(resp) = self.http.post(&url).multipart(form).send().await {
                if resp.status().is_success() {
                    if let Ok(raw) = resp.text().await {
                        let val: Value = serde_json::from_str(&raw).unwrap_or(Value::String(raw));
                        let txt = val
                            .get("text")
                            .and_then(|t| t.as_str())
                            .unwrap_or_default()
                            .trim()
                            .to_string();
                        return Ok(strip_whisper_artifacts(&txt));
                    }
                }
            }
        }

        aiplug_fallback.transcribe(audio_bytes, filename).await
    }
}

fn strip_whisper_artifacts(s: &str) -> String {
    let trimmed = s.trim();
    if matches!(
        trimmed,
        "[BLANK_AUDIO]" | "(blank audio)" | "[ Silence ]" | "[silence]" | "[Music]" | "you" | "Thank you."
    ) && trimmed.len() <= 14
    {
        if trimmed.starts_with('[') || trimmed.starts_with('(') {
            return String::new();
        }
    }
    trimmed.to_string()
}

fn clean_for_speech(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut in_code = false;
    for ch in s.chars() {
        if ch == '`' {
            in_code = !in_code;
            continue;
        }
        if matches!(ch, '*' | '#' | '~' | '>') {
            continue;
        }
        out.push(ch);
    }
    let _ = in_code;
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn convert_to_wav_16k(input: &[u8]) -> Result<Vec<u8>> {
    use std::io::Write;
    let mut child = Command::new("ffmpeg")
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            "pipe:0",
            "-ar",
            "16000",
            "-ac",
            "1",
            "-c:a",
            "pcm_s16le",
            "-f",
            "wav",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(input)?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() || out.stdout.is_empty() {
        bail!("ffmpeg conversion failed");
    }
    Ok(out.stdout)
}

fn discover_whisper_bin() -> Option<PathBuf> {
    let candidates = [
        PathBuf::from("/Applications/OpenWhispr.app/Contents/Resources/bin/whisper-server-darwin-arm64"),
        PathBuf::from("/opt/homebrew/bin/whisper-server"),
        PathBuf::from("/usr/local/bin/whisper-server"),
    ];
    candidates.into_iter().find(|p| Path::new(p).exists())
}

fn discover_whisper_model() -> Option<PathBuf> {
    let home = dirs::home_dir()?;
    let candidates = [
        home.join(".freewill/models/ggml-small.bin"),
        home.join(".freewill/models/ggml-base.en.bin"),
        home.join(".cache/openwhispr/whisper-models/ggml-small.bin"),
        home.join(".cache/openwhispr/whisper-models/ggml-base.en.bin"),
        PathBuf::from("/opt/homebrew/share/whisper-cpp/ggml-base.en.bin"),
    ];
    candidates.into_iter().find(|p| p.exists())
}
