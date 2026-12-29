use anyhow::{Context, Result};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(default)]
pub struct Config {
    pub onboarded: bool,
    pub user_name: String,
    pub monitor_name: String,
    pub default_language: String,
    pub wake_phrase: String,
    pub system_prompt: Option<String>,
    pub aiplug_url: String,
    pub aiplug_entry: Option<String>,
    pub auto_start_aiplug: bool,
    pub model: Option<String>,
    pub bind_addr: String,
    pub planner_dir: Option<String>,
    pub max_context_tokens: usize,
    pub rebirth_threshold_pct: usize,
    pub schedule_interval_secs: u64,
    pub keep_awake: bool,
    pub chat_thinking: bool,
    pub auto_speak_macos: bool,
    pub voice_id: String,
    pub tts_speed: f32,
    pub whisper_port: u16,
    pub whisper_server_bin: Option<String>,
    pub whisper_model_path: Option<String>,
    pub telegram: TelegramConfig,
    pub mcp_servers: Vec<McpServerConfig>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct TelegramConfig {
    pub bot_token: Option<String>,
    pub allowed_chat_id: Option<i64>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct McpServerConfig {
    pub name: String,
    pub command: String,
    #[serde(default)]
    pub args: Vec<String>,
    #[serde(default)]
    pub env: HashMap<String, String>,
}

impl Default for Config {
    fn default() -> Self {
        let default_aiplug = dirs::home_dir()
            .map(|h| h.join("Workspace/GitHub/nokalabs/aiplug/dist/cli/index.js"))
            .filter(|p| p.exists())
            .map(|p| p.to_string_lossy().to_string());

        Self {
            onboarded: false,
            user_name: "Ghazi".to_string(),
            monitor_name: "Will".to_string(),
            default_language: "hinglish".to_string(),
            wake_phrase: "hey will".to_string(),
            system_prompt: None,
            aiplug_url: "http://127.0.0.1:3711".to_string(),
            aiplug_entry: default_aiplug,
            auto_start_aiplug: true,
            model: None,
            bind_addr: "127.0.0.1:3777".to_string(),
            planner_dir: None,
            max_context_tokens: 32_000,
            rebirth_threshold_pct: 80,
            schedule_interval_secs: 30,
            keep_awake: false,
            chat_thinking: false,
            auto_speak_macos: false,
            voice_id: String::new(),
            tts_speed: 1.0,
            whisper_port: 3712,
            whisper_server_bin: None,
            whisper_model_path: None,
            telegram: TelegramConfig::default(),
            mcp_servers: Vec::new(),
        }
    }
}

impl Config {
    /// Returns the user's chosen Monitor name, falling back to "Will" only if unset.
    pub fn effective_monitor_name(&self) -> &str {
        let trimmed = self.monitor_name.trim();
        if trimmed.is_empty() {
            "Will"
        } else {
            trimmed
        }
    }

    pub fn initial_greeting(&self) -> String {
        let user = self.user_name.trim();
        let mon = self.effective_monitor_name();
        match self.default_language.as_str() {
            "hi" => {
                if user.is_empty() {
                    format!("नमस्ते, मैं {mon} हूँ। आज किस चीज़ पर काम करना है?")
                } else {
                    format!("नमस्ते {user}, मैं {mon} हूँ। आज क्या प्लान है?")
                }
            }
            "en" => {
                if user.is_empty() {
                    format!("Hey, I'm {mon}. What are we working on today?")
                } else {
                    format!("Hey {user}, I'm {mon}. What are we working on today?")
                }
            }
            _ => {
                if user.is_empty() {
                    format!("Hey, I'm {mon}. What are we working on today?")
                } else {
                    format!("Hey {user}, {mon} here. What are we working on today?")
                }
            }
        }
    }
}

pub fn home_dir() -> Result<PathBuf> {
    let base = dirs::home_dir().context("Could not resolve user home directory")?;
    Ok(base.join(".freewill"))
}

pub fn ensure_layout() -> Result<PathBuf> {
    let root = home_dir()?;
    fs::create_dir_all(&root)?;
    fs::create_dir_all(root.join("memory"))?;
    fs::create_dir_all(root.join("agents"))?;
    fs::create_dir_all(root.join("models"))?;
    fs::create_dir_all(root.join("logs"))?;

    let cfg_path = root.join("config.toml");
    if !cfg_path.exists() {
        let toml_str = toml::to_string_pretty(&Config::default())?;
        fs::write(&cfg_path, toml_str)?;
    }

    // Migrate legacy founder.md -> profile.md if present
    let profile_path = root.join("profile.md");
    let legacy_founder = root.join("founder.md");
    if !profile_path.exists() {
        if legacy_founder.exists() {
            let _ = fs::rename(&legacy_founder, &profile_path);
        } else {
            fs::write(
                &profile_path,
                "# About You\n\nAdd personal context, preferences, and active priorities here.\n",
            )?;
        }
    }

    let mem_path = root.join("memory.md");
    if !mem_path.exists() {
        fs::write(
            &mem_path,
            "# Working Memory\n\nKey decisions, active tasks, and session notes live here.\n",
        )?;
    }

    let sched_path = root.join("schedules.json");
    let legacy_pulse = root.join("pulse.json");
    if !sched_path.exists() {
        if legacy_pulse.exists() {
            let _ = fs::rename(&legacy_pulse, &sched_path);
        } else {
            fs::write(&sched_path, "{\n  \"jobs\": []\n}\n")?;
        }
    }

    Ok(root)
}

pub fn load_config() -> Result<Config> {
    let root = ensure_layout()?;
    let cfg_path = root.join("config.toml");
    let raw = fs::read_to_string(&cfg_path)?;
    let mut cfg: Config = toml::from_str(&raw)?;
    if cfg.aiplug_entry.is_none() {
        cfg.aiplug_entry = Config::default().aiplug_entry;
    }
    if cfg.planner_dir.is_none() {
        cfg.planner_dir = Config::default().planner_dir;
    }
    Ok(cfg)
}

pub fn save_config(cfg: &Config) -> Result<()> {
    let root = ensure_layout()?;
    let toml_str = toml::to_string_pretty(cfg)?;
    fs::write(root.join("config.toml"), toml_str)?;
    Ok(())
}

pub fn import_markdown_dir(src_dir: &Path, namespace: &str) -> Result<usize> {
    let root = ensure_layout()?;
    let dest = root.join("memory").join(namespace);
    fs::create_dir_all(&dest)?;
    let mut count = 0;
    for entry in fs::read_dir(src_dir).with_context(|| format!("Reading {}", src_dir.display()))? {
        let entry = entry?;
        let path = entry.path();
        if path.extension().and_then(|s| s.to_str()) == Some("md") {
            if let Some(name) = path.file_name() {
                fs::copy(&path, dest.join(name))?;
                count += 1;
            }
        }
    }
    Ok(count)
}

pub fn load_memory_bundle() -> Result<String> {
    let root = ensure_layout()?;
    let mut out = String::new();

    if let Ok(profile) = fs::read_to_string(root.join("profile.md")) {
        out.push_str("## User Profile\n");
        out.push_str(profile.trim());
        out.push_str("\n\n");
    }
    if let Ok(mem) = fs::read_to_string(root.join("memory.md")) {
        out.push_str("## Working Memory\n");
        out.push_str(mem.trim());
        out.push_str("\n\n");
    }

    let vault = root.join("memory");
    collect_markdown_notes(&vault, &vault, &mut out)?;
    Ok(out)
}

fn collect_markdown_notes(base: &Path, dir: &Path, out: &mut String) -> Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    let mut entries: Vec<_> = fs::read_dir(dir)?.filter_map(|e| e.ok()).collect();
    entries.sort_by_key(|e| e.path());
    for entry in entries {
        let path = entry.path();
        if path.is_dir() {
            collect_markdown_notes(base, &path, out)?;
        } else if path.extension().and_then(|s| s.to_str()) == Some("md") {
            let rel = path.strip_prefix(base).unwrap_or(&path);
            if let Ok(text) = fs::read_to_string(&path) {
                out.push_str(&format!("## Note: {}\n{}\n\n", rel.display(), text.trim()));
            }
        }
    }
    Ok(())
}
