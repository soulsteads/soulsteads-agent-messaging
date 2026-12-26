// Actual private Workspace at responsive CSS sizes: preserve a genuinely
// visible focused field on resize, but never undo a deliberate scroll.
import assert from 'node:assert/strict';
import {execFileSync,spawn} from 'node:child_process';
import {once} from 'node:events';
import {mkdir,mkdtemp,readFile,realpath,rm,writeFile} from 'node:fs/promises';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
const modulePath=process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
const {chromium}=await import(modulePath?pathToFileURL(resolve(modulePath)).href:'playwright');
const binary=await realpath(process.argv[2]??'target/debug/soulsteads-messaging');
const fixture=await realpath(process.argv[3]??'target/debug/acp-fixture');
const root=await realpath(await mkdtemp(join(tmpdir(),'configuration-reflow-')));
const state=join(root,'agents'),workspace=join(root,'work'),manifest=join(root,'gateway.json');
const socket=createServer().listen(0,'127.0.0.1');await once(socket,'listening');
const origin='http://127.0.0.1:'+socket.address().port;
await new Promise(ok=>socket.close(ok));
let browser,child;
const settle=page=>page.evaluate(()=>new Promise(ok=>requestAnimationFrame(()=>requestAnimationFrame(ok))));
async function stop(){
  if(child?.exitCode===null&&child?.signalCode===null){
    const ended=once(child,'exit');child.kill('SIGTERM');
    const force=setTimeout(()=>child.kill('SIGKILL'),4000);
    try{await ended;}finally{clearTimeout(force);}
  }
}
async function snapshot(input){
  return input.evaluate(el=>{
    const box=el.getBoundingClientRect(),v=window.visualViewport;
    const top=v?.offsetTop??0,left=v?.offsetLeft??0;
    const nav=document.querySelector('.configuration-navigation')?.getBoundingClientRect();
    const visible=box.left>=left-1&&box.right<=left+(v?.width??innerWidth)+1
      &&box.top>=Math.max(top,nav?.bottom??top)-1&&box.bottom<=top+(v?.height??innerHeight)+1;
    const hit=visible&&el.contains(document.elementFromPoint(box.x+box.width/2,box.y+box.height/2));
    return {width:innerWidth,height:innerHeight,scrollY,visible,hit,focused:el===document.activeElement,
      value:el.value,selection:[el.selectionStart,el.selectionEnd],top:Math.round(box.top),bottom:Math.round(box.bottom)};
  });
}
try{
  for(const path of [state,join(state,'local'),workspace])await mkdir(path,{mode:0o700});
  await writeFile(manifest,JSON.stringify({stateDir:state,agents:[{id:'local',config:{
    acp:{command:fixture,args:['--echo-prompt']},rateLimitSeconds:0
  }}],privateWorkspace:{directory:workspace,owner:'fixture-owner',origin,browserLogin:true,agents:['local']}}),{mode:0o600});
  const key=execFileSync(binary,['workspace','issue-key','--directory',workspace],{cwd:root,env:{}}).toString().trim();
  child=spawn(binary,['--serve','--config',manifest],{cwd:root,env:{},stdio:['ignore','ignore','ignore']});
  for(let i=0;i<200;i++){
    assert.equal(child.exitCode,null);
    if(await fetch(origin+'/login').then(x=>x.ok).catch(()=>false))break;
    await new Promise(ok=>setTimeout(ok,50));
    if(i===199)assert.fail('No readiness');
  }
  const unchanged=await readFile(manifest);
  browser=await chromium.launch({executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,chromiumSandbox:true});
  const screenshots=process.env.SOULSTEADS_CONFIGURATION_REFLOW_SCREENSHOT_DIR;
  if(screenshots)await mkdir(screenshots,{recursive:true});
  for(const [from,to] of [[{width:411,height:814},{width:749,height:654}],
    [{width:749,height:654},{width:411,height:814}],
    [{width:1280,height:820},{width:411,height:814}],
    [{width:411,height:814},{width:1280,height:820}]]){
    const context=await browser.newContext({baseURL:origin,viewport:from});
    await context.route('**/*',route=>new URL(route.request().url()).origin===origin?route.continue():route.abort());
    const page=await context.newPage();
    await page.goto('/login');await page.getByLabel('Workspace access key').fill(key);
    await page.getByRole('button',{name:'Sign in',exact:true}).click();
    const writes=[];
    page.on('request',req=>{if(['POST','PATCH'].includes(req.method())&&new URL(req.url()).pathname.startsWith('/api/'))writes.push(req.url());});
    await page.getByLabel('Message',{exact:true}).fill('/mod');
    await page.getByRole('group',{name:'Workspace commands'}).getByRole('button',{name:/\/model/}).click();
    const model=page.getByLabel('Model ID',{exact:true});
    await model.waitFor();
    const draft='fixture-model-draft';
    await model.fill(draft);await model.evaluate(el=>el.setSelectionRange(2,5));
    await settle(page);
    const before=await snapshot(model);
    assert(before.focused&&before.visible&&before.hit&&before.scrollY>300,'Positive control: focused deep field genuinely visible before reflow');
    await page.setViewportSize(to);await settle(page);
    const after=await snapshot(model);
    assert(after.focused&&after.visible&&after.hit,JSON.stringify({from,to,before,after}));
    assert.equal(after.value,draft);assert.deepEqual(after.selection,[2,5]);
    assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
    if(screenshots)await page.screenshot({path:join(screenshots,'focused-field-'+from.width+'-to-'+to.width+'.png'),animations:'disabled'});
    // Deliberately browse the top of settings while the model field still owns
    // focus. A real wheel scroll, not a source/API simulation, is the negative.
    await page.mouse.move(200,150);await page.mouse.wheel(0,-6000);
    await page.waitForFunction(()=>scrollY<100);
    await settle(page);
    const away=await snapshot(model);
    assert(away.focused&&!away.visible,'Negative control: user deliberately scrolled the focused field out of view');
    await page.setViewportSize(from);await settle(page);
    const stillAway=await snapshot(model);
    assert(stillAway.focused&&!stillAway.visible&&stillAway.scrollY<100,'Resize must not jump back to the deliberately hidden focus');
    assert.equal(stillAway.value,draft);assert.deepEqual(stillAway.selection,[2,5]);
    assert.deepEqual(writes,[],'Local commands and resize do not save or send');
    assert.deepEqual(await readFile(manifest),unchanged);
    // Genuine logout while the settings page is open; a later resize may not
    // restore focus/scroll into a hidden or inaccessible old editor.
    await page.evaluate(async()=>{await fetch('/logout',{method:'POST'});});
    await page.locator('#workspace-configuration').waitFor({state:'hidden'});
    await page.setViewportSize(to);await settle(page);
    assert.notEqual(await page.evaluate(()=>document.activeElement?.getAttribute('data-configuration-session-default')),'model');
    assert.equal(await model.isVisible(),false);
    await context.close();
  }
  assert.deepEqual(await readFile(manifest),unchanged);
  console.log('Actual Configuration field reflow: 411↔749 and desktop↔411 directions preserve a previously visible focused draft/selection and hit-tested field; deliberate scroll, no write and access-loss negative controls passed.');
}finally{await browser?.close();await stop();await rm(root,{recursive:true,force:true});}
