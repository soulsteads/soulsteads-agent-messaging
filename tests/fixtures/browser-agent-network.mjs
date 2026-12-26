// Run against a binary built with --features agent-network.
import assert from 'node:assert/strict';
import {execFileSync,spawn} from 'node:child_process';
import {once} from 'node:events';
import {mkdtemp,mkdir,readFile,realpath,rm,writeFile} from 'node:fs/promises';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

const modulePath=process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
const {chromium}=await import(modulePath ? pathToFileURL(resolve(modulePath)).href : 'playwright');
const binary=await realpath(process.argv[2]??'target/debug/soulsteads-messaging');
const acp=await realpath(process.argv[3]??'target/debug/acp-fixture');
const root=await realpath(await mkdtemp(join(tmpdir(),'workspace-network-browser-')));
const manifest=join(root,'gateway.json');
const socket=createServer();
socket.listen(0,'127.0.0.1');
await once(socket,'listening');
const origin='http://127.0.0.1:'+socket.address().port;
await new Promise(done=>socket.close(done));
let child,browser,log;
async function halt(){
  if(!child||child.exitCode!==null||child.signalCode!==null)return;
  const exited=once(child,'exit');
  child.kill('SIGTERM');
  const deadline=setTimeout(()=>child.kill('SIGKILL'),4000);
  try{await exited;}finally{clearTimeout(deadline);}
}
async function boot(accessKey,viewport){
  child=spawn(binary,['--serve','--config',manifest],{cwd:root,env:{},stdio:['ignore','ignore','pipe']});
  log='';
  child.stderr.on('data',data=>{log=(log+data).slice(-1500);});
  const context=await browser.newContext({baseURL:origin,viewport});
  let ready=false;
  for(let i=0;i<100;i++){
    assert.equal(child.exitCode,null,log);
    try{if((await context.request.get('/login',{timeout:250})).ok()){ready=true;break;}}catch{}
    await new Promise(done=>setTimeout(done,40));
  }
  assert.equal(ready,true,log);
  const page=await context.newPage();
  await page.goto('/');
  await page.getByLabel('Workspace access key').fill(accessKey);
  const signed=page.waitForResponse(response=>response.request().method()==='POST'&&new URL(response.url()).pathname==='/login');
  await page.getByRole('button',{name:'Sign in',exact:true}).click();
  assert.equal((await signed).status(),303);
  return {context,page};
}
try{
  for(const dir of ['agents','agents/build','agents/review','workspace'])
    await mkdir(join(root,dir),{mode:0o700});
  const config={rateLimitSeconds:0,acp:{command:acp,args:['--echo-prompt']}};
  await writeFile(manifest,JSON.stringify({
    stateDir:join(root,'agents'),
    agents:['build','review'].map(id=>({id,config})),
    privateWorkspace:{directory:join(root,'workspace'),owner:'fixture-owner',origin,browserLogin:true,agents:['build','review']},
  }),{mode:0o600});
  const key=execFileSync(binary,['workspace','issue-key','--directory',join(root,'workspace')],{cwd:root,env:{}}).toString().trim();
  browser=await chromium.launch(process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE ? {executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE} : {});
  const desktop=await boot(key,{width:1280,height:800});
  const page=desktop.page;
  for(const agent of ['build','review']){
    const button=page.getByRole('button',{name:agent,exact:true});
    await button.click();
    await page.getByRole('heading',{name:agent,exact:true}).waitFor();
    await page.getByLabel('Message',{exact:true}).fill('Attach '+agent);
    await page.locator('#send').click();
    await page.locator('.chat-agent').getByText('Attach '+agent+' via').waitFor();
  }
  await page.getByRole('button',{name:'Configuration',exact:true}).click();
  await page.getByLabel('Enable Agent Network after restart').check();
  await page.getByLabel('Include build (opencode)',{exact:true}).check();
  await page.getByLabel('Include review (opencode)',{exact:true}).check();
  await page.getByLabel(/Allow requests to review from/).selectOption('build');
  const form=page.locator('form').filter({has:page.getByLabel('Enable Agent Network after restart')});
  const saved=page.waitForResponse(response=>response.request().method()==='PATCH'&&new URL(response.url()).pathname==='/api/configuration');
  await form.getByRole('button',{name:'Save Agent Network changes',exact:true}).click();
  assert.equal((await saved).status(),200);
  await form.getByText('Saved. Restart the service to apply.').waitFor();
  const stored=JSON.parse(await readFile(manifest,'utf8')).privateWorkspace.agentNetwork;
  assert.equal(stored.enabled,true);
  assert.deepEqual(stored.peers.map(peer=>[peer.agent,peer.allowedSenders]),[['build',[]],['review',['build']]]);
  assert.ok(stored.peers.every(peer=>/^[a-f0-9-]{36}$/.test(peer.conversation)));
  await desktop.context.close();
  await halt();
  const mobile=await boot(key,{width:390,height:844});
  await mobile.page.getByRole('button',{name:'Configuration',exact:true}).click();
  assert.equal(await mobile.page.getByLabel('Enable Agent Network after restart').isChecked(),true);
  assert.deepEqual(await mobile.page.getByLabel(/Allow requests to review from/).evaluate(el=>[...el.selectedOptions].map(o=>o.value)),['build']);
  assert.equal(await mobile.page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
  console.log('Workspace Agent Network: desktop setup, scoped allowlist save and mobile restart persistence passed.');
}finally{
  if(browser)await browser.close();
  await halt();
  await rm(root,{recursive:true,force:true});
}
