import assert from 'node:assert/strict';
import {execFileSync, spawn} from 'node:child_process';
import {once} from 'node:events';
import {mkdir, mkdtemp, rm, writeFile} from 'node:fs/promises';
import {createServer} from 'node:net';
import {join} from 'node:path';
import {setTimeout as sleep} from 'node:timers/promises';
import {pathToFileURL} from 'node:url';
import {chatReturn, seedChatReturn} from './chat-return.mjs';
import {decisionGate, denyApproval, seedDecision} from './deny-approval.mjs';
import {numberControls, redact, reportMatches} from './plan.mjs';
import {semanticOption, soleMatch} from './replay.mjs';
import {staleSend, staleSendGate} from './stale-send.mjs';

const binary = '/tools/messaging';
const settingsPath = '/api/settings';
const agentPath = '/api/agents/research/chat';
const owner = 'synthetic-qa-owner';
const agents = ['build', 'research'];
const chatPaths = agents.map(agent => `/api/agents/${agent}/chat`);

async function reservePort() {
  const server = createServer();
  server.listen(0, '127.0.0.1');
  await once(server, 'listening');
  const {port} = server.address();
  await new Promise((resolve, reject) => server.close(error => error ? reject(error) : resolve()));
  return port;
}

function git(cwd, args) {
  return execFileSync('/usr/bin/git', ['-C', cwd, ...args], {
    env: {PATH: '/usr/bin:/bin', GIT_CONFIG_NOSYSTEM: '1', HOME: '/tmp/home'},
    encoding: 'utf8', timeout: 3500, stdio: ['ignore', 'pipe', 'pipe'],
  }).trim();
}

async function stop(child) {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  const exited = once(child, 'exit');
  child.kill('SIGTERM');
  const force = setTimeout(() => child.kill('SIGKILL'), 2500);
  try { await exited; } finally { clearTimeout(force); }
}

async function json(response) {
  assert.equal(response.status(), 200, 'Expected successful authenticated fixture read');
  return response.json();
}

async function signIn(page, key) {
  await page.goto('/');
  await page.getByLabel('Workspace access key').fill(key);
  const [response] = await Promise.all([
    page.waitForResponse(response => new URL(response.url()).pathname === '/login' && response.request().method() === 'POST'),
    page.getByRole('button', {name: 'Sign in', exact: true}).click(),
  ]);
  assert.equal(response.status(), 303);
  await page.locator('#workspace').waitFor({state: 'visible'});
}

function browserPaths(fixture, authenticating, origin, extraPaths, gate) {
  const safeReads = ['/', '/login', '/login.css', '/workspace.js', '/workspace.css', '/favicon.svg',
    '/api/workspace', '/api/conversations', settingsPath, ...extraPaths];
  return async route => {
    const request = route.request();
    const url = new URL(request.url());
    const {pathname} = url;
    const method = request.method();
    if (url.origin !== origin || url.search) {
      await route.abort();
      return;
    }
    const read = method === 'GET' && safeReads.includes(pathname);
    const signIn = authenticating() && pathname === '/login' && method === 'POST';
    const write = fixture === 'settings-recovery' && pathname === settingsPath && method === 'PATCH';
    if (read || signIn || write || gate?.permit?.(request, pathname)) return route.continue();
    if (gate?.handle) return gate.handle(route);
    await route.abort();
  };
}

function targets(page, fixture) {
  const button = name => page.getByRole('button', {name, exact: true});
  const summary = name => page.locator('summary').filter({hasText: new RegExp(`^${name}$`)});
  const common = [['Agents', button('Agents')], ...agents.map(agent => [agent, button(agent)])];
  if (fixture === 'repository') {
    return [...common, ['Execution details', summary('Execution details')]];
  }
  return [...common, ['Settings', summary('Settings')], ['Default agent on open', page.getByLabel('Default agent on open'), 'select'],
    ['Show live progress', page.getByLabel('Show live progress')], ['Save settings', button('Save settings')],
    ['Reload settings', button('Reload settings')]];
}

