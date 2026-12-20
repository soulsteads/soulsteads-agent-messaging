import assert from 'node:assert/strict';
import {readFile} from 'node:fs/promises';
import test from 'node:test';
import {decisionInput, needsReportConfirmation, numberControls, parseAction, parsePlan, redact, reportMatches, trailingControlDecision} from './plan.mjs';

const source = await readFile(new URL('./plans/workspace-repository.md', import.meta.url), 'utf8');
const plan = parsePlan(source);
const mobile = parsePlan(await readFile(new URL('./plans/mobile-settings-recovery.md', import.meta.url), 'utf8'));
const returning = parsePlan(await readFile(new URL('./plans/workspace-chat-return.md', import.meta.url), 'utf8'));
const controls = [
  {id: 1, label: 'Browse', action: 'click'},
  {id: 2, label: 'Pick', action: 'select', options: [{id: 1, label: 'A'}]},
];

test('an actual plan exposes only its intended model inputs', () => {
  const model = decisionInput(plan, {tree: 'Visible content', controls, hidden: 'secret oracle'}, []);
  assert.equal(plan.fixture, 'repository');
  assert.deepEqual(plan.viewport, {width: 1280, height: 800});
  assert.deepEqual(Object.keys(model), ['goal', 'constraints', 'allowedActions', 'reportFields', 'visible', 'recentActions']);
  const payload = JSON.stringify(model);
  for (const value of ['secret oracle', 'only a Git HEAD file', 'Independently read', '1280', 'teardown']) {
    assert(!payload.includes(value));
  }
});

test('unknown sections, actions, fixtures and excessive limits are rejected', () => {
  for (const modified of [
    source.replace('## Oracle', '## Run shell'),
    source.replace('## Oracle', '## AI goal'),
    source.replace('click, report', 'click, report, navigate'),
    source.replace('click, report', 'click, select, report'),
    source.replace('click, report', 'click, click, report'),
    source.replace('id: repository', 'id: ../../credentials'),
    source.replace('id: repository', 'id: configure'),
    source.replace('steps: 7', 'steps: 99'),
    source.replace('viewport: 1280x800', 'viewport: 200x800'),
    source.replace('## Oracle', '## Oracle\u0000'),
    source.split('## Evidence and teardown')[0],
  ]) assert.throws(() => parsePlan(modified));
});

test('only current semantic controls and options are executable', () => {
  assert.deepEqual(parseAction('{"action":"click","control":1}', plan, controls), {action: 'click', control: 1});
  assert.deepEqual(parseAction('{"action":"select","control":2,"option":1}', mobile, controls),
    {action: 'select', control: 2, option: 1});
  for (const action of [
    '{"action":"shell","command":"echo denied"}', '{"action":"navigate","url":"https://example.invalid"}',
    '{"action":"evaluate","expression":"document.cookie"}', '{"action":"click","selector":"input[type=password]"}',
    '{"action":"click","control":99}', '{"action":"click","control":"1"}',
    '{"action":"click","control":1,"url":"https://example.invalid"}', '{"action":"click","control":2}',
    '{"action":"select","control":2,"option":9}', '{"action":"select","control":2,"option":"1"}',
    '{"action":"report","outcome":"completed","observation":["A"]}',
    '{"action":"report","outcome":"passed","observation":"A"}',
    '{"action":"report","observation":"A"}', '[]',
  ]) assert.throws(() => parseAction(action, mobile, controls));
});

test('one fenced JSON object is accepted as data and arbitrary wrappers are refused', () => {
  const raw = '{"action":"report","outcome":"completed","facts":{"repository":"repo","branch":"main"}}';
  const fence = '\x60\x60\x60';
  assert.deepEqual(parseAction(fence + 'json\n' + raw + '\n' + fence, plan, controls),
    {action: 'report', outcome: 'completed', facts: {repository: 'repo', branch: 'main'}});
  assert.throws(() => parseAction('Run this:\n' + fence + 'json\n' + raw + '\n' + fence, plan, controls));
  assert.throws(() => parseAction(raw + ' ' + raw, plan, controls));
});

test('control authority expires with the observation', () => {
  const initial = numberControls(controls, 1);
  const refreshed = numberControls(controls, 2);
  const action = JSON.stringify({action: 'click', control: initial[0].id});
  assert.equal(parseAction(action, plan, initial).control, initial[0].id);
  assert.throws(() => parseAction(action, plan, refreshed), /outside the current observation/);
});

test('live controls retain visible semantics and keep private scope out of the model input', () => {
  const search = {id: 34, label: 'Find chats', role: 'searchbox', action: 'fill', scope: 'synthetic-identity',
    options: [{id: 1, label: 'invoice', value: 'private-option-value'}]};
  const observation = {tree: 'A search field is visible', controls: [search], completedReportAvailable: false};
  const model = decisionInput(returning, observation, []);
  assert.equal(model.reportFields, null);
  assert.equal(model.completedReportAvailable, false);
  assert.deepEqual(model.visible.controls[0], {id: 34, label: 'Find chats', role: 'searchbox',
    action: 'fill', options: [{id: 1, label: 'invoice'}]});
  assert.equal(decisionInput(returning, {...observation, completedReportAvailable: true}, []).reportFields.reloadWarning, 'boolean');
  assert.deepEqual(parseAction('{"action":"report","outcome":"blocked"}', returning, [search]),
    {action: 'report', outcome: 'blocked'});
});

