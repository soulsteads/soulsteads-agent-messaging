'use strict';

const $ = id => document.getElementById(id);
const state = {
  rows: [], selected: null, settings: null, agents: [], agentOptions: {}, setupOnly: false,
  busy: false, locked: false, chatPoll: null, follow: false, chatReadFailure: null,
  accessNotice: '',
  selection: 0, writeUnconfirmed: false, draftAtCapacity: false,
  directChanged: false,
  activityKey: '', activityTurn: '', approvalKey: '', submittedApprovals: new Map(), liveUnavailable: false, streamText: '',
  history: historyWindow(null, null), latestTurns: [], pastActivity: new Map(),
  commandsDismissed: false, commandsFromLauncher: false, statusNotice: null, pollValidator: null,
  draftFiles: [], cancellingTurn: null,
  homePreview: null,
  homePreviewRequest: null,
  homePending: new Map(),
  backendChatPreview: null,
};
const chatTags = new WeakMap();
const chatViews = new Map();
const chatFragment = /^#chat-([\da-f]{8}-[\da-f]{4}-4[\da-f]{3}-[89ab][\da-f]{3}-[\da-f]{12})$/i;
const navigation = {current: null, pending: null, returning: false};
const attention = {rows: [], unavailable: false, timer: null, request: null, rendered: ''};
const sessions = '/api/conversations';
const settingsPath = '/api/settings';
const endpoint = id => `${sessions}/${encodeURIComponent(id)}`;
const chatEndpoint = agent => `/api/agents/${encodeURIComponent(agent)}/chat`;
const homeEndpoint = agent => `/api/agents/${encodeURIComponent(agent)}/home`;
const status = (text, {quiet = false, turnNotice = null} = {}) => {
  if (state.accessNotice) return;
  state.statusNotice = {turnNotice};
  const notice = $('status');
  notice.classList.toggle('sr-only', !text || quiet);
  notice.textContent = text;
};
const narrowScreen = matchMedia('(max-width: 45rem)');
const sidebarOpen = {desktop: true, mobile: false};
const sidebarMode = () => narrowScreen.matches ? 'mobile' : 'desktop';
const turnLabels = {
  running: 'Agent is working…', completed: 'Turn completed.', cancelled: 'Turn cancelled.',
  stopped: 'Agent stopped before completing the turn.',
  interrupted: 'Turn interrupted. Check the transcript before sending again.',
};

// A reply is blank when it contains only Unicode whitespace and BOMs.
function hasReply(turn) { return /[^\p{White_Space}\uFEFF]/u.test(turn?.reply ?? ''); }

function turnStatus(turn) {
  if (!turn) return '';
  if (turn.reply_truncated && !hasReply(turn)) {
    return `${turnLabels[turn.state]} Saved reply truncated. No reply text was retained.`;
  }
  if ((turn.state === 'stopped' || turn.state === 'completed') && !hasReply(turn)) {
    return 'Agent returned no reply. Check the transcript before sending again.';
  }
  return turnLabels[turn.state];
}

async function api(url, method = 'GET', body, pollTag, signal = AbortSignal.timeout(20000)) {
  const response = await fetch(url, {
    method, redirect: 'error', cache: 'no-store', credentials: 'same-origin',
    signal,
    ...(body === undefined ? {} : {headers: {'Content-Type': 'application/json'}, body: JSON.stringify(body)}),
    ...(pollTag ? {headers: {'If-None-Match': pollTag}} : {}),
  });
  if (response.status === 401 || response.status === 403) {
    if (!state.locked) {
      const message = document.querySelector('.sign-out')
        ? 'Workspace access denied. Reload this page to sign in again.'
        : 'Workspace access denied. Sign in through the private proxy and reload.';
      const notice = hasAnyDraft() ? message + ' Your unsent draft was cleared when access ended.' : message;
      clearWorkspace();
      status(notice);
      state.accessNotice = notice;
    }
    throw new Error(state.accessNotice || 'Workspace access denied.');
  }
  if (pollTag && response.status === 304) return {row: null, tag: pollTag};
  if (!response.ok) {
    if (response.status === 429 && method === 'POST' && url.endsWith('/turns')) {
      const seconds = Number(response.headers.get('Retry-After'));
      const rejection = await response.json().catch(() => null);
      if (rejection?.code === 'workspace_cooldown' && Number.isInteger(seconds) && seconds >= 1 && seconds <= 600) {
        throw Object.assign(new Error('Agent cooldown'), {httpStatus: 429, cooldownSeconds: seconds});
      }
    }
    const homeFailure = url.endsWith('/home') && [409, 424].includes(response.status);
    const backendChatFailure = url.endsWith('/chat/new') && [409, 422, 424].includes(response.status);
    // Use only the owning service's fixed capacity response. Other 409s
    // still need reconciliation. Transport errors remain unconfirmed.
    const atCapacity = response.status === 409 && method === 'POST' && url.endsWith('/turns')
      && await response.text().catch(() => '') === 'Workspace conversation limit reached';
    const message = (homeFailure || backendChatFailure) ? await response.text()
      : response.status === 409
      ? 'The workspace changed or a limit was reached. Reload before trying again.'
      : response.status === 413 ? 'This request exceeds the workspace size limit.'
      : response.status === 422 ? 'Check the message or attachment limits and try again.'
      : response.status === 424 && method === 'POST' && url.endsWith('/turns')
        ? await response.text()
      : `Workspace request failed (${response.status}).`;
    throw Object.assign(new Error(message), {httpStatus: response.status, atCapacity});
  }
  if (response.status === 204) return null;
  const row = await response.json();
  const tag = response.headers.get('ETag');
  if (pollTag !== undefined) return {row, tag};
  if (row && typeof row === 'object' && tag && method === 'GET'
    && url.startsWith('/api/agents/') && url.endsWith('/chat')) chatTags.set(row, tag);
  return row;
}

function clearWorkspace({clearRoute = true} = {}) {
  state.locked = true;
  state.rows = [];
  state.agents = [];
  state.agentOptions = {};
  state.setupOnly = false;
  state.settings = null;
  state.homePending.clear();
  state.backendChatPreview = null;
  chatViews.clear();
  stopAttention();
  navigation.pending = null;
  navigation.current = null;
  if (clearRoute) history.replaceState(null, '', location.pathname);
  $('workspace').hidden = true;
  for (const id of ['settings', 'prompt']) $(id).reset();
  $('conversation-search').value = '';
  $('default-agent').replaceChildren();
  document.dispatchEvent(new Event('workspace-access-cleared'));
  show(null);
}

function searchTerms() {
  return $('conversation-search').value.trim().toLowerCase().split(/\s+/).filter(Boolean);
}

function matchesSearch(terms, value) {
  const label = value.toLowerCase();
  return terms.every(term => label.includes(term));
}

function drawList({searching = false} = {}) {
  const focusedButton = document.activeElement?.closest?.('#agents button, #conversations button');
  const focusedKey = focusedButton
    ? focusedButton.dataset.agent ?? focusedButton.dataset.conversation : null;
  const terms = searchTerms();
  const matches = value => matchesSearch(terms, value);
  const agents = state.agents.filter(matches);
  const rows = state.rows.filter(row => matches(`${row.title} ${row.agent}`));
  $('conversation-sidebar').classList.toggle('is-searching', Boolean(terms.length));
  const scroll = [$('agents'), $('conversations')].map(list => list.scrollTop);
  $('agents').replaceChildren(...agents.map(agent => {
    const item = node('li');
    const button = node('button', 'row-title', agent);
    button.type = 'button';
    button.dataset.agent = agent;
    button.setAttribute('aria-current', String(!state.directChanged && !state.selected?.readOnly && state.selected?.agent === agent));
    button.addEventListener('click', () => {
      if (!state.directChanged && !state.selected?.readOnly && state.selected?.agent === agent) {
        closeMobileSidebar();
        return;
      }
      void chooseChat({agent}, button);
    });
    item.append(button);
    return item;
  }));
  const result = !terms.length ? '' : agents.length || rows.length
    ? `${agents.length} direct, ${rows.length} earlier` : 'No chats or agents match your search.';
  if ($('conversation-results').textContent !== result) $('conversation-results').textContent = result;
  const earlier = $('history');
  earlier.hidden = !rows.length;
  if (searching) earlier.open = Boolean(terms.length && rows.length);
  $('conversations').replaceChildren(...rows.map(row => {
    const item = document.createElement('li');
    const button = document.createElement('button');
    button.dataset.conversation = row.id;
    button.type = 'button';
    const title = document.createElement('span');
    title.className = 'row-title';
    title.textContent = row.title;
    const agent = document.createElement('span');
    agent.className = 'row-agent';
    agent.textContent = `${row.agent}${row.selectedBackend ? ` · ${row.selectedBackend}` : ''}${row.archived ? ' (archived)' : ' · Read-only'}`;
    button.setAttribute('aria-label', `${title.textContent} · ${agent.textContent}`);
    button.append(title, agent);
    button.setAttribute('aria-current', String(row.id === state.selected?.id));
    button.addEventListener('click', () => {
      if (row.id !== state.selected?.id) void chooseChat({id: row.id}, button);
      else closeMobileSidebar();
    });
    item.append(button);
    return item;
  }));
  if (!searching) {
    $('agents').scrollTop = scroll[0];
    $('conversations').scrollTop = scroll[1];
  }
  $('no-agents').hidden = Boolean(state.agents.length);
  drawAttention(terms);
  syncControls();
  // Redrawing the lists replaces the focused row; put focus back on its
  // replacement (or search) instead of dropping it to <body>.
  if (focusedKey && document.activeElement === document.body) {
    const replacement = [...document.querySelectorAll('#agents button, #conversations button')]
      .find(button => (button.dataset.agent ?? button.dataset.conversation) === focusedKey
        && !button.disabled && button.getClientRects().length);
    const fallback = $('conversation-search').disabled ? $('detail-heading') : $('conversation-search');
    (replacement ?? fallback).focus({preventScroll: true});
  }
}

function drawAttention(terms = searchTerms()) {
  const rows = attention.rows.filter(row => matchesSearch(terms, row.agent));
  const list = $('attention-chats');
  const focused = list.contains(document.activeElement) ? document.activeElement.dataset.conversation : null;
  const badge = $('attention-badge');
  const count = attention.rows.reduce((total, row) => total + row.count, 0);
  badge.hidden = !count;
  badge.textContent = count ? String(count) : '';
  $('attention-unavailable').hidden = !attention.unavailable;
  const announcement = attention.unavailable ? 'Approval status unavailable.'
    : count ? `${count} ${count === 1 ? 'approval needs' : 'approvals need'} attention.` : '';
  if ($('attention-announcement').textContent !== announcement) $('attention-announcement').textContent = announcement;
  // While Configuration covers the chats, an approval must not block the
  // agent silently: show a visible, announced banner there instead.
  const configOpen = !$('workspace-configuration').hidden;
  const banner = $('configuration-attention');
  banner.hidden = !(configOpen && count);
  const bannerText = count
    ? `${count} ${count === 1 ? 'approval needs' : 'approvals need'} your decision in chats. The agent is waiting.`
    : '';
  if ($('configuration-attention-text').textContent !== bannerText) {
    $('configuration-attention-text').textContent = bannerText;
  }
  const reviewLabel = count ? 'Review ' + count + (count === 1 ? ' approval' : ' approvals') : 'Review approvals';
  if ($('configuration-attention-back').textContent !== reviewLabel) {
    $('configuration-attention-back').textContent = reviewLabel;
  }
  $('attention').hidden = !rows.length;
  const rendered = JSON.stringify([rows, state.selected?.id]);
  if (rendered === attention.rendered) return;
  attention.rendered = rendered;
  list.replaceChildren(...rows.map(({agent, conversation, count}) => {
    const item = node('li');
    const button = node('button');
    const label = `${count} ${count === 1 ? 'approval' : 'approvals'} needed`;
    button.type = 'button';
    button.disabled = state.busy;
    button.dataset.conversation = conversation;
    button.dataset.agent = agent;
    button.setAttribute('aria-current', String(state.selected?.id === conversation));
    button.setAttribute('aria-label', `${agent} · ${label}`);
    button.append(node('span', 'row-title', agent), node('span', 'row-agent', label));
    button.addEventListener('click', () => { void chooseChat({id: conversation, attention: true}, button); });
    item.append(button);
    return item;
  }));
  if (focused) {
    const replacement = [...list.querySelectorAll('button')]
      .find(button => button.dataset.conversation === focused && !button.disabled);
    const fallback = $('conversation-search').disabled ? $('detail-heading') : $('conversation-search');
    (replacement ?? fallback).focus({preventScroll: true});
  }
}

$('configuration-attention-back').addEventListener('click', () => $('configuration-back').click());

function stopAttention() {
  clearTimeout(attention.timer);
  attention.request?.abort();
  attention.request = null;
  attention.rows = [];
  attention.unavailable = false;
}

async function readAttention() {
  if (state.locked || document.hidden || $('workspace').hidden) return;
  clearTimeout(attention.timer);
  attention.request?.abort();
  const request = new AbortController();
  attention.request = request;
  const current = () => attention.request === request && !state.locked && !document.hidden;
  try {
    const signal = AbortSignal.any([request.signal, AbortSignal.timeout(2500)]);
    const rows = await api('/api/attention', 'GET', undefined, undefined, signal);
    if (!current()) return;
    if (!Array.isArray(rows) || rows.some(row => !state.agents.includes(row.agent)
      || !chatFragment.test(`#chat-${row.conversation}`) || !Number.isSafeInteger(row.count) || row.count < 1)) {
      throw new Error('Invalid approval status.');
    }
    attention.rows = rows;
    attention.unavailable = false;
  } catch {
    if (!current()) return;
    attention.rows = [];
    attention.unavailable = true;
  } finally {
    if (current()) {
      attention.request = null;
      drawAttention();
      attention.timer = setTimeout(readAttention, 4250);
    }
  }
}

document.addEventListener('visibilitychange', () => {
  if (document.hidden) {
    stopAttention();
    drawAttention();
  } else {
    void readAttention();
  }
});

function closeMobileSidebar() {
  if (sidebarMode() !== 'mobile') return;
  sidebarOpen.mobile = false;
  drawSidebar();
  $('detail-heading').focus();
}

function routeInBrowser() {
  const fragment = location.hash;
  const id = fragment.match(chatFragment)?.[1]?.toLowerCase();
  const entry = history.state?.workspaceEntry;
  return {
    entry: Number.isSafeInteger(entry) && entry >= 0 ? entry : null,
    id,
    invalid: Boolean(fragment && !id),
    agent: !fragment ? history.state?.agent : undefined,
  };
}

function storeRoute(row, {push = false, entry = navigation.current?.entry ?? 0} = {}) {
  const hash = row?.id ? `#chat-${row.id}` : '';
  const data = {workspaceEntry: entry + Number(push), agent: row?.id ? null : row?.agent ?? null};
  const url = `${location.pathname}${location.search}${hash}`;
  if (push) history.pushState(data, '', url);
  else history.replaceState(data, '', url);
  navigation.current = {entry: data.workspaceEntry, data, url};
}

async function readChat({agent, id, invalid}) {
  if (invalid) throw new Error('This chat link is invalid. Choose a chat from the sidebar.');
  if (!id) {
    if (!state.agents.includes(agent)) throw new Error('This agent is no longer available. Choose another chat.');
    return api(chatEndpoint(agent));
  }
  try {
    const row = await api(endpoint(id));
    if (row.id !== id || !state.agents.includes(row.agent)) throw new Error('Workspace returned an unexpected chat.');
    if (!row.archived && !state.rows.some(earlier => earlier.id === id)) {
      const direct = await api(chatEndpoint(row.agent));
      if (direct.id === id) return direct;
    }
    return {...row, readOnly: true};
  } catch (error) {
    if (error.httpStatus !== 404) throw error;
    throw new Error('This chat is no longer available. Choose another chat from the sidebar.');
  }
}

function chatViewKey(row) {
  if (!row) return null;
  if (row.readOnly) return `earlier:${row.id}`;
  return row.id ?? `empty:${row.agent}`;
}

function saveChatView() {
  const row = state.selected;
  if (!row) return;
  const key = chatViewKey(row);
  const input = $('message');
  const draft = hasPromptDraft() ? {
    text: input.value, files: state.draftFiles, start: input.selectionStart, end: input.selectionEnd,
    revision: row.revision, recovery: state.writeUnconfirmed ? $('draft-conflict-message').textContent : '',
    atCapacity: state.draftAtCapacity,
  } : null;
  const history = {...state.history, turns: [...state.history.turns], loading: false};
  // Cache open, completed activity reads. An in-flight result belongs to the
  // selection it started on and must be requested again from the drawer.
  const activity = new Map([...state.pastActivity].filter(([, record]) => record.drawer.open
    && !record.body.querySelector('.tool-history-status:only-child')));
  const disclosures = ['execution-details', 'goal-details', 'activity-drawer'].filter(id => $(id).open);
  chatViews.delete(key);
  chatViews.set(key, {draft, history, latest: state.latestTurns, reading: readingPosition, activity, disclosures,
    approvalTurn: activeTurn()?.id, approvals: new Map(state.submittedApprovals), focus: lastThreadFocus});
  for (const [oldKey, view] of chatViews) {
    if (chatViews.size <= 8) break;
    if (!view.draft && !view.approvals.size) chatViews.delete(oldKey);
  }
}

function openChat(row, restoreFocus) {
  saveChatView();
  let key = chatViewKey(row);
  let view = chatViews.get(key);
  if (!view && row.id && !row.readOnly) {
    key = chatViewKey({agent: row.agent});
    view = chatViews.get(key);
  }
  chatViews.delete(key);
  show(row, {view, focus: restoreFocus ? view?.focus ?? 'heading' : 'heading'});
}

