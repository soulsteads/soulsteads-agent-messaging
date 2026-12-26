# Connect Telegram to an agent

**[Agent Messaging](../README.md)**  /  [All guides](guide.md)

Follow [shared setup](SETUP.md#before-you-start) to install Soulsteads Messaging and configure an agent backend.

Choose the path that matches your installation: [configure an existing bridge](#configure-an-existing-bridge)
or use the [guided installation](#guided-installation) for a new instance.
Start with a dedicated bot and a permitted direct chat. A saved token is not
proof of polling or delivery; confirm the [first message](#4-send-a-message)
before enabling more chat traffic.

## Create the bot in Telegram

1. Open the official [@BotFather](https://t.me/BotFather) account. Send `/newbot`, then
   choose a display name and username as prompted.
2. Set `TELEGRAM_BOT_TOKEN` in the bridge's environment to the token BotFather returns.
   Treat the token like a password. Don't give it to a bot or site that offers to
   identify your account.
3. Open your new bot from the link BotFather provides and select **Start**. Begin with a
   direct message so group privacy rules don't affect the test.

## Configure an existing bridge

For a fresh install, skip to [guided installation](#guided-installation).
If the bridge is already installed, merge this block into `soulsteads-messaging.json`, using your numeric Telegram user ID, not your username or a group chat ID. In Telegram Desktop, open a chat's menu and choose **Export chat history**,
then choose JSON. Find one of your own messages in the export and read its
`from_id`. For example, use `123456` for `user123456`.

```json
{
  "telegram": {
    "enabled": true,
    "allowedUsers": ["REPLACE_WITH_YOUR_USER_ID"]
  }
}
```

Start the bridge and send `/status` in the bot's direct chat. A status reply
checks that the bot can receive and answer your messages, not the agent backend.
Then send `Reply with OK.` and check for an agent reply.

If the bot is silent, check the token and user ID, and confirm no other gateway
is polling with the same token. This connector uses polling; don't share the
token with a webhook-based integration. For groups, add the bot to a test group
and send a command or mention first. Telegram's
[privacy mode](https://core.telegram.org/bots/features#privacy-mode) may hide
ordinary group messages.

## Guided installation

The guided setup prepares a new bridge on Linux or macOS using Claude Code or
Codex and configures the local user service.

**You need:**

- Python 3.11+, Git, Rust/Cargo, and a Linux systemd user session or macOS login session
- Claude Code or Codex installed and signed in as the user running the bridge
- A **dedicated Telegram bot** and its token. Do not share the bot with another app.
- Your numeric Telegram user ID. Only the account you allow can use this setup.
- A private file containing `TELEGRAM_BOT_TOKEN`, stored outside this repository with
  permissions `0600`

The token lets the bridge control the bot. Keep it out of Git, screenshots, chat,
and command arguments. Starting the bridge removes the bot's existing webhook
and uses long polling instead; another app using that bot will conflict.

Run these commands from this repository's directory.

### 1. Build the bridge

```sh
mkdir -p .build-tmp
cargo build --release --locked --no-default-features --bin soulsteads-messaging
```

This builds what the Telegram setup needs. It does not include the Matrix or
WhatsApp SDKs.

### 2. Save your bot token privately

Create a file **outside this checkout**, readable only by you (`chmod 600`), with:

```dotenv
TELEGRAM_BOT_TOKEN=your_bot_token
```

> [!WARNING]
> Do not put the real token in chat, Git, or command arguments.

### 3. Set up and start

Replace the user ID and credential-file path below. Use `--backend codex` instead
of `--backend claude` if you want Codex.

```sh
python3 scripts/setup_gateway.py prepare \
  --backend claude \
  --telegram-user YOUR_NUMERIC_USER_ID \
  --env-file /absolute/path/to/private-telegram.env \
  --binary "$PWD/target/release/soulsteads-messaging"

python3 scripts/setup_gateway.py install-service --start
```

1. **`prepare`** creates the private files and checks the local configuration. It
   does not start the bridge or verify your Telegram token or agent login. Review
   its output before continuing.
2. **`install-service --start`** enables and starts the systemd user service on
   Linux. On macOS it installs and loads
   `~/Library/LaunchAgents/org.soulsteads.telegram-gateway.plist`.
   Omit `--start` to install without enabling on Linux. On macOS, without
   `--start` the plist stays in the private setup directory; it is not
   registered to start at login.
   Use `launchctl print "gui/$(id -u)/org.soulsteads.telegram-gateway"` to
   inspect the macOS job and `launchctl bootout` with the same target to stop it.

> [!IMPORTANT]
> Starting switches the bot to long polling and removes its webhook, so **do not
> use a bot already serving another app**. The helper sets up a new installation;
> it does not overwrite or upgrade an existing one.

For all setup options:

```sh
python3 scripts/setup_gateway.py prepare --help
python3 scripts/setup_gateway.py install-service --help
```

### 4. Send a message

From the Telegram account you allowed, send `/status`, then a harmless prompt.
Check that your chosen agent replies and that you can send a follow-up. A running
service alone does not confirm the bot or agent is connected.

### Where are my files?

By default, setup stores configuration, sessions, and the launcher in:

```text
~/.soulsteads/messaging/telegram-gateway
```

This setup has its own root alongside the private Workspace setup under
`~/.soulsteads/messaging/`. Treat this directory as private: it contains configuration and may
contain credentials and conversation data.

Want a different location? Add `--root /absolute/path` to **both** setup commands.
If the agent executable is not on `PATH`, add
`--harness-binary /absolute/path/to/executable` to `prepare`.

### Check, stop, or restart the service

Run these as the Linux user who installed the bridge:

```sh
# Check whether the bridge is running.
systemctl --user status soulsteads-telegram-gateway.service

# Read recent service logs. Keep any sensitive output private.
journalctl --user -u soulsteads-telegram-gateway.service -n 50 --no-pager

# Stop the bridge.
systemctl --user stop soulsteads-telegram-gateway.service

# Start it again, or restart it after a configuration change.
systemctl --user restart soulsteads-telegram-gateway.service
```

Stopping the bridge or sending `/cancel` is not proof every agent action has
stopped. Codex cancellation has a known case where an agent-started shell keeps
running. Check for continuing work before assuming an operation is cancelled.

### Agent-assisted setup

The [setup skill](../.agents/skills/setup-soulsteads-messaging/SKILL.md) walks a
coding agent through this same Telegram setup.

## Optional Telegram settings

`telegram.nativeCommands` defaults to `true`. Send a message in an authorized
private chat to make `/help`, `/status`, `/backend`, `/bridge_config`, and
`/model` available in Telegram's command menu. The gateway writes only for
that chat and its reported ISO 639-1 language, and only when it confirms
there is no existing chat, all-private, or bot-wide menu for that language.
When Telegram doesn't supply a supported language or an existing menu takes
precedence, the gateway leaves registration untouched. You can still type the
commands. Registration never changes access, group menus, or approval policy.

The default menu works with separately enrolled [live credential rotation](PRIVATE-WORKSPACE.md).
If a menu sync, model selection, or chat turn is still running, wait for it to
finish before retrying rotation. Rotation does not enable credential writes for
unenrolled agents or change the bot's menu settings.

### Recover from an unconfirmed credential write

If replacing the token from Workspace reports that publication could not be
confirmed, Telegram stops polling for safety while other connectors keep
running, and the Workspace asks you not to retry. The gateway manifest may now
hold either the old or the new token. On the host:

1. Check that the owner-only gateway manifest is still valid JSON with
   owner-only permissions. Do not paste the token into chat, logs or tickets.
2. Restart Messaging. Telegram resumes with whichever token the manifest holds.
3. Reload Workspace configuration. If the old token is still saved, repeat the
   replacement once.

### Choose a model in a private chat

Select `/model` from the native command menu or send it without arguments.
Messaging reads the active backend's advertised models and, in a private chat,
shows up to 24 choices as Telegram buttons. The current model has a check mark.
Tap a button to change only this chat's active session. The original message
shows confirmation after the backend confirms the change. If Telegram
explicitly refuses to edit that message, Messaging sends the result in the
same chat or topic without retrying the model change. Use `/model` again if a
button no longer responds: choices expire after two minutes, are consumed on
selection, and are invalidated by subsequent chat requests or a restart. Only
the user and chat/topic that opened the picker can use it. If the backend has
disconnected, `/model` reports that settings are unavailable instead of showing
cached choices or starting a new session.

You can still use `/model <id>` or `/models` for the backend's full list.
Other chats and the global default are unchanged. Model buttons never grant
tool permissions. An existing Telegram command menu need not be changed: you
can type `/model` to open the picker.

Set `telegram.nativeCommands` to `false` and restart Messaging to stop menu
writes and use the text-only model list. That does not remove menus already
saved by Telegram. Telegram's Bot
API does not offer a conditional write. Complete the restart before editing
menus externally to avoid a concurrent change between a read and write.

### Approve or deny a tool request

When `telegram.interactivePermissions` is enabled, supported shell requests
show the working directory and command. Tap **Approve once** or **Deny** under
the preview. Only the user who requested the operation can decide, in the
original chat and topic. Each request accepts one decision and expires after
45 minutes or when the turn ends. The buttons do not change tool permissions.

You can still type `/approve <id>` or `/deny <id>` as shown in the notice. Use
these commands for long previews, when the original message was deleted, or
when `telegram.nativeCommands` is off. If Telegram does not confirm delivery of
the button preview or its replacement after a deleted message, that request
cannot be approved.

### Tool activity

In private Telegram chats, terminal activity shows a shortened preview of the
reported command alongside its status by default. Groups still require
`toolMessages.showCommandPreview: true`. Set it to `false` for status only.
Recognizable credentials are masked on a best-effort basis; unrecognized
secrets may still appear. The older `toolMessages.showOpenCodeCommandPreview`
setting still applies only to Telegram OpenCode; either explicit `false`
suppresses previews for that backend.
Separate tool output is off unless selected with `toolMessages.showOutputFor`;
previews do not enable it or expose general tool arguments.

For optional Skillstore approval messages, see the [Telegram review inbox](SKILL-REVIEWS.md).
