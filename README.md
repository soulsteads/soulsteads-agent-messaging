<p align="center">
  <img src="assets/banner.svg" alt="Soulsteads Agent Messaging" width="720" />
</p>

<p align="center">
  <strong>Talk to your coding agent from your chat app.</strong><br/>
  Talk to Claude Code, Codex, OpenCode, Pi, or GitHub Copilot from the messaging app you already use.
</p>

<p align="center">
  <a href="./LICENSE"><img src="https://img.shields.io/badge/license-Apache%202.0-blue" alt="License: Apache 2.0" /></a>
  <a href="https://github.com/soulsteads/soulsteads-agent-messaging/actions/workflows/rust.yml"><img src="https://github.com/soulsteads/soulsteads-agent-messaging/actions/workflows/rust.yml/badge.svg?branch=main" alt="GitHub Actions checks" /></a>
  <a href="https://github.com/soulsteads/soulsteads-agent-messaging/releases/latest"><img src="https://img.shields.io/github/v/release/soulsteads/soulsteads-agent-messaging" alt="Latest GitHub release" /></a>
  <img src="https://img.shields.io/badge/rust-2024-informational?logo=rust" alt="Rust 2024" />
  <img src="https://img.shields.io/badge/status-early%20release-yellow" alt="Status: early release" />
</p>

---

# Soulsteads Agent Messaging

Connect Claude Code, Codex, OpenCode, Pi, or GitHub Copilot to the messaging app you already use.

Soulsteads Agent Messaging is the chat and bridge layer for an **existing agent runtime**. It is not a new runtime or a workflow engine; it connects chat to the agent you already run.

## Check a gateway before starting

Run `soulsteads-messaging --check-startup --config /path/to/gateway.json` as the same user and in the same image or environment used for `--serve`. It checks local prerequisites, including the gateway state lock, bridge session store, and default ACP executable. It does not spawn adapters, contact chat services, bind listeners, or check provider login or Matrix SDK database migrations. For a gateway that is already running on that state directory, use `--check-config` instead; that mode does not acquire the gateway state lock.

Startup errors report fixed phase and category labels, with a platform label for connector failures. For example, `phase=state category=gateway-in-use` means another process holds the state lock. Stop that process before retrying a cutover.

## What you can do

- Send requests to supported coding agents from your messaging app.
- Keep conversation and agent access under your control with a self-hosted bridge.
- Use the private web workspace when you want a browser-based chat interface.

**Messaging connects chat to an agent you already run.** It does not replace your coding agent or run scheduled workflows. Choose the guide for your chat platform, or start with the private web workspace.

## Try it

- **Connect an existing agent runtime to a chat platform:** follow the [setup guide](docs/SETUP.md).
- **Use the browser-based private workspace:** follow the [private workspace guide](docs/PRIVATE-WORKSPACE.md).

## Guides

- [Setup and platform guides](docs/SETUP.md)
- [Private workspace](docs/PRIVATE-WORKSPACE.md)
- [Architecture](docs/ARCHITECTURE.md)
- [Agent tools and API](docs/AGENT-TOOLS.md)

## Why this bridge?

The bridge runs on your machine and connects your messages to the agent you
choose, using your own chat account and the agent you already have signed in.
For a first setup, use Telegram with Claude Code or Codex on Linux or macOS. You
need Git, Rust/Cargo, Python 3.11+, a user login session, and a dedicated Telegram bot.

<p align="center">
  <img src="assets/diagram.svg" alt="A chat app and a coding agent exchange messages through soulsteads-messaging, which runs on your machine" />
</p>

---

## What works with it?

