'use strict';

const $ = id => document.getElementById(id);
const state = {
  rows: [], selected: null, settings: null, agents: [], agentOptions: {},
  busy: false, locked: false, polling: false, follow: false,
  selection: 0, writeUnconfirmed: false, pendingCreate: null,
  activityKey: '', approvalKey: '', submittedApprovals: new Map(), liveUnavailable: false, streamText: '',
  commandsDismissed: false,
};
const sessions = '/api/conversations';
const settingsPath = '/api/settings';
const endpoint = id => `${sessions}/${encodeURIComponent(id)}`;
const status = text => { $('status').textContent = text; };
const narrowScreen = matchMedia('(max-width: 45rem)');
const sidebarOpen = {desktop: true, mobile: false};
const sidebarMode = () => narrowScreen.matches ? 'mobile' : 'desktop';
const turnLabels = {
  running: 'Agent is working…', completed: 'Turn completed.', cancelled: 'Turn cancelled.',
  stopped: 'Agent stopped before completing the turn.',
  interrupted: 'Turn interrupted. Check the transcript before sending again.',
};

async function api(url, method = 'GET', body) {
  const response = await fetch(url, {
    method, redirect: 'error', cache: 'no-store', credentials: 'same-origin',
    signal: AbortSignal.timeout(20000),
    ...(body === undefined ? {} : {headers: {'Content-Type': 'application/json'}, body: JSON.stringify(body)}),
  });
  if (response.status === 401 || response.status === 403) {
    clearWorkspace();
    throw new Error('Workspace access denied. Sign in through the private proxy and reload.');
  }
  if (!response.ok) {
    const message = response.status === 409
      ? 'The workspace changed or a limit was reached. Reload before trying again.'
      : response.status === 413 ? 'This request exceeds the workspace size limit.'
      : response.status === 422 ? 'Check the title, message, or attachment limits and try again.'
      : `Workspace request failed (${response.status}).`;
    throw Object.assign(new Error(message), {httpStatus: response.status});
  }
  return response.json();
}

function clearWorkspace() {
  state.locked = true;
  state.rows = [];
  state.agents = [];
  state.agentOptions = {};
  state.settings = null;
  state.pendingCreate = null;
  $('workspace').hidden = true;
  for (const id of ['settings', 'edit', 'prompt']) $(id).reset();
  $('conversation-search').value = '';
  $('agent').replaceChildren();
  $('default-agent').replaceChildren();
  show(null, {remember: false});
}

function drawList() {
  const available = state.rows.filter(row => $('archived').checked || !row.archived);
  const query = $('conversation-search').value.trim().toLowerCase();
  const rows = query ? available.filter(({title, agent}) =>
    title.toLowerCase().includes(query) || agent.toLowerCase().includes(query)) : available;
  const items = rows.map(row => {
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
      void perform(async () => { showSaved(await api(endpoint(row.id)), {focus: 'detail-heading'}); status('Conversation opened.'); });
    });
    item.append(button);
    return item;
  });
  const result = query ? (rows.length ? `${rows.length} of ${available.length} conversations` :
    'No conversations match your search.') : '';
  if ($('conversation-results').textContent !== result) $('conversation-results').textContent = result;
  if (!items.length && !query) {
    const empty = document.createElement('li');
    empty.textContent = 'No conversations to show.';
    items.push(empty);
  }
  $('conversations').replaceChildren(...items);
  syncControls();
}

function activeTurn() {
  return state.selected?.turns?.find(turn => turn.state === 'running');
}

