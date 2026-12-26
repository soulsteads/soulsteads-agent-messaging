# Private Messaging workspace

**[Agent Messaging](../README.md)**  /  [All guides](guide.md)

Private Workspace is the browser chat for one owner and their configured agents.
Start with a real reply from one agent, then add chat apps or other agents once
that connection works.

| Your next step | Where to go |
|---|---|
| Start fresh with no chat bot | [Quickstart](#quickstart-private-browser-no-chat-bot) |
| Set up before installing a backend | [Setup-only mode (source builds)](#prepare-the-private-web-setup-before-installing-an-agent-source-builds) |
| Configure a native Harness model | [Guided Harness setup (source builds)](#guided-soulsteads-agent-harness-setup-source-builds) |
| Sign in or set up private HTTPS access | [Browser sign-in](#browser-sign-in) · [Private HTTPS ingress](#configure-a-private-https-ingress) |
| Save chat app settings and agent choices | [Configuration](#configure-the-gateway-from-workspace) |
| Move or recover existing conversations | [Data and recovery](#data-and-recovery) |

> [!NOTE]
> This page describes the current source tree. If you installed v0.7.0, use
> [its tagged Workspace guide](https://github.com/soulsteads/soulsteads-agent-messaging/blob/v0.7.0/docs/PRIVATE-WORKSPACE.md).
> Features marked **source builds** require a compatible newer executable.

New user setup in the current source uses the following private paths:

| What is stored | Default location |
|---|---|
| Workspace configuration and state | `~/.soulsteads/messaging/workspace/` |
| Separate Telegram gateway helper state | `~/.soulsteads/messaging/telegram-gateway/` |
| Downloaded commands | `~/.soulsteads/bin/` |

Both setup roots live below `~/.soulsteads/messaging/`. To choose another
Workspace setup root, use `soulsteads-messaging workspace setup --directory PATH`
(or pass `--directory PATH` to the Workspace installer). The Telegram gateway
helper uses `--root PATH` instead: use the same root for its `prepare` and
`install-service` commands. Earlier directories are left untouched.

**Using the published v0.5.0 binary?** To resume an agent conversation after
restoring the Workspace, separately back up and restore the backend's native
session history using the backend's supported method. The Workspace files alone
do not preserve that history. Follow the
[v0.5.0 Workspace guide](https://github.com/soulsteads/soulsteads-agent-messaging/blob/v0.5.0/docs/PRIVATE-WORKSPACE.md)
for its JSON store. The rest of this guide describes the SQLite-backed Workspace.

**How a chat works.** Choose an agent in the sidebar and start typing. Each
enabled agent has one direct chat, shared across your authorized devices.
Messaging opens or resumes the backend session for you.

- Opening an unused chat does not start a session; sending the first message does.
- Bookmark a saved chat to reopen the exact conversation after signing in.
- Browser Back can restore an unsent draft in the same tab.
- Your default agent and live-progress preference are saved on the server.

On upgrade, each agent's newest-created, unarchived conversation becomes its direct chat and keeps its original session binding. Other saved conversations remain available under **Earlier chats** as read-only transcripts. Nothing is merged, deleted, or imported from Matrix, Mattermost, or other connectors.

This app is separate from `/chat` and the embedded widget. It does not import their sessions, accept widget client IDs, or expose a WebSocket. The browser uses same-origin HTTP requests to send messages and read progress. **Stop** asks the agent to cancel the current turn; it is not a kill switch.

### Launch choices

Open **Launch choices** on the selected agent before sending.

- **Direct chat** previews the selected backend, configured transport and workspace. The first message starts the backend session. Later messages use this chat's saved binding. Account and model configuration remain with the backend. A configured adapter may differ from its interactive terminal client.
- **Native terminal** gives local launch instructions for Pi, OpenCode or Codex. Open your terminal on the machine and in the project where you want to work. The installed client uses your terminal account, native settings and history. Agent Home also offers `soulsteads run-native CLIENT` for those clients.
- **Home-managed profile** opens the existing explicit profile review where the host has authorized a link. Review the workspace, account, model and permissions before attaching. The action explains whether the next message starts a new Codex thread or reconnects to an exact saved one. Choose a separately configured agent when a direct chat already has history.

Opening the chooser, switching its preview or reading terminal instructions leaves the current chat and draft in place. The browser starts a chat session only when you send a message.

### Tool activity

Open **Tool activity** below the reply to see calls and their reported status,
including skill loads and console commands when the agent reports them. The
compact summary flags failures and incomplete activity without opening the log.
Workspace uses the same tool-notice pipeline and per-agent `toolMessages`
settings as chat connectors.

| What you want to inspect | How to see it |
|---|---|
| Whether a tool completed | Open Tool activity; the summary and row show reported status. |
| A reported command | Command text is hidden by default and the row explains this setting. A host operator can explicitly enable `toolMessages.showArguments: true` for that agent and restart the service. Then **Show command** reveals the literal preview if the backend supplies one; otherwise the row says no command was reported. |
| A selected tool's output | Set `showOutputFor` and open **Show output** to read the literal excerpt. Call visibility and output selection are independent. |

> [!IMPORTANT]
> Commands and other arguments can contain sensitive data. Do not enable argument
> visibility merely to check whether a tool completed.

For example, for a trusted disposable test agent:

```json
{"toolMessages":{"mode":"events","showArguments":true,"showOutputFor":["bash","exec_command"]}}
```

Tool activity is separate from Markdown replies. A small in-memory cache lets you inspect the latest turn's activity after it finishes, even if it finished between browser polls. Activity is not written to the chat history, can be evicted, and is cleared on gateway restart. Turn off **Show live progress** to hide the panel without hiding approval requests.

For a direct Soulsteads Harness turn, **Tool activity** also shows reported
worker and reviewer status for native delegation. A reserved role may be
waiting for a provider slot. A returned reviewer has finished its separate
review. The team status leaves independent check results unreported.
An incomplete team may have finished workers and an unreported reviewer.
When role progress is unavailable, the drawer shows the tool lifecycle and
labels team status as unreported. The lead's reply remains separate. Workspace omits native `delegate_group`
arguments and output excerpts even if `showArguments` or `showOutputFor`
select them, because they can contain the workers' private tasks and
artifacts. Other tool settings still apply. Team activity follows the same
cache and visibility settings as tool activity.

Agent Home profiles, backend configuration, connector credentials and
approval policy remain host-controlled. The Configuration editor can change
only specifically enrolled settings and [write-only initial chat-app credentials](#enter-chat-app-credentials-from-the-private-workspace-source-builds),
not arbitrary host-managed references.

With `privateWorkspace.toolApprovals` set to `true` (default `false`), supported
ACP agents can ask the signed-in Workspace owner to **Approve once** or **Deny**
a tool request in chat. Decisions apply only to the pending request; there is
no “always allow” control. Interactive agent questions are not supported.

> [!IMPORTANT]
> Review the request before approving it. Workspace is not a sandbox, and tools
> that the harness already permits can run without asking.

**Needs attention** lists direct chats with live tool approvals. Select a chat to inspect the request and decide there. If the sidebar reports **Approval status unavailable**, reopen the chat to check the current request when the connection returns.

### Goal status

For a Workspace agent that runs Workboard goals through Soulsteads Harness, add
this optional object inside `privateWorkspace` in the gateway manifest.

```json
"goalStatus": {
  "agent": "build",
  "workboardOrigin": "https://workboard.example.org"
}
```

Use the ID of an enabled Workspace agent with the `soulsteads` ACP backend as
its default. If you set `workboardOrigin`, use the same Workboard origin the
Harness verifier uses. Messaging accepts a canonical HTTPS origin or a
loopback HTTP origin at `127.0.0.1`. Leave the origin out to show status without
Workboard links. Confirm the complete manifest with `--check-config`.

The card shows the latest accepted update for the chat's current or most
recent turn. **Goal details** shows the goal ID, last Workboard observation,
issue and submission revisions, attributed reviewer when available, and
Harness budget. **Open submission** opens the exact Workboard submission in
a new tab. Sign in to Workboard with an appropriately scoped account to view
or review it. Workboard records independent decisions. Harness separately
checks whether the current artifact files match the approved submission.

**Waiting for actionable work** means there is no independent review to
perform. Check the issue in Workboard for available work. When Harness confirms
Workboard completion for a goal with no artifact configured, the card says
**Workboard goal complete** and explains that no artifact was configured.
For an issue assigned to another worker, Harness may report only the issue.

Set `"localRecoveryStatus": true` inside that agent's `goalStatus` object to
offer **Check Harness recovery** on the most recent interrupted turn. Set the
`soulsteads` backend's `command` to the absolute canonical path of the trusted
native `soulsteads-harness` executable and set `args` to
`["--config", "/absolute/agent.toml", "--home", "/absolute/harness-state", "acp"]`.
Set `agentHome` on that backend to the absolute canonical workspace directory.
Keep the executable, config and Harness state outside that workspace under
operator control. Enable this only for Harness installations that support
`goal-status SESSION --format json`. Run `--check-config` after editing the
manifest.

After recovering the same native session externally, use **Check Harness
recovery** to read the recorded Harness outcome, goal revision and time of the
last Harness evidence record. That record can preserve an earlier observation
when Workboard contact fails. The original reply and **Interrupted** status remain in the
transcript. The check uses the stored binding from that turn in the running
Messaging service. It becomes unavailable after a Messaging restart, loss of
that binding, or when another turn takes its place. The label
**Harness recorded verification** refers to the journal. Inspect Workboard
and use Harness's independent artifact verifier to check present authority
and file contents. Checking recovery never invokes a prompt or starts a run.

If the artifact changed after review, the recorded approval applies to the
earlier files. Submit the changed files and request fresh independent review in
Workboard before relying on the result.

Older observations may be marked historical after a read fails or a run
ends without a terminal update. The status cache is bounded and resets when
Messaging restarts. If status is unavailable, check the existing job in Workboard
before sending again. Workspace reads status through the existing owner-authorized
chat endpoint. Reading it does not start a run or contact Workboard.

## Slash commands

Type `/` in the message box to browse workspace commands. Use the arrow keys and Enter or select a command with the pointer. Esc closes the menu without discarding the draft.

- `/search` focuses **Find chats**, which searches agent names and earlier chat titles. Use Ctrl+K or Cmd+K from anywhere in the workspace. Press Enter to open a sole result, or use Down Arrow and Tab to browse multiple results.
- `/file` drafts a request for a downloadable text file without sending it.
- `/status` shows the current turn status. `/stop` (also `/cancel`) requests cancellation in the current chat, just like the **Stop** button.
- `/backend` opens host-approved choices for a new chat. If none are enrolled, it opens the authenticated default-backend editor when enabled. Existing chats keep their backend.
- `/model` (also `/models`) opens the authenticated model-default editor for the confirmed direct-chat backend when enabled. Changes require a separate save and apply to new sessions, not the current live session. `/model status` explains the limits of live model verification. For a Home-profile chat, use **Review linked profile** in **Chat options**; the direct backend defaults do not control its model.
- `/help` (also `/commands`) or the **Commands** button shows the menu. `/commands all` shows the same menu and tells you when no additional backend commands are available.

The menu includes Workspace commands by default. It also shows commands advertised by the selected chat’s attached backend session when available, marked **Backend**. Selecting a backend entry fills the draft; add any arguments and send it explicitly. Opening the menu never starts or resumes a backend. A fresh chat or a just-restarted gateway may therefore show only Workspace commands until the first turn opens a session. Archived chats and chats without a retained backend session don’t show a backend catalog.

Workspace controls take precedence over commands with the same name. Other slash-prefixed messages are sent to your selected agent like ordinary messages; whether the backend executes them depends on that backend. The browser menu doesn’t provision slash commands on external chat services.

### Claude Code

Set the agent's `acp.defaultBackend` to `claude`, or enroll `claude` as an
approved choice for new chats. Install Claude Code and configure its credentials
for the account that runs Messaging. To use a specific executable or project,
set `acp.backends.claude.env.CLAUDE_CODE_EXECUTABLE` to its absolute path or
`acp.backends.claude.agentHome` to the existing project directory, respectively.
Keep the native Claude configuration and history available to the service on
restart; the Messaging transcript alone cannot restore Claude's context.

The menu can show project skills advertised by Claude's non-interactive session.
It does not expose every command from the terminal UI. In particular, the
Workspace `/model` control is not Claude's live model picker. With Workspace
tool approvals enabled, a supported shell request can be approved once or
denied. Native `Write` and `Edit` requests that require approval cannot be
approved from Workspace. Claude's existing native permission rules still apply
to operations that don't request approval.

## Choose an approved backend for a new chat

By default, a direct Workspace chat uses its configured agent's backend as
before. On authenticated direct loopback Workspace, a host operator can opt
specific agents into a curated set of backend choices in the private manifest:

```json
"privateWorkspace": {
  "directory": "/path/to/private/workspace",
  "owner": "local-owner",
  "origin": "http://127.0.0.1:8787",
  "browserLogin": true,
  "agents": ["local"],
  "backendChoices": {"local": ["opencode", "codex"]}
}
```

This is a fragment of the existing manifest; configure the two named backend
profiles separately in that agent's `acp` configuration. Restart after host
configuration changes. Only distinct, supported, configured backend IDs may
be enrolled. This feature is unavailable for linked Home, goal-status or
peer-enrolled agents and while Workspace Agent Network is enabled.

In Chat options choose **Start a new backend chat**. Select an approved
backend and confirm starting the new chat. If a direct chat exists, it moves
into read-only history in the same journal transaction; its saved messages and
native session are not cleared or redirected. The agent's configured default
and other chats are unchanged. Finish or copy any unsent draft before switching.
A stale tab or active turn must not change the selection. No provider process
is launched simply to display or select a configured backend; authentication
is not verified by the selector. If a previously selected backend becomes
unavailable or is removed from the host allowlist, that chat refuses new turns
rather than silently falling back. Restore the reviewed configuration or
explicitly start another approved chat. If a selection response is lost,
refresh the chat before retrying; the original history is preserved. Back up the
private Workspace journal before upgrading; older binaries do not recognize
the new conversation binding field and should only be used with a restored
pre-upgrade backup.

## Quickstart: private browser, no chat bot

On Linux x86-64 or ARM64 (glibc 2.39+) or Intel/Apple Silicon macOS, install and
sign in to the agent you want to chat with. Run the installer in Bash as your normal user. No chat bot
account or token is needed.

**Install and run** (Linux systemd user service; macOS foreground):

```bash
curl -fsSL https://raw.githubusercontent.com/soulsteads/soulsteads-agent-messaging/main/install.sh | bash
```

**Install and run in this terminal** (without systemd):

```bash
curl -fsSL https://raw.githubusercontent.com/soulsteads/soulsteads-agent-messaging/main/install.sh | bash -s -- --foreground
```

Both modes use the installed Messaging binary or download and verify the
latest stable release for your OS and CPU, create a private localhost Workspace,
and use your installed agent. On macOS both commands run in the foreground;
Messaging does not install a macOS background service. The foreground mode uses
the same persistent Workspace; leave the terminal open while you use it. The
installer accepts `--no-browser` after `bash -s --` to preserve a headless workflow.
Builds supporting the new browser handoff automatically open the exact local
Workspace URL once ready on a first interactive graphical setup (Linux
`xdg-open`, macOS `open`). Existing installations, SSH/headless sessions,
`--prepare`, and explicit opt-out never launch a browser. If the desktop opener
is missing or fails, use the same printed URL manually. No key or enrollment code
is placed in the URL, and published binaries without this feature still require
manual opening.

1. Open the printed **Workspace** URL, usually `http://127.0.0.1:8787/`,
   in a browser on the same machine.
2. The first run prints where your key is saved. By default it is
   `~/.soulsteads/messaging/workspace/login-key`. Copy that key into
   **Workspace access key** and select **Sign in**. This is a Messaging
   key, not a model-provider password or chat bot token. Store it privately
   before deleting the file; running setup again does not issue a new key.
3. Select the agent and send a short message to check that you get a reply.

If more than one backend is installed, choose when prompted or add
`--backend codex` (or your agent's name) after `bash -s --`.
Existing configuration and keys are not replaced. Setup requires a release
that includes `workspace setup`; v0.6.0 does not.

The installer prints the exact Messaging CLI path. If it prints an
`export PATH` command, run it before using `soulsteads-messaging` by name.
It does not edit shell startup files; use the printed path (or repeat the
PATH command in a new shell).

### Strict exit status for automated installs

The simple interactive pipeline above may return zero if curl fails before
it supplies any script bytes to Bash. Check the printed output and open
the Workspace URL instead of treating that exit status alone as proof of an
installation. A streaming command can also start setup before curl reports a
late transfer error, even with `pipefail`. For automation, choose one of the
Bash blocks below. Each waits for the download to succeed before invoking
Bash and returns a nonzero status if the download or setup fails.

**Default** (Linux systemd user session; macOS foreground):

```bash
(
  installer=$(mktemp) || exit
  trap 'rm -f -- "$installer"' EXIT
  curl -fsSL https://raw.githubusercontent.com/soulsteads/soulsteads-agent-messaging/main/install.sh -o "$installer" &&
    bash "$installer"
)
```

**Foreground** (without systemd):

```bash
(
  installer=$(mktemp) || exit
  trap 'rm -f -- "$installer"' EXIT
  curl -fsSL https://raw.githubusercontent.com/soulsteads/soulsteads-agent-messaging/main/install.sh -o "$installer" &&
    bash "$installer" --foreground
)
```

The installer checks the release archive and does not start setup until the
complete final invocation block has arrived. To inspect the installer
before running it, download it successfully, review the exact file, and
run `bash install.sh` instead.

If you set `workspace setup --directory`, use an absolute **Workspace state
root**, not an agent's project directory. For first setup choose a nonexistent
path with an existing parent; do not create the state root yourself. Setup
creates it with owner-only permissions. A completed setup can be reused with
the same options. An empty, partial, or unsafe existing root is refused; keep
it intact and choose another nonexistent destination. The generated `files/`
subdirectory is the ordinary agent's project (a native Harness instead uses
its separately configured workspace).

## Prepare the private web setup before installing an agent (source builds)

When your build supports automatic empty-install onboarding, a fresh installer
with no installed backend and no explicit backend selection creates the same
setup-only Workspace. In an interactive private terminal, it issues a one-time
owner enrollment code only to that terminal, starts the requested local service
or foreground mode, and opens the browser after actual readiness on a graphical
local desktop. SSH and `--no-browser` do not open a desktop browser. Without a
private controlling terminal, or with `--prepare`, it prepares state and prints
the next host steps without issuing a code or starting a listener. A standalone
Harness executable without explicitly reviewed configuration and state paths
is not an implicit launch choice; setup does not guess those paths or read
provider credentials. Re-running
an existing setup-only installation never automatically replaces its owner code
or account.

You can also explicitly prepare a new empty Workspace before installing any
backend (`--setup-only` in `workspace setup --help`). This is a setup-only
mode, not an agent with invalid configuration. There is no agent dispatch,
connector consumer, Agent Network, approval grant, public registration, or
integration key sign-in in this mode.

```bash
soulsteads-messaging workspace setup --setup-only --prepare
soulsteads-messaging workspace issue-enrollment --directory ~/.soulsteads/messaging/workspace/workspace
soulsteads-messaging --serve --config ~/.soulsteads/messaging/workspace/workspace.json
```

Open the printed loopback URL, create your owner account with the one-time
code, and choose **Continue setup**. The browser can detect fixed, supported
Codex, Claude Code, OpenCode, and Pi launchers on the service's trusted host
PATH without running them. Choose a detected backend and the generated private
agent files directory, then **Save backend and continue**. No agent is launched until
you explicitly restart the Workspace. Your owner account and private verifier
are retained; follow the setup guide after restart. Detection confirms a local
launcher, not provider authentication or model readiness. Changes to the
launcher invalidate the selection; refresh detected backends and choose again.

If no supported launcher is available, install and sign in to your chosen
backend on the host and refresh. The browser neither installs software nor runs
arbitrary commands. If the launcher is not visible on the service PATH, restart
the service or use the stopped CLI completion below. Native Soulsteads Agent Harness supports a dedicated first-run profile if
`HARNESS_BASE_URL` is explicitly set in the service environment. Existing
reviewed Harness profiles still use their host-managed configuration and home.

For a completely headless setup, stop the setup-only service and complete the
same Workspace through the CLI (for example, Codex):

```bash
soulsteads-messaging workspace setup --complete --prepare --backend codex
soulsteads-messaging --serve --config ~/.soulsteads/messaging/workspace/workspace.json
```

Use the same `--directory` and `--port` in both setup commands if you chose
custom values. A stopped completion changes only the original, unchanged
setup-only manifest, keeps the existing owner account and private verifier,
validates the new backend, and starts nothing. It refuses a running Workspace
or one that is already fully configured. Sign in with your existing owner
account and follow the setup guide to your first message.

For a newly prepared non-Harness backend, add `--agent-directory /absolute/project`
to `workspace setup --prepare` (or to the stopped `--complete --prepare` step)
to explicitly enroll an existing owner-controlled canonical project directory.
The default is the generated private `files/` directory. In the web guide,
choose **Review directory → project**, save, and restart to use the reviewed
directory for new sessions. The chosen path cannot overlap Messaging state,
be a symlink, be group/world writable, or be an unreviewed linked agent
profile. Browser setup never browses the host filesystem. Native Harness
continues to use the workspace from its reviewed configuration.

Published releases may not include these source-build commands yet.

## Guided Soulsteads Agent Harness setup (source builds)

### Start a new ordinary-chat Harness profile from the web

An empty setup-only Workspace can detect a separately installed release of
Soulsteads Agent Harness and use a destination that the host has explicitly
approved. It does not automatically install anything or discover arbitrary
network endpoints. Set `HARNESS_BASE_URL` to your exact HTTPS or literal HTTP
loopback model base URL in the **Messaging service environment**. For example,
for a foreground setup using a local model server (replace the URL with your
actual approved server):

```bash
HARNESS_BASE_URL=http://127.0.0.1:8000/v1 soulsteads-messaging --serve --config ~/.soulsteads/messaging/workspace/workspace.json
```

For a user service or container, supply the same variable in its host-managed
launch environment and restart the setup-only process. If already installed,
Harness must be visible on its trusted service PATH. Sign in as the enrolled
owner, select **Soulsteads Agent Harness**, review the displayed destination,
choose the provider protocol and enter the exact model ID. Use no key, the
explicit `HARNESS_API_KEY` host environment credential, or enter a dedicated
API key in the write-only field. The Responses protocol requires a key.
A browser-entered key is stored only in the private mode-0600 Messaging
manifest and is never shown again; the generated TOML names the credential
environment variable, not its value. Back up this private configuration as
sensitive data. Use a dedicated key for this exact approved destination.

Choose **Save backend and continue**, then restart Messaging from the host. Before restart,
**Discard saved setup** removes the staged backend and credential from the
manifest and requires a freshly reviewed selection. Unused generated TOML
contains no key and remains private. This action never affects a running
agent. The generated native profile and session home are separate private directories; they grant no
tools, commands, MCP servers, linked profiles or peer delegation, and use the
private files directory as the working directory. Save confirms the exact
configuration, **not** provider authentication, model availability or a
successful reply. Send your first ordinary chat message after restart to
verify it with your chosen provider. Changes to the ambient endpoint cannot
redirect a saved profile, and edits to the generated TOML or model binding
are rejected. For another endpoint or model, prepare a separate reviewed
profile; existing chats are not silently rebound. To withdraw the pending
host endpoint approval before saving, remove `HARNESS_BASE_URL` from the
service environment and restart the setup-only process. No browser-provided
URL or key is used to probe a server during setup.

### Correct a saved model or API key without rebinding your chat

If your first native Harness reply is interrupted, select **Review model
settings**, or open **Configuration → Model and endpoint → Correct model or
API key**. This option applies to the
dedicated generated local Workspace profile, with external chat-app consumers,
linked profiles and peer tools disabled. Your original host-approved
`HARNESS_BASE_URL` and trusted native launcher must still be admitted in the
service environment. It cannot change destinations from the browser.

Choose the model/protocol and explicitly select no key, the host credential
reference, or enter a **new** model server key. The old key is never copied to
the new profile. Confirm that the replacement requires a restart and new chat.
Saving creates a fresh private native configuration and session home without
contacting the provider or starting an agent. Existing conversation messages,
native sessions and generated configuration are retained. While the replacement
is pending, Messaging refuses new messages until you cancel the replacement or
restart. **Cancel saved replacement** restores the exact previous saved profile
and credential before restart, not after it has been activated.

Restart Messaging on the host, then explicitly select **Start new model
chat → Soulsteads Harness → Start new chat**. An older
conversation cannot send with the replacement, even if its initial failed turn
had no confirmed native session; it will be archived as read-only history when
you choose the new chat. Send a new message to verify the corrected model and
credential. **Model replied successfully this run** is shown only after a
completed actual reply was observed and its transcript settled for the exact
active profile. It is not a provider health guarantee, and resets on restart or
replacement. No test request is sent merely by opening configuration.

### Use an existing reviewed Harness profile

If your Messaging build lists `soulsteads` in `workspace setup --help`,
you can select a separately installed native Harness. The published v0.7.0
release does not expose this guided selector; use the
[explicit native ACP configuration](SETUP.md#soulsteads-native-harness-opt-in-acp)
on that release.

First prepare and review your own [Harness configuration](https://github.com/soulsteads/soulsteads-agent-harness/blob/main/docs/START-HERE.md)
with a compatible model and an existing, owned absolute `grants.workspace`
directory. Keep its executable, private TOML file and existing mode-0700
state directory outside that workspace. Store model credentials in the
provider environment variables declared by the TOML, not in the Workspace
manifest. Set those named variables privately in the setup environment
(and the systemd user manager environment if using service mode).
No agent or provider is started to prepare the Workspace.

```bash
soulsteads-messaging workspace setup --backend soulsteads \
  --harness-config "$HOME/harness/agent.toml" \
  --harness-home "$HOME/harness/state" \
  --foreground
```

Use your actual absolute, canonical paths. The setup validates the selected
paths, required provider settings and declared environment names, then
writes the native ACP backend manifest. It does not test provider login or
run a prompt; native Harness remains responsible for model access, tools,
approvals and configuration validation. The first message starts the agent.
Rerunning with the same options preserves the Workspace key and existing
chat state. `--prepare` creates the Workspace without a listener. Remove
`--foreground` only to start a Linux user service in a configured user session.

## Link a Hermes profile through Agent Home

On Linux, add a Workspace-only agent for an existing Hermes profile. This uses
Agent Home with `run-hermes --app-server` and native Codex 0.179.0. The selected
profile remains in Hermes. Home reviews its instructions, skills, memory and
tool policies, then prepares an isolated projection for each linked turn.
Your other Workspace agents can continue using direct Codex or their own
backends without installing Home.

1. In a trusted local terminal, create a dedicated owner-only Codex state
   directory outside Messaging state and the project. Sign in using Codex in
   that directory. Keep a separate native state directory for each linked
   agent. Keep the manifest and Home executable outside directories agents
   can write to. Review Home and Codex from the same service environment and
   `PATH` that Messaging will use.

   ```sh
   install -d -m 0700 /srv/private/reviewer-codex
   CODEX_HOME=/srv/private/reviewer-codex codex login
   /opt/bin/soulsteads run-hermes reviewer --app-server \
     --source /srv/private/hermes --profile reviewer \
     --workspace /srv/projects/sample-app \
     --codex-home /srv/private/reviewer-codex \
     --model gpt-6.2-sol --restriction high
   ```

2. Review the output and resolve any `blocking_capabilities`. In the gateway
   manifest, add the agent below to `agents`, include `reviewer` in
   `privateWorkspace.agents`, and create its existing mode-`0700` agent
   directory under `stateDir`. Use the exact `privateWorkspace.owner` and
   the reviewed `link.review_id`. The account label is a display name you
   choose for the already approved Codex sign-in.

   ```json
   {
     "id": "reviewer",
     "config": {"acp": {"defaultBackend": "codex", "agentHome": "/srv/projects/sample-app"}},
     "homeLink": {
       "owner": "workspace-owner",
       "label": "Release reviewer",
       "accountLabel": "Approved Codex account",
       "executable": "/opt/bin/soulsteads",
       "name": "reviewer",
       "source": "/srv/private/hermes",
       "profile": "reviewer",
       "codexHome": "/srv/private/reviewer-codex",
       "model": "gpt-6.2-sol",
       "restriction": "high",
       "reviewId": "<copy link.review_id from Home preview>"
     }
   }
   ```

   Home defaults to `medium` when `restriction` is omitted. If you reviewed
   explicit `--additional-write-root`, `--include-memory`, `--mcp-config`,
   `--deny-read` or `--use-https-proxy` options, carry them over as
   `additionalWriteRoot`, `includeMemory`, `mcpConfig`, `denyRead` (a list),
   and `useHttpsProxy`. This agent must use built-in Codex with its reviewed
   workspace and cannot also serve a chat connector or receive ACP model,
   permission or MCP overrides. `--check-config` validates the manifest.

3. Start Messaging, sign in as the Workspace owner and select the new agent.
   Open **Review linked profile** to check the workspace, model, account label,
   selection revision and capability warnings. The selection revision reflects
   the inspected profile and project inputs. Open **More reviewed settings**
   for the selected instructions, skills and effective permission policy.
   Select **Link profile** to save the association. The first message starts a native
   thread. Later messages and gateway restarts reopen that exact thread.
   Linked tools use the reviewed native permission profile with escalation
   disabled. Review and link selection can be inspected without starting a turn.

**Unlink profile** disables new turns and preserves the saved conversation.
Wait for any active turn to finish before unlinking. Select **Reconnect saved
conversation** while the original approval is valid. When Home reports blocked
capabilities, the browser shows the capability and a local remedy. Run the
local Home review for the full finding, then reopen the Workspace preview.
Reconnecting saves the link. Your next message reopens the saved native thread.

Home approves the selected files and their identities. Reverting an edit can
restore the text while producing a different review ID. If the original review
is no longer valid, keep the existing Messaging conversation and its Codex
history. Create a separate Workspace agent and dedicated Codex state directory
using the setup above, then link the newly approved profile there. If the
original approval is still valid and its native history is missing, restore the
matching state from your Codex backup and reopen the original conversation.
Keep both the Messaging binding and the native state when backing up or
restoring a linked chat.

If the connection drops after you link or unlink, Workspace reads the saved
chat to check the change. If it still cannot confirm the result, select
**Refresh chat to check link** and inspect the saved state before making another
change. Your draft remains in the composer while you check.

### Recover a saved Codex thread

If Workspace cannot verify the saved binding, restore the original Messaging
binding and matching native Codex history together from backup.

When a first turn is interrupted, check the transcript before sending a new
message. Messaging prepares native history before it saves a new binding and
submits the message. If a recovered chat already has a saved binding, the next
message uses that exact thread.

An approved profile can still have unavailable native history. If Codex cannot
reopen the saved thread, restore the matching native history to the original
approved Codex directory while Messaging is stopped. Restart, return to the
original chat and send a new message. If the chat is detached, reconnect under
its original approval before sending. If the saved history has never existed or
no matching backup is available, keep the original transcript and set up a
separate linked agent with dedicated Codex state using the steps above.

### Upgrade or roll back a linked chat

Stop Messaging before upgrading. Take a paired private backup of the Workspace
database and each agent's session store, and preserve the matching Codex native
history and trusted configuration. The upgraded Workspace stores the linked
approval and exact native binding with the chat revision in its SQLite database.
Direct agents continue using their per-agent session stores.

A previously active link asks you to review and reconnect under the original
approval. This confirms a deliberate selection even if the old service was
interrupted while changing it. A missing or inconsistent saved binding requires
restoring a matching backup. The Workspace will preserve the transcript while
you restore the binding or configure a separate linked agent.

An older Messaging build rejects a Workspace containing the upgraded link
record. To roll back, stop Messaging and preserve a separate snapshot of the
newer Workspace, session stores and native state first. Start the old build
with the paired pre-upgrade snapshot and its matching configuration. Keep the
newer files together for a later return to the updated build. Avoid mixing
state from the two snapshots.

## Run on this computer (no proxy)

Messaging can serve the private workspace directly on `127.0.0.1`. No Nginx,
Tailscale, or TLS certificate is needed. The workspace remains opt-in. Add
this top-level object to your [gateway manifest](SETUP.md#run-multiple-agents-in-one-gateway):

```json
{
  "privateWorkspace": {
    "directory": "/var/lib/messaging-workspace",
    "owner": "workspace-owner",
    "origin": "http://127.0.0.1:8787",
    "browserLogin": true,
    "agents": ["research", "build"]
  }
}
```

Use a directory owned by Messaging's service user with mode `0700`, separate
from `stateDir`, and list agents already configured in the manifest. Follow
[Browser sign-in](#browser-sign-in) to issue an access key. Validate with
`soulsteads-messaging --check-config --config "$CONFIG"`, then run
`soulsteads-messaging --serve --config "$CONFIG"` and open the exact origin in
the browser on that computer. Local mode requires built-in login and a port
of 1024 or higher. Use `127.0.0.1` rather than `localhost` in the URL.

Use this mode only on a trusted computer with trusted local services. HTTP
is not encrypted, and browsers do not isolate cookies by port. Do not forward
this port to a LAN, a tailnet, or the public internet. For access from other
devices, use the optional private HTTPS ingress below instead.

## Configure a private HTTPS ingress

1. Use a dedicated HTTPS virtual host on a private network. Do not mount the workspace alongside unrelated apps on the same origin. For the built-in sign-in page, follow [Browser sign-in](#browser-sign-in). Alternatively, authenticate the owner at the reverse proxy. In that mode, Messaging trusts the proxy to replace `X-Workspace-User` with the authenticated username and strip `Authorization`, as in [the Nginx example](examples/private-workspace-location.nginx). Do not forward a caller-supplied identity. Keep proxy credentials outside Git.
2. In your [gateway manifest](SETUP.md#run-multiple-agents-in-one-gateway), add a top-level `privateWorkspace` object. Its directory must be separate from `stateDir` and any other service's state. Both directories and the selected agents' state directories must already exist as absolute canonical paths with mode `0700`, owned by Messaging's service user. Their ancestors must be controlled by root or the service user and must not be writable by other users, except for root-owned sticky directories. The service UID and root are trusted; this does not isolate other processes running under the service UID. The origin must be an exact HTTPS origin without a trailing slash. The `agents` array must contain configured gateway agent IDs. An agent in this list can run without enabling the legacy Web connector.

   ```json
   {
     "privateWorkspace": {
       "directory": "/var/lib/messaging-workspace",
       "owner": "workspace-owner",
       "origin": "https://messaging.example.org",
       "agents": ["research", "build"]
     }
   }
   ```

3. Validate the complete manifest with `soulsteads-messaging --check-config --config "$CONFIG"`. Start it with `soulsteads-messaging --serve --config "$CONFIG"`. The service binds `workspace.sock` inside the configured directory and sets mode `0600`. Configure `workspace_backend` to use that socket. Run the dedicated proxy under the same service UID, or use a reviewed host-specific ACL arrangement that preserves the socket boundary. Do not loosen permissions to make a shared proxy work or forward the app through a TCP relay. Ensure no untrusted local account or other app can reach the socket. The Nginx location belongs in the virtual host's `server` block; define `$workspace_connection` in `http` scope as described in the example.
4. From a browser on the private network, open the dedicated origin. Confirm that no credentials and an unrecognized account both fail; confirm that a permitted account can create and reopen a disposable conversation. Every private page, asset, conversation, and settings request requires the configured identity, and every write requires the configured `Origin`.

## Browser sign-in

### Optional one-time owner enrollment

For a Workspace with built-in browser sign-in already configured, prepare a
separate owner login while Messaging is stopped. On the host, in a private
terminal, use the existing private Workspace directory (the
`privateWorkspace.directory` in your manifest):

```sh
soulsteads-messaging workspace issue-enrollment --directory /var/lib/messaging-workspace
```

Start the same Messaging service and open its private Workspace. Enter the
**One-time enrollment code** first, then choose a username and password (at
least 15 characters). After creating the owner, sign in normally. The code
expires after 30 minutes and may be reissued while stopped and before the
first owner is created. Creating an owner twice or replacing an enrolled
owner is not supported. There is no public registration or browser password
reset.

Existing key-only and trusted-proxy installations remain unchanged unless
the host explicitly opts in. The existing Workspace access key remains
valid for its established trusted integration/CLI path; the enrollment code
cannot be used as that key. Normal browser sign-in uses username/password
after enrollment, but the sign-in page still accepts the access key, so a leaked
key still gives a full browser session without the password. If the key may
have leaked, stop the gateway and rotate it with `issue-key --rotate`. Keeping
the key valid is deliberate: there is no browser password reset, so the key is
the host operator's recovery path if the owner password is lost. This
does not configure an agent, chat-app credential or external account. The setup installer still prepares the existing access
key; owner enrollment is an explicit separate step in this increment.

### Existing Workspace access key

Set `"browserLogin": true` inside `privateWorkspace` for direct loopback HTTP or to use Messaging's own sign-in page over private HTTPS. The configured `owner` still identifies the workspace and its history; you do not enter a username. While the gateway is stopped, run this command from a trusted terminal as the Messaging service user against the existing mode-`0700` workspace directory:

```sh
soulsteads-messaging workspace issue-key --directory /var/lib/messaging-workspace
```

The command generates a random workspace access key and prints it once. Save it in your password manager; don't send the output to logs, put the key in a URL, or reuse an agent or connector token. Messaging stores only a mode-`0600` verifier, outside Git. To rotate, stop the gateway, run the same command with `--rotate`, save the new key, then restart. The old key no longer works. Run `--check-config` after issuing the key; the check reports a missing verifier without reading its contents. Startup also refuses an invalid or insecure verifier.

For an HTTPS deployment with Nginx, use [the browser-login example](examples/private-workspace-login.nginx) **instead of** the Basic-auth location. Keep the dedicated private HTTPS origin and its protected Unix socket; don't run the two locations together. The proxy strips identity and Authorization headers, and Messaging ignores them in this mode. Without `browserLogin`, the existing HTTPS proxy-authenticated mode is unchanged. For Tailscale access, restrict the proxy's HTTPS listener to the private network and forward to the Unix socket, not the direct loopback port.

Open the workspace origin and paste the key into **Workspace access key**. The key is used only to sign in; subsequent requests use a browser session that lasts up to eight hours, is revoked on gateway restart, and can be ended per browser with **Sign out**. This is a single-owner sign-in, not a multi-user account system. It applies only to the private workspace, not the legacy `/chat` page or widget.

## Configure the gateway from Workspace

**Configuration** is available by default in the signed-in, direct loopback
Workspace (`browserLogin: true` and `http://127.0.0.1:PORT`) when the service
starts with `--config /absolute/path/to/gateway.json --serve`. Use an owned,
regular mode-`0600` manifest in a separate, owned mode-`0700` directory.
Saving requires a writable directory; symlinks and hard links are not supported.
The panel is not available through the HTTPS proxy or the public widget.

To turn the panel and its API off, set `"configurationEditor": false` inside
`privateWorkspace` and restart the service. An explicit `true` is optional and
makes startup fail if the editor cannot initialize instead of continuing without it.

Open **Set up this agent** in a new, empty chat or **Configuration** in the
Workspace header. The setup guide leads through a host-provisioned backend,
model and endpoint settings, an approved working directory, optional chat
apps, and your first message. The browser is available without an external
chat app. A saved backend or connector setting is not proof of authentication,
a running connection, or message delivery.

Choose **Review backend** to select the default for new sessions, then
**Review model and endpoint**. For native Harness, only the host-enrolled
provider presets may be selected here. Other provider endpoints and accounts
remain managed by their respective native clients. Use **Review directory**
to check the current directory or select a host-approved choice.
Open a connector card to edit Telegram, Matrix, Mattermost, Slack, Discord,
WhatsApp, or Workspace chat attachment settings. **Backend session defaults** can
also select a model or reasoning effort by ID. Find the IDs with `/model` or
`/effort` in a chat. The harness must advertise the setting when a new
session opens; unsupported values fail before a prompt is sent. Leave a field
blank to use the harness default. Existing chats keep their backend and settings.

**Message cooldown** controls the local interval between admitted messages for
this agent (default 5 seconds). Use whole seconds from 0 to 600; 0 disables
only the interval, not active-turn, access, capacity or external-provider
limits. Other agents are unaffected. The headless equivalent is
`soulsteads-messaging workspace configure --agent local cooldown --seconds 10`
while Messaging is stopped; `workspace configure --agent local status` shows
the saved value. A host-managed reference is not replaced by either editor.

The editor validates and saves changes without starting connectors or
restarting the service. Use the normal host restart when ready. Reload and
review your edits if the manifest changed on the host.

Executable paths, unrestricted access policies, listener addresses, and
unenrolled credential settings stay on the host. See [gateway bindings](SETUP.md#run-multiple-agents-in-one-gateway)
for Slack/Discord token references and host-side WhatsApp pairing.

### Enter chat-app credentials from the private Workspace (source builds)

In a new local Workspace:

1. Sign in with your **owner username and password**. An integration access key
   or Manager launch session cannot grant access to initial credential enrollment.
2. Open a chat-app card. Keep the connector disabled while you choose allowed
   users/channels and enter its write-only app credentials.
3. Save and choose **Check saved authentication**. A successful check applies
   to the exact saved revision. Failed, expired, incomplete or stale checks do
   not enable a connector.
4. After verifying a Workspace model reply, save the enabled connector configuration
   when ready, restart, and test delivery in the intended app.

**Read the status correctly.** Green **Authenticated** means the identity
response was accepted, not that a consumer has started or that a message was
delivered.

- **Telegram:** a dedicated bot token; identity and polling-readiness checks
  do not delete existing webhooks or read messages.
- **Discord:** the dedicated bot token; verifies the current bot identity.
- **Slack:** both bot and app-level tokens. The bot token identity can be
  verified independently; the app-level token is checked by Socket Mode
  startup. The interim label is explicitly partial, not fully connected.
- **Matrix and Mattermost:** the host must explicitly enroll a reviewed
  HTTPS server (literal loopback HTTP is also accepted for local testing) using
  local configuration, then restart. Credential entry uses that exact
  admitted destination; it never implicitly sends a token to matrix.org or
  accepts a browser-entered URL. Verify the account identity only.
- **WhatsApp:** uses host-side linked-device pairing, not a token field.

This is staged initial setup for disabled connectors. It does not rotate a
running account or bind new credentials to an existing live consumer. Disable
and restart before staging another credential, or use the dedicated live
Telegram rotation flow when appropriate. Secrets are written only to the
private owner-controlled manifest, never returned by credential status or
filled back into browser fields. Existing environment-managed credential
references remain on the host; credential entry cannot overwrite them.
Existing deployments can opt in explicitly by adding
`"connectorCredentialSetup":{"local":["telegram","slack","discord","matrix","mattermost"]}`
inside the reviewed `privateWorkspace` manifest for the relevant agent, after
reviewing server destinations. New native local setup enrolls those connector
types but Matrix/Mattermost still require explicit server configuration.
The opt-in requires a direct-loopback owner configuration editor, not a public
or proxied Workspace. It is separate from Telegram live rotation.

### Agent directory (host enrollment)

Add `directoryChoices` to the existing `privateWorkspace` object to offer
specific directories for an agent. Each key under an agent is a short display
label (lowercase letters, digits, and hyphens). Only the signed-in loopback
Configuration editor can choose an entry; it cannot browse the gateway's files
or enter arbitrary paths. Agents without entries remain host-managed.

```json
"directoryChoices": {
  "research": {
    "project": {"path": "/srv/approved/research"},
    "reviewer": {
      "path": "/srv/approved/hermes-reviewer",
      "workingDirectory": "/srv/approved/reviewer-project"
    }
  }
}
```

Provide existing absolute paths without symlinks, controlled by the service
user or root and separate from Messaging's state directories. Stop the gateway
before editing directory enrollment on the host, then start it again. Browser
edits are serialized with other browser edits, not concurrent manual file
edits. Use backend executables, native executable overrides, and `PATH` entries
that do not depend on the working directory. Review workspace-dependent arguments or scripts
before approving a directory. If the agent already has a working directory,
enroll that directory too so the previous setting can be restored from the UI.
In **Configuration → Agent directory**, select a
choice and check the detected type before saving, or choose **Messaging
default** to use the normal session directories. Detection uses file names
and directory layout only. It does not read config contents, import data,
switch backends, or launch anything. Shared Markdown files do not prove an
OpenClaw workspace; when the type cannot be confirmed, the editor asks before
saving. A Hermes profile or OpenClaw state directory needs an explicitly
approved separate `workingDirectory`; Messaging won't use a detected profile
or state directory itself as the launch directory.

Saving changes only the selected agent's `acp.agentHome`. Existing per-backend
`agentHome` overrides still win. The change applies after a service restart.
Existing transcripts and bindings are not moved or deleted. A session bound to
another directory cannot resume there. Restore the previous directory to resume
it; a new chat is an option only where **Start a new backend chat** is already
configured. If the saved directory has become unsafe or unavailable, the gateway
refuses to start with that choice. Restore the directory or correct the manifest
on the host before restarting. Agents using a reviewed `homeLink` and active
Agent Network peers keep their host-managed setup. Directory selection is not a
filesystem sandbox.

### Native Harness endpoint and model presets (host enrollment)

The native Harness reads its provider settings from its own operator configuration.
A host operator may opt one **dedicated Workspace-only, non-linked** agent into
provider preset selection. This does not grant arbitrary editing of endpoint URLs,
credential bindings, executable paths or Harness TOML. Agent Network or chat
connector agents are not eligible for this initial version.
An enrolled agent cannot enable a chat connector, join an enabled Agent Network,
or add a Home link while retaining that enrollment; configuration changes that
violate this restriction are rejected before saving.

Prepare a separate private Harness config (for example `/srv/agent/harness.toml`)
with `provider.base_url_env = "HARNESS_BASE_URL"`, `provider.model`, and
`acp.model_choices` listing the approved additional models. Keep the bearer key
in the host environment and use `provider.api_key_env` only if needed. Review
each endpoint for access and credential scope before enrollment: selecting an
endpoint can direct **the existing configured provider credential and prompt
data** there. A host must not enroll a destination that is not approved for
those credentials and data. The browser receives only safe preset IDs and model
IDs, not actual URLs, credential references, command arguments or file paths.
HTTPS or literal loopback HTTP endpoints are supported; credential-bearing
URLs, query strings and fragments are refused.

Add this opt-in object to the existing explicit `acp.backends.soulsteads` launch
profile in your private gateway manifest, preserving the reviewed launch and
agent Home. `baseline` must identify that backend's original endpoint, so the
existing native session binding remains valid when the baseline is selected.
For a fresh agent, choose its initial endpoint as the baseline. Keep the
`selected` preset, literal `env.HARNESS_BASE_URL`, and `sessionDefaults.model`
in agreement:

```json
{
  "command": "/srv/operator/bin/soulsteads-harness",
  "args": ["--config", "/srv/agent/harness.toml", "--home", "/srv/agent/state", "acp"],
  "agentHome": "/srv/agent/workspace",
  "env": {"HARNESS_BASE_URL": "http://127.0.0.1:4011/v1",
          "HARNESS_API_KEY": "{env:HARNESS_API_KEY}"},
  "sessionDefaults": {"model": "local-chat"},
  "workspaceHarnessProvider": {
    "baseline": "local-router", "selected": "local-router",
    "presets": [
      {"id": "local-router", "baseUrl": "http://127.0.0.1:4011/v1", "model": "local-chat"},
      {"id": "local-large", "baseUrl": "http://127.0.0.1:4011/v1", "model": "local-large"},
      {"id": "approved-router", "baseUrl": "https://router.example.org/v1", "model": "reviewed-chat"}
    ]
  }
}
```

Replace the illustrative URLs and model IDs with your approved private
configuration. The host opt-in is a declaration that the reviewed Harness launch
uses `HARNESS_BASE_URL` for its provider and advertises those models; the editor
does not read or rewrite the Harness TOML. Validate the manifest and restart the
service to load the enrollment. In **Configuration → Backend session defaults**,
choose **Soulsteads Harness**, select **Endpoint and model preset**, and save.
As with other configuration edits, the result is staged until a host restart.
The UI does not start the backend or contact the provider. Model selection is
applied only to newly created ACP sessions, and a non-advertised model fails
before prompting. Keep host-specific roles/reviewer models in the Harness
config; the preset changes only the main session model.

An endpoint change must not silently resume a native session at another
destination. Prior transcripts and bindings are retained; a mismatched binding
is refused on restart. Return to its previous endpoint to continue using that
binding, or configure a separate agent for a fresh session. Editing a preset
does not select a different default backend or archive a chat. Host enrollment
or credential/launch changes while the editor is running require another service
restart. This is not unrestricted endpoint creation or provider connectivity
validation.

## Connect Workspace agents to each other

Build with `--features agent-network` to enable the **Agent Network** setup
section in **Configuration**. Use the signed-in direct loopback Workspace.
Choose Codex or OpenCode with ACP as the participating agents' default backends,
and start a direct chat with each agent so there is a conversation to enroll.

Select the agents to include. For each recipient, select only the senders
that should be allowed to ask it a question. An empty list grants nobody access.
Save and restart as usual, then reopen each enrolled chat to attach its session.
A peer request uses the recipient's own session and separate store. Busy,
unattached, or revoked peers will not run a request. A sender receives one
ask attempt per human turn; peers do not start nested asks or queue reviews.
The setup does not expose a public API or another web page. Existing standalone
agent tool setups keep their behavior.

## Data and recovery

- If an open chat loses its connection, keep editing the draft and use **Retry connection** beside the composer. Retrying only reads the chat; it never sends the draft. If the connection drops after you send and Workspace cannot confirm it, use **Refresh chat before sending** and check the transcript first.
- The workspace stores titles, conversation-to-agent bindings, preferences, and saved text turns in an embedded SQLite database. It keeps the historical filename `workspace.json`, but the active file is no longer JSON. The file remains owner-only (`0600`). Do not edit it or use a second writer. The selected agent's `sessions.json` separately owns native session bindings, in namespaces separate from the widget. An agent removed from the allowlist becomes inaccessible; adding it back does not transfer its history. Do not reuse an agent ID for a different trust boundary.
- Image uploads follow the selected agent's Web image limits, additionally capped at four images, 5 MiB per image, and 8 MiB for the whole encoded request. The transcript stores an attachment count, not the uploaded bytes; the chosen agent runtime may retain the original input under its own policy.
- Agent replies support headings, emphasis, lists, code blocks, tables, and HTTP(S) links. Raw HTML is not executed. Completed replies can include up to four downloadable text files within the saved reply size limit. Use **Create a file** in an empty direct chat to draft a request, or ask your agent to return a fenced block opening with ```` ```file notes.md ````, followed by the file text and a closing ```` ``` ```` on its own line. Downloads come from the saved reply, not from paths on the gateway. Binary files and arbitrary host-file downloads are not supported.
- A chat opens with its most recent turns. Use **Load older messages** to read earlier history. There is no workspace-wide transcript turn quota and no automatic pruning. The existing conversation, per-message and concurrent-turn limits still apply. If a send cannot be confirmed, use **Refresh chat before sending** beside the retained draft and check the transcript before deciding whether to send again. For a routine refresh, use **Chat options → Refresh chat**.
- The workspace does not automatically delete transcripts or retry a prompt after an interruption. If you lose the connection after sending, reopen the conversation and check the recorded turn before sending again. Live typing, activity, and approval prompts are not part of the saved transcript and are not replayed after a restart.
- A clean stop removes the socket. If startup reports **Workspace socket address is already in use**, stop the prior service first. After a crash, a trusted host operator must verify the existing entry is an owned stale socket and has no listener before moving it aside. Leave active, foreign-owned, symlink, or other unexpected entries untouched. Messaging does not remove a pre-existing socket on startup. If storage cannot confirm a write, the workspace returns an unavailable response instead of reporting the change as saved. A completed reply awaiting a write is retained in memory until a later request or orderly shutdown confirms the write. A process crash before that confirmation can still lose the reply. Saved running turns with neither a worker nor a retained outcome become interrupted; they are not replayed. A malformed journal or a different configured owner blocks startup. Preserve the affected data and restore a verified backup rather than discarding history.

### Upgrade, back up, and restore

**What the JSON-to-SQLite upgrade does on first start:**

1. Validates the old JSON journal and saves an exact private copy as
   `workspace-v1.json` (mode `0600`).
2. Atomically replaces the active file with the database, preserving conversation
   IDs, ordering, settings and existing session bindings.
3. Reports a startup error if migration cannot be confirmed. It does not fall
   back to an empty history.

Keep the database, any rollback-journal companion, and the JSON backup private.
Do not delete a rollback journal after a crash: SQLite may need it to recover
the last transaction.

Back up the workspace state and each agent's `sessions.json` while Messaging is stopped. Restore a consistent set with Messaging stopped and its original service-user permissions. These files serve different purposes:

- **Workspace state** restores the browser transcript, conversation IDs, and preferences.
- **Each agent's `sessions.json`** restores Messaging's binding to a native session ID, not the backend's conversation history.
- **Native session history** is stored by the selected backend. To resume the agent's context, back up and restore that history using the backend's supported method. Keep the original working path and matching backend configuration. Do not copy an entire credential-bearing home directory just to restore a session. See the [service guide's session notes](MANUAL-SERVICE.md#2-choose-a-harness-and-understand-sessions).

If you restore only Messaging's files, treat the result as transcript recovery. Seeing old messages in the browser does not prove the agent can resume. After a full restore, verify that a follow-up requiring context from before the backup succeeds in the restored chat.

An older binary cannot read the SQLite database. Downgrading requires explicitly restoring the pre-upgrade backup with the old binary and keeping the newer database separately; turns saved after migration are not present in the JSON backup.

## Test with disposable state

Run `cargo test --locked --test private_workspace` on Unix. This exercises the real socket, loopback-origin configuration and the local agent fixture. Run `python3 tests/private_workspace_ingress.py` with `nginx` and `htpasswd` installed to separately check the example proxy's authentication and header forwarding against a disposable upstream. That test does not qualify any actual deployment.

CI runs `node tests/fixtures/browser-workspace.mjs` with Playwright and Chromium on direct loopback HTTP. With `SOULSTEADS_WORKSPACE_TEST_HTTPS=1` the same test exercises the optional Nginx/HTTPS path, which also needs Nginx and OpenSSL. Both use temporary state and a local test agent at desktop and narrow widths.

For an opt-in check of the real Claude Code CLI, run the following with Playwright
and Chromium available in an isolated, loopback-only environment:

```sh
node tests/fixtures/browser-claude-code.mjs /path/to/soulsteads-messaging /path/to/claude
```

The fixture uses a disposable Claude home, a synthetic credential, and a local
Messages API peer. It checks project-skill discovery and invocation, shell
approval and denial, refusal of a native Write request, and native session
continuity after restarting Messaging. It does not exercise live Anthropic
authentication or billing.

### Goal status acceptance

1. Start an opted-in Harness goal from the owner's chat. Check the waiting
   state against the exact issue and first submission in Workboard. Keep a
   draft in the chat while opening the submission in a new tab.
2. Close the owner's browser. Use an independent reviewer to request changes.
   Reopen the Workspace in a fresh context after the corrected submission
   arrives. Verify the submission ID and revisions against Workboard. Approve
   the correction and close the issue in Workboard. Check that the Workspace
   shows both the approval and the Harness file check.
3. Repeat with an approved artifact changed on disk and with a required tool
   permission denied. After each prompt ends, reopen the owner's chat and
   compare the retained status with Harness and Workboard. A denied goal with
   no admitted Workboard observation should show unavailable evidence without
   submission details.
4. Check the terminal read in a fresh signed-in browser, a different agent's
   chat, and after sign-out. Read the same terminal chat several times and
   compare Harness launches, provider requests, journal records, and Workboard
   effects before and after. Restart Messaging and confirm that the chat
   remains available with status unavailability.
5. At desktop, 768px, and 320px widths, verify that the transcript and composer
   stay reachable and `QA-1` stays together. Open details by keyboard, scroll
   to the budget, and close the disclosure with Escape. At a short phone
   height and 200% zoom, verify that **Close goal details** stays visible while
   scrolling, and that dismissal returns focus to a visible disclosure.
   Check the same flow with touch at a phone width.
6. Send conflicting same-revision evidence and an older issue update at higher
   wire ordinals. The accepted submission stays linked and a later valid
   terminal result still appears. Verify issue-only completion for a goal
   without configured artifacts and ensure the view omits another worker's
   submission and reviewer.

## Open from Agent Manager with Vault

On a trusted machine where both services run as the same OS user, build versions of
Messaging and Agent Manager that support the private launch handoff. Set
`privateWorkspace.managerLoginOrigin` in the Messaging manifest to the
exact direct loopback origin of Agent Manager (for example `http://127.0.0.1:7310`).
Keep the Workspace in direct loopback mode with `browserLogin: true` on a distinct
port. Restart Messaging so it creates `manager-launch.sock` in the owner-only
Workspace directory. This setting is optional; HTTPS proxy mode does not support it.

In Agent Manager, save the Workspace operator key as an API secret in Vault
and bind that credential and the absolute socket path to the enrolled local Messaging
Workspace application (`vault_launch.product = "messaging"`). Bind the dashboard root
`/`, not an embedded chat widget. Unlock Vault in Agent Manager and use the
application's Open link. Manager sends the key to the owner-only socket, and the
browser uses a short-lived, one-use ticket to create the ordinary Workspace session.
Neither the key nor ticket is put in a URL. Normal Workspace sign-in and sign-out
continue to work. Remote hosts and cross-host browser access are not supported.
