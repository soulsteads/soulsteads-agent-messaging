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
const text = '## Browser answer\nhttps://maps.google.com/?q=1,2\n\n| Name | Value |\n| --- | --- |\n| safe | **bold** |\n\nMESSAGING_WORKSPACE_OK and _intentional_; \\__word_.\n\n<script>window.injected=true</script>'
function heldReply(text, label, finalText) {
  return {updates:[{update:{sessionUpdate:'agent_message_chunk',content:{type:'text',text}}}],
    startedFile:path.join(directory,`started-${label}`),releaseFile:path.join(directory,`release-${label}`),
    ...(finalText ? {text:finalText} : {}), stopReason:'end_turn'}
}
function releaseReply(label) {
  return writeFile(path.join(directory,`release-${label}`),'done')
}
function chatState(page) {
  return page.evaluate(() => JSON.parse(localStorage.getItem('oc-widget')))
}
function chatStatus(page) {
  return page.locator('#ss-chat-connection-status')
}
async function waitForChatOnline(page, expected = /^Online$/) {
  const status = chatStatus(page)
  await status.filter({hasText:expected.source === '^Online$' ? expected : /^Online/}).waitFor()
  assert.match(await status.textContent(), expected)
}
async function waitForChatOffline(page) {
  await chatStatus(page).filter({hasText:/^Reconnecting in/}).waitFor()
}
async function assertPromptCount(text, count) {
  const requests = (await readFile(audit,'utf8')).trim().split('\n').map(JSON.parse)
  assert.equal(requests.filter(row => row.method === 'session/prompt' && row.params.prompt[0]?.text === text).length,
    count, `actual ACP dispatches for "${text}"`)
}
async function trackRecoverySockets(page) {
  await page.addInitScript(() => {
    const Native = window.WebSocket
    window.recoverySockets = []
    window.WebSocket = class extends Native {
      constructor(...args) {
        super(...args)
        window.recoverySockets.push(this)
      }
    }
  })
}