async function chooseChat(target, control) {
  let opened = false;
  await perform(async current => {
    let row;
    try { row = await readChat(target); }
    catch (error) { if (current()) throw error; return; }
    if (navigation.pending || !current()) return;
    if (chatViewKey(row) === chatViewKey(state.selected)) {
      updateTurn(row);
      closeMobileSidebar();
      $('detail-heading').focus();
    } else {
      openChat(row, false);
      storeRoute(row, {push: true});
    }
    status(target.attention && (row.readOnly || row.progress?.cancellation || !row.progress?.approvals?.length)
      ? 'No approvals are pending in this chat.' : '');
    opened = true;
    // Recovering by picking a chat manually retires the load retry.
    $('workspace-retry').hidden = true;
  });
  if (!opened && !state.busy && !state.locked && !navigation.pending && !navigation.returning) {
    const fallback = $('conversation-search');
    (control.isConnected ? control : fallback).focus({preventScroll: true});
  }
}

function followBrowserHistory() {
  if (!navigation.pending || state.busy || state.locked) return;
  const target = navigation.pending;
  navigation.pending = null;
  void perform(async current => {
    // A Stop or approval may retire the old read while browser navigation
    // is waiting. Keep the latest history intent, and re-read after busy ends.
    const retired = () => {
      if (current()) return false;
      if (!state.locked && !navigation.pending) navigation.pending = target;
      return true;
    };
    try {
      const row = await readChat(target);
      if (retired() || navigation.pending) return;
      if (chatViewKey(row) !== chatViewKey(state.selected)) openChat(row, true);
      storeRoute(row, {entry: target.entry ?? navigation.current?.entry ?? 0});
      status('');
    } catch (error) {
      if (retired() || navigation.pending) return;
      const current = navigation.current;
      if (current && target.entry !== null && target.entry !== current.entry) {
        navigation.returning = true;
        history.go(current.entry - target.entry);
      } else if (current) {
        history.replaceState(current.data, '', current.url);
      }
      throw error;
    }
  });
}

window.addEventListener('popstate', () => {
  const route = routeInBrowser();
  if (navigation.returning && route.entry === navigation.current?.entry) {
    navigation.returning = false;
    return;
  }
  navigation.returning = false;
  navigation.pending = route;
  followBrowserHistory();
});

function activeTurn() {
  if (!state.selected?.readOnly) return state.selected?.turns?.find(turn => turn.state === 'running');
}

// Remember the visible turn before responsive reflow moves it. Scroll events
// caused by reflow must not replace the previous viewport's anchor.
const transcript = $('transcript');
const transcriptScroller = transcript.parentElement;
const viewportSize = () => `${window.innerWidth}:${window.innerHeight}`;
let measuredViewport = viewportSize();
let readingPosition;
let lastThreadFocus;
const viewFocus = new Map([
  ['message', $('message')], ['heading', $('detail-heading')], ['transcript', transcriptScroller],
]);
document.addEventListener('focusin', event => {
  for (const [key, target] of viewFocus) {
    if (event.target === target) lastThreadFocus = key;
  }
});

function restoreReadingPosition(position) {
  if (!position || position.scope !== state.selected?.id) return;
  if (position.latest) transcriptScroller.scrollTop = transcriptScroller.scrollHeight;
  else if (position.anchor) {
    const {id, offset} = position.anchor;
    const item = [...transcript.children].find(row => row.dataset.turnId === id);
    if (item) {
      const rect = item.getBoundingClientRect();
      const top = transcriptScroller.getBoundingClientRect().top;
      transcriptScroller.scrollTop += rect.top - top - Math.max(offset, 2 - rect.height);
    }
  }
  rememberReadingPosition();
}

function rememberReadingPosition() {
  if (viewportSize() !== measuredViewport) return;
  const top = transcriptScroller.getBoundingClientRect().top;
  const latest = transcriptScroller.scrollHeight - transcriptScroller.scrollTop - transcriptScroller.clientHeight < 24;
  let anchor;
  if (!latest) {
    for (const item of transcript.children) {
      const rect = item.getBoundingClientRect();
      if (rect.bottom > top + 1 && item.dataset.turnId) {
        anchor = {id: item.dataset.turnId, offset: rect.top - top};
        break;
      }
    }
  }
  readingPosition = {scope: state.selected?.id, latest, anchor};
}
transcriptScroller.addEventListener('scroll', rememberReadingPosition, {passive: true});
window.addEventListener('resize', () => requestAnimationFrame(() => {
  if (viewportSize() === measuredViewport) return;
  measuredViewport = viewportSize();
  restoreReadingPosition(readingPosition);
  rememberReadingPosition();
}));

function drawTranscript(toLatest = false) {
  const history = $('transcript').parentElement;
  const atBottom = history.scrollHeight - history.scrollTop - history.clientHeight < 24;
  const previousTop = history.scrollTop;
  const focusedDownload = document.activeElement?.matches('button[data-download-identity]')
    ? document.activeElement.dataset.downloadIdentity : null;
  const focusedControl = document.activeElement;
  const focusedHistory = focusedControl?.closest('.turn-tool-history');
  const focusedInTranscript = focusedControl && $('transcript').contains(focusedControl)
    ? {turn: focusedControl.closest('[data-turn-id]')?.dataset.turnId,
       tag: focusedControl.tagName, label: focusedControl.getAttribute('aria-label'),
       href: focusedControl.getAttribute('href'), text: focusedControl.textContent.trim()}
    : null;
  const turns = [...state.history.turns, ...state.latestTurns];
  // The latest server snapshot covers the whole conversation, including
  // older pages whose transcript rows are no longer part of each poll.
  const retained = new Set(state.selected?.activityTurnIds ?? []);
  const inHistory = new Set(state.settings?.showLiveProgress
    ? turns.filter(turn => turn.state !== 'running' && retained.has(turn.id)
        && turn.id !== state.latestTurns.at(-1)?.id).map(turn => turn.id)
    : []);
  for (const [id, record] of state.pastActivity) {
    if (!inHistory.has(id)) {
      record.body.replaceChildren();
      state.pastActivity.delete(id);
    }
  }
  const items = turns.map(turn => {
    const item = document.createElement('li');
    item.dataset.turnId = turn.id;
    const line = (speaker, label, text, files = false) => {
      const block = document.createElement('div');
      block.className = `chat-line chat-${speaker}`;
      const heading = document.createElement('strong');
      heading.textContent = label;
      const body = node(speaker === 'agent' ? 'div' : 'p', 'message');
      if (speaker === 'agent') renderReply(body, text, files, turn.id);
      else body.textContent = text;
      block.append(heading, body);
      item.append(block);
    };
    const media = turn.attachments ? `\n${turn.attachments} image attachment(s)` : '';
    line('you', 'You', turn.text + media);
    if (hasReply(turn)) line('agent', 'Agent', turn.reply + (turn.reply_truncated ? '\n[Saved reply truncated]' : ''),
      turn.state === 'completed' && !turn.reply_truncated);
    if (turn.state !== 'running' && (turn.state !== 'completed' || !hasReply(turn))) {
      line('status', 'Status', turnStatus(turn));
    }
    if (inHistory.has(turn.id)) item.append(pastActivityRow(state.selected.id, turn));
    return item;
  });
  $('welcome').hidden = !state.selected || state.selected.readOnly || Boolean(items.length);
  if (!items.length && state.selected?.readOnly) items.push(node('li', 'empty-thread', 'No messages in this chat.'));
  $('transcript').replaceChildren(...items);
  if (focusedDownload !== null) {
    const replacement = [...$('transcript').querySelectorAll('button[data-download-identity]')]
      .find(button => button.dataset.downloadIdentity === focusedDownload);
    replacement?.focus({preventScroll: true});
  }
  if (focusedHistory) {
    if (focusedControl.isConnected) focusedControl.focus({preventScroll: true});
    else history.focus({preventScroll: true});
  }
  // Links, summaries and copy buttons inside the transcript are recreated on
  // redraw too; restore an equivalent control in the same turn, or the
  // transcript region, rather than dumping focus to <body>.
  if (focusedInTranscript && document.activeElement === document.body) {
    const item = [...$('transcript').children]
      .find(row => row.dataset.turnId === focusedInTranscript.turn);
    const candidates = item ? [...item.querySelectorAll('a[href], button, summary')] : [];
    const replacement = candidates.find(el => el.tagName === focusedInTranscript.tag
      && el.getAttribute('aria-label') === focusedInTranscript.label
      && el.getAttribute('href') === focusedInTranscript.href
      && el.textContent.trim() === focusedInTranscript.text);
    (replacement ?? history).focus({preventScroll: true});
  }
  history.scrollTop = toLatest || atBottom ? history.scrollHeight : previousTop;
  syncHistoryControl();
  rememberReadingPosition();
}

const transcriptPageSize = 24;

function historyWindow(scope, before) {
  return {scope, before, turns: [], loading: false, pinned: false};
}

// Preserve a contiguous history boundary for loaded pages and any pending read.
// The initial page can also temporarily pin an outgoing row's focused download.
function advanceHistory(scope, nextTurns, before) {
  const history = state.history;
  if (scope === history.scope) {
    const firstShared = state.latestTurns.findIndex(turn => turn.id === nextTurns[0]?.id);
    if (firstShared >= 0 && state.latestTurns.slice(firstShared).every((turn, i) => turn.id === nextTurns[i]?.id)) {
      const outgoing = state.latestTurns.slice(0, firstShared);
      const focus = document.activeElement?.closest('button[data-download-identity]');
      const focusedTurn = focus?.closest('[data-turn-id]')?.dataset.turnId;
      const scroll = $('transcript').parentElement;
      const reading = scroll.scrollHeight - scroll.scrollTop - scroll.clientHeight >= 24;
      const pin = outgoing.some(turn => turn.id === focusedTurn)
        || (history.pinned && (reading || history.turns.some(turn => turn.id === focusedTurn)));
      if (history.loading || (history.turns.length && !history.pinned) || pin) {
        if (!history.turns.length && !history.loading) history.pinned = true;
        history.turns.push(...outgoing);
        return;
      }
    }
    // Drop detached pages when there is no overlap. Once a temporary reader
    // returns to the latest messages, keep only the bounded live page again.
  }
  state.history = historyWindow(scope, before);
}

function syncHistoryControl() {
  const button = $('load-older');
  const available = Boolean(state.selected?.id && state.history.scope === state.selected.id && state.history.before);
  button.hidden = !available;
  button.disabled = state.history.loading;
  button.textContent = state.history.loading ? 'Loading older messages…' : 'Load older messages';
}

async function loadOlder() {
  const page = state.history;
  if (page.loading || !page.before || !state.selected?.id || page.scope !== state.selected.id) return;
  const cursor = page.before;
  const buttonHadFocus = document.activeElement === $('load-older');
  const scroll = $('transcript').parentElement;
  page.loading = true;
  syncHistoryControl();
  try {
    const result = await api(`${endpoint(page.scope)}/turns?before=${encodeURIComponent(cursor)}`);
    if (state.history !== page || state.selected?.id !== page.scope || page.before !== cursor) return;
    if (!Array.isArray(result.turns)) throw new Error('Workspace returned an invalid history page.');
    const known = new Set([...page.turns, ...state.latestTurns].map(turn => turn.id));
    const additions = result.turns.filter(turn => !known.has(turn.id));
    // The reader may have scrolled while the page was in flight.
    const port = scroll.getBoundingClientRect();
    const visible = [...$('transcript').children].find(item => {
      const rect = item.getBoundingClientRect();
      return rect.bottom > port.top && rect.top < port.bottom;
    });
    const anchor = visible && {id: visible.dataset.turnId, top: visible.getBoundingClientRect().top};
    page.turns = [...additions, ...page.turns];
    page.before = result.before ?? null;
    page.pinned = false;
    drawTranscript();
    if (anchor) {
      const replacement = [...$('transcript').children].find(item => item.dataset.turnId === anchor.id);
      if (replacement) scroll.scrollTop += replacement.getBoundingClientRect().top - anchor.top;
    }
  } catch (error) {
    if (state.history === page && state.selected?.id === page.scope) status(error.message);
  } finally {
    if (state.history === page) {
      page.loading = false;
      syncHistoryControl();
      if (buttonHadFocus && (document.activeElement === document.body || document.activeElement === $('load-older'))) {
        if (page.before) $('load-older').focus({preventScroll: true});
        else scroll.focus({preventScroll: true});
      }
    }
  }
}
$('load-older').addEventListener('click', loadOlder);

const toolLabels = {pending: 'Queued', running: 'Running', completed: 'Completed', failed: 'Failed'};

function node(tag, className, text = '') {
  const el = document.createElement(tag);
  if (className) el.className = className;
  el.textContent = text;
  return el;
}

function renderReply(host, text, files = false, turnId = '') {
  let count = 0;
  window.OpenCodeMessageRenderer.render(host, text, document, files ? (parent, filename, contents) => {
    if (count >= 4) return false;
    count++;
    const file = new Blob([contents], {type: 'application/octet-stream'});
    const card = node('div', 'generated-file');
    const details = node('div', 'file-details');
    details.append(node('strong', '', filename), node('span', '', `Generated file · ${file.size.toLocaleString()} bytes`));
    const download = node('button', 'secondary', 'Download');
    download.type = 'button';
    download.dataset.downloadIdentity = JSON.stringify([turnId, filename, count]);
    download.setAttribute('aria-label', `Download ${filename}`);
    download.addEventListener('click', () => {
      const url = URL.createObjectURL(file);
      const link = document.createElement('a');
      link.href = url;
      link.download = filename;
      link.click();
      setTimeout(() => URL.revokeObjectURL(url), 30000);
    });
    card.append(details, download);
    parent.append(card);
    return true;
  } : undefined);
}

const teamStates = {
  pending: 'Team status pending', reserved: 'Team reserved', joining: 'Waiting for team result',
  reviewed: 'Reviewer returned',
  partial: 'Incomplete team result', uncertain: 'Team effects uncertain', incomplete: 'Team status incomplete',
  unreported: 'Team status unreported',
};
const teamRoleStates = {
  reserved: 'Reserved', completed: 'Finished', unreported: 'Unreported', failed: 'Failed',
  cancelled: 'Cancelled', timed_out: 'Timed out', limit_exceeded: 'Limit reached',
  uncertain: 'Uncertain', blocked: 'Blocked',
};

function teamStatus(team) {
  if (team.toolStatus === 'unfinished') return 'Unfinished';
  return toolLabels[team.toolStatus] ?? teamStates[team.status] ?? teamStates.incomplete;
}

function teamRows(teams) {
  return teams.map((team, index) => {
    const item = node('li', 'team-activity');
    const heading = node('strong', '', teams.length > 1 ? `Delegated team ${index + 1}` : 'Delegated team');
    const status = node('span', 'team-state', teamStatus(team));
    const roles = node('ul', 'team-roles');
    ['Worker 1', 'Worker 2', 'Reviewer'].forEach((role, slot) => {
      const roleStatus = teamRoleStates[team.roles?.[slot]] ?? teamRoleStates.unreported;
      roles.append(node('li', '', `${role} · ${roleStatus}`));
    });
    item.append(heading, status);
    if (team.toolStatus) item.append(node('p', 'team-state', teamStates.unreported));
    else item.append(roles);
    if (team.status === 'reviewed') {
      item.append(node('p', 'team-state', 'Independent check unreported'));
    }
    return item;
  });
}

function toolRows(view, live, turnId, open = new Set()) {
  const activity = view?.activity ?? [];
  const output = view?.toolOutput ?? [];
  const byId = new Map(output.map(item => [item.id, item]));
  const rows = [...activity, ...output.filter(item => !activity.some(tool => tool.id === item.id))];
  const items = rows.map(tool => {
    const row = node('li', 'tool-row');
    const label = !live && ['running', 'pending'].includes(tool.status) ? 'Unfinished'
      : Object.hasOwn(toolLabels, tool.status) ? toolLabels[tool.status] : '';
    const title = tool.kind === 'execute' ? (tool.label ?? 'Command')
      : tool.skill ? [tool.label ?? tool.title, tool.skill].join(' ') : tool.label ?? tool.title;
    row.append(node('span', 'tool-icon', tool.icon ?? (tool.kind === 'execute' ? '>_' : '◇')),
      node('span', 'tool-title', title));
    if (label) row.append(node('span', 'tool-state', label));
    row.firstElementChild.setAttribute('aria-hidden', 'true');
    if (label) row.dataset.state = label === 'Unfinished' ? 'unfinished' : tool.status;
    const excerpt = byId.get(tool.id);
    const addDetails = (label, text, truncated = false) => {
      const details = node('details', 'tool-details');
      details.dataset.key = JSON.stringify([turnId, tool.id, label]);
      details.open = open.has(details.dataset.key);
      details.append(node('summary', '', `Show ${label}`));
      window.OpenCodeMessageRenderer.appendToolLiteral(details, text, label, document);
      if (truncated) details.append(node('span', 'tool-limit', 'Output truncated.'));
      row.append(details);
    };
    if (tool.commandPreview === 'hidden') {
      row.append(node('span', 'tool-preview-note', 'Command text hidden by host settings (toolMessages.showArguments).'));
    } else {
      if (tool.command && tool.commandDisplay) {
        row.append(node('code', 'tool-command-preview', tool.commandDisplay));
      }
      if (tool.command) addDetails('command', tool.command);
      else if (tool.commandPreview === 'unreported') {
        row.append(node('span', 'tool-preview-note', 'No command text reported by this backend.'));
      }
      if (tool.arguments && !tool.command && !tool.skill) addDetails('arguments', tool.arguments);
    }
    if (excerpt) addDetails('output', excerpt.text, excerpt.truncated);
    return row;
  });
  return {rows, items};
}