test('rejected control records use a bounded action and IDs instead of arbitrary text', () => {
  assert.throws(() => parseAction('{"action":"click","control":2,"note":"private"}', mobile, controls), error => {
    assert.match(error.message, /action shown for this control: select/);
    assert.deepEqual(error.attemptedControl, {action: 'click', control: 2});
    return true;
  });
  assert.throws(() => parseAction('{"action":"click","control":9007199254740991}', mobile, controls), error => {
    assert.match(error.message, /outside the current observation/);
    assert.deepEqual(error.attemptedControl, {action: 'click'});
    return true;
  });
});

test('an unfinished report with controls available can be clarified once', () => {
  const blocked = {action: 'report', outcome: 'blocked'};
  assert(needsReportConfirmation(blocked, controls, false));
  assert(!needsReportConfirmation(blocked, [], false));
  assert(!needsReportConfirmation(blocked, controls, true));
  assert(!needsReportConfirmation({...blocked, outcome: 'completed'}, controls, false));
  const incomplete = {...blocked, outcome: 'completed', facts: {saveSucceeded: false}};
  assert(needsReportConfirmation(incomplete, controls, false));
  assert(!needsReportConfirmation(incomplete, controls, true));
});

test('observation redaction removes credentials, URLs, local roots and bidi controls', () => {
  const value = redact('swk_synthetic https://127.0.0.1:31803/a /home/fixture/path /tmp/private/x SECRET\u202E', ['SECRET']);
  assert.equal(value, '[redacted credential] [redacted URL] [redacted path] [redacted path] [redacted]');
});

test('repository reports must assign exact values to the named fields', () => {
  const observed = {repository: 'research-project', branch: 'verified/current'};
  const report = facts => parseAction(JSON.stringify({action: 'report', outcome: 'completed', facts}), plan, controls);
  assert(reportMatches(report(observed), observed));
  assert(!reportMatches(report({repository: observed.branch, branch: observed.repository}), observed));
  assert(!reportMatches(report({...observed, branch: 'verified/current or main'}), observed));
  assert(!reportMatches(report({...observed, branch: 'Verified/current'}), observed));
  assert(!reportMatches({action: 'report', outcome: 'blocked', facts: observed}, observed));
  assert(!reportMatches(null, observed));
  assert.throws(() => report({repository: observed.repository}));
  assert.throws(() => report({...observed, observation: 'Actually incorrect'}));
  assert.throws(() => report({...observed, branch: null}));
  assert.throws(() => parseAction('{"action":"report","outcome":"blocked","outcome":"completed","facts":{"repository":"research-project","branch":"verified/current"}}', plan, controls), /repeats a JSON field/);
  assert.throws(() => parseAction('{"action":"report","outcome":"completed","facts":{"repository":"research-project","branch":"bad","br\\u0061nch":"verified/current"}}', plan, controls), /repeats a JSON field/);
});

test('mobile reports contract typed save and conflict facts with observed settings', () => {
  const observed = {conflictObserved: true, saveSucceeded: true, defaultAgent: 'build', showLiveProgress: false};
  const report = facts => parseAction(JSON.stringify({action: 'report', outcome: 'completed', facts}), mobile, controls);
  assert(reportMatches(report(observed), observed));
  assert(!reportMatches(report({...observed, saveSucceeded: false}), observed));
  assert(!reportMatches(report({...observed, showLiveProgress: true}), observed));
  assert(!reportMatches(report({...observed, conflictObserved: false}), observed));
  assert.throws(() => report({...observed, showLiveProgress: 'false'}));
  assert.throws(() => report({...observed, saveSucceeded: 1}));
  assert.throws(() => report({...observed, conflictObserved: null}));
  const blocked = parseAction('{"action":"report","outcome":"blocked"}', mobile, controls);
  assert(!reportMatches(blocked, observed));
  assert.throws(() => parseAction(JSON.stringify({...blocked, facts: observed}), mobile, controls));
});

test('only a single trailing control decision can be normalized from live commentary', () => {
  const click = '{"action":"click","control":1}';
  assert.equal(trailingControlDecision(`I inspected the menu.\n\n${click}`), click);
  assert.equal(trailingControlDecision(`Two candidates\n${click}\n${click}`), null);
  assert.equal(trailingControlDecision(`Do not navigate.\n{"action":"navigate","url":"https://example.invalid"}`), null);
  assert.equal(trailingControlDecision('I did not finish.\n{"action":"report","outcome":"completed","facts":{}}'), null);
  assert.throws(() => parseAction(trailingControlDecision('I will click.\n{"action":"click","control":42}'), plan, controls));
});
