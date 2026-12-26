// Real owner-only model setup with published native Harness and local fixture.
import assert from 'node:assert/strict';
import {execFileSync,spawn} from 'node:child_process';
import {once} from 'node:events';
import {chmod,copyFile,mkdtemp,mkdir,readFile,realpath,rm,stat} from 'node:fs/promises';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {fileURLToPath,pathToFileURL} from 'node:url';
import {randomBytes} from 'node:crypto';
const fixtures=fileURLToPath(new URL('.',import.meta.url));
const {chromium}=await import(process.env.SOULSTEADS_PLAYWRIGHT_MODULE?pathToFileURL(resolve(process.env.SOULSTEADS_PLAYWRIGHT_MODULE)).href:'playwright');
const binary=await realpath(process.argv[2]??'target/debug/soulsteads-messaging');
const harness=await realpath(process.argv[3]);
assert.equal(execFileSync(harness,['--version'],{encoding:'utf8'}).trim(),'soulsteads-harness 0.3.0');
const root=await realpath(await mkdtemp(join(tmpdir(),'messaging-harness-web-provider-')));
const setup=join(root,'prepared'),manifest=join(setup,'workspace.json'),workspace=join(setup,'workspace');
const binDir=join(root,'bin'),native=join(binDir,'soulsteads-harness'),audit=join(root,'provider-audit');
const fakeKey='synthetic-browser-model-credential';
const env={PATH:binDir,HOME:root};
const password='Disposable native web Harness '+randomBytes(16).toString('hex');
const model='qa-web-native-model',prompt='Quickstart model setup',reply='Native Harness model setup reply';
const capture=process.env.SOULSTEADS_CONFIGURATION_SCREENSHOT_DIR;
const reservation=createServer();reservation.listen(0,'127.0.0.1');await once(reservation,'listening');
const port=reservation.address().port,origin='http://127.0.0.1:'+port;
await new Promise(ok=>reservation.close(ok));
const delay=ms=>new Promise(ok=>setTimeout(ok,ms));
let browser,child,provider;
async function halt(process){
  if(!process||process.exitCode!==null||process.signalCode!==null)return;
  const done=once(process,'exit');process.kill('SIGTERM');const timer=setTimeout(()=>process.kill('SIGKILL'),5000);
  try{await done}finally{clearTimeout(timer)}
}
async function start(){
  child=spawn(binary,['--serve','--config',manifest],{cwd:setup,env,stdio:['ignore','ignore','pipe']});child.stderr.resume();
  for(let i=0;i<100;i++){
    assert.equal(child.exitCode,null);
    try{if((await fetch(origin+'/login',{redirect:'manual'})).ok)return}catch{}
    await delay(60);
  }
  assert.fail('Native web setup did not become ready');
}
async function visit(viewport){
  const context=await browser.newContext({baseURL:origin,viewport});
  await context.route('**/*',route=>new URL(route.request().url()).origin===origin?route.continue():route.abort());
  const page=await context.newPage();page.setDefaultTimeout(10000);const errors=[];page.on('pageerror',err=>errors.push(err.message));
  await page.goto('/');return {context,page,errors};
}
async function request(page,method,path,data){
  const result=await page.evaluate(async({method,path,data})=>{
    const response=await fetch(path,{method,credentials:'same-origin',...(data===undefined?{}:{headers:{'Content-Type':'application/json'},body:JSON.stringify(data)})});
    return {status:response.status,text:await response.text()};
  },{method,path,data});
  assert.ok(!result.text.includes(fakeKey));return result;
}
async function login(view){
  await view.page.getByLabel('Username',{exact:true}).fill('fixture-owner');
  await view.page.getByLabel('Password',{exact:true}).fill(password);
  const response=view.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/owner/login');
  await view.page.getByRole('button',{name:'Sign in',exact:true}).click();assert.equal((await response).status(),303);
  await view.page.getByRole('button',{name:'Sign out',exact:true}).waitFor();
}
async function shot(page,name){if(capture){await mkdir(capture,{recursive:true});await page.screenshot({path:join(capture,'harness-model-'+name+'.png'),animations:'disabled'});}}
try{
  await mkdir(binDir,{mode:0o700});await copyFile(harness,native);await chmod(native,0o700);
  execFileSync(binary,['workspace','setup','--prepare','--setup-only','--directory',setup,'--port',String(port)],{env,cwd:root,stdio:['ignore','pipe','pipe']});
  const initial=await readFile(manifest);
  const code=execFileSync('python3',[join(fixtures,'workspace-owner-enrollment-pty.py'),binary,workspace],{encoding:'utf8',stdio:['ignore','pipe','ignore']}).trim();
  await start();browser=await chromium.launch({executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,chromiumSandbox:true});
  const empty=await visit({width:411,height:814});
  await empty.page.getByLabel('One-time enrollment code',{exact:true}).fill(code);await empty.page.getByLabel('Username',{exact:true}).fill('fixture-owner');await empty.page.getByLabel('Password',{exact:true}).fill(password);
  const enrolled=empty.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/owner/enroll');
  await empty.page.getByRole('button',{name:'Create account',exact:true}).click();assert.equal((await enrolled).status(),303);
  await delay(550);await login(empty);await empty.page.getByRole('button',{name:'Continue setup',exact:true}).click();
  const oldOption=empty.page.getByRole('combobox',{name:'Backend for your first agent',exact:true}).locator('option[value="soulsteads"]');
  assert.equal(await oldOption.evaluate(el=>el.disabled),true);
  await empty.page.getByText('Installed launcher · host-approved HARNESS_BASE_URL required',{exact:true}).waitFor();
  assert.deepEqual(await readFile(manifest),initial);
  await empty.context.close();await halt(child);
  provider=spawn('python3',[join(fixtures,'harness_setup_provider.py'),audit],{env:{...process.env,FIXTURE_KIND:'openai-compat',FIXTURE_KEY:fakeKey},stdio:['ignore','pipe','ignore']});
  const [portLine]=await once(provider.stdout,'data');const providerPort=Number(String(portLine).trim());assert.ok(Number.isInteger(providerPort)&&providerPort>0);
  env.HARNESS_BASE_URL='http://127.0.0.1:'+providerPort+'/v1';await start();
  const mobile=await visit({width:411,height:814});await login(mobile);await mobile.page.getByRole('button',{name:'Continue setup',exact:true}).click();
  const panel=mobile.page.locator('#workspace-configuration');const chooser=panel.getByRole('combobox',{name:'Backend for your first agent',exact:true});
  await chooser.selectOption('soulsteads');
  assert.equal(await chooser.locator('option[value="soulsteads"]').textContent(),'Soulsteads Agent Harness');
  await panel.getByText('Read-only. Change HARNESS_BASE_URL on the host and restart setup to use another server.',{exact:true}).waitFor();
  await panel.getByText('Most OpenAI-compatible servers use Chat Completions. Choose Responses only if supported.',{exact:true}).waitFor();
  await panel.getByText('Model server key, not a Slack or Discord bot token. Configure chat apps separately.',{exact:true}).waitFor();
  assert.equal(await mobile.page.evaluate(()=>document.documentElement.scrollWidth<=window.innerWidth+1),true);
  const endpointLabel=panel.getByText(env.HARNESS_BASE_URL,{exact:true});await endpointLabel.waitFor();
  const kind=panel.getByRole('combobox',{name:'Provider protocol',exact:true});assert.equal(await kind.inputValue(),'openai-compat');
  await panel.getByLabel('Model ID',{exact:true}).fill(model);
  const auth=panel.getByRole('combobox',{name:'Model API key',exact:true});await auth.selectOption('provided');
  const token=panel.getByLabel('API key',{exact:true});await token.waitFor();
  const save=panel.getByRole('button',{name:'Save backend and continue',exact:true});assert.equal(await save.isDisabled(),true);
  await shot(mobile.page,'form-mobile');
  if(capture){assert.equal(await token.inputValue(),'');await panel.locator('.setup-harness-fields').screenshot({path:join(capture,'harness-model-form-card-mobile.png'),animations:'disabled'});}
  await kind.selectOption('openai-responses');await auth.selectOption('none');assert.equal(await save.isDisabled(),true);
  await kind.selectOption('openai-compat');await auth.selectOption('provided');await token.fill(fakeKey);
  const result=mobile.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/api/configuration/complete-setup');
  await save.click();const saved=await result;assert.equal(saved.status(),200);assert.ok(!(await saved.text()).includes(fakeKey));
  await panel.getByRole('heading',{name:'Backend saved · restart required',exact:true}).waitFor();
  await panel.getByText('Model API key: configured, not verified',{exact:true}).waitFor();
  assert.equal(await token.count(),0);await shot(mobile.page,'staged-mobile');
  await panel.getByRole('button',{name:'Discard saved setup',exact:true}).click();
  await panel.getByRole('button',{name:'Keep saved setup',exact:true}).click();
  await panel.getByRole('heading',{name:'Backend saved · restart required',exact:true}).waitFor();
  await panel.getByRole('button',{name:'Discard saved setup',exact:true}).click();
  const discarded=mobile.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/api/configuration/discard-setup');
  await panel.getByRole('button',{name:'Confirm discard',exact:true}).click();assert.equal((await discarded).status(),200);
  await panel.getByRole('heading',{name:'Connect your first backend',exact:true}).waitFor();
  assert.deepEqual(await readFile(manifest),initial);await assert.rejects(stat(audit),{code:'ENOENT'});
  await chooser.selectOption('soulsteads');await panel.getByLabel('Model ID',{exact:true}).fill(model);
  await auth.selectOption('provided');assert.equal(await token.inputValue(),'');await token.fill(fakeKey);
  const again=mobile.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/api/configuration/complete-setup');
  await save.click();assert.equal((await again).status(),200);
  await panel.getByRole('heading',{name:'Backend saved · restart required',exact:true}).waitFor();
  const staged=JSON.parse((await request(mobile.page,'GET','/api/configuration')).text);
  assert.deepEqual(staged.setupCompletionProvider,{endpoint:env.HARNESS_BASE_URL,model,kind:'openai-compat',credentialConfigured:true});
  assert.deepEqual(JSON.parse((await request(mobile.page,'GET','/api/workspace')).text).agents,[]);
  assert.notEqual((await request(mobile.page,'POST','/api/agents/local/chat/turns',{text:prompt,revision:1})).status,202);
  await assert.rejects(stat(audit),{code:'ENOENT'});assert.deepEqual(mobile.errors,[]);
  await mobile.context.close();await halt(child);await start();
  const desktop=await visit({width:1280,height:800});await login(desktop);
  const message=desktop.page.getByRole('textbox',{name:'Message',exact:true});await message.waitFor();
  await desktop.page.getByRole('button',{name:'Configuration',exact:true}).click();
  await desktop.page.getByRole('heading',{name:'Native Harness provider',exact:true}).waitFor();
  await desktop.page.getByText('Model API key: configured, not shown',{exact:true}).waitFor();
  await desktop.page.getByRole('region',{name:'Set up this agent'}).getByText('Saved native model: '+model+' · openai-compat. Provider access is not verified until your first reply.',{exact:true}).waitFor();
  await desktop.page.getByRole('button',{name:'Review model and endpoint',exact:true}).click();
  assert.equal(await desktop.page.evaluate(()=>document.activeElement?.id),'setup-profile-title');
  await desktop.page.getByRole('heading',{name:'Model and endpoint',exact:true}).waitFor();
  await shot(desktop.page,'profile-desktop');
  await desktop.page.getByRole('button',{name:'Back to chats',exact:false}).click();
  await message.fill(prompt);await desktop.page.getByRole('button',{name:'Send message'}).click();
  await desktop.page.locator('#transcript').getByText(reply,{exact:true}).waitFor({timeout:25000});
  assert.equal(await readFile(audit,'utf8'),'1');await shot(desktop.page,'first-reply-desktop');
  assert.deepEqual(desktop.errors,[]);await desktop.context.close();
  console.log('ACTUAL Chromium: missing host endpoint guidance, native Harness model/key form, staged restart, redacted saved profile and first real native loopback reply passed.');
}finally{if(browser)await browser.close();await halt(child);await halt(provider);await rm(root,{recursive:true,force:true});}
