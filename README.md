<p align="center">
  <img src="assets/freewill-logo.svg" alt="Freewill" width="104" height="104" />
</p>

<h1 align="center">Freewill</h1>

<p align="center">
  <strong>Talk to your Mac and AI clicks, types, writes and handles your Mac for you.</strong><br />
  Freewill is a voice-controlled computer-use agent and personal AI assistant for macOS. Run it offline with Ollama and local speech models, connect Claude, OpenAI, Gemini, OpenRouter, 430+ cloud providers or any MCP server, and reach your Mac from your phone or Telegram.
</p>

<p align="center">
  <a href="https://github.com/nokalabs/freewill/releases"><img src="https://img.shields.io/github/v/release/nokalabs/freewill?include_prereleases&style=flat&color=18181b" alt="Release" /></a>
  <a href="https://www.npmjs.com/package/freewill"><img src="https://img.shields.io/npm/v/freewill?style=flat&color=18181b" alt="npm" /></a>
  <a href="https://crates.io/crates/freewill"><img src="https://img.shields.io/crates/v/freewill?style=flat&color=18181b" alt="crates.io" /></a>
  <img src="https://img.shields.io/badge/macOS-14%2B-18181b?style=flat&logo=apple" alt="macOS 14+" />
  <a href="LICENSE"><img src="https://img.shields.io/badge/licence-MIT-18181b?style=flat" alt="MIT Licence" /></a>
</p>

Press **`⌥ Space`** anywhere on your Mac and say what you need:

> "Reply to Rohan on WhatsApp and tell him I'll be ten minutes late."
> "Check my unread emails and add tomorrow's flight to Calendar with a one-hour alert."
> "Sort my Downloads folder by file type."

## Getting started

### macOS app (`.dmg`)

