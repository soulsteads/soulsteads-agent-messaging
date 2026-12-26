import assert from 'node:assert/strict';
import {readFileSync} from 'node:fs';
import vm from 'node:vm';

// Deterministic, network-free execution of the actual production action/read
// functions. Explicit promise gates force the old-GET/new-POST order.
const source = readFileSync(new URL('../../assets/workspace.js', import.meta.url), 'utf8');
const slice = (start, end) => {
  const a = source.indexOf(start), b = source.indexOf(end, a);
  assert.ok(a >= 0 && b > a, start);
  return source.slice(a, b);
};
const script = [
  slice('function advanceSelection()', 'function show('),
  slice('function syncSend(', 'const liveReadFailure'),
  slice('let busyDepth = 0;', 'function guardDraft('),
  slice('function refreshChat()', "$('prompt').addEventListener('submit'"),
  slice('function decide(', 'let composerPress;'),
].join('\n');
const gate = () => Promise.withResolvers();
const flush = () => new Promise(resolve => setImmediate(resolve));
const turn = {id:'turn',state:'running'};
const snapshot = () => ({id:'chat',agent:'fixture',revision:1,turns:[{...turn}],progress:{approvals:[{id:'request'}]}});
function fixture() {
  const state = {selection:0, chatPoll:null, selected:snapshot(), locked:false, busy:false,
    liveUnavailable:false, submittedApprovals:new Map(), homePending:new Map(), cancellingTurn:null};
  const requests = [], notices = [], shows = [];
  const elements = new Map();
  const element = id => {
    if (!elements.has(id)) elements.set(id, {textContent:'',dataset:{},disabled:false,setAttribute(){},toggleAttribute(){}});
    return elements.get(id);
  };
  const navigation = {pending:null,returning:false};
  const status = (text, options) => {notices.push(text);state.statusNotice={turnNotice:options?.turnNotice};};
  const context = vm.createContext({state,navigation,$:element,status,document:{activeElement:null},
    activeTurn:()=>state.selected.turns.find(t=>t.state==='running'),draftAgent:()=>state.selected.agent,
    localComposerCommand:()=>false,homeReady:()=>true,drawCommands(){},
    syncControls:()=>vm.runInContext('syncSend()',context),drawProgress:()=>vm.runInContext('syncSend()',context),
    followBrowserHistory(){},readAttention(){},chatEndpoint:()=>'/read',endpoint:()=>'/write',
    api:(url,method='GET')=>{const pending=gate();requests.push({url,method,...pending});return pending.promise;},
    markChatReadFailure:()=>{state.chatReadFailure='unreachable';return true;},
    sameDirectChat:(previous,row)=>previous.id===row.id,storeRoute(){},
    show:row=>{shows.push(row);state.selected=row;vm.runInContext('advanceSelection()',context);},
    refreshHomeChange(){},
  });
  vm.runInContext(script,context);
  const call = code=>vm.runInContext(code,context);
  const refresh = () => call('refreshChat()');
  return {state,requests,notices,shows,element,call,refresh};
}

{
  const f=fixture(); f.refresh();
  assert.equal(f.state.busy,true);
  assert.equal(f.element('send').disabled,false,'Stop stays usable during unrelated refresh');
  f.call('stopTurn()');
  assert.equal(f.requests.length,2);
  assert.equal(f.element('send').disabled,true,'Do not duplicate a pending Stop');
  f.call('stopTurn()'); assert.equal(f.requests.length,2);
  f.requests[1].resolve({cancellation:'requested'}); await flush();
  assert.equal(f.state.busy,true,'Original job keeps the ordinary busy lock');
  assert.equal(f.state.selected.progress.cancellation,'requested');
  const notice=f.notices.at(-1);
  f.requests[0].resolve(snapshot()); await flush();
  assert.equal(f.state.selected.progress.cancellation,'requested','Older GET cannot undo acknowledged Stop');
  assert.equal(f.shows.length,0); assert.equal(f.notices.at(-1),notice);
  assert.equal(f.element('send').disabled,true); assert.equal(f.state.busy,false);
  f.refresh(); f.requests[2].resolve({...snapshot(),turns:[{...turn,state:'cancelled'}],progress:null}); await flush();
  assert.equal(f.state.selected.turns[0].state,'cancelled','Fresh read can settle the actual turn');
}
{
  const f=fixture(); f.refresh(); f.call("decide('turn','request','approve')");
  assert.equal(f.requests.length,2);
  assert.ok(f.state.submittedApprovals.has('request'));
  f.call("decide('turn','request','deny')"); assert.equal(f.requests.length,2,'No alternative while decision in flight');
  f.requests[1].reject(Object.assign(new Error('fixture failure'),{httpStatus:503})); await flush();
  assert.equal(f.state.submittedApprovals.get('request').unconfirmed,true);
  f.requests[0].resolve(snapshot()); await flush();
  assert.equal(f.state.submittedApprovals.get('request').unconfirmed,true,'Older GET cannot reopen an unconfirmed decision');
  assert.equal(f.shows.length,0); assert.match(f.notices.at(-1),/could not be confirmed/);
  f.call("decide('turn','request','deny')"); assert.equal(f.requests.length,2,'No replay or alternate decision before a fresh GET');
  f.refresh(); f.requests[2].resolve(snapshot()); await flush();
  assert.equal(f.state.submittedApprovals.has('request'),false);
  assert.match(f.notices.at(-1),/still pending/);
  f.call("decide('turn','request','deny')"); assert.equal(f.requests.length,4);
  f.requests[3].resolve(null); await flush();
  assert.equal(f.state.submittedApprovals.has('request'),true,'Explicit retry receives its own submission lock');
  assert.equal(f.state.busy,false);
}
{
  const f=fixture(); f.refresh(); f.call('stopTurn()');
  f.requests[1].reject(Object.assign(new Error('Cancel failed'),{httpStatus:503})); await flush();
  f.requests[0].reject(new TypeError('old read failed')); await flush();
  assert.equal(f.state.chatReadFailure,undefined,'Retired GET failure cannot poison current chat');
  assert.match(f.notices.at(-1),/Cancel failed/);
  assert.equal(f.state.cancellingTurn,null); assert.equal(f.element('send').disabled,false);
  f.call('stopTurn()'); assert.equal(f.requests.length,3,'Failed Stop can be retried explicitly');
  f.requests[2].resolve({cancellation:'requested'}); await flush();
  assert.equal(f.state.selected.progress.cancellation,'requested');
}
console.log('Production urgent ordering: acknowledged Stop, unconfirmed approval, stale error and explicit retry passed (no network).');
