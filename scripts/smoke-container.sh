#!/bin/sh
# Exercise the installed CLI and its state in disposable, network-disabled containers.
set -eu
engine=${1:-docker}
image=${2:-localhost/soulsteads-agent-messaging:smoke}
# Use an explicit name: Podman removes anonymous volumes with --rm.
suffix=$(od -An -N 8 -tx1 /dev/urandom | tr -d " \n")
volume=$("$engine" volume create "soulsteads-smoke-$suffix")
trap '"$engine" volume rm "$volume" >/dev/null' EXIT
run() {
  "$engine" run --rm --network none --mount "type=volume,source=$volume,target=/data" "$@"
}
run --entrypoint sh "$image" -ec 'test "$(id -u)" -eq 10001 && test -w /data'
run "$image" --version
run --entrypoint sh -i "$image" -c 'umask 077; cat > /data/bridge.json' <<'JSON'
{"sessionStorePath":"/data/chat-sessions.json","acp":{"agentHome":"/data/workspace"}}
JSON
run "$image" --config /data/bridge.json --check-config | grep -F 'no connectors started'

# Exercise migration preflight as the image UID. Keep the default workspace
# healthy while the saved cwd is inaccessible, then restore access in place.
run --entrypoint sh -i "$image" -ec '
    umask 077
    mkdir -p /data/workspace/migrated
    chmod 000 /data/workspace/migrated
    cat > /data/chat-sessions.json
' <<'JSON'
{"version":2,"sessions":[{"connector":"matrix","threadId":"private-thread","sessionId":"private-session","cwd":"/data/workspace/migrated","backendId":"fixture","backend":"opencode","updatedAt":"2026-01-01T00:00:00Z"}],"selectedBackends":[]}
JSON
before=$(run --entrypoint sh "$image" -ec 'sha256sum /data/chat-sessions.json')
run "$image" --config /data/bridge.json --check-config | grep -F 'no connectors started'
if diagnostic=$(run "$image" --config /data/bridge.json --check-session-paths 2>&1); then
    echo 'Saved directory audit accepted an inaccessible directory' >&2
    exit 1
fi
printf '%s\n' "$diagnostic" | grep -F 'sessions[0].cwd: directory cannot be accessed'
case "$diagnostic" in
    *private-session*|*private-thread*|*/data/workspace/migrated*) exit 1 ;;
esac
run --entrypoint sh "$image" -ec 'chmod 700 /data/workspace/migrated'
run "$image" --config /data/bridge.json --check-session-paths | grep -F '1 saved session(s) checked; 0'
after=$(run --entrypoint sh "$image" -ec 'sha256sum /data/chat-sessions.json')
test "$before" = "$after"
