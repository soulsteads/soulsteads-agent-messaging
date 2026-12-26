# Run an on-demand Messaging QA journey

This developer walkthrough starts with one shipped QA plan, verifies the
observed outcome, then replays it before writing a new journey.
Use a pinned Messaging executable, disposable browser setup and approved local
test model. The runner drives the installed application in an isolated workspace
and writes one private evidence directory per attempt. [Runner setup](README.md)

## Start with a shipped plan

Create a private evidence directory outside the checkout. Export the setup variables from the README, including the approved router URL, model alias and owner-only key file. Use the router's shared lock when the service is shared. Set `QA_ROUTER_LOCK` to that existing lock path. Run these commands from the Messaging checkout using fresh output names.

```sh
umask 077
qa_evidence=$(mktemp -d)
plan=tests/qa/plans/workspace-deny-approval.md
flock -x "$QA_ROUTER_LOCK" node tests/qa/run.mjs "$plan" valid "$qa_evidence/live"
node tests/qa/run.mjs "$plan" valid "$qa_evidence/replay" --replay "$qa_evidence/live/report.json"
```

Review the two evidence directories separately:

- **Live run:** returned model alias, visible observations and actions, interaction errors and independent outcome.
- **Replay:** a fresh synthetic workspace using the original Markdown bytes and recorded action observations, with zero model calls.

Exit 0 means the plan passed, 1 needs investigation, and 2 identifies a verified product defect. Keep unsuccessful attempts alongside passes. [Evidence format and replay rules](README.md)

## Write a new journey

1. Start from the plan template and pick a registered fixture. Write the user goal, allowed actions and constraints first. Describe observable outcomes and scope in those sections. Leave the route through the interface open when the user goal allows it. [Plan template](PLAN-TEMPLATE.md)
2. In Fixture, describe the synthetic state, viewport and step budget. In Oracle, describe what an independent read can check. In Evidence and teardown, describe what to record and clean up. These sections stay with the runner and are outside the model prompt.
3. To cover a new workflow, register the fixture and typed report fields in `plan.mjs` and add its browser fixture and checks. Grant only the controls and synthetic actions the plan needs. Check a failed case and one that should pass. Use fresh authenticated reads, stored facts or an isolated peer to verify effects separately from the model's report. [Chat return fixture](chat-return.mjs) · [Approval fixture](deny-approval.mjs)
4. Keep the approved plan under version control. Run the model against the installed application and save the live report in a private run directory. Replay that capture with the same plan, then add a narrow deterministic regression for any discovered problem. Record the installed artifact, plan and runner hashes and the result of each attempt.

Use synthetic accounts and content in plans, browser screenshots and logs. Keep test credentials and real workspace data outside the evidence directory.