| | Supported |
|---|---|
| 🤖 **Agents** | Claude Code, OpenAI Codex, OpenCode, Pi, and GitHub Copilot CLI (native ACP) |
| 💬 **Chat** | Telegram, Matrix, Mattermost, Slack, Discord, WhatsApp, and the built-in web interface |
| 🔌 **Other agents** | Any compatible [Agent Client Protocol](https://agentclientprotocol.com) (ACP) server, via a custom command |

> [!NOTE]
> **Only Telegram has a guided setup, for Claude Code or Codex on Linux and macOS.**
> Other platforms and agents need manual configuration. Connectors are included,
> not preconfigured; each needs its own credentials. This is an early
> release, not a promise that every combination has been tested live.

**Optional local agent tools:** With the `agent-network` build feature and an
explicit runtime opt-in, a configured Codex or OpenCode conversation can list permitted peers
and ask an already-attached agent a question. This is a bounded local exchange,
not a remote agent network or queued-delivery service. Direct peer prompts include
an authenticated sender/recipient context envelope; request text is retained as
escaped peer data labelled separately from operator/system instructions. The envelope is
context, not a security sandbox, and the existing 64 KiB request limit is unchanged.
See [local agent tools](docs/AGENT-TOOLS.md) and [API qualification limits](docs/API-QUALIFICATION.md).

---

## Get started

Prefer Docker or Podman? See the [container deployment guide](docs/containers.md).

### The easy way: ask your agent

Setting this up is a conversation, not a project. Open Claude Code, Codex,
OpenCode, Pi, GitHub Copilot, or any agent that can run commands, paste the prompt below, and
answer its questions. Your agent builds the bridge, writes the configuration and
installs the service; you only supply the bot token, in a private file.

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

Your agent still needs permission to run commands, and only Telegram can be set
up this way end to end. For the other platforms it follows the manual steps in
the setup guide.

### Or set it up yourself

Setup for every platform is in the **[setup guide](docs/SETUP.md)**.

| Platform | How to set it up |
|---|---|
| Telegram | [Guided setup](docs/TELEGRAM.md) for Claude Code or Codex on Linux and macOS |
| Matrix | [Account, configuration, and user-service walkthrough](docs/MATRIX.md) |
| Mattermost | [Bot, configuration, and user-service walkthrough](docs/MATTERMOST.md) |
| Slack | [Socket Mode setup](docs/SLACK.md); DMs, mentions, and threaded replies |
| Discord | [Manual setup](docs/DISCORD.md) |
| WhatsApp | [Manual setup](docs/WHATSAPP.md) |
| Web chat and widget | [Manual setup](docs/WEB.md) |
| Private browser workspace | [Single-owner setup](docs/PRIVATE-WORKSPACE.md) |

One service can [run several connectors for one agent](docs/MANUAL-SERVICE.md#multiple-connectors-one-agent)
or [bind different chat accounts to different agents](docs/SETUP.md#run-multiple-agents-in-one-gateway).
In both cases, each connector keeps its own credentials and conversation bindings.

Credentials go in an environment file; [`.env.example`](.env.example) lists every
variable the bridge reads.

**Upgrading?** Before restarting an enabled remote connector, set `allowedUsers`
to the platform IDs you want to admit. An empty list now fails configuration
validation unless you explicitly enable `allowAllUsers`. See the
[setup guide](docs/SETUP.md#how-manual-configuration-works).

### Private Messaging web UI

Open the [private browser workspace](docs/PRIVATE-WORKSPACE.md), choose an agent
from the sidebar, and send a message. Each agent has one ongoing direct chat;
Messaging creates or resumes the backend session for you. Read Markdown replies,
download generated text files, and follow tool activity. Type `/` for chat
shortcuts, use **Stop** to request cancellation, or respond to supported one-time
approvals when your host enables them. The screenshot shows the workspace with demo data.

![Soulsteads Messaging showing the operations chat, a generated release-notes file, and a collapsed summary of two tool actions](assets/private-workspace-demo.png)

### Use a preconfigured agent directory

If your agent already has a working directory with its normal instructions and
configuration, select a runtime and set `acp.agentHome` to that existing absolute
or `~/…` path. New sessions run there directly instead of receiving copied profile
files:

```json
{
  "acp": {
    "defaultBackend": "codex",
    "agentHome": "~/.soulsteads/agents/helper"
  }
}
```

See the [setup guide](docs/SETUP.md#how-manual-configuration-works) for backend
overrides, validation, and migration behavior.

### GitHub Copilot through ACP

Install [GitHub Copilot CLI](https://docs.github.com/en/copilot/how-tos/copilot-cli)
and run `copilot login` as the user running the bridge. Select it with:

```json
{"acp": {"defaultBackend": "copilot"}}
```

The bridge launches `copilot --acp --stdio` directly, using Copilot's native
[ACP server](https://docs.github.com/en/copilot/reference/acp-server). No separate
adapter package is needed. Setup is manual; see [Copilot configuration and
live checks](docs/SETUP.md#github-copilot-cli-native-acp) for authentication,
permissions, and qualification limits.

---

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

---

## Development checks

Run `cargo build --locked` and `cargo test --locked` for the self-contained Rust
build and test suite used by public CI. Tests that execute the historical
TypeScript implementation require a separately supplied reference and Bun;
see [reference conformance tests](tests/reference/README.md) for the explicit
`reference-conformance` opt-in. No private reference checkout is needed for the
default tests.

For the optional in-process agent-request API and its test coverage and
limitations, see [API qualification](docs/API-QUALIFICATION.md).

Connector implementations live under `src/connectors/`; Matrix-specific modules
are grouped under `src/connectors/matrix/`. Connector unit-test bodies live under
`tests/connectors/` and are included as test-only modules so they can exercise
private helpers without expanding the production API. They run with `cargo test
--locked --lib`; the other root-level test files remain integration tests.

## More documentation

| Guide | Covers |
|---|---|
| [Architecture](docs/ARCHITECTURE.md) | Components, message lifecycle, session boundaries |
| [Setup guide](docs/SETUP.md) | Every platform, service commands, troubleshooting |
| [Multi-agent gateway](docs/SETUP.md#run-multiple-agents-in-one-gateway) | Bind different chat accounts to different agents in one process |
| [Manual user service](docs/MANUAL-SERVICE.md) | Matrix/Mattermost installation, optional Agent Home boundary, upgrades and recovery |
| [Configuration defaults](src/defaults.json) | Every available option |
| [Hindsight memory](docs/HINDSIGHT.md) | Give Claude Code, Codex, OpenCode or Pi long-term memory |

Run `./target/release/soulsteads-messaging --help` for command-line options.

---

## Debian package

Build an amd64 `.deb` from a Git checkout on Debian 13 or Ubuntu 24.04. Install
`build-essential`, `binutils`, `pkg-config`, `cmake`, `libssl-dev`, `dpkg`,
`python3` (3.11 or newer), and Rust 1.100.0 via `rustup`.

```sh
scripts/build-deb.sh dist/debian
```

The package installs `soulsteads-messaging` under `/usr/bin` and preserves the release
license and dependency notices. Install it with `sudo apt install ./dist/debian/*.deb`
from the checkout. Installation does not create or start a service. A build
reflects the build host’s library ABI; use one of the stated distributions for
portable artifacts. The release workflow also builds a downloadable test `.deb`
on pull requests or manual runs, without attaching it to a GitHub Release.

## License

Licensed under the [Apache License 2.0](LICENSE).
