# Legacy web chat and embedded widget

**[Agent Messaging](../README.md)**  /  [All guides](guide.md)

Follow [shared setup](SETUP.md#before-you-start) to install Soulsteads Messaging and configure an agent backend.

For new browser chat setups, use the authenticated [Private Workspace](PRIVATE-WORKSPACE.md#quickstart-private-browser-no-chat-bot). It runs without a chat bot. This page is for existing deployments of `/chat` or the embedded widget.

## Configure and open the browser chat

Keep the existing deployment until your Workspace is set up and verified. The legacy browser transcript and relay sessions are separate from Workspace conversations; enabling Workspace does not copy or delete them. If you retire the legacy listener, first save any transcript you need and update any pages that embed the widget.

The built-in web chat page and widget are off by default.

```json
{
  "web": {
    "enabled": true,
    "host": "127.0.0.1",
    "port": 3420,
    "allowedOrigins": ["http://127.0.0.1:3420", "http://localhost:3420"]
  }
}
```

Start the bridge, then open `http://127.0.0.1:3420/chat` on the bridge host.
The page address must match an entry in `allowedOrigins`. `WEB_HOST`, `WEB_PORT`,
`WEB_PUBLIC_URL` and `WEB_ALLOWED_ORIGINS` can set the same options from your
environment file.

## Verify a first reply

Send `Reply with OK.` and look for a reply in the browser. If the page loads
but chat stays offline, check that the bridge is running and that the URL's
scheme, host, and port match one of its `allowedOrigins`.

## Reconnect or clear a conversation

**Reconnect** reopens an idle browser connection or retries immediately during
reconnection backoff. You can keep editing your draft while offline. Sending is
available after the relay is online, and reconnecting never sends the draft for you.
**Clear browser transcript** clears the saved messages for this browser origin
and thumbnails saved in this tab. It keeps the draft and does not reset the
relay conversation. Close other chat tabs before clearing; they can have copies
in memory. To also reset the relay conversation, use **Reset relay conversation**
in the chat header while connected. Neither control grants access to other chat
surfaces.

> [!CAUTION]
> The web interface has no login of its own, and the defaults listen on all
> network interfaces and allow any origin. Keep `host` on `127.0.0.1` and list
> specific `allowedOrigins` unless you put your own authentication in front of it.
