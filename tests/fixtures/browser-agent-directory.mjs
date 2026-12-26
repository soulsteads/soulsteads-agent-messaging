import assert from 'node:assert/strict';
import {execFileSync, spawn} from 'node:child_process';
import {once} from 'node:events';
import {mkdtemp, mkdir, readFile, realpath, rename, rm, symlink, writeFile} from 'node:fs/promises';
import {createServer} from 'node:net';
import {tmpdir} from 'node:os';
import {join, resolve} from 'node:path';
import {pathToFileURL} from 'node:url';

const modulePath = process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
const {chromium} = await import(modulePath ? pathToFileURL(resolve(modulePath)).href : 'playwright');
const binary = await realpath(process.argv[2] ?? 'target/debug/soulsteads-messaging');
const fixture = await realpath(process.argv[3] ?? 'target/debug/acp-fixture');
const root = await realpath(await mkdtemp(join(tmpdir(), 'messaging-dirs-')));
const manifest = join(root, 'gateway.json');
const audit = join(root, 'acp.jsonl');
const api = '/api/configuration';
let browser, gateway;

async function stop() {
  if (!gateway || gateway.exitCode !== null || gateway.signalCode !== null) return;
  const exited = once(gateway, 'exit');
  gateway.kill('SIGTERM');
  const deadline = setTimeout(() => gateway.kill('SIGKILL'), 4000);
  try { await exited; } finally { clearTimeout(deadline); }
}

