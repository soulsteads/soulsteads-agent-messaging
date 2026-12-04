import assert from 'node:assert/strict';
import {randomBytes} from 'node:crypto';
import {execFileSync, spawn} from 'node:child_process';
import {once} from 'node:events';
import {chmod, mkdir, mkdtemp, readFile, realpath, rm, writeFile} from 'node:fs/promises';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

// Exercise the embedded UI, actual gateway and the documented ingress together.
const chromiumModule = process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
const {chromium} = await import(chromiumModule ? pathToFileURL(resolve(chromiumModule)).href : 'playwright');
const binary = await realpath(process.argv[2] ?? 'target/debug/soulsteads-messaging');
const backend = await realpath(process.argv[3] ?? 'target/debug/acp-fixture');
const root = await realpath(await mkdtemp(join(tmpdir(), 'msg-qa-')));
const children = [];
let browser;
const owner = 'fixture-owner';
const other = 'fixture-reader';
const password = randomBytes(18).toString('hex');
const host = 'localhost';
const manifest = join(root, 'gateway.json');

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
function credential(username) { return {username, password}; }

try {
  for (const dir of ['work', 'agents', 'agents/research', 'agents/build', 'agents/operations']) {
    await mkdir(join(root, dir), {mode: 0o700});
  }
  await chmod(root, 0o700);
  const origin = `https://${host}:${await port()}`;
  const agent = {rateLimitSeconds: 0, acp: {command: backend, args: ['--echo-prompt']}};
  await writeFile(manifest, JSON.stringify({
    stateDir: join(root, 'agents'),
    agents: [
      {id: 'research', config: {...agent, web: {attachments: {enabled: true, allowedMimeTypes: ['image/png']}}}},
      {id: 'build', config: agent},
      {id: 'operations', config: {rateLimitSeconds: 0, acp: {command: backend, args: []}}},
    ],
    privateWorkspace: {directory: join(root, 'work'), owner, origin, agents: ['research', 'build', 'operations'], toolApprovals: true},
  }), {mode: 0o600});
  run(binary, ['--check-config', '--config', manifest], {env: {}});
  let gateway = start(binary, ['--serve', '--config', manifest], {});
  const auth = join(root, 'auth');
  run('htpasswd', ['-Bci', auth, owner], {input: `${password}\n`});
  run('htpasswd', ['-Bi', auth, other], {input: `${password}\n`});
  await chmod(auth, 0o600);
  run('openssl', ['req', '-x509', '-newkey', 'rsa:2048', '-nodes', '-days', '1',
    '-subj', `/CN=${host}`, '-keyout', 'tls.key', '-out', 'tls.crt']);
  const site = await readFile(new URL('../../docs/examples/private-workspace-location.nginx', import.meta.url), 'utf8');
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
    ${site.replace('/etc/nginx/private-messaging.htpasswd', auth)}
  }
}`);
  run('nginx', ['-p', root, '-c', nginxConfig, '-t']);
  const proxy = start('nginx', ['-p', root, '-c', nginxConfig]);
  browser = await chromium.launch();
  const context = await browser.newContext({baseURL: origin, ignoreHTTPSErrors: true,
    httpCredentials: {...credential(owner), origin, send: 'always'}, viewport: {width: 1280, height: 800}});
  context.setDefaultTimeout(7500);
  await waitFor(async () => (await context.request.get('/api/workspace', {timeout: 750})).status(), code => code === 200, gateway);
  assert.equal(proxy.exitCode, null);
  const guest = await browser.newContext({baseURL: origin, ignoreHTTPSErrors: true});
  const reader = await browser.newContext({baseURL: origin, ignoreHTTPSErrors: true,
    httpCredentials: {...credential(other), origin, send: 'always'}});
  const guestPage = await guest.newPage();
  assert.equal((await guestPage.goto('/')).status(), 401);
  assert.equal((await guest.request.get('/workspace.js')).status(), 401);
  const readerPage = await reader.newPage();
  assert.equal((await readerPage.goto('/')).status(), 403);
  assert.equal((await reader.request.get('/api/settings')).status(), 403);
  assert.equal((await context.request.patch('/api/settings', {data: {revision: 1, defaultAgent: 'build', showLiveProgress: false}})).status(), 403);
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  page.on('dialog', dialog => dialog.accept());
  const response = await page.goto('/');
  assert.equal(response.status(), 200);
  assert.equal(response.headers()['cache-control'], 'no-store');
  await says(page, '#status', 'Connected');
  assert.equal(await page.getByRole('textbox', {name: 'Message', exact: true}).isVisible(), true,
    'A fresh workspace must have a message composer before any conversation exists');
  assert.equal((await (await context.request.get('/api/conversations')).json()).length, 0);
  const desktopToggle = page.getByRole('button', {name: 'Conversations', exact: true});
  assert.equal(await desktopToggle.isVisible(), true, 'Desktop must have a sidebar toggle');
  await page.keyboard.press('Tab');
  assert.equal(await desktopToggle.evaluate(el => el === document.activeElement && getComputedStyle(el).outlineStyle !== 'none'), true);
  await page.keyboard.press('Tab');
  assert.equal(await page.getByRole('button', {name: 'New chat', exact: true}).evaluate(el => el === document.activeElement), true);
  await page.keyboard.press('Tab');
  assert.equal(await page.getByRole('searchbox', {name: 'Find conversations'}).evaluate(el => el === document.activeElement && getComputedStyle(el).outlineStyle !== 'none'), true);

  const title = '<fixture-title> durable chat';
  const message = page.getByLabel('Message', {exact: true});
  const send = page.getByRole('button', {name: 'Send message'});
  await page.getByLabel('Agent', {exact: true}).selectOption('research');
  assert.equal(await message.getAttribute('placeholder'), 'Message your agent…');
  assert.equal(await page.getByRole('button', {name: 'Save title'}).isVisible(), false);
  await says(page, '#image-limits', '1 image');
  assert.equal(await page.locator('#turn-state').textContent(), '');
  await assertTurnStatusExposed(page, 'before the first send');
  const commands = page.getByRole('group', {name: 'Workspace commands'});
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
  assert.equal((await (await context.request.get('/api/conversations')).json()).length, 0);
  await message.fill('/help');
  await send.click();
  assert.equal(await commands.isVisible(), true);
  assert.equal(await message.inputValue(), '/');
  await commands.getByRole('button', {name: /\/search/}).click();
  assert.equal(await page.getByRole('searchbox', {name: 'Find conversations'}).evaluate(el => el === document.activeElement), true);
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
  assert.equal((await (await context.request.get('/api/conversations')).json()).length, 0);
  const firstMessage = `${title}\nFirst browser message`;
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
  await page.getByRole('button', {name: 'Clear attachments'}).click();
  assert.equal(await page.locator('#image-selection').isVisible(), false);
  assert.equal(await message.inputValue(), firstMessage);
  await page.getByLabel('Attach images').setInputFiles(attachment);
  // Lose the response after the real gateway acknowledges the durable create.
  await page.route('**/api/conversations', async route => {
    assert.equal(route.request().method(), 'POST');
    const committed = await route.fetch();
    assert.equal(committed.status(), 201);
    await route.abort('failed');
  }, {times: 1});
  await send.click();
  await says(page, '#status', 'new chat could not be confirmed');
  const firstRows = await (await context.request.get('/api/conversations')).json();
  assert.equal(firstRows.length, 1);
  assert.equal(firstRows[0].title, title);
  assert.equal(await message.inputValue(), firstMessage);
  assert.equal(await page.getByLabel('Agent', {exact: true}).isDisabled(), true);
  const path = `/api/conversations/${firstRows[0].id}`;
  assert.equal((await (await context.request.get(path)).json()).turns.length, 0);
  await send.click();
  await says(page, '#detail-heading', title);
  await says(page, '#turn-state', 'Turn completed.');
  await assertTurnStatusExposed(page, 'after the first turn');
  const rows = await (await context.request.get('/api/conversations')).json();
  assert.equal(rows[0].id, firstRows[0].id);
  assert.equal(rows.length, 1);
  assert.equal((await reader.request.get(path)).status(), 403);
  await message.fill('Keep the draft when collapsing the sidebar');
  const desktopSearch = page.getByRole('searchbox', {name: 'Find conversations'});
  await desktopSearch.fill('durable');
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
  assert.equal(await desktopSearch.inputValue(), 'durable');
  assert.equal(await page.getByRole('button', {name: `${title} · research`, exact: true}).getAttribute('aria-current'), 'true');
  await message.fill('');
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
  // A second device edits the same document. The stale editor must not overwrite it.
  const narrow = await browser.newContext({baseURL: origin, ignoreHTTPSErrors: true,
    httpCredentials: {...credential(owner), origin, send: 'always'}, viewport: {width: 375, height: 812}});
  narrow.setDefaultTimeout(7500);
  const mobile = await narrow.newPage();
  mobile.on('pageerror', error => errors.push(error.message));
  mobile.on('dialog', dialog => dialog.accept());
  await mobile.goto('/');
  const conversationsButton = mobile.getByRole('button', {name: 'Conversations', exact: true});
  await conversationsButton.click();
  await mobile.getByRole('button', {name: `${title} · research`, exact: true}).click();
  await says(mobile, '#transcript', transcript.turns[0].reply);
  assert.equal(await mobile.getByRole('searchbox').isVisible(), false, 'Opening a thread should collapse the mobile sidebar');
  assert.equal(await mobile.getByRole('button', {name: 'Conversations', exact: true}).getAttribute('aria-expanded'), 'false');
  for (const viewport of [{width: 320, height: 660}, {width: 375, height: 812}]) {
    await mobile.setViewportSize(viewport);
    const composer = mobile.getByLabel('Message', {exact: true});
    await composer.fill('/');
    const palette = await mobile.getByRole('group', {name: 'Workspace commands'}).boundingBox();
    assert.ok(palette && palette.x >= 0 && palette.x + palette.width <= viewport.width,
      `The command menu should fit the ${viewport.width}px viewport`);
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
    assert.ok(Math.abs(draft.x - attach.x) < 1 && Math.abs(draft.x + draft.width - send.x - send.width) < 1,
      'Mobile composer actions should line up with the draft edges');
  }
  assert.equal(await mobile.locator('#detail-heading fixture-title').count(), 0);
  await page.getByText('Conversation options', {exact: true}).click();
  await mobile.getByText('Conversation options', {exact: true}).click();
  await page.getByLabel('Conversation title', {exact: true}).fill('Unsaved desktop draft');
  await mobile.getByLabel('Conversation title', {exact: true}).fill('Updated on mobile');
  await mobile.getByRole('button', {name: 'Save title'}).click();
  await says(mobile, '#status', 'Title saved.');
  await page.getByRole('button', {name: 'Save title'}).click();
  await says(page, '#status', 'Reload before trying again.');
  assert.equal(await page.getByLabel('Conversation title', {exact: true}).inputValue(), 'Unsaved desktop draft');
  assert.equal(await page.getByRole('button', {name: 'Save title'}).isDisabled(), true);
  assert.equal((await (await context.request.get(path)).json()).title, 'Updated on mobile');

  await conversationsButton.click();
  assert.equal(await conversationsButton.getAttribute('aria-expanded'), 'true');
  await mobile.getByText('Settings', {exact: true}).click();
  await mobile.getByLabel('Default agent for new conversations').selectOption('build');
  await mobile.getByLabel('Show live progress').uncheck();
  await mobile.getByRole('button', {name: 'Save settings'}).click();
  await says(mobile, '#status', 'Settings saved.');
  await mobile.getByLabel('Message', {exact: true}).fill('Hold for cancellation');
  await mobile.getByRole('button', {name: 'Send message'}).click();
  const running = await waitFor(async () => (await narrow.request.get(path)).json(), row => Boolean(row.progress?.text), gateway);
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
  assert.equal((await reader.request.post(`${path}/turns/${running.turns.at(-1).id}/cancel`, {headers: {Origin: origin}})).status(), 403);
  assert.equal(await mobile.getByRole('button', {name: 'Stop generation'}).isVisible(), true);
  const mobileMessage = mobile.getByLabel('Message', {exact: true});
  await mobileMessage.fill('/status');
  await mobileMessage.press('Enter');
  await says(mobile, '#status', 'Agent is working');
  await mobileMessage.fill('/cancel');
  await mobileMessage.press('Enter');
  await says(mobile, '#turn-state', 'Turn cancelled.');
  assert.equal(await activity.isVisible(), false);
  assert.equal(await mobile.locator('#turn-state').evaluate(el => getComputedStyle(el).clipPath), 'none');
  await mobile.getByRole('button', {name: 'Archive conversation'}).click();
  await says(mobile, '#status', 'Conversation archived.');
  assert.equal(await mobile.getByRole('button', {name: 'Send message'}).isVisible(), false);
  await mobile.getByLabel('Show archived').check();
  await mobile.getByRole('button', {name: 'Restore conversation'}).click();
  await says(mobile, '#status', 'Conversation restored.');
  await mobileMessage.fill('/new');
  await mobileMessage.press('Enter');
  await says(mobile, '#detail-heading', 'New chat');
  assert.equal(await mobile.getByLabel('Agent', {exact: true}).inputValue(), 'build');
  assert.equal((await (await narrow.request.get('/api/conversations')).json()).length, 1);
  assert.equal(await mobile.getByLabel('Attach images').isVisible(), false);
  assert.equal(await mobile.locator('#image-limits').isVisible(), false);
  await mobile.getByLabel('Message', {exact: true}).fill('Second agent chat');
  await mobile.getByLabel('Message', {exact: true}).press('Enter');
  await says(mobile, '#detail-hint', 'build · Saved session');
  await says(mobile, '#turn-state', 'Turn completed.');
  assert.equal(await mobile.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);

  await conversationsButton.click();
  const search = mobile.getByRole('searchbox', {name: 'Find conversations'});
  const saved = mobile.getByRole('list', {name: 'Saved conversations'});
  await mobile.getByLabel('Message', {exact: true}).fill('Keep this unsent draft');
  await search.fill('  MOBILE  ');
  assert.equal(await saved.getByRole('button').count(), 1);
  assert.equal(await saved.getByRole('button', {name: 'Updated on mobile · research', exact: true}).count(), 1);
  await says(mobile, '#conversation-results', '1 of 2 conversations');
  assert.equal(await mobile.getByLabel('Message', {exact: true}).inputValue(), 'Keep this unsent draft');
  await says(mobile, '#detail-heading', 'Second agent chat');
  await search.fill('BUILD');
  assert.equal(await saved.getByRole('button').count(), 1);
  assert.equal(await saved.getByRole('button', {name: 'Second agent chat · build', exact: true}).count(), 1);
  await search.fill('missing');
  await says(mobile, '#conversation-results', 'No conversations match your search.');
  assert.equal(await saved.getByRole('button').count(), 0);
  await search.fill('');
  assert.equal(await saved.getByRole('button').count(), 2);

  await stop(gateway);
  assert.equal(gateway.exitCode, 0, gateway.diagnostic);
  gateway = start(binary, ['--serve', '--config', manifest], {});
  await waitFor(async () => (await context.request.get('/api/workspace', {timeout: 750})).status(), code => code === 200, gateway);
  await mobile.reload();
  await says(mobile, '#detail-heading', 'Second agent chat');
  await says(mobile, '#transcript', 'Second agent chat');
  await conversationsButton.click();
  await mobile.getByRole('button', {name: 'Updated on mobile · research', exact: true}).click();
  await says(mobile, '#transcript', 'Turn cancelled.');
  await mobileMessage.fill('/fixture-native resumed browser message');
  await mobile.getByRole('button', {name: 'Send message'}).click();
  await says(mobile, '#turn-state', 'Turn completed.');
  const resumed = await (await context.request.get(path)).json();
  assert.deepEqual(resumed.turns.map(t => t.state), ['completed', 'cancelled', 'completed']);
  assert.equal(resumed.turns[2].text, '/fixture-native resumed browser message');
  assert.equal(resumed.turns[2].reply, transcript.turns[0].reply.replace(firstMessage, '/fixture-native resumed browser message'));

  // The echo fixture returns this text verbatim except for its session suffix.
  // Verify rich output, literal user text, and exact downloaded bytes after reload.
  await mobile.getByLabel('Message', {exact: true}).fill([
    '## Release notes', '**Status:** ready.', '<b data-fixture="literal">Not HTML</b>',
    '[Unsafe link](javascript:void(0))', '', '```file notes.txt', 'First line', '/sample/reports/report.txt', '```', '',
    '```file ../ignored.txt', 'Should stay inert', '```', '', 'End of notes.',
  ].join('\n'));
  await mobile.getByRole('button', {name: 'Send message'}).click();
  await says(mobile, '#turn-state', 'Turn completed.');
  await mobile.reload();
  await says(mobile, '#transcript', 'End of notes.');
  assert.equal(await mobile.locator('#transcript .chat-agent').getByRole('heading', {name: 'Release notes'}).count(), 1);
  assert.equal(await mobile.locator('#transcript .chat-you').getByRole('heading', {name: 'Release notes'}).count(), 0);
  assert.equal(await mobile.locator('#transcript [data-fixture], #transcript a[href^="javascript:"]').count(), 0);
  const downloadStarted = mobile.waitForEvent('download');
  await mobile.getByRole('button', {name: 'Download notes.txt', exact: true}).click();
  const download = await downloadStarted;
  assert.equal(download.suggestedFilename(), 'notes.txt');
  assert.equal(await readFile(await download.path(), 'utf8'), 'First line\n/sample/reports/report.txt\n');
  assert.equal(await mobile.getByRole('button', {name: /Download .*ignored/}).count(), 0);

  await mobile.getByRole('button', {name: 'New chat', exact: true}).click();
  await mobile.getByLabel('Agent', {exact: true}).selectOption('operations');
  await mobile.getByLabel('Message', {exact: true}).fill('workspace-approval');
  await mobile.getByRole('button', {name: 'Send message'}).click();
  await says(mobile, '#turn-state', 'Waiting for your decision.');
  await says(mobile, '#approval-panel', 'Run fixture command');
  await says(mobile, '#approval-panel', 'printf workspace-approval');
  assert.equal(await mobile.locator('#activity').isVisible(), false, 'Disabling live progress does not hide approvals');
  const approvalRow = (await (await narrow.request.get('/api/conversations')).json()).find(row => row.agent === 'operations');
  const approvalDetail = `${origin}/api/conversations/${approvalRow.id}`;
  const getApprovalDetail = async () => (await narrow.request.get(approvalDetail)).json();
  const approvalUrl = detail => `${approvalDetail}/turns/${detail.turns.at(-1).id}/approvals/${detail.progress.approvals[0].id}`;
  const approve = mobile.getByRole('button', {name: 'Approve once: Run fixture command', exact: true});
  const deny = mobile.getByRole('button', {name: 'Deny: Run fixture command', exact: true});
  const decisions = [];
  mobile.on('request', request => {
    if (request.method() === 'POST' && request.url().startsWith(`${approvalDetail}/turns/`) && request.url().includes('/approvals/')) {
      decisions.push([request.url(), request.postDataJSON().decision]);
    }
  });
  const firstApproval = approvalUrl(await getApprovalDetail());
  let heldRead;
  // Hold detail reads after a failed response so stale state cannot unlock the buttons.
  await mobile.route(approvalDetail, async route => {
    if (route.request().method() === 'GET') await heldRead?.promise;
    await route.continue();
  });
  async function verifyBlockedUntilRead(action, url, respond, check) {
    await mobile.route(url, async route => {
      heldRead = Promise.withResolvers();
      await respond(route);
    }, {times: 1});
    try {
      await Promise.all([
        mobile.waitForRequest(request => Boolean(heldRead) && request.method() === 'GET' && request.url() === approvalDetail),
        action.click(),
      ]);
      await says(mobile, '#status', 'Decision could not be confirmed.');
      check(await getApprovalDetail());
      assert.equal(await approve.isDisabled(), true, 'No retry before an authoritative read');
      assert.equal(await deny.isDisabled(), true, 'No alternative decision before an authoritative read');
    } finally {
      heldRead?.resolve();
      heldRead = undefined;
    }
  }
  // Never send the first attempt to the gateway.
  await verifyBlockedUntilRead(approve, firstApproval, route => route.fulfill({status: 503}),
    detail => assert.equal(approvalUrl(detail), firstApproval));
  await mobile.waitForFunction(() => [...document.querySelectorAll('#approval-items button')].filter(button => !button.disabled).length === 2,
    undefined, {timeout: 7500}).catch(error => assert.fail(`Both controls must recover for the same pending approval: ${error.message}`));
  await says(mobile, '#status', 'Approval is still pending. You can choose again.');
  assert.deepEqual(decisions, [[firstApproval, 'approve']], 'Recovery must not resend a decision');
  await approve.click();
  await says(mobile, '#turn-state', 'Turn completed.');
  await says(mobile, '#transcript', 'approved once');
  assert.equal(await mobile.locator('#approval-panel').isVisible(), false);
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
  assert.deepEqual(errors, []);
  console.log('Private workspace HTTPS Chromium passed: owner/denied access, draft-first creation, desktop and narrow UI, slash commands and native pass-through, image input, stale edit, settings, cancellation, archive/restore, restart continuity, Markdown, file downloads and in-chat approvals.');
} finally {
  await browser?.close();
  for (const child of children.reverse()) await stop(child);
  await rm(root, {force: true, recursive: true});
}
