import assert from 'node:assert/strict';
import {appendFileSync, writeFileSync} from 'node:fs';
import {createInterface} from 'node:readline';
import {join} from 'node:path';

const [directory] = process.argv.slice(2);
const send = message => process.stdout.write(JSON.stringify({jsonrpc: '2.0', ...message}) + '\n');
const sessionId = 'qa-invoice-review';
const permissionId = 900;
const audit = event => appendFileSync(join(directory, 'peer.jsonl'), JSON.stringify(event) + '\n', {mode: 0o600});
const update = update => send({method: 'session/update', params: {sessionId, update}});
let promptId;

for await (const line of createInterface({input: process.stdin})) {
  const {id, method, params, result} = JSON.parse(line);
  if (method === 'initialize') {
    send({id, result: {protocolVersion: 1, agentCapabilities: {}, agentInfo: {name: 'qa-approval-peer'}}});
  } else if (method === 'session/new') {
    audit({session: 'opened'});
    send({id, result: {sessionId}});
  } else if (method === 'session/prompt') {
    assert.equal(promptId, undefined);
    assert.equal(params.sessionId, sessionId);
    promptId = id;
    audit({prompt: 'received'});
    const toolCall = {toolCallId: 'qa-invoice-marker', kind: 'execute', title: 'Write disposable invoice marker'};
    update({sessionUpdate: 'tool_call', ...toolCall, status: 'in_progress'});
    send({id: permissionId, method: 'session/request_permission', params: {sessionId,
      toolCall: {...toolCall, rawInput: {command: 'write a disposable fixture marker'}},
      options: [{optionId: 'allow-once', kind: 'allow_once'}, {optionId: 'deny-once', kind: 'reject_once'}]}});
  } else if (!method && id === permissionId) {
    assert(promptId !== undefined);
    const option = result?.outcome?.outcome === 'selected' ? result.outcome.optionId : 'cancelled';
    assert(['allow-once', 'deny-once', 'cancelled'].includes(option));
    audit({decision: option});
    if (option === 'allow-once') writeFileSync(join(directory, 'effect-marker'), 'written\n', {mode: 0o600, flag: 'wx'});
    update({sessionUpdate: 'tool_call_update', toolCallId: 'qa-invoice-marker',
      status: option === 'allow-once' ? 'completed' : 'failed'});
    update({sessionUpdate: 'agent_message_chunk', content: {type: 'text', text:
      option === 'deny-once' ? 'Denied. No marker was written.' : 'The fixture did not receive the requested denial.'}});
    send({id: promptId, result: {stopReason: 'end_turn'}});
  } else if (id !== undefined) {
    send({id, error: {code: -32601, message: 'Unsupported synthetic ACP method'}});
  }
}
