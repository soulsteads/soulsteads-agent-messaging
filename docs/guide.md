# Agent Messaging guides

**[Agent Messaging](../README.md)**  /  [Start here](../README.md#get-started)

## Connect your first conversation

- [Setup](SETUP.md)
- [Private Messaging workspace](PRIVATE-WORKSPACE.md)
- [Migrate from the retired web widget](WEB.md)
- [Run Matrix or Mattermost as a user service](MANUAL-SERVICE.md)

## Connections and reference

- [Local agent tools](AGENT-TOOLS.md)
- [Connect Discord to an agent](DISCORD.md)
- [Give your agent long-term memory with Hindsight](HINDSIGHT.md)
- [Connect Matrix to an agent](MATRIX.md)
- [Connect Mattermost to an agent](MATTERMOST.md)
- [Review Skillstore proposals in Telegram](SKILL-REVIEWS.md)
- [Connect Slack to an agent](SLACK.md)
- [Connect Telegram to an agent](TELEGRAM.md)
- [Connect WhatsApp to an agent](WHATSAPP.md)
- [Run Agent Messaging in a container](containers.md)

## Carry context when switching backends

The explicit context-handoff command is available by default in eligible private
conversations: exactly one allowed user and the isolated scope below. No context
is transferred by ordinary backend selection or without `/backend NAME --carry`.
Set `backendContextHandoff` to `false` in the specific `telegram`, `matrix`,
`mattermost`, `slack`, `discord`, or `whatsapp` configuration section to disable
this command and its in-memory excerpts. This does not change who may use the bot
or register new app commands.

| Chat app | Scope |
| --- | --- |
| Matrix and Mattermost | Same thread; `threadIsolation: true` is required. |
| Slack | Same thread or an unthreaded DM; `threadIsolation: true` is required. |
| Telegram | Same topic or non-topic chat; `threadIsolation: true` is required. |
| Discord | Same channel ID; a Discord thread has its own channel ID. |
| WhatsApp | Same chat, including the linked account's self-chat. |

After a completed text turn, send `/backend NAME --carry` as an ordinary chat
message, addressed to the bot as usual (for example, `!oc /backend codex --carry`
if `!oc` is your trigger). Where the app reserves slash commands, use the
trigger before the command so the chat app sends it as ordinary text. Then send
your next plain-text prompt in the same conversation. The switch command does
not launch the target; the next prompt starts a fresh session in the same
workspace with bounded excerpts from recent completed user and assistant text.
Your old backend stays selected unless the fresh target completes a usable text reply.
If the target already has a saved session, handoff refuses to replace it; use
ordinary `/backend NAME` to reopen that history.
If a message arrives while the queue confirmation is still being delivered and
the bot reports it did not run, send it again after the confirmation settles.

Review which providers may receive those excerpts before requesting a handoff. No
attachments, tool calls or results, approvals, or private reasoning are carried.
The queue and excerpts are kept in memory and do not survive a restart. Reloading
or choosing another saved session cancels a queued handoff with a notice. Send
`/cancel` (addressed as usual) to stop a queued or starting handoff. A cancellation
cannot retract text already sent to the target. The prior native session is not
deleted. Ordinary `/backend NAME` is unchanged. OpenCode profile-copy mode and
targets with Agent Messaging peer tools are not supported by this option. The
[Private Workspace](PRIVATE-WORKSPACE.md) has its own backend-switch flow.

## Architecture and verification

- [API qualification boundaries](API-QUALIFICATION.md)
- [Architecture](ARCHITECTURE.md)
- [Release downloads](RELEASES.md)
- [TypeScript conformance reference](../tests/reference/README.md)