function drawTranscript(toLatest = false) {
  const history = $('transcript').parentElement;
  const atBottom = history.scrollHeight - history.scrollTop - history.clientHeight < 24;
  const previousTop = history.scrollTop;
  const turns = state.selected?.turns ?? [];
  const items = turns.map(turn => {
    const item = document.createElement('li');
    const line = (speaker, label, text, files = false) => {
      const block = document.createElement('div');
      block.className = `chat-line chat-${speaker}`;
      const heading = document.createElement('strong');
      heading.textContent = label;
      const body = node(speaker === 'agent' ? 'div' : 'p', 'message');
      if (speaker === 'agent') renderReply(body, text, files);
      else body.textContent = text;
      block.append(heading, body);
      item.append(block);
    };
    const media = turn.attachments ? `\n${turn.attachments} image attachment(s)` : '';
    line('you', 'You', turn.text + media);
    if (turn.reply) line('agent', 'Agent', turn.reply + (turn.reply_truncated ? '\n[Saved reply truncated]' : ''),
      turn.state === 'completed' && !turn.reply_truncated);
    if (turn.state !== 'running' && turn.state !== 'completed') line('status', 'Status', turnLabels[turn.state]);
    return item;
  });
  $('welcome').hidden = Boolean(state.selected);
  if (!items.length && state.selected) {
    const item = document.createElement('li');
    item.className = 'empty-thread';
    item.textContent = 'No messages yet.';
    items.push(item);
  }
  $('transcript').replaceChildren(...items);
  history.scrollTop = toLatest || atBottom ? history.scrollHeight : previousTop;
}

const toolLabels = {pending: 'Queued', running: 'Running', completed: 'Completed', failed: 'Failed'};

function node(tag, className, text = '') {
  const el = document.createElement(tag);
  if (className) el.className = className;
  el.textContent = text;
  return el;
}

function renderReply(host, text, files = false) {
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

function drawActivity(activity) {
  const key = JSON.stringify(activity);
  if (key === state.activityKey) return;
  state.activityKey = key;
  $('activity-items').replaceChildren(...activity.map(tool => {
    const row = node('li', 'tool-row');
    const label = Object.hasOwn(toolLabels, tool.status) ? toolLabels[tool.status] : 'Update';
    row.append(node('span', 'tool-icon', tool.kind === 'execute' ? '>_' : '◇'),
      node('span', 'tool-title', tool.title), node('span', 'tool-state', label));
    row.firstElementChild.setAttribute('aria-hidden', 'true');
    row.dataset.state = tool.status;
    return row;
  }));
  $('activity').hidden = !activity.length;
}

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
  let label = last ? turnLabels[last.state] : '';
  if (live && cancellation === 'unconfirmed') label = 'Cancellation could not be confirmed. Waiting for the agent.';
  else if (live && cancellation) label = 'Cancellation requested. Waiting for the agent.';
  else if (approvals.length) label = 'Waiting for your decision.';
  else if (activity.some(tool => tool.status === 'running' && tool.kind === 'execute')) label = 'Agent is running a command…';
  else if (activity.some(tool => tool.status === 'running')) label = 'Agent is using tools…';
  else if (live && state.settings?.showLiveProgress && progress?.status === 'typing') label = 'Agent is typing…';
  if ($('turn-state').textContent !== label) $('turn-state').textContent = label;
  $('turn-activity').hidden = !live || Boolean(cancellation || approvals.length);
  const scroller = $('transcript').parentElement;
  const atBottom = scroller.scrollHeight - scroller.scrollTop - scroller.clientHeight < 24;
  if (text !== state.streamText) {
    state.streamText = text;
    renderReply($('progress'), text);
  }
  $('streaming-reply').hidden = !text;
  drawActivity(activity);
  drawApprovals(live, approvals);
  if (atBottom) scroller.scrollTop = scroller.scrollHeight;
  if (!live) state.submittedApprovals.clear();
  $('cancel-turn').hidden = !live || Boolean(cancellation);
  syncControls();
}

function show(row, {focus, preservePrompt = false, remember = true} = {}) {
  const changedConversation = state.selected?.id !== row?.id;
  state.selection++;
  state.selected = row;
  state.follow = Boolean(activeTurn());
  state.writeUnconfirmed = false;
  state.liveUnavailable = false;
  if (changedConversation) state.submittedApprovals.clear();
  if (remember) history.replaceState({conversation: row?.id ?? null}, '');
  $('detail-heading').textContent = row?.title ?? 'New chat';
  $('detail-hint').textContent = row ? `${row.agent} · ${row.archived ? 'Archived' : 'Saved session'}` : 'Start with a message. No title needed.';
  if (!row || changedConversation) {
    sidebarOpen.mobile = false;
    drawSidebar();
  }
  $('conversation-options').hidden = !row;
  if (!row || changedConversation) $('conversation-options').open = false;
  $('title').value = row?.title ?? '';
  $('archive').textContent = row?.archived ? 'Restore conversation' : 'Archive conversation';
  $('conversation').hidden = false;
  $('prompt').hidden = Boolean(row?.archived);
  $('agent-choice').hidden = Boolean(row);
  $('saved-recipient').hidden = !row;
  if (!preservePrompt) clearDraft();
  drawAttachments();
  $('recipient').textContent = row?.agent ?? '';
  drawAttachmentLimits();
  drawList();
  drawTranscript(changedConversation);
  drawProgress();
  if (focus) $(focus).focus();
}

