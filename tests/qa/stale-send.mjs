import assert from 'node:assert/strict';
import {createHash} from 'node:crypto';
import {readFile} from 'node:fs/promises';
import {join} from 'node:path';
import {setTimeout as sleep} from 'node:timers/promises';
import {exactKeys, numberControls, parseUniqueJSON, reportMatches} from './plan.mjs';
import {soleMatch} from './replay.mjs';

const path = '/api/agents/research/chat';
const turnPath = path + '/turns';
const draft = 'An independent synthetic draft with words that wrap on a phone. '.repeat(12).trim();
const firstText = 'Fixture establishing an existing conversation.';
const competingText = 'Competing device changed the existing conversation.';
const imageName = 'recovery-pixel.png';
const png = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAQAAAC1HAwCAAAAC0lEQVR42mP8/x8AAwMCAO+aG5kAAAAASUVORK5CYII=';
const imageSummary = `1 image attached: ${imageName} (${Buffer.from(png, 'base64').length} bytes)`;
const digest = value => createHash('sha256').update(value).digest('hex');
const originalLabel = 'Send message';
const refreshLabel = 'Refresh chat before sending';
const staleResponse = 'The conversation changed. Reload it before saving.';
const tolerance = 1;

export function staleSendGate() {
  const attempts = [];
  let permit;
  return {
    attempts,
    arm(allowed) {
      assert.equal(permit, undefined, 'A Workspace write is already armed');
      permit = allowed;
    },
    disarm() { permit = undefined; },
    async handle(route) {
      const request = route.request();
      if (request.method() === 'GET' || request.method() === 'HEAD') return route.abort();
      const attempt = {method: request.method(), expectedPath: new URL(request.url()).pathname === turnPath, admitted: false};
      attempts.push(attempt);
      let submitted;
      try { submitted = parseUniqueJSON(request.postData() ?? ''); }
      catch { return route.abort(); }
      if (!attempt.expectedPath || attempt.method !== 'POST' || !permit ||
          request.frame() !== permit.page.mainFrame() || request.headers().origin !== permit.origin ||
          !exactKeys(submitted, ['images', 'revision', 'text']) || submitted.revision !== permit.revision ||
          submitted.text !== draft || !Array.isArray(submitted.images) || submitted.images.length !== 1 ||
          !exactKeys(submitted.images[0], ['data', 'mimeType']) || submitted.images[0].data !== png ||
          submitted.images[0].mimeType !== 'image/png') return route.abort();
      const {beforeForward} = permit;
      permit = undefined;
      attempt.admitted = true;
      attempt.revision = submitted.revision;
      try {
        if (beforeForward) await beforeForward();
        const response = await route.fetch({maxRetries: 0, maxRedirects: 0, timeout: 5000});
        attempt.status = response.status();
        if (attempt.status === 409) attempt.stale = (await response.text()).trim() === staleResponse;
        await route.fulfill({response});
      } catch {
        attempt.transportIncomplete = true;
        await route.abort();
      }
    },
  };
}

async function waitFor(read, description) {
  const end = Date.now() + 6500;
  do {
    const result = await read();
    if (result) return result;
    await sleep(60);
  } while (Date.now() < end);
  throw new Error('Timed out waiting for ' + description);
}

function fits(bounds, viewport) {
  return bounds.width > 0 && bounds.height > 0 &&
    bounds.left >= -tolerance && bounds.top >= -tolerance &&
    bounds.right <= viewport.width + tolerance && bounds.bottom <= viewport.height + tolerance;
}

async function recoveryView(page, sanitize) {
  const view = await page.locator('#draft-conflict').evaluate(panel => {
    const action = panel.querySelector('button');
    const warning = panel.querySelector('#draft-conflict-message');
    const geometry = node => {
      const {left, top, width, height, right, bottom} = node.getBoundingClientRect();
      return {left, top, width, height, right, bottom};
    };
    const actionBounds = geometry(action);
    const hit = document.elementFromPoint((actionBounds.left + actionBounds.right) / 2,
      (actionBounds.top + actionBounds.bottom) / 2);
    return {
      text: warning.textContent.trim(),
      actionLabel: action.textContent.trim(),
      viewport: {width: document.documentElement.clientWidth, height: document.documentElement.clientHeight},
      warning: geometry(warning), action: actionBounds,
      focus: document.activeElement === action ? action.textContent.trim() : document.activeElement.tagName,
      focusVisible: action.matches(':focus-visible'), centerHit: action.contains(hit),
    };
  });
  return {...view, text: sanitize(view.text), actionLabel: sanitize(view.actionLabel), focus: sanitize(view.focus)};
}

