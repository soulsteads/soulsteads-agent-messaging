# Private Messaging workspace

**Using the published v0.5.0 binary?** To resume an agent conversation after
restoring the Workspace, separately back up and restore the backend's native
session history using the backend's supported method. The Workspace files alone
do not preserve that history. Follow the
[v0.5.0 Workspace guide](https://github.com/soulsteads/soulsteads-agent-messaging/blob/v0.5.0/docs/PRIVATE-WORKSPACE.md)
for its JSON store. The rest of this guide describes the SQLite-backed Workspace.

The private workspace is an opt-in browser app for one owner. Choose an agent in the sidebar and start typing. Each enabled agent has one direct chat, shared across your authorized devices. Messaging opens or resumes the backend session for you. Opening an unused chat does not start a session; sending the first message does. Reloading the same tab returns to the selected agent when it is still available. Your default agent and live-progress preference are saved on the server.

On upgrade, each agent's newest-created, unarchived conversation becomes its direct chat and keeps its original session binding. Other saved conversations remain available under **Earlier chats** as read-only transcripts. Nothing is merged, deleted, or imported from Matrix, Mattermost, or other connectors.

This app is separate from `/chat` and the embedded widget. It does not import their sessions, accept widget client IDs, or expose a WebSocket. The browser uses same-origin HTTP requests to send messages and read progress. **Stop** asks the agent to cancel the current turn; it is not a kill switch.

### Tool activity

The workspace uses the same tool-notice pipeline and per-agent `toolMessages` settings as the chat connectors. Open **Tool activity** below the reply to see calls and their reported status, including skill loads and console commands when the agent reports them. The compact summary flags failures and incomplete activity without opening the log. Enable `showArguments` to see details such as skill names and command text. `showOutputFor` selects which tool outputs appear; open **Show output** to read a literal excerpt. Call visibility and output selection are independent. For example:

```json
{"toolMessages":{"mode":"events","showArguments":true,"showOutputFor":["bash","exec_command"]}}
```

Tool activity is separate from Markdown replies. A small in-memory cache lets you inspect the latest turn's activity after it finishes, even if it finished between browser polls. Activity is not written to the chat history, can be evicted, and is cleared on gateway restart. Turn off **Show live progress** to hide the panel without hiding approval requests.

Agent Home profiles, connector credentials, backend configuration, and tool-approval policy remain host-managed. With `privateWorkspace.toolApprovals` set to `true`, supported ACP agents can ask the signed-in workspace owner to **Approve once** or **Deny** a tool request in chat. The setting defaults to `false`. Review the request before approving it: the workspace is not a sandbox, and tools that the harness already permits can run without asking. Decisions are specific to the pending request; there is no “always allow” control. Interactive agent questions are not supported.

## Slash commands

Type `/` in the message box to browse workspace commands. Use the arrow keys and Enter or select a command with the pointer. Esc closes the menu without discarding the draft.

- `/search` focuses the agent filter.
- `/file` drafts a request for a downloadable text file without sending it.
- `/status` shows the current turn status. `/stop` (also `/cancel`) requests cancellation in the current chat, just like the **Stop** button.
- `/help` (also `/commands`) shows the menu.

The workspace handles these exact command names locally. Other slash-prefixed messages are sent to your selected agent like ordinary messages; agent-native command support depends on the backend. Matrix and Mattermost connector commands are not available in this workspace unless documented above.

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
Choose a different port if a legacy Web listener in the same manifest binds
to the same loopback address or to all IPv4 addresses.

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
4. From a browser on the private network, open the dedicated origin. Confirm that no credentials and an unrecognized account both fail; confirm that a permitted account can create and reopen a disposable conversation. A direct connection to the legacy Web listener must not reach the workspace API. Every private page, asset, conversation, and settings request requires the configured identity, and every write requires the configured `Origin`.

## Browser sign-in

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

Open **Configuration** in the Workspace header and select an agent. Open a
connector card to edit Telegram, Matrix, Mattermost, Slack, Discord, WhatsApp, or
Workspace chat attachment settings. Use **Agent backend** to choose a
host-provisioned default for new sessions. **Backend session defaults** can
also select a model or reasoning effort by ID. Find the IDs with `/model` or
`/effort` in a chat. The harness must advertise the setting when a new
session opens; unsupported values fail before a prompt is sent. Leave a field
blank to use the harness default. Existing chats keep their backend and settings.
You do not need a separate Web widget listener.

The editor validates and saves changes without starting connectors or
restarting the service. Use the normal host restart when ready. Reload and
review your edits if the manifest changed on the host.

Credentials, executable paths, unrestricted access policies, and listener
addresses stay on the host. See [gateway bindings](SETUP.md#run-multiple-agents-in-one-gateway)
for Slack/Discord token references and host-side WhatsApp pairing.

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

- The workspace stores titles, conversation-to-agent bindings, preferences, and saved text turns in an embedded SQLite database. It keeps the historical filename `workspace.json`, but the active file is no longer JSON. The file remains owner-only (`0600`). Do not edit it or use a second writer. The selected agent's `sessions.json` separately owns native session bindings, in namespaces separate from the widget. An agent removed from the allowlist becomes inaccessible; adding it back does not transfer its history. Do not reuse an agent ID for a different trust boundary.
- Image uploads follow the selected agent's Web image limits, additionally capped at four images, 5 MiB per image, and 8 MiB for the whole encoded request. The transcript stores an attachment count, not the uploaded bytes; the chosen agent runtime may retain the original input under its own policy.
- Agent replies support headings, emphasis, lists, code blocks, tables, and HTTP(S) links. Raw HTML is not executed. Completed replies can include up to four downloadable text files within the saved reply size limit. Use **Create a file** in an empty direct chat to draft a request, or ask your agent to return a fenced block opening with ```` ```file notes.md ````, followed by the file text and a closing ```` ``` ```` on its own line. Downloads come from the saved reply, not from paths on the gateway. Binary files and arbitrary host-file downloads are not supported.
- A chat opens with its most recent turns. Use **Load older messages** to read earlier history. There is no workspace-wide transcript turn quota and no automatic pruning. The existing conversation, per-message and concurrent-turn limits still apply. If a send cannot be confirmed, use **Refresh chat before sending** beside the retained draft and check the transcript before deciding whether to send again. For a routine refresh, use **Chat options → Refresh chat**.
- The workspace does not automatically delete transcripts or retry a prompt after an interruption. If you lose the connection after sending, reopen the conversation and check the recorded turn before sending again. Live typing, activity, and approval prompts are not part of the saved transcript and are not replayed after a restart.
- A clean stop removes the socket. After a crash, confirm the prior service has stopped and the entry is a stale socket before a trusted host operator removes it. Messaging does not remove a pre-existing socket on startup. If storage cannot confirm a write, the workspace returns an unavailable response instead of reporting the change as saved. A completed reply awaiting a write is retained in memory until a later request or orderly shutdown confirms the write. A process crash before that confirmation can still lose the reply. Saved running turns with neither a worker nor a retained outcome become interrupted; they are not replayed. A malformed journal or a different configured owner blocks startup. Preserve the affected data and restore a verified backup rather than discarding history.

### Upgrade, back up, and restore

On first start after upgrading, Messaging validates the old JSON journal, saves an exact copy as `workspace-v1.json` (mode `0600`), and atomically replaces the active file with the database. Conversation IDs, ordering, settings, and existing session bindings are preserved. If migration cannot be confirmed, the workspace reports a startup error; it does not fall back to an empty history. Keep the database, any rollback-journal companion, and the JSON backup private. Do not delete a rollback journal after a crash: SQLite may need it to recover the last transaction.

Back up the workspace state and each agent's `sessions.json` while Messaging is stopped. Restore a consistent set with Messaging stopped and its original service-user permissions. These files serve different purposes:

- **Workspace state** restores the browser transcript, conversation IDs, and preferences.
- **Each agent's `sessions.json`** restores Messaging's binding to a native session ID, not the backend's conversation history.
- **Native session history** is stored by the selected backend. To resume the agent's context, back up and restore that history using the backend's supported method. Keep the original working path and matching backend configuration. Do not copy an entire credential-bearing home directory just to restore a session. See the [service guide's session notes](MANUAL-SERVICE.md#2-choose-a-harness-and-understand-sessions).

If you restore only Messaging's files, treat the result as transcript recovery. Seeing old messages in the browser does not prove the agent can resume. After a full restore, verify that a follow-up requiring context from before the backup succeeds in the restored chat.

An older binary cannot read the SQLite database. Downgrading requires explicitly restoring the pre-upgrade backup with the old binary and keeping the newer database separately; turns saved after migration are not present in the JSON backup.

## Test with disposable state

Run `cargo test --locked --test private_workspace` on Unix. This exercises the real socket, loopback-origin configuration and the local agent fixture. Run `python3 tests/private_workspace_ingress.py` with `nginx` and `htpasswd` installed to separately check the example proxy's authentication and header forwarding against a disposable upstream. That test does not qualify any actual deployment.

CI runs `node tests/fixtures/browser-workspace.mjs` with Playwright and Chromium on direct loopback HTTP. With `SOULSTEADS_WORKSPACE_TEST_HTTPS=1` the same test exercises the optional Nginx/HTTPS path, which also needs Nginx and OpenSSL. Both use temporary state and a local test agent at desktop and narrow widths.