function draftAgent() { return state.selected?.agent ?? $('agent').value; }

function drawAttachmentLimits() {
  const images = state.agentOptions[draftAgent()]?.images;
  const canAttach = Boolean(images?.maxFiles && images.mimeTypes.length);
  $('attachments').hidden = $('image-limits').hidden = !canAttach;
  $('images').accept = images?.mimeTypes.join(',') ?? '';
  if (canAttach) {
    const mib = 1024 ** 2;
    const size = images.maxBytes % mib === 0 ? `${(images.maxBytes / mib).toLocaleString()} MiB` : `${images.maxBytes.toLocaleString()} bytes`;
    $('image-limits').textContent = `Up to ${images.maxFiles} ${images.maxFiles === 1 ? 'image' : 'images'} · ${size} each`;
  } else {
    $('image-limits').textContent = '';
  }
}

function clearDraft() {
  $('message').value = '';
  $('images').value = '';
  drawCommands();
}

function hasPromptDraft() { return Boolean($('message').value || $('images').files.length); }
function mayLeave() {
  return ((!state.selected || $('title').value === state.selected.title) && !hasPromptDraft() && !state.pendingCreate) ||
    window.confirm('Discard the unsaved title or message?');
}

function syncSend(active = Boolean(activeTurn())) {
  const local = $('message').value.trim() === '/' || Boolean(workspaceCommand($('message').value));
  $('send').disabled = state.busy || (local ? Boolean(state.pendingCreate) : active || state.writeUnconfirmed || !draftAgent());
}

function syncControls() {
  $('workspace').querySelectorAll('button, input, select, textarea').forEach(el => { el.disabled = state.busy; });
  const active = Boolean(activeTurn());
  syncSend(active);
  $('archive').disabled = state.busy || active || state.writeUnconfirmed;
  $('edit').querySelector('button[type=submit]').disabled = state.busy || state.writeUnconfirmed;
  for (const id of ['agent', 'message', 'images', 'clear-images']) $(id).disabled = state.busy || Boolean(state.pendingCreate);
  for (const button of $('welcome').querySelectorAll('button')) button.disabled = state.busy || Boolean(state.pendingCreate);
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

async function refresh() {
  state.rows = await api(sessions);
  drawList();
}

function showSaved(row, options) {
  if (state.locked) return;
  state.pendingCreate = null;
  if (state.rows.some(other => other.id === row.id)) state.rows = state.rows.map(other => other.id === row.id ? row : other);
  else state.rows = [row, ...state.rows];
  show(row, options);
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

function updateTurn(row) {
  const previous = state.selected;
  if (!previous || row.id !== previous.id || state.locked) return;
  // Only accept the metadata revision claimed by this tab's acknowledged send.
  // Polls may show another device's changes but must not silently rebase a draft.
  if (row.revision !== previous.revision) {
    state.writeUnconfirmed = true;
    status('Conversation changed on another device. Reload before editing or sending.');
  }
  const changed = JSON.stringify(previous.turns ?? []) !== JSON.stringify(row.turns ?? []);
  const decisionStatus = reconcileApprovalDecisions(row);
  state.selected = {...previous, turns: row.turns, progress: row.progress};
  if (changed) drawTranscript();
  state.follow = Boolean(activeTurn());
  drawProgress();
  if (decisionStatus && row.revision === previous.revision) status(decisionStatus);
}

function loadSettings(settings, changeAgent = true) {
  state.settings = settings;
  $('default-agent').value = state.agents.includes(settings.defaultAgent) ? settings.defaultAgent : '';
  $('live-progress').checked = settings.showLiveProgress;
  if (changeAgent && !state.pendingCreate && !hasPromptDraft()) $('agent').value = $('default-agent').value || state.agents[0];
  drawAttachmentLimits();
  drawProgress();
}

async function encodeFiles() {
  const files = [...$('images').files];
  if (!files.length) return [];
  const limits = state.agentOptions[draftAgent()]?.images;
  if (!limits || files.length > limits.maxFiles || files.some(file => !limits.mimeTypes.includes(file.type) || file.size > limits.maxBytes) ||
      files.reduce((total, file) => total + Math.ceil(file.size / 3) * 4, 0) > 8 * 1024 * 1024 - 128 * 1024) {
    throw new Error('These images exceed this agent’s workspace attachment limits.');
  }
  return Promise.all(files.map(file => new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onerror = () => reject(new Error('Could not read the selected image.'));
    reader.onload = () => resolve({mimeType: file.type, data: reader.result.split(',')[1]});
    reader.readAsDataURL(file);
  })));
}

