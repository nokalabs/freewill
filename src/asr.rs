use crate::config::{home_dir, Config};
use anyhow::{bail, Context, Result};
use flate2::read::GzDecoder;
use serde::Serialize;
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use tokio::sync::RwLock;

const SILERO_VAD_URL: &str =
    "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/silero_vad.onnx.gz";
const TINYLID_URL: &str =
    "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/tinylid.bin.gz";

#[derive(Debug, Clone, Serialize)]
pub struct SpeechPack {
    pub id: &'static str,
    pub label: &'static str,
    pub languages_label: &'static str,
    pub primary_lang: &'static str,
    pub codes: &'static [&'static str],
    pub url: &'static str,
    pub size_label: &'static str,
    pub expected_mb: u64,
    pub recommended: bool,
}

pub const SPEECH_PACKS: &[SpeechPack] = &[
    SpeechPack {
        id: "en_ru_uk",
        label: "English",
        languages_label: "English, Russian, Ukrainian",
        primary_lang: "en",
        codes: &["en", "ru", "uk"],
        url: "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/en-ru-uk.tzf.gz",
        size_label: "~32 MB",
        expected_mb: 32,
        recommended: true,
    },
    SpeechPack {
        id: "hi_mr_ur",
        label: "Hindi",
        languages_label: "Hindi, Marathi, Urdu",
        primary_lang: "hi",
        codes: &["hi", "mr", "ur"],
        url: "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/hi-mr-ur.tzf.gz",
        size_label: "~30 MB",
        expected_mb: 30,
        recommended: false,
    },
    SpeechPack {
        id: "es_it_pt",
        label: "Spanish, Italian & Portuguese",
        languages_label: "Spanish, Italian, Portuguese",
        primary_lang: "es",
        codes: &["es", "it", "pt"],
        url: "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/en-es-it-pt.tzf.gz",
        size_label: "~31 MB",
        expected_mb: 31,
        recommended: false,
    },
    SpeechPack {
        id: "fr_de",
        label: "French & German",
        languages_label: "French, German",
        primary_lang: "fr",
        codes: &["fr", "de"],
        url: "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/fr-de.tzf.gz",
        size_label: "~31 MB",
        expected_mb: 31,
        recommended: false,
    },
    SpeechPack {
        id: "bn",
        label: "Bengali",
        languages_label: "Bengali",
        primary_lang: "bn",
        codes: &["bn"],
        url: "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/bn.tzf.gz",
        size_label: "~34 MB",
        expected_mb: 34,
        recommended: false,
    },
    SpeechPack {
        id: "ta_te_kn_ml",
        label: "South Indian",
        languages_label: "Tamil, Telugu, Kannada, Malayalam",
        primary_lang: "ta",
        codes: &["ta", "te", "kn", "ml"],
        url: "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/ta-te-kn-ml.tzf.gz",
        size_label: "~37 MB",
        expected_mb: 37,
        recommended: false,
    },
    SpeechPack {
        id: "gu_pa_or_as",
        label: "Gujarati, Punjabi & More",
        languages_label: "Gujarati, Punjabi, Sinhala, Odia, Assamese",
        primary_lang: "gu",
        codes: &["gu", "pa", "si", "or", "as"],
        url: "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/gu-bn-pa-si-or-as.tzf.gz",
        size_label: "~37 MB",
        expected_mb: 37,
        recommended: false,
    },
    SpeechPack {
        id: "zh",
        label: "Chinese",
        languages_label: "Mandarin (Simplified & Traditional)",
        primary_lang: "zh-Hans",
        codes: &["zh-Hans", "zh-Hant"],
        url: "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/zh.tzf.gz",
        size_label: "~36 MB",
        expected_mb: 36,
        recommended: false,
    },
    SpeechPack {
        id: "ja",
        label: "Japanese",
        languages_label: "Japanese",
        primary_lang: "ja",
        codes: &["ja"],
        url: "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/ja.tzf.gz",
        size_label: "~37 MB",
        expected_mb: 37,
        recommended: false,
    },
    SpeechPack {
        id: "ko",
        label: "Korean",
        languages_label: "Korean",
        primary_lang: "ko",
        codes: &["ko"],
        url: "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/ko.tzf.gz",
        size_label: "~36 MB",
        expected_mb: 36,
        recommended: false,
    },
    SpeechPack {
        id: "ar",
        label: "Arabic",
        languages_label: "Arabic",
        primary_lang: "ar",
        codes: &["ar"],
        url: "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/ar.tzf.gz",
        size_label: "~30 MB",
        expected_mb: 30,
        recommended: false,
    },
    SpeechPack {
        id: "nl_sv_no_da",
        label: "Nordic & Dutch",
        languages_label: "Dutch, Swedish, Norwegian, Danish, Icelandic",
        primary_lang: "nl",
        codes: &["nl", "sv", "no-Bokmål", "da", "is", "af"],
        url: "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/nl-sv-no-da-is-af.tzf.gz",
        size_label: "~37 MB",
        expected_mb: 37,
        recommended: false,
    },
    SpeechPack {
        id: "pl_cs_sk",
        label: "Polish, Czech & Slovak",
        languages_label: "Polish, Czech, Slovak",
        primary_lang: "pl",
        codes: &["pl", "cs", "sk"],
        url: "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/pl-cs-sk.tzf.gz",
        size_label: "~30 MB",
        expected_mb: 30,
        recommended: false,
    },
    SpeechPack {
        id: "tr_az",
        label: "Turkish & Azerbaijani",
        languages_label: "Turkish, Azerbaijani",
        primary_lang: "tr",
        codes: &["tr", "az"],
        url: "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/tr-az.tzf.gz",
        size_label: "~30 MB",
        expected_mb: 30,
        recommended: false,
    },
    SpeechPack {
        id: "id_ms",
        label: "Indonesian & Malay",
        languages_label: "Indonesian, Malay",
        primary_lang: "id",
        codes: &["id", "ms"],
        url: "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/id-ms.tzf.gz",
        size_label: "~30 MB",
        expected_mb: 30,
        recommended: false,
    },
    SpeechPack {
        id: "vi",
        label: "Vietnamese",
        languages_label: "Vietnamese",
        primary_lang: "vi",
        codes: &["vi"],
        url: "https://huggingface.co/TelegramMessenger/TinyASR/resolve/main/models/vi.tzf.gz",
        size_label: "~35 MB",
        expected_mb: 35,
        recommended: false,
    },
];

