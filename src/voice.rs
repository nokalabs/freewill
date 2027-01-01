use crate::aiplug::AiplugClient;
use crate::asr::TinyAsrEngine;
use crate::config::{home_dir, Config};
use anyhow::{bail, Context, Result};
use reqwest::multipart::{Form, Part};
use serde::Serialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::io::{BufRead, BufReader, Write};
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Stdio};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Arc;
use tokio::sync::{Mutex, RwLock};
use tokio::time::{sleep, Duration};

#[derive(Debug, Clone, Serialize)]
pub struct VoicePreset {
    pub id: &'static str,
    pub label: &'static str,
    pub engine: &'static str,
    pub hf_repo: &'static str,
    /// Short reference recording the multilingual model imitates (downloaded on install).
    pub ref_url: &'static str,
    pub languages: &'static str,
    pub gender: &'static str,
    pub tier: &'static str,
    pub supports_hindi: bool,
    pub traits: &'static str,
    pub size_label: &'static str,
    pub expected_mb: u64,
    pub min_ram_gb: u64,
    pub min_disk_gb: u64,
    pub requires_apple_silicon: bool,
}

pub const VOICE_CATALOG: &[VoicePreset] = &[
    VoicePreset {
        id: "aria_en",
        label: "Aria",
        engine: "chatterbox_turbo",
        hf_repo: "mlx-community/chatterbox-turbo-4bit",
        ref_url: "",
        languages: "English",
        gender: "Female",
        tier: "Light",
        supports_hindi: false,
        traits: "Warm, natural female voice. Fast 4-bit model with expressive chuckles and pauses.",
        size_label: "~400 MB",
        expected_mb: 400,
        min_ram_gb: 8,
        min_disk_gb: 2,
        requires_apple_silicon: true,
    },
    VoicePreset {
        id: "ethan_en",
        label: "Ethan",
        engine: "chatterbox_turbo",
        hf_repo: "mlx-community/chatterbox-turbo-4bit",
        ref_url: "https://storage.googleapis.com/chatterbox-demo-samples/prompts/Ethan.wav",
        languages: "English",
        gender: "Male",
        tier: "Light",
        supports_hindi: false,
        traits: "Clear, calm male voice on the same fast 4-bit engine as Aria. Shares weights with Aria.",
        size_label: "~400 MB",
        expected_mb: 400,
        min_ram_gb: 8,
        min_disk_gb: 2,
        requires_apple_silicon: true,
    },
    VoicePreset {
        id: "meera_hi",
        label: "Meera",
        engine: "omnivoice",
        hf_repo: "mlx-community/OmniVoice-4bit",
        ref_url: "https://storage.googleapis.com/chatterbox-demo-samples/mtl_prompts/hi_f1.flac",
        languages: "Hindi, English & Multilingual",
        gender: "Female",
        tier: "Multilingual",
        supports_hindi: true,
        traits: "Fast multilingual female voice (OmniVoice). Speaks Hindi, English, Hinglish and other languages naturally.",
        size_label: "~1.1 GB",
        expected_mb: 1120,
        min_ram_gb: 8,
        min_disk_gb: 3,
        requires_apple_silicon: true,
    },
    VoicePreset {
        id: "aria_en_hq",
        label: "Aria HQ",
        engine: "chatterbox_turbo",
        hf_repo: "mlx-community/chatterbox-turbo-8bit",
        ref_url: "",
        languages: "English",
        gender: "Female",
        tier: "HQ",
        supports_hindi: false,
        traits: "Higher-precision 8-bit Aria. Slightly smoother studio tone; uses more memory.",
        size_label: "~680 MB",
        expected_mb: 680,
        min_ram_gb: 12,
        min_disk_gb: 3,
        requires_apple_silicon: true,
    },
];

pub fn preset_by_id(id: &str) -> &'static VoicePreset {
    let normalized = match id {
        "arjun_hi" => "meera_hi",
        "maya_lite" => "aria_en",
        other => other,
    };
    VOICE_CATALOG
        .iter()
        .find(|v| v.id == normalized)
        .unwrap_or(&VOICE_CATALOG[0])
}

pub fn is_voice_installed(id: &str) -> bool {
    if id.trim().is_empty() {
        return false;
    }
    let Some(preset) = VOICE_CATALOG.iter().find(|v| v.id == id) else {
        return false;
    };
    let needs_ref = !preset.ref_url.is_empty();
    match preset.engine {
        "chatterbox_turbo" => {
            hf_repo_cached(preset.hf_repo) && (!needs_ref || voice_ref_path(preset.id).exists())
        }
        "chatterbox_mtl" => hf_repo_cached(preset.hf_repo) && voice_ref_path(preset.id).exists(),
        "omnivoice" => {
            hf_omnivoice_cached(preset.hf_repo)
                && (!needs_ref || voice_ref_path(preset.id).exists())
        }
        _ => false,
    }
}

pub fn voice_ref_path(id: &str) -> PathBuf {
    home_dir()
        .map(|r| r.join("voices").join(format!("{id}.ref")))
        .unwrap_or_else(|_| PathBuf::from("/nonexistent"))
}

