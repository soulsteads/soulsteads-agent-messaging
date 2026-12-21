# Describe the user's intended outcome

## AI goal

Give the tester a user story and identify the facts it must report from the interface.

## Allowed actions

click, report

## AI constraints

State which part of the interface to use and what state the tester should preserve.

## Fixture

id: repository
viewport: 1280x800
steps: 7

Replace the example fixture settings with the registered fixture and bounded viewport and action count. Describe the synthetic setup in this paragraph.

## Oracle

Describe the independent source of truth, the app state to read back and how to distinguish a product defect from an incomplete journey. Implement the typed report fields and exact comparisons for the registered fixture.

## Evidence and teardown

Describe the redacted observations and metrics to retain. Stop the fixture's processes and remove its temporary account and state.
