# Connect Discord to an agent

**[Agent Messaging](../README.md)**  /  [All guides](guide.md)

Follow [shared setup](SETUP.md#before-you-start) to install Soulsteads Messaging and configure an agent backend.

Start with a dedicated bot in a test server/channel you control. Your first
successful setup is one permitted message and an actual reply:
[create the bot](#create-and-invite-the-bot-in-discord),
[configure Messaging](#configure-soulsteads), and [verify a first reply](#verify-a-first-reply).
Only then consider native commands or the model picker. If the bot stays silent,
see [diagnostics](#diagnose-a-bot-that-stays-offline).

## Create and invite the bot in Discord

1. In the [Discord Developer Portal](https://discord.com/developers/applications),
   select **New Application** and name it.
2. Open **Bot → Privileged Gateway Intents**. Turn on **Message Content Intent** and
   save. Under **Token**, use **Reset Token** if you need to generate a token. Resetting
   an existing token invalidates it. Store the new token privately as
   `DISCORD_BOT_TOKEN`.
3. Open **Installation** and enable **Guild Install**. Under **Default Install Settings
   → Guild Install**, add the `bot` scope. Grant **View Channels** and **Send Messages**
   in your test channel. Grant **Read Message History** to let the bot reply to
   the original message, and **Attach Files** to send generated files or images.
   Grant **Send Messages in Threads** only if you use threads.
   Don't grant Administrator.
4. Under **Installation → Install Link**, select **Discord Provided Link** and open it
   to add the bot to your test server. Approve the install as a user with permission to
   manage that server. Check the channel's permission overrides if the bot still can't
   see or send to it.
5. In the Discord client, open **User Settings → Advanced**, turn on **Developer Mode**,
   then right-click your account in the server member list and select **Copy User ID**.

## Configure Soulsteads

Set `DISCORD_BOT_TOKEN` in the environment that starts the bridge and merge this block into `soulsteads-messaging.json`:

```json
{
  "discord": {
    "enabled": true,
    "allowedUsers": ["REPLACE_WITH_YOUR_USER_ID"],
    "allowedChannels": ["REPLACE_WITH_YOUR_CHANNEL_ID"]
  }
}
```

Use **Copy Channel ID** with Discord Developer Mode enabled. When
`allowedChannels` is present, only the listed server channel IDs are accepted.
Threads have their own IDs: explicitly list each thread you want to use.
Listing a parent channel does not admit its threads. DMs are not accepted
when this policy is configured. An empty list blocks all Discord ingress;
omit the field to keep the previous channel and DM behavior. Use quoted
numeric IDs, not names or JSON numbers. The channel rule is an additional
restriction and does not bypass `allowedUsers` or grant Discord permissions.

## Verify a first reply

Run `soulsteads-messaging --check-config` from the same project directory first.
It checks that the effective project environment contains a non-blank
`DISCORD_BOT_TOKEN` without connecting to Discord or printing the token. A token
in the JSON configuration does not replace this environment variable.

Start the bridge. From the allowed Discord account, send `!oc Reply with OK.`
in your test channel (replace `!oc` if you set a different `trigger`). You can
also send the same trigger-prefixed message in a DM to the bot if
`allowedChannels` is omitted. A plain DM is ignored. Look for an agent reply; seeing the bot online is not enough.

- **Bridge won't start:** Check that the bridge process has `DISCORD_BOT_TOKEN`.
- **Online but silent in a channel:** Check Message Content Intent, channel permissions,
  including **Read Message History** for replies, the trigger, and the sender's
  numeric ID in `discord.allowedUsers`.
- **Can't DM the bot:** An explicit `allowedChannels` policy disables DMs.
  If it is omitted, check your Discord DM settings.

## Find commands in a conversation

In a channel or thread that the bot can already answer in, mention it with
`!help` (for example, `@YourBot !help`). The reply lists plain-text forms
such as `!status`, `!bridge-config`, and `!model`. These are ordinary
messages, not Discord application commands, and do not install or replace
anything in a server's slash menu.

Send commands without attachments. Captions on messages with files are
ordinary prompts, not controls; Discord file contents are not downloaded.

## Use native `/messaging_help` in a provisioned server

Plain-text commands need no additional setup. For a native entry in Discord’s
slash menu, an operator can provision a **guild-scoped chat-input command**
called `messaging_help`, with no options, for the bot's existing Discord
application. Keep the command's Discord integration permissions aligned with
who should see it. Do not register it globally. Leave **Interactions Endpoint
URL** unset for this application if it already uses Gateway delivery;
Discord delivers interactions to either that endpoint or the Gateway, not both.
Agent Messaging does not change either setting or register commands itself.

Add the exact IDs from that registration to the existing `discord` block and
restart Agent Messaging:

```json
"nativeHelp": {
  "applicationId": "111111111111111111",
  "guildId": "222222222222222222",
  "commandId": "333333333333333333"
}
```

This requires a nonempty `discord.allowedChannels` list. Both the guild where
the command was registered and the guild where it was invoked must match the
binding, as must the app and command IDs. The physical channel or thread and
sender must pass the existing access rules. The command sends a private help reply to its invoker;
it cannot open an ACP session, select a model, or approve a tool. Removing
`nativeHelp` and restarting stops replies, but leaves Discord's registered
command untouched. In-conversation `!help` remains available.

To verify with the official client, invoke `/messaging_help` in an allowed
channel and check that its reply is visible only to the invoker. Then verify
it produces no Agent Messaging reply in a channel or for a sender excluded
by the local policy. The automated Gateway replay does not certify this
client behavior.

## Choose a model privately with `/messaging_model`

To enable a native picker, provision a separate **guild-scoped chat-input command**
named `messaging_model`, with no options, for the same Gateway-delivered application.
Set its exact registration IDs in the `discord` block and restart Agent Messaging:

```json
"nativeModel": {
  "applicationId": "111111111111111111",
  "guildId": "222222222222222222",
  "commandId": "444444444444444444"
}
```

This is optional and independent of `nativeHelp`. It uses the existing bot identity,
Gateway connection, and user and channel allowlists. It does not register a command,
change permissions, or enable an HTTP interactions listener. It refuses global
registrations and DMs, and requires a nonempty `allowedChannels` list. List the
actual thread ID if you want the picker there; the parent channel is not a substitute.

The requester sees model choices only if that channel or thread already has a live
session with a model catalog. Opening the picker does not start a session or send
a prompt. A selection is applied only to that session. The picker is private,
expires after two minutes, and reports the result privately. Run `/messaging_model`
again to check the current choice. The existing addressed `!model` text control
remains available. Removing `nativeModel` disables the picker on restart without
removing the command from Discord.

## Diagnose a bot that stays offline

A running bridge process and a successful REST identity check do not mean
the Discord Gateway session is ready. Look for `Discord Gateway: READY`
(or `RESUMED`) in the bridge log. Before that, the log distinguishes discovery
HTTP status, WebSocket upgrade, and whether HELLO led to IDENTIFY or RESUME.
Failed attempts report the stage and, when available, the HTTP upgrade status,
WebSocket close code, or a missed heartbeat ACK. These diagnostics do not
include the bot token, URLs, server response bodies, close reason text, or chat
content.

For a local end-to-end smoke test, start a fresh loopback [Fauxcord](https://github.com/tomacheese/fauxcord/tree/435ffcc474398225a4cdf9ab80dc76760c8c4bff)
instance with `BASE_URL` pointing to that same loopback server, then run:

```sh
SOULSTEADS_FAUXCORD_URL=http://127.0.0.1:41978 cargo test --locked \
  --test socket_lifecycle native_discord_replies_to_fauxcord_human_message \
  -- --ignored --nocapture
```

The test creates its own fixture users and checks for a bot reply via the real
connector. Use a disposable simulator database; no live account is needed.
