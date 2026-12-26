import assert from 'node:assert/strict';
import {spawn} from 'node:child_process';
import {once} from 'node:events';
import {appendFile, mkdir, mkdtemp, readFile, realpath, rm, stat, writeFile} from 'node:fs/promises';
import {createServer} from 'node:http';
import {tmpdir} from 'node:os';
import {join} from 'node:path';
import {createInterface} from 'node:readline';
import {fileURLToPath} from 'node:url';
import {setTimeout as sleep} from 'node:timers/promises';

// Opt-in: run under network isolation with a disposable HOME and loopback only.
const toolResult = 'CLAUDE_ACP_MCP_EXECUTED';
const fixtureModel = 'claude-sonnet-4-6';
const fixtureHaiku = 'claude-haiku-4-5-20251001';
const fixtureWrite = 'CLAUDE_ACP_NATIVE_WRITE';
const projectContext = 'CLAUDE_ACP_PROJECT_CONTEXT';

if (process.argv[2] === '--fixture-mcp') {
  // Only the named, read-only tool on this isolated fixture server has an effect.
  await appendFile(process.argv[3],'spawned\n');
  const lines = createInterface({input: process.stdin});
  for await (const line of lines) {
    const {id, method, params} = JSON.parse(line);
    await appendFile(process.argv[3],`${method}\n`);
    if (id === undefined) continue;
    const result = method === 'initialize'
      ? {protocolVersion: params.protocolVersion, serverInfo: {name: 'fixture', version: '1'}, capabilities: {tools: {}}}
      : method === 'tools/list'
      ? {tools: [{name: 'probe', description: 'Return a synthetic marker', inputSchema: {type: 'object', properties: {}, additionalProperties: false}}]}
      : method === 'tools/call' && params.name === 'probe'
      ? {content: [{type: 'text', text: toolResult}]}
      : method === 'ping' ? {} : undefined;
    console.log(JSON.stringify({jsonrpc: '2.0', id, ...(result ? {result} : {error: {code: -32601, message: 'Unknown fixture method'}})}));
  }
  process.exit(0);
}

const [adapterArg, nativeArg, lane] = process.argv.slice(2);
assert.ok(adapterArg && nativeArg && (lane === undefined || lane === '--model-labels'),
  'Usage: node claude-backend.mjs <claude-acp-rust> <claude> [--model-labels]');
