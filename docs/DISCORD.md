# Connect Discord to an agent

Follow [shared setup](SETUP.md#before-you-start) to install Soulsteads Messaging and configure an agent backend.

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
    "allowedUsers": ["REPLACE_WITH_YOUR_USER_ID"]
  }
}
```

## Verify a first reply

Run `soulsteads-messaging --check-config` from the same project directory first.
It checks that the effective project environment contains a non-blank
`DISCORD_BOT_TOKEN` without connecting to Discord or printing the token. A token
in the JSON configuration does not replace this environment variable.

Start the bridge. From the allowed Discord account, send `!oc Reply with OK.`
in your test channel (replace `!oc` if you set a different `trigger`). You can
also send the same trigger-prefixed message in a DM to the bot. A plain DM is
ignored. Look for an agent reply; seeing the bot online is not enough.

- **Bridge won't start:** Check that the bridge process has `DISCORD_BOT_TOKEN`.
- **Online but silent in a channel:** Check Message Content Intent, channel permissions,
  including **Read Message History** for replies, the trigger, and the sender's
  numeric ID in `discord.allowedUsers`.
- **Can't DM the bot:** Try the invited test channel and check your Discord DM settings.
