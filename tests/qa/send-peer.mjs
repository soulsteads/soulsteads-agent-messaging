import assert from 'node:assert/strict';
import {createHash, randomUUID} from 'node:crypto';
import {appendFileSync} from 'node:fs';
import {createInterface} from 'node:readline';
import {join} from 'node:path';

const [directory] = process.argv.slice(2);
const sessionId = randomUUID();
const send = message => process.stdout.write(JSON.stringify({jsonrpc: '2.0', ...message}) + '\n');
const digest = value => createHash('sha256').update(value).digest('hex');
for await (const line of createInterface({input: process.stdin})) {
  const {id, method, params} = JSON.parse(line);
  if (method === 'initialize') {
    send({id, result: {protocolVersion: 1, agentCapabilities: {promptCapabilities: {image: true}},
      agentInfo: {name: 'qa-send-peer'}}});
  } else if (method === 'session/new') {
    send({id, result: {sessionId}});
  } else if (method === 'session/prompt') {
    assert.equal(params.sessionId, sessionId);
    const [text, ...images] = params.prompt;
    assert.equal(text.type, 'text');
    const receipt = {sessionId, textDigest: digest(text.text), images: images.map(image => {
      assert.equal(image.type, 'image');
      return {mimeType: image.mimeType, digest: digest(Buffer.from(image.data, 'base64'))};
    })};
    appendFileSync(join(directory, 'send-peer.jsonl'), JSON.stringify(receipt) + '\n', {mode: 0o600});
    send({method: 'session/update', params: {sessionId, update: {sessionUpdate: 'agent_message_chunk',
      content: {type: 'text', text: 'Received the synthetic Workspace message.'}}}});
    send({id, result: {stopReason: 'end_turn'}});
  } else if (id !== undefined) {
    send({id, error: {code: -32601, message: 'Unsupported synthetic ACP method'}});
  }
}
