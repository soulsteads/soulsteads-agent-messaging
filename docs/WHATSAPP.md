# Connect WhatsApp to an agent

Follow [shared setup](SETUP.md#before-you-start) to install Soulsteads Messaging and configure an agent backend.

## Configure and pair

The bridge links to a WhatsApp account as a device; it doesn't create a separate bot account. Use a test account if possible. Keep the QR code and the authentication directory private, and don't share an auth directory across independent instances.

WhatsApp needs the default-feature build and links to your account like a
WhatsApp Web session.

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

Set `whatsapp.respondToOthers` to `true` for the test, then start or restart
the bridge. Send a direct message to the linked account from a second account. Start the message with your
configured trigger and ask the agent to reply with `OK`. Check for the reply
in the conversation. If the account is linked but doesn't reply, confirm
that `respondToOthers` is enabled and that the message starts with the
configured trigger.
