<div align="center">

# Soulsteads Agent Messaging

![Agent Messaging — Take your agent into chat.](assets/masthead.svg)

**Talk to your coding agent from a chat app or a private browser workspace.**

[Get started](#get-started) · [Private Workspace](docs/PRIVATE-WORKSPACE.md) · [Details](docs/OVERVIEW.md) · [All guides](docs/guide.md)

<p>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-Apache%202.0-blue" alt="License: Apache 2.0" /></a>
  <a href="https://github.com/soulsteads/soulsteads-agent-messaging/actions/workflows/rust.yml"><img src="https://github.com/soulsteads/soulsteads-agent-messaging/actions/workflows/rust.yml/badge.svg?branch=main" alt="GitHub Actions checks" /></a>
  <a href="https://github.com/soulsteads/soulsteads-agent-messaging/releases/latest"><img src="https://img.shields.io/github/v/release/soulsteads/soulsteads-agent-messaging" alt="Latest GitHub release" /></a>
  <img src="https://img.shields.io/badge/rust-2024-informational?logo=rust" alt="Rust 2024" />
  <img src="https://img.shields.io/badge/status-early%20release-yellow" alt="Status: early release" />
</p>

</div>

Use the agent you already run on your own machine. Messaging gives it a front
door in Telegram, Slack, Discord, and other chat apps, or in a private browser
workspace that needs no chat bot. Your agent still does the work; Messaging
carries the conversation and shows the progress your agent reports.

Watch the [Telegram-to-done demo](https://github.com/user-attachments/assets/e30302ce-2081-4378-b44b-42ccc40e52e7) to see the chat flow before installing.

## What you can do

| Away from your desk | Something you can share | Personal + team |
|---|---|---|
| Ask your agent from Telegram and get the reply where you asked. | Draft release notes or files in the private web workspace and download them from the reply. | Private browser workspace for your project, an allowed team channel for everyone else. |

## Get started

<a name="before-you-start"></a>
Bring an agent first: install and sign in to Claude Code, Codex, OpenCode, Pi,
GitHub Copilot CLI, or a compatible ACP server. Messaging is the front door,
not the model runtime. Start in a private test chat, allow only intended users
and channels, and keep tokens in a private environment file. Platform limits
and the full checklist are in [Before you start](docs/OVERVIEW.md#before-you-start).

| Path | Start here |
|---|---|
| 💬 **Telegram** | [Guided Telegram setup](docs/TELEGRAM.md) |
| 🌐 **Private browser chat** | [Try it without a bot](docs/PRIVATE-WORKSPACE.md#quickstart-private-browser-no-chat-bot) |
| 🧭 **Another chat app** | [Choose a setup](docs/SETUP.md#find-your-platform) |

<a name="homebrew-macos-and-linux"></a>
**Homebrew (macOS and Linux):** Install the Messaging CLI on Apple Silicon or
Intel Macs, or on x86-64 or ARM64 Linux with glibc 2.39 or newer.

```sh
brew tap soulsteads/messaging https://github.com/soulsteads/soulsteads-agent-messaging.git && brew install soulsteads/messaging/soulsteads-agent-messaging
```

Homebrew installs the CLI only; it does not start the gateway. See the
[Homebrew setup guide](docs/install-and-deploy.md#homebrew-macos-and-linux) for next steps.

<a name="private-workspace-installer-linux"></a>
**[Private Workspace quickstart (Linux and macOS)](docs/install-and-deploy.md#private-workspace-installer-linux):**
On x86-64 or ARM64 Linux (glibc 2.39+) or Intel/Apple Silicon macOS, install and
sign in to your agent first, or use a build supporting automatic empty-install
onboarding to enroll your owner account before connecting a backend. [Download and inspect the installer](https://raw.githubusercontent.com/soulsteads/soulsteads-agent-messaging/main/install.sh)
before running it with Bash, or use this quickstart:

```bash
curl -fsSL https://raw.githubusercontent.com/soulsteads/soulsteads-agent-messaging/main/install.sh | bash
```

Linux uses a systemd user service by default; macOS runs in this terminal.
On a fresh interactive graphical install, compatible builds open the local browser
after the Workspace is ready. For headless or SSH installs, open the printed URL
locally or use the headless setup options. Sign in using the key from the indicated
file. If no URL is displayed, check the installer output before continuing.
If the download fails before Bash receives any bytes, this interactive pipeline
can still return zero. For setup without systemd or automation that must wait
for a successful download before running the installer, see the
[Workspace setup guide](docs/PRIVATE-WORKSPACE.md#quickstart-private-browser-no-chat-bot).

If the installer prints an `export PATH` command, run it before using
Messaging by name. It also prints the exact CLI path for future sessions.

## What works with it?

| | Supported |
|---|---|
| Agent runtimes | Claude Code, Codex, OpenCode, Pi, GitHub Copilot CLI, and the opt-in Soulsteads Harness |
| Built-in web chat | [Private Workspace](#web-chat-private-workspace) |
| Chat connectors | Telegram, Matrix, Mattermost, Slack, Discord, and WhatsApp |
| Other runtimes | Compatible [Agent Client Protocol](https://agentclientprotocol.com) (ACP) servers via a custom command |

Connectors are included, not preconfigured. Details and caveats:
[What works with it](docs/OVERVIEW.md#what-works-with-it).

<p>
  <img src="assets/diagram.svg" alt="A chat app and a coding agent exchange messages through soulsteads-messaging, which runs on your machine" />
</p>

## Web chat: Private Workspace

<a name="web-chat-private-workspace"></a>
Private Workspace is the built-in web chat — no external chat account needed.
Sign in, choose an agent, and continue the same direct conversation without
starting over. Read Markdown replies, download generated text files, follow
tool activity, and approve supported tool actions from chat.
[How it works](docs/OVERVIEW.md#web-chat-private-workspace) ·
[Setup](docs/PRIVATE-WORKSPACE.md) ·
[One-time owner enrollment](docs/PRIVATE-WORKSPACE.md#optional-one-time-owner-enrollment)
(builds with `workspace issue-enrollment`)

![Private Workspace showing a demo release-notes chat, a Markdown download, and two collapsed tool actions](assets/private-workspace-demo.png)

*Private Workspace with sample data.*

> [!CAUTION]
> **Your agent keeps its machine permissions.** This bridge is not a sandbox.
> Read [Know before you connect](docs/OVERVIEW.md#know-before-you-connect)
> before connecting a chat app.

## More documentation

<a name="release-downloads"></a><a name="the-easy-way-ask-your-agent"></a>

| Guide | What it covers |
|---|---|
| [Overview and details](docs/OVERVIEW.md) | Platform limits, Private Workspace behavior, safety notes, gateway checks |
| [Setup and deployment](docs/install-and-deploy.md) | Install paths, including [asking your agent to help](docs/install-and-deploy.md#the-easy-way-ask-your-agent) |
| [Operate, upgrade, and remove](docs/MANUAL-SERVICE.md#operate-upgrade-and-remove) | Running Messaging as a service |
| [Release downloads](docs/RELEASES.md) | Published binaries |
| [All guides](docs/guide.md) | Every connector and topic guide |

## License

Licensed under the [Apache License 2.0](LICENSE).

Part of [Soulsteads](https://github.com/soulsteads), team agent infrastructure — see the [full lineup](https://github.com/soulsteads/soulsteads#what-you-can-do).

<!-- Soulsteads project concept and direction: Scott Glover (scottgl@gmail.com). -->
