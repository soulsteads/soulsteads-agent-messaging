# Connect Matrix to an agent

**[Agent Messaging](../README.md)**  /  [All guides](guide.md)

This is a manual Linux user-service walkthrough for a **new, dedicated Matrix
bot**, using an unencrypted room. It works alongside the
[shared installation and service guide](MANUAL-SERVICE.md). The Telegram setup
helper does not configure Matrix.

Follow this path for one unencrypted room and one dedicated Matrix account:
[prepare the account](#prepare-the-account-and-room),
[create the private configuration](#create-private-configuration),
[build and start](#build-install-and-start), then
[verify a real conversation](#verify-a-real-conversation). Review
[access, storage and approvals](#access-session-storage-and-approvals) before adding
other rooms or changing permissions.

## Prepare the account and room

1. Create a dedicated bot account on your chosen homeserver using its supported
   registration process. Do not reuse a human account or an account connected to
   another bridge.
2. Obtain an access token through a supported client or the homeserver's approved
   login flow. Use a device-backed token: the connector resolves the token's
   identity and requires a device ID. Keep the token private; do not copy it from
   another application's credential store.
3. Record the bot's full Matrix user ID and your authorized user's full ID, such
   as `@agent:example.org` and `@operator:example.org`. Display names are not IDs.
4. Create a private **unencrypted** test room and invite the bot. Copy its room ID
   from your client's room settings, such as `!roomid:example.org`, not its display
   name or `#alias:example.org`. Ensure the bot has permission to join and send.
5. Confirm the service host can reach the homeserver over HTTPS. Homeserver URLs
   and user-ID domains need not be identical; use the actual server endpoint.

Unencrypted rooms expose message content to the homeserver and are not an
end-to-end-encrypted channel. Use nonsensitive test messages. Encrypted replies
are not yet qualified for interoperability; do not disable encryption on an
existing sensitive room just to follow this guide.

## Create private configuration

Follow steps 1–3 of the [service guide](MANUAL-SERVICE.md), with `INSTANCE=matrix`.
In a local editor, put the token in `$ROOT/work/.env` and keep the file at mode
`0600`. Messaging loads dotenv from the service's `WorkingDirectory` (`$ROOT/work`
in the shared guide), not from the directory containing `bridge.json`. The
generated unit does not read a separate `credentials.env` file.

```dotenv
MATRIX_ACCESS_TOKEN=REPLACE_WITH_BOT_ACCESS_TOKEN
```

Do not leave a placeholder token in a real installation. A password is an
alternative (`MATRIX_PASSWORD`), but this walkthrough uses a token. Do not
configure both unless you understand which login path is used.

In the private `bridge.json`, save this complete example and replace the IDs and
homeserver URL:

```json
{
  "botName": "agent",
  "trigger": "!agent",
  "sessionStorePath": "../state/chat-sessions.json",
  "acp": {
    "defaultBackend": "opencode",
    "command": "opencode",
    "args": ["acp"]
  },
  "matrix": {
    "enabled": true,
    "homeserver": "https://matrix.example.org",
    "userId": "@agent:example.org",
    "accessToken": "{env:MATRIX_ACCESS_TOKEN}",
    "allowedUsers": ["@operator:example.org"],
    "allowedRooms": ["!roomid:example.org"],
    "strictAllowedRooms": true,
    "autoJoin": true,
    "encryption": {"enabled": false},
    "triggerPatterns": ["!agent "],
    "threadIsolation": true,
    "respondToThreadReplies": true,
    "respondToAllMessages": false,
    "interactivePermissions": false
  }
}
```

All other connectors remain disabled by default. Keep both allowlists explicit;
`strictAllowedRooms: true` ignores all rooms if the room list is empty. `autoJoin`
enables invite handling; keep the room restriction, and verify membership before
testing. Never widen the room list merely to make an invitation work.

Use a token belonging to the intended bot and verify its actual connected
identity. Writing `userId` is not proof that the token belongs to that account.

For another harness, use the [documented backend choices](MANUAL-SERVICE.md#2-choose-a-harness-and-understand-sessions).
A `triggerPatterns` entry includes the space after `!agent`; setting the global
`trigger` alone does not replace Matrix's patterns. An explicit mention of the
bot's user ID is another way to address it.

The example leaves interactive approvals off. Matrix's `interactivePermissions`
option supports approval of supported operations, not every tool. Review the
selected harness's policy before enabling it; do not grant blanket access to work
around an unsupported approval flow.

Send the `!approve <id>` or `!deny <id>` line shown in the notice from the
requesting account. Send it in the original Matrix thread, or at room level
for an unthreaded notice. Element sends these as ordinary messages. A scoped
decision can be sent immediately, including during the prompt cooldown.
The older `/approve` and `/deny` forms remain supported when sent literally.
To send these in Element, choose **Send as message** if prompted, or type
`//approve` or `//deny` followed by the same ID. Approval notices stay in an
explicit request thread even when `threadIsolation` is off.

## Build, install, and start

Continue with steps 4–6 of the [service guide](MANUAL-SERVICE.md). Use its Matrix
build (`--no-default-features --features platform-sdks`), dedicated binary,
persistent `MATRIX_STORAGE_PATH`, and `matrix` unit instance. Keep the SQLite
store and saved access token private; do not delete them during routine upgrades.

`--check-config` is only a local load check. It does not authenticate to Matrix
or prove that the selected binary includes the connector.

## Verify a real conversation

From the allowed account in the allowed room:

1. Send `!agent Reply with matrix-ready only. Do not use tools.` Check that a
   harness-generated reply arrives in the expected thread.
2. Reply in that thread with `What exact marker did you just reply with?` Check
   that it continues the same conversation.
3. Restart the exact bridge service when it is idle. In the same thread,
   explicitly address the bot again: `!agent What marker did we use?` Check that
   saved native history resumes. Do not assume any terminal chat was imported.
4. With a separately consented test account, check that an unauthorized sender
   does not start harness work. If you also test another room, explicitly authorize
   the bot's membership/test there without adding it to `allowedRooms`, and check
   that no work starts. Do not impersonate users or send unsolicited probes.

Check both the chat and local service diagnostics; silence alone does not prove
that a denied message never reached a harness. Record unperformed checks honestly.
If the backend finishes without a usable reply, the bridge reports that outcome
in the original conversation. A follow-up continues there using the same session.

## Recover after cancellation or an interruption

`/cancel` requests cancellation in the current thread. It cannot undo a tool
call that already ran or prove that a provider or external service stopped.
A bridge crash can also interrupt a reply after an action has already happened.

1. Keep the saved thread binding, working directory, and native session history.
   Do not clear the session or rewind Matrix sync as a recovery step.
2. Check the actual file, service, or other destination before retrying. An
   absent chat reply is not proof that the action failed.
3. Once you know the outcome, continue in the existing thread. Do not resend
   an instruction with side effects just because its reply is missing.

The native Soulsteads backend's [pending follow-ups](SETUP.md#soulsteads-native-harness-opt-in-acp)
are held in memory, not restored on restart. See the
[service guide](MANUAL-SERVICE.md#operate-upgrade-and-remove) for backup and
restart instructions.

## Find commands in Element

Send `!oc !help` (replace `!oc` with your configured trigger). The reply
shows plain-text forms including `!status`, `!bridge-config`, and `!model`.
For example, `!oc !model` reports the current model when the backend
advertises one. These commands go through normal room and sender checks and
do not rely on Element forwarding a client-side slash command.

## Switch backends without losing the current session

Use `/backend list` to see the current backend and the configured launchers.
“Configured (not verified)” does not mean that the agent is installed or signed
in. A failed switch leaves your previous selection and saved sessions in place.
If confirmation delivery is uncertain, use `/backend status` to check the saved
selection before trying again.

- **Soulsteads:** Configure the ACP launcher in `acp.backends.soulsteads.command`
  first. See [Soulsteads Native Harness](SETUP.md#soulsteads-native-harness-opt-in-acp).
- **Pi:** Install Pi for the account that runs the gateway, make it available on
  that service's PATH, or set `acp.backends.pi.env.PI_PATH` to the absolute
  executable path. Check the gateway logs and Pi sign-in if it still fails.
- **Saved workspace or backend changed:** Restore the previous workspace and
  launcher configuration to reopen the saved session. To start fresh without
  deleting it, use a new Matrix thread with thread isolation enabled, or a
  separate allowed room.

## Display and conversation choices

This example uses isolated threads. For a dedicated room with unthreaded replies,
set `threadIsolation` to `false` and explicitly address the bot for each request
unless you deliberately enable broader reply behavior. Do not enable
`respondToAllMessages` in a shared room just for convenience.

The [Matrix display options](#matrix-display-options) explain tool notices,
basename labels, and optional terminal activity threads. They change presentation,
not harness permissions or authorization. For operation, backup, upgrade, and
uninstall, return to the [service guide](MANUAL-SERVICE.md#operate-upgrade-and-remove).

## Access, session storage, and approvals

Matrix needs manual configuration and a build with `platform-sdks`. For an
unencrypted setup, use `--no-default-features --features platform-sdks`; the
default-feature build also includes encryption support, whose interoperability
is not yet qualified.

Put the secret in your environment file as `MATRIX_ACCESS_TOKEN` (or
`MATRIX_PASSWORD`); `MATRIX_USER_ID` can also come from there.

- **Rooms.** With `allowedRooms` set, the bot ignores every other room. Set
  `strictAllowedRooms` to `true` to ignore all rooms when the list is empty.
- **Invites.** `autoJoin` is on by default and joins rooms the bot is invited to.
  Turn it off, or keep `allowedRooms` set, if strangers could invite the bot.
- **Triggers.** Start a message with a pattern from `triggerPatterns` (`"!oc "` by
  default) or mention the bot's user ID.
- **Storage.** State and encryption keys live in `MATRIX_STORAGE_PATH`
  (default `~/.local/share/opencode-matrix-bot`). Treat it as private.
- **Approvals.** `interactivePermissions` lets you approve supported commands from Matrix.

Encrypted replies are not yet qualified for interoperability. Check a real reply
from your own account before relying on an encrypted room.

## Matrix display options

Matrix replies are plain text by default. To render an agent’s Markdown as rich
text in clients such as Element, add `"formatHtml": true` inside your existing
`"matrix"` configuration and restart Messaging. The event still carries a
plain-text fallback for clients that do not display rich text. Leave it unset
or set it to `false` to keep Markdown punctuation visible as text.


These settings change how tool activity looks in Matrix. None of them change what
the agent does, its permissions, or its final replies.

**Tool notices.** `toolMessages.mode` is `off`, `events` (the default), `status`,
`trace` or `hermes`. `showCalls: false` or `mode: "off"` hides tool-call notices.
`showArguments` and `showOutputFor` (default `["bash"]`) choose what else is shown.
For compact Telegram notices, set `toolMessages.showSkillNames` to `true` to
show short skill names without enabling `showArguments`. It is off by default.
Recognized skill calls and structured skill-file reads show only the validated
name, never the full path. If the name is missing or invalid, the notice says
`Loading skill`.
Recognized skill loads, reads, file searches and web searches use the same icons
and action labels in messaging apps and web chat, including in `events` mode.
In Matrix's default grouped notices, an execution is labeled `terminal`, an
explicit file read, write or edit gets its own file action, and a named MCP
call shows its tool name.
A shell command that reads a file is still one terminal call.

**File labels.** Read, edit and write notices show only the file name by default,
for example `🔧 Editing config.rs`, even when `showArguments` is `false`. File
contents and replacements are not shown. To include directories:

```json
{ "matrix": { "showFullPaths": true } }
```

Only the boolean `true` turns this on. It relabels notices only; it is not a way
to hide paths from the agent or from other output. If the agent supplies no file
name, the notice stays generic. Read notices also show the requested line range
when the agent gives a numeric `offset` and `limit`, such as
`📖 Reading config.rs (requested lines 20–29)`. That is the range asked for, not
proof those lines were returned.

**Terminal activity threads.** Command-heavy requests can fill a room with
notices. This optional setting moves terminal commands into a separate thread:

```json
{ "matrix": { "terminalThread": { "mode": "auto", "threshold": 3 } } }
```

- `off` (default): keep the usual combined tool notices.
- `always`: use the activity thread from the first terminal call.
- `auto`: switch after `threshold` distinct terminal calls in one request (default
  `3`). Later updates to the same call do not count again, and other tools in
  between do not reset the count. Invalid values fall back to the defaults.

Only terminal call notices and output you already selected with
`toolMessages.showOutputFor` move there, limited to 2,000 characters per excerpt.
Replies, other tool notices, permission requests, questions and uploads stay in
the original conversation. If a command fails, a brief alert in the original
conversation links to the details. A terminal call is a `bash`, `terminal`,
`shell` or `exec` tool, or an ACP `execute` tool with a `command`.

Matrix has no nested threads, so the activity thread is a room-level notice that
links back to your message. Notices already sent are not moved, so calls before
`auto` switches stay where they were. Restarting the bridge does not resume an
old request's activity thread.

Tests cover this against a synthetic Matrix server, not a live rollout or an
encrypted room.
