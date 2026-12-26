import assert from 'node:assert/strict';
import {execFileSync, spawn, spawnSync} from 'node:child_process';
import {once} from 'node:events';
import {chmod, copyFile, mkdir, mkdtemp, readFile, realpath, rm, writeFile} from 'node:fs/promises';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {delimiter, join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

// Actual private Workspace + headless CLI. Only small numeric metadata is
// sent; no image, prompt, external provider, connector, or real credential.
const modulePath = process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
const {chromium} = await import(modulePath ? pathToFileURL(resolve(modulePath)).href : 'playwright');
const binary = await realpath(process.argv[2] ?? 'target/debug/soulsteads-messaging');
const root = await realpath(await mkdtemp(join(tmpdir(), 'attachment-limits-')));
const fake = join(root, 'codex');
const workspace = join(root, 'workspace');
const manifest = join(workspace, 'workspace.json');
let browser, service;
const env = {HOME: root, PATH: [root, '/usr/bin', '/bin'].join(delimiter)};
const run = (args, input) => spawnSync(binary, args, {cwd: root, env, input, encoding:'utf8', timeout:15000});
const cli = (args, input) => run(['--config',manifest,'workspace','configure',...args],input);
const fields = (data,id) => data.agents[0].connectors.find(card=>card.id===id).fields;
const limit = (data,id,key) => fields(data,id).find(field=>field.key===key);
const saved = async () => JSON.parse(await readFile(manifest,'utf8'));
const bytes = ()=>readFile(manifest);
const agent = doc=>doc.agents[0].config;
const pause = ms=>new Promise(ok=>setTimeout(ok,ms));
const reservation=createServer().listen(0,'127.0.0.1');
await once(reservation,'listening');
const port = reservation.address().port;
await new Promise(ok=>reservation.close(ok));
const origin = 'http://127.0.0.1:'+port;
let access;

async function start(){
  service=spawn(binary,['--serve','--config',manifest],{cwd:workspace,env,stdio:['ignore','ignore','ignore']});
  for(let i=0;i<200;i++){
    assert.equal(service.exitCode,null,'Workspace exited before readiness');
    if(await fetch(origin+'/login').then(r=>r.ok).catch(()=>false)) return;
    await pause(50);
  }
  assert.fail('Workspace fixture did not become ready');
}
async function stop(){
  if(!service || service.exitCode!==null||service.signalCode!==null)return;
  const exited=once(service,'exit');
  service.kill('SIGTERM');
  const fallback=setTimeout(()=>service.kill('SIGKILL'),4000);
  try{await exited;}finally{clearTimeout(fallback);}
}
async function login(viewport={width:411,height:814}){
  const context=await browser.newContext({baseURL:origin,viewport});
  await context.route('**/*', route=>new URL(route.request().url()).origin===origin?route.continue():route.abort());
  const page=await context.newPage();
  await page.goto('/login');
  await page.getByLabel('Workspace access key').fill(access);
  const reply=page.waitForResponse(res=>res.request().method()==='POST'&&new URL(res.url()).pathname==='/login');
  await page.getByRole('button',{name:'Sign in',exact:true}).click();
  assert.equal((await reply).status(),303);
  return {context,page};
}
const request=(page,path,method='GET',body)=>page.evaluate(async ({path,method,body})=>{
  const res=await fetch(path,{method, ...(body?{headers:{'Content-Type':'application/json'},body:JSON.stringify(body)}:{})});
  return {status:res.status,text:await res.text()};
},{path,method,body});
const api=async page=>{
  const response=await request(page,'/api/configuration');
  assert.equal(response.status,200);
  return JSON.parse(response.text);
};
async function patch(page,connector,values){
  const revision=(await api(page)).revision;
  return request(page,'/api/configuration','PATCH',{kind:'connector',revision,agent:'local',connector,values});
}
try{
  await chmod(root,0o700);
  await copyFile(resolve('tests/fixtures/workspace-quickstart-codex.py'),fake);
  await chmod(fake,0o700);
  const prepared=run(['workspace','setup','--prepare','--directory',workspace,'--backend','codex','--port',String(port)]);
  assert.equal(prepared.status,0,'Fresh private setup failed');
  access=(await readFile(join(workspace,'login-key'),'utf8')).trim();
  const doc=await saved();
  // Simulate an old manifest previously accepted by the typed editor.
  agent(doc).web={...(agent(doc).web||{}),attachments:{enabled:true,maxFilesPerMessage:5,maxFileBytes:6291456}};
  agent(doc).telegram={...(agent(doc).telegram||{}),enabled:false,attachments:{enabled:true,maxFilesPerMessage:17,maxFileBytes:22020096}};
  await writeFile(manifest,JSON.stringify(doc,null,2)+'\n',{mode:0o600});
  const old=await bytes();
  const status=cli(['status','--json']);
  assert.equal(status.status,0,'Saved CLI status failed');
  const cliLimits=id=>JSON.parse(status.stdout).agent.connectors.find(c=>c.id===id).attachmentLimits;
  const count=cliLimits('web').find(f=>f.key==='attachments.maxFilesPerMessage');
  assert.equal(count.value,5); assert.equal(count.max,4); assert.equal(count.savedOutsideRange,true);
  assert.equal(cliLimits('telegram').find(f=>f.key==='attachments.maxFileBytes').max,20971520);
  for(const [id,values,expected] of [
    ['web',{'attachments.maxFilesPerMessage':5},/Workspace images per message.*1 to 4/],
    ['telegram',{'attachments.maxFileBytes':22020096},/Telegram attachment size.*20971520 bytes/],
  ]){
    const rejected=cli(['connector',id,'--details-stdin'],JSON.stringify(values));
    assert.notEqual(rejected.status,0); assert.match(rejected.stderr,expected);
    assert.deepEqual(await bytes(),old);
  }
  await start();
  browser=await chromium.launch({executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,chromiumSandbox:true});
  let {context,page}=await login();
  const info=await api(page);
  assert.equal(limit(info,'web','attachments.maxFileBytes').value,6291456);
  assert.equal(limit(info,'web','attachments.maxFileBytes').max,5242880);
  assert.equal(limit(info,'telegram','attachments.maxFilesPerMessage').max,16);
  const initialOptions=await request(page,'/api/workspace');
  assert.equal(initialOptions.status,200);
  let options=JSON.parse(initialOptions.text).agentOptions.local.images;
  assert.equal(options.maxFiles,4);
  assert(options.maxBytes<5242880,'Fixture ACP transport should advertise its lower byte budget');
  const panel=page.locator('#workspace-configuration');
  await page.getByRole('button',{name:'Configuration',exact:true}).click();
  await panel.getByRole('button',{name:'Configure Web chat',exact:true}).click();
  const fileCount=panel.getByLabel('Maximum files per message',{exact:true});
  const fileBytes=panel.getByLabel('Maximum file bytes',{exact:true});
  const enabled=panel.getByLabel('Allow attachments',{exact:true});
  const save=panel.getByRole('button',{name:'Save Web chat changes for local',exact:true});
  assert.equal(await fileCount.inputValue(),'5');
  assert.equal(await fileBytes.inputValue(),'6291456');
  const guidance=await fileCount.getAttribute('aria-describedby');
  assert(guidance);
  assert.match(await page.locator('#'+guidance).textContent(),/1 to 4 images.*Existing saved values outside/);
  const bytesGuidance=await fileBytes.getAttribute('aria-describedby');
  assert.match(await page.locator('#'+bytesGuidance).textContent(),/5 MiB.*selected backend can impose lower/);
  const saveUi=async()=>{
    const response=page.waitForResponse(r=>r.request().method()==='PATCH'&&new URL(r.url()).pathname==='/api/configuration');
    await save.click();
    assert.equal((await response).status(),200);
    await panel.getByText('Saved. Restart the service to apply.',{exact:true}).waitFor();
  };
  // Unrelated valid change can be saved without modifying legacy numeric fields.
  await enabled.uncheck();
  await saveUi();
  assert.equal(agent(await saved()).web.attachments.maxFilesPerMessage,5);
  assert.equal(agent(await saved()).web.attachments.maxFileBytes,6291456);
  const preserved=await bytes();
  // Native HTML number bounds now prevent an edited above-cap value.
  await fileCount.fill('6');
  assert(await fileCount.evaluate(input=>input.validity.rangeOverflow));
  const rejected=await patch(page,'web',{'attachments.maxFilesPerMessage':6});
  assert.equal(rejected.status,422);
  assert.match(rejected.text,/Workspace images per message.*1 to 4/);
  assert.deepEqual(await bytes(),preserved);
  const telegramRejected=await patch(page,'telegram',{'attachments.maxFilesPerMessage':17});
  assert.equal(telegramRejected.status,422);
  assert.match(telegramRejected.text,/Telegram attachments per message.*1 to 16/);
  assert.deepEqual(await bytes(),preserved);
  await fileCount.fill('4'); await fileBytes.fill('5242880'); await enabled.check();
  await saveUi();
  assert.equal(agent(await saved()).web.attachments.maxFilesPerMessage,4);
  assert.equal(agent(await saved()).telegram.attachments.maxFilesPerMessage,17);
  // Once corrected, returning to the old unsupported value must not
  // regain the temporary legacy exemption in this same open form.
  await fileCount.fill('5');
  assert(await fileCount.evaluate(input=>input.validity.rangeOverflow));
  // A small screen and desktop keep connection/access controls visible.
  // Both disclosure sections stay in one transactional form. Only saved
  // values change, and the disabled Telegram connector never connects.
  await panel.getByRole('button',{name:/All connectors/}).click();
  await panel.getByRole('button',{name:'Configure Telegram',exact:true}).click();
  const advanced=panel.locator('details[data-settings-group=advanced]');
  const attachments=panel.locator('details[data-settings-group=attachments]');
  const allowed=panel.getByLabel('Allowed users',{exact:true});
  const native=panel.getByLabel('Native slash commands',{exact:true});
  const telegramCount=panel.getByLabel('Maximum files per message',{exact:true});
  assert(await allowed.isVisible()); assert(!await native.isVisible()); assert(!await telegramCount.isVisible());
  const snapshots=process.env.SOULSTEADS_CONFIGURATION_SCREENSHOT_DIR;
  if(snapshots){
    await mkdir(snapshots,{recursive:true});
    await page.locator('#workspace-configuration form').filter({has:page.locator('[data-settings-group=basic]')}).screenshot({path:join(snapshots,'connector-basic-mobile.png'),animations:'disabled'});
  }
  await advanced.locator('summary').focus();
  await page.keyboard.press('Space');
  assert(await native.isVisible(),'Keyboard opens advanced details');
  if(snapshots) await page.locator('#workspace-configuration form').filter({has:page.locator('[data-settings-group=basic]')}).screenshot({path:join(snapshots,'connector-advanced-mobile.png'),animations:'disabled'});
  await native.uncheck();
  await advanced.locator('summary').click();
  assert(!await native.isVisible());
  assert.equal(await advanced.locator('.configuration-group-pending').textContent(),'1 unsaved edit');
  await allowed.fill('12345');
  await attachments.locator('summary').click();
  await telegramCount.fill('18');
  await attachments.locator('summary').click();
  const beforeInvalid=await bytes();
  const saveTelegram=panel.getByRole('button',{name:'Save Telegram changes for local',exact:true});
  await saveTelegram.click();
  assert(await telegramCount.isVisible(),'Invalid hidden field expands on Save');
  assert(await telegramCount.evaluate(el=>el===document.activeElement),'Invalid control receives native focus');
  assert.deepEqual(await bytes(),beforeInvalid);
  await telegramCount.fill('16');
  await attachments.locator('summary').click();
  // Navigating away and returning preserves hidden edits and disclosures.
  await panel.getByRole('button',{name:/All connectors/}).click();
  await panel.getByRole('button',{name:'Configure Telegram',exact:true}).click();
  assert(!await native.isVisible()); assert(!await telegramCount.isVisible());
  assert.equal(await advanced.locator('.configuration-group-pending').textContent(),'1 unsaved edit');
  assert.equal(await attachments.locator('.configuration-group-pending').textContent(),'1 unsaved edit');
  assert.equal(await allowed.inputValue(),'12345');
  const transaction=page.waitForResponse(r=>r.request().method()==='PATCH'&&new URL(r.url()).pathname==='/api/configuration');
  await saveTelegram.click();
  assert.equal((await transaction).status(),200);
  const telegram=agent(await saved()).telegram;
  assert.equal(telegram.nativeCommands,false);
  assert.equal(telegram.attachments.maxFilesPerMessage,16);
  assert.deepEqual(telegram.allowedUsers,['12345']);
  assert.equal(telegram.enabled,false);
  assert.equal(await advanced.locator('.configuration-group-pending').isVisible(),false);
  assert.equal(await attachments.locator('.configuration-group-pending').isVisible(),false);
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
  await context.close();
  ({context,page}=await login({width:1280,height:820}));
  await page.getByRole('button',{name:'Configuration',exact:true}).click();
  await page.getByRole('button',{name:'Configure Telegram',exact:true}).click();
  assert(await page.getByLabel('Allowed users',{exact:true}).isVisible());
  assert(!await page.getByLabel('Native slash commands',{exact:true}).isVisible());
  assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
  if(snapshots){
    await page.locator('#workspace-configuration form').filter({has:page.getByLabel('Allowed users',{exact:true})}).screenshot({path:join(snapshots,'connector-basic-desktop.png'),animations:'disabled'});
    await page.locator('details[data-settings-group=advanced]').locator('summary').click();
    await page.locator('#workspace-configuration form').filter({has:page.getByLabel('Allowed users',{exact:true})}).screenshot({path:join(snapshots,'connector-advanced-desktop.png'),animations:'disabled'});
  }
  console.log('Actual connector disclosure: keyboard, hidden draft counters, automatic invalid-field focus, one saved transaction, mobile and desktop layout passed.');
  await context.close(); await stop(); await start();
  ({context,page}=await login());
  const restarted=await api(page);
  assert.equal(limit(restarted,'web','attachments.maxFilesPerMessage').value,4);
  assert.equal(limit(restarted,'web','attachments.maxFilesPerMessage').savedOutsideRange,undefined);
  const active=await request(page,'/api/workspace');
  assert.equal(active.status,200);
  options=JSON.parse(active.text).agentOptions.local.images;
  assert.equal(options.maxFiles,4);
  assert(options.maxBytes<5242880 && options.maxTotalBytes>=options.maxBytes);
  await context.close();
  console.log('Actual Chromium + headless CLI attachment limits: legacy values retained, field-specific refusals, separate valid edits, corrected/restarted values and lower ACP byte budget passed.');
} finally {
  await browser?.close(); await stop(); await rm(root,{recursive:true,force:true});
}