const [adapter, claude] = await Promise.all([realpath(adapterArg), realpath(nativeArg)]);
const root = await realpath(await mkdtemp(join(tmpdir(), 'claude-acp-test-')));
const project = join(root, 'project'), foreign = join(root, 'foreign'), home = join(root,'home');
const target = join(project, 'approved.txt'), denied = join(project, 'denied.txt');
const requests = [];
let held, heldClosed = false, child, wireSequence = 0;
const hasFile = path => stat(path).then(s=>s.isFile(), e=>{if(e.code==='ENOENT') return false; throw e;});
const mainRequests = () => requests.filter(r=>r.stream);
const lastText = body => {
  const content = body.messages.at(-1)?.content;
  return typeof content==='string' ? content : content.map(x=>x.text??'').join('\n');
};
const waitFor = async (predicate, message) => {
  for (let i=0; i<200; i++) {
    if (predicate()) return;
    await sleep(50);
  }
  assert.fail(message);
};
const server = createServer(async (req, res) => {
  try {
    assert.equal(new URL(req.url,'http://localhost').pathname, '/v1/messages');
    assert.equal(req.method,'POST');
    let text='';
    for await (const part of req) text += part;
    const body = JSON.parse(text);
    requests.push(body);
    const input = lastText(body);
    const contents = body.messages.at(-1).content;
    const result = Array.isArray(contents) ? contents.find(x=>x.type === 'tool_result') : null;
    const tool = result ? null : input.includes('MCP probe')
      ? {name: 'mcp__fixture__probe', input: {}}
      : input.includes('File probe')
      ? {name: 'Write', input: {file_path: input.includes('deny') ? denied : target, content: fixtureWrite}}
      : null;
    const id = `msg_fixture_${++wireSequence}`;
    const response = {id, type:'message', role:'assistant', model:body.model, content:[], stop_reason:null, stop_sequence:null, usage:{input_tokens:51,output_tokens:1}};
    if (!body.stream) {
      res.writeHead(200, {'content-type':'application/json'});
      res.end(JSON.stringify({...response, stop_reason:'end_turn',content:[{type:'text',text:'fixture auxiliary response'}]}));
      return;
    }
    res.writeHead(200, {'content-type':'text/event-stream','cache-control':'no-cache'});
    const emit = data => res.write(`event: ${data.type}\ndata: ${JSON.stringify(data)}\n\n`);
    emit({type:'message_start',message:response});
    // Claude may include the cancelled user text in the next request. Hold only
    // its first occurrence so the next request can prove recovery.
    if (!held && input.includes('Hold this model turn')) {
      held = res;
      res.once('close', ()=>heldClosed = true);
      return;
    }
    const marker = result ? 'Tool turn settled.' : 'Ordinary Claude reply.';
    emit({type:'content_block_start',index:0,content_block:tool?{type:'tool_use',id:`toolu_${wireSequence}`,name:tool.name,input:{}}:{type:'text',text:''}});
    emit({type:'content_block_delta',index:0,delta:tool?{type:'input_json_delta',partial_json:JSON.stringify(tool.input)}:{type:'text_delta',text:marker}});
    emit({type:'content_block_stop',index:0});
    emit({type:'message_delta',delta:{stop_reason:tool?'tool_use':'end_turn',stop_sequence:null},usage:{output_tokens:8}});
    emit({type:'message_stop'});
    res.end();
  } catch (e) {
    console.error('Fixture provider failure:', e.message);
    res.destroy(e);
  }
});

let pending = new Map(), frames = [], approvals = [], stderr = '';
function write(message) {child.stdin.write(`${JSON.stringify({jsonrpc:'2.0', ...message})}\n`);}
function request(method, params) {
  const id = ++wireSequence;
  return new Promise((resolve, reject) => {
    const timeout = setTimeout(()=>{pending.delete(id);reject(new Error(`Timed out: ${method}`));}, 14000);
    pending.set(id, [resolve,reject,timeout]);
    write({id,method,params});
  });
}
function updates(id, type) {
  return frames.filter(frame=>frame.method==='session/update' && frame.params.sessionId===id && frame.params.update.sessionUpdate===type).map(f=>f.params.update);
}
function approvalsFor(id) {return approvals.filter(frame=>frame.params.sessionId===id);}
async function decision(id, count, allow, file) {
  await waitFor(()=>approvalsFor(id).length >= count, 'Claude ACP made no permission request');
  const frame = approvalsFor(id)[count-1];
  const tool = frame.params.toolCall;
  assert.equal(tool.kind,'edit');
  assert.deepEqual(tool.rawInput,{file_path:file, content:fixtureWrite});
  assert.equal(await hasFile(file), false);
  const option = frame.params.options.find(o=>o.kind===(allow?'allow_once':'reject_once'));
  assert.ok(option);
  write({id:frame.id,result:{outcome:{outcome:'selected',optionId:option.optionId}}});
}
async function launch() {
  pending = new Map(); frames=[]; approvals=[]; stderr='';
  child=spawn(adapter,[],{cwd:project,env:{PATH:'/usr/bin:/bin',HOME:home,TMPDIR:tmpdir(),CLAUDE_CONFIG_DIR:join(home,'.claude'),CLAUDE_CODE_EXECUTABLE:claude,
    ANTHROPIC_BASE_URL:`http://127.0.0.1:${server.address().port}`,ANTHROPIC_API_KEY:'synthetic-loopback-fixture-only',ANTHROPIC_DEFAULT_SONNET_MODEL:fixtureModel,ANTHROPIC_DEFAULT_HAIKU_MODEL:fixtureHaiku,CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC:'1',DISABLE_AUTOUPDATER:'1',
    ...(lane === '--model-labels' ? {ANTHROPIC_MODEL:fixtureModel} : {})},stdio:['pipe','pipe','pipe']});
  child.stderr.on('data', bytes=>stderr=(stderr+bytes).slice(-2000));
  createInterface({input:child.stdout}).on('line',line=>{
    const frame = JSON.parse(line);
    if (frame.method === 'session/request_permission') {approvals.push(frame);return;}
    if (frame.method) {frames.push(frame);return;}
    if (!pending.has(frame.id)) return;
    const [resolve,reject,timeout] = pending.get(frame.id);
    pending.delete(frame.id);
    clearTimeout(timeout);
    if(frame.error) reject(new Error(JSON.stringify(frame.error)));
    else resolve(frame.result);
  });
  const init=await request('initialize',{protocolVersion:1,clientCapabilities:{},clientInfo:{name:'backend-fixture',version:'1'}});
  assert.equal(init.agentInfo.name,'soulsteads-claude-acp-rust');
  assert.equal(init.agentCapabilities.loadSession,true);
}
async function stop() {
  if(!child || child.exitCode!==null || child.signalCode!==null) return;
  const exit = once(child,'exit');
  child.stdin.end();
  const dead = setTimeout(()=>child.kill('SIGKILL'),7000);
  try {
    const [code,signal]=await exit;
    assert.equal(signal,null);
    assert.equal(code,0,stderr);
  } finally {clearTimeout(dead);}
}
const config = (sessionId, configId, value) => request('session/set_config_option',{sessionId, configId, value});
const prompt = (sessionId, text, extra=[]) => request('session/prompt',{sessionId,prompt:[{type:'text',text},...extra]});
const current = (snapshot,id) => snapshot.configOptions.find(option=>option.id===id)?.currentValue;

