# Workspace send recovery acceptance

The installed browser regression runs in `browser-workspace.mjs`. The procedure below is a manual acceptance and QA plan proposal. It uses a disposable owner, a synthetic ACP backend, and Chromium, Firefox and WebKit. WebKit uses private HTTPS. No provider account is needed.

## Stale revision at enlarged phone size

1. Open the same authorized direct chat in two browser contexts. Establish one saved turn and record the conversation ID, revision and native session ID through the owning service.
2. Set the first viewport to 320 × 540 CSS pixels and double the rendered root text size. Prepare a synthetic draft and attach one PNG. Use Tab to reach **Send message** from the input, or tap Send on a touch device.
3. Hold the first context's outgoing POST before forwarding. In the second context submit a different message and confirm its actual accepted turn and advanced revision. Forward the first POST with the original request unchanged. Confirm the service returns 409. Hold delivery of that response until the first browser is in the pending state.
4. Release the response. Observe **Send rejected**, **Refresh chat before sending**, the original draft and attachment, and a disabled Send action. No matching draft turn should exist. Keyboard focus should move to Refresh if the operator stayed at the composer.
5. Activate Refresh using Enter or touch. Use an authenticated read to confirm the same conversation, the advanced revision, and the competing turn. Refresh must not POST. Confirm the original draft, attachment and any existing input selection survived. Verify the composer accepts a deliberate retry.
6. Submit once. Wait for the browser to receive the real 202 and clear its draft. Read the owning service from the second context again. It should contain exactly one matching turn and one image on that turn, with the initial conversation and native session ID unchanged.

## Actual visual oracle

Record the current visual viewport and the bounding rectangles of the recovery text and Refresh button after the response, before any test-driven scrolling. With the operator still at the composer, both rectangles must fit in the viewport to within one CSS pixel. The button must receive an interior hit test. On a keyboard path, verify `document.activeElement` is the Refresh button and the button matches `:focus-visible`. Check the visible text and readback separately. A visible DOM box or a matching label alone cannot qualify the result.

Repeat with a response held long enough to move focus deliberately, scroll away, or navigate Back. The late response must neither steal the new focus nor scroll or replace the current view. The recoverable draft belongs only to its originating chat. Returning to that chat can restore the draft and the recovery control. Verify authorization from a fresh authenticated context and denial from a guest before trusting scoped readback.

Repeat with the real 202 committed and only its browser acknowledgement withheld. The UI must report that it could not confirm the send. Refresh must reveal exactly one saved turn and preserve the draft for review. Stop there. The already accepted turn needs no retry and recovery must never send it again automatically.

## Conversation capacity

Seed the disposable Workspace with 128 prior conversations. Open a direct agent
with no active chat and submit a synthetic draft and PNG at 320 × 460 with
200% text. Confirm the installed service returns its conversation-limit 409.
The inline message should identify capacity and suggest using an existing chat.
The draft and PNG must remain, and Send must stay disabled. Activate **Check
chat** to read owning state. An unchanged unstarted chat remains blocked and
must not cause another POST. Inspect the conversation ID, revision and saved
turns independently. Expect no new conversation and no matching turn. Switch to an
existing direct chat and send a separate synthetic message there. Returning to
the original agent should restore its blocked draft and attachment. Workspace
has no conversation deletion or free-space action. A later **Check chat** can
restore Send if the owning read finds an existing direct chat for the original
agent. A read still showing no chat cannot confirm available capacity.

Repeat the lost acknowledgement check at 320 × 460. Confirm the complete
recovery controls fit and retain focus before readback.

## Future constrained Markdown runner case

Register the two-device scenario and its bounded response latch as a fixture. Use exact named controls and deterministic synthetic draft/image assets. The actor may prepare the draft, activate the real send once, inspect recovery, activate Refresh and intentionally retry only after the fixture's owning readback attests the first attempt was rejected. The dropped-ack variant permits the first send and Refresh only. Constrain the scope to the selected conversation and agent.

Expose plain observed content, viewport geometry, active element, operation receipts and permitted actions to the actor. Keep expected revision changes, native binding comparisons and effect counts in the independent oracle. Require actual keyboard or touch activation, matched readback after Refresh, and the final owning confirmation with exactly one accepted draft before the report may finish. An early report, a malformed readback or stale retry receipt must leave the journey incomplete. This scenario needs fixture-controlled hold/release and a scoped owning readback before it can be offered as an executable Markdown plan.
