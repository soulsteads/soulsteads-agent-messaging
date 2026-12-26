#!/bin/sh
# Fresh private Workspace only; never reinitialize an existing named volume.
set -eu

usage() {
  cat <<'HELP'
Usage: sh scripts/container-workspace-quickstart.sh [docker|podman] [--name NAME] [--port PORT] [--skip-build]

Start a fresh private Workspace on a trusted native Linux host. Defaults:
  engine: docker (Compose v2), name: soulsteads-messaging-workspace, port: 8787
  image: localhost/soulsteads-agent-messaging:harnesses (MESSAGING_IMAGE overrides)
A private interactive terminal is required. Existing data is never reset.
--skip-build uses an already-built local bundled image instead.
HELP
}
fail() { printf '%s\n' "$*" >&2; exit 1; }
engine=docker
case "${1:-}" in
  docker|podman) engine=$1; shift ;;
esac
name=soulsteads-messaging-workspace
port=8787
build=yes
while [ "$#" -gt 0 ]; do
  case "$1" in
    --name) [ "$#" -ge 2 ] || fail 'Missing --name'; name=$2; shift 2 ;;
    --port) [ "$#" -ge 2 ] || fail 'Missing --port'; port=$2; shift 2 ;;
    --skip-build) build=no; shift ;;
    -h|--help) usage; exit 0 ;;
    *) usage >&2; fail 'Unknown argument. Use --help.' ;;
  esac
done
case "$name" in
  ''|[-_]*|*[!a-z0-9_-]*) fail 'Name must start with a lowercase letter or digit and use only lowercase letters, digits, hyphens or underscores.' ;;
esac
[ "${#name}" -le 48 ] || fail 'Name must be 48 characters or fewer.'
case "$port" in
  ''|0*|*[!0-9]*) fail 'Port must be a number between 1024 and 65535.' ;;
esac
[ "${#port}" -le 5 ] && [ "$port" -ge 1024 ] && [ "$port" -le 65535 ] || fail 'Port must be between 1024 and 65535.'
[ "$(uname -s)" = Linux ] || fail 'This private host-network quickstart is for native Linux only; Docker Desktop is not qualified.'
[ -t 0 ] && [ -t 1 ] || fail 'Run this first setup in a private interactive terminal (not a pipe or log).'
command -v "$engine" >/dev/null || fail "Install $engine first."
command -v curl >/dev/null || fail 'Install curl for the local readiness check.'
command -v ss >/dev/null || fail 'Install iproute2 (ss) to check that the local port is free.'
repo=$(CDPATH= cd -- "$(dirname -- "$0")/.." && pwd)
cd "$repo"
image=${MESSAGING_IMAGE:-localhost/soulsteads-agent-messaging:harnesses}
export MESSAGING_IMAGE="$image"
volume=$name
manifest=/data/home/.soulsteads/messaging/workspace/workspace.json
origin=http://127.0.0.1:$port

# A remote or Desktop engine is not the browser host's network namespace.
if [ "$engine" = docker ]; then
  case "${DOCKER_HOST:-unix://}" in unix://*) ;; *) fail 'Use a local native Linux Docker engine.' ;; esac
  endpoint=$(docker context inspect "$(docker context show)" --format '{{.Endpoints.docker.Host}}') || fail 'Cannot inspect Docker context.'
  case "$endpoint" in unix://*) ;; *) fail 'Use a local native Linux Docker context.' ;; esac
  operating_system=$(docker info --format '{{.OperatingSystem}}') || fail 'Cannot reach Docker engine.'
  case "$operating_system" in *'Docker Desktop'*) fail 'Docker Desktop host networking is not qualified.' ;; esac
  docker compose version >/dev/null || fail 'Docker Compose v2 is required.'
  volume=${name}_data
else
  [ -z "${CONTAINER_HOST:-}${CONTAINER_CONNECTION:-}" ] || fail 'Use a local native Linux Podman engine.'
  podman --remote=false info >/dev/null || fail 'Cannot reach local Podman engine.'
fi

