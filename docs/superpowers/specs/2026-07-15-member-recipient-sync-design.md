# Member List And Composer Recipient Sync

> Status: implemented and verified
> Date: 2026-07-15
> Scope: Team Mode Web member list and message composer only

## Goal

Make the left member list a fast recipient picker without removing its existing
member-detail navigation behavior. A normal click targets one recipient. A
Ctrl/Cmd-modified click builds a multi-recipient selection. The bottom `@`
listbox and left member cards always render the same recipient set.

## Interaction Contract

1. A normal click on a sendable member card:
   - replaces the current recipient set with that member;
   - opens that member in the detail pane;
   - focuses the composer input without changing its draft text.
2. Ctrl+click on Windows/Linux or Cmd+click on macOS toggles that member in the
   current recipient set and opens the clicked member in the detail pane.
3. Modified-click removal must not leave the recipient set empty. If the
   clicked member is the only selected recipient, it remains selected.
4. Changing the bottom multi-select listbox updates recipient markers on the
   left member cards. It does not force the detail pane to jump among multiple
   selected members.
5. Inactive or otherwise non-sendable members remain available for detail
   inspection. Clicking them does not change the recipient set and surfaces a
   short composer status explanation.
6. Neither interaction sends a message. Sending remains an explicit submit or
   Enter action.

## State And Rendering

`state.selectedMemberName` remains the single member shown in the detail pane.
`state.composerMentions` remains the ordered recipient array. The two states
are coordinated by small helpers instead of being merged, because detail is
single-select while recipients may be multi-select.

Member cards expose two independent visual states:

- `active`: the member currently shown in the detail pane;
- `recipient-selected`: a message recipient, reinforced by a visible `@`
  marker and `aria-pressed="true"`.

The bottom native `<select multiple>` remains the canonical keyboard-accessible
recipient control. Rendering filters stale names against current sendable
candidates. If refresh removes every selected recipient, selection falls back
to the lead when available, otherwise the first sendable member.

## Data Flow

### Member card to composer

The card click handler determines whether Ctrl or Meta is held, updates
`selectedMemberName`, updates `composerMentions` using replace or toggle
semantics, updates the member deep link, re-renders the shell, then restores
focus to the composer textarea.

### Composer to member cards

The listbox change handler reads all selected options into
`composerMentions`. If the browser reports an empty selection, it restores the
previous valid selection (or the normal lead/first-member fallback), then
re-renders the left pane and composer. It does not rewrite the message draft.

### Send

`submitComposer` continues to construct one message whose explicit `mentions`
array contains every selected recipient. Existing server-side mention
deduplication remains unchanged.

## Accessibility And Visual Feedback

- Member cards retain native button keyboard focus and visible focus styling.
- The selected-recipient state uses both an `@` label and color/background;
  color is not the only signal.
- Card accessible labels explain normal selection and Ctrl/Cmd multi-select.
- State changes use existing fast color/border transitions and cause no layout
  shift.
- The composer status remains an `aria-live="polite"` region for unavailable
  member feedback.

## Error And Edge Cases

- Preserve valid recipient selection across polling/SSE refreshes.
- Drop only recipients that are no longer sendable.
- Never erase a non-empty composer draft during selection or refresh.
- Do not send to the synthetic Web user.
- Do not change backend APIs, message payload shape, deep-link format, or
  member-detail fetching.

## Verification

Add smoke coverage for:

1. normal member click replacing an existing recipient;
2. Ctrl-click and Meta-click adding another recipient;
3. modified click removing one of several recipients but retaining the last;
4. bottom listbox selection updating left recipient markers;
5. member detail selection remaining distinct from multi-recipient markers;
6. draft preservation and textarea focus after card clicks;
7. inactive member click leaving recipients unchanged with feedback;
8. submit payload containing exactly the selected recipients;
9. refresh fallback when selected recipients disappear.

Run `node web/team-mode/app.smoke.test.mjs`, `git diff --check`, and the project
CI before delivery.

## Implementation Result

- `web/team-mode/app-recipients.js` owns candidate filtering, fallback,
  replace/toggle selection, listbox synchronization, and member activation.
- `app-render.js` renders independent detail-active and recipient-selected
  states; `styles.css` adds the visible `@` marker and stable focus/hover states.
- The baked Web asset registry and smoke harness load the new recipient module.
- 45 Web smoke tests pass, including exact multi-recipient submit payloads.
- Full project CI passes: Golden Rules, formatting, Clippy, default tests, and
  `team-mode-web` feature tests.
- Live verification on bundle `f684563236c577b0` covered normal click,
  Ctrl-click add/remove, bottom-list reverse sync, draft preservation, and a
  clean no-send final state.