try {
  const listener = createServer();
  listener.listen(0, '127.0.0.1');
  await once(listener, 'listening');
  const origin = `http://127.0.0.1:${listener.address().port}`;
  await new Promise(ok => listener.close(ok));
  for (const dir of ['agents', 'agents/alpha', 'agents/beta', 'work', 'soulsteads', '.hermes',
    '.hermes/profiles', '.hermes/profiles/reviewer', '.hermes/profiles/reviewer/workspace', 'openclaw', 'custom', 'unconfirmed', 'original']) {
    await mkdir(join(root, dir), {mode: 0o700});
  }
  await writeFile(join(root, 'soulsteads/soulsteads.json'), '{"fixture":true}');
  const hermes = join(root, '.hermes/profiles/reviewer');
  const workingDirectory = join(hermes, 'workspace');
  await writeFile(join(hermes, 'config.yaml'), 'private: never-expose-this-marker\n');
  await writeFile(join(root, 'openclaw/openclaw-workspace-state.json'), '{}');
  await symlink(join(root, 'custom'), join(root, 'alias'));
  for (const name of ['AGENTS.md', 'SOUL.md', 'IDENTITY.md']) await writeFile(join(root, 'unconfirmed', name), '# fixture\n');
  const source = {
    stateDir: join(root, 'agents'),
    agents: [{id: 'alpha', config: {acp: {command: fixture, args: [], env: {ACP_FIXTURE_RPC_AUDIT: audit}}}},
      {id: 'beta', config: {acp: {command: fixture, args: ['--echo-prompt']}}}],
    privateWorkspace: {directory: join(root, 'work'), owner: 'fixture-owner', origin,
      browserLogin: true, agents: ['alpha', 'beta'], directoryChoices: {alpha: {
        'agent-home': {path: join(root, 'soulsteads')},
        'profile': {path: hermes, workingDirectory},
        'profile-no-cwd': {path: hermes},
        'openclaw': {path: join(root, 'openclaw')},
        'missing': {path: join(root, 'missing')},
        'alias': {path: join(root, 'alias')},
        'project': {path: join(root, 'custom')},
        'uncertain': {path: join(root, 'unconfirmed')},
      }}},
  };
  await writeFile(manifest, JSON.stringify(source), {mode: 0o600});
  const key = execFileSync(binary, ['workspace', 'issue-key', '--directory', join(root, 'work')],
    {cwd: root, env: {}}).toString().trim();
  browser = await chromium.launch(process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE ? {executablePath: process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE} : {});
  async function start() {
    let errors = '';
    gateway = spawn(binary, ['--serve', '--config', manifest], {cwd: root, env: {}, stdio: ['ignore', 'ignore', 'pipe']});
    gateway.stderr.on('data', data => { errors = (errors + data).slice(-4000); });
    for (let i = 0; i < 100; i++) {
      assert.equal(gateway.exitCode, null, errors);
      try { if ((await fetch(origin + '/login')).ok) return; } catch {}
      await new Promise(ok => setTimeout(ok, 50));
    }
    assert.fail(`Gateway startup timed out: ${errors}`);
  }
  async function signIn() {
    const context = await browser.newContext({baseURL: origin});
    context.setDefaultTimeout(8000);
    const page = await context.newPage();
    await page.goto('/');
    await page.getByLabel('Workspace access key').fill(key);
    const response = page.waitForResponse(r => r.request().method() === 'POST' && new URL(r.url()).pathname === '/login');
    await page.getByRole('button', {name: 'Sign in', exact: true}).click();
    assert.equal((await response).status(), 303);
    await page.getByRole('button', {name: 'Configuration', exact: true}).click();
    await page.getByRole('heading', {name: 'Connectors', exact: true}).waitFor();
    return {context, page};
  }
  const originalDirectory = join(root, 'original');
  const hostManaged = structuredClone(source);
  hostManaged.agents[0].config.acp.agentHome = originalDirectory;
  await writeFile(manifest, JSON.stringify(hostManaged));
  await start();
  const locked = await signIn();
  await locked.page.getByText('Ask the host to make the current directory available as a choice before changing it here.').waitFor();
  assert.equal(await locked.page.getByRole('combobox', {name: 'Agent directory', exact: true}).count(), 0);
  const lockedSettings = await (await locked.context.request.get(api)).json();
  const denied = await locked.context.request.patch(api, {headers: {Origin: origin}, data: {
    kind: 'agentDirectory', agent: 'alpha', choice: 'profile', revision: lockedSettings.revision,
  }});
  assert.equal(denied.status(), 422);
  assert.deepEqual(JSON.parse(await readFile(manifest, 'utf8')), hostManaged);
  await locked.context.close();
  await stop();
  source.agents[0].config.acp.agentHome = originalDirectory;
  source.privateWorkspace.directoryChoices.alpha.original = {path: originalDirectory};
  await writeFile(manifest, JSON.stringify(source));
  await start();
  const {context, page} = await signIn();
  const snapshot = await context.request.get(api);
  assert.equal(snapshot.status(), 200);
  const text = await snapshot.text();
  assert.ok(!text.includes(root) && !text.includes('never-expose-this-marker'));
  const settings = JSON.parse(text);
  const choices = settings.agents.find(agent => agent.id === 'alpha').directory?.choices;
  assert.equal(choices?.length, 9);
  for (const [id, type] of [['profile-no-cwd', 'hermes'], ['missing', 'unavailable'], ['alias', 'unavailable']]) {
    assert.deepEqual(choices.find(choice => choice.id === id), {id, type, available: false});
  }
  assert.equal(await page.getByLabel('Agent', {exact: true}).inputValue(), 'alpha');
  const picker = page.getByRole('combobox', {name: 'Agent directory', exact: true});
  const card = page.locator('section.configuration-card').filter({has: page.getByRole('heading', {name: 'Agent directory', exact: true})});
  assert.equal(await card.count(), 1, 'Directory editor should render for an enrolled agent');
  assert.equal(await picker.count(), 1, `Directory field should have its own label: ${await card.ariaSnapshot()}`);
  for (const [choice, type] of [['agent-home', 'Soulsteads Agent Home'], ['profile', 'Hermes profile'],
    ['openclaw', 'OpenClaw'], ['project', 'Custom'], ['uncertain', 'Unconfirmed']]) {
    await picker.selectOption(choice);
    await card.getByText(`Detected: ${type}`, {exact: true}).waitFor();
  }
  const save = card.getByRole('button', {name: 'Save agent directory for alpha', exact: true});
  assert.equal(await save.isEnabled(), false, 'Unconfirmed detection needs explicit confirmation');
  await card.getByRole('checkbox', {name: 'Use this directory without a confirmed type'}).check();
  assert.equal(await save.isEnabled(), true);
  await picker.selectOption('profile');
  const patch = async (agent, choice, headers = {Origin: origin}) => context.request.patch(api, {
    headers, data: {kind: 'agentDirectory', revision: settings.revision, agent, choice, confirmed: false},
  });
  assert.equal((await patch('alpha', 'profile', {Origin: 'https://other.example'})).status(), 403);
  assert.equal((await patch('beta', 'profile')).status(), 422);
  assert.equal((await patch('alpha', 'uncertain')).status(), 422);
  for (const refused of ['profile-no-cwd', 'missing', 'alias']) {
    assert.equal((await patch('alpha', refused)).status(), 422);
  }
  assert.deepEqual(JSON.parse(await readFile(manifest, 'utf8')), source);
  const response = page.waitForResponse(r => r.request().method() === 'PATCH' && new URL(r.url()).pathname === api);
  await save.click();
  assert.equal((await response).status(), 200);
  await card.getByText('Saved. Restart the service to apply.', {exact: true}).waitFor();
  const expected = structuredClone(source);
  expected.agents[0].config.acp.agentHome = workingDirectory;
  assert.deepEqual(JSON.parse(await readFile(manifest, 'utf8')), expected);
  await stop();
  const displaced = join(hermes, 'workspace-original');
  await rename(workingDirectory, displaced);
  await symlink(join(root, 'custom'), workingDirectory);
  assert.throws(() => execFileSync(binary, ['--check-config', '--config', manifest],
    {cwd: root, env: {}, stdio: ['ignore', 'pipe', 'pipe']}), error => {
    assert.match(error.stderr.toString(), /Workspace directory choice is no longer usable/);
    return error.status !== 0;
  });
  await rm(workingDirectory);
  await rename(displaced, workingDirectory);
  await start();
  const restarted = await signIn();
  assert.equal(await restarted.page.getByRole('combobox', {name: 'Agent directory', exact: true}).inputValue(), 'profile');
  await restarted.page.getByRole('button', {name: 'Back to chats'}).click();
  await restarted.page.locator('#agents').getByRole('button', {name: 'alpha', exact: true}).click();
  await restarted.page.getByLabel('Message', {exact: true}).fill('followup');
  const chat = '/api/agents/alpha/chat';
  const accepted = restarted.page.waitForResponse(r => r.request().method() === 'POST' && new URL(r.url()).pathname === `${chat}/turns`);
  await restarted.page.getByRole('button', {name: 'Send message', exact: true}).click();
  const sent = await accepted;
  assert.equal(sent.status(), 202, await sent.text());
  for (let i = 0; i < 80; i++) {
    const events = await readFile(audit, 'utf8').catch(error => {
      if (error.code !== 'ENOENT') throw error;
      return '';
    });
    const requests = events.trim().split('\n').filter(Boolean).map(JSON.parse);
    const session = requests.find(event => event.method === 'session/new');
    const turns = await (await restarted.context.request.get(chat)).json();
    const last = turns.turns.at(-1);
    if (last?.state === 'completed') {
      assert.equal(last.reply, 'followed');
      assert.ok(session && requests.some(event => event.method === 'session/prompt' && event.params.prompt[0].text === 'followup'),
        `No session and prompt in the ACP audit: ${requests.map(event => event.method).join(', ')}`);
      assert.equal(session.params.cwd, expected.agents[0].config.acp.agentHome);
      break;
    }
    await new Promise(ok => setTimeout(ok, 100));
    assert.ok(!last || ['queued', 'running'].includes(last.state), JSON.stringify(last));
    assert.ok(i < 79, 'No completed turn from the new directory');
  }
  await restarted.page.getByRole('button', {name: 'Configuration', exact: true}).click();
  const rollback = restarted.page.getByRole('combobox', {name: 'Agent directory', exact: true});
  await rollback.selectOption('original');
  const rollbackResponse = restarted.page.waitForResponse(r => r.request().method() === 'PATCH' && new URL(r.url()).pathname === api);
  await restarted.page.locator('section.configuration-card').filter({has: rollback})
    .getByRole('button', {name: 'Save agent directory for alpha', exact: true}).click();
  assert.equal((await rollbackResponse).status(), 200);
  assert.deepEqual(JSON.parse(await readFile(manifest, 'utf8')), source);
  await stop();
  await start();
  const restored = await signIn();
  assert.equal(await restored.page.getByRole('combobox', {name: 'Agent directory', exact: true}).inputValue(), 'original');
  const archivedCwd = await (await restored.context.request.get(chat)).json();
  assert.equal(archivedCwd.turns.at(-1).state, 'completed', 'Changing directory retains the transcript');
  const previousSettings = await (await restored.context.request.get(api)).json();
  assert.equal((await restored.context.request.patch(api, {headers: {Origin: origin}, data: {
    revision: previousSettings.revision, kind: 'agentDirectory', agent: 'alpha', choice: 'profile',
  }})).status(), 200);
  const completedTurns = archivedCwd.turns.length;
  const beforeResume = await readFile(audit, 'utf8');
  await stop();
  await start();
  const resumed = await signIn();
  const priorChat = await (await resumed.context.request.get(chat)).json();
  assert.equal((await resumed.context.request.post(`${chat}/turns`, {headers: {Origin: origin}, data: {
    revision: priorChat.revision, text: 'followup',
  }})).status(), 202);
  await resumed.page.waitForFunction(async ({chat, completedTurns}) => {
    const current = await (await fetch(chat)).json();
    return current.turns.length > completedTurns && current.turns.at(-1)?.state === 'completed';
  }, {chat, completedTurns});
  const resumeAudit = (await readFile(audit, 'utf8')).slice(beforeResume.length).trim().split('\n').map(JSON.parse);
  assert.ok(resumeAudit.some(event => event.method === 'session/load' && event.params.cwd === workingDirectory));
  assert.ok(!resumeAudit.some(event => event.method === 'session/new'), 'The prior chat was resumed, not replaced');
  console.log('Agent directory: four detected types, ambiguity confirmation, isolated save, post-restart ACP cwd, and original chat resumption passed.');
} finally {
  try { if (browser) await browser.close(); } finally {
    try { await stop(); } finally { await rm(root, {recursive: true, force: true}); }
  }
}
