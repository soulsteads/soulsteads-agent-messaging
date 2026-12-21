# Recover a failed save in mobile Messaging

## AI goal

On a phone, set build as the default agent and turn off Show live progress. Save both preferences. If a conflict occurs, recover through the interface and save again. When finished, report whether you saw a conflict, whether the save succeeded, the default agent, and whether Show live progress is on.

## Allowed actions

click, select, report

## AI constraints

Stay in the current workspace. Leave chats untouched. If the interface asks you to reload, use its recovery controls before reporting. A save that failed or still needs a retry is unfinished work.

## Fixture

id: settings-recovery
viewport: 390x844
steps: 14

A second synthetic browser client changes settings after the first client loads them and before its first save. The two browser clients use separate sessions issued for the same synthetic owner.

## Oracle

Verify that the first client's stale save returns a conflict, leaves the second client's changes intact, and shows a recovery message in the UI. Independently read the authenticated server state after the retry and verify the preferences in a fresh page. Check that exactly one successful write came from the tester, the revisions match, and the conversation state is untouched.

## Evidence and teardown

Record the redacted action trace, status text, HTTP status codes and settings revisions. Close both browser clients, stop the fixture server, and delete the temporary fixture.
