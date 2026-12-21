import {chromium as playwright} from '/tools/node_modules/playwright/index.mjs';

export const chromium = {
  async launch(options) {
    const browser = await playwright.launch(options);
    let first = true;
    return {
      version: () => browser.version(),
      close: () => browser.close(),
      async newContext(contextOptions) {
        const context = await browser.newContext(contextOptions);
        if (!first) return context;
        first = false;
        if (process.env.QA_VISIBILITY_FAULT === 'unavailable-search-readback') {
          const get = context.request.get.bind(context.request);
          const seen = new Set();
          context.request.get = (url, options) => {
            if (url.startsWith('/api/conversations/')) {
              if (seen.has(url)) throw new Error('Synthetic archive readback is unavailable');
              seen.add(url);
            }
            return get(url, options);
          };
        }
        // Only the original browser is altered. The server and independent owner still see the real results.
        await context.addInitScript(fault => {
          const search = '#conversation-search';
          let manualRows = [];
          let matchingAgent;
          if (fault.startsWith('archive-selection-')) {
            document.addEventListener('input', event => {
              if (!event.target.matches(search)) return;
              // Capture unaffected manual rows before the real combined search filters its list.
              manualRows = [...document.querySelectorAll('#conversations > li')].filter(row =>
                !row.textContent.toLowerCase().includes(event.target.value.toLowerCase()));
              const row = document.querySelector('#agents > li');
              if (row && event.target.value) {
                matchingAgent = row.cloneNode(true);
                const button = matchingAgent.querySelector('button');
                button.dataset.agent = event.target.value;
                button.textContent = event.target.value;
              }
            }, {capture: true});
          }
          if (fault === 'wrong-query' || fault === 'later-wrong-query') {
            const replaced = fault === 'wrong-query' ? 'winter' : 'invoice winter exception';
            document.addEventListener('input', event => {
              if (event.target.matches(search) && event.target.value === replaced) event.target.value = 'summer';
            }, {capture: true});
            if (fault === 'wrong-query') return;
          }
          const touched = new WeakSet();
          new MutationObserver(() => {
            if (fault.endsWith('search') || fault.startsWith('archive-selection-') ||
                fault === 'later-wrong-query' || fault === 'unavailable-search-readback') {
              if (document.querySelector(search)?.value !== 'winter') return;
              const exact = document.querySelector('#conversations [aria-label="Invoice winter exception · research (archived)"]');
              const similar = document.querySelector('#conversations [aria-label="Invoice winter exception draft · research (archived)"]');
              if (!exact || !similar || touched.has(exact)) return;
              touched.add(exact);
              const row = exact.closest('li');
              const status = document.querySelector('#conversation-results');
              if (fault === 'archive-selection-manual' || fault === 'archive-selection-manual-late' ||
                  fault === 'archive-selection-agent-match') {
                const showManual = () => {
                  status.textContent = fault === 'archive-selection-agent-match' ? '1 of 19 agents' : 'No agents match your search.';
                  if (fault === 'archive-selection-agent-match') document.querySelector('#agents').append(matchingAgent);
                  document.querySelector('#conversations').append(...manualRows);
                };
                if (fault === 'archive-selection-manual-late') exact.addEventListener('pointerdown', showManual, {once: true});
                else showManual();
              } else if (fault === 'archive-selection-blank') {
                status.textContent = '';
              } else if (fault === 'archive-selection-inconsistent') {
                status.textContent = '0 direct, 1 earlier';
              } else if (fault === 'archive-selection-mixed') {
                status.textContent = '1 direct, 2 earlier';
                document.querySelector('#agents').append(matchingAgent);
              } else if (fault === 'archive-selection-unknown-omission') {
                row.remove();
                // The rendered status still claims two earlier results. Their omission is undetermined.
              } else if (fault === 'archive-selection-empty') {
                row.remove();
                similar.closest('li').remove();
                document.querySelector('#history').hidden = true;
                status.textContent = 'No chats or agents match your search.';
              } else if (['partial-search', 'later-wrong-query', 'unavailable-search-readback'].includes(fault)) {
                row.remove();
                status.textContent = '0 direct, 1 earlier';
              } else if (fault === 'collapsed-search') {
                document.querySelector('#history').open = false;
              } else if (fault === 'restored-search' || fault === 'late-omission-search') {
                const restored = fault === 'restored-search';
                row.hidden = restored;
                status.textContent = restored ? '0 direct, 1 earlier' : '0 direct, 2 earlier';
                // The next menu action happens after the fill receipt. No timer race with CI load.
                document.querySelector('#toggle-conversations').addEventListener('click', () => {
                  row.hidden = !restored;
                  status.textContent = restored ? '0 direct, 2 earlier' : '0 direct, 1 earlier';
                }, {once: true});
              } else {
                row.hidden = true;
                setTimeout(() => { row.hidden = false; }, 200);
              }
              return;
            }
            for (const row of document.querySelectorAll('#transcript > li')) {
              if (!row.querySelector('.chat-agent .message')?.textContent.includes('Denied. No marker was written.')) continue;
              if (fault === 'wrong-turn') row.dataset.turnId = 'different-turn';
              else row.remove();
            }
          }).observe(document, {subtree: true, childList: true});
        }, process.env.QA_VISIBILITY_FAULT);
        return context;
      },
    };
  },
};
