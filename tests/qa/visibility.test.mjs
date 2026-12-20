import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {createHash} from 'node:crypto';
import {once} from 'node:events';
import {mkdir, mkdtemp, readFile, realpath, rm, writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import {createInterface} from 'node:readline';
import test from 'node:test';
import {fileURLToPath} from 'node:url';
import {loadPlan} from './plan.mjs';
import {replayDecider, withDecisionFailure} from './replay.mjs';

const root = process.env.QA_BROWSER_REGRESSION_ROOT;
const skip = !root && 'Set QA_BROWSER_REGRESSION_ROOT to a private evidence directory to run these installed browser controls';
const qa = fileURLToPath(new URL('.', import.meta.url));
const sidebar = {action: 'click', label: 'Agents'};
const blocked = {action: 'report', outcome: 'blocked'};
const search = [
  {action: 'fill', label: 'Message', optionLabel: 'Check this with the billing team'},
  sidebar,
  {action: 'fill', label: 'Find chats', optionLabel: 'winter'},
];
const select = {action: 'click', label: 'Invoice winter exception · research (archived)', scope: 'invoice-final'};
const similar = {action: 'click', label: 'Invoice winter exception draft · research (archived)', scope: 'invoice-draft'};
const longQuery = {action: 'fill', label: 'Find chats', optionLabel: 'invoice winter exception'};
const clearQuery = {action: 'fill', label: 'Find chats', optionLabel: 'Clear field'};
const searchReport = {action: 'report', outcome: 'completed',
  facts: {earlierChat: 'Invoice winter exception', draftPreserved: true, reloadWarning: true}};
const returnJourney = [select,
  {action: 'back', label: 'Browser Back', scope: 'invoice-final'},
  {action: 'forward', label: 'Browser Forward', scope: 'build'},
  {action: 'reload', label: 'Browser Reload', scope: 'invoice-final'},
  searchReport,
];
const denial = [sidebar,
  {action: 'click', label: 'decision · 1 approval needed', scope: 'pending-invoice-review'},
  {action: 'click', label: 'Deny: Write disposable invoice marker', scope: 'deny-invoice-marker'},
];
const denialReport = {action: 'report', outcome: 'completed',
  facts: {chat: 'decision', request: 'Write disposable invoice marker', denied: true, effectAbsent: true}};

async function runCase(evidence, label, planName, actions, {fault = '', ordinary = false} = {}) {
  const {plan, source} = await loadPlan(join(qa, 'plans', planName));
  const planSha256 = createHash('sha256').update(source).digest('hex');
  const variant = 'valid';
  const trace = {kind: 'fixture-replay-v1', fixture: plan.fixture, variant, planSha256, actions};
  const decide = replayDecider(trace, {plan, variant, planDigest: planSha256, fixtureReplay: true, registeredPlan: true});
  const output = join(evidence, label);
  await mkdir(output, {mode: 0o700});
  const scratch = join(output, 'scratch');
  await mkdir(scratch, {mode: 0o700});
  try {
    for (const folder of ['home', 'config', 'cache', 'data', 'state', 'runtime']) {
      await mkdir(join(scratch, folder), {mode: 0o700});
    }
    const snapshot = join(scratch, 'plan.md');
    await writeFile(snapshot, source, {mode: 0o400});
    await writeFile(join(output, 'trace.json'), JSON.stringify(trace, null, 2), {mode: 0o600});
    const child = spawn('/bin/bash', [join(qa, 'sandbox.sh'), qa, snapshot, output, scratch,
      await realpath(process.env.QA_MESSAGING), await realpath(process.env.QA_PLAYWRIGHT_ROOT),
      await realpath(process.execPath), variant, fault],
    {env: {PATH: '/usr/bin:/bin', QA_CHROMIUM: process.env.QA_CHROMIUM ?? '',
      QA_BROWSER_CACHE: process.env.QA_BROWSER_CACHE ?? ''}, stdio: ['pipe', 'pipe', 'inherit']});
    const exit = once(child, 'exit');
    child.stdin.on('error', () => {});
    const timeout = setTimeout(() => child.kill('SIGKILL'), 45_000);
    let decisionFailure;
    let lastObservation;
    try {
      for await (const line of createInterface({input: child.stdout})) {
        const {observation} = JSON.parse(line);
        lastObservation = observation;
        const response = decide({}, observation);
        if (ordinary && response.metrics) response.metrics = {model: 'scripted-test'};
        child.stdin.write(JSON.stringify(response) + '\n');
        if (response.error) {
          decisionFailure = response;
          break;
        }
      }
    } finally {
      child.stdin.end();
      await exit;
      clearTimeout(timeout);
    }
    const [code, signal] = await exit;
    assert.equal(signal, null);
    const report = JSON.parse(await readFile(join(output, 'report.json'), 'utf8'));
    assert.equal(report.teardown, true);
    decisionFailure ??= report.decisionFailure;
    const outcome = withDecisionFailure(report.outcome, decisionFailure);
    await writeFile(join(output, 'classification.json'), JSON.stringify({
      code, outcome, decisionFailure, lastObservation, inferenceCalls: 0,
    }, null, 2), {mode: 0o600});
    return {report, outcome, code, decisionFailure, lastObservation};
  } finally {
    await rm(scratch, {recursive: true, force: true});
  }
}

test('installed search distinguishes missing, available, transient and irrelevant results', {skip}, async t => {
  const evidence = await mkdtemp(join(await realpath(root), 'search-visibility-'));
  const cases = [
    {label: 'partial', fault: 'partial-search', actions: [...search, select],
      status: 'product_defect', code: 2, query: 'winter', relevant: true, visible: false,
      failure: 'replay_control_unavailable'},
    {label: 'available-but-unopened', actions: [...search, sidebar, blocked],
      status: 'navigation_failed', code: 1, query: 'winter', relevant: true, visible: true},
    {label: 'collapsed-archive', fault: 'collapsed-search', actions: [...search, blocked],
      status: 'navigation_failed', code: 1, query: 'winter', relevant: true, visible: false},
    {label: 'transient', fault: 'transient-search', actions: [...search, ...returnJourney],
      status: 'passed', code: 0, query: 'winter', relevant: true, visible: true},
    {label: 'wrong-query', fault: 'wrong-query', actions: [...search, blocked],
      status: 'navigation_failed', code: 1, query: 'summer', relevant: false, visible: false},
  ];
  for (const check of cases) {
    await t.test(check.label, async () => {
      const {outcome, lastObservation, code, decisionFailure} = await runCase(
        evidence, check.label, 'workspace-chat-return.md', check.actions, {fault: check.fault});
      assert.equal(outcome.status, check.status);
      assert.equal(code, check.code);
      assert.equal(decisionFailure?.status, check.failure);
      assert.deepEqual(outcome.searches.map(result => [result.query, result.relevant, result.targetVisible]),
        [[check.query, check.relevant, check.visible]]);
      assert.deepEqual(outcome.browserMutations, []);
      assert.equal(outcome.untouched, true);
      if (check.fault === 'partial-search') {
        assert.equal(outcome.searches[0].result, '0 direct, 1 earlier');
        assert.equal(outcome.searches[0].settled, true);
        assert.equal(outcome.earlierTurnCount, 24);
        assert.match(lastObservation.tree, /0 direct, 1 earlier/);
        assert(lastObservation.controls.some(control => control.scope === 'invoice-draft'));
        assert.equal(outcome.terminalSearch.archiveConfirmed, true);
        assert.equal(outcome.terminalSearch.sameAttempt, true);
      }
      if (check.fault === 'collapsed-search') assert.equal(outcome.searches[0].settled, false);
    });
  }
});

test('installed search attributes the exact activated row to the active search', {skip}, async t => {
  const evidence = await mkdtemp(join(await realpath(root), 'search-attribution-'));
  const selections = [
    {name: 'manual', code: 1, caption: 'No agents match your search.'},
    {name: 'manual-late', code: 1, caption: 'No agents match your search.', offeredAtFill: true},
    {name: 'agent-match', code: 1, caption: '1 of 19 agents'},
    {name: 'blank', code: 1, caption: ''},
    {name: 'inconsistent', code: 1, caption: '0 direct, 1 earlier'},
    {name: 'mixed', code: 0, caption: '1 direct, 2 earlier', offeredAtFill: true},
    {name: 'restored-search', code: 0, caption: '0 direct, 2 earlier', detour: [sidebar, sidebar]},
  ];
  for (const ordinary of [false, true]) {
    for (const check of selections) {
      const label = `${check.name}-${ordinary ? 'ordinary' : 'replay'}`;
      await t.test(label, async () => {
        const {outcome, decisionFailure, code} = await runCase(evidence, label, 'workspace-chat-return.md',
          [...search, ...(check.detour ?? []), ...returnJourney],
          {fault: check.detour ? check.name : `archive-selection-${check.name}`, ordinary});
        assert.equal(code, check.code);
        assert.equal(outcome.status, code === 0 ? 'passed' : 'navigation_failed');
        assert.equal(decisionFailure, undefined);
        assert.equal(outcome.searches[0].targetOffered, !!check.offeredAtFill);
        assert.equal(outcome.targetSelections.length, 1);
        const [selection] = outcome.targetSelections;
        assert.equal(selection.result, check.caption);
        assert.equal(selection.query, 'winter');
        assert.equal(selection.sameAttempt, true);
        assert.equal(selection.atOrigin, true);
        assert.equal(selection.targetVisible, true);
        assert.equal(selection.targetOffered, check.code === 0);
        assert.equal(!!outcome.searchedTarget, check.code === 0);
        assert.deepEqual(outcome.checks.map(check => !!(check.back || check.forward || check.reload)), [true, true, true]);
        assert.equal(outcome.checks[0].draftPreserved, true);
        assert.equal(outcome.checks[0].focusRestored, true);
        assert.equal(outcome.checks[1].exactEarlierChat, true);
        assert.equal(outcome.checks[2].warningShown, true);
        assert.equal(outcome.checks[2].afterReturn, true);
        assert.equal(outcome.reportMatches, true);
        assert.equal(outcome.openedTarget, true);
        assert.equal(outcome.finalOriginDraft, true);
        assert.equal(outcome.reopenedByLink, true);
        assert.equal(outcome.untouched, true);
        assert.deepEqual(outcome.browserMutations, []);
      });
    }
    for (const [name, code] of [['agent-match', 2], ['blank', 1], ['unknown-omission', 1], ['empty', 2]]) {
      const label = `${name}-terminal-${ordinary ? 'ordinary' : 'replay'}`;
      await t.test(label, async () => {
        const {outcome, decisionFailure, code: actual} = await runCase(evidence, label, 'workspace-chat-return.md',
          [...search, blocked], {fault: `archive-selection-${name}`, ordinary});
        assert.equal(actual, code);
        assert.equal(outcome.status, code === 2 ? 'product_defect' : 'navigation_failed');
        assert.equal(decisionFailure, undefined);
        assert.equal(outcome.terminalSearch.archiveConfirmed, true);
        assert.equal(outcome.terminalSearch.sameAttempt, true);
        assert.equal(outcome.terminalSearch.targetOmitted, code === 2);
        assert.equal(outcome.terminalSearch.targetVisible, !['unknown-omission', 'empty'].includes(name));
        assert.deepEqual(outcome.targetSelections, []);
        assert.deepEqual(outcome.browserMutations, []);
      });
    }
  }
});

test('installed search classifies the terminal view for the active attempt', {skip}, async t => {
  const evidence = await mkdtemp(join(await realpath(root), 'search-terminal-'));
  for (const ordinary of [false, true]) {
    for (const restored of [false, true]) {
      const fault = restored ? 'restored-search' : 'late-omission-search';
      const label = `${fault}-${ordinary ? 'ordinary' : 'replay'}`;
      await t.test(label, async () => {
        const {outcome, lastObservation, code, decisionFailure} = await runCase(
          evidence, label, 'workspace-chat-return.md', [...search, sidebar, sidebar, blocked], {fault, ordinary});
        assert.equal(code, restored ? 1 : 2);
        assert.equal(outcome.status, restored ? 'navigation_failed' : 'product_defect');
        assert.equal(decisionFailure, undefined);
        assert.equal(outcome.searches[0].targetVisible, !restored);
        assert.equal(outcome.terminalSearch.targetVisible, restored);
        assert.equal(outcome.terminalSearch.targetOffered, restored);
        assert.equal(outcome.terminalSearch.sameAttempt, true);
        assert.equal(outcome.terminalSearch.archiveConfirmed, true);
        assert.equal(outcome.terminalSearch.settled, true);
        assert.equal(lastObservation.controls.some(control => control.scope === 'invoice-final'), restored);
        assert.deepEqual(outcome.browserMutations, []);
        assert.equal(outcome.untouched, true);
      });
    }
  }
  const cases = [
    {label: 'closed-menu', actions: [...search, sidebar, blocked], terminal: {searchVisible: false, settled: false}},
    {label: 'cleared-query', actions: [...search, clearQuery, blocked], terminal: undefined},
    {label: 'later-wrong-query', fault: 'later-wrong-query', actions: [...search, longQuery, blocked],
      terminal: {query: 'summer', relevant: false}},
    {label: 'new-matching-query', actions: [...search, longQuery, blocked],
      terminal: {query: 'invoice winter exception', targetVisible: true}},
    {label: 'new-document', actions: [...search, {action: 'fill', label: 'Message', optionLabel: 'Clear field'},
      {action: 'reload', label: 'Browser Reload', scope: 'build'}, blocked], terminal: {sameAttempt: false}},
    {label: 'wrong-chat', actions: [...search, similar, sidebar, blocked], terminal: {atOrigin: false}},
    {label: 'opened-then-left', actions: [...search.slice(0, 2), longQuery, select, returnJourney[1], sidebar, search[2], blocked],
      terminal: {atOrigin: true, settled: true, targetVisible: false}, reachedTarget: true},
    {label: 'unavailable-readback', fault: 'unavailable-search-readback', actions: [...search, blocked],
      terminal: {archiveConfirmed: false, sameAttempt: true, settled: true, targetVisible: false}},
  ];
  for (const check of cases) {
    await t.test(check.label, async () => {
      const {outcome, code, decisionFailure} = await runCase(evidence, check.label, 'workspace-chat-return.md', check.actions,
        {fault: check.fault ?? 'partial-search'});
      assert.equal(code, 1);
      assert.equal(outcome.status, 'navigation_failed');
      assert.equal(decisionFailure, undefined);
      assert.equal(outcome.reachedTarget, check.reachedTarget ?? false);
      if (check.terminal) {
        for (const [key, value] of Object.entries(check.terminal)) assert.equal(outcome.terminalSearch[key], value, key);
      } else {
        assert.equal(outcome.terminalSearch, undefined);
      }
      assert.deepEqual(outcome.browserMutations, []);
      assert.equal(outcome.untouched, true);
    });
  }
});

test('installed denial requires the exact reply in the originating tab', {skip}, async t => {
  const evidence = await mkdtemp(join(await realpath(root), 'denial-visibility-'));
  const cases = [
    {label: 'replay-control', status: 'passed', code: 0},
    {label: 'ordinary-menu-detour', ordinary: true, detour: [sidebar, sidebar], status: 'passed', code: 0},
    {label: 'missing-replay', fault: 'missing-denial', status: 'product_defect', code: 2,
      failure: 'replay_interaction_failed'},
    {label: 'missing-ordinary', fault: 'missing-denial', ordinary: true, status: 'product_defect', code: 2},
    {label: 'wrong-turn', fault: 'wrong-turn', ordinary: true, status: 'product_defect', code: 2},
    {label: 'wrong-chat', ordinary: true, detour: [sidebar,
      {action: 'click', label: 'decision-notes', scope: 'decision-notes'}], status: 'navigation_failed', code: 1},
  ];
  for (const check of cases) {
    await t.test(check.label, async () => {
      const {outcome, report, code, decisionFailure} = await runCase(
        evidence, check.label, 'workspace-deny-approval.md', [...denial, ...(check.detour ?? []), denialReport], check);
      assert.equal(outcome.status, check.status);
      assert.equal(code, check.code);
      assert.equal(decisionFailure?.status, check.failure);
      const atOrigin = check.label !== 'wrong-chat';
      assert.equal(outcome.originConfirmed, atOrigin && !check.fault);
      assert.equal(outcome.atOrigin, atOrigin);
      assert.equal(outcome.freshConfirmed, true);
      assert.equal(outcome.decisionStatus, 202);
      assert.equal(outcome.facts.denied, true);
      assert.equal(outcome.facts.effectAbsent, true);
      assert.equal(outcome.unchanged, true);
      assert.equal(outcome.pendingAfter, 0);
      assert.deepEqual(outcome.modelWrites, [{method: 'POST', exactRequest: true, permitted: true}]);
      if (check.ordinary && check.fault) {
        assert.equal(outcome.reportMatches, true);
        assert.doesNotMatch(report.actions.at(-1).observation.tree, /Denied\. No marker was written\./);
      }
    });
  }
});

test('installed stale send requires observed recovery and the exact retry scope', {skip}, async t => {
  const evidence = await mkdtemp(join(await realpath(root), 'stale-send-'));
  const planName = 'workspace-stale-send.md';
  const send = {action: 'press', label: 'Send message', scope: 'original-research-send'};
  const refresh = {action: 'click', label: 'Refresh chat before sending', scope: 'refresh-research-chat'};
  const retry = {action: 'press', label: 'Send message', scope: 'retry-research-send'};
  const completed = {action: 'report', outcome: 'completed', facts: {
    recoveryText: 'Send rejected. Refresh and check this chat before retrying.',
    recoveryFocused: true, recoveryActionInViewport: true, draftSent: true,
  }};

  await t.test('premature completion is rejected and the recovered draft is stored once', async () => {
    const {report, outcome, code} = await runCase(evidence, 'early-report', planName,
      [send, completed, refresh, retry, completed]);
    assert.equal(code, 0);
    assert.equal(outcome.status, 'passed');
    assert.match(report.actions[1].rejected, /before the requested browser observations/);
    assert.deepEqual(outcome.requests.map(({status}) => status), [409, 202]);
    assert.equal(outcome.rejection.matchingDrafts, 0);
    assert.equal(outcome.refresh.writes, 0);
    assert.equal(outcome.independent.sameNativeSession, true);
    assert.equal(outcome.independent.matchingDrafts, 1);
  });

  await t.test('an explicit retry before Refresh has no eligible control', async () => {
    const {outcome, code, decisionFailure} = await runCase(evidence, 'premature-retry', planName, [send, retry]);
    assert.equal(code, 1);
    assert.equal(decisionFailure.status, 'replay_control_unavailable');
    assert.deepEqual(outcome.requests.map(({status}) => status), [409]);
    assert.equal(outcome.independent.matchingDrafts, 0);
  });

  await t.test('the stored outcome does not qualify an inaccurate typed report', async () => {
    const wrong = {...completed, facts: {...completed.facts, recoveryFocused: false}};
    const {outcome, code} = await runCase(evidence, 'inaccurate-report', planName, [send, refresh, retry, wrong]);
    assert.equal(code, 1);
    assert.equal(outcome.status, 'report_inaccurate');
    assert.equal(outcome.reportMatches, false);
    assert.equal(outcome.independent.matchingDrafts, 1);
  });
});
