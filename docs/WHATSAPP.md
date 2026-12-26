# Connect WhatsApp to an agent

**[Agent Messaging](../README.md)**  /  [All guides](guide.md)

Follow [shared setup](SETUP.md#before-you-start) to install Soulsteads Messaging and configure an agent backend.

## Configure and pair

WhatsApp needs the default-feature build. The bridge links to a WhatsApp account
as a device, like a WhatsApp Web session; it doesn't create a separate bot account.
Use a test account if possible.

> [!IMPORTANT]
> Keep the QR code and the authentication directory private. Do not share an
> auth directory across independent instances.

After pairing, [verify a first reply](#verify-a-first-reply) in **Message yourself**
before allowing messages from other people.

```json
{
  "whatsapp": {
    "enabled": true,
    "authFolder": "./.whatsapp-auth",
    "allowedUsers": ["REPLACE_WITH_YOUR_NUMBER"],
    "respondToOthers": false
  }
}
```

On first start, the bridge writes a pairing QR code to `pairing-qr.svg` inside
`authFolder`. Open it and scan it from WhatsApp under **Linked devices**. The
folder holds your WhatsApp session, so keep it private and out of Git.

`respondToOthers` defaults to `true`. Set it to `false` (or
`WHATSAPP_RESPOND_TO_OTHERS=false`) to ignore messages from other people.

## Verify a first reply

Keep `respondToOthers` set to `false`. In `allowedUsers`, use the linked
account's number with country code, digits only. Once the bridge is running,
open **Message yourself** in WhatsApp on the linked account and send
`Reply with OK.` Look for the agent's reply in that same chat.

In **Message yourself**, send `!help` to see the available Messaging
commands. The reply includes plain-text commands such as `!status`,
`!bridge-config`, and `!model`. This uses the existing linked-device
connection and does not require a WhatsApp Business account.

If the bridge is linked but silent, check that you're in the linked account's
self-chat and that its sender ID is in the effective allowlist. A nonempty
`WHATSAPP_ALLOWED_USERS` environment list overrides `whatsapp.allowedUsers`.
