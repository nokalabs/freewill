<p align="center">
  <img src="assets/freewill-logo.svg" alt="Freewill" width="76" height="76" />
</p>

<h1 align="center">Freewill</h1>

<p align="center">
  Local-first personal AI Monitor, live voice orb, macOS automation, and encrypted mobile remote — built in Rust.
</p>

<p align="center">
  <a href="https://github.com/nokalabs/freewill/releases"><img src="https://img.shields.io/github/v/release/nokalabs/freewill?style=flat&color=18181b" alt="Release" /></a>
  <a href="https://www.npmjs.com/package/freewill"><img src="https://img.shields.io/npm/v/freewill?style=flat&color=18181b" alt="npm" /></a>
  <a href="https://crates.io/crates/freewill"><img src="https://img.shields.io/crates/v/freewill?style=flat&color=18181b" alt="crates.io" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/license-MIT-18181b?style=flat" alt="MIT License" /></a>
</p>

---

Freewill is a single lightweight Rust daemon paired with a native Swift macOS menu-bar app. It runs a personal coordinator (**Monitor**) that talks, sees your screen when asked, controls apps, delegates parallel work to focused **Agents**, remembers context in plain local Markdown, and stays reachable from your phone or Telegram — while keeping all personal data strictly on your machine in `~/.freewill/`.

## Highlights

- **Single Rust Binary + Native macOS App:** Fast local HTTP daemon (`127.0.0.1:3777`), CLI (`freewill ask`, `freewill chat`, `freewill serve`), and a clean signed `Freewill.app` menu-bar experience.
- **Offline & Cloud AI via `aiplug`:** Run curated local multimodal models (`Qwen3-VL` Instruct via auto-installed Ollama) with native vision and tool calling, or connect cloud providers (Anthropic, OpenAI, Google Gemini, MiniMax, OpenRouter, and more) in **Settings → AI Provider**.
- **On-Demand Floating Voice Orb (`⌥ Space`):** Press `Option + Space` anywhere or click the wave button in chat to open a borderless floating orb for natural, low-latency voice conversation using local Whisper STT and expressive local TTS models (English & Hindi/English). Zero always-on background microphone access.
- **Encrypted Mobile Remote PWA:** Enable **Settings → Remote** to spin up a zero-signup verified HTTPS tunnel with an offline QR code and a cryptographically random 6-digit rotating security key (`1h` / `3h` / `6h`). Unauthenticated requests receive only a minimal lock screen; authenticated phones access a mobile-first Orb, Chat, and Live Screen view with server-enforced capability limits.
- **Native Telegram Integration:** Connect a personal Telegram bot for live-streaming text replies, voice notes, screenshots, files, polls, reactions, and inline `/approve` / `/deny` permissions — logged in a day-based **External Conversations** view.
- **Screen Vision & Device Control:** Native macOS ScreenCaptureKit + Vision OCR + cursor, click, scroll, and typing tools behind explicit permission approvals (or opt-in autopilot).
- **Diary Memory, Pulse & MCP:** Dated local Markdown memory entries, a zero-token cron/interval scheduler (**Pulse**) with immutable activity logs, on-demand tool loading, and built-in stdio MCP client support.

## Installation

### macOS App (`.dmg`) — Recommended

Download the latest `Freewill-*-macos-arm64.dmg` from [GitHub Releases](https://github.com/nokalabs/freewill/releases), drag **Freewill** into **Applications**, and launch it.

> Because early `0.1.x` builds may be ad-hoc signed, if macOS shows an unidentified developer notice on first launch, right-click `Freewill.app` → **Open** (or run `xattr -cr /Applications/Freewill.app`).

### CLI via npm

```bash
npm install -g freewill
freewill serve
```

### CLI via Cargo

```bash
cargo install freewill
freewill serve
```

### Build from Source (macOS)

Requires Rust (`cargo`) and Xcode Command Line Tools (`swiftc`).

```bash
git clone https://github.com/nokalabs/freewill.git
cd freewill
./scripts/install-macos.sh
open -a /Applications/Freewill.app
```

## Quick Start

1. Launch **Freewill** from Applications (or run `freewill serve` and open `http://127.0.0.1:3777`).
2. Complete the short onboarding card: choose your name, your Monitor's name (defaults to `Will`), an offline or cloud AI model, and an optional local voice.
3. Click the crossing-ribbons menu bar icon anytime for conversations, or press **`⌥ Space`** for the floating voice orb.

### CLI Commands

```bash
freewill ask "Summarize my open tasks"   # One-shot terminal prompt
freewill chat                            # Interactive terminal session
freewill serve                           # Start local daemon + Web UI (127.0.0.1:3777)
freewill status                          # Show active provider, voice, and config paths
```

## Configuration (`~/.freewill/config.toml`)

Most settings are managed directly in the **Settings** window (General, AI Provider, Voice, Permissions, Integrations, Remote, Advanced). You can also add stdio MCP servers in `~/.freewill/config.toml`:

```toml
[[mcp_servers]]
name = "github"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
```

## Privacy & Security Model

- **Local-First Storage:** Conversations, diary memory entries, schedules, and configuration live exclusively under `~/.freewill/`. Nothing is uploaded to NokaLabs servers.
- **On-Demand Microphone:** Freewill never runs a 24×7 background mic listener. Audio capture starts only while you explicitly open the voice orb.
- **Hard Server-Side Remote Gate:** Remote access is off by default. When enabled, non-localhost traffic is verified server-side via a rotating 6-digit OS-CSPRNG key, 256-bit `HttpOnly; Secure; SameSite=Strict` session cookies, brute-force IP lockout (`5` failed attempts → `15m` lock; `10` global failures → instant key rotation), and a strict route allowlist that blocks all Mac settings, memory, agent, and admin endpoints from remote clients.
- **Action Approvals:** Shell commands, file mutations, and screen/cursor actions pass through an explicit approval gate across Desktop, Mobile Remote, and Telegram unless you opt into autopilot.

## Architecture

```text
Freewill.app (Swift AppKit + WebKit + ScreenCaptureKit)
  └── freewill-daemon (Rust / Axum on 127.0.0.1:3777)
        ├── Monitor & Agents Engine  ──► aiplug sidecar (430+ cloud & Ollama models)
        ├── Voice Engine             ──► Local Whisper STT + MLX / Kokoro TTS
        ├── Mobile Remote Gate       ──► Verified HTTPS tunnel + 6-digit rotating PIN
        ├── Telegram Bot             ──► Isolated session + native media tools
        └── Local State (~/.freewill/)
              ├── config.toml
              ├── memory/            (Dated Markdown diary entries)
              ├── conversations/     (Chat, Voice & External logs)
              └── pulse.json         (Cron schedules & audit log)
```

## License

MIT © [NokaLabs](https://github.com/nokalabs)
