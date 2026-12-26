// Real empty-install browser flow and reviewed host completion; synthetic credentials only.
import assert from 'node:assert/strict';
import {execFileSync, spawn, spawnSync} from 'node:child_process';
import {once} from 'node:events';
import {chmod, mkdtemp, mkdir, readFile, realpath, rm, writeFile} from 'node:fs/promises';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {fileURLToPath,pathToFileURL} from 'node:url';
import {randomBytes} from 'node:crypto';
const fixtures=fileURLToPath(new URL('.',import.meta.url));
const modulePath=process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
const {chromium}=await import(modulePath ? pathToFileURL(resolve(modulePath)).href : 'playwright');
const binary=await realpath(process.argv[2] ?? 'target/debug/soulsteads-messaging');
const root=await realpath(await mkdtemp(join(tmpdir(),'messaging-web-bootstrap-')));
const setup=join(root,'prepared'), manifest=join(setup,'workspace.json'), workspace=join(setup,'workspace');
const project=join(root,'project'), binDir=join(root,'bin');
const env={PATH:binDir+':/usr/bin:/bin',HOME:root};
const password='Disposable owner '+randomBytes(16).toString('hex');
const screenshotDir=process.env.SOULSTEADS_CONFIGURATION_SCREENSHOT_DIR;
const socket=createServer();
socket.listen(0,'127.0.0.1');
await once(socket,'listening');
const port=socket.address().port,origin='http://127.0.0.1:'+port;
await new Promise(ok=>socket.close(ok));
const options=['workspace','setup','--prepare','--directory',setup,'--port',String(port)];
const delay=ms=>new Promise(ok=>setTimeout(ok,ms));
let browser,child;
async function halt(){
  if(!child || child.exitCode!==null || child.signalCode!==null)return;
  const done=once(child,'exit');
  child.kill('SIGTERM');
  const timer=setTimeout(()=>child.kill('SIGKILL'),4000);
  try{await done}finally{clearTimeout(timer)}
}
async function start(){
  child=spawn(binary,['--serve','--config',manifest],{cwd:setup,env,stdio:['ignore','ignore','pipe']});
  child.stderr.resume();
  for(let i=0;i<100;i++){
    assert.equal(child.exitCode,null,'Workspace stopped before ready');
    try{if((await fetch(origin+'/login',{redirect:'manual'})).ok)return}catch{}
    await delay(60);
  }
  assert.fail('Workspace never became ready');
}
async function visit(viewport){
  const context=await browser.newContext({baseURL:origin,viewport});
  await context.route('**/*',route=>new URL(route.request().url()).origin===origin?route.continue():route.abort());
  const page=await context.newPage();
  page.setDefaultTimeout(10000);
  const errors=[];
  page.on('pageerror',error=>errors.push(error.message));
  await page.goto('/');
  return {context,page,errors};
}
async function shot(page,name){
  if(screenshotDir){
    await mkdir(screenshotDir,{recursive:true});
    await page.screenshot({path:join(screenshotDir,'setup-only-'+name+'.png'),animations:'disabled'});
  }
}
async function login(view){
  await view.page.getByLabel('Username',{exact:true}).fill('fixture-owner');
  await view.page.getByLabel('Password',{exact:true}).fill(password);
  const response=view.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/owner/login');
  await view.page.getByRole('button',{name:'Sign in',exact:true}).click();
  assert.equal((await response).status(),303);
  await view.page.getByRole('button',{name:'Sign out',exact:true}).waitFor();
}
try{
  await mkdir(binDir,{mode:0o700});
  await mkdir(project,{mode:0o700});
  execFileSync(binary,[...options,'--setup-only'],{env,cwd:root,stdio:['ignore','pipe','pipe']});
  const previous=await readFile(manifest);
  assert.deepEqual(JSON.parse(previous).agents,[]);
  const code=execFileSync('python3',[join(fixtures,'workspace-owner-enrollment-pty.py'),binary,workspace],{
    encoding:'utf8',stdio:['ignore','pipe','ignore']
  }).trim();
  await start();
  browser=await chromium.launch({executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,chromiumSandbox:true});
  const mobile=await visit({width:411,height:814});
  await mobile.page.getByRole('heading',{name:'Create the first owner account',exact:true}).waitFor();
  await shot(mobile.page,'owner-mobile');
  await mobile.page.getByLabel('One-time enrollment code',{exact:true}).fill(code);
  await mobile.page.getByLabel('Username',{exact:true}).fill('fixture-owner');
  await mobile.page.getByLabel('Password',{exact:true}).fill(password);
  const enrolled=mobile.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/owner/enroll');
  await mobile.page.getByRole('button',{name:'Create account',exact:true}).click();
  assert.equal((await enrolled).status(),303);
  await delay(550);
  await login(mobile);
  await mobile.page.getByRole('heading',{name:'Welcome to Agent Messaging',exact:true}).waitFor();
  assert.equal(await mobile.page.getByRole('textbox',{name:'Message',exact:true}).isVisible(),false);
  await shot(mobile.page,'welcome-mobile');
  await mobile.page.getByRole('button',{name:'Continue setup',exact:true}).click();
  await mobile.page.getByRole('heading',{name:'Connect your first backend',exact:true}).waitFor();
  const initialSelector=mobile.page.getByRole('combobox',{name:'Backend for your first agent',exact:true});
  const initialSave=mobile.page.getByRole('button',{name:'Save backend and continue',exact:true});
  assert.equal(await initialSelector.locator('option[value="codex"]').isDisabled(),true,'An absent launcher must not be selectable');
  assert.equal(await initialSave.isDisabled(),true,'No backend may be staged without explicit selection');
  assert.equal(await mobile.page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
  await shot(mobile.page,'guide-mobile');
  assert.deepEqual(await readFile(manifest),previous);
  const owner=await readFile(join(workspace,'workspace-owner.json'));
  const codex=join(binDir,'codex');
  const marker='    elif method == "thread/start":\n';
  const fixture=await readFile(join(fixtures,'workspace-quickstart-codex.py'),'utf8');
  assert.ok(fixture.includes(marker));
  await writeFile(codex,fixture.replace(marker,marker+'        assert params["cwd"] == '+JSON.stringify(project)+'\n'),{mode:0o700});
  await chmod(codex,0o700);
  await mobile.page.getByRole('button',{name:'Refresh detected backends',exact:true}).click();
  await mobile.page.waitForFunction(()=>document.querySelector('#setup-only-backend option[value="codex"]')?.disabled===false);
  assert.equal(await initialSave.isDisabled(),true,'Detected launcher is not consent to save');
  assert.deepEqual(await readFile(manifest),previous,'Refreshing candidates must not edit the empty manifest');
  const completion=[...options,'--complete','--backend','codex','--agent-directory',project];
  assert.notEqual(spawnSync(binary,completion,{env,cwd:root}).status,0,'Running setup-only listener excludes completion');
  assert.deepEqual(await readFile(manifest),previous);
  await mobile.context.close();
  assert.deepEqual(mobile.errors,[]);
  await halt();
  execFileSync(binary,completion,{env,cwd:root,stdio:['ignore','pipe','pipe']});
  assert.deepEqual(await readFile(join(workspace,'workspace-owner.json')),owner);
  await start();
  const desktop=await visit({width:1280,height:800});
  await login(desktop);
  await desktop.page.locator('#welcome').waitFor();
  await desktop.page.locator('#welcome').getByRole('button',{name:'Set up this agent',exact:true}).click();
  const panel=desktop.page.locator('#workspace-configuration');
  const guide=panel.getByRole('region',{name:'Set up this agent'});
  await guide.getByRole('button',{name:'Review directory',exact:true}).click();
  const picker=panel.getByRole('combobox',{name:'Agent directory',exact:true});
  assert.equal(await picker.inputValue(),'files');
  await picker.selectOption('project');
  const saved=desktop.page.waitForResponse(r=>r.request().method()==='PATCH'&&new URL(r.url()).pathname==='/api/configuration');
  await picker.locator('xpath=ancestor::form').getByRole('button',{name:/Save/}).click();
  assert.equal((await saved).status(),200);
  await guide.getByText(/Saved choice: project/).waitFor();
  await shot(desktop.page,'directory-desktop');
  await desktop.context.close();
  assert.deepEqual(desktop.errors,[]);
  await halt();
  await start();
  const ready=await visit({width:411,height:814});
  await login(ready);
  const message=ready.page.getByRole('textbox',{name:'Message',exact:true});
  await message.waitFor();
  await message.fill('Quickstart test');
  await ready.page.getByRole('button',{name:'Send message'}).click();
  await ready.page.locator('#transcript').getByText('Quickstart test reply',{exact:true}).waitFor({timeout:20000});
  await shot(ready.page,'reply-mobile');
  const config=await ready.page.evaluate(async()=>{const response=await fetch('/api/configuration');if(!response.ok)throw Error('Configuration status '+response.status);return response.json()});
  assert.equal(config.setupOnly,false);
  assert.equal(config.pendingRestart,false);
  assert.equal(config.agents[0].directory.selected,'project');
  assert.deepEqual(ready.errors,[]);
  await ready.context.close();
  console.log('ACTUAL empty-install Chromium → owner enrollment → no dispatch → stopped host completion → approved directory → first native fixture reply passed.');
}finally{
  if(browser)await browser.close();
  await halt();
  await rm(root,{recursive:true,force:true});
}