pub fn pack_by_id(id: &str) -> Option<&'static SpeechPack> {
    SPEECH_PACKS.iter().find(|p| p.id == id.trim())
}

pub fn tinyasr_dir() -> Result<PathBuf> {
    Ok(home_dir()?.join("models").join("tinyasr"))
}

pub fn vad_path() -> Result<PathBuf> {
    Ok(tinyasr_dir()?.join("silero_vad.onnx"))
}

pub fn lid_path() -> Result<PathBuf> {
    Ok(tinyasr_dir()?.join("tinylid.bin"))
}

pub fn pack_file_path(pack_id: &str) -> Result<PathBuf> {
    Ok(tinyasr_dir()?.join(format!("{pack_id}.tzf")))
}

pub fn is_vad_installed() -> bool {
    vad_path()
        .ok()
        .and_then(|p| fs::metadata(p).ok())
        .map(|m| m.len() > 500_000)
        .unwrap_or(false)
}

pub fn is_lid_installed() -> bool {
    lid_path()
        .ok()
        .and_then(|p| fs::metadata(p).ok())
        .map(|m| m.len() > 1_000_000)
        .unwrap_or(false)
}

pub fn is_pack_installed(pack_id: &str) -> bool {
    if pack_by_id(pack_id).is_none() {
        return false;
    }
    is_vad_installed()
        && pack_file_path(pack_id)
            .ok()
            .and_then(|p| fs::metadata(p).ok())
            .map(|m| m.len() > 5_000_000)
            .unwrap_or(false)
}

