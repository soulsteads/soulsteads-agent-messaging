#!/bin/sh
# Native startup, isolated from credentials and from external network.
set -eu
engine=${1:-docker}
image=${2:-localhost/soulsteads-agent-messaging:harnesses}

check() {
  uid=$1
  shift
  "$engine" run --rm -i --network none --user "$uid:$uid" "$@" \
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
}

check 10001
# The mount models a private runtime volume owned by an arbitrary numeric UID.
check 11001 --tmpfs /data:rw,uid=11001,gid=11001,mode=0700
