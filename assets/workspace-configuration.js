{
  const panel = document.querySelector('#workspace-configuration');
  const container = document.querySelector('#configuration-fields');
  const notice = document.querySelector('#configuration-status');
  const refresh = document.querySelector('#configuration-refresh');
  const endpoint = '/api/configuration';
  const connectorLabels = new Map([
    ['telegram', 'Telegram'], ['matrix', 'Matrix'], ['mattermost', 'Mattermost'], ['web', 'Web chat'],
    ['slack', 'Slack'], ['discord', 'Discord'], ['whatsapp', 'WhatsApp'],
  ]);
  const request = (method = 'GET', body) => api(endpoint, method, body);
  let model, busy = false, stale = false, attempted = false;
  let forms = [];
  const node = (tag, text) => {
    const element = document.createElement(tag);
    if (text !== undefined) element.textContent = text;
    return element;
  };
  const equal = (a, b) => JSON.stringify(a) === JSON.stringify(b);
  const statusText = (message) => { notice.textContent = message; };
  function sync() {
    container.setAttribute('aria-busy', String(busy));
    refresh.disabled = busy || state.locked;
    for (const form of forms) {
      form.fieldset.disabled = busy || state.locked;
      form.save.disabled = busy || stale || !Object.keys(form.changes()).length;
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
    const write = (value) => {
      if (field.kind === 'boolean') input.checked = !!value;
      else input.value = field.kind === 'list' ? (value ?? []).join('\n') : (value ?? '');
    };
    write(field.value);
    return {key: field.key, input, read, write};
  }
  function addForm(parent, key, fields, makeBody) {
    const element = node('form'), fieldset = node('fieldset');
    const save = node('button', 'Save changes');
    save.type = 'submit';
    const baseline = new Map(fields.map(f => [f.key, f.read()]));
    const changes = () => Object.fromEntries(fields.filter(f => !equal(f.read(), baseline.get(f.key))).map(f => [f.key, f.read()]));
    const result = node('p'); result.setAttribute('role', 'status');
    const form = {key, fields, baseline, changes, fieldset, save, result};
    for (const f of fields) {
      const label = node('label');
      label.append(node('span', f.label), f.input);
      fieldset.append(label);
    }
    fieldset.append(save, result);
    element.append(fieldset);
    parent.append(element);
    forms.push(form);
    element.addEventListener('input', () => { result.textContent = ''; sync(); });
    element.addEventListener('change', sync);
    element.addEventListener('submit', async (event) => {
      event.preventDefault();
      const edits = changes();
      if (state.locked || busy || stale || !Object.keys(edits).length || !element.reportValidity()) return;
      busy = true;
      result.textContent = 'Saving…';
      sync();
      try {
        const next = await request('PATCH', {revision: model.revision, ...makeBody(edits)});
        if (state.locked) return;
        model = next;
        for (const f of fields) baseline.set(f.key, f.read());
        result.textContent = 'Saved. Restart the service to apply.';
        statusText('Saved changes are waiting for a service restart.');
      } catch (error) {
        if (state.locked) return;
        if (error.httpStatus === 409) {
          stale = true;
          result.textContent = 'The host configuration changed. Reload configuration and review your retained edits before saving.';
        } else {
          result.textContent = 'Could not save. Your edits are still here. Check the values or ask the host administrator.';
        }
      } finally {
        busy = false;
        sync();
      }
    });
  }
  function render(drafts = new Map(), open = new Set()) {
    forms = [];
    container.replaceChildren();
    for (const agent of model.agents) {
      const group = node('details');
      group.dataset.configurationSection = JSON.stringify([agent.id]);
      group.open = open.has(group.dataset.configurationSection) || model.agents.length === 1;
      group.append(node('summary', agent.id));
      container.append(group);
      const input = node('select');
      for (const backend of agent.backends) {
        const option = node('option', backend.label + (backend.available ? '' : ' (host setup required)'));
        option.value = backend.id;
        option.disabled = !backend.available;
        input.append(option);
      }
      input.value = agent.defaultBackend;
      addForm(group, JSON.stringify([agent.id, 'backend']), [{
        key: 'backend', label: 'Default backend', input, read: () => input.value,
        write: value => { if ([...input.options].some(o => o.value === value && !o.disabled)) input.value = value; },
      }], ({backend}) => ({kind: 'backend', agent: agent.id, backend}));
      for (const connector of agent.connectors) {
        const section = node('details');
        section.dataset.configurationSection = JSON.stringify([agent.id, 'connector', connector.id]);
        section.open = open.has(section.dataset.configurationSection);
        section.append(node('summary', connectorLabels.get(connector.id) || connector.id));
        group.append(section);
        if (connector.unavailable || !connector.fields?.length) {
          section.append(node('p', connector.unavailable || 'No settings can be edited here.'));
          continue;
        }
        if (typeof connector.credentialConfigured === 'boolean') {
          section.append(node('p', connector.credentialConfigured
            ? 'Credentials are configured on the host. Connection not tested here.'
            : 'Set up this connector’s credentials on the host before enabling it.'));
        }
        addForm(section, section.dataset.configurationSection,
          connector.fields.map(field => ({...control(field), label: field.label})),
          values => ({kind: 'connector', agent: agent.id, connector: connector.id, values}));
      }
    }
    for (const form of forms) {
      const edits = drafts.get(form.key);
      if (edits) for (const field of form.fields) if (Object.hasOwn(edits, field.key)) field.write(edits[field.key]);
    }
  }
  async function load() {
    if (busy || state.locked) return;
    attempted = busy = true;
    const drafts = new Map(forms.map(form => [form.key, form.changes()]).filter(([, edits]) => Object.keys(edits).length));
    const open = new Set([...container.querySelectorAll('details[open]')].map(d => d.dataset.configurationSection));
    statusText('Loading configuration…');
    sync();
    try {
      const next = await request();
      if (state.locked) return;
      model = next;
      stale = false;
      render(drafts, open);
      statusText(!model.agents.length ? 'No agents are available to configure.' : drafts.size ? 'Configuration reloaded. Review your retained edits before saving.' : model.pendingRestart ? 'Saved changes are waiting for a service restart.' : '');
    } catch (error) {
      if (state.locked) return;
      statusText(error.httpStatus === 404
        ? 'Configuration editing is not available in this workspace.'
        : 'Could not load configuration. Try reloading or ask the host administrator.');
    } finally {
      busy = false;
      refresh.hidden = false;
      sync();
    }
  }
  if (panel) {
    panel.addEventListener('toggle', () => { if (panel.open && !attempted) void load(); });
    refresh.addEventListener('click', () => { void load(); });
    document.addEventListener('workspace-access-cleared', () => {
      model = undefined;
      forms = [];
      panel.open = false;
      container.replaceChildren();
      statusText('');
    });
  }
}
