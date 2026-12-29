mod aiplug;
mod channels;
mod config;
mod engine;
mod gatekeeper;
mod mcp;
mod pulse;
mod voice;

use anyhow::Result;
use channels::AppState;
use clap::{Parser, Subcommand};
use engine::{AgentSession, GatePolicy};
use gatekeeper::ApprovalHub;
use voice::VoiceEngine;
use std::io::{self, Write};
use std::path::PathBuf;
use std::sync::Arc;
use tokio::sync::{mpsc, Mutex};

#[derive(Parser)]
#[command(
    name = "freewill",
    version,
    about = "Minimal local-first personal AI autopilot and voice daemon powered by aiplug"
)]
struct Cli {
    #[command(subcommand)]
    command: Commands,
}

#[derive(Subcommand)]
enum Commands {
    /// Initialize ~/.freewill/ config and optionally import private markdown notes
    Init {
        /// Path to private markdown folder (e.g. ~/Documents/Planner)
        #[arg(long)]
        import_planner: Option<PathBuf>,
    },
    /// Sync private Planner markdown files into ~/.freewill/memory/planner/
    SyncPlanner {
        /// Optional path override (defaults to planner_dir in ~/.freewill/config.toml)
        path: Option<PathBuf>,
    },
    /// Check ~/.freewill/ layout, pulse jobs, MCP servers, and aiplug gateway health
    Status,
    /// Run a fast single-turn instruction from the terminal
    Ask {
        /// Prompt or instruction to execute
        prompt: Vec<String>,
        /// Allow non-safe commands without Gatekeeper confirmation
        #[arg(long)]
        trusted: bool,
        /// Speak the reply aloud via macOS voice
        #[arg(long)]
        speak: bool,
    },
    /// Start an interactive multi-turn terminal session
    Chat {
        /// Allow non-safe commands without Gatekeeper confirmation
        #[arg(long)]
        trusted: bool,
        /// Speak replies aloud via macOS voice
        #[arg(long)]
        speak: bool,
    },
    /// Run the local daemon (Web UI + Voice API + Pulse heartbeat + MCP + optional Telegram bot)
    Serve {
        /// Override bind address (default from ~/.freewill/config.toml, 127.0.0.1:3777)
        #[arg(long)]
        bind: Option<String>,
        /// Start with Autopilot mode enabled (bypass Gatekeeper queue)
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
            println!("Initialized freewill home at {}", root.display());
            if let Some(src) = import_planner {
                let n = config::import_markdown_dir(&src, "planner")?;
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
            let client = aiplug::AiplugClient::from_config(&cfg);
            let voice = VoiceEngine::from_config(&cfg);
            let healthy = client.health().await.unwrap_or(false);
            let pulse_state = pulse::load_state()?;
            println!("Home:        {}", root.display());
            println!(
                "AIPlug:      {} ({}, auto_start={})",
                cfg.aiplug_url,
                if healthy { "ONLINE" } else { "STANDBY - will auto-start on first turn" },
                cfg.auto_start_aiplug
            );
            println!("Voice STT:   {}", voice.local_model_label());
            println!("Voice TTS:   macOS `{}` (interruptible streaming)", cfg.tts_voice);
            println!("Web/Daemon:  http://{}", cfg.bind_addr);
            println!("Planner dir: {}", cfg.planner_dir.as_deref().unwrap_or("none"));
            println!("MCP servers: {}", cfg.mcp_servers.len());
            println!("Pulse jobs:  {}", pulse_state.jobs.len());
            println!(
                "Telegram:    {}",
                if cfg.telegram.bot_token.is_some() {
                    "configured"
                } else {
                    "not configured"
                }
            );
        }
        Commands::Ask {
            prompt,
            trusted,
            speak,
        } => {
            let cfg = config::load_config()?;
            let voice = VoiceEngine::from_config(&cfg);
            let mut session = AgentSession::new(cfg, voice)?;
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
            let mut session = AgentSession::new(cfg, voice)?;
            let gate = if trusted {
                GatePolicy::TrustedAutopilot
            } else {
                GatePolicy::CliPrompt
            };
            println!(
                "freewill interactive mode ({} MCP tools loaded; `exit` to quit)",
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
            let addr = bind.unwrap_or_else(|| cfg.bind_addr.clone());
            let tg_cfg = cfg.telegram.clone();
            let tick_secs = cfg.pulse_interval_secs;

            let voice = VoiceEngine::from_config(&cfg);
            if voice.has_local_whisper() {
                let v_warm = voice.clone();
                tokio::spawn(async move {
                    let _ = v_warm.ensure_whisper_server().await;
                });
            }

            let approvals = ApprovalHub::new(trusted);
            let shared = Arc::new(Mutex::new(AgentSession::new(cfg, voice.clone())?));

            let (alert_tx, mut alert_rx) = mpsc::channel::<String>(32);
            tokio::spawn(pulse::run_loop(tick_secs, Arc::new(alert_tx)));

            let pulse_agent = Arc::clone(&shared);
            let pulse_approvals = approvals.clone();
            tokio::spawn(async move {
                let policy = GatePolicy::AsyncQueue(pulse_approvals);
                while let Some(alert) = alert_rx.recv().await {
                    let mut guard = pulse_agent.lock().await;
                    if let Ok(reply) = guard.turn(&alert, &policy, false).await {
                        println!("\n[Pulse Alert] {reply}");
                    }
                }
            });

            if tg_cfg.bot_token.is_some() {
                let tg_agent = Arc::clone(&shared);
                let tg_approvals = approvals.clone();
                let tg_voice = voice.clone();
                tokio::spawn(async move {
                    let _ = channels::run_telegram_loop(tg_cfg, tg_agent, tg_approvals, tg_voice).await;
                });
            }

            let app = channels::build_router(AppState {
                agent: shared,
                approvals,
                voice,
            });
            let listener = tokio::net::TcpListener::bind(&addr).await?;
            println!("freewill daemon listening on http://{addr}");
            axum::serve(listener, app).await?;
        }
    }

    Ok(())
}
