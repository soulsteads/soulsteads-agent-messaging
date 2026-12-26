// First-run UI qualification on the real Messaging process. Only a disposable
// native adapter fixture is launched; no external connector or provider is used.
import assert from 'node:assert/strict';
import {execFileSync, spawn} from 'node:child_process';
import {once} from 'node:events';
import {chmod, copyFile, mkdtemp, mkdir, readFile, realpath, rm, stat, writeFile} from 'node:fs/promises';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {fileURLToPath,pathToFileURL} from 'node:url';
import {randomBytes} from 'node:crypto';
const fixtures = fileURLToPath(new URL('.',import.meta.url));
const modulePath = process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
const {chromium} = await import(modulePath ? pathToFileURL(resolve(modulePath)).href : 'playwright');
const binary = await realpath(process.argv[2] ?? 'target/debug/soulsteads-messaging');
const fixture = await realpath(process.argv[3] ?? 'target/debug/acp-fixture');
const root = await realpath(await mkdtemp(join(tmpdir(),'messaging-first-run-')));
const setup = join(root,'prepared');
const workspace = join(setup,'workspace');
const manifest = join(setup,'workspace.json');
const providerAudit = join(root,'provider-audit');
const rpcAudit = join(root,'provider-rpc-audit');
const localUrl = 'http://127.0.0.1:18002/v1';
const reviewedUrl = 'http://127.0.0.1:18003/v1';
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
  assert.equal(await view.page.evaluate(async()=> (await fetch('/api/workspace',{credentials:'same-origin'})).status),200);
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
  // Host enrollment is the existing trust boundary. Do not give the browser
  // arbitrary endpoint, executable, or environment write authority.
  const native = join(root,'soulsteads-harness');
  const harnessConfig = join(root,'harness.toml');
  const harnessHome = join(root,'harness-home');
  const harnessCwd = join(root,'harness-cwd');
  const project = join(root,'project');
  await copyFile(fixture,native);
  await chmod(native,0o700);
  await writeFile(harnessConfig,'# Disposable ACP fixture only.\n',{mode:0o600});
  await mkdir(harnessHome,{mode:0o700});
  await mkdir(harnessCwd,{mode:0o700});
  await mkdir(project,{mode:0o700});
  const enrolledManifest=JSON.parse(await readFile(manifest,'utf8'));
  enrolledManifest.agents[0].config.acp.backends={
    // Deterministically unavailable on any host, even one with Claude installed.
    claude:{command:join(root,'missing-claude'),args:[]},
    soulsteads:{
      command:native,args:['--config',harnessConfig,'--home',harnessHome,'acp'],
      agentHome:harnessCwd,
      env:{HARNESS_BASE_URL:localUrl,ACP_FIXTURE_PROVIDER_AUDIT:providerAudit,ACP_FIXTURE_RPC_AUDIT:rpcAudit,
        ACP_FIXTURE_CONFIG_OPTIONS:JSON.stringify([{id:'model',category:'model',currentValue:'one',options:[{value:'one'},{value:'two'}]}])},
      sessionDefaults:{model:'one'},
      workspaceHarnessProvider:{baseline:'local',selected:'local',presets:[
        {id:'local',baseUrl:localUrl,model:'one'},{id:'reviewed',baseUrl:reviewedUrl,model:'two'},
      ]},
    },
  };
  enrolledManifest.privateWorkspace.directoryChoices={local:{
    files:{path:join(setup,'files')},project:{path:project},
  }};
  // Directory choices require launch commands independent of the chosen cwd.
  await writeFile(manifest,JSON.stringify(enrolledManifest),{mode:0o600});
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
  await mobile.page.locator('#welcome').getByRole('button',{name:'Set up this agent',exact:true}).click();
  const panel=mobile.page.locator('#workspace-configuration');
  await panel.getByRole('heading',{name:'Connectors',exact:true}).waitFor();
  assert.equal(await panel.getByRole('combobox',{name:'Default backend',exact:true}).inputValue(),'codex');
  const guide = panel.getByRole('region',{name:'Set up this agent'});
  assert.match(await guide.innerText(),/configured.*not verified/i);
  assert.match(await guide.innerText(),/Skip this step if you only use browser chat/);
  await shot(mobile.page,'configuration-mobile');
  const backendButton=guide.getByRole('button',{name:'Review backend',exact:true});
  await backendButton.focus();
  await mobile.page.keyboard.press('Enter');
  assert.equal(await panel.getByRole('heading',{name:'Agent backend',exact:true}).evaluate(el=>document.activeElement===el),true);
  const backend=panel.getByRole('combobox',{name:'Default backend',exact:true});
  const choices=await mobile.page.evaluate(async()=>{const r=await fetch('/api/configuration');if(!r.ok)throw Error('Configuration status '+r.status);return (await r.json()).agents[0].backends.map(b=>({id:b.id,available:b.available}))});
  console.log('Actual backend options:',JSON.stringify(choices));
  assert.equal(choices.find(b=>b.id==='claude').available,false);
  assert.equal(await backend.locator('option[value="claude"]').evaluate(el=>el.disabled),true);
  await backend.selectOption('soulsteads');
  const savedBackend=mobile.page.waitForResponse(r=>r.request().method()==='PATCH'&&new URL(r.url()).pathname==='/api/configuration');
  await backend.locator('xpath=ancestor::form').getByRole('button',{name:/Save/}).click();
  assert.equal((await savedBackend).status(),200);
  await guide.getByText(/Saved configuration needs a restart/).waitFor();
  await guide.getByRole('button',{name:'Review model and endpoint',exact:true}).click();
  assert.equal(await panel.getByRole('heading',{name:'Backend session defaults',exact:true}).evaluate(el=>document.activeElement===el),true);
  const preset=panel.getByLabel('Endpoint and model preset',{exact:true});
  assert.equal(await preset.inputValue(),'local');
  await preset.selectOption('reviewed');
  const savedPreset=mobile.page.waitForResponse(r=>r.request().method()==='PATCH'&&new URL(r.url()).pathname==='/api/configuration');
  await preset.locator('xpath=ancestor::form').getByRole('button',{name:/Save/}).click();
  assert.equal((await savedPreset).status(),200);
  await guide.getByText(/Saved preset: reviewed/).waitFor();
  await assert.rejects(stat(providerAudit),{code:'ENOENT'},'No backend was launched by configuration');
  await shot(mobile.page,'model-mobile');
  await guide.getByRole('button',{name:'Review directory',exact:true}).click();
  assert.equal(await panel.getByRole('heading',{name:'Agent directory',exact:true}).evaluate(el=>document.activeElement===el),true);
  const directory=panel.getByRole('combobox',{name:'Agent directory',exact:true});
  assert.equal(await directory.inputValue(),'files');
  await directory.selectOption('project');
  const saveDirectory=mobile.page.waitForResponse(r=>r.request().method()==='PATCH'&&new URL(r.url()).pathname==='/api/configuration');
  await directory.locator('xpath=ancestor::form').getByRole('button',{name:/Save/}).click();
  assert.equal((await saveDirectory).status(),200);
  await guide.getByText(/Saved choice: project/).waitFor();
  await shot(mobile.page,'directory-mobile');
  await guide.getByRole('button',{name:'Choose chat apps',exact:true}).click();
  assert.equal(await panel.getByRole('heading',{name:'Connectors',exact:true}).evaluate(el=>document.activeElement===el),true);
  assert.equal(await mobile.page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
  await panel.getByRole('button',{name:'Configure Telegram',exact:true}).click();
  await panel.getByRole('heading',{name:'Telegram',exact:true}).waitFor();
  assert.match(await panel.getByRole('list',{name:'Required connection settings'}).innerText(),/Missing/);
  assert.equal(await panel.getByLabel('Replacement Telegram bot token').count(),0);
  await shot(mobile.page,'connector-mobile');
  const allowed=panel.getByLabel('Allowed users',{exact:true});
  await allowed.fill('123');
  const savedConnector=mobile.page.waitForResponse(r=>r.request().method()==='PATCH'&&new URL(r.url()).pathname==='/api/configuration');
  await allowed.locator('xpath=ancestor::form').getByRole('button',{name:/Save/}).click();
  assert.equal((await savedConnector).status(),200);
  const original=await readFile(manifest);
  const configured=JSON.parse(original);
  assert.deepEqual(configured.agents[0].config.telegram.allowedUsers,['123']);
  assert.equal(configured.agents[0].config.telegram.enabled,false);
  assert.equal(configured.agents[0].config.acp.defaultBackend,'soulsteads');
  assert.equal(configured.agents[0].config.acp.agentHome,project);
  assert.equal(configured.agents[0].config.acp.backends.soulsteads.env.HARNESS_BASE_URL,reviewedUrl);
  await panel.getByRole('button',{name:/All connectors/}).click();
  await guide.getByRole('button',{name:'Return to chat',exact:true}).click();
  assert.equal(await mobile.page.locator('#workspace').isVisible(),true);
  await assert.rejects(stat(providerAudit),{code:'ENOENT'});
  // Apply staged host configuration through an actual service restart.
  await halt();
  await mobile.context.close();
  await start();
  const resumed=await visit({width:411,height:814});
  await login(resumed);
  await openChat(resumed.page);
  await resumed.page.getByRole('textbox',{name:'Message',exact:true}).fill('Onboarding fixture message');
  await resumed.page.getByRole('button',{name:'Send message'}).click();
  let chat;
  for(let i=0;i<100;i++){
    chat=await resumed.page.evaluate(async()=>{const r=await fetch('/api/agents/local/chat');if(!r.ok)throw Error('Chat status '+r.status);return r.json()});
    if(chat.turns?.[0]?.state==='completed')break;
    await delay(100);
  }
  assert.equal(chat.turns[0].text,'Onboarding fixture message');
  assert.equal(chat.turns[0].state,'completed');
  assert.equal(chat.turns[0].reply,'hello world');
  await resumed.page.locator('#transcript').getByText('hello world',{exact:true}).waitFor({timeout:20000});
  await shot(resumed.page,'first-reply-mobile');
  const audit=await readFile(providerAudit,'utf8');
  assert.equal(audit.trim(),reviewedUrl);
  const rpc=(await readFile(rpcAudit,'utf8')).trim().split('\n').map(JSON.parse);
  const setModel=rpc.findIndex(r=>r.method==='session/set_config_option' && r.params.configId==='model' && r.params.value==='two');
  const prompt=rpc.findIndex(r=>r.method==='session/prompt');
  assert.ok(setModel>=0&&prompt>setModel,'Selected model set before first native adapter prompt');
  assert.deepEqual(resumed.errors,[]);
  await resumed.context.close();
  assert.equal(original.includes(Buffer.from(code))||original.includes(Buffer.from(password)),false);
  assert.deepEqual(mobile.errors,[]);
  await halt();
  await start();
  const desktop=await visit({width:1280,height:800});
  await login(desktop);
  await openChat(desktop.page);
  await desktop.page.locator('#transcript').getByText('hello world',{exact:true}).waitFor({timeout:12000});
  await desktop.page.getByRole('button',{name:'Configuration',exact:true}).click();
  await desktop.page.getByRole('heading',{name:'Connectors',exact:true}).waitFor();
  assert.equal(await desktop.page.getByRole('combobox',{name:'Default backend',exact:true}).inputValue(),'soulsteads');
  assert.equal(await desktop.page.getByLabel('Endpoint and model preset').inputValue(),'reviewed');
  assert.equal(await desktop.page.getByRole('combobox',{name:'Agent directory',exact:true}).inputValue(),'project');
  const readyConfig=await desktop.page.evaluate(async()=>{const r=await fetch('/api/configuration');if(!r.ok)throw Error('Configuration status '+r.status);return r.json()});
  assert.equal(readyConfig.pendingRestart,false);
  await shot(desktop.page,'configuration-desktop');
  assert.deepEqual(await readFile(manifest),original,'Read-only setup inspection must not edit host settings');
  assert.deepEqual(desktop.errors,[]);
  await desktop.context.close();
  console.log('ACTUAL fresh prepare → owner enrollment → guided backend/preset, host-approved directory and disabled connector save → restart → native ACP fixture reply → restart/readback passed. No external provider or chat-app delivery tested.');
} finally{
  if(browser)await browser.close();
  await halt();
  await rm(root,{recursive:true,force:true});
}