pub fn installed_pack_ids() -> Vec<String> {
    SPEECH_PACKS
        .iter()
        .filter(|p| is_pack_installed(p.id))
        .map(|p| p.id.to_string())
        .collect()
}

#[derive(Debug, Clone, Serialize)]
pub struct AsrDownloadStatus {
    pub state: String, // "idle" | "downloading" | "ready" | "error"
    pub percent: u8,
    pub detail: String,
    pub target_pack: String,
}

impl Default for AsrDownloadStatus {
    fn default() -> Self {
        Self {
            state: "idle".to_string(),
            percent: 0,
            detail: String::new(),
            target_pack: String::new(),
        }
    }
}

#[derive(Clone)]
pub struct TinyAsrEngine {
    http: reqwest::Client,
    models_cache: Arc<std::sync::Mutex<HashMap<String, Arc<tinyasr::Models>>>>,
    lid_cache: Arc<std::sync::Mutex<Option<Arc<tinyasr::lid::Model>>>>,
    download_status: Arc<RwLock<AsrDownloadStatus>>,
    enabled_packs: Arc<RwLock<Vec<String>>>,
    auto_detect: Arc<RwLock<bool>>,
}

impl TinyAsrEngine {
    pub fn from_config(cfg: &Config) -> Self {
        let packs = if cfg.speech_packs.is_empty() {
            vec!["en_ru_uk".to_string()]
        } else {
            cfg.speech_packs.clone()
        };
        Self {
            http: reqwest::Client::new(),
            models_cache: Arc::new(std::sync::Mutex::new(HashMap::new())),
            lid_cache: Arc::new(std::sync::Mutex::new(None)),
            download_status: Arc::new(RwLock::new(AsrDownloadStatus::default())),
            enabled_packs: Arc::new(RwLock::new(packs)),
            auto_detect: Arc::new(RwLock::new(cfg.speech_auto_detect)),
        }
    }

    pub async fn update_preferences(&self, packs: Vec<String>, auto_detect: bool) {
        let multi = auto_detect || packs.len() > 1;
        {
            let mut g = self.enabled_packs.write().await;
            *g = packs;
        }
        {
            let mut g = self.auto_detect.write().await;
            *g = auto_detect;
        }
        if multi && !is_lid_installed() {
            self.ensure_lid_background();
        }
    }

    pub async fn current_preferences(&self) -> (Vec<String>, bool) {
        (
            self.enabled_packs.read().await.clone(),
            *self.auto_detect.read().await,
        )
    }

    pub async fn download_progress(&self) -> AsrDownloadStatus {
        self.download_status.read().await.clone()
    }

    pub fn has_any_installed(&self) -> bool {
        !installed_pack_ids().is_empty()
    }

    pub fn status_label(&self) -> Option<String> {
        let installed = installed_pack_ids();
        if installed.is_empty() {
            return None;
        }
        let labels: Vec<&str> = installed
            .iter()
            .filter_map(|id| pack_by_id(id).map(|p| p.label))
            .collect();
        Some(format!("TinyASR ({})", labels.join(", ")))
    }

    pub fn ensure_lid_background(&self) {
        if is_lid_installed() {
            return;
        }
        let http = self.http.clone();
        tokio::spawn(async move {
            if let Ok(dest) = lid_path() {
                let _ = download_and_gunzip(&http, TINYLID_URL, &dest, None).await;
            }
        });
    }

    /// Ensures the default English pack (`en_ru_uk`) + Silero VAD (~34 MB total) are downloaded
    /// when no speech pack exists yet (e.g. during first voice setup).
    pub async fn ensure_default_english_pack(&self) -> Result<()> {
        if self.has_any_installed() {
            return Ok(());
        }
        let vad = vad_path()?;
        if !is_vad_installed() {
            download_and_gunzip(&self.http, SILERO_VAD_URL, &vad, None).await?;
        }
        if let Some(pack) = pack_by_id("en_ru_uk") {
            let dest = pack_file_path(pack.id)?;
            download_and_gunzip(&self.http, pack.url, &dest, None).await?;
        }
        Ok(())
    }