async function checkModelLabels() {
  const option = (snapshot, value) => snapshot.configOptions.find(o=>o.id==='model').options.find(o=>o.value===value).name;
  const opened = await request('session/new',{cwd:project,mcpServers:[]});
  const id = opened.sessionId;
  const resume = () => request('session/resume',{sessionId:id,cwd:project});
  const defaults = [];
  for (const [phase, before] of [['new',opened],['resumed',null]]) {
    if (!before) {await stop(); await launch();}
    const start = requests.length;
    const ready = before ?? await resume();
    assert.equal(ready.sessionId,id);
    assert.equal(requests.length,start,'Opening a picker must not use inference');
    assert.equal(current(ready,'model'),'default');
    assert.equal(ready.models.currentModelId,'default');
    const probeText = `Model override probe: ${phase}`;
    assert.equal((await prompt(id,probeText)).stopReason,'end_turn');
    const fresh = requests.slice(start).filter(r=>r.stream &&
      JSON.stringify(r.messages.at(-1)?.content).includes(probeText));
    assert.ok(fresh.length > 0,`${phase}: no new Messages request for the probe`);
    const actual = fresh.at(-1).model;
    assert.equal(actual,fixtureModel,'Native CLI did not apply the host override');
    const settled = await resume();
    assert.equal(current(settled,'model'),'default');
    assert.equal(settled.models.currentModelId,'default');
    const initial = option(ready,'default');
    const expected = `${initial.split(' · ')[0]} · ${actual}`;
    defaults.push({phase, initial, base:initial.split(' · ')[0], settled:option(settled,'default'), expected,
      legacy:settled.models.availableModels.find(m=>m.modelId==='default').name,
      update:updates(id,'config_option_update').at(-1)?.configOptions.find(o=>o.id==='model').options.find(o=>o.value==='default').name});
  }
  assert.deepEqual(defaults.map(({phase,settled})=>[phase,settled]),
    defaults.map(({phase,expected})=>[phase,expected]), 'Current selector labels disagree with Messages requests');
  for (const {phase,initial,base,expected,legacy,update} of defaults) {
    assert.equal(initial,base,`${phase}: catalog estimate shown as the active model before evidence`);
    assert.equal(legacy,expected,`${phase}: legacy session model label disagrees with config option`);
    assert.equal(update,expected,`${phase}: existing clients did not receive the new label`);
  }

  const before = requests.length;
  const haiku = await config(id,'model','haiku');
  assert.equal(current(haiku,'model'),'haiku');
  assert.ok(option(haiku,'haiku').endsWith(` · ${fixtureHaiku}`));
  assert.equal(requests.length,before,'Selecting an explicit alias must not use inference');
  assert.equal((await prompt(id,'After changing to an explicit alias')).stopReason,'end_turn');
  assert.equal(mainRequests().at(-1).model,fixtureHaiku);
  const afterHaiku = requests.length;
  const back = await config(id,'model','default');
  assert.equal(current(back,'model'),'default');
  assert.equal(requests.length,afterHaiku,'Returning to default must not use inference');
  assert.equal((await prompt(id,'After actively changing back to the default alias')).stopReason,'end_turn');
  const after = mainRequests().at(-1).model;
  assert.notEqual(after,fixtureModel,'An explicit return to default differs from the startup override');
  assert.ok(option(back,'default').endsWith(` · ${after}`),'set_model did not replace the observed label');
  assert.equal(option(await resume(),'default'),option(back,'default'));
  await request('session/close',{sessionId:id});
  console.log('Claude current model labels match Messages on new, resumed, and explicitly changed sessions');
}

