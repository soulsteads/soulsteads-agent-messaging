import assert from 'node:assert/strict';
import {createHash, randomBytes, randomUUID} from 'node:crypto';
import {execFileSync, spawn} from 'node:child_process';
import {once} from 'node:events';
import {chmod, mkdir, mkdtemp, readFile, realpath, rm, writeFile} from 'node:fs/promises';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

// Exercise the embedded UI on direct loopback HTTP or the optional HTTPS ingress.
const chromiumModule = process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
const {chromium} = await import(chromiumModule ? pathToFileURL(resolve(chromiumModule)).href : 'playwright');
const binary = await realpath(process.argv[2] ?? 'target/debug/soulsteads-messaging');
const backend = await realpath(process.argv[3] ?? 'target/debug/acp-fixture');
const root = await realpath(await mkdtemp(join(tmpdir(), 'm-')));
const children = [];
let browser;
const owner = 'fixture-owner';
let accessKey;
const proxyMode = process.env.SOULSTEADS_WORKSPACE_TEST_HTTPS === '1';
const host = proxyMode ? 'localhost' : '127.0.0.1';
const manifest = join(root, 'gateway.json');
const polishScreenshots = process.env.SOULSTEADS_CHAT_POLISH_CAPTURE_DIR;

function run(file, args, options = {}) {
  return execFileSync(file, args, {cwd: root, timeout: 10000, stdio: 'pipe', ...options});
}
function start(file, args, env = process.env) {
  const child = spawn(file, args, {cwd: root, env, stdio: ['ignore', 'ignore', 'pipe']});
  children.push(child);
  child.stderr.setEncoding('utf8');
  child.stderr.on('data', data => { child.diagnostic = ((child.diagnostic ?? '') + data).slice(-6000); });
  return child;
}
async function stop(child) {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  const done = once(child, 'exit');
  child.kill('SIGTERM');
  const fallback = setTimeout(() => child.kill('SIGKILL'), 4000);
  try { await done; } finally { clearTimeout(fallback); }
}
async function port() {
  const listener = createServer();
  listener.listen(0, host);
  await once(listener, 'listening');
  const reserved = listener.address().port;
  await new Promise((ok, reject) => listener.close(error => error ? reject(error) : ok()));
  return reserved;
}
async function waitFor(request, check, child) {
  const deadline = Date.now() + 10000;
  while (Date.now() < deadline) {
    assert.equal(child.exitCode, null, child.diagnostic);
    let value;
    try { value = await request(); } catch { /* listener may not have started */ }
    if (value !== undefined && check(value)) return value;
    await new Promise(ok => setTimeout(ok, 50));
  }
  assert.fail('Timed out waiting for fixture state');
}
async function says(page, locator, phrase) {
  await page.waitForFunction(([selector, text]) => document.querySelector(selector)?.textContent.includes(text), [locator, phrase]);
}
async function assertTurnStatusExposed(page, stage) {
  const session = await page.context().newCDPSession(page);
  try {
    const {root} = await session.send('DOM.getDocument');
    const {nodeId} = await session.send('DOM.querySelector', {nodeId: root.nodeId, selector: '#turn-state'});
    const {nodes: [status]} = await session.send('Accessibility.getPartialAXTree', {nodeId, fetchRelatives: false});
    assert.ok(status && !status.ignored && status.role?.value === 'status',
      `The turn status must be exposed to assistive technology ${stage}`);
  } finally {
    await session.detach();
  }
}
async function signIn(page, secret = accessKey) {
  await page.getByLabel('Workspace access key').fill(secret);
  const response = page.waitForResponse(r => new URL(r.url()).pathname === '/login' && r.request().method() === 'POST');
  await page.getByRole('button', {name: 'Sign in', exact: true}).click();
  return await response;
}

async function assertHomePreview(origin) {
  const context = await browser.newContext({baseURL: origin, ignoreHTTPSErrors: proxyMode,
    viewport: {width: 320, height: 540}});
  try {
    const page = await context.newPage();
    // Keep the installed UI and owner session. Supply a synthetic Home
    // projection so this presentation regression needs no native account.
    await page.route('**/api/agents/research/chat', async route => {
      const response = await route.fetch();
      if (!response.ok()) return route.fulfill({response});
      const row = await response.json();
      await route.fulfill({response, json: {...row, executionContext: {
        ...row.executionContext, homeLink: 'unlinked', workspace: 'sample',
      }}});
    });
    let preview = {
      label: 'Release reviewer', sourceRevision: '0123456789ab', model: 'synthetic-codex',
      accountLabel: 'Test account', workspaceAccess: 'read', restriction: 'high',
      policy: 'soulsteads-linked-high', additionalWriteRoot: false, readDenials: 4,
      instructions: ['SOUL.md'], projectInstructions: true, skillCount: 1, skills: ['release-check'],
      mcp: false, memory: false, blockers: [], action: 'link', token: 'preview-only',
    };
    await page.route('**/api/agents/research/home', async route => {
      assert.equal(route.request().method(), 'GET', 'Reviewing must never change the link');
      await route.fulfill({json: preview});
    });
    await page.goto('/');
    assert.equal((await signIn(page)).status(), 303);
    await page.getByRole('textbox', {name: 'Message', exact: true}).waitFor();
    const review = page.getByRole('button', {name: 'Review linked profile'});
    if (!(await review.isVisible())) {
      const research = page.getByRole('button', {name: 'research', exact: true});
      if (!(await research.isVisible())) await page.getByRole('button', {name: 'Agents', exact: true}).click();
      await research.click();
    }
    await says(page, '#detail-hint', 'Home profile chat');
    // Hold the first review response and dismiss while the dialog is loading.
    let markRequested, releasePreview, markDelivered;
    const requested = new Promise(resolve => { markRequested = resolve; });
    const held = new Promise(resolve => { releasePreview = resolve; });
    const delivered = new Promise(resolve => { markDelivered = resolve; });
    await page.route('**/api/agents/research/home', async route => {
      assert.equal(route.request().method(), 'GET');
      markRequested();
      await held;
      try { await route.fulfill({json: preview}); }
      finally { markDelivered(); }
    }, {times: 1});
    await review.press('Enter');
    await requested;
    try {
      await says(page, '#home-preview-status', 'Checking the approved Home profile…');
      await page.keyboard.press('Escape');
      assert.equal(await review.evaluate(element => document.activeElement === element), true);
      const composer = page.getByRole('textbox', {name: 'Message', exact: true});
      await composer.focus();
      await composer.fill('Draft while the dismissed preview is still waiting');
      releasePreview();
      await delivered;
      assert.equal(await composer.evaluate(element => document.activeElement === element), true);
      assert.equal(await page.locator('#home-findings dt').count(), 0);
    } finally {
      releasePreview();
    }
    const enlargedPageOverflow = await page.locator('html').evaluate(element => {
      element.style.fontSize = '200%';
      const overflow = element.scrollWidth - element.clientWidth;
      element.style.removeProperty('font-size');
      return overflow;
    });
    await review.press('Enter');
    const dialog = page.getByRole('dialog', {name: 'Review Home profile'});
    await says(page, '#home-preview-status', 'Your first message starts a new Codex thread.');
    assert.match(await dialog.innerText(), /Selection revision\s+0123456789ab/);
    assert.match(await dialog.innerText(), /MCP tools\s+Not enabled in this preview/);
    const settings = dialog.locator('summary');
    await settings.press('Enter');
    await says(page, '#home-settings-findings', 'Selected for launch · SOUL.md');
    assert.equal(await dialog.locator('#home-settings').evaluate(element => element.open), true);
    await page.locator('html').evaluate(element => { element.style.fontSize = '200%'; });
    assert.deepEqual(await dialog.evaluate(element => {
      const label = element.querySelector('dt').getBoundingClientRect();
      const value = element.querySelector('dd').getBoundingClientRect();
      return {
        stacked: Math.abs(label.left - value.left) < 1 && label.bottom <= value.top,
        previewOverflow: element.scrollWidth > element.clientWidth,
        pageOverflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      };
    }), {stacked: true, previewOverflow: false, pageOverflow: enlargedPageOverflow},
    'The enlarged narrow preview stacks labels and values without adding horizontal overflow');
    await page.locator('html').evaluate(element => { element.style.removeProperty('font-size'); });
    await dialog.getByRole('button', {name: 'Link profile'}).focus();
    await page.keyboard.press('Escape');
    await dialog.waitFor({state: 'hidden'});

    preview = {...preview, action: 'reconnect', mcp: true};
    await review.press('Enter');
    await says(page, '#home-preview-status', 'Your next message uses the exact saved Codex thread.');
    assert.match(await dialog.innerText(), /MCP tools\s+Explicitly approved/);
    assert.equal(await dialog.getByRole('button', {name: 'Reconnect saved conversation'}).isVisible(), true);
    await page.keyboard.press('Escape');

    preview = {...preview, action: null, token: null, mcp: false,
      message: 'Home reports blocked capabilities.', remedy: 'review-approval',
      blockers: [{label: 'MCP tools', remedy: 'Review the supported local MCP policy in Home.'}],
    };
    await review.press('Enter');
    await says(page, '#home-blockers', 'Review the supported local MCP policy in Home.');
    assert.match(await dialog.innerText(), /MCP tools\s+Blocked/);
    assert.equal(await dialog.locator('#home-attach').isVisible(), false);
    assert.equal(await dialog.locator('#home-setup-help').getAttribute('href'), '/help#link-home-profile');
    assert.equal(await dialog.evaluate(element => {
      const dialogBox = element.getBoundingClientRect();
      const visible = selector => {
        const box = element.querySelector(selector).getBoundingClientRect();
        return box.top >= dialogBox.top && box.bottom <= dialogBox.bottom;
      };
      return element.scrollTop === 0 && element.scrollWidth === element.clientWidth
        && visible('h3') && visible('#home-setup-help') && visible('#home-blockers');
    }), true, 'The heading, remedy and help are in view when the blocked preview opens');
    assert.equal(await dialog.getByRole('button', {name: 'Close'}).evaluate(el => el === document.activeElement), true);
  } finally {
    await context.close();
  }
}