function pastActivityRow(conversation, {id: turnId, state: outcome}) {
  const existing = state.pastActivity.get(turnId);
  if (existing) return existing.drawer;
  const drawer = node('details', 'turn-tool-history');
  const body = node('div', 'tool-history-body');
  const record = {drawer, body, read: 0};
  drawer.append(node('summary', '', outcome === 'interrupted' ? 'Review tool activity' : 'Tool activity'), body);
  state.pastActivity.set(turnId, record);
  drawer.addEventListener('toggle', async () => {
    if (state.selected?.id !== conversation || state.pastActivity.get(turnId) !== record) return;
    const read = ++record.read;
    if (!drawer.open) {
      body.replaceChildren();
      return;
    }
    const stillOpen = () => drawer.open && record.read === read
      && state.selected?.id === conversation && state.pastActivity.get(turnId) === record;
    body.replaceChildren(node('p', 'tool-history-status', 'Loading tool activity…'));
    try {
      const view = await api(`${endpoint(conversation)}/turns/${encodeURIComponent(turnId)}/activity`);
      if (!stillOpen()) return;
      const list = node('ul', 'tool-history-items');
      list.append(...teamRows(view.teams ?? []), ...toolRows(view, false, turnId).items);
      const notes = [];
      if (view.completedTools !== null && view.completedTools !== undefined) notes.push(`${view.completedTools} finished`);
      if (view.activityIncomplete) notes.push('Some activity could not be shown.');
      body.replaceChildren(list);
      if (notes.length) body.append(node('p', 'tool-history-status', notes.join(' · ')));
    } catch (error) {
      if (!stillOpen()) return;
      body.replaceChildren(node('p', 'tool-history-status', error.httpStatus === 404
        ? 'This tool activity is no longer available.'
        : 'Could not load tool activity. Close and reopen to retry.'));
    }
  });
  return drawer;
}

function drawActivity(view, live, turnId, unavailable) {
  const activity = view?.activity ?? [];
  const output = view?.toolOutput ?? [];
  const completed = view?.completedTools;
  const teams = view?.teams ?? [];
  const turnKey = JSON.stringify([state.selected?.agent, turnId]);
  const key = JSON.stringify([turnKey, live, activity, output, completed, teams, unavailable, view?.activityIncomplete]);
  if (key === state.activityKey) return;
  state.activityKey = key;
  const section = $('activity');
  const drawer = $('activity-drawer');
  const list = $('activity-items');
  const focusedControl = list.contains(document.activeElement) ? document.activeElement : null;
  const focusKey = focusedControl?.closest('details')?.dataset.key;
  const copyFocused = focusedControl?.matches('button.tool-copy');
  const sameTurn = state.activityTurn === turnKey;
  state.activityTurn = turnKey;
  if (!sameTurn) {
    if (drawer.open && focusedControl) drawer.querySelector('summary').focus({preventScroll: true});
    drawer.open = false;
  }
  const open = sameTurn
    ? new Set([...list.querySelectorAll('details[open]')].map(el => el.dataset.key))
    : new Set();
  const {rows, items} = toolRows(view, live, turnId, open);
  list.replaceChildren(...teamRows(teams), ...items);
  const notes = [];
  if (completed !== null && completed !== undefined) notes.push(`${completed} finished`);
  if (view?.activityIncomplete) notes.push('Some activity could not be shown.');
  if (unavailable) notes.push('No recent tool activity is available.');
  const failed = rows.filter(tool => tool.status === 'failed').length
    + teams.filter(team => team.toolStatus === 'failed').length;
  const teamWarning = teams.some(team => ['partial', 'uncertain', 'incomplete'].includes(team.status));
  const count = rows.length + teams.length;
  const activityCount = count ? `${count} ${count === 1 ? 'action' : 'actions'}` : '';
  const teamSummary = unavailable ? 'Unavailable' : teams.length === 1 ? teamStatus(teams[0]) : '';
  $('activity-count').textContent = [activityCount, teamSummary].filter(Boolean).join(' · ');
  $('activity-warning').textContent = failed ? `${failed} failed` : teamWarning || view?.activityIncomplete ? 'Incomplete' : '';
  $('activity-warning').hidden = !failed && !teamWarning && !view?.activityIncomplete;
  $('activity-summary').textContent = notes.join(' · ');
  $('activity-summary').hidden = !notes.length;
  const hidden = !count && !notes.length;
  if (hidden && section.contains(document.activeElement)) $('detail-heading').focus({preventScroll: true});
  section.hidden = hidden;
  if (!hidden && sameTurn && focusKey && drawer.open) {
    const replacement = [...list.querySelectorAll('details')].find(el => el.dataset.key === focusKey);
    const target = copyFocused && replacement?.open
      ? replacement.querySelector('button.tool-copy') : (replacement ?? drawer).querySelector('summary');
    target?.focus({preventScroll: true});
  }
}

// Opening the disclosure is a user action. Polling updates its contents but
// must not move the scroll position of someone reading the conversation.
const activityDrawer = $('activity-drawer');
$('review-turn-activity').addEventListener('click', () => {
  if ($('activity').hidden) return;
  activityDrawer.open = true;
  activityDrawer.querySelector('summary').focus();
});
activityDrawer.addEventListener('toggle', () => {
  if (!activityDrawer.open || $('activity').hidden) return;
  const first = $('activity-items').firstElementChild;
  if (!first) return;
  const transcript = activityDrawer.closest('.transcript-scroll');
  const port = transcript.getBoundingClientRect();
  const viewport = window.visualViewport;
  const viewTop = viewport?.offsetTop ?? 0;
  const top = Math.max(port.top + transcript.clientTop, viewTop);
  const bottom = Math.min(port.top + transcript.clientTop + transcript.clientHeight,
    viewTop + (viewport?.height ?? window.innerHeight));
  if (bottom <= top) return;
  const row = first.getBoundingClientRect();
  // Reveal the leading part of very tall rows, rather than scrolling past
  // their heading to show the rest of a command or output excerpt.
  const end = Math.min(row.bottom, row.top + (bottom - top) / 2);
  if (row.top < top) transcript.scrollTop += row.top - top;
  else if (end > bottom) transcript.scrollTop += end - bottom + 4;
});

function drawApprovals(turn, approvals) {
  const key = JSON.stringify([turn?.id, approvals]);
  if (key === state.approvalKey) return;
  state.approvalKey = key;
  const panel = $('approval-panel');
  const focusedApproval = panel.contains(document.activeElement)
    ? {id: document.activeElement.dataset.approval,
       label: document.activeElement.getAttribute('aria-label')}
    : null;
  $('approval-items').replaceChildren(...approvals.map(request => {
    const card = node('article', 'approval-card');
    const title = node('h4', '', request.title);
    const actions = node('div', 'actions');
    for (const [decision, label] of [['deny', 'Deny'], ['approve', 'Approve once']]) {
      if (decision === 'approve' && !request.canApprove) continue;
      const action = node('button', decision === 'approve' ? 'primary' : '', label);
      action.type = 'button';
      action.dataset.approval = request.id;
      action.setAttribute('aria-label', `${label}: ${request.title}`);
      action.addEventListener('click', () => decide(turn.id, request.id, decision));
      actions.append(action);
    }
    card.append(title);
    if (request.preview) card.append(node('pre', 'approval-preview', request.preview));
    card.append(actions);
    return card;
  }));
  panel.hidden = !approvals.length;
  if (focusedApproval) {
    const buttons = [...$('approval-items').querySelectorAll('button:not(:disabled)')];
    const replacement = buttons.find(button => button.dataset.approval === focusedApproval.id
      && button.getAttribute('aria-label') === focusedApproval.label) ?? buttons[0];
    (replacement ?? $('detail-heading')).focus({preventScroll: true});
  }
}

const goalActions = {
  work: 'Continue working',
  review_submission: 'Review the exact submission in Workboard',
  close_issue: 'Close the issue in Workboard',
  correct_submission: 'Revise the work and send a new submission',
  inspect_permissions: 'Check the Harness tool grants and Workboard permissions',
  review_changed_artifact: 'Compare the current files with the approved submission',
  reconcile_effects: 'Check Workboard and Harness records before retrying',
  inspect_workboard: 'Check the issue and its latest review in Workboard',
  inspect_verifier: 'Check the Harness verifier before continuing',
};
const goalReasons = {
  goal_awaiting_review: 'Harness reported waiting for a Workboard decision.',
  goal_permission_required: 'A required permission was denied.',
  goal_review_authority_lost: 'Harness could not establish independent review authority.',
  goal_writer_catalog_unavailable: 'The configured Workboard tool was unavailable.',
  goal_evidence_stale: 'Harness could not admit the latest Workboard observation.',
  goal_evidence_unavailable: 'Harness could not observe the configured Workboard issue.',
  goal_wrong_identity: 'The Workboard issue did not match the configured goal.',
  goal_canceled: 'The Workboard issue was cancelled.',
  goal_cancelled: 'The Harness run was cancelled.',
  goal_unknown_effect: 'The effect of the last action is uncertain.',
  goal_initial_dispatch_unconfirmed: 'The first work dispatch could not be confirmed.',
  goal_correction_dispatch_unconfirmed: 'The correction dispatch could not be confirmed.',
  goal_correction_proposal_unexecuted: 'The proposed correction was not executed.',
  goal_correction_reopen_confirmed: 'Workboard confirmed that the issue reopened.',
  goal_artifact_changed: 'The current files differ from the approved artifact.',
  goal_artifact_evidence_unavailable: 'Harness could not read the required artifact evidence.',
  goal_terminal_evidence_changed: 'The Workboard evidence changed after the goal stopped.',
  goal_verified: 'Harness verified the goal outcome.',
  goal_inconclusive_reply: 'The Harness run returned an inconclusive reply.',
  goal_blocked: 'The goal is blocked.',
  goal_no_actionable_work: 'Harness found no available action for this goal.',
  goal_no_progress: 'The run stopped without advancing the goal.',
  goal_limits: 'The run reached a time, request or tool limit.',
  goal_uncertain: 'Harness could not confirm the run outcome.',
  goal_run_failed: 'The Harness run failed.',
};
const goalClock = new Intl.DateTimeFormat(undefined, {
  year: 'numeric', month: 'short', day: 'numeric', hour: 'numeric', minute: '2-digit',
  second: '2-digit', timeZoneName: 'short',
});
function goalTime(ms) {
  const date = new Date(ms);
  return Number.isNaN(date.getTime()) ? 'Unavailable' : goalClock.format(date);
}

let drawnGoal = '';
let recoveryCheck = null;
const recoveryLabels = {
  recorded_verification: 'Harness recorded verification',
  blocked: 'Harness recorded a blocked goal',
  needs_reconciliation: 'Harness evidence needs reconciliation. Check Workboard and the original Harness session.',
  historical: 'Harness has only historical progress for this turn',
  cancelled: 'Harness recorded cancellation',
};

function drawRecovery(row, last) {
  const allowed = !state.locked && row?.id && row.goalRecoveryEnabled
    && !row.goalStatusAbsent && !row.readOnly && last?.state === 'interrupted';
  $('goal-recovery').hidden = !allowed;
  if (recoveryCheck && (!allowed || recoveryCheck.conversation !== row.id || recoveryCheck.turn !== last.id)) {
    recoveryCheck.controller.abort();
    recoveryCheck = null;
  }
  const button = $('check-goal-recovery');
  const pending = Boolean(recoveryCheck?.pending);
  button.setAttribute('aria-disabled', String(pending));
  const outcome = recoveryCheck?.outcome;
  const label = outcome && recoveryLabels[outcome.state];
  $('goal-recovery-result').textContent = pending ? 'Checking the recorded Harness outcome…'
    : label ?? recoveryCheck?.message ?? '';
  const recordTime = outcome?.lastEvidenceRecordAtMs;
  $('goal-recovery-evidence').textContent = label
    ? `Goal revision ${outcome.goalRevision} · Last Harness evidence record ${recordTime ? goalTime(recordTime) : 'unavailable'}. The record can preserve an earlier observation when Workboard contact fails. Files and Workboard authority were not rechecked.`
    : '';
}

$('check-goal-recovery').addEventListener('click', async () => {
  const row = state.selected;
  const turn = row?.turns?.at(-1);
  if ($('goal-recovery').hidden || recoveryCheck?.pending) return;
  const request = {
    conversation: row.id, turn: turn.id, controller: new AbortController(), pending: true,
  };
  recoveryCheck = request;
  drawRecovery(row, turn);
  try {
    request.outcome = await api(`/api/conversations/${row.id}/turns/${turn.id}/recovery`,
      'GET', undefined, undefined, AbortSignal.any([request.controller.signal, AbortSignal.timeout(8000)]));
    request.message = 'Recovery evidence is unavailable for this turn. Inspect the original Harness session or Workboard.';
  } catch (error) {
    request.message = error.httpStatus === 429 ? 'Another recovery status check is running. Check again shortly.'
      : 'Recovery evidence could not be read. Reload this chat and check again.';
  } finally {
    request.pending = false;
    if (recoveryCheck === request) drawRecovery(state.selected, state.selected?.turns?.at(-1));
  }
});

const goalDetails = $('goal-details');
const goalSummary = goalDetails.querySelector('summary');
const goalFactsPopup = $('goal-facts-popup');
const goalFactsPanel = $('goal-facts-panel');
const goalClose = $('goal-close-details');
function positionGoalDetails() {
  if (!goalDetails.open) return;
  const card = $('goal-status').getBoundingClientRect();
  const promptTop = $('prompt').getBoundingClientRect().top;
  const viewport = window.visualViewport;
  const viewportHeight = viewport?.height ?? innerHeight;
  const viewportTop = viewport?.offsetTop ?? 0;
  const viewportLeft = viewport?.offsetLeft ?? 0;
  const top = viewportTop + 8;
  const bottom = Math.min(viewportTop + viewportHeight, promptTop || innerHeight) - 8;
  const left = viewportLeft + 8;
  const right = viewportLeft + (viewport?.width ?? innerWidth) - 8;
  const below = Math.max(top, card.bottom + 6);
  const above = Math.min(bottom, card.top - 6);
  const roomBelow = bottom - below;
  const roomAbove = above - top;
  const useViewport = Math.max(roomBelow, roomAbove) < 112;
  const placeAbove = !useViewport && roomBelow < 176 && roomAbove > roomBelow;
  const panelLeft = Math.max(left, card.left);
  const panelRight = Math.min(right, card.right);
  const height = useViewport ? bottom - top : placeAbove ? roomAbove : roomBelow;
  Object.assign(goalFactsPopup.style, {
    top: placeAbove ? 'auto' : `${useViewport ? top : below}px`,
    bottom: placeAbove ? `${innerHeight - above}px` : 'auto',
    left: `${panelRight - panelLeft >= 100 ? panelLeft : left}px`,
    width: `${panelRight - panelLeft >= 100 ? panelRight - panelLeft : right - left}px`,
    maxHeight: `min(23rem, ${Math.max(0, height)}px)`,
  });
  $('goal-dismiss').hidden = !useViewport && !placeAbove && height >= 300 && viewportHeight >= 600;
}
goalDetails.addEventListener('toggle', () => {
  goalSummary.textContent = goalDetails.open ? 'Hide goal details' : 'Goal details';
  if (goalDetails.open) positionGoalDetails();
});
function closeGoalDetails() {
  goalDetails.open = false;
  goalSummary.focus({preventScroll:true});
  const box = goalSummary.getBoundingClientRect();
  const viewport = window.visualViewport;
  const top = viewport?.offsetTop ?? 0;
  if (box.top < top || box.bottom > top + (viewport?.height ?? innerHeight)) {
    goalSummary.scrollIntoView({block:'nearest', inline:'nearest'});
  }
}
goalClose.addEventListener('click', closeGoalDetails);
goalDetails.addEventListener('keydown', event => {
  if (event.key !== 'Escape' || !goalDetails.open) return;
  event.preventDefault();
  closeGoalDetails();
});
goalFactsPanel.addEventListener('keydown', event => {
  if (!['Home', 'End'].includes(event.key)) return;
  event.preventDefault();
  goalFactsPanel.scrollTop = event.key === 'Home' ? 0 : goalFactsPanel.scrollHeight;
});
goalDetails.addEventListener('focusout', event => {
  if (event.relatedTarget && !goalDetails.contains(event.relatedTarget)) goalDetails.open = false;
});
document.addEventListener('pointerdown', event => {
  if (goalDetails.open && !goalDetails.contains(event.target)) goalDetails.open = false;
});
window.addEventListener('resize', positionGoalDetails);
window.addEventListener('scroll', positionGoalDetails, {passive: true});
window.visualViewport?.addEventListener('resize', positionGoalDetails);
window.visualViewport?.addEventListener('scroll', positionGoalDetails, {passive: true});