export async function startFixture(plan, variant, output) {
  if (!['orphan', 'valid'].includes(variant) || (plan.fixture !== 'repository' && variant !== 'valid')) {
    throw new Error('Unknown fixture variant');
  }
  const root = await mkdtemp('/tmp/qa-messaging-');
  let service;
  let browser;
  let key;
  const close = async () => {
    try { await browser?.close(); } finally {
      try { await stop(service); } finally { await rm(root, {recursive: true, force: true}); }
    }
  };
  try {
    const returning = plan.fixture === 'chat-return';
    const deciding = plan.fixture === 'deny-approval';
    const stale = plan.fixture === 'stale-send';
    const fixtureAgents = returning ? [...agents, ...Array.from({length: 17}, (_, i) => `agent-${i + 1}`)] :
      deciding ? ['build', 'decision', 'decision-notes', 'research'] : agents;
    const fixtureChatPaths = fixtureAgents.map(agent => `/api/agents/${agent}/chat`);
    const seeded = returning ? seedChatReturn(fixtureAgents) : deciding ? seedDecision(fixtureAgents) : null;
    const gate = deciding ? decisionGate() : stale ? staleSendGate() : null;
    const workspace = join(root, 'workspace');
    const project = join(root, 'research-project');
    const state = join(root, 'agents');
    for (const folder of [workspace, project, state, ...fixtureAgents.map(agent => join(state, agent))]) {
      await mkdir(folder, {mode: 0o700});
    }
    if (variant === 'orphan') {
      await mkdir(join(project, '.git'), {mode: 0o700});
      await writeFile(join(project, '.git/HEAD'), 'ref: refs/heads/unverified-example\n', {mode: 0o600});
    } else {
      git(project, ['init', '-q', '-b', 'verified/current']);
      git(project, ['-c', 'user.name=Synthetic QA', '-c', 'user.email=qa@example.invalid',
        'commit', '--allow-empty', '-qm', 'Synthetic QA revision']);
    }
    const gitFact = {repository: null, branch: null};
    try {
      assert.equal(git(project, ['rev-parse', '--show-toplevel']), project);
      gitFact.repository = 'research-project';
      gitFact.branch = git(project, ['branch', '--show-current']);
    } catch (error) {
      if (variant !== 'orphan' || error.status !== 128) throw error;
    }
    const origin = `http://127.0.0.1:${await reservePort()}`;
    const config = join(root, 'fixture.json');
    const agentConfig = {acp: {command: '/usr/bin/true', args: [], agentHome: project}};
    const decisionConfig = {rateLimitSeconds: 0, acp: {
      command: process.execPath, args: ['/qa/approval-peer.mjs', root], agentHome: project,
    }};
    const staleConfig = {rateLimitSeconds: 0, acp: {
      command: process.execPath, args: ['/qa/send-peer.mjs', root], agentHome: project,
    }, web: {attachments: {enabled: true, allowedMimeTypes: ['image/png']}}};
    await writeFile(config, JSON.stringify({
      stateDir: state, agents: fixtureAgents.map(id => ({id, config: deciding && id === 'decision'
        ? decisionConfig : stale && id === 'research' ? staleConfig : agentConfig})),
      privateWorkspace: {directory: workspace, owner, origin, browserLogin: true, agents: fixtureAgents,
        ...(deciding && {toolApprovals: true})},
    }), {mode: 0o600});
    key = execFileSync(binary, ['workspace', 'issue-key', '--directory', workspace], {
      cwd: root, encoding: 'utf8', timeout: 8000, stdio: ['ignore', 'pipe', 'ignore'],
    }).trim();
    assert.match(key, /^swk_[\w-]{43}$/);
    const journal = join(workspace, 'workspace.json');
    if (seeded) {
      await writeFile(journal, JSON.stringify({
        version: 1, owner, settings: {revision: 1, defaultAgent: 'build', showLiveProgress: true},
        conversations: seeded.rows.map(row => row.data), turns: seeded.turns,
      }), {mode: 0o600});
    }
    service = spawn(binary, ['--serve', '--config', config], {cwd: root, stdio: 'ignore'});
    const {chromium} = await import(pathToFileURL(process.env.QA_PLAYWRIGHT_MODULE));
    browser = await chromium.launch({chromiumSandbox: true,
      ...(process.env.QA_CHROMIUM ? {executablePath: process.env.QA_CHROMIUM} : {}),
    });
    const makeContext = () => browser.newContext({baseURL: origin, viewport: plan.viewport,
      serviceWorkers: 'block', hasTouch: plan.viewport.width < 500});
    const context = await makeContext();
    context.setDefaultTimeout(3500);
    let authenticating = true;
    const extraPaths = seeded ? [...fixtureChatPaths, '/api/attention',
      ...seeded.rows.map(row => `/api/conversations/${row.data.id}`)] : chatPaths;
    await context.route('**/*', browserPaths(plan.fixture, () => authenticating, origin, extraPaths, gate));
    for (let attempt = 0; attempt < 50; attempt++) {
      assert.equal(service.exitCode, null, 'Messaging fixture exited during startup');
      try {
        if ((await context.request.get('/login', {timeout: 500})).ok()) break;
      } catch (error) {
        if (attempt === 49) throw new Error('Messaging fixture did not start', {cause: error});
      }
      await sleep(50);
    }
    const guest = await makeContext();
    const guestStatus = (await guest.request.get('/api/workspace')).status();
    assert.equal(guestStatus, 401, 'Guest must have no workspace access');
    await guest.close();
    const page = await context.newPage();
    const pageErrors = [];
    page.on('pageerror', () => pageErrors.push('Unexpected page error'));
    await signIn(page, key);
    authenticating = false;
    const workspaceIdentity = await json(await context.request.get('/api/workspace'));
    assert.deepEqual(workspaceIdentity.agents, [...fixtureAgents].sort());
    assert.equal(workspaceIdentity.scope, 'private workspace');
    const sensitive = [key, origin, root, owner];
    const presentation = {
      close, sanitize: input => redact(input, sensitive),
      screenshot: () => page.screenshot({path: join(output, 'final.png'), timeout: 5000}),
      browserVersion: browser.version(),
    };
    if (seeded || stale) {
      const openOwnerPage = async () => {
        const additional = await makeContext();
        try {
          additional.setDefaultTimeout(3500);
          let signingIn = true;
          await additional.route('**/*', browserPaths(plan.fixture, () => signingIn, origin, extraPaths));
          const fresh = await additional.newPage();
          await signIn(fresh, key);
          signingIn = false;
          const [primaryCookie] = await context.cookies(origin);
          const [freshCookie] = await additional.cookies(origin);
          assert(primaryCookie?.httpOnly && freshCookie?.httpOnly && primaryCookie.value !== freshCookie.value,
            'The two owner sessions must be independent');
          return {fresh, additional};
        } catch (error) {
          await additional.close();
          throw error;
        }
      };
      const openIndependentPage = async check => {
        const {fresh, additional} = await openOwnerPage();
        try { return await check(fresh, additional); }
        finally { await additional.close(); }
      };
      const args = {page, context, plan, seeded, journal, json, sanitize: presentation.sanitize,
        openIndependentPage, openOwnerPage, root, gate, origin, output};
      const journey = stale ? await staleSend(args) : returning ? await chatReturn(args) : await denyApproval(args);
      return {...presentation, ...journey, async verify(report) {
        const result = await journey.verify(report);
        return {...result, guestStatus, pageErrors,
          status: pageErrors.length && result.status === 'passed' ? 'navigation_failed' : result.status};
      }};
    }
    const initialSettings = await json(await context.request.get(settingsPath));
    const readChats = async () => Promise.all(chatPaths.map(async path => {
      const status = await json(await context.request.get(path));
      return {id: status.id, turns: status.turns.map(turn => turn.id)};
    }));
    const beforeChats = await readChats();
    const settingsWrites = [];
    let secondContext;
    let secondSettings;
    let conflictCopy;
    let conflictMessage;
    let successfulSaveMessage;
    async function controls() {
      const result = [];
      for (const [label, locator, action = 'click'] of targets(page, plan.fixture)) {
        if (!plan.allow.includes(action) || await locator.count() !== 1 ||
            !await locator.isVisible() || !await locator.isEnabled()) continue;
        const control = {id: result.length + 1, label, action, locator};
        if (action === 'select') {
          control.options = (await locator.locator('option').evaluateAll(options => options.map(option => ({
            label: option.label, value: option.value, selected: option.selected, disabled: option.matches(':disabled'),
          })))).map(({label, value, selected, disabled}, id) => ({id: id + 1,
            label: redact(label, sensitive), value: redact(value, sensitive), selected, disabled}));
        } else if (await locator.getAttribute('type') === 'checkbox') {
          control.checked = await locator.isChecked();
        }
        const expanded = await locator.getAttribute('aria-expanded');
        if (expanded !== null) control.expanded = expanded === 'true';
        result.push(control);
      }
      return result;
    }

    async function observe(step) {
      const available = await controls();
      const tree = redact(await page.locator('main').ariaSnapshot(), sensitive).slice(0, 4500);
      return {tree, controls: numberControls(available.map(({locator, ...entry}) => entry), step)};
    }

    async function act(action, observation) {
      const shown = observation.controls.find(control => control.id === action.control);
      const control = soleMatch(await controls(), control => control.label === shown.label && control.action === shown.action);
      assert(control, 'The visible control changed');
      if (action.action === 'select') {
        const shownOption = soleMatch(shown.options, option => option.id === action.option);
        const option = semanticOption(control.options, shownOption);
        assert(option, 'The visible option changed or is ambiguous');
        const selected = await control.locator.selectOption({label: option.label, value: option.value});
        assert.deepEqual(selected, [option.value], 'The browser did not select the expected option');
        return {message: 'Selection changed in the browser', selectedOption: {label: option.label, value: option.value}};
      }
      if (control.label !== 'Save settings') {
        await control.locator.click();
        if (agents.includes(control.label)) {
          await page.locator('#detail-heading').getByText(control.label, {exact: true}).waitFor();
        } else if (control.label === 'Reload settings') {
          await page.locator('#status').getByText('Settings reloaded.', {exact: true}).waitFor();
        }
        return control.label === 'Reload settings' ? 'Settings reloaded.' : 'Control activated in the browser';
      }
      if (!secondContext) {
        secondContext = await makeContext();
        const otherPage = await secondContext.newPage();
        await signIn(otherPage, key);
        const browserCookie = (await context.cookies())[0];
        const secondCookie = (await secondContext.cookies())[0];
        assert(browserCookie?.httpOnly && secondCookie?.httpOnly && browserCookie.value !== secondCookie.value);
        const other = await json(await secondContext.request.get(settingsPath));
        const response = await secondContext.request.patch(settingsPath, {
          headers: {Origin: origin}, data: {...other, defaultAgent: 'research'},
        });
        secondSettings = await json(response);
        assert.equal(secondSettings.revision, initialSettings.revision + 1);
      }
      const [response] = await Promise.all([
        page.waitForResponse(response => new URL(response.url()).pathname === settingsPath &&
          response.request().method() === 'PATCH'),
        control.locator.click(),
      ]);
      settingsWrites.push(response.status());
      if (response.status() === 409) {
        await page.locator('#status').getByText(/changed|limit/i).waitFor();
        conflictMessage = redact(await page.locator('#status').innerText(), sensitive);
        conflictCopy = await json(await context.request.get(settingsPath));
      } else if (response.status() === 200) {
        await page.locator('#status').getByText('Settings saved.', {exact: true}).waitFor();
        successfulSaveMessage = 'Settings saved.';
      }
      return redact(await page.locator('#status').innerText(), sensitive) || 'Save control activated';
    }

    async function verify(report) {
      assert.deepEqual(await readChats(), beforeChats, 'The tester changed conversation state');
      assert.deepEqual(pageErrors, []);
      if (plan.fixture === 'repository') {
        const app = (await json(await context.request.get(agentPath))).executionContext;
        assert.equal(app.backend, 'opencode');
        assert.equal(app.workspace, 'research-project');
        assert.equal(app.transport, 'ACP (stdio)');
        assert.deepEqual(await json(await context.request.get(settingsPath)), initialSettings);
        const expanded = await page.locator('#execution-details').evaluate(el => el.open && !el.hidden);
        const selected = await page.locator('#detail-heading').innerText();
        if (!expanded || selected !== 'research') return {status: 'navigation_failed', guestStatus};
        const ui = {
          repository: await page.locator('#execution-repository').innerText(),
          branch: await page.locator('#execution-branch').innerText(),
        };
        const service = {repository: app.repository, branch: app.branch};
        const expectedUI = {repository: gitFact.repository ?? 'Unavailable', branch: gitFact.branch ?? 'Unavailable'};
        const productCorrect = Object.keys(gitFact).every(key => service[key] === gitFact[key] && ui[key] === expectedUI[key]);
        const matches = reportMatches(report, ui);
        return {status: !productCorrect ? 'product_defect' : matches ? 'passed' : 'report_inaccurate',
          guestStatus, selected, transport: app.transport, git: gitFact, service, ui, reportMatches: matches,
          observation: `Repository: ${ui.repository}. Branch: ${ui.branch}.`};
      }
      const state = await json(await context.request.get(settingsPath));
      if (!settingsWrites.length) return {status: 'navigation_failed', guestStatus, settingsWrites};
      const recoveryExercised = settingsWrites[0] === 409 && !!conflictMessage;
      const preserved = JSON.stringify(conflictCopy) === JSON.stringify(secondSettings);
      const finalMatch = state.defaultAgent === 'build' && !state.showLiveProgress &&
        state.revision === initialSettings.revision + 2;
      const fresh = await context.newPage();
      await fresh.goto('/');
      await fresh.locator('#workspace').waitFor({state: 'visible'});
      const displayed = {
        defaultAgent: await fresh.locator('#default-agent').inputValue(),
        showLiveProgress: await fresh.locator('#live-progress').isChecked(),
      };
      await fresh.close();
      const validRecovery = recoveryExercised && preserved && settingsWrites.filter(code => code === 200).length === 1 &&
        finalMatch && displayed.defaultAgent === 'build' && !displayed.showLiveProgress && !!successfulSaveMessage;
      const facts = {conflictObserved: recoveryExercised, saveSucceeded: !!successfulSaveMessage, ...displayed};
      const matches = reportMatches(report, facts);
      let status = 'navigation_failed';
      if (!recoveryExercised || !preserved) status = 'product_defect';
      else if (validRecovery) status = matches ? 'passed' : 'report_inaccurate';
      const observation = `Conflict shown: ${facts.conflictObserved}. Save succeeded: ${facts.saveSucceeded}. ` +
        `Default agent: ${facts.defaultAgent}. Show live progress: ${facts.showLiveProgress}.`;
      return {status, reportMatches: matches, observation, facts,
        guestStatus, settingsWrites, conflictMessage, preserved, successfulSaveMessage, state, displayed,
        independentSession: !!secondContext};
    }

    return {observe, act, verify, ...presentation};
  } catch (error) {
    await close();
    throw new Error(redact(error.message, [key, root]), {cause: error});
  }
}