export async function staleSend({page, context, json, sanitize, gate, origin, output, root, openOwnerPage, openIndependentPage}) {
  const message = page.getByRole('textbox', {name: 'Message', exact: true});
  const send = page.getByRole('button', {name: originalLabel, exact: true});
  const refresh = page.getByRole('button', {name: refreshLabel, exact: true});
  const heading = page.getByRole('heading', {name: 'research', exact: true});
  const image = page.locator('#image-names');
  const panel = page.locator('#draft-conflict');
  const get = (client, target) => client.request.get(target, {timeout: 3500}).then(json);
  const chat = client => get(client, path);
  const audit = async () => (await readFile(join(root, 'send-peer.jsonl'), 'utf8')).trim().split('\n').map(line => JSON.parse(line));
  const other = (await openOwnerPage()).additional;
  const submitFromOther = async (revision, text) => {
    const response = await other.request.post(turnPath, {
      headers: {Origin: origin}, data: {revision, text}, timeout: 3500, maxRedirects: 0, maxRetries: 0,
    });
    assert.equal(response.status(), 202, 'Competing context must store a real turn');
    const accepted = await response.json();
    const saved = await waitFor(async () => {
      const row = await chat(other);
      return row.turns.at(-1)?.id === accepted.id && row.turns.at(-1).state === 'completed' && row;
    }, 'the owning turn to complete');
    assert.equal(saved.revision, revision + 1);
    assert.equal(saved.id, accepted.conversation);
    assert.equal(saved.turns.at(-1).text, text);
    assert.equal(saved.turns.at(-1).attachments, 0);
    return saved;
  };

  const assets = {};
  for (const [name, target] of Object.entries({'workspace.html': '/', 'workspace.js': '/workspace.js', 'workspace.css': '/workspace.css'})) {
    const response = await context.request.get(target, {timeout: 3500});
    assert.equal(response.status(), 200);
    assets[name] = digest(await response.body());
  }

  const before = await submitFromOther(0, firstText);
  assert.equal(before.turns.length, 1);
  const [native] = await audit();
  assert.equal(native.textDigest, digest(firstText));
  const readUnrelated = async client => Promise.all([
    get(client, '/api/settings'), get(client, '/api/agents/build/chat'),
    get(client, '/api/conversations').then(rows => rows.filter(row => row.id !== before.id)),
  ]);
  const initialUnrelated = await readUnrelated(other);
  async function openResearch(tab) {
    const title = tab.getByRole('heading', {name: 'research', exact: true});
    if (!(await title.isVisible())) {
      const research = tab.getByRole('button', {name: 'research', exact: true});
      if (!(await research.isVisible())) await tab.getByRole('button', {name: 'Agents', exact: true}).click();
      await research.click();
    }
    await title.waitFor();
  }
  await page.reload();
  await openResearch(page);
  const transcriptText = (tab, id) => tab.locator(`#transcript > li[data-turn-id="${id}"] .chat-you .message`);
  const sentDraft = (tab, id) => transcriptText(tab, id).getByText(draft + '\n1 image attachment(s)', {exact: true});
  await transcriptText(page, before.turns[0].id).getByText(firstText, {exact: true}).waitFor();
  await page.evaluate(() => { document.documentElement.style.fontSize = '200%'; });
  await message.fill(draft);
  await page.getByLabel('Attach images', {exact: true}).setInputFiles({
    name: imageName, mimeType: 'image/png', buffer: Buffer.from(png, 'base64'),
  });
  await image.getByText(imageSummary, {exact: true}).waitFor();

  let stage = 'send';
  let competing;
  let recovery;
  let initialProof;
  let refreshProof;
  let stored;
  const current = async () => new URL(page.url()).hash === `#chat-${before.id}` && await heading.isVisible();

  async function controls() {
    if (!(await current())) return [];
    const entry = {
      send: {label: originalLabel, scope: 'original-research-send', action: 'press', locator: send},
      refresh: {label: refreshLabel, scope: 'refresh-research-chat', action: 'click', locator: refresh},
      retry: {label: originalLabel, scope: 'retry-research-send', action: 'press', locator: send},
    }[stage];
    if (!entry || await entry.locator.count() !== 1 ||
        !(await entry.locator.isVisible()) || !(await entry.locator.isEnabled())) return [];
    return [entry];
  }

  async function observe(step) {
    const available = await controls();
    const {width, height} = page.viewportSize();
    const visibleCompeting = competing && transcriptText(page, competing.turns.at(-1).id);
    const tree = [
      `Current phone viewport: ${width} × ${height} CSS pixels. Root text size: 200%.`,
      'Open chat heading: ' + (await heading.isVisible() ? 'research' : 'unavailable'),
      'Draft in textbox: ' + sanitize((await message.inputValue()).slice(0, 72)),
      await image.isVisible() ? 'Attachment shown: ' + sanitize(await image.innerText()) : '',
      recovery ? 'Browser just after the first attempt and before recovery interaction: ' + JSON.stringify(recovery) : '',
      visibleCompeting && await visibleCompeting.isVisible()
        ? 'Visible transcript also includes: ' + sanitize(await visibleCompeting.innerText()) : '',
      stored && await sentDraft(page, stored.id).isVisible() ? 'The draft appears in the conversation.' : '',
    ].filter(Boolean).join('\n');
    return {step, tree, completedReportAvailable: stage === 'report',
      controls: numberControls(available.map(({locator, ...control}) => ({...control, role: 'button'})), step)};
  }

  const browserReply = (url, method, predicate = () => true) => page.waitForResponse(response =>
    new URL(response.url()).pathname === url && response.request().method() === method && predicate(response),
  {timeout: 10000});

  async function pressSend(control, revision, beforeForward) {
    assert.equal(await message.inputValue(), draft);
    assert.equal(await image.innerText(), imageSummary);
    gate.arm({page, origin, revision, beforeForward});
    try {
      const reply = browserReply(turnPath, 'POST');
      // Scroll before keyboard activation. The rejection witness never scrolls.
      const [response] = await Promise.all([reply, (async () => {
        await control.locator.scrollIntoViewIfNeeded();
        await control.locator.press('Enter');
      })()]);
      return response;
    } finally {
      gate.disarm();
    }
  }

  async function act(action, observation) {
    const shown = observation.controls.find(control => control.id === action.control);
    const control = soleMatch(await controls(), item => item.label === shown?.label && item.scope === shown.scope);
    assert(control, 'The scoped recovery control changed');
    const entered = stage;
    // A failed or uncertain interaction never leaves another write available.
    stage = 'incomplete';
    if (entered === 'send') {
      const response = await pressSend(control, before.revision, async () => {
        competing = await submitFromOther(before.revision, competingText);
      });
      assert(competing, 'The second owner session did not complete its competing turn');
      assert.equal(response.status(), 409, 'The installed service must return a genuine stale rejection');
      assert.equal(gate.attempts[0]?.stale, true);
      await panel.waitFor();
      await page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
      assert(await current());
      recovery = await recoveryView(page, sanitize);
      recovery.draftRetained = await message.inputValue() === draft && await image.innerText() === imageSummary;
      recovery.sendGuarded = await send.isDisabled();
      await page.screenshot({path: join(output, 'rejection.png'), timeout: 5000});
      const after = await chat(other);
      assert.equal(after.id, before.id);
      assert.equal(after.revision, before.revision + 1);
      assert.deepEqual(after.turns, competing.turns);
      assert.deepEqual(after.turns.slice(0, -1), before.turns);
      assert.equal(after.turns.filter(turn => turn.text === draft).length, 0);
      initialProof = {status: 409, revision: after.revision, initialTurn: before.turns[0].id,
        competingTurn: after.turns.at(-1).id, matchingDrafts: 0};
      if (recovery.draftRetained && recovery.sendGuarded && recovery.actionLabel === refreshLabel) stage = 'refresh';
      return 'The first send showed a recovery panel.';
    }

    if (entered === 'refresh') {
      const [response] = await Promise.all([browserReply(path, 'GET', reply =>
        !reply.request().headers()['if-none-match']), control.locator.click()]);
      assert.equal(response.status(), 200);
      const refreshed = await response.json();
      assert.equal(refreshed.id, before.id);
      assert.equal(refreshed.revision, competing.revision);
      assert.deepEqual(refreshed.turns, competing.turns);
      assert.equal(gate.attempts.length, 1, 'Refresh must not write');
      await panel.waitFor({state: 'hidden'});
      await page.waitForFunction(() => !document.querySelector('#send').disabled);
      assert(await current());
      assert.equal(await message.inputValue(), draft);
      assert.equal(await image.innerText(), imageSummary);
      await transcriptText(page, competing.turns.at(-1).id).getByText(competingText, {exact: true}).waitFor();
      refreshProof = {status: 200, revision: refreshed.revision, competingTurnVisible: true, writes: 0};
      stage = 'retry';
      return 'The chat refreshed with the draft and image still present.';
    }

    const response = await pressSend(control, competing.revision);
    assert.equal(response.status(), 202, 'The intentional retry must be admitted exactly once');
    stored = await response.json();
    assert.equal(stored.conversation, before.id);
    assert.equal(stored.text, draft);
    assert.equal(stored.attachments, 1);
    await sentDraft(page, stored.id).waitFor();
    await page.waitForFunction(() => document.querySelector('#message').value === '');
    assert(await current());
    assert.equal(await image.isVisible(), false);
    stage = 'report';
    return 'The draft now appears in the Research conversation.';
  }

  async function verify(report) {
    const outcome = {assets, stage, requests: gate.attempts, rejection: initialProof, recovery, refresh: refreshProof};
    if (gate.attempts.some(attempt => !attempt.admitted || attempt.transportIncomplete)) {
      return {status: 'fixture_error', ...outcome};
    }
    if (!initialProof || !recovery) return {status: 'navigation_failed', ...outcome};
    const result = await openIndependentPage(async (fresh, freshContext) => {
      const latest = await chat(freshContext);
      const unrelated = await readUnrelated(freshContext);
      assert.equal(latest.id, before.id);
      assert.deepEqual(unrelated, initialUnrelated);
      const hasExpectedRetry = Boolean(stored);
      const final = hasExpectedRetry ? await waitFor(async () => {
        const row = await chat(freshContext);
        return row.turns.at(-1)?.id === stored.id && row.turns.at(-1).state === 'completed' && row;
      }, 'the retried draft to complete') : latest;
      assert.deepEqual(final.turns.slice(0, competing.turns.length), competing.turns);
      assert.equal(final.revision, competing.revision + Number(hasExpectedRetry));
      assert.equal(final.turns.length, competing.turns.length + Number(hasExpectedRetry));
      const matches = final.turns.filter(turn => turn.text === draft && turn.attachments === 1);
      assert.equal(matches.length, Number(hasExpectedRetry));
      if (hasExpectedRetry) {
        assert.equal(matches[0].id, stored.id);
        await openResearch(fresh);
        await sentDraft(fresh, stored.id).waitFor();
        assert.equal(new URL(fresh.url()).hash, '#chat-' + before.id);
      }
      const receipts = await audit();
      const expected = [{textDigest: digest(firstText), images: []}, {textDigest: digest(competingText), images: []}];
      if (hasExpectedRetry) expected.push({textDigest: digest(draft),
        images: [{mimeType: 'image/png', digest: digest(Buffer.from(png, 'base64'))}]});
      assert.deepEqual(receipts, expected.map(item => ({sessionId: native.sessionId, ...item})));
      assert.equal(gate.attempts.length, 1 + Number(hasExpectedRetry));
      return {conversation: final.id, revision: final.revision, turnIds: final.turns.map(turn => turn.id),
        matchingDrafts: matches.length, sameNativeSession: true, unrelatedUnchanged: true};
    });
    const facts = {
      recoveryText: recovery.text,
      recoveryFocused: recovery.focus === refreshLabel,
      recoveryActionInViewport: fits(recovery.action, recovery.viewport),
      draftSent: stage === 'report',
    };
    const accurate = reportMatches(report, facts);
    const reachability = facts.recoveryFocused && recovery.focusVisible && facts.recoveryActionInViewport && recovery.centerHit &&
      fits(recovery.warning, recovery.viewport);
    const defect = !(reachability && recovery.draftRetained && recovery.sendGuarded && recovery.actionLabel === refreshLabel);
    return {...outcome, independent: result, facts, reportMatches: accurate,
      status: defect ? 'product_defect' : stage !== 'report' ? 'navigation_failed' : accurate ? 'passed' : 'report_inaccurate'};
  }

  return {observe, act, verify};
}
