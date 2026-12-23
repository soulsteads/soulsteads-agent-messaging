// Called only from the synthetic in-process service_socket_tests provider.
// The short-lived fixture key and replacement token are passed by private stdin.
import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import {pathToFileURL} from 'node:url';
import {resolve} from 'node:path';
const input = JSON.parse(readFileSync(0,'utf8'));
const origin = new URL(process.argv[2]);
assert.equal(origin.protocol,'http:');
assert.equal(origin.hostname,'127.0.0.1');
const {chromium} = await import(process.env.SOULSTEADS_PLAYWRIGHT_MODULE
  ? pathToFileURL(resolve(process.env.SOULSTEADS_PLAYWRIGHT_MODULE)).href : 'playwright');
const browser = await chromium.launch({executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE,chromiumSandbox:true});
try {
  const page = await browser.newPage({viewport:{width:1280,height:800}});
  await page.goto(origin.href);
  await page.getByLabel('Workspace access key').fill(input.accessKey);
  await page.getByRole('button',{name:'Sign in',exact:true}).click();
  await page.getByRole('button',{name:'Configuration',exact:true}).click();
  await page.getByRole('button',{name:'Configure Telegram',exact:true}).click();
  const token = page.getByLabel('Replacement Telegram bot token',{exact:true});
  assert.equal(await token.getAttribute('type'),'password');
  assert.ok((await token.inputValue())==='','No credential may be displayed');
  await token.fill(input.token);
  await page.getByRole('button',{name:'Back to chats',exact:true}).click();
  await page.getByRole('button',{name:'Configuration',exact:true}).click();
  assert.ok((await token.inputValue())==='','Leaving configuration must clear the write-only input');
  await token.fill(input.token);
  const rotation=page.waitForResponse(r=>r.request().method()==='POST'&&new URL(r.url()).pathname==='/api/configuration/rotate-telegram');
  await page.getByRole('button',{name:'Save and apply replacement token',exact:true}).click();
  const res=await rotation;
  assert.equal(res.status(),200);
  const result=await res.json();
  assert.equal(result.outcome,'starting');
  assert.ok(!(JSON.stringify(result).includes(input.token)),'The response must omit the credential');
  await page.getByText('Replacement saved and selected.',{exact:false}).waitFor();
  assert.ok((await token.inputValue())==='','Completed input must be cleared');
  // The saved manifest changed, but the verified live handoff is not a
  // pending restart. Require a fresh read even if the new poll finished early.
  await page.getByRole('button',{name:'Reload configuration',exact:true}).click();
  await page.getByText('Saved configuration differs from service startup. Changes explicitly applied live do not require a restart; other saved changes still do.',{exact:true}).waitFor();
  assert.equal(await page.getByText('Saved changes are waiting for a service restart.',{exact:true}).count(),0);
  const verified = page.getByText('The running Telegram consumer has verified a polling response.',{exact:true});
  for(let i=0;i<20 && !await verified.isVisible();i++){
    await page.getByRole('button',{name:'Reload configuration',exact:true}).click();
    await page.waitForTimeout(200);
  }
  assert.equal(await verified.isVisible(),true,'Saved rotation must establish a verified poll');
  assert.ok(!(await page.locator('body').innerText()).includes(input.token),'The credential must not appear in the DOM');
  console.log('Real Chromium write-only Telegram rotation and post-apply verification passed.');
} finally {await browser.close();}
