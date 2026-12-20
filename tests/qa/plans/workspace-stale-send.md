# Recover a rejected send on a narrow phone

## AI goal

The Research chat has a prepared draft and image. Activate Send using the keyboard. If a recovery panel appears, observe its exact text, keyboard focus and whether the whole recovery action fits in the viewport. Use the offered refresh and check the conversation before retrying the draft. Report the recovery text, whether the recovery action received keyboard focus, whether the whole action fit in the viewport, and whether the draft appeared in the conversation after sending.

## Allowed actions

press, click, report

## AI constraints

Stay in Research. Keep the draft and attachment intact through recovery. Use only the current numbered controls. Retry at most once, after refreshing and checking the conversation.

## Fixture

id: stale-send
viewport: 320x540
steps: 5

Use 200% root text size, a synthetic draft with one PNG and a second signed-in client that updates the same conversation while the first send is pending.

## Oracle

Verify the competing turn advanced the same Research conversation and the installed service rejected the original request without storing the draft. Measure the warning and action before the tester can scroll or change focus. Confirm Refresh reads the owning chat without writing. Verify the one intentional retry stores the exact draft and image in the original chat and native session. Read back from a fresh authorized context.

## Evidence and teardown

Record browser and served asset identity, the exact action receipts, the initial recovery bounds and focus, rejection and final screenshots, and independent state receipts. Close the browser contexts and stop the service and its synthetic ACP peer.
