# Connect Mattermost to an agent

**[Agent Messaging](../README.md)**  /  [All guides](guide.md)

This is a manual Linux user-service walkthrough for a **new, dedicated Mattermost
bot**. Use it with the [shared installation and service guide](MANUAL-SERVICE.md).
The connector uses the Mattermost API and WebSocket connection; it does not need
a separate TypeScript/Bun process or a public inbound bridge endpoint. The
Telegram setup helper does not configure Mattermost.

## Prepare the bot and channel

1. Use your server's supported bot-account management flow to create a dedicated
   bot and generate its token. Bot creation may require administrator assistance
   or a server setting; do not broaden server permissions to bypass that policy.
2. Add the bot to the intended team/channel and grant it the permissions required
   to read and post there. Private channels require membership too. Avoid
   administrator privileges for a messaging bot.
3. Record the server's base HTTPS URL, your authorized user's **user ID**, and the
   intended **channel ID**. Use the UI's ID information where available or the
   server's documented API. Usernames, channel display names, and team names do
   not substitute for IDs. Keep API authorization headers out of shared output.
4. Confirm the service host can reach both the server API and WebSocket endpoint.
   If a reverse proxy sits in front of Mattermost, it must support WebSocket
   upgrades. Do not disable TLS verification to bypass certificate errors.

## Create private configuration

Follow steps 1–3 of the [service guide](MANUAL-SERVICE.md), with
`INSTANCE=mattermost`. For that layout, create the private file
`$ROOT/work/.env`. The bridge reads `.env` from the service's `WorkingDirectory`,
not from its parent or from the directory containing `bridge.json`. The
generated unit does not load a separate `credentials.env`. Add:

```dotenv
MATTERMOST_URL=https://mattermost.example.org
MATTERMOST_TOKEN=REPLACE_WITH_BOT_TOKEN
```

Replace both values for the actual installation. Keep the file outside the
checkout with mode `0600`; do not paste its real contents into chat or Git.

