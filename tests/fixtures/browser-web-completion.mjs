// Real owner-only web completion; a fixed installed native fixture is detected
// from the host's trusted PATH. Nothing is launched until an explicit restart.
import assert from 'node:assert/strict';
import {execFileSync, spawn} from 'node:child_process';
import {once} from 'node:events';
import {chmod, mkdtemp, mkdir, readFile, realpath, rm, stat, writeFile} from 'node:fs/promises';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {fileURLToPath,pathToFileURL} from 'node:url';
import {randomBytes} from 'node:crypto';
const fixtures=fileURLToPath(new URL('.',import.meta.url));
const modulePath=process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
const {chromium}=await import(modulePath?pathToFileURL(resolve(modulePath)).href:'playwright');
const binary=await realpath(process.argv[2]??'target/debug/soulsteads-messaging');
const root=await realpath(await mkdtemp(join(tmpdir(),'messaging-web-completion-')));
const setup=join(root,'prepared'), manifest=join(setup,'workspace.json'), workspace=join(setup,'workspace');
const binDir=join(root,'bin'), codex=join(binDir,'codex'), audit=join(root,'launched');
const env={PATH:binDir,HOME:root};
const password='Disposable web completion '+randomBytes(16).toString('hex');
const screenshotDir=process.env.SOULSTEADS_CONFIGURATION_SCREENSHOT_DIR;
const reservation=createServer();
reservation.listen(0,'127.0.0.1');
await once(reservation,'listening');
const port=reservation.address().port,origin='http://127.0.0.1:'+port;
await new Promise(ok=>reservation.close(ok));
const options=['workspace','setup','--prepare','--setup-only','--directory',setup,'--port',String(port)];
const delay=ms=>new Promise(ok=>setTimeout(ok,ms));
let browser,child;
async function halt(){
  if(!child || child.exitCode!==null || child.signalCode!==null)return;
  const done=once(child,'exit');child.kill('SIGTERM');
  const timer=setTimeout(()=>child.kill('SIGKILL'),4000);
  try{await done}finally{clearTimeout(timer)}
}
async function start(){
  child=spawn(binary,['--serve','--config',manifest],{cwd:setup,env,stdio:['ignore','ignore','pipe']});
  child.stderr.resume();
  for(let i=0;i<100;i++){
    assert.equal(child.exitCode,null);
    try{if((await fetch(origin+'/login',{redirect:'manual'})).ok)return}catch{}
    await delay(60);
  }
  assert.fail('Setup service did not become ready');
}
async function visit(viewport,{largerText=false}={}){
  const context=await browser.newContext({baseURL:origin,viewport});
  await context.route('**/*',async route=>{
    const url=new URL(route.request().url());
    if(url.origin!==origin)return route.abort();
    if(largerText&&url.pathname==='/workspace.css'){
      const response=await route.fetch();
      // Separate controlled system-font/large-text stress; preserve CSP and
      // exercise the actual application stylesheet rather than a mock layout.
      return route.fulfill({response,body:(await response.text())+'\n:root {font-family: Arial, sans-serif; font-size: 17px;}'});
    }
    return route.continue();
  });
  const page=await context.newPage();
  page.setDefaultTimeout(10000);
  const errors=[];page.on('pageerror',error=>errors.push(error.message));
  await page.goto('/');
  return {context,page,errors};
}
async function request(page,method,path,data){
  return page.evaluate(async({method,path,data})=>{
    const response=await fetch(path,{method,credentials:'same-origin',...(data===undefined?{}:{headers:{'Content-Type':'application/json'},body:JSON.stringify(data)})});
    return {status:response.status,text:await response.text()};
  },{method,path,data});
}
async function shot(page,name){
  if(screenshotDir){
    await mkdir(screenshotDir,{recursive:true});
    await page.screenshot({path:join(screenshotDir,'web-completion-'+name+'.png'),animations:'disabled'});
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
  execFileSync(binary,options,{env,cwd:root,stdio:['ignore','pipe','pipe']});
  const original=await readFile(manifest);
  const code=execFileSync('python3',[join(fixtures,'workspace-owner-enrollment-pty.py'),binary,workspace],{
    encoding:'utf8',stdio:['ignore','pipe','ignore']
  }).trim();
  await start();
  browser=await chromium.launch({executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,chromiumSandbox:true});
  const mobile=await visit({width:411,height:814});
  assert.equal((await request(mobile.page,'POST','/api/configuration/complete-setup',{
    backend:'codex',selection:'no',revision:'no'
  })).status,401);
  await mobile.page.getByLabel('One-time enrollment code',{exact:true}).fill(code);
  await mobile.page.getByLabel('Username',{exact:true}).fill('fixture-owner');
  await mobile.page.getByLabel('Password',{exact:true}).fill(password);
  const enrolled=mobile.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/owner/enroll');
  await mobile.page.getByRole('button',{name:'Create account',exact:true}).click();
  assert.equal((await enrolled).status(),303);
  await delay(550);await login(mobile);
  await mobile.page.getByRole('button',{name:'Continue setup',exact:true}).click();
  const panel=mobile.page.locator('#workspace-configuration');
  await panel.getByRole('heading',{name:'Connect your first backend',exact:true}).waitFor();
  const backend=panel.getByRole('combobox',{name:'Backend for your first agent',exact:true});
  const save=panel.getByRole('button',{name:'Save backend and continue',exact:true});
  assert.equal(await save.isDisabled(),true);
  const refresh=panel.getByRole('button',{name:'Refresh detected backends',exact:true});
  async function controlsVisible(view,viewport){
    await view.page.setViewportSize(viewport);
    await view.page.evaluate(async()=>{await document.fonts.ready;window.scrollTo(0,0);});
    await view.page.waitForFunction(()=>document.getElementById('configuration-fields')?.getAttribute('aria-busy')==='false');
    const setupPanel=view.page.locator('#workspace-configuration');
    for(const label of ['Backend for your first agent','Save backend and continue','Refresh detected backends']){
      const locator=label==='Backend for your first agent'
        ? setupPanel.getByRole('combobox',{name:label,exact:true})
        : setupPanel.getByRole('button',{name:label,exact:true});
      const box=await locator.boundingBox();
      assert.ok(box && box.y>=0 && box.y+box.height<=viewport.height && box.x>=0 && box.x+box.width<=viewport.width,
        label+' must be visible without scrolling at '+viewport.width+'×'+viewport.height+': '+JSON.stringify(box));
      if(viewport.width<=749)assert.ok(box.height>=44,'First-run phone/fold controls need at least 44 CSS px touch height');
      assert.equal(await locator.evaluate(e=>{
        const r=e.getBoundingClientRect();
        return e.contains(document.elementFromPoint(r.x+r.width/2,r.y+r.height/2));
      }),true,label+' must not be obscured');
    }
    assert.equal(await view.page.evaluate(()=>scrollY===0&&document.documentElement.scrollWidth<=innerWidth),true);
  }
  assert.equal(await mobile.page.locator('#status').textContent(),'Your private workspace is ready for setup.');
  assert.equal(await mobile.page.locator('#status').evaluate(e=>e.classList.contains('sr-only')),true);
  assert.equal(await panel.getByRole('button',{name:'Reload configuration',exact:true}).isVisible(),false);
  for(const viewport of [{width:411,height:814},{width:749,height:654},{width:1280,height:800},{width:411,height:780},{width:411,height:814}]){
    await controlsVisible(mobile,viewport);
  }
  // Font metrics differ across Chromium hosts. Check larger text on an
  // independent genuine owner session without weakening the original viewport.
  const stress=await visit({width:411,height:814},{largerText:true});
  await login(stress);
  await stress.page.getByRole('button',{name:'Continue setup',exact:true}).click();
  await stress.page.getByRole('heading',{name:'Connect your first backend',exact:true}).waitFor();
  await controlsVisible(stress,{width:411,height:814});
  await controlsVisible(stress,{width:749,height:654});
  assert.deepEqual(stress.errors,[]);
  await stress.context.close();
  assert.equal(await backend.locator('option[value="codex"]').evaluate(el=>el.disabled),true);
  assert.equal(await mobile.page.getByRole('textbox',{name:'Message',exact:true}).isVisible(),false);
  await shot(mobile.page,'empty-mobile');
  const python=execFileSync('python3',['-c','import sys; print(sys.executable)'],{encoding:'utf8'}).trim();
  let fixture=await readFile(join(fixtures,'workspace-quickstart-codex.py'),'utf8');
  fixture=fixture.replace('#!/usr/bin/env python3','#!'+python);
  fixture=fixture.replace('import sys\n','import sys\nfrom pathlib import Path\nPath('+JSON.stringify(audit)+').write_text("launched")\n');
  fixture=fixture.replace('    elif method == "thread/start":\n','    elif method == "thread/start":\n        assert params["cwd"] == '+JSON.stringify(join(setup,'files'))+'\n');
  await writeFile(codex,fixture,{mode:0o700});
  await chmod(codex,0o700);
  const refreshedFirst=mobile.page.waitForResponse(r=>r.request().method()==='GET'&&new URL(r.url()).pathname==='/api/configuration');
  await refresh.click();
  assert.equal((await refreshedFirst).status(),200);
  await backend.locator('option[value="codex"]').waitFor({state:'attached'});
  await mobile.page.waitForFunction(()=>document.querySelector('#setup-only-backend option[value="codex"]')?.disabled===false);
  await mobile.page.waitForFunction(()=>!document.querySelector('#setup-only-backend')?.closest('fieldset')?.disabled);
  await mobile.page.waitForFunction(()=>document.activeElement?.id==='setup-only-backend');
  await backend.selectOption('codex');
  // Change the observed file after selection. The stale opaque identity must
  // refuse without launching it or changing the manifest.
  await writeFile(codex,fixture+'\n# changed launcher\n',{mode:0o700});
  const stale=mobile.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/api/configuration/complete-setup');
  await save.click();
  assert.equal((await stale).status(),422);
  assert.deepEqual(await readFile(manifest),original);
  await assert.rejects(stat(audit),{code:'ENOENT'});
  const refreshedAgain=mobile.page.waitForResponse(r=>r.request().method()==='GET'&&new URL(r.url()).pathname==='/api/configuration');
  await panel.getByRole('button',{name:'Refresh detected backends',exact:true}).click();
  assert.equal((await refreshedAgain).status(),200);
  await mobile.page.waitForFunction(()=>document.querySelector('#setup-only-backend option[value="codex"]')?.disabled===false);
  await mobile.page.waitForFunction(()=>!document.querySelector('#setup-only-backend')?.closest('fieldset')?.disabled);
  await backend.selectOption('codex');
  await shot(mobile.page,'reviewed-mobile');
  const saved=mobile.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/api/configuration/complete-setup');
  await save.click();
  assert.equal((await saved).status(),200);
  await panel.getByRole('heading',{name:'Backend saved · restart required',exact:true}).waitFor();
  assert.equal(await panel.getByRole('button',{name:'Reload configuration',exact:true}).isVisible(),true);
  await shot(mobile.page,'staged-mobile');
  const stagedReadback=await request(mobile.page,'GET','/api/configuration');
  assert.equal(stagedReadback.status,200);
  assert.equal(JSON.parse(stagedReadback.text).setupCompletionStaged,true);
  const current=await request(mobile.page,'GET','/api/workspace');
  assert.equal(current.status,200);
  assert.deepEqual(JSON.parse(current.text).agents,[]);
  assert.notEqual((await request(mobile.page,'POST','/api/agents/local/chat/turns',{text:'no dispatch',revision:1})).status,202);
  assert.equal(await mobile.page.getByRole('textbox',{name:'Message',exact:true}).isVisible(),false);
  await assert.rejects(stat(audit),{code:'ENOENT'});
  const savedManifest=JSON.parse(await readFile(manifest,'utf8'));
  assert.equal(savedManifest.agents[0].config.acp.backends.codex.env.CODEX_PATH,codex);
  assert.equal(savedManifest.agents[0].config.acp.agentHome,join(setup,'files'));
  assert.deepEqual(mobile.errors,[]);
  await mobile.context.close();
  await halt();await start();
  const desktop=await visit({width:1280,height:800});
  await login(desktop);
  const message=desktop.page.getByRole('textbox',{name:'Message',exact:true});
  await message.waitFor();
  await message.fill('Quickstart test');
  await desktop.page.getByRole('button',{name:'Send message'}).click();
  await desktop.page.locator('#transcript').getByText('Quickstart test reply',{exact:true}).waitFor({timeout:20000});
  assert.equal(await readFile(audit,'utf8'),'launched');
  await shot(desktop.page,'reply-desktop');
  assert.deepEqual(desktop.errors,[]);
  await desktop.context.close();
  console.log('ACTUAL web completion Chromium: phone/fold/desktop first-run controls, larger-text stress, refresh focus, no backend → owner selects detected fixed launcher → stale identity refused → staged explicit restart → first native fixture reply passed.');
}finally{
  if(browser)await browser.close();
  await halt();
  await rm(root,{recursive:true,force:true});
}
