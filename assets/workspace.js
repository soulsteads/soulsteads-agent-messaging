'use strict';

const $ = id => document.getElementById(id);
const state = {
  rows: [], selected: null, settings: null, agents: [], agentOptions: {},
  busy: false, locked: false, polling: false, follow: false,
  selection: 0, writeUnconfirmed: false, pendingCreate: null,
};
const sessions = '/api/conversations';
const settingsPath = '/api/settings';
const endpoint = id => `${sessions}/${encodeURIComponent(id)}`;
const status = text => { $('status').textContent = text; };
const narrowScreen = matchMedia('(max-width: 45rem)');
const sidebarOpen = {desktop: true, mobile: true};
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
  for (const id of ['create', 'settings', 'edit', 'prompt']) $(id).reset();
  $('conversation-search').value = '';
  $('agent').replaceChildren();
  $('default-agent').replaceChildren();
  show(null);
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
      void perform(async () => { showSaved(await api(endpoint(row.id)), true); status('Conversation opened.'); });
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
    const line = (speaker, label, text) => {
      const block = document.createElement('div');
      block.className = `chat-line chat-${speaker}`;
      const heading = document.createElement('strong');
      heading.textContent = label;
      const p = document.createElement('p');
      p.className = 'message';
      p.textContent = text;
      block.append(heading, p);
      item.append(block);
    };
    const media = turn.attachments ? `\n${turn.attachments} image attachment(s)` : '';
    line('you', 'You', turn.text + media);
    if (turn.reply) line('agent', 'Agent', turn.reply + (turn.reply_truncated ? '\n[Saved reply truncated]' : ''));
    if (turn.state !== 'running' && turn.state !== 'completed') line('status', 'Status', turnLabels[turn.state]);
    return item;
  });
  if (!items.length) {
    const item = document.createElement('li');
    item.className = 'empty-thread';
    item.textContent = 'No messages yet.';
    items.push(item);
  }
  $('transcript').replaceChildren(...items);
  history.scrollTop = toLatest || atBottom ? history.scrollHeight : previousTop;
}

function drawProgress() {
  const live = activeTurn();
  const progress = state.selected?.progress;
  const cancellation = progress?.cancellation;
  const last = state.selected?.turns?.at(-1);
  let label = last ? turnLabels[last.state] : '';
  if (live && cancellation === 'unconfirmed') label = 'Cancellation could not be confirmed. Waiting for the agent.';
  else if (live && cancellation) label = 'Cancellation requested. Waiting for the agent.';
  const replying = Boolean(live && !cancellation);
  const turnStatus = $('turn-state');
  if (turnStatus.textContent !== label) turnStatus.textContent = label;
  turnStatus.classList.toggle('sr-only', replying);
  $('turn-activity').hidden = !replying;
  const text = live && state.settings?.showLiveProgress ? progress?.text ?? '' : '';
  const output = $('progress');
  if (output.textContent !== text) {
    const history = output.parentElement;
    const atBottom = history.scrollHeight - history.scrollTop - history.clientHeight < 24;
    output.textContent = text;
    output.hidden = !text;
    if (atBottom) history.scrollTop = history.scrollHeight;
  }
  $('cancel-turn').hidden = !live || Boolean(cancellation);
  syncControls();
}

function show(row, focus = false, preservePrompt = false) {
  const changedConversation = state.selected?.id !== row?.id;
  state.selection++;
  state.selected = row;
  state.follow = Boolean(activeTurn());
  state.writeUnconfirmed = false;
  $('detail-heading').textContent = row?.title ?? 'No conversation selected';
  $('detail-hint').textContent = row ? `${row.agent} · ${row.archived ? 'Archived' : 'Active'}` : 'Create a conversation or select one from the list.';
  if (!row || changedConversation) {
    sidebarOpen.mobile = !row;
    drawSidebar();
  }
  $('conversation-options').hidden = !row;
  if (!row || changedConversation) $('conversation-options').open = false;
  $('title').value = row?.title ?? '';
  $('archive').textContent = row?.archived ? 'Restore conversation' : 'Archive conversation';
  $('conversation').hidden = !row;
  $('prompt').hidden = !row || row.archived;
  if (!preservePrompt) $('prompt').reset();
  drawAttachments();
  $('recipient').textContent = row?.agent ?? '';
  const images = state.agentOptions[row?.agent]?.images;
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
  drawList();
  drawTranscript(changedConversation);
  drawProgress();
  if (focus) $('detail-heading').focus();
}

function hasPromptDraft() { return Boolean($('message').value || $('images').files.length); }
function mayLeave() {
  return !state.selected || ($('title').value === state.selected.title && !hasPromptDraft()) ||
    window.confirm('Discard the unsaved title or message?');
}