/// Deletes downloaded local assets for an inactive voice model.
/// Refuses to delete whichever voice is currently enabled so the active voice never breaks mid-session.
pub fn delete_voice_assets(id: &str, active_voice_id: &str) -> Result<()> {
    let target = id.trim();
    if target.is_empty() {
        bail!("Missing voice_id");
    }
    if target == active_voice_id.trim() {
        bail!("Cannot delete the currently active voice. Switch to another voice or Text only first.");
    }
    let Some(preset) = VOICE_CATALOG.iter().find(|v| v.id == target) else {
        bail!("Unknown voice model: {target}");
    };
    match preset.engine {
        "chatterbox_turbo" | "chatterbox_mtl" | "omnivoice" => {
            let ref_p = voice_ref_path(preset.id);
            if ref_p.exists() {
                let _ = std::fs::remove_file(&ref_p);
            }
            if let Ok(samples_dir) = home_dir().map(|r| r.join("samples")) {
                if let Ok(rd) = std::fs::read_dir(&samples_dir) {
                    let prefix = format!("{}.", preset.id);
                    for e in rd.flatten() {
                        if e.file_name().to_string_lossy().starts_with(&prefix) {
                            let _ = std::fs::remove_file(e.path());
                        }
                    }
                }
            }
            let shared_other_installed = VOICE_CATALOG.iter().any(|v| {
                v.id != preset.id
                    && v.hf_repo == preset.hf_repo
                    && (v.id == active_voice_id.trim() || is_voice_installed(v.id))
            });
            if !shared_other_installed {
                if let Some(dir) = hf_repo_dir(preset.hf_repo) {
                    if dir.exists() {
                        std::fs::remove_dir_all(&dir)
                            .with_context(|| format!("Failed removing {}", dir.display()))?;
                    }
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn hf_repo_dir(repo_id: &str) -> Option<PathBuf> {
    if repo_id.is_empty() {
        return None;
    }
    let home = dirs::home_dir()?;
    let folder = format!("models--{}", repo_id.replace('/', "--"));
    Some(home.join(".cache/huggingface/hub").join(folder))
}

fn hf_repo_cached(repo_id: &str) -> bool {
    let Some(repo_dir) = hf_repo_dir(repo_id) else {
        return false;
    };
    let snapshots = repo_dir.join("snapshots");
    if !snapshots.exists() {
        return false;
    }
    // HuggingFace symlinks `model.safetensors` into `snapshots/<rev>/` ONLY after the full
    // multi-hundred-MB weight blob finishes downloading and verifies. Checking `>= 50 MB`
    // avoids false positives from tiny auxiliary files like `conds.safetensors` (161 KB).
    std::fs::read_dir(&snapshots)
        .ok()
        .map(|mut d| {
            d.any(|e| {
                e.ok()
                    .map(|entry| {
                        let model_path = entry.path().join("model.safetensors");
                        if let Ok(meta) = std::fs::metadata(&model_path) {
                            if meta.len() >= 50_000_000 {
                                return true;
                            }
                        }
                        std::fs::read_dir(entry.path())
                            .ok()
                            .map(|mut f| {
                                f.any(|x| {
                                    x.ok()
                                        .map(|fi| {
                                            let p = fi.path();
                                            p.file_name()
                                                .and_then(|n| n.to_str())
                                                .map(|n| n.ends_with(".safetensors"))
                                                .unwrap_or(false)
                                                && std::fs::metadata(&p)
                                                    .map(|m| m.len() >= 50_000_000)
                                                    .unwrap_or(false)
                                        })
                                        .unwrap_or(false)
                                })
                            })
                            .unwrap_or(false)
                    })
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

fn hf_omnivoice_cached(repo_id: &str) -> bool {
    let Some(repo_dir) = hf_repo_dir(repo_id) else {
        return false;
    };
    let snapshots = repo_dir.join("snapshots");
    if !snapshots.exists() {
        return false;
    }
    std::fs::read_dir(&snapshots)
        .ok()
        .map(|mut d| {
            d.any(|e| {
                e.ok()
                    .map(|entry| {
                        let main_ok = std::fs::metadata(entry.path().join("model.safetensors"))
                            .map(|m| m.len() >= 50_000_000)
                            .unwrap_or(false);
                        let tok_ok = std::fs::metadata(
                            entry.path().join("audio_tokenizer/model.safetensors"),
                        )
                        .map(|m| m.len() >= 100_000_000)
                        .unwrap_or(false);
                        main_ok && tok_ok
                    })
                    .unwrap_or(false)
            })
        })
        .unwrap_or(false)
}

fn dir_bytes(path: &Path) -> u64 {
    std::fs::read_dir(path)
        .ok()
        .map(|rd| {
            rd.filter_map(|e| e.ok())
                .filter_map(|e| e.metadata().ok())
                .filter(|m| m.is_file())
                .map(|m| m.len())
                .sum()
        })
        .unwrap_or(0)
}

#[derive(Debug, Clone, Serialize)]
pub struct DownloadStatus {
    pub state: String, // "idle" | "downloading" | "ready" | "error"
    pub percent: u8,
    pub detail: String,
    pub target_voice: String,
}

impl Default for DownloadStatus {
    fn default() -> Self {
        Self {
            state: "idle".to_string(),
            percent: 0,
            detail: String::new(),
            target_voice: String::new(),
        }
    }
}

const UNIFIED_TTS_WORKER_PY: &str = r#"
import sys, json, tempfile, os
import numpy as np
import soundfile as sf

# Model libraries print progress to stdout; keep stdout clean for the JSON protocol.
_proto = sys.stdout
sys.stdout = sys.stderr

def reply(obj):
    _proto.write(json.dumps(obj) + "\n")
    _proto.flush()

kokoro_inst = None
mlx_models = {}
ov_ref_cache = {}

def has_devanagari(text):
    return any('\u0900' <= ch <= '\u097F' for ch in text)

def resolve_hf_snap(repo):
    import glob
    folder = "models--" + repo.replace("/", "--")
    snaps = sorted(glob.glob(os.path.expanduser(f"~/.cache/huggingface/hub/{folder}/snapshots/*")))
    for s in reversed(snaps):
        if os.path.exists(os.path.join(s, "model.safetensors")):
            return s
    raise RuntimeError(f"Cached snapshot not found for {repo}")

def load_omnivoice(repo):
    if repo in mlx_models:
        return mlx_models[repo]
    from pathlib import Path
    import mlx.core as mx
    from mlx_audio.tts.models.omnivoice import Model, ModelConfig
    snap = Path(resolve_hf_snap(repo))
    cfg = json.loads((snap / "config.json").read_text())
    raw = mx.load(str(snap / "model.safetensors"))
    manifest_path = snap / "mlx_manifest.json"
    qmeta = {}
    if manifest_path.exists():
        qmeta = json.loads(manifest_path.read_text()).get("quantization", {}).get("tensors", {})
    unpacked = {}
    for k, v in raw.items():
        if k.endswith(".scales"):
            continue
        sk = k + ".scales"
        if sk in raw:
            sc = raw[sk].astype(mx.float16)
            cols = qmeta.get(k, {}).get("shape", [v.shape[0], v.shape[1] * v.shape[2] * 2])[-1]
            lo = (v & 0x0F).astype(mx.float16) - 8.0
            hi = ((v >> 4) & 0x0F).astype(mx.float16) - 8.0
            vals = mx.stack([lo, hi], axis=-1).reshape(v.shape[0], v.shape[1], -1)
            unpacked[k] = (vals * sc[:, :, None]).reshape(v.shape[0], -1)[:, :cols].astype(mx.bfloat16)
        else:
            unpacked[k] = v
    mdl = Model(ModelConfig.from_dict(cfg))
    mdl.load_weights(list(mdl.sanitize(unpacked).items()), strict=True)
    mdl = Model.post_load_hook(mdl, snap)
    mx.eval(mdl.parameters())
    mlx_models[repo] = mdl
    return mdl

def get_ov_ref(repo, mdl, ref_audio):
    key = (repo, ref_audio)
    if key not in ov_ref_cache:
        from mlx_audio.tts.models.omnivoice.utils import create_voice_clone_prompt
        ov_ref_cache[key] = create_voice_clone_prompt(ref_audio, tokenizer=mdl.audio_tokenizer)
    return ov_ref_cache[key]

def load(repo):
    from mlx_audio.tts.utils import load_model
    if repo not in mlx_models:
        mlx_models[repo] = load_model(repo)
    return mlx_models[repo]

def run(mdl, **kw):
    import mlx.core as mx
    chunks = [r.audio for r in mdl.generate(**kw)]
    if not chunks:
        raise RuntimeError("model returned no audio")
    return np.asarray(mx.concatenate(chunks, axis=0)).squeeze(), int(getattr(mdl, "sample_rate", 24000))

reply({"ready": True})

for line in sys.stdin:
    line = line.strip()
    if not line:
        continue
    try:
        req = json.loads(line)
        if req.get("warmup"):
            engine = req.get("engine", "")
            if engine in ("chatterbox_turbo", "chatterbox_mtl"):
                mdl = load(req["hf_repo"])
                ref_audio = req.get("ref_audio", "")
                if engine == "chatterbox_turbo":
                    if ref_audio and os.path.exists(ref_audio):
                        _ = run(mdl, text="Hi.", ref_audio=ref_audio)
                    else:
                        _ = run(mdl, text="Hi.")
                else:
                    _ = run(mdl, text="Hi.", lang_code="en", ref_audio=ref_audio)
            elif engine == "omnivoice":
                mdl = load_omnivoice(req["hf_repo"])
                ref_audio = req.get("ref_audio", "")
                if ref_audio and os.path.exists(ref_audio):
                    rt = get_ov_ref(req["hf_repo"], mdl, ref_audio)
                    _ = run(mdl, text="Hi.", ref_tokens=rt, language="None", num_steps=16)
                else:
                    _ = run(mdl, text="Hi.", instruct="female, warm, clear", language="None", num_steps=16)
            elif engine == "kokoro_onnx":
                from kokoro_onnx import Kokoro
                if kokoro_inst is None:
                    root = req.get("root", "")
                    kokoro_inst = Kokoro(
                        os.path.join(root, "models/kokoro-v1.0.int8.onnx"),
                        os.path.join(root, "models/voices-v1.0.bin"),
                    )
                _ = kokoro_inst.create("Hi.", voice="af_heart", speed=1.0, lang="en-us")
            reply({"warmed": True})
            continue
        engine = req.get("engine", "kokoro_onnx")
        text = req.get("text", "").strip()
        speed = float(req.get("speed", 1.0))
        root = req.get("root", "")
        fd, out_path = tempfile.mkstemp(prefix="fw_tts_", suffix=".wav")
        os.close(fd)

        if engine == "chatterbox_turbo":
            ref_audio = req.get("ref_audio", "")
            if ref_audio and os.path.exists(ref_audio):
                audio, sr = run(load(req["hf_repo"]), text=text, ref_audio=ref_audio)
            else:
                audio, sr = run(load(req["hf_repo"]), text=text)
        elif engine == "omnivoice":
            mdl = load_omnivoice(req["hf_repo"])
            ref_audio = req.get("ref_audio", "")
            if ref_audio and os.path.exists(ref_audio):
                rt = get_ov_ref(req["hf_repo"], mdl, ref_audio)
                audio, sr = run(mdl, text=text, ref_tokens=rt, language="None", num_steps=16)
            else:
                audio, sr = run(mdl, text=text, instruct="female, warm, clear", language="None", num_steps=16)
        elif engine == "chatterbox_mtl":
            lang = "hi" if has_devanagari(text) else "en"
            audio, sr = run(
                load(req["hf_repo"]),
                text=text,
                lang_code=lang,
                ref_audio=req["ref_audio"],
                exaggeration=0.55,
                cfg_weight=0.5,
                temperature=0.8,
            )
        else:
            from kokoro_onnx import Kokoro
            if kokoro_inst is None:
                kokoro_inst = Kokoro(
                    os.path.join(root, "models/kokoro-v1.0.int8.onnx"),
                    os.path.join(root, "models/voices-v1.0.bin"),
                )
            audio, sr = kokoro_inst.create(text, voice="af_heart", speed=speed, lang="en-us")
        sf.write(out_path, audio, sr)
        reply({"wav": out_path})
    except Exception as e:
        reply({"error": str(e)})
"#;

struct PythonTtsWorker {
    _child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

#[derive(Debug, Clone, Serialize)]
pub struct VoiceSettings {
    pub voice_id: String,
    pub speed: f32,
}

#[derive(Clone)]
pub struct VoiceEngine {
    http: reqwest::Client,
    pub asr: TinyAsrEngine,
    whisper_url: String,
    whisper_bin: Option<PathBuf>,
    whisper_model: Option<PathBuf>,
    settings: Arc<RwLock<VoiceSettings>>,
    worker: Arc<std::sync::Mutex<Option<PythonTtsWorker>>>,
    audio_chunks: Arc<Mutex<HashMap<u64, PathBuf>>>,
    chunk_seq: Arc<AtomicU64>,
    download_status: Arc<RwLock<DownloadStatus>>,
    speaking: Arc<AtomicBool>,
    /// Monotonic turn generation counter: `begin_turn()` & `interrupt()` bump this atomically
    /// so a stale `/api/voice/interrupt` can NEVER kill a newer turn that has already started.
    turn_gen: Arc<AtomicU64>,
    active_player: Arc<Mutex<Option<Child>>>,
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
            asr: TinyAsrEngine::from_config(cfg),
            whisper_url: format!("http://127.0.0.1:{}", cfg.whisper_port),
            whisper_bin,
            whisper_model,
            settings: Arc::new(RwLock::new(VoiceSettings {
                voice_id: cfg.voice_id.clone(),
                speed: cfg.tts_speed,
            })),
            worker: Arc::new(std::sync::Mutex::new(None)),
            audio_chunks: Arc::new(Mutex::new(HashMap::new())),
            chunk_seq: Arc::new(AtomicU64::new(1)),
            download_status: Arc::new(RwLock::new(DownloadStatus::default())),
            speaking: Arc::new(AtomicBool::new(false)),
            turn_gen: Arc::new(AtomicU64::new(1)),
            active_player: Arc::new(Mutex::new(None)),
        }
    }

    pub fn has_local_whisper(&self) -> bool {
        self.asr.has_any_installed() || (self.whisper_bin.is_some() && self.whisper_model.is_some())
    }

    pub async fn current_settings(&self) -> VoiceSettings {
        self.settings.read().await.clone()
    }

    pub async fn update_settings(&self, voice_id: String, speed: f32) {
        {
            let mut guard = self.settings.write().await;
            guard.voice_id = voice_id.clone();
            guard.speed = speed.clamp(0.8, 1.3);
        }
        if !voice_id.trim().is_empty() && is_voice_installed(&voice_id) {
            self.prewarm();
        }
    }

    /// Pre-spawns the local Python MLX TTS worker and compiles Metal shaders for the active voice
    /// in the background so the very first spoken reply plays without a cold-start pause.
    pub fn prewarm(&self) {
        let this = self.clone();
        tokio::spawn(async move {
            let st = this.settings.read().await.clone();
            if st.voice_id.trim().is_empty() || !is_voice_installed(&st.voice_id) {
                return;
            }
            let preset = preset_by_id(&st.voice_id);
            let worker = Arc::clone(&this.worker);
            let engine = preset.engine.to_string();
            let hf_repo = preset.hf_repo.to_string();
            let voice_id = preset.id.to_string();
            let _ = tokio::task::spawn_blocking(move || -> Result<()> {
                let root = home_dir()?;
                let mut guard = worker
                    .lock()
                    .map_err(|_| anyhow::anyhow!("TTS worker lock poisoned"))?;
                if guard.is_none() {
                    *guard = Some(spawn_python_worker(&root)?);
                }
                let w = guard.as_mut().context("TTS worker unavailable")?;
                let req = json!({
                    "warmup": true,
                    "engine": engine,
                    "hf_repo": hf_repo,
                    "voice_id": voice_id,
                    "root": root.to_string_lossy(),
                    "ref_audio": voice_ref_path(&voice_id).to_string_lossy(),
                });
                if writeln!(w.stdin, "{req}").is_err() || w.stdin.flush().is_err() {
                    *guard = None;
                    return Ok(());
                }
                let mut line = String::new();
                if w.stdout.read_line(&mut line).unwrap_or(0) == 0 {
                    *guard = None;
                }
                Ok(())
            })
            .await;
        });
    }

    pub async fn download_progress(&self) -> DownloadStatus {
        self.download_status.read().await.clone()
    }

    pub fn local_model_label(&self) -> String {
        if let Some(lbl) = self.asr.status_label() {
            return lbl;
        }
        match (&self.whisper_bin, &self.whisper_model) {
            (Some(_), Some(m)) => m
                .file_name()
                .map(|n| format!("whisper.cpp ({})", n.to_string_lossy()))
                .unwrap_or_else(|| "whisper.cpp".to_string()),
            _ => "TinyASR (no language pack downloaded yet)".to_string(),
        }
    }

    pub async fn tts_label(&self) -> String {
        let st = self.settings.read().await;
        if st.voice_id.trim().is_empty() {
            return "none selected (text mode; select in Settings -> Voice)".to_string();
        }
        let p = preset_by_id(&st.voice_id);
        format!("{} ({}, installed={})", p.label, p.engine, is_voice_installed(p.id))
    }

    /// WAV preview of a voice, synthesized locally by the exact model and voice it names.
    /// Not-installed voices have no preview (an error the UI turns into "Download to preview").
    pub async fn sample_audio_bytes(&self, voice_id: &str) -> Result<Vec<u8>> {
        let Some(preset) = VOICE_CATALOG.iter().find(|v| v.id == voice_id) else {
            bail!("Unknown voice");
        };
        if !is_voice_installed(preset.id) {
            bail!("Download this voice to preview it");
        }
        let samples_dir = home_dir()?.join("samples");
        std::fs::create_dir_all(&samples_dir)?;
        let repo_slug: String = preset
            .hf_repo
            .rsplit('/')
            .next()
            .unwrap_or("default")
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() { c } else { '_' })
            .collect();
        let cache_name = format!("{}.{}.{}.v3.wav", preset.id, preset.engine, repo_slug);
        let cache_file = samples_dir.join(&cache_name);
        // Drop any stale/legacy previews (including old `.v2.wav` from previous model engines)
        // so a voice preview ALWAYS matches the exact currently deployed model & weights.
        if let Ok(rd) = std::fs::read_dir(&samples_dir) {
            let prefix = format!("{}.", preset.id);
            for e in rd.flatten() {
                let name = e.file_name().to_string_lossy().to_string();
                if (name.starts_with(&prefix) && name != cache_name) || name.ends_with(".v2.wav") {
                    let _ = std::fs::remove_file(e.path());
                }
            }
        }
        if let Ok(b) = std::fs::read(&cache_file) {
            if b.len() > 200 {
                return Ok(b);
            }
        }
        let text = match preset.engine {
            "chatterbox_turbo" => "Hey! [chuckle] Good to see you. So, um, what are we working on today?",
            "chatterbox_mtl" | "omnivoice" => {
                "नमस्ते! आज हम क्या करने वाले हैं? Tell me, and let's get it done together."
            }
            _ => "Hey! Good to see you. What are we working on today?",
        };
        let wav_path = self
            .run_worker_synthesis(preset.engine, preset.hf_repo, preset.id, text, 1.0)
            .await?;
        let bytes = std::fs::read(&wav_path)?;
        let _ = std::fs::copy(&wav_path, &cache_file);
        let _ = std::fs::remove_file(&wav_path);
        Ok(bytes)
    }

    pub fn is_speaking(&self) -> bool {
        self.speaking.load(Ordering::Relaxed)
    }

    /// Atomically starts a new voice turn, immediately cancelling any older turn still in flight,
    /// and returns the unique generation token for this new turn.
    pub fn begin_turn(&self) -> u64 {
        self.turn_gen.fetch_add(1, Ordering::SeqCst) + 1
    }

    pub fn current_turn_gen(&self) -> u64 {
        self.turn_gen.load(Ordering::SeqCst)
    }

    pub fn is_turn_cancelled(&self, gen: u64) -> bool {
        self.turn_gen.load(Ordering::SeqCst) != gen
    }

    pub async fn interrupt(&self) {
        self.turn_gen.fetch_add(1, Ordering::SeqCst);
        {
            let mut guard = self.active_player.lock().await;
            if let Some(mut child) = guard.take() {
                let _ = child.kill();
                let _ = child.wait();
            }
        }
        self.speaking.store(false, Ordering::Relaxed);
    }

    /// Synthesizes a sentence into a temporary `.wav` file bound to `turn_gen` so any
    /// superseding turn or explicit interrupt discards stale audio cleanly.
    pub async fn synthesize_chunk_for_turn(&self, text: &str, turn_gen: u64) -> Result<Option<u64>> {
        if self.is_turn_cancelled(turn_gen) {
            return Ok(None);
        }
        let st = self.settings.read().await.clone();
        if st.voice_id.trim().is_empty() || !is_voice_installed(&st.voice_id) {
            bail!("No downloaded voice model selected. Open Settings -> Voice to choose one.");
        }
        let preset = preset_by_id(&st.voice_id);
        let cleaned = clean_for_speech(text, preset.engine);
        if cleaned.is_empty() {
            return Ok(None);
        }

        let wav_path = self
            .run_worker_synthesis(preset.engine, preset.hf_repo, preset.id, &cleaned, st.speed)
            .await?;

        if self.is_turn_cancelled(turn_gen) {
            let _ = std::fs::remove_file(&wav_path);
            return Ok(None);
        }

        let id = self.chunk_seq.fetch_add(1, Ordering::Relaxed);
        let mut map = self.audio_chunks.lock().await;
        map.insert(id, wav_path);
        // Prune older chunks so /tmp stays clean
        if id > 24 {
            if let Some(old) = map.remove(&(id - 24)) {
                let _ = std::fs::remove_file(old);
            }
        }
        Ok(Some(id))
    }

    /// Synthesizes a sentence for one-off callers (CLI, Telegram voice notes, approval prompts).
    pub async fn synthesize_chunk(&self, text: &str) -> Result<Option<u64>> {
        self.synthesize_chunk_for_turn(text, self.current_turn_gen())
            .await
    }

    pub async fn is_ready(&self) -> bool {
        let st = self.settings.read().await;
        !st.voice_id.trim().is_empty() && is_voice_installed(&st.voice_id)
    }

    pub async fn synthesize_to_ogg_opus(&self, text: &str) -> Result<Vec<u8>> {
        let Some(chunk_id) = self.synthesize_chunk(text).await? else {
            bail!("Voice synthesis produced no audio (check active voice model)");
        };
        let wav = self
            .read_chunk_bytes(chunk_id)
            .await
            .context("Could not read synthesized WAV chunk")?;
        tokio::task::spawn_blocking(move || convert_wav_to_ogg_opus(&wav))
            .await
            .context("Audio encode task failed")?
    }

    pub async fn read_chunk_bytes(&self, id: u64) -> Option<Vec<u8>> {
        let path = {
            let map = self.audio_chunks.lock().await;
            map.get(&id).cloned()?
        };
        std::fs::read(path).ok()
    }

    /// Local CLI playback (`afplay`) when chatting directly from terminal (`freewill chat --speak`).
    pub async fn speak_local_cli(&self, text: &str) {
        if let Ok(Some(id)) = self.synthesize_chunk(text).await {
            let path = {
                let map = self.audio_chunks.lock().await;
                map.get(&id).cloned()
            };
            if let Some(wav) = path {
                self.speaking.store(true, Ordering::Relaxed);
                if let Ok(child) = Command::new("afplay").arg(&wav).spawn() {
                    {
                        let mut g = self.active_player.lock().await;
                        *g = Some(child);
                    }
                    loop {
                        sleep(Duration::from_millis(25)).await;
                        let mut g = self.active_player.lock().await;
                        let Some(c) = g.as_mut() else { break };
                        if let Ok(Some(_)) = c.try_wait() {
                            *g = None;
                            break;
                        }
                    }
                }
                self.speaking.store(false, Ordering::Relaxed);
            }
        }
    }

    async fn run_worker_synthesis(
        &self,
        engine: &str,
        hf_repo: &str,
        voice_id: &str,
        text: &str,
        speed: f32,
    ) -> Result<PathBuf> {
        let worker = Arc::clone(&self.worker);
        let engine = engine.to_string();
        let hf_repo = hf_repo.to_string();
        let voice_id = voice_id.to_string();
        let text = text.to_string();

        // Run synchronous Python stdin/stdout I/O on a blocking OS thread so we NEVER stall
        // the Tokio event loop or concurrent LLM SSE streaming inside `tokio::join!`.
        tokio::task::spawn_blocking(move || -> Result<PathBuf> {
            let root = home_dir()?;
            let mut guard = worker
                .lock()
                .map_err(|_| anyhow::anyhow!("TTS worker lock poisoned"))?;
            if guard.is_none() {
                *guard = Some(spawn_python_worker(&root)?);
            }
            let w = guard.as_mut().context("TTS worker unavailable")?;
            let req = json!({
                "engine": engine,
                "hf_repo": hf_repo,
                "voice_id": voice_id,
                "text": text,
                "speed": speed,
                "root": root.to_string_lossy(),
                "ref_audio": voice_ref_path(&voice_id).to_string_lossy(),
            });
            if writeln!(w.stdin, "{req}").is_err() || w.stdin.flush().is_err() {
                *guard = None;
                bail!("TTS worker stdin failed");
            }
            let mut line = String::new();
            if w.stdout.read_line(&mut line).unwrap_or(0) == 0 {
                *guard = None;
                bail!("TTS worker exited unexpectedly");
            }
            let val: Value = serde_json::from_str(line.trim())?;
            if let Some(wav) = val.get("wav").and_then(|p| p.as_str()) {
                return Ok(PathBuf::from(wav));
            }
            bail!(
                "TTS error: {}",
                val.get("error").and_then(|e| e.as_str()).unwrap_or("unknown")
            )
        })
        .await
        .context("TTS worker task failed")?
    }

    /// Downloads ONLY the model assets needed for the user's chosen `voice_id` (plus Whisper STT if missing).
    /// Only activates `voice_id` in config & live settings once the full weights verify on disk.
    pub fn start_selective_download(
        &self,
        voice_id: String,
        tts_speed: f32,
        cfg_lock: Arc<RwLock<Config>>,
        activate_on_complete: bool,
    ) {
        let status_lock = Arc::clone(&self.download_status);
        let settings_lock = Arc::clone(&self.settings);
        let asr_engine = self.asr.clone();

        tokio::spawn(async move {
            let preset = preset_by_id(&voice_id);
            {
                let mut st = status_lock.write().await;
                if st.state == "downloading" && st.target_voice == preset.id {
                    // Already downloading this exact voice — don't spawn a duplicate download.
                    return;
                }
                st.state = "downloading".to_string();
                st.percent = 5;
                st.target_voice = preset.id.to_string();
                st.detail = format!("Preparing {} ({})…", preset.label, preset.size_label);
            }

            let Ok(root) = home_dir() else {
                let mut st = status_lock.write().await;
                st.state = "error".to_string();
                st.detail = "Could not open ~/.freewill".to_string();
                return;
            };

            // 1. Ensure embedded TinyASR English pack + Silero VAD (~34 MB) exists if no speech pack is downloaded yet.
            if !asr_engine.has_any_installed() {
                {
                    let mut st = status_lock.write().await;
                    st.percent = 8;
                    st.detail = "Downloading TinyASR English speech pack (~34 MB)…".to_string();
                }
                let _ = asr_engine.ensure_default_english_pack().await;
            }

            // 2. Download ONLY the selected voice's model assets (blocking I/O runs on spawn_blocking
            // while a lightweight watcher polls live bytes on disk so the progress bar moves smoothly).
            if !is_voice_installed(preset.id) {
                let stop_watch = Arc::new(AtomicBool::new(false));
                let watch_flag = Arc::clone(&stop_watch);
                let watch_status = Arc::clone(&status_lock);
                let watch_root = root.clone();
                let watch_preset = preset;
                let watcher = tokio::spawn(async move {
                    let expected_bytes = (watch_preset.expected_mb.max(1) * 1024 * 1024) as f64;
                    while !watch_flag.load(Ordering::Relaxed) {
                        let bytes = match watch_preset.engine {
                            "kokoro_onnx" => {
                                let p1 = watch_root.join("models/kokoro-v1.0.int8.onnx");
                                let p2 = watch_root.join("models/voices-v1.0.bin");
                                std::fs::metadata(p1).map(|m| m.len()).unwrap_or(0)
                                    + std::fs::metadata(p2).map(|m| m.len()).unwrap_or(0)
                            }
                            _ => hf_repo_dir(watch_preset.hf_repo)
                                .map(|d| dir_bytes(&d.join("blobs")))
                                .unwrap_or(0),
                        };
                        let mb = bytes / (1024 * 1024);
                        let pct = (((bytes as f64 / expected_bytes) * 90.0) as u8).clamp(8, 95);
                        {
                            let mut st = watch_status.write().await;
                            if st.state == "downloading" && st.target_voice == watch_preset.id {
                                st.percent = pct;
                                st.detail = if mb > 0 {
                                    format!(
                                        "Downloading {} — {} / {} MB ({}%)",
                                        watch_preset.label, mb, watch_preset.expected_mb, pct
                                    )
                                } else {
                                    format!("Downloading {} ({})…", watch_preset.label, watch_preset.size_label)
                                };
                            }
                        }
                        sleep(Duration::from_millis(500)).await;
                    }
                });

                let dl_err: Option<String> = match preset.engine {
                    "kokoro_onnx" => {
                        let r_clone = root.clone();
                        tokio::task::spawn_blocking(move || {
                            let m1 = r_clone.join("models/kokoro-v1.0.int8.onnx");
                            let m2 = r_clone.join("models/voices-v1.0.bin");
                            let s1 = Command::new("curl")
                                .args([
                                    "-sfL",
                                    "https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.0/kokoro-v1.0.int8.onnx",
                                    "-o",
                                    &m1.to_string_lossy(),
                                ])
                                .status();
                            let s2 = Command::new("curl")
                                .args([
                                    "-sfL",
                                    "https://github.com/thewh1teagle/kokoro-onnx/releases/download/model-files-v1.0/voices-v1.0.bin",
                                    "-o",
                                    &m2.to_string_lossy(),
                                ])
                                .status();
                            if s1.map(|s| s.success()).unwrap_or(false) && s2.map(|s| s.success()).unwrap_or(false) {
                                None
                            } else {
                                Some("Failed downloading Kokoro model files.".to_string())
                            }
                        })
                        .await
                        .unwrap_or_else(|e| Some(e.to_string()))
                    }
                    "chatterbox_turbo" | "chatterbox_mtl" | "omnivoice" => {
                        let py = root.join("tts-venv/bin/python");
                        let dl_script = format!(
                            "from huggingface_hub import snapshot_download; snapshot_download(repo_id={:?})",
                            preset.hf_repo
                        );
                        let ref_url = preset.ref_url;
                        let hf_repo = preset.hf_repo;
                        let eng = preset.engine;
                        let preset_id = preset.id.to_string();
                        tokio::task::spawn_blocking(move || {
                            if !ref_url.is_empty() {
                                let ref_path = voice_ref_path(&preset_id);
                                if let Some(dir) = ref_path.parent() {
                                    let _ = std::fs::create_dir_all(dir);
                                }
                                let ok = Command::new("curl")
                                    .args(["-sfL", ref_url, "-o", &ref_path.to_string_lossy()])
                                    .status()
                                    .map(|s| s.success())
                                    .unwrap_or(false);
                                if !ok {
                                    return Some("Failed downloading voice reference sample.".to_string());
                                }
                            }
                            let already_cached = if eng == "omnivoice" {
                                hf_omnivoice_cached(hf_repo)
                            } else {
                                hf_repo_cached(hf_repo)
                            };
                            if already_cached {
                                return None;
                            }
                            match Command::new(&py)
                                .env("HF_HUB_DISABLE_XET", "1")
                                .args(["-c", &dl_script])
                                .output()
                            {
                                Ok(out) if out.status.success() => None,
                                Ok(out) => {
                                    let err = String::from_utf8_lossy(&out.stderr).to_string();
                                    Some(format!(
                                        "Download failed: {}",
                                        err.lines().last().unwrap_or("unknown error")
                                    ))
                                }
                                Err(e) => Some(format!("Download failed: {e}")),
                            }
                        })
                        .await
                        .unwrap_or_else(|e| Some(e.to_string()))
                    }
                    _ => None,
                };

                stop_watch.store(true, Ordering::Relaxed);
                let _ = watcher.await;

                if let Some(msg) = dl_err {
                    let mut st = status_lock.write().await;
                    st.state = "error".to_string();
                    st.detail = msg;
                    return;
                }
            }

            if is_voice_installed(preset.id) {
                if activate_on_complete {
                    let mut disk_cfg = crate::config::load_config().unwrap_or_default();
                    disk_cfg.voice_id = preset.id.to_string();
                    disk_cfg.tts_speed = tts_speed.clamp(0.7, 1.4);
                    let _ = crate::config::save_config(&disk_cfg);
                    {
                        let mut cg = cfg_lock.write().await;
                        *cg = disk_cfg;
                    }
                    {
                        let mut sg = settings_lock.write().await;
                        sg.voice_id = preset.id.to_string();
                        sg.speed = tts_speed.clamp(0.7, 1.4);
                    }
                }
                let mut st = status_lock.write().await;
                st.state = "ready".to_string();
                st.percent = 100;
                st.detail = if activate_on_complete {
                    format!("{} downloaded and enabled.", preset.label)
                } else {
                    format!("{} downloaded.", preset.label)
                };
            } else {
                let mut st = status_lock.write().await;
                st.state = "error".to_string();
                st.detail = format!("Could not verify {} weights after download.", preset.label);
            }
        });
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
                "6",
                "-l",
                "auto",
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

    #[allow(dead_code)]
    pub async fn transcribe(
        &self,
        audio_bytes: Vec<u8>,
        filename: &str,
        aiplug_fallback: &AiplugClient,
    ) -> Result<String> {
        self.transcribe_with_context(audio_bytes, filename, aiplug_fallback, "Will", "")
            .await
    }

    pub async fn transcribe_with_context(
        &self,
        audio_bytes: Vec<u8>,
        filename: &str,
        aiplug_fallback: &AiplugClient,
        monitor_name: &str,
        user_name: &str,
    ) -> Result<String> {
        let wav_bytes = if filename.ends_with(".wav") {
            audio_bytes.clone()
        } else {
            let raw = audio_bytes.clone();
            tokio::task::spawn_blocking(move || convert_to_wav_16k(&raw))
                .await
                .ok()
                .and_then(|r| r.ok())
                .unwrap_or_else(|| audio_bytes.clone())
        };

        // Run peak AGC normalisation + pure-Rust RNNoise neural denoiser + frame-level speech VAD (~2ms)
        // before speech recognition: boosts soft consonants, strips fan/AC/desk noise, and drops non-speech blips.
        let wav_bytes = match tokio::task::spawn_blocking(move || denoise_wav_16k(wav_bytes)).await {
            Ok(Some(clean)) => clean,
            Ok(None) => return Ok(String::new()),
            Err(_) => audio_bytes.clone(),
        };

        // 1. Primary embedded pure-Rust TinyASR (+ Silero VAD + optional tinylid auto-detect).
        if let Ok(Some(tiny_text)) = self
            .asr
            .transcribe_wav_16k(&wav_bytes, monitor_name, user_name)
            .await
        {
            return Ok(strip_whisper_artifacts(&tiny_text));
        }

        // 2. Legacy local whisper-server fallback if no TinyASR pack has been downloaded yet.
        if self.ensure_whisper_server().await.unwrap_or(false) {
            let vst = self.settings.read().await.clone();
            let supports_hindi = !vst.voice_id.trim().is_empty()
                && preset_by_id(&vst.voice_id).supports_hindi;
            // Locking language to "en" when an English voice is active skips Whisper's ~150ms
            // language-detection pass and prevents short phrases from mis-detecting as random languages!
            let lang = if supports_hindi { "auto" } else { "en" };
            let mon = if monitor_name.trim().is_empty() { "Will" } else { monitor_name.trim() };
            let usr = user_name.trim();
            let vocab_prompt = if usr.is_empty() {
                format!(
                    "Freewill, {mon}. Natural conversational speech with clear grammar and punctuation. \
                     Mac, Safari, Chrome, Telegram, GitHub, Gmail, YouTube, Terminal, Finder, Settings."
                )
            } else {
                format!(
                    "Freewill, {mon}, {usr}. Natural conversational speech with clear grammar and punctuation. \
                     Mac, Safari, Chrome, Telegram, GitHub, Gmail, YouTube, Terminal, Finder, Settings."
                )
            };

            let url = format!("{}/inference", self.whisper_url);
            let part = Part::bytes(wav_bytes)
                .file_name("speech.wav")
                .mime_str("audio/wav")?;
            let form = Form::new()
                .part("file", part)
                .text("response_format", "json")
                .text("temperature", "0.0")
                .text("no_speech_thold", "0.60")
                .text("language", lang.to_string())
                .text("prompt", vocab_prompt);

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

/// Neural speech enhancement + VAD via pure-Rust RNNoise (`nnnoiseless`).
/// Upsamples 16 kHz mono PCM16 WAV -> 48 kHz -> denoises 10 ms frames -> checks speech
/// presence (`vad_prob >= 0.42`) -> downsamples cleanly back to 16 kHz WAV.
/// Returns `None` if the clip contains no genuine human speech (e.g. pure fan/desk noise).
fn denoise_wav_16k(wav: Vec<u8>) -> Option<Vec<u8>> {
    if wav.len() <= 44 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return Some(wav);
    }
    let sample_rate = u32::from_le_bytes([wav[24], wav[25], wav[26], wav[27]]);
    let channels = u16::from_le_bytes([wav[22], wav[23]]);
    let bits = u16::from_le_bytes([wav[34], wav[35]]);
    if sample_rate != 16000 || channels != 1 || bits != 16 {
        return Some(wav);
    }
    // Find "data" chunk safely
    let mut data_off = 44usize;
    if &wav[36..40] != b"data" {
        let mut pos = 12usize;
        while pos + 8 <= wav.len() {
            let sz = u32::from_le_bytes([wav[pos + 4], wav[pos + 5], wav[pos + 6], wav[pos + 7]]) as usize;
            if &wav[pos..pos + 4] == b"data" {
                data_off = pos + 8;
                break;
            }
            pos = pos.saturating_add(8 + sz);
        }
    }
    if data_off >= wav.len() {
        return Some(wav);
    }

    let mut pcm16: Vec<f32> = wav[data_off..]
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32)
        .collect();
    if pcm16.len() < 800 {
        return Some(wav);
    }

    // Peak AGC normalisation (-3 dBFS = ~22000) before RNNoise so quiet desk speech keeps
    // soft consonants (`s`, `t`, `k`, `f`, `th`) intact instead of getting attenuated as noise.
    let peak = pcm16
        .iter()
        .fold(0.0f32, |mx, &s| mx.max(s.abs()));
    if (550.0..21500.0).contains(&peak) {
        let gain = (21500.0 / peak).clamp(1.0, 5.0);
        for s in &mut pcm16 {
            *s = (*s * gain).clamp(-32767.0, 32767.0);
        }
    }

    // Linear 3x upsample 16 kHz -> 48 kHz (RNNoise expects 48 kHz in i16 float range [-32768, 32767])
    let mut up48 = Vec::with_capacity(pcm16.len() * 3);
    for i in 0..pcm16.len() {
        let a = pcm16[i];
        let b = if i + 1 < pcm16.len() { pcm16[i + 1] } else { a };
        up48.push(a);
        up48.push(a * (2.0 / 3.0) + b * (1.0 / 3.0));
        up48.push(a * (1.0 / 3.0) + b * (2.0 / 3.0));
    }

    let mut state = nnnoiseless::DenoiseState::new();
    const FRAME: usize = nnnoiseless::DenoiseState::FRAME_SIZE; // 480 samples = 10ms @ 48kHz
    let mut clean48 = Vec::with_capacity(up48.len());
    let mut out_frame = [0.0f32; FRAME];
    let mut speech_frames = 0usize;
    let mut total_frames = 0usize;

    for chunk in up48.chunks(FRAME) {
        let mut in_frame = [0.0f32; FRAME];
        in_frame[..chunk.len()].copy_from_slice(chunk);
        let vad = state.process_frame(&mut out_frame, &in_frame);
        total_frames += 1;
        if vad >= 0.40 {
            speech_frames += 1;
        }
        clean48.extend_from_slice(&out_frame[..chunk.len()]);
    }

    // Require at least ~60ms (6 frames) of neural-confirmed speech to avoid Whisper noise hallucinations
    if total_frames >= 15 && speech_frames < 5 {
        return None;
    }

    // Box-averaged 3x downsample 48 kHz -> 16 kHz
    let out_samples = clean48.len() / 3;
    let data_len = (out_samples * 2) as u32;
    let mut out = Vec::with_capacity(44 + data_len as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_len).to_le_bytes());
    out.extend_from_slice(b"WAVEfmt ");
    out.extend_from_slice(&16u32.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&16000u32.to_le_bytes());
    out.extend_from_slice(&32000u32.to_le_bytes());
    out.extend_from_slice(&2u16.to_le_bytes());
    out.extend_from_slice(&16u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_len.to_le_bytes());

    for i in 0..out_samples {
        let s = (clean48[i * 3] + clean48[i * 3 + 1] + clean48[i * 3 + 2]) / 3.0;
        let clamped = s.clamp(-32768.0, 32767.0) as i16;
        out.extend_from_slice(&clamped.to_le_bytes());
    }
    Some(out)
}

fn spawn_python_worker(root: &Path) -> Result<PythonTtsWorker> {
    let py = root.join("tts-venv/bin/python");
    if !py.exists() {
        bail!("Local TTS runtime ~/.freewill/tts-venv not initialized");
    }
    let mut child = Command::new(py)
        .env("HF_HUB_OFFLINE", "1")
        .env("TRANSFORMERS_OFFLINE", "1")
        .args(["-u", "-c", UNIFIED_TTS_WORKER_PY])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;

    let stdin = child.stdin.take().context("No TTS worker stdin")?;
    let mut stdout = BufReader::new(child.stdout.take().context("No TTS worker stdout")?);
    let mut ready_line = String::new();
    stdout.read_line(&mut ready_line)?;
    if !ready_line.contains("ready") {
        bail!("TTS worker failed startup: {ready_line}");
    }
    Ok(PythonTtsWorker {
        _child: child,
        stdin,
        stdout,
    })
}

fn strip_whisper_artifacts(s: &str) -> String {
    // Strip bracketed or parenthesized non-speech tags like [BLANK_AUDIO], [Music], (sighing)
    let mut out = String::with_capacity(s.len());
    let mut depth_sq = 0usize;
    let mut depth_pr = 0usize;
    for ch in s.chars() {
        match ch {
            '[' => depth_sq += 1,
            ']' => depth_sq = depth_sq.saturating_sub(1),
            '(' => depth_pr += 1,
            ')' => depth_pr = depth_pr.saturating_sub(1),
            _ if depth_sq == 0 && depth_pr == 0 => out.push(ch),
            _ => {}
        }
    }
    let cleaned = out.split_whitespace().collect::<Vec<_>>().join(" ");
    let trimmed = cleaned.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    // Reject punctuation-only or single-char noise blips
    let alpha_count = trimmed.chars().filter(|c| c.is_alphanumeric()).count();
    if alpha_count < 2 {
        return String::new();
    }
    // Filter common Whisper ambient-noise hallucinations when emitted standalone
    let norm = trimmed
        .to_lowercase()
        .trim_matches(|c: char| !c.is_alphanumeric())
        .to_string();
    const NOISE_HALLUCINATIONS: &[&str] = &[
        "thank you",
        "thanks",
        "thanks for watching",
        "thank you for watching",
        "you",
        "bye",
        "bye bye",
        "goodbye",
        "so",
        "hmm",
        "hm",
        "uh",
        "um",
        "oh",
        "ah",
        "mm",
        "mbc",
        "subtitles",
        "music",
        "applause",
        "laughter",
    ];
    if NOISE_HALLUCINATIONS.contains(&norm.as_str()) {
        return String::new();
    }
    trimmed.to_string()
}

pub fn is_emoji_or_pictograph(ch: char) -> bool {
    let u = ch as u32;
    matches!(
        u,
        0x200D
            | 0x20E3
            | 0xFE00..=0xFE0F
            | 0x2190..=0x21FF
            | 0x2300..=0x23FF
            | 0x2600..=0x27BF
            | 0x2B00..=0x2BFF
            | 0x1F000..=0x1FAFF
            | 0xE0020..=0xE007F
    )
}

pub fn strip_emojis(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for ch in s.chars() {
        if !is_emoji_or_pictograph(ch) {
            out.push(ch);
        }
    }
    out
}

const VALID_CHATTERBOX_CUES: &[&str] = &[
    "chuckle",
    "laugh",
    "sigh",
    "gasp",
    "cough",
    "clear throat",
    "sniff",
    "groan",
    "shush",
];

const HALLUCINATED_META_TAGS: &[&str] = &[
    "spoken",
    "voice",
    "aloud",
    "reply",
    "speaking",
    "silent",
    "speech",
    "audio",
    "action",
    "assistant",
    "monitor",
    "thinking",
    "thought",
    "response",
    "text",
];

/// Strips hallucinated stage/meta tags like `[spoken]`, `[voice]`, `[aloud]`, `[reply]`, `[silent]`
/// (which small local models sometimes invent) while leaving valid vocal cues intact for TTS.
pub fn strip_meta_stage_tags(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        if chars[i] == '[' {
            if let Some(end) = chars[i..].iter().position(|c| *c == ']') {
                if end > 1 && end <= 24 {
                    let inner: String = chars[i + 1..i + end]
                        .iter()
                        .collect::<String>()
                        .trim()
                        .to_ascii_lowercase();
                    if HALLUCINATED_META_TAGS.contains(&inner.as_str()) {
                        i += end + 1;
                        if i < chars.len() && chars[i] == ' ' && (out.is_empty() || out.ends_with(' ')) {
                            i += 1;
                        }
                        continue;
                    }
                }
            }
        }
        out.push(chars[i]);
        i += 1;
    }
    out
}

/// Strips markdown symbols AND all Unicode emojis/pictographs so TTS engines NEVER convert
/// stray emoji characters into bizarre forced vocal laughs, gasps, or noises.
/// ONLY genuine Chatterbox Turbo paralinguistic cues (`[chuckle]`, `[sigh]`, etc.) are kept for
/// `chatterbox_turbo`; every other `[...]` tag (including hallucinated `[spoken]`) is ALWAYS removed.
fn clean_for_speech(s: &str, engine: &str) -> String {
    let allow_chatterbox_cues = engine == "chatterbox_turbo";
    let allow_omnivoice_cues = engine == "omnivoice";
    let mut out = String::with_capacity(s.len());
    let chars: Vec<char> = s.chars().collect();
    let mut i = 0;
    while i < chars.len() {
        let ch = chars[i];
        if matches!(ch, '`' | '*' | '#' | '~') || is_emoji_or_pictograph(ch) {
            i += 1;
            continue;
        }
        if ch == '[' {
            if let Some(end) = chars[i..].iter().position(|c| *c == ']') {
                if end <= 24 {
                    let inner: String = chars[i + 1..i + end]
                        .iter()
                        .collect::<String>()
                        .trim()
                        .to_ascii_lowercase();
                    if allow_chatterbox_cues && VALID_CHATTERBOX_CUES.contains(&inner.as_str()) {
                        for c in &chars[i..=i + end] {
                            out.push(*c);
                        }
                    } else if allow_omnivoice_cues {
                        match inner.as_str() {
                            "laugh" | "chuckle" | "laughter" => out.push_str("[laughter]"),
                            "sigh" => out.push_str("[sigh]"),
                            _ => {}
                        }
                    }
                    i += end + 1;
                    continue;
                }
            }
        }
        out.push(ch);
        i += 1;
    }
    out.split_whitespace().collect::<Vec<_>>().join(" ").trim().to_string()
}

fn discover_ffmpeg() -> String {
    for p in ["/opt/homebrew/bin/ffmpeg", "/usr/local/bin/ffmpeg", "/usr/bin/ffmpeg"] {
        if Path::new(p).exists() {
            return p.to_string();
        }
    }
    "ffmpeg".to_string()
}

fn convert_wav_to_ogg_opus(wav: &[u8]) -> Result<Vec<u8>> {
    let mut child = Command::new(discover_ffmpeg())
        .args([
            "-hide_banner",
            "-loglevel",
            "error",
            "-i",
            "pipe:0",
            "-c:a",
            "libopus",
            "-b:a",
            "32k",
            "-vbr",
            "on",
            "-application",
            "voip",
            "-f",
            "ogg",
            "pipe:1",
        ])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin.write_all(wav)?;
    }
    let out = child.wait_with_output()?;
    if !out.status.success() || out.stdout.is_empty() {
        bail!("ffmpeg opus encoding failed");
    }
    Ok(out.stdout)
}

fn convert_to_wav_16k(input: &[u8]) -> Result<Vec<u8>> {
    let mut child = Command::new(discover_ffmpeg())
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
        home.join(".freewill/models/ggml-large-v3-turbo-q5_0.bin"),
        home.join(".freewill/models/ggml-small.bin"),
        home.join(".freewill/models/ggml-base.en.bin"),
        home.join(".cache/openwhispr/whisper-models/ggml-large-v3-turbo-q5_0.bin"),
        home.join(".cache/openwhispr/whisper-models/ggml-small.bin"),
        home.join(".cache/openwhispr/whisper-models/ggml-base.en.bin"),
        PathBuf::from("/opt/homebrew/share/whisper-cpp/ggml-base.en.bin"),
    ];
    candidates.into_iter().find(|p| p.exists())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn clean_for_speech_strips_emojis_and_meta_tags_while_keeping_valid_chatterbox_cues() {
        let raw = "[spoken] Done! 😂🔥 [chuckle] Your **Telegram** inbox is clear ✨🚀.";
        let turbo = clean_for_speech(raw, "chatterbox_turbo");
        assert_eq!(turbo, "Done! [chuckle] Your Telegram inbox is clear .");
        let kokoro = clean_for_speech(raw, "kokoro_onnx");
        assert_eq!(kokoro, "Done! Your Telegram inbox is clear .");
        assert_eq!(strip_meta_stage_tags("[spoken] Hello there"), "Hello there");
        assert_eq!(strip_meta_stage_tags("[spoken]"), "");
    }
}