    /// Downloads a speech pack (plus Silero VAD if missing, plus `tinylid` if multi-pack/auto-detect),
    /// reporting live progress via `download_status`. Optionally enables the pack on completion.
    pub fn start_pack_download(
        &self,
        pack_id: String,
        cfg_lock: Arc<RwLock<Config>>,
        enable_on_complete: bool,
    ) {
        let http = self.http.clone();
        let status_lock = Arc::clone(&self.download_status);
        let enabled_lock = Arc::clone(&self.enabled_packs);
        let auto_lock = Arc::clone(&self.auto_detect);

        tokio::spawn(async move {
            let Some(pack) = pack_by_id(&pack_id) else {
                let mut st = status_lock.write().await;
                st.state = "error".to_string();
                st.target_pack = pack_id;
                st.detail = "Unknown speech language pack.".to_string();
                return;
            };

            {
                let mut st = status_lock.write().await;
                if st.state == "downloading" && st.target_pack == pack.id {
                    return;
                }
                st.state = "downloading".to_string();
                st.percent = 4;
                st.target_pack = pack.id.to_string();
                st.detail = format!("Preparing {} ({})…", pack.label, pack.size_label);
            }

            // 1. Ensure Silero VAD (~1.8 MB) is downloaded first.
            if !is_vad_installed() {
                if let Ok(vad_dest) = vad_path() {
                    {
                        let mut st = status_lock.write().await;
                        st.percent = 6;
                        st.detail = "Downloading Silero voice detector (1.8 MB)…".to_string();
                    }
                    if let Err(e) = download_and_gunzip(&http, SILERO_VAD_URL, &vad_dest, None).await
                    {
                        let mut st = status_lock.write().await;
                        st.state = "error".to_string();
                        st.detail = format!("Silero VAD download failed: {e}");
                        return;
                    }
                }
            }

            // 2. Download & unpack the `.tzf.gz` pack with live progress.
            let dest = match pack_file_path(pack.id) {
                Ok(p) => p,
                Err(e) => {
                    let mut st = status_lock.write().await;
                    st.state = "error".to_string();
                    st.detail = format!("Could not resolve model path: {e}");
                    return;
                }
            };

            if !is_pack_installed(pack.id) {
                let dl_res = download_and_gunzip(
                    &http,
                    pack.url,
                    &dest,
                    Some((Arc::clone(&status_lock), pack.label.to_string(), pack.expected_mb)),
                )
                .await;

                if let Err(e) = dl_res {
                    let mut st = status_lock.write().await;
                    st.state = "error".to_string();
                    st.detail = format!("Download failed: {e}");
                    return;
                }
            }

            // 3. If user now has >1 pack downloaded or auto-detect enabled, grab tinylid (~3.7 MB).
            let want_lid = *auto_lock.read().await || installed_pack_ids().len() > 1;
            if want_lid && !is_lid_installed() {
                if let Ok(lid_dest) = lid_path() {
                    {
                        let mut st = status_lock.write().await;
                        st.percent = 95;
                        st.detail = "Downloading language auto-detector (3.7 MB)…".to_string();
                    }
                    let _ = download_and_gunzip(&http, TINYLID_URL, &lid_dest, None).await;
                }
            }

            if is_pack_installed(pack.id) {
                if enable_on_complete {
                    let mut disk_cfg = crate::config::load_config().unwrap_or_default();
                    if !disk_cfg.speech_packs.iter().any(|x| x == pack.id) {
                        disk_cfg.speech_packs.push(pack.id.to_string());
                    }
                    let updated_packs = disk_cfg.speech_packs.clone();
                    let _ = crate::config::save_config(&disk_cfg);
                    *cfg_lock.write().await = disk_cfg;
                    *enabled_lock.write().await = updated_packs;
                }
                let mut st = status_lock.write().await;
                st.state = "ready".to_string();
                st.percent = 100;
                st.detail = format!("{} pack ready.", pack.label);
            } else {
                let mut st = status_lock.write().await;
                st.state = "error".to_string();
                st.detail = format!("Could not verify {} pack after download.", pack.label);
            }
        });
    }

