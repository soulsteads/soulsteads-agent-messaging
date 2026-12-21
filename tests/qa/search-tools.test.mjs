import assert from 'node:assert/strict';
import test from 'node:test';
import {searchTools} from './search-tools.mjs';

const view = {
  reportFields: null,
  visible: {controls: [
    {action: 'fill', id: 98, label: 'Find chats', role: 'searchbox', scope: 'private-scope', options: [
      {id: 3, label: 'winter'}, {id: 9, label: 'invoice winter exception', value: 'private-value'},
      {id: 11, label: 'Unavailable', disabled: true},
    ]},
    {action: 'click', id: 99, label: 'Earlier chats', role: 'disclosure', expanded: false},
  ]},
};
const call = (name, args = '{}') => [{id: 'call_current', type: 'function', function: {name, arguments: args}}];

test('registered tools preserve visible order and map a model choice without private scope or values', () => {
  const tools = searchTools(view);
  const [search, earlier, blocked] = tools.definitions.map(entry => entry.function);
  assert.deepEqual([search.name, earlier.name, blocked.name], ['fill_find_chats_98', 'click_earlier_chats_99', 'report_blocked']);
  assert.deepEqual(search.parameters.properties.text.enum, ['winter', 'invoice winter exception']);
  assert.doesNotMatch(JSON.stringify(tools.definitions), /private-scope|private-value/);
  const result = tools.decision(call(search.name, '{"text":"invoice winter exception"}'));
  assert.deepEqual(JSON.parse(result.raw), {action: 'fill', control: 98, option: 9});
  assert.deepEqual(result.acceptedCall, call(search.name, '{"text":"invoice winter exception"}')[0]);
  assert.deepEqual(JSON.parse(tools.decision(call(earlier.name)).raw), {action: 'click', control: 99});
  assert.deepEqual(JSON.parse(tools.decision(call(blocked.name)).raw), {action: 'report', outcome: 'blocked'});
  assert.equal(tools.decision(call('report_completed')).rejected, 'tool_outside_current_observation');
});

test('a tool outside the observation or with malformed parameters cannot dispatch', () => {
  const tools = searchTools(view);
  const name = tools.definitions[0].function.name;
  assert.equal(tools.decision(call('fill_find_chats_66', '{"text":"winter"}')).rejected, 'tool_outside_current_observation');
  assert.equal(tools.decision(call(name, '{"text":"Unavailable"}')).rejected, 'option_outside_current_observation');
  for (const args of ['{"text":"winter","text":"other"}', '{"text":"winter","control":98}', '{"text":', '[]', '{}']) {
    assert.equal(tools.decision(call(name, args)).rejected, 'invalid_tool_arguments');
  }
  assert.equal(tools.decision('{"action":"click","control":99}').rejected, 'expected_one_tool_call');
  assert.equal(tools.decision([{...call('report_blocked')[0], id: 'invalid call id'}]).rejected, 'invalid_tool_call_id');
  assert.equal(tools.decision([...call(name, '{"text":"winter"}'), ...call('report_blocked')]).rejected, 'expected_one_tool_call');
});

test('completion offers only fact fields and blocked stays available', () => {
  const tools = searchTools({...view, reportFields: {earlierChat: 'string', draftPreserved: 'boolean'}});
  const complete = tools.definitions.at(-1).function;
  assert.deepEqual(complete.parameters, {type: 'object', additionalProperties: false,
    properties: {earlierChat: {type: 'string'}, draftPreserved: {type: 'boolean'}},
    required: ['earlierChat', 'draftPreserved']});
  const reply = tools.decision(call(complete.name, '{"earlierChat":"Invoice notes","draftPreserved":true}'));
  assert.deepEqual(JSON.parse(reply.raw), {action: 'report', outcome: 'completed',
    facts: {earlierChat: 'Invoice notes', draftPreserved: true}});
  assert.equal(tools.decision(call(complete.name, '{"earlierChat":"Invoice notes"}')).rejected, 'invalid_tool_arguments');
  assert.equal(JSON.parse(tools.decision(call('report_blocked')).raw).outcome, 'blocked');
});

test('keyboard activation cannot reuse the first Send tool for the intentional retry', () => {
  const toolset = id => searchTools({visible: {controls: [{action: 'press', label: 'Send message', id}]}});
  const original = toolset(33).definitions[0].function;
  const retry = toolset(97);
  const current = retry.definitions[0].function;
  assert.match(current.description, /Enter/);
  assert.equal(retry.decision(call(original.name)).rejected, 'tool_outside_current_observation');
  assert.deepEqual(JSON.parse(retry.decision(call(current.name)).raw), {action: 'press', control: 97});
});
