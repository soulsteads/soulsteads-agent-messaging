# Connect Slack to an agent

**[Agent Messaging](../README.md)**  /  [All guides](guide.md)

Follow [shared setup](SETUP.md#before-you-start) to install Soulsteads Messaging and configure an agent backend.

Slack uses [Socket Mode](https://docs.slack.dev/apis/events-api/using-socket-mode/). No public endpoint is needed. Use a separate Slack app for each bridge account.

Two tokens have different jobs: the app-level token connects Socket Mode and
the bot token allows admitted replies. Keep both private. Complete
[app setup](#create-and-install-the-app-in-slack), then
[configure Messaging](#configure-soulsteads) and [verify a real reply](#verify-a-first-reply).
Follow [Troubleshoot Slack](#troubleshoot-slack) before enabling optional traffic.

## Create and install the app in Slack

Use the steps below to see which permissions each feature needs. If you want
both DMs and channel mentions, you can start with the [example app
manifest](examples/slack-app-manifest.json): choose **From a manifest** at
**Create New App** instead of **From scratch**. You still need to generate an
app-level token, then install the app and copy its bot token.

1. Open [Your Apps](https://api.slack.com/apps). Select **Create New App → From
   scratch**. Name the app, pick the workspace where people will use it, and select
   **Create App**. If your workspace requires app approval, have a workspace admin
   approve the installation.
2. In the app's left sidebar, open **Socket Mode** and turn **Enable Socket Mode** on.
   When Slack prompts you to generate a token, name it and grant `connections:write`. If
   you dismiss the prompt, use **Basic Information → App-Level Tokens → Generate Token
   and Scopes**. Save the `xapp-` token as `SLACK_APP_TOKEN`.
3. Open **OAuth & Permissions → Scopes → Bot Token Scopes**. Add `chat:write` for
   replies. Add `app_mentions:read` for channel mentions and `im:history` for DMs,
   depending on which entry points you want. Add these as **bot** scopes, not user
   scopes.
4. Open **Event Subscriptions**, turn on **Enable Events**, and under **Subscribe to bot
   events** add [`app_mention`](https://docs.slack.dev/reference/events/app_mention/)
   for channel mentions and
   [`message.im`](https://docs.slack.dev/reference/events/message.im/) for DMs. Save
   changes. Socket Mode delivers these events without a Request URL.
5. For DMs, open **App Home → Show Tabs**, enable **Messages Tab**, and allow users to
   send messages from the tab. Skip this step if you only want channel mentions.
6. Open **Install App → Install to Workspace** and approve the requested scopes. Copy
   the **Bot User OAuth Token** (`xoxb-`) from **OAuth & Permissions** and save it as
   `SLACK_BOT_TOKEN`. If you change scopes after installation, reinstall the app to
   grant them.
7. In Slack, open the test channel and invite the app using `/invite @YourApp`. Do this
   even in a public channel; it lets the bot receive and reply in that channel without
   granting broader posting permissions. For a DM, find the app under **Apps** and open
   its **Messages** tab.

## Configure Soulsteads

Set both variables in the service environment, or export them from the shell that starts the bridge. Keep real tokens out of Git and chat.

```sh
export SLACK_BOT_TOKEN=xoxb-your-bot-token
export SLACK_APP_TOKEN=xapp-your-app-token
```

In `soulsteads-messaging.json`, enable Slack and allowlist the people who may run the agent. Use Slack member IDs, not display names. `SLACK_ALLOWED_USERS` can override `allowedUsers` with a comma-separated list.

```json
{
  "slack": {
    "enabled": true,
    "allowedUsers": ["REPLACE_WITH_YOUR_MEMBER_ID"],
    "allowedChannels": ["REPLACE_WITH_YOUR_CHANNEL_ID"],
    "allowDirectMessages": false,
    "threadIsolation": true,
    "respondToThreadReplies": true
  }
}
```

## Verify a first reply

1. Start the bridge using the configuration above. In Slack, make sure you're signed in
   as one of the members you allowlisted. To find your member ID, open your Slack
   profile, select **More** (`…`), then **Copy member ID**.
2. In the invited test channel, select the app from Slack's mention picker and send
   `@YourApp Reply with OK.` Or, if you enabled DMs, send `Reply with OK.` in the app's
   **Messages** tab.
3. Look for an actual reply in the channel thread or DM. A connected socket alone
   doesn't prove that Slack delivered the message or that the bot could reply.

## Find commands in a thread

Mention the bot with `!help` (for example, `@YourBot !help`). In an allowed
direct message, send `!help` on its own. Status, backend setup, and model
commands also have plain-text forms such as `@YourBot !model`. These work
without a Slack slash-command registration and use the existing access rules.

### Native `/messaging_help` in a named-agent gateway

For a linked Slack app in a [named-agent gateway](SETUP.md), an operator can
register `/messaging_help` under **Slash Commands** in the Slack app settings.
Use the `commands` scope as required by Slack for that registration. Messaging
never registers the command or adds permissions. The gateway must already be
able to verify the bot's app ID with `bots.info` (`users:read`) and the Socket
Mode `hello`. The command is handled automatically on this verified connection;
standalone single-agent connections keep the `!help` fallback.

Invoke `/messaging_help` without arguments from a top-level conversation in an
explicitly allowlisted `C`-prefixed channel. The existing member allow/ignore
rules still apply. The command returns a private command list without starting
an agent turn. It does not support DMs, group DMs, legacy `G` channels, threads,
or organization-wide installations. Use `!help` in supported message contexts
where the slash command is not available. The app registration determines
where Slack displays the command; Messaging's allowlists govern replies, not
menu visibility.

### Private model picker in a thread

On the same verified Socket Mode gateway, enable Slack app **Interactivity**
(without adding an HTTP Request URL) and set `slack.nativeModels: true` and
`slack.threadIsolation: true`. Set an explicit `allowedChannels` list. This
uses the bot's existing `chat:write` permission; it does not install a slash
command or broaden channel access. The picker is off when `nativeModels` is
omitted or false.

In an active thread in an allowlisted `C`-prefixed channel, send `@YourBot !model`
using a real mention. Slack shows a private dropdown of models advertised by
that thread's live backend. It won't start a new session. Only the requesting
member can use it, for two minutes, in that thread. A selection is one-use;
Messaging sends a separate private confirmation only after the backend confirms
the change. If an old menu stays visible, open a fresh one. Use `@YourBot /models`
or `@YourBot !model <id>` for the text controls.

## Optional channel traffic and files

- The manifest subscribes only to DMs and mentions. To handle unmentioned thread
  follow-ups or prefix-triggered channel messages, add the `message.channels` bot event
  and `channels:history` scope for public channels; add `message.groups` and
  `groups:history` for private channels. Review these broader history permissions before
  granting them. Reinstall the app after changing scopes.
- A nonempty `allowedChannels` restricts channel traffic to the listed IDs; an
  omitted or empty list keeps channel traffic unrestricted by this setting.
  `allowDirectMessages: false` separately blocks one-to-one DMs, even from an
  allowed user. Omit it or set it to `true` to keep the previous DM behavior.
  For channel-only access, set both a nonempty channel list and
  `allowDirectMessages: false`. Neither setting grants Slack access or bypasses
  `allowedUsers`. Unmentioned follow-ups need a known session in that
  thread and both `threadIsolation` and `respondToThreadReplies`. Set
  `respondToAllMessages` to `true` only if you want all messages from allowed users in
  admitted channels to trigger the bot. `SLACK_TRIGGER` overrides the shared trigger.
  With `threadIsolation` off, sessions are shared per channel or DM, but replies still
  follow the Slack thread.
- To accept private text attachments, add `files:read`. Slack input supports up to four
  UTF-8 text, JSON, or XML attachments with a combined 256 KiB limit (the bridge's
  prompt length limit also applies). The files must be hosted by Slack. Slack
  binary/image input and native interactive forms are not supported.
- To let the agent send files to the same conversation, add `files:write`. Outbound
  files are limited to 20 MiB each. Slack doesn't require a public upload endpoint.

## Troubleshoot Slack

- **The bridge can't connect:** Check that Socket Mode is on and the `xapp-` token has
  `connections:write`. Use the `xoxb-` bot token for posting, not for opening the
  socket.
- **DMs are unavailable or ignored:** Check the App Home **Messages Tab**, `message.im`,
  and `im:history`.
- **Channel mentions are ignored:** Check that the app is in the channel, `app_mention`
  is subscribed, and `app_mentions:read` and `chat:write` were granted. Check the
  sender's member ID against the effective allowlist. Reinstall the app after changing
  scopes.

If either Slack token is missing or blank at service startup, the bridge logs the missing variable and skips Slack. Other correctly configured connectors can still start. If Slack is the only enabled connector, startup fails. Set the missing token and restart the bridge to connect Slack.