Download `Freewill-*-macos-arm64.dmg` from [GitHub Releases](https://github.com/nokalabs/freewill/releases) and drag **Freewill** into **Applications**.

> Beta builds are not notarised yet. On first launch, right-click `Freewill.app` and choose **Open**, or run `xattr -cr /Applications/Freewill.app`.

First launch walks you through choosing a model and an optional voice; only what you pick is downloaded. Freewill checks GitHub Releases for new versions and updates in place without touching your data.

### Command line or source

```bash
# npm (prebuilt native binary, no Rust needed)
npm install -g freewill@beta

# Cargo
cargo install freewill --version 0.1.0-beta.1

# Build the full macOS app from source (Apple Silicon, macOS 14+)
git clone https://github.com/nokalabs/freewill.git
cd freewill
./scripts/install-macos.sh
open -a /Applications/Freewill.app
```

### macOS permissions

Open **Settings → Permissions** inside Freewill to grant only the capabilities you want to use:

- **Accessibility** — moves the cursor, clicks, scrolls, presses shortcuts, and edits text inside focused input boxes.
- **Screen Recording** — reads visible text, buttons, and coordinates on screen when a task needs to see.
- **Microphone** — listens only while the voice orb (`⌥ Space`) is open.
- **App & Browser Automation** — talks directly to your browser, Finder, Calendar, Reminders, Notes, Apple Mail, and Music.
- **Files, Folders & Bin Access** — manages files in `Desktop`, `Documents`, and `Downloads`, and moves or restores items via the macOS Bin.

Builds are signed with a persistent local certificate (`~/.freewill/signing`), so granted permissions survive updates.

## Live voice and screen control

- **On-demand voice orb (`⌥ Space`)** — floats in the bottom-right corner and fades out when your pointer moves over it. Click the menu bar mark anytime for text chat and history.
- **Streaming, interruptible replies** — speech starts after the first few words instead of waiting for a full response. Start talking at any moment and Freewill stops mid-sentence to listen.
- **Quiet while acting** — clicks, scrolls, and typing run silently without narrating steps; Freewill speaks only when answering you or asking a question.
- **Full native input** — combines ScreenCaptureKit and Apple Vision text recognition with smooth cursor movement (including revealing a hidden Dock or hover menus), clicks, double-clicks, right-clicks, dragging, scrolling, typing, and shortcuts across any app or website.

## Specialised skills

Instead of cramming every instruction into every turn, Freewill loads dedicated task skills only when needed and unloads them once finished. Older tool outputs and turns compact automatically into a rolling summary so even small 4K local models stay fast and accurate. Read-only checks stay quick in the background; whenever Freewill creates, edits, or moves something, it brings the app or Finder window to the front so you see it happen live.

| Skill | What it handles |
| --- | --- |
| **Dictation** | Finds the right chat or email thread, focuses the reply box, cleans up spoken filler, polishes grammar, and inserts text while keeping your clipboard intact. Rewrites any section (start, middle, end, or selection) and never hits Send unless you say so. |
| **Browser** | Detects and uses your default macOS browser first (Safari, Arc, Brave, Chrome, Firefox, Zen, Edge, Orion, Vivaldi) for search, URLs, tab switching, in-page find, and visual clicking. |
| **Schedule** | Native API-level control of macOS **Calendar**, **Reminders**, **Apple Notes**, and notification alerts — reads quietly and brings the app to the front when adding or updating events, reminders, or notes. |
| **Mail** | Native API-level control of **Apple Mail** to check unread mail, search, read plain text, mark read, open reviewable drafts in front of you, and send only after explicit confirmation. |
| **Files** | Fast local listing, sorting, moving, renaming, and copying with live Finder visibility on changes and an instant undo ledger. |
| **Sandbox** | Builds and runs temporary Python, Node, or shell scripts inside `~/.freewill/sandbox/` for bulk folder jobs, opens the folder in Finder at the front of the screen, repeats the plan back before running, and supports one-step rollback. |

## Models and voices

Keep a local model, a cloud provider, or several saved configs and switch with one click:

- **Offline AI (Ollama)** — curated multimodal `Qwen3-VL` models (`2B`, `4B`, `8B`) recommended to match your Mac's memory. Freewill installs Ollama automatically if missing, keeps the model warm in memory, and switches thinking off during live voice for quick replies.
- **Cloud & custom providers** — connects to Claude, OpenAI, Gemini, MiniMax, DeepSeek, Groq, Mistral, xAI, AWS Bedrock, OpenRouter, LM Studio, and 430+ providers through [`aiplug`](https://github.com/nokalabs/aiplug).
- **Local speech and voices** — cleans microphone audio with RNNoise, transcribes locally with Whisper, and speaks with expressive local voices in English and Hindi (or runs text-only with zero voice downloads).

## Phone remote and Telegram

- **Phone web remote** — enable **Settings → Remote** and scan the QR code to talk to or message your Mac from your phone over a verified HTTPS tunnel locked by a random 6-digit key (rotating every 1, 3, or 6 hours), brute-force IP lockout, and per-capability toggles for voice, screen view, device control, and shell/file tools.
- **Telegram** — add a bot token in **Settings → Integrations** for streamed text replies, two-way voice notes, fresh Mac screenshots, local file transfers, polls, emoji reactions, location pins, and `/approve` or `/deny` from anywhere. Replies always return on the channel where you asked.

## Background tasks, memory and MCP

- **Parallel background workers** — spins up focused background tasks for code checks, file search, or past-conversation recall while your main chat stays responsive.
- **Dated memory diary** — saves lasting decisions and preferences as plain dated Markdown entries you can read, edit, or delete anytime.
- **Schedules and wake mode** — runs recurring jobs and housekeeping with a plain activity log, plus an optional toggle to keep your Mac reachable on AC power while the lid is closed.
- **Connect any MCP server** — attach any stdio Model Context Protocol server (GitHub, Gmail, Linear, Slack, databases, or custom tools) in `~/.freewill/config.toml`:

```toml
[[mcp_servers]]
name = "github"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
```

## Safety and privacy

- **Grouped approvals or autopilot** — asks once per conversation before running commands, controlling the cursor, or editing files (answerable "yes" or "no" by voice or click), or switch on **Allow actions without asking**. Passwords, 2FA codes, and CAPTCHAs always pause for you.
- **System-level deletion guard** — enforced in Rust below the AI layer. Permanent deletion (`rm`, `unlink`, `rmtree`, `find -delete`), emptying the Bin, `sudo`, disk utilities, and `git reset --hard` are blocked everywhere, including inside scripts and autopilot. Unwanted files move only to the macOS Bin after your confirmation, and every file batch or script run can be undone.
- **Local first** — built as one lightweight Rust binary and a native Swift macOS app with no account, no analytics, and no always-on microphone. Everything stays in `~/.freewill/` and goes only to the AI provider you pick (nowhere at all when running Ollama and local voice).

## Coming soon

- **Direct API skills for cloud apps** — native Specialised skills for Gmail, Outlook, Notion, Slack, Linear, and GitHub so everyday workspace tasks run straight through APIs without opening a browser.
- **Custom Specialised skills** — drop your own lightweight skill playbooks into `~/.freewill/skills/` to teach Freewill your personal workflows.
- **Cross-platform support** — native builds for Windows and Linux alongside macOS.
- **Notarised macOS releases** — Apple Developer ID signed and notarised `.dmg` installers for zero-prompt first launch.

## CLI commands

```bash
freewill serve                    # Start local daemon and UI on 127.0.0.1:3777
freewill ask "Check my schedule"  # Single terminal prompt
freewill chat                     # Interactive terminal chat
freewill status                   # Active model, voice, hardware, and paths
```

## Licence

MIT © [NokaLabs](https://github.com/nokalabs)
