<p align="center">
  <img src="assets/freewill-logo.svg" alt="Freewill" width="104" height="104" />
</p>

<h1 align="center">Freewill</h1>

<p align="center">
  <strong>Talk to your Mac and AI clicks, types, writes and organises files for you.</strong><br />
  Freewill is a voice-controlled computer-use agent and personal AI assistant for macOS. Run it offline on a local model (Ollama) or connect Claude, OpenAI, Gemini, OpenRouter and 430+ providers, and reach your Mac from your phone or Telegram.
</p>

<p align="center">
  <a href="https://github.com/nokalabs/freewill/releases"><img src="https://img.shields.io/github/v/release/nokalabs/freewill?include_prereleases&style=flat&color=18181b" alt="Release" /></a>
  <a href="https://www.npmjs.com/package/freewill"><img src="https://img.shields.io/npm/v/freewill?style=flat&color=18181b" alt="npm" /></a>
  <a href="https://crates.io/crates/freewill"><img src="https://img.shields.io/crates/v/freewill?style=flat&color=18181b" alt="crates.io" /></a>
  <img src="https://img.shields.io/badge/macOS-14%2B-18181b?style=flat&logo=apple" alt="macOS 14+" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/licence-MIT-18181b?style=flat" alt="MIT Licence" /></a>
</p>

<p align="center">
  <a href="#install">Install</a> ·
  <a href="#use-it">Use it</a> ·
  <a href="#focus-modes">Focus modes</a> ·
  <a href="#choose-your-ai-and-voice">Models &amp; voice</a> ·
  <a href="#control-from-your-phone-or-telegram">Phone &amp; Telegram</a> ·
  <a href="#safety-and-privacy">Safety &amp; privacy</a>
</p>

Press **`⌥ Space`** and say what you want done:

"Reply to Rohan on WhatsApp and tell him I'll be ten minutes late." "Sort my Downloads folder by file type." "Open Safari, find my latest flight email and add the date to Calendar."

## Install

### macOS app (`.dmg`)

