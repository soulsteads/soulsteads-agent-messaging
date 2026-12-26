import assert from 'node:assert/strict';
import {execFileSync,spawn,spawnSync} from 'node:child_process';
import {once} from 'node:events';
import {chmod,copyFile,mkdtemp,mkdir,readFile,readdir,realpath,rm} from 'node:fs/promises';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join,resolve} from 'node:path';
import {fileURLToPath,pathToFileURL} from 'node:url';
import {randomBytes,createHash} from 'node:crypto';
const here=fileURLToPath(new URL('.',import.meta.url));
const fixtures=here;
const {chromium}=await import(pathToFileURL(resolve(process.env.SOULSTEADS_PLAYWRIGHT_MODULE)).href);
const binary=await realpath(process.argv[2]??'target/debug/soulsteads-messaging'),harness=await realpath(process.argv[3]),failure=process.argv[4],method=process.argv[5]??'web';assert.ok(['key','model'].includes(failure));assert.ok(['web','cli'].includes(method));assert.equal(execFileSync(harness,['--version'],{encoding:'utf8'}).trim(),'soulsteads-harness 0.3.0');
const root=await realpath(await mkdtemp(join(tmpdir(),'messaging-model-error-')));const setup=join(root,'prepared'),manifest=join(setup,'workspace.json'),workspace=join(setup,'workspace');
const binDir=join(root,'bin'),native=join(binDir,'soulsteads-harness'),audit=join(root,'audit');const env={PATH:binDir,HOME:root};
const password='Disposable failed model '+randomBytes(16).toString('hex');const key=failure==='key'?'synthetic-wrong-model-key':'synthetic-correct-model-key';const model=failure==='model'?'qa-wrong-model':'qa-correct-model';const capture=process.env.SOULSTEADS_CONFIGURATION_SCREENSHOT_DIR;
const reservation=createServer();reservation.listen(0,'127.0.0.1');await once(reservation,'listening');const port=reservation.address().port,origin='http://127.0.0.1:'+port;await new Promise(ok=>reservation.close(ok));
const delay=ms=>new Promise(ok=>setTimeout(ok,ms));let browser,child,provider;
async function halt(proc){if(!proc||proc.exitCode!==null||proc.signalCode!==null)return;const done=once(proc,'exit');proc.kill('SIGTERM');const timer=setTimeout(()=>proc.kill('SIGKILL'),5000);try{await done}finally{clearTimeout(timer)}}
async function start(){child=spawn(binary,['--serve','--config',manifest],{cwd:setup,env,stdio:['ignore','ignore','pipe']});child.stderr.resume();for(let i=0;i<100;i++){assert.equal(child.exitCode,null);try{if((await fetch(origin+'/login',{redirect:'manual'})).ok)return}catch{}await delay(60)}assert.fail('Workspace failed to start')}
async function visit(){const context=await browser.newContext({baseURL:origin,viewport:{width:411,height:814}});await context.route('**/*',route=>new URL(route.request().url()).origin===origin?route.continue():route.abort());const page=await context.newPage();page.setDefaultTimeout(10000);const errors=[];page.on('pageerror',err=>errors.push(err.message));await page.goto('/');return {context,page,errors}}
async function login(view){await view.page.getByLabel('Username',{exact:true}).fill('fixture-owner');await view.page.getByLabel('Password',{exact:true}).fill(password);const response=view.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/owner/login');await view.page.getByRole('button',{name:'Sign in',exact:true}).click();assert.equal((await response).status(),303);await view.page.getByRole('button',{name:'Sign out',exact:true}).waitFor()}
async function get(page,path){const result=await page.evaluate(async path=>{const r=await fetch(path,{credentials:'same-origin'});return {status:r.status,text:await r.text()}},path);assert.equal(result.status,200);assert.ok(!result.text.includes('synthetic-wrong-model-key')&&!result.text.includes('synthetic-correct-model-key'));return JSON.parse(result.text)}
async function request(page,method,path,data){const response=await page.evaluate(async({method,path,data})=>{const r=await fetch(path,{method,credentials:'same-origin',headers:{'Content-Type':'application/json'},body:JSON.stringify(data)});return{status:r.status,text:await r.text()}},{method,path,data});assert.ok(!response.text.includes('synthetic-wrong-model-key')&&!response.text.includes('synthetic-correct-model-key'));return response;}
async function treeDigest(root){const rows=[];async function visit(dir,prefix=''){for(const entry of (await readdir(dir,{withFileTypes:true})).sort((a,b)=>a.name.localeCompare(b.name))){const child=join(dir,entry.name),name=prefix+entry.name;if(entry.isDirectory()){await visit(child,name+'/');}else if(entry.isFile()){rows.push([name,createHash('sha256').update(await readFile(child)).digest('hex')]);}else assert.fail('Unexpected native state entry');}}await visit(root);return rows;}
async function shot(page,name){if(capture){await mkdir(capture,{recursive:true});await page.screenshot({path:join(capture,(method==='cli'?'cli-':'')+failure+'-'+name+'.png'),animations:'disabled'})}}
const syntheticAppToken='synthetic-private-chat-credential';
function cli(args,input){
 const result=spawnSync(binary,['--config',manifest,'workspace','configure',...args],{cwd:setup,env,encoding:'utf8',input,stdio:['pipe','pipe','pipe']});
 assert.ifError(result.error);assert.ok(!(result.stdout+result.stderr).includes('synthetic-'));return result;
}
function savedReadiness(expectedEnabled){
 const checked=cli(['status','--json']);assert.equal(checked.status,0,checked.stderr);
 const status=JSON.parse(checked.stdout),discord=status.agent.connectors.find(row=>row.id==='discord');
 assert.deepEqual(status.readiness,{defaultModel:'saved',modelReply:'not_checked_offline',externalConnectorsEnabled:expectedEnabled,generatedModelConfigured:true});
 assert.equal(status.connectionVerified,false);assert.equal(discord.enabledInConfig,expectedEnabled);assert.equal(discord.credentialConfigured,true);assert.equal(discord.setupConfigured,true);assert.equal(discord.connectionVerified,false);assert.equal(discord.liveStatus.state,'not_checked');
 assert.equal(status.generatedModelReplacementSupported,expectedEnabled?undefined:true);
 const text=cli(['status']);assert.equal(text.status,0,text.stderr);assert.match(text.stdout,/actual model reply not checked offline/);assert.match(text.stdout,/get a real reply in Private Workspace/);assert.match(text.stdout,/credentials configured; authentication not checked offline/);
 if(expectedEnabled)assert.match(text.stdout,/Generated model correction is host managed while an external connector is enabled/);
}
try{
 await mkdir(binDir,{mode:0o700});await copyFile(harness,native);await chmod(native,0o700);
 provider=spawn('python3',[join(here,'harness_model_recovery_provider.py'),audit],{stdio:['ignore','pipe','ignore']});const [line]=await once(provider.stdout,'data');const providerPort=Number(String(line).trim());assert.ok(Number.isInteger(providerPort)&&providerPort>0);env.HARNESS_BASE_URL='http://127.0.0.1:'+providerPort+'/v1';
 execFileSync(binary,['workspace','setup','--prepare','--setup-only','--directory',setup,'--port',String(port)],{env,cwd:root,stdio:['ignore','pipe','pipe']});
 const code=execFileSync('python3',[join(fixtures,'workspace-owner-enrollment-pty.py'),binary,workspace],{encoding:'utf8',stdio:['ignore','pipe','ignore']}).trim();
 await start();browser=await chromium.launch({executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,chromiumSandbox:true});
 const first=await visit();await first.page.getByLabel('One-time enrollment code',{exact:true}).fill(code);await first.page.getByLabel('Username',{exact:true}).fill('fixture-owner');await first.page.getByLabel('Password',{exact:true}).fill(password);
 const enrolled=first.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/owner/enroll');await first.page.getByRole('button',{name:'Create account',exact:true}).click();assert.equal((await enrolled).status(),303);await delay(550);await login(first);
 await first.page.getByRole('button',{name:'Continue setup',exact:true}).click();const panel=first.page.locator('#workspace-configuration');await panel.getByRole('combobox',{name:'Backend for your first agent',exact:true}).selectOption('soulsteads');await panel.getByLabel('Model ID',{exact:true}).fill(model);await panel.getByRole('combobox',{name:'Model API key',exact:true}).selectOption('provided');await panel.getByLabel('API key',{exact:true}).fill(key);
 const saved=first.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/api/configuration/complete-setup');await panel.getByRole('button',{name:'Save backend and continue',exact:true}).click();assert.equal((await saved).status(),200);await panel.getByRole('heading',{name:'Backend saved · restart required',exact:true}).waitFor();await first.context.close();await halt(child);
 if(method==='cli'){
   const staged=cli(['connector','discord','--disable','--allow-user','123456789','--details-stdin'],JSON.stringify({botToken:syntheticAppToken}));assert.equal(staged.status,0,staged.stderr);
   savedReadiness(false);assert.equal(JSON.parse(await readFile(manifest)).agents[0].config.discord.enabled,false);
 }
 await start();
 let active=await visit();await login(active);const message=active.page.getByRole('textbox',{name:'Message',exact:true});await message.fill('Controlled wrong model setup');await active.page.getByRole('button',{name:'Send message'}).click();let chat;
 for(let i=0;i<100;i++){chat=await get(active.page,'/api/agents/local/chat');if(chat.turns?.length && !['running','queued','pending'].includes(chat.turns.at(-1).state))break;await delay(150)}
 assert.ok(chat.turns?.length);const turn=chat.turns.at(-1);assert.notEqual(turn.state,'completed');const observed=(await readFile(audit,'utf8')).trim();assert.equal(observed,failure==='key'?'credential_refused':'model_not_found');
 await active.page.getByText('Model reply interrupted. Open Configuration → Model and endpoint → Correct model or API key to review your saved settings.',{exact:true}).waitFor();
 const transcript=await active.page.locator('#transcript').innerText();assert.ok(!transcript.includes('synthetic-'));await shot(active.page,'first-failure');
 const wrongChat=chat;const rawBefore=await readFile(manifest);const oldProfile=JSON.parse(rawBefore).agents[0].config.acp.backends.soulsteads;const oldToml=await readFile(oldProfile.args[1]);const oldHome=oldProfile.args[3];
 await active.page.getByRole('button',{name:'Review model settings',exact:true}).click();let card=active.page.locator('#setup-profile-title').locator('..');await card.getByRole('heading',{name:'Model and endpoint',exact:true}).waitFor();
 await card.getByText('Model reply not verified this run',{exact:true}).waitFor();
 let savedConfig=await get(active.page,'/api/configuration');let offered=savedConfig.agents[0].backends.find(b=>b.id==='soulsteads').modelReplacement;assert.equal(offered.available,true);
 const anonymous=await visit();
 assert.equal((await request(anonymous.page,'POST','/api/configuration/model-replacement',{agent:'local',revision:savedConfig.revision,selection:offered.selection,harness:{kind:'openai-compat',model:'qa-correct-model',authentication:'none'},confirmed:true})).status,401);
 await anonymous.context.close();
 if(failure==='key'){
   // A changed host admission must never authorize a replacement to a new
   // destination or reuse an earlier process's selection capability.
   const admitted=env.HARNESS_BASE_URL,oldOffer=offered;
   await active.context.close();await halt(child);env.HARNESS_BASE_URL='http://127.0.0.1:1/v1';await start();
   active=await visit();await login(active);await active.page.getByRole('button',{name:'Configuration',exact:true}).click();await active.page.getByRole('button',{name:'Review model and endpoint',exact:true}).click();
   card=active.page.locator('#setup-profile-title').locator('..');
   await card.getByText('To replace this model profile, restore the same host-approved HARNESS_BASE_URL and trusted Harness launcher in the service environment, then restart.',{exact:true}).waitFor();
   const mismatch=await get(active.page,'/api/configuration');assert.equal(mismatch.agents[0].backends.find(b=>b.id==='soulsteads').modelReplacement.available,false);
   assert.equal((await request(active.page,'POST','/api/configuration/model-replacement',{agent:'local',revision:mismatch.revision,selection:oldOffer.selection,harness:{kind:'openai-compat',model:'qa-correct-model',authentication:'provided',apiKey:'synthetic-correct-model-key'},confirmed:true})).status,422);
   assert.deepEqual(await readFile(manifest),rawBefore);assert.equal((await readFile(audit,'utf8')).trim(),observed);
   await active.context.close();await halt(child);env.HARNESS_BASE_URL=admitted;await start();active=await visit();await login(active);
   await active.page.getByRole('button',{name:'Configuration',exact:true}).click();await active.page.getByRole('button',{name:'Review model and endpoint',exact:true}).click();card=active.page.locator('#setup-profile-title').locator('..');
   savedConfig=await get(active.page,'/api/configuration');offered=savedConfig.agents[0].backends.find(b=>b.id==='soulsteads').modelReplacement;assert.equal(offered.available,true);
 }
 let oldState;
 if(method==='cli'){
   const cliEnv={...env,HARNESS_API_KEY:'synthetic-correct-model-key'};
   const args=['--config',manifest,'workspace','configure','model','--protocol','openai-compat','--model','qa-correct-model','--host-key'];
   function run(confirmed,environment=cliEnv){
     const result=spawnSync(binary,[...args,...(confirmed?['--confirm']:[])],{cwd:setup,env:environment,encoding:'utf8',stdio:['ignore','pipe','pipe']});
     assert.ifError(result.error);
     assert.ok(!(result.stdout+result.stderr).includes('synthetic-'));
     return result;
   }
   const live=run(true);assert.notEqual(live.status,0);
   assert.deepEqual(await readFile(manifest),rawBefore);assert.equal((await readFile(audit,'utf8')).trim(),observed);
   assert.deepEqual(active.errors,[]);await active.context.close();await halt(child);
   oldState=await treeDigest(oldHome);assert.ok(oldState.length>0);
   const journal=await readFile(join(workspace,'workspace.json'));
   const originalOwner=await readFile(join(workspace,'workspace-owner.json'));
   assert.notEqual(run(false).status,0);
   assert.notEqual(run(true,{...cliEnv,HARNESS_BASE_URL:'http://127.0.0.1:1/v1'}).status,0);
   assert.deepEqual(await readFile(manifest),rawBefore);assert.deepEqual(await readFile(join(workspace,'workspace.json')),journal);
   const saved=run(true);assert.equal(saved.status,0,saved.stderr);
   assert.match(saved.stdout,/Restart Messaging separately, then start a new chat/);
   const newRaw=await readFile(manifest);const newProfile=JSON.parse(newRaw).agents[0].config.acp.backends.soulsteads;
   assert.notEqual(newProfile.args[1],oldProfile.args[1]);assert.notEqual(newProfile.args[3],oldHome);
   assert.equal(newProfile.env.HARNESS_API_KEY,'{env:HARNESS_API_KEY}');
   assert.equal(newProfile.sessionDefaults.model,'qa-correct-model');
   assert.ok(!newRaw.includes(Buffer.from('synthetic-wrong-model-key'))&&!newRaw.includes(Buffer.from('synthetic-correct-model-key')));
   assert.deepEqual(await readFile(oldProfile.args[1]),oldToml);assert.deepEqual(await treeDigest(oldHome),oldState);
   assert.deepEqual(await readFile(join(workspace,'workspace.json')),journal);assert.deepEqual(await readFile(join(workspace,'workspace-owner.json')),originalOwner);
   assert.equal((await readFile(audit,'utf8')).trim(),observed);
   env.HARNESS_API_KEY=cliEnv.HARNESS_API_KEY;savedReadiness(false);await start();
 }else{
 let capturedBlank=false;
 async function fillReplacement(){await card.getByRole('button',{name:'Correct model or API key',exact:true}).click();await card.getByLabel('New model ID',{exact:true}).fill('qa-correct-model');const auth=card.getByRole('combobox',{name:'New model API key',exact:true});assert.equal(await auth.inputValue(),'');await auth.selectOption('provided');const token=card.getByLabel('New API key',{exact:true});assert.equal(await token.inputValue(),'');if(capture&&!capturedBlank){await mkdir(capture,{recursive:true});await card.locator('form.setup-harness-fields').screenshot({path:join(capture,failure+'-correction-form-blank.png'),animations:'disabled'});capturedBlank=true;}const save=card.getByRole('button',{name:'Save replacement profile',exact:true});assert.equal(await save.isDisabled(),true);await token.fill('synthetic-correct-model-key');assert.equal(await save.isDisabled(),true);await card.getByRole('checkbox',{name:'I understand that I must restart and start a new chat. Existing history is retained.'}).check();return save;}
 const initialOffer={agent:'local',revision:savedConfig.revision,selection:offered.selection,harness:{kind:'openai-compat',model:'qa-correct-model',authentication:'provided',apiKey:'synthetic-correct-model-key'},confirmed:true};
 assert.equal((await request(active.page,'POST','/api/configuration/model-replacement',{...initialOffer,confirmed:false})).status,422);
 assert.equal((await request(active.page,'POST','/api/configuration/model-replacement',{...initialOffer,harness:{...initialOffer.harness,endpoint:'http://127.0.0.1:1/v1'}})).status,422);
 const save=await fillReplacement();await shot(active.page,'correction-form');
 let stagedResponse=active.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/api/configuration/model-replacement');await save.click();assert.equal((await stagedResponse).status(),200);
 await card.getByRole('heading',{name:'Replacement saved · restart required',exact:true}).waitFor();await shot(active.page,'staged-correction');
 let staged=await get(active.page,'/api/configuration');assert.equal(staged.agents[0].backends.find(b=>b.id==='soulsteads').modelReplacement.pending,true);
 const stagedProfile=JSON.parse(await readFile(manifest)).agents[0].config.acp.backends.soulsteads;assert.notEqual(stagedProfile.args[1],oldProfile.args[1]);assert.notEqual(stagedProfile.args[3],oldHome);assert.deepEqual(await readFile(oldProfile.args[1]),oldToml);
 assert.equal((await request(active.page,'POST','/api/agents/local/chat/turns',{text:'must not dispatch pending',revision:wrongChat.revision})).status,409);assert.equal((await readFile(audit,'utf8')).trim(),observed);
 const canceled=active.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/api/configuration/cancel-model-replacement');await card.getByRole('button',{name:'Cancel saved replacement',exact:true}).click();assert.equal((await canceled).status(),200);assert.deepEqual(await readFile(manifest),rawBefore);
 assert.equal((await request(active.page,'POST','/api/configuration/model-replacement',initialOffer)).status,422);
 const saveAgain=await fillReplacement();stagedResponse=active.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/api/configuration/model-replacement');await saveAgain.click();assert.equal((await stagedResponse).status(),200);await card.getByRole('heading',{name:'Replacement saved · restart required',exact:true}).waitFor();
 const newRaw=await readFile(manifest);const newProfile=JSON.parse(newRaw).agents[0].config.acp.backends.soulsteads;assert.notEqual(newProfile.args[1],oldProfile.args[1]);assert.equal(newProfile.env.HARNESS_API_KEY,'synthetic-correct-model-key');if(failure==='key')assert.ok(!newRaw.includes(Buffer.from('synthetic-wrong-model-key')));assert.ok(!(await readFile(newProfile.args[1])).includes(Buffer.from('synthetic-correct-model-key')));
 assert.deepEqual(active.errors,[]);await active.context.close();await halt(child);oldState=await treeDigest(oldHome);assert.ok(oldState.length>0);await start();
 }
 const ready=await visit();await login(ready);const old=await get(ready.page,'/api/agents/local/chat');assert.equal(old.id,wrongChat.id);assert.deepEqual(old.turns,wrongChat.turns);assert.equal(old.executionContext.modelProfileRequiresNewChat,true);
 await ready.page.getByText('This chat belongs to an earlier model profile. Start a new approved chat; its existing history is retained.',{exact:true}).waitFor();await shot(ready.page,'old-chat-fenced');
 assert.equal((await request(ready.page,'POST','/api/agents/local/chat/turns',{text:'must not dispatch old chat',revision:old.revision})).status,424);assert.equal((await readFile(audit,'utf8')).trim(),observed);
 const currentConfig=await get(ready.page,'/api/configuration');assert.notEqual((await request(ready.page,'POST','/api/configuration/cancel-model-replacement',{revision:currentConfig.revision})).status,200);
 await ready.page.getByRole('button',{name:'Start new model chat',exact:true}).click();await ready.page.getByRole('button',{name:'Start new chat',exact:true}).click();
 await ready.page.waitForFunction(async oldId=>{const r=await fetch('/api/agents/local/chat',{credentials:'same-origin'});const chat=await r.json();return chat.id&&chat.id!==oldId&&chat.turns?.length===0;},old.id);
 const fresh=await get(ready.page,'/api/agents/local/chat');assert.notEqual(fresh.id,old.id);assert.equal(fresh.turns.length,0);
 const composer=ready.page.getByRole('textbox',{name:'Message',exact:true});await composer.fill('Corrected model setup');await ready.page.getByRole('button',{name:'Send message'}).click();await ready.page.locator('#transcript').getByText('Corrected model fixture reply',{exact:true}).waitFor({timeout:25000});await shot(ready.page,'new-chat-reply');
 assert.deepEqual((await readFile(audit,'utf8')).trim().split('\n'),[observed,'ok']);
 const archived=await get(ready.page,'/api/conversations/'+old.id);assert.equal(archived.archived,true);assert.deepEqual(archived.turns,old.turns);assert.deepEqual(await treeDigest(oldHome),oldState);assert.deepEqual(await readFile(oldProfile.args[1]),oldToml);
 await ready.page.getByRole('button',{name:'Configuration',exact:true}).click();await ready.page.getByRole('button',{name:'Review model and endpoint',exact:true}).click();await ready.page.getByText('Model replied successfully this run',{exact:true}).waitFor();await shot(ready.page,'verified-reply-status');
 assert.equal((await get(ready.page,'/api/configuration')).agents[0].backends.find(b=>b.id==='soulsteads').modelReplyVerifiedThisRun,true);
 assert.deepEqual(ready.errors,[]);await ready.context.close();await halt(child);await start();const reopened=await visit();await login(reopened);assert.equal((await get(reopened.page,'/api/agents/local/chat')).turns[0].reply,'Corrected model fixture reply');assert.equal((await get(reopened.page,'/api/configuration')).agents[0].backends.find(b=>b.id==='soulsteads').modelReplyVerifiedThisRun,false);await reopened.context.close();
 if(method==='cli'){
   // Actual Workspace reply and archived transcript were observed above.
   // Explicitly enable the separate saved app only while stopped, with no
   // external identity test, connector startup or message delivery here.
   await halt(child);const journal=await readFile(join(workspace,'workspace.json')),owner=await readFile(join(workspace,'workspace-owner.json'));
   const before=JSON.parse(await readFile(manifest));savedReadiness(false);
   const enabled=cli(['connector','discord','--enable']);assert.equal(enabled.status,0,enabled.stderr);assert.match(enabled.stdout,/get a real reply in Private Workspace/);savedReadiness(true);
   const after=JSON.parse(await readFile(manifest));assert.equal(after.agents[0].config.discord.enabled,true);assert.equal(after.agents[0].config.discord.botToken,syntheticAppToken);
   after.agents[0].config.discord.enabled=false;assert.deepEqual(after,before);
   assert.deepEqual(await readFile(join(workspace,'workspace.json')),journal);assert.deepEqual(await readFile(join(workspace,'workspace-owner.json')),owner);
   const frozen=await readFile(manifest);const refused=cli(['model','--protocol','openai-compat','--model','not-allowed','--no-key','--confirm']);assert.notEqual(refused.status,0);assert.match(refused.stderr,/Generated model correction is host managed/);assert.deepEqual(await readFile(manifest),frozen);
   assert.deepEqual((await readFile(audit,'utf8')).trim().split('\n'),[observed,'ok']);
   console.log('ACTUAL saved disabled connector throughout correction, verified Workspace reply and archived history before separate stopped enable; no connector startup or external authentication claimed.');
 }
 console.log('ACTUAL '+method+' wrong '+failure+' corrected: provider refused first turn; '+(method==='web'?'staged/cancel/reselect':'stopped CLI confirmation, live and endpoint refusal, byte-identical journal')+' and explicit restart/new chat, old provider dispatch refused, archived native history retained, actual new reply and verification status passed.');
}finally{if(browser)await browser.close();await halt(child);await halt(provider);await rm(root,{recursive:true,force:true})}
