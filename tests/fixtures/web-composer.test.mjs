import assert from 'node:assert/strict'
import { readFileSync } from 'node:fs'
import { test } from 'node:test'
import vm from 'node:vm'

// Execute the actual composer handler with a send spy, without a running agent.
const source = readFileSync(new URL('../../assets/web-widget.js', import.meta.url), 'utf8')
const handler = source.match(/^  function onKey\(e\) \{[\s\S]*?^  \}/m)
assert.ok(handler, 'Expected the widget composer key handler')

function press(key, options = {}) {
  let prevented = false
  let sends = 0
  const event = { key, ...options, preventDefault() { prevented = true } }
  vm.runInNewContext(`${handler[0]}\nonKey(event)`, { event, doSend() { sends++ } })
  return { prevented, sends }
}

test('Enter sends; Shift+Enter leaves a newline', () => {
  assert.deepEqual(press('Enter'), { prevented: true, sends: 1 })
  assert.deepEqual(press('Enter', { shiftKey: true }), { prevented: false, sends: 0 })
})

test('Confirming IME text does not send the draft', () => {
  assert.deepEqual(press('Enter', { isComposing: true }), { prevented: false, sends: 0 })
  assert.deepEqual(press('Enter', { keyCode: 229 }), { prevented: false, sends: 0 })
})

test('Holding Enter does not send again or insert a newline', () => {
  assert.deepEqual(press('Enter', { repeat: true }), { prevented: true, sends: 0 })
})
