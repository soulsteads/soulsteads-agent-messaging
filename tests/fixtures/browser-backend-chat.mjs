import assert from 'node:assert/strict';
import {execFileSync, spawn} from 'node:child_process';
import {once} from 'node:events';
import {mkdir, mkdtemp, readFile, realpath, rm, stat, writeFile} from 'node:fs/promises';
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
async function readChat(view) {
  return view.page.evaluate(async path=>{
    const response=await fetch(path);
    if(!response.ok) throw Error('Authenticated chat read failed '+response.status);
    return response.json();
  },chat);
}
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
async function keyboardCommand(page,prefix,name) {
  const composer=page.getByLabel('Message',{exact:true});
  await composer.fill(prefix);
  await composer.press('ArrowDown');
  const option=page.getByRole('group',{name:'Workspace commands'}).getByRole('button',{name});
  assert(await option.evaluate(el=>el===document.activeElement));
  await page.keyboard.press('Enter');
}
async function assertOnscreen(locator) {
  assert(await locator.evaluate(el=>{
    const box=el.getBoundingClientRect();
    const view=window.visualViewport;
    return box.width>0 && box.height>0 && box.left>=(view?.offsetLeft??0)
      && box.right<=(view?.offsetLeft??0)+(view?.width??innerWidth)+1
      && box.top>=(view?.offsetTop??0)
      && box.bottom<=(view?.offsetTop??0)+(view?.height??innerHeight)+1;
  }),'Focused field must be within the visible browser viewport');
}
async function focusComposer(page) {
  await page.waitForFunction(()=>document.activeElement?.id==='message');
  await assertOnscreen(page.getByLabel('Message',{exact:true}));
}
async function waitReply(view, prompt) {
  await view.page.getByLabel('Message',{exact:true}).fill(prompt);
  const receipt = view.page.waitForResponse(response=>response.request().method()==='POST' && new URL(response.url()).pathname===`${chat}/turns`);
  await view.page.getByRole('button',{name:'Send message'}).click();
  assert.equal((await receipt).status(),202);
  for (let i=0;i<100;i++) {
    const snapshot = await readChat(view);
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
  async function start() {
    child=spawn(binary,['--serve','--config',manifest],{cwd:root,env:{},stdio:['ignore','ignore','pipe']});
    let failure=''; child.stderr.on('data',data=>{failure=(failure+data).slice(-4000);});
    const visitor=await browser.newContext({baseURL:origin});
    try {
      let ready=false;
      for (let i=0;i<100;i++) {
        assert.equal(child.exitCode,null,failure);
        try { if ((await visitor.request.get('/login',{timeout:250})).ok()) { ready=true;break; } } catch {}
        await new Promise(resolve=>setTimeout(resolve,50));
      }
      assert.ok(ready,`Fixture startup timed out: ${failure}`);
    } finally { await visitor.close(); }
  }
  await start();
  const desktop=await signIn(accessKey,{width:1280,height:800});
  assert.equal(await exists(oldAudit),false);
  assert.equal(await exists(newAudit),false);
  const writes=[];
  const recordWrite=request=>{if(request.method()==='POST') writes.push(new URL(request.url()).pathname);};
  desktop.page.on('request',recordWrite);
  const dialog=desktop.page.locator('#backend-chat-preview');
  await slash(desktop.page,'/backend status');
  await desktop.page.getByText(/Backend: opencode\./).waitFor();
  const beforeStatus = await readChat(desktop);
  await slash(desktop.page,'/bridge-config pi status');
  assert.equal(await desktop.page.locator('#status').textContent(),
    'pi: launcher unavailable. Launcher status does not verify an account or model.');
  await slash(desktop.page,'/bridge_config codex status');
  assert.equal(await desktop.page.locator('#status').textContent(),
    'codex: launcher configured. Launcher status does not verify an account or model.');
  await slash(desktop.page,'/bridge-config claude status');
  assert.equal(await desktop.page.locator('#status').textContent(),
    'claude: launcher status is not available among this chat’s host-approved backend choices.');
  assert.deepEqual(await readChat(desktop), beforeStatus);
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
  // A local command chosen from the composer restores typing focus after
  // returning/cancelling. Opening Configuration manually keeps its header
  // invoker as the return target; the two journeys must not be conflated.
  await keyboardCommand(desktop.page,'/mod',/\/model/);
  const configuration=desktop.page.locator('#workspace-configuration');
  const modelId=configuration.getByLabel('Model ID',{exact:true});
  await modelId.waitFor();
  assert(await modelId.evaluate(el=>el===document.activeElement));
  await assertOnscreen(modelId);
  await configuration.getByRole('button',{name:'Back to chats'}).click();
  await focusComposer(desktop.page);
  const configEntry=desktop.page.getByRole('button',{name:'Configuration',exact:true});
  await configEntry.click();
  await configuration.getByRole('heading',{name:'Connectors',exact:true}).waitFor();
  await configuration.getByRole('button',{name:'Back to chats'}).click();
  assert(await configEntry.evaluate(el=>el===document.activeElement),'Header navigation returns to header');
  await keyboardCommand(desktop.page,'/back',/\/backend/);
  await dialog.waitFor();
  await desktop.page.keyboard.press('Escape');
  await dialog.waitFor({state:'hidden'});
  await focusComposer(desktop.page);
  await slash(desktop.page,'/clear');
  await desktop.page.getByText(/does not delete or reset chat history/).waitFor();
  await desktop.page.getByLabel('Message',{exact:true}).fill('/back');
  await desktop.page.getByRole('group',{name:'Workspace commands'}).getByRole('button',{name:/\/backend/}).click();
  await dialog.waitFor();
  await dialog.getByRole('button',{name:'Close',exact:true}).click();
  assert.deepEqual(writes,[], 'Local slash commands never POST a turn or change a chat');
  assert.deepEqual((await readChat(desktop)).turns,[]);
  assert.equal((await readChat(desktop)).id,null);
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
  assert.equal((await readChat(desktop)).turns.length,1);
  await composer.fill('/skill:f');
  await composer.press('ArrowDown');
  assert.equal(await nativeCommand.evaluate(el=>el===document.activeElement),true);
  await desktop.page.keyboard.press('Enter');
  assert.equal(await composer.inputValue(),'/skill:fixture-one ');
  assert.equal((await readChat(desktop)).turns.length,1,'Selecting a backend command must not send it');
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
  const selected=await readChat(desktop);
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
  assert.equal((await readChat(mobile)).turns.length,1,'Tapping a command must not send it');
  await slash(mobile.page,'/backend list');
  const mobileDialog=mobile.page.locator('#backend-chat-preview');
  await mobileDialog.waitFor();
  assert.ok(await mobileDialog.evaluate(el=>el.getBoundingClientRect().width<=innerWidth && el.getBoundingClientRect().height<=innerHeight));
  await mobileDialog.getByRole('button',{name:'Close',exact:true}).click();
  assert.equal((await readChat(mobile)).id,completed.id);
  // Same actual chat across the owner's folded/unfolded CSS viewports.
  // Keyboard/pointer cancellation never issues a new chat or provider turn.
  const viewportWrites=[];
  mobile.page.on('request',req=>{
    if(['POST','PATCH'].includes(req.method()))viewportWrites.push(new URL(req.url()).pathname);
  });
  const screenshots=process.env.SOULSTEADS_COMMAND_FOCUS_SCREENSHOT_DIR;
  if(screenshots) await mkdir(screenshots,{recursive:true});
  for(const viewport of [{width:411,height:814},{width:749,height:654}]){
    await mobile.page.setViewportSize(viewport);
    await keyboardCommand(mobile.page,'/mod',/\/model/);
    const panel=mobile.page.locator('#workspace-configuration');
    const target=panel.getByLabel('Model ID',{exact:true});
    await target.waitFor();
    assert(await target.evaluate(el=>el===document.activeElement));
    await assertOnscreen(target);
    if(screenshots) await mobile.page.screenshot({path:join(screenshots,'model-editor-'+viewport.width+'.png'),animations:'disabled'});
    assert.equal(await panel.getByLabel('Backend profile',{exact:true}).inputValue(),'codex');
    await panel.getByRole('button',{name:'Back to chats'}).click();
    await focusComposer(mobile.page);
    if(screenshots) await mobile.page.screenshot({path:join(screenshots,'model-return-'+viewport.width+'.png'),animations:'disabled'});
    await keyboardCommand(mobile.page,'/back',/\/backend/);
    await mobileDialog.waitFor();
    assert(await mobileDialog.evaluate(el=>el.getBoundingClientRect().width<=innerWidth && el.getBoundingClientRect().height<=innerHeight));
    if(viewport.width===411) await mobile.page.keyboard.press('Escape');
    else await mobileDialog.getByRole('button',{name:'Close',exact:true}).click();
    await mobileDialog.waitFor({state:'hidden'});
    await focusComposer(mobile.page);
    assert.equal(await mobile.page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
  }
  assert.deepEqual(viewportWrites,[]);
  assert.equal((await readChat(mobile)).id,completed.id);
  assert.equal((await readChat(mobile)).turns.length,1);
  const draftText='Keep this daily draft while resizing';
  await mobileComposer.fill(draftText);
  await mobileComposer.evaluate(el=>el.setSelectionRange(5,12));
  for(const viewport of [{width:411,height:814},{width:749,height:654},{width:411,height:814}]){
    await mobile.page.setViewportSize(viewport);
    await mobile.page.evaluate(()=>new Promise(resolve=>requestAnimationFrame(()=>requestAnimationFrame(resolve))));
    assert.equal(await mobileComposer.inputValue(),draftText);
    assert.deepEqual(await mobileComposer.evaluate(el=>[el===document.activeElement,el.selectionStart,el.selectionEnd]),[true,5,12]);
    await assertOnscreen(mobileComposer);
    assert(await mobile.page.locator('#transcript').getByText('Selected backend browser prompt',{exact:true}).isVisible());
  }
  const retained=await waitReply(mobile,draftText);
  assert.equal(retained.id,completed.id);
  assert.equal(retained.turns.length,2);
  const earlierAudit=await readFile(oldAudit), latestAudit=await readFile(newAudit);
  await desktop.context.close();
  await mobile.context.close();
  await stop();
  await start();
  const resumed=await signIn(accessKey,{width:411,height:814});
  const readback=await readChat(resumed);
  assert.equal(readback.id,retained.id);
  assert.equal(readback.selectedBackend,'codex');
  assert.equal(readback.revision,retained.revision);
  assert.deepEqual(readback.turns,retained.turns);
  assert.deepEqual(await readFile(oldAudit),earlierAudit);
  assert.deepEqual(await readFile(newAudit),latestAudit,'Restart/readback does not replay inference');
  await resumed.page.goto(`/#chat-${old.id}`);
  await resumed.page.locator('#transcript').getByText('Original backend browser prompt',{exact:true}).waitFor();
  assert.equal(await resumed.page.locator('#prompt').isVisible(),false);
  assert.equal(await resumed.page.getByRole('button',{name:'Start a new backend chat',exact:true}).isVisible(),false);
  // Genuine access loss while the composer-origin dialog is open must not
  // restore keyboard focus into a locked/hidden chat.
  await resumed.page.goto('/');
  await resumed.page.getByLabel('Message',{exact:true}).waitFor();
  await keyboardCommand(resumed.page,'/back',/\/backend/);
  await resumed.page.locator('#backend-chat-preview').waitFor();
  await resumed.page.evaluate(async()=>{await fetch('/logout',{method:'POST'});});
  await resumed.page.waitForFunction(()=>document.querySelector('#workspace').hidden);
  assert.notEqual(await resumed.page.evaluate(()=>document.activeElement?.id),'message');
  assert.deepEqual([...desktop.errors,...mobile.errors,...resumed.errors],[]);
  console.log('Live Workspace backend chat: keyboard/model and backend return focus, 411/749 resize/draft/reply, exact restart readback, archived bookmark and access loss passed.');
} finally {
  if (browser) await browser.close();
  await stop();
  await rm(root,{recursive:true,force:true});
}