function syncControls() {
  $('workspace').querySelectorAll('button, input, select, textarea').forEach(el => { el.disabled = state.busy; });
  const active = Boolean(activeTurn());
  $('send').disabled = state.busy || active || state.writeUnconfirmed;
  $('archive').disabled = state.busy || active || state.writeUnconfirmed;
  $('edit').querySelector('button[type=submit]').disabled = state.busy || state.writeUnconfirmed;
  for (const id of ['new-title', 'agent']) $(id).disabled = state.busy || Boolean(state.pendingCreate);
  $('create').querySelector('button[type=submit]').textContent = state.pendingCreate ? 'Retry create' : 'Create conversation';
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

function showSaved(row, focus = false, preservePrompt = false) {
  if (state.locked) return;
  if (state.rows.some(other => other.id === row.id)) state.rows = state.rows.map(other => other.id === row.id ? row : other);
  else state.rows = [row, ...state.rows];
  show(row, focus, preservePrompt);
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
  state.selected = {...previous, turns: row.turns, progress: row.progress};
  if (changed) drawTranscript();
  state.follow = Boolean(activeTurn());
  drawProgress();
}

function loadSettings(settings, changeAgent = true) {
  state.settings = settings;
  $('default-agent').value = state.agents.includes(settings.defaultAgent) ? settings.defaultAgent : '';
  $('live-progress').checked = settings.showLiveProgress;
  if (changeAgent) $('agent').value = $('default-agent').value || state.agents[0];
  drawProgress();
}

async function encodeFiles() {
  const files = [...$('images').files];
  if (!files.length) return [];
  const limits = state.agentOptions[state.selected?.agent]?.images;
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
$('clear-images').addEventListener('click', () => {
  $('images').value = '';
  drawAttachments();
  $('images').focus();
});
$('message').addEventListener('keydown', event => {
  if (event.key !== 'Enter' || event.shiftKey || event.altKey || event.ctrlKey || event.metaKey ||
      event.isComposing || event.keyCode === 229) return;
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
$('create').addEventListener('submit', event => {
  event.preventDefault();
  if (!mayLeave()) return;
  const body = state.pendingCreate ?? {title: $('new-title').value, agent: $('agent').value, request: crypto.randomUUID()};
  void perform(async () => {
    let row;
    try { row = await api(sessions, 'POST', body); }
    catch (error) {
      if (!state.locked && (!error.httpStatus || error.httpStatus >= 500)) {
        state.pendingCreate = body;
        throw new Error('Conversation creation could not be confirmed. Retry create to check the same request.');
      }
      state.pendingCreate = null;
      throw error;
    }
    state.pendingCreate = null;
    $('new-title').value = '';
    status('Conversation created.');
    showSaved(await api(endpoint(row.id)), true);
  });
});
$('edit').addEventListener('submit', event => { event.preventDefault(); save(false); });
$('archive').addEventListener('click', () => {
  if (state.selected && mayLeave() && (state.selected.archived || window.confirm('Archive this conversation? You can restore it later.'))) save(true);
});
$('reload').addEventListener('click', () => {
  if (!state.selected || ($('title').value !== state.selected.title && !window.confirm('Discard the unsaved title?'))) return;
  const id = state.selected.id;
  void perform(async () => { showSaved(await api(endpoint(id)), false, true); status('Conversation reloaded.'); });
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
    showSaved({...row, ...saved}, false, !toggle);
    status(toggle ? (archived ? 'Conversation archived.' : 'Conversation restored.') : 'Title saved.');
  });
}

$('prompt').addEventListener('submit', event => {
  event.preventDefault();
  const row = state.selected;
  if (!row || row.archived || activeTurn() || state.writeUnconfirmed) return;
  const text = $('message').value;
  if (!text.trim() && !$('images').files.length) { status('Enter a message or attach an image.'); return; }
  void perform(async () => {
    const images = await encodeFiles();
    let turn;
    try { turn = await api(`${endpoint(row.id)}/turns`, 'POST', {revision: row.revision, text, images}); }
    catch (error) {
      // A transport failure can follow admission; do not allow an automatic resend.
      if (!error.httpStatus || error.httpStatus === 409 || error.httpStatus >= 500) state.writeUnconfirmed = true;
      throw error;
    }
    $('prompt').reset();
    drawAttachments();
    state.selected = {...row, revision: row.revision + 1, turns: [...(row.turns ?? []), turn], progress: null};
    state.follow = true;
    drawTranscript(true);
    drawProgress();
    status('Message sent.');
  });
});
$('cancel-turn').addEventListener('click', () => {
  const row = state.selected;
  const turn = activeTurn();
  if (!row || !turn) return;
  void perform(async () => {
    const result = await api(`${endpoint(row.id)}/turns/${encodeURIComponent(turn.id)}/cancel`, 'POST');
    state.selected = {...row, progress: {...row.progress, cancellation: result.cancellation}};
    drawProgress();
    status('Cancellation requested. The turn is not yet confirmed stopped.');
  });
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

setInterval(async () => {
  if (state.locked || state.busy || state.polling || !state.follow || document.hidden) return;
  const id = state.selected?.id;
  const selection = state.selection;
  state.polling = true;
  try {
    const row = await api(endpoint(id));
    if (!state.busy && state.selection === selection) updateTurn(row);
  } catch (error) {
    if (state.locked) status(error.message);
    else if (state.selection === selection && !state.busy) status('Live update unavailable. The turn may still be running.');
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
  $('workspace').hidden = false;
  status('Connected to your private workspace.');
});
