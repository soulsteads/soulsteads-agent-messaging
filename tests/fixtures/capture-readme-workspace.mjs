import assert from 'node:assert/strict';
import {spawn, execFileSync} from 'node:child_process';
import {readFile,writeFile,mkdir,mkdtemp,rm,realpath} from 'node:fs/promises';
import {createServer} from 'node:net';
import {once} from 'node:events';
import {tmpdir} from 'node:os';
import {resolve,join} from 'node:path';
import {pathToFileURL} from 'node:url';
import {createHash} from 'node:crypto';
const {chromium} = await import(pathToFileURL(resolve(process.env.SOULSTEADS_PLAYWRIGHT_MODULE)).href);
const binary = await realpath('target/debug/soulsteads-messaging');
const fixture = await realpath('target/debug/acp-fixture');
const out = await realpath(process.env.SCREENSHOT_DIR);
const root = await mkdtemp(join(tmpdir(),'messaging-screenshot-'));
let browser, gateway;
try {
  for (const dir of ['work','agents','agents/releases','agents/operations','agents/research']) await mkdir(join(root,dir),{mode:0o700});
  const listener = createServer();
  listener.listen(0,'127.0.0.1');
  await once(listener,'listening');
  const origin = 'http://127.0.0.1:'+listener.address().port;
  await new Promise((ok,reject)=>listener.close(e=>e?reject(e):ok()));
  const manifest=join(root,'gateway.json');
  const updates=[
    {update:{sessionUpdate:'tool_call',toolCallId:'read-1',title:'read',kind:'read',status:'completed',rawInput:{filePath:'CHANGELOG.md'}}},
    {update:{sessionUpdate:'tool_call',toolCallId:'shell-1',title:'bash',kind:'execute',status:'completed',rawInput:{command:'git log -5 --oneline'}}},
  ];
  const reply='**Release notes are ready.**\n\n- Improved session recovery so work can resume after a restart.\n- Clarified setup and connection diagnostics.\n- Kept publishing separate for review.\n\n```file release-notes.md\n# Release notes\n- Improved session recovery\n- Clearer connection diagnostics\n```';
  const approvalScript=join(root,'approval-script.json');
  await writeFile(approvalScript,JSON.stringify([{
    updates:[{update:{sessionUpdate:'tool_call',toolCallId:'approval-tool',title:'Run release tests',kind:'execute',status:'in_progress',rawInput:{command:'cargo test --locked'}}}],
    request:{jsonrpc:'2.0',id:900,method:'session/request_permission',params:{sessionId:'fixture',toolCall:{toolCallId:'approval-tool',title:'Run release tests',kind:'execute',rawInput:{command:'cargo test --locked'}},options:[{optionId:'allow-once',kind:'allow_once'},{optionId:'deny-once',kind:'reject_once'}]}},
    expectedPermissionOutcome:{outcome:'selected',optionId:'deny-once'}
  }]),{mode:0o600});
  const scripted=join(root,'release-script.json');
  await writeFile(scripted,JSON.stringify([{updates,text:reply,stopReason:'end_turn'}]),{mode:0o600});
  const common={rateLimitSeconds:0,toolMessages:{mode:'events',showArguments:true}};
  await writeFile(manifest,JSON.stringify({
    stateDir:join(root,'agents'),
    agents:[
      {id:'releases',config:{...common,acp:{command:fixture,args:[],env:{ACP_FIXTURE_MATRIX_SCRIPT:scripted,ACP_FIXTURE_MATRIX_COUNTER:join(root,'counter')}}}},
      {id:'operations',config:{...common,acp:{command:fixture,args:[],env:{ACP_FIXTURE_MATRIX_SCRIPT:approvalScript,ACP_FIXTURE_MATRIX_COUNTER:join(root,'approval-counter')}}}},
      {id:'research',config:{...common,acp:{command:fixture,args:['--echo-prompt']}}},
    ],
    privateWorkspace:{directory:join(root,'work'),owner:'fixture-owner',origin,browserLogin:true,agents:['releases','operations','research'],toolApprovals:true,configurationEditor:false}
  }),{mode:0o600});
  const key=execFileSync(binary,['workspace','issue-key','--directory',join(root,'work')],{cwd:root,env:{},stdio:'pipe'}).toString().trim();
  assert.ok(key.startsWith('swk_'));
  execFileSync(binary,['--check-config','--config',manifest],{cwd:root,env:{},stdio:'pipe'});
  gateway=spawn(binary,['--serve','--config',manifest],{cwd:root,env:{},stdio:['ignore','ignore','pipe']});
  gateway.stderr.resume();
  browser=await chromium.launch({executablePath:'/usr/bin/google-chrome',chromiumSandbox:true});
  const context=await browser.newContext({baseURL:origin,viewport:{width:1440,height:900}});
  context.setDefaultTimeout(15000);
  for(let i=0;i<100;i++){try{if((await context.request.get('/login',{timeout:500})).status()===200)break;}catch{} if(i===99)throw Error('Workspace did not start');await new Promise(r=>setTimeout(r,100));}
  const page=await context.newPage();
  await page.goto('/');
  await page.getByLabel('Workspace access key').fill(key);
  const login=page.waitForResponse(r=>new URL(r.url()).pathname==='/login'&&r.request().method()==='POST');
  await page.getByRole('button',{name:'Sign in',exact:true}).click();
  assert.equal((await login).status(),303);
  await page.getByRole('button',{name:'releases',exact:true}).click();
  const mark=page.locator('.brand-mark');
  await mark.waitFor();
  await page.waitForFunction(()=>document.querySelector('.brand-mark').complete && document.querySelector('.brand-mark').naturalWidth>0);
  assert.equal(await mark.getAttribute('src'),'/favicon.svg');
  const favicon=await context.request.get('/favicon.svg');
  assert.ok(favicon.ok());
  assert.deepEqual(await favicon.body(),await readFile('assets/favicon.svg'));
  const send=async text=>{
    await page.getByRole('textbox',{name:'Message',exact:true}).fill(text);
    await page.getByRole('button',{name:'Send message'}).click();
  };
  await send('Check the latest changes and draft release notes I can share.');
  await page.getByRole('button',{name:'Download release-notes.md',exact:true}).waitFor();
  await page.waitForFunction(()=>document.querySelector('#activity-count').textContent.includes('2 actions'));
  assert.equal(await page.locator('#activity-drawer').getAttribute('open'),null);
  await page.locator('#detail-heading').focus();
  await page.screenshot({path:join(out,'private-workspace-demo.png'),animations:'disabled'});
  await page.getByRole('button',{name:'operations',exact:true}).click();
  await send('Run the release tests before publishing.');
  const approve=page.getByRole('button',{name:'Approve once: Run release tests',exact:true});
  const deny=page.getByRole('button',{name:'Deny: Run release tests',exact:true});
  await approve.waitFor();
  assert.ok(await deny.isVisible());
  console.log('Fixture approval preview:', await page.locator('#approval-panel').innerText());
  await page.waitForFunction(()=>document.querySelector('#approval-panel')?.textContent.includes('cargo test --locked'));
  await page.locator('#detail-heading').focus();
  await page.screenshot({path:join(out,'private-workspace-approval.png'),animations:'disabled'});
  await deny.click();
  await page.waitForFunction(()=>document.querySelector('#approval-panel').hidden);
  for(const filename of ['private-workspace-demo.png','private-workspace-approval.png']) {
    const bytes=await readFile(join(out,filename));
    // Public documentation assets only. No access key, logs, or session files.
    console.log('CAPTURE_SHA256 '+filename+' '+createHash('sha256').update(bytes).digest('hex'));
    const base64=bytes.toString('base64');
    for(let i=0;i<base64.length;i+=2048) console.log('CAPTURE_PNG '+filename+' '+(i/2048)+' '+base64.slice(i,i+2048));
  }
} finally {
  await browser?.close();
  if(gateway && gateway.exitCode===null) {const done=once(gateway,'exit');gateway.kill('SIGTERM');const timer=setTimeout(()=>gateway.kill('SIGKILL'),4000);try{await done;}finally{clearTimeout(timer);}}
  await rm(root,{recursive:true,force:true});
}