try {
  for (const dir of ['work', 'agents', 'agents/research', 'agents/build', 'agents/operations', 'agents/quiet-operations', 'agents/history']) {
    await mkdir(join(root, dir), {mode: 0o700});
  }
  await chmod(root, 0o700);
  const origin = `${proxyMode ? 'https' : 'http'}://${host}:${await port()}`;
  const agent = {rateLimitSeconds: 0, acp: {command: backend, args: ['--echo-prompt']}};
  await writeFile(manifest, JSON.stringify({
    stateDir: join(root, 'agents'),
    agents: [
      {id: 'research', config: {...agent, web: {attachments: {enabled: true, maxFilesPerMessage: 2, allowedMimeTypes: ['image/png']}}}},
      {id: 'build', config: agent},
      {id: 'history', config: agent},
      {id: 'operations', config: {rateLimitSeconds: 0, acp: {command: backend, args: []},
        toolMessages: {mode: 'events', showArguments: true, showOutputFor: ['bash']}}},
      {id: 'quiet-operations', config: {rateLimitSeconds: 0, acp: {command: backend, args: []}}},
    ],
    privateWorkspace: {directory: join(root, 'work'), owner, origin, browserLogin: true, agents: ['research', 'build', 'operations', 'quiet-operations', 'history'], toolApprovals: true, ...(!proxyMode && {configurationEditor: false})},
  }), {mode: 0o600});
  const archiveId = randomUUID();
  const longChatId = randomUUID();
  const deterministicId = index => {
    const bytes = createHash('sha256').update(`workspace-history-${index}`).digest().subarray(0, 16);
    bytes[6] = (bytes[6] & 0x0f) | 0x40;
    bytes[8] = (bytes[8] & 0x3f) | 0x80;
    const hex = bytes.toString('hex');
    return `${hex.slice(0, 8)}-${hex.slice(8, 12)}-${hex.slice(12, 16)}-${hex.slice(16, 20)}-${hex.slice(20)}`;
  };
  const identifiers = [
    'MESSAGING_WORKSPACE_OK', 'one__two__three', 'café_déjà_vu', '𝒜_name_𝒵', 'src/my_module/file_name.rs',
  ];
  const underscoreSample = [
    identifiers.join(' · '),
    '(_intentional_) __strong__ ___both___ *asterisk* **bold**',
    '_See `prefix_` and [docs_name](https://example.com/foo_)_',
    '_(https://example.com)_',
    '_(See https://example.com/docs)_',
    '_See https://example.com/docs_',
    '_See https://example.com/docs_.',
    '_[See https://example.com/a_]_',
    '_Read https://example.com/a_b_.',
    '__Read https://example.com/guide__!',
    '_Outer __See https://example.com/path_ and finish__._',
    'https://example.com/standalone_.',
    'No opener: https://example.com/path_; _separate phrase_',
    'Opaque: _`https://example.com/code_` and <x_> source_',
    '_See (https://example.com/path_) for details_',
    '_Read https://example.com/path_ for details_',
    '_See https://example.com/docs_ and _another_',
    '_See https://example.com/docs_ and _read https://example.com/guide_',
    '__[https://example.com/a_b(c)]__',
    'https://example.com/a_b(c)_ and https://example.com/path_',
    String.raw`\_literal\_ and _ not emphasis _; \__word_; \___bold__.`,
  ].join('\n\n');
  const archivedTurns = Array.from({length: 61}, (_, index) => ({
    id: deterministicId(index), conversation: archiveId, state: 'completed',
    text: `Legacy message ${String(index + 1).padStart(2, '0')}`, attachments: 0,
    reply: `Legacy reply ${String(index + 1).padStart(2, '0')} ` +
      'The delivery notes describe what changed, what was checked and what still needs follow-up. '.repeat(1 + index % 4),
    reply_truncated: false,
  }));
  await writeFile(join(root, 'work', 'workspace.json'), JSON.stringify({
    version: 1, owner, settings: {revision: 1, defaultAgent: 'research', showLiveProgress: true},
    conversations: [
      {id: archiveId, agent: 'research', title: 'Previous project', archived: true, revision: 2},
      {id: longChatId, agent: 'history', title: 'History fixture', archived: false, revision: 62},
    ],
    turns: [...archivedTurns.map((turn, index) => {
      if (index === 59) return {...turn, reply: ' '.repeat(64 * 1024), reply_truncated: true};
      if (index === 60) return {...turn, reply: `${turn.reply}\n\n${underscoreSample}`};
      return turn;
    }), ...archivedTurns.map((turn, index) => ({
      ...turn, id: deterministicId(index + archivedTurns.length), conversation: longChatId,
      reply: turn.reply + (index === 37 ? '\n\n```file history-notes.txt\nFirst-page attachment.\n```' : ''),
    }))],
  }), {mode: 0o600});
  const issueArgs = ['workspace', 'issue-key', '--directory', join(root, 'work')];
  accessKey = run(binary, issueArgs, {env: {}}).toString().trim();
  assert.ok(accessKey.startsWith('swk_') && accessKey.length === 47, 'Issuer must return a workspace key');
  run(binary, ['--check-config', '--config', manifest], {env: {}});
  let gateway = start(binary, ['--serve', '--config', manifest], {});
  const proxy = proxyMode ? await startHttpsProxy(origin) : null;
  const executablePath = process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE;
  browser = await chromium.launch({executablePath, chromiumSandbox: true});
  const context = await browser.newContext({baseURL: origin, ignoreHTTPSErrors: proxyMode,
    viewport: {width: 1280, height: 800}});
  context.setDefaultTimeout(7500);
  await waitFor(async () => (await context.request.get('/login', {timeout: 750})).status(), code => code === 200, gateway);
  if (proxy) assert.equal(proxy.exitCode, null);
  else {
    await assert.rejects(readFile(join(root, 'work', 'workspace.sock')), {code: 'ENOENT'});
    assert.equal((await context.request.get('/login', {headers: {Host: 'untrusted.example.org'}})).status(), 403);
  }
  // Keep the real authenticated workspace and first-party asset at phone widths.
  const executionPhone = await browser.newContext({
    baseURL: origin, ignoreHTTPSErrors: proxyMode, viewport: {width: 320, height: 720},
  });
  try {
    const page = await executionPhone.newPage();
    await page.goto('/');
    assert.equal((await signIn(page)).status(), 303);
    const execution = page.locator('#execution-details');
    const choices = page.getByRole('button', {name: 'Launch choices', exact: true});
    const summary = execution.locator('summary');
    await choices.waitFor();
    await choices.focus();
    await page.keyboard.press('Tab');
    assert.equal(await summary.evaluate(el => el === document.activeElement), true);
    await page.keyboard.press('Enter');
    await page.waitForFunction(() => document.getElementById('execution-details').open);
    const facts = await execution.locator('.execution-body dd:not([hidden])').evaluateAll(values =>
      values.map(node => ({
        value: node.textContent,
        width: node.clientWidth,
        scrollWidth: node.scrollWidth,
        fontSize: parseFloat(getComputedStyle(node).fontSize),
      })),
    );
    assert.ok(facts.some(fact => fact.value === 'ACP (stdio)'));
    assert.ok(facts.every(fact => fact.value && fact.width >= 2.5 * fact.fontSize &&
      fact.scrollWidth <= fact.width + 1), 'Execution values need enough inline space on a phone');
    assert.ok(await page.evaluate(() => document.documentElement.scrollWidth <= innerWidth + 1));
    await page.keyboard.press('Space');
    await page.waitForFunction(() => !document.getElementById('execution-details').open);
    assert.equal(await summary.evaluate(el => el === document.activeElement), true);
  } finally {
    await executionPhone.close();
  }
  const guest = await browser.newContext({baseURL: origin, ignoreHTTPSErrors: proxyMode});
  const guestPage = await guest.newPage();
  const loginResponse = await guestPage.goto('/');
  assert.equal(loginResponse?.status(), 200, 'Anonymous navigation should render a sign-in page, not a browser challenge');
  assert.equal(new URL(guestPage.url()).pathname, '/login');
  assert.equal(loginResponse.headers()['www-authenticate'], undefined);
  assert.equal(await guestPage.getByRole('heading', {name: 'Sign in'}).isVisible(), true);
  assert.equal((await guest.request.get('/workspace.js')).status(), 401);
  assert.equal((await guest.request.get('/help')).status(), 401);
  assert.equal((await guest.request.get('/api/settings', {headers: {'X-Workspace-User': owner}})).status(), 401);
  assert.equal(await guestPage.getByLabel('Workspace access key').count(), 1);
  assert.equal(await guestPage.getByLabel('Username').count(), 0);
  assert.equal(await guestPage.getByLabel('Workspace access key').getAttribute('type'), 'password');
  const wrongKey = `swk_${randomBytes(32).toString('base64url')}`;
  const deniedLogin = await signIn(guestPage, wrongKey);
  assert.equal(deniedLogin.status(), 401);
  assert.equal((await deniedLogin.text()).includes(wrongKey), false, 'No key is echoed');
  await guestPage.getByRole('alert').getByText('The workspace access key is incorrect.').waitFor();
  const form = {access_key: accessKey};
  assert.equal((await guest.request.post('/login', {form})).status(), 403);
  assert.equal((await guest.request.post('/login', {form, headers: {Origin: 'https://other.example'}})).status(), 403);
  assert.equal((await guest.request.get('/api/workspace', {headers: {Authorization: `Bearer ${accessKey}`}})).status(), 401);
  assert.equal((await guest.request.get('/api/workspace')).status(), 401);
  assert.equal((await context.request.patch('/api/settings', {data: {revision: 1, defaultAgent: 'build', showLiveProgress: false}})).status(), 403);
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  page.on('dialog', dialog => dialog.accept());
  assert.equal((await page.goto('/')).headers()['cache-control'], 'no-store');
  assert.equal((await signIn(page)).status(), 303);
  const [session] = await context.cookies();
  assert.ok(session?.httpOnly && session.secure && session.sameSite === 'Strict');
  assert.equal(session.name, '__Host-messaging-workspace');
  await says(page, '#status', 'Connected');
  assert.equal((await context.request.get('/api/configuration')).status(), 404, 'Configuration stays off after opt-out and is never exposed by the HTTPS proxy');
  if (!proxyMode) {
    const denied = await context.request.get('/api/workspace', {headers: {Host: 'untrusted.example.org'}});
    assert.equal(denied.status(), 403, 'A valid session cannot authorize a different Host');
  }
  // Help must leave the active chat and its unsent draft in the original tab.
  for (const viewport of [{width: 1280, height: 800}, {width: 390, height: 844}]) {
    const helpContext = await browser.newContext({baseURL: origin, ignoreHTTPSErrors: proxyMode, viewport});
    try {
      const chatPage = await helpContext.newPage();
      await chatPage.goto('/');
      assert.equal((await signIn(chatPage)).status(), 303);
      const composer = chatPage.getByRole('textbox', {name: 'Message', exact: true});
      await composer.fill('Unsent Workspace help draft');
      const agents = chatPage.getByRole('button', {name: 'Agents', exact: true});
      if (await agents.getAttribute('aria-expanded') !== 'true') await agents.click();
      const help = chatPage.getByRole('link', {name: /Workspace help/});
      const helpPath = await help.getAttribute('href');
      assert.equal(helpPath, '/help');
      let externalHelpRequests = 0;
      await helpContext.route('**/*', route => {
        if (new URL(route.request().url()).origin === origin) return route.continue();
        externalHelpRequests++;
        return route.abort();
      });
      const chatUrl = chatPage.url();
      let turnPosts = 0;
      chatPage.on('request', request => {
        if (request.method() === 'POST' && new URL(request.url()).pathname.endsWith('/turns')) turnPosts++;
      });
      const [helpPage] = await Promise.all([
        chatPage.waitForEvent('popup'),
        help.click(),
      ]);
      await helpPage.waitForURL(new URL(helpPath, origin).href);
      assert.equal(await helpPage.getByRole('heading', {name: 'Private Messaging workspace'}).count(), 1);
      assert.equal(await helpPage.getByRole('heading', {name: 'Data and recovery'}).count(), 1);
      assert.match(await helpPage.locator('main').innerText(), /embedded SQLite database[\s\S]*workspace-v1\.json/);
      assert.equal(await helpPage.locator('#browser-sign-in').textContent(), 'Browser sign-in');
      assert.match(await helpPage.getByRole('link', {name: "service guide's session notes"}).getAttribute('href'),
        /^https:\/\/github\.com\/.+\/MANUAL-SERVICE\.md#/);
      assert.equal(await helpPage.locator('script').count(), 0);
      assert.equal(externalHelpRequests, 0);
      assert.equal(await helpPage.evaluate(() => window.opener), null);
      await helpPage.close();
      assert.equal(chatPage.url(), chatUrl);
      assert.equal(await composer.inputValue(), 'Unsent Workspace help draft');
      assert.equal(turnPosts, 0);
    } finally {
      await helpContext.close();
    }
  }
  // Keep the navigation and primary action aligned with the Gateway console.
  assert.equal(await page.locator('.sidebar-shell').evaluate(el => getComputedStyle(el).backgroundColor), 'rgb(19, 33, 49)');
  await page.waitForFunction(() => !document.querySelector('#prompt').hidden && !document.querySelector('#conversation').hidden);
  assert.equal(await page.locator('#send').evaluate(el => getComputedStyle(el).backgroundColor), 'rgb(20, 98, 84)');


  for (const label of ['Earlier chats', 'Settings']) {
    const summary = page.getByText(label, {exact: true});
    assert.equal(await summary.evaluate(element => {
      const color = value => value.match(/\d+(?:\.\d+)?/g).map(Number);
      const luminance = value => color(value).slice(0, 3).map(channel => channel / 255)
        .map(channel => channel <= 0.04045 ? channel / 12.92 : ((channel + 0.055) / 1.055) ** 2.4)
        .reduce((total, channel, index) => total + channel * [0.2126, 0.7152, 0.0722][index], 0);
      let parent = element;
      while (getComputedStyle(parent).backgroundColor === 'rgba(0, 0, 0, 0)') parent = parent.parentElement;
      const levels = [luminance(getComputedStyle(element).color), luminance(getComputedStyle(parent).backgroundColor)].sort((a, b) => b - a);
      return (levels[0] + 0.05) / (levels[1] + 0.05) >= 4.5;
    }), true, `${label} meets WCAG AA text contrast`);
  }

  assert.equal(await page.getByRole('textbox', {name: 'Message', exact: true}).isVisible(), true,
    'A fresh workspace must have a message composer before any conversation exists');
  const firstChatUrl = '/api/agents/research/chat';
  const emptyChat = await context.request.get(firstChatUrl);
  assert.equal((await emptyChat.json()).id, null);
  const emptyTag = emptyChat.headers().etag;
  assert.match(emptyTag, /^"[a-f0-9]{64}"$/);
  const unchanged = await context.request.get(firstChatUrl, {headers: {'If-None-Match': emptyTag}});
  assert.equal(unchanged.status(), 304);
  assert.equal(unchanged.headers()['cache-control'], 'no-store');
  assert.equal((await unchanged.body()).length, 0);
  const unauthorized = await guest.request.get(firstChatUrl, {headers: {'If-None-Match': emptyTag}});
  assert.equal(unauthorized.status(), 401, 'A known validator cannot bypass authentication');
  assert.equal(unauthorized.headers().etag, undefined);
  const idlePoll = await page.waitForResponse(response =>
    new URL(response.url()).pathname === firstChatUrl && response.status() === 304);
  assert.equal(idlePoll.request().headers()['if-none-match'], emptyTag, 'Idle polling reuses the initial authenticated validator');
  assert.equal(await page.getByRole('list', {name: 'Direct chats'}).getByRole('button').count(), 5);
  assert.equal(await page.getByRole('button', {name: 'New chat', exact: true}).count(), 0);
  const desktopToggle = page.getByRole('button', {name: 'Agents', exact: true});
  assert.equal(await desktopToggle.isVisible(), true, 'Desktop must have a sidebar toggle');
  await page.keyboard.press('Tab');
  assert.equal(await page.getByRole('button', {name: 'Sign out', exact: true})
    .evaluate(el => el === document.activeElement && getComputedStyle(el).outlineStyle !== 'none'), true);
  await page.keyboard.press('Tab');
  assert.equal(await desktopToggle.evaluate(el => el === document.activeElement && getComputedStyle(el).outlineStyle !== 'none'), true);
  await page.keyboard.press('Tab');
  assert.equal(await page.getByRole('searchbox', {name: 'Find chats or agents'}).evaluate(el => el === document.activeElement && getComputedStyle(el).outlineStyle !== 'none'), true);

  const launchDraft = page.getByRole('textbox', {name: 'Message', exact: true});
  await launchDraft.fill('Unsent launch choice draft');
  await page.getByRole('button', {name: 'Launch choices', exact: true}).press('Enter');
  const launchDialog = page.getByRole('dialog', {name: 'Choose how to work'});
  const launchMode = launchDialog.getByLabel('Launch mode', {exact: true});
  assert.equal(await launchMode.inputValue(), 'direct');
  await launchDialog.getByText('ACP (stdio)', {exact: true}).waitFor();
  await launchMode.selectOption('native');
  for (const client of ['pi', 'opencode', 'codex']) {
    await launchDialog.getByLabel('Native client', {exact: true}).selectOption(client);
    assert.equal(await launchDialog.locator('#launch-native-command').innerText(), client);
    assert.equal(await launchDialog.locator('#launch-native-home-command').innerText(), `soulsteads run-native ${client}`);
  }
  await launchMode.selectOption('home');
  await launchDialog.getByRole('link', {name: 'Set up a linked profile (opens in a new tab)'}).waitFor();
  assert.equal(await launchDialog.getByRole('button', {name: 'Review Home-managed profile'}).count(), 0);
  await launchMode.selectOption('direct');
  await launchDialog.getByRole('button', {name: 'Continue in direct chat'}).click();
  assert.equal(await launchDraft.inputValue(), 'Unsent launch choice draft');
  assert.equal(await launchDraft.evaluate(el => el === document.activeElement), true);
  await launchDraft.fill('');
  assert.equal((await (await context.request.get(firstChatUrl)).json()).id, null);

  const options = page.locator('#thread-options > summary');
  const refresh = page.getByRole('button', {name: 'Refresh chat', exact: true});
  assert.equal(await refresh.isVisible(), false, 'Routine refresh belongs in a secondary menu');
  await options.focus();
  await page.keyboard.press('Enter');
  assert.equal(await refresh.isVisible(), true);
  await refresh.focus();
  await page.keyboard.press('Escape');
  assert.equal(await refresh.isVisible(), false);
  assert.equal(await options.evaluate(el => document.activeElement === el), true);

  const title = 'research';
  const path = '/api/agents/research/chat';
  const readChat = async (ctx = context) => (await ctx.request.get(path)).json();
  const message = page.getByLabel('Message', {exact: true});
  const send = page.getByRole('button', {name: 'Send message'});
  assert.equal(await message.getAttribute('placeholder'), 'Message your agent…');
  await says(page, '#image-limits', 'Up to 2 images');
  assert.equal(await page.locator('#turn-state').textContent(), '');
  await assertTurnStatusExposed(page, 'before the first send');

  // Lose the chat read before any send. Recovery must be a read, not a POST.
  let outagePosts = 0;
  const countOutagePosts = request => {
    if (request.method() === 'POST' && new URL(request.url()).pathname.endsWith('/turns')) outagePosts++;
  };
  page.on('request', countOutagePosts);
  const retry = page.getByRole('button', {name: 'Retry connection'});
  const chatRead = `**${path}`;
  let reachable = false;
  let releaseRecovery;
  const recoveryGate = new Promise(resolve => { releaseRecovery = resolve; });
  const isManualRead = request => new URL(request.url()).pathname === path && !request.headers()['if-none-match'];
  const dropChatReads = async route => {
    if (reachable && isManualRead(route.request())) {
      await recoveryGate;
      await route.continue();
    } else if (isManualRead(route.request())) {
      await route.abort('connectionfailed');
    } else {
      await route.fulfill({status: 500});
    }
  };
  await message.fill('Unsent while disconnected');
  await page.route(chatRead, dropChatReads);
  try {
    await retry.waitFor({timeout: 10000});
    await says(page, '#chat-connection-status', 'Could not reach Workspace.');
    assert.equal(await send.isDisabled(), true);
    await message.press('End');
    await message.pressSequentially(' and still editing');
    await message.press('Enter');
    assert.equal(await message.inputValue(), 'Unsent while disconnected and still editing');
    const failedRead = page.waitForEvent('requestfailed', {predicate: isManualRead});
    await retry.click();
    await failedRead;
    assert.equal(await send.isDisabled(), true);
    reachable = true;
    const recoveryRead = page.waitForRequest(isManualRead);
    await retry.click();
    await recoveryRead;
    assert.equal(await message.isEditable(), true);
    assert.equal(await send.isDisabled(), true);
    releaseRecovery();
    await retry.waitFor({state: 'hidden'});
    assert.equal(await message.inputValue(), 'Unsent while disconnected and still editing');
    assert.equal(await send.isEnabled(), true);
    assert.equal(outagePosts, 0);
    assert.equal((await readChat()).id, null);
  } finally {
    releaseRecovery();
    await page.unroute(chatRead, dropChatReads);
  }

  // Hold research's retry while build gets its own outage and recovery.
  const buildChat = '/api/agents/build/chat';
  let releaseResearch, releaseBuild;
  const researchGate = new Promise(resolve => { releaseResearch = resolve; });
  const buildGate = new Promise(resolve => { releaseBuild = resolve; });
  let researchRetry, buildRetry;
  let markResearchHeld, markBuildHeld;
  const researchHeld = new Promise(resolve => { markResearchHeld = resolve; });
  const buildHeld = new Promise(resolve => { markBuildHeld = resolve; });
  async function waitForHeldRead(held, agent) {
    let timer;
    try {
      const outcome = await Promise.race([held, new Promise((_, reject) => {
        timer = setTimeout(() => reject(new Error(`No held retry read for ${agent}`)), 8000);
      })]);
      if (outcome.error) throw outcome.error;
      assert.equal(outcome.status, 200, `Held retry read for ${agent}`);
    } finally {
      clearTimeout(timer);
    }
  }
  async function holdChatRead(route, gate, markHeld, observeCompletion = false) {
    try {
      const response = await route.fetch({timeout: 5000});
      markHeld({status: response.status()});
      await gate;
      await route.fulfill({response, ...(observeCompletion ? {
        headers: {...response.headers(), 'x-fixture-held-retry': 'research'},
      } : {})});
    } catch (error) {
      markHeld({error});
      await route.abort().catch(() => {});
      return {error};
    }
    return {};
  }
  let holdResearch = false;
  let buildOffline = false;
  let holdBuild = false;
  const researchOutage = async route => {
    if (!holdResearch) return route.fulfill({status: 503});
    researchRetry = holdChatRead(route, researchGate, markResearchHeld, true);
    await researchRetry;
  };
  const buildOutage = async route => {
    if (buildOffline) return route.fulfill({status: 503});
    if (!holdBuild) return route.continue();
    buildRetry = holdChatRead(route, buildGate, markBuildHeld);
    await buildRetry;
  };
  await page.route(chatRead, researchOutage);
  await page.route(`**${buildChat}`, buildOutage);
  let retryFailure;
  try {
    await retry.waitFor({timeout: 10000});
    holdResearch = true;
    await retry.click();
    await waitForHeldRead(researchHeld, 'research');
    await page.getByRole('button', {name: 'build', exact: true}).click();
    await says(page, '#detail-heading', 'build');
    buildOffline = true;
    await options.click();
    await refresh.click();
    await retry.waitFor();
    await page.waitForFunction(() => document.querySelector('#retry-chat-connection').getAttribute('aria-disabled') === 'false',
      undefined, {timeout: 2500}).catch(() => assert.fail('Build must be able to retry while the research GET is held'));
    await message.fill('Build draft while disconnected');
    buildOffline = false;
    await retry.click();
    await retry.waitFor({state: 'hidden'});
    assert.equal(await send.isEnabled(), true, 'Build must recover before the research response is released');
    assert.doesNotMatch(await page.locator('#status').textContent(), /failed \(503\)|Connection interrupted/i,
      'A successful retry leaves no stale routine-refresh failure');
    buildOffline = true;
    await options.click();
    await refresh.click();
    await retry.waitFor();
    await message.fill('/stop');
    await send.click();
    await says(page, '#status', 'No active turn to stop in this chat.');
    await message.fill('Build draft while disconnected');
    holdBuild = true;
    buildOffline = false;
    await retry.click();
    await waitForHeldRead(buildHeld, 'build');
    assert.equal(await retry.getAttribute('aria-disabled'), 'true');
    await page.evaluate(() => {
      const readJson = Response.prototype.json;
      Response.prototype.json = async function (...args) {
        if (this.headers.get('x-fixture-held-retry') !== 'research') return readJson.apply(this, args);
        Response.prototype.json = readJson;
        try { return await readJson.apply(this, args); }
        finally {
          // The poll's promise continuations, including its finally, run before this task.
          setTimeout(() => { document.documentElement.dataset.researchRetrySettled = 'true'; }, 0);
        }
      };
    });
    releaseResearch();
    const researchResult = await researchRetry;
    if (researchResult.error) throw researchResult.error;
    await page.waitForFunction(() => document.documentElement.dataset.researchRetrySettled === 'true',
      undefined, {timeout: 8000});
    assert.equal(await retry.getAttribute('aria-disabled'), 'true', 'A late research result must not unlock the held build retry');
    assert.equal(await send.isDisabled(), true);
    assert.equal(await message.inputValue(), 'Build draft while disconnected');
    releaseBuild();
    const buildResult = await buildRetry;
    if (buildResult.error) throw buildResult.error;
    await retry.waitFor({state: 'hidden'});
    assert.equal(await send.isEnabled(), true);
    assert.equal(await page.locator('#status').textContent(), 'No active turn to stop in this chat.',
      'The successful retry must preserve unrelated notices');
    await message.fill('');
  } catch (error) {
    retryFailure = error;
  } finally {
    releaseResearch();
    releaseBuild();
    const reads = await Promise.allSettled([researchRetry, buildRetry]);
    const cleanup = await Promise.allSettled([
      page.unroute(chatRead, researchOutage), page.unroute(`**${buildChat}`, buildOutage),
    ]);
    const errors = [...new Set([retryFailure, ...[...reads, ...cleanup].map(result =>
      result.status === 'rejected' ? result.reason : result.value?.error)].filter(Boolean))];
    if (errors.length === 1) throw errors[0];
    if (errors.length > 1) throw new AggregateError(errors, 'Held Workspace retry fixture failed');
  }
  await page.getByRole('button', {name: 'research', exact: true}).click();
  await says(page, '#detail-heading', 'research');
  assert.equal(await message.inputValue(), 'Unsent while disconnected and still editing');
  assert.equal(outagePosts, 0, 'Changing selections and retrying reads must not POST either draft');
  page.off('request', countOutagePosts);

  const commands = page.getByRole('group', {name: 'Workspace commands'});
  const commandLauncher = page.getByRole('button', {name: 'Workspace commands', exact: true});
  assert.equal(await commandLauncher.isEnabled(), false, 'An ordinary unsent draft must not be overwritten by the launcher');
  assert.equal(await message.inputValue(), 'Unsent while disconnected and still editing');
  await message.fill('');
  await commandLauncher.click();
  assert.equal(await commands.isVisible(), true);
  assert.equal(await commandLauncher.getAttribute('aria-expanded'), 'true');
  assert.equal(await page.evaluate(() => {
    const rows=[...document.querySelectorAll('#command-options button:not([hidden])')];
    if (innerWidth < 880 || matchMedia('(pointer: coarse)').matches) return true;
    const bounds=rows.map(row=>row.getBoundingClientRect());
    const send=document.querySelector('#send').getBoundingClientRect();
    return bounds.every((row,index)=>row.height<=36 && (!index || row.top-bounds[index-1].bottom<=1))
      && send.height<=40 && document.querySelector('.sidebar-shell').getBoundingClientRect().width<=222;
  }),true,'Desktop commands, action buttons and sidebar should be compact');
  if (polishScreenshots) {
    await mkdir(polishScreenshots,{recursive:true});
    await page.screenshot({path:join(polishScreenshots,'commands-desktop.png'),animations:'disabled'});
  }
  assert.equal(await message.inputValue(), '', 'Opening the command launcher must not insert draft text');
  await message.press('Escape');
  assert.equal(await commandLauncher.getAttribute('aria-expanded'), 'false');
  assert.equal(await message.inputValue(), '');
  assert.equal((await readChat()).id, null, 'The launcher must not send a prompt');
  await message.fill('');
  await message.fill('/');
  assert.equal(await commands.isVisible(), true, 'Typing / should reveal workspace commands');
  await message.press('Escape');
  assert.equal(await commands.isVisible(), false);
  assert.equal(await message.inputValue(), '/');
  await message.press('Enter');
  assert.equal(await commands.isVisible(), true);
  await message.fill('/fi');
  assert.equal(await commands.getByRole('button').count(), 1);
  await message.press('ArrowDown');
  assert.equal(await commands.getByRole('button', {name: /\/file/}).evaluate(el => el === document.activeElement), true);
  await page.keyboard.press('Enter');
  assert.match(await message.inputValue(), /```file notes\.md/);
  assert.equal(await commands.isVisible(), false);
  assert.equal((await readChat()).id, null);
  // Configuration-disabled Workspace must intercept its command without
  // sending the text to the backend or creating a conversation.
  await message.fill('/bridge-config fixture-private-argument');
  await send.click();
  await says(page, '#status', 'Usage: /bridge-config [backend]. Do not enter credentials in chat.');
  assert.equal((await readChat()).id, null);
  await message.fill('/backend');
  await send.click();
  if (await page.locator('#open-configuration').count()) {
    await page.getByRole('combobox',{name:'Default backend',exact:true}).waitFor();
    await page.getByRole('button',{name:'Back to chats'}).click();
  } else await says(page, '#status', 'No host-approved backend choices for this chat.');
  await message.fill('/backend status');
  await send.click();
  await says(page, '#status', 'Backend:');
  await message.fill('/commands all');
  await send.click();
  await says(page, '#status', 'No additional backend commands are available for this chat yet.');
  assert.equal((await readChat()).id, null);
  if (await page.locator('#open-configuration').count() === 0) {
    await message.fill('/bridge-config soulsteads model');
    await send.click();
    await says(page, '#status', 'Configuration editing is disabled by the host.');
    assert.equal((await readChat()).id, null);
  }
  await message.fill('/help');
  await send.click();
  assert.equal(await commands.isVisible(), true);
  assert.equal(await message.inputValue(), '/');
  assert.deepEqual(await commands.locator('button').evaluateAll(buttons => buttons.map(button => button.dataset.command)),
    ['/search','/file','/status','/backend','/model','/bridge-config','/stop','/help']);
  await commands.getByRole('button', {name: /\/search/}).click();
  assert.equal(await page.getByRole('searchbox', {name: 'Find chats or agents'}).evaluate(el => el === document.activeElement), true);
  assert.equal(await message.inputValue(), '');
  await page.getByRole('button', {name: 'Create a file'}).click();
  assert.match(await message.inputValue(), /```file notes\.md/);
  assert.equal(await message.evaluate(el => el.value.slice(el.selectionStart, el.selectionEnd)), '[describe what you need]');
  await message.fill('');
  await page.getByRole('button', {name: 'Plan a project'}).click();
  assert.equal(await message.inputValue(), 'Help me plan ');
  await message.fill('Test newline');
  await message.dispatchEvent('keydown', {key: 'Enter', isComposing: true});
  await message.press('Shift+Enter');
  assert.equal(await message.inputValue(), 'Test newline\n');
  assert.equal((await readChat()).id, null);
  const firstMessage = '<fixture-title> First browser message';
  await message.fill(firstMessage);
  // A one-pixel image created by Chromium, not an external fixture asset.
  const data = await page.evaluate(() => {
    const canvas = document.createElement('canvas');
    canvas.width = canvas.height = 1;
    return canvas.toDataURL('image/png').split(',')[1];
  });
  const attachment = {name: 'pixel.png', mimeType: 'image/png', buffer: Buffer.from(data, 'base64')};
  const chooser = page.waitForEvent('filechooser');
  await page.getByLabel('Attach images').click();
  await (await chooser).setFiles(attachment);
  await says(page, '#image-selection', 'pixel.png');
  const previews = page.getByRole('list', {name:'Selected images'});
  assert.equal(await previews.getByRole('listitem').count(),1);
  const size = `${attachment.buffer.length} bytes`; // one-pixel PNG is below 1 KiB
  assert.ok(attachment.buffer.length < 1024);
  const pixel = previews.getByRole('button', {name:`Remove pixel.png (${size})`, exact:true});
  const extra = previews.getByRole('button', {name:`Remove extra.png (${size})`, exact:true});
  // A second picker action appends rather than replacing the first file.
  await page.getByLabel('Attach images').setInputFiles({...attachment, name:'extra.png'});
  await says(page, '#image-selection', '2 images attached');
  assert.equal(await previews.getByRole('listitem').count(),2);
  assert.equal(await pixel.isVisible(),true);
  assert.equal(await extra.isVisible(),true);
  // The configured count cap is still enforced during subsequent picks.
  await page.getByLabel('Attach images').setInputFiles({...attachment, name:'third.png'});
  await says(page, '#image-error', 'third.png: at most 2 images per message');
  assert.equal(await previews.getByRole('listitem').count(),2);
  assert.equal(await pixel.isVisible(),true);
  assert.equal(await extra.isVisible(),true);
  assert.equal(await message.inputValue(),firstMessage);
  assert.equal(await previews.getByText('third.png',{exact:true}).count(),0);
  // The agent allows PNG only. An unsupported selection is rejected now,
  // preserving both accepted attachments and the prompt rather than failing at send.
  await page.getByLabel('Attach images').setInputFiles({name:'unsupported.txt', mimeType:'text/plain', buffer:Buffer.from('fixture')});
  await says(page, '#image-error', 'unsupported.txt: format not supported for this agent');
  assert.equal(await previews.getByRole('listitem').count(),2);
  assert.equal(await message.inputValue(),firstMessage);
  assert.equal(await previews.getByText('unsupported.txt',{exact:true}).count(),0);
  await extra.click();
  assert.equal(await previews.getByRole('listitem').count(),1);
  assert.equal(await message.inputValue(),firstMessage);
  assert.equal(await commandLauncher.isEnabled(),false);
  await page.waitForFunction(() => document.querySelector('#image-previews img')?.naturalWidth === 1);
  assert.equal(await pixel.isVisible(),true);
  assert.equal(await previews.getByText('extra.png',{exact:true}).count(),0);
  if (polishScreenshots) {
    await mkdir(polishScreenshots,{recursive:true});
    await page.screenshot({path:join(polishScreenshots,'composer-desktop.png'),animations:'disabled'});
  }
  await page.getByRole('button', {name: 'Clear attachments'}).click();
  assert.equal(await page.locator('#image-selection').isVisible(), false);
  assert.equal(await message.inputValue(), firstMessage);
  await page.getByLabel('Attach images').setInputFiles(attachment);
  // Lose the response after the first send is durably admitted. Do not replay it.
  await page.setViewportSize({width: 390, height: 430});
  let sendRequests = 0;
  const countSend = request => {
    if (request.method() === 'POST' && new URL(request.url()).pathname === `${path}/turns`) sendRequests++;
  };
  page.on('request', countSend);
  await page.route(`**${path}/turns`, async route => {
    assert.equal(route.request().method(), 'POST');
    assert.equal((await route.fetch()).status(), 202);
    await route.abort('failed');
  }, {times: 1});
  await send.click();
  await says(page, '#draft-conflict-message', 'Could not confirm the send.');
  assert.equal(await message.inputValue(), firstMessage);
  assert.equal(await send.isDisabled(), true);
  const first = await waitFor(readChat, row => row.turns[0]?.state === 'completed', gateway);
  assert.equal(first.turns.length, 1);
  const recovery = page.getByRole('button', {name: 'Refresh chat before sending'});
  await page.locator('#transcript .chat-agent').getByText(first.turns[0].reply, {exact: true}).waitFor();
  assert.equal(await retry.isVisible(), false);
  assert.equal(await send.isDisabled(), true, 'A successful background read must not unlock an unconfirmed send');
  assert.equal(await recovery.isVisible(), true, 'An unconfirmed send must show the composer recovery action');
  assert.match(await page.locator('#draft-conflict-message').textContent(), /could not confirm/i);
  const recoveryPlacement = await page.locator('#draft-conflict').evaluate(el => {
    const box = el.getBoundingClientRect();
    return {top: box.top, bottom: box.bottom, height: innerHeight, focus: document.activeElement.id};
  });
  assert.ok(recoveryPlacement.top >= -1 && recoveryPlacement.bottom <= recoveryPlacement.height + 1,
    `Recovery must be in view: ${JSON.stringify(recoveryPlacement)}`);
  await recovery.click();
  await says(page, '#status', 'Check the transcript before resending.');
  assert.equal(await recovery.isVisible(), false);
  assert.equal(await message.inputValue(), firstMessage);
  await says(page, '#image-selection', 'pixel.png');
  assert.equal(await send.isEnabled(), true);
  assert.equal(sendRequests, 1, 'Refreshing an unconfirmed send must not POST the retained draft');
  assert.deepEqual((await readChat()).turns.map(turn => turn.id), [first.turns[0].id]);
  page.off('request', countSend);
  await page.setViewportSize({width: 1280, height: 800});
  await says(page, '#detail-heading', title);
  await page.locator('#transcript .chat-agent').getByText(first.turns[0].reply, {exact: true}).waitFor();
  await assertTurnStatusExposed(page, 'after the first turn');
  assert.equal((await readChat()).id, first.id);
  const controls = `/api/conversations/${first.id}`;
  await message.fill('Keep the draft across chat navigation');
  await page.keyboard.press('Control+k');
  const chatSearch = page.getByRole('searchbox', {name: 'Find chats or agents'});
  assert.equal(await chatSearch.evaluate(el => el === document.activeElement), true);
  await chatSearch.fill('project previous');
  await says(page, '#conversation-results', '0 direct, 1 earlier');
  await chatSearch.press('Enter');
  await says(page, '#detail-hint', 'Read-only history');
  assert.equal(new URL(page.url()).hash, `#chat-${archiveId}`);
  await page.goBack();
  await says(page, '#detail-heading', title);
  assert.equal(await message.inputValue(), 'Keep the draft across chat navigation');
  await says(page, '#image-selection', 'pixel.png');
  assert.equal(new URL(page.url()).hash, `#chat-${first.id}`);
  await message.fill('');
  await page.goForward();
  await says(page, '#detail-hint', 'Read-only history');
  await chatSearch.fill('');
  const bookmarked = await browser.newContext({baseURL: origin, ignoreHTTPSErrors: proxyMode});
  try {
    const bookmarkPage = await bookmarked.newPage();
    await bookmarkPage.goto(`/#chat-${archiveId}`);
    assert.equal((await bookmarked.request.get(`/api/conversations/${archiveId}`)).status(), 401);
    assert.equal((await signIn(bookmarkPage)).status(), 303);
    await says(bookmarkPage, '#detail-hint', 'Read-only history');
    assert.equal(new URL(bookmarkPage.url()).hash, `#chat-${archiveId}`);
    assert.equal(await bookmarkPage.getByLabel('Message', {exact: true}).isVisible(), false);
  } finally {
    await bookmarked.close();
  }
  const archivedApi = `/api/conversations/${archiveId}`;
  const latestArchive = await (await context.request.get(archivedApi)).json();
  assert.deepEqual(latestArchive.turns.map(turn => turn.text),
    Array.from({length: 24}, (_, index) => `Legacy message ${String(index + 38).padStart(2, '0')}`),
    'Conversation detail returns the chronologically ascending recent window');
  assert.equal(latestArchive.before, deterministicId(37), 'The first older-page cursor identifies the oldest latest turn');
  const firstOlderPage = await (await context.request.get(`${archivedApi}/turns?before=${encodeURIComponent(latestArchive.before)}`)).json();
  assert.deepEqual(firstOlderPage.turns.map(turn => turn.text),
    Array.from({length: 24}, (_, index) => `Legacy message ${String(index + 14).padStart(2, '0')}`),
    'Opaque cursor pages are older-only and remain chronologically ascending');
  assert.equal(firstOlderPage.before, deterministicId(13));
  await says(page, '#transcript', 'Legacy reply 61');
  const clippedReply = page.locator(`#transcript [data-turn-id="${deterministicId(59)}"]`);
  assert.equal(await clippedReply.locator('.chat-status .message').textContent(),
    'Turn completed. Saved reply truncated. No reply text was retained.');
  assert.equal(await clippedReply.locator('.chat-agent').count(), 0);
  const archivedReply = page.locator(`#transcript [data-turn-id="${deterministicId(60)}"] .chat-agent .message`);
  const renderedUnderscores = await archivedReply.evaluate(node => ({
    literal: node.querySelectorAll('p')[1].textContent,
    emphasis: [...node.querySelectorAll('em')].map(el => el.textContent),
    strong: [...node.querySelectorAll('strong')].map(el => el.textContent),
    code: [...node.querySelectorAll('code')].map(el => el.textContent),
    links: [...node.querySelectorAll('a')].map(el => [el.textContent, el.getAttribute('href')]),
    escaped: node.querySelector('p:last-child')?.textContent,
  }));
  assert.deepEqual(renderedUnderscores, {
    literal: identifiers.join(' · '),
    emphasis: ['intentional', 'both', 'asterisk', 'See prefix_ and docs_name', '(https://example.com)', '(See https://example.com/docs)',
      'See https://example.com/docs', 'See https://example.com/docs', '[See https://example.com/a_]', 'Read https://example.com/a_b', 'Outer See https://example.com/path_ and finish.',
      'separate phrase', 'https://example.com/code_ and <x_> source',
      'See (https://example.com/path_) for details', 'Read https://example.com/path_ for details',
      'See https://example.com/docs', 'another', 'See https://example.com/docs', 'read https://example.com/guide', 'word'],
    strong: ['strong', 'both', 'bold', 'Read https://example.com/guide', 'See https://example.com/path_ and finish', '[https://example.com/a_b(c)]', 'bold'],
    code: ['prefix_', 'https://example.com/code_'],
    links: [
      ['docs_name', 'https://example.com/foo_'],
      ['https://example.com', 'https://example.com'],
      ['https://example.com/docs', 'https://example.com/docs'],
      ['https://example.com/docs', 'https://example.com/docs'],
      ['https://example.com/docs', 'https://example.com/docs'],
      ['https://example.com/a_', 'https://example.com/a_'],
      ['https://example.com/a_b', 'https://example.com/a_b'],
      ['https://example.com/guide', 'https://example.com/guide'],
      ['https://example.com/path_', 'https://example.com/path_'],
      ['https://example.com/standalone_', 'https://example.com/standalone_'],
      ['https://example.com/path_', 'https://example.com/path_'],
      ['https://example.com/path_', 'https://example.com/path_'],
      ['https://example.com/path_', 'https://example.com/path_'],
      ['https://example.com/docs', 'https://example.com/docs'],
      ['https://example.com/docs', 'https://example.com/docs'],
      ['https://example.com/guide', 'https://example.com/guide'],
      ['https://example.com/a_b(c)', 'https://example.com/a_b(c)'],
      ['https://example.com/a_b(c)_', 'https://example.com/a_b(c)_'],
      ['https://example.com/path_', 'https://example.com/path_'],
    ],
    escaped: '_literal_ and _ not emphasis _; _word; _bold.',
  }, 'Read-only replies preserve underscores in identifiers without stripping real Markdown emphasis');

  assert.equal(await page.getByRole('button', {name: 'Load older messages', exact: true}).isVisible(), true);
  assert.equal(await page.getByLabel('Message', {exact: true}).isVisible(), false);
  const older = page.getByRole('button', {name: 'Load older messages', exact: true});
  assert.equal(await page.locator('#transcript > li').count(), 24, 'The initial transcript contains only the latest window');
  const readAnchor = () => page.locator('#transcript > li').evaluateAll(items => {
    const port = document.querySelector('.transcript-scroll').getBoundingClientRect();
    for (const item of items) {
      const rect = item.getBoundingClientRect();
      if (rect.bottom > port.top && rect.top < port.bottom) {
        return {id: item.dataset.turnId, top: rect.top - port.top};
      }
    }
  });
  const scrollToTurn = index => page.locator('#transcript > li')
    .filter({has: page.getByText(`Legacy message ${String(index).padStart(2, '0')}`, {exact: true})})
    .evaluate(row => row.scrollIntoView({block: 'start'}));
  const olderUrl = `${origin}${archivedApi}/turns?*`;
  const ready = Promise.withResolvers();
  const release = Promise.withResolvers();
  const holdOlder = async route => {
    try {
      const response = await route.fetch({timeout: 5000});
      ready.resolve(response.status());
      await release.promise;
      await route.fulfill({response});
    } catch {
      ready.resolve(0);
      await route.abort();
    }
  };
  await page.route(olderUrl, holdOlder, {times: 1});
  let readingPosition;
  try {
    await older.focus();
    const requestPosition = await readAnchor();
    const [responseStatus] = await Promise.all([ready.promise, page.waitForRequest(olderUrl), older.press('Enter')]);
    assert.equal(responseStatus, 200, 'Paging uses the genuine history response');
    await scrollToTurn(43);
    readingPosition = await readAnchor();
    assert.notEqual(readingPosition.id, requestPosition.id, 'The reader moved during the pending history request');
  } finally {
    release.resolve();
  }
  await says(page, '#transcript', 'Legacy reply 14');
  const afterPaging = await readAnchor();
  assert.equal(afterPaging.id, readingPosition.id, 'Delayed paging keeps the row the reader moved to');
  assert.ok(Math.abs(afterPaging.top - readingPosition.top) < 1, 'Delayed paging keeps the row at the same offset');
  assert.equal(await page.locator('#transcript > li').count(), 48, 'Loading older history prepends one full contiguous page');
  assert.equal(await page.locator('#transcript .chat-you').first().textContent(), 'YouLegacy message 14');
  assert.equal(await page.evaluate(() => document.activeElement?.id), 'load-older',
    'Loading older messages keeps keyboard focus on its control');
  await older.click();
  await page.getByText('Legacy message 01', {exact: true}).waitFor();
  assert.equal(await page.locator('#transcript > li').count(), 61, 'Repeated paging reaches the beginning without duplicates');
  assert.equal(await older.count(), 0, 'The older-page control disappears when there is no earlier page');
  await page.getByRole('button', {name: 'history', exact: true}).click();
  await message.waitFor({state: 'visible'});
  await older.click();
  await says(page, '#transcript', 'Legacy reply 14');
  // Playwright may finish setting the viewport before Workspace restores its
  // reading position in a resize frame. Settle that frame before scrolling
  // deliberately or reading an anchor for a different journey.
  const settleHistoryLayout = () =>
    page.evaluate(() => new Promise(resolve => requestAnimationFrame(() => requestAnimationFrame(resolve))));
  const resizeHistory = async viewport => {
    await page.setViewportSize(viewport);
    await settleHistoryLayout();
  };
  await resizeHistory({width: 411, height: 814});
  await message.fill('Unsent draft while resizing');
  await message.evaluate(element => element.setSelectionRange(2, 7));
  await page.getByText('Legacy message 24', {exact: true}).evaluate(text => {
    const row = text.closest('li[data-turn-id]');
    const port = row.closest('.transcript-scroll');
    port.scrollTop += row.getBoundingClientRect().top - port.getBoundingClientRect().top + 3;
  });
  // Flush the scroll event at the original width before starting the reflow.
  await settleHistoryLayout();
  const anchorBeforeResize = await readAnchor();
  assert.equal(anchorBeforeResize.id, deterministicId(23 + archivedTurns.length));
  for (const viewport of [{width: 749, height: 654}, {width: 411, height: 814}]) {
    await resizeHistory(viewport);
    const anchor = await readAnchor();
    assert.equal(anchor.id, anchorBeforeResize.id, 'Responsive reflow keeps the visible history row');
    assert.ok(Math.abs(anchor.top - anchorBeforeResize.top) < 1);
    assert.equal(await message.inputValue(), 'Unsent draft while resizing');
    assert.deepEqual(await message.evaluate(element =>
      [element === document.activeElement, element.selectionStart, element.selectionEnd]), [true, 2, 7]);
    assert.equal(await page.locator('#transcript > li').count(), 48, 'Responsive reflow keeps the loaded history');
  }
  await page.locator('.transcript-scroll').evaluate(element => { element.scrollTop = element.scrollHeight; });
  await settleHistoryLayout();
  await resizeHistory({width: 749, height: 654});
  await page.waitForFunction(() => {
    const port = document.querySelector('.transcript-scroll');
    return port.scrollHeight - port.scrollTop - port.clientHeight < 2;
  });
  await resizeHistory({width: 1280, height: 800});
  const historyPath = '/api/agents/history/chat';
  const draft = 'Keep this draft while refreshing history';
  await message.fill(draft);
  await scrollToTurn(16);
  await settleHistoryLayout();
  const beforeRefresh = await readAnchor();
  assert.equal(beforeRefresh.id, deterministicId(15 + archivedTurns.length),
    'The refresh journey starts on the intended older row after desktop layout settles');
  await page.locator('summary[aria-label="Chat options"]').click();
  const refreshResponse = page.waitForResponse(`${origin}${historyPath}`);
  await page.getByRole('button', {name: 'Refresh chat', exact: true}).click();
  assert.equal((await refreshResponse).status(), 200);
  await says(page, '#status', 'Chat refreshed.');
  assert.equal(await page.locator('#transcript > li').count(), 48, 'Refreshing the same chat retains the loaded page');
  const afterRefresh = await readAnchor();
  assert.equal(afterRefresh.id, beforeRefresh.id, 'Refreshing the same chat keeps the visible row');
  assert.ok(Math.abs(afterRefresh.top - beforeRefresh.top) < 1, 'Refreshing keeps the row at the same offset');
  assert.equal(await message.inputValue(), draft, 'Refreshing retains the unsent draft');
  await message.fill('');
  // Three fresh readers have not loaded an older page. Keep the first turn's
  // focused attachment on both layouts, without pinning a follower at the end.
  const pagingReaders = await Promise.all([
    {width: 1280, height: 800}, {width: 390, height: 844}, {width: 1280, height: 800},
  ].map(async (viewport, index) => {
    const context = await browser.newContext({baseURL: origin, ignoreHTTPSErrors: proxyMode, viewport});
    context.setDefaultTimeout(7500);
    const reader = await context.newPage();
    await reader.goto('/');
    assert.equal((await signIn(reader)).status(), 303);
    const history = reader.getByRole('button', {name: 'history', exact: true});
    await reader.getByLabel('Message', {exact: true}).waitFor();
    if (!(await history.isVisible())) await reader.getByRole('button', {name: 'Agents', exact: true}).click();
    await history.click();
    await says(reader, '#transcript', 'Legacy reply 61');
    assert.equal(await reader.locator('#transcript > li').count(), 24);
    const button = reader.getByRole('button', {name: 'Download history-notes.txt', exact: true});
    const offset = () => button.evaluate(node => node.getBoundingClientRect().top
      - node.closest('.transcript-scroll').getBoundingClientRect().top);
    if (index < 2) {
      await button.focus();
      await button.scrollIntoViewIfNeeded();
      assert.equal(await button.evaluate(node => node === document.activeElement), true);
    }
    let posts = 0;
    reader.on('request', request => {
      if (request.method() === 'POST' && new URL(request.url()).pathname.startsWith('/api/')) posts++;
    });
    return {context, reader, button, offset, before: index < 2 ? await offset() : null, posts: () => posts};
  }));
  const appendedText = 'A new turn while reading older messages';
  const queued = await context.request.post(`${historyPath}/turns`, {
    headers: {Origin: origin}, data: {revision: 62, text: appendedText},
  });
  assert.equal(queued.status(), 202);
  await says(page, '#transcript', appendedText);
  assert.equal(await page.locator('#transcript > li').count(), 49,
    'Polling a shifted latest page retains loaded history without a gap or duplicates');
  await older.click();
  await says(page, '#transcript', 'Legacy reply 01');
  assert.equal(await page.locator('#transcript > li').count(), 62,
    'After live polling, the older cursor still continues from the oldest loaded turn');
  for (const {context, reader, button, offset, before, posts} of pagingReaders) {
    await says(reader, '#transcript', appendedText);
    if (before === null) {
      assert.equal(await reader.locator('#transcript > li').count(), 24,
        'A reader following the latest turns retains a bounded transcript');
      assert.equal(await button.count(), 0);
    } else {
      assert.equal(await reader.locator('#transcript > li').count(), 25);
      assert.equal(await button.evaluate(node => node === document.activeElement), true,
        'Live polling cannot evict the focused action when the first page rolls over');
      assert.ok(Math.abs(await offset() - before) < 1, 'The focused attachment stays at the same reading offset');
      const downloadStarted = reader.waitForEvent('download');
      await button.click();
      const file = await downloadStarted;
      assert.equal(file.suggestedFilename(), 'history-notes.txt');
      assert.equal(await readFile(await file.path(), 'utf8'), 'First-page attachment.\n');
    }
    assert.equal(posts(), 0, 'Observing an update and downloading the attachment do not POST a turn');
    await context.close();
  }
  await page.getByRole('button', {name: 'research', exact: true}).click();
  await says(page, '#transcript', first.turns[0].reply);
  assert.equal((await guest.request.get(path)).status(), 401);
  await message.fill('Keep the draft when collapsing the sidebar');
  const desktopSearch = page.getByRole('searchbox', {name: 'Find chats or agents'});
  await desktopSearch.fill('research');
  assert.equal(await desktopToggle.getAttribute('aria-expanded'), 'true', 'Desktop stays open after selecting a chat');
  const expandedWidth = (await message.boundingBox()).width;
  await desktopToggle.focus();
  await page.keyboard.press('Enter');
  assert.equal(await desktopToggle.getAttribute('aria-expanded'), 'false');
  assert.equal(await desktopSearch.isVisible(), false);
  assert.equal(await desktopToggle.evaluate(el => el === document.activeElement), true);
  assert.ok((await message.boundingBox()).width > expandedWidth, 'Collapsing the sidebar should widen the chat');
  assert.equal(await message.inputValue(), 'Keep the draft when collapsing the sidebar');
  await says(page, '#detail-heading', title);
  await page.setViewportSize({width: 375, height: 812});
  assert.equal(await desktopSearch.isVisible(), false);
  await page.setViewportSize({width: 1280, height: 800});
  assert.equal(await desktopSearch.isVisible(), false, 'Desktop collapse should survive a viewport change');
  await page.keyboard.press('Space');
  assert.equal(await desktopToggle.getAttribute('aria-expanded'), 'true');
  assert.equal(await desktopSearch.inputValue(), 'research');
  assert.equal(await page.getByRole('button', {name: title, exact: true}).getAttribute('aria-current'), 'true');
  await message.fill('');
  await says(page, '#image-selection', 'pixel.png');
  await page.getByRole('button', {name: 'Clear attachments', exact: true}).click();
  assert.equal(await page.locator('#image-selection').isVisible(), false);
  const transcript = await (await context.request.get(path)).json();
  assert.equal(transcript.turns.length, 1);
  assert.equal(transcript.turns[0].text, firstMessage);
  assert.equal(transcript.turns[0].attachments, 1);
  assert.equal(transcript.turns[0].reply.startsWith(`${firstMessage} via `), true);
  await says(page, '#transcript', transcript.turns[0].reply);
  const promptBox = await page.locator('#prompt').boundingBox();
  const sentBox = await page.locator('.chat-you').boundingBox();
  assert.ok(Math.abs((sentBox.x + sentBox.width) - (promptBox.x + promptBox.width)) < 1,
    'Outgoing bubble and composer should share a right edge when the history does not scroll');
  const replyBox = await page.locator('#transcript .chat-agent').boundingBox();
  assert.ok(Math.abs(replyBox.x - promptBox.x) < 1, 'Agent reply and composer should share a left edge');
  assert.ok(replyBox.width > sentBox.width, 'Agent replies get more reading room than outgoing messages');
  assert.notEqual(await page.locator('.chat-you').evaluate(node => getComputedStyle(node).backgroundColor),
    await page.locator('#transcript .chat-agent').evaluate(node => getComputedStyle(node).backgroundColor),
    'The two message roles have distinct surfaces');
  const composerBorder = () => page.locator('#prompt').evaluate(node => getComputedStyle(node).borderTopColor);
  await page.locator('#detail-heading').focus();
  const restingBorder = await composerBorder();
  await message.focus();
  assert.notEqual(await composerBorder(), restingBorder, 'Focusing the message field highlights its composer');
  // A second device opens the same agent chat without choosing a session.
  const narrow = await browser.newContext({baseURL: origin, ignoreHTTPSErrors: true,
    viewport: {width: 375, height: 812}});
  narrow.setDefaultTimeout(7500);
  const mobile = await narrow.newPage();
  mobile.on('pageerror', error => errors.push(error.message));
  mobile.on('dialog', dialog => dialog.accept());
  await mobile.goto('/');
  assert.equal(new URL(mobile.url()).pathname, '/login');
  assert.equal(await mobile.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  assert.equal((await signIn(mobile)).status(), 303);
  const conversationsButton = mobile.getByRole('button', {name: 'Agents', exact: true});
  await conversationsButton.click();
  await mobile.getByRole('button', {name: title, exact: true}).click();
  await says(mobile, '#transcript', transcript.turns[0].reply);
  assert.equal(await mobile.getByRole('searchbox').isVisible(), false, 'Opening a thread should collapse the mobile sidebar');
  assert.equal(await mobile.getByRole('button', {name: 'Agents', exact: true}).getAttribute('aria-expanded'), 'false');
  for (const viewport of [{width: 320, height: 660}, {width: 375, height: 812}, {width: 411, height: 814}, {width: 749, height: 654}]) {
    await mobile.setViewportSize(viewport);
    const composer = mobile.getByLabel('Message', {exact: true});
    await composer.fill('');
    const launcher = mobile.getByRole('button', {name:'Workspace commands',exact:true});
    await launcher.click();
    assert.equal(await composer.inputValue(),'');
    const palette = await mobile.getByRole('group', {name: 'Workspace commands'}).boundingBox();
    assert.equal(await mobile.evaluate(()=>{
      const rows=[...document.querySelectorAll('#command-options button:not([hidden])')].map(row=>row.getBoundingClientRect());
      return rows.every((row,index)=>!index || row.top-rows[index-1].bottom<=1);
    }),true,'Command list must not add blank rows between options');
    assert.ok(palette && palette.x >= 0 && palette.x + palette.width <= viewport.width,
      `The command menu should fit the ${viewport.width}px viewport`);
    if (polishScreenshots && [411,749].includes(viewport.width)) {
      await mobile.screenshot({path:join(polishScreenshots,`commands-${viewport.width}x${viewport.height}.png`),animations:'disabled'});
    }
    await composer.press('Escape');
    await composer.fill('');
    assert.equal(await mobile.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
    for (const selector of ['#message', '#images', '#send']) {
      const box = await mobile.locator(selector).boundingBox();
      assert.ok(box && box.width > 0 && box.x >= 0 && box.x + box.width <= viewport.width,
        `${selector} must fit at ${viewport.width}px`);
    }
    const [draft, attach, send] = await Promise.all(['#message', '#attachments', '#send'].map(sel => mobile.locator(sel).boundingBox()));
    assert.ok(Math.abs(attach.y - send.y) < 1 && Math.abs(attach.height - send.height) < 1,
      'Mobile attachment and send controls should share a row and height');
    assert.ok(attach.width >= 44 && attach.height >= 44, 'Image attachment stays easy to tap');
    assert.ok(attach.x + attach.width <= draft.x && draft.x + draft.width <= send.x,
      'Compact composer should place the input between its actions');
    assert.ok(draft.y + draft.height <= viewport.height && send.y + send.height <= viewport.height,
      `The complete composer must be in view at ${viewport.width}px`);
  }
  await mobile.setViewportSize({width: 320, height: 540});
  const enlargedDraft = 'Check that enlarged text leaves room for this unsent draft. '.repeat(8);
  const enlargedMessage = mobile.getByRole('textbox', {name: 'Message', exact: true});
  const enlargedSend = mobile.getByRole('button', {name: 'Send message'});
  await enlargedMessage.fill(enlargedDraft);
  await mobile.locator('html').evaluate(element => { element.style.fontSize = '200%'; });
  assert.deepEqual(await mobile.evaluate(() => {
    const bounds = selector => document.querySelector(selector).getBoundingClientRect();
    return {
      overflow: document.documentElement.scrollWidth - document.documentElement.clientWidth,
      stacked: bounds('#send').top >= bounds('#message').bottom,
      history: bounds('.transcript-scroll').height >= 96,
      header: bounds('#detail-heading').width > bounds('.thread-options').width,
      imageHint: bounds('#image-limits').right <= innerWidth,
    };
  }), {overflow: 0, stacked: true, history: true, header: true, imageHint: true});
  await mobile.getByLabel('Attach images').focus();
  await mobile.keyboard.press('Tab');
  assert.equal(await enlargedMessage.evaluate(element => document.activeElement === element), true);
  await mobile.keyboard.press('Tab');
  assert.equal(await enlargedSend.evaluate(element => {
    const {top, bottom, left, right} = element.getBoundingClientRect();
    return document.activeElement === element && element.matches(':focus-visible')
      && top >= 0 && bottom <= innerHeight && left >= 0 && right <= innerWidth;
  }), true, 'Tab reaches the visible Send button below the enlarged composer');
  assert.equal(await enlargedMessage.inputValue(), enlargedDraft);
  await enlargedMessage.fill('');
  await mobile.locator('html').evaluate(element => { element.style.removeProperty('font-size'); });
  await mobile.setViewportSize({width: 375, height: 812});
  await conversationsButton.click();
  assert.equal(await conversationsButton.getAttribute('aria-expanded'), 'true');
  await mobile.getByText('Settings', {exact: true}).click();
  await mobile.getByLabel('Default agent on open').selectOption('build');
  await mobile.getByLabel('Show live progress').uncheck();
  await mobile.getByRole('button', {name: 'Save settings'}).click();
  await says(mobile, '#status', 'Settings saved.');
  await mobile.getByLabel('Message', {exact: true}).fill('Hold for cancellation');
  await mobile.getByRole('button', {name: 'Send message'}).click();
  const runningResponse = await waitFor(async () => {
    const response = await narrow.request.get(path);
    const row = await response.json();
    return {row, tag: response.headers().etag};
  }, response => Boolean(response.row.progress?.text), gateway);
  const running = runningResponse.row;
  assert.equal(await mobile.locator('#progress').isVisible(), false);
  await says(mobile, '#turn-state', 'Agent is working');
  const activity = mobile.locator('#turn-activity');
  assert.equal(await activity.isVisible(), true);
  assert.equal(await activity.textContent(), '...');
  assert.equal(await activity.getAttribute('aria-hidden'), 'true');
  assert.equal(await mobile.getByText('Agent is working…').isVisible(), true);
  await mobile.emulateMedia({reducedMotion: 'no-preference'});
  await mobile.waitForFunction(() => document.getElementById('turn-activity').getAnimations({subtree: true}).length === 3);
  await mobile.emulateMedia({reducedMotion: 'reduce'});
  assert.equal(await activity.evaluate(el => el.getAnimations({subtree: true}).length), 0);
  assert.equal((await guest.request.post(`${controls}/turns/${running.turns.at(-1).id}/cancel`, {headers: {Origin: origin}})).status(), 401);
  assert.equal(await mobile.getByRole('button', {name: 'Stop generation'}).isVisible(), true);
  assert.equal(await mobile.locator('#send-icon').isVisible(),false,'Stop hides the send arrow');
  assert.equal(await mobile.locator('#stop-icon').isVisible(),true,'Stop shows the square icon');
  if (polishScreenshots) await mobile.screenshot({path:join(polishScreenshots,'composer-stop-mobile.png'),animations:'disabled'});
  const mobileMessage = mobile.getByLabel('Message', {exact: true});
  await mobileMessage.fill('/status');
  await mobileMessage.press('Enter');
  await says(mobile, '#status', 'Agent is working');
  await mobileMessage.fill('/cancel');
  await mobileMessage.press('Enter');
  await says(mobile, '#turn-state', 'Turn cancelled.');
  assert.equal(await mobile.locator('#status').textContent(), '', 'The cancelled turn clears its pending Stop notice');
  const settledResponse = await narrow.request.get(path, {headers: {'If-None-Match': runningResponse.tag}});
  assert.equal(settledResponse.status(), 200, 'A terminal turn invalidates its running representation');
  const settled = await settledResponse.json();
  assert.equal(settled.revision, running.revision, 'Settlement must be observed without an admission revision bump');
  assert.equal(settled.turns.at(-1).id, running.turns.at(-1).id);
  assert.equal(settled.turns.at(-1).state, 'cancelled');
  assert.equal(await activity.isVisible(), false);
  assert.equal(await mobile.locator('#turn-state').evaluate(el => getComputedStyle(el).clipPath), 'none');
  assert.equal(await conversationsButton.getAttribute('aria-expanded'), 'true');
  await mobile.getByRole('button', {name: 'build', exact: true}).click();
  await says(mobile, '#detail-heading', 'build');
  assert.equal((await (await narrow.request.get('/api/agents/build/chat')).json()).id, null);
  assert.equal(await mobile.locator('#transcript').textContent(), '');
  assert.equal(await mobile.getByLabel('Attach images').isVisible(), false);
  assert.equal(await mobile.locator('#image-limits').isVisible(), false);
  await mobile.getByLabel('Message', {exact: true}).fill('Second agent chat');
  await mobile.getByLabel('Message', {exact: true}).press('Enter');
  await says(mobile, '#detail-heading', 'build');
  await says(mobile, '#turn-state', 'Turn completed.');
  assert.equal(await mobile.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);

  await conversationsButton.click();
  const search = mobile.getByRole('searchbox', {name: 'Find chats or agents'});
  const saved = mobile.getByRole('list', {name: 'Direct chats'});
  await mobile.getByLabel('Message', {exact: true}).fill('Keep this unsent draft');
  await search.fill('  RESEARCH  ');
  assert.equal(await saved.getByRole('button').count(), 1);
  assert.equal(await saved.getByRole('button', {name: 'research', exact: true}).count(), 1);
  await says(mobile, '#conversation-results', '1 direct, 1 earlier');
  assert.equal(await mobile.getByLabel('Message', {exact: true}).inputValue(), 'Keep this unsent draft');
  await says(mobile, '#detail-heading', 'build');
  await search.fill('BUILD');
  assert.equal(await saved.getByRole('button').count(), 1);
  assert.equal(await saved.getByRole('button', {name: 'build', exact: true}).count(), 1);
  await search.fill('missing');
  await says(mobile, '#conversation-results', 'No chats or agents match your search.');
  assert.equal(await saved.getByRole('button').count(), 0);
  await search.fill('');
  assert.equal(await saved.getByRole('button').count(), 5);

  await stop(gateway);
  assert.equal(gateway.exitCode, 0, gateway.diagnostic);
  gateway = start(binary, ['--serve', '--config', manifest], {});
  await waitFor(async () => (await guest.request.get('/login', {timeout: 750})).status(), code => code === 200, gateway);
  assert.equal((await narrow.request.get('/api/workspace')).status(), 401, 'Restart revokes old sessions');
  await mobile.reload();
  assert.equal((await signIn(mobile)).status(), 303);
  await page.reload();
  await new Promise(resolve => setTimeout(resolve, 1100));
  assert.equal((await signIn(page)).status(), 303);
  await page.getByRole('button', {name: 'research', exact: true}).click();
  await says(mobile, '#detail-heading', 'build');
  await mobile.locator('#transcript .chat-agent').getByText(/Second agent chat via /).waitFor();
  await conversationsButton.click();
  await mobile.getByRole('button', {name: 'research', exact: true}).click();
  await says(mobile, '#transcript', 'Turn cancelled.');
  await mobileMessage.fill('/fixture-native resumed browser message');
  await mobileMessage.press('Enter');
  await says(mobile, '#turn-state', 'Turn completed.');
  assert.equal(await mobileMessage.evaluate(el => el === document.activeElement), true,
    'Keyboard submission must leave the composer focused');
  await mobile.keyboard.type('Unsent follow-up');
  assert.equal(await mobileMessage.inputValue(), 'Unsent follow-up');
  const resumed = await (await context.request.get(path)).json();
  assert.deepEqual(resumed.turns.map(t => t.state), ['completed', 'cancelled', 'completed']);
  assert.equal(resumed.turns[2].text, '/fixture-native resumed browser message');
  assert.equal(resumed.turns[2].reply, transcript.turns[0].reply.replace(firstMessage, '/fixture-native resumed browser message'));

  // The echo fixture returns this text verbatim except for its session suffix.
  // Verify rich output, literal user text, and exact downloaded bytes after reload.
  const richPrompt = [
    '## Release notes', '**Status:** ready.', '<b data-fixture="literal">Not HTML</b>',
    '[Unsafe link](javascript:void(0))', '', '```file notes.txt', 'First line', '/sample/reports/report.txt', '```', '',
    '```file ../ignored.txt', 'Should stay inert', '```', '', 'End of notes.',
  ].join('\n');
  await mobileMessage.fill(richPrompt);
  await mobile.getByRole('button', {name: 'Send message'}).click();
  // A previous turn can still say "Turn completed." while this send is in flight.
  // Wait for the new turn to be saved before reloading.
  await waitFor(async () => (await context.request.get(path, {timeout: 750})).json(), row => {
    const turn = row.turns?.at(-1);
    return row.turns?.length === resumed.turns.length + 1 && turn?.text === richPrompt &&
      turn.state === 'completed' && Boolean(turn.reply);
  }, gateway);
  await mobile.reload();
  // The user message also contains the heading text; wait for the rendered agent reply.
  const releaseHeading = mobile.locator('#transcript .chat-agent').getByRole('heading', {name: 'Release notes', exact: true});
  await releaseHeading.waitFor({state: 'visible'});
  assert.equal(await releaseHeading.count(), 1);
  assert.equal(await mobile.locator('#transcript .chat-you').getByRole('heading', {name: 'Release notes'}).count(), 0);
  assert.equal(await mobile.locator('#transcript [data-fixture], #transcript a[href^="javascript:"]').count(), 0);
  const downloadStarted = mobile.waitForEvent('download');
  await mobile.getByRole('button', {name: 'Download notes.txt', exact: true}).click();
  const download = await downloadStarted;
  assert.equal(download.suggestedFilename(), 'notes.txt');
  assert.equal(await readFile(await download.path(), 'utf8'), 'First line\n/sample/reports/report.txt\n');
  assert.equal(await mobile.getByRole('button', {name: /Download .*ignored/}).count(), 0);

  // A second browser context updates the transcript while the download retains focus.
  const downloadButton = page.getByRole('button', {name: 'Download notes.txt', exact: true});
  await downloadButton.focus();
  await mobile.getByLabel('Message', {exact: true}).fill('A second-device update while download is focused');
  await mobile.getByRole('button', {name: 'Send message'}).click();
  const focusUpdate = await waitFor(async () => (await narrow.request.get(path)).json(), row =>
    row.turns.at(-1)?.text === 'A second-device update while download is focused' && row.turns.at(-1)?.state === 'completed', gateway);
  await says(page, '#transcript', focusUpdate.turns.at(-1).reply);
  await page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === 'Download notes.txt');
  assert.equal(await page.evaluate(() => document.activeElement?.getAttribute('aria-label')), 'Download notes.txt',
    'A transcript refresh must preserve focus on the same available download');

  // A retained draft stays guarded, with an in-view explanation and recovery action.
  await resizeHistory({width: 390, height: 430});
  const guardedDraft = page.getByLabel('Message', {exact: true});
  await guardedDraft.fill('Short draft');
  await guardedDraft.evaluate(field => {
    // Start with a visible single-line draft near the bottom, before typing wraps it.
    window.scrollBy(0, Math.ceil(field.getBoundingClientRect().bottom - innerHeight) + 2);
  });
  const compactComposer = await guardedDraft.boundingBox();
  await guardedDraft.fill('Keep this draft until I refresh');
  const beforeGuardComposer = await guardedDraft.boundingBox();
  const keyboardSizedSend = await send.boundingBox();
  assert.ok(beforeGuardComposer.height > compactComposer.height, 'The draft wraps and grows the composer');
  for (const control of [beforeGuardComposer, keyboardSizedSend]) {
    assert.ok(control.y >= 0 && control.y + control.height <= 430,
      'After several turns, the composer and Send remain in view with a keyboard-sized viewport');
  }
  assert.equal(await page.locator('.transcript-scroll').evaluate(el => el.scrollHeight > el.clientHeight), true,
    'The long chat now scrolls within its own history');
  await mobile.getByLabel('Message', {exact: true}).fill('Competing device update for draft guard');
  await mobile.getByRole('button', {name: 'Send message'}).click();
  const guardUpdate = await waitFor(async () => (await narrow.request.get(path)).json(), row =>
    row.turns.at(-1)?.text === 'Competing device update for draft guard' && row.turns.at(-1)?.state === 'completed', gateway);
  await says(page, '#status', 'Chat changed on another device. Refresh before sending.');
  await page.waitForFunction(() => document.querySelector('#draft-conflict')?.hidden === false);
  assert.equal(await guardedDraft.inputValue(), 'Keep this draft until I refresh');
  assert.equal(await page.getByRole('button', {name: 'Send message'}).isDisabled(), true);
  assert.equal(await page.locator('#draft-conflict p').isVisible(), true);
  const visibleGuide = await page.locator('#draft-conflict').evaluate(el => {
    const r = el.getBoundingClientRect();
    return r.top >= 0 && r.bottom <= innerHeight;
  });
  assert.equal(visibleGuide, true, 'The conflict explanation must be in view beside the composer');
  assert.equal(await page.locator('#status').evaluate(el => getComputedStyle(el).clipPath), 'inset(50%)',
    'Do not add a second visible banner for the prompt’s existing recovery guidance');
  const refreshDraft = page.getByRole('button', {name: 'Refresh chat before sending'});
  assert.equal(await refreshDraft.isVisible(), true);
  await guardedDraft.press('End');
  await guardedDraft.press('Shift+ArrowLeft');
  await guardedDraft.press('Shift+ArrowLeft');
  const draftSelection = await guardedDraft.evaluate(el => [el.selectionStart, el.selectionEnd]);
  await refreshDraft.focus();
  await page.keyboard.press('Enter');
  await says(page, '#status', 'Chat refreshed. Check the transcript before resending.');
  assert.equal(await guardedDraft.inputValue(), 'Keep this draft until I refresh');
  assert.equal(await guardedDraft.evaluate(el => el === document.activeElement), true,
    'Inline recovery must return keyboard focus to the retained draft');
  assert.deepEqual(await guardedDraft.evaluate(el => [el.selectionStart, el.selectionEnd]), draftSelection);
  assert.equal(await page.getByRole('button', {name: 'Send message'}).isDisabled(), false);
  assert.equal((await narrow.request.get(path).then(response => response.json())).turns.at(-1).text,
    guardUpdate.turns.at(-1).text, 'Refresh must not send or duplicate the retained draft');

  // Exercise the gateway's actual stale-revision refusal through the submit handler.
  const conflictDraft = 'Keep this draft after a rejected send';
  await page.setViewportSize({width: 320, height: 540});
  await page.evaluate(() => { document.documentElement.style.fontSize = '200%'; });
  await guardedDraft.fill(conflictDraft);
  const requestsBeforeConflict = sendRequests;
  page.on('request', countSend);
  await page.route(`**${path}/turns`, async route => {
    const body = route.request().postDataJSON();
    assert.equal(body.text, conflictDraft);
    const response = await route.fetch({postData: {...body, revision: guardUpdate.revision - 1}});
    assert.equal(response.status(), 409);
    await route.fulfill({response});
  }, {times: 1});
  await send.press('Enter');
  await says(page, '#draft-conflict-message', 'Send rejected.');
  assert.equal(await send.isDisabled(), true);
  assert.equal(await refreshDraft.isVisible(), true);
  await page.waitForFunction(() => document.activeElement === document.getElementById('draft-refresh'));
  assert.equal(await refreshDraft.evaluate(el => {
    const viewport = window.visualViewport;
    const group = el.closest('#draft-conflict').getBoundingClientRect();
    const action = el.getBoundingClientRect();
    return group.top >= -1 && group.bottom <= viewport.height + 1
      && el.matches(':focus-visible') && el.contains(document.elementFromPoint(
        action.left + action.width / 2, action.top + action.height / 2));
  }), true, 'Keyboard recovery must be visible and reachable at 320px with enlarged text');
  await refreshDraft.press('Enter');
  await says(page, '#status', 'Chat refreshed. Check the transcript before resending.');
  assert.equal(await guardedDraft.inputValue(), conflictDraft);
  await page.waitForFunction(() => !document.getElementById('send').disabled);
  assert.equal(sendRequests - requestsBeforeConflict, 1);
  assert.deepEqual((await readChat()).turns.map(turn => turn.id), guardUpdate.turns.map(turn => turn.id));
  page.off('request', countSend);
  await page.evaluate(() => { document.documentElement.style.removeProperty('font-size'); });

  await conversationsButton.click();
  await mobile.getByRole('button', {name: 'operations', exact: true}).click();
  await mobile.getByLabel('Message', {exact: true}).fill('workspace-approval');
  await mobile.getByRole('button', {name: 'Send message'}).click();
  await says(mobile, '#turn-state', 'Waiting for your decision.');
  await says(mobile, '#approval-panel', 'Run fixture command');
  await says(mobile, '#approval-panel', 'printf workspace-approval');
  assert.equal(await mobile.locator('#activity').isVisible(), false, 'Disabling live progress does not hide approvals');

  // A keyboard-height viewport must leave a readable history and let normal
  // focus scrolling reach the decisions, Stop, and composer with either rail state.
  await mobile.setViewportSize({width: 390, height: 430});
  const shortHistory = mobile.locator('.transcript-scroll');
  const shortStop = mobile.getByRole('button', {name: 'Stop generation'});
  const shortMessage = mobile.getByRole('textbox', {name: 'Message', exact: true});
  const controlInView = locator => locator.evaluate(element => {
    const box = element.getBoundingClientRect();
    return box.top >= -1 && box.bottom <= innerHeight + 1;
  });
  for (const railOpen of [false, true]) {
    await mobile.evaluate(() => window.scrollTo(0, 0));
    if (railOpen) await conversationsButton.click();
    assert.equal(await conversationsButton.getAttribute('aria-expanded'), String(railOpen));
    assert.ok((await shortHistory.boundingBox()).height >= 96, 'Pending approval leaves a readable history');
    for (const label of ['Deny: Run fixture command', 'Approve once: Run fixture command']) {
      const decision = mobile.getByRole('button', {name: label, exact: true});
      await decision.focus();
      assert.equal(await controlInView(decision), true, `${label} scrolls into view on focus`);
    }
    await mobile.keyboard.press('Tab');
    assert.equal(await shortMessage.evaluate(element => document.activeElement === element), true);
    assert.equal(await controlInView(shortMessage), true, 'Tab brings the composer into view');
    await mobile.keyboard.press('Tab');
    assert.equal(await shortStop.evaluate(element => document.activeElement === element), true);
    assert.equal(await controlInView(shortStop), true, 'The single composer Stop stays beside the input');
    assert.equal(await mobile.getByRole('button',{name:'Send message'}).count(),0,'Send becomes Stop rather than rendering a second button');
  }
  await conversationsButton.click();
  await mobile.setViewportSize({width: 375, height: 812});
  const approvalDetail = `${origin}/api/agents/operations/chat`;
  const getApprovalDetail = async () => (await narrow.request.get(approvalDetail)).json();
  const approvalControls = `${origin}/api/conversations/${(await getApprovalDetail()).id}`;
  const approvalUrl = detail => `${approvalControls}/turns/${detail.turns.at(-1).id}/approvals/${detail.progress.approvals[0].id}`;
  const approve = mobile.getByRole('button', {name: 'Approve once: Run fixture command', exact: true});
  const deny = mobile.getByRole('button', {name: 'Deny: Run fixture command', exact: true});
  const decisions = [];
  mobile.on('request', request => {
    if (request.method() === 'POST' && request.url().startsWith(`${approvalControls}/turns/`) && request.url().includes('/approvals/')) {
      decisions.push([request.url(), request.postDataJSON().decision]);
    }
  });
  const pendingApproval = await narrow.request.get(approvalDetail);
  const approvalTag = pendingApproval.headers().etag;
  const approvalSnapshot = await pendingApproval.json();
  const firstApproval = approvalUrl(approvalSnapshot);
  assert.equal((await narrow.request.get(approvalDetail, {headers: {'If-None-Match': approvalTag}})).status(), 304);
  let heldRead;
  // Hold detail reads after a failed response so stale state cannot unlock the buttons.
  await mobile.route(approvalDetail, async route => {
    if (route.request().method() === 'GET') await heldRead?.promise;
    await route.continue();
  });
  async function verifyBlockedUntilRead(action, url, respond, check, retireOlderRead) {
    await mobile.route(url, async route => {
      heldRead = Promise.withResolvers();
      await respond(route);
    }, {times: 1});
    try {
      const freshRead = mobile.waitForRequest(request => Boolean(heldRead) && request.method() === 'GET' && request.url() === approvalDetail);
      await action.click();
      await says(mobile, '#status', 'Decision could not be confirmed.');
      if (retireOlderRead) await retireOlderRead();
      await freshRead;
      check(await getApprovalDetail());
      assert.equal(await approve.isDisabled(), true, 'No retry before an authoritative read');
      assert.equal(await deny.isDisabled(), true, 'No alternative decision before an authoritative read');
    } finally {
      heldRead?.resolve();
      heldRead = undefined;
    }
  }
  // Hold the manual refresh's earlier real gateway snapshot, then attempt an
  // approval through the urgent lane. It stays locked after the failed POST
  // even when this old snapshot is released; only a newer GET may recover it.
  const staleCaptured = Promise.withResolvers(), releaseStale = Promise.withResolvers();
  let capturedStale = false;
  const staleRoute = async route => {
    if (!capturedStale && route.request().method() === 'GET'
      && !route.request().headers()['if-none-match']) {
      capturedStale = true;
      staleCaptured.resolve();
      await releaseStale.promise;
      await route.fulfill({status: 200, json: approvalSnapshot});
    } else await route.fallback();
  };
  await mobile.route(approvalDetail, staleRoute);
  try {
    await mobile.locator('summary[aria-label="Chat options"]').click();
    await mobile.getByRole('button', {name: 'Refresh chat', exact: true}).click();
    await Promise.race([staleCaptured.promise, new Promise((_, reject) =>
      setTimeout(() => reject(new Error('Manual refresh was not intercepted')), 7500))]);
    assert.equal(await mobile.locator('#reload').isDisabled(), true, 'Manual refresh owns the ordinary busy lock');
    assert.equal(await approve.isEnabled(), true, 'Approval remains available while refresh is waiting');
    assert.equal(await deny.isEnabled(), true);
    // Never send the first attempt to the fixture gateway.
    await verifyBlockedUntilRead(approve, firstApproval, route => route.fulfill({status: 503}),
      detail => assert.equal(approvalUrl(detail), firstApproval), async () => {
        releaseStale.resolve();
        await mobile.waitForFunction(() => !document.querySelector('#reload').disabled);
        await says(mobile, '#status', 'Decision could not be confirmed.');
        assert.equal(await approve.isDisabled(), true, 'Older manual refresh cannot reopen an unconfirmed approval');
        assert.equal(await deny.isDisabled(), true);
      });
  } finally {
    releaseStale.resolve();
    await mobile.unroute(approvalDetail, staleRoute);
  }
  await mobile.waitForFunction(() => [...document.querySelectorAll('#approval-items button')].filter(button => !button.disabled).length === 2,
    undefined, {timeout: 7500}).catch(error => assert.fail(`Both controls must recover for the same pending approval: ${error.message}`));
  await says(mobile, '#status', 'Approval is still pending. You can choose again.');
  assert.deepEqual(decisions, [[firstApproval, 'approve']], 'Recovery must not resend a decision');
  await approve.click();
  await says(mobile, '#turn-state', 'Turn completed.');
  await says(mobile, '#transcript', 'approved once');
  assert.equal(await mobile.locator('#status').textContent(), '', 'A completed approval has no submission notice');
  assert.equal(await mobile.locator('#approval-panel').isVisible(), false);
  const consumed = await narrow.request.get(approvalDetail, {headers: {'If-None-Match': approvalTag}});
  assert.equal(consumed.status(), 200, 'A pending approval validator cannot hide its removal');
  const consumedSnapshot = await consumed.json();
  assert.equal(consumedSnapshot.revision, approvalSnapshot.revision);
  assert.equal(consumedSnapshot.progress?.approvals.length ?? 0, 0);
  await mobile.getByLabel('Message', {exact: true}).fill('workspace-denial');
  await mobile.getByRole('button', {name: 'Send message'}).click();
  await says(mobile, '#turn-state', 'Waiting for your decision.');
  const secondApproval = approvalUrl(await getApprovalDetail());
  assert.notEqual(secondApproval, firstApproval);
  await verifyBlockedUntilRead(deny, secondApproval, async route => {
    const admitted = await route.fetch();
    assert.equal(admitted.status(), 202);
    await route.abort('failed'); // The gateway consumed it; the browser did not get the receipt.
  }, detail => assert.equal(detail.progress?.approvals.length ?? 0, 0));
  await says(mobile, '#status', 'The approval is no longer pending.');
  await says(mobile, '#turn-state', 'Turn completed.');
  assert.equal(await mobile.locator('#approval-panel').isVisible(), false, 'A consumed approval cannot be offered again');
  assert.deepEqual(decisions, [[firstApproval, 'approve'], [firstApproval, 'approve'], [secondApproval, 'deny']]);
  const history = await getApprovalDetail();
  assert.equal(history.turns.length, 2);
  assert.equal(history.turns[0].reply, 'approved once');
  assert.equal(history.turns[1].reply, 'denied safely');
  assert.equal(history.progress, null);

  // A fast turn must retain the shared presentation even if no poll saw it live.
  await conversationsButton.click();
  await mobile.getByText('Settings', {exact: true}).click();
  await mobile.getByLabel('Default agent on open').selectOption('operations');
  await mobile.getByLabel('Show live progress').check();
  await mobile.getByRole('button', {name: 'Save settings'}).click();
  await says(mobile, '#status', 'Settings saved.');
  await mobile.getByLabel('Message', {exact: true}).fill('workspace-tool-presentation');
  await mobile.getByRole('button', {name: 'Send message'}).click();
  await mobile.locator('#transcript .chat-agent').getByText('Activity demo done.').waitFor();
  await says(mobile, '#activity', 'release-checklist');
  const activityPanel = mobile.getByRole('region', {name: 'Tool activity'});
  async function assertSharedActivityLabels() {
    for (const [label, icon] of [['Loading skill release-checklist', '📚'], ['Reading', '📖'], ['Searching files', '🔎']]) {
      const row = activityPanel.getByRole('listitem').filter({has: mobile.getByText(label, {exact: true})});
      assert.equal(await row.locator('.tool-icon').textContent(), icon);
    }
  }
  const disclosure = activityPanel.locator('details').first();
  const summary = disclosure.locator(':scope > summary');
  assert.equal(await disclosure.evaluate(el => el.open), false, 'Tool output does not compete with a completed reply');
  assert.equal(await summary.innerText().then(text => /\b4 actions\b/.test(text)), true);
  assert.equal(await activityPanel.getByText(/Loading skill/).isVisible(), false);
  await mobile.setViewportSize({width: 390, height: 430});
  await shortHistory.evaluate(element => {
    if (element.scrollHeight <= element.clientHeight) throw new Error('The history fixture must overflow');
    element.scrollTop = element.scrollHeight;
  });
  await summary.focus();
  await mobile.keyboard.press('Enter');
  const firstTool = activityPanel.locator('#activity-items > li').first();
  await firstTool.waitFor();
  await mobile.waitForFunction(() => {
    const item = document.querySelector('#activity-items > li').getBoundingClientRect();
    const transcript = document.querySelector('.transcript-scroll');
    const top = transcript.getBoundingClientRect().top + transcript.clientTop;
    const visible = Math.min(item.bottom, top + transcript.clientHeight, innerHeight) - Math.max(item.top, top, 0);
    return visible >= Math.min(24, item.height);
  });
  assert.equal(await summary.evaluate(element => document.activeElement === element), true,
    'Revealing tool rows keeps keyboard focus on the disclosure');
  assert.equal(await activityPanel.getByText(/Loading skill/).isVisible(), true);
  assert.equal(await activityPanel.getByText(/Loading skill/).count(), 1);
  await assertSharedActivityLabels();
  const inlineCommand = activityPanel.locator('.tool-command-preview');
  assert.equal(await inlineCommand.isVisible(), true, 'Command is visible without opening its nested disclosure');
  assert.equal(await inlineCommand.textContent(), "printf 'workspace demo'");
  assert.equal(await activityPanel.getByText("printf 'workspace demo'", {exact: true}).count(), 1);
  await activityPanel.getByText('Show command', {exact: true}).click();
  await narrow.grantPermissions(['clipboard-read', 'clipboard-write']);
  await activityPanel.getByRole('button', {name: 'Copy command', exact: true}).click();
  await activityPanel.getByText('Copied', {exact: true}).waitFor();
  assert.equal(await mobile.evaluate(() => navigator.clipboard.readText()), `/usr/bin/bash -lc "printf 'workspace demo'"`);
  await activityPanel.getByText('Show output', {exact: true}).click();
  assert.equal(await activityPanel.locator('pre').filter({hasText: 'workspace demo'}).last().textContent(),
    '**literal** <b data-demo>output</b>\nworkspace demo');
  assert.equal(await activityPanel.locator('[data-demo]').count(), 0);
  await activityPanel.getByRole('button', {name: 'Copy output', exact: true}).click();
  await activityPanel.getByText('Copied', {exact: true}).nth(1).waitFor();
  assert.equal(await mobile.evaluate(() => navigator.clipboard.readText()),
    '**literal** <b data-demo>output</b>\nworkspace demo');
  assert.equal(await activityPanel.getByText('unselected skill output').count(), 0);
  assert.equal((await getApprovalDetail()).turns.at(-1).reply, 'Activity demo done.');
  await mobile.reload();
  await says(mobile, '#activity', 'release-checklist');
  assert.equal(await disclosure.evaluate(el => el.open), false);
  await summary.focus();
  await mobile.keyboard.press('Enter');
  await assertSharedActivityLabels();
  assert.equal(await activityPanel.getByText('Show command', {exact: true}).isVisible(), true);
  await activityPanel.getByText('Show output', {exact: true}).click();
  assert.equal(await activityPanel.getByRole('button', {name: 'Copy output', exact: true}).isVisible(), true);
  assert.equal(await mobile.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);
  assert.equal((await (await narrow.request.get(path)).json()).recentActivity, undefined,
    'Activity must not cross into a different agent’s conversation');
  assert.equal((await readFile(join(root, 'work', 'workspace.json'), 'utf8')).includes('release-checklist'), false,
    'Tool activity must not be written to the chat journal');
  // A second prompt must not replace the first turn's selected activity.
  const toolChat = await getApprovalDetail();
  const toolTurn = toolChat.turns.at(-1);
  assert.equal(toolTurn.activityAvailable, true);
  const priorTool = mobile.locator(`#transcript [data-turn-id="${toolTurn.id}"]`);
  const replay = `/api/conversations/${toolChat.id}/turns/${toolTurn.id}/activity`;
  let historicalReads = 0;
  mobile.on('request', request => { if (new URL(request.url()).pathname === replay) historicalReads++; });
  await mobile.getByLabel('Message', {exact: true}).fill('follow-up after tools');
  await mobile.getByRole('button', {name: 'Send message'}).click();
  const historySummary = priorTool.locator('.turn-tool-history > summary');
  await historySummary.waitFor();
  assert.equal(historicalReads, 0, 'Historical excerpts are fetched only on disclosure');
  assert.equal(await priorTool.getByText('Activity demo done.', {exact:true}).count(), 1);
  await historySummary.click();
  await priorTool.getByText('Loading skill release-checklist', {exact:true}).waitFor();
  assert.equal(historicalReads, 1);
  await priorTool.getByText('Show command', {exact:true}).click();
  assert.equal(await priorTool.locator('.tool-command-preview').textContent(), "printf 'workspace demo'");
  assert.equal(await priorTool.locator('pre:visible').filter({hasText: /printf 'workspace demo'/}).textContent(), `/usr/bin/bash -lc "printf 'workspace demo'"`);
  await mobile.reload();
  await historySummary.waitFor();
  assert.equal(await priorTool.locator('.turn-tool-history').evaluate(el => el.open), false);
  await historySummary.click();
  await priorTool.getByText('Loading skill release-checklist', {exact:true}).waitFor();
  const storedActivity = await narrow.request.get(replay);
  assert.equal(storedActivity.status(), 200);
  assert.match(storedActivity.headers()['cache-control'], /no-store/);
  assert.equal((await guest.request.get(replay)).status(), 401);
  const otherChat = await (await narrow.request.get(path)).json();
  if (otherChat.id && otherChat.id !== toolChat.id) {
    assert.equal((await narrow.request.get(`/api/conversations/${otherChat.id}/turns/${toolTurn.id}/activity`)).status(), 404);
  }
  // Move this turn beyond the latest page while leaving its log retained.
  // Only tool-bearing turns count against the process's eight-log cache.
  async function appendFixtureTurn(text) {
    const {revision} = await getApprovalDetail();
    const response = await narrow.request.post(`${approvalDetail}/turns`, {
      headers: {Origin: origin}, data: {revision, text},
    });
    assert.equal(response.status(), 202);
    return waitFor(getApprovalDetail,
      detail => detail.turns.at(-1)?.text === text && detail.turns.at(-1)?.state === 'completed',
      gateway);
  }
  for (let i = 1; i <= 24; i++) await appendFixtureTurn(`Retention fixture filler ${i}`);
  await mobile.reload();
  await says(mobile, '#transcript', 'Retention fixture filler 24');
  assert.equal(await priorTool.count(), 0, 'Original tool turn is now outside the latest page');
  await mobile.getByRole('button', {name: 'Load older messages', exact: true}).click();
  await historySummary.waitFor();
  await historySummary.click();
  await priorTool.getByText('Loading skill release-checklist', {exact: true}).waitFor();
  const originalCommand = priorTool.getByText('Show command', {exact: true});
  await originalCommand.click();
  assert.equal(await priorTool.locator('pre:visible').filter({hasText: /printf 'workspace demo'/}).count(), 1);

  for (let i = 1; i <= 8; i++) await appendFixtureTurn('workspace-tool-presentation');
  assert.equal((await narrow.request.get(replay)).status(), 404, 'Server evicted the original log');
  await historySummary.waitFor({state: 'detached'});
  assert.equal(await priorTool.count(), 1, 'Eviction leaves its older transcript turn intact');
  assert.equal(await priorTool.getByText('Activity demo done.', {exact: true}).count(), 1);
  assert.equal(await priorTool.locator('pre').count(), 0, 'Evicted command and output are removed from the DOM');
  const retainedDetail = await getApprovalDetail();
  const retained = retainedDetail.activityTurnIds;
  assert.equal(retained.length, 8, 'Only the eight retained tool logs are advertised');
  assert.equal(retained.includes(toolTurn.id), false);
  assert.equal((await narrow.request.get(`${approvalControls}/turns/${retained[0]}/activity`)).status(), 200,
    'Newer retained activity is still available');
  const availability = await narrow.request.get(`${approvalControls}`);
  assert.equal(availability.status(), 200);
  assert.match(availability.headers()['cache-control'], /no-store/);
  assert.deepEqual((await availability.json()).activityTurnIds, retained);
  assert.equal((await guest.request.get(`${approvalControls}`)).status(), 401);
  const otherAvailability = await (await narrow.request.get(`/api/conversations/${otherChat.id}`)).json();
  assert.equal(otherAvailability.activityTurnIds.some(id => retained.includes(id)), false,
    'Availability does not disclose another conversation’s retained IDs');

  // A separate agent keeps the default argument/privacy policy. A real ACP
  // fixture reports the same command, but its text must not enter API or DOM.
  if (await conversationsButton.getAttribute('aria-expanded') === 'false') await conversationsButton.click();
  await mobile.getByRole('button', {name: 'quiet-operations', exact: true}).click();
  await says(mobile, '#detail-heading', 'quiet-operations');
  await mobile.getByLabel('Message', {exact: true}).fill('workspace-tool-presentation');
  await mobile.getByRole('button', {name: 'Send message'}).click();
  const quietDetail = await waitFor(
    async () => (await narrow.request.get('/api/agents/quiet-operations/chat')).json(),
    detail => detail.turns.at(-1)?.state === 'completed' && detail.turns.at(-1)?.activityAvailable,
    gateway
  );
  await says(mobile, '#transcript', 'Activity demo done.');
  const quietActivity = mobile.getByRole('region', {name: 'Tool activity'});
  const quietDrawer = quietActivity.locator('details').first();
  if (!(await quietDrawer.evaluate(el => el.open))) await quietDrawer.locator(':scope > summary').click();
  await quietActivity.getByText('Command text hidden by host settings (toolMessages.showArguments).', {exact: true}).waitFor();
  assert.equal(await quietActivity.getByText('Show command', {exact:true}).count(), 0);
  assert.equal(await quietActivity.locator('.tool-command-preview').count(), 0);
  assert.equal(await quietActivity.getByText("printf 'workspace demo'", {exact:true}).count(), 0);
  const quietReplay = await narrow.request.get(`/api/conversations/${quietDetail.id}/turns/${quietDetail.turns.at(-1).id}/activity`);
  assert.equal(quietReplay.status(), 200);
  const quietView = await quietReplay.json();
  assert.equal(quietView.activity.find(row => row.id === 'command-1').commandPreview, 'hidden');
  assert.equal(JSON.stringify(quietView).includes("printf 'workspace demo'"), false);
  assert.equal(await mobile.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);

  // A backend may complete instead of cancelling after acknowledging Stop.
  if (await conversationsButton.getAttribute('aria-expanded') === 'false') await conversationsButton.click();
  await mobile.getByRole('button', {name: 'build', exact: true}).click();
  const buildPath = '/api/agents/build/chat';
  const readBuild = async () => (await narrow.request.get(buildPath)).json();
  const completionPrompt = 'Finish despite cancellation';
  const turnWrites = [];
  const trackTurnWrite = request => {
    const path = new URL(request.url()).pathname;
    if (request.method() === 'POST' && path.includes('/turns')) turnWrites.push(path);
  };
  mobile.on('request', trackTurnWrite);
  await mobile.getByLabel('Message', {exact: true}).fill(completionPrompt);
  await mobile.getByRole('button', {name: 'Send message'}).click();
  const pendingBuild = await waitFor(readBuild, row =>
    row.turns.at(-1)?.state === 'running' && row.progress?.text?.includes(completionPrompt), gateway);
  const pendingTurn = pendingBuild.turns.at(-1);
  const draftWhileRunning = 'Keep my next message while stopping';
  const runningComposer = mobile.getByRole('textbox',{name:'Message',exact:true});
  await runningComposer.fill(draftWhileRunning);
  await runningComposer.press('Enter');
  assert.equal(await runningComposer.inputValue(),draftWhileRunning,'Enter in an ordinary draft must not stop or send');
  assert.equal(await mobile.locator('#send').getAttribute('aria-label'),'Stop generation');
  const cancelPath = `/api/conversations/${pendingBuild.id}/turns/${pendingTurn.id}/cancel`;
  const stopAck = mobile.waitForResponse(response => new URL(response.url()).pathname === cancelPath
    && response.request().method() === 'POST');
  await mobile.getByRole('button', {name: 'Stop generation'}).click();
  assert.equal((await stopAck).status(), 202);
  await mobile.locator('#transcript .chat-agent').getByText(new RegExp(completionPrompt)).waitFor();
  await says(mobile, '#turn-state', 'Turn completed.');
  assert.equal(await mobile.locator('#status').textContent(), '', 'Completion winning the race also clears the pending Stop notice');
  const finishedBuild = await readBuild();
  assert.equal(finishedBuild.turns.at(-1).id, pendingTurn.id);
  assert.equal(finishedBuild.turns.at(-1).state, 'completed');
  assert.equal(finishedBuild.revision, pendingBuild.revision);
  assert.deepEqual(turnWrites, [`${buildPath}/turns`, cancelPath], 'No turn is replayed during cancellation settlement');
  assert.equal(await runningComposer.inputValue(),draftWhileRunning,'Stopping must preserve the next unsent draft');
  assert.equal(await mobile.locator('#send').getAttribute('aria-label'),'Send message');
  assert.equal(await mobile.locator('#send-icon').isVisible(),true,'Settling restores the send arrow');
  assert.equal(await mobile.locator('#stop-icon').isVisible(),false,'Settling hides the square icon');
  await runningComposer.fill('');
  // A turn can finish on another device while the user is pressing Stop.
  // Releasing the held press must not turn it into an unintended Send.
  await runningComposer.fill(completionPrompt);
  await mobile.getByRole('button',{name:'Send message'}).click();
  const nextRunning=await waitFor(readBuild,row=>row.turns.at(-1)?.id!==pendingTurn.id && row.turns.at(-1)?.state==='running',gateway);
  await mobile.getByRole('button',{name:'Stop generation'}).waitFor();
  const retainedNext='Draft retained across a stale stop press';
  await runningComposer.fill(retainedNext);
  await mobile.locator('#send').dispatchEvent('pointerdown',{button:0});
  const externalCancel=`/api/conversations/${nextRunning.id}/turns/${nextRunning.turns.at(-1).id}/cancel`;
  assert.equal((await narrow.request.post(externalCancel,{headers:{Origin:origin}})).status(),202);
  await mobile.getByRole('button',{name:'Send message'}).waitFor();
  const beforeStaleClick=turnWrites.length;
  assert.equal(await mobile.locator('#send').evaluate(button=>button.dispatchEvent(new MouseEvent('click',{bubbles:true,cancelable:true}))),false);
  assert.equal(turnWrites.length,beforeStaleClick,'A stale Stop press cannot submit the next draft');
  assert.equal(await runningComposer.inputValue(),retainedNext);
  await runningComposer.fill('');
  // Real keyboard activation: hold Space on Stop until the separate owner
  // request settles the turn, then release. It must not submit the draft.
  await runningComposer.fill(completionPrompt);
  await mobile.locator('#send').focus();
  await mobile.keyboard.press('Enter');
  const keyboardRunning=await waitFor(readBuild,row=>row.turns.at(-1)?.id!==nextRunning.turns.at(-1).id && row.turns.at(-1)?.state==='running',gateway);
  await mobile.getByRole('button',{name:'Stop generation'}).waitFor();
  const keyboardDraft='Draft retained across held Space';
  await runningComposer.fill(keyboardDraft);
  await mobile.locator('#send').focus();
  await mobile.keyboard.down('Space');
  const keyboardCancel=`/api/conversations/${keyboardRunning.id}/turns/${keyboardRunning.turns.at(-1).id}/cancel`;
  assert.equal((await narrow.request.post(keyboardCancel,{headers:{Origin:origin}})).status(),202);
  await mobile.getByRole('button',{name:'Send message'}).waitFor();
  const beforeRelease=turnWrites.length;
  await mobile.keyboard.up('Space');
  await mobile.waitForTimeout(250);
  assert.equal(turnWrites.length,beforeRelease,'Held Space on Stop must not send a draft after external settlement');
  assert.equal(await runningComposer.inputValue(),keyboardDraft);
  // Positive control: the same focused button still submits with keyboard.
  await runningComposer.fill(completionPrompt);
  await mobile.locator('#send').focus();
  await mobile.keyboard.press('Space');
  const positiveKeyboard=await waitFor(readBuild,row=>row.turns.at(-1)?.id!==keyboardRunning.turns.at(-1).id && row.turns.at(-1)?.state==='running',gateway);
  await mobile.getByRole('button',{name:'Stop generation'}).waitFor();
  const positiveCancel=`/api/conversations/${positiveKeyboard.id}/turns/${positiveKeyboard.turns.at(-1).id}/cancel`;
  const positiveAck=mobile.waitForResponse(response=>new URL(response.url()).pathname===positiveCancel&&response.request().method()==='POST');
  await mobile.locator('#send').focus();
  await mobile.keyboard.press('Space');
  assert.equal((await positiveAck).status(),202);
  await mobile.getByRole('button',{name:'Send message'}).waitFor();
  console.log('Real Space down/settlement/up regression and keyboard Send/Stop positive controls passed.');
  await runningComposer.fill('');
  mobile.off('request', trackTurnWrite);
  const [mobileSession] = await narrow.cookies();
  assert.equal((await narrow.request.post('/logout', {headers: {Origin: 'https://other.example'}})).status(), 403);
  assert.equal((await narrow.request.get('/api/workspace')).status(), 200);
  await mobile.getByRole('button', {name: 'Sign out', exact: true}).click();
  await mobile.waitForURL('**/login');
  assert.equal((await narrow.request.get('/api/workspace')).status(), 401);
  assert.equal((await guest.request.get('/api/workspace', {headers: {Cookie: `${mobileSession.name}=${mobileSession.value}`}})).status(), 401, 'Sign-out revokes the old token server-side');
  assert.equal((await context.request.get('/api/workspace')).status(), 200, 'Signing out does not revoke other devices');
  const draftPage = await context.newPage();
  let draftPosts = 0;
  let unloadWarnings = 0;
  draftPage.on('request', request => {
    if (request.method() === 'POST' && new URL(request.url()).pathname.endsWith('/turns')) draftPosts++;
  });
  draftPage.on('dialog', dialog => {
    assert.equal(dialog.type(), 'beforeunload');
    unloadWarnings++;
    void dialog.dismiss();
  });
  await draftPage.goto('/');
  const reloadGuardDraft = draftPage.getByRole('textbox', {name: 'Message', exact: true});
  await reloadGuardDraft.click();
  await reloadGuardDraft.pressSequentially('Unsent private draft');
  await assert.rejects(draftPage.reload({timeout: 3000}), /ERR_ABORTED|Timeout/);
  assert.equal(unloadWarnings, 1);
  assert.equal(await reloadGuardDraft.inputValue(), 'Unsent private draft');
  await reloadGuardDraft.fill('');
  await draftPage.reload();
  assert.equal(unloadWarnings, 1, 'a clean composer must not warn');
  await reloadGuardDraft.click();
  await reloadGuardDraft.fill('Clear private draft on authorization loss');

  // Let background approval polling observe access loss before the active chat poll can do so.
  const chatPollPattern = '**/api/agents/*/chat';
  const blockChatPoll = route => route.abort();
  await draftPage.route(chatPollPattern, blockChatPoll);
  const deniedAttention = draftPage.waitForResponse(response =>
    new URL(response.url()).pathname === '/api/attention' && response.status() === 401, {timeout: 20000});
  // Rotation invalidates both the old key and the current browser session.
  await stop(gateway);
  accessKey = run(binary, [...issueArgs, '--rotate'], {env: {}}).toString().trim();
  gateway = start(binary, ['--serve', '--config', manifest], {});
  await waitFor(async () => (await guest.request.get('/login', {timeout: 750})).status(), code => code === 200, gateway);
  assert.equal((await context.request.get('/api/workspace')).status(), 401);
  assert.equal((await guest.request.post('/login', {form, headers: {Origin: origin}})).status(), 401);
  await draftPage.bringToFront();
  await deniedAttention;
  await says(draftPage, '#status', 'Reload this page to sign in again.');
  await says(draftPage, '#status', 'Your unsent draft was cleared when access ended.');
  assert.equal(await reloadGuardDraft.isVisible(), false);
  assert.equal(await draftPage.locator('#message').inputValue(), '');
  await draftPage.unroute(chatPollPattern, blockChatPoll);
  await draftPage.reload();
  assert.equal(new URL(draftPage.url()).pathname, '/login');
  assert.equal((await signIn(draftPage)).status(), 303);
  assert.equal(await reloadGuardDraft.inputValue(), '');
  assert.equal(draftPosts, 0, 'draft recovery and access loss must never post a turn');
  assert.equal(unloadWarnings, 1, 'revocation removed the draft warning');
  await draftPage.close();

  assert.equal((await signIn(mobile)).status(), 303);
  assert.equal((await narrow.request.get('/api/workspace')).status(), 200);
  assert.deepEqual(errors, []);
  await assertHomePreview(origin);
  // Touch emulation and shortened CSS viewports are not a physical IME test.
  // Use the real service and a synthetic image to prove a purely visual menu
  // cannot leave text that prevents an image-only message from being admitted.
  const touch = await browser.newContext({baseURL:origin, ignoreHTTPSErrors:proxyMode,
    viewport:{width:411,height:814}, isMobile:true, hasTouch:true});
  touch.setDefaultTimeout(7500);
  try {
    const phone = await touch.newPage();
    await phone.goto('/');
    assert.equal((await signIn(phone)).status(),303);
    const composer = phone.getByRole('textbox',{name:'Message',exact:true});
    const sidebar = phone.getByRole('button',{name:'Agents',exact:true});
    const research = phone.getByRole('button',{name:'research',exact:true});
    await composer.waitFor();
    if (!(await research.isVisible())) await sidebar.tap();
    await research.tap();
    await says(phone,'#detail-heading','research');
    assert.equal(await phone.evaluate(()=>matchMedia('(pointer: coarse)').matches),true);
    const launcher = phone.getByRole('button',{name:'Workspace commands',exact:true});
    const palette = phone.getByRole('group',{name:'Workspace commands'});
    const writes = [];
    phone.on('request',request=>{
      if (request.method()==='POST' && new URL(request.url()).pathname==='/api/agents/research/chat/turns') writes.push(request.postDataJSON());
    });
    for (const [viewport, dismiss] of [[{width:411,height:430},'tap'],[{width:749,height:400},'escape']]) {
      await phone.setViewportSize(viewport);
      assert.equal(await composer.inputValue(),'');
      await launcher.tap();
      assert.equal(await composer.inputValue(),'');
      assert.equal(await palette.isVisible(),true);
      assert.equal(await palette.locator('button').first().evaluate(button=>{
        const rect=button.getBoundingClientRect(), v=window.visualViewport;
        return rect.left>=0 && rect.right<=innerWidth && rect.top>=v.offsetTop
          && rect.bottom<=v.offsetTop+v.height+1;
      }),true,'The first command remains in the shortened visible viewport');
      if (dismiss==='tap') await launcher.tap();
      else await composer.press('Escape');
      assert.equal(await palette.isVisible(),false);
      assert.equal(await composer.inputValue(),'');
      await phone.getByLabel('Attach images').setInputFiles(attachment);
      const before = writes.length;
      const admitted = phone.waitForResponse(response=>response.request().method()==='POST' && new URL(response.url()).pathname==='/api/agents/research/chat/turns');
      await phone.getByRole('button',{name:'Send message',exact:true}).tap();
      assert.equal((await admitted).status(),202);
      assert.equal(writes.length,before+1);
      assert.equal(writes.at(-1).text,'');
      assert.equal(writes.at(-1).images.length,1);
      await waitFor(async()=>(await touch.request.get('/api/agents/research/chat')).json(),
        row=>row.turns.at(-1)?.state==='completed' && row.turns.at(-1)?.attachments===1,gateway);
      await phone.getByRole('button',{name:'Stop generation'}).waitFor({state:'hidden'});
      assert.equal(await composer.inputValue(),'');
      assert.equal(await phone.locator('#image-selection').isVisible(),false);
    }
    assert.equal(writes.length,2,'Each dismissal permits exactly one image-only message');
    await composer.fill('/');
    await composer.press('Escape');
    assert.equal(await composer.inputValue(),'/', 'A manually typed slash is still a real command draft');
    await composer.fill('');
  } finally {
    await touch.close();
  }
  // Keep a stale open tab across a real gateway restart that removes its agent.
  const removedContext = await browser.newContext({baseURL: origin, ignoreHTTPSErrors: proxyMode});
  removedContext.setDefaultTimeout(7500);
  const stale = await removedContext.newPage();
  const removedPath = '/api/agents/operations/chat';
  const removedRetry = stale.getByRole('button', {name: 'Retry connection'});
  const staleDraft = stale.getByRole('textbox', {name: 'Message', exact: true});
  let stalePosts = 0;
  stale.on('request', request => {
    if (request.method() === 'POST' && new URL(request.url()).pathname.endsWith('/turns')) stalePosts++;
  });
  try {
    await stale.goto('/');
    assert.equal((await signIn(stale)).status(), 303);
    await stale.getByRole('button', {name: 'operations', exact: true}).click();
    await staleDraft.fill('Keep this draft for the removed agent');
    // Hide the restart from this tab only, until a second tab replaces the
    // restart-revoked cookie through the genuine sign-in flow.
    await stale.route('**/api/**', route => route.fulfill({status: 503}));
    await removedRetry.waitFor({timeout: 10000});
    await stop(gateway);
    const removedConfig = JSON.parse(await readFile(manifest, 'utf8'));
    removedConfig.agents = removedConfig.agents.filter(agent => agent.id !== 'operations');
    removedConfig.privateWorkspace.agents = removedConfig.privateWorkspace.agents.filter(agent => agent !== 'operations');
    const removedManifest = join(root, 'removed-agent.json');
    await writeFile(removedManifest, JSON.stringify(removedConfig), {mode: 0o600});
    gateway = start(binary, ['--serve', '--config', removedManifest], {});
    await waitFor(async () => (await guest.request.get('/login', {timeout: 750})).status(), code => code === 200, gateway);
    const fresh = await removedContext.newPage();
    await fresh.goto('/login');
    assert.equal((await signIn(fresh)).status(), 303);
    assert.equal((await removedContext.request.get(removedPath)).status(), 404);
    await fresh.close();
    await stale.bringToFront();
    // Keep background reads on 503 until the explicit Retry gets the real 404.
    await stale.route(`**${removedPath}`, route => route.request().headers()['if-none-match']
      ? route.fulfill({status: 503}) : route.continue());
    const missing = stale.waitForResponse(response => new URL(response.url()).pathname === removedPath && response.status() === 404);
    await removedRetry.click();
    await missing;
    await stale.waitForFunction(() => document.querySelector('#chat-connection-status').textContent.includes('Choose another agent'),
      undefined, {timeout: 2500}).catch(() => assert.fail('A real 404 must replace the outage with removed-agent guidance'));
    assert.match(await stale.locator('#chat-connection-status').textContent(), /reload/i);
    assert.equal(await removedRetry.isVisible(), false);
    assert.equal(await staleDraft.inputValue(), 'Keep this draft for the removed agent');
    assert.equal(await stale.getByRole('button', {name: 'Send message'}).isDisabled(), true);
    await staleDraft.press('Enter');
    assert.equal(stalePosts, 0, 'A removed chat must neither admit nor replay the draft');
    assert.equal(await stale.getByRole('button', {name: 'Sign out', exact: true}).isVisible(), true);
    await stale.unrouteAll({behavior: 'wait'});
    await stale.getByRole('button', {name: 'build', exact: true}).click();
    await says(stale, '#detail-heading', 'build');
    assert.equal(await staleDraft.inputValue(), '', 'The removed-agent draft must not leak into the next chat');
    assert.equal(await stale.getByRole('button', {name: 'Send message'}).isEnabled(), true);
    await stale.getByRole('button', {name: 'Sign out', exact: true}).click();
    await stale.waitForURL('**/login');
    assert.equal((await removedContext.request.get('/api/workspace')).status(), 401);
  } finally {
    await removedContext.close();
  }
  // A distinct capacity fixture uses the owning service's real ceiling.
  await stop(gateway);
  const capacityState = join(root, 'capacity');
  await mkdir(capacityState, {mode: 0o700});
  const capacityOrigin = `http://127.0.0.1:${await port()}`;
  const capacityConfig = JSON.parse(await readFile(manifest, 'utf8'));
  capacityConfig.privateWorkspace.directory = capacityState;
  capacityConfig.privateWorkspace.origin = capacityOrigin;
  const capacityManifest = join(root, 'capacity.json');
  await writeFile(capacityManifest, JSON.stringify(capacityConfig), {mode: 0o600});
  await writeFile(join(capacityState, 'workspace.json'), JSON.stringify({
    version: 1, owner, settings: {revision: 1, defaultAgent: 'research', showLiveProgress: true},
    conversations: Array.from({length: 128}, (_, index) => ({
      id: randomUUID(), agent: 'build', title: `Capacity fixture ${index}`, archived: true, revision: 1,
    })),
    turns: [],
  }), {mode: 0o600});
  const capacityKey = run(binary, ['workspace', 'issue-key', '--directory', capacityState], {env: {}}).toString().trim();
  const capacityGateway = start(binary, ['--serve', '--config', capacityManifest], {});
  const capacity = await browser.newContext({baseURL: capacityOrigin, viewport: {width: 320, height: 460}});
  try {
    await waitFor(async () => (await capacity.request.get('/login', {timeout: 750})).status(), code => code === 200, capacityGateway);
    const phone = await capacity.newPage();
    await phone.goto('/');
    assert.equal((await signIn(phone, capacityKey)).status(), 303);
    await phone.evaluate(() => { document.documentElement.style.fontSize = '200%'; });
    const text = phone.getByRole('textbox', {name: 'Message', exact: true});
    const sendAtCapacity = phone.getByRole('button', {name: 'Send message', exact: true});
    const retained = 'Retained draft at the conversation limit';
    await text.fill(retained);
    await phone.getByLabel('Attach images').setInputFiles(attachment);
    let posts = 0;
    phone.on('request', request => { if (request.method() === 'POST' && request.url().endsWith('/turns')) posts++; });
    const rejected = phone.waitForResponse(response => response.request().method() === 'POST' && response.url().endsWith('/turns'));
    await sendAtCapacity.press('Enter');
    assert.equal((await rejected).status(), 409);
    const check = phone.getByRole('button', {name: 'Check chat', exact: true});
    await says(phone, '#draft-conflict-message', 'Conversation limit reached.');
    await phone.waitForFunction(() => document.activeElement === document.getElementById('draft-refresh'));
    assert.equal(await check.evaluate(el => {
      const bounds = el.closest('#draft-conflict').getBoundingClientRect();
      const action = el.getBoundingClientRect();
      return bounds.top >= -1 && bounds.bottom <= innerHeight + 1
        && el.contains(document.elementFromPoint(action.left + action.width / 2, action.top + action.height / 2));
    }), true);
    await check.press('Enter');
    await says(phone, '#draft-conflict-message', 'The conversation limit blocked this send.');
    assert.equal(await sendAtCapacity.isDisabled(), true);
    assert.equal(await text.inputValue(), retained);
    await says(phone, '#image-selection', 'pixel.png');
    const same = await (await capacity.request.get('/api/agents/research/chat')).json();
    assert.equal(same.id, null);
    assert.equal(same.revision, 0);
    assert.deepEqual(same.turns, []);
    assert.equal(posts, 1);
  } finally {
    await capacity.close();
    await stop(capacityGateway);
  }
  console.log(`Private workspace ${proxyMode ? 'HTTPS proxy' : 'loopback HTTP'} Chromium passed: form sign-in, denied access, sign-out and revocation, agent-first direct chats, lost send acknowledgement, desktop and narrow UI, slash commands and native pass-through, image input, settings, cancellation, read-only history, restart continuity, Markdown, file downloads, in-chat approvals, shared tool, skill and command presentation, and Home preview.`);
} finally {
  await browser?.close();
  for (const child of children.reverse()) await stop(child);
  await rm(root, {force: true, recursive: true});
}

async function startHttpsProxy(origin) {
  run('openssl', ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
    '-subj', `/CN=${host}`, '-keyout', 'tls.key', '-out', 'tls.crt']);
  const site = await readFile(new URL('../../docs/examples/private-workspace-login.nginx', import.meta.url), 'utf8');
  const listen = new URL(origin).port;
  const nginxConfig = join(root, 'nginx.conf');
  await writeFile(nginxConfig, `daemon off;
worker_processes 1;
error_log stderr;
pid ${root}/nginx.pid;
events { worker_connections 64; }
http {
  access_log off;
  client_body_temp_path ${root}/client;
  proxy_temp_path ${root}/proxy;
  fastcgi_temp_path ${root}/fastcgi;
  uwsgi_temp_path ${root}/uwsgi;
  scgi_temp_path ${root}/scgi;
  map $http_upgrade $workspace_connection { default upgrade; '' close; }
  upstream workspace_backend { server unix:${root}/work/workspace.sock; }
  server {
    listen ${host}:${listen} ssl;
    ssl_certificate ${root}/tls.crt;
    ssl_certificate_key ${root}/tls.key;
    ${site}
  }
}`);
  run('nginx', ['-p', root, '-c', nginxConfig, '-t']);
  return start('nginx', ['-p', root, '-c', nginxConfig]);
}
