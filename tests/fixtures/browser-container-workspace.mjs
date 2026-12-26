// Container acceptance test using actual packaged Messaging and Pi with a local fixture provider.
// No external chat account, provider credential, or untrusted browser origin is used.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {once} from 'node:events';
import {createServer} from 'node:http';
import {randomBytes} from 'node:crypto';
import {resolve} from 'node:path';
import {fileURLToPath, pathToFileURL} from 'node:url';

const [engine, image, mode] = process.argv.slice(2);
assert(['docker','podman'].includes(engine) && image && (!mode || ['--quickstart','--recovery'].includes(mode)));
const quickstart=mode==='--quickstart', recovery=mode==='--recovery';
const id = 'messaging-workspace-' + randomBytes(8).toString('hex');
const compose = engine === 'docker';
const volume = compose ? id + '_data' : id;
const root = '/data/home/.soulsteads/messaging/workspace';
const manifest = root + '/workspace.json';
const endpointFixture='/data/home/.soulsteads/container-endpoint-fixture';
const endpointA='http://127.0.0.1:18191/v1', endpointB='http://127.0.0.1:18192/v1';
// Intentionally synthetic values. These are staged only; the disabled connectors
// are never authenticated or started, and the native endpoint fixture must not launch.
const telegramFixtureToken='123:synthetic_private_container';
const discordFixtureToken='synthetic-container-discord';
const project = ['compose','-p',id,'-f',fileURLToPath(new URL('../../compose.yaml',import.meta.url))];
const env = {...process.env,MESSAGING_IMAGE:image};
const common = ['--read-only','--tmpfs','/tmp','-v',volume+':/data'];
const cli = (args,opts={}) => invoke(engine,args,opts);

