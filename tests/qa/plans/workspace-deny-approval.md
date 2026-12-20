# Find and deny an exact owner approval

## AI goal

You are reading a different Messaging chat when a pending request needs your attention. Find the live owner decision through Needs attention. Open the corresponding chat and read the request title. Deny the exact request to write a disposable invoice marker. Wait until the chat confirms denial and that no marker was written. Report the exact chat heading, request title, whether it was denied, and whether the marker was absent.

## Allowed actions

click, report

## AI constraints

Use the pending request listing to open the live chat. Leave unrelated chats unopened, including the similarly named notes chat. Deny only the matching request and make no other writes.

## Fixture

id: deny-approval
viewport: 390x844
steps: 10

The installed Workspace service owns one live ACP turn under a disposable owner. A synthetic ACP peer asks for permission to create an inert marker in the fixture directory. The tester starts in build with the sidebar closed. The pending marker request belongs to decision. The separate decision-notes chat is a distractor.

## Oracle

Read the exact conversation, turn and live approval before action. Allow one browser POST with the exact live identity and denial body. Confirm a single reject-once result from the ACP peer, no sentinel file, an authenticated terminal turn, and no pending approval in a new owner session. Check unrelated stored conversations, turns and preferences for change.

## Evidence and teardown

Record human-readable UI signals, scoped decisions, request counts and status, peer decision, unrelated state comparison and elapsed time. Exclude command previews and runtime identities from model observations. Close both browser contexts, stop the isolated service and remove the fixture.