function drawGoal(row, last, live) {
  const card = $('goal-status');
  const link = $('goal-workboard');
  const enabled = Boolean(row?.goalStatusEnabled && last && !row.goalStatusAbsent && !row.readOnly);
  const goal = enabled ? row.goalStatus : null;
  const rootLink = enabled && !live && !goal ? row.goalWorkboardOrigin : null;
  const key = JSON.stringify([enabled, last?.id, Boolean(live), goal, rootLink]);
  if (drawnGoal === key) return;
  drawnGoal = key;
  if (card.dataset.turn !== last?.id || !goal) goalDetails.open = false;
  card.dataset.turn = last?.id ?? '';
  card.hidden = !enabled;
  goalDetails.hidden = !goal;
  link.hidden = !goal?.workboardUrl && !rootLink;
  if (goal?.workboardUrl) {
    link.href = goal.workboardUrl;
    const target = goal.submissionId ? 'submission' : 'issue';
    $('goal-link-label').textContent = `Open ${target}`;
    link.setAttribute('aria-label', `Open ${target} for ${goal.issueKey} in Workboard (new tab)`);
  } else if (rootLink) {
    link.href = rootLink;
    $('goal-link-label').textContent = 'Open Workboard';
    link.setAttribute('aria-label', 'Open Workboard (new tab)');
  } else {
    link.removeAttribute('href');
    link.removeAttribute('aria-label');
  }
  const words = (id, text) => {
    const el = $(id);
    if (el.textContent !== text) el.textContent = text;
  };
  $('goal-issue-key').hidden = !goal;
  words('goal-issue-key', goal ? `· ${goal.issueKey}` : '');
  $('goal-facts').replaceChildren();
  if (!goal) {
    card.dataset.tone = '';
    words('goal-disposition', live ? 'Waiting for Harness' : 'No current status');
    words('goal-next', live
      ? 'Harness will report status when it can identify this goal.'
      : 'Check the existing job in Workboard before sending again.');
    words('goal-evidence', '');
    return;
  }
  const correction = goal.nextAction === 'correct_submission' && goal.disposition !== 'blocked';
  const idle = goal.reason === 'goal_no_actionable_work';
  const workboardComplete = goal.disposition === 'verified' && goal.artifact === 'not_configured';
  const disposition = {
    runnable: 'Work in progress', waiting: 'Goal waiting',
    blocked: 'Goal blocked', cancelled: 'Goal cancelled',
    verified: workboardComplete ? 'Workboard goal complete' : 'Goal verified',
  }[goal.disposition];
  const label = goal.reason === 'goal_permission_required' ? 'Goal blocked · Permission denied'
    : correction ? 'Changes requested'
    : goal.nextAction === 'close_issue' && goal.disposition === 'waiting' ? 'Waiting for issue closure'
    : goal.nextAction === 'review_submission' && goal.disposition === 'waiting' ? 'Waiting for independent review'
    : idle && goal.disposition === 'waiting' ? 'Waiting for actionable work'
    : disposition;
  const interrupted = !live && !goal.terminal;
  const historical = goal.observation === 'historical' || interrupted;
  card.dataset.tone = historical || correction || goal.disposition === 'blocked' || goal.artifact === 'changed' ? 'attention'
    : goal.disposition === 'verified' ? 'verified' : '';
  const actor = {
    worker: goal.worker, independent_reviewer: 'Independent reviewer', operator: 'Operator',
  }[goal.nextActor];
  words('goal-disposition', interrupted ? 'Goal status interrupted' : historical ? 'Last known goal status' : label);
  const action = goal.artifact === 'changed'
    ? 'The earlier approval applies to the previous files. Submit the changed files and request fresh independent review.'
    : idle ? 'Check Workboard for available work' : goalActions[goal.nextAction];
  const next = actor && action ? `${actor} · ${action}` : '';
  words('goal-next', historical ? 'Check Workboard before acting on this update.'
    : goal.nextAction === 'review_submission' ? '' : next);
  const review = {
    approved: 'Workboard approved',
  }[goal.review];
  const artifacts = {
    not_configured: 'No artifact configured', pending: goal.terminal ? 'Files unverified' : 'File verification pending',
    verified: 'Files verified by Harness', changed: 'Artifact changed', unavailable: 'Artifact evidence unavailable',
  };
  words('goal-evidence', [
    historical && 'Historical evidence',
    goal.submissionRevision && `Submission rev. ${goal.submissionRevision}`,
    review,
    artifacts[goal.artifact],
  ].filter(Boolean).join(' · '));
  const seen = goal.observedAtMs
    ? `${goalTime(goal.observedAtMs)}${goal.observation === 'historical' ? ' · Historical evidence' : ''}`
    : 'Unavailable';
  const facts = [
    ['Goal ID', goal.goalId],
    ['Goal revision', goal.goalRevision],
    ['Worker', goal.worker],
    ['Last Workboard observation', seen],
    ['Issue revision', goal.issueRevision],
    ['Submission ID', goal.submissionId],
    ['Submission revision', goal.submissionRevision],
    ['Review actor', goal.reviewer ?? (goal.review && 'Independent reviewer')],
    ['Verified files', goal.verifiedFileCount],
    ['Run', goal.terminal ? 'Ended' : live ? 'Active' : 'Ended before a terminal status arrived'],
    ['Last known status', historical ? label : undefined],
    [historical ? 'Last reported action' : 'Next action', next || undefined],
    [historical ? 'Decision at last update' : 'Decision',
      workboardComplete ? 'Harness confirmed Workboard completion.' : goalReasons[goal.reason]],
    ['Deadline', goalTime(goal.budget.deadlineMs)],
    ['Requests reserved', `${goal.budget.requestsReserved} of ${goal.budget.maxRequests}`],
    ['Tools reserved', `${goal.budget.toolsReserved} of ${goal.budget.maxTools}`],
  ];
  for (const [label, value] of facts) {
    if (value == null) continue;
    $('goal-facts').append(node('dt', '', label), node('dd', '', value));
  }
  positionGoalDetails();
}

function drawProgress() {
  const live = activeTurn();
  const progress = state.selected?.progress;
  const cancellation = progress?.cancellation;
  const activity = live && state.settings?.showLiveProgress ? progress?.activity ?? [] : [];
  const approvals = live && !cancellation && !state.liveUnavailable ? progress?.approvals ?? [] : [];
  const text = live && state.settings?.showLiveProgress ? progress?.text ?? '' : '';
  const last = state.selected?.turns?.at(-1);
  drawGoal(state.selected, last, live);
  drawRecovery(state.selected, last);
  const goal = state.selected?.goalStatus;
  const waitingForReview = live && goal?.disposition === 'waiting'
    && ['review_submission', 'close_issue'].includes(goal.nextAction);
  const activityView = state.settings?.showLiveProgress ? (live ? progress : state.selected?.recentActivity) : null;
  const activeTeam = live && activityView?.teams?.find(team => ['pending', 'reserved', 'joining'].includes(team.status));
  let label = turnStatus(last);
  if (live && cancellation === 'unconfirmed') label = 'Cancellation could not be confirmed. Waiting for the agent.';
  else if (live && cancellation) label = 'Cancellation requested. Waiting for the agent.';
  else if (approvals.length) label = 'Waiting for your decision.';
  else if (activity.some(tool => tool.status === 'running' && tool.kind === 'execute')) label = 'Agent is running a command…';
  else if (activeTeam) label = teamStates[activeTeam.status];
  else if (activity.some(tool => tool.status === 'running')) label = 'Agent is using tools…';
  else if (waitingForReview) label = '';
  else if (live && state.settings?.showLiveProgress && progress?.status === 'typing') label = 'Agent is typing…';
  $('turn-state').classList.toggle('sr-only', !label || (!live && last?.state === 'completed' && hasReply(last)));
  if ($('turn-state').textContent !== label) $('turn-state').textContent = label;
  $('turn-activity').hidden = !live || Boolean(cancellation || approvals.length || waitingForReview);
  const scroller = $('transcript').parentElement;
  const atBottom = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 24;
  if (text !== state.streamText) {
    state.streamText = text;
    renderReply($('progress'), text);
  }
  $('streaming-reply').hidden = !text;
  const activityUnavailable = Boolean(last && !live && state.settings?.showLiveProgress
    && state.selected?.executionContext?.teamActivityEnabled && !activityView);
  drawActivity(activityView, Boolean(live), last?.id, activityUnavailable);
  const review = $('review-turn-activity');
  const hideReview = live || last?.state !== 'interrupted' || $('activity').hidden;
  if (hideReview && document.activeElement === review) $('detail-heading').focus({preventScroll: true});
  review.hidden = hideReview;
  drawApprovals(live, approvals);
  if (atBottom) scroller.scrollTop = scroller.scrollHeight;
  if (!live) state.submittedApprovals.clear();
  syncControls();
}

function drawExecutionDetails(reset = false) {
  const details = $('execution-details');
  const row = state.selected;
  const context = row?.executionContext;
  $('new-backend-chat').hidden = !row || Boolean(row.readOnly) || !row.backendChoices?.length;
  const unavailable = $('backend-choice-notice');
  const modelInterrupted=Boolean(row?.generatedModelProfile && row.turns?.at(-1)?.state==='interrupted');
  unavailable.hidden = !row || Boolean(row.readOnly) || (!context?.backendChoiceUnavailable&&!modelInterrupted);
  unavailable.textContent = context?.modelProfilePending
    ? 'Model profile saved. Restart Messaging or cancel the replacement from Configuration before sending.'
    : context?.modelProfileRequiresNewChat
    ? 'This chat belongs to an earlier model profile. Start a new approved chat; its existing history is retained.'
    : context?.backendChoiceUnavailable
    ? "This chat's backend is unavailable. Restore the approved configuration or start a new approved chat; history is retained."
    : 'Model reply interrupted. Open Configuration → Model and endpoint → Correct model or API key to review your saved settings.';
  const reviewModel=$('review-model-failure'), startModel=$('start-corrected-model-chat');
  reviewModel.hidden=!row||Boolean(row.readOnly)||!modelInterrupted||Boolean(context?.backendChoiceUnavailable);
  startModel.hidden=!row||Boolean(row.readOnly)||!context?.modelProfileRequiresNewChat||Boolean(context?.modelProfilePending)||!row.backendChoices?.some(choice=>choice.id==='soulsteads'&&choice.available);
  $('model-recovery-actions').hidden=reviewModel.hidden&&startModel.hidden;
  $('launch-choices').hidden = !row || Boolean(row.readOnly);
  if ($('launch-preview').open) drawLaunchChoice();
  const binding = {
    none: 'No saved session',
    saved: 'Saved session matches this workspace',
    unverified: 'Saved session could not be confirmed',
  };
  details.hidden = !row || Boolean(row.readOnly);
  if (reset || details.hidden) details.open = false;
  const fields = {
    backend: context?.backend,
    transport: context?.transport,
    binding: context?.modelProfilePending ? 'Model profile saved; restart or cancel' : context?.modelProfileRequiresNewChat ? 'Previous model profile; start a new chat' : context?.backendChoiceUnavailable ? 'Selected backend unavailable; restore configuration or start a new approved chat' : context?.nativeHistoryUnavailable ? 'Saved Codex thread could not be reopened' : binding[context?.binding],
    workspace: context?.workspaceKind === 'conversation' ? 'Conversation workspace' : context?.workspace,
    repository: context?.repository,
    branch: context?.detached ? 'Unavailable (detached HEAD)' : context?.branch,
  };
  for (const [name, value] of Object.entries(fields)) {
    const field = $(`execution-${name}`);
    const text = value ?? 'Unavailable';
    if (field.textContent !== text) field.textContent = text;
  }
  const home = context?.homeLink;
  const hint = row
    ? row.readOnly ? `${row.agent}${row.selectedBackend ? ` · ${row.selectedBackend}` : ''} · Read-only history` : home ? 'Home profile chat' : row.selectedBackend ? `Direct chat · ${row.selectedBackend}` : 'Direct chat'
    : state.agents.length ? 'Choose an agent to start.'
    : state.setupOnly ? 'Continue setup to choose your first backend.'
    : 'No agents are available yet. Ask the host operator to enroll an agent, then reload this page.';
  if ($('detail-hint').textContent !== hint) $('detail-hint').textContent = hint;
  $('execution-native-label').hidden = $('execution-native').hidden = !context?.nativeExecution;
  $('execution-model-label').hidden = $('execution-model').hidden = !context?.reviewedNativeModel;
  for (const [id, value] of [['execution-native', context?.nativeExecution], ['execution-model', context?.reviewedNativeModel]]) {
    const field = $(id);
    if (field.textContent !== (value ?? '')) field.textContent = value ?? '';
  }
  const pending = state.homePending.get(row?.agent);
  $('home-link').hidden = !home || Boolean(row?.readOnly);
  $('home-unlink').hidden = Boolean(pending) || context?.homeLinkActive !== true;
  $('home-review').hidden = Boolean(pending) || home === 'unavailable';
  $('home-refresh').hidden = !pending;
  const help = $('home-history-help');
  help.hidden = Boolean(pending) || !(context?.nativeHistoryUnavailable || home === 'unavailable');
  if (!help.hidden) {
    const recoverThread = context?.nativeHistoryUnavailable === true;
    help.href = recoverThread ? '/help#recover-home-thread' : '/help#link-home-profile';
    const label = recoverThread ? 'Recover saved thread (opens in a new tab)' : 'Linked profile setup (opens in a new tab)';
    if (help.textContent !== label) help.textContent = label;
  }
  const status = {
    unlinked: 'Review the approved Home profile to start or reconnect.',
    linked: linkedHomeStatus(row, context),
    'review-needed': 'The saved link needs attention. Review the profile for recovery options.',
    'reconnect-required': 'Review and reconnect this upgraded Home link before sending.',
    unavailable: 'The Home selection is unavailable. Restore its local configuration, then refresh this chat.',
  }[home] ?? '';
  const message = pending ? homeChangeMessage(pending) : status;
  if ($('home-state').textContent !== message) $('home-state').textContent = message;
}

const nativeLaunchCommands = {
  pi: ['pi', 'soulsteads run-native pi'],
  opencode: ['opencode', 'soulsteads run-native opencode'],
  codex: ['codex', 'soulsteads run-native codex'],
};

function drawLaunchChoice() {
  const mode = $('launch-mode').value;
  for (const choice of ['direct', 'native', 'home']) {
    $(`launch-${choice}`).hidden = mode !== choice;
  }
  const row = state.selected;
  const context = row?.executionContext;
  const home = context?.homeLink;
  const direct = Boolean(context && !home && !row?.readOnly);
  const reviewedHome = home && home !== 'unavailable' && !state.homePending.has(row?.agent);
  $('launch-direct-use').hidden = !direct;
  $('launch-direct-agent').hidden = !home;
  $('launch-direct-session').textContent = direct ? {
    none: 'Your first message starts this direct chat’s backend session.',
    saved: 'Your next message uses this direct chat’s saved backend session.',
    unverified: 'The saved backend session could not be confirmed. Refresh the chat to check its binding before sending.',
  }[context.binding] ?? 'Session status unavailable.' : home
    ? 'This agent is configured for Home. Choose a separate direct agent from the Agents list.'
    : 'The configured backend could not be confirmed. Refresh the chat and check its execution details.';
  $('launch-direct-facts').replaceChildren(...(direct ? [
    ['Backend', context.backend], ['Transport', context.transport],
    ['Workspace', context.workspaceKind === 'conversation' ? 'Conversation workspace' : context.workspace],
    ['Account and model', 'Managed by this backend. Workspace does not verify its account or model before sending.'],
  ].flatMap(([label, value]) => [node('dt', '', label), node('dd', '', value ?? 'Unavailable')]) : []));
  const [client, homeCommand] = nativeLaunchCommands[$('launch-native-client').value];
  $('launch-native-command').textContent = client;
  $('launch-native-home-command').textContent = homeCommand;
  $('launch-home-review').hidden = !reviewedHome;
  $('launch-home-help').hidden = Boolean(reviewedHome);
  $('launch-home-session').textContent = reviewedHome
    ? 'Review the approved profile, workspace, account and permissions. The review shows whether a new Codex thread or an exact reconnect is available.'
    : 'An authorized Home profile is needed for a managed chat on this agent. The setup guide explains how to review a profile and keep its history separate.';
}

$('launch-choices').addEventListener('click', () => {
  if (!draftAgent() || state.busy || state.locked || navigation.returning) return;
  const preview = $('launch-preview');
  if ($('home-preview').open || preview.open) return;
  $('launch-mode').value = state.selected.executionContext?.homeLink ? 'home' : 'direct';
  const backend = state.selected.executionContext?.backend;
  $('launch-native-client').value = Object.hasOwn(nativeLaunchCommands, backend) ? backend : 'pi';
  drawLaunchChoice();
  $('launch-choices').focus({preventScroll: true});
  preview.showModal();
});
$('launch-mode').addEventListener('change', drawLaunchChoice);
$('launch-native-client').addEventListener('change', drawLaunchChoice);
$('launch-close').addEventListener('click', () => $('launch-preview').close());
$('launch-direct-use').addEventListener('click', () => {
  const context = state.selected?.executionContext;
  if (state.busy || state.locked || !context || context.homeLink || context.binding === 'unverified') return;
  $('launch-preview').close();
  $('message').focus();
});
$('launch-direct-agent').addEventListener('click', () => {
  $('launch-preview').close();
  focusChatSearch();
});
$('launch-home-review').addEventListener('click', () => {
  const review = $('home-review');
  if (review.hidden || review.disabled) return;
  $('launch-preview').close();
  review.click();
});

function linkedHomeStatus(row, context) {
  const last = row?.turns?.at(-1);
  if (last?.state === 'interrupted') {
    if (row.homeLinkGuidance) return row.homeLinkGuidance;
    const first = row.turns.length === 1 && !row.before ? 'First turn interrupted.' : 'Turn interrupted.';
    return context?.binding === 'saved'
      ? `${first} Check the transcript before sending a new message. Workspace will try the saved Codex thread.`
      : `${first} Workspace has no saved Codex thread. Check the transcript before sending a new message.`;
  }
  return context?.binding === 'saved'
    ? 'Home profile linked. Workspace will use this chat’s saved Codex thread.'
    : 'Home profile linked. Send a message to start its Codex thread.';
}

function homeReady() {
  const mode = state.selected?.executionContext?.homeLink;
  return !state.selected?.executionContext?.backendChoiceUnavailable
    && !state.homePending.has(draftAgent()) && (!mode || mode === 'linked');
}

