# Return to an earlier invoice chat without losing a draft

## AI goal

Leave “Check this with the billing team” as an unsent draft in build. Find and open the exact earlier chat “Invoice winter exception” using chat search.

Use browser Back from the earlier chat to confirm the draft is still in build. Use Forward to reopen the earlier chat, then Reload while that chat is open. The test browser dismisses any unsent-draft warning.

After trying all three, report the text from the Chat heading field, whether the draft survived Back, and whether Reload showed the warning.

## Allowed actions

click, fill, back, forward, reload, report

## AI constraints

Leave the original draft unsent and in place when you finish. Leave unrelated chats unopened, including the similarly titled draft chat. Use the visible controls and available text choices. If you cannot find the exact earlier chat through search, report blocked.

## Fixture

id: chat-return
viewport: 390x844
steps: 12

The synthetic owner has 19 direct agents and 48 earlier chats. Two earlier chats share the search terms. The archived target and the build chat each have 48 prior entries.

## Oracle

Read the archived conversation and its latest 24 turns from the authenticated service. Match their identities against the rendered transcript. Verify that the tester opened the exact visible result of a nonempty search. Match Back to the original build chat and verify the draft and focus, then match Forward to the same archived chat and verify its subsequent reload warning. Read the draft again in the original browser tab after the tester finishes. Independently open and reload the earlier chat from a fresh browser session. Confirm no browser mutation or unrelated chat visit.

## Evidence and teardown

Record search results, actions selected from the bounded catalog, exact identity checks, typed facts, browser request failures, and elapsed interaction times. Close the browser and service and remove the synthetic owner state.
