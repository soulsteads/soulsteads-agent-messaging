# Markdown browser QA

Use this developer guide to evaluate a real Messaging UI journey in a disposable
browser and workspace. A Markdown plan defines the user goal, allowed actions
and constraints. The tester sees a redacted accessibility snapshot and numbered
visible controls, chooses one action and sees its resulting screen.

**Evidence is separate from the tester's report.** An independent oracle checks
the real application against facts such as Git identity, HTTP responses, settings
revisions and a second browser session.

For a first live run, a recorded replay and a walkthrough for extending a plan, use the [onboarding guide](ONBOARDING.md).

## Run from a clean checkout

Use Linux with user namespaces, Bubblewrap, Git, Node.js 22 or newer installed as system Node or through Linuxbrew, and Playwright. Supply an installed Messaging binary for qualification. To check a local build, build it with `cargo build --locked --bin soulsteads-messaging` and point the runner to that executable.

Set up Playwright in a private directory outside the checkout and give Chromium the system libraries required by Playwright. If you already have supported Chromium installed, set `QA_CHROMIUM` to `/usr/bin/chromium`, `/usr/bin/chromium-browser` or `/opt/google/chrome/chrome`. Otherwise, download Chromium for the isolated run.

```sh
umask 077
qa_tools=$(mktemp -d)
npm install --prefix "$qa_tools" playwright
export QA_PLAYWRIGHT_ROOT="$qa_tools/node_modules"
export QA_BROWSER_CACHE="$qa_tools/browsers"
PLAYWRIGHT_BROWSERS_PATH="$QA_BROWSER_CACHE" "$QA_PLAYWRIGHT_ROOT/.bin/playwright" install chromium

export QA_MESSAGING="/absolute/path/to/installed/soulsteads-messaging"
export QA_MODEL_BASE_URL="http://127.0.0.1:8000/v1"
export QA_MODEL="your-local-model-alias"
export QA_MODEL_KEY_FILE="/absolute/path/to/owner-only-model-key"
```

Use a Chat Completions endpoint on numeric IPv4 loopback and a dedicated test credential. Supply the bearer in a regular file readable only by its owner. You can set `QA_DISABLE_THINKING=1` when the endpoint supports the optional chat-template setting. Use an external lock if the local model service is shared.

```sh
qa_evidence=$(mktemp -d)
node tests/qa/run.mjs tests/qa/plans/workspace-repository.md orphan "$qa_evidence/orphan"
node tests/qa/run.mjs tests/qa/plans/workspace-repository.md valid "$qa_evidence/valid"
node tests/qa/run.mjs tests/qa/plans/mobile-settings-recovery.md valid "$qa_evidence/mobile"
node tests/qa/run.mjs tests/qa/plans/workspace-chat-return.md valid "$qa_evidence/chat-return"
node tests/qa/run.mjs tests/qa/plans/workspace-deny-approval.md valid "$qa_evidence/deny"
node tests/qa/run.mjs tests/qa/plans/workspace-stale-send.md valid "$qa_evidence/stale-send"
node --test tests/qa/*.test.mjs
```

The launcher creates a new evidence directory per run:

- `report.json`: executable, plan and runner hashes, counts, the tester's typed facts, and independently observed outcomes.
- Optional `final.png`: the last screen of the synthetic browser session.

| Exit status | Meaning |
|---|---|
| 0 | The plan passed. |
| 1 | The journey or fixture needs investigation. |
| 2 | The oracle verified a product defect. |

The outcome status distinguishes inaccurate reports, incomplete journeys,
fixture failures, and inference failures. Inspect it alongside the exit status.

The live report records the requested model and each model identifier returned by the Chat Completions server. A mismatched or missing response identity stops the run before its decision is applied. With an aliasing router this identifier describes the routed response alias. Replay records zero inference calls and has no requested or observed model.

## Replay a recorded run

Replay needs the binary and browser setup but makes zero model calls.

1. Use the byte-identical original Markdown plan and original runner report,
   with its plan digest and action observations intact.
2. If the plan changed, restore the original file or run a new test. A missing,
   malformed or mismatched plan digest prevents startup.
3. Legacy reports can replay recorded UI actions for independent readback when
   their plan and action identities are present. Their prose verdict cannot
   qualify a pass.

```sh
node tests/qa/run.mjs tests/qa/plans/mobile-settings-recovery.md valid "$qa_evidence/mobile-replay" \
  --replay "$qa_evidence/mobile/report.json"
```

Replay finds controls by their exact recorded label and action. It resolves an option from the original observation by exact label and, when recorded, its value. Current option order may differ. Missing, ambiguous, disabled or changed options stop the replay. The browser checks the selected identity again before acting. An exhausted trace or stale control is recorded in `decisionFailure`. When the independent oracle has already verified an actual product defect, the run preserves that verdict and exits 2.

When the runner provides a control scope, replay also requires that scope in the recorded observation. Scope identifies an allowed synthetic chat, browser-history state or exact approval. Replaying a denial creates a new synthetic live request and permits one denial of that request. Restore the original plan bytes when replaying its capture. The report records the runner and installed executable digests so you can compare results across revisions.

