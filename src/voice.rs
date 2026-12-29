use crate::aiplug::AiplugClient;
use crate::config::{home_dir, kokoro_installed, Config};
use anyhow::{bail, Context, Result};
use reqwest::multipart::{Form, Part};
use serde::Serialize;
use serde_json::{json, Value};
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};
use tokio::time::{sleep, Duration};

#[derive(Debug, Clone, Serialize)]
pub struct VoiceOption {
    pub id: &'static str,
    pub label: &'static str,
    pub accent: &'static str,
    pub gender: &'static str,
}

/// Curated top-tier Kokoro-82M voices selected strictly for natural human warmth and prosody.
pub const KOKORO_VOICES: &[VoiceOption] = &[
    VoiceOption { id: "af_heart", label: "Heart", accent: "Warm & Natural", gender: "Female" },
    VoiceOption { id: "af_bella", label: "Bella", accent: "Clear & Expressive", gender: "Female" },
    VoiceOption { id: "am_michael", label: "Michael", accent: "Calm & Grounded", gender: "Male" },
    VoiceOption { id: "bf_emma", label: "Emma", accent: "Soft British", gender: "Female" },
];

const KOKORO_WORKER_PY: &str = r#"
import sys, json, tempfile, os
import soundfile as sf
from kokoro_onnx import Kokoro

model_path = sys.argv[1]
voices_path = sys.argv[2]
kokoro = Kokoro(model_path, voices_path)
sys.stdout.write(json.dumps({"ready": True}) + "\n")
sys.stdout.flush()

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        req = json.loads(line)
        text = req.get("text", "")
        voice = req.get("voice", "af_heart")
        speed = float(req.get("speed", 1.0))
        lang = "en-gb" if voice.startswith("b") else "en-us"
        samples, sr = kokoro.create(text, voice=voice, speed=speed, lang=lang)
        fd, out_path = tempfile.mkstemp(prefix="fw_tts_", suffix=".wav")
        os.close(fd)
        sf.write(out_path, samples, sr)
        sys.stdout.write(json.dumps({"wav": out_path}) + "\n")
        sys.stdout.flush()
    except Exception as e:
        sys.stdout.write(json.dumps({"error": str(e)}) + "\n")
        sys.stdout.flush()
"#;

struct KokoroWorker {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

#[derive(Debug, Clone, Serialize)]
pub struct VoiceSettings {
    pub engine: String,
    pub voice: String,
    pub speed: f32,
}

/// Manages local Apple Silicon `whisper.cpp` (STT) + open-source `Kokoro-82M` neural TTS with `<2ms` barge-in.
#[derive(Clone)]
pub struct VoiceEngine {
    http: reqwest::Client,
    whisper_url: String,
    whisper_bin: Option<PathBuf>,
    whisper_model: Option<PathBuf>,
    settings: Arc<RwLock<VoiceSettings>>,
    kokoro: Arc<Mutex<Option<KokoroWorker>>>,
    speaking: Arc<AtomicBool>,
    interrupted: Arc<AtomicBool>,
    active_player: Arc<Mutex<Option<Child>>>,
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

        let root = home_dir().unwrap_or_default();
        let engine = if kokoro_installed(&root) && cfg.tts_engine != "macos" {
            "kokoro".to_string()
        } else {
            "macos".to_string()
        };

        Self {
            http: reqwest::Client::new(),
            whisper_url: format!("http://127.0.0.1:{}", cfg.whisper_port),
            whisper_bin,
            whisper_model,
            settings: Arc::new(RwLock::new(VoiceSettings {
                engine,
                voice: cfg.tts_voice.clone(),
                speed: cfg.tts_speed,
            })),
            kokoro: Arc::new(Mutex::new(None)),
            speaking: Arc::new(AtomicBool::new(false)),
            interrupted: Arc::new(AtomicBool::new(false)),
            active_player: Arc::new(Mutex::new(None)),
            speech_queue: Arc::new(Mutex::new(Vec::new())),
            draining: Arc::new(AtomicBool::new(false)),
        }
    }

    pub fn has_local_whisper(&self) -> bool {
        self.whisper_bin.is_some() && self.whisper_model.is_some()
    }

    pub fn has_kokoro(&self) -> bool {
        home_dir().map(|r| kokoro_installed(&r)).unwrap_or(false)
    }

    pub async fn current_settings(&self) -> VoiceSettings {
        self.settings.read().await.clone()
    }

    pub async fn update_settings(&self, voice: String, speed: f32) {
        let mut guard = self.settings.write().await;
        guard.voice = voice;
        guard.speed = speed.clamp(0.75, 1.45);
        if self.has_kokoro() {
            guard.engine = "kokoro".to_string();
        }
    }

    pub fn local_model_label(&self) -> String {
        match (&self.whisper_bin, &self.whisper_model) {
            (Some(_), Some(m)) => m
                .file_name()
                .map(|n| format!("whisper.cpp ({})", n.to_string_lossy()))
                .unwrap_or_else(|| "whisper.cpp".to_string()),
            _ => "aiplug /v1/audio/transcriptions".to_string(),
        }
    }

    pub async fn tts_label(&self) -> String {
        let st = self.settings.read().await;
        if st.engine == "kokoro" && self.has_kokoro() {
            format!("Kokoro-82M ONNX ({})", st.voice)
        } else {
            format!("macOS fallback ({})", st.voice)
        }
    }

