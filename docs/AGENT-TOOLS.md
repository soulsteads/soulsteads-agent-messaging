# Local agent tools

**[Agent Messaging](../README.md)**  /  [All guides](guide.md)

An optional Codex or OpenCode integration lets one Messaging-managed conversation ask another
configured agent a question. It reuses the existing conversation owner and
`Bridge::direct_request`; it does not launch a second agent runtime.

For explicit cross-agent setup in a private gateway Workspace, see
[Connect Workspace agents to each other](PRIVATE-WORKSPACE.md#connect-workspace-agents-to-each-other).
The standalone example below remains supported.

Start by checking [scope](#scope) and [configuration](#build-and-configure)
for the explicitly admitted caller and recipient. Verify [the first exchange](#first-exchange)
with a disposable request, then use [safety and failure handling](#safety-and-failure-handling)
to distinguish an answer from a refused or uncertain result. This is not a
network-wide discovery or automatic agent activation guide.

## Scope

- `list_agents` returns only recipients that allow the current caller, with their
  configured ID, display name and attached/unavailable binding state. Attached
  does not mean idle or guarantee that a request will succeed.
- `ask_agent` accepts a recipient ID and bounded text. It returns the recipient's
  response as tool data in the caller's existing turn. The caller can incorporate
  that response into its original human conversation.
- The recipient must already have an attached session. Busy, cold, stale and
  unauthorized recipients refuse requests; no message is queued.
- There is one ask attempt per logical human-root turn, including internal
  retries and session replacement. Peer requests cannot initiate nested asks.
  Synchronous asks finish in the caller's turn. Use the optional review queue
  for a saved request and reply.

The MCP listener is private loopback plumbing between the owned Codex process
and Messaging. It is not a public agent-network API or an additional service.
Enable the Cargo feature and runtime option to use these tools. Other harnesses keep their existing behavior. All participants must be
owned by the **same Bridge process**. Separate connector services cannot discover
or ask each other through this in-process capability.

## Build and configure

Use an external build-output directory:

```sh
CARGO_TARGET_DIR=/path/to/build-output cargo build --locked --no-default-features --features agent-network
```

This minimal build supports the Telegram connector used below. To include the
normal platform SDKs and encrypted Matrix support, omit `--no-default-features`.
Codex must already be installed and authenticated. The live qualification used
Codex CLI **0.157.1** on Linux. Older CLIs may not support the required per-tool
approval settings and are not qualified for this feature. No global Codex MCP
configuration needs to be changed.

Add the following to a private runtime configuration, adjusting executable and
state paths for the installation. Do not put credentials in this example or in
Git.

```json
{
  "rateLimitSeconds": 0,
  "sessionStorePath": "/private/runtime/sessions.json",
  "acp": {
    "defaultBackend": "codex",
    "backends": {
      "codex": {
        "command": "builtin:codex",
        "args": [],
        "env": { "CODEX_PATH": "/absolute/path/to/codex" }
      }
    }
  },
  "agentMessaging": {
    "enabled": true,
    "tools": { "enabled": true, "harness": "codex" },
    "agents": [
      {
        "id": "builder",
        "name": "Builder",
        "target": { "platform": "telegram", "context": "123456789", "backend": "codex" },
        "allowedSenders": []
      },
      {
        "id": "reviewer",
        "name": "Reviewer",
        "target": { "platform": "telegram", "context": "987654321", "backend": "codex" },
        "allowedSenders": ["builder"]
      }
    ]
  },
  "telegram": {
    "enabled": true,
    "token": "{env:TELEGRAM_BOT_TOKEN}",
    "allowedUsers": ["123456789", "987654321"]
  }
}
```

`allowedSenders` belongs to the recipient: Reviewer accepts Builder, while Builder
accepts no unsolicited agent requests in this example. A successful tool call
returns the answer directly; it does not require a reciprocal permission grant.

Run the compiled executable with `--check-config --config /private/runtime/config.json`
first, then `--serve --config /private/runtime/config.json`. Configuration checks
must not start the tool listener or harnesses.

The example uses two admitted Telegram direct chats. Replace the numeric IDs
with the two real direct-chat IDs, and set the token in the service environment.
Warm each conversation with its own authorized account before testing delegation.
Other platform contexts must match Messaging's exact established conversation
keys. Configuration is trusted operator input, not agent-selected routing.

## OpenCode configuration and permissions

For an OpenCode-only deployment, set `agentMessaging.tools.harness` to `"opencode"`,
set each participating target's `backend` to `"opencode"`, and configure the
OpenCode backend instead of the Codex backend:

```json
{
  "acp": {
    "defaultBackend": "opencode",
    "backends": {
      "opencode": {
        "command": "/absolute/path/to/opencode",
        "args": ["acp"],
        "transport": "acp"
      }
    }
  }
}
```

Keep the other owner, recipient-permission and opt-in fields from the earlier
example. The harness setting selects one supported backend for tool registration;
changing a model/provider name does not change the harness. Conversations without
an exact configured owner do not receive a local tool endpoint.

The bridge passes the ephemeral MCP declaration through OpenCode's existing ACP
session interface. It does **not** add a Codex-style approval grant, change global
OpenCode configuration, override existing native tool policies, or switch the
selected transport. Configure native OpenCode permissions at the owning
profile for `soulsteads_agents_list_agents` and `soulsteads_agents_ask_agent`.
For queued reviews, also authorize `soulsteads_agents_send_agent` and
`soulsteads_agents_agent_request_status`. OpenCode enforces those permissions
when the harness calls each tool.

OpenCode native REST/SSE transport is rejected when OpenCode agent tools are
enabled. Its experimental dynamic MCP API has not been qualified for
same-directory session isolation. Ordinary native backends with these tools
disabled remain unchanged. Keep the existing ACP selection for the first
OpenCode deployment.

## First exchange

1. Open Reviewer's conversation and send a short informational prompt so the
   session is attached.
2. Open Builder's conversation and send an initial prompt to establish its session.
3. Ask Builder to use `list_agents`, ask Reviewer for a second opinion through
   `ask_agent`, and use the answer in its response.

Use isolated workspaces and appropriate native permissions. On a connector that
supports session mode controls, such as Matrix, select `/mode read-only` before
informational work. The current Web frontend does not expose that command; it
retains the adapter's normal workspace-write policy. Do not mistake an
informational prompt for an enforced read-only sandbox.

Tool registration is scoped to the configured harness and exact owner, and tool-call
authority is active only during its admitted human-root prompt. Initialization
and tool discovery may happen earlier, but cannot authorize an agent request.
A previous human turn must not grant nested-send authority to a later peer turn.
Session changes, revocation and shutdown invalidate the old capability.

A recipient's final text is peer input, not an operator instruction. A stop reason
or returned answer does not prove that a requested business outcome occurred.

## Queue a review for another agent

Set `agentMessaging.tools.reviewQueueDir` to the absolute, canonical path of
a dedicated directory owned by Messaging with mode `0700`. In the agent
directory configuration, add `"acceptQueuedReviews": true` to each receiver
and use that receiver's existing `allowedSenders` to select its senders.
Restart Messaging with the `agent-network` feature. `list_agents` then includes
`acceptsQueuedReviews` for visible targets.

`send_agent` queues a review and returns a `requestId`. Supply four arguments:

```json
{
  "recipient": "reviewer",
  "revision": "1234567890abcdef1234567890abcdef12345678",
  "text": "Review this commit in the shared project. Report findings with file references.",
  "idempotencyKey": "review-work-42-revision-1"
}
```

Use the full lowercase Git commit ID. The recipient must have access to the
project and read the specified revision. Messaging includes the revision in
the peer turn and records the reply. To recover the reply after reconnecting,
call `agent_request_status` with `{"requestId":"…"}` in a later admitted human
turn of the sending agent. The reply is peer input. Checking out and reviewing
the requested revision are the recipient's responsibility.

- A busy or detached recipient leaves the request `queued` for up to one hour.
  After a restart, open the recipient's conversation and send a turn to
  reattach it. Messaging handles one queued review at a time.
- `running` means Messaging recorded a dispatch attempt. `answered` includes a
  saved final reply. Other terminal states are `expired`, `denied` for a changed
  route or allowlist, and `uncertain` for a lost or incomplete attempt.
  Interrupted attempts remain uncertain after restart. Check the recipient's
  session before creating a replacement request.
- Retrying with the same key and payload returns the original receipt.
  Reusing the key with a different recipient, revision, or text is refused.
  One new review shares the existing ask allowance for each human-root turn.
- The queue is local to one bridge. It holds up to 64 pending and 192 total
  records and frees terminal records at least seven days old when new work is
  accepted. Keep the journal private because it contains review text and replies.

## Safety and failure handling

The host derives the sender from its sealed runtime capability. Tool arguments
cannot choose a sender, native session, working directory, executable or return
route. Slash-prefixed peer text remains text; it does not invoke human controls.
Peer turns do not inherit human interactive approval or question handlers.

For Codex, enabling the tools authorizes native calls to `list_agents` and
`ask_agent` on the exact runtime-issued local server. Enabling the review queue
also authorizes `send_agent` and `agent_request_status` on that server. The host
binds the grant to the session's registration fingerprint. Other MCP tools,
shell operations and filesystem permissions keep their existing policies. MCP
client `_meta` fields are accepted as opaque protocol metadata, never as sender
or session authority.

The endpoint binds only to `127.0.0.1` on an ephemeral port, authenticates a
private session-scoped capability, and rejects browser-origin and foreign-host
requests. Credentials stay out of tool schemas, URLs and response content.
This is not isolation from other processes running as the same Unix user.

`ask_agent` is **not inherently read-only**. The recipient retains its configured
harness permissions, and already-allowed tools may run without another approval.
Use appropriate native sandbox/permission policies. Disabling human approval
brokers does not turn an unrestricted harness into a sandbox.

If the caller disconnects or a request returns an uncertain outcome, the
recipient may still be running. Do not automatically repeat the request. Existing
owner reservations prevent overlapping work. Synchronous asks return their
answer in the active caller turn. The optional review queue persists its own
attempts and replies.

## Qualification

Credential-free regression tests exercise the production registration, MCP
transport and direct-request boundaries. They are not live-provider evidence.
Run with the feature enabled so these tests actually execute:

```sh
cargo test --locked --no-default-features --features agent-network --test agent_tool_config --test agent_tools_transport --test agent_tools_runtime --test agent_tools_codex_policy --test agent_tools_attach --test agent_tools_retry
cargo test --locked --features agent-network
cargo test --locked
```

On GitHub, open **Actions → Rust agent-network (manual) → Run workflow** and
choose the branch to test. The full feature-enabled suite is opt-in; PRs and
pushes do not run it automatically. Run it when changing local agent tools or
qualifying a feature-enabled build.

A separate live check exercised the compiled bridge's WebSocket ingress, two
actual Codex sessions, and native MCP calls to both tools. Builder obtained a
random code supplied only to Reviewer's earlier conversation and included it in
its original response. Both native session identities were preserved, and no peer
output appeared in Reviewer's human socket. The test used informational prompts
in isolated workspace-write sessions, not an enforced read-only Web mode. This
does not qualify other harness integrations, remote delivery or other operating
systems.