function drawAttachments() {
  const names = Array.from($('images').files, file => file.name);
  $('image-names').textContent = names.join(', ');
  $('image-selection').hidden = !names.length;
}

$('images').addEventListener('change', drawAttachments);
$('agent').addEventListener('change', () => {
  $('images').value = '';
  drawAttachments();
  drawAttachmentLimits();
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
  drawAttachments();
  $('images').focus();
});
const workspaceCommands = [
  {name: '/new', detail: 'Start a new chat'},
  {name: '/search', detail: 'Find a saved conversation'},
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
  const show = !state.commandsDismissed && !state.pendingCreate && /^\/[a-z]*$/.test(value);
  let found = false;
  for (const button of $('command-options').children) {
    button.hidden = !show || ![button.dataset.command, button.dataset.alias].some(name => name?.startsWith(value));
    found ||= !button.hidden;
  }
  $('workspace-commands').hidden = !found;
}

function updateCommandInput() {
  state.commandsDismissed = false;
  drawCommands();
  syncSend();
}

function runWorkspaceCommand(command) {
  if (state.busy || state.locked || state.pendingCreate || state.selected?.archived) return;
  const input = $('message');
  if (command.name === '/new') { newConversation(true); return; }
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

$('message').addEventListener('input', event => { if (!event.isComposing) updateCommandInput(); });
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
  button.title = open ? 'Hide conversations' : 'Show conversations';
  sidebar.hidden = !open;
}
narrowScreen.addEventListener('change', drawSidebar);
$('toggle-conversations').addEventListener('click', () => {
  const mode = sidebarMode();
  sidebarOpen[mode] = !sidebarOpen[mode];
  drawSidebar();
});
$('archived').addEventListener('change', drawList);
$('refresh').addEventListener('click', () => void perform(async () => {
  await refresh();
  status('Conversation list refreshed.');
}));
function newConversation(fromCommand = false) {
  const hasOtherDraft = $('images').files.length || (state.selected && $('title').value !== state.selected.title);
  if (fromCommand ? hasOtherDraft && !window.confirm('Discard the unsaved title or attachments?') : !mayLeave()) return;
  state.pendingCreate = null;
  $('agent').value = $('default-agent').value || state.agents[0];
  show(null, {focus: 'message'});
  status('Ready for a new message.');
}
$('new-chat').addEventListener('click', () => newConversation());
$('edit').addEventListener('submit', event => { event.preventDefault(); save(false); });
$('archive').addEventListener('click', () => {
  if (state.selected && mayLeave() && (state.selected.archived || window.confirm('Archive this conversation? You can restore it later.'))) save(true);
});
$('reload').addEventListener('click', () => {
  if (!state.selected || ($('title').value !== state.selected.title && !window.confirm('Discard the unsaved title?'))) return;
  const id = state.selected.id;
  void perform(async () => {
    const row = await api(endpoint(id));
    const decisionStatus = reconcileApprovalDecisions(row);
    showSaved(row, {preservePrompt: true});
    status(decisionStatus ?? 'Conversation reloaded.');
  });
});

