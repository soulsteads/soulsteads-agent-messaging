# Agent Messaging overview

Reach an agent you already use from a private browser chat or a chat app.
Start with the kind of conversation you want, then connect only the parts that
serve it. The [README](../README.md) is the short introduction; this page
explains what to check before connecting and what persists when you return.

For installation choose [Install and deploy](install-and-deploy.md); for a
particular chat app choose [Setup](SETUP.md#find-your-platform). The current
source guides include capabilities beyond the published [v0.7.0 guides](https://github.com/soulsteads/soulsteads-agent-messaging/tree/v0.7.0/docs).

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

## Before you start

- **Bring an agent.** Install and sign in to Claude Code, Codex, OpenCode, Pi,
  GitHub Copilot CLI, or a compatible ACP server first. Messaging is the front
  door, not the model runtime.
- **Pick the path that matches your machine.** The one-command private browser
  workspace is for x86-64 Linux (glibc 2.39+) with a systemd user
  session. On macOS or ARM64 Linux, install the CLI with Homebrew and follow
  the setup guide; Telegram has a guided setup for Claude Code or Codex on
  Linux or macOS. No Windows package is published.
- **Use a private test first.** Start in a private chat or test channel, allow
  only intended users and channels, and keep tokens in a private environment
  file—not in chat or Git.
- **Prefer help from your agent?** Use
  [ask your agent to set it up](install-and-deploy.md#the-easy-way-ask-your-agent)
  and approve each step before it starts services or changes files outside the
  checkout.

Success looks like this: the installer prints a local Workspace address and
names the access-key file; you open the address, sign in, choose your agent,
send a harmless prompt, and get a reply. For a chat app, success is that same
harmless prompt answered in your private test chat or channel.

If the installer prints an `export PATH` command, run it before using
Messaging by name. It also prints the exact CLI path for future sessions.

## What works with it

| | Supported |
|---|---|
| Agent runtimes | Claude Code, Codex, OpenCode, Pi, GitHub Copilot CLI, and the opt-in Soulsteads Harness |
| Built-in web chat | [Private Workspace](#web-chat-private-workspace) |
| Chat connectors | Telegram, Matrix, Mattermost, Slack, Discord, and WhatsApp |
| Other runtimes | Compatible [Agent Client Protocol](https://agentclientprotocol.com) (ACP) servers via a custom command |

Connectors are included, not preconfigured. Not every agent and connector
combination has been tested live. See [the setup guide](SETUP.md) for
[Copilot configuration](SETUP.md#github-copilot-cli-native-acp) and
[agent working directories](SETUP.md#how-manual-configuration-works).

## Web chat: Private Workspace

Private Workspace is the built-in web chat. Open your configured Workspace URL,
sign in, and choose an agent from the sidebar. Depending on your setup, either
Messaging or your HTTPS proxy handles sign-in. No external chat account is needed.
See [Private Workspace setup](PRIVATE-WORKSPACE.md) to get started.

The separate `/chat` page and website widget are the [retired web chat](WEB.md),
not Private Workspace.

Each agent has one ongoing direct chat;
Messaging creates or resumes the backend session for you. Read Markdown replies,
download generated text files, and follow tool activity. Type `/` for chat
shortcuts, use **Stop** to request cancellation, or respond to supported one-time
approvals when your host enables them. The screenshot shows the workspace with demo data.

![Soulsteads Messaging showing the operations chat, a generated release-notes file, and a collapsed summary of two tool actions](../assets/private-workspace-demo.png)

### Approve a tool action from chat

When your host enables approvals, the agent can pause and show the exact command it wants to run. You can deny the request or approve it once without leaving the conversation.

![Desktop Messaging conversation with the operations agent waiting for a decision on cargo test --locked, with Deny and Approve once buttons](../assets/private-workspace-approval.png)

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
