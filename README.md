# Soulsteads Agent Messaging

![Agent Messaging — Take your agent into chat.](assets/masthead.svg)

**[Get started](#get-started) · [Private Workspace](docs/PRIVATE-WORKSPACE.md) · [All guides](docs/guide.md)**

<p>
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-Apache%202.0-blue" alt="License: Apache 2.0" /></a>
  <a href="https://github.com/soulsteads/soulsteads-agent-messaging/actions/workflows/rust.yml"><img src="https://github.com/soulsteads/soulsteads-agent-messaging/actions/workflows/rust.yml/badge.svg?branch=main" alt="GitHub Actions checks" /></a>
  <a href="https://github.com/soulsteads/soulsteads-agent-messaging/releases/latest"><img src="https://img.shields.io/github/v/release/soulsteads/soulsteads-agent-messaging" alt="Latest GitHub release" /></a>
  <img src="https://img.shields.io/badge/rust-2024-informational?logo=rust" alt="Rust 2024" />
  <img src="https://img.shields.io/badge/status-early%20release-yellow" alt="Status: early release" />
</p>

A self-hosted Rust bridge for chatting with **Claude Code, Codex, OpenCode, Pi,
or GitHub Copilot CLI**. It connects the agent you already run to chat; it isn’t
an agent runtime or a workflow scheduler.

## Get started

| I want to… | Start here |
|---|---|
| Install only the Messaging CLI | [Homebrew (macOS and Linux)](#homebrew-macos-and-linux) |
| Get a first reply with a guided installer | [Telegram with Claude Code or Codex](docs/TELEGRAM.md) on Linux or macOS |
| Connect a different chat app or agent | [Setup and platform guides](docs/SETUP.md#find-your-platform) |
| Set up private browser chat without a chat bot | [Private Workspace installer (Linux)](#private-workspace-installer-linux) |
| Deploy with Docker or Podman | [Container deployment](docs/containers.md) |

Install and sign in to your agent first. Each connector needs its own setup and
credentials. For a first test, use a private chat or test channel and keep tokens
in an environment file, not in chat or Git.

### Homebrew (macOS and Linux)

With [Homebrew](https://brew.sh/) installed, run this on Apple Silicon or Intel
macOS, or on x86-64 Linux with system glibc 2.39 or newer:

```sh
brew tap soulsteads/messaging https://github.com/soulsteads/soulsteads-agent-messaging.git && brew install soulsteads/messaging/soulsteads-agent-messaging
```

Run `soulsteads-messaging --help` to check the installation. Homebrew installs
the CLI and its license notices; it does not configure connectors, set
credentials, or start the gateway. See the [setup guide](docs/SETUP.md) for those steps.

### Private Workspace installer (Linux)

On x86-64 Linux with glibc 2.39 or newer and a systemd user session, run this
in Bash as your normal user. The command fetches
[`install.sh` from `main`](https://raw.githubusercontent.com/soulsteads/soulsteads-agent-messaging/main/install.sh).
To run the exact copy you review, download it first, review it, then run
`bash install.sh` instead.

```bash
(set -o pipefail; curl -fsSL https://raw.githubusercontent.com/soulsteads/soulsteads-agent-messaging/main/install.sh | bash)
```

The script uses a compatible Messaging binary on `PATH`, or downloads and
checks the latest stable Linux release. Then it sets up private browser chat
on `127.0.0.1:8787` using your installed agent, without configuring a chat bot.
See the [Private Workspace guide](docs/PRIVATE-WORKSPACE.md#quickstart-private-browser-no-chat-bot)
for sign-in and setup without systemd.

## Check a gateway before starting

Run `soulsteads-messaging --check-startup --config /path/to/gateway.json` as the same user and in the same image or environment used for `--serve`. It checks local prerequisites, including the gateway state lock, bridge session store, Workspace login verifier, connector settings, and default ACP executable. It does not spawn adapters, contact chat services, bind listeners, or check provider login or Matrix SDK database migrations. For a gateway that is already running on that state directory, use `--check-config` instead; that mode does not acquire the gateway state lock.

Startup errors report fixed phase and category labels, with a platform label for connector failures. For example, `phase=state category=gateway-in-use` means another process holds the state lock. Stop that process before retrying a cutover.

## What works with it?

| | Supported |
|---|---|
| Agent runtimes | Claude Code, Codex, OpenCode, Pi, and GitHub Copilot CLI |
| Chat connectors | Telegram, Matrix, Mattermost, Slack, Discord, WhatsApp, and the built-in web interface |
| Other runtimes | Compatible [Agent Client Protocol](https://agentclientprotocol.com) (ACP) servers via a custom command |

Connectors are included, not preconfigured. Not every agent and connector
combination has been tested live. See [the setup guide](docs/SETUP.md) for
[Copilot configuration](docs/SETUP.md#github-copilot-cli-native-acp) and
[agent working directories](docs/SETUP.md#how-manual-configuration-works).

<p>
  <img src="assets/diagram.svg" alt="A chat app and a coding agent exchange messages through soulsteads-messaging, which runs on your machine" />
</p>

## Private Messaging web UI

Open the [private browser workspace](docs/PRIVATE-WORKSPACE.md), choose an agent
from the sidebar, and send a message. Each agent has one ongoing direct chat;
Messaging creates or resumes the backend session for you. Read Markdown replies,
download generated text files, and follow tool activity. Type `/` for chat
shortcuts, use **Stop** to request cancellation, or respond to supported one-time
approvals when your host enables them. The screenshot shows the workspace with demo data.

![Soulsteads Messaging showing the operations chat, a generated release-notes file, and a collapsed summary of two tool actions](assets/private-workspace-demo.png)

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

## More documentation

- **Operate:** [Manual user service](docs/MANUAL-SERVICE.md) · [Multi-agent gateway](docs/SETUP.md#run-multiple-agents-in-one-gateway) · [Configuration defaults](src/defaults.json) · [Environment variables](.env.example)
- **Understand:** [Architecture](docs/ARCHITECTURE.md) · [Optional local agent tools](docs/AGENT-TOOLS.md) · [API qualification](docs/API-QUALIFICATION.md) · [Hindsight memory](docs/HINDSIGHT.md)
- **Contribute:** [Build and test](CONTRIBUTING.md#development-checks) · [Connector test layout](CONTRIBUTING.md#connector-code-and-tests) · [Debian packaging](CONTRIBUTING.md#debian-package)

**Upgrading?** Before restarting an enabled remote connector, configure
`allowedUsers` or explicitly opt in to `allowAllUsers`. See
[manual configuration](docs/SETUP.md#how-manual-configuration-works).

## Release downloads

See the [release guide](docs/RELEASES.md) for Linux and macOS downloads,
checksums, and packaging details.

## The easy way: ask your agent

Paste this into an agent that can run local commands. Only Telegram has a guided
installer; other connectors use the manual guide.

```text
Set up Soulsteads Agent Messaging so I can talk to you from my chat app.

1. Clone the main branch of the public Soulsteads Agent Messaging repository
   I shared, unless you are already inside that checkout.
2. Read README.md and docs/SETUP.md, and use the setup-soulsteads-messaging
   skill if you have it.
3. Ask me which chat app to use (Telegram has a guided setup) and which agent
   to connect.
4. Build it, configure it, and install it as a service. Ask me before you start
   the service or change anything outside the checkout.
5. Never ask me to paste a token into chat. Tell me where to save it in a
   private file, then read it from there.
6. Finish by telling me what to send from my chat app to check it works.
```

## License

Licensed under the [Apache License 2.0](LICENSE).