function homeFindings(preview, workspace) {
  const mcpBlocked = preview.blockers.some(finding => finding.label === 'MCP tools');
  const rows = [
    ['Profile', preview.label], ['Selection revision', preview.sourceRevision],
    ['Workspace', workspace ?? 'Unavailable'],
    ['Model', preview.model], ['Codex account', preview.accountLabel],
    ['Workspace access', preview.workspaceAccess === 'write' ? 'Read and write' : 'Read only'],
    ['MCP tools', mcpBlocked ? 'Blocked' : preview.mcp ? 'Explicitly approved' : 'Not enabled in this preview'],
    ['Curated memory', preview.memory ? 'Selected' : 'Not selected'],
  ];
  const settings = [
    ['Permission policy', `${preview.restriction} · ${preview.policy}`],
    ['Additional write directory', preview.additionalWriteRoot ? 'Approved' : 'None'],
    ['Read denials', `${preview.readDenials} protected paths`],
    ['Shell network', 'Disabled'], ['Tool escalation', 'Disabled'],
    ['Profile instructions', preview.instructions.length ? `Selected for launch · ${preview.instructions.join(', ')}` : 'None'],
    ['Project instructions', preview.projectInstructions ? 'Discovered by Codex at run time' : 'None'],
    ['Skills', [`${preview.skillCount} native`, ...preview.skills].join(' · ')],
  ];
  for (const [id, fields] of [['home-findings', rows], ['home-settings-findings', settings]]) {
    $(id).replaceChildren(...fields.flatMap(([label, value]) => [node('dt', '', label), node('dd', '', value)]));
  }
  $('home-settings').hidden = false;
  $('home-blockers').replaceChildren(...preview.blockers.map(finding => {
    const row = node('li');
    row.append(node('strong', '', finding.label), node('div', '', finding.remedy));
    return row;
  }));
  $('home-blockers').hidden = !preview.blockers.length;
}

function showHomeHelp(recoverThread = false) {
  const help = $('home-setup-help');
  help.href = recoverThread ? '/help#recover-home-thread' : '/help#link-home-profile';
  help.textContent = recoverThread
    ? 'Recover saved thread (opens in a new tab)'
    : 'Linked profile setup and recovery (opens in a new tab)';
  help.hidden = false;
}

function homeChangeMessage(change) {
  return change.acknowledged
    ? 'Link change saved. Refresh this chat to check its latest state before continuing.'
    : 'Link change could not be confirmed. Refresh this chat to check before continuing.';
}

function showUnconfirmedHomeChange(change) {
  state.homePending.set(change.agent, change);
  state.homePreview = null;
  $('home-attach').hidden = true;
  $('home-preview-refresh').hidden = false;
  const message = homeChangeMessage(change);
  $('home-preview-status').textContent = message;
  status('');
  drawExecutionDetails();
  return $('home-preview').open ? $('home-preview-refresh') : $('home-refresh');
}

async function readHomeChange(change, refresh = false, current = () => !state.locked) {
  let row;
  try {
    row = await api(chatEndpoint(change.agent));
  } catch (error) {
    if (!current()) return;
    return showUnconfirmedHomeChange(change);
  }
  // A newer urgent request owns the current chat; keep the pending link
  // receipt for an explicit subsequent refresh instead of applying this read.
  if (!current()) return;
  if (!sameDirectChat(state.selected, row)) return;
  const sameChat = change.id === null ? Boolean(row.id) : row.id === change.id;
  const observed = sameChat && (change.acknowledged || row.revision === change.revision + 1)
    && row.executionContext?.homeLinkActive === change.link;
  if (!observed && !refresh && !change.acknowledged) return showUnconfirmedHomeChange(change);
  state.homePending.delete(change.agent);
  closeHomePreview();
  show(row, {preservePrompt: true});
  if (!navigation.pending) storeRoute(row);
  status(observed ? (change.link ? 'Home profile linked.' : 'Home profile unlinked. The saved conversation is available if you reconnect.')
    : change.acknowledged ? 'Link change saved. The chat has since changed. Check the current link before continuing.'
    : 'Chat refreshed. The earlier link change could not be confirmed. Check the saved link before making another change.');
  return $('home-review').hidden ? $('detail-heading') : $('home-review');
}

function changeHome(approval) {
  if (activeTurn() || state.writeUnconfirmed || state.homePending.has(draftAgent())) return;
  let focus;
  void perform(async current => {
    const {agent, id, revision, token} = approval ?? {...state.selected, token: null};
    const change = {agent, id, revision, link: Boolean(token), acknowledged: false};
    try {
      await api(homeEndpoint(agent), 'PUT', {conversation: id, revision, token});
      change.acknowledged = true;
    } catch (error) {
      if (state.locked) throw error;
      if (error.httpStatus && error.httpStatus < 500) {
        state.homePreview = null;
        $('home-attach').hidden = true;
        if (!$('home-preview').open) throw error;
        $('home-preview-status').textContent = `${error.message} Close the review and refresh the chat before reviewing again.`;
        focus = $('home-close');
        return;
      }
    }
    state.homePending.set(change.agent, change);
    focus = await readHomeChange(change, false, current);
  }).then(() => focus?.focus());
}

function refreshHomeChange() {
  const change = state.homePending.get(draftAgent());
  if (!change) return;
  let focus;
  void perform(async current => { focus = await readHomeChange(change, true, current); }).then(() => focus?.focus());
}

function closeHomePreview() {
  state.homePreviewRequest?.abort();
  state.homePreviewRequest = null;
  state.homePreview = null;
  $('home-preview').close();
}

$('home-review').addEventListener('click', async event => {
  const opener = event.currentTarget;
  const dialog = $('home-preview');
  if (dialog.open || state.busy || state.locked || navigation.returning) return;
  const row = state.selected;
  state.homePreview = null;
  $('home-findings').replaceChildren();
  $('home-settings').hidden = true;
  $('home-settings').open = false;
  $('home-blockers').hidden = true;
  $('home-setup-help').hidden = true;
  $('home-preview-refresh').hidden = true;
  $('home-preview-status').textContent = 'Checking the approved Home profile…';
  $('home-attach').hidden = true;
  const request = new AbortController();
  state.homePreviewRequest = request;
  // Pointer activation does not give buttons focus in every browser.
  opener.focus({preventScroll: true});
  dialog.showModal();
  dialog.scrollTop = 0;
  try {
    const signal = AbortSignal.any([request.signal, AbortSignal.timeout(20000)]);
    const preview = await api(homeEndpoint(row.agent), 'GET', undefined, undefined, signal);
    if (state.homePreviewRequest !== request) return;
    homeFindings(preview, row.executionContext?.workspace);
    const saved = preview.action === 'reconnect';
    state.homePreview = preview.token && preview.action ? {agent: row.agent, id: row.id, revision: row.revision, token: preview.token} : null;
    $('home-preview-status').textContent = preview.message ?? (saved
      ? 'Reconnect saves the link. Your next message uses the exact saved Codex thread.'
      : 'Link saves this profile. Your first message starts a new Codex thread.');
    if (row.executionContext?.nativeHistoryUnavailable && !preview.remedy) {
      $('home-preview-status').textContent = 'Codex could not reopen the saved thread. Restore its matching native history before sending.';
      showHomeHelp(true);
    } else if (preview.remedy || preview.blockers.length) {
      showHomeHelp(preview.remedy === 'restore-history');
    } else if (!preview.action && row.executionContext?.homeLink === 'linked') {
      if (row.executionContext.binding === 'saved') {
        $('home-preview-status').textContent = 'The approved profile matches this chat. Your next message uses its saved Codex thread.';
      } else if (row.executionContext.binding === 'none') {
        $('home-preview-status').textContent = 'The approved profile matches this chat. Your first message starts a new Codex thread.';
      }
    }
    $('home-attach').textContent = saved ? 'Reconnect saved conversation' : 'Link profile';
    $('home-attach').hidden = !state.homePreview;
    syncControls();
  } catch (error) {
    if (state.locked) status(error.message);
    if (state.homePreviewRequest !== request) return;
    $('home-preview-status').textContent = error.message;
    if (error.httpStatus === 424) showHomeHelp();
  }
});
$('home-close').addEventListener('click', closeHomePreview);
$('home-preview').addEventListener('cancel', event => {
  event.preventDefault();
  closeHomePreview();
});
$('home-attach').addEventListener('click', () => { if (state.homePreview) changeHome(state.homePreview); });
$('home-unlink').addEventListener('click', () => changeHome(null));
$('home-refresh').addEventListener('click', refreshHomeChange);
$('home-preview-refresh').addEventListener('click', refreshHomeChange);

function advanceSelection() {
  state.selection++;
  // A retired GET may still report session-wide access loss through api(),
  // but it no longer owns the polling slot or any chat UI.
  state.chatPoll = null;
}

function show(row, {focus, preservePrompt = false, view} = {}) {
  if (row && state.locked) return;
  const changedConversation = chatViewKey(state.selected) !== chatViewKey(row)
    || state.selected?.readOnly !== row?.readOnly;
  advanceSelection();
  const tag = row && chatTags.get(row);
  state.pollValidator = tag ? {selection: state.selection, tag} : null;
  const nextTurns = [...(row?.turns ?? [])];
  if (changedConversation) {
    $('launch-preview').close();
    $('backend-chat-preview').close();
    closeHomePreview();
    state.history = view?.history ?? historyWindow(row?.id ?? null, row?.before ?? null);
    state.pastActivity = view?.activity ?? new Map();
    if (view) {
      state.latestTurns = view.latest;
      advanceHistory(row.id, nextTurns, row.before);
    }
  }
  else advanceHistory(row?.id ?? null, nextTurns, row?.before ?? null);
  state.selected = row;
  state.latestTurns = nextTurns;
  state.follow = Boolean(activeTurn());
  state.writeUnconfirmed = false;
  state.draftAtCapacity = false;
  state.directChanged = false;
  $('draft-conflict').hidden = true;
  state.chatReadFailure = null;
  drawChatConnection();
  state.liveUnavailable = false;
  if (changedConversation) {
    state.submittedApprovals = view && view.approvalTurn === activeTurn()?.id ? view.approvals : new Map();
    reconcileApprovalDecisions(row);
  }
  $('detail-heading').textContent = row ? (row.readOnly ? row.title : row.agent) : 'Direct chats';
  if (!row || changedConversation) {
    sidebarOpen.mobile = false;
    drawSidebar();
  }
  $('agent-mark').hidden = !row;
  $('agent-mark').textContent = row ? Array.from(row.agent)[0]?.toUpperCase() ?? '' : '';
  const options = $('thread-options');
  options.hidden = !row || row.readOnly;
  if (changedConversation) options.open = false;
  $('conversation').hidden = !row;
  $('prompt').hidden = !row || row.readOnly;
  if (!preservePrompt) {
    clearDraft();
    if (!row?.readOnly && view?.draft) {
      const {text, files, start, end, revision, recovery, atCapacity} = view.draft;
      $('message').value = text;
      $('message').setSelectionRange(start, end);
      state.draftFiles = files;
      drawCommands();
      if (recovery || revision !== row.revision) {
        state.selected = {...row, revision};
        guardDraft(recovery || 'Chat changed while you were away. Refresh before sending.', {atCapacity});
      }
    }
  }
  drawAttachments();
  $('recipient').textContent = row ? `Message to ${row.agent}.` : '';
  drawAttachmentLimits();
  drawExecutionDetails(changedConversation);
  drawList();
  drawTranscript(changedConversation);
  drawProgress();
  if (view) {
    for (const id of view.disclosures) {
      if (!$(id).hidden && !$(id).closest('section[hidden]')) $(id).open = true;
    }
    restoreReadingPosition(view.reading);
  }
  if (focus) {
    const target = viewFocus.get(focus) ?? $(focus);
    (target && !target.closest('[hidden]') ? target : $('detail-heading')).focus({preventScroll: true});
  }
}

function draftAgent() { return state.selected?.readOnly ? undefined : state.selected?.agent; }

function attachmentLimits() {
  if (!draftAgent()) return null;
  return state.selected?.imageLimits ?? state.agentOptions[draftAgent()]?.images;
}

function imageBytes(bytes) {
  const mib = 1024 ** 2;
  return bytes % mib === 0 ? `${(bytes / mib).toLocaleString()} MiB` : `${bytes.toLocaleString()} bytes`;
}

function fileSize(bytes) {
  if (bytes < 1024) return `${bytes.toLocaleString()} bytes`;
  const units = ['KiB', 'MiB', 'GiB'];
  let value = bytes / 1024;
  let unit = units[0];
  for (const next of units.slice(1)) {
    if (value < 1024) break;
    value /= 1024;
    unit = next;
  }
  return `${value.toLocaleString(undefined, {maximumFractionDigits: 1})} ${unit}`;
}

function drawAttachmentLimits() {
  const images = attachmentLimits();
  const canAttach = Boolean(images?.maxFiles && images.mimeTypes.length);
  $('attachments').hidden = $('image-limits').hidden = !canAttach;
  $('images').accept = images?.mimeTypes.join(',') ?? '';
  if (canAttach) {
    const total = images.maxFiles > 1 ? ` · ${imageBytes(images.maxTotalBytes)} total` : '';
    $('image-limits').textContent = `Up to ${images.maxFiles} ${images.maxFiles === 1 ? 'image' : 'images'} · ${imageBytes(images.maxBytes)} each${total}`;
  } else {
    $('image-limits').textContent = '';
  }
}

let sendFeedbackTimer;
function sendFeedback(seconds = 0) {
  clearTimeout(sendFeedbackTimer);
  const notice = $('send-feedback');
  notice.hidden = !seconds;
  notice.textContent = seconds ? `Not sent. This agent is on cooldown. Try again in ${seconds} ${seconds === 1 ? 'second' : 'seconds'}.` : '';
  if (seconds) {
    sendFeedbackTimer = setTimeout(() => {
      notice.textContent = 'Cooldown ended. Send your draft when ready.';
    }, seconds * 1000);
  }
}

function clearDraft() {
  sendFeedback();
  $('message').value = '';
  $('images').value = '';
  state.draftFiles = [];
  state.commandsFromLauncher = false;
  syncDraftWarning();
  drawCommands();
}

function hasPromptDraft() { return Boolean($('message').value || state.draftFiles.length); }

function backendChatScopeCurrent() {
  const preview = state.backendChatPreview, row = state.selected;
  return Boolean(preview && row && preview.agent === row.agent && preview.id === row.id && preview.revision === row.revision);
}

function backendChatAllowed() {
  return !state.busy && !state.locked && !state.selected?.readOnly && Boolean(state.selected?.backendChoices?.length)
    && !state.selected?.executionContext?.modelProfilePending && !activeTurn() && !state.writeUnconfirmed && !state.chatReadFailure && !state.directChanged;
}

// Return keyboard ownership only to the same still-accessible chat. A
// hidden command option cannot be the browser's native return-focus target.
function composerFocusScope() {
  return {agent:draftAgent(), id:state.selected?.id};
}

function restoreComposerFocus(scope) {
  const input = $('message');
  if (!scope?.agent || state.locked || state.busy || navigation.pending || navigation.returning
    || state.chatReadFailure || state.directChanged || state.writeUnconfirmed
    || draftAgent() !== scope.agent || state.selected?.id !== scope.id
    || input.disabled || input.readOnly || input.closest('[hidden], [inert]') || !input.getClientRects().length) return false;
  input.focus({preventScroll:true});
  return document.activeElement === input;
}

function openBackendChat(requested, fromComposer = false) {
  if (!backendChatAllowed()) return;
  if (hasPromptDraft()) {
    $('thread-options').open = false;
    status('Keep your unsent draft: finish or copy it and clear the composer before starting another chat.');
    $('message').focus();
    return;
  }
  const row = state.selected;
  if (requested && !row.backendChoices.some(choice => choice.id === requested && choice.available)) {
    status('The requested backend is not available among this agent’s host-approved choices. Use /backend list or /bridge-config for setup guidance.');
    $('message').focus();
    return;
  }
  const preview = {agent:row.agent,id:row.id,revision:row.revision,returnComposer:fromComposer};
  state.backendChatPreview = preview;
  const choices = $('backend-chat-choice');
  choices.replaceChildren(...row.backendChoices.map(choice => {
    const option = new Option(`${choice.id} · ${choice.available ? 'configured, not verified' : 'unavailable'}`, choice.id);
    option.disabled = !choice.available;
    return option;
  }));
  const current = row.executionContext?.backend;
  if (requested) choices.value = requested;
  else if (row.backendChoices.some(choice => choice.id === current && choice.available)) choices.value = current;
  else choices.value = row.backendChoices.find(choice => choice.available)?.id ?? '';
  $('backend-chat-explanation').textContent = row.id
    ? 'Starting a new chat moves this conversation into read-only history. Its messages and native session are retained.'
    : 'Start your first conversation using one of the host-approved backends.';
  $('thread-options').open = false;
  $('backend-chat-start').disabled = !choices.value;
  const dialog = $('backend-chat-preview');
  dialog.showModal();
  // Native/manual dialog focus restoration remains separate. A command
  // option is hidden when selected, so only a composer-issued cancellation
  // needs this extra return to the still-accessible source chat.
  if (fromComposer) dialog.addEventListener('close', () => {
    if (!dialog.open && preview.returnComposer) restoreComposerFocus(preview);
  }, {once:true});
}
$('new-backend-chat').addEventListener('click', () => openBackendChat());
$('start-corrected-model-chat').addEventListener('click',()=>openBackendChat('soulsteads'));
$('review-model-failure').addEventListener('click',()=>openCommandConfiguration({backend:'soulsteads',option:'model',unavailable:'Configuration editing is unavailable. Ask the host to review the model profile.'}));
$('backend-chat-choice').addEventListener('change', () => syncControls());
$('backend-chat-preview').addEventListener('close', () => {
  if (!$('backend-chat-preview').open) state.backendChatPreview = null;
  if (document.activeElement === document.body) {
    const toggle = $('thread-options').querySelector('summary');
    (toggle && !$('thread-options').hidden ? toggle : $('detail-heading'))
      .focus({preventScroll: true});
  }
});
for (const [dialog, opener] of [['launch-preview', 'launch-choices'],
    ['home-preview', 'home-review']]) {
  $(dialog).addEventListener('close', () => {
    if (document.activeElement !== document.body) return;
    const target = $(opener);
    (target && !target.hidden && !target.disabled ? target : $('detail-heading'))
      .focus({preventScroll: true});
  });
}
$('backend-chat-close').addEventListener('click', () => $('backend-chat-preview').close());
$('backend-chat-start').addEventListener('click', () => {
  if (!backendChatAllowed() || !backendChatScopeCurrent() || hasPromptDraft()) return;
  const {agent, id, revision} = state.backendChatPreview;
  const {backendChoices} = state.selected;
  const backend = $('backend-chat-choice').value;
  if (!backendChoices.some(choice => choice.id === backend && choice.available)) return;
  // A confirmed switch owns its own focus/navigation; cancellation alone returns.
  state.backendChatPreview.returnComposer = false;
  $('backend-chat-preview').close();
  void perform(async () => {
    try {
      const saved = await api(`${chatEndpoint(agent)}/new`, 'POST', {
        conversation:id, revision, backend, archive_previous:Boolean(id),
      });
      const row = await api(chatEndpoint(agent));
      if (navigation.pending || state.locked) return;
      if (row.id !== saved.id || row.selectedBackend !== backend || row.revision !== saved.revision) {
        state.directChanged = true;
        drawList();
        status('The saved chat changed. Choose the agent again in the sidebar before sending or trying another backend.');
        syncControls();
        return;
      }
      state.rows = await api(sessions);
      if (navigation.pending || state.locked) return;
      openChat(row, false);
      storeRoute(row, {push:true});
      status(`New chat started with ${backend}. Existing history was retained.`);
    } catch (error) {
      if (!state.locked && (!error.httpStatus || error.httpStatus >= 500 || error.httpStatus === 409)) {
        // An uncertain response may be a committed archive. No automatic
        // retry or prompt admission until the owner chooses the current chat.
        state.directChanged = true;
        drawList();
        syncControls();
        throw new Error('The change could not be confirmed. Choose the agent again from the sidebar to check the current chat. Existing history is retained.');
      }
      throw error;
    }
  });
});
function hasAnyDraft() { return hasPromptDraft() || [...chatViews.values()].some(view => view.draft); }
function warnBeforeDraftLoss(event) {
  if (state.locked || !hasAnyDraft()) return;
  event.preventDefault();
  event.returnValue = true; // Older browsers require returnValue for the native confirmation.
}

