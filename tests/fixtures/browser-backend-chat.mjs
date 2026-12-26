import assert from 'node:assert/strict';
import {execFileSync, spawn} from 'node:child_process';
import {once} from 'node:events';
import {mkdir, mkdtemp, realpath, rm, stat, writeFile} from 'node:fs/promises';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

const modulePath = process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
const {chromium} = await import(modulePath ? pathToFileURL(resolve(modulePath)).href : 'playwright');
const binary = await realpath(process.argv[2] ?? 'target/debug/soulsteads-messaging');
const fixture = await realpath(process.argv[3] ?? 'target/debug/acp-fixture');
const root = await realpath(await mkdtemp(join(tmpdir(), 'messaging-backend-chat-')));
const manifest = join(root,'manifest.json');
const oldAudit = join(root,'old-audit');
const newAudit = join(root,'new-audit');
const exists = path => stat(path).then(()=>true,()=>false);
let browser, child;
const socket = createServer();
socket.listen(0,'127.0.0.1');
await once(socket,'listening');
const origin = `http://127.0.0.1:${socket.address().port}`;
await new Promise(resolve=>socket.close(resolve));
const chat = '/api/agents/local/chat';
async function stop() {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  const done=once(child,'exit'); child.kill('SIGTERM');
  const deadline=setTimeout(()=>child.kill('SIGKILL'),4000);
  try { await done; } finally { clearTimeout(deadline); }
}
async function signIn(accessKey, viewport) {
  const context = await browser.newContext({baseURL:origin,viewport});
  context.setDefaultTimeout(8000);
  const page = await context.newPage();
  const errors=[]; page.on('pageerror', error=>errors.push(error.message));
  await page.goto('/');
  await page.getByLabel('Workspace access key').fill(accessKey);
  await page.getByRole('button',{name:'Sign in',exact:true}).click();
  await page.getByLabel('Message',{exact:true}).waitFor();
  return {context,page,errors};
}
async function openChoice(page) {
  await page.locator('#thread-options summary').click();
  await page.getByRole('button',{name:'Start a new backend chat',exact:true}).click();
}
async function slash(page, text) {
  await page.getByLabel('Message',{exact:true}).fill(text);
  await page.getByRole('button',{name:'Send message'}).click();
}
async function waitReply(view, prompt) {
  await view.page.getByLabel('Message',{exact:true}).fill(prompt);
  const receipt = view.page.waitForResponse(response=>response.request().method()==='POST' && new URL(response.url()).pathname===`${chat}/turns`);
  await view.page.getByRole('button',{name:'Send message'}).click();
  assert.equal((await receipt).status(),202);
  for (let i=0;i<100;i++) {
    const snapshot = await (await view.context.request.get(chat)).json();
    if (snapshot.turns.at(-1)?.text===prompt && snapshot.turns.at(-1)?.state==='completed') {
      assert.ok(snapshot.turns.at(-1).reply.startsWith(prompt));
      await view.page.waitForFunction(()=>document.getElementById('turn-state').textContent === 'Turn completed.');
      return snapshot;
    }
    await new Promise(resolve=>setTimeout(resolve,50));
  }
  assert.fail('Expected fixture reply was not completed');
}
try {
  for (const dir of ['agents','agents/local','work']) await mkdir(join(root,dir),{mode:0o700});
  const source={stateDir:join(root,'agents'),agents:[{id:'local',config:{rateLimitSeconds:0,acp:{
    defaultBackend:'opencode',command:fixture,args:['--echo-prompt'],backends:{
      opencode:{command:fixture,args:['--echo-prompt'],env:{ACP_FIXTURE_PROVIDER_AUDIT:oldAudit,ACP_ECHO_FIXTURE_COMMAND:'skill:fixture-one'}},
      codex:{command:fixture,args:['--echo-prompt'],env:{ACP_FIXTURE_PROVIDER_AUDIT:newAudit,ACP_ECHO_FIXTURE_COMMAND:'fixture-two'}},
      pi:{command:join(root,'missing-backend'),args:[]},
    },
  }}}],privateWorkspace:{directory:join(root,'work'),owner:'fixture-owner',origin,browserLogin:true,agents:['local'],backendChoices:{local:['opencode','codex','pi']}}};
  await writeFile(manifest,JSON.stringify(source),{mode:0o600});
  const accessKey=execFileSync(binary,['workspace','issue-key','--directory',join(root,'work')],{cwd:root,env:{}}).toString().trim();
  browser=await chromium.launch(process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE ? {executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE} : {});
  child=spawn(binary,['--serve','--config',manifest],{cwd:root,env:{},stdio:['ignore','ignore','pipe']});
  let failure=''; child.stderr.on('data',data=>{failure=(failure+data).slice(-4000);});
  const visitor=await browser.newContext({baseURL:origin});
  let ready=false;
  for (let i=0;i<100;i++) {
    assert.equal(child.exitCode,null,failure);
    try { if ((await visitor.request.get('/login',{timeout:250})).ok()) { ready=true;break; } } catch {}
    await new Promise(resolve=>setTimeout(resolve,50));
  }
  assert.ok(ready,`Fixture startup timed out: ${failure}`);
  const desktop=await signIn(accessKey,{width:1280,height:800});
  assert.equal(await exists(oldAudit),false);
  assert.equal(await exists(newAudit),false);
  const writes=[];
  const recordWrite=request=>{if(request.method()==='POST') writes.push(new URL(request.url()).pathname);};
  desktop.page.on('request',recordWrite);
  const dialog=desktop.page.locator('#backend-chat-preview');
  await slash(desktop.page,'/backend status');
  await desktop.page.getByText(/Backend: opencode\./).waitFor();
  const beforeStatus = await (await desktop.context.request.get(chat)).json();
  await slash(desktop.page,'/bridge-config pi status');
  assert.equal(await desktop.page.locator('#status').textContent(),
    'pi: launcher unavailable. Launcher status does not verify an account or model.');
  await slash(desktop.page,'/bridge_config codex status');
  assert.equal(await desktop.page.locator('#status').textContent(),
    'codex: launcher configured. Launcher status does not verify an account or model.');
  await slash(desktop.page,'/bridge-config claude status');
  assert.equal(await desktop.page.locator('#status').textContent(),
    'claude: launcher status is not available among this chat’s host-approved backend choices.');
  assert.deepEqual(await (await desktop.context.request.get(chat)).json(), beforeStatus);
  assert.deepEqual(writes, [], 'Backend status is read-only');
  assert.equal(await exists(oldAudit),false);
  assert.equal(await exists(newAudit),false);
  await slash(desktop.page,'/BACKEND list');
  await dialog.waitFor();
  assert.equal(await dialog.getByLabel('Host-approved backend').inputValue(),'opencode');
  assert.equal(await dialog.locator('option[value="pi"]').isDisabled(),true);
  await dialog.getByRole('button',{name:'Close',exact:true}).click();
  await slash(desktop.page,'/backend pi');
  await desktop.page.getByText(/not available among this agent/).waitFor();
  assert.equal(await dialog.isVisible(),false);
  await slash(desktop.page,'/backend fixture-private-value');
  await desktop.page.getByText(/Usage: \/backend/).waitFor();
  assert.equal(await desktop.page.locator('#status').textContent().then(s=>s.includes('fixture-private-value')),false);
  await slash(desktop.page,'/model provider/model');
  await desktop.page.getByText(/Changing or listing a live session/).waitFor();
  await slash(desktop.page,'/clear');
  await desktop.page.getByText(/does not delete or reset chat history/).waitFor();
  await desktop.page.getByLabel('Message',{exact:true}).fill('/back');
  await desktop.page.getByRole('group',{name:'Workspace commands'}).getByRole('button',{name:/\/backend/}).click();
  await dialog.waitFor();
  await dialog.getByRole('button',{name:'Close',exact:true}).click();
  assert.deepEqual(writes,[], 'Local slash commands never POST a turn or change a chat');
  assert.deepEqual((await (await desktop.context.request.get(chat)).json()).turns,[]);
  assert.equal((await (await desktop.context.request.get(chat)).json()).id,null);
  assert.equal(await exists(oldAudit),false);
  assert.equal(await exists(newAudit),false);
  desktop.page.off('request',recordWrite);
  const old=await waitReply(desktop,'Original backend browser prompt');
  assert.equal(await exists(oldAudit),true);
  assert.equal(await exists(newAudit),false);
  const composer=desktop.page.getByLabel('Message',{exact:true});
  const palette=desktop.page.getByRole('group',{name:'Workspace commands'});
  await slash(desktop.page,'/commands all');
  const nativeCommand=palette.getByRole('button',{name:/\/skill:fixture-one/});
  await nativeCommand.waitFor({timeout:4000});
  assert.equal(await nativeCommand.count(),1,'One entry per advertised command');
  assert.equal(await palette.getByRole('button',{name:/Conflicts|foreign-command|foo\/bar/}).count(),0);
  await composer.press('Escape');
  assert.equal((await (await desktop.context.request.get(chat)).json()).turns.length,1);
  await composer.fill('/skill:f');
  await composer.press('ArrowDown');
  assert.equal(await nativeCommand.evaluate(el=>el===document.activeElement),true);
  await desktop.page.keyboard.press('Enter');
  assert.equal(await composer.inputValue(),'/skill:fixture-one ');
  assert.equal((await (await desktop.context.request.get(chat)).json()).turns.length,1,'Selecting a backend command must not send it');
  const native=await waitReply(desktop,`${await composer.inputValue()}Mixed Case`);
  assert.equal(native.id,old.id);
  assert.equal(native.turns.at(-1).reply.split(' via ').at(-1),old.turns.at(-1).reply.split(' via ').at(-1),'Command should reach the same native session');
  await desktop.page.getByLabel('Message',{exact:true}).fill('Keep this draft');
  await openChoice(desktop.page);
  assert.equal(await desktop.page.getByLabel('Message',{exact:true}).inputValue(),'Keep this draft');
  assert.equal(await desktop.page.locator('#backend-chat-preview').isVisible(),false);
  await desktop.page.getByLabel('Message',{exact:true}).fill('');
  await slash(desktop.page,'/backend codex');
  await dialog.waitFor();
  assert.equal(await dialog.getByLabel('Host-approved backend').inputValue(),'codex');
  assert.match(await dialog.locator('#backend-chat-explanation').textContent(),/read-only history/);
  const mobile=await signIn(accessKey,{width:390,height:844});
  await waitReply(mobile,'Another device extends the original chat');
  await desktop.page.waitForFunction(()=>document.getElementById('backend-chat-start').disabled);
  assert.match(await dialog.locator('#backend-chat-explanation').textContent(),/chat changed/);
  await dialog.getByRole('button',{name:'Close',exact:true}).click();
  await slash(desktop.page,'/backend codex');
  await dialog.waitFor();
  assert.equal(await dialog.getByLabel('Host-approved backend').inputValue(),'codex');
  const receipt=desktop.page.waitForResponse(response=>response.request().method()==='POST' && new URL(response.url()).pathname===`${chat}/new`);
  await dialog.getByRole('button',{name:'Start new chat',exact:true}).click();
  assert.equal((await receipt).status(),200);
  await desktop.page.waitForFunction(id=>location.hash && location.hash!==`#chat-${id}`,old.id);
  const selected=await (await desktop.context.request.get(chat)).json();
  assert.equal(selected.selectedBackend,'codex');
  assert.deepEqual(selected.turns,[]);
  assert.equal(await exists(newAudit),false,'Selecting a backend must not launch it');
  await composer.fill('/skill:f');
  assert.equal(await nativeCommand.isVisible(),false,'Do not reuse the archived backend’s commands');
  const completed=await waitReply(desktop,'Selected backend browser prompt');
  assert.equal(await exists(newAudit),true);
  assert.equal(completed.selectedBackend,'codex');
  await slash(desktop.page,'/commands all');
  await palette.getByRole('button',{name:/\/fixture-two/}).waitFor();
  assert.equal(await nativeCommand.isVisible(),false);
  // Reopening the current direct chat explicitly after another tab archived it.
  await mobile.page.goto('/');
  await mobile.page.getByLabel('Message',{exact:true}).waitFor();
  await mobile.page.setViewportSize({width:320,height:690});
  const mobileComposer=mobile.page.getByLabel('Message',{exact:true});
  const mobilePalette=mobile.page.getByRole('group',{name:'Workspace commands'});
  await mobileComposer.fill('/fixture-');
  const mobileCommand=mobilePalette.getByRole('button',{name:/\/fixture-two/});
  await mobileCommand.waitFor();
  assert.ok(await mobilePalette.evaluate(el=>el.getBoundingClientRect().width<=innerWidth));
  await mobileCommand.click();
  assert.equal(await mobileComposer.inputValue(),'/fixture-two ');
  assert.equal(await mobilePalette.isVisible(),false);
  assert.equal((await (await mobile.context.request.get(chat)).json()).turns.length,1,'Tapping a command must not send it');
  await slash(mobile.page,'/backend list');
  const mobileDialog=mobile.page.locator('#backend-chat-preview');
  await mobileDialog.waitFor();
  assert.ok(await mobileDialog.evaluate(el=>el.getBoundingClientRect().width<=innerWidth && el.getBoundingClientRect().height<=innerHeight));
  await mobileDialog.getByRole('button',{name:'Close',exact:true}).click();
  assert.equal((await (await mobile.context.request.get(chat)).json()).id,completed.id);
  await mobile.page.goto(`/#chat-${old.id}`);
  await mobile.page.locator('#transcript').getByText('Original backend browser prompt',{exact:true}).waitFor();
  assert.equal(await mobile.page.locator('#prompt').isVisible(),false);
  assert.equal(await mobile.page.getByRole('button',{name:'Start a new backend chat',exact:true}).isVisible(),false);
  assert.deepEqual([...desktop.errors,...mobile.errors],[]);
  console.log('Live Workspace backend chat: default backend command discovery, same-session dispatch, 320px menu, owner dialog, distinct backend and archived bookmark passed.');
} finally {
  if (browser) await browser.close();
  await stop();
  await rm(root,{recursive:true,force:true});
}
