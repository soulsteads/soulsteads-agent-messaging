# Run Agent Messaging in a container

**[Agent Messaging](../README.md)**  /  [All guides](guide.md)

Build a Linux image from this repository with Docker or Podman. Run these
commands from the root of a Git checkout that contains `Dockerfile`. You need
a running container engine and network access for the public build dependencies.
No registry account or host language toolchain is required; the build pulls
public base images. The direct CLI examples support both engines; the Compose
recipe specifically uses Docker Compose v2.

Choose the image by the way you want to use Messaging. These are source-build
recipes, not instructions to download an already published image.

| Goal | Recipe |
|---|---|
| First private browser reply on a native Linux host | [Private Workspace first run](#start-with-the-private-web-workspace-native-linux) |
| A headless bridge with no browser | [Minimal connector-only image](#build-the-minimal-image-for-connector-only-use) |
| Include a native backend in the image | [OpenCode, Pi and Codex](#optional-opencode-pi-and-codex-image) or [released Harness](#optional-image-with-released-soulsteads-agent-harness) |
| Preserve existing service state | [Move an existing bridge](#move-an-existing-native-bridge-into-a-container) · [Retain state](#retain-state) |

**First-run checkpoint:** the container is running, the owner can sign in, and
a real backend reply succeeds. Image build, a saved backend, and container
health alone do not establish that connection.

## Start with the private web Workspace (native Linux)

Use **Docker Compose v2** if you want to chat from a browser on the same trusted
Linux host. The optional harness image below includes Pi, OpenCode, and Codex,
but the lightweight default image does not include these clients.

### One-command first run

From the source checkout on a trusted native Linux host, with the engine,
`curl` and `ss` (iproute2) installed, open a **private interactive terminal**:

```sh
sh scripts/container-workspace-quickstart.sh
# Or use native Linux Podman:
sh scripts/container-workspace-quickstart.sh podman
```

This builds the bundled image, prepares an empty private named volume,
issues the one-time owner code directly in your terminal (the transient
enrollment container has no engine logging), and starts the local Workspace.
It prints the browser URL and exact restart command. Open the URL, enroll,
choose an installed backend and save it; restart when the guide asks. Configure
the agent's model/provider and verify a first reply before enabling connectors.

The helper is **fresh-install only**. Its default project/volume name is
`soulsteads-messaging-workspace` (Compose data volume:
`soulsteads-messaging-workspace_data`). If you already have an installation,
keep its existing project and volume instead. The helper refuses an existing
project or named volume and never uses volume deletion or credential reset.
If first setup fails partway through, keep the volume and follow
[Resume an interrupted first run](#resume-an-interrupted-first-run); do not run
the helper again on that volume.

Optional: choose `--name my-workspace --port 8788` for a separate fresh
installation, or use `--skip-build` after building the required local bundled
image yourself. For a helper-created Compose installation, use the
same project name in later Compose commands (for the default:
`docker compose -p soulsteads-messaging-workspace ps`, `stop`, `start`,
or `down` without `-v`). Keep the same project name in the manual commands below.

### Manual Compose alternative

Use this instead of the helper if you want to perform every step yourself.
The example uses the helper's explicit project name. For a fresh installation
choose a name that does not exist. For an existing installation, follow the
recovery or restart steps with the original project name instead.

```sh
name=soulsteads-messaging-workspace
image=${MESSAGING_IMAGE:-localhost/soulsteads-agent-messaging:harnesses}
export MESSAGING_IMAGE="$image"
docker compose -p "$name" build
docker compose -p "$name" run --rm --no-deps messaging workspace setup --setup-only --prepare
docker run --rm -it --pull=never --log-driver none --network none --read-only --tmpfs /tmp \
  -v "${name}_data:/data" "$image" workspace issue-enrollment \
  --directory /data/home/.soulsteads/messaging/workspace/workspace
docker compose -p "$name" up -d --no-build
```

1. Preparation creates the empty, private Workspace in a named volume and
   prints its URL. No backend starts during setup.
2. Run the enrollment command in a private terminal. Visit
   **http://127.0.0.1:8787/** and enter the one-time enrollment code, choose
   your username/password, then sign in. Save your separately generated
   Workspace access key privately as a recovery/integration credential; it
   lives in the named volume at
   `/data/home/.soulsteads/messaging/workspace/login-key`. In a private terminal,
   retrieve it with `docker run --rm -it --pull=never --log-driver none --network none --read-only -v "${name}_data:/data" --entrypoint cat "$image" /data/home/.soulsteads/messaging/workspace/login-key`.
   Do not send it to chat or logs; remove the key file only after safely storing it,
   as the setup CLI instructs.
3. Choose **Continue setup**, select an installed backend, and save it in the
   owner guide. The service asks you to restart before that backend can run.
   Run `docker compose -p "$name" stop` followed by `docker compose -p "$name" start`, reopen the
   same URL, and configure the chosen native client's account/provider inside
   the container under its persistent runtime HOME, not on the host. Open
   **Configuration** to review available backends and connectors. A saved
   backend or installed launcher does not establish that a model is connected.
4. Check status with `docker compose -p "$name" ps` and
   `docker compose -p "$name" logs messaging`. Send a short message only after your
   chosen backend is configured; a real reply is the readiness check.

> [!IMPORTANT]
> This recipe uses the Linux host network; authenticated Workspace listens on
> **127.0.0.1 only**. Do not add `ports:`, a public listener or a TCP relay, and
> do not expose this HTTP origin to a LAN or tailnet.

- Host networking shares the host's network namespace. Run only on a trusted
  host; use the connector-only bridge-network recipe below if you do not need a browser.
- Docker Desktop and virtual-machine engines do not necessarily share the
  browser host's loopback and are not qualified by this recipe. Do not disable
  Enhanced Container Isolation or publish a port as a workaround.
- For other devices, use the [private HTTPS ingress guide](PRIVATE-WORKSPACE.md#configure-a-private-https-ingress)
  for a separate reviewed deployment. The Configuration editor remains direct-loopback only.

If the port is already occupied, choose a different `--port` during first
preparation and open the exact URL printed by the CLI. The service uses the
saved manifest, not a hard-coded port. If preparation reports existing
different settings, preserve them and use the existing service instead of
reinitializing the volume.

**Restart and upgrade without redoing onboarding:**

```sh
docker compose -p "$name" stop
docker compose -p "$name" start
# To rebuild and replace the container, keeping the same project and data volume:
docker compose -p "$name" down
docker compose -p "$name" build
docker compose -p "$name" up -d --no-build
```

Do not run setup again on an edited manifest; start with the saved manifest.
Do not use `docker compose down -v` (that removes the data volume). Back up
the stopped volume and any dedicated mounted state before updating. To supply
provider or connector environment variables, explicitly configure a private
runtime env file on the service; never commit the file or include values in
the image build.

### Equivalent native Linux Podman commands

Choose a distinct private volume and container name (the commands below assume
neither exists). This also works with the Docker CLI if you prefer not to use
Compose.

```sh
engine=podman
image=localhost/soulsteads-agent-messaging:harnesses
volume=soulsteads-messaging-workspace
"$engine" build --target harnesses --tag "$image" .
"$engine" volume create "$volume"
"$engine" run --rm --network none --read-only --tmpfs /tmp -v "$volume:/data" "$image" \
  workspace setup --setup-only --prepare
"$engine" run --rm -it --pull=never --log-driver none --network none --read-only --tmpfs /tmp -v "$volume:/data" "$image" \
  workspace issue-enrollment --directory /data/home/.soulsteads/messaging/workspace/workspace
"$engine" run -d --name soulsteads-messaging-workspace --init --network host \
  --read-only --tmpfs /tmp -v "$volume:/data" "$image" \
  --serve --config /data/home/.soulsteads/messaging/workspace/workspace.json
```

Visit the printed URL, enroll the owner, select and save an installed backend
in the owner guide, then stop and remove the container (not the named volume)
and recreate it with the same final `run` command. Configure the selected
client in the persistent runtime HOME as above. For other host ports, pass
`--port` at first preparation; the saved manifest controls the listener.

### Resume an interrupted first run

Use the **same engine, name, image and named volume** from your first attempt.
If no data volume or container was created, run the fresh quickstart again.
If the volume exists, do not rerun preparation, recreate the volume, delete
owner files or use `down -v`.

First check the original installation. Use the original project/container
name (including any custom `--name`) and image override:

```sh
engine=docker                 # or podman
name=soulsteads-messaging-workspace
image=${MESSAGING_IMAGE:-localhost/soulsteads-agent-messaging:harnesses}
export MESSAGING_IMAGE="$image"
volume=${name}_data           # for Compose; for Podman set volume=$name
"$engine" volume inspect "$volume" >/dev/null
```

If the volume is missing, check the name and engine before doing anything
else. If the service is already running and you still have a valid enrollment
code or an enrolled owner, open the original URL; no restart or reissue is
needed. For a lost or expired code, stop the same service first:
`docker compose -p "$name" stop` or `podman stop "$name"` (only if its
container exists).

With the original service stopped or absent, verify the saved manifest and
print just its original loopback URL (including the configured port). This
checks the existing volume without displaying the manifest's contents:

```sh
manifest=/data/home/.soulsteads/messaging/workspace/workspace.json
"$engine" run --rm --pull=never --network none --read-only --tmpfs /tmp \
  -v "$volume:/data" "$image" --check-startup --config "$manifest"
"$engine" run --rm --pull=never --network none --read-only --tmpfs /tmp \
  -v "$volume:/data" --entrypoint node "$image" -e \
  'const u=JSON.parse(require("node:fs").readFileSync(process.argv[1],"utf8")).privateWorkspace.origin;
   if(!/^http:\/\/127\.0\.0\.1:[0-9]+$/.test(u))process.exit(1); console.log(u+"/");' "$manifest"
```

If the manifest is missing, incomplete or fails validation, preserve the volume
and investigate the previous error; do not assume it is safe to prepare over it.
A new independent setup needs a different unused name and port.

- **Already enrolled:** do not issue a new code; use the existing owner login.
- **Not yet enrolled:** if your existing one-time code is still valid, use it.
  If it is lost or expired, issue a new code while the service is stopped.
  It expires in 30 minutes and the CLI refuses to replace an enrolled owner.
  Run this command only in your private interactive terminal, with engine
  logging disabled for the transient container:

  ```sh
  "$engine" run --rm -it --pull=never --log-driver none --network none --read-only --tmpfs /tmp \
    -v "$volume:/data" "$image" workspace issue-enrollment \
    --directory /data/home/.soulsteads/messaging/workspace/workspace
  ```

Start the **same** installation. For a stopped Compose container, use
`docker compose -p "$name" start`. If the service was never created (or was
removed without deleting the volume), use:

```sh
docker compose -p "$name" up -d --no-build
```

With Podman, use `podman start "$name"` if the stopped container exists;
if it was never created, run the following with the same volume:

```sh
podman run -d --pull=never --name "$name" --init --network host \
  --read-only --tmpfs /tmp -v "$volume:/data" "$image" --serve --config "$manifest"
```

Open the saved URL printed above, enroll or sign in as appropriate and finish
the guide. This recovery changes neither the port nor the original owner
credentials, connections or backend choices. Reissuing an unconsumed
enrollment code invalidates the previous code.

## Build the minimal image for connector-only use

Skip this build if you already chose the Workspace recipe above.

```sh
engine=docker                   # or: engine=podman
image=localhost/soulsteads-agent-messaging:local
"$engine" build --tag "$image" .
"$engine" volume create soulsteads-agent-messaging-data
```

The image runs as UID/GID `10001`, without root. A fresh engine-managed volume
at `/data` inherits the image's private directory and avoids bind-mount UID and
SELinux problems. If using a bind mount instead, provision a dedicated directory
writable by the mapped container user, mode `0700`, with suitable SELinux labeling
(e.g. a private `:Z` label on Podman); do not make it world-writable. Don't mount
a host home or the container-engine socket.

## Optional OpenCode, Pi, and Codex image

Build the separate `harnesses` target for a Linux amd64 or arm64 image with
the pinned native CLIs and their matching adapter executables:

```sh
image=localhost/soulsteads-agent-messaging:harnesses
"$engine" build --target harnesses --tag "$image" .
sh scripts/smoke-harness-container.sh "$engine" "$image"
```

This image includes OpenCode 1.19.6, Pi 1.10.0, Codex 0.157.1, and the
`opencode-acp-rust`, `pi-acp-rust`, and `codex-acp-rust` adapters built from
the same source revision. Use that adapter executable as the
configured ACP command; do not configure the native CLI as an ACP server
unless it supports that mode. For example:

```json
{
  "sessionStorePath": "/data/chat-sessions.json",
  "acp": { "agentHome": "/data/workspace", "command": "pi-acp-rust", "args": [] }
}
```

The image sets `HOME=/data/home` and the XDG config, data, state, and cache paths
under it. The default UID owns these paths. When overriding the numeric UID,
provision a dedicated private mount writable by the mapped UID with those
directories and `/data/workspace` and `/data/sessions` pre-created. Do not
use `/` as HOME, make the directory world-writable, or mount a host home.
Keep authentication external to the build: log in under the runtime HOME
or mount only the specific private harness state required. The offline smoke checks native startup and a Pi
tool round trip against a disposable local fixture, not real provider login or
model quality.

### Migrating an environment-backed Pi custom provider to v1

In Pi's runtime `models.json` (under `$PI_CODING_AGENT_DIR` if set,
otherwise `$HOME/.pi/agent`), replace `"apiKey": "PROVIDER_API_KEY"`
with `"apiKey": "$PROVIDER_API_KEY"` or
`"apiKey": "${PROVIDER_API_KEY}"` **only if the old entry was meant to
read an environment variable**. Pi v1 sends the bare name literally.
Keep intentional literal or local dummy keys unchanged. Existing OAuth and
stored logins do not need this migration.

Supply the variable at runtime from a private environment file, not in the
image or source checkout. Messaging forwards provider variables to an ACP
backend only when configured for that backend. For Pi, add this to its
entry in the bridge configuration:

```json
{
  "acp": {
    "defaultBackend": "pi",
    "backends": {
      "pi": {
        "command": "pi-acp-rust",
        "args": [],
        "env": { "PROVIDER_API_KEY": "{env:PROVIDER_API_KEY}" }
      }
    }
  }
}
```

The two references are intentionally different: Messaging resolves
`{env:PROVIDER_API_KEY}` when building the Pi process environment, while
Pi resolves `$PROVIDER_API_KEY` from that environment at request time.
A stored Pi credential or an explicit runtime flag can take precedence;
see [Pi v1.10.0 model configuration](https://github.com/earendil-works/pi/blob/v1.10.0/packages/coding-agent/docs/models.md#configure-a-compatible-endpoint).

## Optional image with released Soulsteads Agent Harness

The separate `harnesses-with-soulsteads` target adds the official Harness
v0.3.0 release to the existing Pi, OpenCode and Codex image. The build verifies
the exact selected native archive SHA-256 and preserves the license and third-party
notices. The small runtime and the original harnesses target are unchanged.
The release includes both amd64 and arm64 archives. Container CI exercises
both native Linux architectures using Docker and Podman, checking the published
architecture-matched archive, real packaged backend reply and retained
Workspace on container recreation. Docker Desktop/macOS qualification is
separate and is not claimed.

To use this variant with the same Compose service, build it explicitly, then
keep its image environment override for subsequent Compose commands:

```sh
name=soulsteads-messaging-workspace  # choose an unused project for fresh setup
export MESSAGING_IMAGE=localhost/soulsteads-agent-messaging:harnesses-with-soulsteads
docker build --target harnesses-with-soulsteads --tag "$MESSAGING_IMAGE" .
docker compose -p "$name" run --rm --no-deps --entrypoint sh messaging -i
```

Inside the private container shell, create Harness's config and data home
under its own product directory. Keep existing configuration if present.
The example grants only reading files under the dedicated `/data/workspace`
directory. Replace the endpoint and model before saving the file:

```sh
umask 077
mkdir -p "$HOME/.soulsteads/harness/state"
set -C
cat > "$HOME/.soulsteads/harness/agent.toml" <<'TOML'
[agent]
id = "local"
instructions = "Use the tools granted for this workspace."

[provider]
base_url = "http://127.0.0.1:8000/v1"
model = "your-model-id"
# api_key_env = "HARNESS_API_KEY"

[grants]
workspace = "/data/workspace"
tools = ["read_file"]
TOML
exit
```

The example HTTP endpoint is trusted host loopback (this is the native Linux
host-network variant). For a credentialed compatible endpoint, use the
provider's actual HTTPS URL and an explicit named environment reference,
supplied privately to the Compose service and preparation command through a
private runtime environment file. Do not enter a key in the TOML or bake one
into the image. See the
[Harness model setup guide](https://github.com/soulsteads/soulsteads-agent-harness/blob/v0.3.0/docs/START-HERE.md#set-up-your-workspace).

Prepare a **fresh** Workspace using the reviewed native Harness config:

```sh
docker compose -p "$name" run --rm --no-deps messaging workspace setup --prepare --backend soulsteads \
  --harness-config /data/home/.soulsteads/harness/agent.toml \
  --harness-home /data/home/.soulsteads/harness/state
docker run --rm -it --pull=never --log-driver none --network none --read-only --tmpfs /tmp \
  -v "${name}_data:/data" "$MESSAGING_IMAGE" workspace issue-enrollment \
  --directory /data/home/.soulsteads/messaging/workspace/workspace
docker compose -p "$name" up -d --no-build
```

Open the printed loopback URL, enroll, sign in and send a benign message.
Keep the dedicated volume on recreation: both Messaging settings/history
and Harness state are retained. When rebuilding this variant, repeat the
explicit `docker build --target harnesses-with-soulsteads` command, rather
than the ordinary Compose build command, then start with `--no-build`.
Do not rerun preparation over edited settings or an existing owner.

This image does not enable extra tool grants, privileged containers or
weakened sandbox settings. The container acceptance test checks the real native
Harness read-only file tool and a local synthetic model reply; it does not
qualify kernel-confined shell command execution, external model credentials,
or real connector accounts.

## Configure and check the bridge

The default image includes Messaging's default connectors, **not** the native
agent CLIs, standalone adapter executables, or credentials. An ACP backend is launched as a child process:
a host executable is not available just because the host runs it. For chat
replies, use a derived image that installs a supported Linux harness (including
its runtime dependencies) or a compatible ACP server, then set the backend
command to that executable **inside the container**. Authenticate it at
runtime under `/data/home` or mount only its documented dedicated credential
store. Do not copy credentials, another user's profile, or an entire host home
into an image. Follow the manual connector and ACP steps in [Setup](SETUP.md);
the host systemd installer is not needed here.

Create a private `bridge.json` outside the source checkout. Start with this
layout and add one connector, its narrow sender allowlist, and the in-container
backend from the setup guide. Keep the example's paths, or adjust all paths
consistently. The example alone enables no connector.

```json
{
  "sessionStorePath": "/data/chat-sessions.json",
  "acp": { "agentHome": "/data/workspace" }
}
```

For example, a Telegram config uses `"token": "{env:TELEGRAM_BOT_TOKEN}"`.
For connectors that need secrets, create `gateway.env` alongside `bridge.json`
with mode `0600` and the required `NAME=value` lines. Neither file belongs in Git
or the build context. The engine's administrators can inspect runtime environment
variables. Skip `--env-file` only if the selected config needs no secrets.

```sh
# Set BRIDGE_CONFIG and GATEWAY_ENV to the absolute paths to the private files.
"$engine" run --rm -i --network none -v soulsteads-agent-messaging-data:/data \
  --entrypoint sh "$image" -ec 'umask 077; set -C; cat > /data/bridge.json' \
  < "$BRIDGE_CONFIG"
"$engine" run --rm --network none --env-file "$GATEWAY_ENV" \
  -v soulsteads-agent-messaging-data:/data "$image" \
  --config /data/bridge.json --check-config
```

The check starts no connectors. If it succeeds and the harness is ready, start
the gateway. The polling/socket connectors need outbound network access but no
published host ports:

```sh
"$engine" run -d --name soulsteads-agent-messaging --init \
  --env-file "$GATEWAY_ENV" -v soulsteads-agent-messaging-data:/data "$image" \
  --config /data/bridge.json --serve
"$engine" logs soulsteads-agent-messaging
```

Use one bridge per bot/account. Do not reuse a bot still connected to a host
service. Validate the selected chat/harness separately with a dedicated test
conversation. For the authenticated browser Workspace, use the dedicated native-Linux
recipe above. The separate legacy Web connector has no login and is not used
for onboarding. Never publish unauthenticated web chat or forward the direct
Workspace loopback port.

## Move an existing native bridge into a container

**Keep the bot identity; replace its runner.** Use a staging volume while the
native bridge is running. Do not start a second bridge using the same bot
credentials, even as a smoke test. Export secrets from the approved source for
the existing service into the new runtime, not from logs, shell history or an
image layer. Use your secret manager, or use the private, mode-0600
`GATEWAY_ENV` file shown above. Do not `source` an engine env file as a shell
script. The names below are the standard migration bindings:

| Connector | Existing identity and required input | Configuration to preserve |
| --- | --- | --- |
| Telegram | `TELEGRAM_BOT_TOKEN` from the same bot | `telegram.token: "{env:TELEGRAM_BOT_TOKEN}"`, sender/channel restrictions and topic settings |
| Slack Socket Mode | Both `SLACK_BOT_TOKEN` for the installed app in the same workspace and `SLACK_APP_TOKEN` for that same app | Socket Mode, enabled events, scopes and sender/channel restrictions; an app token cannot substitute for the bot token |
| Discord | `DISCORD_BOT_TOKEN` from the same application | Existing bot installation, intents, allowed users and channel scopes |
| Matrix | `MATRIX_ACCESS_TOKEN` for the same account and device | `matrix.accessToken: "{env:MATRIX_ACCESS_TOKEN}"`, homeserver, room allowlist, and the corresponding private Matrix device/crypto store |
| Mattermost | `MATTERMOST_TOKEN` from the same bot account | `mattermost.token: "{env:MATTERMOST_TOKEN}"`, server URL, sender/channel allowlist and any configured delivery-receipt directory |

Use the private environment file to map any differently named secret to the
standard name, and update the corresponding JSON references. Run the
presence-only check for **every enabled provider**, then validate the staged
config using the actual candidate image with networking disabled:

```sh
# Example: these two connectors are enabled in this bridge.
"$engine" run --rm -i --network none --env-file "$GATEWAY_ENV" \
  --entrypoint /bin/sh "$image" -s -- telegram slack \
  < scripts/check-container-cutover.sh
"$engine" run --rm --network none --env-file "$GATEWAY_ENV" \
  -v soulsteads-agent-messaging-data:/data "$image" \
  --config /data/bridge.json --check-config
```

The presence check reports only missing variable names. Neither check proves
token validity, connectivity, permissions or native agent login. Keep backend
login separate and map its dedicated state into the container; do not mount an
entire host home. Use the same absolute backend working directory in the
container if the harness or bridge state records that path. Test path/ownership
and a benign local turn on a disposable copy before cutover.

1. **Prepare rollback.** Record the active service, image/digest, config, service
   user, working directory and state directories without dumping secret values.
   Preserve the native installation and a verified backup of the old state.
2. **Stop the native consumer.** Disable any automatic restart or login job for
   it during the cutover, then confirm that the service and its connector
   process have stopped. Copy the closed bridge session store, connector state
   (including any Matrix device store) and required native harness history to
   the mapped private directories. Copy compatible state as a whole; for
   SQLite, use a clean shutdown and a consistent backup, not a live copy of
   just one database file. Keep credential and session archives private.
3. **Start only the container.** Check that the old service is still stopped
   and that only the intended container is running. In a dedicated test
   conversation, send one unique benign prompt as an allowed sender and verify
   exactly one reply from the existing identity and continuity where required.
   Check both service and container logs for a second consumer or duplicate
   replies; avoid pasting private content or tokens into issue reports.
4. **Roll back if needed.** Stop the container first and confirm it is no longer
   consuming. Preserve its post-cutover state separately so you can reconcile
   turns written after cutover. Restore the original native config, credentials
   and compatible backup, then restart only the native service. Repeat the
   one-prompt/one-reply check. Do not let the two processes share writable state
   or run in parallel.

## Retain state

The volume contains the working directory, sessions, connector state (including
relative Matrix/WhatsApp paths), and any harness login stored under `/data/home`.
Treat the volume and its backups as private. Before updating config or replacing
the image, stop the old container. Back up the volume and any separately mounted
state; check the replacement image with `--check-config`. Keep the previous image
and a compatible backup for rollback. Do not remove the volume to replace the
container.

### Keep native conversation history when moving into a container

Back up the session store **and** the backend's own profile/session data first.
An entry's `cwd` is the original absolute workspace path, not the configured
default. Changing the default or editing the recorded path alone can break
history lookup. Instead, mount the relocated workspace at the **same absolute
path inside the container**. Keep the original backend identity and mounted
native profile as well. Do not mount your entire host home directory.

For example, if the saved path is `/home/operator/project` and the project
has moved to `/srv/migrated/project` on the host, add the same extra mount to
the preflight and serving commands:

```sh
"$engine" run --rm --network none --env-file "$GATEWAY_ENV" \
  -v soulsteads-agent-messaging-data:/data \
  --mount type=bind,source=/srv/migrated/project,target=/home/operator/project \
  "$image" --config /data/bridge.json --check-session-paths
```

Use a disposable copy of the installation for qualification. Run the audit
with the same mounts, runtime UID and environment as production. This
read-only audit does not start connectors or authenticate to providers. It
reports missing, inaccessible and relocated paths separately; diagnostics
identify the zero-based position in the saved `sessions` array without
printing paths, thread IDs or native session IDs. Run `--check-config`
separately. For a manifest, the audit checks each agent's `sessions.json`. Stop the copied
gateway first: Private Workspace entries reuse the owner-only reader and take
the agent-state lock while the audit runs.

A passing audit checks filesystem access, not backend identity, authentication
or the presence of native history. On a copy of the installation, verify that
both a turn in an existing thread and an explicit backend switch load the
original session and can see prior history. A fresh reply alone is not proof:
some adapters can start a new session when an old one is missing. Keep the old
installation offline but intact for rollback; never run both consumers for
the same bot.

To stop and remove just the container (the named volume remains):

```sh
"$engine" stop --time 30 soulsteads-agent-messaging
"$engine" rm soulsteads-agent-messaging
```

Then build the desired source revision and rerun the start command with the same
volume. Reuse a stable image tag or digest and the same deployment settings when
supervising it with your container engine or service manager. First test on a
fresh disposable volume. Run the offline image smoke locally with:

```sh
sh scripts/smoke-container.sh "$engine" "$image"
```
