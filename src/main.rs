mod agents;
mod aiplug;
mod asr;
mod channels;
mod config;
mod conversations;
mod engine;
mod gatekeeper;
mod hardware;
mod mcp;
mod memory;
mod mode_tools;
mod modes;
mod offline_models;
mod pulse;
mod remote;
mod safety;
mod telegram;
mod tools;
mod updater;
mod voice;

use agents::AgentRegistry;
use anyhow::Result;
use channels::{AppState, KeepAwakeHandle};
use chrono::Utc;
use clap::{Parser, Subcommand};
use engine::{AgentSession, GatePolicy};
use gatekeeper::ApprovalHub;
use hardware::SystemProfile;
use pulse::{PulseLogEntry, PulseTrigger};
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex, RwLock};
use voice::VoiceEngine;

#[derive(Parser)]
#[command(
    name = "freewill",
    version,
    about = "Minimal local-first personal AI assistant and voice daemon powered by aiplug"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Initialize ~/.freewill/ config and optionally import private markdown notes
    Init {
        #[arg(long)]
        import_planner: Option<PathBuf>,
    },
    /// Sync private Planner markdown files into ~/.freewill/memory/planner/
    SyncPlanner {
        path: Option<PathBuf>,
    },
    /// Show hardware capability profile, active aiplug model, voice engine, and schedules
    Status,
    /// Run a fast single-turn instruction from the terminal
    Ask {
        prompt: Vec<String>,
        #[arg(long)]
        trusted: bool,
        #[arg(long)]
        speak: bool,
    },
    /// Start an interactive multi-turn terminal session
    Chat {
        #[arg(long)]
        trusted: bool,
        #[arg(long)]
        speak: bool,
    },
    /// Run the local daemon (Web UI + Floating Wave HUD + Live Voice + Agents + MCP + Telegram)
    Serve {
        #[arg(long)]
        bind: Option<String>,
        #[arg(long)]
        trusted: bool,
    },
}