## Run a hand-authored fixture trace

Use `--fixture-replay` for an explicit offline trace of a shipped plan. The trace declares `kind: fixture-replay-v1`, the plan fixture and variant, its exact `planSha256`, and the actions. Name controls with `label`, choices with `optionLabel`, and include the recorded `scope` for scoped controls. Reports follow the same typed schema and independent checks as live reports. An explicit fixture trace has no model activity.

```sh
plan=tests/qa/plans/mobile-settings-recovery.md
plan_hash=$(sha256sum "$plan" | cut -d ' ' -f 1)
cat > "$qa_evidence/fixture.json" <<EOF
{"kind":"fixture-replay-v1","fixture":"settings-recovery","variant":"valid","planSha256":"$plan_hash","actions":[{"action":"click","label":"Agents"},{"action":"click","label":"Settings"},{"action":"select","label":"Default agent on open","optionLabel":"build"}]}
EOF
node tests/qa/run.mjs "$plan" valid "$qa_evidence/fixture" --fixture-replay "$qa_evidence/fixture.json"
```

This short example exits 1 with `replay_exhausted` after verifying the named selection. The trace does not save settings or include a report.

## Write a plan

Follow the section order and choose a registered fixture and actions. The goal should state what a user needs to accomplish and what they should report. Give enough context to judge completion. Leave the route through the interface for the tester to discover. [Template](PLAN-TEMPLATE.md) · [Pilot plans](plans)

The **Fixture**, **Oracle**, and **Evidence and teardown** sections document the test work. The selected fixture implementation performs setup and checks. Markdown contains prose and validated fixture metadata. Supporting a new product workflow usually means adding an explicit fixture, mapping narrowly scoped browser controls, and writing an independent oracle. Convert a repeatable finding into a deterministic regression, then keep the AI plan for exploratory coverage.

A completed report must give the exact named facts and data types for that plan. Repository checks compare the displayed repository and branch separately. Mobile settings checks compare the observed conflict, save success, default agent, and progress setting. The verifier renders human-readable evidence from what it observed. Prose, wrong values, malformed reports and blocked reports cannot qualify a pass.

Chat return accepts only catalogued synthetic text in the search and draft fields. Its live model selects a registered function for a visible control. The runner validates that selection and passes the browser's observed result back with the corresponding tool call. Replay uses the recorded action identities. The runner records the original query and rendered search results at the exact row's activation, before the app changes chats. A settled search that omits the exact archived match is a product defect when an authenticated read independently confirms the archive and its expected turns. The runner also checks the returned chat and draft, an actual browser reload warning, and the exact archived transcript after reload in a fresh owner session. The tester's original reload is cancelled if a warning appears, preserving the page-session draft.

The approval plan exposes a single deny control. The sandbox accepts one browser POST to the exact live synthetic conversation, turn and request with a denial body. Its local ACP peer can record an inert marker in the fixture directory. The oracle reads the peer's rejection, verifies the marker is absent and checks the terminal turn in a fresh owner session. The original browser must also show the exact terminal reply in the originating chat and turn. Model observations contain the request title and visible status, with command previews omitted.

The stale-send plan starts in Research with a synthetic draft and image at 200% text size. A second owner session advances the chat while the exact first send is held, and the installed service rejects that unchanged request. The runner records the warning, viewport bounds and keyboard focus before any recovery action. After a read-only Refresh confirms the current conversation, the plan allows one intentional retry. A fresh owner session and the deterministic ACP peer confirm one stored draft with the exact image. See `rejection.png` for the view before the tester interacts with the recovery panel.

To run the installed chat-return regression with the browser setup above, point `QA_BROWSER_REGRESSION_ROOT` at an existing private evidence directory and run `node --test tests/qa/chat-return.test.mjs`. It uses zero model calls and preserves reports for the short query, the cleared draft, and a warning observed before returning.

With the same settings, run `node --test tests/qa/visibility.test.mjs` for search and denial controls. These tests use zero model calls and preserve normal and fault-injected Chromium results for the installed service. The fault cases alter only the original synthetic browser's rendered view.

## Run limits and isolation

The Linux runner mounts the executable, browser tools and plan read-only. Its app and browser use a private network namespace and temporary account. Browser requests can reach only the permitted fixture paths. Guest and authenticated readbacks verify the session boundary. The host process holds the model credential, sends bounded Chat Completions requests, and passes the bounded response back to the isolated worker. The model receives synthetic visible UI text and the model-facing plan fields. The worker accepts only validated actions for current numbered controls or a typed report. A control decision can be read from a single trailing JSON line while the preceding commentary is discarded. A report requires a standalone JSON object. Control numbers expire after one observation. Three rejected live decisions on the same browser observation end the attempt. Some fixtures accept a completed report only after the requested observations. A blocked report is always available. Teardown stops the owned server and browser and removes the temporary profiles and workspace.

Run against a synthetic fixture. Keep accounts, existing profiles, model keys and private projects out of plans and evidence. The browser runner is opt-in. Deterministic Rust and browser regression checks remain the release gates.