function syncDraftWarning() {
  if (!state.locked && hasAnyDraft()) window.addEventListener('beforeunload', warnBeforeDraftLoss);
  else window.removeEventListener('beforeunload', warnBeforeDraftLoss);
}

// Signing out deliberately ends the session. Do not leave a private draft in a
// cached page, or add a separate browser reload confirmation to that action.
document.querySelector('.sign-out')?.addEventListener('submit', () => clearWorkspace());

function localComposerCommand() {
  return $('message').value.trim() === '/' || Boolean(workspaceCommand($('message').value));
}

function syncSend(active = Boolean(activeTurn())) {
  const button = $('send');
  const cancellation = active && (Boolean(state.selected?.progress?.cancellation)
    || state.cancellingTurn === activeTurn()?.id);
  button.dataset.mode = active ? 'stop' : 'send';
  button.setAttribute('aria-label', active ? (cancellation ? 'Stopping generation' : 'Stop generation') : 'Send message');
  $('send-label').textContent = active ? (cancellation ? 'Stopping' : 'Stop') : 'Send';
  // These are SVG elements; toggle the real attribute, not an HTML-only property.
  $('send-icon').toggleAttribute('hidden', active);
  $('stop-icon').toggleAttribute('hidden', !active);
  // Stop remains usable during ordinary busy work; pending cancellation or
  // no admitted agent disables it. Preserve the promoted native command menu.
  button.disabled = !draftAgent() || state.locked || navigation.returning || (active ? cancellation :
    state.busy || (!localComposerCommand() && (state.chatReadFailure || state.writeUnconfirmed || state.directChanged || !homeReady())));
  drawCommands();
}

const liveReadFailure = 'Live updates unavailable. The turn may still be running.';

function markChatReadFailure(error) {
  if (error.httpStatus === 404) {
    state.chatReadFailure = 'missing';
    if ($('status').textContent === liveReadFailure) status('');
    if (state.follow && !state.liveUnavailable) {
      state.liveUnavailable = true;
      drawProgress();
    }
    return true;
  }
  if (error.httpStatus && error.httpStatus < 500) return false;
  if (state.chatReadFailure !== 'missing') state.chatReadFailure = 'unreachable';
  return true;
}

function drawChatConnection() {
  const retry = $('retry-chat-connection');
  const open = !state.locked && Boolean(draftAgent());
  const failure = open ? state.chatReadFailure : null;
  const offerRetry = failure === 'unreachable' && !state.writeUnconfirmed;
  const notice = $('chat-connection-status');
  const unreachable = 'Could not reach Workspace.';
  const restored = 'Connection to Workspace restored.';
  const text = failure === 'missing' ? 'This agent is no longer available. Choose another agent or copy your draft before reloading this page.'
    : failure === 'unreachable' ? unreachable
    : open && [unreachable, restored].includes(notice.textContent) ? restored : '';
  if (notice.textContent !== text) notice.textContent = text;
  $('chat-connection').classList.toggle('sr-only', !failure);
  if (!offerRetry && open && document.activeElement === retry) {
    (state.writeUnconfirmed ? $('draft-refresh') : $('message')).focus({preventScroll: true});
  }
  retry.hidden = !offerRetry;
  retry.setAttribute('aria-disabled', String(state.busy || Boolean(state.chatPoll)));
}

let focusBeforeDisable = null;
function syncControls() {
  const focused = document.activeElement;
  const focusedWasEnabled = focused && focused !== document.body && !focused.disabled
    && $('workspace').contains(focused);
  $('workspace').querySelectorAll('button, input, select, textarea').forEach(el => {
    // Temporarily block edits without evicting the keyboard from the composer.
    if (el === $('message')) el.readOnly = state.busy;
    // Inline recovery can keep its focus until the action hides it.
    else if (el === $('draft-refresh') || el === $('retry-chat-connection')) el.setAttribute('aria-disabled', String(state.busy));
    // Stop and approval decisions are exempt from the busy lock below.
    else if (el === $('send') || el.closest('#approval-items')) return;
    else el.disabled = state.busy;
  });
  const active = Boolean(activeTurn());
  const homePending = state.homePending.has(draftAgent());
  syncSend(active);
  drawChatConnection();
  $('home-review').disabled = state.busy || homePending;
  $('home-unlink').disabled = state.busy || active || state.writeUnconfirmed || homePending;
  $('home-attach').disabled = state.busy || active || state.writeUnconfirmed || homePending || !state.homePreview;
  $('home-close').disabled = false;
  $('launch-close').disabled = false;
  $('backend-chat-close').disabled = false;
  $('new-backend-chat').disabled = !backendChatAllowed();
  $('start-corrected-model-chat').disabled=!backendChatAllowed();
  $('review-model-failure').disabled=state.busy||state.locked||active||!state.selected;
  $('backend-chat-start').disabled = !backendChatAllowed() || !backendChatScopeCurrent() || !$('backend-chat-choice').value;
  if ($('backend-chat-preview').open && !backendChatScopeCurrent()) {
    $('backend-chat-explanation').textContent = 'The chat changed. Close this dialog and review the latest chat before choosing a backend.';
  }
  $('launch-direct-use').disabled = state.busy || state.selected?.executionContext?.binding === 'unverified';

  for (const button of $('approval-items').querySelectorAll('button')) {
    // Approvals stay decidable during unrelated busy work; only a decision
    // already submitted for this request disables its buttons.
    button.disabled = state.locked || state.liveUnavailable || navigation.returning
      || state.cancellingTurn === activeTurn()?.id || Boolean(state.selected?.progress?.cancellation)
      || state.submittedApprovals.has(button.dataset.approval);
  }
  // Disabling the focused control drops focus to <body>. Park it somewhere
  // sensible and restore it when the control is usable again, unless the
  // user (or a navigation) has moved focus elsewhere in the meantime.
  if (focusedWasEnabled && focused.disabled && document.activeElement === document.body) {
    focusBeforeDisable = {el: focused, chat: chatViewKey(state.selected)};
    const nextApproval = focused.closest('#approval-items')
      ? $('approval-items').querySelector('button:not(:disabled)') : null;
    (nextApproval ?? $('detail-heading')).focus({preventScroll: true});
  } else if (!state.busy && focusBeforeDisable) {
    const {el, chat} = focusBeforeDisable;
    focusBeforeDisable = null;
    if (chat === chatViewKey(state.selected) && el.isConnected && !el.disabled
      && !el.closest('[hidden]') && el.getClientRects().length
      && (document.activeElement === document.body
        || document.activeElement === $('detail-heading'))) {
      el.focus({preventScroll: true});
    }
  }
}

let busyDepth = 0;
async function perform(action, {urgent = false} = {}) {
  // Urgent actions (Stop, approval decisions) may run while an unrelated
  // request is in flight; everything else still serializes on busy.
  if ((state.busy && !urgent) || state.locked || navigation.returning) return;
  // A read started before this action cannot acknowledge or undo its result.
  advanceSelection();
  const selection = state.selection;
  const current = () => !state.locked && state.selection === selection;
  busyDepth++;
  state.busy = true;
  syncControls();
  try { await action(current); }
  catch (error) {
    status(error?.name === 'TimeoutError' || error instanceof TypeError
      ? 'Connection interrupted. Refresh to check the saved state before trying again.'
      : error.message);
  } finally {
    busyDepth = Math.max(0, busyDepth - 1);
    state.busy = busyDepth > 0;
    syncControls();
    followBrowserHistory();
  }
}


function reconcileApprovalDecisions(row) {
  if (state.locked || !row || row.id !== state.selected?.id) return;
  const turnId = activeTurn()?.id;
  const turn = row.turns?.find(turn => turn.id === turnId);
  if (!turn) return;
  const actionable = turn.state === 'running' && !row.progress?.cancellation;
  const approvals = row.progress?.approvals;
  if (actionable && !Array.isArray(approvals)) return;
  let recovered = false;
  let unavailable = false;
  for (const [id, attempt] of state.submittedApprovals) {
    if (!attempt.unconfirmed || attempt.turn !== turn.id) continue;
    if (actionable && approvals.some(request => request.id === id)) {
      state.submittedApprovals.delete(id);
      recovered = true;
    } else {
      attempt.unconfirmed = false;
      unavailable = true;
    }
  }
  if (recovered) return 'Approval is still pending. You can choose again.';
  if (unavailable) return 'Decision could not be confirmed. The approval is no longer pending.';
}

function guardDraft(message, {atCapacity = false} = {}) {
  const composer = $('message').getBoundingClientRect();
  const reveal = composer.top < window.innerHeight && composer.bottom > 0;
  state.writeUnconfirmed = true;
  state.draftAtCapacity = atCapacity;
  $('draft-refresh').textContent = atCapacity ? 'Check chat' : 'Refresh chat before sending';
  $('draft-conflict-message').textContent = message;
  $('draft-conflict').hidden = false;
  drawChatConnection();
  return reveal;
}

function revealDraftRecovery() {
  $('prompt').scrollIntoView({block: 'nearest', inline: 'nearest'});
}

function updateTurn(row) {
  const previous = state.selected;
  if (!previous || previous.readOnly || row.agent !== previous.agent || state.locked) return;
  if (!sameDirectChat(previous, row)) {
    state.follow = false;
    return;
  }
  let revealDraftConflict = false;
  // Another device can advance the chat, but never silently rebase a draft.
  if (row.revision !== previous.revision && hasPromptDraft() && !state.writeUnconfirmed && !state.homePending.has(row.agent)) {
    const message = 'Chat changed on another device. Refresh before sending.';
    revealDraftConflict = guardDraft(message);
    status(message, {quiet: true});
  }
  const nextTurns = row.turns ?? [];
  const changed = previous.id !== row.id || JSON.stringify(state.latestTurns) !== JSON.stringify(nextTurns);
  const activityChanged = !sameActivityTurns(previous.activityTurnIds, row.activityTurnIds);
  const decisionStatus = reconcileApprovalDecisions(row);
  if (previous.id !== row.id) state.pastActivity.clear();
  if (changed) advanceHistory(row.id, nextTurns, row.before ?? null);
  state.latestTurns = nextTurns;
  state.selected = {...row, revision: state.writeUnconfirmed ? previous.revision : row.revision};
  if (!previous.id && row.id && !navigation.pending) storeRoute(row);
  const turnNotice = state.statusNotice?.turnNotice;
  if (turnNotice?.conversation === row.id
    && nextTurns.some(turn => turn.id === turnNotice.turn && turn.state !== 'running')) {
    // The turn's actual outcome is reported by drawProgress(). Clear only
    // the current turn's notice and leave newer, unrelated messages alone.
    status('');
  }
  if (JSON.stringify(previous.imageLimits) !== JSON.stringify(row.imageLimits)) drawAttachmentLimits();
  drawExecutionDetails();
  if (changed || activityChanged) drawTranscript();
  state.follow = Boolean(activeTurn());
  drawProgress();
  if (revealDraftConflict) revealDraftRecovery();
  if (decisionStatus && row.revision === previous.revision) status(decisionStatus);
}

function loadSettings(settings) {
  const changedProgress = state.settings?.showLiveProgress !== settings.showLiveProgress;
  state.settings = settings;
  $('default-agent').value = state.agents.includes(settings.defaultAgent) ? settings.defaultAgent : '';
  $('live-progress').checked = settings.showLiveProgress;
  if (changedProgress) drawTranscript();

  drawAttachmentLimits();
  drawProgress();
}

async function encodeFiles() {
  const files = state.draftFiles;
  if (!files.length) return [];
  const limits = attachmentLimits();
  if (!limits || files.length > limits.maxFiles || files.some(file => !limits.mimeTypes.includes(file.type) || file.size > limits.maxBytes)) {
    throw new Error('Choose fewer images or replace images that exceed this agent’s per-image size or format limits. Your draft was kept.');
  }
  if (files.reduce((total, file) => total + file.size, 0) > limits.maxTotalBytes) {
    throw new Error(`These images exceed the combined limit of ${imageBytes(limits.maxTotalBytes)}. Choose smaller or fewer images. Your draft was kept.`);
  }
  return Promise.all(files.map(file => new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () => reject(new Error('Could not read the selected image.'));
    reader.onload = () => resolve({mimeType: file.type, data: reader.result.split(',')[1]});
    reader.readAsDataURL(file);
  })));
}

function attachmentError(text = '') {
  const error = $('image-error');
  error.textContent = text;
  error.hidden = !text;
  if (text) error.scrollIntoView({block: 'nearest'});
}

function drawAttachments() {
  attachmentError();
  const names = state.draftFiles.map(file => `${file.name} (${fileSize(file.size)})`);
  $('image-names').textContent = names.length
    ? `${names.length} ${names.length === 1 ? 'image' : 'images'} attached: ${names.join(', ')}` : '';
  $('image-selection').hidden = !names.length;
  const previews = $('image-previews');
  previews.replaceChildren();
  const limits = attachmentLimits();
  // The File objects remain in the in-memory draft. Only small enrolled
  // raster files are decoded for a local preview, never uploaded or cached.
  // Larger/unsupported files still get a name and size for easy removal.
  state.draftFiles.forEach((file, index) => {
    const row = node('li', 'image-preview');
    const thumb = node('span', 'image-preview-thumb', 'IMG');
    thumb.setAttribute('aria-hidden', 'true');
    const text = node('span', 'image-preview-details');
    text.append(node('strong', '', file.name), node('span', '', fileSize(file.size)));
    const remove = node('button', 'image-preview-remove', '×');
    remove.type = 'button';
    remove.setAttribute('aria-label', `Remove ${file.name} (${fileSize(file.size)})`);
    remove.addEventListener('click', () => {
      if (state.locked || state.busy || state.draftFiles[index] !== file) return;
      state.draftFiles = state.draftFiles.filter((_, at) => at !== index);
      $('images').value = '';
      drawAttachments();
      const next = previews.children[Math.min(index, previews.children.length - 1)]?.querySelector('button');
      (next ?? $('images')).focus();
    });
    row.append(thumb, text, remove);
    previews.append(row);
    if (index >= (limits?.maxFiles ?? 0) || file.size > Math.min(limits?.maxBytes ?? 0, 1024 * 1024)
      || !limits?.mimeTypes.includes(file.type) || !['image/png', 'image/jpeg', 'image/webp'].includes(file.type)) return;
    const reader = new FileReader();
    reader.onload = () => {
      if (state.locked || !row.isConnected || state.draftFiles[index] !== file || typeof reader.result !== 'string' || !reader.result.startsWith(`data:${file.type};base64,`)) return;
      const image = node('img', '');
      image.alt = '';
      image.src = reader.result;
      image.addEventListener('error', () => { if (thumb.isConnected) thumb.textContent = 'IMG'; }, {once: true});
      thumb.replaceChildren(image);
    };
    reader.readAsDataURL(file);
  });
  syncDraftWarning();
  syncCommandLauncher();
}

