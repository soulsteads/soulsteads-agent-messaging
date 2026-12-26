// Actual pending synthetic ACP permission while the owner edits deep model settings.
// No external provider, connector account, automatic decision, or host command.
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
const root=await realpath(await mkdtemp(join(tmpdir(),'config-approval-')));
const state=join(root,'agents'),workspace=join(root,'work'),manifest=join(root,'gateway.json');
const socket=createServer().listen(0,'127.0.0.1');
await once(socket,'listening');
const origin='http://127.0.0.1:'+socket.address().port;
await new Promise(ok=>socket.close(ok));
let browser,child;
async function stop(){
  if(child?.exitCode===null&&child?.signalCode===null){
    const ended=once(child,'exit');child.kill('SIGTERM');
    const force=setTimeout(()=>child.kill('SIGKILL'),4000);
    try{await ended;}finally{clearTimeout(force);}
  }
}
async function choose(page,id){
  const menu=page.getByRole('button',{name:'Agents',exact:true});
  const item=page.locator('#agents button[data-agent="'+id+'"]');
  await menu.waitFor({state:'visible'});await item.waitFor({state:'attached'});
  if(!await item.isVisible())await menu.click();
  await item.click();await page.locator('#detail-heading').filter({hasText:id}).waitFor();
}
async function login(key,viewport,agent){
  const context=await browser.newContext({baseURL:origin,viewport});
  await context.route('**/*',route=>new URL(route.request().url()).origin===origin?route.continue():route.abort());
  const page=await context.newPage();
  await page.goto('/login');await page.getByLabel('Workspace access key').fill(key);
  await page.getByRole('button',{name:'Sign in',exact:true}).click();
  await choose(page,agent);return {context,page};
}
async function model(page){
  await page.getByLabel('Message',{exact:true}).fill('/mod');
  await page.getByRole('group',{name:'Workspace commands'}).getByRole('button',{name:/\/model/}).click();
  const input=page.getByLabel('Model ID',{exact:true});await input.waitFor();
  assert(await input.evaluate(el=>el===document.activeElement));
  return input;
}
async function hit(locator){
  return locator.evaluate(el=>{
    const rect=el.getBoundingClientRect(),view=window.visualViewport;
    const left=view?.offsetLeft??0,top=view?.offsetTop??0;
    const inView=rect.width>0&&rect.height>0&&rect.left>=left-1&&rect.right<=left+(view?.width??innerWidth)+1
      &&rect.top>=top-1&&rect.bottom<=top+(view?.height??innerHeight)+1;
    const at=inView&&document.elementFromPoint(rect.x+rect.width/2,rect.y+rect.height/2);
    return {inView,hit:Boolean(at&&el.contains(at))};
  });
}
const chat=page=>page.evaluate(async()=>{
  const response=await fetch('/api/agents/operations/chat');
  if(!response.ok)throw Error('Approval chat read '+response.status);
  return response.json();
});
try{
  for(const path of [state,join(state,'research'),join(state,'operations'),workspace])await mkdir(path,{mode:0o700});
  await writeFile(manifest,JSON.stringify({stateDir:state,agents:[
    {id:'research',config:{rateLimitSeconds:0,acp:{command:fixture,args:['--echo-prompt']}}},
    {id:'operations',config:{rateLimitSeconds:0,acp:{command:fixture,args:[]},toolMessages:{mode:'events',showArguments:true,showOutputFor:['bash']}}}
  ],privateWorkspace:{directory:workspace,owner:'fixture-owner',origin,browserLogin:true,agents:['research','operations'],toolApprovals:true}}),{mode:0o600});
  const key=execFileSync(binary,['workspace','issue-key','--directory',workspace],{cwd:root,env:{}}).toString().trim();
  child=spawn(binary,['--serve','--config',manifest],{cwd:root,env:{},stdio:['ignore','ignore','ignore']});
  for(let i=0;i<200;i++){
    assert.equal(child.exitCode,null);
    if(await fetch(origin+'/login').then(x=>x.ok).catch(()=>false))break;
    await new Promise(ok=>setTimeout(ok,50));
    if(i===199)assert.fail('No readiness');
  }
  browser=await chromium.launch({executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,chromiumSandbox:true});
  const views=[];
  for(const viewport of [{width:411,height:814},{width:749,height:654},{width:1280,height:820}]){
    const view=await login(key,viewport,'research');
    const input=await model(view.page);
    const draft='fixture-model-'+viewport.width;
    await input.fill(draft);
    await input.evaluate(el=>el.setSelectionRange(2,5));
    const before=await view.page.evaluate(()=>({scrollY,focus:document.activeElement?.getAttribute('data-configuration-session-default')}));
    assert(before.scrollY>300,'Editing a model far below the header is the positive control');
    assert.deepEqual(await hit(view.page.locator('#configuration-back')),{inView:true,hit:true});
    assert.deepEqual(await hit(input),{inView:true,hit:true});
    assert.equal(await view.page.locator('#configuration-attention').isVisible(),false);
    views.push({...view,viewport,input,draft,before});
  }
  const unchanged=await readFile(manifest);
  const other=await login(key,{width:1280,height:800},'operations');
  await other.page.getByLabel('Message',{exact:true}).fill('workspace-approval');
  await other.page.getByRole('button',{name:'Send message',exact:true}).click();
  const deny=other.page.getByRole('button',{name:'Deny: Run fixture command',exact:true});
  await deny.waitFor();
  const pending=await chat(other.page);
  assert.equal(pending.progress.approvals.length,1);
  const screenshots=process.env.SOULSTEADS_CONFIGURATION_ATTENTION_SCREENSHOT_DIR;
  if(screenshots)await mkdir(screenshots,{recursive:true});
  for(const view of views){
    const {page,input,draft,before,viewport}=view;
    const review=page.getByRole('button',{name:'Review 1 approval',exact:true});
    await review.waitFor();
    assert.equal(await review.count(),1,'One visible review affordance');
    assert.equal(await page.locator('#configuration-attention-text').textContent(),'1 approval needs your decision in chats. The agent is waiting.');
    assert.deepEqual(await hit(review),{inView:true,hit:true});
    assert.deepEqual(await hit(page.locator('#configuration-back')),{inView:true,hit:true});
    assert.equal(await page.getByRole('button',{name:/Approve once/}).count(),0,'No duplicated or automatic approval controls');
    assert.equal(await input.inputValue(),draft);
    assert.deepEqual(await input.evaluate(el=>[el===document.activeElement,el.selectionStart,el.selectionEnd]),[true,2,5]);
    assert.ok(Math.abs(await page.evaluate(()=>scrollY)-before.scrollY)<=1,'Attention must not scroll the form');
    assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
    if(screenshots)await page.screenshot({path:join(screenshots,'configuration-attention-'+viewport.width+'.png'),animations:'disabled'});
  }
  assert.deepEqual(await readFile(manifest),unchanged,'No automatic save');
  assert.equal((await chat(other.page)).progress.approvals.length,1,'No automatic decision');
  // In-flight explicit save retains the existing Back gating for both navigation
  // buttons. Hold and refuse this fixture request before it reaches the service.
  const desktop=views[2];
  let captured,release;
  const started=new Promise(ok=>captured=ok),held=new Promise(ok=>release=ok);
  await desktop.page.route('**/api/configuration',async route=>{
    if(route.request().method()!=='PATCH')return route.fallback();
    captured();await held;await route.fulfill({status:503,body:'Disposable test failure'});
  },{times:1});
  const modelSave=desktop.page.getByRole('button',{name:'Save OpenCode session defaults for research',exact:true});
  await modelSave.click();
  await started;
  try{
    assert(await desktop.page.locator('#configuration-back').isDisabled());
    assert(await desktop.page.getByRole('button',{name:'Review 1 approval',exact:true}).isDisabled());
    assert.equal((await chat(other.page)).progress.approvals.length,1);
  }finally{release();}
  await desktop.page.getByText(/Could not save.*Your edits are still here/).waitFor();
  assert(await desktop.page.getByRole('button',{name:'Review 1 approval',exact:true}).isEnabled());
  assert.equal(await desktop.input.inputValue(),desktop.draft);
  assert.deepEqual(await readFile(manifest),unchanged);
  // Clicking review returns to chats, not an approval operation, and the
  // unsaved draft returns when the owner revisits the same model form.
  const mobile=views[0];
  await mobile.page.getByRole('button',{name:'Review 1 approval',exact:true}).click();
  await mobile.page.locator('#workspace-configuration').waitFor({state:'hidden'});
  assert.equal((await chat(other.page)).progress.approvals.length,1);
  const restored=await model(mobile.page);
  assert.equal(await restored.inputValue(),mobile.draft);
  // Genuine session revocation hides both controls, without restoring focus
  // into a locked chat or affecting the other signed-in owner's fixture.
  const lost=views[1];
  await lost.page.evaluate(async()=>{await fetch('/logout',{method:'POST'});});
  await lost.page.locator('#workspace-configuration').waitFor({state:'hidden'});
  assert.equal(await lost.page.locator('#configuration-back').isVisible(),false);
  assert.equal(await lost.page.getByRole('button',{name:'Review 1 approval',exact:true}).isVisible(),false);
  assert.notEqual(await lost.page.evaluate(()=>document.activeElement?.id),'message');
  assert.equal((await chat(other.page)).progress.approvals.length,1);
  // Deny the synthetic fixture request. No permission is granted.
  await deny.click();
  for(const view of [mobile,desktop]){
    await view.page.locator('#configuration-attention').waitFor({state:'hidden'});
    assert.deepEqual(await hit(view.page.locator('#configuration-back')),{inView:true,hit:true});
    assert.equal(await view.input.inputValue(),view.draft);
  }
  assert.equal((await chat(other.page)).progress?.approvals?.length??0,0);
  assert.deepEqual(await readFile(manifest),unchanged);
  console.log('Actual configuration attention: sticky Back and one pending action hit-testable at 411/749/1280, unchanged focused draft and scroll, disabled during save, safe review/deny, revocation hidden, no automatic write/decision passed.');
}finally{await browser?.close();await stop();await rm(root,{recursive:true,force:true});}
