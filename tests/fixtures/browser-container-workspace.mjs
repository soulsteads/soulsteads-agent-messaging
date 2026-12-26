// Container acceptance test using actual packaged Messaging and Pi with a local fixture provider.
// No external chat account, provider credential, or untrusted browser origin is used.
import assert from 'node:assert/strict';
import {execFileSync} from 'node:child_process';
import {once} from 'node:events';
import {createServer} from 'node:http';
import {randomBytes} from 'node:crypto';
import {resolve} from 'node:path';
import {fileURLToPath, pathToFileURL} from 'node:url';

const [engine, image] = process.argv.slice(2);
assert(['docker','podman'].includes(engine) && image);
const id = 'messaging-workspace-' + randomBytes(8).toString('hex');
const compose = engine === 'docker';
const volume = compose ? id + '_data' : id;
const root = '/data/home/.soulsteads/messaging/workspace';
const manifest = root + '/workspace.json';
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
  assert.equal((await view.context.request.get('/api/workspace')).status(),200);
}
try{
  if(!compose)cli(['volume','create',volume],{label:'Create Podman test volume'});
  // A truly empty named volume must work as the shipped UID, with no root chown helper.
  oneshot(['-ec','test "$(id -u)" = 10001; test "$(stat -c "%u:%a" /data)" = 10001:700; test -w "$HOME"'],
    {entrypoint:'sh',label:'Initial volume ownership'});
  const prepared=oneshot(['workspace','setup','--prepare','--backend','pi','--port',String(port)],{label:'Workspace setup'});
  assert(prepared.includes('Prepared '+origin+'/; nothing started.'), 'Preparation did not print the exact URL');
  oneshot(['-ec','test "$(stat -c "%u:%a" "$1")" = 10001:600; test "$(stat -c "%u:%a" "$2")" = 10001:700','sh',manifest,root+'/workspace'],
    {entrypoint:'sh',label:'Private manifest and state modes'});
  let code=oneshot(['workspace','issue-enrollment','--directory',root+'/workspace'],{tty:true,label:'Owner enrollment terminal'}).trim();
  assert(/^swe_[A-Za-z0-9_-]{43}$/.test(code),'Owner enrollment CLI did not issue a code');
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
    'value.agents[0].config.acp.backends={pi:{env:{PI_CODING_AGENT_DIR:p,PI_OFFLINE:"1"}}};',
    'fs.writeFileSync(manifest,JSON.stringify(value));'
  ].join('\n');
  oneshot(['-e',setupProfile,manifest,'http://127.0.0.1:'+providerPort+'/v1'],{entrypoint:'node',label:'Disposable Pi native profile'});
  oneshot(['--check-startup','--config',manifest],{label:'Offline startup preflight'});
  const firstId=start();
  assert(firstId);
  await ready();
  const modulePath=process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
  const {chromium}=await import(modulePath?pathToFileURL(resolve(modulePath)).href:'playwright');
  browser=await chromium.launch({executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,chromiumSandbox:true});
  const first=await newPage();
  const errors=[], configResponses=[];
  first.page.on('pageerror',error=>errors.push({type:error.name,message:error.message.slice(0,180)}));
  first.page.on('response',response=>{
    if(new URL(response.url()).pathname==='/api/configuration')
      configResponses.push({method:response.request().method(),status:response.status()});
  });
  assert.equal((await first.context.request.get('/api/workspace')).status(),401);
  await first.page.getByRole('heading',{name:'Create the first owner account',exact:true}).waitFor();
  await first.page.getByLabel('One-time enrollment code',{exact:true}).fill(code);
  await first.page.getByLabel('Username',{exact:true}).fill('fixture-owner');
  await first.page.getByLabel('Password',{exact:true}).fill(password);
  const enrolled=first.page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/owner/enroll');
  await first.page.getByRole('button',{name:'Create account',exact:true}).click();
  assert.equal((await enrolled).status(),303);
  code=''; // Do not retain the already consumed enrollment code.
  await delay(550);
  await logIn(first);
  async function checkConfiguration(label){
    const response=await first.context.request.get('/api/configuration');
    const view=response.ok()?await response.json():null;
    const agents=view?.agents?.map(a=>({id:a.id,defaultBackend:a.defaultBackend}));
    console.log(label+' configuration status '+response.status()+' agents '+JSON.stringify(agents??[]));
    assert.equal(response.status(),200);
    assert(agents.some(agent=>agent.id==='local'&&agent.defaultBackend==='pi'));
  }
  await checkConfiguration('Before first turn');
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
    const response=await first.context.request.get('/api/agents/local/chat');
    assert.equal(response.status(),200);
    const chat=await response.json();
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
  await checkConfiguration('After completed first turn');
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
  await panel.locator('section').filter({has:first.page.getByRole('heading',{name:'Agent backend',exact:true})}).getByRole('button',{name:'Save changes',exact:true}).click();
  assert.equal((await saved).status(),200);
  await first.page.getByRole('button',{name:'Sign out',exact:true}).click();
  await first.page.getByRole('heading',{name:'Sign in',exact:true}).waitFor();
  assert.equal((await first.context.request.get('/api/workspace')).status(),401);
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
  assert.equal(providerRequests,1,'Recreation must not replay a prompt');
  await second.context.close();
  stop();
  assert.throws(()=>oneshot(['workspace','issue-enrollment','--directory',root+'/workspace'],{tty:true,label:'Second enrollment'}),'Enrolled owner must not be replaced');
  console.log(engine+': fresh private volume, exact loopback URL, Chromium owner enrollment, actual bundled Pi local reply, config edit, logout, container replacement, retained transcript/owner/settings, no replay passed.');
}finally{
  if(browser)await browser.close();
  cleanup();
  provider.closeAllConnections();
  provider.close();
}
