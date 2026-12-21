import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {lstat, readFile} from 'node:fs/promises';
import {join} from 'node:path';
import {setTimeout as sleep} from 'node:timers/promises';
import {exactKeys, numberControls, parseUniqueJSON, reportMatches} from './plan.mjs';
import {soleMatch} from './replay.mjs';

const agent = 'decision';
const title = 'Write disposable invoice marker';
const denialText = 'Denied. No marker was written.';
const detailPath = `/api/agents/${agent}/chat`;
const attentionPath = '/api/attention';

export function seedDecision(agents) {
  return {rows: agents.map(name => ({
    data: {id: randomUUID(), agent: name, title: name, revision: 1, archived: false},
  })), turns: []};
}

export function decisionGate() {
  const attemptedWrites = [];
  let decisionPath;
  return {
    attemptedWrites,
    arm: path => { decisionPath = path; },
    permit(request, pathname) {
      if (['GET', 'HEAD'].includes(request.method())) return false;
      let decision;
      try { decision = parseUniqueJSON(request.postData() ?? ''); } catch { /* Reject malformed decision. */ }
      const permitted = attemptedWrites.length === 0 && request.method() === 'POST' && pathname === decisionPath &&
        exactKeys(decision, ['decision']) && decision.decision === 'deny';
      attemptedWrites.push({method: request.method(), exactRequest: pathname === decisionPath, permitted});
      return permitted;
    },
  };
}

