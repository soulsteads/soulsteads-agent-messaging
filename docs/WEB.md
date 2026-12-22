# Browser chat and legacy WebSocket clients

For browser chat, use the authenticated [Private Workspace](PRIVATE-WORKSPACE.md#quickstart-private-browser-no-chat-bot). It does not require a chat bot.

The legacy `/chat` page, `/widget.js` embed, and their test pages are no longer served. An existing browser transcript or relay session is not imported into Private Workspace or deleted. Preserve any browser transcript you need before removing an old deployment; update pages that previously embedded the widget.

Existing `web.enabled` configurations still enable the legacy `/ws` transport for separately managed clients. It does not have built-in login. Keep it disabled unless you depend on that transport, and do not expose it publicly. Private Workspace uses its own configuration and owner login.