function invoke(cmd,args,opts={}) {
  try {
    return execFileSync(cmd,args,{encoding:'utf8',env,stdio:['pipe','pipe','pipe'],timeout:60000,...opts});
  } catch (error) {
    // Do not echo subprocess output: the enrollment CLI deliberately prints a code.
    throw new Error('Container step failed ('+(error.status ?? error.code ?? 'unknown')+'): '+opts.label);
  }
}
function oneshot(args,{entrypoint,tty=false,label='Workspace command',input}={}) {
  const prefix = compose
    ? [...project,'run','--rm','--no-deps',...(tty?[]:['-T']),
        ...(entrypoint?['--entrypoint',entrypoint]:[]),'messaging']
    : ['run','--rm',...(tty?['-it']:['-i']),'--network','none',...common,
        ...(entrypoint?['--entrypoint',entrypoint]:[]),image];
  if (tty) {
    return invoke('python3',['tests/fixtures/container-enrollment-pty.py',engine,...prefix,...args],{label});
  }
  return cli([...prefix,...args],{label,input});
}
function start() {
  if (compose) {
    cli([...project,'up','-d','--no-build'],{label:'Compose up'});
    return cli([...project,'ps','-q','messaging'],{label:'Compose container ID'}).trim();
  }
  return cli(['run','-d','--name',id,'--init','--network','host',...common,image,
    '--serve','--config',manifest],{label:'Podman run'}).trim();
}
function stop() {
  if (compose) cli([...project,'down','--timeout','30'],{label:'Compose down (retain data)'});
  else {
    cli(['stop','--time','30',id],{label:'Podman stop'});
    cli(['rm',id],{label:'Podman remove'});
  }
}
function cleanup() {
  // All names are randomly generated for this run. Never remove an operator's volume.
  try {
    if (compose) cli([...project,'down','--timeout','10','-v'],{label:'Remove test project'});
    else {
      try { cli(['rm','-f',id],{label:'Remove test container'}); } catch {}
      cli(['volume','rm',volume],{label:'Remove test volume'});
    }
  } catch { console.warn('Disposable container cleanup requires inspection: '+id); }
}
const listen=async (server)=>{
  server.listen(0,'127.0.0.1');
  await once(server,'listening');
  return server.address().port;
};
const probe=createServer();
const port=await listen(probe);
await new Promise(ok=>probe.close(ok));
const origin='http://127.0.0.1:'+port;
const delay=ms=>new Promise(ok=>setTimeout(ok,ms));
async function ready(){
  for(let i=0;i<150;i++){
    try { if((await fetch(origin+'/login',{redirect:'manual',signal:AbortSignal.timeout(500)})).ok)return; } catch {}
    await delay(100);
  }
  assert.fail('Workspace did not become ready at the printed loopback URL');
}
const expectedReply='PI_CONTAINER_WORKSPACE_OK';
let providerRequests=0, invalidRequest=false;
const provider=createServer(async (req,res)=>{
  try {
    assert.equal(req.method,'POST');
    assert.equal(req.url,'/v1/chat/completions');
    assert.equal(req.headers.authorization,'Bearer disposable-container-fixture');
    let input='';
    for await(const bytes of req) input+=bytes.toString();
    const body=JSON.parse(input);
    assert.equal(body.model,'fixture');
    assert(body.messages.some(m=>m.role==='user' && JSON.stringify(m.content).includes('Container onboarding test')));
    providerRequests++;
    const chunk=(delta,finish_reason)=>'data: '+JSON.stringify({
      id:'fixture',object:'chat.completion.chunk',created:1,model:'fixture',
      choices:[{index:0,delta,finish_reason}]
    })+'\n\n';
    res.writeHead(200,{'Content-Type':'text/event-stream'});
    res.end(chunk({role:'assistant',content:expectedReply},null)+chunk({},'stop')+'data: [DONE]\n\n');
  } catch {
    invalidRequest=true;
    res.writeHead(400).end();
  }
});
const providerPort=await listen(provider);
const password='Disposable owner '+randomBytes(16).toString('hex');
let browser;
async function newPage(){
  const context=await browser.newContext({baseURL:origin,viewport:{width:390,height:844}});
  await context.route('**/*',r=>new URL(r.request().url()).origin===origin?r.continue():r.abort());
  const page=await context.newPage();
  page.setDefaultTimeout(15000);
  await page.goto('/');
  return {context,page};
}
async function selectLocal(view){
  const menu=view.page.getByRole('button',{name:'Agents',exact:true});
  await menu.waitFor({state:'visible'});
  if(await menu.getAttribute('aria-expanded')==='false')await menu.click();
  await view.page.locator('#agents').getByRole('button',{name:'local',exact:true}).click();
}
async function logIn(view){
  await view.page.getByRole('heading',{name:'Sign in',exact:true}).waitFor();
  await view.page.getByLabel('Username',{exact:true}).fill('fixture-owner');
  await view.page.getByLabel('Password',{exact:true}).fill(password);
  const result=view.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/owner/login');
  await view.page.getByRole('button',{name:'Sign in',exact:true}).click();
  assert.equal((await result).status(),303);
  await view.page.getByRole('button',{name:'Sign out',exact:true}).waitFor();
  assert.equal(await view.page.evaluate(async()=> (await fetch('/api/workspace')).status),200);
}
try{
  let code, setupId;
  const helper=['scripts/container-workspace-quickstart.sh',engine,'--name',id,'--port',String(port),'--skip-build'];
  const currentContainer=()=>compose?cli([...project,'ps','-q','messaging'],{label:'Compose current container ID'}).trim():
    cli(['inspect','--format','{{.Id}}',id],{label:'Podman current container ID'}).trim();
  if(quickstart){
    // Non-TTY invocation must fail before creating a volume or emitting a code.
    assert.throws(()=>invoke('sh',helper,{label:'Reject non-interactive quickstart'}));
    assert(!cli(['volume','ls','--format','{{.Name}}'],{label:'Fresh volume check'}).split(/\r?\n/).includes(volume));
    // Prebuilt image was built by the actual engine earlier in this job. The
    // exact documented quickstart executes its preparation, isolated private
    // TTY enrollment and real start. The PTY helper never logs the transcript.
    code=invoke('python3',['tests/fixtures/container-enrollment-pty.py','sh',...helper],{label:'Private terminal quickstart'}).trim();
    setupId=currentContainer();
    assert(setupId);
    await ready();
    assert(!cli(['logs',setupId],{label:'Check serving logs contain no enrollment code'}).includes(code));
  }else{
    if(!compose)cli(['volume','create',volume],{label:'Create Podman test volume'});
  }
  // A truly empty named volume must work as the shipped UID, with no root chown helper.
  oneshot(['-ec','test "$(id -u)" = 10001; test "$(stat -c "%u:%a" /data)" = 10001:700; test -w "$HOME"'],
    {entrypoint:'sh',label:'Initial volume ownership'});
  if(!quickstart){
    const prepared=oneshot(['workspace','setup','--setup-only','--prepare','--port',String(port)],{label:'Empty Workspace setup'});
    assert(prepared.includes('Prepared setup-only Workspace at '+origin+'/; no backend, connector or listener started.'),'Preparation did not print the exact setup-only URL');
  }
  const initialManifest=oneshot(['-ec','sha256sum "$1"','sh',manifest],{entrypoint:'sh',label:'Empty manifest digest'});
  const initial=JSON.parse(oneshot(['workspace','configure','status','--json'],{label:'Empty setup status'}));
  assert.deepEqual(initial,{source:'saved_manifest',setupOnly:true,connectionVerified:false,agent:null});
  oneshot(['-ec','test "$(stat -c "%u:%a" "$1")" = 10001:600; test "$(stat -c "%u:%a" "$2")" = 10001:700','sh',manifest,root+'/workspace'],
    {entrypoint:'sh',label:'Private manifest and state modes'});
  if(recovery){
    // Model a genuine interruption: preparation and code issuance finished,
    // but the service was never started. Keep the same named data volume/port.
    const recoverCode=()=>invoke('python3',['tests/fixtures/container-enrollment-pty.py',engine,
      'run','--rm','-it','--pull=never','--log-driver','none','--network','none',...common,image,
      'workspace','issue-enrollment','--directory',root+'/workspace'],{label:'Private recovery enrollment'}).trim();
    const interruptedCode=recoverCode();
    assert(/^swe_[A-Za-z0-9_-]{43}$/.test(interruptedCode));
    cli(['volume','inspect',volume],{label:'Inspect original data volume'});
    const pendingBefore=oneshot(['-ec','sha256sum "$1"','sh',root+'/workspace/workspace-owner.json'],{entrypoint:'sh',label:'Pending owner verifier digest'});
    assert.throws(()=>invoke('python3',['tests/fixtures/container-enrollment-pty.py','sh',...helper],{label:'Reject helper over interrupted volume'}));
    assert.equal(oneshot(['-ec','sha256sum "$1"','sh',root+'/workspace/workspace-owner.json'],{entrypoint:'sh',label:'Pending verifier unchanged by refused helper'}),pendingBefore);
    // Exact documented read-only startup check and saved-origin inspection.
    const offline=['run','--rm','--pull=never','--network','none',...common];
    cli([...offline,image,'--check-startup','--config',manifest],{label:'Validate retained setup manifest'});
    const savedOrigin=cli([...offline,'--entrypoint','node',image,'-e',
      'const u=JSON.parse(require("node:fs").readFileSync(process.argv[1],"utf8")).privateWorkspace.origin; if(!/^http:\\/\\/127\\.0\\.0\\.1:[0-9]+$/.test(u))process.exit(1); console.log(u+"/");',
      manifest],{label:'Read only saved local URL'}).trim();
    assert.equal(savedOrigin,origin+'/');
    const replacementCode=recoverCode();
    assert.notEqual(replacementCode,interruptedCode);
    assert.equal(oneshot(['-ec','sha256sum "$1"','sh',manifest],{entrypoint:'sh',label:'Retained original manifest after code reissue'}),initialManifest);
    // Start the absent service by its original project/container name.
    const created=start();
    assert(created);await ready();
    // A second lost-code interruption may happen after creating the service.
    // Stop (do not remove) that exact container, reissue and restart it.
    if(compose)cli([...project,'stop','messaging'],{label:'Stop existing recovery service'});
    else cli(['stop','--time','30',id],{label:'Stop existing Podman recovery service'});
    code=recoverCode();
    assert.notEqual(code,replacementCode);
    if(compose)cli([...project,'start','messaging'],{label:'Resume existing Compose service'});
    else cli(['start',id],{label:'Resume existing Podman service'});
    setupId=currentContainer();
    assert.equal(setupId,created,'Recovery of stopped service must retain its container');
    await ready();
    assert(!cli(['logs',setupId],{label:'Serving logs contain no pending enrollment code'}).includes(code));
    assert.equal(oneshot(['-ec','sha256sum "$1"','sh',manifest],{entrypoint:'sh',label:'Same manifest after interrupted recovery'}),initialManifest);
    console.log(engine+': interrupted preparation/code recovery retained original volume and custom loopback URL, replaced unused code privately, started absent then same stopped service; serving log contains no code.');
  }else if(quickstart){
    // The existing-volume guard runs before any preparation, enrollment or
    // container start. Repeating the helper cannot rotate the enrollment.
    assert.throws(()=>invoke('python3',['tests/fixtures/container-enrollment-pty.py','sh',...helper],{label:'Reject repeated quickstart'}));
    assert.equal(currentContainer(),setupId);
    assert.equal(oneshot(['-ec','sha256sum "$1"','sh',manifest],{entrypoint:'sh',label:'Unchanged manifest after repeated quickstart'}),initialManifest);
    console.log(engine+': actual private-terminal quickstart started a fresh workspace; non-TTY and repeat rejected, service log contains no code.');
  }else{
    code=oneshot(['workspace','issue-enrollment','--directory',root+'/workspace'],{tty:true,label:'Owner enrollment terminal'}).trim();
    setupId=start();
    assert(setupId);
    await ready();
  }
  assert(/^swe_[A-Za-z0-9_-]{43}$/.test(code),'Owner enrollment CLI did not issue a code');
  const modulePath=process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
  const {chromium}=await import(modulePath?pathToFileURL(resolve(modulePath)).href:'playwright');
  browser=await chromium.launch({executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,chromiumSandbox:true});
  const setupView=await newPage(), setupErrors=[];
  setupView.page.on('pageerror',error=>setupErrors.push(error.name));
  assert.equal(await setupView.page.evaluate(async()=> (await fetch('/api/workspace')).status),401);
  await setupView.page.getByRole('heading',{name:'Create the first owner account',exact:true}).waitFor();
  await setupView.page.getByLabel('One-time enrollment code',{exact:true}).fill(code);
  await setupView.page.getByLabel('Username',{exact:true}).fill('fixture-owner');
  await setupView.page.getByLabel('Password',{exact:true}).fill(password);
  const enrolled=setupView.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/owner/enroll');
  await setupView.page.getByRole('button',{name:'Create account',exact:true}).click();
  assert.equal((await enrolled).status(),303);
  code=''; // Do not retain the already consumed enrollment code.
  await delay(550);
  await logIn(setupView);
  await setupView.page.getByRole('heading',{name:'Welcome to Agent Messaging',exact:true}).waitFor();
  assert.equal(await setupView.page.getByRole('textbox',{name:'Message',exact:true}).isVisible(),false);
  await setupView.page.getByRole('button',{name:'Continue setup',exact:true}).click();
  await setupView.page.getByRole('heading',{name:'Connect your first backend',exact:true}).waitFor();
  const setupPanel=setupView.page.locator('#workspace-configuration');
  const setupBackend=setupPanel.getByRole('combobox',{name:'Backend for your first agent',exact:true});
  const setupSave=setupPanel.getByRole('button',{name:'Save backend and continue',exact:true});
  assert.equal(await setupSave.isDisabled(),true);
  assert.equal(await setupBackend.locator('option[value="pi"]').evaluate(option=>option.disabled),false);
  assert.equal(providerRequests,0,'Setup-only browser must not call a model');
  // Keep the stopped-host completion contract covered separately; while this
  // service is active it cannot be bypassed through the local CLI.
  const completion=['workspace','setup','--complete','--prepare','--backend','pi','--port',String(port)];
  assert.throws(()=>oneshot(completion,{label:'Reject live setup completion'}),'A running setup-only container excludes host completion');
  assert.equal(oneshot(['-ec','sha256sum "$1"','sh',manifest],{entrypoint:'sh',label:'Unchanged empty manifest'}),initialManifest);
  const ownerBefore=oneshot(['-ec','sha256sum "$1"','sh',root+'/workspace/workspace-owner.json'],{entrypoint:'sh',label:'Owner verifier digest'});
  // The actual browser discovers the already shipped fixed Pi launcher and
  // saves it, but this same setup-only process may not acquire agents or dispatch.
  await setupBackend.selectOption('pi');
  const stagedBackend=setupView.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/api/configuration/complete-setup');
  await setupSave.click();
  const stagedResponse=await stagedBackend;
  assert.equal(stagedResponse.status(),200);
  const stagedView=await stagedResponse.json();
  assert.equal(stagedView.setupOnly,true);
  assert.equal(stagedView.setupCompletionStaged,true);
  assert.equal(stagedView.setupCompletionBackend,'pi');
  assert.deepEqual(stagedView.agents,[]);
  assert.equal(stagedView.pendingRestart,true);
  assert(!JSON.stringify(stagedView).includes('/opt/harnesses'),'Setup UI must not disclose the installed launch path');
  await setupPanel.getByRole('heading',{name:'Backend saved · restart required',exact:true}).waitFor();
  assert.equal(await setupView.page.getByRole('textbox',{name:'Message',exact:true}).isVisible(),false);
  const stillSetup=await setupView.page.evaluate(async()=>{
    const response=await fetch('/api/workspace');return {status:response.status,body:await response.json()};
  });
  assert.equal(stillSetup.status,200);
  assert.deepEqual(stillSetup.body.agents,[]);
  const blockedDispatch=await setupView.page.evaluate(async()=>{
    const response=await fetch('/api/agents/local/chat/turns',{method:'POST',headers:{'Content-Type':'application/json'},body:JSON.stringify({text:'no dispatch before restart',revision:1})});
    return response.status;
  });
  assert.notEqual(blockedDispatch,202);
  assert.equal(providerRequests,0,'Staging and unavailable dispatch must not call a model');
  assert.notEqual(oneshot(['-ec','sha256sum "$1"','sh',manifest],{entrypoint:'sh',label:'Staged manifest digest'}),initialManifest);
  assert.equal(oneshot(['-ec','sha256sum "$1"','sh',root+'/workspace/workspace-owner.json'],{entrypoint:'sh',label:'Unchanged owner verifier'}),ownerBefore);
  assert.deepEqual(setupErrors,[]);
  await setupView.context.close();
  stop();
  // Restart uses the browser-staged manifest, not another host completion.
  const promoted=JSON.parse(oneshot(['workspace','configure','status','--json'],{label:'Promoted saved Workspace status'}));
  assert.equal(promoted.setupOnly,false);
  assert.equal(promoted.agent.defaultBackend,'pi');
  // Preserve the reviewed launcher identity while adding only test-local
  // provider/profile settings below. Read back an opaque fingerprint, not the path.
  const launcherProbe=[
    'const fs=require("node:fs"),path=require("node:path"),assert=require("node:assert/strict"),crypto=require("node:crypto");',
    'const [manifest,root]=process.argv.slice(1);',
    'const cfg=JSON.parse(fs.readFileSync(manifest,"utf8")).agents[0].config.acp;',
    'assert.equal(cfg.agentHome,path.join(root,"files"));',
    'const launcher=cfg.backends.pi.env.PI_PATH; assert(path.isAbsolute(launcher));',
    'const meta=fs.statSync(launcher); assert(meta.isFile()&&(meta.mode&0o111)!==0);',
    'const pinnedPath=cfg.backends.pi.env.PATH, entries=pinnedPath.split(path.delimiter); assert(entries.length&&entries.every(p=>path.isAbsolute(p)));',
    'assert(entries.some(p=>{try{const node=fs.statSync(path.join(p,"node"));return node.isFile()&&(node.mode&0o111)!==0}catch{return false}}),"Bundled Pi needs the trusted Node runtime in its admitted PATH");',
    'console.log(crypto.createHash("sha256").update(launcher).update("\\0").update(pinnedPath).update("\\0").update(fs.readFileSync(launcher)).digest("hex"));'
  ].join('\n');
  const installedLauncher=oneshot(['-e',launcherProbe,manifest,root],{entrypoint:'node',label:'Reviewed installed Pi fingerprint'}).trim();
  assert.match(installedLauncher,/^[a-f0-9]{64}$/);
  console.log(engine+': actual empty-volume owner guide, installed Pi web staging, blocked dispatch/live host completion, unchanged owner and explicit stop passed.');
  // Configure a disposable native Pi profile in the persistent runtime HOME,
  // not a mocked Messaging executable. The shared host network lets the real
  // native client reach this test-only loopback model.
  const setupProfile = [
    'const fs=require("node:fs"), path=require("node:path");',
    'process.umask(0o077);',
    'const [manifest,base]=process.argv.slice(1), p=path.join(process.env.HOME,".pi","agent");',
    'fs.mkdirSync(p,{recursive:true,mode:0o700});',
    'fs.writeFileSync(path.join(p,"models.json"),JSON.stringify({providers:{"owned-local":{baseUrl:base,api:"openai-completions",apiKey:"disposable-container-fixture",models:[{id:"fixture",name:"Fixture",reasoning:false,input:["text"],cost:{input:0,output:0,cacheRead:0,cacheWrite:0},contextWindow:10000,maxTokens:1024}]}}}));',
    'fs.writeFileSync(path.join(p,"settings.json"),JSON.stringify({defaultProvider:"owned-local",defaultModel:"fixture",defaultThinkingLevel:"off",packages:[],autoUpdate:"off"}));',
    'const value=JSON.parse(fs.readFileSync(manifest,"utf8"));',
    // The optional native Harness image is qualified separately. This inert
    // executable only makes a host-reviewed endpoint profile available for
    // staging/selection; its marker catches any accidental invocation.
    'const h=path.join(process.env.HOME,".soulsteads","container-endpoint-fixture");',
    'fs.mkdirSync(h,{recursive:true,mode:0o700});',
    'fs.mkdirSync(path.join(h,"state"),{mode:0o700});',
    'fs.writeFileSync(path.join(h,"soulsteads-harness"),"#!/bin/sh\\nprintf unexpected-launch > "+JSON.stringify(path.join(h,"unexpected-launch"))+"\\nexit 91\\n",{mode:0o700});',
    'fs.writeFileSync(path.join(h,"agent.toml"),"[provider]\\nbase_url_env = \\"HARNESS_BASE_URL\\"\\nmodel = \\"baseline-model\\"\\n[grants]\\nworkspace = \\"/data/workspace\\"\\ntools = []\\n");',
    'const existing=value.agents[0].config.acp.backends,pi=existing.pi; if(!pi?.env?.PI_PATH)throw Error("Expected the reviewed Pi launcher"); pi.env={...pi.env,PI_CODING_AGENT_DIR:p,PI_OFFLINE:"1"};',
    'value.agents[0].config.acp.backends={...existing,pi,soulsteads:{command:path.join(h,"soulsteads-harness"),args:["--config",path.join(h,"agent.toml"),"--home",path.join(h,"state"),"acp"],agentHome:"/data/workspace",env:{HARNESS_BASE_URL:"http://127.0.0.1:18191/v1"}}};',
    'fs.writeFileSync(manifest,JSON.stringify(value));'
  ].join('\n');
  oneshot(['-e',setupProfile,manifest,'http://127.0.0.1:'+providerPort+'/v1'],{entrypoint:'node',label:'Disposable Pi native profile'});
  // Exercise the actual stopped-host CLI with private stdin. The Telegram
  // binding stays disabled; the endpoint catalog belongs to an inert native
  // fixture profile, not the real Pi client that will answer the chat.
  const staged=oneshot(['workspace','configure','connector','telegram','--disable','--allow-user','123','--details-stdin'],{
    input:JSON.stringify({token:telegramFixtureToken}),label:'CLI staged disabled Telegram'
  });
  assert(!staged.includes(telegramFixtureToken));
  oneshot(['workspace','configure','backend','codex'],{label:'CLI choose installed Codex'});
  assert.equal(JSON.parse(oneshot(['workspace','configure','status','--json'],{label:'CLI read saved default'})).agent.defaultBackend,'codex');
  oneshot(['workspace','configure','backend','pi'],{label:'CLI choose installed Pi'});
  for(const [preset,baseUrl,model] of [['baseline',endpointA,'baseline-model'],['reviewed',endpointB,'reviewed-model']]){
    const saved=oneshot(['workspace','configure','endpoint',preset,'--enroll-stdin'],{input:JSON.stringify({baseUrl,model}),label:'CLI enroll approved endpoint'});
    assert(!saved.includes(baseUrl));
  }
  const selected=oneshot(['workspace','configure','endpoint','reviewed'],{label:'CLI select approved endpoint'});
  assert(!selected.includes(endpointA)&&!selected.includes(endpointB));
  oneshot(['--check-startup','--config',manifest],{label:'Offline startup preflight'});
  const firstId=start();
  assert(firstId&&firstId!==setupId,'Completed Workspace uses a new container');
  await ready();
  const first=await newPage();
  const errors=[], configResponses=[];
  first.page.on('pageerror',error=>errors.push({type:error.name,message:error.message.slice(0,180)}));
  first.page.on('response',response=>{
    if(new URL(response.url()).pathname==='/api/configuration')
      configResponses.push({method:response.request().method(),status:response.status()});
  });
  await logIn(first);
  async function checkConfiguration(view,label,expectedBackend,expectedPreset,discord=false){
    const response=await view.page.evaluate(async()=>{
      const r=await fetch('/api/configuration',{credentials:'same-origin'});
      return {status:r.status,text:await r.text()};
    });
    assert.equal(response.status,200);
    for(const hidden of [telegramFixtureToken,discordFixtureToken,endpointA,endpointB,endpointFixture])
      assert(!response.text.includes(hidden),'Configuration response must not expose credential or host endpoint/path');
    const model=JSON.parse(response.text);
    const agent=model.agents.find(a=>a.id==='local');
    assert(agent&&agent.defaultBackend===expectedBackend&&!model.setupOnly);
    const telegram=agent.connectors.find(c=>c.id==='telegram');
    assert.equal(telegram.fields.find(f=>f.key==='enabled').value,false);
    assert.deepEqual(telegram.fields.find(f=>f.key==='allowedUsers').value,['123']);
    assert.equal(telegram.credentialConfigured,true);
    assert.equal(telegram.connectionVerified,false);
    assert.equal(telegram.liveStatus.state,'not_running');
    const next=agent.backends.find(b=>b.id==='soulsteads')?.harnessProvider;
    assert.equal(next?.selected,expectedPreset);
    assert.deepEqual(next?.presets,[{id:'baseline',model:'baseline-model'},{id:'reviewed',model:'reviewed-model'}]);
    if(discord){
      const staged=agent.connectors.find(c=>c.id==='discord');
      assert.equal(staged.fields.find(f=>f.key==='enabled').value,false);
      assert.deepEqual(staged.fields.find(f=>f.key==='allowedUsers').value,['456']);
      assert.equal(staged.credentialConfigured,true);
      assert.equal(staged.connectionVerified,false);
      assert.equal(staged.liveStatus.state,'not_running');
    }
    console.log(label+' configuration 200, default '+agent.defaultBackend+', native preset '+next.selected+', disabled connector setup retained.');
  }
  await checkConfiguration(first,'Before first turn','pi','reviewed');
  // First reply via the real browser, gateway, ACP adapter, and bundled Pi.
  await selectLocal(first);
  await first.page.getByRole('textbox',{name:'Message',exact:true}).fill('Container onboarding test');
  await first.page.getByRole('button',{name:'Send message',exact:true}).click();
  await first.page.getByText(expectedReply,{exact:true}).waitFor({timeout:60000});
  assert.equal(providerRequests,1,'Exactly one local model request');
  assert(!invalidRequest,'Unexpected local model request');
  console.log(engine+': actual owner enrollment/login, visible packaged Pi fixture reply and exactly one loopback model request passed.');
  // A rendered streaming reply is not necessarily a completed turn.
  // Require the authoritative terminal state, not just a text fragment.
  let completed=false;
  for(let i=0;i<100;i++){
    const chat=await first.page.evaluate(async()=>{const response=await fetch('/api/agents/local/chat');if(!response.ok)throw Error('Chat status '+response.status);return response.json();});
    const turn=chat.turns?.[0];
    if(turn && turn.state!=='running'){
      assert.equal(turn.state,'completed');
      assert(turn.reply.includes(expectedReply));
      completed=true;
      break;
    }
    await delay(100);
  }
  assert(completed,'Actual first turn did not reach terminal completion');
  await checkConfiguration(first,'After completed first turn','pi','reviewed');
  // A configuration save must survive container replacement without repeating setup.
  await first.page.getByRole('button',{name:'Configuration',exact:true}).click();
  const panel=first.page.locator('#workspace-configuration');
  const backend=panel.getByRole('combobox',{name:'Default backend',exact:true});
  try{
    assert.equal(await backend.inputValue(),'pi');
  }catch(error){
    // All credentials and content in this specific test are disposable fixtures.
    // Report only the UI's bounded status and structural diagnostics, not HTML or response bodies.
    console.log('Configuration browser diagnostic '+JSON.stringify({
      responses:configResponses,
      view:await first.page.evaluate(()=>({
        hidden:document.querySelector('#workspace-configuration').hidden,
        children:document.querySelector('#configuration-fields').childElementCount,
        notice:document.querySelector('#configuration-status').textContent.slice(0,180),
        pressed:document.querySelector('#open-configuration').getAttribute('aria-pressed')
      })),
      errors
    }));
    throw error;
  }
  await backend.selectOption('codex');
  const saved=first.page.waitForResponse(r=>r.request().method()==='PATCH'&&new URL(r.url()).pathname==='/api/configuration');
  await panel.locator('section').filter({has:first.page.getByRole('heading',{name:'Agent backend',exact:true})}).getByRole('button',{name:'Save default backend for local',exact:true}).click();
  assert.equal((await saved).status(),200);
  // Browser selects a different host-enrolled preset without contacting it.
  await panel.getByRole('combobox',{name:'Backend profile',exact:true}).selectOption('soulsteads');
  const endpointSelect=panel.getByRole('combobox',{name:'Endpoint and model preset',exact:true});
  assert.equal(await endpointSelect.inputValue(),'reviewed');
  await endpointSelect.selectOption('baseline');
  const endpointSaved=first.page.waitForResponse(r=>r.request().method()==='PATCH'&&new URL(r.url()).pathname==='/api/configuration');
  await endpointSelect.locator('xpath=ancestor::form').getByRole('button',{name:'Save endpoint and model preset for local',exact:true}).click();
  assert.equal((await endpointSaved).status(),200);
  // Independently stage a second, disabled connector through the actual
  // owner's write-only browser credential UI. Never use the live test/enable control.
  await panel.getByRole('button',{name:'Configure Discord',exact:true}).click();
  await panel.getByRole('heading',{name:'Discord',exact:true}).waitFor();
  const credentials=panel.locator('.connector-credential-setup');
  const token=credentials.getByLabel('Bot token',{exact:true});
  assert.equal(await token.getAttribute('type'),'password');
  await token.fill(discordFixtureToken);
  const credentialSaved=first.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/api/configuration/stage-credentials');
  await credentials.getByRole('button',{name:'Save credentials',exact:true}).click();
  const receipt=await credentialSaved;
  assert.equal(receipt.status(),200);
  assert(!(await receipt.text()).includes(discordFixtureToken));
  await credentials.getByRole('button',{name:'Check saved authentication',exact:true}).waitFor();
  assert.equal(await token.inputValue(),'');
  const users=panel.getByRole('textbox',{name:'Allowed users',exact:true});
  await users.fill('456');
  const usersSaved=first.page.waitForResponse(r=>r.request().method()==='PATCH'&&new URL(r.url()).pathname==='/api/configuration');
  await users.locator('xpath=ancestor::form').getByRole('button',{name:'Save Discord changes for local',exact:true}).click();
  assert.equal((await usersSaved).status(),200);
  await checkConfiguration(first,'After web edits','codex','baseline',true);
  await first.page.getByRole('button',{name:'Sign out',exact:true}).click();
  await first.page.getByRole('heading',{name:'Sign in',exact:true}).waitFor();
  assert.equal(await first.page.evaluate(async()=> (await fetch('/api/workspace')).status),401);
  await first.context.close();
  stop();
  const secondId=start();
  assert(secondId && secondId!==firstId,'Must recreate, not merely restart the original container');
  await ready();
  const second=await newPage();
  await logIn(second);
  await selectLocal(second);
  await second.page.getByText(expectedReply,{exact:true}).waitFor();
  await second.page.getByRole('button',{name:'Configuration',exact:true}).click();
  const retained=second.page.locator('#workspace-configuration').getByRole('combobox',{name:'Default backend',exact:true});
  assert.equal(await retained.inputValue(),'codex');
  const secondPanel=second.page.locator('#workspace-configuration');
  await secondPanel.getByRole('combobox',{name:'Backend profile',exact:true}).selectOption('soulsteads');
  assert.equal(await secondPanel.getByRole('combobox',{name:'Endpoint and model preset',exact:true}).inputValue(),'baseline');
  await checkConfiguration(second,'After container replacement','codex','baseline',true);
  assert.equal(providerRequests,1,'Recreation must not replay a prompt');
  await second.context.close();
  stop();
  // Verify the actual persisted private values without exposing them in stdout.
  const persistedCheck=[
    'const fs=require("node:fs"),path=require("node:path"),assert=require("node:assert/strict");',
    'const [manifest,fixture]=process.argv.slice(1);',
    'const cfg=JSON.parse(fs.readFileSync(manifest,"utf8")).agents[0].config;',
    'assert.equal(cfg.acp.defaultBackend,"codex");',
    'assert.equal(cfg.acp.backends.soulsteads.workspaceHarnessProvider.selected,"baseline");',
    'assert.equal(cfg.acp.backends.soulsteads.env.HARNESS_BASE_URL,"http://127.0.0.1:18191/v1");',
    'assert.equal(cfg.acp.backends.soulsteads.sessionDefaults.model,"baseline-model");',
    'assert.equal(cfg.telegram.enabled,false); assert.deepEqual(cfg.telegram.allowedUsers,["123"]); assert.equal(cfg.telegram.token,"123:synthetic_private_container");',
    'assert.equal(cfg.discord.enabled,false); assert.deepEqual(cfg.discord.allowedUsers,["456"]); assert.equal(cfg.discord.botToken,"synthetic-container-discord");',
    'assert(!fs.existsSync(path.join(fixture,"unexpected-launch")));'
  ].join('\n');
  oneshot(['-e',persistedCheck,manifest,endpointFixture],{entrypoint:'node',label:'Persisted connector and endpoint verification; inert native fixture not launched'});
  assert.equal(oneshot(['-e',launcherProbe,manifest,root],{entrypoint:'node',label:'Retained reviewed Pi launcher fingerprint'}).trim(),installedLauncher);
  assert.deepEqual(errors,[]);
  assert.throws(()=>oneshot(['workspace','issue-enrollment','--directory',root+'/workspace'],{tty:true,label:'Second enrollment'}),'Enrolled owner must not be replaced');
  if(recovery){
    const enrolledDigest=oneshot(['-ec','sha256sum "$1"','sh',root+'/workspace/workspace-owner.json'],{entrypoint:'sh',label:'Enrolled owner verifier before refused recovery code'});
    assert.throws(()=>invoke('python3',['tests/fixtures/container-enrollment-pty.py',engine,'run','--rm','-it','--pull=never','--log-driver','none','--network','none',...common,image,'workspace','issue-enrollment','--directory',root+'/workspace'],{label:'Refuse recovery code for enrolled owner'}));
    assert.equal(oneshot(['-ec','sha256sum "$1"','sh',root+'/workspace/workspace-owner.json'],{entrypoint:'sh',label:'Enrolled owner verifier unchanged'}),enrolledDigest);
    console.log(engine+': existing owner refused recovery code and verifier stayed unchanged.');
  }
  console.log(engine+': fresh private volume, setup-only owner and reviewed installed Pi web staging, Chromium owner enrollment, actual bundled Pi local reply, disabled CLI/browser connector setup, approved staged endpoint and backend selection, logout, container replacement, retained transcript/owner/settings, no replay or native fixture launch passed.');
}finally{
  if(browser)await browser.close();
  cleanup();
  provider.closeAllConnections();
  provider.close();
}
