import assert from 'node:assert/strict';
import {execFileSync, spawn, spawnSync} from 'node:child_process';
import {once} from 'node:events';
import {mkdir, mkdtemp, readFile, realpath, rm, writeFile} from 'node:fs/promises';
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
async function stopService() {
  if (service && service.exitCode === null && service.signalCode === null) {
    const exited = once(service, 'exit');
    service.kill('SIGTERM');
    const fallback = setTimeout(() => service.kill('SIGKILL'), 4000);
    try { await exited; } finally { clearTimeout(fallback); }
  }
}
try {
  const workspace = join(root, 'workspace');
  const state = join(root, 'state');
  for (const path of [workspace, state, join(state, 'review'), join(state, 'other'),join(state,'host-managed')]) await mkdir(path, {mode: 0o700});
  const reservation = createServer().listen(0, '127.0.0.1');
  await once(reservation, 'listening');
  const origin = 'http://127.0.0.1:' + reservation.address().port;
  await new Promise((ok, reject) => reservation.close(err => err ? reject(err) : ok()));
  const manifest = join(root, 'gateway.json');
  await writeFile(manifest, JSON.stringify({
    stateDir: state,
    agents: [{id: 'review', config: {
      acp: {command: backend, args: ['--echo-prompt']},
      web: {attachments: {enabled: true, allowedMimeTypes: ['image/png']}},
    }},{id:'other',config:{rateLimitSeconds:7,acp:{command:backend,args:['--echo-prompt']}}},
      {id:'host-managed',config:{rateLimitSeconds:'{env:FIXTURE_COOLDOWN}',acp:{command:backend,args:['--echo-prompt']}}}],
    privateWorkspace: {directory: workspace, owner: 'fixture-owner', origin, browserLogin: true, agents: ['review','other','host-managed']},
  }), {mode: 0o600});
  const fixtureEnv={FIXTURE_COOLDOWN:'11'};
  const cli = (agent,...args) => spawnSync(binary,['--config',manifest,'workspace','configure','--agent',agent,...args],{cwd:root,env:fixtureEnv,encoding:'utf8',timeout:15000});
  const saved = async () => JSON.parse(await readFile(manifest,'utf8'));
  const savedAgent = async id => (await saved()).agents.find(a=>a.id===id).config;
  const readStatus = agent => {
    const result=cli(agent,'status','--json');
    assert.equal(result.status,0);
    return JSON.parse(result.stdout).agent.messageCooldown;
  };
  assert.equal(readStatus('review').value,5,'Default local interval');
  assert.equal(readStatus('other').value,7);
  const original=await readFile(manifest);
  const managed=readStatus('host-managed');
  assert.equal(managed.hostManaged,true);
  assert.equal(managed.value,undefined);
  assert(!JSON.stringify(managed).includes('FIXTURE_COOLDOWN'));
  const deniedHost=cli('host-managed','cooldown','--seconds','6');
  assert.notEqual(deniedHost.status,0); assert.match(deniedHost.stderr,/managed on the host/);
  assert.deepEqual(await readFile(manifest),original);
  for(const value of ['601','-1','1.5']){
    const denied=cli('review','cooldown','--seconds',value);
    assert.notEqual(denied.status,0); assert.deepEqual(await readFile(manifest),original);
  }
  const configured=cli('review','cooldown','--seconds','10');
  assert.equal(configured.status,0);
  assert.equal(readStatus('review').value,10);
  assert.equal((await savedAgent('other')).rateLimitSeconds,7);
  const access = execFileSync(binary, ['workspace', 'issue-key', '--directory', workspace], {cwd: root, env: {}}).toString().trim();
  async function startService() {
    service = spawn(binary, ['--serve', '--config', manifest], {cwd: root, env: fixtureEnv, stdio: ['ignore', 'ignore', 'inherit']});
    let httpReady = false;
    for (let i = 0; i < 200 && !httpReady; i++) {
      assert.equal(service.exitCode, null);
      httpReady = await fetch(origin + '/login').then(r => r.ok).catch(() => false);
      if (!httpReady) await new Promise(ok => setTimeout(ok, 25));
    }
    assert.equal(httpReady, true);
  }
  await startService();
  const locked=await readFile(manifest);
  assert.notEqual(cli('review','cooldown','--seconds','0').status,0,'Headless edits require stopped service');
  assert.deepEqual(await readFile(manifest),locked);
  browser = await chromium.launch({executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE, chromiumSandbox: true});
  const page = await browser.newPage({viewport: {width: 390, height: 780}});
  const errors = [];
  page.on('pageerror', error => errors.push(error.message));
  await page.goto(origin + '/login');
  await page.getByLabel('Workspace access key').fill(access);
  await page.getByRole('button', {name: 'Sign in', exact: true}).click();
  async function chooseAgent(page,id) {
    const menu=page.getByRole('button',{name:'Agents',exact:true});
    const agent=page.locator('#agents button[data-agent="'+id+'"]');
    await menu.waitFor({state:'visible'});
    await agent.waitFor({state:'attached'});
    if(!await agent.isVisible()) await menu.click();
    await agent.click();
    await page.locator('#detail-heading').filter({hasText:id}).waitFor();
  }
  await chooseAgent(page,'review');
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
  // Save only this agent's interval through the actual compiled editor.
  // Direct API refusal is checked separately from browser constraints.
  const readConfiguration = page => page.evaluate(async()=>{
    const res=await fetch('/api/configuration'); assertStatus(res);
    function assertStatus(response){if(!response.ok)throw Error('Configuration read '+response.status);}
    return res.json();
  });
  const current=await readConfiguration(page);
  assert.equal(current.agents.find(a=>a.id==='review').messageCooldown.value,10);
  assert.equal(current.agents.find(a=>a.id==='other').messageCooldown.value,7);
  const beforeInvalid=await readFile(manifest);
  const managedField=current.agents.find(a=>a.id==='host-managed').messageCooldown;
  assert.equal(managedField.hostManaged,true); assert.equal(managedField.value,undefined);
  assert(!JSON.stringify(managedField).includes('FIXTURE_COOLDOWN'));
  const hostDenied=await page.evaluate(async body=>{
    const r=await fetch('/api/configuration',{method:'PATCH',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});
    return {status:r.status,text:await r.text()};
  },{kind:'agentCooldown',agent:'host-managed',revision:current.revision,seconds:6});
  assert.equal(hostDenied.status,422); assert.match(hostDenied.text,/managed on the host/);
  assert.deepEqual(await readFile(manifest),beforeInvalid);
  for(const seconds of [601,-1,1.5,'10',null]){
    const result=await page.evaluate(async body=>{
      const r=await fetch('/api/configuration',{method:'PATCH',headers:{'Content-Type':'application/json'},body:JSON.stringify(body)});
      return {status:r.status,text:await r.text()};
    },{kind:'agentCooldown',agent:'review',revision:current.revision,seconds});
    assert.equal(result.status,422);
    assert.match(result.text,/whole number from 0 to 600 seconds/);
    assert.deepEqual(await readFile(manifest),beforeInvalid);
  }
  await page.getByRole('button',{name:'Configuration',exact:true}).click();
  const panel=page.locator('#workspace-configuration');
  const agentPicker=panel.getByLabel('Agent',{exact:true});
  await agentPicker.selectOption('review');
  const cooldown=panel.getByLabel('Message cooldown (seconds)',{exact:true});
  assert.equal(await cooldown.inputValue(),'10');
  await cooldown.fill('601');
  assert(await cooldown.evaluate(el=>el.validity.rangeOverflow));
  await cooldown.fill('0');
  const staged=page.waitForResponse(r=>r.request().method()==='PATCH'&&new URL(r.url()).pathname==='/api/configuration');
  await panel.locator('section').filter({has:page.getByRole('heading',{name:'Message cooldown',exact:true})})
    .getByRole('button',{name:'Save message cooldown for review',exact:true}).click();
  assert.equal((await staged).status(),200);
  await panel.getByText('Saved. Restart the service to apply.',{exact:true}).waitFor();
  assert.equal((await savedAgent('review')).rateLimitSeconds,0);
  assert.equal((await savedAgent('other')).rateLimitSeconds,7);
  assert.equal((await savedAgent('host-managed')).rateLimitSeconds,'{env:FIXTURE_COOLDOWN}');
  assert.equal((await readConfiguration(page)).pendingRestart,true);
  await page.getByRole('button',{name:'Back to chats'}).click();
  await draft.fill('Staged but not applied');
  assert.equal((await sendTurn()).status(),429,'Saving alone does not change the running interval');
  assert.equal((await chat()).revision,2,'Refused turn never changes the transcript');
  await page.close();
  await stopService();
  assert.equal(readStatus('review').value,0);
  assert.equal(readStatus('other').value,7);
  await startService();
  const restarted=await browser.newPage({viewport:{width:390,height:780}});
  await restarted.goto(origin+'/login');
  await restarted.getByLabel('Workspace access key').fill(access);
  await restarted.getByRole('button',{name:'Sign in',exact:true}).click();
  await chooseAgent(restarted,'review');
  const turn = async (id,text,expected) => {
    const path='/api/agents/'+id+'/chat/turns';
    const response=restarted.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname===path);
    await restarted.getByLabel('Message',{exact:true}).fill(text);
    await restarted.getByRole('button',{name:'Send message',exact:true}).click();
    assert.equal((await response).status(),expected);
    if(expected===202) await restarted.waitForFunction(({id,text})=>{
      return fetch('/api/agents/'+id+'/chat').then(r=>r.json()).then(chat=>
        chat.turns.at(-1)?.state==='completed' && chat.turns.at(-1)?.reply?.includes(text));
    },{id,text});
  };
  await turn('review','First after restart',202);
  await turn('review','Second immediately after restart',202);
  await chooseAgent(restarted,'other');
  await turn('other','Independent agent first',202);
  await turn('other','Independent agent second',429);
  const otherChat=await restarted.evaluate(async()=> (await fetch('/api/agents/other/chat')).json());
  assert.equal(otherChat.revision,1,'Other agent retained interval and unchanged transcript');
  console.log('Workspace Chromium cooldown passed: CLI default and change, actual 429/retry, invalid no-write, web stage zero only on restart, consecutive local turns, other agent unchanged.');
} finally {
  await browser?.close();
  await stopService();
  await rm(root, {recursive: true, force: true});
}