run_engine() {
  if [ "$engine" = podman ]; then podman --remote=false "$@"; else docker "$@"; fi
}
compose() { docker compose -p "$name" -f "$repo/compose.yaml" "$@"; }
# Listing must succeed: inability to inspect state must not be taken as absence.
fresh() {
  volumes=$(run_engine volume ls --format '{{.Name}}') || fail 'Cannot inspect existing volumes.'
  if printf '%s\n' "$volumes" | grep -Fxq "$volume"; then
    fail "Data volume $volume already exists. Preserve it; use the existing service or the docs/containers.md#resume-an-interrupted-first-run, not first setup again."
  fi
  if [ "$engine" = docker ]; then
    containers=$(compose ps -a -q) || fail 'Cannot inspect existing Compose project.'
  else
    names=$(run_engine ps -a --format '{{.Names}}') || fail 'Cannot inspect existing containers.'
    containers=$(printf '%s\n' "$names" | grep -Fx "$name" || true)
  fi
  [ -z "$containers" ] || fail "Container project $name already exists. Preserve it and use its existing start command."
}
port_free() {
  listeners=$(ss -H -ltn "sport = :$port") || fail 'Cannot inspect local listening ports.'
  [ -z "$listeners" ] || fail "Port $port already has a listener. Choose another --port; nothing has been started."
}
fresh
port_free
if [ "$build" = yes ]; then
  printf 'Building the bundled Messaging image (%s)…\n' "$engine"
  if [ "$engine" = docker ]; then compose build; else run_engine build --target harnesses --tag "$image" .; fi
else
  run_engine image inspect "$image" >/dev/null || fail 'Local bundled image is missing; omit --skip-build.'
fi
# Check again after a potentially long build. No existing project is restarted.
fresh
port_free
# Once a private volume exists, never delete it automatically on failure.
trap 'status=$?; if [ "$status" -ne 0 ]; then printf "First setup did not finish. If %s was created, keep it and follow the docs/containers.md#resume-an-interrupted-first-run.\\n" "$volume" >&2; fi' EXIT
if [ "$engine" = docker ]; then
  compose run --rm --no-deps -T messaging workspace setup --setup-only --prepare --port "$port"
else
  run_engine volume create "$volume" >/dev/null
  run_engine run --rm --pull=never --network none --read-only --tmpfs /tmp -v "$volume:/data" "$image" \
    workspace setup --setup-only --prepare --port "$port"
fi
printf '\nOne-time owner enrollment (private terminal only):\n'
# Do not capture or pass the code in shell state, command arguments or environment.
# Disable the transient enrollment container's engine log collection.
run_engine run --rm -it --pull=never --log-driver none --network none --read-only --tmpfs /tmp -v "$volume:/data" "$image" \
  workspace issue-enrollment --directory /data/home/.soulsteads/messaging/workspace/workspace

port_free
printf '\nStarting private setup Workspace…\n'
if [ "$engine" = docker ]; then
  compose up -d --no-build
  container=$(compose ps -q messaging)
else
  container=$(run_engine run -d --pull=never --name "$name" --init --network host --read-only --tmpfs /tmp -v "$volume:/data" "$image" \
    --serve --config "$manifest")
fi
[ -n "$container" ] || fail "Workspace did not start. Preserve $volume and see the docs/containers.md#resume-an-interrupted-first-run."
# Only local requests. Validate the launched container is still running, not just
# that a process on the host's port answered. No redirects or credentials.
attempt=0
while [ "$attempt" -lt 20 ]; do
  running=$(run_engine inspect --format '{{.State.Running}}' "$container") || break
  [ "$running" = true ] || break
  status=$(curl --noproxy '*' --connect-timeout 1 --max-time 1 --silent --output /dev/null --write-out '%{http_code}' "$origin/login" || true)
  if [ "$status" = 200 ]; then
    printf '\nOpen %s/ in your browser. Enroll the owner with the code above, then choose and save an installed backend.\n' "$origin"
    if [ "$engine" = docker ]; then
      printf 'After the guide asks you to restart: docker compose -p %s stop && docker compose -p %s start\n' "$name" "$name"
    else
      printf 'After the guide asks you to restart: podman stop %s && podman start %s\n' "$name" "$name"
    fi
    printf 'Keep the named volume %s. Setup opens no backend or chat connector; verify your first reply after restart.\n' "$volume"
    exit 0
  fi
  attempt=$((attempt+1))
  sleep 1
done
fail "Workspace did not become ready at $origin/. Preserve $volume; inspect the existing service or follow the docs/containers.md#resume-an-interrupted-first-run. Do not run first setup again."
