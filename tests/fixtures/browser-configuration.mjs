import assert from 'node:assert/strict';
import {execFileSync, spawn} from 'node:child_process';
import {once} from 'node:events';
import {chmod, mkdtemp, mkdir, readFile, realpath, rm, stat, writeFile} from 'node:fs/promises';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

const modulePath = process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
const {chromium} = await import(modulePath ? pathToFileURL(resolve(modulePath)).href : 'playwright');
const binary = await realpath(process.argv[2] ?? 'target/debug/soulsteads-messaging');
const fixture = await realpath(process.argv[3] ?? 'target/debug/acp-fixture');
const root = await realpath(await mkdtemp(join(tmpdir(), 'messaging-configuration-')));
const manifest = join(root, 'gateway.json');
const api = '/api/configuration';
const secretMarker = 'do-not-expose-this-fixture-credential';
let browser, child, failure;
async function halt() {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  const done = once(child, 'exit');
  child.kill('SIGTERM');
  const deadline = setTimeout(() => child.kill('SIGKILL'), 4000);
  try { await done; } finally { clearTimeout(deadline); }
}
const socket = createServer();
socket.listen(0, '127.0.0.1');
await once(socket, 'listening');
const origin = 'http://127.0.0.1:' + socket.address().port;
await new Promise(ok => socket.close(ok));
const persisted = async () => JSON.parse(await readFile(manifest, 'utf8'));

