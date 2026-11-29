# Private Messaging workspace: ingress contract

The example in `examples/private-workspace-location.nginx` is an integration building block, not a deployable workspace. It demonstrates the sign-in boundary; it does not implement conversation storage or authorization in Messaging.

- Use a dedicated HTTPS virtual host with private network access controls. Include the example at server scope. Put the password verifier file outside Git, readable only as needed by Nginx, and provision it separately.
- Define `$workspace_connection` in Nginx's `http` scope with a `map` from `$http_upgrade`: use `upgrade` for an upgrade request and `close` when the header is empty.
- The upstream must be reachable only by the trusted proxy (for example through a permission-restricted Unix socket on the same host). Do not use the legacy widget listener or a port exposed to other mesh clients. The proxy replaces `X-Workspace-User` and does not forward the browser's `Authorization` header.
- The future workspace backend must still check the exact configured owner, origin for browser writes and WebSocket connections, and session ownership and agent access on every operation. Keep private conversations in a separate routing namespace that the legacy widget cannot access. Do not treat a session ID as a credential.

Run `python3 tests/private_workspace_ingress.py` with `nginx` and `htpasswd` installed to check the example against a disposable upstream. The test checks ingress authentication, header replacement, credential stripping, and forwarding of a WebSocket upgrade request. It does not test a Messaging WebSocket handshake or conversation isolation.
