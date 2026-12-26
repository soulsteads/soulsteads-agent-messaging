#!/bin/sh
# Native startup and Pi provider round trip, isolated from external network.
set -eu
engine=${1:-docker}
image=${2:-localhost/soulsteads-agent-messaging:harnesses}
script_dir=$(CDPATH= cd -P -- "$(dirname -- "$0")" && pwd)

# Keep the container root filesystem read-only. Provision only a fresh,
# disposable data volume without engine-specific tmpfs UID/GID options.
volume_10001=
volume_11001=
cleanup() {
  [ -z "$volume_10001" ] || "$engine" volume rm "$volume_10001" >/dev/null
  [ -z "$volume_11001" ] || "$engine" volume rm "$volume_11001" >/dev/null
}
trap cleanup EXIT
trap 'exit 1' INT TERM

# Also verify the shipped image's ownership, not only the provisioned volumes.
"$engine" run --rm --network none --read-only --entrypoint sh "$image" -ec '
  test "$(id -u)" = 10001
  for directory in "$HOME" "$HOME/.local" "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_STATE_HOME" "$XDG_CACHE_HOME"; do
    test "$(stat -c "%u:%a" "$directory")" = 10001:700
  done
'

prepare() {
  uid=$1
  volume=$2
  "$engine" run --rm --network none --read-only --user 0:0 \
    --mount "type=volume,source=$volume,target=/data" --entrypoint sh "$image" -ec '
      uid=$1
      install -d -m 0700 -o "$uid" -g "$uid" /data /data/home /data/home/.local \
        "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_STATE_HOME" "$XDG_CACHE_HOME" /data/workspace
    ' sh "$uid"
}

check() {
  uid=$1
  volume=$2
  "$engine" run --rm -i --network none --read-only --user "$uid:$uid" \
    --mount "type=volume,source=$volume,target=/data" --tmpfs /tmp \
    --entrypoint sh "$image" -ec '
      test "$(id -u)" -eq "$1"
      umask 077
      test "$HOME" = /data/home
      mkdir -p "$HOME" "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_STATE_HOME" "$XDG_CACHE_HOME" /data/workspace
      for directory in "$HOME" "$HOME/.local" "$XDG_CONFIG_HOME" "$XDG_DATA_HOME" "$XDG_STATE_HOME" "$XDG_CACHE_HOME"; do
        test -w "$directory"
        test "$(stat -c "%u:%a" "$directory")" = "$1:700"
      done
      test "$(opencode --version)" = 1.19.6
      test "$(pi --version)" = 1.10.0
      test "$(codex --version)" = "codex-cli 0.157.1"
      exec node -
    ' sh "$uid" <<'JS'
const { spawn } = require('node:child_process');
const readline = require('node:readline');
const assert = require('node:assert/strict');

async function check(command) {
  const child = spawn(command, [], { cwd: '/data/workspace', stdio: ['pipe', 'pipe', 'inherit'] });
  const lines = readline.createInterface({ input: child.stdout });
  const deadline = setTimeout(() => {
    child.kill('SIGKILL');
    console.error(command + ' timed out during offline startup');
    process.exit(1);
  }, 60000);
  const rows = lines[Symbol.asyncIterator]();
  async function rpc(id, method, params) {
    child.stdin.write(JSON.stringify({ jsonrpc: '2.0', id, method, params }) + '\n');
    while (true) {
      const { value, done } = await rows.next();
      assert(!done, command + ' exited before ' + method);
      const row = JSON.parse(value);
      if (row.id === id) {
        assert(!row.error, JSON.stringify(row.error));
        return row.result;
      }
      if (row.id != null && row.method) {
        child.stdin.write(JSON.stringify({jsonrpc:'2.0',id:row.id,error:{code:-32601,message:'Unexpected smoke request'}})+'\n');
      }
    }
  }
  try {
    const initialized = await rpc(1, 'initialize', { protocolVersion: 1, clientCapabilities: {} });
    assert.equal(initialized.protocolVersion, 1);
    // Pi initializes its native RPC process when a session is created.
    if (command === 'pi-acp-rust') {
      const session = await rpc(2, 'session/new', { cwd: '/data/workspace', mcpServers: [] });
      assert.equal(typeof session.sessionId, 'string');
      assert(session.sessionId.length > 0);
    }
    console.log(command + ' passed native offline startup');
  } finally {
    clearTimeout(deadline);
    lines.close();
    child.stdin.end();
    child.kill();
  }
}

(async () => {
  for (const adapter of ['opencode-acp-rust', 'pi-acp-rust', 'codex-acp-rust']) await check(adapter);
})().catch(error => { console.error(error); process.exitCode = 1; });
JS
  "$engine" run --rm -i --network none --read-only --user "$uid:$uid" \
    --mount "type=volume,source=$volume,target=/data" --tmpfs /tmp \
    --entrypoint node "$image" --input-type=commonjs - \
    < "$script_dir/smoke-pi-provider.cjs"
}

suffix=$(od -An -N 8 -tx1 /dev/urandom | tr -d " \n")
# Explicit names survive --rm in both Docker and Podman.
volume_10001=$("$engine" volume create "messaging-harness-10001-$suffix")
prepare 10001 "$volume_10001"
check 10001 "$volume_10001"

volume_11001=$("$engine" volume create "messaging-harness-11001-$suffix")
prepare 11001 "$volume_11001"
check 11001 "$volume_11001"
