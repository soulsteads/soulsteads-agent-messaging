// Runs the bundled Pi CLI with only a fresh profile and a loopback model stub.
const assert = require('node:assert/strict');
const { spawn } = require('node:child_process');
const { mkdtemp, mkdir, writeFile, rm } = require('node:fs/promises');
const http = require('node:http');
const { tmpdir } = require('node:os');
const path = require('node:path');
const readline = require('node:readline');
const { once } = require('node:events');

const provider = 'container-smoke';
const model = 'fixture-model';
const variable = 'PI_CUSTOM_PROVIDER_SMOKE_KEY';
const dummy = 'local-fixture-only';
const marker = 'PI_LOCAL_READ_MARKER';
const reply = 'PI_LOOPBACK_COMPLETE';

function finish(res, delta, stop) {
  const base = { id: 'fixture', object: 'chat.completion.chunk', created: 1, model };
  const chunk = (delta, finish_reason) => 'data: ' +
    JSON.stringify({ ...base, choices: [{ index: 0, delta, finish_reason }] }) + '\n\n';
  res.writeHead(200, { 'Content-Type': 'text/event-stream' });
  res.end(chunk({ role: 'assistant', ...delta }, null) + chunk({}, stop) + 'data: [DONE]\n\n');
}

async function runPi(cwd, profile, apiKey, baseUrl) {
  await mkdir(profile);
  await writeFile(path.join(profile, 'models.json'), JSON.stringify({
    providers: { [provider]: { baseUrl, api: 'openai-completions', apiKey, models: [{ id: model }] } }
  }));
  const child = spawn('pi', [
    '--mode', 'rpc', '--no-session', '--no-mcp', '--provider', provider, '--model', model, '--tools', 'read'
  ], {
    cwd,
    env: {
      PATH: process.env.PATH,
      HOME: profile,
      PI_CODING_AGENT_DIR: profile,
      PI_OFFLINE: '1',
      [variable]: dummy
    },
    stdio: ['pipe', 'pipe', 'ignore']
  });
  const lines = readline.createInterface({ input: child.stdout });
  const result = new Promise((resolve, reject) => {
    let promptAccepted = false;
    let completion;
    child.once('error', () => reject(new Error('Could not start bundled Pi')));
    child.once('exit', () => reject(new Error('Pi exited before the fixture turn settled')));
    lines.on('line', (line) => {
      let row;
      try {
        row = JSON.parse(line);
      } catch {
        return reject(new Error('Pi did not emit valid RPC JSON'));
      }
      if (row.type === 'response' && row.id === 'smoke') {
        if (!row.success) return reject(new Error('Pi rejected the fixture prompt'));
        promptAccepted = true;
      }
      if (row.type === 'agent_end') completion = row.messages?.findLast(message => message.role === 'assistant');
      if (promptAccepted && completion) resolve(completion);
    });
    child.stdin.once('error', () => reject(new Error('Pi RPC input closed')));
  });
  const timeout = setTimeout(() => child.kill('SIGKILL'), 35000);
  try {
    child.stdin.write(JSON.stringify({ id: 'smoke', type: 'prompt', message: 'Read fixture.txt.' }) + '\n');
    return await result;
  } finally {
    clearTimeout(timeout);
    const exited = child.exitCode === null && child.signalCode === null ? once(child, 'exit').catch(() => {}) : null;
    lines.close();
    child.stdin.end();
    if (exited) {
      child.kill('SIGKILL');
      await exited;
    }
  }
}

async function main() {
  process.umask(0o077);
  const root = await mkdtemp(path.join(tmpdir(), 'pi-provider-smoke-'));
  const cwd = path.join(root, 'workspace');
  await mkdir(cwd);
  await writeFile(path.join(cwd, 'fixture.txt'), marker + '\n');
  let mode = 'literal';
  const counts = { rejected: 0, tools: 0, replies: 0 };
  let invalidRequest = false;
  const server = http.createServer(async (req, res) => {
    try {
      assert(req.method === 'POST' && req.url === '/v1/chat/completions');
      if (mode === 'literal') {
        assert(req.headers.authorization === 'Bearer ' + variable);
        counts.rejected++;
        res.writeHead(401, { 'Content-Type': 'application/json' });
        return res.end(JSON.stringify({ error: { message: 'local fixture rejected auth', type: 'authentication_error' } }));
      }
      assert(req.headers.authorization === 'Bearer ' + dummy);
      let input = '';
      for await (const chunk of req) input += chunk.toString();
      const request = JSON.parse(input);
      assert(request.model === model);
      const output = request.messages.find(message => message.role === 'tool');
      if (!output) {
        assert(request.tools.some(tool => tool.function?.name === 'read'));
        counts.tools++;
        return finish(res, { tool_calls: [{
          index: 0, id: 'call_fixture', type: 'function',
          function: { name: 'read', arguments: JSON.stringify({ path: 'fixture.txt' }) }
        }] }, 'tool_calls');
      }
      assert(output.tool_call_id === 'call_fixture' && JSON.stringify(output.content).includes(marker));
      counts.replies++;
      return finish(res, { content: reply }, 'stop');
    } catch {
      // Do not echo request data, headers or fixture credentials.
      invalidRequest = true;
      res.writeHead(400).end();
    }
  });
  try {
    server.listen(0, '127.0.0.1');
    await once(server, 'listening');
    const baseUrl = 'http://127.0.0.1:' + server.address().port + '/v1';
    const rejected = await runPi(cwd, path.join(root, 'literal'), variable, baseUrl);
    assert.equal(rejected.stopReason, 'error', 'Pi did not surface the fixture authentication failure');
    assert.deepEqual(counts, { rejected: 1, tools: 0, replies: 0 });
    assert(!invalidRequest, 'Unexpected negative-control provider request');

    mode = 'environment';
    const completed = await runPi(cwd, path.join(root, 'environment'), '$' + variable, baseUrl);
    assert.equal(completed.stopReason, 'stop', 'The authenticated Pi fixture turn did not complete');
    assert(completed.content.some(block => block.type === 'text' && block.text.includes(reply)));
    assert(!invalidRequest, 'Unexpected authenticated provider request');
    assert.deepEqual(counts, { rejected: 1, tools: 1, replies: 1 });
    console.log('Pi custom provider: literal rejected, environment resolved, read tool and final reply verified');
  } finally {
    server.closeAllConnections();
    server.close();
    await rm(root, { recursive: true, force: true });
  }
}

main().catch(error => {
  console.error(error.message);
  process.exitCode = 1;
});
