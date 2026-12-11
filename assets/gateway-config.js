const names = {
  telegram: 'Telegram', matrix: 'Matrix', mattermost: 'Mattermost', web: 'Web widget',
  slack: 'Slack', discord: 'Discord', whatsapp: 'WhatsApp',
};
const health = {
  unknown: 'Unknown',
  receiving: 'Receiving platform updates',
  retrying: 'Transport retrying',
  listening: 'Listener bound',
  stopped: 'Connector group stopped or failed to start',
};
const cards = document.getElementById('connectors');
const status = document.getElementById('status');
const refresh = document.getElementById('refresh');

function element(tag, text) {
  const node = document.createElement(tag);
  node.textContent = text;
  return node;
}

function card({platform, availability, bindings}) {
  const item = document.createElement('li');
  item.className = 'panel connector-card';
  item.append(element('h3', names[platform]));
  if (!bindings.length) {
    const message = {
      available: 'Disabled · No enabled binding in loaded configuration',
      legacy_only: 'Available in single-agent service configuration',
      unavailable_in_build: 'Unavailable in this build',
    };
    item.append(element('p', message[availability]));
  }
  for (const binding of bindings) {
    const details = document.createElement('dl');
    for (const [label, value] of [
      ['Loaded configuration', 'Enabled'],
      ['Health', health[binding.health]],
      ['Account', binding.account ?? 'Unknown'],
      ['Routes to', binding.agent],
    ]) {
      details.append(element('dt', label), element('dd', value));
    }
    item.append(details);
  }
  return item;
}

async function load() {
  refresh.disabled = true;
  cards.replaceChildren();
  status.textContent = 'Loading connectors…';
  try {
    const response = await fetch('/api/config', {cache: 'no-store'});
    if (!response.ok) throw new Error();
    const {connectors} = await response.json();
    cards.replaceChildren(...connectors.map(card));
    status.textContent = '';
  } catch {
    status.textContent = 'Could not read gateway status. Check your workspace sign-in and try again.';
  } finally {
    refresh.disabled = false;
  }
}

refresh.addEventListener('click', load);
window.addEventListener('pagehide', event => { if (event.persisted) cards.replaceChildren(); });
window.addEventListener('pageshow', event => { if (event.persisted) void load(); });
void load();
