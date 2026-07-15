# Agent Output Panel Reorder Implementation Plan

> Status: implementation complete and verified on 2026-07-15

Design: `docs/superpowers/specs/2026-07-15-agent-output-panel-reorder-design.md`

## Constraints

- Preserve the existing detail pane and all Agent/session data flow.
- Preserve member-to-recipient and bottom-`@` synchronization.
- Keep persisted `left` and `right` width values compatible.
- Keep the Team Mode coordinator on the fixed port 8786; do not start a
  second service for verification.
- Do not overwrite unrelated uncommitted work.

## Phase 1: Layout And Resizing

1. Move `detailPane` and its existing splitter before `timeline-pane` in the
   workspace DOM.
2. Change the desktop Grid columns to member width, splitter, detail width,
   splitter, and flexible timeline.
3. Change the detail splitter pointer and keyboard deltas so moving right
   increases the middle pane width.
4. Retain stored width keys and current min/max limits.

## Phase 2: Regression Coverage

1. Assert the workspace source order and Grid column order.
2. Update keyboard-resize expectations for the middle detail pane.
3. Exercise pointer dragging in both directions through the smoke harness.
4. Keep existing recipient/detail behavior tests unchanged and passing.

## Phase 3: Verification And Documentation

1. Run the focused Team Mode Web smoke suite.
2. Run `git diff --check` for touched files.
3. Run the full project CI.
4. Mark the design and plan implemented only after all checks pass.

## Completion Result

- All three phases completed.
- Focused Web smoke suite: 48 passed, 0 failed.
- Full project CI: passed.
- Live Web bundle: `ff798f804ea82a2d` on the fixed port 8786.
- Durable Worker sessions restored exactly:
  - `dev-alpha`: `019f5ea6-dad8-74d3-a626-4a99c3d73088`
  - `dev-beta`: `019f5ea6-f04f-7bf0-8bed-f722560e3082`
- Final doctor audit: one verified listener, no duplicate team IDs, no legacy
  daemon, and no Worker requiring lifecycle attention.
