'use strict';

const $ = id => document.getElementById(id);
const state = {
  rows: [], selected: null, settings: null, agents: [], agentOptions: {},
  busy: false, locked: false, polling: false, follow: false,
  selection: 0, writeUnconfirmed: false,
  activityKey: '', activityTurn: '', approvalKey: '', submittedApprovals: new Map(), liveUnavailable: false, streamText: '',
  history: historyWindow(null, null), latestTurns: [], pastActivity: new Map(),
  commandsDismissed: false, cancellationNotice: null, pollValidator: null,
};
const chatTags = new WeakMap();
const sessions = '/api/conversations';
const settingsPath = '/api/settings';
const endpoint = id => `${sessions}/${encodeURIComponent(id)}`;
const chatEndpoint = agent => `/api/agents/${encodeURIComponent(agent)}/chat`;
const status = (text, {quiet = false, cancellationNotice = null} = {}) => {
  state.cancellationNotice = cancellationNotice;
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

async function api(url, method = 'GET', body, pollTag) {
  const response = await fetch(url, {
    method, redirect: 'error', cache: 'no-store', credentials: 'same-origin',
    signal: AbortSignal.timeout(20000),
    ...(body === undefined ? {} : {headers: {'Content-Type': 'application/json'}, body: JSON.stringify(body)}),
    ...(pollTag ? {headers: {'If-None-Match': pollTag}} : {}),
  });
  if (response.status === 401 || response.status === 403) {
    const discardedDraft = hasPromptDraft();
    clearWorkspace();
    const message = document.querySelector('.sign-out')
      ? 'Workspace access denied. Reload this page to sign in again.'
      : 'Workspace access denied. Sign in through the private proxy and reload.';
    throw new Error(discardedDraft ? message + ' Your unsent draft was cleared when access ended.' : message);
  }
  if (pollTag && response.status === 304) return {row: null, tag: pollTag};
  if (!response.ok) {
    const message = response.status === 409
      ? 'The workspace changed or a limit was reached. Reload before trying again.'
      : response.status === 413 ? 'This request exceeds the workspace size limit.'
      : response.status === 422 ? 'Check the message or attachment limits and try again.'
      : response.status === 424 && method === 'POST' && url.endsWith('/turns')
        ? 'Message not sent. The configured backend executable is unavailable. Check the agent configuration and try again.'
      : `Workspace request failed (${response.status}).`;
    throw Object.assign(new Error(message), {httpStatus: response.status});
  }
  const row = await response.json();
  const tag = response.headers.get('ETag');
  if (pollTag !== undefined) return {row, tag};
  if (row && typeof row === 'object' && tag && method === 'GET'
    && url.startsWith('/api/agents/') && url.endsWith('/chat')) chatTags.set(row, tag);
  return row;
}

function clearWorkspace() {
  state.locked = true;
  state.rows = [];
  state.agents = [];
  state.agentOptions = {};
  state.settings = null;
  $('workspace').hidden = true;
  for (const id of ['settings', 'prompt']) $(id).reset();
  $('conversation-search').value = '';
  $('default-agent').replaceChildren();
  document.dispatchEvent(new Event('workspace-access-cleared'));
  show(null, {remember: false});
}

function drawList() {
  const query = $('conversation-search').value.trim().toLowerCase();
  const agents = state.agents.filter(agent => agent.toLowerCase().includes(query));
  $('agents').replaceChildren(...agents.map(agent => {
    const item = node('li');
    const button = node('button', 'row-title', agent);
    button.type = 'button';
    button.setAttribute('aria-current', String(!state.selected?.readOnly && state.selected?.agent === agent));
    button.addEventListener('click', () => {
      if (!state.selected?.readOnly && state.selected?.agent === agent) {
        if (sidebarMode() === 'mobile') {
          sidebarOpen.mobile = false;
          drawSidebar();
          $('detail-heading').focus();
        }
        return;
      }
      if (!mayLeave()) return;
      void perform(async () => { show(await api(chatEndpoint(agent)), {focus: 'detail-heading'}); status(''); });
    });
    item.append(button);
    return item;
  }));
  const result = query ? (agents.length ? `${agents.length} of ${state.agents.length} agents` : 'No agents match your search.') : '';
  if ($('conversation-results').textContent !== result) $('conversation-results').textContent = result;
  $('history').hidden = !state.rows.length;
  $('conversations').replaceChildren(...state.rows.map(row => {
    const item = document.createElement('li');
    const button = document.createElement('button');
    button.dataset.conversation = row.id;
    button.type = 'button';
    const title = document.createElement('span');
    title.className = 'row-title';
    title.textContent = row.title;
    const agent = document.createElement('span');
    agent.className = 'row-agent';
    agent.textContent = `${row.agent}${row.archived ? ' (archived)' : ''}`;
    button.setAttribute('aria-label', `${title.textContent} · ${agent.textContent}`);
    button.append(title, agent);
    button.setAttribute('aria-current', String(row.id === state.selected?.id));
    button.addEventListener('click', () => {
      if (row.id === state.selected?.id || !mayLeave()) return;
      void perform(async () => {
        show({...await api(endpoint(row.id)), readOnly: true}, {focus: 'detail-heading', remember: false});
        status('');
      });
    });
    item.append(button);
    return item;
  }));
  syncControls();
}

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
  if (readingPosition?.scope === state.selected?.id && readingPosition) {
    if (readingPosition.latest) transcriptScroller.scrollTop = transcriptScroller.scrollHeight;
    else if (readingPosition.anchor) {
      const {id, offset} = readingPosition.anchor;
      const item = [...transcript.children].find(row => row.dataset.turnId === id);
      if (item) {
        const rect = item.getBoundingClientRect();
        const top = transcriptScroller.getBoundingClientRect().top;
        const boundedOffset = Math.max(offset, 2 - rect.height);
        transcriptScroller.scrollTop += rect.top - top - boundedOffset;
      }
    }
  }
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
    if (turn.reply) line('agent', 'Agent', turn.reply + (turn.reply_truncated ? '\n[Saved reply truncated]' : ''),
      turn.state === 'completed' && !turn.reply_truncated);
    if (turn.state !== 'running' && turn.state !== 'completed') line('status', 'Status', turnLabels[turn.state]);
    if (inHistory.has(turn.id)) item.append(pastActivityRow(state.selected.id, turn.id));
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

function toolRows(view, live, turnId, open = new Set()) {
  const activity = view?.activity ?? [];
  const output = view?.toolOutput ?? [];
  const byId = new Map(output.map(item => [item.id, item]));
  const rows = [...activity, ...output.filter(item => !activity.some(tool => tool.id === item.id))];
  const items = rows.map(tool => {
    const row = node('li', 'tool-row');
    const label = !live && ['running', 'pending'].includes(tool.status) ? 'Unfinished'
      : Object.hasOwn(toolLabels, tool.status) ? toolLabels[tool.status] : '';
    const title = tool.skill ? [tool.label ?? tool.title, tool.skill].join(' ') : tool.label ?? tool.title;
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
    if (tool.command) addDetails('command', tool.command);
    if (tool.arguments && !tool.command && !tool.skill) addDetails('arguments', tool.arguments);
    if (excerpt) addDetails('output', excerpt.text, excerpt.truncated);
    return row;
  });
  return {rows, items};
}

function pastActivityRow(conversation, turnId) {
  const existing = state.pastActivity.get(turnId);
  if (existing) return existing.drawer;
  const drawer = node('details', 'turn-tool-history');
  const body = node('div', 'tool-history-body');
  const record = {drawer, body, read: 0};
  drawer.append(node('summary', '', 'Tool activity'), body);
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
      list.append(...toolRows(view, false, turnId).items);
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

function drawActivity(view, live, turnId) {
  const activity = view?.activity ?? [];
  const output = view?.toolOutput ?? [];
  const completed = view?.completedTools;
  const turnKey = JSON.stringify([state.selected?.agent, turnId]);
  const key = JSON.stringify([turnKey, live, activity, output, completed, view?.activityIncomplete]);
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
  list.replaceChildren(...items);
  const notes = [];
  if (completed !== null && completed !== undefined) notes.push(`${completed} finished`);
  if (view?.activityIncomplete) notes.push('Some activity could not be shown.');
  const failed = rows.filter(tool => tool.status === 'failed').length;
  $('activity-count').textContent = rows.length ? `${rows.length} ${rows.length === 1 ? 'action' : 'actions'}` : '';
  $('activity-warning').textContent = failed ? `${failed} failed` : view?.activityIncomplete ? 'Incomplete' : '';
  $('activity-warning').hidden = !failed && !view?.activityIncomplete;
  $('activity-summary').textContent = notes.join(' · ');
  $('activity-summary').hidden = !notes.length;
  const hidden = !rows.length && !notes.length;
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
  const focused = panel.contains(document.activeElement);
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
  if (focused && !state.busy) $('detail-heading').focus({preventScroll: true});
}

function drawProgress() {
  const live = activeTurn();
  const progress = state.selected?.progress;
  const cancellation = progress?.cancellation;
  const activity = live && state.settings?.showLiveProgress ? progress?.activity ?? [] : [];
  const approvals = live && !cancellation ? progress?.approvals ?? [] : [];
  const text = live && state.settings?.showLiveProgress ? progress?.text ?? '' : '';
  const last = state.selected?.turns?.at(-1);
  const activityView = state.settings?.showLiveProgress ? (live ? progress : state.selected?.recentActivity) : null;
  let label = last ? turnLabels[last.state] : '';
  if (live && cancellation === 'unconfirmed') label = 'Cancellation could not be confirmed. Waiting for the agent.';
  else if (live && cancellation) label = 'Cancellation requested. Waiting for the agent.';
  else if (approvals.length) label = 'Waiting for your decision.';
  else if (activity.some(tool => tool.status === 'running' && tool.kind === 'execute')) label = 'Agent is running a command…';
  else if (activity.some(tool => tool.status === 'running')) label = 'Agent is using tools…';
  else if (live && state.settings?.showLiveProgress && progress?.status === 'typing') label = 'Agent is typing…';
  $('turn-state').classList.toggle('sr-only', !label || (!live && last?.state === 'completed'));
  if ($('turn-state').textContent !== label) $('turn-state').textContent = label;
  $('turn-activity').hidden = !live || Boolean(cancellation || approvals.length);
  const scroller = $('transcript').parentElement;
  const atBottom = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 24;
  if (text !== state.streamText) {
    state.streamText = text;
    renderReply($('progress'), text);
  }
  $('streaming-reply').hidden = !text;
  drawActivity(activityView, Boolean(live), last?.id);
  drawApprovals(live, approvals);
  if (atBottom) scroller.scrollTop = scroller.scrollHeight;
  if (!live) state.submittedApprovals.clear();
  $('cancel-turn').hidden = !live || Boolean(cancellation);
  syncControls();
}

function show(row, {focus, preservePrompt = false, remember = true} = {}) {
  if (row && state.locked) return;
  const changedConversation = state.selected?.agent !== row?.agent || state.selected?.id !== row?.id;
  state.selection++;
  const tag = row && chatTags.get(row);
  state.pollValidator = tag ? {selection: state.selection, tag} : null;
  const nextTurns = [...(row?.turns ?? [])];
  if (changedConversation) {
    state.history = historyWindow(row?.id ?? null, row?.before ?? null);
    state.pastActivity.clear();
  }
  else advanceHistory(row?.id ?? null, nextTurns, row?.before ?? null);
  state.selected = row;
  state.latestTurns = nextTurns;
  state.follow = Boolean(activeTurn());
  state.writeUnconfirmed = false;
  $('draft-conflict').hidden = true;
  state.liveUnavailable = false;
  if (changedConversation) state.submittedApprovals.clear();
  if (remember) history.replaceState({agent: row?.agent ?? null}, '');
  $('detail-heading').textContent = row ? (row.readOnly ? row.title : row.agent) : 'Direct chats';
  $('detail-hint').textContent = row ? (row.readOnly ? `${row.agent} · Read-only history` : 'Direct chat') : 'Choose an agent to start.';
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
  if (!preservePrompt) clearDraft();
  drawAttachments();
  $('recipient').textContent = row ? `Message to ${row.agent}.` : '';
  drawAttachmentLimits();
  drawList();
  drawTranscript(changedConversation);
  drawProgress();
  if (focus) $(focus).focus();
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

function clearDraft() {
  $('message').value = '';
  $('images').value = '';
  syncDraftWarning();
  drawCommands();
}

function hasPromptDraft() { return Boolean($('message').value || $('images').files.length); }
function warnBeforeDraftLoss(event) {
  if (state.locked || !hasPromptDraft()) return;
  event.preventDefault();
  event.returnValue = true; // Older browsers require returnValue for the native confirmation.
}

function syncDraftWarning() {
  if (!state.locked && hasPromptDraft()) window.addEventListener('beforeunload', warnBeforeDraftLoss);
  else window.removeEventListener('beforeunload', warnBeforeDraftLoss);
}

// Signing out deliberately ends the session. Do not leave a private draft in a
// cached page, or add a separate browser reload confirmation to that action.
document.querySelector('.sign-out')?.addEventListener('submit', clearDraft);

function mayLeave() {
  return !hasPromptDraft() || window.confirm('Discard the unsent message or attachments?');
}

function syncSend(active = Boolean(activeTurn())) {
  const local = $('message').value.trim() === '/' || Boolean(workspaceCommand($('message').value));
  $('send').disabled = state.busy || !draftAgent() || (!local && (active || state.writeUnconfirmed));
}

function syncControls() {
  $('workspace').querySelectorAll('button, input, select, textarea').forEach(el => {
    // Temporarily block edits without evicting the keyboard from the composer.
    if (el === $('message')) el.readOnly = state.busy;
    // Inline recovery can keep its focus until the action hides it.
    else if (el === $('draft-refresh')) el.setAttribute('aria-disabled', String(state.busy));
    else el.disabled = state.busy;
  });
  const active = Boolean(activeTurn());
  syncSend(active);

  for (const button of $('approval-items').querySelectorAll('button')) {
    button.disabled = state.busy || state.submittedApprovals.has(button.dataset.approval);
  }
}

async function perform(action) {
  if (state.busy || state.locked) return;
  // A read started before this action cannot acknowledge or undo its result.
  state.selection++;
  state.busy = true;
  syncControls();
  try { await action(); }
  catch (error) {
    status(error?.name === 'TimeoutError' || error instanceof TypeError
      ? 'Connection interrupted. Refresh to check the saved state before trying again.'
      : error.message);
  } finally { state.busy = false; syncControls(); }
}


function reconcileApprovalDecisions(row) {
  if (state.locked || row.id !== state.selected?.id) return;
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

function guardDraft(message) {
  const composer = $('message').getBoundingClientRect();
  const reveal = composer.top < window.innerHeight && composer.bottom > 0;
  state.writeUnconfirmed = true;
  $('draft-conflict-message').textContent = message;
  $('draft-conflict').hidden = false;
  return reveal;
}

function revealDraftRecovery() {
  $('prompt').scrollIntoView({block: 'nearest', inline: 'nearest'});
}

function updateTurn(row) {
  const previous = state.selected;
  if (!previous || previous.readOnly || row.agent !== previous.agent || state.locked) return;
  let revealDraftConflict = false;
  // Another device can advance the chat, but never silently rebase a draft.
  if (row.revision !== previous.revision && hasPromptDraft() && !state.writeUnconfirmed) {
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
  const cancellationNotice = state.cancellationNotice;
  if (cancellationNotice?.conversation === row.id
    && nextTurns.some(turn => turn.id === cancellationNotice.turn && turn.state !== 'running')) {
    // The turn's actual outcome is reported by drawProgress(). Clear only
    // this cancellation notice; later status messages have their own owner.
    status('');
  }
  if (JSON.stringify(previous.imageLimits) !== JSON.stringify(row.imageLimits)) drawAttachmentLimits();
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
  const files = [...$('images').files];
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
  const names = Array.from($('images').files, file => file.name);
  $('image-names').textContent = names.join(', ');
  $('image-selection').hidden = !names.length;
  syncDraftWarning();
}

$('images').addEventListener('change', drawAttachments);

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
  drawAttachments();
  $('images').focus();
});
const workspaceCommands = [
  {name: '/search', detail: 'Find an agent'},
  {name: '/file', detail: 'Draft a request for a downloadable file'},
  {name: '/status', detail: 'Show the current turn status'},
  {name: '/stop', alias: '/cancel', detail: 'Stop the active turn in this chat'},
  {name: '/help', alias: '/commands', detail: 'Show this command menu'},
];

function workspaceCommand(text) {
  const value = text.trim().toLowerCase();
  return workspaceCommands.find(command => command.name === value || command.alias === value);
}

function drawCommands() {
  const value = $('message').value.trim().toLowerCase();
  const show = !state.commandsDismissed && /^\/[a-z]*$/.test(value);
  let found = false;
  for (const button of $('command-options').children) {
    button.hidden = !show || ![button.dataset.command, button.dataset.alias].some(name => name?.startsWith(value));
    found ||= !button.hidden;
  }
  $('workspace-commands').hidden = !found;
}

function updateCommandInput() {
  syncDraftWarning();
  state.commandsDismissed = false;
  drawCommands();
  syncSend();
}

function runWorkspaceCommand(command) {
  if (state.busy || state.locked || !draftAgent()) return;
  const input = $('message');

  if (command.name === '/file') { useStarter($('file-starter'), true); return; }
  input.value = command.name === '/help' ? '/' : '';
  updateCommandInput();
  if (command.name === '/search') {
    sidebarOpen[sidebarMode()] = true;
    drawSidebar();
    $('conversation-search').focus();
    return;
  }
  input.focus();
  if (command.name === '/stop') stopTurn();
  if (command.name === '/status') status($('turn-state').textContent || 'No turns in this chat yet.');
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

$('message').addEventListener('input', event => { if (event.isComposing) syncDraftWarning(); else updateCommandInput(); });
$('message').addEventListener('compositionend', updateCommandInput);
$('message').addEventListener('focus', drawCommands);
$('prompt').addEventListener('focusout', event => {
  if (event.relatedTarget && !$('prompt').contains(event.relatedTarget)) {
    state.commandsDismissed = true;
    drawCommands();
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
      state.commandsDismissed = true;
      drawCommands();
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
  if (!event.repeat && !$('send').disabled) $('prompt').requestSubmit($('send'));
});

$('conversation-search').addEventListener('input', drawList);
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
  void perform(async () => {
    const row = await api(chatEndpoint(agent));
    const decisionStatus = reconcileApprovalDecisions(row);
    const uncertain = state.writeUnconfirmed;
    const focus = document.activeElement === $('draft-refresh') ? 'message' : undefined;
    show(row, {preservePrompt: true, focus});
    status(decisionStatus ?? (uncertain ? 'Chat refreshed. Check the transcript before resending.' : 'Chat refreshed.'),
      {quiet: !uncertain && !decisionStatus});
  });
}

$('prompt').addEventListener('submit', event => {
  event.preventDefault();
  if (state.busy || state.locked || !draftAgent()) return;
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
  if (!draftAgent() || activeTurn() || state.writeUnconfirmed) return;
  if (!text.trim() && !$('images').files.length) { status('Enter a message or attach an image.'); return; }
  if (new TextEncoder().encode(text.trim()).length > 24 * 1024 || /\p{Cc}/u.test(text.replace(/[\r\n\t]/g, ''))) {
    status('Messages must be at most 24 KiB and contain no unsupported control characters.');
    return;
  }
  void perform(async () => {
    let images;
    try { images = await encodeFiles(); }
    catch (error) { attachmentError(error.message); return; }
    const row = state.selected;
    let turn;
    try { turn = await api(`${chatEndpoint(row.agent)}/turns`, 'POST', {revision: row.revision, text, images}); }
    catch (error) {
      // A transport failure can follow admission; do not allow an automatic resend.
      if (!state.locked && (!error.httpStatus || error.httpStatus === 409 || error.httpStatus >= 500)) {
        if (guardDraft('Could not confirm the send. Refresh and check the transcript before trying again.')) {
          revealDraftRecovery();
        }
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
      turns: latest, before, progress: null};
    state.follow = true;
    drawTranscript(true);
    drawProgress();
    status('Message sent.', {quiet: true});
  });
});

function decide(turn, approval, decision) {
  const row = state.selected;
  if (state.busy || state.locked || activeTurn()?.id !== turn || state.submittedApprovals.has(approval)) return;
  void perform(async () => {
    const attempt = {turn, unconfirmed: false};
    state.submittedApprovals.set(approval, attempt);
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
    status('Decision submitted. Waiting for the agent.');
  });
}

function stopTurn() {
  const row = state.selected;
  const turn = activeTurn();
  if (!row || !turn) { status('No active turn to stop in this chat.'); return; }
  const cancellationNotice = {conversation: row.id, turn: turn.id};
  if (row.progress?.cancellation) {
    status('Cancellation is already requested.', {cancellationNotice});
    return;
  }
  void perform(async () => {
    const result = await api(`${endpoint(row.id)}/turns/${encodeURIComponent(turn.id)}/cancel`, 'POST');
    state.selected = {...row, progress: {...row.progress, cancellation: result.cancellation}};
    drawProgress();
    status('Cancellation requested. The turn is not yet confirmed stopped.', {cancellationNotice});
  });
}
$('cancel-turn').addEventListener('click', stopTurn);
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
setInterval(async () => {
  const agent = draftAgent();
  if (state.locked || state.busy || state.polling || !agent || document.hidden) return;
  if (!state.follow && ++idleTicks < 5) return;
  idleTicks = 0;
  const selection = state.selection;
  state.polling = true;
  try {
    // A navigation or action changes selection, so never reuse a validator
    // for a representation that may no longer be the one shown in this tab.
    const priorTag = state.pollValidator?.selection === selection ? state.pollValidator.tag : null;
    const {row, tag} = await api(chatEndpoint(agent), 'GET', undefined, priorTag);
    if (!state.busy && state.selection === selection) {
      if (state.liveUnavailable && $('status').textContent === 'Live updates unavailable. The turn may still be running.') status('Live updates restored.');
      state.liveUnavailable = false;
      if (row) updateTurn(row);
      state.pollValidator = {selection, tag};
    }
  } catch (error) {
    if (state.locked) status(error.message);
    else if (state.selection === selection && !state.busy && state.follow) {
      state.liveUnavailable = true;
      status('Live updates unavailable. The turn may still be running.');
    }
  } finally { state.polling = false; }
}, 850);

// Clear private content before a browser restores a snapshot from history.
window.addEventListener('pagehide', event => { if (event.persisted) clearWorkspace(); });
window.addEventListener('pageshow', event => { if (event.persisted) location.reload(); });

void perform(async () => {
  const config = await api('/api/workspace');
  state.agents = config.agents;
  state.agentOptions = config.agentOptions;
  $('default-agent').add(new Option('No preference', ''));
  for (const agent of state.agents) {

    $('default-agent').add(new Option(agent, agent));
  }
  loadSettings(await api(settingsPath));
  state.rows = await api(sessions);
  const previous = history.state?.agent;
  const agent = state.agents.includes(previous) ? previous : $('default-agent').value || state.agents[0];
  const row = agent ? await api(chatEndpoint(agent)) : null;
  status('Connected to your private workspace.', {quiet: true});
  $('workspace').hidden = false;
  show(row);
});