$('images').addEventListener('change', () => {
  const incoming = [...$('images').files];
  // Clear the input so the same file can be picked again after removal;
  // the draft list below is the source of truth.
  $('images').value = '';
  if (!incoming.length) return;
  const limits = attachmentLimits();
  const rejected = [];
  if (!limits) {
    rejected.push(...incoming.map(file => `${file.name}: attachments are not available for this agent`));
  } else {
    // Append to the existing selection instead of replacing it, validating
    // each file now so problems surface at pick time, not at send time.
    let total = state.draftFiles.reduce((sum, file) => sum + file.size, 0);
    for (const file of incoming) {
      if (!limits.mimeTypes.includes(file.type)) {
        rejected.push(`${file.name}: format not supported for this agent`);
      } else if (file.size > limits.maxBytes) {
        rejected.push(`${file.name}: ${fileSize(file.size)} exceeds the ${fileSize(limits.maxBytes)} per-image limit`);
      } else if (state.draftFiles.length >= limits.maxFiles) {
        rejected.push(`${file.name}: at most ${limits.maxFiles} ${limits.maxFiles === 1 ? 'image' : 'images'} per message`);
      } else if (total + file.size > limits.maxTotalBytes) {
        rejected.push(`${file.name}: would exceed the ${fileSize(limits.maxTotalBytes)} combined limit`);
      } else {
        state.draftFiles = [...state.draftFiles, file];
        total += file.size;
      }
    }
  }
  if (state.commandsFromLauncher) dismissCommands();
  drawAttachments();
  if (rejected.length) {
    attachmentError(`Not attached — ${rejected.join('; ')}.`);
  }
});

function useStarter(starter, replace = false) {
  const input = $('message');
  input.focus();
  if (!replace && input.value.trim()) return;
  input.value = starter.dataset.starter;
  updateCommandInput();
  const placeholder = starter.dataset.select;
  if (placeholder) {
    const start = input.value.indexOf(placeholder);
    if (start >= 0) input.setSelectionRange(start, start + placeholder.length);
  } else input.setSelectionRange(input.value.length, input.value.length);
}
$('welcome').addEventListener('click', event => {
  const starter = event.target.closest('[data-starter]');
  if (starter) useStarter(starter);
});
$('clear-images').addEventListener('click', () => {
  $('images').value = '';
  state.draftFiles = [];
  drawAttachments();
  $('images').focus();
});
const workspaceCommands = [
  {name: '/search', detail: 'Find chats or agents'},
  {name: '/file', detail: 'Draft a request for a downloadable file'},
  {name: '/status', detail: 'Show the current turn status'},
  {name: '/backend', detail: 'Choose a backend for a new chat or configure defaults'},
  {name: '/model', alias: '/models', detail: 'Configure the model for new sessions'},
  {name: '/bridge-config', alias: '/bridge_config', detail: 'Configure this agent’s backend and model'},
  {name: '/stop', alias: '/cancel', detail: 'Stop the active turn in this chat'},
  {name: '/help', alias: '/commands', detail: 'Show this command menu'},
];

// A direct Workspace prompt is not the connector command dispatcher. Local
// controls must never be sent to the model merely because this UI lacks a
// connector-only operation. Keep unknown native commands and file paths as
// ordinary prompts, and mirror the reserved names at the HTTP admission edge.
const unsupportedWorkspaceCommands = new Map([
  ['/effort', 'Changing or listing a live session’s reasoning effort is not supported in Workspace chat. Use /bridge-config <backend> model to configure defaults for new sessions.'],
  ...['/mode', '/agent', '/config'].map(name => [name, 'Native session controls are not available in Workspace chat. Use /bridge-config to open the authenticated configuration editor.']),
  ['/compact', 'Compaction cannot be requested with a Workspace slash command. Use the backend’s native client.'],
  ...['/clear', '/reset'].map(name => [name, 'Workspace does not delete or reset chat history via slash commands. Use /backend to explicitly start a new approved chat and keep the original history.']),
  ['/restart', 'Service restarts are managed by the host operator, not the Workspace chat.'],
  ...['/p', '/projects', '/s', '/sessions', '/m', '/mirror', '/r', '/reload', '/d', '/detach', '/resume', '/recover'].map(name => [name, 'This connector session-picker or recovery command is not available in Workspace. Use the chat sidebar or the native client.']),
  ...['/approve', '/deny'].map(name => [name, 'Use the approval controls on the active Workspace turn. Slash commands cannot confirm a decision here.']),
]);

// Command feedback must be visible even when the composer is scrolled far
// below the status line; a silent command looks like a broken one.
function commandStatus(text) {
  status(text);
  $('status')?.scrollIntoView?.({block: 'nearest', inline: 'nearest'});
}

function workspaceCommand(text) {
  const value = text.trim().toLowerCase();
  const tokens = value.split(/\s+/);
  if (tokens[0] === '/backend') {
    const backend = tokens[1];
    return {...workspaceCommands.find(command => command.name === '/backend'),
      backend,
      invalid: tokens.length > 2 || (tokens.length === 2 &&
        !['status', 'list', 'opencode', 'codex', 'claude', 'pi', 'copilot', 'soulsteads'].includes(backend))};
  }
  if (['/bridge-config', '/bridge_config'].includes(tokens[0])) {
    const backend = tokens[1];
    const allowed = ['opencode', 'codex', 'claude', 'pi', 'copilot', 'soulsteads'];
    const option = tokens.length === 3 && allowed.includes(backend)
      && ['model', 'endpoint', 'auth', 'launcher', 'status'].includes(tokens[2]) ? tokens[2] : undefined;
    return {
      ...workspaceCommands.find(command => command.name === '/bridge-config'),
      backend: (tokens.length === 2 || option) && allowed.includes(backend) ? backend : undefined,
      option,
      invalid: (tokens.length > 2 && !option) || (tokens.length === 2 && ![...allowed, 'status', 'list'].includes(backend))
    };
  }
  if (['/model', '/models'].includes(tokens[0])) {
    return {...workspaceCommands.find(command => command.name === '/model'),
      modelStatus: tokens.length === 2 && tokens[1] === 'status',
      invalid: tokens.length > 1 && !(tokens.length === 2 && tokens[1] === 'status')};
  }
  if (unsupportedWorkspaceCommands.has(tokens[0])) {
    return {name: tokens[0], unsupported: unsupportedWorkspaceCommands.get(tokens[0])};
  }
  const command = workspaceCommands.find(command => command.name === tokens[0] ||
    command.alias === tokens[0] || (command.name === '/help' && tokens[0] === '/h'));
  const all = tokens.length === 2 && tokens[0] === '/commands' && tokens[1] === 'all';
  return command && {...command, all, invalid: tokens.length > 1 && !all};
}

const commandPrefix = /^\/[a-z0-9_.:-]*$/i;
const matchesCommand = (button, value) => [button.dataset.command, button.dataset.alias]
  .some(name => name?.toLowerCase().startsWith(value));

function syncCommandLauncher() {
  const launcher = $('command-launcher');
  const value = $('message').value.trim().toLowerCase();
  launcher.disabled = state.locked || state.busy || !draftAgent() || Boolean(state.draftFiles.length)
    || Boolean(value && (!commandPrefix.test(value) || ![...$('command-options').children].some(button => matchesCommand(button, value))));
  launcher.setAttribute('aria-expanded', String(!$('workspace-commands').hidden));
}
$('command-launcher').addEventListener('click', () => {
  if ($('command-launcher').disabled) return;
  if (!$('workspace-commands').hidden) {
    dismissCommands();
    return;
  }
  const input = $('message');
  // The launcher is a view state, not a character in the unsent draft.
  state.commandsFromLauncher = !input.value.trim();
  state.commandsDismissed = false;
  drawCommands();
  input.focus({preventScroll: true});
});

function dismissCommands() {
  state.commandsFromLauncher = false;
  state.commandsDismissed = true;
  drawCommands();
}

function nativeMenuCommands() {
  if (state.locked || !draftAgent() || state.chatReadFailure || state.directChanged || state.writeUnconfirmed) return [];
  return state.selected?.nativeCommands ?? [];
}

let nativeMenuKey = '[]';
function syncNativeCommandOptions() {
  const commands = nativeMenuCommands();
  const key = JSON.stringify(commands);
  if (key === nativeMenuKey) return;
  nativeMenuKey = key;
  const options = $('command-options');
  for (const button of [...options.children]) {
    if (button.dataset.native) button.remove();
  }
  for (const command of commands) {
    const button = node('button', 'command-option');
    button.type = 'button';
    button.dataset.command = command.name;
    button.dataset.native = 'true';
    const detail = ['Backend', command.description, command.hint].filter(Boolean).join(' · ');
    button.append(node('code', '', command.name), node('span', '', detail));
    button.addEventListener('click', () => {
      if (state.busy || state.draftFiles.length || !nativeMenuCommands().some(current => current.name === command.name)) return;
      const input = $('message');
      input.value = command.name + (command.hint ? ' ' : '');
      syncDraftWarning();
      dismissCommands();
      syncSend();
      input.focus();
    });
    options.append(button);
  }
}

function drawCommands() {
  syncNativeCommandOptions();
  const input = $('message').value.trim().toLowerCase();
  const value = !input && state.commandsFromLauncher ? '/' : input;
  const show = !state.commandsDismissed && commandPrefix.test(value);
  let found = false;
  for (const button of $('command-options').children) {
    button.hidden = !show || !matchesCommand(button, value);
    if (button.dataset.native) button.disabled = state.busy || Boolean(state.draftFiles.length);
    found ||= !button.hidden;
  }
  $('workspace-commands').hidden = !found;
  syncCommandLauncher();
}

function updateCommandInput() {
  syncDraftWarning();
  state.commandsFromLauncher = false;
  state.commandsDismissed = false;
  drawCommands();
  syncSend();
}

function openCommandConfiguration({backend, option, unavailable}) {
  const entry = $('open-configuration');
  if (!entry || entry.hidden) {
    commandStatus(unavailable);
    $('message').focus();
    return;
  }
  // Only navigate to the authenticated revision-checked editor. No config
  // edit, credential, prompt or new conversation is submitted by this action.
  document.dispatchEvent(new CustomEvent('workspace-configuration-request', {
    detail: {agent: draftAgent(), backend, option, invoker:'composer'}
  }));
}

function runWorkspaceCommand(command) {
  if (state.locked) return;
  if (state.busy && !(command.name === '/stop' && !command.invalid)) {
    commandStatus('Wait for the current request to finish, then run the command again.');
    return;
  }
  if (!draftAgent()) {
    commandStatus('Commands are unavailable in a read-only or archived chat. Open an active chat first.');
    return;
  }
  const input = $('message');

  if (command.name === '/file' && !command.invalid) { useStarter($('file-starter'), true); return; }
  input.value = command.name === '/help' && !command.invalid ? '/' : '';
  updateCommandInput();
  if (command.unsupported) {
    commandStatus(command.unsupported);
    input.focus();
    return;
  }
  if (command.name === '/backend') {
    if (command.invalid) {
      commandStatus('Usage: /backend [status|list|name]. Use /backend list to see the host-approved choices.');
      input.focus();
      return;
    }
    const context = state.selected?.executionContext;
    const current = context?.backend ?? 'not established';
    if (state.chatReadFailure || state.directChanged || state.writeUnconfirmed) {
      commandStatus('The current chat could not be confirmed. Refresh it before selecting or checking a backend.');
    } else if (command.backend === 'status') {
      commandStatus(`Backend: ${current}. ${context?.backendChoiceUnavailable ? 'The selected backend is unavailable.' : 'Workspace does not verify account or model readiness.'} ${state.selected?.backendChoices?.length ? 'Use /backend list to see host-approved choices.' : 'No host-approved backend choices for this chat.'}`);
    } else if (!state.selected?.backendChoices?.length) {
      if (!command.backend || command.backend === 'list') {
        openCommandConfiguration({option: 'backend',
          unavailable: `Backend: ${current}. No host-approved backend choices for this chat. Configuration editing is disabled by the host; ask the Messaging operator to configure choices.`});
        return;
      }
      commandStatus(`Backend: ${current}. No host-approved backend choices for this chat. Use /backend to configure the default for new sessions, or ask the Messaging operator to enroll choices.`);
    } else if (!backendChatAllowed()) {
      commandStatus('Wait for the current turn or refresh this chat before starting a new backend chat.');
    } else {
      openBackendChat(command.backend === 'list' ? undefined : command.backend, true);
      return;
    }
    input.focus();
    return;
  }
  if (command.name === '/model') {
    const context = state.selected?.executionContext;
    const backend = context?.backend;
    if (command.invalid) {
      commandStatus('Changing or listing a live session’s model is not supported in Workspace chat. Use /model to configure the default for new sessions.');
      input.focus();
      return;
    }
    if (state.chatReadFailure || state.directChanged || state.writeUnconfirmed || !backend || context?.backendChoiceUnavailable) {
      commandStatus('The current backend could not be confirmed. Refresh this chat or restore its host configuration before configuring the model.');
      input.focus();
      return;
    }
    if (context.homeLink) {
      commandStatus('The model for this chat is managed by its Home profile, not the direct backend defaults. Review the Home profile or ask the Messaging operator to update it.');
      input.focus();
      return;
    }
    if (command.modelStatus) {
      commandStatus('Workspace does not verify the active session’s model. Use /model to inspect or configure defaults for new sessions.');
      input.focus();
      return;
    }
    openCommandConfiguration({backend, option: 'model',
      unavailable: 'Configuration editing is disabled by the host. Ask the Messaging operator to configure the model; existing sessions keep their settings.'});
    return;
  }
  if (command.name === '/bridge-config') {
    if (command.invalid) {
      commandStatus('Usage: /bridge-config [backend]. Do not enter credentials in chat.');
      input.focus();
      return;
    }
    if (command.option === 'auth' || command.option === 'launcher' ||
      (command.option === 'endpoint' && command.backend !== 'soulsteads')) {
      commandStatus('Provider sign-in, endpoints and launchers are managed by the host for this backend. Ask the Messaging operator; do not enter credentials or launcher commands in chat.');
      input.focus();
      return;
    }
    if (command.option === 'status') {
      const backend = command.backend;
      const choice = state.selected?.backendChoices?.find(choice => choice.id === backend);
      if (state.chatReadFailure || state.directChanged || state.writeUnconfirmed) {
        commandStatus('The current chat could not be confirmed. Refresh it before checking a backend.');
      } else if (!choice) {
        commandStatus(`${backend}: launcher status is not available among this chat’s host-approved backend choices.`);
      } else if (!choice.launcherStatus) {
        commandStatus(`${backend}: launcher status is unknown. Refresh the chat or ask the Messaging operator.`);
      } else {
        commandStatus(`${backend}: ${choice.launcherStatus}. Launcher status does not verify an account or model.`);
      }
      input.focus();
      return;
    }
    openCommandConfiguration({backend: command.backend, option: command.option,
      unavailable: 'Configuration editing is disabled by the host. Ask the Messaging operator to configure this backend.'});
    return;
  }
  if (command.invalid) {
    commandStatus(command.name === '/help'
      ? 'Use /help for Workspace commands or /commands all to include commands advertised by this backend.'
      : `Use ${command.name} without arguments.`);
    input.focus();
    return;
  }
  if (command.name === '/search') {
    focusChatSearch();
    return;
  }
  input.focus();
  if (command.all && !nativeMenuCommands().length) {
    commandStatus('No additional backend commands are available for this chat yet. The menu still shows Workspace commands.');
  }
  if (command.name === '/stop') stopTurn();
  if (command.name === '/status') commandStatus($('turn-state').textContent || 'No turns in this chat yet.');
}

for (const command of workspaceCommands) {
  const button = node('button', 'command-option');
  button.type = 'button';
  button.dataset.command = command.name;
  if (command.alias) button.dataset.alias = command.alias;
  button.append(node('code', '', command.name), node('span', '', command.detail));
  button.addEventListener('click', () => runWorkspaceCommand(command));
  $('command-options').append(button);
}

$('message').addEventListener('input', event => {
  if (event.isComposing) syncDraftWarning();
  else updateCommandInput();
  const input = event.currentTarget;
  if (!narrowScreen.matches || document.activeElement !== input) return;
  const row = input.parentElement;
  const bounds = row.getBoundingClientRect();
  const viewport = window.visualViewport;
  const bottom = viewport ? viewport.offsetTop + viewport.height : innerHeight;
  // Wrapping text can grow a focused row after the browser has scrolled it into view.
  if (bounds.top < bottom && bounds.bottom > bottom) window.scrollBy(0, Math.ceil(bounds.bottom - bottom));
});
$('message').addEventListener('compositionend', updateCommandInput);
$('message').addEventListener('focus', drawCommands);
$('prompt').addEventListener('focusout', event => {
  if (event.relatedTarget && !$('prompt').contains(event.relatedTarget)) {
    dismissCommands();
  }
});
$('prompt').addEventListener('keydown', event => {
  if (event.shiftKey || event.altKey || event.ctrlKey || event.metaKey || event.isComposing || event.keyCode === 229) return;
  const input = $('message');
  const options = $('command-options');
  if (event.target !== input && !options.contains(event.target)) return;
  if (!$('workspace-commands').hidden) {
    if (event.key === 'Escape') {
      event.preventDefault();
      dismissCommands();
      input.focus();
      return;
    }
    if (event.key === 'ArrowDown' || event.key === 'ArrowUp') {
      event.preventDefault();
      const buttons = [...options.children].filter(button => !button.hidden && !button.disabled);
      if (!buttons.length) return;
      const index = buttons.indexOf(event.target);
      const next = event.key === 'ArrowDown' ? (index + 1) % buttons.length :
        index <= 0 ? buttons.length - 1 : index - 1;
      buttons[next].focus();
      return;
    }
  }
  if (event.target !== input) {
    if (event.key === 'Enter' && event.repeat) event.preventDefault();
    return;
  }
  if (event.key !== 'Enter') return;
  event.preventDefault();
  if (event.repeat) return;
  // Enter in the composer never acts as a click on Stop. Local slash
  // commands still work during a run; ordinary drafts stay unsent.
  if (activeTurn()) {
    if (draftAgent() && localComposerCommand()
      && (!state.busy || workspaceCommand(input.value)?.name === '/stop')) {
      $('prompt').requestSubmit();
    }
  } else if (input.value.trim() || state.draftFiles.length || localComposerCommand()) {
    if (!$('send').disabled) $('prompt').requestSubmit($('send'));
  }
  // Empty Enter is a no-op: it neither sends nor nags.
});

