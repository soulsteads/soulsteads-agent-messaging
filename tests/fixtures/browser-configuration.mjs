import assert from 'node:assert/strict';
import {execFileSync, spawn} from 'node:child_process';
import {once} from 'node:events';
import {chmod, copyFile, mkdtemp, mkdir, readFile, realpath, rm, stat, writeFile} from 'node:fs/promises';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

const modulePath = process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
const {chromium} = await import(modulePath ? pathToFileURL(resolve(modulePath)).href : 'playwright');
const binary = await realpath(process.argv[2] ?? 'target/debug/soulsteads-messaging');
const fixture = await realpath(process.argv[3] ?? 'target/debug/acp-fixture');
const root = await realpath(await mkdtemp(join(tmpdir(), 'messaging-configuration-')));
const manifest = join(root, 'gateway.json');
const api = '/api/configuration';
const secretMarker = 'do-not-expose-this-fixture-credential';
let browser, child, failure;
async function halt() {
  if (!child || child.exitCode !== null || child.signalCode !== null) return;
  const done = once(child, 'exit');
  child.kill('SIGTERM');
  const deadline = setTimeout(() => child.kill('SIGKILL'), 4000);
  try { await done; } finally { clearTimeout(deadline); }
}
const socket = createServer();
socket.listen(0, '127.0.0.1');
await once(socket, 'listening');
const origin = 'http://127.0.0.1:' + socket.address().port;
await new Promise(ok => socket.close(ok));
const persisted = async () => JSON.parse(await readFile(manifest, 'utf8'));