Download `Freewill-*-macos-arm64.dmg` from [GitHub Releases](https://github.com/nokalabs/freewill/releases) and drag **Freewill** into **Applications**.

> Beta builds are not notarised yet. On first launch, right-click `Freewill.app` and choose **Open**, or run `xattr -cr /Applications/Freewill.app`.

First launch walks you through picking a model and an optional voice; only what you choose is downloaded. Freewill checks GitHub Releases for updates and installs new versions in place while keeping your permissions and local data intact.

### Command line or source

```bash
# npm (prebuilt native binary, no Rust required)
npm install -g freewill@beta

# Cargo
cargo install freewill --version 0.1.0-beta.1

# Or build the full macOS app from source (Apple Silicon, macOS 14+)
git clone https://github.com/nokalabs/freewill.git
cd freewill
./scripts/install-macos.sh
open -a /Applications/Freewill.app
```

### Permissions on macOS

Open **Settings → Permissions** inside Freewill to grant only the capabilities you want to use:

- **Accessibility** — moves the cursor, clicks, scrolls, sends shortcuts, and edits text in focused fields.
- **Screen Recording** — reads visible text, buttons, and coordinates on your screen when a task needs to look.
- **Microphone** — listens only while you open the voice orb (`⌥ Space`).
- **App & Browser Automation** — switches tabs in your browser, reveals folders in Finder, and works with Notes, Reminders, Calendar, and Music.
- **Files, Folders & Bin Access** — organises `Desktop`, `Documents`, and `Downloads`, and moves or restores items via the macOS Bin.

Every build is signed with a persistent certificate on your Mac (`~/.freewill/signing`), so updates keep your granted permissions.

## Use it

- **Talk on demand (`⌥ Space`)** — opens a compact floating voice orb in the corner of your screen that fades out when your pointer hovers over it. Click the menu bar icon anytime for full text chat and history.
- **Fast, interruptible speech** — spoken replies stream phrase by phrase after the first few words. Start talking at any point and Freewill stops mid-sentence to listen.
- **Quiet while acting** — screen clicks, scrolling, and typing happen silently without narrating every step; Freewill speaks only when answering you or asking a question.
- **Real cursor and keyboard** — reads live screen text and layout via ScreenCaptureKit and Apple Vision, then glides the cursor (including revealing a hidden Dock or hover menus), clicks, double-clicks, right-clicks, drags, scrolls, and types across any app or website.

## Focus modes

Instead of stuffing every rule into every prompt, Freewill loads dedicated task modes on demand and unloads them when finished. Older screen readings and turns compact automatically into a rolling checkpoint, keeping even small 4K local models fast and accurate.

| Mode | How it works |
| --- | --- |
| **Dictation** | Finds the right chat or email thread, clicks into the reply box, removes spoken filler, fixes grammar, and inserts clean text while preserving your clipboard. Can rewrite any part of an existing draft (start, middle, end, or selection) and never hits Send unless you say so. |
| **Browser** | Detects and uses your default macOS browser first (Safari, Arc, Brave, Chrome, Firefox, Zen, Edge, Orion, Vivaldi) for web search, URL opening, tab switching, in-page find, and visual clicking. |
| **Files** | Lists, inspects, moves, renames, copies, and sorts files directly without opening Finder, backed by an instant undo ledger. |
| **Sandbox** | Stages custom Python, Node, or shell scripts inside `~/.freewill/sandbox/` for bulk folder jobs, brings the target folder to the front in Finder, repeats the plan in plain English, runs after you confirm, and supports one-step rollback. |

## Choose your AI and voice

Pick a local model, a cloud provider, or keep several saved and switch with one click:

| Option | Details |
| --- | --- |
| **Local AI (Ollama)** | Curated multimodal `Qwen3-VL` models (`2B`, `4B`, `8B`) sized to your Mac's memory. Freewill installs Ollama automatically if missing, keeps the model warm in memory, and turns thinking off during live voice for quick replies. |
| **Cloud & custom APIs** | Connects to Claude, OpenAI, Gemini, MiniMax, DeepSeek, Groq, Mistral, xAI, AWS Bedrock, OpenRouter, LM Studio, and 430+ providers via [`aiplug`](https://github.com/nokalabs/aiplug). |
| **Local speech & voices** | Cleans microphone audio with RNNoise, transcribes locally on your Mac with Whisper, and speaks with expressive local voices in English and Hindi (or runs in text-only mode with zero voice downloads). |

## Control from your phone or Telegram

- **Phone web remote** — switch on **Settings → Remote** and scan the QR code to talk to or message your Mac from your phone browser. Traffic runs over a verified HTTPS tunnel locked by a random 6-digit key that rotates every 1, 3, or 6 hours, with brute-force IP lockout and separate switches for voice, screen view, device control, and shell/file access.
- **Telegram bot** — connect a bot token in **Settings → Integrations** for live-streamed replies, two-way voice notes, fresh Mac screenshots, local file sending, polls, emoji reactions, location pins, and `/approve` or `/deny` from anywhere. Replies always stay on the channel where you asked.

## Background tasks, memory and MCP

- **Parallel background agents** — spins up focused background workers for code audits, file searches, or past-chat recall while your main conversation stays responsive.
- **Dated memory diary** — remembers lasting preferences, projects, and decisions as plain dated Markdown entries you can inspect, edit, or delete anytime.
- **Schedules & wake mode** — runs recurring reminders and background checks with a clear activity log, plus an optional setting to keep your Mac reachable on AC power when the lid is closed.
- **MCP servers** — attach any stdio Model Context Protocol server in `~/.freewill/config.toml`:

```toml
[[mcp_servers]]
name = "github"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
```

## Safety and privacy

- **Ask first or run straight away** — by default, Freewill asks once per conversation before running commands, controlling the cursor, or editing files (you can answer "yes" or "no" out loud during voice mode). Switch on **Allow actions without asking** when you want hands-off execution. Passwords, 2FA codes, and CAPTCHAs always pause for you.
- **Hard deletion guard** — enforced in Rust below the AI layer. Permanent deletion (`rm`, `unlink`, `rmtree`, `find -delete`), emptying the Bin, `sudo`, disk utilities, and `git reset --hard` are blocked everywhere, including inside scripts and autopilot. Unwanted files move only to the macOS Bin after explicit confirmation, and every file batch or script run can be undone.
- **Stays on your Mac** — Freewill is one lightweight Rust binary and a native Swift macOS app with no account, no telemetry, and no always-on microphone. Conversations, memory, and settings live in `~/.freewill/` and go only to the AI provider you select (nowhere at all when using Ollama and local voice).

## CLI reference

```bash
freewill serve                    # Start local daemon and UI on 127.0.0.1:3777
freewill ask "Check my schedule"  # Single terminal prompt
freewill chat                     # Interactive terminal chat
freewill status                   # Active model, voice, hardware, and paths
```

## Licence

MIT © [NokaLabs](https://github.com/nokalabs)