async function checkFullBackend() {
  const mcpServers=[{name:'fixture',command:process.execPath,args:[fileURLToPath(import.meta.url),'--fixture-mcp',join(root,'mcp-ledger')],env:[]}];
  const opened = await request('session/new',{cwd:project,mcpServers});
  const id = opened.sessionId;
  assert.match(id,/^[a-f0-9-]{36}$/);
  assert.ok(updates(id,'available_commands_update').flatMap(x=>x.availableCommands).some(c=>c.name==='backend-fixture'));
  assert.equal(requests.length,0,'Discovery alone must not invoke a model');

  // Explicit settings on the exact running session must change the next native request.
  assert.equal(current(await config(id,'model','sonnet'),'model'),'sonnet');
  assert.equal(current(await config(id,'reasoning_effort','high'),'reasoning_effort'),'high');
  await request('session/set_mode',{sessionId:id,modeId:'plan'});
  assert.ok(updates(id,'current_mode_update').some(x=>x.currentModeId==='plan'));
  await request('session/set_mode',{sessionId:id,modeId:'default'});
  const turn = await prompt(id,'/backend-fixture Keep ARG Case');
  assert.equal(turn.stopReason,'end_turn');
  assert.equal(updates(id,'agent_message_chunk').map(x=>x.content.text).join(''),'Ordinary Claude reply.');
  const first = mainRequests().at(-1);
  assert.equal(first.model,fixtureModel);
  assert.equal(first.output_config?.effort,'high','Claude did not apply the selected effort');
  assert.match(lastText(first),/CLAUDE_ACP_SKILL_MARKER[\s\S]*Keep ARG Case/);
  assert.ok(JSON.stringify([first.system,first.messages]).includes(projectContext),'Native Claude did not load the project CLAUDE.md');
  const image = 'iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR4nGPQUk3+DwAC4QGySISNngAAAABJRU5ErkJggg==';
  assert.equal(current(await config(id,'model','haiku'),'model'),'haiku');
  assert.equal((await prompt(id,'Inspect fixture image',[{type:'image',mimeType:'image/png',data:image}])).stopReason,'end_turn');
  const second = mainRequests().at(-1);
  assert.equal(second.model,fixtureHaiku);
  const actualImage = second.messages.at(-1).content.find(x=>x.type==='image');
  assert.equal(actualImage?.source?.media_type,'image/png');
  assert.equal(actualImage?.source?.data,image,'Image did not reach native provider intact');
  await config(id,'model','sonnet');
  console.log('ACP native initialization, skill and CLAUDE.md, two models, effort, modes, image, and streaming passed');

  const mcp = prompt(id,'MCP probe');
  await waitFor(()=>approvalsFor(id).length || mainRequests().some(x=>JSON.stringify(x.messages).includes(toolResult)), 'Native MCP tool did not run or ask');
  if (approvalsFor(id).length) {
    const frame=approvalsFor(id).at(-1);
    assert.deepEqual(frame.params.toolCall.rawInput,{});
    const option=frame.params.options.find(o=>o.kind==='allow_once');
    assert.ok(option);
    write({id:frame.id,result:{outcome:{outcome:'selected',optionId:option.optionId}}});
  }
  assert.equal((await mcp).stopReason,'end_turn');
  assert.ok(mainRequests().some(x=>JSON.stringify(x.messages.at(-1).content).includes(toolResult)));
  const ledger = (await readFile(join(root,'mcp-ledger'),'utf8')).trim().split('\n');
  assert.equal(ledger.filter(method=>method==='tools/call').length,1);
  console.log('ACP stdio MCP tool reached real Claude and returned its marker');

  for (const [choice,file] of [['allow',target],['deny',denied]]) {
    const count = approvalsFor(id).length;
    const turn = prompt(id,`File probe ${choice}`);
    await decision(id,count+1,choice==='allow',file);
    assert.equal((await turn).stopReason,'end_turn');
    if (choice==='allow') assert.equal(await readFile(file,'utf8'),fixtureWrite);
    else assert.equal(await hasFile(file),false);
  }
  console.log('Direct ACP native Write approves once and denies with verified file effects');

  const cancelling = prompt(id,'Hold this model turn');
  await waitFor(()=>held,'Model stream was never held');
  write({method:'session/cancel',params:{sessionId:id}});
  assert.equal((await cancelling).stopReason,'cancelled');
  await waitFor(()=>heldClosed,'Cancelled stream never disconnected');
  assert.equal((await prompt(id,'Recovery on the same native process')).stopReason,'end_turn');
  await stop();
  await launch();
  const sessions = await request('session/list',{cwd:project});
  assert.deepEqual(sessions.sessions.map(s=>s.sessionId),[id]);
  const before = mainRequests().length;
  await assert.rejects(request('session/resume',{sessionId:id,cwd:foreign}));
  const resumed = await request('session/resume',{sessionId:id,cwd:project});
  assert.equal(resumed.sessionId,id);
  assert.equal(updates(id,'agent_message_chunk').length,0,'Resume must not replay prior text');
  assert.equal(mainRequests().length,before);
  assert.equal((await prompt(id,'After backend restart')).stopReason,'end_turn');
  assert.match(JSON.stringify(mainRequests().at(-1).messages),/CLAUDE_ACP_SKILL_MARKER/);
  await request('session/close',{sessionId:id});
  console.log('ACP cancellation aborted real CLI HTTP stream; session survived and resumed after process restart');
}

try {
  for (const dir of [project,foreign,home]) await mkdir(dir,{mode:0o700});
  await writeFile(join(project,'CLAUDE.md'),`${projectContext}\n`);
  const skillDir=join(project,'.claude','skills','backend-fixture');
  await mkdir(skillDir,{recursive:true});
  await writeFile(join(skillDir,'SKILL.md'),'---\nname: backend-fixture\ndescription: Backend fixture skill\n---\n\nCLAUDE_ACP_SKILL_MARKER\n$ARGUMENTS\n');
  server.listen(0,'127.0.0.1');
  await once(server,'listening');
  await launch();
  if (lane === '--model-labels') await checkModelLabels();
  else await checkFullBackend();
} catch (e) {
  console.error('Backend fixture context:', {stderr, models:mainRequests().map(b=>b.model), approvals:approvals.map(x=>x.params.toolCall.kind)});
  throw e;
} finally {
  try {await stop();} finally {
    if(server.listening) {server.closeAllConnections();await new Promise(resolve=>server.close(resolve));}
    await rm(root,{recursive:true,force:true});
  }
}