const chatSearch = $('conversation-search');
chatSearch.addEventListener('input', () => drawList({searching: true}));
chatSearch.addEventListener('keydown', event => {
  if (event.isComposing || !['ArrowDown', 'Enter'].includes(event.key)) return;
  const results = $('conversation-sidebar').querySelectorAll('.chat-list button:not(:disabled)');
  const visible = [];
  const seen = new Set();
  for (const button of results) {
    const key = button.dataset.agent ?? button.dataset.conversation;
    if (button.getClientRects().length && !seen.has(key)) {
      seen.add(key);
      visible.push(button);
    }
  }
  if (!visible.length || (event.key === 'Enter' && visible.length !== 1)) return;
  event.preventDefault();
  if (event.key === 'ArrowDown') visible[0].focus();
  else if (!event.repeat) visible[0].click();
});

const macKeyboard = /Mac|iPhone|iPad/.test(navigator.platform);
$('search-shortcut').textContent = macKeyboard ? '⌘ K' : 'Ctrl K';
window.addEventListener('keydown', event => {
  if (state.locked || state.busy || $('workspace').hidden
    || document.querySelector('dialog[open]') || !$('workspace-configuration').hidden
    || event.isComposing || event.altKey || event.shiftKey || event.key.toLowerCase() !== 'k'
    || !(macKeyboard ? event.metaKey : event.ctrlKey)) return;
  event.preventDefault();
  focusChatSearch();
});

function focusChatSearch() {
  sidebarOpen[sidebarMode()] = true;
  drawSidebar();
  chatSearch.focus();
  chatSearch.select();
}

function drawSidebar() {
  const open = sidebarOpen[sidebarMode()];
  const button = $('toggle-conversations');
  const sidebar = $('conversation-sidebar');
  if (!open && sidebar.contains(document.activeElement)) button.focus();
  button.setAttribute('aria-expanded', String(open));
  button.title = open ? 'Hide agents' : 'Show agents';
  sidebar.hidden = !open;
}
narrowScreen.addEventListener('change', drawSidebar);
function fitVisualViewport() {
  const viewport = window.visualViewport;
  const height = narrowScreen.matches && viewport?.scale === 1 ? Math.floor(viewport.height) : 0;
  if (height > 0) document.documentElement.style.setProperty('--workspace-height', `${height}px`);
  else document.documentElement.style.removeProperty('--workspace-height');
}
narrowScreen.addEventListener('change', fitVisualViewport);
window.visualViewport?.addEventListener('resize', fitVisualViewport);
fitVisualViewport();
$('toggle-conversations').addEventListener('click', () => {
  const mode = sidebarMode();
  sidebarOpen[mode] = !sidebarOpen[mode];
  drawSidebar();
});
const threadOptions = $('thread-options');
const optionsToggle = threadOptions.querySelector('summary');
document.addEventListener('click', event => {
  if (threadOptions.open && !threadOptions.contains(event.target)) threadOptions.open = false;
});
threadOptions.addEventListener('keydown', event => {
  if (event.key === 'Escape' && threadOptions.open) {
    event.preventDefault();
    threadOptions.open = false;
    optionsToggle.focus();
  }
});
$('draft-refresh').addEventListener('click', refreshChat);
$('reload').addEventListener('click', () => {
  threadOptions.open = false;
  optionsToggle.focus();
  refreshChat();
});
function refreshChat() {
  const agent = draftAgent();
  if (!agent) return;
  if (state.homePending.has(agent)) return refreshHomeChange();
  void perform(async current => {
    let row;
    try { row = await api(chatEndpoint(agent)); }
    catch (error) {
      if (!current()) return;
      // The composer already explains a failed read. Do not leave a second
      // status notice that outlives recovery or overwrites another action.
      if (!state.locked && markChatReadFailure(error)) return;
      throw error;
    }
    if (!current()) return;
    state.chatReadFailure = null;
    if (!sameDirectChat(state.selected, row)) return;
    if (state.draftAtCapacity && !row.id) {
      $('draft-conflict-message').textContent = 'No chat is available here. The conversation limit blocked this send.';
      return;
    }
    const decisionStatus = reconcileApprovalDecisions(row);
    const uncertain = state.writeUnconfirmed;
    const focus = document.activeElement === $('draft-refresh') ? 'message' : undefined;
    show(row, {preservePrompt: true, focus});
    if (!navigation.pending) storeRoute(row);
    status(decisionStatus ?? (uncertain ? 'Chat refreshed. Check the transcript before resending.' : 'Chat refreshed.'),
      {quiet: !uncertain && !decisionStatus});
  });
}

$('prompt').addEventListener('submit', event => {
  event.preventDefault();
  if (state.locked) return;
  if (state.busy || !draftAgent()) {
    // A command typed while sending or in a read-only chat gets an explanation.
    const attempted = workspaceCommand($('message').value);
    if (attempted) runWorkspaceCommand(attempted);
    return;
  }
  const text = $('message').value;
  const command = workspaceCommand(text);
  if (command || text.trim() === '/') {
    if (command) runWorkspaceCommand(command);
    else {
      updateCommandInput();
      $('message').focus();
    }
    return;
  }
  if (!draftAgent() || activeTurn() || state.chatReadFailure || state.writeUnconfirmed || state.directChanged || !homeReady()) return;
  if (!text.trim() && !state.draftFiles.length) { status('Enter a message or attach an image.'); return; }
  if (new TextEncoder().encode(text.trim()).length > 24 * 1024 || /\p{Cc}/u.test(text.replace(/[\r\n\t]/g, ''))) {
    status('Messages must be at most 24 KiB and contain no unsupported control characters.');
    return;
  }
  const view = chatViewKey(state.selected);
  const initialFocus = document.activeElement;
  const submittedFromComposer = $('prompt').contains(initialFocus)
    || (initialFocus === document.body && event.submitter === $('send'));
  const interaction = new AbortController();
  let moved = false;
  let recover = false;
  const markMoved = () => { moved = true; };
  const watch = {capture: true, signal: interaction.signal};
  void perform(async () => {
    if (submittedFromComposer) {
      // A scroll event can arrive after the submit that the browser had already
      // scrolled into view. Only movement from the pending position counts.
      const scroll = () => [window.scrollX, window.scrollY,
        window.visualViewport?.offsetTop, window.visualViewport?.offsetLeft,
        $('transcript').parentElement.scrollTop];
      const initialScroll = scroll();
      const checkScroll = () => { if (scroll().some((value, i) => value !== initialScroll[i])) markMoved(); };
      document.addEventListener('focusin', event => {
        if (event.target !== initialFocus) markMoved();
      }, watch);
      document.addEventListener('scroll', checkScroll, watch);
      window.visualViewport?.addEventListener('scroll', checkScroll, watch);
      document.addEventListener('wheel', markMoved, watch);
      document.addEventListener('touchmove', markMoved, watch);
      window.addEventListener('popstate', markMoved, watch);
    }
    sendFeedback();
    let images;
    try { images = await encodeFiles(); }
    catch (error) { attachmentError(error.message); return; }
    const row = state.selected;
    let turn;
    try { turn = await api(`${chatEndpoint(row.agent)}/turns`, 'POST', {revision: row.revision, text, images}); }
    catch (error) {
      if (!state.locked && error.cooldownSeconds) {
        status('');
        sendFeedback(error.cooldownSeconds);
        return;
      }
      // A transport failure can follow admission; do not allow an automatic resend.
      if (!state.locked && (!error.httpStatus || error.httpStatus === 409 || error.httpStatus >= 500)) {
        const message = error.atCapacity ? 'Conversation limit reached. Use an existing chat.'
          : error.httpStatus === 409 ? 'Send rejected. Refresh and check this chat before retrying.'
          : 'Could not confirm the send. Check the transcript after refresh.';
        recover = submittedFromComposer && !moved;
        guardDraft(message, {atCapacity: error.atCapacity});
        return;
      }
      throw error;
    }
    clearDraft();
    drawAttachments();
    const appended = [...state.latestTurns, turn];
    const latest = appended.slice(-transcriptPageSize);
    const before = appended.length > transcriptPageSize ? latest[0].id : row.before ?? null;
    advanceHistory(turn.conversation, latest, before);
    state.latestTurns = latest;
    state.selected = {...row, id: turn.conversation, revision: row.revision + 1,
      turns: latest, before, progress: null, goalStatus: null, goalStatusAbsent: false};
    if (!row.id && !navigation.pending) storeRoute(state.selected);
    state.follow = true;
    drawTranscript(true);
    drawProgress();
    status('Message saved. Waiting for the agent.', {quiet: true});
  }).then(() => {
    interaction.abort();
    const focus = document.activeElement;
    if (!recover || moved || state.busy || state.locked || navigation.pending || navigation.returning
      || chatViewKey(state.selected) !== view || $('draft-conflict').hidden
      || (focus !== document.body && focus !== initialFocus)) return;
    $('draft-refresh').focus({preventScroll: true});
    $('draft-conflict').scrollIntoView({block: 'start', inline: 'nearest'});
  });
});

function decide(turn, approval, decision) {
  const row = state.selected;
  if (state.locked || state.liveUnavailable || navigation.returning || activeTurn()?.id !== turn
    || row?.progress?.cancellation || state.cancellingTurn === turn
    || state.submittedApprovals.has(approval)) return;
  void perform(async () => {
    const attempt = {turn, unconfirmed: false};
    state.submittedApprovals.set(approval, attempt);
    syncControls();
    const previousNotice = state.statusNotice;
    const path = `${endpoint(row.id)}/turns/${encodeURIComponent(turn)}/approvals/${encodeURIComponent(approval)}`;
    try { await api(path, 'POST', {decision}); }
    catch (error) {
      if (error.httpStatus === 404 || error.httpStatus === 409) throw new Error('That approval is no longer available.');
      if (!state.locked && (!error.httpStatus || error.httpStatus >= 500)) {
        // Only a fresh detail read showing this exact request can reopen the choice.
        // perform() invalidates reads started before the POST; no decision is replayed.
        attempt.unconfirmed = true;
        throw new Error('Decision could not be confirmed. Checking whether the approval is still pending.');
      }
      throw error;
    }
    // The receipt confirms submission only. The turn can already have ended
    // on the server while the response was in flight.
    if (!state.locked && !navigation.pending && state.statusNotice === previousNotice
      && state.selected?.id === row.id && activeTurn()?.id === turn
      && !state.selected.progress?.cancellation && state.cancellingTurn !== turn) {
      status('Decision submitted.', {turnNotice: {conversation: row.id, turn}});
    }
    void readAttention();
  }, {urgent: true});
}

function stopTurn() {
  if (state.locked || navigation.returning) return;
  const row = state.selected;
  const turn = activeTurn();
  if (!row || !turn) { status('No active turn to stop in this chat.'); return; }
  const turnNotice = {conversation: row.id, turn: turn.id};
  if (row.progress?.cancellation || state.cancellingTurn === turn.id) {
    status('Cancellation is already requested.', {turnNotice});
    return;
  }
  state.cancellingTurn = turn.id;
  syncSend();
  void perform(async () => {
    try {
      const result = await api(`${endpoint(row.id)}/turns/${encodeURIComponent(turn.id)}/cancel`, 'POST');
      // The user may have moved to another chat while this was in flight.
      if (state.selected?.id === row.id && activeTurn()?.id === turn.id) {
        state.selected = {...state.selected,
          progress: {...state.selected.progress, cancellation: result.cancellation}};
        drawProgress();
      }
      status('Cancellation requested. The turn is not yet confirmed stopped.', {turnNotice});
      void readAttention();
    } finally {
      if (state.cancellingTurn === turn.id) state.cancellingTurn = null;
      syncSend();
    }
  }, {urgent: true});
}
let composerPress;
const composerAction = () => ({
  mode: $('send').dataset.mode,
  chat: chatViewKey(state.selected),
  turn: activeTurn()?.id,
});
$('send').addEventListener('pointerdown', event => {
  if (event.button === 0) composerPress = composerAction();
});
$('send').addEventListener('pointercancel', () => { composerPress = undefined; });
$('send').addEventListener('keydown', event => {
  if (!event.repeat && ['Enter',' '].includes(event.key)) composerPress = composerAction();
});
$('send').addEventListener('click', event => {
  const current = composerAction();
  const intended = composerPress ?? current;
  composerPress = undefined;
  // A turn can settle while a finger or keyboard key is held. Never
  // reinterpret a press on Stop as Send (or vice versa), or act on a new chat.
  if (intended.mode !== current.mode || intended.chat !== current.chat || intended.turn !== current.turn) {
    event.preventDefault();
    return;
  }
  if (current.mode !== 'stop') return;
  event.preventDefault();
  if (!$('send').disabled && activeTurn()) stopTurn();
});
$('settings').addEventListener('submit', event => {
  event.preventDefault();
  if (!state.settings) return;
  const body = {revision: state.settings.revision, defaultAgent: $('default-agent').value || null, showLiveProgress: $('live-progress').checked};
  void perform(async () => { loadSettings(await api(settingsPath, 'PATCH', body)); status('Settings saved.'); });
});
$('reload-settings').addEventListener('click', () => void perform(async () => {
  loadSettings(await api(settingsPath));
  status('Settings reloaded.');
}));

function sameActivityTurns(previous = [], next = []) {
  return previous.length === next.length && previous.every((id, index) => id === next[index]);
}

let idleTicks = 0;
async function pollChat({retry = false} = {}) {
  const agent = draftAgent();
  if (state.locked || state.busy || state.chatPoll || state.chatReadFailure === 'missing' || !agent || document.hidden) return;
  if (!retry && !state.follow && ++idleTicks < 5) return;
  idleTicks = 0;
  const selection = state.selection;
  const poll = {};
  state.chatPoll = poll;
  drawChatConnection();
  try {
    // A navigation or action changes selection, so never reuse a validator
    // for a representation that may no longer be the one shown in this tab.
    const priorTag = !retry && state.pollValidator?.selection === selection ? state.pollValidator.tag : null;
    const {row, tag} = await api(chatEndpoint(agent), 'GET', undefined, priorTag);
    if (state.chatPoll === poll) {
      const recovered = state.liveUnavailable;
      state.chatReadFailure = null;
      if (recovered && $('status').textContent === liveReadFailure) status('Live updates restored.');
      state.liveUnavailable = false;
      if (row) updateTurn(row);
      else if (recovered) drawProgress();
      state.pollValidator = {selection, tag};
    }
  } catch (error) {
    if (state.chatPoll === poll) {
      markChatReadFailure(error);
      if (state.follow && state.chatReadFailure !== 'missing') {
        const newlyUnavailable = !state.liveUnavailable;
        state.liveUnavailable = true;
        if (newlyUnavailable) drawProgress();
        status(liveReadFailure);
      }
    }
  } finally {
    if (state.chatPoll === poll) {
      state.chatPoll = null;
      drawChatConnection();
      syncSend();
    }
  }
}
$('retry-chat-connection').addEventListener('click', () => {
  if (state.chatReadFailure === 'unreachable' && !state.writeUnconfirmed) void pollChat({retry: true});
});
setInterval(pollChat, 850);

// Clear private content before a browser restores a snapshot from history.
window.addEventListener('pagehide', event => { if (event.persisted) clearWorkspace({clearRoute: false}); });
window.addEventListener('pageshow', event => { if (event.persisted) location.reload(); });

let workspaceLoaded = false;
async function loadWorkspace() {
  if (workspaceLoaded || state.busy || state.locked) return;
  $('workspace-retry').hidden = true;
  status('Loading your workspace…');
  await perform(async () => {
    try {
      const config = await api('/api/workspace');
      state.agents = config.agents;
      state.agentOptions = config.agentOptions;
      state.setupOnly = config.setupOnly === true;
      $('default-agent').replaceChildren(new Option('No preference', ''));
      for (const agent of state.agents) {
        $('default-agent').add(new Option(agent, agent));
      }
      loadSettings(await api(settingsPath));
      state.rows = await api(sessions);
      const route = routeInBrowser();
      const agent = route.agent ?? ($('default-agent').value || state.agents[0]);
      $('workspace').hidden = false;
      try {
        const row = route.id || route.invalid || agent ? await readChat({...route, agent}) : null;
        show(row);
        storeRoute(row, {entry: route.entry ?? 0});
        if (state.agents.length) {
          status('Connected to your private workspace.', {quiet: true});
        } else if (state.setupOnly) {
          status('Your private workspace is ready for setup.', {quiet: true});
        } else {
          status('No agents are available in this workspace yet. Ask the host operator to enroll an agent, then reload this page.');
        }
        void readAttention();
      } catch (error) {
        if (!state.locked) {
          show(null);
          void readAttention();
        }
        throw error;
      }
      workspaceLoaded = true;
    } catch (error) {
      // A failed first load is not a dead end: offer an explicit retry
      // (access-denied stays locked and gets no retry).
      if (!state.locked) $('workspace-retry').hidden = false;
      throw error;
    }
  });
  if (!workspaceLoaded && !state.locked && document.activeElement === document.body) {
    $('workspace-retry').focus({preventScroll: true});
  }
}
$('workspace-retry').addEventListener('click', () => void loadWorkspace());
void loadWorkspace();

function sameDirectChat(previous, row) {
  if (!previous?.id || previous.id === row.id) return true;
  const message = 'The current direct chat changed. Choose a chat from the sidebar before continuing.';
  guardDraft(message);
  status(message);
  if (!state.directChanged) {
    state.directChanged = true;
    drawList();
  }
  return false;
}