await writeFile(script, JSON.stringify([
  { updates: [
    ...[
      {name:'skill_activate',title:'Load instructions',kind:'read',rawInput:{name:'hidden-skill'}},
      {title:'Read',kind:'read',rawInput:{path:'hidden-path'}},
      {title:'grep',kind:'search',rawInput:{pattern:'hidden-pattern'}},
    ].map((tool, i) => ({update:{sessionUpdate:'tool_call',toolCallId:`browser-${i}`,status:'in_progress',...tool}})),
    { update:{sessionUpdate:'agent_message_chunk', content:{type:'text',text:text.slice(0,40)}} },
    { update:{sessionUpdate:'agent_message_chunk', content:{type:'text',text:text.slice(40)}} },
  ], stopReason:'end_turn' },
  {text:'image accepted',stopReason:'end_turn'},
  {waitForFollowup:true},
  {error:true},
  {text:'recovered after cancellation and error',stopReason:'end_turn'},
  {text:'same relay conversation after browser clear',stopReason:'end_turn'},
  {text:'reply to the deliberately sent draft',stopReason:'end_turn'},
  {text:'reply to the floating widget draft',stopReason:'end_turn'},
  heldReply('Partial before healthy reconnect', 'healthy', 'rest of healthy reply'),
  {text:'same relay accepted the next draft',stopReason:'end_turn'},
  {text:'retained image accepted',stopReason:'end_turn'},
  {text:'terminal reply before the browser left',stopReason:'end_turn'},
  heldReply('Reply on the fresh relay', 'new-relay'),
  heldReply('Partial before gateway crash', 'crash'),
  {text:'reply after gateway crash recovery',stopReason:'end_turn'},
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
  if (!child || child.exitCode!==null || child.signalCode!==null) return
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
  browser=await chromium.launch({headless:true,chromiumSandbox:true,executablePath:process.env.PLAYWRIGHT_CHROMIUM_EXECUTABLE||undefined})
  const sandbox=await browser.newPage()
  await sandbox.goto('chrome://sandbox')
  assert.match(await sandbox.locator('body').innerText(),/You are adequately sandboxed/)
  await sandbox.close()
  const context=await browser.newContext()
  const page=await context.newPage()
  await page.addInitScript(()=>{
    const Native=window.WebSocket
    window.fixtureSockets=[]
    window.fixtureWireEvents=[]
    window.fixtureOutbound=[]
    window.WebSocket=class extends Native {
      constructor(...args){
        super(...args)
        window.fixtureSockets.push(this)
        this.addEventListener('message',event=>window.fixtureWireEvents.push(JSON.parse(event.data)))
      }
      send(data){window.fixtureOutbound.push(String(data));return super.send(data)}
    }
  })
  await page.setViewportSize({width:320,height:640})
  await page.goto(`${origin}/chat`)
  await page.waitForFunction(()=>document.querySelector('#ss-chat-connection-status')?.textContent==='Online')
  const reconnect=page.getByRole('button',{name:'Reconnect',exact:true})
  const clearBrowserTranscript=page.getByRole('button',{name:'Clear browser transcript',exact:true})
  const resetRelay=page.getByRole('button',{name:'Reset relay conversation',exact:true})
  const browserControls=page.getByRole('group',{name:'Browser chat controls'})
  const name='Soulsteads · Agent Messaging'
  assert.equal(await page.getByRole('heading',{name,level:1,exact:true}).count(),1)
  assert.equal(await page.getByRole('main',{name,exact:true}).count(),1)
  const favicon=await page.request.get(`${origin}/favicon.svg`)
  assert.equal(favicon.status(),200)
  assert.match(favicon.headers()['content-type'],/^image\/svg\+xml/)
  assert.equal(await favicon.text(),await readFile(new URL('../../assets/favicon.svg',import.meta.url),'utf8'))
  assert.equal(await browserControls.isVisible(),true)
  assert.equal(await browserControls.getByRole('status').textContent(),'Online')
  assert.match(await page.locator('#ss-chat-scope-note').textContent(),/not a signed-in account/i)
  await page.keyboard.press('Tab')
  assert(await reconnect.evaluate(el=>el.matches(':focus-visible')))
  await page.keyboard.press('Tab')
  assert(await clearBrowserTranscript.evaluate(el=>el.matches(':focus-visible')))
  await page.keyboard.press('Tab')
  await assertHeaderFocus(resetRelay)
  await page.emulateMedia({forcedColors:'active'})
  await assertHeaderFocus(resetRelay)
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
  outcomes.push('standalone controls, visible keyboard focus, no document overflow at 320/390/1440px')
  const embedded=await browser.newPage()
  await embedded.goto(`${origin}/test-embedded`)
  await embedded.waitForFunction(()=>document.querySelector('#oc-status')?.textContent==='Online')
  assert.equal(await embedded.getByRole('group',{name:'Browser chat controls'}).count(),0)
  assert.equal(await embedded.getByRole('button',{name:'Reset relay conversation'}).count(),0)
  assert.equal(await embedded.getByRole('button',{name:'Clear chat',exact:true}).isVisible(),true)
  await embedded.close()
  const floating = await browser.newPage()
  await floating.goto(`${origin}/test`)
  const launcher = floating.locator('.oc-bubble')
  const floatingPanel = floating.locator('.oc-panel--widget')
  assert.equal(await launcher.getAttribute('aria-expanded'), 'false')
  assert.equal(await launcher.getAttribute('aria-controls'), await floatingPanel.getAttribute('id'))
  assert.equal(await floatingPanel.isVisible(), false)
  await launcher.press('Enter')
  assert.equal(await launcher.getAttribute('aria-label'), 'Close chat')
  assert.equal(await launcher.getAttribute('aria-expanded'), 'true')
  assert.equal(await floating.getByRole('textbox', {name:'Message'}).evaluate(el=>el === document.activeElement), true)
  await floating.getByRole('textbox', {name:'Message'}).press('Escape')
  assert.equal(await floatingPanel.isVisible(), false)
  assert.equal(await launcher.getAttribute('aria-expanded'), 'false')
  assert.equal(await launcher.getAttribute('aria-label'), 'Open chat')
  assert.equal(await launcher.evaluate(el=>el === document.activeElement), true)
  await launcher.press('Enter')
  await floatingPanel.getByRole('button', {name:'Close chat',exact:true}).press('Enter')
  assert.equal(await floatingPanel.isVisible(), false)
  assert.equal(await launcher.evaluate(el=>el === document.activeElement), true)
  await floating.close()
  outcomes.push('floating widget exposes expanded state and restores focus on keyboard close')
  const connecting=await browser.newPage()
  let releaseRegistration
  const registration=new Promise(resolve=>{releaseRegistration=resolve})
  await connecting.routeWebSocket('**/ws?*',client=>{
    const relay=client.connectToServer()
    relay.onMessage(message=>{
      assert.equal(JSON.parse(String(message)).type,'connected')
      releaseRegistration(()=>client.send(message))
    })
  })
  await connecting.goto(`${origin}/chat`)
  const acknowledge=await Promise.race([registration,connecting.waitForTimeout(5000).then(()=>{
    throw new Error('relay did not send a registration acknowledgement')
  })])
  const waitingReconnect=connecting.getByRole('button',{name:'Reconnect',exact:true})
  assert.equal(await waitingReconnect.isDisabled(),true,'do not replace an unacknowledged relay connection')
  acknowledge()
  await connecting.waitForFunction(()=>!document.getElementById('ss-chat-reconnect').disabled)
  await connecting.close()
  const fallback=await browser.newPage()
  await fallback.addInitScript(()=>{HTMLDialogElement.prototype.showModal=undefined})
  await fallback.goto(`${origin}/chat`)
  await fallback.waitForFunction(()=>document.querySelector('#ss-chat-connection-status')?.textContent==='Online')
  await fallback.addStyleTag({content:'dialog { display: block }'})
  assert.equal(await fallback.locator('#ss-chat-clear-dialog').isVisible(),false,
    'closed confirmation must remain hidden without browser default styling')
  assert.equal(await fallback.getByRole('button',{name:'Reset relay conversation',exact:true}).count(),1,
    'standalone relay reset must require confirmation even without dialog support')
  const confirmation=fallback.waitForEvent('dialog')
  const fallbackClick=fallback.getByRole('button',{name:'Reset relay conversation',exact:true}).click()
  const fallbackDialog=await confirmation
  assert.equal(fallbackDialog.type(),'confirm')
  await fallbackDialog.dismiss()
  await fallbackClick
  assert.equal(await fallback.getByRole('button',{name:'Reconnect',exact:true}).isVisible(),true,
    'standalone reconnect remains available without dialog support')
  const fallbackClear=fallback.getByRole('button',{name:'Clear browser transcript',exact:true})
  const fallbackLocal=fallback.waitForEvent('dialog')
  const localClick=fallbackClear.click()
  const localDialog=await fallbackLocal
  assert.match(localDialog.message(),/does not clear the relay's conversation/i)
  await localDialog.dismiss()
  await localClick
  assert(await fallbackClear.evaluate(el=>el===document.activeElement))
  await fallback.close()
  const themedContext=await browser.newContext()
  const themedPage=await themedContext.newPage()
  await themedPage.addInitScript(()=>{
    window.OpenCodeWidget={theme:{primary:'#1261a0',header:'#1d3557',userBg:'#1261a0',userText:'#ffffff',botBg:'#f8fbff',botText:'#14213a'}}
  })
  await themedPage.goto(`${origin}/test`)
  await themedPage.waitForFunction(()=>document.querySelector('#oc-status')?.textContent==='Online')
  assert.equal(await themedPage.getByRole('group',{name:'Browser chat controls'}).count(),0)
  await themedPage.keyboard.press('Tab')
  await themedPage.keyboard.press('Enter')
  assert(await themedPage.getByRole('textbox',{name:'Message'}).evaluate(element=>element===document.activeElement))
  await themedPage.keyboard.press('Shift+Tab') // Attach image
  await themedPage.keyboard.press('Shift+Tab') // Close chat
  await assertHeaderFocus(themedPage.locator('.oc-hdr-actions').getByRole('button',{name:'Close chat'}))
  await themedPage.emulateMedia({forcedColors:'active'})
  await assertHeaderFocus(themedPage.locator('.oc-hdr-actions').getByRole('button',{name:'Close chat'}))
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
  assert.equal(await page.locator('.oc-msg--bot p').filter({hasText: 'and intentional;'}).textContent(),
    'MESSAGING_WORKSPACE_OK and intentional; _word.')
  assert.deepEqual(await page.locator('.oc-msg--bot p em').allTextContents(), ['intentional', 'word'])
  assert.equal(await page.locator('.oc-msg--bot td strong').textContent(),'bold')
  assert.equal(await page.evaluate(()=>window.injected),undefined)
  for (const text of ['📚 Loading skill', '📖 Reading', '🔎 Searching files']) {
    assert.equal(await page.locator('.oc-activity').getByText(`> ${text}`, {exact:true}).count(), 1)
  }
  assert.doesNotMatch((await page.locator('.oc-activity').allTextContents()).join(' '), /hidden-(skill|path|pattern)/)
  outcomes.push('typed input, shared tool labels, streamed split URL, Markdown/table DOM, inert HTML')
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
  const imageError = page.locator('.oc-img-error')
  assert.equal(await imageError.getAttribute('role'), 'alert')
  assert.equal(await imageError.evaluate(el=>getComputedStyle(el).display !== 'none'), true,
    'keep the empty live alert mounted so subsequent errors can be announced')
  await page.locator('input[type=file]').setInputFiles({name:'oversize.png',mimeType:'image/png',buffer:tooWide})
  await page.getByRole('alert').filter({hasText:'Image dimensions are too large.'}).waitFor()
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
  assert.equal(await reconnect.isDisabled(),true)
  assert.equal(await clearBrowserTranscript.isDisabled(),true)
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

  const storeFile=path.join(directory,'store.json')
  const before=JSON.parse(await readFile(storeFile,'utf8'))
  assert.equal(before.sessions.length,1)
  const saved=()=>page.evaluate(()=>JSON.parse(localStorage.getItem('oc-widget')||'{}'))
  const storedBeforeClear=await saved()
  assert.ok(storedBeforeClear.messages.length>=2)
  const thumbnailKeys=()=>page.evaluate(()=>Object.keys(sessionStorage).filter(key=>key.startsWith('oc-thumbnail:')))
  const thumbnailsBeforeClear=await thumbnailKeys()
  assert.equal(thumbnailsBeforeClear.length,1)
  const outboundBeforeClear=await page.evaluate(()=>window.fixtureOutbound.length)
  await page.locator('.oc-inp').fill('keep this unsent draft')
  const clearDialog=page.getByRole('dialog',{name:'Clear browser transcript?'})
  await clearBrowserTranscript.click()
  assert.equal(await clearDialog.isVisible(),true)
  assert.match(await clearDialog.textContent(),/does not clear the relay's conversation/i)
  await clearDialog.getByRole('button',{name:'Cancel'}).click()
  assert.deepEqual(await saved(),storedBeforeClear)
  assert(await clearBrowserTranscript.evaluate(el=>el===document.activeElement))
  await clearBrowserTranscript.click()
  await page.keyboard.press('Escape')
  assert.equal(await clearDialog.isVisible(),false)
  assert.deepEqual(await saved(),storedBeforeClear)
  await page.evaluate(()=>{
    const setItem=Storage.prototype.setItem
    Storage.prototype.setItem=function(key,value){
      if(this===localStorage&&key==='oc-widget') throw new DOMException('fixture denied storage','QuotaExceededError')
      return setItem.call(this,key,value)
    }
    window.restoreFixtureStorage=()=>{Storage.prototype.setItem=setItem}
  })
  await clearBrowserTranscript.click()
  await clearDialog.getByRole('button',{name:'Clear saved transcript'}).click()
  assert.match(await page.locator('#ss-chat-feedback').textContent(),/could not/i)
  assert.deepEqual(await saved(),storedBeforeClear)
  assert.equal(await page.locator('.oc-msg--bot h2').textContent(),'Browser answer')
  assert.deepEqual(await thumbnailKeys(),thumbnailsBeforeClear)
  await page.evaluate(()=>window.restoreFixtureStorage())
  await clearBrowserTranscript.click()
  await clearDialog.getByRole('button',{name:'Clear saved transcript'}).click()
  assert.deepEqual(await saved(),{clientId:storedBeforeClear.clientId,messages:[]})
  assert.deepEqual(await thumbnailKeys(),[])
  assert.equal(await page.locator('.oc-msg--user, .oc-msg--bot').count(),0)
  assert.equal(await page.locator('.oc-inp').inputValue(),'keep this unsent draft')
  assert.equal(await page.evaluate(()=>window.fixtureOutbound.length),outboundBeforeClear)
  assert.deepEqual(JSON.parse(await readFile(storeFile,'utf8')),before)

  const previousSockets=await page.evaluate(()=>window.fixtureSockets.length)
  await reconnect.click()
  await page.waitForFunction(previous=>window.fixtureSockets.length>previous && !document.getElementById('ss-chat-reconnect').disabled,previousSockets)
  const reconnectUrl=new URL(await page.evaluate(()=>window.fixtureSockets.at(-1).url))
  assert.equal(reconnectUrl.pathname,'/ws')
  assert.equal(reconnectUrl.searchParams.get('clientId'),storedBeforeClear.clientId)
  assert.equal(await page.evaluate(()=>window.fixtureOutbound.length),outboundBeforeClear)
  assert.equal(await page.locator('.oc-inp').inputValue(),'keep this unsent draft')
  await page.reload()
  await page.waitForFunction(()=>document.querySelector('#oc-status')?.textContent==='Online')
  assert.deepEqual(await saved(),{clientId:storedBeforeClear.clientId,messages:[]})
  assert.deepEqual(JSON.parse(await readFile(storeFile,'utf8')),before)
  await page.locator('.oc-inp').fill('continue the same relay conversation')
  await page.locator('.oc-send').click()
  await page.waitForFunction(()=>window.fixtureWireEvents.some(event=>event.type==='done'))
  assert.equal(await page.locator('.oc-msg--bot').last().textContent(),'same relay conversation after browser clear')
  assert.deepEqual(JSON.parse(await readFile(storeFile,'utf8')).sessions.map(s=>s.sessionId),before.sessions.map(s=>s.sessionId))
  outcomes.push('standalone transcript clear is browser-only; reconnect resumes the same relay conversation')

  page.once('dialog',dialog=>dialog.dismiss())
  await resetRelay.click()
  assert.equal(await page.locator('.oc-msg--bot').count(),1)
  assert.equal(await page.evaluate(()=>window.fixtureOutbound.length),1)
  page.once('dialog',dialog=>dialog.accept())
  await resetRelay.click()
  await page.waitForFunction(()=>document.querySelectorAll('.oc-msg').length===0)
  outcomes.push('only confirmed reset removes the relay binding')
  for(let attempt=0;attempt<100;attempt++) {
    if(JSON.parse(await readFile(storeFile,'utf8')).sessions.length===0) break
    await new Promise(resolve=>setTimeout(resolve,20))
  }
  const clearedStore=JSON.parse(await readFile(storeFile,'utf8'))
  assert.equal(clearedStore.sessions.length,0)
  const firstChat = await browser.newPage()
  firstChat.setDefaultTimeout(4000)
  await firstChat.clock.install()
  let nextConnection = 'offline'
  let withheldRegistration = false
  const draftPrompts = []
  await firstChat.routeWebSocket('**/ws?*', client => {
    const connection = nextConnection
    if (connection === 'offline') {
      client.close({code: 1013, reason: 'fixture relay offline'})
      return
    }
    const relay = client.connectToServer()
    relay.onMessage(message => {
      if (connection === 'stalled') {
        if (JSON.parse(String(message)).type === 'connected') withheldRegistration = true
        return
      }
      client.send(message)
    })
    client.onMessage(message => {
      const event = JSON.parse(String(message))
      if (event.type === 'message') draftPrompts.push(event.text)
      relay.send(message)
    })
  })
  await firstChat.goto(`${origin}/chat`)
  await firstChat.waitForFunction(() => document.getElementById('ss-chat-connection-status').textContent.startsWith('Reconnecting in'))
  const firstDraft = firstChat.getByRole('textbox', {name:'Message'})
  const firstSend = firstChat.getByRole('button', {name:'Send message'})
  const firstReconnect = firstChat.getByRole('button', {name:'Reconnect', exact:true})
  const sendDisabled = await firstSend.isDisabled()
  await firstDraft.fill('keep this offline draft')
  await firstDraft.press('Enter')
  assert.deepEqual({
    sendDisabled,
    draft: await firstDraft.inputValue(),
    userMessages: await firstChat.locator('.oc-msg--user').count(),
    canReconnect: await firstReconnect.isEnabled(),
  }, {sendDisabled:true, draft:'keep this offline draft', userMessages:0, canReconnect:true})
  nextConnection = 'stalled'
  await firstReconnect.press('Enter')
  for (let attempt = 0; !withheldRegistration && attempt < 100; attempt++) {
    await new Promise(resolve => setTimeout(resolve, 20))
  }
  assert.equal(withheldRegistration, true, 'the socket opened but registration was withheld')
  assert.equal(await firstChat.locator('#ss-chat-connection-status').textContent(), 'Connecting...')
  assert.equal(await firstReconnect.isDisabled(), true)
  assert.equal(await firstSend.isDisabled(), true)
  await firstDraft.press('Enter')
  assert.equal(await firstDraft.inputValue(), 'keep this offline draft')
  assert.deepEqual(draftPrompts, [])
  await firstChat.clock.fastForward(10000)
  await firstChat.waitForFunction(() => document.getElementById('ss-chat-connection-status').textContent.startsWith('Reconnecting in'))
  assert.equal(await firstReconnect.isEnabled(), true)
  nextConnection = 'online'
  await firstReconnect.press('Enter')
  assert.equal(await firstDraft.evaluate(element => element === document.activeElement), true)
  await firstChat.waitForFunction(() => document.getElementById('ss-chat-connection-status').textContent === 'Online')
  assert.equal(await firstSend.isEnabled(), true)
  assert.equal(await firstDraft.inputValue(), 'keep this offline draft')
  assert.deepEqual(draftPrompts, [])
  await firstDraft.press('Enter')
  await firstChat.getByText('reply to the deliberately sent draft', {exact:true}).waitFor()
  assert.deepEqual(draftPrompts, ['keep this offline draft'])
  await firstChat.close()
  outcomes.push('offline or stalled relay registration preserves drafts and allows retry without sending')
  const offlineWidget = await browser.newPage({viewport:{width:390,height:844}})
  await offlineWidget.clock.install()
  let widgetOnline = false
  const widgetPrompts = []
  await offlineWidget.routeWebSocket('**/ws?*', client => {
    if (!widgetOnline) {
      client.close({code:1013, reason:'fixture relay offline'})
      return
    }
    const relay = client.connectToServer()
    client.onMessage(message => {
      const event = JSON.parse(String(message))
      if (event.type === 'message') widgetPrompts.push(event.text)
      relay.send(message)
    })
  })
  await offlineWidget.goto(`${origin}/test`)
  await offlineWidget.getByRole('button',{name:'Open chat'}).click()
  await offlineWidget.waitForFunction(() => document.getElementById('oc-status').textContent.startsWith('Reconnecting in'))
  const widgetDraft = offlineWidget.getByRole('textbox', {name:'Message'})
  const widgetSend = offlineWidget.getByRole('button', {name:'Send message'})
  const widgetText = 'keep the floating draft editable'
  await widgetDraft.fill(widgetText)
  await widgetDraft.press('Enter')
  assert.equal(await widgetSend.isDisabled(), true)
  assert.equal(await widgetDraft.inputValue(), widgetText)
  assert.equal(await offlineWidget.locator('.oc-msg--user').count(), 0)
  widgetOnline = true
  await offlineWidget.clock.fastForward(1000)
  await offlineWidget.waitForFunction(() => document.getElementById('oc-status').textContent === 'Online')
  assert.equal(await widgetDraft.inputValue(), widgetText)
  assert.deepEqual(widgetPrompts, [])
  await widgetDraft.press('Enter')
  await offlineWidget.getByText('reply to the floating widget draft', {exact:true}).waitFor()
  assert.deepEqual(widgetPrompts, [widgetText])
  await offlineWidget.close()
  outcomes.push('floating widget keeps offline draft without a phantom send or automatic replay')
  const recovered = await browser.newPage({viewport:{width:390,height:844}})
  await trackRecoverySockets(recovered)
  await recovered.clock.install()
  await recovered.routeWebSocket('**/ws?*', socket => socket.connectToServer())
  await recovered.goto(`${origin}/chat`)
  await waitForChatOnline(recovered)
  const healthyClient = await chatState(recovered)
  const healthyDraft = recovered.getByRole('textbox',{name:'Message'})
  await healthyDraft.fill('healthy original')
  await healthyDraft.press('Enter')
  await recovered.getByText('Partial before healthy reconnect',{exact:true}).waitFor()
  await recovered.evaluate(() => window.recoverySockets.at(-1).close())
  await waitForChatOffline(recovered)
  await healthyDraft.fill('draft during healthy reconnect')
  await recovered.clock.fastForward(1000)
  await waitForChatOnline(recovered, /previous reply unconfirmed/)
  assert.equal((await chatState(recovered)).clientId, healthyClient.clientId)
  assert.equal(await recovered.getByRole('button',{name:'Send message'}).isDisabled(), true)
  await releaseReply('healthy')
  await waitForChatOnline(recovered, /^Online$/)
  assert.equal(await healthyDraft.inputValue(), 'draft during healthy reconnect')
  assert.equal((await chatState(recovered)).clientId, healthyClient.clientId)
  await healthyDraft.press('Enter')
  await recovered.getByText('same relay accepted the next draft',{exact:true}).waitFor()
  await assertPromptCount('healthy original', 1)
  await assertPromptCount('draft during healthy reconnect', 1)
  await recovered.close()
  outcomes.push('genuine terminal reply after reconnect resumes the same conversation without replay')

  const lost = await browser.newPage({viewport:{width:390,height:844}})
  await trackRecoverySockets(lost)
  await lost.clock.install()
  let dropTerminal = false
  let droppedFrames = 0
  await lost.routeWebSocket('**/ws?*', client => {
    const relay = client.connectToServer()
    relay.onMessage(message => {
      if (dropTerminal && JSON.parse(String(message)).type === 'done') {
        dropTerminal = false
        droppedFrames++
        client.close({code:1012,reason:'fixture drops one completed reply'})
        return
      }
      client.send(message)
    })
  })
  await lost.goto(`${origin}/chat`)
  await waitForChatOnline(lost)
  const lostDraft = lost.getByRole('textbox',{name:'Message'})
  const lostSend = lost.getByRole('button',{name:'Send message'})
  const imageFile = {name:'retained-pixel.png',mimeType:'image/png',buffer:Buffer.from(png,'base64')}
  await lost.locator('input[type=file]').setInputFiles(imageFile)
  await lost.waitForSelector('.oc-img-preview img')
  await lostDraft.fill('image before fresh relay')
  await lostDraft.press('Enter')
  await lost.getByText('retained image accepted',{exact:true}).waitFor()
  await lostSend.waitFor()
  await lost.waitForFunction(() => !document.querySelector('.oc-send').disabled)
  const beforeLost = await chatState(lost)
  const imageMessage = beforeLost.messages.find(({thumbnailKeys}) => thumbnailKeys?.length)
  assert.ok(imageMessage, 'the actual uploaded image must have a stored thumbnail key')
  const [priorThumbnailKey] = imageMessage.thumbnailKeys
  assert.ok(priorThumbnailKey.startsWith(`oc-thumbnail:${beforeLost.clientId}:`))
  await lost.evaluate(() => {
    const stored = JSON.parse(localStorage.getItem('oc-widget'))
    localStorage.setItem('oc-widget', JSON.stringify({clientId:stored.clientId,messages:stored.messages}))
  })
  await lost.reload()
  await waitForChatOnline(lost)
  assert.equal(await lost.locator('.oc-msg--user img').count(), 1, 'legacy saved thumbnail is readable')
  dropTerminal = true
  await lostDraft.fill('original with dropped terminal')
  await lostDraft.press('Enter')
  await waitForChatOffline(lost)
  assert.equal(droppedFrames, 1, 'only the real relay done frame was withheld')
  await lostDraft.fill('draft after the dropped terminal')
  await lost.clock.fastForward(1000)
  await waitForChatOnline(lost, /previous reply unconfirmed/)
  assert.equal((await chatState(lost)).clientId, beforeLost.clientId)
  await lost.clock.fastForward(330001)
  assert.match(await chatStatus(lost).textContent(), /previous reply unconfirmed/)
  assert.equal(await lostSend.isDisabled(), true, 'local timer is not confirmation')
  await lostDraft.press('Enter')
  await assertPromptCount('original with dropped terminal', 1)
  await assertPromptCount('draft after the dropped terminal', 0)
  assert.equal(await lostDraft.inputValue(), 'draft after the dropped terminal')
  const fresh = lost.getByRole('button',{name:'Start fresh relay conversation'})
  const oldSocketIndex = await lost.evaluate(() => window.recoverySockets.length - 1)
  lost.once('dialog', dialog => dialog.dismiss())
  await fresh.click()
  assert.equal(await lostDraft.inputValue(), 'draft after the dropped terminal')
  assert.equal((await chatState(lost)).clientId, beforeLost.clientId, 'dismissal must keep the relay ID')
  lost.once('dialog', dialog => dialog.accept())
  await fresh.click()
  await waitForChatOnline(lost, /^Online$/)
  const freshClient = (await chatState(lost)).clientId
  assert.notEqual(freshClient, beforeLost.clientId)
  assert.equal(await lostDraft.inputValue(), 'draft after the dropped terminal')
  assert.equal(await lostDraft.evaluate(element => element === document.activeElement), true)
  await lostDraft.press('Enter')
  await lost.getByText('Reply on the fresh relay',{exact:true}).waitFor()
  await lost.evaluate(index => {
    for (const frame of [{type:'chunk',text:'Retired socket text'},{type:'done'}]) {
      window.recoverySockets[index].dispatchEvent(new MessageEvent('message',{data:JSON.stringify(frame)}))
    }
  }, oldSocketIndex)
  assert.equal(await lost.getByText('Retired socket text',{exact:false}).count(), 0)
  assert.equal(await lostSend.isDisabled(), true, 'a terminal frame on the retired socket cannot finish the new request')
  await releaseReply('new-relay')
  await lost.waitForFunction(() => !document.querySelector('.oc-send').disabled)
  await assertPromptCount('original with dropped terminal', 1)
  await assertPromptCount('draft after the dropped terminal', 1)
  await lost.reload()
  await waitForChatOnline(lost)
  assert.equal((await chatState(lost)).clientId, freshClient)
  assert.equal(await lost.locator('.oc-msg--user img').count(), 1)
  assert.equal(await lost.evaluate(key => !!sessionStorage.getItem(key), priorThumbnailKey), true)
  assert.equal(await lost.getByText('terminal reply before the browser left',{exact:true}).count(), 1)
  assert.ok(!JSON.stringify(await chatState(lost)).includes(png))
  await lost.close()
  outcomes.push('missed real terminal and timer keep recovery actionable, preserve draft and legacy thumbnail, ignore retired socket')

  const crashChat = await browser.newPage({viewport:{width:390,height:844}})
  await crashChat.clock.install()
  await crashChat.goto(`${origin}/chat`)
  await waitForChatOnline(crashChat)
  const crashDraft = crashChat.getByRole('textbox',{name:'Message'})
  await crashDraft.fill('original request before crash')
  await crashDraft.press('Enter')
  await crashChat.getByText('Partial before gateway crash',{exact:true}).waitFor()
  const dead = once(child,'exit')
  child.kill('SIGKILL')
  await dead
  await waitForChatOffline(crashChat)
  await crashDraft.fill('preserved follow-up after crash')
  await start()
  await crashChat.clock.fastForward(1000)
  await waitForChatOnline(crashChat, /previous reply unconfirmed/)
  assert.equal(await crashChat.getByRole('button',{name:'Send message'}).isDisabled(),true)
  assert.equal(await crashDraft.inputValue(),'preserved follow-up after crash')
  crashChat.once('dialog',dialog=>dialog.accept())
  await crashChat.getByRole('button',{name:'Start fresh relay conversation'}).click()
  await waitForChatOnline(crashChat,/^Online$/)
  assert.equal(await crashDraft.inputValue(),'preserved follow-up after crash')
  assert.equal(await crashChat.getByText('Partial before gateway crash',{exact:true}).count(),1)
  await crashDraft.press('Enter')
  await crashChat.getByText('reply after gateway crash recovery',{exact:true}).waitFor()
  await assertPromptCount('original request before crash', 1)
  await assertPromptCount('preserved follow-up after crash', 1)
  await crashChat.close()
  outcomes.push('actual gateway crash preserves draft and allows one deliberate fresh-relay send')
  await context.close()
  console.log(JSON.stringify({directory,binary,outcomes,passed:outcomes.length}))
} finally {
  for (const label of ['healthy','new-relay','crash']) await releaseReply(label)
  if(browser) await browser.close()
  await stop()
}
