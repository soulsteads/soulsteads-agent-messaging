{
  const panel = document.querySelector('#workspace-configuration');
  const container = document.querySelector('#configuration-fields');
  const entry = document.querySelector('#open-configuration');
  const heading = document.querySelector('#configuration-title');
  const chats = document.querySelector('#workspace');
  const notice = document.querySelector('#configuration-status');
  const refresh = document.querySelector('#configuration-refresh');
  const back = document.querySelector('#configuration-back');
  const endpoint = '/api/configuration';
  const connectorLabels = new Map([
    ['telegram', 'Telegram'], ['matrix', 'Matrix'], ['mattermost', 'Mattermost'], ['web', 'Web chat'],
    ['slack', 'Slack'], ['discord', 'Discord'], ['whatsapp', 'WhatsApp'],
  ]);
  const request = (method = 'GET', body) => api(endpoint, method, body);
  let model, busy = false, saving = false, stale = false, attempted = false;
  let forms = [], updateCards = [], selectedAgent, selectedConnector, selectedProfile;
  const connectorDisclosure = new Map();
  let requiredTarget, activeLoad, liveRead, liveFailures = 0;
  let returnComposer;
  let visibleField, resizeFocusFrame = 0;
  // Track the actually visible, focused editor control before a CSS viewport
  // resize. A fold/unfold or window reflow can otherwise leave the still
  // focused field above/below the viewport while its value is being edited.
  function focusedFieldView() {
    const field = document.activeElement;
    if (panel.hidden || state.locked || !field?.matches('input:not([type=checkbox]), textarea, select')
      || !container.contains(field) || field.matches(':disabled') || !field.getClientRects().length) return undefined;
    const box = field.getBoundingClientRect();
    const viewport = window.visualViewport;
    const left = viewport?.offsetLeft ?? 0, top = viewport?.offsetTop ?? 0;
    const nav = panel.querySelector('.configuration-navigation')?.getBoundingClientRect();
    return {field, width:innerWidth, height:innerHeight,
      visible:box.left >= left-1 && box.right <= left+(viewport?.width ?? innerWidth)+1
        && box.top >= Math.max(top,nav?.bottom ?? top)-1
        && box.bottom <= top+(viewport?.height ?? innerHeight)+1};
  }
  function rememberFocusedField() {
    const current = focusedFieldView();
    // A scroll event caused by the resize itself is not pre-resize evidence.
    // Keep the older observation until the resize handler has settled.
    if (visibleField?.field === current?.field && current
      && (visibleField.width !== current.width || visibleField.height !== current.height)) return;
    visibleField = current;
  }
  function cancelResizeFocus() {
    if (resizeFocusFrame) cancelAnimationFrame(resizeFocusFrame);
    resizeFocusFrame = 0;
    visibleField = undefined;
  }
  function noteResizeInteraction() {
    // A deliberate wheel, pointer, touch or key action wins over a queued
    // resize correction. Merely observing a new approval never scrolls.
    if (!resizeFocusFrame) return;
    cancelResizeFocus();
    visibleField = focusedFieldView();
  }
  function restoreFieldAfterResize() {
    const previous = visibleField, current = focusedFieldView();
    if (resizeFocusFrame) cancelAnimationFrame(resizeFocusFrame);
    resizeFocusFrame = 0;
    if (!previous?.visible || !current || previous.field !== current.field
      || (previous.width === current.width && previous.height === current.height)) {
      visibleField = current;
      return;
    }
    const scrollAtResize = [scrollX,scrollY];
    const field = current.field;
    resizeFocusFrame = requestAnimationFrame(() => {
      resizeFocusFrame = 0;
      const next = focusedFieldView();
      if (next?.field === field && !next.visible
        && scrollX === scrollAtResize[0] && scrollY === scrollAtResize[1]) {
        // Retain the existing focus/selection and only reveal the control.
        // No scroll if it was already out of view, navigation/access changed,
        // or the reader moved intentionally while the resize settled.
        field.scrollIntoView({block:'nearest',inline:'nearest',behavior:'instant'});
      }
      visibleField = focusedFieldView();
    });
  }
  let liveReceivedAt = performance.now();
  function retireLoad() {
    if (!activeLoad) return;
    activeLoad = undefined;
    busy = false;
  }
  const node = (tag, text) => {
    const element = document.createElement(tag);
    if (text !== undefined) element.textContent = text;
    return element;
  };
  const equal = (a, b) => JSON.stringify(a) === JSON.stringify(b);
  const statusText = (message) => { notice.textContent = message; };
  const clearCredentialInput = () => {
    const input=container.querySelector('#telegram-replacement-token');
    if (input) input.value='';
    const submit=container.querySelector('#telegram-rotate-token');
    if (submit) submit.disabled=true;
    for (const secret of container.querySelectorAll('[data-connector-secret]')) secret.value='';
    for (const action of container.querySelectorAll('[data-credential-submit]')) action.disabled=true;
  };
  function sync() {
    container.setAttribute('aria-busy', String(busy));
    refresh.disabled = busy || state.locked;
    // A configuration write owns its current form until it settles. Reads
    // can be retired when leaving the panel; writes must not be abandoned.
    back.disabled = saving || state.locked;
    document.querySelector('#configuration-attention-back').disabled = back.disabled;
    for (const control of container.querySelectorAll('[data-configuration-navigation]')) control.disabled = busy || state.locked;
    for (const update of updateCards) update();
    for (const form of forms) {
      form.fieldset.disabled = busy || state.locked;
      const edits = form.changes();
      form.updateDisclosure?.(edits);
      form.save.disabled = busy || stale || !form.canSave(edits) || !Object.keys(edits).length;
    }
  }
  function control(field) {
    const input = node(field.kind === 'list' ? 'textarea' : 'input');
    if (field.kind !== 'list') input.type = { boolean: 'checkbox', number: 'number' }[field.kind] || 'text';
    if (field.kind === 'number') { input.step = '1'; input.required = field.value != null; }
    if (field.kind === 'list') input.rows = 3;
    input.autocomplete = 'off';
    const read = () => {
      if (field.kind === 'boolean') return input.checked;
      if (field.kind === 'number') return input.value === '' ? null : input.valueAsNumber;
      if (field.kind === 'list') return input.value.split(/\r?\n/).map(line => line.trim()).filter(Boolean);
      return input.value;
    };
    let baselineValue = field.value, legacyRange = field.savedOutsideRange;
    const applyBounds = () => {
      if (field.kind !== 'number' || !Number.isSafeInteger(field.min) || !Number.isSafeInteger(field.max)) return;
      // Existing above-cap values remain readable and unchanged; an unrelated
      // valid edit must not be blocked by an untouched legacy number.
      const sameLegacy = legacyRange && equal(read(), baselineValue);
      if (sameLegacy) {
        input.removeAttribute('min');
        input.removeAttribute('max');
      } else {
        input.min = String(field.min);
        input.max = String(field.max);
      }
    };
    const write = (value) => {
      if (field.kind === 'boolean') input.checked = !!value;
      else input.value = field.kind === 'list' ? (value ?? []).join('\n') : (value ?? '');
      applyBounds();
    };
    write(field.value);
    input.addEventListener('input', applyBounds);
    const markSaved = () => {
      baselineValue = read();
      if (Number.isSafeInteger(baselineValue) && baselineValue >= field.min && baselineValue <= field.max) legacyRange = false;
      applyBounds();
    };
    return {key: field.key, input, read, write, help: field.help, markSaved};
  }
  // Access and service identity remain visible. Only known optional reply,
  // routing and formatting controls go under Advanced; new fields default
  // to Basic rather than silently hiding an unfamiliar configuration.
  const advancedConnectorFields = new Set([
    'nativeCommands','respondToMentions','respondToReplies','respondToImplicitTopicReplies',
    'respondToThreadReplies','respondToAllMessages','threadIsolation','triggerPatterns',
    'formatHtml',
  ]);
  const connectorFieldGroup = key => key.startsWith('attachments.') ? 'attachments'
    : advancedConnectorFields.has(key) ? 'advanced' : 'basic';
  function addForm(parent, key, fields, makeBody, canSave = () => true, saveLabel = 'Save changes', connectorGroups = false) {
    const element = node('form'), fieldset = node('fieldset');
    // Each form names what it saves; identical "Save changes" buttons are
    // indistinguishable in a screen-reader button list.
    const save = node('button', saveLabel);
    save.type = 'submit';
    save.className = 'primary configuration-save';
    const baseline = new Map(fields.map(f => [f.key, f.read()]));
    const changes = () => Object.fromEntries(fields.filter(f => !equal(f.read(), baseline.get(f.key))).map(f => [f.key, f.read()]));
    const result = node('p'); result.setAttribute('role', 'status');
    const form = {key, fields, baseline, changes, fieldset, save, result, canSave};
    const groups = new Map();
    if (connectorGroups) {
      const definitions = [
        ['basic','Basic settings','Connection, access and security.'],
        ['advanced','Advanced settings','Fine-tune replies, commands, threads and formatting.'],
        ['attachments','Attachments','Control permitted uploads and limits. The backend or transport may impose lower limits.'],
      ];
      const present = definitions.filter(([id]) => fields.some(f => connectorFieldGroup(f.key) === id));
      for (const [id,title,help] of present) {
        const section = node(id === 'basic' || present.length === 1 ? 'section' : 'details');
        section.className = 'configuration-settings-group';
        section.dataset.settingsGroup = id;
        const disclosure = section.tagName === 'DETAILS';
        const titleRow = node(disclosure ? 'summary' : 'h4',title);
        const pending = node('span');
        pending.className = 'configuration-group-pending';
        pending.hidden = true;
        pending.setAttribute('role','status');
        titleRow.append(pending);
        const body = node('div');
        body.className = 'configuration-group-fields';
        body.append(node('p',help));
        section.append(titleRow,body);
        if (disclosure) {
          section.open = connectorDisclosure.get(key)?.has(id) || false;
          section.addEventListener('toggle', () => {
            if (!section.isConnected) return;
            const open = connectorDisclosure.get(key) || new Set();
            if (section.open) open.add(id); else open.delete(id);
            connectorDisclosure.set(key,open);
          });
          // Native constraint validation must be able to focus an invalid
          // control even if an edited section was collapsed before Save.
          section.addEventListener('invalid', () => { section.open = true; }, true);
        }
        groups.set(id,{body,pending});
        fieldset.append(section);
      }
      form.updateDisclosure = edits => {
        for (const [id,{pending}] of groups) {
          const count = Object.keys(edits).filter(k => connectorFieldGroup(k) === id).length;
          const text = count ? `${count} unsaved ${count === 1 ? 'edit' : 'edits'}` : '';
          if (pending.textContent !== text) pending.textContent = text;
          pending.hidden = !count;
        }
      };
    }
    for (const [index,f] of fields.entries()) {
      const target = connectorGroups ? groups.get(connectorFieldGroup(f.key)).body : fieldset;
      const label = node('label');
      if (f.input.type === 'checkbox') label.className = 'configuration-check';
      label.append(node('span', f.label), f.input);
      if (f.input.tagName === 'TEXTAREA' || f.help) {
        const helpText = [f.input.tagName === 'TEXTAREA' ? 'One entry per line.' : '', f.help || ''].filter(Boolean).join(' ');
        const help = node('small', helpText);
        help.id = `configuration-help-${forms.length}-${index}`;
        f.input.setAttribute('aria-describedby', help.id);
        const field = node('div');
        field.className = 'configuration-field';
        field.append(label, help);
        target.append(field);
      } else {
        target.append(label);
      }
    }
    const actions = node('div');
    actions.className = 'configuration-actions';
    actions.append(save, result);
    if (connectorGroups) {
      const help = node('p','Save changes in all sections together. Saved settings take effect after a service restart.');
      actions.prepend(help);
    }
    fieldset.append(actions);
    element.append(fieldset);
    parent.append(element);
    forms.push(form);
    element.addEventListener('input', () => { result.textContent = ''; sync(); });
    element.addEventListener('change', sync);
    element.addEventListener('submit', async (event) => {
      event.preventDefault();
      const edits = changes();
      if (state.locked || busy || stale || !canSave(edits) || !Object.keys(edits).length || !element.reportValidity()) return;
      busy = saving = true;
      result.textContent = 'Saving…';
      sync();
      try {
        const next = await request('PATCH', {revision: model.revision, ...makeBody(edits)});
        if (state.locked) return;
        model = next;
        liveReceivedAt = performance.now();
        for (const f of fields) { baseline.set(f.key, f.read()); f.markSaved?.(); }
        retained.delete(key);
        result.textContent = 'Saved. Restart the service to apply.';
        statusText('Saved changes are waiting for a service restart.');
      } catch (error) {
        if (state.locked) return;
        if (error.httpStatus === 409) {
          stale = true;
          statusText('Reload configuration before saving. Your edits are retained.');
          result.textContent = 'The host configuration changed. Reload configuration and review your retained edits before saving.';
        } else {
          result.textContent = 'Could not save. Your edits are still here. Check the values or ask the host administrator.';
        }
      } finally {
        busy = saving = false;
        sync();
      }
    });
  }
  const summaries = {
    telegram: ['TG', 'Bot replies, topics, and native commands.'],
    matrix: ['MX', 'Rooms, threads, and message formatting.'],
    mattermost: ['MM', 'Team channels, mentions, and threads.'],
    web: ['WB', 'Attachments in this Workspace.'],
    slack: ['SL', 'Workspace channels and direct messages.'],
    discord: ['DC', 'Server channels and threads.'],
    whatsapp: ['WA', 'Messages from a paired account.'],
  };
  const collectDrafts = () => new Map(forms.map(form => [form.key, form.changes()])
    .filter(([, edits]) => Object.keys(edits).length));
  // Use the server's monotonic observation age plus elapsed browser time;
  // do not compare clocks. A cached green indicator must expire.
  function observedLive(connector) {
    const source = connector.liveStatus || {};
    const age = typeof source.ageSeconds === 'number'
      ? source.ageSeconds + Math.max(0, (performance.now()-liveReceivedAt)/1000) : undefined;
    const expired = source.state==='connected' && (age===undefined || age>120);
    return {...source, age, state:expired?'unverified':source.state,
      connectionVerified:!expired && source.connectionVerified===true};
  }
  async function refreshConnectorHealth() {
    if (!model || panel.hidden || document.hidden || state.locked || busy || liveRead) return;
    const captured = model;
    const read = liveRead = {};
    try {
      const snapshot = await api(endpoint+'/live-status');
      if (liveRead!==read || captured!==model || panel.hidden || state.locked || busy) return;
      // Status-only reads never change the saved manifest revision or a draft.
      // If it changed on the host, make the next write require explicit reload.
      if (snapshot.revision !== model.revision) {
        stale = true;
        statusText('Saved configuration changed. Reload before saving; your edits are retained.');
      }
      for (const agent of model.agents) {
        const current = snapshot.agents?.find(row=>row.id===agent.id);
        for (const connector of agent.connectors) {
          connector.liveStatus = current?.connectors?.find(row=>row.id===connector.id)?.liveStatus || {state:'unknown',connectionVerified:false};
        }
        if (agent.telegramLiveApply) {
          if (current?.telegramLiveApply) Object.assign(agent.telegramLiveApply,current.telegramLiveApply,{unavailable:false});
          else agent.telegramLiveApply.unavailable = true;
        }
      }
      liveReceivedAt = performance.now();
      liveFailures = 0;
      sync();
    } catch {
      if (liveRead!==read || captured!==model || panel.hidden || state.locked || busy) return;
      // One missed poll (a network blip or a restart) must not disable the
      // controls while an owner is typing; the last observation expires on its own.
      if (++liveFailures < 2) return;
      for (const agent of model.agents) {
        for (const connector of agent.connectors)
          connector.liveStatus={state:'unknown',connectionVerified:false};
        if (agent.telegramLiveApply) agent.telegramLiveApply.unavailable=true;
      }
      sync();
    } finally {
      if (liveRead===read) liveRead=undefined;
    }
  }
  function connectorStatus(connector) {
    if (connector.unavailable || !connector.fields?.length) return ['Unavailable', 'muted'];
    if (connector.id === 'web') return ['Built in', 'ready'];
    if (!connector.setupConfigured) return ['Needs setup', 'attention'];
    if (connector.usesPairing && !observedLive(connector).connectionVerified) return ['Pairing check', 'muted'];
    if (!stale && connector.credentialAuthentication === 'authenticated') return ['Authenticated', 'ready'];
    if (observedLive(connector).connectionVerified) return ['Configured · running', 'muted'];
    return ['Configured · unverified', 'muted'];
  }
  function connectionStatus(connector) {
    const live = observedLive(connector);
    const enabled = connector.fields?.find(field => field.key === 'enabled')?.value;
    const saved = connector.id === 'web' ? 'Built in' : enabled ? 'Enabled' : 'Off';
    const labels = {
      connected:'Connected', starting:'Connecting', reconnecting:'Reconnecting',
      degraded:'Degraded', awaiting_connection:'Awaiting connection / pairing',
      stopped:'Stopped', not_running:'Not running', not_checked:'Not checked',
      unverified:'Last connection check is stale', unknown:'Unknown',
      workspace_available:'Available',
    };
    return 'Saved: ' + saved + ' · Live: ' + (labels[live?.state] || 'Not checked') + (live.age===undefined ? '' : ' · Observed '+Math.floor(live.age)+'s ago');
  }
  function liveDetail(connector) {
    const live = observedLive(connector);
    const verified = live?.connectionVerified
      ? (connector.id === 'web' ? 'This signed-in Workspace is available. Model delivery is separate.' : 'The running transport acknowledged a connection. Message delivery is not verified by this status.')
      : 'A saved configuration is not proof that the running connection works.';
    return connectionStatus(connector) + '. ' + verified + ' Connection status refreshes while this panel is open.';
  }
  // Original service marks, bundled locally. See docs/CONNECTOR-LOGOS.md.
  const connectorLogos = Object.freeze({
    slack: 'data:image/png;base64,iVBORw0KGgoAAAANSUhEUgAAACMAAAAiCAMAAADiW5DOAAABDlBMVEUAAAD/xgD/swD/xgD/wgDgCnDrCmxIt1hDtFrjB2o+ulrkB2tEu13mBmr5wQbkBWdCuFdBtFr6vwUAsv8Asf8AtP8Asv8As/8AtP9AuFb7vwTnB23/vgMAsv//wANBtVdBtVnmBmwAs//8wQMAtP8As//jBWsAs//jB2xDtVf6wAUAsv/lBmnmBmxDt1nmB2vkB2pBt1gAtP/9wgNCt1n8wAP8wANCtlgAs/8AtP8Atf8Atv8At/8AuP9BtlhBt1hCuFlCuVlCuVpCulpDu1pDvFtEvVxEvlzjBmrkBmrkBmvlBmvnBmzoBmzqBm3rBm7tBm/8wAP9wQP/wgP/wwP/xAP/xQP/xgP/xwP/yAN1pSH6AAAAOHRSTlMACQoSFRkaICIkJSYpKS0vMjM4PD5BQkNERERLS0xNT1ZaXmJjZWZsbW9xfn6Cio2OkZaam6qutiE9PJgAAAEnSURBVDjLrdBnV8MgFAbg1733qHvvvSWNiaMOqq2WVq3+/z8i3EgCiuegx/fLvQeehAtAlqGIRcOqmSvEN51wZZSp5ID1WKXbZUIyIUAkvnYZlkSb2GUCD7PpYXDgYXT+aHIhS5NfsMzReXzVL+sIs7JkmFOq7UBkm7xhknqbPl2ab+YCOLNJoLcKurkDxmyzDOzT1rg2bXLo6cD4y6q66Y48YPbzgpcD+MesFbmMbHZl2VMrxyJLdUouzHOemC2q28CJsDIIlLW5p1oEbCLeAK5N2nwxNeBJf56aqm3qQAftrBhm0TYNcuiuR16ehGEw82JM02S+QWZ+zq8MnXHoYcSGh3n2MMJlSkRK+g3rLtNHpgeYINPsHLq18lBpUU3ve+21MVv/AMnhmxQ0lrxLAAAAAElFTkSuQmCC',
    discord: 'data:image/svg+xml;base64,PHN2ZyB3aWR0aD0iNjUiIGhlaWdodD0iNDgiIHZpZXdCb3g9IjAgMCA2NSA0OCIgZmlsbD0ibm9uZSIgeG1sbnM9Imh0dHA6Ly93d3cudzMub3JnLzIwMDAvc3ZnIj4KPHBhdGggZD0iTTQxLjIzNTEgMEM0MC42MTY0IDEuMDk4NjYgNDAuMDYwNyAyLjIzNTIgMzkuNTU1NiAzLjM5N0MzNC43NTY5IDIuNjc3MTkgMjkuODY5NyAyLjY3NzE5IDI1LjA1ODQgMy4zOTdDMjQuNTY1OCAyLjIzNTIgMjMuOTk3NiAxLjA5ODY2IDIzLjM3ODggMEMxOC44NzA1IDAuNzcwMzI0IDE0LjQ3NTkgMi4xMjE1NSAxMC4zMDg1IDQuMDI4NDFDMi4wNDk2NyAxNi4yNjUyIC0wLjE4NTUzMSAyOC4xODYzIDAuOTI1NzU1IDM5Ljk0MzJDNS43NjIzOCA0My41MTcgMTEuMTc5OSA0Ni4yNDQ3IDE2Ljk1MSA0Ny45ODc0QzE4LjI1MTcgNDYuMjQ0NyAxOS40MDA5IDQ0LjM4ODMgMjAuMzg1OSA0Mi40NTYyQzE4LjUxNjkgNDEuNzYxNiAxNi43MTExIDQwLjg5MDMgMTQuOTgxIDM5Ljg4QzE1LjQzNTYgMzkuNTUxNyAxNS44Nzc2IDM5LjIxMDcgMTYuMzA3IDM4Ljg4MjRDMjYuNDQ3NSA0My42NTU5IDM4LjE5MTcgNDMuNjU1OSA0OC4zNDQ5IDM4Ljg4MjRDNDguNzc0MiAzOS4yMzYgNDkuMjE2MiAzOS41NzcgNDkuNjcwOCAzOS44OEM0Ny45NDA4IDQwLjkwMjkgNDYuMTM0OSA0MS43NjE2IDQ0LjI1MzMgNDIuNDY4OEM0NS4yMzgzIDQ0LjQwMDkgNDYuMzg3NSA0Ni4yNTczIDQ3LjY4ODIgNDhDNTMuNDU5MyA0Ni4yNTczIDU4Ljg3NjggNDMuNTQyMiA2My43MTM0IDM5Ljk2ODRDNjUuMDI2OCAyNi4zMjk5IDYxLjQ2NTYgMTQuNTA5OSA1NC4zMDU0IDQuMDQxMDRDNTAuMTUwNyAyLjEzNDE4IDQ1Ljc1NjEgMC43ODI5NTIgNDEuMjQ3OCAwLjAyNTI1NjVMNDEuMjM1MSAwWk0yMS44MDAzIDMyLjcwNzJDMTguNjgxMSAzMi43MDcyIDE2LjA5MjMgMjkuODc4NSAxNi4wOTIzIDI2LjM4MDRDMTYuMDkyMyAyMi44ODI0IDE4LjU4MDEgMjAuMDQxIDIxLjc4NzYgMjAuMDQxQzI0Ljk5NTIgMjAuMDQxIDI3LjU0NjEgMjIuODk1IDI3LjQ5NTYgMjYuMzgwNEMyNy40NDUxIDI5Ljg2NTggMjQuOTgyNiAzMi43MDcyIDIxLjgwMDMgMzIuNzA3MlpNNDIuODM4OSAzMi43MDcyQzM5LjcwNzEgMzIuNzA3MiAzNy4xNDM2IDI5Ljg3ODUgMzcuMTQzNiAyNi4zODA0QzM3LjE0MzYgMjIuODgyNCAzOS42MzE0IDIwLjA0MSA0Mi44Mzg5IDIwLjA0MUM0Ni4wNDY1IDIwLjA0MSA0OC41ODQ4IDIyLjg5NSA0OC41MzQzIDI2LjM4MDRDNDguNDgzOCAyOS44NjU4IDQ2LjAyMTMgMzIuNzA3MiA0Mi44Mzg5IDMyLjcwNzJaIiBmaWxsPSIjNTg2NUYyIi8+Cjwvc3ZnPgo=',
    telegram: 'data:image/svg+xml;base64,PD94bWwgdmVyc2lvbj0iMS4wIiBlbmNvZGluZz0iVVRGLTgiPz4KPHN2ZyB3aWR0aD0iMTAwMHB4IiBoZWlnaHQ9IjEwMDBweCIgdmlld0JveD0iMCAwIDEwMDAgMTAwMCIgdmVyc2lvbj0iMS4xIiB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHhtbG5zOnhsaW5rPSJodHRwOi8vd3d3LnczLm9yZy8xOTk5L3hsaW5rIj4KICAgIDwhLS0gR2VuZXJhdG9yOiBTa2V0Y2ggNTMuMiAoNzI2NDMpIC0gaHR0cHM6Ly9za2V0Y2hhcHAuY29tIC0tPgogICAgPHRpdGxlPkFydGJvYXJkPC90aXRsZT4KICAgIDxkZXNjPkNyZWF0ZWQgd2l0aCBTa2V0Y2guPC9kZXNjPgogICAgPGRlZnM+CiAgICAgICAgPGxpbmVhckdyYWRpZW50IHgxPSI1MCUiIHkxPSIwJSIgeDI9IjUwJSIgeTI9Ijk5LjI1ODM0MDQlIiBpZD0ibGluZWFyR3JhZGllbnQtMSI+CiAgICAgICAgICAgIDxzdG9wIHN0b3AtY29sb3I9IiMyQUFCRUUiIG9mZnNldD0iMCUiPjwvc3RvcD4KICAgICAgICAgICAgPHN0b3Agc3RvcC1jb2xvcj0iIzIyOUVEOSIgb2Zmc2V0PSIxMDAlIj48L3N0b3A+CiAgICAgICAgPC9saW5lYXJHcmFkaWVudD4KICAgIDwvZGVmcz4KICAgIDxnIGlkPSJBcnRib2FyZCIgc3Ryb2tlPSJub25lIiBzdHJva2Utd2lkdGg9IjEiIGZpbGw9Im5vbmUiIGZpbGwtcnVsZT0iZXZlbm9kZCI+CiAgICAgICAgPGNpcmNsZSBpZD0iT3ZhbCIgZmlsbD0idXJsKCNsaW5lYXJHcmFkaWVudC0xKSIgY3g9IjUwMCIgY3k9IjUwMCIgcj0iNTAwIj48L2NpcmNsZT4KICAgICAgICA8cGF0aCBkPSJNMjI2LjMyODQxOSw0OTQuNzIyMDY5IEMzNzIuMDg4NTczLDQzMS4yMTY2ODUgNDY5LjI4NDgzOSwzODkuMzUwMDQ5IDUxNy45MTcyMTYsMzY5LjEyMjE2MSBDNjU2Ljc3MjUzNSwzMTEuMzY3NDMgNjg1LjYyNTQ4MSwzMDEuMzM0ODE1IDcwNC40MzE0MjcsMzAxLjAwMzUzMiBDNzA4LjU2NzYyMSwzMDAuOTMwNjcgNzE3LjgxNTgzOSwzMDEuOTU1NzQzIDcyMy44MDY0NDYsMzA2LjgxNjcwNyBDNzI4Ljg2NDc5NywzMTAuOTIxMjEgNzMwLjI1NjU1MiwzMTYuNDY1ODEgNzMwLjkyMjU1MSwzMjAuMzU3MzI5IEM3MzEuNTg4NTUxLDMyNC4yNDg4NDggNzMyLjQxNzg3OSwzMzMuMTEzODI4IDczMS43NTg2MjYsMzQwLjA0MDY2NiBDNzI0LjIzNDAwNyw0MTkuMTAyNDg2IDY5MS42NzUxMDQsNjEwLjk2NDY3NCA2NzUuMTEwOTgyLDY5OS41MTUyNjcgQzY2OC4xMDIwOCw3MzYuOTg0MzQyIDY1NC4zMDEzMzYsNzQ5LjU0NzUzMiA2NDAuOTQwNjE4LDc1MC43NzcwMDYgQzYxMS45MDQ2ODQsNzUzLjQ0ODkzOCA1ODkuODU2MTE1LDczMS41ODgwMzUgNTYxLjczMzM5Myw3MTMuMTUzMjM3IEM1MTcuNzI2ODg2LDY4NC4zMDY0MTYgNDkyLjg2NjAwOSw2NjYuMzQ5MTgxIDQ1MC4xNTAwNzQsNjM4LjIwMDAxMyBDNDAwLjc4NDQyLDYwNS42Njg3OCA0MzIuNzg2MTE5LDU4Ny43ODkwNDggNDYwLjkxOTQ2Miw1NTguNTY4NTYzIEM0NjguMjgyMDkxLDU1MC45MjE0MjMgNTk2LjIxNTA4LDQzNC41NTY0NzkgNTk4LjY5MTIyNyw0MjQuMDAwMzU1IEM1OTkuMDAwOTEsNDIyLjY4MDEzNSA1OTkuMjg4MzEyLDQxNy43NTg5ODEgNTk2LjM2NDc0LDQxNS4xNjA0MzEgQzU5My40NDExNjgsNDEyLjU2MTg4MSA1ODkuMTI2MjI5LDQxMy40NTA0ODQgNTg2LjAxMjQ0OCw0MTQuMTU3MTk4IEM1ODEuNTk4NzU4LDQxNS4xNTg5NDMgNTExLjI5Nzc5Myw0NjEuNjI1Mjc0IDM3NS4xMDk1NTMsNTUzLjU1NjE4OSBDMzU1LjE1NDg1OCw1NjcuMjU4NjIzIDMzNy4wODA1MTUsNTczLjkzNDkwOCAzMjAuODg2NTI0LDU3My41ODUwNDYgQzMwMy4wMzM5NDgsNTczLjE5OTM1MSAyNjguNjkyNzU0LDU2My40OTA5MjggMjQzLjE2MzYwNiw1NTUuMTkyNDA4IEMyMTEuODUxMDY3LDU0NS4wMTM5MzYgMTg2Ljk2NDQ4NCw1MzkuNjMyNTA0IDE4OS4xMzE1NDcsNTIyLjM0NjMwOSBDMTkwLjI2MDI4Nyw1MTMuMzQyNTg5IDIwMi42NTkyNDQsNTA0LjEzNDUwOSAyMjYuMzI4NDE5LDQ5NC43MjIwNjkgWiIgaWQ9IlBhdGgtMyIgZmlsbD0iI0ZGRkZGRiI+PC9wYXRoPgogICAgPC9nPgo8L3N2Zz4=',
    mattermost: 'data:image/svg+xml;base64,PHN2ZyB4bWxucz0iaHR0cDovL3d3dy53My5vcmcvMjAwMC9zdmciIHZpZXdCb3g9IjAgMCAzMiAzMiIgZmlsbD0ibm9uZSI+CiAgPCEtLSBSb3lhbCBkaXNjIHNvIHRoZSBtYXJrIHN0YXlzIHZpc2libGUgb24gZGFyayBicm93c2VyIGNocm9tZSAoc2l6ZXM9ImFueSIgU1ZHKS4gLS0+CiAgPGNpcmNsZQogICAgY3g9IjE2IgogICAgY3k9IjE2IgogICAgcj0iMTYiCiAgICBmaWxsPSIjMWM1OGQ5IgogIC8+CiAgPGcKICAgIHRyYW5zZm9ybT0idHJhbnNsYXRlKDQgNCkiCiAgICBmaWxsPSIjZmZmIgogICAgZmlsbC1ydWxlPSJldmVub2RkIgogICAgY2xpcC1ydWxlPSJldmVub2RkIgogID4KICAgIDxwYXRoCiAgICAgIGQ9Ik0xOS4wMzk5IDIuMjkwMzVMMTkuMTY2MSA0LjgzNzRDMjEuMjI5NyA3LjExODYgMjIuMDQ0MiAxMC4zNDkzIDIxLjAxNyAxMy4zODU2QzE5LjQ4MzYgMTcuOTE4MiAxNC40MjcyIDIwLjMwMDggOS43MjMzMyAxOC43MDc0QzUuMDE5NDIgMTcuMTE0IDIuNDQ5MjMgMTIuMTQ4IDMuOTgyNjQgNy42MTU0MkM1LjAxMzI5IDQuNTY4OTYgNy42MzU0OCAyLjQ5Mzc1IDEwLjY3MjQgMS45NDQyNkwxMi4zMTMyIDAuMDA0MzU5MTJDNy4xOTQwMyAtMC4xMzQzMTEgMi4zNjQzNSAzLjA0NTI0IDAuNjM2MzIyIDguMTUzMDVDLTEuNDg2ODcgMTQuNDI4OSAxLjg3NjMxIDIxLjIzODcgOC4xNDgyIDIzLjM2MzNDMTQuNDIwMSAyNS40ODc4IDIxLjIyNTYgMjIuMTIyNSAyMy4zNDg4IDE1Ljg0NjdDMjUuMDc0MSAxMC43NDcgMjMuMTc2NyA1LjI5NDgyIDE5LjAzOTkgMi4yOTAzNVoiCiAgICAvPgogICAgPHBhdGgKICAgICAgZD0iTTE2LjA5OTYgOS44MDU4NkwxNi4wMTI3IDYuMjQ1MTZMMTUuOTQzIDQuMTk2MjNMMTUuODk1OCAyLjQyMTE4QzE1Ljg5NTggMi40MjExOCAxNS45MDU3IDEuNTY1MjUgMTUuODc1OCAxLjM2NDExQzE1Ljg2OTUgMS4zMjE3NSAxNS44NTYyIDEuMjg3MzIgMTUuODQwNCAxLjI1NzI3QzE1LjgzODUgMS4yNTMwMiAxNS44MzY2IDEuMjQ4ODQgMTUuODM0NCAxLjI0NDY5QzE1LjgzMjIgMS4yNDA4NiAxNS44Mjk5IDEuMjM3MzEgMTUuODI3NiAxLjIzMzY3QzE1Ljc5NDggMS4xNzcxOCAxNS43NDMyIDEuMTMxMjggMTUuNjc2NSAxLjEwODY5QzE1LjYwODIgMS4wODU1NyAxNS41Mzc2IDEuMDkxMjUgMTUuNDc2MyAxLjExNzc3QzE1LjQ3NSAxLjExODI1IDE1LjQ3MzggMS4xMTg3IDE1LjQ3MjUgMS4xMTkyMUMxNS40NjUyIDEuMTIyNDggMTUuNDU4MiAxLjEyNjE4IDE1LjQ1MTMgMS4xMzAwN0MxNS40MjIyIDEuMTQ0MjIgMTUuMzkyNiAxLjE2MjU2IDE1LjM2MzcgMS4xOTA2NEMxNS4yMTc5IDEuMzMyMjQgMTQuNzA2MSAyLjAxODE3IDE0LjcwNjEgMi4wMTgxN0wxMy41OTExIDMuMzk5NTVMMTIuMjkxOSA0Ljk4NDc4TDEwLjA2MTMgNy43NjA0N0MxMC4wNjEzIDcuNzYwNDcgOS4wMzc3NiA5LjAzODc2IDkuMjYzOTQgMTAuNjEyMkM5LjQ5MDEzIDEyLjE4NTcgMTAuNjU5MiAxMi45NTIyIDExLjU2NjEgMTMuMjU5NEMxMi40NzMgMTMuNTY2NiAxMy44NjcgMTMuNjY4MyAxNS4wMDE5IDEyLjU1NTlDMTYuMTM2NyAxMS40NDM1IDE2LjA5OTYgOS44MDU4NiAxNi4wOTk2IDkuODA1ODZaIgogICAgLz4KICA8L2c+Cjwvc3ZnPgo=',
    matrix: 'data:image/svg+xml;base64,PD94bWwgdmVyc2lvbj0iMS4wIiBlbmNvZGluZz0idXRmLTgiPz4KPCEtLSBHZW5lcmF0b3I6IEFkb2JlIElsbHVzdHJhdG9yIDE5LjEuMCwgU1ZHIEV4cG9ydCBQbHVnLUluIC4gU1ZHIFZlcnNpb246IDYuMDAgQnVpbGQgMCkgIC0tPgo8c3ZnIHZlcnNpb249IjEuMSIgaWQ9IkxheWVyXzEiIHhtbG5zPSJodHRwOi8vd3d3LnczLm9yZy8yMDAwL3N2ZyIgeG1sbnM6eGxpbms9Imh0dHA6Ly93d3cudzMub3JnLzE5OTkveGxpbmsiIHg9IjBweCIgeT0iMHB4IgoJIHZpZXdCb3g9IjAgMCA1MjAgNTIwIiBzdHlsZT0iZW5hYmxlLWJhY2tncm91bmQ6bmV3IDAgMCA1MjAgNTIwOyIgeG1sOnNwYWNlPSJwcmVzZXJ2ZSI+CjxwYXRoIGQ9Ik0xMy43LDExLjl2NDk2LjJoMzUuN1Y1MjBIMFYwaDQ5LjR2MTEuOUgxMy43eiIvPgo8cGF0aCBkPSJNMTY2LjMsMTY5LjJ2MjUuMWgwLjdjNi43LTkuNiwxNC44LTE3LDI0LjItMjIuMmM5LjQtNS4zLDIwLjMtNy45LDMyLjUtNy45YzExLjcsMCwyMi40LDIuMywzMi4xLDYuOAoJYzkuNyw0LjUsMTcsMTIuNiwyMi4xLDI0YzUuNS04LjEsMTMtMTUuMywyMi40LTIxLjVjOS40LTYuMiwyMC42LTkuMywzMy41LTkuM2M5LjgsMCwxOC45LDEuMiwyNy4zLDMuNmM4LjQsMi40LDE1LjUsNi4yLDIxLjUsMTEuNQoJYzYsNS4zLDEwLjYsMTIuMSwxNCwyMC42YzMuMyw4LjUsNSwxOC43LDUsMzAuN3YxMjQuMWgtNTAuOVYyNDkuNmMwLTYuMi0wLjItMTIuMS0wLjctMTcuNmMtMC41LTUuNS0xLjgtMTAuMy0zLjktMTQuMwoJYy0yLjItNC4xLTUuMy03LjMtOS41LTkuN2MtNC4yLTIuNC05LjktMy42LTE3LTMuNmMtNy4yLDAtMTMsMS40LTE3LjQsNC4xYy00LjQsMi44LTcuOSw2LjMtMTAuNCwxMC44Yy0yLjUsNC40LTQuMiw5LjQtNSwxNS4xCgljLTAuOCw1LjYtMS4zLDExLjMtMS4zLDE3djEwMy4zaC01MC45di0xMDRjMC01LjUtMC4xLTEwLjktMC40LTE2LjNjLTAuMi01LjQtMS4zLTEwLjMtMy4xLTE0LjljLTEuOC00LjUtNC44LTguMi05LTEwLjkKCWMtNC4yLTIuNy0xMC4zLTQuMS0xOC41LTQuMWMtMi40LDAtNS42LDAuNS05LjUsMS42Yy0zLjksMS4xLTcuOCwzLjEtMTEuNSw2LjFjLTMuNywzLTYuOSw3LjMtOS41LDEyLjljLTIuNiw1LjYtMy45LDEzLTMuOSwyMi4xCgl2MTA3LjZoLTUwLjlWMTY5LjJIMTY2LjN6Ii8+CjxwYXRoIGQ9Ik01MDYuMyw1MDguMVYxMS45aC0zNS43VjBINTIwdjUyMGgtNDkuNHYtMTEuOUg1MDYuM3oiLz4KPC9zdmc+Cg==',
  });
  function connectorMark(id) {
    const logo = Object.hasOwn(connectorLogos, id) ? connectorLogos[id] : undefined;
    const mark = node('span', logo ? undefined : summaries[id]?.[0] || '•');
    mark.className = 'connector-mark';
    if (logo) {
      const img = node('img');
      img.alt = '';
      img.src = logo;
      mark.append(img);
      mark.classList.add('connector-logo');
    }
    mark.dataset.connector = id;
    mark.setAttribute('aria-hidden', 'true');
    return mark;
  }
  function connectorAttribution() {
    const note = node('p', 'Service marks identify integrations only; no endorsement is implied. Mattermost is a trademark of Mattermost, Inc. Matrix mark: ');
    note.className = 'connector-attribution';
    const link = node('a', 'The Matrix.org Foundation');
    link.href = 'https://matrix.org/';
    link.target = '_blank';
    link.rel = 'noopener noreferrer';
    note.append(link, '.');
    return note;
  }
  function credentialAuthenticationLabel(status) {
    return ({
      missing:'Not configured',
      not_verified:'Saved settings are unverified',
      invalid_or_unreachable:'Authentication failed or service unreachable',
      authenticated:'Authenticated · saved credential verified',
      authenticated_webhook_conflict:'Credential authenticated, but a webhook prevents polling',
      bot_authenticated_app_pending:'Bot token authenticated; app-level token checked on Socket Mode startup',
    })[status] || 'Not configured';
  }
  function credentialCanEnable(status) {
    return ['authenticated','bot_authenticated_app_pending'].includes(status);
  }
  const credentialHelp = {
    telegram:'Create a dedicated bot with BotFather and obtain its bot token.',
    slack:'Create a Slack app, install it in your workspace, enable Socket Mode, and obtain its bot token and app-level token with connections:write.',
    discord:'Create a Discord application bot, enable Message Content intent, and invite the bot to the intended channel.',
    matrix:'Use a dedicated Matrix account on the host-approved homeserver and obtain its access token.',
    mattermost:'Create a bot account on the host-approved Mattermost server and obtain its token.',
  };
  function addCredentialSetup(agent, connector, card) {
    if (!connector.credentialSetupEnrolled) return;
    const section = node('section');
    section.className = 'connector-credential-setup';
    if (!connector.credentialSetupAllowed) {
      const enabled=connector.fields?.some(field=>field.key==='enabled'&&field.value);
      section.append(node('h4','Connect your account'),
        node('p',enabled
          ? 'The connector is enabled. Disable it and restart before staging a new credential. Use the dedicated live rotation flow where supported.'
          : ['matrix','mattermost'].includes(connector.id)
          ? 'The host must explicitly enroll a reviewed server URL before credential entry is available. Use local workspace configure, then restart. A default or unreviewed destination is not used.'
          : 'The running host has not admitted credential entry for this connection, or its credentials are managed by the host. Use local workspace configure.'));
      card.append(section);
      return;
    }
    section.append(node('h4','Connect your account'),
      node('p',credentialHelp[connector.id] || 'Use a dedicated account for this connection.'),
      node('p','Keep the app disabled until you have a successful Workspace reply. Set the allowed users, enter the app credentials, and check authentication before enabling. Saved credentials are never displayed again. Authentication does not start the connection or prove message delivery.'));
    const current = () => model.agents.find(a=>a.id===agent.id)?.connectors.find(c=>c.id===connector.id);
    if (!model.credentialOwnerSession) {
      section.append(node('p','Sign in using the normal owner username and password to enter app credentials. If no owner account exists, stop Messaging and have the host issue a one-time enrollment code before restarting. Integration access keys cannot write credentials.'));
      card.append(section);
      return;
    }
    const form = node('form');
    const fieldset = node('fieldset');
    const secrets = new Map();
    for (const requirement of connector.credentialRequirements) {
      const label = node('label');
      const input = node('input');
      input.type='password';
      input.autocomplete='off';
      input.maxLength=4096;
      input.required=true;
      input.dataset.connectorSecret='';
      label.append(node('span',requirement.label),input);
      secrets.set(requirement.key,input);
      fieldset.append(label);
    }
    const actions = node('div');
    actions.className='configuration-actions';
    const save = node('button','Save credentials');
    save.type='submit';
    save.className='primary';
    save.dataset.credentialSubmit='';
    const test = node('button','Check saved authentication');
    test.type='button';
    test.dataset.configurationNavigation='';
    const authentication = node('p');
    authentication.setAttribute('role','status');
    authentication.className='connector-authentication';
    actions.append(save,test,authentication);
    fieldset.append(actions);
    form.append(fieldset);
    section.append(form);
    card.append(section);
    let verifying=false;
    function syncCredential() {
      const item=current();
      const blocked=busy||stale||state.locked||!model.credentialOwnerSession||!item?.credentialSetupAllowed;
      fieldset.disabled=blocked;
      save.disabled=blocked||[...secrets.values()].some(input=>!input.value);
      test.disabled=blocked||!item?.credentialConfigured;
      const status=stale?'not_verified':item?.credentialAuthentication;
      const text=verifying?'Verifying saved credentials…':!item?.credentialConfigured?'Not configured':credentialAuthenticationLabel(status);
      if(authentication.textContent!==text)authentication.textContent=text;
      authentication.dataset.tone=!verifying&&!stale&&status==='authenticated'?'ready':'muted';
    }
    updateCards.push(syncCredential);
    form.addEventListener('input',syncCredential);
    form.addEventListener('submit',async event=>{
      event.preventDefault();
      if(save.disabled||!form.reportValidity())return;
      const values=Object.fromEntries([...secrets].map(([key,input])=>[key,input.value]));
      // Never keep credential values in retained settings drafts or retry them automatically.
      for(const input of secrets.values())input.value='';
      busy=saving=true;
      statusText('Saving credential fields to the private host…');
      sync();
      try{
        const next=await api(endpoint+'/stage-credentials','POST',{agent:agent.id,connector:connector.id,revision:model.revision,values});
        if(state.locked)return;
        const drafts=captureDrafts();
        model=next;
        liveReceivedAt=performance.now();
        render(drafts);
        statusText('Credentials saved. Check authentication while the app is off, then enable it after a successful Workspace reply.');
      }catch(error){
        if(state.locked)return;
        if(error.httpStatus===409)stale=true;
        statusText('Credential save was not confirmed. Reload configuration before entering credentials again.');
      }finally{
        busy=saving=false;
        sync();
      }
    });
    test.addEventListener('click',async()=>{
      if(test.disabled)return;
      busy=saving=verifying=true;
      sync();
      try{
        const checked=await api(endpoint+'/test-credentials','POST',{agent:agent.id,connector:connector.id,revision:model.revision});
        if(state.locked)return;
        current().credentialAuthentication=checked.status;
      }catch(error){
        if(state.locked)return;
        if(error.httpStatus===409)stale=true;
        if(current())current().credentialAuthentication='invalid_or_unreachable';
      }finally{
        busy=saving=verifying=false;
        sync();
      }
    });
  }
  function addConnectorCards(agent, parent) {
    const cards = node('div');
    cards.className = 'connector-grid';
    for (const connector of agent.connectors) {
      const card = node('article');
      card.className = 'panel connector-card';
      const top = node('div');
      top.className = 'connector-card-top';
      const chip = node('span');
      chip.className = 'connector-chip';
      top.append(connectorMark(connector.id), chip);
      const label = connectorLabels.get(connector.id) || connector.id;
      const live = node('p');
      live.className = 'connector-live-status';
      card.append(top, node('h4', label), node('p', summaries[connector.id]?.[1] || 'Chat connector.'), live);
      if (!connector.unavailable && connector.fields?.length) {
        const edit = node('button', 'Configure');
        edit.type = 'button';
        edit.dataset.configurationNavigation = '';
        edit.setAttribute('aria-label', 'Configure ' + label);
        edit.addEventListener('click', () => {
          selectedConnector = connector.id;
          render(captureDrafts());
          container.querySelector('#connector-title')?.focus();
          window.scrollTo(0, 0);
        });
        card.append(edit);
      }
      updateCards.push(() => {
        const current = model.agents.find(a => a.id === agent.id)?.connectors.find(c => c.id === connector.id) || connector;
        const [text, tone] = connectorStatus(current);
        chip.textContent = text;
        chip.dataset.tone = tone;
        live.textContent = connectionStatus(current);
        const observed = observedLive(current);
        live.dataset.tone = observed.connectionVerified ? 'ready' : ['degraded','reconnecting','unverified'].includes(observed.state) ? 'attention' : 'muted';
      });
      cards.append(card);
    }
    parent.append(cards, connectorAttribution());
  }
  function addAgentDirectory(agent, parent) {
    const directory = agent.directory;
    const section = node('section');
    section.className = 'panel configuration-card configuration-backend';
    const title = node('h3','Agent directory');
    title.id = 'setup-directory-title';
    title.tabIndex = -1;
    section.append(title,node('p','Choose a host-approved working directory. Changes apply after a service restart. Backend overrides still take precedence. Restore the previous directory if an existing chat cannot resume.'));
    if (!directory) {
      section.append(node('p','The current working directory is host-managed. Newly prepared local workspaces use a dedicated files directory unless the native backend has its own reviewed working directory. Ask the host to enroll additional directory choices; this page does not browse the host filesystem.'));
      parent.append(section);
      return;
    }
    const kinds = new Map([
      ['soulsteads', 'Soulsteads Agent Home'], ['hermes', 'Hermes profile'],
      ['openclaw', 'OpenClaw'], ['custom', 'Custom'], ['unconfirmed', 'Unconfirmed'],
    ]);
    if (directory.selected === null) {
      section.append(node('p', 'Ask the host to make the current directory available as a choice before changing it here.'));
      parent.append(section);
      return;
    }
    const picker = node('select');
    const fallback = node('option', 'Messaging default');
    fallback.value = '@default';
    picker.append(fallback);
    const choices = new Map(directory.choices.map(choice => [choice.id, choice]));
    for (const choice of choices.values()) {
      const option = node('option', choice.id + (choice.available ? '' : ' (host setup required)'));
      option.value = choice.id;
      option.disabled = !choice.available;
      picker.append(option);
    }
    picker.value = directory.selected ?? '';
    const detection = node('p');
    detection.setAttribute('role', 'status');
    section.append(detection);
    const confirmation = {...control({key: 'confirmed', kind: 'boolean', value: false}), label: 'Use this directory without a confirmed type'};
    // A confirmation applies only to the currently displayed choice, not a retained draft.
    confirmation.write = () => { confirmation.input.checked = false; };
    const choice = () => choices.get(picker.value);
    picker.addEventListener('input', () => { confirmation.input.checked = false; });
    addForm(section, JSON.stringify([agent.id, 'directory']), [{
      key: 'choice', label: 'Agent directory', input: picker, read: () => picker.value,
      write: value => { if ([...picker.options].some(o => o.value === value && !o.disabled)) picker.value = value; },
    }, confirmation], () => ({kind: 'agentDirectory', agent: agent.id, choice: picker.value, confirmed: confirmation.read()}),
    edits => Object.hasOwn(edits, 'choice') && (picker.value === '@default'
      || (choice()?.available && (choice().type !== 'unconfirmed' || confirmation.read()))),
    'Save agent directory for ' + agent.id);
    updateCards.push(() => {
      confirmation.input.closest('label').hidden = choice()?.type !== 'unconfirmed' || !choice().available;
      const label = kinds.get(choice()?.type);
      detection.textContent = label ? `Detected: ${label}` : choice() ? 'Directory unavailable. Check the host enrollment.' : '';
      if (label && !choice().available) detection.textContent += '. A usable working directory must be approved on the host.';
    });
    parent.append(section);
  }
  // The first-run guide navigates the existing authenticated, revision-checked
  // editor. It neither grants new host authority nor starts a backend.
  function addSetupGuide(agent, parent) {
    const section = node('section');
    section.className = 'panel configuration-card configuration-guide';
    section.setAttribute('aria-labelledby','setup-guide-title');
    const title = node('h3','Set up this agent');
    title.id = 'setup-guide-title';
    section.append(title,node('p','Choose the backend, model and working directory. Get a successful reply in this Workspace, then enable optional chat apps. Browser chat is built in.'));
    const steps = node('ol');
    steps.className = 'configuration-steps';
    const step = (label, action, activate) => {
      const item = node('li');
      const name = node('h4',label);
      const detail = node('p');
      const button = node('button',action);
      button.type = 'button';
      button.dataset.configurationNavigation = '';
      button.addEventListener('click',activate);
      item.append(name,detail,button);
      steps.append(item);
      return {detail,button};
    };
    const focusSection = id => {
      const target = document.getElementById(id);
      target?.focus();
      target?.scrollIntoView({block:'start'});
    };
    const backend = step('Choose a backend','Review backend',() => focusSection('setup-backend-title'));
    const profile = step('Review model and endpoint','Review model and endpoint',() => {
      const current = model.agents.find(a => a.id === agent.id);
      if (!current) return;
      if (selectedProfile !== current.defaultBackend && current.backends.some(b => b.id === current.defaultBackend && b.available)) {
        const drafts = captureDrafts();
        selectedProfile = current.defaultBackend;
        render(drafts);
      }
      focusSection('setup-profile-title');
    });
    const directory = step('Choose working directory','Review directory',() => focusSection('setup-directory-title'));
    const finish = step('Get your first Workspace reply','Return to chat',() => back.click());
    const connectors = step('Enable chat apps after your first reply (optional)','Choose chat apps',() => focusSection('setup-connectors-title'));
    section.append(steps);
    parent.append(section);
    updateCards.push(() => {
      const current = model.agents.find(a => a.id === agent.id);
      if (!current) return;
      const chosen = current.backends.find(b => b.id === current.defaultBackend);
      const describe = (node, text) => { if (node.textContent !== text) node.textContent = text; };
      describe(backend.detail, chosen?.available
        ? chosen.harnessGenerated && !stale && chosen.modelReplyVerifiedThisRun
          ? chosen.label + ' is configured. A Workspace reply succeeded this run.'
          : chosen.label + ' is configured. Account and model availability are not verified.'
        : 'No usable saved backend. Install and configure the backend on the Messaging host first.');
      const provider = chosen?.harnessProvider;
      const preset = provider?.presets.find(p => p.id === provider.selected);
      if (!chosen?.available) {
        describe(profile.detail,'Choose a usable backend first.');
      } else if (preset) {
        describe(profile.detail,'Saved preset: ' + preset.id + ' · ' + preset.model + '. The endpoint is not contacted here.');
      } else if (chosen.harnessGenerated) {
        describe(profile.detail,'Saved native model: ' + chosen.harnessGenerated.model + ' · ' + chosen.harnessGenerated.kind + (chosen.modelReplyVerifiedThisRun?'. Model replied successfully this run.':'. Provider access is not verified until your first reply.'));
      } else if (chosen.id === 'soulsteads') {
        describe(profile.detail,'Native Harness endpoint and model are host-managed until an approved preset is enrolled.');
      } else {
        describe(profile.detail,'Configure the optional model ID here. Provider sign-in and endpoint are managed by ' + chosen.label + ' on the host.');
      }
      profile.button.disabled = busy || state.locked || !current.backends.some(b => b.available);
      const selected = current.directory?.selected;
      describe(directory.detail, selected === '@default'
        ? 'Messaging default session directory.'
        : selected
        ? 'Saved choice: ' + selected + '. Backend-specific directory settings still take precedence.'
        : 'Current directory is host-managed. Review the default or ask the host to approve another directory.');
      const apps = current.connectors.filter(c => c.id !== 'web' && c.fields?.some(f => f.key === 'enabled' && f.value));
      const connected = apps.filter(c => observedLive(c).connectionVerified).length;
      const authenticated=current.connectors.filter(c=>c.id!=='web'&&!stale&&c.credentialAuthentication==='authenticated').length;
      describe(connectors.detail, apps.length
        ? apps.length + ' enabled in saved settings; ' + connected + ' have a recent connection observation. ' + authenticated + ' have saved credential identity verified this run. Send a test message in each app to check delivery.'
        : chosen?.harnessGenerated && !chosen.modelReplyVerifiedThisRun
        ? 'Keep chat apps off until your Workspace model replies. You can save and check app credentials now without starting a connection. Skip this step if you only use browser chat.'
        : 'No external apps enabled. After a successful Workspace reply, enable only the apps you need. Check credentials, connection and delivery separately. Skip this step if you only use browser chat.');
      describe(finish.detail, stale
        ? 'Saved settings changed. Reload configuration to confirm what needs to be applied.'
        : model.pendingRestart
        ? 'Saved configuration needs a restart. Restart Messaging or its container from the host, reopen this page, then send a message.'
        : chosen?.harnessGenerated && chosen.modelReplyVerifiedThisRun
        ? 'A Workspace model reply succeeded this run. This verifies the current model reply, not any chat app or its message delivery.'
        : 'Send a short message and check that the model replies before enabling chat apps. A saved configuration does not prove that the backend can reply.');
    });
  }
  function addBackend(agent, parent) {
    const section = node('section');
    section.className = 'panel configuration-card configuration-backend';
    const title = node('h3', 'Agent backend');
    title.id = 'setup-backend-title';
    title.tabIndex = -1;
    section.append(title, node('p', 'Choose the default for new sessions. Host setup required means the backend is unavailable here. Existing chats keep their selected backend.'));
    const input = node('select');
    input.id = 'configuration-default-backend';
    for (const backend of agent.backends) {
      const option = node('option', backend.label + (backend.available ? '' : ' (host setup required)'));
      option.value = backend.id;
      option.disabled = !backend.available;
      input.append(option);
    }
    input.value = agent.defaultBackend;
    addForm(section, JSON.stringify([agent.id, 'backend']), [{
      key: 'backend', label: 'Default backend', input, read: () => input.value,
      write: value => { if ([...input.options].some(o => o.value === value && !o.disabled)) input.value = value; },
    }], ({backend}) => ({kind: 'backend', agent: agent.id, backend}),
    () => true, 'Save default backend for ' + agent.id);
    parent.append(section);
  }
  function addModelReplacement(agent,current,section){
    const offer=current.modelReplacement;
    if(!offer)return;
    const status=node('p',current.modelReplyVerifiedThisRun?'Model replied successfully this run':offer.pending?'Saved replacement · not verified':'Model reply not verified this run');
    status.className='connector-authentication';status.setAttribute('role','status');
    status.dataset.tone=current.modelReplyVerifiedThisRun?'ready':'neutral';
    section.append(status);
    if(!model.credentialOwnerSession){section.append(node('p','Sign in with your owner username and password to replace a model profile.'));return;}
    if(offer.pending){
      const card=node('div');card.className='setup-harness-fields';
      card.append(node('h4','Replacement saved · restart required'),node('p','Messaging cannot send new messages with this pending replacement. Restart from the host, then explicitly start a new chat with Soulsteads Harness. Your previous chat history and native session are retained.'));
      const cancel=node('button','Cancel saved replacement');cancel.type='button';
      const help=node('p','Cancel restores the previous model profile and its previous credential before restart. The new saved key is removed from the active configuration.');help.className='configuration-hint';
      const outcome=node('p');outcome.setAttribute('role','status');
      card.append(help,cancel,outcome);section.append(card);
      updateCards.push(()=>{cancel.disabled=busy||stale||state.locked||!model.credentialOwnerSession;});
      cancel.addEventListener('click',async()=>{
        if(cancel.disabled)return;busy=saving=true;sync();
        try{const next=await api(endpoint+'/cancel-model-replacement','POST',{revision:model.revision});if(state.locked)return;model=next;render();statusText('Saved replacement canceled. Previous model profile restored.');document.getElementById('setup-profile-title')?.focus();}
        catch(error){if(!state.locked){if(error.httpStatus===409)stale=true;outcome.textContent='Cancel could not be confirmed. Reload configuration before continuing.';}}
        finally{busy=saving=false;sync();}
      });return;
    }
    if(!offer.available){
      section.append(node('p',offer.reason==='hostApprovalRequired'?'To replace this model profile, restore the same host-approved HARNESS_BASE_URL and trusted Harness launcher in the service environment, then restart.':'Model replacement is host-managed while external chat apps, Agent Network, linked profiles or peer tools are enabled. For a dedicated local profile, disable the chat apps and Agent Network in Configuration if your host allows it, restart Messaging, then review model correction again. Ask the host to review shared or linked profiles and peer tools.'));
      return;
    }
    const open=node('button','Correct model or API key');open.type='button';open.dataset.configurationNavigation='';
    const form=node('form');form.hidden=true;form.className='setup-harness-fields';
    form.append(node('h4','New dedicated model profile'),node('p','Same reviewed endpoint: '+offer.providerEndpoint),node('p','Save a fresh profile; the current chat cannot send with its replacement. After restarting, start a new chat. This never copies the previous API key.'));
    const kindLabel=node('label','New provider protocol');const kind=node('select');kind.id='replace-model-kind';kindLabel.htmlFor=kind.id;kind.append(new Option('OpenAI-compatible Chat Completions','openai-compat'),new Option('OpenAI Responses','openai-responses'));kind.value=current.harnessGenerated.kind;
    const modelLabel=node('label','New model ID');const modelId=node('input');modelId.id='replace-model-id';modelId.type='text';modelId.maxLength=128;modelId.autocomplete='off';modelId.value=current.harnessGenerated.model;modelLabel.htmlFor=modelId.id;
    const authLabel=node('label','New model API key');const auth=node('select');auth.id='replace-model-auth';authLabel.htmlFor=auth.id;
    auth.append(new Option('Choose explicitly',''),new Option('No API key required','none'),new Option('Use host credential','host'),new Option('Enter a new API key','provided'));auth.querySelector('option[value="host"]').disabled=!offer.hostCredentialAvailable;
    const secretHelp=node('p','Use your model server key, not a chat-app bot token. The previous key is never copied.');secretHelp.className='configuration-hint';
    const secretWrap=node('div');secretWrap.className='setup-harness-secret';secretWrap.hidden=true;
    const keyLabel=node('label','New API key');const key=node('input');key.type='password';key.autocomplete='new-password';key.maxLength=4096;key.id='replace-model-key';key.dataset.connectorSecret='';keyLabel.htmlFor=key.id;secretWrap.append(keyLabel,key);
    const confirmLabel=node('label');confirmLabel.className='configuration-confirm';const confirm=node('input');confirm.type='checkbox';confirmLabel.append(confirm,node('span','I understand that I must restart and start a new chat. Existing history is retained.'));
    const save=node('button','Save replacement profile');save.type='submit';save.className='primary';save.dataset.credentialSubmit='';
    const close=node('button','Cancel editing');close.type='button';const result=node('p');result.setAttribute('role','status');
    const actions=node('div');actions.className='configuration-actions';actions.append(save,close,result);
    form.append(kindLabel,kind,modelLabel,modelId,authLabel,auth,secretHelp,secretWrap,confirmLabel,actions);
    section.append(open,form);
    function syncReplacement(){
      const blocked=busy||stale||state.locked||!model.credentialOwnerSession;
      open.disabled=blocked;
      for(const control of [kind,modelId,auth,key,confirm,close])control.disabled=blocked;
      secretWrap.hidden=auth.value!=='provided';
      const validModel=/^[A-Za-z0-9._:/@+\-]{1,128}$/.test(modelId.value);
      const validKey=key.value.length>0&&key.value.length<=4096&&!/[\s{}\p{Cc}]/u.test(key.value);
      save.disabled=blocked||!confirm.checked||!validModel||!auth.value||(kind.value==='openai-responses'&&auth.value==='none')||(auth.value==='provided'&&!validKey)||(auth.value==='host'&&!offer.hostCredentialAvailable);
    }
    updateCards.push(syncReplacement);
    open.addEventListener('click',()=>{form.hidden=false;open.hidden=true;modelId.focus();syncReplacement();});
    close.addEventListener('click',()=>{key.value='';confirm.checked=false;auth.value='';form.hidden=true;open.hidden=false;open.focus();syncReplacement();});
    auth.addEventListener('change',()=>{key.value='';syncReplacement();});kind.addEventListener('change',syncReplacement);modelId.addEventListener('input',syncReplacement);key.addEventListener('input',syncReplacement);confirm.addEventListener('change',syncReplacement);
    form.addEventListener('submit',async event=>{
      event.preventDefault();if(save.disabled)return;
      const harness={kind:kind.value,model:modelId.value,authentication:auth.value};if(auth.value==='provided')harness.apiKey=key.value;
      key.value='';busy=saving=true;sync();
      try{const next=await api(endpoint+'/model-replacement','POST',{agent:agent.id,revision:model.revision,selection:offer.selection,harness,confirmed:true});if(state.locked)return;model=next;render();statusText('New model profile saved. Restart Messaging, then start a new chat.');document.getElementById('setup-profile-title')?.focus();}
      catch(error){if(!state.locked){if(error.httpStatus===409)stale=true;result.textContent='Replacement could not be confirmed. Reload saved configuration and review before trying again.';}}
      finally{busy=saving=false;sync();}
    });
  }
  function addBackendProfile(agent, parent) {
    const ready = agent.backends.filter(backend => backend.available);
    const current = ready.find(backend => backend.id === selectedProfile)
      || ready.find(backend => backend.id === agent.defaultBackend) || ready[0];
    if (!current) return;
    selectedProfile = current.id;
    const section = node('section');
    section.className = 'panel configuration-card configuration-backend';
    const title = node('h3',current.harnessGenerated?'Model and endpoint':'Backend session defaults');
    title.id = 'setup-profile-title';
    title.tabIndex = -1;
    section.append(title,
      node('p',current.harnessGenerated?'Review this saved model profile. Existing chats stay bound to its reviewed endpoint and model.':'Optional model and effort IDs for new sessions. Obtain the available IDs from the native client or a connector that supports /model and /effort. Existing sessions keep their settings.'));
    const picker = node('div');
    picker.className = 'configuration-agent';
    const label = node('label','Backend profile');
    label.htmlFor = 'configuration-backend-profile';
    const selector = node('select');
    selector.id = label.htmlFor;
    selector.dataset.configurationNavigation = '';
    for (const backend of ready) {
      const option = node('option',backend.label);
      option.value = backend.id;
      selector.append(option);
    }
    selector.value = current.id;
    selector.addEventListener('change', () => {
      const drafts = captureDrafts();
      selectedProfile = selector.value;
      if (requiredTarget) requiredTarget = {agent: selectedAgent, backend: selector.value};
      render(drafts);
      container.querySelector('#configuration-backend-profile')?.focus();
    });
    picker.append(label,selector);
    section.append(picker);
    if (current.id === 'soulsteads') {
      const generated=current.harnessGenerated;
      if(generated){
        section.append(node('h4','Native Harness provider'),node('p','Endpoint: '+generated.endpoint),node('p','Model: '+generated.model+' · '+generated.kind),node('p','Model API key: '+(generated.credentialConfigured?'configured, not shown':'none')),node('p','This dedicated profile is pinned to its reviewed endpoint and model. Existing sessions remain bound to it. To change destinations, use a separate reviewed native profile.'));
        addModelReplacement(agent,current,section);
        parent.append(section);return;
      }
      const provider = current.harnessProvider;
      if (provider) {
        section.append(node('h4','Native Harness provider'),
          node('p','Choose a host-approved endpoint and model. Restart the service to apply. The provider is not contacted here. Changing the endpoint preserves old history but prevents resuming sessions bound to another endpoint; restore that preset or use a separately configured agent.'));
        const select = node('select');
        select.setAttribute('aria-label','Endpoint and model preset');
        for (const preset of provider.presets) {
          const option = node('option', preset.id + ' · ' + preset.model);
          option.value = preset.id;
          select.append(option);
        }
        select.value = provider.selected;
        addForm(section, JSON.stringify([agent.id, 'harness-provider']), [{
          key:'preset', label:'Endpoint and model preset', input:select, read:() => select.value,
          write:value => { if ([...select.options].some(option => option.value === value)) select.value = value; },
        }], ({preset}) => ({kind:'harnessProvider',agent:agent.id,preset}),
        () => true, 'Save endpoint and model preset for ' + agent.id);
        parent.append(section);
        return;
      }
      if (current.harnessProviderEnrolled) {
        section.append(node('p','Native Harness provider presets are managed on the host or require a service restart before editing.'));
        parent.append(section);
        return;
      }
      section.append(node('p','The native Harness endpoint is managed on the host. Ask the host administrator to enroll provider presets to configure it here.'));
    }
    const fields = [['model','Model ID'],['reasoningEffort','Reasoning effort ID']].map(([key,label]) => {
      const field = control({kind:'text', key, value:current.sessionDefaults?.[key] ?? ''});
      field.input.dataset.configurationSessionDefault = key;
      field.input.maxLength = 128;
      field.input.placeholder = 'Use backend default';
      return {...field,label};
    });
    addForm(section, JSON.stringify([agent.id, 'backend-profile', current.id]), fields,
      values => ({kind:'backendProfile',agent:agent.id,backend:current.id,values}),
      () => true, 'Save ' + current.label + ' session defaults for ' + agent.id);
    parent.append(section);
  }

  function addAgentCooldown(agent, parent) {
    const field = agent.messageCooldown;
    if (!field) return;
    const section = node('section');
    section.className = 'panel configuration-card';
    section.append(node('h3','Message cooldown'));
    if (field.hostManaged) {
      section.append(node('p',field.help));
    } else {
      section.append(node('p','Advanced agent setting. Applies to this agent, not other agents or provider limits.'));
      addForm(section, JSON.stringify([agent.id,'message-cooldown']), [{...control(field),label:field.label}],
        ({seconds}) => ({kind:'agentCooldown',agent:agent.id,seconds}),
        () => true, 'Save message cooldown for ' + agent.id);
    }
    parent.append(section);
  }

  function addAgentNetwork(parent) {
    const section = node('section');
    section.className = 'panel configuration-card configuration-backend';
    section.append(node('h3','Agent Network'));
    const network = model.agentNetwork;
    if (!network?.supported) {
      section.append(node('p','Use an agent-network build to configure peer collaboration.'));
      parent.append(section);
      return;
    }
    section.append(node('p','Invite existing Codex or OpenCode ACP Workspace chats. A recipient accepts requests only from agents you select below. No permissions are granted by default.'));
    const saved = network.settings || {enabled:false,peers:[]};
    const candidates = (network.candidates || []).filter(candidate =>
      model.agents.some(agent => agent.id === candidate.agent)
      && ['codex', 'opencode'].includes(candidate.backend));
    if (candidates.length < 2) section.append(node('p','Start chats with at least two eligible agents, then reload configuration.'));
    const fields = [{...control({kind:'boolean',key:'enabled',value:saved.enabled}),label:'Enable Agent Network after restart'}];
    const peers = [];
    for (const candidate of candidates) {
      const previous = saved.peers.find(peer=>peer.agent === candidate.agent && peer.conversation === candidate.conversation);
      const enrollment = control({kind:'boolean',key:candidate.agent + ':enrolled',value:Boolean(previous)});
      const input = node('select');
      input.multiple = true;
      for (const sender of candidates) {
        if (sender.agent === candidate.agent) continue;
        const option = node('option',sender.agent);
        option.value = sender.agent;
        option.selected = previous?.allowedSenders.includes(sender.agent) ?? false;
        input.append(option);
      }
      const allow = {
        key:candidate.agent + ':senders', input,
        read:()=>[...input.selectedOptions].map(option=>option.value),
        write:values=>{for (const option of input.options) option.selected=values.includes(option.value);},
        label:'Allow requests to ' + candidate.agent + ' from',
      };
      fields.push({...enrollment,label:'Include ' + candidate.agent + ' (' + candidate.backend + ')'},allow);
      peers.push({candidate,enrollment,allow});
    }
    addForm(section, 'agent-network', fields, () => ({
      kind:'agentNetwork',
      network:{
        enabled:fields[0].read(),
        peers:peers.filter(({enrollment})=>enrollment.read()).map(({candidate,allow})=>({
          agent:candidate.agent,conversation:candidate.conversation,backend:candidate.backend,
          allowedSenders:allow.read(),
        })),
      },
    }), () => true, 'Save Agent Network changes');
    parent.append(section);
  }

  // Keep a separate draft map for forms that are temporarily off-screen.
  let retained = new Map();
  function captureDrafts() {
    for (const form of forms) retained.delete(form.key);
    for (const [key, edits] of collectDrafts()) retained.set(key, edits);
    return new Map(retained);
  }
  function addSetupOnly(parent) {
    const section = node('section');
    section.className = 'panel configuration-card configuration-guide';
    const title=node('h3',model.setupCompletionStaged?'Backend saved · restart required':'Connect your first backend');
    title.tabIndex=-1;
    section.append(title);
    if(model.setupCompletionStaged){
      const label=new Map([['codex','Codex'],['claude','Claude Code'],['opencode','OpenCode'],['pi','Pi'],['soulsteads','Soulsteads Agent Harness']]).get(model.setupCompletionBackend);
      section.append(node('p',(label||'The reviewed backend')+' is saved with the dedicated private files directory. No agent or connector is running in this setup-only process.'),
        node('p','Restart Messaging or its container from the host, then sign in with your existing owner account. Get a successful Workspace reply before enabling optional chat apps.'));
      if(model.setupCompletionProvider) section.append(node('p','Model: '+model.setupCompletionProvider.model+' · '+model.setupCompletionProvider.kind),node('p','Model API key: '+(model.setupCompletionProvider.credentialConfigured?'configured, not verified':'none')));
      const discard=node('button','Discard saved setup');discard.type='button';
      const discardHelp=node('p','Made a mistake? Discard the saved backend and its setup credential before restarting. No agent has run yet.');
      const discardResult=node('p');discardResult.setAttribute('role','status');
      const confirmBox=node('div');confirmBox.className='configuration-actions';confirmBox.hidden=true;
      const confirm=node('button','Confirm discard');confirm.type='button';
      const keep=node('button','Keep saved setup');keep.type='button';
      confirmBox.append(node('p','Remove the saved backend and any entered API key? Your owner account is kept.'),confirm,keep);
      section.append(discardHelp,discard,confirmBox,discardResult);
      updateCards.push(()=>{discard.disabled=confirm.disabled=keep.disabled=busy||stale||state.locked||!model.credentialOwnerSession;});
      discard.addEventListener('click',()=>{confirmBox.hidden=false;confirm.focus();});
      keep.addEventListener('click',()=>{confirmBox.hidden=true;discard.focus();});
      confirm.addEventListener('click',async()=>{
        if(confirm.disabled)return;
        busy=saving=true;sync();
        try{
          const next=await api(endpoint+'/discard-setup','POST',{revision:model.revision});
          if(state.locked)return;
          model=next;render();statusText('Saved setup discarded. Choose a new backend.');container.querySelector('h3')?.focus();
        }catch(error){if(!state.locked){if(error.httpStatus===409)stale=true;discardResult.textContent='Discard could not be confirmed. Reload configuration and review the saved state.';}}
        finally{busy=saving=false;sync();}
      });
      parent.append(section);
      return;
    }
    section.append(node('p','Your owner account is ready. Choose an installed, host-controlled backend. No backend will be launched by this step.'));
    const options=model.setupCandidates||[];
    const docs=new Map([
      ['codex','https://github.com/openai/codex#quickstart'],
      ['claude','https://code.claude.com/docs/en/setup'],
      ['opencode','https://opencode.ai/docs'],
      ['pi','https://github.com/earendil-works/pi#readme'],
      ['soulsteads','https://github.com/soulsteads/soulsteads-agent-harness#readme'],
    ]);
    const form=node('form'),fieldset=node('fieldset');
    const label=node('label','Backend for your first agent');
    const input=node('select');
    input.id='setup-only-backend';
    label.htmlFor=input.id;
    input.append(new Option('Choose an installed backend',''));
    for(const candidate of options){
      const option=new Option(candidate.label,candidate.id);
      option.disabled=!candidate.available;
      input.append(option);
    }
    fieldset.append(label,input);
    const native=options.find(item=>item.id==='soulsteads');
    const harnessFields=node('div');harnessFields.className='setup-harness-fields';harnessFields.hidden=true;
    const endpointText=node('p','Host-approved model endpoint: ');
    endpointText.append(node('code',native?.providerEndpoint||'Not configured'));
    const endpointHelp=node('p','Read-only. Change HARNESS_BASE_URL on the host and restart setup to use another server.');
    endpointHelp.className='configuration-hint';
    const kindLabel=node('label','Provider protocol');const kind=node('select');kind.id='setup-harness-kind';kindLabel.htmlFor=kind.id;
    kind.append(new Option('OpenAI-compatible Chat Completions','openai-compat'),new Option('OpenAI Responses','openai-responses'));
    const protocolHelp=node('p','Most OpenAI-compatible servers use Chat Completions. Choose Responses only if supported.');
    protocolHelp.id='setup-harness-protocol-help';protocolHelp.className='configuration-hint';kind.setAttribute('aria-describedby',protocolHelp.id);
    const modelLabel=node('label','Model ID');const modelId=node('input');modelId.id='setup-harness-model';modelId.type='text';modelId.maxLength=128;modelId.autocomplete='off';modelId.placeholder='Exact model ID from your provider';modelLabel.htmlFor=modelId.id;
    const authLabel=node('label','Model API key');const auth=node('select');auth.id='setup-harness-auth';authLabel.htmlFor=auth.id;
    auth.append(new Option('No API key required','none'),new Option('Use host credential','host'),new Option('Enter API key','provided'));
    auth.querySelector('option[value="host"]').disabled=!native?.hostCredentialAvailable;
    const authHelp=node('p','Model server key, not a Slack or Discord bot token. Configure chat apps separately.');
    authHelp.id='setup-harness-auth-help';authHelp.className='configuration-hint';auth.setAttribute('aria-describedby',authHelp.id);
    const keyLabel=node('label','API key');const key=node('input');key.id='setup-harness-key';key.type='password';key.maxLength=4096;key.autocomplete='new-password';key.dataset.connectorSecret='';keyLabel.htmlFor=key.id;
    const keyField=node('div');keyField.className='setup-harness-secret';keyField.append(keyLabel,key);keyField.hidden=true;
    const help=node('p','This creates a private ordinary-chat profile without tools. Saving does not contact the model. Your API key is never shown again. Try your first message after restarting.');
    help.className='configuration-hint';
    harnessFields.append(endpointText,endpointHelp,kindLabel,kind,protocolHelp,modelLabel,modelId,authLabel,auth,authHelp,keyField,help);
    fieldset.append(harnessFields);
    const installed=node('ul');
    installed.className='setup-candidate-list';
    installed.setAttribute('aria-label','Detected backend launchers');
    for(const candidate of options){
      const item=node('li');
      const nativeStatus=candidate.id==='soulsteads'&&candidate.launcherAvailable?'Installed launcher · host-approved HARNESS_BASE_URL required':'Not available in the service’s trusted PATH';
      item.append(node('strong',candidate.label),node('span',candidate.available?'Launcher detected · runtime and account unverified':nativeStatus));
      if(candidate.id==='soulsteads'&&!candidate.providerEndpoint) item.append(node('span','Set HARNESS_BASE_URL in the trusted Messaging service environment, then restart this setup-only process.'));
      const url=docs.get(candidate.id);
      if(url&&!candidate.available&&!candidate.launcherAvailable){
        const link=node('a','Official installation guide');
        link.href=url;link.target='_blank';link.rel='noopener noreferrer';
        item.append(link);
      }
      installed.append(item);
    }
    const actions=node('div');
    actions.className='configuration-actions';
    const save=node('button','Save backend and continue');
    save.type='submit';save.className='primary';
    const recheck=node('button','Refresh detected backends');
    recheck.type='button';recheck.dataset.configurationNavigation='';
    const result=node('p');result.setAttribute('role','status');
    actions.append(save,recheck,result);
    fieldset.append(actions,installed,node('p','Existing native Harness profiles and other endpoint destinations remain managed on the host; the first-run option creates a new private profile only.'),
      node('p','Working directory: the dedicated private files folder. To use another directory, enroll it on the host and select the approved choice after setup.'));
    form.append(fieldset);
    section.append(form,node('p','If a backend was just installed in a directory not present in the service PATH, restart this setup-only process from the trusted host before refreshing. Sign in to the native backend on that host.'));
    parent.append(section);
    const choice=()=>options.find(item=>item.id===input.value && item.available);
    const harnessSelected=()=>choice()?.id==='soulsteads';
    const modelValid=()=>/^[A-Za-z0-9._:/@+\-]{1,128}$/.test(modelId.value);
    const keyValid=()=>key.value.length>0&&key.value.length<=4096&&!/[\s{}\p{Cc}]/u.test(key.value);
    const harnessValid=()=>modelValid()&&(kind.value!=='openai-responses'||auth.value!=='none')&&(auth.value!=='provided'||keyValid())&&(auth.value!=='host'||native?.hostCredentialAvailable);
    const syncSetup=()=>{
      fieldset.disabled=busy||state.locked;
      harnessFields.hidden=!harnessSelected();
      keyField.hidden=!harnessSelected()||auth.value!=='provided';
      save.disabled=busy||stale||state.locked||!model.credentialOwnerSession||!choice()||(harnessSelected()&&!harnessValid());
    };
    updateCards.push(syncSetup);
    input.addEventListener('change',()=>{key.value='';sync();});
    auth.addEventListener('change',()=>{key.value='';sync();});
    kind.addEventListener('change',sync);
    modelId.addEventListener('input',sync);
    key.addEventListener('input',sync);
    recheck.addEventListener('click',async()=>{
      key.value='';
      if(await load() && !panel.hidden && !state.locked) {
        container.querySelector('#setup-only-backend')?.focus({preventScroll:true});
      }
    });
    form.addEventListener('submit',async event=>{
      event.preventDefault();
      const selected=choice();
      if(save.disabled||!selected)return;
      busy=saving=true;
      result.textContent='Saving the reviewed backend…';
      sync();
      try{
        const body={backend:selected.id,selection:selected.selection,revision:model.revision};
        if(harnessSelected()) {
          body.harness={kind:kind.value,model:modelId.value,authentication:auth.value};
          if(auth.value==='provided') body.harness.apiKey=key.value;
        }
        key.value='';
        const next=await api(endpoint+'/complete-setup','POST',body);
        if(state.locked)return;
        model=next;
        render();
        statusText('Backend saved. Restart Messaging from the host to apply.');
        container.querySelector('h3')?.focus();
      }catch(error){
        if(state.locked)return;
        if(error.httpStatus===409)stale=true;
        result.textContent='Setup save could not be confirmed. Reload detected backends and review the saved settings before retrying.';
      }finally{
        busy=saving=false;
        sync();
      }
    });
  }
  function render(drafts = new Map()) {
    for (const [key, edits] of drafts) retained.set(key, edits);
    forms = [];
    updateCards = [];
    container.replaceChildren();
    if (requiredTarget) {
      // A slash-command target survives failed loads, retries and rendering,
      // and must be validated before any editable control is constructed.
      const target = model.agents.find(a => a.id === requiredTarget.agent);
      if (!target) {
        statusText('This agent is no longer available for configuration. Reload configuration or return to chats to choose another agent.');
        sync();
        return false;
      }
      if (requiredTarget.backend && !target.backends.some(item => item.id === requiredTarget.backend && item.available)) {
        statusText('The requested backend is unavailable for this agent. Check its host setup and reload configuration, or return to chats to choose another backend.');
        sync();
        return false;
      }
      selectedAgent = target.id;
      if (requiredTarget.backend) selectedProfile = requiredTarget.backend;
    }
    const agent = model.agents.find(a => a.id === selectedAgent) || model.agents[0];
    if (!agent) {
      if (!model.setupOnly) return false;
      addSetupOnly(container);
      sync();
      return true;
    }
    selectedAgent = agent.id;
    const current = agent.connectors.find(c => c.id === selectedConnector && c.fields?.length && !c.unavailable);
    if (current) {
      const card = node('section');
      card.className = 'panel configuration-card connector-detail';
      const back = node('button', '← All connectors');
      back.className = 'configuration-back';
      back.type = 'button';
      back.dataset.configurationNavigation = '';
      back.addEventListener('click', () => {
        const previous = connectorLabels.get(selectedConnector) || selectedConnector;
        const drafts = captureDrafts();
        selectedConnector = undefined;
        render(drafts);
        [...container.querySelectorAll('button')].find(button => button.getAttribute('aria-label') === 'Configure ' + previous)?.focus();
      });
      const title = node('h3', connectorLabels.get(current.id) || current.id);
      title.id = 'connector-title';
      title.tabIndex = -1;
      const titleRow = node('div');
      titleRow.className = 'connector-title-row';
      titleRow.append(connectorMark(current.id), title);
      card.append(back, titleRow, node('p', 'Agent: ' + agent.id));
      const live = node('p', liveDetail(current));
      live.className = 'connector-instructions connector-live-status';
      card.append(live);
      if(current.id!=='web'){
        const guidance=node('p','First get a successful reply in this Workspace. App credentials, a running connection, and message delivery are separate checks.');
        guidance.className='connector-instructions';
        card.append(guidance);
      }
      updateCards.push(() => {
        const latest = model.agents.find(a=>a.id===agent.id)?.connectors.find(c=>c.id===current.id) || current;
        live.textContent = liveDetail(latest);
      });
      if (current.setupRequirements?.length) {
        const required = node('ul');
        required.setAttribute('aria-label','Required connection settings');
        for (const field of current.setupRequirements) {
          required.append(node('li', field.label + ': ' + (field.configured ? 'Configured' : 'Missing') + (field.hostManaged ? ' (host-managed)' : '')));
        }
        card.append(required);
      }

      if (current.id === 'whatsapp') {
        const info = node('p', 'After enabling and restarting, open the pairing QR on the host. The QR is not displayed in this Workspace.');
        info.className = 'connector-instructions';
        card.append(info);
      }
      if (typeof current.credentialConfigured === 'boolean' && !current.credentialSetupAllowed) {
        const info = node('p', current.credentialConfigured
          ? (current.id === 'telegram' ? 'Credentials are configured on the host. Use the test below to verify the saved connection.' : 'Credentials are configured on the host. See the live connection status above.')
          : 'Add credentials on the host before enabling this connector.');
        info.className = 'connector-instructions';
        card.append(info);
      }
      addCredentialSetup(agent,current,card);
      if (current.id === 'telegram' && !current.credentialSetupAllowed) {
        const test = node('button', 'Test saved Telegram connection');
        test.type = 'button';
        test.dataset.configurationNavigation = '';
        const result = node('p');
        result.setAttribute('role', 'status');
        card.append(test, result);
        updateCards.push(() => { test.disabled = busy || stale || state.locked; });
        test.addEventListener('click', async () => {
          if (busy || stale || state.locked) return;
          busy = saving = true;
          result.textContent = 'Checking saved credentials and polling mode…';
          sync();
          try {
            const response = await api(endpoint + '/test-telegram', 'POST', {agent: agent.id, revision: model.revision});
            if (state.locked || !result.isConnected) return;
            const messages = {
              missing_credential: 'Telegram bot token is missing.',
              credential_or_connection_failed: 'Telegram credentials could not be verified or the API could not be reached.',
              webhook_conflict: 'Token verified, but an existing webhook prevents polling. No webhook was changed.',
              verified_for_polling: 'Credentials and polling mode verified. No consumer started; delivery not tested.',
            };
            result.textContent = messages[response.status] || 'The status could not be verified.';
          } catch (error) {
            if (state.locked || !result.isConnected) return;
            if (error.httpStatus === 409) {
              stale = true;
              result.textContent = 'Configuration changed during the test. Reload and retry.';
            } else {
              result.textContent = 'Could not test the saved configuration.';
            }
          } finally {
            busy = saving = false;
            sync();
          }
        });
      }
      if (current.id === 'telegram' && agent.telegramLiveApply) {
        const connection = agent.telegramLiveApply;
        const summary = node('p');
        const updateConnectionSummary = () => {
          summary.textContent = connection.unavailable
            ? 'The enrolled live connector is unavailable. Reload configuration.'
            : connection.credentialWriteUncertain
              ? 'The replacement credential could not be durably confirmed. Telegram is stopped for safe recovery; other connectors remain running. Do not retry or restart blindly.'
            : connection.degraded
              ? 'Telegram polling stopped after repeated failures. Other chat connections remain running. Check the saved token and ask the host operator to recover this connector; live apply is unavailable because its last cursor may be uncertain.'
            : connection.pending
              ? 'A live Telegram change is still settling.'
              : connection.pollingVerified
                ? 'The running Telegram consumer has verified a polling response.'
                : 'The running Telegram consumer has not verified a polling response yet.';
        };
        updateConnectionSummary();
        const help = node('p', 'Apply the token already saved on the host to this same bot. The running sender and room policy must be unchanged. Other configuration edits still require restart.');
        help.className = 'connector-instructions';
        const apply = node('button','Apply saved Telegram token');
        apply.type = 'button';
        apply.dataset.configurationNavigation = '';
        const result = node('p');
        result.setAttribute('role','status');
        card.append(summary,help,apply,result);
        updateCards.push(() => {
          updateConnectionSummary();
          apply.disabled = busy || stale || state.locked || connection.pending || connection.degraded || connection.unavailable;
        });
        apply.addEventListener('click',async () => {
          if (busy || stale || state.locked || connection.pending || connection.degraded || connection.unavailable) return;
          busy = saving = true;
          result.textContent = 'Verifying the saved token and waiting for an idle connector…';
          sync();
          try {
            const response = await api(endpoint+'/apply-telegram','POST',{agent:agent.id,revision:model.revision},undefined,AbortSignal.timeout(90000));
            if (state.locked || !result.isConnected) return;
            Object.assign(connection,response.connection);
            const messages = {
              busy:'The connector has active work. Nothing was switched; try when idle.',
              stale:'Saved configuration changed. Reload before retrying.',
              unsupported:'Live apply is not supported for this connector mode.',
              candidate_unverified:'The saved token could not be verified for the same bot and polling mode. The old connector was retained.',
              deferred:'The old poll could not settle safely. No replacement was started.',
              starting:'The saved token was selected for the next generation. Reload configuration to check its first verified poll.',
              unavailable:'The running connector is unavailable. Check its service status.',
            };
            result.textContent=messages[response.outcome]||'Live apply outcome unavailable.';
            if (response.outcome==='stale') stale=true;
          } catch (error) {
            if (state.locked || !result.isConnected) return;
            if (error.httpStatus===409) { stale=true; result.textContent='Configuration changed. Reload before retrying.'; }
            else if (error.httpStatus===422) { result.textContent='The saved connector policy differs from the running policy. Review the saved settings; no replacement was started.'; }
            else if (error.httpStatus===404 || error.httpStatus===503) { result.textContent='Live apply is not available for this enrolled connector. Reload configuration and check the host setup.'; }
            else { connection.pending=true; result.textContent='Could not confirm the operation. Reload configuration to check pending status; do not retry blindly.'; }
          } finally { busy=saving=false; sync(); }
        });
        if (agent.telegramCredentialWriteAllowed) {
          const label = node('label', 'Replacement Telegram bot token');
          const token = node('input');
          token.type = 'password';
          token.autocomplete = 'off';
          token.spellcheck = false;
          token.maxLength = 512;
          token.id = 'telegram-replacement-token';
          label.htmlFor = token.id;
          const rotate = node('button','Save and apply replacement token');
          rotate.id = 'telegram-rotate-token';
          rotate.type = 'button';
          rotate.dataset.configurationNavigation = '';
          const rotationResult = node('p');
          rotationResult.setAttribute('role','status');
          card.append(node('p','Only the same enrolled bot can be replaced; the token is write-only and never shown again.'),label,token,rotate,rotationResult);
          const syncRotation = () => {
            const blocked = busy || stale || state.locked || connection.pending || connection.degraded || connection.unavailable;
            token.disabled = blocked;
            rotate.disabled = blocked || !token.value.trim();
          };
          updateCards.push(syncRotation);
          token.addEventListener('input',syncRotation);
          rotate.addEventListener('click',async () => {
            if (rotate.disabled) return;
            const candidate = token.value;
            token.value = '';
            busy=saving=true;
            rotationResult.textContent='Verifying the replacement and waiting for an idle connector…';
            sync();
            try {
              const response=await api(endpoint+'/rotate-telegram','POST',{agent:agent.id,revision:model.revision,token:candidate},undefined,AbortSignal.timeout(90000));
              if (state.locked || !rotationResult.isConnected) return;
              Object.assign(connection,response.connection);
              const messages={
                busy:'The connector has active work; nothing was changed.',
                stale:'Configuration changed. Reload before trying again.',
                unsupported:'This connector mode does not support live rotation.',
                candidate_unverified:'The token could not be verified for the same bot. Nothing was saved or switched.',
                deferred:'The old poll could not settle safely. Nothing was saved.',
                persistence_failed:'The replacement was not saved. The old connector resumed its settled cursor.',
                persistence_uncertain:'Credential publication could not be confirmed. Telegram is stopped for safe recovery. Do not retry blindly.',
                starting:'Replacement saved and selected. Reload configuration to check its first verified poll.',
                unavailable:'The running connector is unavailable.',
              };
              rotationResult.textContent=messages[response.outcome]||'Credential outcome unavailable. Reload before retrying.';
              if (['starting','stale','persistence_uncertain'].includes(response.outcome)) stale=true;
              if (response.outcome==='persistence_uncertain') { connection.credentialWriteUncertain=true; connection.degraded=true; }
            } catch(error) {
              if (state.locked || !rotationResult.isConnected) return;
              stale=true;
              rotationResult.textContent=error.httpStatus===409 ? 'Configuration changed. Reload before retrying.'
                : error.httpStatus===422 || error.httpStatus===404 || error.httpStatus===503 ? 'Credential rotation was refused. Check the saved policy and host enrollment.'
                : 'The operation could not be confirmed. Reload configuration; do not retry blindly.';
            } finally { busy=saving=false; sync(); }
          });
        }
      }
      if (current.setupGuidance && !current.credentialSetupAllowed) {
        const guidance = node('p', current.setupGuidance);
        guidance.className = 'connector-instructions';
        card.append(guidance);
      }
      if (Array.isArray(current.credentialRequirements) && current.credentialRequirements.length) {
        const requirements = node('ul');
        requirements.setAttribute('aria-label', 'Credential requirements');
        for (const requirement of current.credentialRequirements) {
          requirements.append(node('li', requirement.label + ': ' + (requirement.configured ? 'Configured' : 'Missing')));
        }
        card.append(requirements);
      }
      for (const field of current.fields.filter(field => field.hostManaged)) {
        const info = node('p', field.label + ' is managed on the host.');
        info.className = 'connector-instructions';
        card.append(info);
      }
      addForm(card, JSON.stringify([agent.id, 'connector', current.id]),
        current.fields.filter(field => !field.hostManaged).map(field => ({...control(field), label: field.label})),
        values => ({kind: 'connector', agent: agent.id, connector: current.id, values}),
        edits => {
          if (edits.enabled !== true || !current.credentialSetupAllowed) return true;
          const latest=model.agents.find(a=>a.id===agent.id)?.connectors.find(c=>c.id===current.id);
          return model.credentialOwnerSession && credentialCanEnable(latest?.credentialAuthentication);
        }, 'Save ' + (connectorLabels.get(current.id) || current.id) + ' changes for ' + agent.id, true);
      container.append(card, connectorAttribution());
    } else {
      selectedConnector = undefined;
      const toolbar = node('div');
      toolbar.className = 'configuration-toolbar';
      const group = node('div');
      const title = node('h3', 'Agent setup');
      title.tabIndex = -1;
      group.append(title, node('p', 'Choose the agent you want to configure.'));
      const picker = node('div');
      picker.className = 'configuration-agent';
      const label = node('label', 'Agent');
      label.htmlFor = 'configuration-agent-select';
      const selector = node('select');
      selector.id = label.htmlFor;
      selector.dataset.configurationNavigation = '';
      for (const item of model.agents) {
        const option = node('option', item.id);
        option.value = item.id;
        selector.append(option);
      }
      selector.value = agent.id;
      selector.addEventListener('change', () => {
        const drafts = captureDrafts();
        selectedAgent = selector.value;
        selectedProfile = undefined;
        if (requiredTarget) requiredTarget = {agent: selector.value};
        render(drafts);
        container.querySelector('.configuration-agent select')?.focus();
      });
      picker.append(label, selector);
      toolbar.append(group, picker);
      container.append(toolbar);
      addSetupGuide(agent, container);
      addBackend(agent, container);
      addBackendProfile(agent, container);
      addAgentDirectory(agent, container);
      const connectors = node('section');
      connectors.className = 'configuration-connectors';
      const connectorsTitle = node('h3','Connectors');
      connectorsTitle.id = 'setup-connectors-title';
      connectorsTitle.tabIndex = -1;
      connectors.append(connectorsTitle,node('p','Get a successful Workspace reply first, then enable only the chat apps this agent needs. You can save and check credentials while an app is off. A running connection and message delivery must be checked separately.'));
      addConnectorCards(agent, connectors);
      container.append(connectors);
      addAgentCooldown(agent, container);
      addAgentNetwork(container);
    }
    for (const form of forms) {
      const edits = retained.get(form.key);
      if (edits) for (const field of form.fields) if (Object.hasOwn(edits, field.key)) field.write(edits[field.key]);
    }
    sync();
    return true;
  }
  async function load() {
    if (busy || state.locked) return;
    clearCredentialInput();
    const owner = activeLoad = {};
    attempted = busy = true;
    const target = requiredTarget;
    const drafts = captureDrafts();
    // Scoped retries cannot leave the prior form visible if loading fails.
    if (target) {
      forms = [];
      updateCards = [];
      container.replaceChildren();
    }
    statusText('Loading configuration…');
    sync();
    try {
      const next = await request();
      if (state.locked || activeLoad !== owner) return false;
      model = next;
      liveReceivedAt = performance.now();
      stale = false;
      if (!render(drafts)) {
        if (!target && !model.agents.length) statusText('No agents are available to configure.');
        return false;
      }
      statusText(model.setupOnly ? (model.setupCompletionStaged ? 'Backend saved. Restart Messaging from the host to apply.' : '') : !model.agents.length ? 'No agents are available to configure.' : drafts.size ? 'Configuration reloaded. Review your retained edits before saving.' : model.pendingRestart ? 'Saved configuration differs from service startup. Changes explicitly applied live do not require a restart; other saved changes still do.' : '');
      return true;
    } catch (error) {
      if (state.locked || activeLoad !== owner) return false;
      statusText(error.httpStatus === 404
        ? 'Configuration editing is not available in this workspace.'
        : 'Could not load configuration. Try reloading or ask the host administrator.');
      return false;
    } finally {
      // A retired read must not affect the controls for a newer read or save.
      if (activeLoad === owner) {
        retireLoad();
        refresh.hidden = false;
        sync();
      }
    }
  }
  if (entry) {
    container.addEventListener('focusin', () => {
      cancelResizeFocus();
      visibleField = focusedFieldView();
    });
    container.addEventListener('focusout', cancelResizeFocus);
    window.addEventListener('scroll', rememberFocusedField, {passive:true});
    window.addEventListener('resize', restoreFieldAfterResize);
    for (const event of ['wheel','pointerdown','touchmove','keydown']) {
      window.addEventListener(event, noteResizeInteraction, {capture:true,passive:true});
    }
    function openPanel(composerScope) {
      returnComposer = composerScope;
      panel.hidden = false;
      drawAttention();
      entry.setAttribute('aria-pressed', 'true');
      chats.inert = true;
      heading.focus();
      window.scrollTo(0, 0);
    }
    const setupButton = node('button','Set up this agent');
    setupButton.type = 'button';
    setupButton.className = 'welcome-setup';
    const welcome = document.getElementById('welcome');
    welcome.append(setupButton);
    setupButton.addEventListener('click', () => {
      if (state.locked || entry.hidden || !state.selected?.agent) return;
      document.dispatchEvent(new CustomEvent('workspace-configuration-request',{detail:{agent:state.selected.agent,option:'setup'}}));
    });
    document.getElementById('open-setup-only')?.addEventListener('click',() => entry.click());
    entry.addEventListener('click', () => {
      if (state.locked) return;
      openPanel();
      // A generated profile's first-reply observation can change in chat
      // without a manifest revision. Refresh the exact redacted model status
      // on explicit re-entry; load() retains ordinary field drafts.
      if (!attempted || model?.agents?.some(agent=>agent.backends?.some(backend=>backend.harnessGenerated))) void load();
      else void refreshConnectorHealth();
    });
    document.addEventListener('workspace-configuration-request', async event => {
      const {agent, backend, option, invoker} = event.detail ?? {};
      if (state.locked || entry.hidden || !state.agents.includes(agent)) return;
      // Capture unsaved edits before changing the scoped selection. The same
      // authenticated, revision-checked editor performs all writes separately.
      if (busy) {
        status('Configuration is still loading. Try /bridge-config again shortly.');
        return;
      }
      captureDrafts();
      // An unsuccessful reload must not leave another agent's editable form
      // on screen while this navigation claims to target the selected chat.
      forms = [];
      updateCards = [];
      container.replaceChildren();
      requiredTarget = {agent, backend};
      selectedAgent = agent;
      selectedConnector = undefined;
      selectedProfile = backend;
      openPanel(invoker === 'composer' && draftAgent() === agent ? composerFocusScope() : undefined);
      // Fetch a fresh revision before allowing configuration edits for the
      // selected chat agent, even if another agent's editor was already open.
      if (!(await load()) || state.locked || !model) return;
      // Only focus the enrolled preset selector if the owner requested the
      // model/endpoint shortcut and the reviewed target actually exposes it.
      if (option === 'setup') { heading.focus(); return; }
      const target = option === 'backend' ? container.querySelector('#configuration-default-backend')
        : ['model', 'endpoint'].includes(option) && backend === 'soulsteads'
        ? container.querySelector('select[aria-label="Endpoint and model preset"]')
          ?? (option === 'model' ? container.querySelector('[data-configuration-session-default="model"]') : undefined)
        : option === 'model' ? container.querySelector('[data-configuration-session-default="model"]') : undefined;
      (target ?? container.querySelector('#configuration-backend-profile'))?.focus();
    });
    back.addEventListener('click', () => {
      if (saving || state.locked) return;
      clearCredentialInput();
      if (requiredTarget) {
        captureDrafts();
        retireLoad();
        requiredTarget = undefined;
        selectedAgent = selectedConnector = selectedProfile = undefined;
        forms = [];
        updateCards = [];
        container.replaceChildren();
        attempted = false;
      }
      panel.hidden = true;
      drawAttention();
      liveRead=undefined;
      chats.inert = false;
      entry.setAttribute('aria-pressed', 'false');
      window.scrollTo(0, 0);
      const scope = returnComposer;
      returnComposer = undefined;
      if (!restoreComposerFocus(scope)) entry.focus();
    });
    refresh.addEventListener('click', () => { if (!panel.hidden) void load(); });
    setInterval(() => { if (!panel.hidden && !state.locked && !busy && model) for (const update of updateCards) update(); },1000);
    setInterval(() => { void refreshConnectorHealth(); },10000);
    document.addEventListener('workspace-access-cleared', () => {
      cancelResizeFocus();
      clearCredentialInput();
      retireLoad();
      liveRead=undefined;
      model = undefined;
      requiredTarget = undefined;
      returnComposer = undefined;
      selectedConnector = selectedAgent = selectedProfile = undefined;
      forms = [];
      updateCards = [];
      retained.clear();
      connectorDisclosure.clear();
      chats.inert = false;
      entry.hidden = panel.hidden = true;
      setupButton.hidden = true;
      drawAttention();
      container.replaceChildren();
      statusText('');
    });
  }
}
