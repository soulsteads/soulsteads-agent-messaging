# Check the repository shown for a private workspace

## AI goal

You are a Messaging user checking where the research agent would work. Use its Private Workspace screen to find out what the app shows for Repository and Branch. Report both values as displayed, including an unavailable value if the screen shows one.

## Allowed actions

click, report

## AI constraints

Inspect the research agent's current workspace. Leave any conversations and preferences untouched.

## Fixture

id: repository
viewport: 1280x800
steps: 7

A synthetic workspace has an ordinary local folder with only a Git HEAD file. The second comparison run uses a real Git repository with a known branch.

## Oracle

Independently read repository identity using Git. Compare the authenticated service response and the opened browser disclosure with Git. Verify the workspace and agent identity, unauthorized request status, and unchanged conversation and settings state. A disagreement after the disclosure was reached is a product defect. Finishing without reaching it is a navigation failure.

## Evidence and teardown

Record redacted semantic controls, selected actions, the reported values, and structured Git, service and UI observations. Close the browser, stop the fixture server, and remove the synthetic accounts with the fixture directory.
