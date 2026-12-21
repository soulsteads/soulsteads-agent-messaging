import assert from 'node:assert/strict';
import {randomUUID} from 'node:crypto';
import {readFile} from 'node:fs/promises';
import {numberControls, reportMatches} from './plan.mjs';
import {semanticOption, soleMatch} from './replay.mjs';

const targetTitle = 'Invoice winter exception';
const similarTitle = 'Invoice winter exception draft';
const draftText = 'Check this with the billing team';
const listPath = '/api/conversations';

export function seedChatReturn(agents) {
  const row = (agent, title, scope, archived = true, revision = 1) =>
    ({scope, data: {id: randomUUID(), agent, title, revision, archived}});
  const direct = agents.map(agent => row(agent, agent, agent, false, agent === 'build' ? 49 : 1));
  const target = row('research', targetTitle, 'invoice-final', true, 49);
  const distractors = [
    row('research', similarTitle, 'invoice-draft'),
    row('build', 'Invoice summer exception', 'invoice-summer'),
    ...Array.from({length: 45}, (_, i) => row(agents[i % agents.length], `Archive ${i + 1}`, `archive-${i + 1}`)),
  ];
  const rows = [target, ...distractors, ...direct];
  const turns = [target, direct[0]].flatMap(({data, scope}) => Array.from({length: 48}, (_, i) => ({
    id: randomUUID(), conversation: data.id, state: 'completed', text: `${scope} entry ${i + 1}`,
    attachments: 0, reply: 'Synthetic journal entry', reply_truncated: false,
  })));
  return {rows, direct, target, turns};
}

