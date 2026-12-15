# Architecture

Soulsteads Agent Messaging is a local bridge between chat connectors and an existing coding-agent backend. It accepts an admitted chat event, maps it to a conversation, runs or resumes an agent session, and presents activity and the final reply through the originating connector. The executable owns bridge policy and bindings; the native backend owns its own model execution, session implementation, and tool permissions.

```mermaid
flowchart LR
    U[Operator] --> C[Chat connector or Web UI]
    C --> B[Bridge: admission, routing, sessions]
    B --> S[Session store and workspaces]
    B --> A[ACP or OpenCode-native client]
    A --> N[Separate native agent backend]
    N --> A
    A --> B
    B --> C
```

## Startup and boundaries

At startup, the CLI loads configuration, validates connector access, and constructs one [`Bridge`](../src/runtime.rs) for a single-agent configuration. `--check-config` stops after local validation; `--serve` prepares enabled connector tasks and supervises them until shutdown. The [startup path](../src/main.rs) does not dispatch prompts until task preparation succeeds.

A gateway manifest creates a separate `Bridge` and state subtree for each named agent. It validates unique connector identities and locks shared state before serving. The gateway is one local process, not cross-host routing, and message text does not choose an agent. See [`src/gateway.rs`](../src/gateway.rs) and the [gateway setup notes](SETUP.md#run-multiple-agents-in-one-gateway).

A `Bridge` is in the Messaging process. A backend client starts and speaks to a **separate native backend process**: usually an ACP server, or OpenCode’s native transport when configured. Backend selection and launch are centralized in [`runtime.rs`](../src/runtime.rs) and [`backend.rs`](../src/backend.rs). The bridge supplies an explicit working directory, selected configuration environment, and transport; it is not a sandbox, and choosing a workspace does not reduce the backend’s operating-system permissions.

## From message to reply

Connector implementations normalize platform payloads and use a `Sink` to send typing, activity, media, errors, and replies. The canonical handler is [`Bridge::handle` / `handle_inner`](../src/runtime.rs): every normal connector route arrives as an `Event` before prompt execution.

```mermaid
sequenceDiagram
    participant C as Connector
    participant B as Bridge
    participant R as Session store
    participant A as Native backend
    C->>B: normalized Event
    B->>B: allowlist, trigger, dedupe, rate checks
    B->>R: selected backend and binding
    B->>A: launch/resume or create session
    A-->>B: activity, permission/question requests, output
    B-->>C: activity and scoped interactions
    B->>C: final reply or error
    B->>R: binding and selected backend updates
```

Admission checks reject ignored users or rooms, bots, duplicates, oversized text, and unauthorized users before a prompt. Trigger, mention, direct-message, thread, and platform rules then decide whether the event is a request. A conversation key is connector plus room, optionally including a thread when `threadIsolation` is enabled. The handler serializes mutable state and does not turn peer data into human commands.

For a prompt, the bridge opens the selected backend session or resumes its binding. It presents backend text and configured tool activity, and brokers supported approvals or questions only for an admitted human-root turn. On completion it uploads supported media, sanitizes reply text, emits the terminal response, and records an observation. Cancellation is a backend request, not a guarantee that every agent-started process has stopped.

### Private Workspace turn admission

The authenticated Workspace route hands the parsed submission to its
[turn service](../src/workspace/turn_service.rs). That service owns the worker
through admission, the backend attempt, and settlement; disconnecting an HTTP
caller does not cancel or replay it. An accepted receipt means the turn was
saved, not that the backend received it. A local cooldown rejects the
submission before saving it and reports the remaining wait. The browser keeps
the unsent text and attachments and never retries automatically.

## Sessions, state, and work

A **session** is a durable bridge binding from `(connector, conversation context, backend)` to a backend session ID, identity, and working directory. [`Store`](../src/store.rs) persists it in versioned JSON with locking, symlink rejection, atomic replacement, and private file modes. A changed backend identity or agent home prevents silent resume under a different identity. `/detach` closes the bridge attachment without deleting backend history; `/clear` removes a binding and can request deletion of the native session.

A session is not a queued job. Live conversations and their native clients are retained in memory while attached. Follow-up behavior is backend-specific; the built-in serial follow-up path may hold short-lived in-memory messages, which are discarded on cancellation, failure, disconnect, or restart. Optional retention sweeps remove inactive bindings and shut down attached clients. There is no general durable prompt queue or automatic replay.

## Connectors and optional integrations

The production connector surface includes Telegram, Matrix, Mattermost, Slack, Discord, WhatsApp, and the built-in Web interface. All need explicit configuration and access policy; only Telegram has a guided setup. Matrix and WhatsApp require optional platform SDK support, and Web has no built-in login. Supported paths do not mean every provider/account combination has been qualified live; see the [README](../README.md#what-works-with-it) and [setup guide](SETUP.md).

The `agent-network` feature is optional and intentionally narrower than a network protocol. Its local tools and `Bridge::direct_request` reuse already attached owners in the **same Messaging process**; busy, detached, revoked, or unauthorized recipients refuse. Direct asks are not durable delivery and are not queued. The optional review queue persists bounded local review requests separately. See [Agent tools](AGENT-TOOLS.md) and [API qualification limits](API-QUALIFICATION.md) for the scope of these local capabilities.
