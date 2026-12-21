import {constants} from 'node:fs';
import {open} from 'node:fs/promises';
import {exactKeys, optionActions, parseAction, parseUniqueJSON} from './plan.mjs';

const digestPattern = /^[a-f0-9]{64}$/;

export function soleMatch(items, predicate) {
  if (!Array.isArray(items)) return undefined;
  const matches = items.filter(item => item !== null && typeof item === 'object' && predicate(item));
  return matches.length === 1 ? matches[0] : undefined;
}

export function semanticOption(options, expected) {
  if (typeof expected?.label !== 'string' || expected.disabled) return undefined;
  const option = soleMatch(options, option => option.label === expected.label);
  if (!option || option.disabled || (Object.hasOwn(expected, 'value') && option.value !== expected.value)) {
    return undefined;
  }
  return option;
}

function failure(status, error) {
  return {status, error};
}

function storedOption(step) {
  const control = soleMatch(step.observation?.controls, control =>
    control.id === step.action.control && control.label === step.label && control.action === step.action.action);
  const option = soleMatch(control?.options, option => option.id === step.action.option);
  if (typeof option?.label !== 'string' || !option.label.length ||
      (Object.hasOwn(option, 'value') && typeof option.value !== 'string') ||
      semanticOption(control.options, option) !== option) return undefined;
  if (Object.hasOwn(step, 'selectedOption') && (!exactKeys(step.selectedOption, ['label', 'value']) ||
      typeof step.selectedOption.value !== 'string' || semanticOption(control.options, step.selectedOption) !== option)) {
    return undefined;
  }
  return option;
}

function checkFixtureStep(step, plan) {
  if (step?.action === 'report') {
    parseAction(JSON.stringify(step), plan, []);
    return;
  }
  const optionAction = optionActions.has(step?.action);
  const fields = [...(optionAction ? ['action', 'label', 'optionLabel'] : ['action', 'label']),
    ...(Object.hasOwn(step ?? {}, 'scope') ? ['scope'] : [])];
  if (!exactKeys(step, fields) || !plan.allow.includes(step.action) ||
      typeof step.label !== 'string' ||
      !step.label.length || step.label.length > 200 ||
      (step.scope !== undefined && !/^[a-z0-9-]{1,60}$/.test(step.scope)) ||
      (optionAction && (typeof step.optionLabel !== 'string' ||
        !step.optionLabel.length || step.optionLabel.length > 200))) {
    throw new Error('Fixture replay requires named controls and named options');
  }
}

export function replayDecider(replay, {plan, variant, planDigest, fixtureReplay = false, registeredPlan = false}) {
  if (!replay || replay.fixture !== plan.fixture || replay.variant !== variant ||
      !Array.isArray(replay.actions) || replay.actions.length > plan.steps) {
    throw new Error('Replay does not match the plan and variant');
  }
  if (typeof replay.planSha256 !== 'string' || !digestPattern.test(replay.planSha256)) {
    throw new Error('Replay requires a valid original plan SHA-256');
  }
  if (replay.planSha256 !== planDigest) throw new Error('Replay plan digest mismatch');
  if (fixtureReplay) {
    if (!registeredPlan || replay.kind !== 'fixture-replay-v1' ||
        !exactKeys(replay, ['kind', 'fixture', 'variant', 'planSha256', 'actions'])) {
      throw new Error('Fixture replay requires a registered plan and fixture-replay-v1 trace');
    }
    for (const step of replay.actions) checkFixtureStep(step, plan);
  } else {
    if (Object.hasOwn(replay, 'kind') || replay.replaySource === 'fixture') {
      throw new Error('Fixture traces require explicit fixture replay mode');
    }
    if (!['live', 'replay'].includes(replay.mode) || replay.teardown !== true ||
        typeof replay.artifactSha256 !== 'string' || !digestPattern.test(replay.artifactSha256) ||
        (Object.hasOwn(replay, 'runnerSha256') && (typeof replay.runnerSha256 !== 'string' || !digestPattern.test(replay.runnerSha256)))) {
      throw new Error('Recorded replay requires a finished runner report with valid provenance');
    }
  }
  let index = 0;
  return (_payload, observation) => {
    const step = replay.actions[index++];
    if (index > replay.actions.length) return failure('replay_exhausted', 'Replay ended before the tester reported an outcome');
    if (!step || typeof step !== 'object' || Array.isArray(step)) return failure('replay_invalid_step', 'Invalid step in replay');
    const action = fixtureReplay ? step : step.action ?? {};
    const metrics = {replayed: true};
    if (action.action === 'report' && (Object.hasOwn(action, 'observation') || !action.outcome)) {
      return {legacyReport: true, metrics};
    }
    if (action.action === 'report' || !plan.allow.includes(action.action)) {
      return {raw: JSON.stringify(action), metrics};
    }
    const control = soleMatch(observation.controls, item => item.label === step.label && item.action === action.action);
    if (!control) return failure('replay_control_unavailable', 'Replay control is unavailable or ambiguous');
    const recordedControl = fixtureReplay ? step : soleMatch(step.observation?.controls, item =>
      item.id === action.control && item.label === step.label && item.action === action.action);
    if ((!fixtureReplay && (!Number.isInteger(action.control) ||
        (Object.hasOwn(step, 'observation') && !recordedControl))) || control.scope !== recordedControl?.scope) {
      return failure('replay_control_unverified', 'Recorded control identity cannot be verified');
    }
    if (!optionActions.has(action.action)) {
      return {raw: JSON.stringify(fixtureReplay ? {action: action.action, control: control.id} :
        {...action, control: control.id}), replayLabel: step.label, metrics};
    }
    const recorded = fixtureReplay ? {label: step.optionLabel} : storedOption(step);
    if (!recorded) return failure('replay_option_unverified', 'Recorded selection has no unique option identity');
    const option = semanticOption(control.options, recorded);
    if (!option) return failure('replay_option_unavailable', 'Recorded option is unavailable, ambiguous or changed identity');
    return {raw: JSON.stringify(fixtureReplay ? {action: action.action, control: control.id, option: option.id} :
      {...action, control: control.id, option: option.id}), replayLabel: step.label, metrics};
  };
}

export async function replayClient(path, config) {
  const input = await open(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK);
  try {
    const info = await input.stat();
    if (!info.isFile() || info.size > 256000) throw new Error('Invalid replay file');
    return replayDecider(parseUniqueJSON(await input.readFile('utf8')), config);
  } catch (error) {
    if (error instanceof SyntaxError) throw new Error('Replay file is not valid JSON');
    throw error;
  } finally {
    await input.close();
  }
}

export function withDecisionFailure(outcome, decisionFailure) {
  return !decisionFailure || outcome.status === 'product_defect' ? outcome :
    {...outcome, verificationStatus: outcome.status, status: decisionFailure.status};
}