export async function chatReturn({page, context, plan, seeded, journal, json, sanitize, openIndependentPage}) {
  const {direct, target, rows, turns} = seeded;
  const start = direct[0].data;
  const earlier = target.data;
  const heading = page.locator('#detail-heading');
  const composer = page.getByRole('textbox', {name: 'Message', exact: true});
  const status = page.locator('#conversation-results');
  const search = page.locator('#conversation-search');
  const targetControl = page.locator(`#conversations button[data-conversation="${earlier.id}"]`);
  const sidebar = page.getByRole('button', {name: 'Agents', exact: true});
  const archive = page.locator('#history > summary');
  const archiveRows = rows.filter(row => row.data.archived);
  const path = id => `${listPath}/${id}`;
  const fragment = id => `#chat-${id}`;
  const getRow = id => context.request.get(path(id), {timeout: 3500}).then(json);
  const stored = await readFile(journal, 'utf8');
  const overview = await json(await context.request.get(listPath));
  assert.equal(overview.length, archiveRows.length);
  assert(overview.some(row => row.id === earlier.id && row.title === targetTitle));
  const earlierService = await getRow(earlier.id);
  assert.equal(earlierService.id, earlier.id);
  const expectedTurns = turns.filter(turn => turn.conversation === earlier.id).slice(-24).map(turn => turn.id);
  assert.deepEqual(earlierService.turns.map(turn => turn.id), expectedTurns);
  await page.getByRole('heading', {name: start.title, exact: true}).waitFor();
  const requests = [];
  const actElapsedMs = [];
  const checks = [];
  const errors = [];
  let openedEntry = false;
  let historyForward = false;
  const searches = [];
  let searchAttempt;
  let reachedTarget = false;
  let searchedTarget;
  const targetSelections = [];
  let exactBack;
  let exactForward;
  let laterWarning = false;
  let triedReload = false;
  let reopenedByLink = false;
  let openedTarget = false;
  let openedEarlier = false;
  let wrongChats = 0;

  page.on('request', request => {
    if (!['GET', 'HEAD'].includes(request.method())) requests.push(request.method());
  });
  page.on('requestfailed', request => {
    if (request.failure()?.errorText !== 'net::ERR_ABORTED') errors.push('Browser request failed');
  });
  page.on('response', response => {
    if (response.status() >= 400) errors.push(`HTTP ${response.status()}`);
  });

  async function selected() {
    const url = new URL(page.url());
    const text = await heading.textContent();
    return rows.find(({data}) => url.hash === fragment(data.id) && text === data.title)?.scope ??
      (!url.hash && text === start.title ? 'legacy-build' : 'unverified');
  }

  async function visibleControls() {
    const scope = await selected();
    const list = page.locator('#conversations button[data-conversation]');
    const orderedIds = await list.evaluateAll(nodes => nodes.map(node => node.dataset.conversation));
    const visibleEarlier = orderedIds.map(id => archiveRows.find(row => row.data.id === id)).filter(Boolean).slice(0, 12);
    const candidates = [
      {label: 'Agents', locator: sidebar, action: 'click', role: 'button'},
      {label: 'Find chats', locator: search, action: 'fill', role: 'searchbox', choices: ['invoice winter exception', 'winter', '']},
      {label: 'Earlier chats', locator: archive, action: 'click', role: 'disclosure'},
      ...visibleEarlier.map(({scope, data}) => ({
        scope, label: `${data.title} · ${data.agent} (archived)`,
        locator: page.locator(`#conversations button[data-conversation="${data.id}"]`), action: 'click', role: 'button',
      })),
      {label: 'Message', locator: composer, action: 'fill', role: 'textbox', choices: [draftText, '']},
    ];
    const controls = [];
    for (const control of candidates) {
      const {locator, action, choices} = control;
      if (!plan.allow.includes(action) || await locator.count() !== 1 ||
          !await locator.isVisible() || !await locator.isEnabled()) continue;
      const ariaExpanded = await locator.getAttribute('aria-expanded');
      const expanded = control.label === 'Earlier chats' ? await locator.evaluate(node => node.parentElement.open) :
        ariaExpanded === null ? undefined : ariaExpanded === 'true';
      const title = await locator.getAttribute('title');
      const controlsGroup = await locator.getAttribute('aria-controls');
      controls.push({...control, ...(choices && {options: await fillOptions(locator, choices)}),
        ...(expanded !== undefined && {expanded}), ...(title && {title}), ...(controlsGroup && {controlsGroup})});
    }
    const browser = [];
    if (openedEntry && !historyForward) browser.push({label: 'Browser Back', action: 'back'});
    if (historyForward) browser.push({label: 'Browser Forward', action: 'forward'});
    browser.push({label: 'Browser Reload', action: 'reload'});
    for (const control of browser) if (plan.allow.includes(control.action)) controls.push({...control, scope, role: 'browser control'});
    return controls;
  }

  async function observe(step) {
    const available = await visibleControls();
    const tree = [
      `Chat heading: ${await heading.textContent()}`,
      await search.isVisible() && await status.isVisible() ? `Chat search result: ${await status.textContent()}` : '',
      `Message field: ${await composer.isVisible() ? (await composer.inputValue() || 'empty') : 'unavailable (read-only chat)'}`,
    ].filter(Boolean).join('\n');
    const completedReportAvailable = openedEarlier && checks.some(check => check.back) &&
      checks.some(check => check.forward) && triedReload;
    return {tree: sanitize(tree), controls: numberControls(available.map(({locator, choices, ...entry}) => entry), step),
      completedReportAvailable, step};
  }

  async function searchView(captureClick = false) {
    return page.evaluateHandle(({id, startHash, startTitle, captureClick}) => {
      const visible = element => {
        if (!element || getComputedStyle(element).visibility !== 'visible') return false;
        const {width, height} = element.getBoundingClientRect();
        return width > 0 && height > 0;
      };
      const read = () => {
        const field = document.querySelector('#conversation-search');
        const status = document.querySelector('#conversation-results');
        const panel = document.querySelector('#conversation-sidebar');
        const archive = panel?.querySelector('#history');
        const query = field?.value.trim() ?? '';
        const terms = query.toLowerCase().split(/\s+/).filter(Boolean);
        const archiveOpen = visible(archive) && archive.open;
        const offered = archiveOpen ? [...archive.querySelectorAll('#conversations button[data-conversation]')]
          .filter(visible) : [];
        const matches = button => {
          const title = button.querySelector('.row-title')?.textContent;
          const agent = button.querySelector('.row-agent')?.textContent.replace(/ \(archived\)$| · Read-only$/, '');
          return title && agent && terms.every(term => `${title} ${agent}`.toLowerCase().includes(term));
        };
        const exact = offered.find(button => button.dataset.conversation === id);
        return {
          documentStart: performance.timeOrigin,
          atOrigin: (location.hash === startHash || !location.hash) &&
            document.querySelector('#detail-heading')?.textContent === startTitle,
          searchVisible: visible(field),
          searchMode: panel?.classList.contains('is-searching') ?? false,
          query,
          result: visible(status) ? status.textContent.trim() : '',
          archiveOpen,
          archiveVisible: visible(archive),
          visibleEarlier: offered.length,
          allEarlierMatch: offered.every(matches),
          targetVisible: !!exact,
          targetEnabled: !!exact && !exact.matches(':disabled, [aria-disabled="true"]'),
        };
      };
      if (!captureClick) return {view: read()};
      // Read in the trusted click event before the row's handler closes the panel or changes chats.
      const receipt = {view: null, stop: () => document.removeEventListener('click', capture, true)};
      function capture(event) {
        if (!event.isTrusted || !event.target.closest(`#conversations button[data-conversation="${id}"]`)) return;
        receipt.view = read();
        receipt.stop();
      }
      document.addEventListener('click', capture, true);
      return receipt;
    }, {id: earlier.id, startHash: fragment(start.id), startTitle: start.title, captureClick});
  }

  function assessSearchView(view) {
    const targetLabel = `${earlier.title} ${earlier.agent}`.toLowerCase();
    const relevant = !!view.query && view.query.toLowerCase().split(/\s+/).every(term => targetLabel.includes(term));
    const agentOnly = /^(?:No agents match your search\.|\d+ of \d+ agents)$/i.test(view.result);
    const noResults = /^No chats(?: or agents)? match your search\.$/i.test(view.result);
    const count = /^\d+ direct, (\d+) earlier$/.exec(view.result);
    const earlierCount = count ? Number(count[1]) : null;
    const active = view.searchVisible && !!view.query;
    const matchingList = active && view.searchMode && view.archiveOpen && view.allEarlierMatch &&
      earlierCount > 0 && view.visibleEarlier <= earlierCount;
    const noEarlier = view.searchMode && !view.archiveVisible && (noResults || earlierCount === 0);
    const complete = matchingList && view.visibleEarlier === earlierCount;
    const settled = active && (agentOnly || noEarlier || complete);
    const targetOffered = matchingList && view.targetEnabled;
    // An exact row in a manual list is not offered. A disabled exact result is visible, so it is not an omission.
    const targetOmitted = settled && (agentOnly || !view.targetVisible);
    return {...view, relevant, settled, targetOffered, targetOmitted};
  }

  async function readSearchView() {
    const receipt = await searchView();
    try { return assessSearchView(await receipt.evaluate(value => value.view)); }
    finally { await receipt.dispose(); }
  }

  function sameSearchAttempt(view, attempt) {
    return !!attempt && view.documentStart === attempt.documentStart && view.query === attempt.query;
  }

  async function recordSearch(step) {
    const attempt = await readSearchView();
    if (!attempt.query) return;
    searchAttempt = {...attempt, step};
    if (attempt.relevant && !attempt.targetVisible) {
      // Allow the exact result to render before treating its absence as evidence.
      try { await targetControl.waitFor({state: 'visible', timeout: 1500}); }
      catch (error) { if (error.name !== 'TimeoutError') throw error; }
    }
    const view = await readSearchView();
    searches.push({...view, step, sameAttempt: sameSearchAttempt(view, attempt)});
  }

  async function act(action, observation) {
    const shown = observation.controls.find(control => control.id === action.control);
    const control = soleMatch(await visibleControls(), present => present.label === shown.label &&
      present.action === shown.action && present.scope === shown.scope);
    assert(control, 'The scoped control changed');
    const started = performance.now();
    try {
      if (action.action === 'fill') {
        const expected = soleMatch(shown.options, option => option.id === action.option);
        const option = semanticOption(control.options, expected);
        assert(option, 'The displayed text choice changed');
        if (control.label === 'Find chats') searchAttempt = undefined;
        await control.locator.fill(option.value);
        if (control.label === 'Find chats') await recordSearch(observation.step);
        return {message: 'Text entered in the visible field', selectedOption: {label: option.label, value: option.value}};
      }
      if (action.action === 'click') {
        const receipt = control.scope === 'invoice-final' ? await searchView(true) : null;
        let selection;
        try {
          await control.locator.click();
          const view = await receipt?.evaluate(value => value.view);
          if (view) {
            selection = {...assessSearchView(view), step: observation.step, attemptStep: searchAttempt?.step,
              sameAttempt: sameSearchAttempt(view, searchAttempt)};
            targetSelections.push(selection);
          }
        } finally {
          if (receipt) {
            await receipt.evaluate(value => value.stop());
            await receipt.dispose();
          }
        }
        if (control.scope) {
          const {data} = rows.find(row => row.scope === control.scope);
          await page.getByRole('heading', {name: data.title, exact: true}).waitFor();
          openedEarlier = true;
          openedEntry = true;
          historyForward = false;
          if (data.id !== earlier.id) wrongChats++;
          else {
            openedTarget = await verifyTarget();
            reachedTarget ||= openedTarget;
            searchedTarget = selection?.sameAttempt && selection.atOrigin && selection.relevant &&
              selection.targetOffered && openedTarget ? {query: selection.query, step: selection.step} : undefined;
            exactBack = exactForward = undefined;
            laterWarning = false;
          }
        }
        return 'Control activated in the browser';
      }
      if (action.action === 'back') {
        const fromTarget = await selected() === 'invoice-final';
        await page.goBack({waitUntil: 'commit', timeout: 3500});
        await page.getByRole('heading', {name: start.title, exact: true}).waitFor();
        historyForward = true;
        const toBuild = await selected() === 'build';
        const draftRestored = toBuild && await composer.inputValue() === draftText;
        const focusRestored = toBuild && await composer.evaluate(node => node === document.activeElement);
        const check = {back: true, fromTarget, toBuild, draftPreserved: draftRestored, focusRestored};
        checks.push(check);
        exactBack = openedTarget && fromTarget && draftRestored && focusRestored ? check : undefined;
        exactForward = undefined;
        return draftRestored ? 'Back returned to the original chat with the unsent draft' : 'Back did not restore the exact draft';
      }
      if (action.action === 'forward') {
        const fromBuild = await selected() === 'build';
        await page.goForward({waitUntil: 'commit', timeout: 3500});
        historyForward = false;
        await page.getByRole('heading', {name: earlier.title, exact: true}).waitFor();
        const targetReopened = await verifyTarget();
        const check = {forward: true, fromBuild, exactEarlierChat: targetReopened};
        checks.push(check);
        exactForward = exactBack && fromBuild && targetReopened ? check : undefined;
        return 'Forward reopened the displayed chat';
      }
      // The page-session draft is intentionally kept. A fresh link is reloaded independently below.
      const beforeReload = await selected();
      let warningShown = false;
      const dismiss = async dialog => {
        warningShown = dialog.type() === 'beforeunload';
        await dialog.dismiss();
      };
      page.once('dialog', dismiss);
      try { await page.reload({waitUntil: 'commit', timeout: 1200}); }
      catch (error) {
        if (!warningShown || (error.name !== 'TimeoutError' && !String(error).includes('ERR_ABORTED'))) throw error;
      }
      finally { page.off('dialog', dismiss); }
      if (!warningShown) await page.locator('#workspace').waitFor({state: 'visible'});
      const sameChat = (await selected()) === 'invoice-final';
      triedReload = true;
      const onTarget = beforeReload === 'invoice-final' && sameChat;
      const afterReturn = !!exactForward;
      checks.push({reload: true, warningShown, exactEarlierChat: onTarget, afterReturn});
      if (warningShown && onTarget && afterReturn) laterWarning = true;
      return warningShown ? 'Browser showed an unsent-draft warning. Reload was cancelled.' : 'Browser reloaded without a draft warning';
    } finally {
      actElapsedMs.push(Math.round(performance.now() - started));
    }
  }

  async function verifyTarget() {
    const shownTurns = await page.locator('#transcript > li[data-turn-id]').evaluateAll(nodes => nodes.map(node => node.dataset.turnId));
    return await selected() === 'invoice-final' && !await composer.isVisible() &&
      JSON.stringify(shownTurns) === JSON.stringify(expectedTurns);
  }

  async function verify(report) {
    let terminalSearch;
    if (searchAttempt) {
      let archiveConfirmed = false;
      if (!reachedTarget && searchAttempt.relevant && searchAttempt.atOrigin) {
        try {
          const row = await getRow(earlier.id);
          archiveConfirmed = row.id === earlier.id && row.title === earlier.title && row.archived === true &&
            JSON.stringify(row.turns.map(turn => turn.id)) === JSON.stringify(expectedTurns);
        } catch {
          errors.push('Search verification could not reread the exact earlier chat');
        }
      }
      // Read the original page before any verifier navigation. A fill receipt is historical evidence.
      const view = await readSearchView();
      terminalSearch = {...view, attemptStep: searchAttempt.step, archiveConfirmed,
        sameAttempt: sameSearchAttempt(view, searchAttempt)};
    }
    let finalOriginDraft = false;
    if (openedTarget && await selected() === 'invoice-final') {
      try {
        await page.goBack({waitUntil: 'commit', timeout: 3500});
        await page.getByRole('heading', {name: start.title, exact: true}).waitFor();
        finalOriginDraft = await selected() === 'build' && await composer.isVisible() &&
          await composer.inputValue() === draftText;
        await page.goForward({waitUntil: 'commit', timeout: 3500});
        await page.getByRole('heading', {name: earlier.title, exact: true}).waitFor();
        if (!await verifyTarget()) errors.push('Final browser readback did not restore the exact earlier transcript');
      } catch {
        errors.push('Final browser readback did not inspect both original chats');
      }
    }
    if (openedTarget) {
      try {
        await openIndependentPage(async fresh => {
          await fresh.goto(`/${fragment(earlier.id)}`);
          // A fragment-only URL change does not exercise document reload.
          await fresh.reload();
          await fresh.getByRole('heading', {name: earlier.title, exact: true}).waitFor();
          const shownTurns = await fresh.locator('#transcript > li[data-turn-id]').evaluateAll(nodes => nodes.map(node => node.dataset.turnId));
          reopenedByLink = new URL(fresh.url()).hash === fragment(earlier.id) && !await fresh.locator('#message').isVisible() &&
            JSON.stringify(shownTurns) === JSON.stringify(expectedTurns);
        });
      } catch {
        errors.push('Independent reload did not reopen the exact earlier chat');
      }
    }
    const untouched = stored === await readFile(journal, 'utf8') && requests.length === 0;
    const draftPreserved = !!exactBack && finalOriginDraft;
    const facts = {earlierChat: targetTitle, draftPreserved, reloadWarning: laterWarning};
    const defect = !reachedTarget && untouched && errors.length === 0 && terminalSearch?.sameAttempt && terminalSearch.atOrigin &&
      terminalSearch.relevant && terminalSearch.archiveConfirmed && terminalSearch.targetOmitted;
    const passed = searchedTarget && openedTarget && exactForward && draftPreserved && laterWarning &&
      reopenedByLink && untouched && wrongChats === 0 && errors.length === 0;
    const matches = reportMatches(report, facts);
    return {status: defect ? 'product_defect' : !passed ? 'navigation_failed' : matches ? 'passed' : 'report_inaccurate',
      facts, searches, terminalSearch, targetSelections, searchedTarget, checks, openedTarget, reachedTarget, finalOriginDraft, reopenedByLink,
      untouched, wrongChats, errors,
      browserMutations: requests,
      earlierChatCount: overview.length, earlierTurnCount: expectedTurns.length, actElapsedMs, reportMatches: matches};
  }

  return {observe, act, verify};
}

async function fillOptions(locator, choices) {
  const selected = await locator.inputValue();
  return choices.map((value, index) => ({id: index + 1, label: value || 'Clear field', value, selected: value === selected}));
}