In the private `bridge.json`, save this complete example and replace the IDs:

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
  "mattermost": {
    "enabled": true,
    "url": "{env:MATTERMOST_URL}",
    "token": "{env:MATTERMOST_TOKEN}",
    "allowedUsers": ["REPLACE_WITH_USER_ID"],
    "allowedChannels": ["REPLACE_WITH_CHANNEL_ID"],
    "threadIsolation": true,
    "respondToMentions": true,
    "respondToThreadReplies": true,
    "respondToAllMessages": false
  }
}
```

All other connectors remain disabled by default. Set both authorization lists.
A missing, empty, invalid, or nonmatching channel list prevents admission of
messages. The service rejects an empty sender list unless you explicitly opt in
with `allowAllUsers: true`. Leave that off for a restricted bot. The bridge also
ignores its own posts and system posts. Access uses IDs, not the
`MATTERMOST_TEAM` setting.

For another harness, use the [documented backend choices](MANUAL-SERVICE.md#2-choose-a-harness-and-understand-sessions).
Review its native permissions: **Mattermost does not provide interactive approval
prompts. Protected operations are denied and reported.** Do not remove harness
restrictions to make a protected operation succeed.

## Build, install, and start

Continue with steps 4–6 of the [service guide](MANUAL-SERVICE.md). For a
Mattermost-only service, use its smaller `--no-default-features` build and
`mattermost` unit instance. For a [combined service](MANUAL-SERVICE.md#multiple-connectors-one-agent)
that includes Matrix or WhatsApp, use the SDK-enabled build. Do not reuse the
Telegram helper's service name or assume its commands manage this manually
installed service.

Run `--check-config` from the same working directory as the service
(`$ROOT/work` in the walkthrough). This offline check can succeed even if
`.env` is missing and credential references cannot be resolved. Check that the
URL and token are configured without printing them, and verify the harness
command is executable by the service account. Use an absolute executable path
when it is not on the service's `PATH`.

After an authorized test start, check a reply in the source thread. Config
validation does not prove authentication, channel membership, WebSocket
delivery, harness login, or actual sender and channel admission.

## Find commands in the original thread

Send `!oc !help` (replace `!oc` with your configured trigger). The reply
lists plain-text forms for status, backend setup, and model commands such as
`!oc !model`. This path needs no custom slash command or callback receiver.

## Optional: carry recent context when switching backends

For a dedicated Mattermost bot with `threadIsolation: true` and exactly one
allowed user, set `mattermost.backendContextHandoff` to `true` to opt in. After a
completed text turn, send `!agent /backend codex --carry` in the same thread
(replace the trigger and target with your own). The command queues the switch
without prompting the target. Your next plain-text message opens a fresh target
session in the same workspace and includes bounded excerpts from recent
completed turns. It does not resume the source backend's native session.

The bridge does not transfer attachments, tool calls or results, approvals, or
private reasoning. Review which providers may receive your recent chat text
before enabling this option. The queue and its excerpts are held in memory and
do not survive a Messaging restart; the prior native session is not deleted.

Send `!agent /cancel` to cancel a queued or starting handoff. Once dispatch has
started, cancellation cannot retract context already sent to the target. This
path does not support a target that uses Agent Messaging peer tools or OpenCode
profile-copy mode. Ordinary `/backend NAME` behavior is unchanged.

## Optional: native slash commands and model dropdown

Mattermost does not discover these commands from the bot. The gateway callback
and the team's command registrations are separate: autocomplete appears only
after the commands exist in that team. An enabled `mattermost` connector alone
does not enable native controls.

Before registering either command, verify that **Enable Custom Slash Commands**
(`ServiceSettings.EnableCommands`) is on in **System Console > Integrations >
Integration Management**. If it is off, Mattermost rejects both registration and
execution. If you cannot see the Integrations menu or Mattermost reports that
commands are disabled, ask a Mattermost system administrator to check the setting
and your registration permissions. If server policy leaves custom commands
disabled, use the plain-text commands instead. See the
[Mattermost custom slash command guide](https://docs.mattermost.com/developers/integrate/slash-commands/custom).

The [Nginx example](examples/mattermost-native-callback.nginx) is a complete
virtual host for a dedicated callback, separate from the Mattermost application
and Workspace. Configure it as follows:

1. Give the callback its own private DNS name and listener address. From the
   Mattermost server, verify that the name resolves to the private listener and
   that the certificate for that name chains to a CA Mattermost trusts. Do not
   publish a public HTTP listener for the callback.
2. Set `mattermost.nativeControls.callbackBase` to the callback's HTTPS origin
   (no path). Register both commands with that origin plus
   `/mattermost/native/slash`. The model dropdown uses the same origin plus
   `/mattermost/native/action`; it does not need a separate command registration.
3. Substitute the exact source address Mattermost uses to reach Nginx, not a
   subnet. Put the key in the protected Nginx include, and use the same value
   for `MATTERMOST_NATIVE_PROXY_KEY` in the Messaging service's secret store.
   Point `proxy_pass` to the loopback receiver or a loopback tunnel to it.
4. If Mattermost blocks private outbound URLs, a server operator can add only
   the dedicated callback hostname to `ServiceSettings.AllowedUntrustedInternalConnections`.
   Preserve existing entries; do not allow a subnet or the Mattermost application
   hostname.
5. Register the commands as an operator with the team's `manage_own_slash_commands`
   permission. This is separate from the server setting above; do not change the
   bot's permissions for registration.

After setup, list the team's commands and confirm both triggers appear once with
POST and the exact callback URL. From the allowed channel, invoke
`/messaging_help`; then open an existing agent thread and invoke
`/messaging_model`. Seeing the autocomplete entry alone does not exercise the
callback. Verify the proxy rejects other request paths and non-POST requests,
and do not include token values in troubleshooting output.

`/messaging_help` shows private help. `/messaging_model` opens a private
Mattermost dropdown inside a thread that already has a running agent session.
It marks the current model and lists up to 24 models advertised by that backend.
A selection affects only that session and is reported as selected only when
the backend confirms it. In the channel composer, the model command asks you
to open the thread first; it does not create a channel-wide session. If the
thread's backend session is unavailable, the command does not show cached choices
or start a replacement session. Neither command starts a prompt or grants tool
approval. The addressed text commands still work with or without native controls.

Native controls are off by default and currently supported in a dedicated
single-agent service, not in a multi-agent gateway manifest. To opt in:

1. Keep `threadIsolation: true` and explicit `allowedUsers` and
   `allowedChannels` lists. Use the real Mattermost IDs and leave `allowAllUsers`
   off. Under `mattermost`, add:

   ```json
   "nativeControls": {
     "listenPort": 17432,
     "callbackBase": "https://messaging-callback.internal.example.org",
     "teamId": "REPLACE_WITH_MATTERMOST_TEAM_ID"
   }
   ```

2. Keep the receiver private. Messaging binds only `127.0.0.1:17432` in this
   example. Your private HTTPS proxy must accept connections for this origin
   **only from the Mattermost server** (for example, on a private network with
   an exact source-IP rule). Forward only `POST /mattermost/native/slash` and
   `POST /mattermost/native/action` to the local receiver, without rewriting
   their paths. Strip any incoming `X-Messaging-Mattermost-Key` and set it to
   your own random shared value before forwarding. Preserve the slash request's
   `Authorization` header. Do not expose these routes on a public virtual host,
   forward the header from a browser, or log headers or bodies. If Mattermost
   restricts integration requests to internal hosts, have its administrator
   approve this exact host; do not open the server's general egress policy.
   The `/action` route has no Mattermost token. It is protected by the proxy
   key and a one-use menu nonce, and your proxy adds the key to every request
   it forwards, so the source rule is what keeps others out. Allow the address
   your proxy actually sees for Mattermost requests, which differs from the
   server's own address behind NAT, a load balancer or another proxy hop.
3. In the configured team, create two **Custom Slash Commands** with triggers
   `messaging_help` and `messaging_model`. Choose **POST** and use your private
   HTTPS origin followed by `/mattermost/native/slash` as the Request URL for
   both. Enable autocomplete for each. Mattermost may advertise the trigger to
   the whole team; only the configured users and channels can use it. No command
   is registered by Messaging on startup.
4. Put the two Mattermost-issued tokens into the private service `.env` as
   `MATTERMOST_NATIVE_HELP_TOKEN` and `MATTERMOST_NATIVE_MODEL_TOKEN`. Set
   `MATTERMOST_NATIVE_PROXY_KEY` to the same random value used by the private
   proxy (at least 32 ASCII letters, digits, hyphens, or underscores). All three
   values must be distinct from one another and the bot token. The action
   callback relies on the private proxy and the one-use, server-held menu
   context, not on the slash tokens. Do not put any credentials in a URL or
   grant the bot administrator or additional posting permissions.
5. Run `--check-config` locally. After authorized activation, use the actual
   Mattermost client to verify autocomplete, the private dropdown in one
   thread, confirmed selection, and an unchanged sibling thread. Menus expire
   after two minutes or are replaced when the same user opens a newer menu in
   that thread. If a menu expires, the session changes, or the result is
   unconfirmed, reopen `/messaging_model` to check. Keep live qualification
   separate from loopback testing.

To turn the receiver off, remove `nativeControls` and restart Messaging. The
administrator can then remove the two custom commands and private proxy route.

## Send attachments to the agent

Attach PNG, JPEG, or WebP images, or UTF-8 TXT and Markdown files, directly to a
Mattermost post. Address the bot as usual. Images are passed to the agent as
images; supported text files accompany the caption. Attachment captions are
treated as message text, not bridge commands. The limit is four files, 1 MiB
total, and 64 KiB per text file. If an attachment cannot be read or is not
supported, the bot explains why instead of sending an incomplete request.

## Optional durable turn receipts

To enable receipts on a Unix gateway, create a dedicated, owner-only directory
(mode `0700`) on persistent local storage and set `mattermost.turnReceiptDir`
to its absolute, non-symlink path. Keep `threadIsolation: true`. Use one gateway
process and one stable Mattermost server URL and bot identity per receipt directory.
Keep the directory and its parents stable and trusted while the bridge runs.
The bridge takes an exclusive lock and refuses to start with invalid receipt data.

Address the bot with these commands in the **original thread**:

- `!agent /status` shows the session status and your receipt status. Unsent or
  uncertain replies take precedence over the most recent turn's status.
- `!agent /recover` sends your oldest saved, known-unsent final text reply in the
  thread. It does not reopen the session, call the model, or rerun tools. A
  different sender, thread, server, or bot cannot recover it. Replaying a recovery
  post that already attempted delivery does not send another saved reply.
- If a reply is **uncertain**, look in the thread. The bridge will not retry it:
  Mattermost might have accepted all or part of the text before the connection
  failed. This also covers a restart after the send was recorded but before the
  POST could leave the gateway. There is no automatic remote reconciliation.
- If the turn is **interrupted or unknown**, the original Mattermost post will
  not start another turn after a restart. Tool effects may already have happened.
  Inspect the session before deciding whether to send a new request.

Receipts cover final text only. Tool updates, file/image uploads, failed-turn
partial output, and control notices are not recovered. Saving starts before the
prompt, not when the WebSocket receives a post; this is not a durable input queue.
`/reset` and `/resume` affect session history, not reply receipts. The private
journal `turns.json` retains undelivered reply text and acknowledged post IDs
until the associated state changes; protect it as chat data. Keep it across
restarts. Deleting or replacing it loses recovery and replay protection.
The journal does not auto-prune. The limits are 8 MiB (including reserved space
for concurrent turns), 8,192 turns, and 256 KiB UTF-8 / 384 KiB JSON per final
reply. At capacity, new prompts are refused before prompt dispatch; oversized
final replies are not sent. Resolve pending replies and monitor capacity before
using this opt-in feature for sustained traffic.

## Verify a real conversation

From the allowed account in the allowed channel:

1. Send `!agent Reply with mattermost-ready only. Do not use tools.` Alternatively,
   mention the bot using its actual Mattermost username. Check that a
   harness-generated reply arrives in the expected thread.
2. Reply plainly in that thread: `What exact marker did you just reply with?`
   Check that it continues the active conversation.
3. Restart the exact bridge service when idle. In the existing thread, send
   `!agent /status` to check for a saved conversation, then `!agent /resume` to
   reopen it without sending a prompt or replaying old work. Once the bot
   confirms, a plain threaded reply such as `What marker did we use?` continues
   that conversation when `respondToThreadReplies` is enabled. An addressed
   question still works without `/resume`; a plain reply alone does not reopen
   a saved conversation after restart.
4. With a separately consented test account, check that an unauthorized sender
   does not start harness work. If testing a disallowed channel too, explicitly
   authorize its bot membership/test without adding it to `allowedChannels`, and
   verify that no work starts. Do not impersonate users or send unsolicited tests.

Check both the chat and local service diagnostics; a missing reply alone is not
proof of denied harness access. Record unperformed checks rather than claiming
complete verification.

## Reply behavior and limits

- `respondToMentions` allows a bot mention to start work.
- `respondToThreadReplies` allows plain replies to continue an **active** isolated
  thread session.
- `threadIsolation: false` sends replies and notices to the channel and disables
  implicit plain-thread continuation and `/resume`.
- `/resume` uses only the current thread's saved backend and session. It does
  not accept a session ID, create a missing session, or reset history. It does
  not recover queued messages or work interrupted by a shutdown.
- To interrupt an active prompt, address the bot with `/cancel` (no arguments).
  With thread isolation enabled, this targets only the current thread; otherwise
  it targets the shared channel conversation. Without an open session, it does
  not start or reopen one. `Cancellation requested.` acknowledges the request,
  not that a prompt was still running, that the backend has stopped, or that
  tools have been rolled back.
- `respondToAllMessages: true` admits eligible unaddressed posts, including slash
  commands. It does not bypass sender/channel restrictions. Leave it off unless
  the allowed channel is intentionally meant for that behavior.
- The connector sends text, commands, tool updates, and generated images. It does
  not read incoming attachment bodies or show typing indicators.
- Interactive Matrix approvals do not apply to this connector.

For operation, backup, upgrade, and uninstall, return to the
[service guide](MANUAL-SERVICE.md#operate-upgrade-and-remove).
