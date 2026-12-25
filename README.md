# Soulsteads Agent Messaging

![Agent Messaging — Take your agent into chat.](assets/masthead.svg)

**[Before you start](#before-you-start) · [Get started](#get-started) · [Private Workspace](docs/PRIVATE-WORKSPACE.md) · [All guides](docs/guide.md)**

<p>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-Apache%202.0-blue" alt="License: Apache 2.0" /></a>
  <a href="https://github.com/soulsteads/soulsteads-agent-messaging/actions/workflows/rust.yml"><img src="https://github.com/soulsteads/soulsteads-agent-messaging/actions/workflows/rust.yml/badge.svg?branch=main" alt="GitHub Actions checks" /></a>
  <a href="https://github.com/soulsteads/soulsteads-agent-messaging/releases/latest"><img src="https://img.shields.io/github/v/release/soulsteads/soulsteads-agent-messaging" alt="Latest GitHub release" /></a>
  <img src="https://img.shields.io/badge/rust-2024-informational?logo=rust" alt="Rust 2024" />
  <img src="https://img.shields.io/badge/status-early%20release-yellow" alt="Status: early release" />
</p>

**Take your coding agent anywhere.**

Self-hosted Messaging connects the agent already running on your machine to Telegram, Slack, Discord, other supported chat apps, or a private browser workspace. Ask it about a project, follow its reported tool activity, and download generated text files without sitting at its terminal. Keep your chosen runtime and host permissions; Messaging adds the chat interface.

![Soulsteads Messaging showing the operations chat, a generated release-notes file, and a collapsed summary of two tool actions](assets/private-workspace-demo.png)

*Private Workspace showing a generated release-notes file and tool activity with demo data.*

Watch the [Telegram-to-done demo](https://github.com/user-attachments/assets/e30302ce-2081-4378-b44b-42ccc40e52e7) to see the chat flow before installing.

## What you can do

- **Get an answer away from your desk.** From Telegram, ask Codex, “What
  changed in the latest release, and is there anything I need to do?” It can
  inspect the project you pointed it at and reply where you asked.
- **Turn project work into something you can share.** In the private web
  workspace, use `/file` to draft a file request, then ask Claude Code to turn
  the latest changes into release notes. Follow its progress and download the
  text file from the reply.
- **Keep personal and team chat separate.** Use the private browser workspace
  for your own project and connect an allowed team channel separately. People
  can ask about the project from the chat app they already use.

You can return to the same direct conversation in the browser without starting
over. That history belongs to the browser workspace, not to your terminal or
other chat apps.

## Get started

[Start with the guided Telegram setup](docs/TELEGRAM.md) · [Try private browser chat without a bot](docs/PRIVATE-WORKSPACE.md#quickstart-private-browser-no-chat-bot) · [Choose a different setup](docs/SETUP.md#find-your-platform)

<a name="homebrew-macos-and-linux"></a><a name="private-workspace-installer-linux"></a>
[Install with Homebrew](docs/install-and-deploy.md#homebrew-macos-and-linux) · [Private Workspace installer](docs/install-and-deploy.md#private-workspace-installer-linux)

### Before you start

- **Bring an agent.** Install and sign in to Claude Code, Codex, OpenCode, Pi,
  GitHub Copilot CLI, or a compatible ACP server first. Messaging is the front
  door, not the model runtime.
- **Pick the path that matches your machine.** The one-command private browser
  workspace below is for x86-64 Linux (glibc 2.39+) with a systemd user
  session. On macOS or ARM64 Linux, install the CLI with Homebrew and follow
  the setup guide; Telegram has a guided setup for Claude Code or Codex on
  Linux or macOS. No Windows package is published.
- **Use a private test first.** Start in a private chat or test channel, allow
  only intended users and channels, and keep tokens in a private environment
  file—not in chat or Git.
- **Prefer help from your agent?** Use
  [ask your agent to set it up](docs/install-and-deploy.md#the-easy-way-ask-your-agent)
  and approve each step before it starts services or changes files outside the
  checkout.

**First success (released v0.7.0):** the installer prints a local Workspace address and
names the access-key file; you open the address, sign in, choose your agent,
send a harmless prompt, and get a reply. For a chat app, success is that same
harmless prompt answered in your private test chat or channel.

On x86-64 Linux (glibc 2.39+) with a systemd user session, install and sign in
to your agent first. [Download and inspect the installer](https://raw.githubusercontent.com/soulsteads/soulsteads-agent-messaging/main/install.sh)
before running it with Bash, or use this quickstart:

```bash
(set -o pipefail; curl -fsSL https://raw.githubusercontent.com/soulsteads/soulsteads-agent-messaging/main/install.sh | bash)
```

If the installer prints an `export PATH` command, run it before using
Messaging by name. It also prints the exact CLI path for future sessions.

## What works with it?

| | Supported |
|---|---|
| Agent runtimes | Claude Code, Codex, OpenCode, Pi, and GitHub Copilot CLI |
| Built-in web chat | [Private Workspace](#web-chat-private-workspace) |
| Chat connectors | Telegram, Matrix, Mattermost, Slack, Discord, and WhatsApp |
| Other runtimes | Compatible [Agent Client Protocol](https://agentclientprotocol.com) (ACP) servers via a custom command |

Connectors are included, not preconfigured. Not every agent and connector
combination has been tested live. See [the setup guide](docs/SETUP.md) for
[Copilot configuration](docs/SETUP.md#github-copilot-cli-native-acp) and
[agent working directories](docs/SETUP.md#how-manual-configuration-works).

<p>
  <img src="assets/diagram.svg" alt="A chat app and a coding agent exchange messages through soulsteads-messaging, which runs on your machine" />
</p>

## Web chat: Private Workspace

Private Workspace is the built-in web chat. Open your configured Workspace URL,
sign in, and choose an agent from the sidebar. Depending on your setup, either
Messaging or your HTTPS proxy handles sign-in. No external chat account is needed.
See [Private Workspace setup](docs/PRIVATE-WORKSPACE.md) to get started.

The separate `/chat` page and website widget are the [retired web chat](docs/WEB.md),
not Private Workspace.

Each agent has one ongoing direct chat;
Messaging creates or resumes the backend session for you. Read Markdown replies,
download generated text files, and follow tool activity. Type `/` for chat
shortcuts, use **Stop** to request cancellation, or respond to supported one-time
approvals when your host enables them.

### Approve a tool action from chat

When your host enables approvals, the agent can pause and show the exact command it wants to run. You can deny the request or approve it once without leaving the conversation.

![Desktop Messaging conversation with the operations agent waiting for a decision on cargo test --locked, with Deny and Approve once buttons](assets/private-workspace-approval.png)

## Know before you connect

> [!CAUTION]
> **Your agent keeps its machine permissions.** This bridge is not a sandbox. Use
> an account and workspace you are comfortable giving the agent access to.

| Topic | What to know |
|---|---|
| 🔓 **Privacy** | Telegram is not an end-to-end-encrypted connection to your machine. Do not send sensitive information through it. |
| ✋ **Approvals** | Prompts do not cover every tool. With Telegram interactive permissions enabled, supported shell commands can ask for approval; tools already allowed by the agent may run without another prompt. |
| 🛑 **`/cancel`** | Not a kill switch. In the known Codex cancellation case, a shell process can keep running. Unattended remote command execution is not qualified. |
| 🔐 **Matrix encryption** | Encrypted replies are not yet qualified for interoperability. |
| 🧵 **Sessions** | Chat sessions are separate from your terminal session; terminal history is not transferred. |

## Check a gateway before starting

On the published v0.7.0 release, run `soulsteads-messaging --check-config --config /path/to/gateway.json`. This checks configuration, not live startup readiness. It does not replace a startup or first-reply test.

For builds that list `--check-startup` in `soulsteads-messaging --help` (including current source builds), run `soulsteads-messaging --check-startup --config /path/to/gateway.json` as the same user and in the same image or environment used for `--serve`. It checks local prerequisites, including the gateway state lock, bridge session store, Workspace login verifier, connector settings, and default ACP executable. It does not spawn adapters, contact chat services, bind listeners, or check provider login or Matrix SDK database migrations. For a gateway that is already running on that state directory, use `--check-config` instead; that mode does not acquire the gateway state lock.

Builds with startup diagnostics report fixed phase and category labels, with a platform label for connector failures. For example, `phase=state category=gateway-in-use` means another process holds the state lock. Stop that process before retrying a cutover.

## More documentation

[Setup and deployment](docs/install-and-deploy.md) · [Operate, upgrade, and remove](docs/MANUAL-SERVICE.md#operate-upgrade-and-remove) · [All guides](docs/guide.md)

<a name="release-downloads"></a><a name="the-easy-way-ask-your-agent"></a>
[Release downloads](docs/RELEASES.md) · [Ask your agent to help set it up](docs/install-and-deploy.md#the-easy-way-ask-your-agent)

## License

Licensed under the [Apache License 2.0](LICENSE).

Part of [Soulsteads](https://github.com/soulsteads), team agent infrastructure — see the [full lineup](https://github.com/soulsteads/soulsteads#what-you-can-do).