async function start(request) {
  failure = '';
  child = spawn(binary, ['--serve', '--config', manifest], {cwd: root, env: {}, stdio: ['ignore','ignore','pipe']});
  child.stderr.on('data', data => { failure = (failure + data).slice(-4000); });
  for (let i = 0; i < 100; i++) {
    assert.equal(child.exitCode, null, failure);
    try { if ((await request.get('/login', {timeout: 250})).ok()) return; } catch {}
    await new Promise(ok => setTimeout(ok, 50));
  }
  assert.fail('Gateway startup timed out: ' + failure);
}
async function signIn(viewport, accessKey) {
  const context = await browser.newContext({baseURL: origin, viewport});
  context.setDefaultTimeout(8000);
  const page = await context.newPage();
  const errors = [];
  page.on('pageerror', e => errors.push(e.message));
  await page.goto('/');
  await page.getByLabel('Workspace access key').fill(accessKey);
  const signIn = page.waitForResponse(r => r.request().method() === 'POST' && new URL(r.url()).pathname === '/login');
  await page.getByRole('button', {name:'Sign in', exact:true}).click();
  assert.equal((await signIn).status(), 303);
  return {context,page,errors};
}
async function visit(viewport, accessKey) {
  const {context,page,errors} = await signIn(viewport, accessKey);
  const panel = page.locator('#workspace-configuration');
  const entry = page.getByRole('button',{name:'Configuration',exact:true});
  const externalRequests = [];
  page.on('request', request => {
    if (/^https?:/.test(request.url()) && new URL(request.url()).origin !== origin) externalRequests.push(request.url());
  });
  await entry.click();
  await panel.getByRole('heading',{name:'Connectors',exact:true}).waitFor();
  assert.equal(await page.locator('#workspace').isVisible(),false,'Settings replaces the chat canvas, not the sidebar');
  return {context,page,panel,entry,errors,externalRequests};
}
async function openTelegram(view) {
  await view.panel.getByRole('button',{name:'Configure Telegram',exact:true}).click();
  await view.panel.getByRole('heading',{name:'Telegram',exact:true}).waitFor();
  assert.equal(await view.page.locator('#connector-title').evaluate(el=>document.activeElement===el),true);
  const advanced=view.panel.locator('details[data-settings-group=advanced]');
  if (!await advanced.evaluate(el=>el.open)) await advanced.locator('summary').click();
  return view.panel.locator('fieldset').filter({has:view.page.getByLabel('Native slash commands',{exact:true})});
}
async function openAgentChat(view, agent) {
  const agentsMenu = view.page.getByRole('button',{name:'Agents',exact:true});
  await agentsMenu.waitFor({state:'visible'});
  if (await agentsMenu.getAttribute('aria-expanded') === 'false') await agentsMenu.click();
  await view.page.locator('#agents').getByRole('button',{name:agent,exact:true}).click();
  await view.page.locator('#detail-heading').filter({hasText:agent}).waitFor();
}
try {
  for (const dir of ['agents','agents/research','agents/build','work','harness-cwd','harness-home']) await mkdir(join(root,dir), {mode:0o700});
  const harnessFixture = join(root,'soulsteads-harness');
  const harnessConfig = join(root,'harness.toml');
  const providerAudit = join(root,'provider-audit');
  const rpcAudit = join(root,'provider-rpc-audit');
  const localUrl = 'http://127.0.0.1:18002/v1';
  const reviewedUrl = 'https://reviewed-fixture.example.invalid/v1';
  await copyFile(fixture,harnessFixture);
  await chmod(harnessFixture,0o700);
  await writeFile(harnessConfig,'# Test fixture; no real provider is contacted.\n',{mode:0o600});
  const source = {
    stateDir: join(root,'agents'),
    agents: [{id:'research',config:{
      acp:{command:fixture,args:['--echo-prompt'],backends:{copilot:{command:fixture,args:[]}}},
      telegram:{enabled:false,token:secretMarker},
    }},{id:'build',config:{telegram:{enabled:false,token:'12345:fixture-only',allowedUsers:['123']},acp:{
      command:fixture,args:['--echo-prompt'],defaultBackend:'soulsteads',
      backends:{soulsteads:{
        command:harnessFixture,args:['--config',harnessConfig,'--home',join(root,'harness-home'),'acp'],
        agentHome:join(root,'harness-cwd'),
        env:{HARNESS_BASE_URL:localUrl,HARNESS_API_KEY:secretMarker,
          ACP_FIXTURE_PROVIDER_AUDIT:providerAudit,ACP_FIXTURE_RPC_AUDIT:rpcAudit,
          ACP_FIXTURE_CONFIG_OPTIONS:JSON.stringify([{id:'model',category:'model',currentValue:'one',options:[{value:'one'},{value:'two'}]}])},
        sessionDefaults:{model:'one'},
        workspaceHarnessProvider:{baseline:'local',selected:'local',presets:[
          {id:'local',baseUrl:localUrl,model:'one'},
          {id:'reviewed',baseUrl:reviewedUrl,model:'two'},
        ]},
      }},
    }}}],
    privateWorkspace:{directory:join(root,'work'),owner:'fixture-owner',origin,browserLogin:true,agents:['research','build']},
  };
  await writeFile(manifest, JSON.stringify(source), {mode:0o600});
  const accessKey = execFileSync(binary,['workspace','issue-key','--directory',join(root,'work')], {cwd:root,env:{}}).toString().trim();
  browser = await chromium.launch(process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE ? {executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE} : {});
  const visitor = await browser.newContext({baseURL:origin});
  await start(visitor.request);
  assert.equal((await visitor.request.get(api,{headers:{'x-workspace-user':'fixture-owner'}})).status(),401);
  const desktop = await visit({width:1280,height:800},accessKey);
  const mobile = await visit({width:390,height:844},accessKey);
  for (const view of [desktop,mobile]) {
    assert.equal(await view.panel.getByRole('heading',{name:'Slack',exact:true}).isVisible(),true);
    assert.equal(await view.panel.getByRole('button',{name:'Configure Slack'}).count(),1);
    assert.equal(await view.panel.getByRole('button',{name:'Configure Discord'}).count(),1);
    assert.equal(await view.panel.getByRole('button',{name:'Configure WhatsApp'}).count(),1);
    const telegramCard = view.panel.locator('.connector-card').filter({has:view.page.getByRole('heading',{name:'Telegram',exact:true})});
    assert.match(await telegramCard.innerText(), /Needs setup/);
    assert.match(await telegramCard.innerText(), /Saved: Off · Live: Not running/);
    const webCard = view.panel.locator('.connector-card').filter({has:view.page.getByRole('heading',{name:'Web chat',exact:true})});
    assert.match(await webCard.innerText(), /Saved: Built in · Live: Available/);

    assert.equal(await view.panel.getByLabel('Agent',{exact:true}).inputValue(),'research');
    for (const id of ['slack','discord','telegram','mattermost','matrix']) {
      const mark = view.panel.locator('.connector-card .connector-mark[data-connector="' + id + '"]');
      const logo = mark.locator('img');
      await logo.waitFor({state:'visible'});
      await logo.evaluate(img=>img.decode());
      assert.equal(await mark.getAttribute('aria-hidden'),'true');
      assert.equal(await mark.evaluate(el=>el.classList.contains('connector-logo')),true);
      assert.ok(await logo.evaluate(img=>{ const bounds=img.getBoundingClientRect(), parent=img.parentElement.getBoundingClientRect(); return bounds.width>0 && bounds.height>0 && bounds.width<=parent.width && bounds.height<=parent.height; }), id+' mark fits its card');
      assert.equal(await logo.getAttribute('alt'),'');
      assert.ok(await logo.evaluate(img=>img.naturalWidth>0 && img.src.startsWith('data:image/')));
    }
    assert.equal(await view.panel.getByRole('link',{name:'The Matrix.org Foundation'}).getAttribute('href'),'https://matrix.org/');
    assert.deepEqual(view.externalRequests,[],'Connector marks must not load from third-party hosts');

    assert.equal(await view.page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
  }
  const screenshotDir = process.env.SOULSTEADS_CONFIGURATION_SCREENSHOT_DIR;
  if (screenshotDir) {
    await mkdir(screenshotDir,{recursive:true});
    await Promise.all([
      desktop.page.screenshot({path:join(screenshotDir,'workspace-connectors-desktop.png'),animations:'disabled'}),
      mobile.page.screenshot({path:join(screenshotDir,'workspace-connectors-mobile.png'),animations:'disabled'}),
    ]);
  }
  desktop.telegram = await openTelegram(desktop);
  mobile.telegram = await openTelegram(mobile);
  assert.equal(await desktop.panel.getByLabel('Replacement Telegram bot token',{exact:true}).count(),0,'unenrolled owners cannot gain credential entry');
  for (const view of [desktop,mobile]) {
    const logo = view.panel.locator('.connector-detail .connector-mark[data-connector="telegram"] img');
    await logo.evaluate(img=>img.decode());
    assert.ok(await logo.evaluate(img=>img.naturalWidth>0 && img.parentElement.classList.contains('connector-logo') && img.getBoundingClientRect().width<=img.parentElement.getBoundingClientRect().width));
    assert.equal(await view.page.evaluate(()=>document.documentElement.scrollWidth<=innerWidth),true);
    assert.equal(await view.panel.getByRole('link',{name:'The Matrix.org Foundation'}).count(),1);
  }
  if (screenshotDir) {
    await desktop.page.screenshot({path:join(screenshotDir,'workspace-telegram-desktop.png'),animations:'disabled'});
  }
  const snapshot = await desktop.context.request.get(api);
  assert.equal(snapshot.status(),200);
  assert.equal(snapshot.headers()['cache-control'],'no-store');
  const text = await snapshot.text();
  assert.ok(!text.includes(secretMarker) && !text.includes(fixture), 'Do not return credentials or host executable paths');
  const before = JSON.parse(text);
  const telegramCard = before.agents.find(a=>a.id==='research').connectors.find(c=>c.id==='telegram');
  assert.equal(telegramCard.setupConfigured,false,'Token presence alone is insufficient without admitted users');
  assert.equal(telegramCard.liveStatus.state,'not_running');
  assert.equal(telegramCard.connectionVerified,false);
  assert.match(await desktop.panel.getByRole('list',{name:'Required connection settings'}).innerText(), /Allowed users.*Missing/);
  const liveCliText = execFileSync(binary,['workspace','connectors','--access-key-stdin','--json','--config',manifest],{cwd:root,env:{},input:accessKey+'\n'}).toString();
  assert.ok(!liveCliText.includes(accessKey)&&!liveCliText.includes(secretMarker));
  const liveCli = JSON.parse(liveCliText);
  assert.equal(liveCli.source,'saved_manifest_and_running_workspace');
  const activeCards = liveCli.agents.find(a=>a.id==='research').connectors;
  assert.equal(activeCards.find(c=>c.id==='telegram').liveStatus.state,'not_running');
  assert.equal(activeCards.find(c=>c.id==='web').liveStatus.state,'workspace_available');
  assert.equal((await desktop.context.request.get(api)).status(),200,'CLI logout must preserve the original Workspace session');

  // Real authenticated status endpoint; only the aging/refresh observations
  // below are synthetic. Separate service tests qualify transport transitions.
  assert.equal((await visitor.request.get(api+'/live-status')).status(),401);
  const healthResponse = await desktop.context.request.get(api+'/live-status');
  assert.equal(healthResponse.status(),200);
  assert.equal(healthResponse.headers()['cache-control'],'no-store');
  const healthText = await healthResponse.text();
  assert.ok(!healthText.includes(secretMarker) && !healthText.includes(fixture));
  const health = JSON.parse(healthText);
  assert.equal(health.revision,before.revision);
  const healthAgent = health.agents.find(a=>a.id==='research');
  assert.equal(healthAgent.connectors.find(c=>c.id==='telegram').liveStatus.state,'not_running');
  assert.ok(healthAgent.connectors.every(c=>Object.keys(c).sort().join(',')==='id,liveStatus'));
  const aging = await visit({width:1280,height:800},accessKey);
  await aging.page.bringToFront();
  const healthRoute = '**/api/configuration/live-status';
  const telegramHealth = healthAgent.connectors.find(c=>c.id==='telegram');
  const slackHealth = healthAgent.connectors.find(c=>c.id==='slack');
  let unavailable=false;
  telegramHealth.liveStatus={state:'connected',ageSeconds:119,connectionVerified:true};
  slackHealth.liveStatus={state:'connected',ageSeconds:0,connectionVerified:true};
  await aging.page.route(healthRoute,route=>unavailable ? route.abort() : route.fulfill({json:health}));
  const reopen = async () => {
    await aging.panel.getByRole('button',{name:'Back to chats'}).click();
    await aging.entry.click();
  };
  await reopen();
  const agingCard = aging.panel.locator('.connector-card').filter({has:aging.page.getByRole('heading',{name:'Telegram',exact:true})});
  await agingCard.getByText(/Live: Connected/).waitFor();
  await agingCard.getByText(/Live: Last connection check is stale/).waitFor({timeout:6000});
  const agingForm = await openTelegram(aging);
  await agingForm.getByLabel('Native slash commands').check();
  telegramHealth.liveStatus={state:'degraded',ageSeconds:0,connectionVerified:false};
  await reopen();
  await aging.panel.locator('.connector-detail .connector-live-status').filter({hasText:/Live: Degraded/}).waitFor();
  assert.equal(await agingForm.getByLabel('Native slash commands').isChecked(),true);
  await aging.panel.getByRole('button',{name:/All connectors/}).click();
  const slackCard = aging.panel.locator('.connector-card').filter({has:aging.page.getByRole('heading',{name:'Slack',exact:true})});
  await slackCard.getByText(/Live: Connected/).waitFor();
  unavailable=true;
  await reopen();
  await slackCard.getByText(/Live: Unknown/).waitFor();
  assert.deepEqual(await persisted(),source,'Status refresh must never modify configuration');
  await aging.context.close();
  const requirements = desktop.panel.getByRole('list',{name:'Credential requirements'});
  assert.match(await requirements.innerText(), /Bot token: Configured/);
  assert.ok(!(await requirements.innerText()).includes(secretMarker));
  const savedStatus = execFileSync(binary,['workspace','connectors','--json','--config',manifest],{cwd:root,env:{}}).toString();
  assert.ok(!savedStatus.includes(secretMarker) && !savedStatus.includes(fixture));
  const cli = JSON.parse(savedStatus);
  assert.equal(cli.connectionVerified,false);
  assert.equal(cli.liveApplySupported,false);
  const cliTelegram = cli.agents.find(a=>a.id==='research').connectors.find(c=>c.id==='telegram');
  assert.deepEqual(cliTelegram.credentialRequirements,before.agents.find(a=>a.id==='research').connectors.find(c=>c.id==='telegram').credentialRequirements);
  assert.deepEqual(await persisted(),source,'Status CLI must not modify the live manifest');
  const forbidden = await desktop.context.request.patch(api,{headers:{Origin:'https://other.example'},data:{kind:'backend',agent:'research',backend:'copilot',revision:before.revision}});
  assert.equal(forbidden.status(),403);
  const invalid = await desktop.context.request.patch(api,{headers:{Origin:origin},data:{kind:'connector',agent:'research',connector:'telegram',revision:before.revision,values:{token:'another-value'}}});
  assert.equal(invalid.status(),422);

  const noSecondUi = await desktop.context.request.patch(api,{headers:{Origin:origin},data:{
    kind:'connector',agent:'research',connector:'web',revision:before.revision,values:{enabled:true},
  }});
  assert.equal(noSecondUi.status(),422,'Workspace configuration cannot enable a second web listener');
  assert.equal((await persisted()).agents[0].config.web,undefined);
  assert.equal((await persisted()).agents[0].config.telegram.token,secretMarker);

  assert.equal(await desktop.telegram.getByLabel('Native slash commands').isChecked(),true,'Native commands default on');
  await desktop.telegram.getByLabel('Native slash commands').uncheck();
  // A connector draft belongs to its agent and survives leaving the settings page.
  await desktop.panel.getByRole('button',{name:/All connectors/}).click();
  assert.equal(await desktop.page.getByRole('button',{name:'Configure Telegram'}).evaluate(el=>document.activeElement===el),true);
  await desktop.panel.getByLabel('Agent',{exact:true}).selectOption('build');
  desktop.telegram = await openTelegram(desktop);
  assert.equal(await desktop.telegram.getByLabel('Native slash commands').isChecked(),true,'The other agent keeps the default');
  await desktop.panel.getByRole('button',{name:/All connectors/}).click();
  await desktop.panel.getByLabel('Agent',{exact:true}).selectOption('research');
  await desktop.panel.getByRole('button',{name:'Back to chats'}).click();
  assert.equal(await desktop.page.locator('#workspace').isVisible(),true);
  assert.equal(await desktop.entry.evaluate(el=>document.activeElement===el),true);
  await desktop.page.getByLabel('Message',{exact:true}).fill('unsent chat draft');
  await desktop.entry.click();
  await desktop.panel.getByRole('heading',{name:'Connectors',exact:true}).waitFor();
  desktop.telegram = await openTelegram(desktop);
  assert.equal(await desktop.telegram.getByLabel('Native slash commands').isChecked(),false,'The opt-out draft stays with research');
  assert.equal((await persisted()).agents[0].config.telegram.nativeCommands,undefined);
  await desktop.panel.getByRole('button',{name:'Back to chats'}).click();
  assert.equal(await desktop.page.getByLabel('Message',{exact:true}).inputValue(),'unsent chat draft');
  await desktop.entry.click();
  const saveDesktop = desktop.page.waitForResponse(r => r.request().method() === 'PATCH' && new URL(r.url()).pathname === api);
  await desktop.telegram.getByRole('button',{name:'Save Telegram changes for research',exact:true}).click();
  assert.equal((await saveDesktop).status(),200);
  assert.equal((await persisted()).agents[0].config.telegram.nativeCommands,false);
  assert.equal((await stat(manifest)).mode & 0o777,0o600);

  const mobileToggle = mobile.telegram.getByLabel('Respond to mentions');
  await mobileToggle.uncheck();
  const mobileSave = mobile.telegram.getByRole('button',{name:'Save Telegram changes for research',exact:true});
  if (await mobileSave.isEnabled()) {
    const saveMobile = mobile.page.waitForResponse(r => r.request().method() === 'PATCH' && new URL(r.url()).pathname === api);
    await mobileSave.click();
    assert.equal((await saveMobile).status(),409);
  } else {
    await mobile.panel.getByText(/Saved configuration changed/).waitFor();
  }
  assert.equal(await mobileToggle.isChecked(),false,'Keep the unsaved mobile edit after conflict');
  await mobile.panel.getByRole('button',{name:'Reload configuration'}).click();
  await mobile.panel.getByText(/Review your retained edits/).waitFor();
  assert.equal(await mobileToggle.isChecked(),false);
  const retry = mobile.page.waitForResponse(r => r.request().method() === 'PATCH' && new URL(r.url()).pathname === api);
  await mobile.telegram.getByRole('button',{name:'Save Telegram changes for research',exact:true}).click();
  assert.equal((await retry).status(),200);
  const config = (await persisted()).agents[0].config;
  assert.equal(config.telegram.nativeCommands,false);
  assert.equal(config.telegram.respondToMentions,false);
  assert.equal(config.telegram.token,secretMarker);

  await mobile.telegram.getByText('Saved. Restart the service to apply.').waitFor();
  await mobile.panel.getByRole('button',{name:/All connectors/}).click();
  const backend = mobile.panel.getByLabel('Default backend');
  await backend.selectOption('copilot');
  const saveBackend = mobile.panel.locator('form').filter({has:mobile.page.locator('select')}).getByRole('button',{name:'Save default backend for research',exact:true});
  assert.equal(await saveBackend.count(), 1, 'Exactly one backend save button');
  assert.equal(await saveBackend.isEnabled(), true, 'Backend save is enabled after choosing a different preset');
  const [backendResponse] = await Promise.all([
    mobile.page.waitForResponse(r => r.request().method() === 'PATCH' && new URL(r.url()).pathname === api),
    saveBackend.click({timeout:3000}),
  ]);
  assert.equal(backendResponse.status(),200);
  assert.equal((await persisted()).agents[0].config.acp.defaultBackend,'copilot');
  assert.equal((await (await mobile.context.request.get(api)).json()).pendingRestart,true);
  await mobile.panel.getByLabel('Backend profile',{exact:true}).selectOption('copilot');
  const modelId = mobile.panel.getByLabel('Model ID',{exact:true});
  await modelId.fill('provider/model-two');
  await mobile.panel.getByLabel('Reasoning effort ID',{exact:true}).fill('high');
  const [savedProfile] = await Promise.all([
    mobile.page.waitForResponse(r=>r.request().method()==='PATCH' && new URL(r.url()).pathname===api),
    mobile.panel.locator('form').filter({has:mobile.page.getByLabel('Model ID',{exact:true})}).getByRole('button',{name:/^Save .+ session defaults for research$/}).click(),
  ]);
  assert.equal(savedProfile.status(),200);
  let rawBackend = (await persisted()).agents[0].config.acp.backends.copilot;
  assert.deepEqual(rawBackend.sessionDefaults,{model:'provider/model-two',reasoningEffort:'high'});
  assert.equal(rawBackend.command,fixture);
  const profileEdit = await (await mobile.context.request.get(api)).json();
  const badProfile = await mobile.context.request.patch(api,{headers:{Origin:origin},data:{
    kind:'backendProfile',agent:'research',backend:'copilot',revision:profileEdit.revision,values:{command:'/outside'},
  }});
  assert.equal(badProfile.status(),422);
  assert.equal((await persisted()).agents[0].config.acp.backends.copilot.command,fixture);
  for (const [connector, key, value] of [
    ['matrix','formatHtml',true],
    ['mattermost','respondToMentions',false],
    ['web','attachments.enabled',true],
  ]) {
    const current = await (await mobile.context.request.get(api)).json();
    const save = await mobile.context.request.patch(api, {headers:{Origin:origin}, data:{
      kind:'connector', revision:current.revision, agent:'research', connector, values:{[key]:value},
    }});
    assert.equal(save.status(),200, connector + ' accepts its supported non-credential setting');
  }
  const after = (await persisted()).agents[0].config;
  assert.equal(after.matrix.formatHtml,true);
  assert.equal(after.mattermost.respondToMentions,false);
  assert.equal(after.web.attachments.enabled,true);
  assert.deepEqual([...mobile.errors,...desktop.errors],[]);

  // Native provider selection is independently scoped, not a backend switch.
  // No browser-entered URL, env, config path, or credential is accepted.
  await mobile.panel.getByRole('button',{name:'Back to chats'}).click();
  await openAgentChat(mobile, 'research');
  const beforeModelSlash = JSON.stringify(await persisted());
  const modelWrites = [];
  const observeModelSlash = request => {
    if (['POST','PATCH'].includes(request.method())) modelWrites.push(new URL(request.url()).pathname);
  };
  mobile.page.on('request',observeModelSlash);
  await mobile.page.getByLabel('Message',{exact:true}).fill('/bridge-config copilot model');
  await mobile.page.getByRole('button',{name:'Send message'}).click();
  await mobile.panel.getByLabel('Model ID',{exact:true}).waitFor();
  await mobile.page.waitForFunction(() => document.activeElement?.dataset.configurationSessionDefault === 'model');
  assert.equal(await mobile.panel.getByLabel('Agent',{exact:true}).inputValue(),'research');
  assert.equal(await mobile.panel.getByLabel('Backend profile',{exact:true}).inputValue(),'copilot');
  assert.equal(await mobile.panel.getByLabel('Model ID',{exact:true}).inputValue(),'provider/model-two');
  assert.equal(JSON.stringify(await persisted()),beforeModelSlash);
  assert.deepEqual(modelWrites,[],'Non-Harness model shortcut only opens the scoped editor');
  mobile.page.off('request',observeModelSlash);
  await mobile.panel.getByRole('button',{name:'Back to chats'}).click();
  await openAgentChat(mobile, 'build');
  const beforeSlash = JSON.stringify(await persisted());
  const writes = [];
  const observeSlash = request => {
    if (['POST','PATCH'].includes(request.method()) &&
      (new URL(request.url()).pathname.endsWith('/turns') || new URL(request.url()).pathname === api)) writes.push(request.method());
  };
  mobile.page.on('request', observeSlash);
  // Exercise the actual UI with controlled transient configuration responses:
  // never substitute another agent or available backend on initial load/retry.
  let scopeFault = 'missing-agent';
  const incompleteConfiguration = async route => {
    const response = await route.fetch();
    const doc = await response.json();
    if (scopeFault === 'missing-agent') {
      doc.agents = doc.agents.filter(agent => agent.id !== 'build');
      assert.ok(doc.agents.some(agent => agent.id === 'research'), 'Different agent remains available');
    } else {
      const build = doc.agents.find(agent => agent.id === 'build');
      build.backends.find(backend => backend.id === 'soulsteads').available = false;
      let alternative = build.backends.find(backend => backend.id !== 'soulsteads' && backend.available);
      if (!alternative) {
        alternative = doc.agents.find(agent => agent.id === 'research').backends.find(backend => backend.available);
        assert.ok(alternative, 'Fixture has a separate available backend');
        build.backends = build.backends.filter(backend => backend.id !== alternative.id);
        build.backends.push(alternative);
      }
      build.defaultBackend = alternative.id;
      assert.notEqual(build.defaultBackend, 'soulsteads');
    }
    await route.fulfill({response, json:doc});
  };
  const configRoute = '**/api/configuration';
  await mobile.page.route(configRoute, incompleteConfiguration);
  const reloadScoped = async warning => {
    const fetched = mobile.page.waitForResponse(response =>
      response.request().method() === 'GET' && new URL(response.url()).pathname === api);
    await mobile.panel.getByRole('button',{name:'Reload configuration'}).click();
    await fetched;
    await mobile.panel.getByText(warning).waitFor();
    await mobile.page.waitForFunction(() => !document.querySelector('#configuration-refresh').disabled);
    assert.equal(await mobile.panel.locator('form').count(),0,'No editable fallback form');
  };
  await mobile.page.getByLabel('Message',{exact:true}).fill('/bridge-config soulsteads endpoint');
  await mobile.page.getByRole('button',{name:'Send message'}).click();
  const missingAgent = /This agent is no longer available for configuration/;
  const missingBackend = /The requested backend is unavailable for this agent/;
  await mobile.panel.getByText(missingAgent).waitFor();
  await mobile.page.waitForFunction(() => !document.querySelector('#configuration-refresh').disabled);
  assert.equal(await mobile.panel.locator('form').count(),0,'No substitute agent on initial load');
  await reloadScoped(missingAgent);
  scopeFault = 'missing-backend';
  await reloadScoped(missingBackend);
  await reloadScoped(missingBackend);
  // Now the real response is restored; the same pinned target can be edited.
  await mobile.page.unroute(configRoute, incompleteConfiguration);
  await mobile.panel.getByRole('button',{name:'Reload configuration'}).click();
  await mobile.panel.getByRole('heading',{name:'Native Harness provider',exact:true}).waitFor();
  assert.equal(await mobile.panel.getByLabel('Agent',{exact:true}).inputValue(),'build');
  assert.equal(await mobile.panel.getByLabel('Backend profile',{exact:true}).inputValue(),'soulsteads');
  assert.equal(await mobile.page.locator('#workspace').isVisible(),false);

  // Leaving a scoped reload must free ordinary Configuration immediately.
  // Hold both reads so the retired response settles while its successor is busy.
  const retiredMarker = 'x-fixture-retired-configuration';
  await mobile.page.evaluate(marker => {
    const readJson = Response.prototype.json;
    Response.prototype.json = async function (...args) {
      const data = await readJson.apply(this, args);
      if (this.headers.has(marker)) {
        Response.prototype.json = readJson;
        // The timer runs after the fetch/JSON promise continuations in the app.
        setTimeout(() => { document.documentElement.dataset.retiredConfigurationRead = 'done'; }, 0);
      }
      return data;
    };
  }, retiredMarker);
  const configurationReads = [false, true].map(current => ({
    current, ready:Promise.withResolvers(), release:Promise.withResolvers(), done:Promise.withResolvers(),
  }));
  let nextRead = 0;
  const holdConfigurationRead = async route => {
    if (route.request().method() !== 'GET' || nextRead === configurationReads.length) return route.fallback();
    const read = configurationReads[nextRead++];
    try {
      const response = await route.fetch({timeout:8000});
      const data = await response.json();
      if (!read.current) data.agents = [];
      read.ready.resolve();
      await read.release.promise;
      await route.fulfill({response, json:data, headers:read.current ? response.headers() : {
        ...response.headers(), [retiredMarker]:'1',
      }});
    } catch (error) {
      read.error = error;
      read.ready.resolve();
    } finally {
      read.done.resolve();
    }
  };
  await mobile.page.route(configRoute, holdConfigurationRead);
  const waitForConfigurationRead = () => mobile.page.waitForRequest(request =>
    request.method() === 'GET' && new URL(request.url()).pathname === api);
  const [retiredRead, ordinaryRead] = configurationReads;
  try {
    const refresh = mobile.panel.getByRole('button',{name:'Reload configuration'});
    await Promise.all([waitForConfigurationRead(),refresh.click()]);
    await retiredRead.ready.promise;
    assert.ifError(retiredRead.error);
    await mobile.panel.getByRole('button',{name:'Back to chats'}).click();
    await Promise.all([waitForConfigurationRead(),mobile.entry.click()]);
    await ordinaryRead.ready.promise;
    assert.ifError(ordinaryRead.error);
    retiredRead.release.resolve();
    await retiredRead.done.promise;
    assert.ifError(retiredRead.error);
    await mobile.page.waitForFunction(() => document.documentElement.dataset.retiredConfigurationRead === 'done');
    assert.equal(await refresh.isDisabled(),true,'Retired read cannot unlock the pending ordinary read');
    assert.equal(await mobile.panel.getByText('Loading configuration…',{exact:true}).isVisible(),true);
    assert.equal(await mobile.panel.locator('form').count(),0);
    ordinaryRead.release.resolve();
    await ordinaryRead.done.promise;
    assert.ifError(ordinaryRead.error);
    const agentPicker = mobile.panel.getByLabel('Agent',{exact:true});
    await agentPicker.waitFor();
    assert.equal(await agentPicker.inputValue(),'research','Ordinary Configuration opens with its own data');
    assert.equal(await refresh.isEnabled(),true);
  } finally {
    for (const read of configurationReads) read.release.resolve();
    await Promise.all(configurationReads.slice(0,nextRead).map(read => read.done.promise));
    await mobile.page.unroute(configRoute, holdConfigurationRead);
  }
  await mobile.panel.getByRole('button',{name:'Back to chats'}).click();
  // The menu selection must open a real, scoped editor, not consume the
  // command silently or send it to a provider. This agent has no chat choices.
  await mobile.page.getByLabel('Message',{exact:true}).fill('/back');
  await mobile.page.getByRole('group',{name:'Workspace commands'}).getByRole('button',{name:/\/backend/}).click();
  const defaultBackend = mobile.panel.getByRole('combobox',{name:'Default backend',exact:true});
  await defaultBackend.waitFor();
  await mobile.page.waitForFunction(() => document.activeElement?.id === 'configuration-default-backend');
  assert.equal(await mobile.panel.getByLabel('Agent',{exact:true}).inputValue(),'build');
  assert.equal(await defaultBackend.inputValue(),'soulsteads');
  assert.equal(JSON.stringify(await persisted()),beforeSlash);
  await mobile.panel.getByRole('button',{name:'Back to chats'}).click();
  await mobile.page.getByLabel('Message',{exact:true}).fill('/mod');
  await mobile.page.getByRole('group',{name:'Workspace commands'}).getByRole('button',{name:/\/model/}).click();
  await mobile.panel.getByRole('heading',{name:'Native Harness provider',exact:true}).waitFor();
  await mobile.page.waitForFunction(() => document.activeElement?.getAttribute('aria-label') === 'Endpoint and model preset');
  assert.equal(await mobile.panel.getByLabel('Agent',{exact:true}).inputValue(),'build');
  assert.equal(JSON.stringify(await persisted()),beforeSlash,'Slash command cannot save configuration itself');
  assert.deepEqual(writes,[],'Slash command is a local owner navigation, not a prompt or mutation');
  mobile.page.off('request',observeSlash);
  const presetField = mobile.page.getByLabel('Endpoint and model preset',{exact:true});
  const pendingProvider = mobile.panel.locator(presetField);
  assert.equal(await pendingProvider.inputValue(),'local');
  await pendingProvider.selectOption('reviewed');
  const liveProvider = await (await mobile.context.request.get(api)).json();
  const providerText = JSON.stringify(liveProvider);
  assert.ok(!providerText.includes(secretMarker) && !providerText.includes(reviewedUrl)
    && !providerText.includes(localUrl) && !providerText.includes(harnessFixture) && !providerText.includes(harnessConfig));
  const providerForm = {kind:'harnessProvider',agent:'build',preset:'reviewed',revision:liveProvider.revision};
  assert.equal((await visitor.request.patch(api,{headers:{Origin:origin},data:providerForm})).status(),401);
  assert.equal((await mobile.context.request.patch(api,{headers:{Origin:'https://other.example'},data:providerForm})).status(),403);
  for (const data of [
    {...providerForm,preset:'unreviewed'},
    {...providerForm,baseUrl:'https://unreviewed.example/v1'},
    {...providerForm,env:{HARNESS_API_KEY:'new-key'}},
    {...providerForm,agent:'research'},
    {kind:'backendProfile',agent:'build',backend:'soulsteads',revision:liveProvider.revision,values:{model:'unreviewed'}},
  ]) {
    const result = await mobile.context.request.patch(api,{headers:{Origin:origin},data});
    assert.equal(result.status(),422);
  }
  const oldProvider = (await persisted()).agents[1].config.acp.backends.soulsteads;
  assert.equal(oldProvider.env.HARNESS_BASE_URL,localUrl);
  const savePreset = mobile.panel.locator('form').filter({has:presetField})
    .getByRole('button',{name:'Save endpoint and model preset for build',exact:true});
  assert.equal(await savePreset.count(),1,'Expected one Save button in the provider preset form');
  // A scoped save must retain ownership of its form until the write settles.
  // Unlike a GET, the PATCH cannot be retired or abandoned by Back to chats.
  const saveHeld = Promise.withResolvers(), releaseSave = Promise.withResolvers(), saveDone = Promise.withResolvers();
  let saveCount = 0;
  const holdPresetSave = async route => {
    if (route.request().method() !== 'PATCH') return route.fallback();
    saveCount++;
    try {
      const response = await route.fetch({timeout:8000});
      saveHeld.resolve();
      await releaseSave.promise;
      await route.fulfill({response});
    } catch (error) {
      saveHeld.reject(error);
    } finally {
      saveDone.resolve();
    }
  };
  await mobile.page.route(configRoute, holdPresetSave);
  const backDuringSave = mobile.panel.getByRole('button',{name:'Back to chats'});
  try {
    const response = mobile.page.waitForResponse(r=>r.request().method()==='PATCH' && new URL(r.url()).pathname===api);
    await savePreset.click();
    await saveHeld.promise;
    assert.equal(await backDuringSave.isDisabled(),true,'Pending PATCH keeps the editor in place');
    assert.equal(await mobile.panel.getByText('Saving…',{exact:true}).isVisible(),true);
    assert.equal(await mobile.page.locator('#workspace').isVisible(),false);
    assert.equal(await savePreset.isDisabled(),true,'Cannot dispatch another save');
    releaseSave.resolve();
    assert.equal((await response).status(),200);
    await mobile.panel.getByText('Saved. Restart the service to apply.',{exact:true}).waitFor();
    assert.equal(await backDuringSave.isEnabled(),true,'Navigation restored after write settles');
    assert.equal(saveCount,1);
  } finally {
    releaseSave.resolve();
    if (saveCount) await saveDone.promise;
    await mobile.page.unroute(configRoute, holdPresetSave);
  }
  // The ordinary panel must be usable immediately after leaving the saved scope.
  await backDuringSave.click();
  await mobile.entry.click();
  const ordinaryPicker = mobile.panel.getByLabel('Agent',{exact:true});
  await ordinaryPicker.waitFor();
  assert.equal(await ordinaryPicker.inputValue(),'research');
  assert.ok(await mobile.panel.locator('form').count() > 0,'Ordinary configuration has editable forms');
  assert.equal((await mobile.context.request.patch(api,{headers:{Origin:origin},data:providerForm})).status(),409);
  const build = (await persisted()).agents[1].config.acp;
  const nextProvider = build.backends.soulsteads;
  assert.equal(build.defaultBackend,'soulsteads');
  assert.equal(nextProvider.env.HARNESS_BASE_URL,reviewedUrl);
  assert.equal(nextProvider.env.HARNESS_API_KEY,secretMarker);
  assert.equal(nextProvider.sessionDefaults.model,'two');
  assert.deepEqual(nextProvider.args,oldProvider.args);
  await assert.rejects(stat(providerAudit),{code:'ENOENT'},'Saving must not launch the ACP fixture');

  // The server validates the resulting manifest on every configuration save.
  // A Workspace-only enrollment must remain dedicated; a rejected edit must
  // not change persisted settings or the current revision.
  const beforeIncompatible = await readFile(manifest);
  const enrolledView = await (await mobile.context.request.get(api)).json();
  const incompatible = await mobile.context.request.patch(api,{headers:{Origin:origin},data:{
    kind:'connector',agent:'build',connector:'telegram',revision:enrolledView.revision,values:{enabled:true},
  }});
  assert.equal(incompatible.status(),422);
  assert.deepEqual(await readFile(manifest),beforeIncompatible);
  assert.equal((await (await mobile.context.request.get(api)).json()).revision,enrolledView.revision);
  await assert.rejects(stat(providerAudit),{code:'ENOENT'});

  // Host edits to the approved destinations require a new enrollment on restart.
  const savedManifest = await readFile(manifest);
  const editedManifest = JSON.parse(savedManifest);
  editedManifest.agents[1].config.acp.backends.soulsteads.workspaceHarnessProvider.presets.push(
    {id:'outside-approved',baseUrl:'https://outside.example.invalid/v1',model:'two'});
  await writeFile(manifest,JSON.stringify(editedManifest));
  const changedScope = await (await mobile.context.request.get(api)).json();
  assert.equal(changedScope.agents.find(a=>a.id==='build').backends.find(b=>b.id==='soulsteads').harnessProvider,undefined);
  assert.equal((await mobile.context.request.patch(api,{headers:{Origin:origin},data:{
    kind:'harnessProvider',agent:'build',preset:'outside-approved',revision:changedScope.revision,
  }})).status(),422);
  await writeFile(manifest,savedManifest);
  await halt();
  await start(visitor.request);
  const resumed = await visit({width:1280,height:800},accessKey);
  assert.equal(await resumed.panel.getByLabel('Default backend').evaluate(el=>el.value),'copilot');
  assert.equal(await resumed.panel.getByLabel('Model ID',{exact:true}).inputValue(),'provider/model-two');
  assert.equal((await (await resumed.context.request.get(api)).json()).pendingRestart,false);

  // The actual installed ACP adapter is exercised through an isolated fixture
  // that records only the approved endpoint and model option. No provider host
  // is contacted and this is not a qualification of a real external model.
  await resumed.panel.getByLabel('Agent',{exact:true}).selectOption('build');
  await resumed.panel.getByLabel('Backend profile',{exact:true}).selectOption('soulsteads');
  assert.equal(await resumed.panel.getByLabel('Endpoint and model preset',{exact:true}).inputValue(),'reviewed');
  const buildChat = '/api/agents/build/chat';
  const firstChat = await (await resumed.context.request.get(buildChat)).json();
  const firstTurn = await resumed.context.request.post(buildChat+'/turns',{headers:{Origin:origin},
    data:{text:'native provider fixture',revision:firstChat.revision}});
  assert.equal(firstTurn.status(),202);
  let finished;
  for (let i=0;i<80;i++) {
    finished=await (await resumed.context.request.get(buildChat)).json();
    if (finished.turns?.[0]?.state === 'completed') break;
    await new Promise(ok=>setTimeout(ok,100));
  }
  assert.equal(finished.turns?.[0]?.state,'completed');
  assert.equal((await readFile(providerAudit,'utf8')).trim(),reviewedUrl);
  const rpc = (await readFile(rpcAudit,'utf8')).trim().split('\n').map(JSON.parse);
  const setModel = rpc.findIndex(request=>request.method==='session/set_config_option'
    && request.params.configId==='model' && request.params.value==='two');
  const prompt = rpc.findIndex(request=>request.method==='session/prompt');
  assert.ok(setModel >= 0 && prompt > setModel,'Expected saved model before first prompt');

  // Reverting to another endpoint cannot silently rebind the newly saved chat.
  const restore = await (await resumed.context.request.get(api)).json();
  assert.equal((await resumed.context.request.patch(api,{headers:{Origin:origin},data:{
    kind:'harnessProvider',agent:'build',preset:'local',revision:restore.revision,
  }})).status(),200);
  const launches = await readFile(providerAudit,'utf8');
  await halt();
  await start(visitor.request);
  const restored = await visit({width:1280,height:800},accessKey);
  const oldChat = await (await restored.context.request.get(buildChat)).json();
  assert.equal(oldChat.turns?.[0]?.state,'completed','Previous transcript is retained');
  const rejectedTurn = await restored.context.request.post(buildChat+'/turns',{headers:{Origin:origin},
    data:{text:'must not resume on a different endpoint',revision:oldChat.revision}});
  if (rejectedTurn.status() === 202) {
    for (let i=0;i<80;i++) {
      const check = await (await restored.context.request.get(buildChat)).json();
      if (check.turns?.[1] && check.turns[1].state !== 'running') {
        assert.notEqual(check.turns[1].state,'completed');
        break;
      }
      await new Promise(ok=>setTimeout(ok,100));
      assert.ok(i < 79,'Changed-endpoint turn did not settle');
    }
  } else {
    assert.ok(rejectedTurn.status() >= 400);
  }
  assert.equal(await readFile(providerAudit,'utf8'),launches,
    'Changed endpoint must not launch a backend to resume previous history');

  // Restore the previously approved preset and resume the same retained chat,
  // rather than silently creating a different conversation or native binding.
  const restoreApproved = await (await restored.context.request.get(api)).json();
  assert.equal((await restored.context.request.patch(api,{headers:{Origin:origin},data:{
    kind:'harnessProvider',agent:'build',preset:'reviewed',revision:restoreApproved.revision,
  }})).status(),200);
  const beforeRecovery = (await readFile(rpcAudit,'utf8')).trim().split('\n').length;
  await halt();
  await start(visitor.request);
  const recovered = await visit({width:1280,height:800},accessKey);
  const retainedChat = await (await recovered.context.request.get(buildChat)).json();
  assert.equal(retainedChat.turns[0].state,'completed');
  const recoveryTurn = await recovered.context.request.post(buildChat+'/turns',{headers:{Origin:origin},
    data:{text:'approved prior binding restored',revision:retainedChat.revision}});
  assert.equal(recoveryTurn.status(),202);
  for (let i=0;i<80;i++) {
    const check = await (await recovered.context.request.get(buildChat)).json();
    if (check.turns.length > retainedChat.turns.length && check.turns.at(-1).state === 'completed') break;
    await new Promise(ok=>setTimeout(ok,100));
    assert.ok(i < 79,'Restored preset did not resume the retained conversation');
  }
  const recoveryRpc = (await readFile(rpcAudit,'utf8')).trim().split('\n').map(JSON.parse).slice(beforeRecovery);
  assert.ok(recoveryRpc.some(request=>['session/load','session/resume'].includes(request.method)));
  assert.ok(!recoveryRpc.some(request=>request.method==='session/new'));

  assert.equal((await restored.context.request.get(api)).status(),401,'Restart invalidates the previous login');
  assert.equal((await recovered.context.request.get(api)).status(),200,'The current login can read configuration before opt-out');
  const draft = await persisted();
  delete draft.agents[0].config.telegram.token;
  await writeFile(manifest, JSON.stringify(draft));
  const probeRoute = api+'/test-telegram';
  const applyRoute = api+'/apply-telegram';
  const probeSnapshot = await (await recovered.context.request.get(api)).json();
  assert.equal(probeSnapshot.telegramLiveApplyEnrolled,false);
  assert.equal((await recovered.context.request.post(applyRoute,{headers:{Origin:origin},data:{agent:'research',revision:probeSnapshot.revision}})).status(),404);
  assert.equal((await visitor.request.post(probeRoute,{headers:{Origin:origin},data:{agent:'research',revision:probeSnapshot.revision}})).status(),401);
  assert.equal((await recovered.context.request.post(probeRoute,{headers:{Origin:origin},data:{agent:'research',revision:probeSnapshot.revision,token:'unexpected-field'}})).status(),422);
  assert.equal((await recovered.context.request.post(probeRoute,{headers:{Origin:'https://other.example'},data:{agent:'research',revision:probeSnapshot.revision}})).status(),403);
  assert.equal((await recovered.context.request.post(probeRoute,{headers:{Origin:origin},data:{agent:'research',revision:'stale'}})).status(),409);
  assert.equal((await recovered.context.request.post(probeRoute,{headers:{Origin:origin},data:{agent:'unknown',revision:probeSnapshot.revision}})).status(),404);
  await recovered.panel.getByRole('button',{name:'Reload configuration'}).click();
  await recovered.panel.getByRole('button',{name:'Configure Telegram'}).click();
  await recovered.panel.getByRole('button',{name:'Test saved Telegram connection'}).click();
  await recovered.panel.getByText('Telegram bot token is missing.',{exact:true}).waitFor();
  assert.deepEqual(await persisted(),draft,'Missing credential test does not modify configuration');
  draft.privateWorkspace.configurationEditor = false;
  await writeFile(manifest, JSON.stringify(draft));
  assert.equal((await recovered.context.request.get(api)).status(),503,'Host opt-out blocks authenticated access to the running editor');
  await halt();
  await start(visitor.request);
  const optedOut = await signIn({width:1280,height:800},accessKey);
  assert.equal(await optedOut.page.locator('#workspace-configuration').isVisible(),false);
  assert.equal(await optedOut.page.locator('#open-configuration').count(),0);
  assert.equal((await optedOut.context.request.get(api)).status(),404);
  const optedOutWrite = await optedOut.context.request.patch(api,{headers:{Origin:origin},data:{
    kind:'backend',agent:'research',backend:'opencode',revision:before.revision,
  }});
  assert.equal(optedOutWrite.status(),404);
  assert.equal((await persisted()).agents[0].config.acp.defaultBackend,'copilot');

  // Upgrading an existing setup with a non-private manifest must not break chat.
  await halt();
  delete draft.privateWorkspace.configurationEditor;
  await writeFile(manifest, JSON.stringify(draft));
  await chmod(manifest,0o644);
  await start(visitor.request);
  const ineligible = await signIn({width:1280,height:800},accessKey);
  assert.equal(await ineligible.page.locator('#workspace-configuration').isVisible(),false);
  assert.equal((await ineligible.context.request.get(api)).status(),404);
  assert.equal((await ineligible.context.request.get('/api/workspace')).status(),200);

  await halt();
  const checkManifest = () => execFileSync(binary,['--check-config','--config',manifest],{cwd:root,env:{},stdio:['ignore','pipe','pipe']}).toString();
  await chmod(manifest,0o600);
  draft.privateWorkspace.origin = 'https://workspace.example.test';
  await writeFile(manifest, JSON.stringify(draft));
  checkManifest();
  draft.privateWorkspace.configurationEditor = true;
  await writeFile(manifest, JSON.stringify(draft));
  assert.throws(checkManifest,e=>e.status !== 0 && e.stderr.toString().includes('requires loopback HTTP'));
  console.log('Live Workspace configuration passed: default on, explicit opt-out, safe fallback, authenticated edit, scoped fields, revision recovery, and restart.');
} finally {
  if (browser) await browser.close();
  await halt();
  await rm(root,{recursive:true,force:true});
}

// Qualify the separate host-curated, immutable conversation selector through Chromium too.
await import('./browser-backend-chat.mjs');
await import('./browser-agent-directory.mjs');
