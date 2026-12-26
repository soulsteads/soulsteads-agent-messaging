import assert from 'node:assert/strict';
import {execFileSync, spawn} from 'node:child_process';
import {once} from 'node:events';
import {mkdir, mkdtemp, realpath, rm, writeFile} from 'node:fs/promises';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

const modulePath = process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
const {chromium} = await import(modulePath ? pathToFileURL(resolve(modulePath)).href : 'playwright');
const binary = await realpath(process.argv[2] ?? 'target/debug/soulsteads-messaging');
const backend = await realpath(process.argv[3] ?? 'target/debug/acp-fixture');
const root = await realpath(await mkdtemp(join(tmpdir(), 'cooldown-')));
let browser;
let service;
try {
  const workspace = join(root, 'workspace');
  const state = join(root, 'state');
  for (const path of [workspace, state, join(state, 'review')]) await mkdir(path, {mode: 0o700});
  const reservation = createServer().listen(0, '127.0.0.1');
  await once(reservation, 'listening');
  const origin = 'http://127.0.0.1:' + reservation.address().port;
  await new Promise((ok, reject) => reservation.close(err => err ? reject(err) : ok()));
  const manifest = join(root, 'gateway.json');
  await writeFile(manifest, JSON.stringify({
    stateDir: state,
    agents: [{id: 'review', config: {
      rateLimitSeconds: 10,
      acp: {command: backend, args: ['--echo-prompt']},
      web: {attachments: {enabled: true, allowedMimeTypes: ['image/png']}},
    }}],
    privateWorkspace: {directory: workspace, owner: 'fixture-owner', origin, browserLogin: true, agents: ['review']},
  }), {mode: 0o600});
  const access = execFileSync(binary, ['workspace', 'issue-key', '--directory', workspace], {cwd: root, env: {}}).toString().trim();
  service = spawn(binary, ['--serve', '--config', manifest], {cwd: root, env: {}, stdio: ['ignore', 'ignore', 'inherit']});
  let httpReady = false;
  for (let i = 0; i < 200 && !httpReady; i++) {
    assert.equal(service.exitCode, null);
    httpReady = await fetch(origin + '/login').then(r => r.ok).catch(() => false);
    if (!httpReady) await new Promise(ok => setTimeout(ok, 25));
  }
  assert.equal(httpReady, true);
  browser = await chromium.launch({executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE, chromiumSandbox: true});
  const page = await browser.newPage({viewport: {width: 390, height: 780}});
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.goto(origin + '/login');
  await page.getByLabel('Workspace access key').fill(access);
  await page.getByRole('button', {name: 'Sign in', exact: true}).click();
  const draft = page.getByLabel('Message', {exact: true});
  const send = page.getByRole('button', {name: 'Send message', exact: true});
  const turnPath = '/api/agents/review/chat/turns';
  const seen = [];
  page.on('request', req => {
    if (req.method() === 'POST' && new URL(req.url()).pathname === turnPath) seen.push(req.postDataJSON().text);
  });
  const sendTurn = async () => {
    const result = page.waitForResponse(res => res.request().method() === 'POST' && new URL(res.url()).pathname === turnPath);
    await send.click();
    return result;
  };
  const chat = () => page.evaluate(async () => {
    const response = await fetch('/api/agents/review/chat');
    if (!response.ok) throw Error('Chat read failed: ' + response.status);
    return response.json();
  });
  const status = async value => {
    await page.waitForFunction(value => document.querySelector('#turn-state').textContent.includes(value), value);
  };
  await draft.fill('first');
  assert.equal((await sendTurn()).status(), 202);
  await status('Turn completed.');
  const initial = await chat();
  assert.equal(initial.revision, 1);
  await draft.fill('Keep this draft during cooldown');
  await page.getByLabel('Attach images').setInputFiles({
    name: 'pixel.png',
    mimeType: 'image/png',
    buffer: Buffer.from('iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVQImWNgYGD4DwABBAEAX+XDSwAAAABJRU5ErkJggg==', 'base64'),
  });
  const rejection = await sendTurn();
  assert.equal(rejection.status(), 429);
  assert.deepEqual(await rejection.json(), {code: 'workspace_cooldown'});
  const wait = Number((await rejection.allHeaders())['retry-after']);
  assert.ok(wait > 0 && wait <= 10);
  const feedback = page.locator('#send-feedback');
  await feedback.getByText(/Not sent.*on cooldown/).waitFor();
  assert.equal(await draft.inputValue(), 'Keep this draft during cooldown');
  assert.equal(await page.locator('#image-names').textContent(), '1 image attached: pixel.png (70 bytes)');
  assert.equal(await page.getByRole('button', {name:'Remove pixel.png (70 bytes)', exact:true}).isVisible(), true);
  assert.equal(await page.locator('#draft-conflict').isVisible(), false);
  const rejected = await chat();
  assert.equal(rejected.revision, 1);
  assert.deepEqual(rejected.turns, initial.turns);
  if (process.env.SOULSTEADS_COOLDOWN_SCREENSHOT) await page.screenshot({path: process.env.SOULSTEADS_COOLDOWN_SCREENSHOT});
  await feedback.getByText('Cooldown ended. Send your draft when ready.').waitFor();
  assert.deepEqual(seen, ['first', 'Keep this draft during cooldown']);
  assert.equal((await sendTurn()).status(), 202);
  await status('Turn completed.');
  const final = await chat();
  assert.equal(final.revision, 2);
  assert.equal(final.turns.at(-1).attachments, 1);
  assert.deepEqual(seen, ['first', 'Keep this draft during cooldown', 'Keep this draft during cooldown']);
  assert.equal(await draft.inputValue(), '');
  assert.deepEqual(errors, []);
  console.log('Workspace Chromium cooldown passed: preserved text and PNG, unchanged transcript, expiry notice and explicit retry.');
} finally {
  await browser?.close();
  if (service && service.exitCode === null && service.signalCode === null) {
    const exited = once(service, 'exit');
    service.kill('SIGTERM');
    const fallback = setTimeout(() => service.kill('SIGKILL'), 4000);
    try { await exited; } finally { clearTimeout(fallback); }
  }
  await rm(root, {recursive: true, force: true});
}