    pub fn is_speaking(&self) -> bool {
        self.speaking.load(Ordering::Relaxed)
    }

    pub async fn interrupt(&self) {
        self.interrupted.store(true, Ordering::Relaxed);
        {
            let mut q = self.speech_queue.lock().await;
            q.clear();
        }
        {
            let mut guard = self.active_player.lock().await;
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        self.speaking.store(false, Ordering::Relaxed);
    }

    pub fn reset_turn(&self) {
        self.interrupted.store(false, Ordering::Relaxed);
    }

    pub async fn warm_up_kokoro(&self) {
        if !self.has_kokoro() {
            return;
        }
        let mut guard = self.kokoro.lock().await;
        if guard.is_none() {
            *guard = spawn_kokoro_worker().ok();
        }
    }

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
            let st = self.settings.read().await.clone();

            let mut wav_to_cleanup: Option<PathBuf> = None;
            let spawned = if st.engine == "kokoro" && self.has_kokoro() {
                match self.synthesize_kokoro(&sentence, &st.voice, st.speed).await {
                    Ok(wav_path) => {
                        if self.interrupted.load(Ordering::Relaxed) {
                            let _ = std::fs::remove_file(&wav_path);
                            break;
                        }
                        let cmd = Command::new("afplay")
                            .arg(&wav_path)
                            .stdin(Stdio::null())
                            .stdout(Stdio::null())
                            .stderr(Stdio::null())
                            .spawn();
                        wav_to_cleanup = Some(wav_path);
                        cmd
                    }
                    Err(_) => spawn_macos_say(&sentence),
                }
            } else {
                spawn_macos_say(&sentence)
            };

            if let Ok(child) = spawned {
                {
                    let mut guard = self.active_player.lock().await;
                    *guard = Some(child);
                }
                loop {
                    sleep(Duration::from_millis(25)).await;
                    let mut guard = self.active_player.lock().await;
                    let Some(c) = guard.as_mut() else {
                        break;
                    };
                    if let Ok(Some(_)) = c.try_wait() {
                        *guard = None;
                        break;
                    }
                }
            }
            if let Some(p) = wav_to_cleanup {
                let _ = std::fs::remove_file(p);
            }
        }
        self.speaking.store(false, Ordering::Relaxed);
        self.draining.store(false, Ordering::SeqCst);
    }

    async fn synthesize_kokoro(&self, text: &str, voice: &str, speed: f32) -> Result<PathBuf> {
        let mut guard = self.kokoro.lock().await;
        if guard.is_none() {
            *guard = Some(spawn_kokoro_worker()?);
        }
        let worker = guard.as_mut().context("Kokoro worker missing")?;
        let req = json!({
            "text": text,
            "voice": voice,
            "speed": speed,
        });
        if writeln!(worker.stdin, "{req}").is_err() || worker.stdin.flush().is_err() {
            *guard = None;
            bail!("Kokoro stdin write failed");
        }
        let mut line = String::new();
        if worker.stdout.read_line(&mut line).unwrap_or(0) == 0 {
            *guard = None;
            bail!("Kokoro worker closed stdout");
        }
        let val: Value = serde_json::from_str(line.trim())?;
        if let Some(wav) = val.get("wav").and_then(|w| w.as_str()) {
            return Ok(PathBuf::from(wav));
        }
        bail!(
            "Kokoro error: {}",
            val.get("error").and_then(|e| e.as_str()).unwrap_or("unknown")
        )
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

fn spawn_kokoro_worker() -> Result<KokoroWorker> {
    let root = home_dir()?;
    let py = root.join("tts-venv/bin/python");
    let model = root.join("models/kokoro-v1.0.int8.onnx");
    let voices = root.join("models/voices-v1.0.bin");
    if !py.exists() || !model.exists() || !voices.exists() {
        bail!("Kokoro ONNX assets not installed in ~/.freewill");
    }

    let mut child = Command::new(py)
        .args([
            "-u",
            "-c",
            KOKORO_WORKER_PY,
            &model.to_string_lossy(),
            &voices.to_string_lossy(),
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;

    let stdin = child.stdin.take().context("No Kokoro stdin")?;
    let mut stdout = BufReader::new(child.stdout.take().context("No Kokoro stdout")?);
    let mut ready_line = String::new();
    stdout.read_line(&mut ready_line)?;
    if !ready_line.contains("ready") {
        bail!("Kokoro worker failed startup: {ready_line}");
    }

    Ok(KokoroWorker {
        _child: child,
        stdin,
        stdout,
    })
}

fn spawn_macos_say(sentence: &str) -> std::io::Result<Child> {
    Command::new("say")
        .args(["-v", "Samantha", "-r", "190", sentence])
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
}

fn strip_whisper_artifacts(s: &str) -> String {
    let trimmed = s.trim();
    if trimmed.starts_with('[') && trimmed.ends_with(']') && trimmed.len() <= 24 {
        return String::new();
    }
    if trimmed.starts_with('(') && trimmed.ends_with(')') && trimmed.len() <= 24 {
        return String::new();
    }
    trimmed.to_string()
}

fn clean_for_speech(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if matches!(ch, '`' | '*' | '#' | '~' | '>' | '_') {
            continue;
        }
        out.push(ch);
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn convert_to_wav_16k(input: &[u8]) -> Result<Vec<u8>> {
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
