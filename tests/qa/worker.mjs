import {writeFile} from 'node:fs/promises';
import {createInterface} from 'node:readline';
import {needsReportConfirmation, parseAction, readPlan, redact, trailingControlDecision} from './plan.mjs';
import {startFixture} from './messaging.mjs';

const [variant, output] = process.argv.slice(2);
const replies = createInterface({input: process.stdin});
const incoming = replies[Symbol.asyncIterator]();
const send = packet => process.stdout.write(JSON.stringify(packet) + '\n');
const started = Date.now();
const evidence = {variant, actions: [], outcome: {status: 'fixture_error'}, teardown: false};
let fixture;
let report;

try {
  const plan = await readPlan('/plan.md');
  evidence.fixture = plan.fixture;
  evidence.plan = plan.title;
  evidence.viewport = plan.viewport;
  fixture = await startFixture(plan, variant, output);
  evidence.browser = fixture.browserVersion;
  let clarified = false;
  const history = [];
  let rejectedView;
  let rejections = 0;
  function stopRepeating(observation, metrics) {
    if (!metrics?.model) return false;
    const view = JSON.stringify([observation.tree, observation.controls.map(({id, ...entry}) => entry)]);
    rejections = view === rejectedView ? rejections + 1 : 1;
    rejectedView = view;
    if (rejections < 3) return false;
    evidence.decisionFailure = {status: 'model_action_rejected', error: 'Three decisions rejected on the same browser observation'};
    return true;
  }
  for (let step = 1; step <= plan.steps; step++) {
    const observation = await fixture.observe(step);
    send({kind: 'decide', observation, history});
    const message = await incoming.next();
    if (message.done) throw new Error('Decision service exited');
    const {raw, metrics, replayLabel, legacyReport, error} = JSON.parse(message.value);
    if (error) {
      evidence.error = error;
      break;
    }
    if (legacyReport) {
      evidence.actions.push({step, observation, rejected: 'Legacy prose cannot qualify a report', metrics});
      break;
    }
    let action;
    let normalizedControl = false;
    try {
      const trailing = metrics?.model ? trailingControlDecision(raw) : null;
      action = parseAction(trailing ?? raw, plan, observation.controls);
      normalizedControl = trailing !== null;
    } catch (error) {
      evidence.actions.push({step, observation, rejected: error.message, attemptedControl: error.attemptedControl, metrics});
      history.push({step, rejected: error.message});
      if (stopRepeating(observation, metrics)) break;
      continue;
    }
    const label = observation.controls.find(control => control.id === action.control)?.label;
    if (replayLabel !== undefined && replayLabel !== label) {
      evidence.decisionFailure = {status: 'replay_control_unavailable', error: 'Replay control no longer matches'};
      break;
    }
    if (action.facts) {
      action.facts = Object.fromEntries(Object.entries(action.facts).map(([key, value]) => [key,
        typeof value === 'string' ? fixture.sanitize(value) : value]));
    }
    evidence.actions.push({step, observation, action, label, metrics, ...(normalizedControl && {normalizedControl})});
    if (action.action === 'report') {
      if (action.outcome === 'completed' && observation.completedReportAvailable === false) {
        const rejected = 'Completion report submitted before the requested browser observations';
        evidence.actions.at(-1).rejected = rejected;
        history.push({step, rejected});
        if (stopRepeating(observation, metrics)) break;
        continue;
      }
      if (step < plan.steps && observation.completedReportAvailable === undefined &&
          needsReportConfirmation(action, observation.controls, clarified)) {
        clarified = true;
        const result = 'Your report says the task is unfinished and controls are still available. Choose a control that advances the goal, or confirm the unfinished result.';
        evidence.actions.at(-1).clarification = result;
        history.push({step, result});
        continue;
      }
      report = action;
      break;
    }
    history.push({step, action: action.action, label,
      ...(action.option && {option: observation.controls.find(control => control.id === action.control)
        .options.find(option => option.id === action.option).label})});
    try {
      const receipt = await fixture.act(action, observation);
      rejections = 0;
      if (receipt.selectedOption) evidence.actions.at(-1).selectedOption = receipt.selectedOption;
      history.at(-1).result = receipt.message ?? receipt;
      evidence.actions.at(-1).result = history.at(-1).result;
    } catch (error) {
      const reason = fixture.sanitize(error.message).slice(0, 200);
      evidence.actions.at(-1).interactionError = reason;
      history.at(-1).result = 'Control could not be activated';
      if (metrics?.replayed) {
        evidence.decisionFailure = {status: 'replay_interaction_failed', error: reason};
        break;
      }
    }
  }
  evidence.outcome = await fixture.verify(report);
  evidence.report = report ?? null;
  await fixture.screenshot();
} catch (error) {
  evidence.error = fixture?.sanitize(error.message) ?? redact(error.message);
} finally {
  try {
    await fixture?.close();
    evidence.teardown = true;
  } catch {
    evidence.teardown = false;
    evidence.outcome = {status: 'fixture_error'};
  }
  evidence.durationMs = Date.now() - started;
  await writeFile(`${output}/report.json`, JSON.stringify(evidence, null, 2) + '\n', {mode: 0o600});
  replies.close();
  process.stdin.pause();
}

process.exitCode = evidence.outcome.status === 'passed' ? 0 : evidence.outcome.status === 'product_defect' ? 2 : 1;
