# Move from legacy web chat to Private Workspace

**[Agent Messaging](../README.md)** / [All guides](guide.md)

[Private Workspace](PRIVATE-WORKSPACE.md#quickstart-private-browser-no-chat-bot) is the built-in, authenticated web chat for Agent Messaging. If you already use Private Workspace, keep using your configured Workspace URL. This retirement does not change its URL or sign-in method.

This is a migration guide for people who used legacy web chat, not a new
installation walkthrough. Only the old web listener and its standalone `/chat`
page, embedded widget, and raw WebSocket endpoint have been removed. The new
private Workspace does not import old chat history.

**Before upgrading an existing web listener:**

1. Save any legacy browser transcript you need using the current version. Workspace conversations are separate; the upgrade does not read, import, or delete the old browser transcripts or relay histories.
2. Disable or remove `web.enabled` in every agent configuration. Keep any `web.attachments`, `web.allowedUsers`, or `web.ignoreUsers` settings used by Workspace. The old `WEB_HOST`, `WEB_PORT`, `WEB_PUBLIC_URL`, and `WEB_ALLOWED_ORIGINS` overrides no longer configure a listener.
3. Set up [Private Workspace](PRIVATE-WORKSPACE.md) and verify that the owner can sign in and get a reply. Replace any embeds or links to the old chat; the private chat does not provide a public embed or forward old connections.

If the old web listener is still enabled, `--serve`, `--check-config`, and `--check-startup` stop with a migration message before starting listeners. Fix the configuration and restart manually. Single-agent interactive and one-shot terminal commands do not start listeners and can still use the old configuration. No service or stored history is automatically rewritten.

### Migrate local agent targets

If an older example set `agentMessaging.agents[].target.platform` to `"web"`, remove the retired agent entry or explicitly configure a replacement. Disabling `web.enabled` does not rebind the target.

- For standalone agent tools, follow the [Telegram example](AGENT-TOOLS.md#build-and-configure) using the new conversation's exact context and backend, and review `allowedSenders` before enabling it.
- For browser-based agent tools, follow [Connect Workspace agents to each other](PRIVATE-WORKSPACE.md#connect-workspace-agents-to-each-other) to enroll the new Workspace conversations explicitly. Do not just rename `"web"` to `"workspace"` or reuse a legacy browser ID: those conversations are separate.
