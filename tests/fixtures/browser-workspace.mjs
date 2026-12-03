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
function credential(username) { return {username, password}; }

try {
  for (const dir of ['work', 'agents', 'agents/research', 'agents/build']) {
    await mkdir(join(root, dir), {mode: 0o700});
  }
  await chmod(root, 0o700);
  const origin = `https://${host}:${await port()}`;
  const agent = {rateLimitSeconds: 0, acp: {command: backend, args: ['--echo-prompt']},
    web: {attachments: {enabled: true, allowedMimeTypes: ['image/png']}}};
  await writeFile(manifest, JSON.stringify({
    stateDir: join(root, 'agents'),
    agents: ['research', 'build'].map(id => ({id, config: agent})),
    privateWorkspace: {directory: join(root, 'work'), owner, origin, agents: ['research', 'build']},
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
  await page.keyboard.press('Tab');
  assert.equal(await page.locator('#agent').evaluate(el => el === document.activeElement && getComputedStyle(el).outlineStyle !== 'none'), true);

  const title = '<fixture-title> durable chat';
  await page.getByLabel('Agent', {exact: true}).selectOption('research');
  await page.getByLabel('New conversation title').fill(title);
  // Lose the response after the real gateway acknowledges the durable create.
  const create = page.getByRole('button', {name: 'Create conversation'});
  await page.route('**/api/conversations', async route => {
    assert.equal(route.request().method(), 'POST');
    const committed = await route.fetch();
    assert.equal(committed.status(), 201);
    await route.abort('failed');
  }, {times: 1});
  await create.click();
  await page.waitForFunction(() => /could not be confirmed|Connection interrupted/.test(document.getElementById('status').textContent));
  const firstRows = await (await context.request.get('/api/conversations')).json();
  assert.equal(firstRows.length, 1);
  assert.equal(await page.getByLabel('New conversation title').inputValue(), title);
  assert.equal(await page.getByLabel('New conversation title').isDisabled(), true);
  await page.getByRole('button', {name: 'Retry create', exact: true}).click();
  await says(page, '#detail-heading', title);
  const rows = await (await context.request.get('/api/conversations')).json();
  assert.equal(rows[0].id, firstRows[0].id);
  assert.equal(rows.length, 1);
  const path = `/api/conversations/${rows[0].id}`;
  assert.equal((await reader.request.get(path)).status(), 403);
  await page.getByLabel('Message', {exact: true}).fill('First browser message');
  // A one-pixel image created by Chromium, not an external fixture asset.
  const data = await page.evaluate(() => {
    const canvas = document.createElement('canvas');
    canvas.width = canvas.height = 1;
    return canvas.toDataURL('image/png').split(',')[1];
  });
  await page.getByLabel('Images').setInputFiles({name: 'pixel.png', mimeType: 'image/png', buffer: Buffer.from(data, 'base64')});
  await page.getByRole('button', {name: 'Send message'}).click();
  await says(page, '#turn-state', 'Turn completed.');
  const transcript = await (await context.request.get(path)).json();
  assert.equal(transcript.turns[0].text, 'First browser message');
  assert.equal(transcript.turns[0].attachments, 1);
  assert.match(transcript.turns[0].reply, /^First browser message via /);
  await says(page, '#transcript', transcript.turns[0].reply);

  // A second device edits the same document. The stale editor must not overwrite it.
  const narrow = await browser.newContext({baseURL: origin, ignoreHTTPSErrors: true,
    httpCredentials: {...credential(owner), origin, send: 'always'}, viewport: {width: 375, height: 812}});
  narrow.setDefaultTimeout(7500);
  const mobile = await narrow.newPage();
  mobile.on('pageerror', error => errors.push(error.message));
  mobile.on('dialog', dialog => dialog.accept());
  await mobile.goto('/');
  await mobile.getByRole('button', {name: `${title} · research`, exact: true}).click();
  await says(mobile, '#transcript', transcript.turns[0].reply);
  assert.equal(await mobile.locator('#detail-heading fixture-title').count(), 0);
  await page.getByLabel('Conversation title', {exact: true}).fill('Unsaved desktop draft');
  await mobile.getByLabel('Conversation title', {exact: true}).fill('Updated on mobile');
  await mobile.getByRole('button', {name: 'Save title'}).click();
  await says(mobile, '#status', 'Title saved.');
  await page.getByRole('button', {name: 'Save title'}).click();
  await says(page, '#status', 'Reload before trying again.');
  assert.equal(await page.getByLabel('Conversation title', {exact: true}).inputValue(), 'Unsaved desktop draft');
  assert.equal(await page.getByRole('button', {name: 'Save title'}).isDisabled(), true);
  assert.equal((await (await context.request.get(path)).json()).title, 'Updated on mobile');

  await mobile.getByText('Settings', {exact: true}).click();
  await mobile.getByLabel('Default agent for new conversations').selectOption('build');
  await mobile.getByLabel('Show live progress').uncheck();
  await mobile.getByRole('button', {name: 'Save settings'}).click();
  await says(mobile, '#status', 'Settings saved.');
  await mobile.getByLabel('Message', {exact: true}).fill('Hold for cancellation');
  await mobile.getByRole('button', {name: 'Send message'}).click();
  const running = await waitFor(async () => (await narrow.request.get(path)).json(), row => Boolean(row.progress?.text), gateway);
  assert.equal(await mobile.locator('#progress').isVisible(), false);
  assert.equal((await reader.request.post(`${path}/turns/${running.turns.at(-1).id}/cancel`, {headers: {Origin: origin}})).status(), 403);
  await mobile.getByRole('button', {name: 'Cancel turn'}).click();
  await says(mobile, '#turn-state', 'Turn cancelled.');
  await mobile.getByRole('button', {name: 'Archive conversation'}).click();
  await says(mobile, '#status', 'Conversation archived.');
  assert.equal(await mobile.getByRole('button', {name: 'Send message'}).isVisible(), false);
  await mobile.getByLabel('Show archived').check();
  await mobile.getByRole('button', {name: 'Restore conversation'}).click();
  await says(mobile, '#status', 'Conversation restored.');
  await mobile.getByLabel('New conversation title').fill('Second agent chat');
  await mobile.getByRole('button', {name: 'Create conversation'}).click();
  await says(mobile, '#detail-hint', 'build · Active');
  await says(mobile, '#transcript', 'No messages yet.');
  assert.equal(await mobile.evaluate(() => document.documentElement.scrollWidth <= innerWidth), true);

  const search = mobile.getByRole('searchbox', {name: 'Find conversations'});
  const saved = mobile.getByRole('list', {name: 'Saved conversations'});
  await mobile.getByLabel('Message', {exact: true}).fill('Keep this unsent draft');
  await search.fill('  MOBILE  ');
  assert.deepEqual(await saved.getByRole('button').allTextContents(), ['Updated on mobile · research']);
  await says(mobile, '#conversation-results', '1 of 2 conversations');
  assert.equal(await mobile.getByLabel('Message', {exact: true}).inputValue(), 'Keep this unsent draft');
  await says(mobile, '#detail-heading', 'Second agent chat');
  await search.fill('BUILD');
  assert.deepEqual(await saved.getByRole('button').allTextContents(), ['Second agent chat · build']);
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
  await mobile.getByRole('button', {name: 'Updated on mobile · research', exact: true}).click();
  await says(mobile, '#transcript', 'Turn cancelled.');
  assert.equal(await mobile.getByLabel('Agent', {exact: true}).inputValue(), 'build');
  await mobile.getByLabel('Message', {exact: true}).fill('Resumed browser message');
  await mobile.getByRole('button', {name: 'Send message'}).click();
  await says(mobile, '#turn-state', 'Turn completed.');
  const resumed = await (await context.request.get(path)).json();
  assert.deepEqual(resumed.turns.map(t => t.state), ['completed', 'cancelled', 'completed']);
  assert.equal(resumed.turns[2].reply, transcript.turns[0].reply.replace('First browser message', 'Resumed browser message'));
  assert.deepEqual(errors, []);
  console.log('Private workspace HTTPS Chromium passed: owner/denied access, desktop and narrow UI, image input, stale edit, settings, cancellation, archive/restore and restart continuity.');
} finally {
  await browser?.close();
  for (const child of children.reverse()) await stop(child);
  await rm(root, {force: true, recursive: true});
}
