// Real Workspace browser UI against test-only loopback identity provider.
import assert from 'node:assert/strict';
import {mkdir} from 'node:fs/promises';
import {join,resolve} from 'node:path';
import {pathToFileURL} from 'node:url';
const modulePath=process.env.SOULSTEADS_PLAYWRIGHT_MODULE;
const {chromium}=await import(modulePath ? pathToFileURL(resolve(modulePath)).href : 'playwright');
let input='';
for await(const chunk of process.stdin)input+=chunk;
const {origin,key,code,username,password}=JSON.parse(input);
input='';
const browser=await chromium.launch({executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,chromiumSandbox:true});
const delay=ms=>new Promise(ok=>setTimeout(ok,ms));
const screenshotDir=process.env.SOULSTEADS_CONFIGURATION_SCREENSHOT_DIR;
async function shot(page,name){
  if(screenshotDir){
    await mkdir(screenshotDir,{recursive:true});
    await page.screenshot({path:join(screenshotDir,'credential-'+name+'.png'),animations:'disabled'});
  }
}
try{
  const context=await browser.newContext({baseURL:origin,viewport:{width:411,height:814}});
  await context.route('**/*',route=>new URL(route.request().url()).origin===origin?route.continue():route.abort());
  const page=await context.newPage();
  page.setDefaultTimeout(10000);
  const errors=[];
  page.on('pageerror',error=>errors.push(error.message));
  await page.goto('/');
  await page.getByRole('heading',{name:'Create the first owner account',exact:true}).waitFor();
  await page.getByLabel('One-time enrollment code',{exact:true}).fill(code);
  await page.getByLabel('Username',{exact:true}).fill(username);
  await page.getByLabel('Password',{exact:true}).fill(password);
  const enrolled=page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/owner/enroll');
  await page.getByRole('button',{name:'Create account',exact:true}).click();
  assert.equal((await enrolled).status(),303);
  await delay(550);
  await page.getByLabel('Username',{exact:true}).fill(username);
  await page.getByLabel('Password',{exact:true}).fill(password);
  await page.getByRole('button',{name:'Sign in',exact:true}).click();
  await page.getByRole('button',{name:'Configuration',exact:true}).waitFor();
  await page.getByRole('button',{name:'Configuration',exact:true}).click();
  const panel=page.locator('#workspace-configuration');
  await panel.getByRole('button',{name:'Configure Discord',exact:true}).click();
  await panel.getByRole('heading',{name:'Discord',exact:true}).waitFor();
  const credentials=panel.locator('.connector-credential-setup');
  const token=credentials.getByLabel('Bot token',{exact:true});
  const status=credentials.locator('.connector-authentication');
  const save=credentials.getByRole('button',{name:'Save credentials',exact:true});
  const verify=credentials.getByRole('button',{name:'Check saved authentication',exact:true});
  assert.equal(await token.getAttribute('type'),'password');
  assert.equal(await token.inputValue(),'');
  assert.equal(await verify.isDisabled(),true);
  await shot(page,'blank-mobile');
  async function stage(value){
    await token.fill(value);
    const response=page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/api/configuration/stage-credentials');
    await save.click();
    const saved=await response;
    assert.equal(saved.status(),200);
    assert.ok(!(await saved.text()).includes(value),'Never echo the credential');
    await panel.getByRole('button',{name:'Check saved authentication',exact:true}).waitFor();
    assert.equal(await token.inputValue(),'');
    assert.notEqual(await status.getAttribute('data-tone'),'ready');
  }
  async function check(expected){
    const response=page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/api/configuration/test-credentials');
    await verify.click();
    const tested=await response;
    assert.equal(tested.status(),200);
    const body=await tested.json();
    assert.equal(body.status,expected);
    assert.equal(body.consumerStarted,false);
  }
  await stage('synthetic-bad');
  await check('invalid_or_unreachable');
  await status.filter({hasText:/Authentication failed/}).waitFor();
  assert.notEqual(await status.getAttribute('data-tone'),'ready');
  await stage('synthetic-good');
  await check('authenticated');
  await status.filter({hasText:/Authenticated · saved credential verified/}).waitFor();
  assert.equal(await status.getAttribute('data-tone'),'ready');
  await shot(page,'verified-mobile');
  await page.setViewportSize({width:1280,height:800});
  await credentials.scrollIntoViewIfNeeded();
  await shot(page,'verified-desktop');
  await page.setViewportSize({width:411,height:814});
  // A changed saved revision retires prior auth even if the token text did not
  // change; no stale green indication may admit enabling the connector.
  // Same-origin browser fetch keeps the actual Secure owner cookie, including
  // local Playwright versions whose APIRequestContext omits loopback cookies.
  const request=(method,path,data)=>page.evaluate(async({method,path,data})=>{
    const response=await fetch(path,{method,credentials:'same-origin',
      ...(data===undefined?{}:{headers:{'Content-Type':'application/json'},body:JSON.stringify(data)})});
    return {status:response.status,text:await response.text()};
  },{method,path,data});
  const get=await request('GET','/api/configuration');
  assert.equal(get.status,200);
  const cfg=JSON.parse(get.text);
  const changed=await request('PATCH','/api/configuration',{
    kind:'connector',agent:'local',connector:'discord',revision:cfg.revision,values:{allowedUsers:['1']},
  });
  assert.equal(changed.status,200);
  const latest=JSON.parse(changed.text);
  const stale=await request('POST','/api/configuration/test-credentials',{agent:'local',connector:'discord',revision:cfg.revision});
  assert.equal(stale.status,409);
  const refuse=await request('PATCH','/api/configuration',{
    kind:'connector',agent:'local',connector:'discord',revision:latest.revision,values:{enabled:true},
  });
  assert.equal(refuse.status,422);
  await page.getByRole('button',{name:'Reload configuration',exact:true}).click();
  await status.filter({hasText:/unverified/i}).waitFor();
  assert.notEqual(await status.getAttribute('data-tone'),'ready');
  await check('authenticated');
  await status.filter({hasText:/Authenticated · saved credential verified/}).waitFor();
  const enabled=panel.getByLabel('Enabled',{exact:true});
  await enabled.check();
  const savedEnabled=page.waitForResponse(r=>r.request().method()==='PATCH'&&new URL(r.url()).pathname==='/api/configuration');
  await enabled.locator('xpath=ancestor::form').getByRole('button',{name:"Save Discord changes for local",exact:true}).click();
  assert.equal((await savedEnabled).status(),200);
  await panel.getByRole('button',{name:/All connectors/}).click();
  const card=panel.locator('.connector-card').filter({has:page.getByRole('heading',{name:'Discord',exact:true})});
  assert.match(await card.innerText(),/Saved: Enabled · Live: Not running/);
  assert.deepEqual(errors,[]);
  // Established integration access remains usable, but cannot use new staged credential route.
  const integrated=await browser.newContext({baseURL:origin});
  const integrationPage=await integrated.newPage();
  await integrationPage.goto('/login');
  const legacy=await integrationPage.evaluate(async key=>{
    await fetch('/login',{method:'POST',credentials:'same-origin',body:new URLSearchParams({access_key:key})});
    const response=await fetch('/api/configuration',{credentials:'same-origin'});
    return {status:response.status,text:await response.text()};
  },key);
  assert.equal(legacy.status,200);
  const other=JSON.parse(legacy.text);
  assert.equal(other.credentialOwnerSession,false);
  const denied=await integrationPage.evaluate(async revision=>{
    const response=await fetch('/api/configuration/stage-credentials',{method:'POST',credentials:'same-origin',
      headers:{'Content-Type':'application/json'},body:JSON.stringify({agent:'local',connector:'discord',revision,values:{botToken:'synthetic-unapproved'}})});
    return response.status;
  },other.revision);
  assert.equal(denied,403);
  await integrated.close();
  await context.close();
  console.log('ACTUAL Chromium: write-only owner credential fields, invalid identity, verified green check, stale revision reset, and staged enable passed against isolated provider.');
}finally{await browser.close()}
