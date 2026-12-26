import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import vm from 'node:vm';

// Execute the production palette constructor, parser and click handlers with
// a minimal DOM double. Browser fixtures separately cover authenticated UI.
const source = readFileSync(new URL('../../assets/workspace.js', import.meta.url), 'utf8');
const start = source.indexOf('const workspaceCommands = [');
const end = source.indexOf("$('message').addEventListener('input'", start);
assert.ok(start >= 0 && end > start);
function fixture({choices, editor = true, backend = 'opencode', homeLink, stale = false, busy = false, readOnly = false} = {}) {
  const events = [], notices = [], dialogs = [];
  function element() {
    return {value:'', children:[], dataset:{}, hidden:false, disabled:false, listeners:{},
      append(...children) { this.children.push(...children); },
      setAttribute() {}, focus() {},
      addEventListener(type, listener) { this.listeners[type] = listener; },
      click() { this.listeners.click(); }};
  }
  const ids = new Map(['message','command-launcher','workspace-commands','command-options','turn-state'].map(id => [id, element()]));
  if (editor) ids.set('open-configuration', element());
  const state = {selected:{agent:'local',executionContext:{backend,homeLink},backendChoices:choices},
    chatReadFailure:stale, draftFiles:[], commandsDismissed:false, busy, locked:false};
  const context = vm.createContext({state, $: id=>ids.get(id), node:element,
    draftAgent:()=>readOnly ? undefined : state.selected.agent, syncDraftWarning(){}, syncSend(){},
    status: notice=>notices.push(notice), backendChatAllowed:()=>true,
    openBackendChat: (value,fromComposer)=>dialogs.push({value,fromComposer}),
    CustomEvent: class {constructor(type, options){this.type=type;this.detail=options.detail;}},
    document:{dispatchEvent(event){events.push(JSON.parse(JSON.stringify(event)));}}});
  vm.runInContext(source.slice(start,end),context);
  const click = name=>{
    ids.get('message').value = name.slice(0,4);
    vm.runInContext('updateCommandInput()',context);
    const button = ids.get('command-options').children.find(button=>button.dataset.command===name);
    assert.ok(button && !button.hidden,`${name} must be selectable`);
    button.click();
    assert.equal(ids.get('message').value,'');
  };
  const submit = text=>{context.text=text;vm.runInContext('runWorkspaceCommand(workspaceCommand(text))',context);};
  return {click,submit,events,notices,dialogs};
}
const expected = (backend,option) => ({type:'workspace-configuration-request',detail:{agent:'local',...(backend ? {backend} : {}),option,invoker:'composer'}});
{
  const f=fixture(); f.click('/model'); assert.deepEqual(f.events,[expected('opencode','model')]);
  f.click('/backend'); assert.deepEqual(f.events,[expected('opencode','model'),expected(undefined,'backend')]);
  assert.deepEqual(f.dialogs,[]);
}
{
  const f=fixture({choices:[{id:'codex',available:true}]}); f.click('/backend');
  assert.deepEqual(f.dialogs,[{value:undefined,fromComposer:true}]); assert.deepEqual(f.events,[]);
  f.submit('/backend codex'); assert.deepEqual(f.dialogs,[{value:undefined,fromComposer:true},{value:'codex',fromComposer:true}]);
}
{
  const f=fixture({editor:false}); f.click('/model'); f.click('/backend');
  assert.match(f.notices[0],/Configuration editing is disabled/);
  assert.match(f.notices[1],/No host-approved backend choices/);
  assert.deepEqual(f.events,[]);
}
{
  const f=fixture({stale:true}); f.click('/model'); f.click('/backend');
  assert.match(f.notices[0],/could not be confirmed/);
  assert.match(f.notices[1],/could not be confirmed/);
  assert.deepEqual(f.events,[]);
}
{
  const f=fixture({backend:'soulsteads'}); f.submit('/models');
  assert.deepEqual(f.events,[expected('soulsteads','model')]);
  f.submit('/model status'); f.submit('/model private-fixture-value');
  assert.match(f.notices[0],/does not verify/);
  assert.match(f.notices[1],/not supported/);
  assert.ok(!f.notices.join(' ').includes('private-fixture-value'));
  assert.equal(f.events.length,1);
}
{
  const f=fixture({backend:'codex',homeLink:'linked'});
  f.click('/model');
  f.submit('/models');
  f.submit('/model status');
  assert.deepEqual(f.events,[],'Home commands must not open the direct ACP editor');
  assert.equal(f.notices.length,3);
  for (const notice of f.notices) assert.match(notice,/review the Home profile/i);
}
{
  const f=fixture({backend:'codex'}); f.click('/model');
  assert.deepEqual(f.events,[expected('codex','model')]);
}
{
  // A command that cannot run must say why instead of appearing broken.
  const busyFixture=fixture({busy:true}); busyFixture.submit('/model');
  assert.match(busyFixture.notices[0],/Wait for the current request/);
  assert.deepEqual(busyFixture.events,[]);
  const readOnlyFixture=fixture({readOnly:true}); readOnlyFixture.submit('/model');
  assert.match(readOnlyFixture.notices[0],/read-only or archived chat/);
  assert.deepEqual(readOnlyFixture.events,[]);
}
console.log('Production command palette handlers: 8 cases passed; no network or configuration writes.');
