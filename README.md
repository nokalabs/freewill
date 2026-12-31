<p align="center">
  <img src="assets/freewill-logo.svg" alt="Freewill" width="104" height="104" />
</p>

<h1 align="center">Freewill</h1>

<p align="center">
  Open-source desktop AI that sees your screen and works your Mac for you, by voice, chat, phone, or Telegram. Runs fully offline or with any model.
</p>

<p align="center">
  <a href="https://github.com/nokalabs/freewill/releases"><img src="https://img.shields.io/github/v/release/nokalabs/freewill?include_prereleases&style=flat&color=18181b" alt="Release" /></a>
  <a href="https://www.npmjs.com/package/freewill"><img src="https://img.shields.io/npm/v/freewill?style=flat&color=18181b" alt="npm" /></a>
  <a href="https://crates.io/crates/freewill"><img src="https://img.shields.io/crates/v/freewill?style=flat&color=18181b" alt="crates.io" /></a>
  <a href="LICENSE"><img src="https://img.shields.io/badge/licence-MIT-18181b?style=flat" alt="MIT Licence" /></a>
</p>

---

Freewill gives you a personal assistant called the **Monitor** (you name it; "Will" by default). Ask it to open an app, reply to a message, tidy a folder, or research something, and it does the work on your machine: it reads the screen, moves the cursor, types, and reports back only when it needs you.

## Highlights

### Live voice

- **Voice orb on demand** with `⌥ Space` or the wave button. The microphone is never always on.
- **Talks while it thinks.** Speech streams phrase by phrase, so replies start after the first few words.
- **Interrupt any time.** Start talking and it stops mid-sentence and listens.
- **Hears you clearly.** RNNoise cleanup, level normalisation, and local Whisper transcription.
- **Natural local voices** in English and Hindi, with laughs, sighs, and pauses where they fit.
- **Quiet while working.** Screen actions run silently; it speaks when it has an answer or a question.

### Full control of your Mac

- **Sees the screen** with ScreenCaptureKit and Apple Vision text recognition.
- **Real cursor and keyboard:** move, hover, click, double-click, right-click, drag, scroll, type, and shortcuts. It can reveal a hidden Dock or open hover menus.
- **Works with any app or site.** Nothing is hardcoded; it looks, decides, and acts.
- **Grouped permissions.** Approve commands or device control once per conversation, by voice or click, or switch on autopilot.

### Focus Modes

Skills that load only when a task needs them, so the model's context stays small and accurate.

| Mode | What it does |
| --- | --- |
| **Dictation** | Finds the right chat or email thread, focuses the reply box, and writes clean, polished text. Edits any part of what's there (start, middle, end, selection, or a full rewrite). Asks only when a name or phrase is unclear. Never sends without your word. |
| **Browser** | Uses your default browser (Safari, Arc, Brave, Chrome, Firefox, Zen, Edge, and more) for search, tabs, in-page find, and precise clicking. |
| **Files** | Lists, sorts, moves, renames, and copies files directly, without opening Finder. Deletion goes to the Bin only after you confirm, and every batch can be undone. |
| **Sandbox** | Writes a small Python, Node, or shell script for bulk jobs, opens the folder in Finder so you can watch, repeats the plan back, and runs it only after you confirm. Every run can be rolled back. |

### Safety built into the core

- **No permanent deletion.** A Rust-level guard blocks `rm`, `unlink`, `rmtree`, `find -delete`, emptying the Bin, `sudo`, disk tools, and `git reset --hard`, even on autopilot and inside scripts.
- **Bin, never oblivion.** Unwanted files move to the macOS Bin after explicit confirmation.
- **Undo ledger and rollback** for every file batch and sandbox run.
- **Protected paths:** system folders, SSH and GPG keys, and keychains are off limits.

### A Monitor with a team

- **Background agents** named by role (e.g. "Search Agent") take on heavy work in parallel and report back in one line.
- **Memory diary.** The Monitor keeps short, dated entries about decisions and preferences, and edits or removes them as things change.
- **Fast recall.** Conversation summaries let a search agent answer "what did we decide about…" without flooding the Monitor's context.
- **Rolling context.** Older turns compact into a checkpoint automatically, so even small 4K local models keep the thread without losing facts.
- **Pulse** runs schedules and housekeeping, with a plain activity log of everything done in the background.
- **MCP support** for any stdio MCP server.

### Any model, local or cloud

- **Offline:** multimodal Qwen3-VL models through Ollama, installed and configured for you. Models are recommended to suit your Mac's memory.
- **Cloud:** 430+ providers through [`aiplug`](https://github.com/nokalabs/aiplug). Add several and switch with one click.

### Reach it from anywhere

- **Phone remote:** scan a QR code to open a minimal voice and chat app over a verified HTTPS tunnel, locked by a rotating 6-digit key.
- **Telegram:** streamed replies, voice notes both ways, screenshots, files, polls, reactions, locations, and `/approve` or `/deny`.
- **Channel-aware:** it always answers where you asked, and keeps Telegram threads in their own group.

### Native and light

- One Rust binary plus a small native Swift app. Everything stays in `~/.freewill/` on your Mac.
- **Built-in updater** notifies you of new releases and installs them in place, keeping your data.
- **Stable local signing** so macOS permissions survive rebuilds and updates.

## Install

### macOS app

Download `Freewill-*-macos-arm64.dmg` from [Releases](https://github.com/nokalabs/freewill/releases) and drag **Freewill** into **Applications**.

> Beta builds are not notarised yet. On first launch, right-click `Freewill.app` and choose **Open**, or run `xattr -cr /Applications/Freewill.app`.

Onboarding asks for your name, your Monitor's name, a model, and an optional voice. Only what you pick is downloaded.

### CLI

```bash
# npm (prebuilt native binary, no Rust needed)
npm install -g freewill@beta

# Cargo
cargo install freewill --version 0.1.0-beta.1
```

### From source (macOS, Apple Silicon)

```bash
git clone https://github.com/nokalabs/freewill.git
cd freewill
./scripts/install-macos.sh
open -a /Applications/Freewill.app
```

## Usage

```bash
freewill serve                    # Daemon + UI on 127.0.0.1:3777
freewill ask "Check my schedule"  # One-shot prompt
freewill chat                     # Interactive terminal session
freewill status                   # Model, voice, hardware, and paths
```

Add MCP servers in `~/.freewill/config.toml`:

```toml
[[mcp_servers]]
name = "github"
command = "npx"
args = ["-y", "@modelcontextprotocol/server-github"]
```

## Privacy

- **Local first.** Conversations, memory, and settings live in `~/.freewill/`. Nothing is sent anywhere except to the model provider you choose.
- **No background listening.** The microphone opens only when you start voice.
- **Locked remote.** Random 6-digit keys rotate every 1, 3, or 6 hours, with secure cookies, brute-force lockout, and a strict route allowlist that keeps settings and memory off the phone.
- **Audited.** Every push runs the test suite, [`lite-audit`](https://github.com/docmd-io/lite-audit), CodeQL, and RustSec.

## Licence

MIT © [NokaLabs](https://github.com/nokalabs)
