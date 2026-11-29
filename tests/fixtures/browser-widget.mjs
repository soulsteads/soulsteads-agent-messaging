import assert from 'node:assert/strict'
import { spawn } from 'node:child_process'
import { once } from 'node:events'
import { mkdtemp, writeFile, readFile } from 'node:fs/promises'
import { createServer } from 'node:net'
import path from 'node:path'
import { pathToFileURL } from 'node:url'

const [binary, acp, playwrightModule, temporaryRoot] = process.argv.slice(2).map(value => path.resolve(value))
const { chromium } = await import(pathToFileURL(playwrightModule).href)
const directory = await mkdtemp(path.join(temporaryRoot, 'browser-qualification-'))
const reservation = createServer()
reservation.listen(0, '127.0.0.1')
await once(reservation, 'listening')
const port = reservation.address().port
await new Promise(resolve => reservation.close(resolve))
const origin = `http://127.0.0.1:${port}`
const script = path.join(directory, 'script.json')
const audit = path.join(directory, 'audit.jsonl')
const text = '## Browser answer\nhttps://maps.google.com/?q=1,2\n\n| Name | Value |\n| --- | --- |\n| safe | **bold** |\n\n<script>window.injected=true</script>'
await writeFile(script, JSON.stringify([
  { updates: [
    { update:{sessionUpdate:'agent_message_chunk', content:{type:'text',text:text.slice(0,40)}} },
    { update:{sessionUpdate:'agent_message_chunk', content:{type:'text',text:text.slice(40)}} },
  ], stopReason:'end_turn' },
  {text:'image accepted',stopReason:'end_turn'},
  {waitForFollowup:true},
  {error:true},
  {text:'recovered after cancellation and error',stopReason:'end_turn'},
]))
const configuration = {
  rateLimitSeconds:0, sessionStorePath:path.join(directory,'store.json'),
  acp:{command:acp,args:[],env:{ACP_FIXTURE_MATRIX_SCRIPT:script,
    ACP_FIXTURE_MATRIX_COUNTER:path.join(directory,'counter'),ACP_FIXTURE_RPC_AUDIT:audit}},
  web:{enabled:true,host:'127.0.0.1',port,allowedOrigins:[origin],attachments:{enabled:true,maxFilesPerMessage:1,maxWidth:64,maxHeight:64,maxPixels:4096}},
}
const configFile = path.join(directory,'config.json')
await writeFile(configFile,JSON.stringify(configuration))
let child
let browser
let stderr = ''
const outcomes = []
async function start() {
  child = spawn(binary,['--config',configFile,'--serve'],{cwd:directory,
    env:{PATH:process.env.PATH,HOME:directory,TMPDIR:temporaryRoot,TMP:temporaryRoot,TEMP:temporaryRoot,SESSION_BASE_DIR:path.join(directory,'sessions')},
    stdio:['ignore','ignore','pipe']})
  child.stderr.on('data',chunk => {stderr+=chunk})
  for (let attempt=0;attempt<100;attempt++) {
    assert.equal(child.exitCode,null,stderr)
    try { if ((await fetch(`${origin}/health`)).ok) return } catch {}
    await new Promise(resolve=>setTimeout(resolve,50))
  }
  throw new Error(`isolated server did not start: ${stderr}`)
}
async function stop() {
  if (!child || child.exitCode!==null) return
  const exit=once(child,'exit')
  child.kill('SIGINT')
  const timer=setTimeout(()=>child.kill('SIGKILL'),5000)
  try { const [code]=await exit; assert.equal(code,0,stderr) } finally {clearTimeout(timer)}
}
function luminance([r,g,b]) {
  const linear = value => value<=0.04045 ? value/12.92 : ((value+0.055)/1.055)**2.4
  return 0.2126*linear(r)+0.7152*linear(g)+0.0722*linear(b)
}
async function assertHeaderFocus(button) {
  const { focused, outline, style, width, opacity, background } = await button.evaluate(element=>{
    const css=getComputedStyle(element)
    return {
      focused:element===document.activeElement && element.matches(':focus-visible'),
      outline:css.outlineColor, style:css.outlineStyle, width:parseFloat(css.outlineWidth),
      opacity:Number(css.opacity), background:getComputedStyle(element.closest('.oc-hdr')).backgroundColor,
    }
  })
  const name=await button.getAttribute('aria-label')
  assert(focused,`${name} must receive visible keyboard focus`)
  assert.equal(style,'solid')
  assert(width>=2,`${name} needs a visible outline`)
  const rgb=color=>{
    assert.match(color,/^rgb\(\d+, \d+, \d+\)$/)
    return color.match(/\d+/g).map(value=>Number(value)/255)
  }
  const backdrop=rgb(background)
  const ring=rgb(outline).map((value,i)=>value*opacity+backdrop[i]*(1-opacity))
  const levels=[luminance(ring),luminance(backdrop)].sort((a,b)=>a-b)
  const contrast=(levels[1]+0.05)/(levels[0]+0.05)
  assert(contrast>=3,`${name} focus outline contrast is ${contrast.toFixed(2)}:1; expected at least 3:1`)
}
try {
  await start()
  browser=await chromium.launch({headless:true,args:['--no-sandbox'],executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE||undefined})
  const context=await browser.newContext()
  const page=await context.newPage()
  await page.addInitScript(()=>{
    const Native=window.WebSocket
    window.fixtureSockets=[]
    window.fixtureWireEvents=[]
    window.WebSocket=class extends Native {constructor(...args){super(...args);window.fixtureSockets.push(this);this.addEventListener('message',event=>window.fixtureWireEvents.push(JSON.parse(event.data)))}}
  })
  await page.setViewportSize({width:320,height:640})
  await page.goto(`${origin}/chat`)
  await page.waitForFunction(()=>document.querySelector('#oc-status')?.textContent==='Online')
  await page.keyboard.press('Tab')
  await assertHeaderFocus(page.getByRole('button',{name:'Clear chat'}))
  await page.emulateMedia({forcedColors:'active'})
  await assertHeaderFocus(page.getByRole('button',{name:'Clear chat'}))
  await page.emulateMedia({forcedColors:'none'})
  await page.locator('.oc-inp').focus()
  const presentation=await page.evaluate(()=>{
    const input=document.querySelector('.oc-inp')
    const messages=document.querySelector('.oc-msgs')
    const root=document.documentElement
    const styles=getComputedStyle(input)
    return {
      inputName:input?.getAttribute('aria-label'),
      messageRole:messages?.getAttribute('role'),
      messageLive:messages?.getAttribute('aria-live'),
      focusWidth:styles.outlineWidth,
      focusOffset:styles.outlineOffset,
      overflowing:root.scrollWidth>root.clientWidth,
    }
  })
  assert.equal(presentation.inputName,'Message')
  assert.equal(presentation.messageRole,'log')
  assert.equal(presentation.messageLive,'polite')
  assert.equal(presentation.focusWidth,'3px')
  assert.equal(presentation.focusOffset,'2px')
  assert.equal(presentation.overflowing,false)
  for (const width of [390,1440]) {
    await page.setViewportSize({width,height:900})
    assert.equal(await page.evaluate(()=>document.documentElement.scrollWidth>document.documentElement.clientWidth),false,`no document overflow at ${width}px`)
  }
  outcomes.push('accessible operator chrome, visible keyboard focus, no document overflow at 320/390/1440px')
  const themedContext=await browser.newContext()
  const themedPage=await themedContext.newPage()
  await themedPage.addInitScript(()=>{
    window.OpenCodeWidget={theme:{primary:'#1261a0',header:'#1d3557',userBg:'#1261a0',userText:'#ffffff',botBg:'#f8fbff',botText:'#14213a'}}
  })
  await themedPage.goto(`${origin}/test`)
  await themedPage.waitForFunction(()=>document.querySelector('#oc-status')?.textContent==='Online')
  await themedPage.keyboard.press('Tab')
  await themedPage.keyboard.press('Enter')
  assert(await themedPage.getByRole('textbox',{name:'Message'}).evaluate(element=>element===document.activeElement))
  await themedPage.keyboard.press('Shift+Tab') // Attach image
  await themedPage.keyboard.press('Shift+Tab') // Close chat
  await assertHeaderFocus(themedPage.getByRole('button',{name:'Close chat'}))
  await themedPage.emulateMedia({forcedColors:'active'})
  await assertHeaderFocus(themedPage.getByRole('button',{name:'Close chat'}))
  await themedPage.keyboard.press('Shift+Tab')
  await assertHeaderFocus(themedPage.getByRole('button',{name:'Clear chat'}))
  await themedPage.emulateMedia({forcedColors:'none'})
  await assertHeaderFocus(themedPage.getByRole('button',{name:'Clear chat'}))
  outcomes.push('embedded and floating header controls have at least 3:1 keyboard focus contrast, including forced colors')
  const send=themedPage.getByRole('button',{name:'Send message'})
  const sendStyle=()=>send.evaluate(async element=>{
    await Promise.all(element.getAnimations().map(animation=>animation.finished))
    const css=getComputedStyle(element)
    return { background:css.backgroundColor, border:css.borderTopColor, shadow:css.boxShadow }
  })
  const rest=await sendStyle()
  assert.equal(rest.background,'rgb(18, 97, 160)')
  assert.equal(rest.border,rest.background)
  assert.equal(await send.isEnabled(),true)
  await send.hover()
  const hover=await sendStyle()
  assert.equal(hover.background,rest.background,'Send must retain the configured primary color on hover')
  assert.equal(hover.border,rest.border,'Send must retain the configured border color on hover')
  assert.notEqual(hover.shadow,rest.shadow,'Send must still give visible hover feedback')
  assert.equal(await themedPage.locator('.oc-hdr').evaluate(element=>getComputedStyle(element).backgroundColor),'rgb(29, 53, 87)')
  await themedContext.close()
  outcomes.push('embed configuration keeps caller primary and header theme overrides, including Send hover')
  await page.locator('.oc-inp').fill('browser prompt')
  await page.locator('.oc-send').click()
  await page.waitForFunction(()=>document.querySelector('.oc-msg--bot h2')?.textContent==='Browser answer')
  await page.waitForFunction(()=>window.fixtureWireEvents.some(event=>event.type==='done'))
  assert.equal(await page.locator('.oc-msg--bot').count(),1,'one completed prompt must render one bot bubble')
  assert.equal(await page.locator('.oc-msg--bot a').getAttribute('href'),'https://maps.google.com/?q=1,2')
  assert.equal(await page.locator('.oc-msg--bot td strong').textContent(),'bold')
  assert.equal(await page.evaluate(()=>window.injected),undefined)
  outcomes.push('typed input, streamed split URL, Markdown/table DOM, inert HTML')
  await page.reload()
  await page.waitForFunction(()=>document.querySelector('#oc-status')?.textContent==='Online')
  assert.equal(await page.locator('.oc-msg--bot h2').textContent(),'Browser answer')
  outcomes.push('reload preserves source text and re-renders persisted links/table')
  const png=await page.evaluate(()=>{const canvas=document.createElement('canvas');canvas.width=1;canvas.height=1;return canvas.toDataURL('image/png').split(',')[1]})
  await page.locator('input[type=file]').setInputFiles({name:'pixel.png',mimeType:'image/png',buffer:Buffer.from(png,'base64')})
  await page.waitForSelector('.oc-img-preview img')
  await page.locator('.oc-inp').fill('with image')
  await page.evaluate(()=>window.fixtureWireEvents=[])
  await page.locator('.oc-send').click()
  await page.waitForFunction(()=>Array.from(document.querySelectorAll('.oc-msg--bot')).some(element=>element.textContent.includes('image accepted')))
  await page.waitForFunction(()=>window.fixtureWireEvents.some(event=>event.type==='done'))
  assert.equal(await page.locator('.oc-msg--bot').count(),2,'image prompt must add exactly one bot bubble')
  const requests=(await readFile(audit,'utf8')).trim().split('\n').map(line=>JSON.parse(line))
  const imagePrompt=requests.filter(request=>request.method==='session/prompt').at(-1)
  assert.equal(imagePrompt.params.prompt[1].type,'image')
  assert.equal(imagePrompt.params.prompt[1].mimeType,'image/png')
  const persisted=await page.evaluate(()=>JSON.parse(localStorage.getItem('oc-widget')))
  assert(!JSON.stringify(persisted).includes(png),'image bytes must not enter durable browser history')
  outcomes.push('real file selection/bitmap preview/native ACP image; no persisted image bytes')
  const tooWide=Buffer.from(png,'base64');tooWide.writeUInt32BE(50000,16)
  await page.locator('input[type=file]').setInputFiles({name:'oversize.png',mimeType:'image/png',buffer:tooWide})
  await page.waitForFunction(()=>document.querySelector('.oc-img-error')?.textContent.length>0)
  assert.equal(await page.locator('.oc-img-preview img').count(),0)
  outcomes.push('header dimensions rejected before browser bitmap decoding')
  await page.evaluate(()=>window.fixtureSockets.at(-1).close())
  await page.waitForFunction(()=>window.fixtureSockets.length>=2 && window.fixtureSockets.at(-1).readyState===1)
  assert.equal(await page.locator('.oc-msg--bot h2').textContent(),'Browser answer')
  outcomes.push('WebSocket reconnect retains history and same session')
  await page.evaluate(()=>window.fixtureWireEvents=[])
  await page.locator('.oc-inp').fill('waiting prompt')
  await page.locator('.oc-send').click()
  await page.waitForFunction(()=>window.fixtureWireEvents.some(event=>event.type==='thinking'))
  for(let attempt=0;attempt<100;attempt++) {
    const requests=(await readFile(audit,'utf8')).trim().split('\n').map(line=>JSON.parse(line))
    if(requests.filter(request=>request.method==='session/prompt').length===3) break
    assert(attempt<99,'cancel fixture must reach actual ACP prompt')
    await new Promise(resolve=>setTimeout(resolve,20))
  }
  await page.evaluate(()=>window.fixtureSockets.at(-1).send(JSON.stringify({type:'message',text:'/cancel'})))
  await page.waitForFunction(()=>{
    const terminal=window.fixtureWireEvents.findIndex(event=>event.type==='prompt_end'&&event.stopReason==='cancelled')
    return terminal>=0&&window.fixtureWireEvents.slice(terminal+1).some(event=>event.type==='done')
  })
  assert.equal(await page.locator('.oc-inp').isDisabled(),false)
  assert((await readFile(audit,'utf8')).includes('session/cancel'))
  outcomes.push('native cancellation reaches ACP and terminal done restores input')
  await page.evaluate(()=>window.fixtureWireEvents=[])
  await page.locator('.oc-inp').fill('backend error')
  await page.locator('.oc-send').click()
  await page.waitForFunction(()=>window.fixtureWireEvents.some(event=>event.type==='error')&&window.fixtureWireEvents.some(event=>event.type==='done'))
  assert.equal(await page.locator('.oc-inp').isDisabled(),false)
  outcomes.push('ACP failure terminates and restores browser input')
  await page.evaluate(()=>window.fixtureWireEvents=[])
  await page.locator('.oc-inp').fill('recovery prompt')
  await page.locator('.oc-send').click()
  await page.waitForFunction(()=>window.fixtureWireEvents.some(event=>event.type==='done'))
  assert.equal(await page.locator('.oc-msg--bot').filter({hasText:'recovered after cancellation and error'}).count(),1)
  assert.equal(await page.locator('.oc-inp').isDisabled(),false)
  outcomes.push('recovery after cancel/error renders exactly one terminal bot bubble')
  await stop()
  await start()
  await page.reload()
  await page.waitForFunction(()=>document.querySelector('#oc-status')?.textContent==='Online')
  assert.equal(await page.locator('.oc-msg--bot h2').textContent(),'Browser answer')
  outcomes.push('actual binary restart reuses stored backend mapping and browser history')
  await page.locator('button[title="Clear chat"]').click()
  await page.waitForFunction(()=>document.querySelectorAll('.oc-msg').length===0)
  outcomes.push('explicit clear confirmation removes browser history')
  for(let attempt=0;attempt<100;attempt++) {
    if(JSON.parse(await readFile(path.join(directory,'store.json'),'utf8')).sessions.length===0) break
    await new Promise(resolve=>setTimeout(resolve,20))
  }
  const clearedStore=JSON.parse(await readFile(path.join(directory,'store.json'),'utf8'))
  assert.equal(clearedStore.sessions.length,0)
  await context.close()
  console.log(JSON.stringify({directory,binary,outcomes,passed:outcomes.length}))
} finally {
  if(browser) await browser.close()
  await stop()
}
