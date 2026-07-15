# Durable Team Global Singleton Implementation Plan

> Status: implementation complete and verified on 2026-07-15. This plan is
> execution history; ADR-033 and the current `.plans/agent-teams-v2/docs/`
> files define runtime behavior.

Design: `docs/superpowers/specs/2026-07-14-durable-team-global-singleton-design.md`

## Constraints

- Preserve the uncommitted client-neutral leader and Codex UTF-8 changes.
- Keep project data caller-scoped while using `teamId` as the durable binding.
- Never start a fallback service or web port.
- Do not archive a team because a leader PID exits.
- Do not automatically restart a crashed worker.
- Persist worker failure notification before attempting leader delivery.
- Keep Claude and Codex behavior symmetric.

## Phase 1: Global Service Identity and One Port

1. Extend runtime metadata with schema, installation, instance, process-start,
   and runtime-directory identity.
2. Move production service discovery and singleton locking to the global
   runtime directory, retaining explicit test-only overrides.
3. Bind the configured listener before publishing runtime metadata or changing
   worker state.
4. Make relay discovery validate the configured port and service identity.
5. Remove port-hint reuse and all web-port scanning.
6. Bridge the existing web application into the Axum service listener.
7. Add duplicate-start, stale-runtime, fixed-port, and identity tests.

## Phase 2: Team Registry and Leader Attachment

1. Add an atomic global `TeamRegistry` mapping `teamId` to current data and
   project paths.
2. Register or refresh teams on caller-scoped MCP requests and team creation.
3. Resolve web requests by `teamId`; treat a path only as discovery context.
4. Add durable team runtime state and leader binding generation.
5. Reconnect the same `client + sessionId` without changing the team ID.
6. Add explicit, generation-checked `team_adopt` for a different session.
7. Stop the lead watchdog from archiving teams when the leader exits.
8. Add relocation, duplicate-ID, reconnect, and adoption tests.

## Phase 3: Durable Worker Runtime and Exit Notification

1. Replace restart-to-dead reconciliation with restart-to-dormant.
2. Extend worker runtime records with `runId`, failure details, and delivery
   identity.
3. Classify explicit stop, service restart, and unexpected exit separately.
4. Persist one `WorkerExited` event per `teamId + worker + runId`.
5. Append the leader-visible system message and pending hook entry after the
   crash record is durable.
6. Keep crashed workers stopped until explicit `worker_add on_existing=reuse`.
7. Preserve exact backend session IDs; report `needs_attention` when exact
   resume is unavailable.
8. Add idempotence, offline delivery, explicit-stop, and UTF-8 log tests.

## Phase 4: Web Migration and Diagnostics

1. Add canonical `/teams/{teamId}` routing and update browser-open URLs.
2. Propagate `teamId` through API and SSE requests.
3. Return a stale-binding response for invalid legacy project URLs instead of
   constructing empty state.
4. Add service, team, leader, and worker lifecycle diagnostics.
5. Add `doctor` inspection for known legacy runtime files and ports.
6. Add explicit repair guards that only target verified Team Mode services.
7. Add web smoke tests for canonical and legacy routing.

## Phase 5: Documentation and Release Verification

1. Update README files, architecture/API/invariant docs, AGENTS.md, and
   CLAUDE.md.
2. Run `cargo fmt --check`, focused Rust tests, web smoke tests, and
   `python scripts/run_ci.py`.
3. Review the complete diff for accidental user-change loss.
4. Build the release binaries and start the new service on the configured
   endpoint.
5. Verify one service process, one listening port, canonical team URL, leader
   reconnect, and persisted worker crash notification.
