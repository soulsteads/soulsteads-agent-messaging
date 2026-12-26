import assert from 'node:assert/strict';
import {execFileSync,spawn} from 'node:child_process';
import {once} from 'node:events';
import {chmod,copyFile,mkdtemp,mkdir,readFile,readdir,realpath,rm,writeFile,stat} from 'node:fs/promises';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {fileURLToPath,pathToFileURL} from 'node:url';
import {randomBytes,createHash} from 'node:crypto';
const here=fileURLToPath(new URL('.',import.meta.url));
const fixtures=here;
const {chromium}=await import(pathToFileURL(resolve(process.env.SOULSTEADS_PLAYWRIGHT_MODULE)).href);
const binary=await realpath(process.argv[2]??'target/debug/soulsteads-messaging'),harness=await realpath(process.argv[3]),failure=process.argv[4];assert.ok(['key','model'].includes(failure));assert.equal(execFileSync(harness,['--version'],{encoding:'utf8'}).trim(),'soulsteads-harness 0.3.0');
const root=await realpath(await mkdtemp(join(tmpdir(),'messaging-first-reply-app-')));const setup=join(root,'prepared'),manifest=join(setup,'workspace.json'),workspace=join(setup,'workspace');
const binDir=join(root,'bin'),native=join(binDir,'soulsteads-harness'),audit=join(root,'audit');const env={PATH:binDir,HOME:root};
const appAudit=join(root,'app-audit'),appSend=join(root,'app-send');
const appToken='synthetic-mattermost-first-reply',channel='bbbbbbbbbbbbbbbbbbbbbbbbbb',user='cccccccccccccccccccccccccc';
const password='Disposable failed model '+randomBytes(16).toString('hex');const key=failure==='key'?'synthetic-wrong-model-key':'synthetic-correct-model-key';const model=failure==='model'?'qa-wrong-model':'qa-correct-model';const capture=process.env.SOULSTEADS_CONFIGURATION_SCREENSHOT_DIR;
const reservation=createServer();reservation.listen(0,'127.0.0.1');await once(reservation,'listening');const port=reservation.address().port,origin='http://127.0.0.1:'+port;await new Promise(ok=>reservation.close(ok));
const delay=ms=>new Promise(ok=>setTimeout(ok,ms));let browser,child,provider,app;
async function halt(proc){if(!proc||proc.exitCode!==null||proc.signalCode!==null)return;const done=once(proc,'exit');proc.kill('SIGTERM');const timer=setTimeout(()=>proc.kill('SIGKILL'),5000);try{await done}finally{clearTimeout(timer)}}
async function start(){child=spawn(binary,['--serve','--config',manifest],{cwd:setup,env,stdio:['ignore','ignore','pipe']});child.stderr.resume();for(let i=0;i<100;i++){assert.equal(child.exitCode,null);try{if((await fetch(origin+'/login',{redirect:'manual'})).ok)return}catch{}await delay(60)}assert.fail('Workspace failed to start')}
async function visit(){const context=await browser.newContext({baseURL:origin,viewport:{width:411,height:814}});await context.route('**/*',route=>new URL(route.request().url()).origin===origin?route.continue():route.abort());const page=await context.newPage();page.setDefaultTimeout(10000);const errors=[];page.on('pageerror',err=>errors.push(err.message));await page.goto('/');return {context,page,errors}}
async function login(view){await view.page.getByLabel('Username',{exact:true}).fill('fixture-owner');await view.page.getByLabel('Password',{exact:true}).fill(password);const response=view.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/owner/login');await view.page.getByRole('button',{name:'Sign in',exact:true}).click();assert.equal((await response).status(),303);await view.page.getByRole('button',{name:'Sign out',exact:true}).waitFor()}
async function get(page,path){const result=await page.evaluate(async path=>{const r=await fetch(path,{credentials:'same-origin'});return {status:r.status,text:await r.text()}},path);assert.equal(result.status,200);assert.ok(!result.text.includes('synthetic-wrong-model-key')&&!result.text.includes('synthetic-correct-model-key')&&!result.text.includes(appToken));return JSON.parse(result.text)}
async function request(page,method,path,data){const response=await page.evaluate(async({method,path,data})=>{const r=await fetch(path,{method,credentials:'same-origin',headers:{'Content-Type':'application/json'},body:JSON.stringify(data)});return{status:r.status,text:await r.text()}},{method,path,data});assert.ok(!response.text.includes('synthetic-wrong-model-key')&&!response.text.includes('synthetic-correct-model-key')&&!response.text.includes(appToken));return response;}
async function treeDigest(root){const rows=[];async function visit(dir,prefix=''){for(const entry of (await readdir(dir,{withFileTypes:true})).sort((a,b)=>a.name.localeCompare(b.name))){const child=join(dir,entry.name),name=prefix+entry.name;if(entry.isDirectory()){await visit(child,name+'/');}else if(entry.isFile()){rows.push([name,createHash('sha256').update(await readFile(child)).digest('hex')]);}else assert.fail('Unexpected native state entry');}}await visit(root);return rows;}
async function shot(page,name){
  if(!capture)return;
  await mkdir(capture,{recursive:true});
  const target=name.startsWith('guide-') ? guide(page)
    : config(page).locator('.connector-card').filter({has:page.getByRole('heading',{name:'Mattermost',exact:true})});
  await target.screenshot({path:join(capture,'first-reply-'+failure+'-'+name+'.png'),animations:'disabled'});
}
const selection=cfg=>cfg.agents[0].backends.find(b=>b.id==='soulsteads');
const mattermost=cfg=>cfg.agents[0].connectors.find(c=>c.id==='mattermost');
const enabled=c=>c.fields.find(f=>f.key==='enabled').value;
const guide=page=>page.getByRole('region',{name:'Set up this agent'});
const config=page=>page.locator('#workspace-configuration');
async function auditRows(path){try{return (await readFile(path,'utf8')).trim().split('\n').filter(Boolean)}catch(e){if(e.code==='ENOENT')return [];throw e;}}
async function waitForAudit(path,label){for(let i=0;i<150;i++){if((await auditRows(path)).includes(label))return;await delay(100)}assert.fail('Missing controlled fixture '+label)}
async function openConfiguration(page){await page.getByRole('button',{name:'Configuration',exact:true}).click();await guide(page).waitFor();await page.waitForFunction(()=>document.querySelector('#configuration-fields')?.getAttribute('aria-busy')==='false');}
async function openApp(page){await config(page).getByRole('button',{name:'Configure Mattermost',exact:true}).click();await config(page).getByRole('heading',{name:'Mattermost',exact:true}).waitFor();}
async function identity(page){
  const credentials=config(page).locator('.connector-credential-setup');
  const response=page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/api/configuration/test-credentials');
  await credentials.getByRole('button',{name:'Check saved authentication',exact:true}).click();const res=await response;assert.equal(res.status(),200);
  const result=await res.json();assert.equal(result.status,'authenticated');assert.equal(result.consumerStarted,false);
  await credentials.getByText('Authenticated · saved credential verified',{exact:true}).waitFor();
}
async function modelCard(page){await guide(page).getByRole('button',{name:'Review model and endpoint',exact:true}).click();const card=page.locator('#setup-profile-title').locator('..');await card.getByRole('heading',{name:'Model and endpoint',exact:true}).waitFor();return card;}
try{
 await mkdir(binDir,{mode:0o700});await copyFile(harness,native);await chmod(native,0o700);
 provider=spawn('python3',[join(here,'harness_model_recovery_provider.py'),audit],{stdio:['ignore','pipe','ignore']});const [line]=await once(provider.stdout,'data');const providerPort=Number(String(line).trim());assert.ok(Number.isInteger(providerPort)&&providerPort>0);env.HARNESS_BASE_URL='http://127.0.0.1:'+providerPort+'/v1';
 execFileSync(binary,['workspace','setup','--prepare','--setup-only','--directory',setup,'--port',String(port)],{env,cwd:root,stdio:['ignore','pipe','pipe']});
 const code=execFileSync('python3',[join(fixtures,'workspace-owner-enrollment-pty.py'),binary,workspace],{encoding:'utf8',stdio:['ignore','pipe','ignore']}).trim();
 app=spawn('python3',[join(here,'mattermost_first_reply_fixture.py'),appAudit,appSend],{stdio:['ignore','pipe','ignore']});const [appLine]=await once(app.stdout,'data');const appPort=Number(String(appLine).trim());assert.ok(Number.isInteger(appPort)&&appPort>0);
 await start();browser=await chromium.launch({executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,chromiumSandbox:true});
 const first=await visit();await first.page.getByLabel('One-time enrollment code',{exact:true}).fill(code);await first.page.getByLabel('Username',{exact:true}).fill('fixture-owner');await first.page.getByLabel('Password',{exact:true}).fill(password);
 const enrolled=first.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/owner/enroll');await first.page.getByRole('button',{name:'Create account',exact:true}).click();assert.equal((await enrolled).status(),303);await delay(550);await login(first);
 await first.page.getByRole('button',{name:'Continue setup',exact:true}).click();const panel=first.page.locator('#workspace-configuration');await panel.getByRole('combobox',{name:'Backend for your first agent',exact:true}).selectOption('soulsteads');await panel.getByLabel('Model ID',{exact:true}).fill(model);await panel.getByRole('combobox',{name:'Model API key',exact:true}).selectOption('provided');await panel.getByLabel('API key',{exact:true}).fill(key);
 const saved=first.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/api/configuration/complete-setup');await panel.getByRole('button',{name:'Save backend and continue',exact:true}).click();assert.equal((await saved).status(),200);await panel.getByRole('heading',{name:'Backend saved · restart required',exact:true}).waitFor();await first.context.close();await halt(child);
 // Host explicitly admits only this local test server and user/channel.
 const reviewed=JSON.parse(await readFile(manifest));reviewed.agents[0].config.mattermost={enabled:false,url:'http://127.0.0.1:'+appPort,allowedUsers:[user],allowedChannels:[channel]};await writeFile(manifest,JSON.stringify(reviewed),{mode:0o600});await start();
 const active=await visit();await login(active);
 await openConfiguration(active.page);
 const stepNames=await guide(active.page).locator('ol h4').allTextContents();
 assert.deepEqual(stepNames.slice(-2),['Get your first Workspace reply','Enable chat apps after your first reply (optional)']);
 await guide(active.page).getByText(/Keep chat apps off until your Workspace model replies/).waitFor();
 await shot(active.page,'guide-before-reply');
 await openApp(active.page);
 const credentials=config(active.page).locator('.connector-credential-setup');
 await credentials.getByText(/Authentication does not start the connection or prove message delivery/).waitFor();
 await credentials.getByLabel('Bot token',{exact:true}).fill(appToken);
 const stagedToken=active.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/api/configuration/stage-credentials');
 await credentials.getByRole('button',{name:'Save credentials',exact:true}).click();const tokenResponse=await stagedToken;assert.equal(tokenResponse.status(),200);assert.ok(!(await tokenResponse.text()).includes(appToken));
 assert.equal(await credentials.getByLabel('Bot token',{exact:true}).inputValue(),'');
 assert.deepEqual(await auditRows(appAudit),[]);
 await identity(active.page);
 let cfg=await get(active.page,'/api/configuration');assert.equal(enabled(mattermost(cfg)),false);assert.equal(mattermost(cfg).credentialAuthentication,'authenticated');assert.equal(mattermost(cfg).liveStatus.connectionVerified,false);
 assert.deepEqual(await auditRows(appAudit),['identity']);
 await config(active.page).getByRole('button',{name:/All connectors/}).click();
 await guide(active.page).getByRole('button',{name:'Return to chat',exact:true}).click();
 const message=active.page.getByRole('textbox',{name:'Message',exact:true});await message.fill('Controlled first model reply');await active.page.getByRole('button',{name:'Send message'}).click();let chat;
 for(let i=0;i<100;i++){chat=await get(active.page,'/api/agents/local/chat');if(chat.turns?.length&&!['running','queued','pending'].includes(chat.turns.at(-1).state))break;await delay(150)}
 assert.ok(chat.turns?.length);assert.notEqual(chat.turns.at(-1).state,'completed');
 const observed=(await auditRows(audit))[0];assert.equal(observed,failure==='key'?'credential_refused':'model_not_found');
 assert.deepEqual(await auditRows(appAudit),['identity']);
 await active.page.getByText('Model reply interrupted. Open Configuration → Model and endpoint → Correct model or API key to review your saved settings.',{exact:true}).waitFor();
 const oldProfile=JSON.parse(await readFile(manifest)).agents[0].config.acp.backends.soulsteads;
 const oldToml=await readFile(oldProfile.args[1]),oldHome=oldProfile.args[3];
 await active.page.getByRole('button',{name:'Review model settings',exact:true}).click();
 let card=active.page.locator('#setup-profile-title').locator('..');await card.getByText('Model reply not verified this run',{exact:true}).waitFor();
 cfg=await get(active.page,'/api/configuration');assert.equal(selection(cfg).modelReplacement.available,true);assert.equal(enabled(mattermost(cfg)),false);
 await card.getByRole('button',{name:'Correct model or API key',exact:true}).click();
 await card.getByLabel('New model ID',{exact:true}).fill('qa-correct-model');await card.getByRole('combobox',{name:'New model API key',exact:true}).selectOption('provided');await card.getByLabel('New API key',{exact:true}).fill('synthetic-correct-model-key');
 await card.getByRole('checkbox',{name:'I understand that I must restart and start a new chat. Existing history is retained.'}).check();
 const corrected=active.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/api/configuration/model-replacement');
 await card.getByRole('button',{name:'Save replacement profile',exact:true}).click();const correctionResponse=await corrected;assert.equal(correctionResponse.status(),200);assert.ok(!(await correctionResponse.text()).includes('synthetic-correct-model-key')&&!(await correctionResponse.text()).includes(appToken));
 await card.getByRole('heading',{name:'Replacement saved · restart required',exact:true}).waitFor();
 const savedManifest=JSON.parse(await readFile(manifest));assert.equal(savedManifest.agents[0].config.mattermost.enabled,false);assert.equal(savedManifest.agents[0].config.mattermost.token,appToken);
 assert.deepEqual(await auditRows(appAudit),['identity']);assert.deepEqual(await auditRows(audit),[observed]);
 assert.deepEqual(active.errors,[]);await active.context.close();await halt(child);const oldState=await treeDigest(oldHome);await start();
 const ready=await visit();await login(ready);let old=await get(ready.page,'/api/agents/local/chat');assert.equal(old.id,chat.id);assert.deepEqual(old.turns,chat.turns);assert.equal(old.executionContext.modelProfileRequiresNewChat,true);
 assert.equal((await request(ready.page,'POST','/api/agents/local/chat/turns',{text:'must not dispatch old chat',revision:old.revision})).status,424);assert.deepEqual(await auditRows(audit),[observed]);
 // Enter configuration before the first good reply. Re-entry after chat must
 // refresh the verified model observation even when the manifest did not change.
 await openConfiguration(ready.page);await guide(ready.page).getByText(/Keep chat apps off until your Workspace model replies/).waitFor();
 await guide(ready.page).getByRole('button',{name:'Return to chat',exact:true}).click();
 await ready.page.getByRole('button',{name:'Start new model chat',exact:true}).click();await ready.page.getByRole('button',{name:'Start new chat',exact:true}).click();
 await ready.page.waitForFunction(async oldId=>{const r=await fetch('/api/agents/local/chat',{credentials:'same-origin'});const row=await r.json();return row.id&&row.id!==oldId&&row.turns?.length===0;},old.id);
 await ready.page.getByRole('textbox',{name:'Message',exact:true}).fill('Corrected Workspace model reply');
 await ready.page.getByRole('button',{name:'Send message'}).click();await ready.page.locator('#transcript').getByText('Corrected model fixture reply',{exact:true}).waitFor({timeout:25000});
 const archived=await get(ready.page,'/api/conversations/'+old.id);assert.equal(archived.archived,true);assert.deepEqual(archived.turns,old.turns);
 const archivePage=await ready.context.newPage();
 await archivePage.goto('/#chat-'+old.id);
 await archivePage.waitForFunction(()=>document.getElementById('detail-hint')?.textContent.includes('Read-only history'));
 await archivePage.locator('#transcript').getByText('Controlled first model reply',{exact:true}).waitFor();
 assert.equal(await archivePage.getByRole('textbox',{name:'Message',exact:true}).isVisible(),false);
 await archivePage.close();assert.deepEqual(await auditRows(audit),[observed,'ok']);
 assert.deepEqual(await treeDigest(oldHome),oldState);assert.deepEqual(await readFile(oldProfile.args[1]),oldToml);
 await ready.page.waitForFunction(async()=>{const r=await fetch('/api/configuration',{credentials:'same-origin'});const c=await r.json();return c.agents?.[0]?.backends?.find(b=>b.id==='soulsteads')?.modelReplyVerifiedThisRun===true;});
 await openConfiguration(ready.page);await guide(ready.page).getByText(/A Workspace model reply succeeded this run/).waitFor();await shot(ready.page,'guide-model-verified');
 cfg=await get(ready.page,'/api/configuration');assert.equal(selection(cfg).modelReplyVerifiedThisRun,true);const previousOffer=selection(cfg).modelReplacement.selection;
 assert.equal(enabled(mattermost(cfg)),false);assert.equal(mattermost(cfg).credentialConfigured,true);assert.equal(mattermost(cfg).liveStatus.connectionVerified,false);
 await openApp(ready.page);await identity(ready.page);assert.deepEqual(await auditRows(appAudit),['identity','identity']);
 const enable=config(ready.page).getByLabel('Enabled',{exact:true});await enable.check();
 const enabledSave=ready.page.waitForResponse(r=>r.request().method()==='PATCH'&&new URL(r.url()).pathname==='/api/configuration');
 await enable.locator('xpath=ancestor::form').getByRole('button',{name:'Save Mattermost changes for local',exact:true}).click();assert.equal((await enabledSave).status(),200);
 await config(ready.page).getByRole('button',{name:/All connectors/}).click();
 const appCard=config(ready.page).locator('.connector-card').filter({has:ready.page.getByRole('heading',{name:'Mattermost',exact:true})});
 assert.match(await appCard.innerText(),/Saved: Enabled · Live: Not running/);
 cfg=await get(ready.page,'/api/configuration');assert.equal(selection(cfg).modelReplacement.available,false);
 await guide(ready.page).getByText(/1 enabled in saved settings; 0 have a recent connection observation/).waitFor();await shot(ready.page,'app-staged-not-running');
 card=await modelCard(ready.page);await card.getByText(/Model replacement is host-managed while external chat apps, Agent Network/).waitFor();assert.equal(await card.getByRole('button',{name:'Correct model or API key',exact:true}).count(),0);
 assert.equal((await request(ready.page,'POST','/api/configuration/model-replacement',{agent:'local',revision:cfg.revision,selection:previousOffer,harness:{kind:'openai-compat',model:'qa-correct-model',authentication:'none'},confirmed:true})).status,422);
 assert.deepEqual(await auditRows(appAudit),['identity','identity']);assert.deepEqual(await auditRows(audit),[observed,'ok']);
 assert.deepEqual(ready.errors,[]);await ready.context.close();await halt(child);await start();
 const connected=await visit();await login(connected);await openConfiguration(connected.page);
 await waitForAudit(appAudit,'socket_authenticated');
 await connected.page.waitForFunction(async()=>{const r=await fetch('/api/configuration',{credentials:'same-origin'});const cfg=await r.json();return cfg.agents?.[0]?.connectors?.find(c=>c.id==='mattermost')?.liveStatus?.connectionVerified===true;});
 cfg=await get(connected.page,'/api/configuration');assert.equal(enabled(mattermost(cfg)),true);assert.equal(mattermost(cfg).liveStatus.connectionVerified,true);assert.equal(selection(cfg).modelReplyVerifiedThisRun,false);
 assert.ok(!(await auditRows(appAudit)).includes('delivered'));assert.deepEqual(await auditRows(audit),[observed,'ok']);
 await config(connected.page).locator('.connector-card').filter({has:connected.page.getByRole('heading',{name:'Mattermost',exact:true})}).getByText(/Live: Connected/).waitFor();await shot(connected.page,'app-connection-verified');
 await writeFile(appSend,'send one controlled message',{mode:0o600});await waitForAudit(appAudit,'delivered');
 assert.deepEqual(await auditRows(audit),[observed,'ok','ok']);
 assert.equal((await auditRows(appAudit)).filter(x=>x==='delivered').length,1);
 assert.ok(!(await auditRows(appAudit)).includes('unexpected_post'));
 const preserved=await get(connected.page,'/api/conversations/'+old.id);assert.deepEqual(preserved.turns,old.turns);
 assert.deepEqual(connected.errors,[]);await connected.context.close();
 console.log('ACTUAL '+failure+' first reply before app: disabled credential identity verified, model corrected, old chat retained, fresh Workspace reply, explicit app enable/restart, local Mattermost socket authentication then separate delivered test message passed.');
}catch(error){
 console.error('Controlled outcomes:',JSON.stringify({model:await auditRows(audit),mattermost:await auditRows(appAudit)}));
 throw error;
}finally{if(browser)await browser.close();await halt(child);await halt(provider);await halt(app);await rm(root,{recursive:true,force:true})}
