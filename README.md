# freewill

Minimal, local-first personal AI autopilot and voice daemon built in Rust and powered by **[aiplug](https://github.com/nokalabs/aiplug)**.

Single Rust binary + lightweight native Swift macOS Menu Bar app. Zero monorepo bloat. Personal memory stays strictly private in `~/.freewill/`.

## Features
- **Single Rust Binary (`freewill`):** One-shot CLI (`freewill ask`), interactive REPL (`freewill chat`), local HTTP/Web UI daemon (`127.0.0.1:3777`), Telegram bot (text + voice notes + `/approve` `/deny`), and macOS automation (`osascript`, `shortcuts`, `pbcopy`/`pbpaste`, notifications, `say`).
- **Auto-Managed `aiplug` Sidecar:** Talks to `aiplug serve` (`127.0.0.1:3711`) across 430+ cloud and local AI providers, automatically booting `aiplug serve` on demand if offline.
- **Built-in MCP Stdio Client:** Add any open-source MCP server (GitHub, Gmail, Google Calendar, Browser, Slack) under `[[mcp_servers]]` in `~/.freewill/config.toml` and its tools become available automatically.
- **Memory Vault & 80% Rebirth:** Plain Markdown (`~/.freewill/founder.md`, `memory.md`, `memory/*.md`) with automatic context distillation and `freewill sync-planner` support.
- **Pulse & Live Gatekeeper:** Zero-token background cron/interval scheduler (`pulse.json`) and live command approval queue across CLI, Web UI, Mac app, and Telegram.
- **Native macOS Menu Bar App (`Freewill.app`):** ~150 KB pure Swift `AppKit` + `WebKit` menu-bar popover (`✦`) that auto-starts the Rust daemon.

## Install on macOS

```bash
chmod +x scripts/install-macos.sh
./scripts/install-macos.sh
freewill init --import-planner ~/Documents/Planner
freewill status
```

## Daily Usage

```bash
# Quick one-shot terminal query (auto-starts aiplug if needed)
freewill ask "Summarize my top priorities from Planner"

# Interactive terminal session (with optional spoken replies)
freewill chat --speak

# Start background daemon + Web UI (http://127.0.0.1:3777) or launch Menu Bar app
freewill serve
open ~/Applications/Freewill.app
```

## Configuring MCP Servers & Telegram (`~/.freewill/config.toml`)

```toml
[telegram]
bot_token = "123456:ABC..."
allowed_chat_id = 123456789

[[mcp_servers]]
name = "github"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
```

## License
MIT
