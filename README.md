<p align="center">
  <img src="assets/freewill-logo.svg" alt="Freewill" width="68" height="68" />
</p>

<h1 align="center">Freewill</h1>

<p align="center">
  Open-source desktop AI that sees your screen and controls your Mac by voice, chat, phone, or Telegram. Works offline or with any model.
</p>

<p align="center">
  <a href="https://github.com/nokalabs/freewill/releases"><img src="https://img.shields.io/github/v/release/nokalabs/freewill?include_prereleases&style=flat&color=18181b" alt="Release" /></a>
  <a href="https://www.npmjs.com/package/freewill"><img src="https://img.shields.io/npm/v/freewill?style=flat&color=18181b" alt="npm" /></a>
  <a href="https://crates.io/crates/freewill"><img src="https://img.shields.io/crates/v/freewill?style=flat&color=18181b" alt="crates.io" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/licence-MIT-18181b?style=flat" alt="MIT Licence" /></a>
</p>

---

## What it does

- **Sees and controls your Mac** — reads your screen, moves the cursor, clicks, scrolls, types, and runs apps or shell commands with permission approvals.
- **Voice orb on demand (`⌥ Space`)** — talk naturally using local Whisper STT and expressive local voices (English & Hindi), with zero always-on mic listening.
- **Offline or any cloud model** — runs local multimodal `Qwen3-VL` models via auto-installed Ollama or connects 430+ cloud providers through [`aiplug`](https://github.com/nokalabs/aiplug).
- **Phone remote via QR code** — enable **Settings → Remote** to control your Mac from your phone over a verified HTTPS tunnel protected by a rotating 6-digit key.
- **Telegram control** — live-streaming replies, voice notes, screenshots, files, polls, and inline `/approve` or `/deny` from Telegram.
- **Background agents & schedules** — delegates parallel tasks to focused background agents, keeps dated local Markdown memory, runs cron schedules, and connects to stdio MCP servers.
- **100% local data** — built as one lightweight Rust binary + native Swift macOS app; everything stays in `~/.freewill/`.

## Install

### macOS App (`.dmg`)

Download `Freewill-*-macos-arm64.dmg` from [GitHub Releases](https://github.com/nokalabs/freewill/releases) and drag **Freewill** into **Applications**.

> Early beta builds are ad-hoc signed. On first launch, right-click `Freewill.app` → **Open** (or run `xattr -cr /Applications/Freewill.app`).

### CLI

```bash
# npm (downloads the prebuilt native binary — Rust not required)
npm install -g freewill@beta

# Cargo
cargo install freewill --version 0.1.0-beta.1
```

### Build from source (macOS)

```bash
git clone https://github.com/nokalabs/freewill.git
cd freewill
./scripts/install-macos.sh
open -a /Applications/Freewill.app
```

## Usage

```bash
freewill serve                    # Start local daemon + UI (127.0.0.1:3777)
freewill ask "Check my schedule"  # One-shot prompt
freewill chat                     # Interactive terminal session
freewill status                   # Inspect active model, voice, and paths
```

Add stdio MCP servers in `~/.freewill/config.toml`:

```toml
[[mcp_servers]]
name = "github"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
```

## Privacy & safety

- **No background listening** — the microphone opens only when you press `⌥ Space` or click the wave icon.
- **Locked remote access** — rotating 6-digit random key (`1h`/`3h`/`6h`), `HttpOnly; Secure; SameSite=Strict` cookies, brute-force IP lockout, and strict route allowlisting that keeps settings and memory local-only.
- **Approval gate** — shell, file, and screen actions ask before running unless you turn on autopilot.

## Licence

MIT © [NokaLabs](https://github.com/nokalabs)
