// Real local owner setup/login/logout, with synthetic credentials only.
import assert from 'node:assert/strict';
import {execFileSync, spawn} from 'node:child_process';
import {once} from 'node:events';
import {chmod, copyFile, mkdtemp, mkdir, readFile, realpath, rm, stat} from 'node:fs/promises';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {fileURLToPath, pathToFileURL} from 'node:url';
import {randomBytes} from 'node:crypto';
const fixtures = fileURLToPath(new URL('.',import.meta.url));
const modulePath = process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
const {chromium} = await import(modulePath ? pathToFileURL(resolve(modulePath)).href : 'playwright');
const binary = await realpath(process.argv[2] ?? 'target/debug/soulsteads-messaging');
const root = await realpath(await mkdtemp(join(tmpdir(),'messaging-owner-')));
const setup = join(root,'prepared');
const workspace = join(setup,'workspace');
const manifest = join(setup,'workspace.json');
const pass = 'Disposable owner password '+randomBytes(16).toString('hex');
const server = createServer();
server.listen(0,'127.0.0.1');
await once(server,'listening');
const port=server.address().port;
const origin='http://127.0.0.1:'+port;
await new Promise(ok=>server.close(ok));
let browser, child;
const delay=ms=>new Promise(ok=>setTimeout(ok,ms));
async function halt(){
  if(!child || child.exitCode!==null || child.signalCode!==null)return;
  const done=once(child,'exit');
  child.kill('SIGTERM');
  const deadline=setTimeout(()=>child.kill('SIGKILL'),4000);
  try{await done}finally{clearTimeout(deadline)}
}
async function start(){
  child=spawn(binary,['--serve','--config',manifest],{cwd:setup,env:{},stdio:['ignore','ignore','pipe']});
  let diagnostics='';
  child.stderr.on('data',bytes=>{diagnostics=(diagnostics+bytes.toString()).slice(-3000)});
  for(let i=0;i<100;i++){
    assert.equal(child.exitCode,null,'Disposable gateway stopped before ready');
    try{if((await fetch(origin+'/login',{redirect:'manual'})).ok)return}catch{}
    await delay(60);
  }
  assert.fail('Disposable gateway unavailable: '+diagnostics);
}
async function visit(){
  const context=await browser.newContext({baseURL:origin,viewport:{width:390,height:844}});
  await context.route('**/*',route=>new URL(route.request().url()).origin===origin ? route.continue():route.abort());
  const page=await context.newPage();
  page.setDefaultTimeout(10000);
  await page.goto('/');
  return {context,page};
}
async function signOut(view){
  const prior=(await view.context.cookies()).find(cookie=>cookie.name==='__Host-messaging-workspace');
  assert.ok(prior && prior.httpOnly && prior.secure);
  const response=view.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/logout');
  await view.page.getByRole('button',{name:'Sign out',exact:true}).click();
  assert.equal((await response).status(),303);
  await view.page.getByRole('heading',{name:'Sign in',exact:true}).waitFor();
  assert.equal((await view.context.request.get('/api/workspace')).status(),401);
  const replay=await fetch(origin+'/api/workspace',{headers:{Cookie:prior.name+'='+prior.value}});
  assert.equal(replay.status,401,'Sign out must revoke the old server session');
}
async function legacyLogin(view, key){
  await view.page.getByLabel('Workspace access key').fill(key);
  const response=view.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/login');
  await view.page.getByRole('button',{name:'Sign in',exact:true}).click();
  assert.equal((await response).status(),303);
  await view.page.getByRole('button',{name:'Sign out',exact:true}).waitFor();
  assert.equal((await view.context.request.get('/api/workspace')).status(),200);
}
async function ownerLogin(view, password=pass, expected=303){
  await view.page.getByRole('heading',{name:'Sign in',exact:true}).waitFor();
  assert.equal(await view.page.getByLabel('Workspace access key').count(),0);
  await view.page.getByLabel('Username',{exact:true}).fill('fixture-owner');
  await view.page.getByLabel('Password',{exact:true}).fill(password);
  const response=view.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/owner/login');
  await view.page.getByRole('button',{name:'Sign in',exact:true}).click();
  assert.equal((await response).status(),expected);
  if(expected===303){
    await view.page.getByRole('button',{name:'Sign out',exact:true}).waitFor();
    assert.equal((await view.context.request.get('/api/workspace')).status(),200);
  }else await view.page.getByRole('alert').getByText('Username or password not accepted.').waitFor();
}
async function enroll(view, code, expected){
  await view.page.getByRole('heading',{name:'Create the first owner account',exact:true}).waitFor();
  await view.page.getByLabel('One-time enrollment code',{exact:true}).fill(code);
  await view.page.getByLabel('Username',{exact:true}).fill('fixture-owner');
  await view.page.getByLabel('Password',{exact:true}).fill(pass);
  const response=view.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/owner/enroll');
  await view.page.getByRole('button',{name:'Create account',exact:true}).click();
  assert.equal((await response).status(),expected);
  if(expected===303) await view.page.getByRole('heading',{name:'Sign in',exact:true}).waitFor();
  else await view.page.getByRole('alert').waitFor();
}
function issue(){
  const code=execFileSync('python3',[join(fixtures,'workspace-owner-enrollment-pty.py'),binary,workspace],{encoding:'utf8',stdio:['ignore','pipe','ignore']}).trim();
  assert.match(code,/^swe_[A-Za-z0-9_-]{43}$/);
  return code;
}
try{
  const binDir=join(root,'bin');
  await mkdir(binDir,{mode:0o700});
  const codex=join(binDir,'codex');
  await copyFile(join(fixtures,'workspace-quickstart-codex.py'),codex);
  await chmod(codex,0o700);
  const env={PATH:binDir+':'+process.env.PATH,HOME:root};
  // Use the real workspace preparation command, no external account/model.
  execFileSync(binary,['workspace','setup','--prepare','--directory',setup,'--backend','codex','--port',String(port)],{env,cwd:root,stdio:['ignore','pipe','pipe']});
  const key=(await readFile(join(setup,'login-key'),'utf8')).trim();
  browser=await chromium.launch({executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,chromiumSandbox:true});
  await start();
  const legacy=await visit();
  await legacyLogin(legacy,key);
  await signOut(legacy);
  await legacyLogin(legacy,key);
  await signOut(legacy);
  await legacy.context.close();
  await halt();
  // Host-only issuance, reissue before enrollment, and private storage.
  const first=issue(),code=issue();
  assert.notEqual(first,code);
  const ownerFile=join(workspace,'workspace-owner.json');
  assert.equal((await stat(ownerFile)).mode & 0o777,0o600);
  assert.equal((await readFile(ownerFile,'utf8')).includes(code),false);
  await start();
  assert.throws(()=>issue(),'Running gateway must hold its directory lock');
  const user=await visit();
  const notIntegration=await user.context.request.post('/login',{headers:{Origin:origin},form:{access_key:code},maxRedirects:0});
  assert.equal(notIntegration.status(),401,'Enrollment code must not sign in via integration key path');
  await user.page.getByRole('heading',{name:'Create the first owner account',exact:true}).waitFor();
  const labels=await user.page.locator('form label').allTextContents();
  assert.deepEqual(labels,['One-time enrollment code','Username','Password']);
  assert.equal(await user.page.getByLabel('One-time enrollment code').getAttribute('type'),'password');
  await user.page.getByText('Where to find the enrollment code',{exact:true}).click();
  await enroll(user,first,401);
  await delay(550);
  await enroll(user,key,401);
  await delay(550);
  await enroll(user,code,303);
  await delay(550);
  const saved=await readFile(ownerFile,'utf8');
  assert.equal(saved.includes(code)||saved.includes(pass),false);
  const replay=await user.context.request.post('/owner/enroll',{headers:{Origin:origin},form:{code,username:'other-owner',password:pass},maxRedirects:0});
  assert.equal(replay.status(),409);
  assert.equal(await readFile(ownerFile,'utf8'),saved);
  await ownerLogin(user,'wrong fixture password',401);
  await delay(550);
  await ownerLogin(user);
  await signOut(user);
  await delay(550);
  await ownerLogin(user);
  await signOut(user);
  await user.context.close();
  // Existing trusted host key remains valid for its established API path.
  const integration=await browser.newContext({baseURL:origin});
  const integrated=await integration.request.post('/login',{headers:{Origin:origin},form:{access_key:key},maxRedirects:0});
  assert.equal(integrated.status(),303);
  assert.equal((await integration.request.get('/api/workspace')).status(),200);
  assert.equal((await integration.request.post('/logout',{headers:{Origin:origin},maxRedirects:0})).status(),303);
  assert.equal((await integration.request.get('/api/workspace')).status(),401);
  await integration.close();
  await halt();
  assert.throws(()=>issue(),'Enrolled owner cannot be replaced by code issuance');
  await start();
  const restarted=await visit();
  await ownerLogin(restarted);
  await signOut(restarted);
  await restarted.context.close();
  console.log('Actual Workspace preparation and Chromium: legacy access, one-time owner enrollment, reissue and replay denial, login/logout/re-login, integration compatibility and restart passed.');
}finally{
  if(browser)await browser.close();
  await halt();
  await rm(root,{recursive:true,force:true});
}