async function start(request) {
  failure = '';
  child = spawn(binary, ['--serve', '--config', manifest], {cwd: root, env: {}, stdio: ['ignore','ignore','pipe']});
  child.stderr.on('data', data => { failure = (failure + data).slice(-4000); });
  for (let i = 0; i < 100; i++) {
    assert.equal(child.exitCode, null, failure);
    try { if ((await request.get('/login', {timeout: 250})).ok()) return; } catch {}
    await new Promise(ok => setTimeout(ok, 50));
  }
  assert.fail('Gateway startup timed out: ' + failure);
}
async function signIn(viewport, accessKey) {
  const context = await browser.newContext({baseURL: origin, viewport});
  context.setDefaultTimeout(8000);
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', e => errors.push(e.message));
  await page.goto('/');
  await page.getByLabel('Workspace access key').fill(accessKey);
  const signIn = page.waitForResponse(r => r.request().method() === 'POST' && new URL(r.url()).pathname === '/login');
  await page.getByRole('button', {name:'Sign in', exact:true}).click();
  assert.equal((await signIn).status(), 303);
  const sidebar = page.getByRole('button', {name:'Agents', exact:true});
  if (await sidebar.getAttribute('aria-expanded') !== 'true') await sidebar.click();
  return {context,page,errors};
}
async function visit(viewport, accessKey) {
  const {context,page,errors} = await signIn(viewport, accessKey);
  const panel = page.locator('#workspace-configuration');
  await panel.locator('summary').first().waitFor({state:'visible'});
  await panel.getByText('Configuration', {exact:true}).click();
  const telegram = panel.locator('summary').filter({hasText:/^Telegram$/});
  await telegram.click();
  return {context,page,panel,errors,telegram:panel.locator('fieldset').filter({has: page.getByLabel('Native slash commands',{exact:true})})};
}
try {
  for (const dir of ['agents','agents/research','work']) await mkdir(join(root,dir), {mode:0o700});
  const source = {
    stateDir: join(root,'agents'),
    agents: [{id:'research',config:{
      acp:{command:fixture,args:['--echo-prompt'],backends:{copilot:{command:fixture,args:[]}}},
      telegram:{enabled:false,token:secretMarker},
    }}],
    privateWorkspace:{directory:join(root,'work'),owner:'fixture-owner',origin,browserLogin:true,agents:['research']},
  };
  await writeFile(manifest, JSON.stringify(source), {mode:0o600});
  const accessKey = execFileSync(binary,['workspace','issue-key','--directory',join(root,'work')], {cwd:root,env:{}}).toString().trim();
  browser = await chromium.launch(process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE ? {executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE} : {});
  const visitor = await browser.newContext({baseURL:origin});
  await start(visitor.request);
  assert.equal((await visitor.request.get(api,{headers:{'x-workspace-user':'fixture-owner'}})).status(),401);
  const desktop = await visit({width:1280,height:800},accessKey);
  const mobile = await visit({width:390,height:844},accessKey);
  assert.equal(await desktop.telegram.getByLabel('Native slash commands').isVisible(),true);
  assert.equal(await mobile.telegram.getByLabel('Native slash commands').isVisible(),true);
  const screenshotDir = process.env.SOULSTEADS_CONFIGURATION_SCREENSHOT_DIR;
  if (screenshotDir) {
    await mkdir(screenshotDir,{recursive:true});
    await desktop.panel.locator('summary').first().evaluate(el=>el.scrollIntoView({block:'start'}));
    await mobile.telegram.getByLabel('Native slash commands').evaluate(el=>el.scrollIntoView({block:'center'}));
    await Promise.all([
      desktop.page.screenshot({path:join(screenshotDir,'workspace-configuration-desktop.png'),animations:'disabled'}),
      mobile.page.screenshot({path:join(screenshotDir,'workspace-configuration-mobile.png'),animations:'disabled'}),
    ]);
  }
  const snapshot = await desktop.context.request.get(api);
  assert.equal(snapshot.status(),200);
  assert.equal(snapshot.headers()['cache-control'],'no-store');
  const text = await snapshot.text();
  assert.ok(!text.includes(secretMarker) && !text.includes(fixture), 'Do not return credentials or host executable paths');
  const before = JSON.parse(text);
  const forbidden = await desktop.context.request.patch(api,{headers:{Origin:'https://other.example'},data:{kind:'backend',agent:'research',backend:'copilot',revision:before.revision}});
  assert.equal(forbidden.status(),403);
  const invalid = await desktop.context.request.patch(api,{headers:{Origin:origin},data:{kind:'connector',agent:'research',connector:'telegram',revision:before.revision,values:{token:'another-value'}}});
  assert.equal(invalid.status(),422);
  assert.equal(await desktop.panel.getByText('Web chat',{exact:true}).isVisible(),true);
  const noSecondUi = await desktop.context.request.patch(api,{headers:{Origin:origin},data:{
    kind:'connector',agent:'research',connector:'web',revision:before.revision,values:{enabled:true},
  }});
  assert.equal(noSecondUi.status(),422,'Workspace configuration cannot enable a second web listener');
  assert.equal((await persisted()).agents[0].config.web,undefined);
  assert.equal((await persisted()).agents[0].config.telegram.token,secretMarker);

  const toggle = desktop.telegram.getByLabel('Native slash commands');
  await toggle.check();
  const saveDesktop = desktop.page.waitForResponse(r => r.request().method() === 'PATCH' && new URL(r.url()).pathname === api);
  await desktop.telegram.getByRole('button',{name:'Save changes'}).click();
  assert.equal((await saveDesktop).status(),200);
  assert.equal((await persisted()).agents[0].config.telegram.nativeCommands,true);
  assert.equal((await stat(manifest)).mode & 0o777,0o600);

  const mobileToggle = mobile.telegram.getByLabel('Respond to mentions');
  await mobileToggle.uncheck();
  const saveMobile = mobile.page.waitForResponse(r => r.request().method() === 'PATCH' && new URL(r.url()).pathname === api);
  await mobile.telegram.getByRole('button',{name:'Save changes'}).click();
  assert.equal((await saveMobile).status(),409);
  await mobile.telegram.getByText(/host configuration changed/).waitFor();
  assert.equal(await mobileToggle.isChecked(),false,'Keep the unsaved mobile edit after conflict');
  await mobile.panel.getByRole('button',{name:'Reload configuration'}).click();
  await mobile.panel.getByText(/Review your retained edits/).waitFor();
  assert.equal(await mobileToggle.isChecked(),false);
  const retry = mobile.page.waitForResponse(r => r.request().method() === 'PATCH' && new URL(r.url()).pathname === api);
  await mobile.telegram.getByRole('button',{name:'Save changes'}).click();
  assert.equal((await retry).status(),200);
  const config = (await persisted()).agents[0].config;
  assert.equal(config.telegram.nativeCommands,true);
  assert.equal(config.telegram.respondToMentions,false);
  assert.equal(config.telegram.token,secretMarker);

  await mobile.telegram.getByText('Saved. Restart the service to apply.').waitFor();
  const backend = mobile.panel.getByLabel('Default backend');
  await backend.selectOption('copilot');
  const saveBackend = mobile.panel.locator('form').filter({has:mobile.page.locator('select')}).getByRole('button',{name:'Save changes'});
  assert.equal(await saveBackend.count(), 1, 'Exactly one backend save button');
  assert.equal(await saveBackend.isEnabled(), true, 'Backend save is enabled after choosing a different preset');
  const [backendResponse] = await Promise.all([
    mobile.page.waitForResponse(r => r.request().method() === 'PATCH' && new URL(r.url()).pathname === api),
    saveBackend.click({timeout:3000}),
  ]);
  assert.equal(backendResponse.status(),200);
  assert.equal((await persisted()).agents[0].config.acp.defaultBackend,'copilot');
  assert.equal((await (await mobile.context.request.get(api)).json()).pendingRestart,true);
  for (const [connector, key, value] of [
    ['matrix','formatHtml',true],
    ['mattermost','respondToMentions',false],
    ['web','attachments.enabled',true],
  ]) {
    const current = await (await mobile.context.request.get(api)).json();
    const save = await mobile.context.request.patch(api, {headers:{Origin:origin}, data:{
      kind:'connector', revision:current.revision, agent:'research', connector, values:{[key]:value},
    }});
    assert.equal(save.status(),200, connector + ' accepts its supported non-credential setting');
  }
  const after = (await persisted()).agents[0].config;
  assert.equal(after.matrix.formatHtml,true);
  assert.equal(after.mattermost.respondToMentions,false);
  assert.equal(after.web.attachments.enabled,true);
  assert.deepEqual([...mobile.errors,...desktop.errors],[]);
  await halt();
  await start(visitor.request);
  const resumed = await visit({width:1280,height:800},accessKey);
  assert.equal(await resumed.panel.getByLabel('Default backend').evaluate(el=>el.value),'copilot');
  assert.equal((await (await resumed.context.request.get(api)).json()).pendingRestart,false);
  const draft = await persisted();
  draft.privateWorkspace.configurationEditor = false;
  await writeFile(manifest, JSON.stringify(draft));
  assert.equal((await resumed.context.request.get(api)).status(),503, 'Host opt-out blocks access to the running editor');
  await halt();
  await start(visitor.request);
  const optedOut = await signIn({width:1280,height:800},accessKey);
  assert.equal(await optedOut.page.locator('#workspace-configuration').isVisible(),false);
  assert.equal((await optedOut.context.request.get(api)).status(),404);
  const optedOutWrite = await optedOut.context.request.patch(api,{headers:{Origin:origin},data:{
    kind:'backend',agent:'research',backend:'opencode',revision:before.revision,
  }});
  assert.equal(optedOutWrite.status(),404);
  assert.equal((await persisted()).agents[0].config.acp.defaultBackend,'copilot');

  // Upgrading an existing setup with a non-private manifest must not break chat.
  await halt();
  delete draft.privateWorkspace.configurationEditor;
  await writeFile(manifest, JSON.stringify(draft));
  await chmod(manifest,0o644);
  await start(visitor.request);
  const ineligible = await signIn({width:1280,height:800},accessKey);
  assert.equal(await ineligible.page.locator('#workspace-configuration').isVisible(),false);
  assert.equal((await ineligible.context.request.get(api)).status(),404);
  assert.equal((await ineligible.context.request.get('/api/workspace')).status(),200);

  await halt();
  const checkManifest = () => execFileSync(binary,['--check-config','--config',manifest],{cwd:root,env:{},stdio:['ignore','pipe','pipe']}).toString();
  await chmod(manifest,0o600);
  draft.privateWorkspace.origin = 'https://workspace.example.test';
  await writeFile(manifest, JSON.stringify(draft));
  checkManifest();
  draft.privateWorkspace.configurationEditor = true;
  await writeFile(manifest, JSON.stringify(draft));
  assert.throws(checkManifest,e=>e.status !== 0 && e.stderr.toString().includes('requires loopback HTTP'));
  console.log('Live Workspace configuration passed: default on, explicit opt-out, safe fallback, authenticated edit, scoped fields, revision recovery, and restart.');
} finally {
  if (browser) await browser.close();
  await halt();
  await rm(root,{recursive:true,force:true});
}
