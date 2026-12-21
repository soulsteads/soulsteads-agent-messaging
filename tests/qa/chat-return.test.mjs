import assert from 'node:assert/strict';
import {execFile} from 'node:child_process';
import {createHash} from 'node:crypto';
import {mkdtemp, readFile, realpath, writeFile} from 'node:fs/promises';
import {join} from 'node:path';
import test from 'node:test';
import {fileURLToPath} from 'node:url';
import {promisify} from 'node:util';

const exec = promisify(execFile);
const plan = fileURLToPath(new URL('./plans/workspace-chat-return.md', import.meta.url));
const runner = fileURLToPath(new URL('./run.mjs', import.meta.url));
const root = process.env.QA_BROWSER_REGRESSION_ROOT;
const positive = [
  {action: 'fill', label: 'Message', optionLabel: 'Check this with the billing team'},
  {action: 'click', label: 'Agents'},
  {action: 'fill', label: 'Find chats', optionLabel: 'winter'},
  {action: 'click', label: 'Invoice winter exception · research (archived)', scope: 'invoice-final'},
  {action: 'back', label: 'Browser Back', scope: 'invoice-final'},
  {action: 'forward', label: 'Browser Forward', scope: 'build'},
  {action: 'reload', label: 'Browser Reload', scope: 'invoice-final'},
];
const claim = {action: 'report', outcome: 'completed',
  facts: {earlierChat: 'Invoice winter exception', draftPreserved: true, reloadWarning: true}};

test('installed chat return accepts a short query and rejects stale draft or warning evidence',
  {skip: !root && 'Set QA_BROWSER_REGRESSION_ROOT to a private evidence directory to run the installed browser control'},
  async t => {
    const evidence = await mkdtemp(join(await realpath(root), 'chat-return-regression-'));
    const planSha256 = createHash('sha256').update(await readFile(plan)).digest('hex');
    const cases = [
      {name: 'short-query', actions: positive, exit: 0, draft: true, warning: true},
      {name: 'cleared-after-warning', actions: [...positive, positive[4],
        {action: 'fill', label: 'Message', optionLabel: 'Clear field'}, positive[5]],
      exit: 1, draft: false, warning: true},
      {name: 'only-warned-before-return', actions: [...positive.slice(0, 4), positive[6], ...positive.slice(4, 6)],
        exit: 1, draft: true, warning: false},
    ];
    for (const check of cases) {
      await t.test(check.name, async () => {
        const output = join(evidence, check.name);
        const trace = `${output}.json`;
        await writeFile(trace, JSON.stringify({
          kind: 'fixture-replay-v1', fixture: 'chat-return', variant: 'valid', planSha256,
          actions: [...check.actions, claim],
        }), {mode: 0o600});
        let code = 0;
        try { await exec(process.execPath, [runner, plan, 'valid', output, '--fixture-replay', trace]); }
        catch (error) { code = error.code; }
        assert.equal(code, check.exit);
        const {model, outcome, teardown} = JSON.parse(await readFile(join(output, 'report.json'), 'utf8'));
        assert.equal(outcome.status, check.exit === 0 ? 'passed' : 'navigation_failed');
        assert.deepEqual(outcome.searchedTarget, {query: 'winter', step: 4});
        assert.equal(outcome.finalOriginDraft, check.draft);
        assert.equal(outcome.facts.reloadWarning, check.warning);
        assert.deepEqual(outcome.browserMutations, []);
        assert.equal(model.calls, 0);
        assert.equal(teardown, true);
      });
    }
  });
