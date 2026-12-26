import assert from 'node:assert/strict';
import {spawn, execFileSync} from 'node:child_process';
import {once} from 'node:events';
import {mkdir, mkdtemp, readFile, readdir, realpath, rm, stat, writeFile} from 'node:fs/promises';
import {createServer} from 'node:http';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

// Opt-in: run with a real Claude Code binary and outbound networking disabled.
const [gatewayPath, claudePath] = process.argv.slice(2);
assert.ok(gatewayPath && claudePath, 'Usage: node browser-claude-code.mjs <gateway-binary> <claude-binary>');
const [gate, claude] = await Promise.all([realpath(gatewayPath), realpath(claudePath)]);
const modulePath = process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
const {chromium} = await import(modulePath ? pathToFileURL(resolve(modulePath)).href : 'playwright');
const root = await realpath(await mkdtemp(join(tmpdir(), 'claude-browser-')));
const state = join(root,'state'), directory = join(root,'workspace'), project = join(root,'project');
const home = join(root,'home'), config = join(root,'gateway.json');
const model = 'claude-sonnet-4-6';
const skill = 'workspace-fixture', canary = 'CLAUDE_WORKSPACE_SKILL_1138';
const writes = {allow:join(project,'approved.txt'),deny:join(project,'denied.txt')};
const requests=[], decisions=[];
const isFile = async path=>stat(path).then(s=>s.isFile(),()=>false);
const pause = ms=>new Promise(resolve=>setTimeout(resolve,ms));
function sse(res,body,marker,tool){
  const message={id:`msg_fixture_${requests.length}`,type:'message',role:'assistant',model:body.model,content:[],stop_reason:null,stop_sequence:null,usage:{input_tokens:32,output_tokens:1}};
  res.writeHead(200,{'content-type':'text/event-stream','cache-control':'no-cache'});
  const emit = data=>res.write(`event: ${data.type}\ndata: ${JSON.stringify(data)}\n\n`);
  emit({type:'message_start',message});
  const block=tool ? {type:'tool_use',id:`toolu_fixture_${requests.length}`,name:tool==='unsupported'?'Write':'Bash',input:{}} : {type:'text',text:''};
  const input=tool==='unsupported'?{file_path:join(project,'unsupported.txt'),content:'must-not-write'}:tool?{command:`printf 'workspace-${tool}\\n' > '${writes[tool]}'`,description:'Write only a disposable fixture marker'}:null;
  emit({type:'content_block_start',index:0,content_block:block});
  emit({type:'content_block_delta',index:0,delta:tool ? {type:'input_json_delta',partial_json:JSON.stringify(input)} : {type:'text_delta',text:marker}});
  emit({type:'content_block_stop',index:0});
  emit({type:'message_delta',delta:{stop_reason:tool ? 'tool_use' : 'end_turn',stop_sequence:null},usage:{output_tokens:8}});
  emit({type:'message_stop'}); res.end();
}
const provider=createServer(async(req,res)=>{
  try {
    const path=new URL(req.url,'http://127.0.0.1').pathname;
    if(req.method!=='POST' || path!=='/v1/messages') {res.writeHead(404,{'content-type':'application/json'});return res.end('{"type":"error","error":{"type":"not_found_error","message":"Unimplemented fixture route"}}');}
    let raw=''; for await(const part of req) raw+=part;
    const body=JSON.parse(raw); requests.push(body);
    const last=body.messages.at(-1)?.content;
    const contents=typeof last==='string' ? [{type:'text',text:last}] : last;
    const result=contents?.find(x=>x.type==='tool_result');
    const all=JSON.stringify(body.messages);
    const text=contents?.map(x=>x.text??'').join('\n')??'';
    const tool=!result && (text.includes('Request unsupported native Write') ? 'unsupported' : text.includes('Request fixture allowed write') ? 'allow' : text.includes('Request fixture denied write') ? 'deny' : undefined);
    if(result) decisions.push(result.is_error===true?'deny':'allow');
    const out=result?'CLAUDE_TOOL_SETTLED':text.includes(canary)?'CLAUDE_SKILL_EXECUTED':text.includes('Follow-up reads retained session')&&all.includes(canary)?'CLAUDE_SESSION_RETAINED':'CLAUDE_WORKSPACE_READY';
    if(body.stream) return sse(res,body,out,tool);
    assert.ok(!tool);
    res.writeHead(200,{'content-type':'application/json'});
    res.end(JSON.stringify({id:`msg_fixture_aux_${requests.length}`,type:'message',role:'assistant',model:body.model,content:[{type:'text',text:out}],stop_reason:'end_turn',stop_sequence:null,usage:{input_tokens:32,output_tokens:8}}));
  } catch (err) {res.writeHead(500);res.end();console.error('provider fixture error',err.name,err.message);}
});
let gateway,browser,stderr='';
async function stop(){
  if(!gateway || gateway.exitCode!==null || gateway.signalCode!==null) return;
  const done=once(gateway,'exit');gateway.kill('SIGTERM');
  const fallback=setTimeout(()=>gateway.kill('SIGKILL'),8000);
  try {const [code,signal]=await done;assert.equal(signal,null);assert.equal(code,0,stderr);} finally {clearTimeout(fallback);}
}
async function main(){
  for(const dir of [state,join(state,'local'),directory,project,home]) await mkdir(dir,{mode:0o700});
  const skillRoot=join(project,'.claude','skills',skill);
  await mkdir(skillRoot,{recursive:true,mode:0o700});
  await writeFile(join(skillRoot,'SKILL.md'),`---\nname: ${skill}\ndescription: Workspace probe skill\n---\n\n${canary}\nEcho fixture arguments: $ARGUMENTS\n`);
  provider.listen(0,'127.0.0.1');await once(provider,'listening');
  const spare=createServer().listen(0,'127.0.0.1');await once(spare,'listening');
  const origin=`http://127.0.0.1:${spare.address().port}`;
  await new Promise(resolve=>spare.close(resolve));
  const environment={HOME:home,PATH:'/usr/bin:/bin',TMPDIR:tmpdir(),LANG:'C.UTF-8'};
  const backend={CLAUDE_CODE_EXECUTABLE:claude,CLAUDE_CONFIG_DIR:join(home,'.claude'),ANTHROPIC_BASE_URL:`http://127.0.0.1:${provider.address().port}`,ANTHROPIC_API_KEY:'synthetic-loopback-fixture-only',ANTHROPIC_MODEL:model,CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC:'1',DISABLE_AUTOUPDATER:'1'};
  await writeFile(config,JSON.stringify({stateDir:state,agents:[{id:'local',config:{rateLimitSeconds:0,acp:{defaultBackend:'claude',backends:{claude:{agentHome:project,env:backend}}}}}],privateWorkspace:{directory,owner:'fixture-owner',origin,browserLogin:true,toolApprovals:true,agents:['local']}}),{mode:0o600});
  const key=execFileSync(gate,['workspace','issue-key','--directory',directory],{cwd:root,env:environment,timeout:8000}).toString().trim();
  execFileSync(gate,['--check-startup','--config',config],{cwd:root,env:environment,timeout:8000});
  async function start(){
    stderr='';gateway=spawn(gate,['--serve','--config',config],{cwd:root,env:environment,stdio:['ignore','ignore','pipe']});
    gateway.stderr.on('data',buf=>stderr=(stderr+buf).slice(-5000));
    for(let i=0;i<150;i++){assert.equal(gateway.exitCode,null,stderr);if(await fetch(origin+'/login').then(r=>r.ok,()=>false))return;await pause(30);}
    assert.fail('Gateway never ready');
  }
  await start();
  browser=await chromium.launch({executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE || undefined});
  async function signIn(){
    const context=await browser.newContext({baseURL:origin,viewport:{width:390,height:744}});
    const page=await context.newPage();page.setDefaultTimeout(12000);
    const composer=page.getByLabel('Message',{exact:true});
    await page.goto('/');await page.getByLabel('Workspace access key').fill(key);await page.getByRole('button',{name:'Sign in',exact:true}).click();await composer.waitFor();
    return {context,page,composer};
  }
  let view=await signIn();
  const path='/api/agents/local/chat';
  const read = async()=> {
    const response = await view.context.request.get(path, {timeout: 5000});
    assert.equal(response.status(), 200);
    return response.json();
  };
  async function send(text){
    const receipt=view.page.waitForResponse(r=>r.request().method()==='POST' && new URL(r.url()).pathname===`${path}/turns`,{timeout:8000});
    await view.composer.fill(text);await view.page.getByRole('button',{name:'Send message',exact:true}).click();
    assert.equal((await receipt).status(),202);
  }
  async function done(num,marker){
    for(let i=0;i<400;i++){
      const snapshot=await read();const turn=snapshot.turns.at(-1);
      if(snapshot.turns.length===num&&turn.state!=='running'){
        assert.equal(turn.state,'completed',JSON.stringify(turn));assert.match(turn.reply,new RegExp(marker));return snapshot;
      }
      await pause(50);
    }
    assert.fail(`Turn ${num} did not settle`);
  }
  assert.equal((await read()).id,null);
  await view.composer.fill('/');
  await view.page.getByRole('button',{name:/^\/help\b/}).waitFor();
  assert.equal(await view.page.getByRole('button',{name:/\/workspace-fixture\b/}).count(),0);
  assert.equal(requests.length,0);
  await send('Warm the isolated Claude Code workspace');
  const first=await done(1,'CLAUDE_WORKSPACE_READY');
  await view.composer.fill('/workspace-f');
  const button=view.page.getByRole('button',{name:/\/workspace-fixture.*Workspace probe skill/});
  await button.click();assert.equal((await read()).turns.length,1);
  const draft=(await view.composer.inputValue()).trim();
  assert.equal(draft,`/${skill}`);
  await send(`${draft} Keep ARG Case`);await done(2,'CLAUDE_SKILL_EXECUTED');
  assert.ok(requests.some(body=>{const text=JSON.stringify(body.messages);return text.includes(canary)&&text.includes('Keep ARG Case');}),'Native skill must expand before inference');
  for(const [choice,num] of [['allow',3],['deny',4]]){
    await send(`Request fixture ${choice==='allow'?'allowed':'denied'} write`);
    const prompt=view.page.getByRole('button',{name:choice==='allow'?/^Approve once: /:/^Deny: /});
    await prompt.waitFor();
    assert.equal(await isFile(writes[choice]),false,'No write before the owner decision');
    await prompt.click();await done(num,'CLAUDE_TOOL_SETTLED');
    if(choice==='allow')assert.equal(await readFile(writes.allow,'utf8'),'workspace-allow\n');
    else assert.equal(await isFile(writes.deny),false);
  }
  await send('Request unsupported native Write');
  await done(5,'CLAUDE_TOOL_SETTLED');
  assert.equal(await isFile(join(project,'unsupported.txt')),false);
  assert.deepEqual(decisions,['allow','deny','deny']);
  async function transcripts(){
    const base=join(home,'.claude','projects');const found=[];
    for(const item of await readdir(base,{recursive:true}))if(/^[^/]+\/[0-9a-f-]{36}\.jsonl$/.test(item))found.push(item);
    assert.equal(found.length,1);
    return found[0];
  }
  const saved=await transcripts();await stop();await view.context.close();await start();view=await signIn();
  assert.equal((await read()).id,first.id);
  await send('Follow-up reads retained session');
  await done(6,'CLAUDE_SESSION_RETAINED');assert.equal(await transcripts(),saved);
  assert.ok(requests.every(x=>x.model===model || x.model?.includes('haiku')),'No unintended premium worker model');
  console.log('Claude Code Workspace: skill dispatch, Bash decisions, native Write refusal, and same-session restart passed.');
}
try {
  await main();
} finally {
  const cleanup = await Promise.allSettled([browser?.close(), stop()]);
  if (provider.listening) {
    provider.closeAllConnections();
    await new Promise(resolve=>provider.close(resolve));
  }
  await rm(root,{recursive:true,force:true});
  const failed = cleanup.filter(result=>result.status==='rejected');
  if (failed.length) throw new AggregateError(failed.map(result=>result.reason), 'Claude fixture cleanup failed');
}
