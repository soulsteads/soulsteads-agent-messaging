import assert from 'node:assert/strict';
import test from 'node:test';
import {decisionInput, parseUniqueJSON} from './plan.mjs';
import {replayDecider, semanticOption, withDecisionFailure} from './replay.mjs';

const planDigest = 'a'.repeat(64);
const plan = {fixture: 'settings-recovery', steps: 8, allow: ['click', 'select', 'report']};
const config = {variant: 'valid', plan, planDigest};
const base = {fixture: plan.fixture, variant: 'valid', planSha256: planDigest, actions: [],
  mode: 'live', teardown: true, artifactSha256: 'b'.repeat(64)};
const label = 'Default agent on open';
const option = (id, name, value = name) => ({id, label: name, value});
const current = {tree: 'Synthetic display', controls: [{action: 'select', id: 90, label,
  options: [option(1, 'none', ''), option(2, 'build'), option(3, 'research')]}]};
const previous = {action: {action: 'select', control: 10, option: 3}, label,
  observation: {controls: [{action: 'select', id: 10, label,
    options: [option(1, 'none', ''), option(2, 'research'), option(3, 'build')]}]}};
const replay = (step, view = current) => replayDecider({...base, actions: [step]}, config)({}, view);

test('recorded replay requires the original plan digest before acting', () => {
  assert.throws(() => replayDecider({...base, planSha256: undefined}, config), /valid original plan/);
  assert.throws(() => replayDecider({...base, planSha256: 7}, config), /valid original plan/);
  assert.throws(() => replayDecider({...base, planSha256: 'b'.repeat(64)}, config), /mismatch/);
  assert.throws(() => replayDecider({...base, mode: undefined}, config), /finished runner report/);
  assert.throws(() => replayDecider({...base, runnerSha256: 'invalid'}, config), /finished runner report/);
  assert.throws(() => replayDecider({...base, replaySource: 'fixture'}, config), /explicit fixture replay/);
  assert.throws(() => parseUniqueJSON('{"planSha256":"changed","planSha256":"original"}'), /repeats/);
  assert.deepEqual(parseUniqueJSON('{"steps":[{"id":1},{"id":2}]}'), {steps: [{id: 1}, {id: 2}]});
});

test('recorded selections use the same named option when the display order changes', () => {
  const selected = replay(previous);
  assert.deepEqual(JSON.parse(selected.raw), {action: 'select', control: 90, option: 2});
  const legacy = structuredClone(previous);
  delete legacy.observation.controls[0].options[2].value;
  assert.deepEqual(JSON.parse(replay(legacy).raw), {action: 'select', control: 90, option: 2});
  assert.equal(replay({...previous, observation: undefined}).status, 'replay_control_unverified');
  const missingOptions = structuredClone(previous);
  missingOptions.observation.controls[0].options = [];
  assert.equal(replay(missingOptions).status, 'replay_option_unverified');
  assert.equal(replay({...previous, selectedOption: {label: 'research', value: 'research'}}).status, 'replay_option_unverified');
});

test('changed, absent, disabled and ambiguous semantic options fail closed', () => {
  const expected = option(3, 'build');
  for (const options of [[option(1, 'build', 'changed')], [option(1, 'research')],
    [{...option(1, 'build'), disabled: true}], [option(1, 'build'), option(2, 'build')]]) {
    assert.equal(semanticOption(options, expected), undefined);
    assert.equal(replay(previous, {controls: [{...current.controls[0], options}]}).status, 'replay_option_unavailable');
  }
  assert.equal(semanticOption(current.controls[0].options, expected).id, 2);
  assert.deepEqual(decisionInput(plan, current, []).visible.controls[0].options[1], {id: 2, label: 'build'});
});

test('hand-authored fixtures use explicit mode, a shipped plan, and named choices', () => {
  const example = {fixture: base.fixture, variant: base.variant, planSha256: planDigest, kind: 'fixture-replay-v1',
    actions: [{action: 'select', label, optionLabel: 'build'}]};
  const fixture = {...config, fixtureReplay: true, registeredPlan: true};
  assert.throws(() => replayDecider(example, config), /explicit fixture replay/);
  assert.throws(() => replayDecider(example, {...fixture, registeredPlan: false}), /registered plan/);
  assert.throws(() => replayDecider({...example, planSha256: null}, fixture), /valid original plan/);
  const actions = [{action: 'select', label, option: 2}];
  assert.throws(() => replayDecider({...example, actions}, fixture), /named options/);
  const act = replayDecider(example, fixture);
  assert.equal(JSON.parse(act({}, current).raw).option, 2);
  assert.equal(act({}, current).status, 'replay_exhausted');
});

test('a stale replay does not hide an independently verified product defect', () => {
  const stale = {status: 'replay_control_unavailable', error: 'Control unavailable'};
  const defect = {status: 'product_defect', git: null};
  assert.deepEqual(withDecisionFailure(defect, stale), defect);
  assert.deepEqual(withDecisionFailure({status: 'navigation_failed'}, stale),
    {status: 'replay_control_unavailable', verificationStatus: 'navigation_failed'});
});

test('scoped controls require original evidence and the same fixture identity', () => {
  const scope = 'deny-invoice-marker';
  const label = 'Deny: Write disposable invoice marker';
  const view = {controls: [{action: 'click', id: 65, label, scope}]};
  const recorded = {action: {action: 'click', control: 33}, label,
    observation: {controls: [{id: 33, action: 'click', label, scope}]}};
  assert.equal(JSON.parse(replay(recorded, view).raw).control, 65);
  const wrongView = {controls: [{...view.controls[0], scope: 'different-request'}]};
  assert.equal(replay(recorded, wrongView).status, 'replay_control_unverified');
  const withoutObservation = {...recorded};
  delete withoutObservation.observation;
  assert.equal(replay(withoutObservation, view).status, 'replay_control_unverified');
});
