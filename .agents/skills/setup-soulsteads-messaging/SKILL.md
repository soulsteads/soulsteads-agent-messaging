---
name: setup-soulsteads-messaging
description: Set up Messaging, its connectors, and an agent harness.
version: 0.5.0
author: Scott Glover
license: Apache-2.0
platforms: [linux, macos]
---

# Set up Soulsteads Agent Messaging

Use this skill to choose and check a harness, configure chat connectors, and
bring up a user service on Linux or macOS. Messaging starts or resumes its own
harness-managed conversations. It does not sign in to the harness for you,
attach to your terminal conversation, or sandbox its tools.

## 1. Inspect the host and choose a setup

- Identify the OS, service account, and exact Messaging binary or source
  revision. Check the installed binary's `--version` and `--help`. Read the
  [setup guide](../../../docs/SETUP.md) and [service guide](../../../docs/MANUAL-SERVICE.md)
  for that revision; don't assume an older build has options from `main`.
- Check for existing services, configuration, and state without dumping secrets.
  If a service or bot is already in use, plan a backed-up change with a rollback
  path. Don't run a first-install helper over it or start a second consumer.
- Ask only for missing choices: which connectors, which users and conversations
  to allow, which harness and agent each should reach, and whether to prepare,
  install, or also start. One agent can serve multiple connectors. For distinct
  agents, use the supported [gateway bindings](../../../docs/SETUP.md#run-multiple-agents-in-one-gateway).
- Use a systemd user service on Linux or a LaunchAgent on macOS. If there is no
  usable user manager, offer an approved foreground run or the documented
  [container route](../../../docs/containers.md). A container doesn't automatically
  have the host's executable, home directory, or login.

## 2. Discover and verify the harness

Run this on the gateway host as the intended service account. Check configured
absolute paths separately if the executables are not on PATH.

```sh
for cli in claude codex opencode pi copilot soulsteads-harness; do
  if resolved=$(command -v "$cli"); then
    printf '%s: %s\n' "$cli" "$resolved"
  else
    printf '%s: not on PATH\n' "$cli"
  fi
done
```

- **Claude Code, Codex, Pi:** set `acp.defaultBackend` to `claude`, `codex`, or
  `pi`. Keep the built-in adapter; it still needs the corresponding CLI. Use
  `CLAUDE_CODE_EXECUTABLE`, `CODEX_PATH`, or `PI_PATH` in that backend's
  `acp.backends.<name>.env` when the native executable needs an explicit path.
- **OpenCode:** the default is `opencode acp`. If needed, set `acp.command` to
  the absolute path and keep `acp.args` as `["acp"]`.
- **GitHub Copilot CLI:** select `copilot`; it launches `copilot --acp --stdio`.
  Check CLI sign-in and Copilot entitlement, not just `gh` login. See the
  [Copilot setup](../../../docs/SETUP.md#github-copilot-cli-native-acp).
- **Soulsteads Harness or custom ACP:** verify the actual executable,
  documented stdio ACP arguments, and working directory. For `soulsteads`, use
  the explicit [harness configuration](../../../docs/SETUP.md#soulsteads-native-harness-opt-in-acp).
  Don't assume another installed CLI speaks ACP or silently switch harnesses.

Confirm the selected path is an executable file, not an alias or function.
Run its documented help or version command. Ensure the service can resolve the
same executable; a login shell's PATH can differ from systemd's or launchd's.
If missing, offer the official install instructions and get permission before
installing. Verify authentication separately with a supported status check or
have the operator sign in locally as the service account. Verify the intended
model, working directory, and permission policy. Never copy another account's
credentials. A configured `agentHome` must already exist and is not a sandbox.

## 3. Build and configure the connectors

Use a verified binary matching the docs, or build the inspected checkout with
`cargo build --release --locked --bin soulsteads-messaging`. Keep the default
features for Matrix or WhatsApp. Check help and version on the actual binary
that will run, not another copy on PATH.

- **[Telegram](../../../docs/SETUP.md#telegram):** for a fresh Telegram-only
  setup with Claude Code or Codex, use the Python 3.11+ helper. Inspect
  `python3 scripts/setup_gateway.py prepare --help`. Run `prepare` with
  `--backend`, `--telegram-user` (the allowed numeric **user** ID), `--env-file`
  (a private input file path), and `--binary`. Use `--harness-binary` if needed
  and reuse a custom `--root` on subsequent calls. Configure Telegram manually
  for other harnesses or combinations. Set `telegram.enabled`, supply
  `TELEGRAM_BOT_TOKEN`, and list allowed numeric user IDs. Starting Telegram
  removes the bot's webhook for long polling; use a dedicated bot or get an
  explicit handoff.
- **[Matrix](../../../docs/SETUP.md#matrix):** configure the homeserver,
  dedicated account and `MATRIX_ACCESS_TOKEN`, allowed Matrix user IDs, and
  rooms. Check the requirements for encrypted rooms.
- **[Mattermost](../../../docs/MATTERMOST.md):** configure the server, dedicated
  bot and `MATTERMOST_TOKEN`, allowed user IDs, and channels.
- **[Slack](../../../docs/SETUP.md#slack):** use the linked Socket Mode manifest,
  set `SLACK_BOT_TOKEN` and `SLACK_APP_TOKEN`, and restrict users and channel traffic.
- **[Discord](../../../docs/SETUP.md#discord):** use `DISCORD_BOT_TOKEN`, enable
  the Message Content intent, and set the intended user/channel permissions.
- **[WhatsApp](../../../docs/SETUP.md#whatsapp):** configure allowed senders and
  let the operator pair the intended account after startup is approved. Treat
  the QR code and persisted device state as credentials.
- **[Web chat/widget](../../../docs/SETUP.md#web-interface):** prefer loopback,
  and use exact allowed origins where required. Origin checks are not
  authentication. For the separate owner-only browser app, use the
  [Private Workspace guide](../../../docs/PRIVATE-WORKSPACE.md) if the selected
  version supports it. Don't reuse a connector or harness token as a workspace key.

For manual setup, start with the selected revision's examples and
[defaults](../../../src/defaults.json). Set the backend, enable only requested
connectors, and set narrow sender/room/channel allowlists where supported.
Check for environment overrides. Don't use a trigger as authorization or set
`allowAllUsers` to clear a validation error. Have the operator supply secrets
locally, in an owned mode-`0600` `.env` outside the checkout in the service
working directory. Use `{env:NAME}` where supported. Keep secret values out of
chat, tracked files, command arguments, units, screenshots, and reports.

### Combine connectors for one agent

Create **one** manual configuration and **one** service. Set the harness once
and merge just the requested top-level connector blocks; don't paste multiple
complete JSON documents or run the Telegram helper alongside the manual service.
For example, this routes Telegram and Slack to Codex. Replace the example user
and channel IDs with the actual allowlist before starting it:

```json
{
  "acp": { "defaultBackend": "codex" },
  "trigger": "!agent",
  "telegram": {
    "enabled": true,
    "token": "{env:TELEGRAM_BOT_TOKEN}",
    "allowedUsers": ["123456789"]
  },
  "slack": {
    "enabled": true,
    "allowedUsers": ["REPLACE_WITH_SLACK_MEMBER_ID"],
    "allowedChannels": ["REPLACE_WITH_SLACK_CHANNEL_ID"]
  }
}
```

Put the Telegram and both Slack credentials in the private `.env`. To extend
this configuration, add the selected `matrix`, `mattermost`, or `discord`
block from its guide and supply only that connector's credentials. For a
Telegram/Matrix/Mattermost example, see
[multiple connectors, one agent](../../../docs/MANUAL-SERVICE.md#multiple-connectors-one-agent).
All enabled connectors share the selected harness and service lifecycle, but
conversations and permissions stay platform-scoped. Keep one active consumer
per bot/account. A restart affects all connectors in that service. Verify each
connector independently; a working Telegram chat does not prove Slack connected.

## 4. Validate, install, and start separately

For manual setup, run the offline config check as the service account, from the
working directory that provides `.env` and relative paths. Set `WORKDIR`, `BIN`,
and `CONFIG` to the inspected absolute paths first:

```sh
(
  cd "${WORKDIR:?set the service working directory}" &&
  "${BIN:?set the Messaging binary path}" --check-config --config "${CONFIG:?set the config path}"
)
```

- **Preview:** From that same directory, run
  `"$BIN" --config "$CONFIG" service install --user --dry-run`. Review the
  binary, config, working directory, and service account. For guided Telegram,
  inspect the definition staged by `prepare` instead. Stop on invalid config,
  unresolved dependencies, or a conflicting service.
- **Install without starting:** With permission, run the manual installer
  without `--dry-run`, or the helper's `install-service` without `--start`.
  Read back the exact definition. The manual Linux installer doesn't reload,
  enable, or start a unit. On macOS no-start setup stages a plist outside the
  automatic-load directories; staged is not loaded.
- **Activate with explicit authorization:** On Linux, reload the user manager
  and start the exact installed unit as directed by the service guide. Enabling
  it for future logins is separate. On macOS follow the
  [LaunchAgent procedure](../../../docs/MANUAL-SERVICE.md#load-a-macos-launchagent)
  for a manual install. For guided Telegram follow its platform-specific
  activation instructions; `install-service --start` is not a preview and can
  enable login startup. Don't enable linger, expose a listener, or restart a
  live gateway just to check it.

## 5. Verify and report

1. Read back the exact unit/job status and verify the executable, config, and
   absence of immediate exits or restart loops. Keep diagnostics bounded and
   redacted. A running service doesn't prove connector or harness authentication.
2. With consent, have an allowed user send a harmless prompt with a unique
   short expected reply on each enabled connector. Check the reply and a
   follow-up reach the intended agent and conversation. Use separate authorized
   test accounts for denial checks. Don't send unsolicited messages, upload
   private documents, or grant blanket tool permissions to make a test pass.
3. Report the selected executable, backend, and connector scopes. Distinguish
   **configuration validated**, **installed/staged**, **running**, and **verified
   by a real round trip**. Provide the exact status and stop commands and name
   any missing login, pairing, or service-manager access. Reconcile an unknown
   start or send outcome before retrying.
