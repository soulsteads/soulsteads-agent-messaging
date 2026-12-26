// Redeem a Manager launch ticket from a different loopback origin in a real
// browser. Synthetic credentials only; the documented deployment is same-site
// (127.0.0.1 on two ports), so the SameSite=Strict session cookie must be kept.
import assert from 'node:assert/strict';
import {execFileSync, spawn} from 'node:child_process';
import {once} from 'node:events';
import {chmod, copyFile, mkdir, mkdtemp, readFile, realpath, rm, writeFile} from 'node:fs/promises';
import http from 'node:http';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {fileURLToPath, pathToFileURL} from 'node:url';

const fixtures = fileURLToPath(new URL('.', import.meta.url));
const modulePath = process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
const {chromium} = await import(modulePath ? pathToFileURL(resolve(modulePath)).href : 'playwright');
const binary = await realpath(process.argv[2] ?? 'target/debug/soulsteads-messaging');
const root = await realpath(await mkdtemp(join(tmpdir(), 'mgr-')));
const setup = join(root, 'p');
const manifest = join(setup, 'workspace.json');
const freePort = async () => {
  const probe = createServer();
  probe.listen(0, '127.0.0.1');
  await once(probe, 'listening');
  const {port} = probe.address();
  await new Promise(done => probe.close(done));
  return port;
};
const port = await freePort();
const managerPort = await freePort();
const origin = `http://127.0.0.1:${port}`;
const managerOrigin = `http://127.0.0.1:${managerPort}`;
let child, site, browser;
try {
  const bin = join(root, 'bin');
  await mkdir(bin);
  await copyFile(join(fixtures, 'workspace-quickstart-codex.py'), join(bin, 'codex'));
  await chmod(join(bin, 'codex'), 0o755);
  const env = {PATH: `${bin}:${process.env.PATH}`, HOME: root};
  execFileSync(binary, ['workspace', 'setup', '--prepare', '--directory', setup, '--backend', 'codex', '--port', String(port)],
    {env, cwd: root, stdio: 'pipe'});
  const key = (await readFile(join(setup, 'login-key'), 'utf8')).trim();
  const raw = JSON.parse(await readFile(manifest, 'utf8'));
  raw.privateWorkspace.managerLoginOrigin = managerOrigin;
  await writeFile(manifest, JSON.stringify(raw, null, 2));

  child = spawn(binary, ['--serve', '--config', manifest], {cwd: setup, env: {}, stdio: ['ignore', 'ignore', 'pipe']});
  let diagnostics = '';
  child.stderr.on('data', bytes => { diagnostics = (diagnostics + bytes).slice(-2000); });
  let ready = false;
  for (let i = 0; i < 100 && !ready; i++) {
    assert.equal(child.exitCode, null, `Messaging exited early: ${diagnostics}`);
    try { ready = (await fetch(`${origin}/login`, {redirect: 'manual'})).ok; } catch { /* still starting */ }
    if (!ready) await new Promise(done => setTimeout(done, 80));
  }
  assert.ok(ready, 'Workspace did not start');

  const socket = execFileSync('find', [setup, '-name', 'manager-launch.sock']).toString().trim();
  assert.ok(socket, 'the owner-only Manager launch socket exists');
  const ticket = await new Promise((done, fail) => {
    const request = http.request({socketPath: socket, path: '/workspace/login/manager/issue', method: 'POST',
      headers: {Host: `127.0.0.1:${port}`, Authorization: `Bearer ${key}`}}, response => {
      let body = '';
      response.on('data', chunk => { body += chunk; });
      response.on('end', () => response.statusCode === 200 ? done(JSON.parse(body).ticket) : fail(new Error(`issue ${response.statusCode}`)));
    });
    request.on('error', fail);
    request.end();
  });

  site = http.createServer((_, response) => { response.setHeader('content-type', 'text/html'); response.end('<!doctype html><title>manager</title>'); })
    .listen(managerPort, '127.0.0.1');
  await once(site, 'listening');
  browser = await chromium.launch({executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE, chromiumSandbox: true});
  const context = await browser.newContext();
  const page = await context.newPage();
  await page.goto(`${managerOrigin}/`);
  const redeem = value => page.evaluate(async ([target, ticketValue]) => (await fetch(`${target}/workspace/login/manager/redeem`, {
    method: 'POST', credentials: 'include',
    headers: {'content-type': 'application/x-www-form-urlencoded'}, body: new URLSearchParams({ticket: ticketValue}),
  })).status, [origin, value]);

  assert.equal(await redeem(ticket), 204, 'the Manager origin can redeem a fresh ticket');
  const cookie = (await context.cookies(origin)).find(item => item.name === '__Host-messaging-workspace');
  assert.ok(cookie, 'the browser keeps the Workspace session cookie');
  assert.ok(cookie.httpOnly && cookie.secure && cookie.sameSite === 'Strict');
  assert.equal((await context.request.get(`${origin}/api/workspace`)).status(), 200, 'the redeemed session is admitted');
  assert.equal(await redeem(ticket), 401, 'a ticket is single use');
  console.log('Manager launch ticket redeemed cross-origin on loopback: session kept, single use, SameSite=Strict.');
} finally {
  await browser?.close();
  site?.close();
  if (child && child.exitCode === null) {
    const done = once(child, 'exit');
    child.kill('SIGTERM');
    const fallback = setTimeout(() => child.kill('SIGKILL'), 4000);
    await done;
    clearTimeout(fallback);
  }
  await rm(root, {recursive: true, force: true});
}
