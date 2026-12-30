<p align="center">
  <img src="assets/freewill-logo.svg" alt="Freewill" width="68" height="68" />
</p>

<h1 align="center">Freewill</h1>

<p align="center">
  A fast, local-first AI Monitor for your Mac — voice, screen control, background agents, Telegram, and an encrypted mobile remote in one lightweight Rust binary.
</p>

<p align="center">
  <a href="https://github.com/nokalabs/freewill/releases"><img src="https://img.shields.io/github/v/release/nokalabs/freewill?include_prereleases&style=flat&color=18181b" alt="Release" /></a>
  <a href="https://www.npmjs.com/package/freewill"><img src="https://img.shields.io/npm/v/freewill?style=flat&color=18181b" alt="npm" /></a>
  <a href="https://crates.io/crates/freewill"><img src="https://img.shields.io/crates/v/freewill?style=flat&color=18181b" alt="crates.io" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/licence-MIT-18181b?style=flat" alt="MIT Licence" /></a>
</p>

---

## What it does

- **Monitor & background agents** — one coordinator delegates parallel tasks to focused agents and reports back cleanly.
- **Offline & cloud AI** — runs local multimodal `Qwen3-VL` models via auto-installed Ollama or connects 430+ cloud providers through [`aiplug`](https://github.com/nokalabs/aiplug).
- **On-demand voice orb (`⌥ Space`)** — borderless floating orb powered by local Whisper STT and expressive local TTS (English & Hindi). Zero always-on mic.
- **Encrypted mobile remote** — scan a QR code from **Settings → Remote** to control your Mac from your phone via a verified HTTPS tunnel locked behind a rotating 6-digit key.
- **Native Telegram bot** — live-streaming replies, voice notes, screenshots, files, polls, reactions, and inline `/approve` / `/deny`.
- **Screen vision & control** — native macOS screen reading, OCR, cursor, click, scroll, and live typing with permission approvals.
- **Diary memory, Pulse & MCP** — dated local Markdown memory, zero-token cron scheduling (**Pulse**), on-demand tools, and stdio MCP server support.
- **100% local state** — everything lives in `~/.freewill/`. Nothing is sent to NokaLabs.

## Install

### macOS App (`.dmg`)

Download `Freewill-*-macos-arm64.dmg` from [GitHub Releases](https://github.com/nokalabs/freewill/releases) and drag **Freewill** into **Applications**.

> Early beta builds are ad-hoc signed. On first launch, right-click `Freewill.app` → **Open** (or run `xattr -cr /Applications/Freewill.app`).

### CLI

```bash
# npm (downloads the prebuilt native binary — no Rust required)
npm install -g freewill@beta

# Cargo
cargo install freewill --version 0.1.0-beta.0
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

Add stdio MCP servers anytime in `~/.freewill/config.toml`:

```toml
[[mcp_servers]]
name = "github"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
```

## Security & privacy

- **Zero background listening** — microphone opens only when you launch the orb (`⌥ Space` or the wave icon).
- **Hard server-side remote gate** — rotating 6-digit CSPRNG key (`1h`/`3h`/`6h`), `HttpOnly; Secure; SameSite=Strict` cookies, brute-force IP lockout, and a strict allowlist that keeps Mac settings, memory, and admin routes local-only.
- **Explicit approvals** — shell, file, and screen actions ask before running unless you enable autopilot.

## Licence

MIT © [NokaLabs](https://github.com/nokalabs)
