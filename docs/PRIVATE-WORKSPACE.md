# Private Messaging workspace

The private workspace is an opt-in browser app for one owner. Use it to choose an agent, create and reopen conversations from your other devices, rename or archive them, send messages with permitted images, follow progress, and request cancellation. Your default agent and live-progress preference are saved on the server. Archived conversations stay readable and can be restored.

This app is separate from `/chat` and the embedded widget. It does not import their sessions, accept widget client IDs, or expose a WebSocket. The browser uses same-origin HTTP requests to send messages and read progress. Agent Home profiles, connector credentials and permissions, backend configuration, and tool-approval policy remain host-managed. The workspace does not handle interactive tool approvals or questions; an agent must run within its host-configured capabilities.

## Configure a private HTTPS ingress

1. Use a dedicated HTTPS virtual host on a private network. Do not mount the workspace alongside unrelated apps on the same origin. Authenticate the owner at the reverse proxy. The workspace trusts that proxy to replace `X-Workspace-User` with the authenticated username and strip `Authorization`, as in [the Nginx example](examples/private-workspace-location.nginx). Do not forward a caller-supplied identity. Keep the password verifier outside Git.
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

## Data and recovery

- The workspace stores titles, conversation-to-agent bindings, preferences, and bounded text transcripts in `workspace.json` with mode `0600`. The selected agent's `sessions.json` keeps workspace and widget bindings in separate namespaces. If that file exists, it must be a regular, single-linked file owned by the service user with mode `0600`. Keep both files in private backups. Back up or restore while Messaging is stopped. An agent removed from the allowlist becomes inaccessible; adding it back does not transfer its history to a different owner. Do not reuse an agent ID for a different trust boundary.
- Attachments follow the selected agent's Web image limits, additionally capped at four images, 5 MiB per image, and 8 MiB for the whole encoded request. The transcript stores an attachment count, not the uploaded bytes; the chosen agent runtime may retain the original input under its own policy. Agent replies are shown as plain text.
- The workspace retains up to 128 conversations and 128 turns total, with at most four active turns. If creation could not be confirmed, **Retry create** checks the same request without creating a duplicate. If you already reloaded the page, check the conversation list before creating it again.
- The workspace does not automatically delete transcripts or retry a prompt after an interruption. If you lose the connection after sending, reopen the conversation and check the recorded turn before sending again. Cancellation before dispatch prevents submission. After dispatch, requesting cancellation does not prove that the backend stopped the turn.
- A clean stop removes the socket. After a crash, confirm the prior service has stopped and the entry is a stale socket before a trusted host operator removes it. Messaging does not remove a pre-existing socket on startup. If storage cannot confirm a write, the workspace returns an unavailable response instead of reporting the change as saved. A completed reply awaiting a write is retained in memory until a later request or orderly shutdown confirms the write. A process crash before that confirmation can still lose the reply. Saved running turns with neither a worker nor a retained outcome become interrupted; they are not replayed. A malformed journal or a different configured owner blocks startup. Preserve the affected data and restore a verified backup rather than discarding history.

## Test with disposable state

Run `cargo test --locked --test private_workspace` on Unix. This exercises the real socket and local agent fixture. Run `python3 tests/private_workspace_ingress.py` with `nginx` and `htpasswd` installed to separately check the example proxy's authentication and header forwarding against a disposable upstream. That test does not qualify any actual deployment.

CI also runs `node tests/fixtures/browser-workspace.mjs` with Playwright, Chromium, Nginx, `htpasswd`, and OpenSSL. The test starts the built gateway behind a temporary HTTPS origin and opens the real workspace at desktop and narrow widths. It uses only temporary state and a local test agent.
