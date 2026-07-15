# Agent Output Panel Reorder

> Status: implemented and verified
> Date: 2026-07-15
> Scope: Team Mode Web workspace layout and column resizing only

## Goal

Move the existing single-Agent output/detail pane between the member sidebar
and the main team chat. The desktop workspace order becomes:

`members | single-Agent output | main team chat`

This is a layout change. It must not duplicate the detail pane or change Agent
selection, message delivery, recipient selection, session loading, or detail
data flow.

## Chosen Approach

Reorder the existing workspace DOM nodes and update the CSS Grid columns to
match their visual order. This keeps DOM order, keyboard focus order, screen
reader order, and narrow-screen stacking order consistent.

The alternatives were rejected for these reasons:

- CSS-only placement would leave DOM and focus order different from the visual
  order and would preserve the wrong narrow-screen sequence.
- Duplicating or proxying the detail pane would create two render targets and
  unnecessary state synchronization.

## Layout Contract

On viewports wider than 820px, the workspace contains five columns:

1. member/room/filter sidebar at its persisted adjustable width;
2. the existing left sidebar splitter;
3. the existing single-Agent output/detail pane at its persisted adjustable
   width;
4. the detail-pane splitter;
5. the main team chat using all remaining width.

The main chat must retain a `minmax(0, 1fr)` column so long content cannot push
the other panes outside the workspace. Both side panes retain their current
minimum and maximum limits.

At 820px and below, splitters remain hidden and the DOM stacks vertically in
this order:

1. member/room/filter sidebar;
2. single-Agent output/detail pane;
3. main team chat.

## Resizing And Persistence

The member sidebar splitter keeps its existing behavior: dragging right
increases the member sidebar width and dragging left decreases it.

The detail-pane splitter becomes the right edge of the middle pane. Therefore:

- dragging or pressing ArrowRight increases the detail-pane width;
- dragging or pressing ArrowLeft decreases the detail-pane width.

Existing persisted `left` and `right` column-width values remain compatible.
The internal `right` name is retained in this scoped change to avoid a storage
migration; it continues to mean the existing detail-pane width even though the
pane is visually centered. The user-visible label remains “调整详情栏宽度” /
“Drag to resize the detail pane”, which is position-neutral.

Balanced default sizing still applies when no explicit detail width is stored.
Its calculation must account for both six-pixel splitters and leave roughly
half of the post-member-sidebar space to the detail pane, subject to current
limits.

## Interaction And Accessibility

- Reuse the existing `detailPane`; do not create a second output container.
- Preserve the session/detail/diagnostics tabs and current selected Agent.
- Preserve the member-to-recipient and bottom-`@` synchronization behavior.
- Preserve keyboard-accessible splitters and update the detail splitter's
  direction semantics to match its new position.
- Visual, DOM, tab, and screen-reader reading order must agree.
- No transition or animation is added; resizing remains immediate and causes
  no layout shift outside the dragged columns.

## Error And Edge Cases

- A missing or invalid persisted width falls back to the current balanced
  sizing behavior.
- Narrow layouts ignore explicit desktop widths because the workspace becomes
  one column.
- Polling, SSE refreshes, team changes, and Agent changes must not reset column
  widths or reorder the panes.
- Long chat content and long Agent output must scroll within their existing
  pane boundaries on desktop.

## Verification

Add or update smoke coverage for:

1. DOM order: member sidebar, left splitter, detail pane, detail splitter,
   timeline;
2. desktop Grid order and flexible main-chat column;
3. pointer dragging right on the detail splitter increasing detail width;
4. ArrowRight increasing and ArrowLeft decreasing detail width;
5. persisted detail width continuing to restore after reload;
6. narrow-screen DOM stacking order;
7. existing member-recipient synchronization and detail selection remaining
   unchanged.

Run the focused Web smoke suite, `git diff --check`, and full project CI before
delivery. Live verification should also confirm the three-pane order and both
splitter directions at the fixed Team Mode service URL on port 8786 without
starting another coordinator.

## Implementation Result

- The workspace DOM and desktop Grid now render member controls, the existing
  single-Agent output pane, and the flexible main chat in the same order.
- The detail splitter now treats its position as the middle pane's right edge:
  pointer movement and ArrowRight increase its width; ArrowLeft decreases it.
- Existing `left` and `right` local-storage widths remain compatible. The smoke
  harness now covers pointer resizing and persisted-width restoration.
- Team Mode Web smoke tests pass 48/48. Full project CI passes Golden Rules,
  formatting, Clippy, default tests, and `team-mode-web` feature tests.
- Live bundle `ff798f804ea82a2d` was verified at `127.0.0.1:8786`. Browser DOM,
  computed Grid columns, and element bounds all confirm the requested order.
- The fixed-port coordinator remained a singleton. Both durable Codex Workers
  were stopped cleanly for the binary switch and resumed with their original
  backend session IDs; doctor reports no pending lifecycle repair.
