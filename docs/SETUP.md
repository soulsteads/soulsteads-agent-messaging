# Setup

**[Agent Messaging](../README.md)**  /  [All guides](guide.md)

Get one useful reply before adding other chat apps. Install and sign in to the
agent you want to use, then choose a setup path. Telegram has a guided
installer; compatible current source builds also let you configure connectors
from the private Workspace or headless CLI instead of editing a manifest.

| I want to… | Start here |
|---|---|
| Set up private browser chat, then connect apps | [Private Workspace](PRIVATE-WORKSPACE.md#quickstart-private-browser-no-chat-bot) |
| Configure from a terminal without the browser | [Headless setup](#set-up-without-the-browser) |
| Connect a particular chat app | [Find your platform](#find-your-platform) |
| Prepare an existing backend and edit its config | [Manual configuration](#how-manual-configuration-works) |
| Diagnose a connection | [Troubleshooting](#something-went-wrong) |

> [!NOTE]
> These instructions describe the current source tree. For a published
> v0.7.0 installation, use [its tagged setup guide](https://github.com/soulsteads/soulsteads-agent-messaging/blob/v0.7.0/docs/SETUP.md).
> Newer source-only controls are not proof that a released binary has them.

For the first reply, use a private chat or test channel, allow only intended
users, and keep tokens out of version control.

**Prefer help from your agent?** Start with the
[setup prompt](install-and-deploy.md#the-easy-way-ask-your-agent).

## Find your platform

| Platform | Setup guide | What you need |
|---|---|---|
| Telegram | [Guided or manual setup](TELEGRAM.md) | Dedicated bot; guided setup needs Claude Code or Codex on Linux or macOS |
| Matrix | [Account and service setup](MATRIX.md) | Default-feature build |
| Mattermost | [Bot and service setup](MATTERMOST.md) | Bot account in an allowed channel |
| Slack | [Socket Mode setup](SLACK.md) | Bot and app tokens |
| Discord | [Bot setup](DISCORD.md) | Bot token and Message Content intent |
| WhatsApp | [Linked-device setup](WHATSAPP.md) | Default-feature build and QR pairing |
| Private browser workspace | [Single-owner setup](PRIVATE-WORKSPACE.md) | Private browser access |

For manual setup, [build the binary](#before-you-start), then
[configure a backend and connector](#how-manual-configuration-works). If you
prefer Docker or Podman, use the [container guide](containers.md).

## Set up without the browser

If the Messaging binary and your chosen backend are already installed, create a
private standalone Workspace without starting a service. This also creates the
`local` agent and its private manifest; no browser enrollment is needed to
configure it from the local terminal.

```sh
soulsteads-messaging workspace setup --prepare --backend codex
soulsteads-messaging workspace configure wizard
soulsteads-messaging workspace configure status
```

By default the configuration lives at
`~/.soulsteads/messaging/workspace/workspace.json`. Use `--config PATH` for a
different private gateway manifest and `--agent ID` for a different agent.
Run setup edits while Messaging is stopped and from its service working
directory if you rely on a local `.env` file. Edits validate and save the
configuration atomically; they do not start clients, authenticate against a
provider, or change a running conversation.

**Guided terminal setup.** The optional `wizard` walks through these choices:

1. Choose an installed backend and its new-session model/reasoning-effort IDs.
2. Select or enroll a reviewed native Harness endpoint preset.
3. Choose an approved agent working directory.
4. Stage a chat connector with hidden credential input.

Each stage is separately confirmed and saved. Skip a stage or use `:cancel`
to exit without saving the current stage; earlier confirmed stages remain.
The summary reports how many stages were confirmed.

**What saved means:** the wizard does not discover remote models, test credentials,
start services, or change an existing conversation. Start or restart Messaging
separately after review, then verify a real reply.

If you prepared an empty Workspace with `workspace setup --prepare --setup-only`,
issue its first-owner enrollment code as shown by the setup command, install
your chosen backend, and run `workspace configure wizard` while stopped. Its
first stage completes the existing Workspace with that reviewed backend and
optional directory (native Harness can use existing reviewed config and home
or generate a new dedicated profile as described below). Owner state is retained. No browser is needed for these local edits;
browser owner enrollment is still required to use the browser UI.

For non-interactive automation, use `workspace configure --help` and the
individual scriptable commands below, not the wizard.

**First native Harness profile without a browser.** In a prepared setup-only
Workspace with its owner code already issued, the wizard can either use an
existing reviewed native config/home or generate a new dedicated no-tools
profile. The host must explicitly set the reviewed `HARNESS_BASE_URL` and
install native Harness. For example, with your intended host environment
already set, run:

```sh
soulsteads-messaging workspace configure native-harness --protocol openai-compat --model your-model-id
```

For a provider using the Responses API, select `openai-responses` and pass
`--use-host-key` with the host's privately supplied `HARNESS_API_KEY` variable
available to the Messaging service. The same flag is optional for Chat
Completions providers requiring a key. Never put the key in arguments,
command history, or chat. The saved profile retains only the host key reference;
the destination and model are pinned, no provider request occurs, and setup
reuses the existing saved port. The dedicated profile does not gain tools or
change prior reviewed profiles. Start Messaging separately and send a first
message to verify model access. Status shows the saved model and protocol,
not private endpoint URLs or key values.

**Correct a generated native Harness model (keep previous history).** If
the first reply fails due to an incorrect model or key, the owner web guide
offers **Correct model or API key** for a dedicated generated native profile.
Review and save or cancel, then restart and start a new chat; the existing
host-approved endpoint and previous chat/profile remain intact. For a
headless Workspace, stop Messaging, inspect saved status and explicitly
choose the credential mode and confirm:

```sh
soulsteads-messaging workspace configure model --protocol openai-compat --model your-model-id --no-key --confirm
```

Use `--host-key` instead of `--no-key` if the privately supplied host
`HARNESS_API_KEY` reference is needed. Responses API requires the host key.
The existing host-approved `HARNESS_BASE_URL` must match the saved endpoint.
No raw key or replacement URL is accepted as a command argument. The local
wizard also offers the correction stage for eligible generated profiles,
with an explicit save prompt. Cancellation leaves that stage unchanged.
The previous key is never silently copied, no model is contacted or service
started, and old chat/profile data are retained; restart and start a new chat
to test actual model access. Reviewed existing host Harness profiles and
endpoint presets keep their existing host-managed workflow.

**Connect a chat app after your first Workspace reply.** Save the optional
connector credentials and explicit allowed users with the connector disabled.
Start Messaging and get an actual reply in Private Workspace first; a saved
model and an available launcher do not prove the provider works. If using a
bot-token connector, stop Messaging and explicitly run its supported
`workspace configure test` identity check before enabling it. Authentication
success does not prove delivery, and the offline `workspace configure status`
reports saved credentials, configuration and unchecked model replies, not
live verification. Whether using the web guide or the terminal, enable and
restart separately after that first reply, then test delivery in each enabled
chat app. A generated native profile cannot be corrected with the dedicated correction
command while an external connector is enabled; review the model, approved
endpoint and connector configuration on the host. Existing settings are not
silently changed.

For an interactive terminal, choose a connector and follow the prompts.
Credentials are not echoed, and cancelling or declining
confirmation leaves the saved manifest unchanged. This is only staged setup,
not a provider sign-in or connection test.

```sh
soulsteads-messaging workspace configure connector telegram --interactive
```

For scripts, prepare a private mode-0600 input JSON
file with `{"token":"{env:TELEGRAM_BOT_TOKEN}"}`, and supply the named token in
the service environment (never in command arguments or a checked-in file).
Replace the sample user ID below with the user you intend to admit.

```sh
soulsteads-messaging workspace configure connector telegram --disable --allow-user 123456789 --details-stdin < private-telegram.json
soulsteads-messaging workspace connectors
```

The corresponding private JSON keys are `accessToken` and `homeserver` for
Matrix, `token` and `url` for Mattermost, `botToken` and `appToken` for Slack,
and `botToken` for Discord. WhatsApp uses host-side pairing instead of
credentials in this file. See the relevant platform guide above for creating
the bot and obtaining user IDs. The same JSON input may also contain typed
advanced connector settings, for example `{"threadIsolation":true}` or
`{"attachments.maxFilesPerMessage":2}` where supported. Use `--disable` to
turn a connector off. To explicitly verify the saved credential's identity
without starting a consumer, first leave the connector disabled. After a
successful Workspace reply, stop Messaging and run:

```sh
soulsteads-messaging workspace configure test telegram
soulsteads-messaging workspace configure connector telegram --enable
```

Run the test only when you intend to contact that credential's reviewed
provider identity endpoint. For a Matrix or Mattermost identity check use an
explicitly reviewed HTTPS or literal loopback HTTP URL. The test result
applies to the current saved credential/destination snapshot, including
resolved private environment references; changing it requires another check.
Slack bot authentication alone does not verify the app-level Socket Mode
token, and WhatsApp requires pairing. A successful identity check does not
prove delivery or an active consumer.

Specify your Matrix homeserver or Mattermost server
explicitly, even if a default is displayed elsewhere; a credential must not
implicitly be sent to an unreviewed destination. If a host has deliberately
enabled an allow-all policy, the CLI refuses a restricted-list edit until that
policy is corrected by the host. Saved settings are not proof of a live connection.

Attachment limits are whole numbers. Private Workspace accepts a configured
ceiling of at most 4 images and 5 MiB per image; the selected backend can impose
smaller per-image and total-byte budgets (shown by the composer). Telegram
accepts at most 16 attachments and 20 MiB per file. These are ceilings, not
guarantees of delivery. Run `workspace configure status --json` to inspect the
saved attachment values, supported ceilings, and guidance. An existing saved
value outside a ceiling is retained until edited; runtime limits still apply.

**Choose a backend and defaults.** Install and configure the backend first;
Messaging selects its launcher and stages options for future sessions, not
provider sign-in. For example:

```sh
soulsteads-messaging workspace configure backend pi --model your-model-id
```

For Codex, Claude Code, OpenCode, Pi and Copilot, configure the model provider
and its credentials using that backend's native configuration. For the
dedicated native Soulsteads Harness backend, first prepare its reviewed
provider TOML and state directory as described in
[Native Harness Workspace setup](PRIVATE-WORKSPACE.md#native-harness-endpoint-and-model-presets-host-enrollment).
The TOML must use `provider.base_url_env = "HARNESS_BASE_URL"` and the main
model must be advertised by the backend. In a fresh dedicated profile, enroll
the current endpoint and model as the baseline using a private JSON object
with `baseUrl` and `model` (no credentials in the URL). Then enroll other
approved endpoint/model pairs under distinct preset IDs. Enrolling an
additional pair does not select it. Review ownership and access for each
destination: selecting a different endpoint can send the existing provider
credential and prompt data there.

```sh
soulsteads-messaging workspace configure endpoint baseline --enroll-stdin < baseline.json
soulsteads-messaging workspace configure endpoint another --enroll-stdin < another.json
soulsteads-messaging workspace configure endpoint another
```

Run `workspace configure status` to list saved endpoint-preset IDs and see the selected choice without showing URLs.
The first baseline must match the resolved existing Harness endpoint and
current session-default model if set. Endpoint presets currently require a dedicated Workspace-only, non-linked
agent with no external connector or active Agent Network binding. For a native
Harness agent that also handles Telegram, Slack or another external connector,
configure the reviewed provider endpoint directly in its private Harness TOML
before setup and preserve its session destination. Use a separate dedicated
Workspace agent when you want preset selection. Endpoint identity checks still
apply. TLS URLs and
literal loopback HTTP URLs are supported; URLs with embedded credentials,
queries, or fragments are refused. Endpoint changes do not silently resume
old sessions at a different destination.

**Choose the agent's working directory.** The host can enroll an existing
reviewed path and select it in one stopped-gateway edit, or select a previously
enrolled label. The path must be absolute, without symlinks or unsafe write
access, and controlled by the service user or root. Messaging retains the
previous working directory as a restorable choice; it does not import, move
or copy agent profile files.

```sh
soulsteads-messaging workspace configure directory project --path "$HOME/project"
soulsteads-messaging workspace configure status
soulsteads-messaging workspace configure directory previous
```

A Hermes or OpenClaw profile directory requires an explicitly reviewed
separate `--working-directory PATH`; it is not eligible as a launch directory
itself. When the type is unconfirmed, select with `--confirm` only after
reviewing it. `@default` requests the normal Messaging session directory.
The status lists choice labels, detected type and availability, not private
paths. Changes only affect the agent's default cwd; a backend-specific
working directory still takes precedence (native Harness uses its reviewed
workspace grant). Existing conversation bindings are not moved to a changed
cwd; restore the previous directory to resume or deliberately create a new
chat through an already approved backend choice.

**Check and start.** Validate your edited manifest and run in the foreground:

```sh
soulsteads-messaging --config "$HOME/.soulsteads/messaging/workspace/workspace.json" --check-config
soulsteads-messaging --config "$HOME/.soulsteads/messaging/workspace/workspace.json" --serve
```

Alternatively restart an already installed service using its normal service
manager. Check a real reply on your intended chat app before calling its
connection ready. The browser login remains separate if you decide to use it
later.

## Before you start

You need Rust/Cargo and Git to build the bridge from source. The Telegram helper
also needs Python 3.11+ and a systemd user session on Linux or a logged-in GUI
session on macOS.

**Build it** from this repository's directory:

```sh
mkdir -p .build-tmp

# Telegram, Mattermost, Slack, Discord and Private Workspace:
cargo build --release --locked --no-default-features --bin soulsteads-messaging

# Everything, including Matrix and WhatsApp (downloads their SDKs):
cargo build --release --locked --bin soulsteads-messaging
```

The first build downloads dependencies and can take a while.

### How manual configuration works

- **Configuration file.** The bridge reads `soulsteads-messaging.json` from the
  directory it runs in, or the file you pass with `--config`. Anything you omit
  falls back to the [configuration defaults](../src/defaults.json), which list
  the core options; gateway, Private Workspace, and other opt-in sections are
  documented in their own guides and are not all present there.
- **Secrets.** Keep tokens out of the configuration file. Put them in an
  environment file and refer to them as `"{env:NAME}"`. The bridge reads `.env`
  and `.env.local` from its working directory, and real environment variables
  take precedence. [`.env.example`](../.env.example) lists the common
  connector and session variables; backend- and feature-specific variables are
  documented with those features. Never commit real values.
- **Choose an agent.** `acp.defaultBackend` selects the agent. Built-in backends
  are `opencode` (the default), `claude`, `codex`, `pi`, `copilot`, and the
  opt-in `soulsteads` native harness (see
  [Soulsteads native harness](#soulsteads-native-harness-opt-in-acp) below). For example,
  `{"acp": {"defaultBackend": "claude"}}`.
- **Use an existing agent home (optional).** Set `acp.agentHome` to an absolute
  directory or `~/…` path to run new ACP and native sessions in that exact
  directory, so the agent reads its normal `AGENTS.md`, `CLAUDE.md`, OpenCode
  configuration, and other runtime files. The directory must already exist; it
  is canonicalized at startup and is never created or copied into. A backend can
  override it with `acp.backends.<backend>.agentHome`; an explicit empty string
  there disables the inherited home for that backend. Do not combine this with
  OpenCode's legacy `acp.profileDir` copy mode.

  ```json
  {
    "acp": {
      "defaultBackend": "claude",
      "agentHome": "~/agents/shared",
      "backends": {
        "codex": { "agentHome": "/srv/agents/codex" },
        "pi": { "agentHome": "" }
      }
    }
  }
  ```

  Changing, enabling, or disabling an agent home intentionally prevents an old
  chat binding from resuming in a different identity. Use `/clear` to forget a
  retained binding; it will not delete a session outside the configured home.
- **Check, then run.**

  ```sh
  ./target/release/soulsteads-messaging --check-config   # loads config, starts nothing
  ./target/release/soulsteads-messaging --serve          # starts enabled connectors
  ```

  For all command-line options, run `./target/release/soulsteads-messaging --help`.

### Run multiple agents in one gateway

On Unix, use a gateway manifest when different bots or accounts should
reach different agents. Each connector belongs to the agent entry that enables
it. One agent can enable several connector types; two agents can enable the same
type with different bot accounts. The gateway does
not choose an agent from message text. A regular configuration without `agents`
still runs one agent and keeps its existing state paths.

For example, create `gateway.json` with a Telegram bot for one agent and a Matrix
account for another (replace the example IDs and paths):

```json
{
  "stateDir": "/srv/messaging/state",
  "agents": [
    {
      "id": "build",
      "config": {
        "acp": { "defaultBackend": "codex", "agentHome": "/srv/agents/build" },
        "telegram": {
          "enabled": true,
          "token": "{env:BUILD_TELEGRAM_TOKEN}",
          "allowedUsers": ["123456789"]
        }
      }
    },
    {
      "id": "research",
      "config": {
        "acp": { "defaultBackend": "opencode", "agentHome": "/srv/agents/research" },
        "matrix": {
          "enabled": true,
          "homeserver": "https://matrix.example.org",
          "accessToken": "{env:RESEARCH_MATRIX_TOKEN}",
          "allowedUsers": ["@operator:example.org"],
          "allowedRooms": ["!research:example.org"],
          "strictAllowedRooms": true
        }
      }
    }
  ]
}
```

As the service user, create the state directories with mode `0700` (the parent
must already exist) and ensure the configured ACP homes exist. Use the canonical
absolute state path, without symlinks. Put the named credentials in a private
`.env` in the service's working directory or in its environment. Then run:

```sh
mkdir -m 700 /srv/messaging/state
mkdir -m 700 /srv/messaging/state/build /srv/messaging/state/research
soulsteads-messaging --check-config --config gateway.json
soulsteads-messaging --serve --config gateway.json
```

`--check-config` checks local configuration without starting connectors. The
same manifest can be passed to the [service installer](MANUAL-SERVICE.md).
Use `--check-config`, not `--settings`, for a gateway manifest. CLI prompts and
the interactive console still require a single-agent configuration.

- **Bindings:** This mode supports Telegram, Matrix, Mattermost, Slack,
  Discord, and WhatsApp. For browser chat, configure [Private Workspace](PRIVATE-WORKSPACE.md). Provide explicit Matrix access tokens. For Slack, set
  `slack.botToken` and `slack.appToken`; for Discord, set `discord.botToken`.
  The gateway Slack bot also needs `users:read`: the service checks that the
  installed bot and Socket Mode connection belong to the same Slack app.
  Put `{env:NAME}` references in each agent entry; standalone token environment
  variables are not inherited across agents. Use distinct bot accounts and avoid
  overlapping room/trigger rules that would let two agents answer the same
  message. Configure allowlists inside each
  agent entry; legacy connector environment overrides are not applied.
  `{env:NAME}` still works in each agent's settings. Pass provider variables
  through the agent's `acp.env` or `acp.backends.<backend>.env` rather than
  relying on full process environment inheritance.
- **WhatsApp:** A default-feature gateway can run one WhatsApp binding. Add
  `whatsapp.enabled` and its `allowedUsers` to the chosen agent. Leave
  `whatsapp.authFolder` unset: the service uses an owner-only
  `stateDir/<id>/whatsapp/` directory. After restart, open `pairing-qr.svg`
  in that directory on the host and scan it from Linked Devices. The pairing
  QR is never served by Workspace. Do not point two services at the same account.
- **State:** Each ID has its own `sessions.json`, generated `sessions/`
  workspaces, and Matrix SDK store under `stateDir/<id>/`. Keep IDs stable, do
  not reuse an ID for a different agent/account, and do not run another gateway
  against the same state or bot while this one is active. No legacy history is
  imported automatically. This keeps gateway conversation state separate; it
  does not sandbox native agents or isolate their Unix user, login state, or
  filesystem permissions.
- **Limits:** The native session picker, chat-triggered service restart,
  Mattermost turn receipts, Telegram Skillstore review bindings, and local
  `agentMessaging` are not available in this mode. Keep using a single-agent
  configuration if you need one of those features. Stop/restart the shared process to apply configuration changes.

### Inspect chat connector setup from the CLI and Workspace

For an existing private gateway manifest, use the same owner-only file that the service uses:

```sh
soulsteads-messaging workspace connectors --config /absolute/private/gateway.json
```

Add `--json` for each enrolled agent's saved setup fields and required
credentials, including Slack's two tokens, the Matrix homeserver and Mattermost
server URL, and an admitted-user policy. Values of credentials and host-owned
destinations are not exposed. WhatsApp requires pairing rather than an API key;
the browser Workspace has its own access key.

The Workspace cards distinguish saved setup from the actual running connection.
**Configured** means the required setup fields are present, not that a provider
accepted the credential. **Connected** means the running transport acknowledged
its connection or poll; it does not guarantee message delivery. An old or
disconnected observation is not reported as working. The open Configuration
panel refreshes observations every ten seconds and when reopened, without
changing unsaved edits. A connected observation expires after 120 seconds;
failed status reads show Unknown. Reload explicitly to refresh saved settings.
The separate CLI live view uses the same authenticated
loopback owner API:

```sh
soulsteads-messaging workspace connectors --access-key-stdin --config /absolute/private/gateway.json
```

Provide the Workspace key via trusted private non-terminal input, never as a
command argument. Without that flag, status is read-only saved configuration
only. Neither status path starts a second consumer or probes a provider.
Credentials and provider destinations remain host-managed in this slice. Existing
Workspace edits are still staged until restart; live credential setup and
per-connector apply are tracked in [#274](https://github.com/soulsteads/soulsteads-agent-messaging/issues/274).

To explicitly check a **saved Telegram credential** from the CLI:

```sh
soulsteads-messaging workspace test-telegram --agent research --config /absolute/private/gateway.json
```

Or select Telegram in the authenticated Workspace Configuration and choose
**Test saved Telegram connection**. This checks the official Bot API identity
and whether a webhook conflicts with polling; it does not remove the webhook
or read/acknowledge messages. A successful check does not mean a consumer is
active or that messages have been delivered. Credential entry and activation
without restarting remain separate work under #274. The CLI returns a nonzero
exit status if the credential or polling readiness cannot be verified.

### Apply an already-saved Telegram token without restarting (opt-in)

A gateway operator may explicitly enroll the authenticated, direct-loopback
Private Workspace by setting `privateWorkspace.telegramLiveApply: true` in its
owner-only manifest before starting the gateway. This grants only a live
handoff of an **already-enabled** Telegram connector to a token already saved
by the host for the same bot and provider origin. It does not grant browser or
CLI credential-file writes, new bot identity, connector enablement, or sender
policy changes. Existing gateways do not gain this capability implicitly;
native command, skill review, and drop-pending modes are not supported.

After the host saves a replacement token, open its Telegram card in
Configuration and choose **Apply saved Telegram token**. The current poll
must settle at an idle boundary; invalid credentials, a different bot, webhook
conflicts, active work or changed policy refuse the apply. The candidate
resumes the exact cursor without deleting a webhook or discarding backlog.
The result distinguishes a new generation starting from a verified polling
response; reload Configuration to see the current connection status. A
verified poll does not establish message delivery. If the old token has
already been revoked and the old poll cannot settle, the operation may be
deferred; do not blindly retry or replay work. If a controlled Telegram poller
exhausts its retry budget, its Configuration card reports that Telegram polling
has stopped (degraded). Other connections keep running. Live apply is
unavailable in this state: the host operator must recover the connector,
reviewing the saved token and any uncertain prior work. No automatic cursor
reset, credential rollback, or replay is attempted.

The CLI calls the same owner-authenticated local Workspace operation:
```sh
soulsteads-messaging workspace apply-telegram --agent research --config /absolute/private/gateway.json --access-key-stdin
```
Supply the Workspace access key through trusted private **non-terminal standard
input** (for example, a password manager's secret input), never as a shell
argument. The CLI opens and closes only its own login session. It never edits
the manifest or emits the token. Other configuration changes remain staged;
other chat connector credential entry and live setup remain under #274.

For an existing enrolled, already-enabled **inline-token Telegram** connector,
the host may also explicitly enroll `privateWorkspace.telegramCredentialWrite:
true` before service startup along with `telegramLiveApply: true`. This is not
enabled on older hosts and does not override environment-managed credentials.
An authenticated owner sees a write-only **Replacement Telegram bot token**
field. The service verifies the candidate for the same admitted bot and polling
origin, waits for an idle handoff, joins the old generation, and only then
atomically saves the token and starts the replacement at the exact settled
cursor. Busy, invalid, stale or unauthorized requests do not write. If durable
publication cannot be confirmed, the affected connector stops for safe operator
recovery; no blind rollback or replay is attempted. A token that later stops
authenticating may still leave Telegram degraded.

The CLI uses the same owner-authenticated operation:

```sh
soulsteads-messaging workspace rotate-telegram --agent research --config /absolute/private/gateway.json --credentials-stdin
```

Provide the access key and replacement token as a private JSON input object with
keys `accessKey` and `token` through non-terminal stdin. Never place them in
shell arguments, shell history or chat. Credentials are never returned by the
configuration API or CLI. This is same-identity rotation, not new bot enrollment.
Provider destinations and other platform credentials remain host-managed.

### Inspect and validate settings locally

```sh
./target/release/soulsteads-messaging --settings --help
./target/release/soulsteads-messaging --settings list
./target/release/soulsteads-messaging --settings get /web/port --json
./target/release/soulsteads-messaging --settings validate --config ./custom.json --json
```

Settings reads `soulsteads-messaging.json` in the current directory by default.
An absent default file uses the embedded defaults. Settings accepts readable,
regular config and project dotenv files of up to 1 MiB each, including symbolic
links to those files. Settings uses the usual project dotenv and process
environment precedence.

`list` reports canonical default paths and selected, documented optional
settings present in the file. `get` accepts a JSON Pointer from that list.
The output contains paths and source labels only. Arrays are listed as a
single setting. Legacy `toolMessages` and `web` arrays replace their default
child paths with `/toolMessages` and `/web`, respectively. An array-valued
`web` section does not enable the Web connector; use an object to configure it
or apply Web environment overrides. Credential fields and arbitrary input keys
are omitted.
`configured` means the file declares the setting, including declarations
that use an environment placeholder or a supported legacy alias. `env_override`
means the startup override logic applied an environment value to that setting.
`default` identifies an embedded default path with neither of those sources.
The labels describe declarations and overrides, so normalization can still
repair a configured value. Environment settings consumed separately by a
connector or the access policy are outside this inventory.

`validate` checks strict JSON, normalization, connector access policy, ACP agent
homes, agent messaging configuration, the session store path requirement, enabled
Web port range, and build support for enabled Matrix and WhatsApp connectors.
It also checks existence, ownership, and permissions for configured Mattermost
turn receipts, enabled Telegram Skillstore review receipts, and agent review
queue directories, without locking or reading the journals. Successful JSON
output is `{"valid":true}`.
Failures exit nonzero with a sanitized category and guidance on stderr and empty
stdout. Validation performs local checks only. Connector connectivity,
credentials, and service status are outside the scope of validation.

> [!WARNING]
> **Enabled remote connectors require an explicit access policy.** Set
> `allowedUsers` to your own user ID. An empty list is rejected at startup and by
> `--check-config`, unless you deliberately set `allowAllUsers: true`. That opt-in
> admits everyone who can reach the bot; it does not disable ignore lists. The
> environment variable `<PLATFORM>_ALLOWED_USERS` (for example
> `SLACK_ALLOWED_USERS`, a comma-separated list) overrides the configuration file
> when it is not empty. For an existing installation, update the allowlist and
> run `--check-config` before restarting.

Requests start with the `trigger` prefix (`!oc` by default; set `"trigger"` in the
configuration to change it). Each connector's section says when it answers without one.

---

## Soulsteads native harness (opt-in ACP)

The optional Rust harness can run as the explicit `soulsteads` backend. It is a
separately installed executable, not a bundled adapter or an alias for OpenCode.
The default backend remains `opencode`; selecting `soulsteads` requires an
explicit command and arguments:

```json
{
  "acp": {
    "defaultBackend": "soulsteads",
    "backends": {
      "soulsteads": {
        "command": "/opt/soulsteads/bin/soulsteads-harness",
        "args": ["--config", "/srv/agent/harness.toml", "--home", "/srv/agent/state", "acp"],
        "agentHome": "/srv/agent/workspace",
        "env": {"HARNESS_BASE_URL": "{env:HARNESS_BASE_URL}"}
      }
    }
  }
}
```

Prepare the harness configuration separately: select its model, instructions,
skills, MCP servers and tool grants there. The existing `agentHome` directory
must match the harness's granted workspace; the harness refuses a different ACP
cwd. This directory setting does not generate harness configuration or imply
Agent Home's automatic configuration translation supports the native harness.
Without a matching workspace configuration, per-conversation workspace creation
alone is not sufficient for this harness.

The bridge uses ordinary ACP negotiation, permission requests and persisted
session bindings. Native execution and history remain owned by the harness.
Configured environment entries are explicit; the child otherwise receives the
same restricted ambient environment as the other non-OpenCode backends, not the
whole bridge environment. If the provider needs a credential, name it in the
harness configuration and pass only that required variable through the backend's
`env` using `{env:NAME}`. The bridge does not log in, copy credentials or silently
switch models. Never put credential values in tracked configuration.

For the built-in `soulsteads` backend, text sent in an active Matrix thread is
acknowledged as queued, not live steering. Up to eight pending messages are kept
in memory and submitted in FIFO order on the same native session, each only
after the previous prompt returns `end_turn`. The existing thread collector
retains their output. Cancellation, a non-successful prompt result, disconnect,
or collector shutdown discards unsubmitted messages; restarting does not restore
them. Already submitted prompts are never retried automatically. Image follow-ups
are rejected without submission. Other ACP backends keep their existing steering
behavior.

Native capabilities and limits apply: unsupported controls fail rather than
being emulated by another harness. Separate conversation bindings do not provide
filesystem isolation when they share one configured workspace. This integration
is not an OS sandbox or general ACP/editor/platform certification.

## Pi custom provider keys

If Pi works directly but Messaging reports a prompt or generation failure, use
`/bridge-config pi auth` to check its credential setup. For custom providers,
the gateway may be missing a scoped variable; this is one possible cause, not
a diagnosis from a generic ACP error. There are two separate references:

1. In the Pi profile's `models.json`, set the custom provider's `apiKey` to
   `"$PROVIDER_API_KEY"` (or `"${PROVIDER_API_KEY}"`). This tells Pi to read the
   key from its own environment.
2. Set `PROVIDER_API_KEY` in the gateway's service environment or project dotenv
   file, and add the explicit forwarding rule to its settings:

   ```json
   {
     "acp": {
       "backends": {
         "pi": {
           "env": {"PROVIDER_API_KEY": "{env:PROVIDER_API_KEY}"}
         }
       }
     }
   }
   ```

In a multi-agent gateway, add the same rule to the Pi agent's **inline**
configuration, at `agents[].config.acp.backends.pi.env`. For example, merge
this fragment into that agent's existing settings (keep its other fields):

```json
{
  "agents": [
    {
      "id": "writing",
      "config": {
        "acp": {
          "backends": {
            "pi": {
              "env": {"PROVIDER_API_KEY": "{env:PROVIDER_API_KEY}"}
            }
          }
        }
      }
    }
  ]
}
```

In a container, pass the variable through the service configuration; exporting
it on the host doesn't make it available inside a running container. Restart the
gateway and test a short prompt. Keep the real key out of JSON files and chat.
This mapping is only for the environment-backed custom provider, not for normal
Pi logins.

## GitHub Copilot CLI (native ACP)

Copilot uses its own [ACP server](https://docs.github.com/en/copilot/reference/acp-server),
not one of this project's bundled native-protocol adapters. Install Copilot CLI
on the bridge host, make `copilot` available on the service user's `PATH`, and run
`copilot login` as that user with an account entitled to Copilot. GitHub CLI
authentication alone does not establish Copilot entitlement.

Select the backend in your configuration:

```json
{
  "acp": {
    "defaultBackend": "copilot",
    "agentHome": "~/agents/helper"
  }
}
```

`agentHome` is optional and must already exist. Without it, the bridge uses its
normal per-conversation workspace. The default launch command is
`copilot --acp --stdio`. An existing conversation can switch with
`/backend copilot`; its saved Copilot binding is independent of other backends
and resumes after a bridge restart once Copilot has persisted the conversation.
The tested Copilot CLI does not retain a session created only by control queries
before its first prompt. Before using separate one-shot CLI invocations for model
controls, send a text prompt once; if an empty session was lost after exit, use
`/clear` to forget its stale bridge binding. Long-lived conversations can query
and switch models within the same process normally.
Command, argument, environment and home
overrides use `acp.backends.copilot`, for example:

```json
{
  "acp": {
    "defaultBackend": "copilot",
    "backends": {
      "copilot": {
        "command": "/opt/copilot/bin/copilot",
        "args": ["--acp", "--stdio"],
        "env": {
          "COPILOT_HOME": "/srv/copilot",
          "COPILOT_GITHUB_TOKEN": "{env:COPILOT_GITHUB_TOKEN}"
        }
      }
    }
  }
}
```

The environment override is optional: normal `copilot login` uses the native
credential store. For headless authentication, keep the token in a private
environment file, not JSON or chat. Copilot backend processes receive the same
restricted ambient environment as the other non-OpenCode backends; custom
`COPILOT_HOME`, token, model or provider variables must be explicitly passed in
`acp.backends.copilot.env`. The bridge does not perform a login flow or add
`--allow-all`, `--allow-all-tools`, or other permission-bypass flags.
The existing connector approval rules apply; without a supported interactive
approval route, ACP permission requests are cancelled, not implicitly granted.

Copilot's ACP support is a public preview. Use `/models` to inspect the session's
advertised choices and `/model <model-id>` to select one, or use
`/config model <model-id>`. The bridge uses ACP `session/set_config_option` and requires the
returned configuration to confirm the selected model. `/model` queries the
current selection. Model, mode, session and MCP features depend on the installed
CLI and what it advertises; not every native slash
command is available through ACP. Guided Telegram setup and the optional local
agent-tools harness remain limited to their documented backends. Adding Copilot
does not qualify unattended shell execution, cancellation cleanup, or every live
connector combination.

For a real inference and restart/resume check through the compiled messaging
CLI, explicitly opt into a saved native login:

```sh
COPILOT_LIVE_HOME="$HOME/.copilot" cargo test --locked --test live_copilot -- --ignored --nocapture
```

Alternatively, supply `COPILOT_GITHUB_TOKEN` securely in the environment; the
test then uses a fresh Copilot home unless `COPILOT_LIVE_HOME` is also set.
The test sends only synthetic text, checks an exact reply, then restarts the
bridge and verifies the same session recalls a random test word. It starts no
chat connectors and grants no blanket tool permissions. A supplied native home
retains these synthetic test sessions; failures retain private diagnostic state
outside the checkout. Live inference needs network access and may consume
Copilot credits. Self-contained fixture tests run without credentials as part
of `cargo test --locked`.

## Telegram

Create a BotFather bot and verify a private reply. See the [Telegram setup guide](TELEGRAM.md).

## Matrix

Set up an account and room, then choose an artifact that supports your room. See the [Matrix setup guide](MATRIX.md).

### Matrix display options

See [Matrix display options](MATRIX.md#matrix-display-options).

## Mattermost

Create a bot account, add it to a channel, and verify a reply. See the [Mattermost setup guide](MATTERMOST.md).

<a id="shell-activity-across-chat-apps"></a>

### Tool activity across chat apps

In the default `toolMessages.mode: "events"` mode, the bridge uses shared
activity labels for standard ACP tool calls, including terminal execution,
reading, writing, editing, and searching. Each app formats its own post.
Where grouped activity is supported, the bridge edits each
activity page rather than posting a new notice for every status. Final replies
stay separate and follow the configured thread routing.
Each standard operation reports its own running and terminal status. If a
backend does not send a terminal status, the notice says **outcome unavailable**.
Repeated MCP calls from the same server, and repeated dynamic calls from
the same namespace, share one notice per tool name with a count and status.
It stays running while any call is active, then shows failed if any call
failed, or completed if all succeeded. If the turn ends without every
outcome, the notice says so and still shows any known failure. Distinct
shell invocations always keep their own rows. A read or search performed
inside a shell command is still one terminal call unless the backend reports
a separate tool call. Messaging does not infer tools from the command text.
Correlated notices show the tool name, count, and status without the
individual calls’ arguments, even with `toolMessages.showArguments` enabled.
Argument visibility for other notices and separately selected tool output
are unchanged.

Private Telegram chats show grouped command previews by default. Telegram
groups and other connectors still require `toolMessages.showCommandPreview:
true`. With the setting explicitly `false`, only status stays visible. A
preview shows the first line of the command and its status, not the tool's
output. Long previews are shortened. A simple
literal shell wrapper such as `/bin/bash -lc "git status"` displays its inner
command; complex or ambiguous invocations remain literal. The preview masks
recognized credential values (common token/password flags and assignments,
authorization headers, and URL credentials) and the rest of that line rather
than guessing where a quoted or escaped value ends. **This is best-effort,
not a secret detector:** unrecognized credentials, paths or URLs may remain.
Set `toolMessages.showCommandPreview: false` in shared or sensitive rooms.
The older `toolMessages.showOpenCodeCommandPreview` setting still applies only
to Telegram OpenCode; either explicit `false` takes precedence for that
backend. Commands with no reported result
are labeled **outcome unavailable**.

In the private Workspace, a host that explicitly enables
`toolMessages.showArguments: true` sees the compact, filtered command inline
in expanded Tool activity. The separate **Show command** disclosure contains
the original bounded reported command, which may include secrets. Commands
stay hidden by default in the Workspace. This argument policy is unchanged.

Separate tool output is off by default. To keep receiving selected results,
set `toolMessages.showOutputFor` explicitly (for example, `["bash"]`). This
does not change the preview settings or expose general tool arguments.
Explicit Matrix terminal-thread routing and non-default presentation modes
keep their existing behavior.

## Slack

Create and install a Socket Mode app for DMs or channel mentions. See the [Slack setup guide](SLACK.md).

## Discord

Create a bot in the Developer Portal, invite it, and check its reply. See the [Discord setup guide](DISCORD.md).

## WhatsApp

Pair the bridge as a linked device. See the [WhatsApp setup guide](WHATSAPP.md).

## Web interface

Configure [Private Workspace](PRIVATE-WORKSPACE.md) for authenticated browser chat. Moving from an earlier installation? See [legacy web chat migration](WEB.md).

## Something went wrong?

### Setup cannot find Claude Code or Codex

Check that the selected CLI works in the same Linux account. If it is installed
outside `PATH`, pass its full path with `--harness-binary`.

### Setup says the install directory already exists

The Telegram gateway helper is for a new installation, not an updater. It refuses
to overwrite existing files. Inspect the directory before doing anything else;
do not delete it blindly or start a second bridge using the same bot.

If you already have a private browser Workspace, use the saved configuration
and the [Workspace guide](PRIVATE-WORKSPACE.md) rather than creating another
instance. Recovery and upgrade procedures depend on the installed version.

### Setup failed partway through

It may have left private files, including a copied token. Protect those files
and inspect the error before retrying. Do not upload the installation directory
as a bug report.

### The bridge exits at start-up

Run `--check-config` first. A connector that is enabled but missing its
credentials stops the bridge, and so does enabling Matrix or WhatsApp in a build
made with `--no-default-features`.

### The service is running, but the bot does not reply

Check the service logs, token file, allowed user ID, and agent login. Make sure
no other app is polling the bot or using its webhook. Preparing files and
starting a service do not prove the chat app or the agent is connected.

---

## What can the agent do?

The agent runs with its local account's permissions. Choosing a working folder
does **not** sandbox it.

Telegram's `telegram.interactivePermissions` option can ask you to approve
supported shell commands. It is not an approval screen for every tool. Unsafe
or unsupported command previews are denied; tools the agent already permits
may run without another prompt.

### Switching backends in chat

In the authenticated Private Workspace, type `/bridge-config [backend]` to open the selected chat agent's real Configuration editor and backend profile. A host must enable Workspace configuration editing. Selecting and saving an enrolled native Harness endpoint/model preset is an explicit separate action; no slash command launches a provider, saves credentials, or changes an existing session. In ordinary chat connectors the command shows read-only setup guidance and points to that owner workflow.

Workspace's `/` menu includes `/backend`. Type `/backend status` to inspect the current chat's binding, `/backend list` to open the host-approved backend choices, or `/backend <name>` to preselect a choice in the same confirmation dialog. **Start new chat** is a separate confirmation: the previous chat becomes read-only history, its original backend and native session are retained, and the selected backend is not launched until a subsequent prompt. If choices are unavailable or not enrolled, contact the host operator. Workspace does not switch a live session's model, delete history, compact a session, or restart a service via slash commands. Reserved connector controls display guidance instead of being forwarded to the model. Unknown native slash commands can still be sent as prompts.

`/bridge-config <backend> model` focuses the Model ID field for ordinary configurable backends, or the host-approved endpoint/model preset when enrolled for Soulsteads. Save changes and restart separately to apply new-session defaults. Provider settings, credentials, and arbitrary launcher paths remain host-managed.

`/bridge-config <backend> status` reports launcher status for that backend if it is a host-approved choice for the current Workspace chat. It does not select the backend, open the editor, or verify that the backend can sign in or use a model. Use `/backend status` for the current chat's binding instead.

In a supported chat connector, address the bot with `/backend list` to see the selected backend, configured launchers, and known unavailable choices. The list doesn't start an adapter or verify that it can sign in. To switch for that conversation, send `/backend <name>` using the connector's normal addressing rules.

Use `/bridge-config` (Telegram menu: `/bridge_config`) to see all six backends and their launcher status. Choose a backend, such as `/bridge-config pi`, then one of the listed options:

- `/bridge-config pi model` — Messaging model and reasoning defaults, plus session model selection.
- `/bridge-config pi endpoint` — provider endpoint setup.
- `/bridge-config pi auth` — sign-in and API key setup.
- `/bridge-config pi launcher` — executable and workspace setup.
- `/bridge-config pi status` — specific launcher configuration diagnostics.

Matrix sends a structured list with a plain-text fallback. These commands navigate read-only setup guidance; they do not launch agents, test credentials, change settings, or reopen saved sessions. Configured launcher status does not verify an LLM or provider connection. For non-Harness backends, the signed-in Workspace backend profile can save Model ID and Reasoning effort ID defaults; provider enrollment and sign-in stay on the host. For an actual native Harness endpoint/model change, enter `/bridge-config soulsteads model` or `/bridge-config soulsteads endpoint` in the authenticated Private Workspace chat and select/save a host-enrolled preset; other launcher and credential settings remain host-managed. Never enter API keys in chat. Failed requests identify the backend, known failure stage, and safe protocol error category/code when available; arbitrary backend error messages are not forwarded to rooms.

Pi must be available on the service's PATH or configured with the absolute executable path in `acp.backends.pi.env.PI_PATH`. The Soulsteads harness uses its own installed ACP launcher configured under `acp.backends.soulsteads`.

If a saved session no longer matches the backend launcher or workspace, restore its original settings to reopen it. Otherwise, use a new isolated thread where thread isolation is enabled, or a separate allowed conversation. A failed switch doesn't select the requested backend or delete saved history.