#[tokio::main]
async fn main() -> Result<()> {
    let cli = Cli::parse();

    match cli.command {
        Commands::Init { import_planner } => {
            let root = config::ensure_layout()?;
            println!("Initialized Freewill home at {}", root.display());
            if let Some(src) = import_planner {
                let n = config::import_markdown_dir(&src, "planner")?;
                if let Ok(mut cfg) = config::load_config() {
                    if let Ok(canon) = src.canonicalize() {
                        cfg.planner_dir = Some(canon.to_string_lossy().to_string());
                        let _ = config::save_config(&cfg);
                    }
                }
                println!(
                    "Imported {n} private markdown files into {}",
                    root.join("memory/planner").display()
                );
            }
        }
        Commands::SyncPlanner { path } => {
            let cfg = config::load_config()?;
            let dir = path
                .or_else(|| cfg.planner_dir.map(PathBuf::from))
                .unwrap_or_else(|| PathBuf::from("."));
            let n = config::import_markdown_dir(&dir, "planner")?;
            println!("Synced {n} markdown files from {}", dir.display());
        }
        Commands::Status => {
            let root = config::ensure_layout()?;
            let cfg = config::load_config()?;
            let sys = SystemProfile::detect();
            let client = aiplug::AiplugClient::from_config(&cfg);
            let voice = VoiceEngine::from_config(&cfg);
            let info = client.runtime_info().await;
            let transport = info
                .get("transport")
                .and_then(|v| v.as_str())
                .unwrap_or("offline");
            let model = info
                .get("model")
                .and_then(|v| v.as_str())
                .unwrap_or("default");
            let schedules = pulse::load_state()?;
            println!(
                "System:      {} ({} GB RAM, {} GB free disk, tier={})",
                sys.chip, sys.ram_gb, sys.free_disk_gb, sys.recommended_tier
            );
            println!("Onboarded:   {}", cfg.onboarded);
            println!("Home:        {}", root.display());
            println!("AIPlug:      {} -> {} / {}", cfg.aiplug_url, transport, model);
            println!("Voice STT:   {}", voice.local_model_label());
            println!("Voice TTS:   {}", voice.tts_label().await);
            println!("Web/Daemon:  http://{}", cfg.bind_addr);
            println!("MCP servers: {}", cfg.mcp_servers.len());
            println!("Schedules:   {}", schedules.jobs.len());
        }
        Commands::Ask {
            prompt,
            trusted,
            speak,
        } => {
            let cfg = config::load_config()?;
            let voice = VoiceEngine::from_config(&cfg);
            let agents = AgentRegistry::new();
            let mut session = AgentSession::new(cfg, voice, agents)?;
            let gate = if trusted {
                GatePolicy::TrustedAutopilot
            } else {
                GatePolicy::CliPrompt
            };
            let joined = prompt.join(" ");
            let reply = session.turn(&joined, &gate, speak).await?;
            println!("{reply}");
        }
        Commands::Chat { trusted, speak } => {
            let cfg = config::load_config()?;
            let voice = VoiceEngine::from_config(&cfg);
            let agents = AgentRegistry::new();
            let mut session = AgentSession::new(cfg, voice, agents)?;
            let gate = if trusted {
                GatePolicy::TrustedAutopilot
            } else {
                GatePolicy::CliPrompt
            };
            println!(
                "Freewill interactive mode ({} MCP tools loaded; `exit` to quit)",
                session.mcp_tool_count()
            );
            loop {
                print!("\n> ");
                io::stdout().flush()?;
                let mut line = String::new();
                if io::stdin().read_line(&mut line)? == 0 {
                    break;
                }
                let trimmed = line.trim();
                if trimmed.is_empty() {
                    continue;
                }
                if matches!(trimmed, "exit" | "quit") {
                    break;
                }
                match session.turn(trimmed, &gate, speak).await {
                    Ok(reply) => println!("\n{reply}"),
                    Err(e) => eprintln!("\n[error] {e}"),
                }
            }
        }
        Commands::Serve { bind, trusted } => {
            let cfg = config::load_config()?;
            let system = SystemProfile::detect();
            let addr = bind.unwrap_or_else(|| cfg.bind_addr.clone());
            let tick_secs = cfg.schedule_interval_secs;

            let voice = VoiceEngine::from_config(&cfg);
            {
                let v_warm = voice.clone();
                tokio::spawn(async move {
                    let _ = v_warm.ensure_whisper_server().await;
                    v_warm.prewarm();
                });
                // Auto-start & pre-warm local Ollama model so the very first message responds in ~150ms
                let warm_cfg = cfg.clone();
                tokio::spawn(async move {
                    if offline_models::discover_ollama_bin().is_some()
                        && offline_models::ensure_ollama_running().await
                    {
                        let client = aiplug::AiplugClient::from_config(&warm_cfg);
                        let info = client.runtime_info().await;
                        if info.get("transport").and_then(|v| v.as_str()) == Some("ollama") {
                            if let Some(m) = info.get("model").and_then(|v| v.as_str()) {
                                offline_models::prewarm_ollama_model(m).await;
                            }
                        }
                    }
                });
            }

            let agents = AgentRegistry::new();
            let approvals = ApprovalHub::new(trusted);
            let keep_awake = KeepAwakeHandle::new();
            keep_awake.set(cfg.keep_awake);

            let shared = Arc::new(Mutex::new(AgentSession::new(
                cfg.clone(),
                voice.clone(),
                agents.clone(),
            )?));
            let remote_shared = Arc::new(Mutex::new(AgentSession::new(
                cfg.clone(),
                voice.clone(),
                agents.clone(),
            )?));

            let cfg_lock = Arc::new(RwLock::new(cfg.clone()));

            let (alert_tx, mut alert_rx) = mpsc::channel::<PulseTrigger>(32);
            tokio::spawn(pulse::run_loop(tick_secs, Arc::new(alert_tx.clone())));

            let sched_cfg = Arc::clone(&cfg_lock);
            let sched_voice = voice.clone();
            let sched_agents = agents.clone();
            let sched_approvals = approvals.clone();
            tokio::spawn(async move {
                while let Some(trigger) = alert_rx.recv().await {
                    let cur_cfg = sched_cfg.read().await.clone();
                    let policy = if trigger.system {
                        GatePolicy::TrustedAutopilot
                    } else {
                        GatePolicy::AsyncQueue(sched_approvals.clone())
                    };
                    let (tools_used, summary) = engine::run_isolated_pulse_task(
                        cur_cfg,
                        sched_voice.clone(),
                        sched_agents.clone(),
                        policy,
                        &trigger.prompt,
                    )
                    .await;
                    let _ = pulse::append_log(&PulseLogEntry {
                        timestamp: Utc::now(),
                        job_id: trigger.job_id.clone(),
                        system: trigger.system,
                        task: trigger.task_label,
                        tools_used,
                        summary: summary.clone(),
                    });
                    println!("\n[Pulse:{}] {}", trigger.job_id, summary);
                }
            });

            // Always run the isolated Telegram loop — hot-connects automatically when Bot Token is saved.
            {
                let tg_cfg_lock = Arc::clone(&cfg_lock);
                let tg_agents = agents.clone();
                let tg_approvals = approvals.clone();
                let tg_voice = voice.clone();
                tokio::spawn(async move {
                    telegram::run_telegram_loop(tg_cfg_lock, tg_agents, tg_approvals, tg_voice).await;
                });
            }

            let local_port = addr
                .rsplit(':')
                .next()
                .and_then(|p| p.parse::<u16>().ok())
                .unwrap_or(3777);
            let remote = remote::RemoteManager::new(cfg.remote.clone(), local_port);
            let updater = updater::UpdateManager::new();

            let app = channels::build_router(AppState {
                cfg: cfg_lock,
                system,
                agent: shared,
                remote_agent: remote_shared,
                agents,
                approvals,
                voice,
                keep_awake,
                pulse_tx: alert_tx,
                offline_pull: Arc::new(RwLock::new(offline_models::OfflinePullStatus::idle())),
                remote,
                updater,
            });
            let listener = tokio::net::TcpListener::bind(&addr).await?;
            println!("Freewill daemon listening on http://{addr}");
            axum::serve(listener, app).await?;
        }
    }

    Ok(())
}
