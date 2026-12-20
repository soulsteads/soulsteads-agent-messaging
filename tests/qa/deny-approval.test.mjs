import assert from 'node:assert/strict';
import test from 'node:test';
import {decisionGate} from './deny-approval.mjs';

const path = '/api/conversations/fixture/turns/turn/approvals/request';
const request = (body = '{"decision":"deny"}', method = 'POST') =>
  ({method: () => method, postData: () => body});

test('the browser gate permits one exact denial of its armed synthetic request', () => {
  const gate = decisionGate();
  gate.arm(path);
  assert.equal(gate.permit(request(undefined, 'GET'), path), false);
  assert.equal(gate.permit(request(), path), true);
  assert.equal(gate.permit(request(), path), false);
  assert.deepEqual(gate.attemptedWrites.map(write => write.permitted), [true, false]);
});

test('unexpected approval, scope, method or arguments fail closed', () => {
  const invalid = [
    [request('{"decision":"approve"}'), path],
    [request('{"decision":"deny","decision":"approve"}'), path],
    [request('{"decision":"deny","extra":true}'), path],
    [request(), path.replace('/turn/', '/other/')],
    [request(undefined, 'PATCH'), path],
  ];
  for (const [attempt, attemptedPath] of invalid) {
    const gate = decisionGate();
    gate.arm(path);
    assert.equal(gate.permit(attempt, attemptedPath), false);
    assert.equal(gate.permit(request(), path), false);
  }
  assert.equal(decisionGate().permit(request(), path), false);
});