function save(toggle) {
  const row = state.selected;
  if (!row || state.writeUnconfirmed) return;
  const title = toggle ? row.title : $('title').value;
  const archived = toggle ? !row.archived : row.archived;
  void perform(async () => {
    let saved;
    try { saved = await api(endpoint(row.id), 'PATCH', {title, archived, revision: row.revision}); }
    catch (error) {
      if (!error.httpStatus || error.httpStatus === 409 || error.httpStatus >= 500) state.writeUnconfirmed = true;
      throw error;
    }
    showSaved({...row, ...saved}, {preservePrompt: !toggle});
    status(toggle ? (archived ? 'Conversation archived.' : 'Conversation restored.') : 'Title saved.');
  });
}

function suggestTitle(text) {
  const first = text.trim().split(/\r?\n/u)[0].replace(/[\p{Cc}\p{Cf}]/gu, ' ').replace(/\s+/gu, ' ').trim();
  const chars = [...first];
  return (chars.length > 56 ? `${chars.slice(0, 55).join('').trimEnd()}…` : first) || (text.trim() ? 'New conversation' : 'Image conversation');
}

async function saveFirstConversation(text) {
  const body = state.pendingCreate ?? {title: suggestTitle(text), agent: draftAgent(), request: crypto.randomUUID()};
  try {
    const saved = await api(sessions, 'POST', body);
    return await api(endpoint(saved.id));
  } catch (error) {
    if (!state.locked && (!error.httpStatus || error.httpStatus >= 500)) {
      state.pendingCreate = body;
      throw new Error('The new chat could not be confirmed. Use Send to check the same chat and continue.');
    }
    state.pendingCreate = null;
    throw error;
  }
}

$('prompt').addEventListener('submit', event => {
  event.preventDefault();
  if (state.busy || state.locked || state.selected?.archived) return;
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
    const images = await encodeFiles();
    let row = state.selected;
    if (!row) {
      row = await saveFirstConversation(text);
      showSaved(row, {preservePrompt: true});
      if (row.archived || row.turns.length || row.revision !== 1) {
        throw new Error('The recovered chat already has changes. Check its history before sending.');
      }
    }
    let turn;
    try { turn = await api(`${endpoint(row.id)}/turns`, 'POST', {revision: row.revision, text, images}); }
    catch (error) {
      // A transport failure can follow admission; do not allow an automatic resend.
      if (!error.httpStatus || error.httpStatus === 409 || error.httpStatus >= 500) state.writeUnconfirmed = true;
      throw error;
    }
    clearDraft();
    drawAttachments();
    state.selected = {...row, revision: row.revision + 1, turns: [...(row.turns ?? []), turn], progress: null};
    state.follow = true;
    drawTranscript(true);
    drawProgress();
    status('Message sent.');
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
  if (row.progress?.cancellation) { status('Cancellation is already requested.'); return; }
  void perform(async () => {
    const result = await api(`${endpoint(row.id)}/turns/${encodeURIComponent(turn.id)}/cancel`, 'POST');
    state.selected = {...row, progress: {...row.progress, cancellation: result.cancellation}};
    drawProgress();
    status('Cancellation requested. The turn is not yet confirmed stopped.');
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

setInterval(async () => {
  if (state.locked || state.busy || state.polling || !state.follow || document.hidden) return;
  const id = state.selected?.id;
  const selection = state.selection;
  state.polling = true;
  try {
    const row = await api(endpoint(id));
    if (!state.busy && state.selection === selection) {
      if (state.liveUnavailable && $('status').textContent === 'Live updates unavailable. The turn may still be running.') status('Live updates restored.');
      state.liveUnavailable = false;
      updateTurn(row);
    }
  } catch (error) {
    if (state.locked) status(error.message);
    else if (state.selection === selection && !state.busy) {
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
    $('agent').add(new Option(agent, agent));
    $('default-agent').add(new Option(agent, agent));
  }
  loadSettings(await api(settingsPath));
  await refresh();
  const recent = state.rows.find(row => row.id === history.state?.conversation);
  if (recent) {
    if (recent.archived) $('archived').checked = true;
    showSaved(await api(endpoint(recent.id)));
  } else show(null);
  $('workspace').hidden = false;
  status('Connected to your private workspace.');
});