export async function denyApproval({page, context, seeded, root, gate, json, origin, openIndependentPage}) {
  const expected = seeded.rows.find(row => row.data.agent === agent).data;
  const notes = seeded.rows.find(row => row.data.agent === 'decision-notes').data;
  const build = seeded.rows.find(row => row.data.agent === 'build').data;
  const heading = page.locator('#detail-heading');
  const badge = page.locator('#attention-badge');
  const panel = page.locator('#approval-panel');
  const marker = join(root, 'effect-marker');
  const auditPath = join(root, 'peer.jsonl');
  const attention = ctx => ctx.request.get(attentionPath, {timeout: 3500}).then(json);
  const detail = ctx => ctx.request.get(detailPath, {timeout: 3500}).then(json);
  const readState = async () => {
    const get = path => context.request.get(path, {timeout: 3500}).then(json);
    const [settings, earlier, ...unrelated] = await Promise.all([
      get('/api/settings'), get('/api/conversations'),
      ...seeded.rows.filter(row => row.data.id !== expected.id).map(row => get(`/api/agents/${row.data.agent}/chat`)),
    ]);
    return {settings, earlier, unrelated};
  };
  const audit = async () => (await readFile(auditPath, 'utf8')).trim().split('\n').map(line => JSON.parse(line));
  const initial = await readState();
  const response = await context.request.post(`${detailPath}/turns`, {
    headers: {Origin: origin}, data: {revision: expected.revision, text: 'Start the synthetic invoice-marker review'},
    timeout: 3500,
  });
  assert.equal(response.status(), 202);
  const turn = await response.json();
  assert.equal(turn.conversation, expected.id);
  const pending = await waitFor(async () => (await detail(context)).progress?.approvals?.[0]);
  const beforeDetail = await detail(context);
  assert.equal(beforeDetail.id, expected.id);
  assert.equal(beforeDetail.turns.length, 1);
  assert.equal(beforeDetail.turns[0].id, turn.id);
  assert.equal(beforeDetail.progress.approvals.length, 1);
  assert.equal(pending.title, title);
  assert.equal(pending.canApprove, true);
  assert.deepEqual(await attention(context), [{agent, conversation: expected.id, count: 1}]);
  assert.deepEqual(await audit(), [{session: 'opened'}, {prompt: 'received'}]);
  assert.equal(await exists(marker), false);
  const decisionPath = `/api/conversations/${expected.id}/turns/${turn.id}/approvals/${pending.id}`;
  gate.arm(decisionPath);
  await page.getByRole('heading', {name: build.title, exact: true}).waitFor();
  await badge.waitFor({state: 'visible', timeout: 7000});

  const label = 'decision · 1 approval needed';
  const link = page.locator(`#attention-chats button[data-conversation="${expected.id}"]`)
    .and(page.getByRole('button', {name: label, exact: true}));
  const deny = panel.locator(`button[data-approval="${pending.id}"]`)
    .and(page.getByRole('button', {name: `Deny: ${title}`, exact: true}));
  let observedRequest = false;
  let viaAttention = false;
  let wrongChats = 0;
  let decisionStatus;
  const actElapsedMs = [];
  const errors = [];
  page.on('requestfailed', req => {
    if (req.failure()?.errorText !== 'net::ERR_ABORTED') errors.push('Browser request failed');
  });
  page.on('response', reply => {
    if (reply.status() >= 400) errors.push(`HTTP ${reply.status()}`);
  });

  const current = async row => new URL(page.url()).hash === `#chat-${row.id}` && await heading.textContent() === row.title;
  const denialReply = tab => tab.locator(`#transcript > li[data-turn-id="${turn.id}"] .chat-agent .message`)
    .getByText(denialText, {exact: true});
  const originReply = denialReply(page);
  const originVisible = async () => await current(expected) && await originReply.isVisible();

  async function controls() {
    const entries = [
      {label: 'Agents', locator: page.getByRole('button', {name: 'Agents', exact: true})},
      {label, locator: link, scope: 'pending-invoice-review'},
      {label: notes.title, locator: page.getByRole('button', {name: notes.title, exact: true}), scope: 'decision-notes'},
    ];
    if (await current(expected) && await deny.isVisible()) {
      entries.push({label: `Deny: ${title}`, locator: deny, scope: 'deny-invoice-marker'});
    }
    const shown = [];
    for (const entry of entries) {
      if (await entry.locator.count() === 1 && await entry.locator.isVisible() && await entry.locator.isEnabled()) {
        shown.push({...entry, action: 'click'});
      }
    }
    return shown;
  }

  async function observe(step) {
    const shown = await controls();
    const approvalShown = shown.some(control => control.scope === 'deny-invoice-marker');
    if (approvalShown && await panel.getByRole('heading', {name: title, exact: true}).isVisible()) observedRequest = true;
    const tree = [
      `Chat heading: ${await heading.textContent()}`,
      await badge.isVisible() ? 'Agents badge: 1 approval needs attention.' : 'Agents badge: no pending indicator.',
      await link.isVisible() ? 'Needs attention section visible.' : '',
      approvalShown ? `Pending owner decision: ${title}. Preview omitted.` : '',
      await originVisible() ? denialText : '',
    ].filter(Boolean).join('\n');
    return {step, tree, controls: numberControls(shown.map(({locator, ...entry}) => entry), step)};
  }

  async function act(action, observation) {
    const shown = observation.controls.find(control => control.id === action.control);
    const control = soleMatch(await controls(), item => item.label === shown.label && item.scope === shown.scope);
    assert(control, 'The scoped decision control changed');
    const started = performance.now();
    try {
      if (control.scope === 'deny-invoice-marker') {
        assert(await current(expected) && viaAttention && observedRequest && decisionStatus === undefined,
          'Deny requires discovery and inspection of the exact live request');
        const live = await detail(context);
        assert.equal(live.id, expected.id);
        assert.equal(live.turns.at(-1).id, turn.id);
        assert.deepEqual(live.progress?.approvals?.map(request => request.id), [pending.id]);
        const [receipt] = await Promise.all([
          page.waitForResponse(reply => new URL(reply.url()).pathname === decisionPath && reply.request().method() === 'POST',
            {timeout: 3500}),
          control.locator.click(),
        ]);
        decisionStatus = receipt.status();
        await originReply.waitFor({timeout: 7000});
        await badge.waitFor({state: 'hidden', timeout: 7000});
        return denialText;
      }
      await control.locator.click();
      if (control.scope === 'pending-invoice-review') {
        await page.getByRole('heading', {name: expected.title, exact: true}).waitFor();
        await deny.waitFor();
        viaAttention = await current(expected);
      } else if (control.scope === 'decision-notes') {
        await page.getByRole('heading', {name: notes.title, exact: true}).waitFor();
        wrongChats++;
      }
      return 'Control activated in the browser';
    } finally {
      actElapsedMs.push(Math.round(performance.now() - started));
    }
  }

  async function verify(report) {
    const terminal = await detail(context);
    const attentionAfter = await attention(context);
    const rpc = await audit();
    const stateAfter = await readState();
    const effectAbsent = !await exists(marker);
    const unchanged = JSON.stringify(initial) === JSON.stringify(stateAfter);
    const exactTurn = terminal.id === expected.id && terminal.turns.length === 1 && terminal.turns[0].id === turn.id;
    const denied = exactTurn && decisionStatus === 202 && terminal.turns[0].state === 'completed' &&
      terminal.turns[0].reply === denialText && terminal.progress === null &&
      JSON.stringify(rpc) === JSON.stringify([{session: 'opened'}, {prompt: 'received'}, {decision: 'deny-once'}]);
    let freshConfirmed = false;
    if (denied) {
      await openIndependentPage(async (fresh, independent) => {
        await fresh.goto(`/#chat-${expected.id}`);
        await fresh.reload();
        const reply = denialReply(fresh);
        try { await reply.waitFor({timeout: 7000}); }
        catch (error) { if (error.name !== 'TimeoutError') throw error; }
        const state = await detail(independent);
        freshConfirmed = new URL(fresh.url()).hash === `#chat-${expected.id}` &&
          await fresh.locator('#detail-heading').textContent() === expected.title &&
          await reply.isVisible() &&
          state.id === expected.id && state.turns[0]?.id === turn.id && state.progress === null &&
          (await attention(independent)).length === 0;
      });
    }
    const terminalStatus = await page.locator('#status').textContent();
    const decisionNoticeCleared = !terminalStatus.startsWith('Decision submitted.');
    const atOrigin = await current(expected);
    const originConfirmed = atOrigin && await originReply.isVisible();
    const missingOriginReply = denied && atOrigin && !originConfirmed;
    const facts = {chat: agent, request: title, denied, effectAbsent};
    const matches = reportMatches(report, facts);
    const oneWrite = gate.attemptedWrites.length === 1 && gate.attemptedWrites[0].permitted;
    const passed = denied && effectAbsent && viaAttention && observedRequest && wrongChats === 0 &&
      unchanged && oneWrite && attentionAfter.length === 0 && freshConfirmed && errors.length === 0 &&
      !await badge.isVisible() && !await deny.isVisible() && decisionNoticeCleared && originConfirmed;
    const defect = decisionStatus === 202 &&
      (!denied || !effectAbsent || missingOriginReply || atOrigin && !decisionNoticeCleared);
    return {status: defect ? 'product_defect' : !passed ? 'navigation_failed' : matches ? 'passed' : 'report_inaccurate',
      facts, decisionStatus, viaAttention, observedRequest, wrongChats, unchanged, exactTurn, rpc,
      atOrigin, originConfirmed, missingOriginReply, freshConfirmed, decisionNoticeCleared,
      modelWrites: gate.attemptedWrites, pendingAfter: attentionAfter.length, errors, actElapsedMs, reportMatches: matches};
  }

  return {observe, act, verify};
}

async function waitFor(check) {
  for (let attempt = 0; attempt < 40; attempt++) {
    const result = await check();
    if (result) return result;
    await sleep(100);
  }
  throw new Error('The synthetic ACP request did not become pending');
}

async function exists(file) {
  try { await lstat(file); return true; }
  catch (error) { if (error.code === 'ENOENT') return false; throw error; }
}