    pub async fn delete_pack(&self, pack_id: &str) -> Result<()> {
        let target = pack_id.trim();
        if pack_by_id(target).is_none() {
            bail!("Unknown speech language pack: {target}");
        }
        let enabled = self.enabled_packs.read().await.clone();
        if enabled.iter().any(|id| id == target) {
            bail!("Disable this language pack before deleting it.");
        }
        if let Ok(mut cache) = self.models_cache.lock() {
            cache.remove(target);
        }
        let p = pack_file_path(target)?;
        if p.exists() {
            fs::remove_file(&p).with_context(|| format!("Failed deleting {}", p.display()))?;
        }
        Ok(())
    }

    /// Transcribes mono 16 kHz PCM16 WAV bytes using embedded TinyASR + Silero VAD (+ tinylid if
    /// auto-detect or multiple packs are enabled). Returns `Ok(None)` if no TinyASR pack is installed
    /// yet so the caller can fall back to Whisper/aiplug cleanly.
    pub async fn transcribe_wav_16k(
        &self,
        wav_bytes: &[u8],
        monitor_name: &str,
        user_name: &str,
    ) -> Result<Option<String>> {
        let (enabled_packs, auto_detect) = self.current_preferences().await;
        let installed = installed_pack_ids();
        if installed.is_empty() || !is_vad_installed() {
            return Ok(None);
        }

        let candidate_packs: Vec<String> = if auto_detect {
            installed.clone()
        } else {
            let mut active: Vec<String> = enabled_packs
                .into_iter()
                .filter(|id| installed.iter().any(|x| x == id))
                .collect();
            if active.is_empty() {
                active.push(installed[0].clone());
            }
            active
        };

        let pcm = wav_16k_to_f32(wav_bytes);
        if pcm.len() < 800 {
            return Ok(Some(String::new()));
        }

        let models_cache = Arc::clone(&self.models_cache);
        let lid_cache = Arc::clone(&self.lid_cache);
        let _ = (monitor_name, user_name);

        let text = tokio::task::spawn_blocking(move || -> Result<String> {
            // Decide pack & language code.
            let (chosen_pack_id, chosen_lang) = if candidate_packs.len() == 1 && !auto_detect {
                let pid = candidate_packs[0].clone();
                let lang = pack_by_id(&pid)
                    .map(|p| p.primary_lang)
                    .unwrap_or("en")
                    .to_string();
                (pid, lang)
            } else {
                // Multi-pack or auto-detect: use tinylid across all languages in candidate_packs.
                let mut code_to_pack: Vec<(&'static str, String)> = Vec::new();
                for pid in &candidate_packs {
                    if let Some(p) = pack_by_id(pid) {
                        for &c in p.codes {
                            code_to_pack.push((c, pid.clone()));
                        }
                    }
                }
                let candidate_codes: Vec<&str> = code_to_pack.iter().map(|(c, _)| *c).collect();
                let detected = load_or_get_lid(&lid_cache).ok().and_then(|lid| {
                    let probs = lid.predict_parallel(&pcm, tinyasr::lid::Mode::Fast);
                    let restricted = lid.restrict(&probs, &candidate_codes);
                    lid.top(&restricted, 3)
                        .into_iter()
                        .find(|(code, p)| *code != "other" && *p > 0.05)
                        .map(|(code, p)| (code.to_string(), p))
                });
                if let Some((lang_code, _prob)) = detected {
                    let norm = lang_code.replace('_', "-").to_ascii_lowercase();
                    let matched_pack = code_to_pack
                        .iter()
                        .find(|(c, _)| {
                            let cn = c.replace('_', "-").to_ascii_lowercase();
                            cn == norm || cn.split('-').next() == norm.split('-').next()
                        })
                        .map(|(_, pid)| pid.clone())
                        .unwrap_or_else(|| candidate_packs[0].clone());
                    (matched_pack, lang_code)
                } else {
                    let pid = candidate_packs[0].clone();
                    let lang = pack_by_id(&pid)
                        .map(|p| p.primary_lang)
                        .unwrap_or("en")
                        .to_string();
                    (pid, lang)
                }
            };

            let models = load_or_get_models(&models_cache, &chosen_pack_id)?;
            // Pad 320 ms trailing silence so the final word flushes reliably even on tight mic cutoffs.
            let mut padded = Vec::with_capacity(pcm.len() + 5120);
            padded.extend_from_slice(&pcm);
            padded.resize(pcm.len() + 5120, 0.0);

            let tr = tinyasr::Transcription::new(
                &models,
                &padded,
                &[chosen_lang.as_str()],
                tinyasr::DEFAULT_BEAM,
            );

            let mut out = String::new();
            for chunk_words in tr {
                for w in chunk_words {
                    if w.text.is_empty() {
                        continue;
                    }
                    if !out.is_empty() && !w.join {
                        out.push(' ');
                    }
                    out.push_str(&w.text);
                }
            }
            Ok(out.trim().to_string())
        })
        .await
        .context("TinyASR task failed")??;

        Ok(Some(text))
    }
}

fn load_or_get_models(
    cache: &Arc<std::sync::Mutex<HashMap<String, Arc<tinyasr::Models>>>>,
    pack_id: &str,
) -> Result<Arc<tinyasr::Models>> {
    if let Ok(guard) = cache.lock() {
        if let Some(m) = guard.get(pack_id) {
            return Ok(Arc::clone(m));
        }
    }
    let asr_file = pack_file_path(pack_id)?;
    let vad_file = vad_path()?;
    let asr_bytes = fs::read(&asr_file)
        .with_context(|| format!("Failed reading {}", asr_file.display()))?;
    let vad_bytes = fs::read(&vad_file)
        .with_context(|| format!("Failed reading {}", vad_file.display()))?;
    let mut models = tinyasr::Models::load(tinyasr::Files {
        asr: &asr_bytes,
        vad: &vad_bytes,
    })
    .map_err(|e| anyhow::anyhow!("Failed loading TinyASR pack {pack_id}: {e}"))?;
    let threads = std::thread::available_parallelism()
        .map(|n| n.get().clamp(2, 4))
        .unwrap_or(4);
    models.set_threads(threads);
    let arc = Arc::new(models);
    if let Ok(mut guard) = cache.lock() {
        guard.insert(pack_id.to_string(), Arc::clone(&arc));
    }
    Ok(arc)
}

fn load_or_get_lid(
    cache: &Arc<std::sync::Mutex<Option<Arc<tinyasr::lid::Model>>>>,
) -> Result<Arc<tinyasr::lid::Model>> {
    if let Ok(guard) = cache.lock() {
        if let Some(m) = guard.as_ref() {
            return Ok(Arc::clone(m));
        }
    }
    let lid_file = lid_path()?;
    if !lid_file.exists() {
        bail!("tinylid.bin not installed");
    }
    let lid_bytes = fs::read(&lid_file)
        .with_context(|| format!("Failed reading {}", lid_file.display()))?;
    let mut model = tinyasr::lid::Model::from_bytes(&lid_bytes)
        .map_err(|e| anyhow::anyhow!("Failed loading tinylid: {e}"))?;
    if let Ok(vad_file) = vad_path() {
        if let Ok(vad_bytes) = fs::read(vad_file) {
            let _ = model.set_vad(&vad_bytes);
        }
    }
    model.set_threads(2);
    let arc = Arc::new(model);
    if let Ok(mut guard) = cache.lock() {
        *guard = Some(Arc::clone(&arc));
    }
    Ok(arc)
}

async fn download_and_gunzip(
    http: &reqwest::Client,
    url: &str,
    dest: &Path,
    progress: Option<(Arc<RwLock<AsrDownloadStatus>>, String, u64)>,
) -> Result<()> {
    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent)?;
    }
    let gz_tmp = dest.with_extension("gz.tmp");
    let raw_tmp = dest.with_extension("raw.tmp");

    let mut resp = http
        .get(url)
        .send()
        .await
        .with_context(|| format!("GET {url}"))?
        .error_for_status()
        .with_context(|| format!("HTTP error downloading {url}"))?;

    let total = resp.content_length().unwrap_or_else(|| {
        progress
            .as_ref()
            .map(|(_, _, mb)| (*mb).max(1) * 1024 * 1024)
            .unwrap_or(0)
    });

    let mut file = File::create(&gz_tmp)?;
    let mut downloaded: u64 = 0;
    let mut last_pct: u8 = 0;

    while let Some(chunk) = resp.chunk().await? {
        file.write_all(&chunk)?;
        downloaded += chunk.len() as u64;
        if let Some((ref status_lock, ref label, expected_mb)) = progress {
            if total > 0 {
                let pct = (((downloaded as f64 / total as f64) * 82.0) as u8).clamp(8, 90);
                if pct != last_pct {
                    last_pct = pct;
                    let mb = downloaded / (1024 * 1024);
                    let mut st = status_lock.write().await;
                    st.percent = pct;
                    st.detail = if mb > 0 {
                        format!("Downloading {label} — {mb} / {expected_mb} MB ({pct}%)")
                    } else {
                        format!("Downloading {label}…")
                    };
                }
            }
        }
    }
    file.flush()?;
    drop(file);

    if let Some((ref status_lock, ref label, _)) = progress {
        let mut st = status_lock.write().await;
        st.percent = 92;
        st.detail = format!("Unpacking {label}…");
    }

    let gz_clone = gz_tmp.clone();
    let raw_clone = raw_tmp.clone();
    let dest_clone = dest.to_path_buf();
    tokio::task::spawn_blocking(move || -> Result<()> {
        let src = File::open(&gz_clone)?;
        let mut decoder = GzDecoder::new(src);
        let mut out = File::create(&raw_clone)?;
        io::copy(&mut decoder, &mut out)?;
        out.flush()?;
        drop(out);
        let _ = fs::remove_file(&gz_clone);
        fs::rename(&raw_clone, &dest_clone)?;
        Ok(())
    })
    .await
    .context("Gunzip task failed")??;

    Ok(())
}

