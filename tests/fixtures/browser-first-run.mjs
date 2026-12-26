// First-run UI qualification on the real Messaging process. Only a disposable
// native Codex fixture is launched; no external connector or provider is used.
import assert from 'node:assert/strict';
import {execFileSync, spawn} from 'node:child_process';
import {once} from 'node:events';
import {chmod, copyFile, mkdtemp, mkdir, readFile, realpath, rm} from 'node:fs/promises';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {fileURLToPath,pathToFileURL} from 'node:url';
import {randomBytes} from 'node:crypto';
const fixtures = fileURLToPath(new URL('.',import.meta.url));
const modulePath = process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
const {chromium} = await import(modulePath ? pathToFileURL(resolve(modulePath)).href : 'playwright');
const binary = await realpath(process.argv[2] ?? 'target/debug/soulsteads-messaging');
const root = await realpath(await mkdtemp(join(tmpdir(),'messaging-first-run-')));
const setup = join(root,'prepared');
const workspace = join(setup,'workspace');
const manifest = join(setup,'workspace.json');
const password = 'Disposable first run '+randomBytes(16).toString('hex');
const screenshotDir = process.env.SOULSTEADS_CONFIGURATION_SCREENSHOT_DIR;
const reservation = createServer();
reservation.listen(0,'127.0.0.1');
await once(reservation,'listening');
const port = reservation.address().port;
const origin = 'http://127.0.0.1:'+port;
await new Promise(ok=>reservation.close(ok));
let browser, child;
const delay = ms=>new Promise(ok=>setTimeout(ok,ms));
const env = {PATH:join(root,'bin')+':/usr/bin:/bin',HOME:root};
async function halt(){
  if (!child || child.exitCode!==null || child.signalCode!==null) return;
  const done=once(child,'exit');
  child.kill('SIGTERM');
  const timer=setTimeout(()=>child.kill('SIGKILL'),4000);
  try {await done} finally {clearTimeout(timer)}
}
async function start(){
  child=spawn(binary,['--serve','--config',manifest],{cwd:setup,env,stdio:['ignore','ignore','pipe']});
  child.stderr.resume();
  for (let i=0;i<100;i++){
    assert.equal(child.exitCode,null,'Gateway stopped before ready');
    try {if((await fetch(origin+'/login',{redirect:'manual'})).ok)return}catch{}
    await delay(60);
  }
  assert.fail('Gateway did not become ready');
}
async function shot(page,name){
  if(screenshotDir){
    await mkdir(screenshotDir,{recursive:true});
    await page.screenshot({path:join(screenshotDir,'first-run-'+name+'.png'),animations:'disabled'});
  }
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
async function login(view){
  await view.page.getByLabel('Username',{exact:true}).fill('fixture-owner');
  await view.page.getByLabel('Password',{exact:true}).fill(password);
  const response=view.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/owner/login');
  await view.page.getByRole('button',{name:'Sign in',exact:true}).click();
  assert.equal((await response).status(),303);
  await view.page.getByRole('button',{name:'Sign out',exact:true}).waitFor();
  assert.equal((await view.context.request.get('/api/workspace')).status(),200);
}
async function openChat(page){
  const agent=page.locator('#agents').getByRole('button',{name:'local',exact:true});
  await page.getByRole('button',{name:'Agents',exact:true}).waitFor();
  const composer=page.getByRole('textbox',{name:'Message',exact:true});
  if(!(await composer.isVisible())){
    if(!(await agent.isVisible())) await page.getByRole('button',{name:'Agents',exact:true}).click();
    await agent.click();
  }
  await composer.waitFor();
}
try{
  await mkdir(join(root,'bin'),{mode:0o700});
  const codex=join(root,'bin','codex');
  await copyFile(join(fixtures,'workspace-quickstart-codex.py'),codex);
  await chmod(codex,0o700);
  const opts=['--directory',setup,'--backend','codex','--port',String(port)];
  execFileSync(binary,['workspace','setup','--prepare',...opts],{cwd:root,env,stdio:['ignore','pipe','pipe']});
  const code=execFileSync('python3',[join(fixtures,'workspace-owner-enrollment-pty.py'),binary,workspace],{
    encoding:'utf8',stdio:['ignore','pipe','ignore']
  }).trim();
  assert.match(code,/^swe_[A-Za-z0-9_-]{43}$/);
  await start();
  browser=await chromium.launch({executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,chromiumSandbox:true});
  const mobile=await visit({width:411,height:814});
  assert.equal((await mobile.context.request.get('/api/configuration')).status(),401);
  await mobile.page.getByRole('heading',{name:'Create the first owner account',exact:true}).waitFor();
  await shot(mobile.page,'enroll-mobile');
  await mobile.page.getByLabel('One-time enrollment code',{exact:true}).fill(code);
  await mobile.page.getByLabel('Username',{exact:true}).fill('fixture-owner');
  await mobile.page.getByLabel('Password',{exact:true}).fill(password);
  const enrolled=mobile.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/owner/enroll');
  await mobile.page.getByRole('button',{name:'Create account',exact:true}).click();
  assert.equal((await enrolled).status(),303);
  await delay(550);
  await login(mobile);
  await openChat(mobile.page);
  await mobile.page.locator('#welcome').waitFor();
  await shot(mobile.page,'initial-mobile');
  console.log('Baseline fresh owner: direct blank chat welcomes generic tasks; setup entry count in chat: '+await mobile.page.locator('#welcome').getByRole('button',{name:/setup|configur/i}).count());
  await mobile.page.getByRole('button',{name:'Configuration',exact:true}).click();
  const panel=mobile.page.locator('#workspace-configuration');
  await panel.getByRole('heading',{name:'Connectors',exact:true}).waitFor();
  assert.equal(await panel.getByLabel('Default backend').inputValue(),'codex');
  console.log('Baseline settings headings: '+(await panel.locator('h3').allTextContents()).join(' | '));
  await shot(mobile.page,'configuration-mobile');
  assert.equal(await mobile.page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
  await panel.getByRole('button',{name:'Configure Telegram',exact:true}).click();
  await panel.getByRole('heading',{name:'Telegram',exact:true}).waitFor();
  assert.match(await panel.getByRole('list',{name:'Required connection settings'}).innerText(),/Missing/);
  assert.equal(await panel.getByLabel('Replacement Telegram bot token').count(),0);
  await shot(mobile.page,'connector-mobile');
  await panel.getByRole('button',{name:/All connectors/}).click();
  await panel.getByRole('button',{name:'Back to chats'}).click();
  await openChat(mobile.page);
  await mobile.page.getByRole('textbox',{name:'Message',exact:true}).fill('Quickstart test');
  await mobile.page.getByRole('button',{name:'Send message'}).click();
  await mobile.page.locator('#transcript').getByText('Quickstart test reply',{exact:true}).waitFor({timeout:20000});
  await shot(mobile.page,'first-reply-mobile');
  const chat=await (await mobile.context.request.get('/api/agents/local/chat')).json();
  assert.equal(chat.turns[0].text,'Quickstart test');
  assert.equal(chat.turns[0].state,'completed');
  assert.equal(chat.turns[0].reply,'Quickstart test reply');
  const original=await readFile(manifest);
  assert.equal(original.includes(Buffer.from(code))||original.includes(Buffer.from(password)),false);
  assert.deepEqual(mobile.errors,[]);
  await mobile.context.close();
  await halt();
  await start();
  const desktop=await visit({width:1280,height:800});
  await login(desktop);
  await openChat(desktop.page);
  await desktop.page.locator('#transcript').getByText('Quickstart test reply',{exact:true}).waitFor({timeout:12000});
  await desktop.page.getByRole('button',{name:'Configuration',exact:true}).click();
  await desktop.page.getByRole('heading',{name:'Connectors',exact:true}).waitFor();
  await shot(desktop.page,'configuration-desktop');
  assert.deepEqual(await readFile(manifest),original,'Read-only setup inspection must not edit host settings');
  assert.deepEqual(desktop.errors,[]);
  await desktop.context.close();
  console.log('ACTUAL fresh prepare → owner enrollment → inspect configuration → native Codex loopback fixture reply → restart/readback passed. No external provider or chat-app delivery tested.');
} finally{
  if(browser)await browser.close();
  await halt();
  await rm(root,{recursive:true,force:true});
}