/// Converts a 16 kHz mono PCM16 WAV buffer to normalized f32 samples in [-1.0, 1.0].
pub fn wav_16k_to_f32(wav: &[u8]) -> Vec<f32> {
    if wav.len() <= 44 || &wav[0..4] != b"RIFF" || &wav[8..12] != b"WAVE" {
        return Vec::new();
    }
    let mut data_off = 44usize;
    let mut data_len = wav.len().saturating_sub(44);
    if &wav[36..40] != b"data" {
        let mut pos = 12usize;
        while pos + 8 <= wav.len() {
            let sz =
                u32::from_le_bytes([wav[pos + 4], wav[pos + 5], wav[pos + 6], wav[pos + 7]])
                    as usize;
            if &wav[pos..pos + 4] == b"data" {
                data_off = pos + 8;
                data_len = sz.min(wav.len().saturating_sub(data_off));
                break;
            }
            pos = pos.saturating_add(8 + sz);
        }
    }
    if data_off >= wav.len() {
        return Vec::new();
    }
    let end = (data_off + data_len).min(wav.len());
    wav[data_off..end]
        .chunks_exact(2)
        .map(|c| i16::from_le_bytes([c[0], c[1]]) as f32 / 32768.0)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn speech_pack_catalog_has_unique_ids_and_english_recommended() {
        let mut ids = std::collections::HashSet::new();
        for p in SPEECH_PACKS {
            assert!(ids.insert(p.id), "duplicate pack id {}", p.id);
            assert!(!p.codes.is_empty());
            assert!(p.url.ends_with(".tzf.gz"));
        }
        let en = pack_by_id("en_ru_uk").expect("en pack");
        assert!(en.recommended);
        assert_eq!(en.primary_lang, "en");
        let hi = pack_by_id("hi_mr_ur").expect("hi pack");
        assert_eq!(hi.primary_lang, "hi");
    }
}
