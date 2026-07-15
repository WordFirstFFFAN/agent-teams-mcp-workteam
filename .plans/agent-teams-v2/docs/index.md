# agent-teams-v2 Current Documentation Index

> BOOK_INDEX. Updated 2026-07-15 for the durable global Team Mode runtime.
> This index lists files that actually exist in the repository.

## Read First

AI agents changing Team Mode read in this order:

1. Root `AGENTS.md` or `CLAUDE.md` (the files must be byte-identical).
2. `architecture.md` for topology, identity, lifecycle, and operations.
3. `api-contracts.md` for endpoints, headers, tools, and failure contracts.
4. `invariants.md` before implementation or review.
5. `../decisions.md` for decision history, especially ADR-031 through ADR-033.

If an older plan, prompt, comment, or ADR conflicts with these current files,
the current files and ADR-033 win.

## Current Files

| File | Purpose | Authority |
|---|---|---|
| `architecture.md` | Global coordinator, registry, Leader identity, Worker lifecycle, Web/operations, UTF-8 | Current architecture |
| `api-contracts.md` | HTTP/MCP endpoints, identity headers, nine tools, install and crash contracts | Current external behavior |
| `invariants.md` | Non-negotiable runtime, identity, recovery, safety, and documentation rules | Review/implementation gate |
| `../task_plan.md` | Current milestone plus retained historical task log | Project status/navigation |
| `../decisions.md` | ADR index and full decision records | Decision history |

## Current Runtime Snapshot

- Leader: Claude Code or Codex; the role has identical authority in both clients.
- Coordinator: one signed `team_mode_service`, one fixed configured listener,
  default `127.0.0.1:8786`.
- Relay: `team_mode_service relay` is a thin stdio adapter and may exist once per
  client/Worker; it owns no port or durable state.
- Team identity: globally unique `teamId`; project path is discovery/create
  context only. `projectId` is not identity.
- Leader identity: `leaderClient + leaderSessionId +
  leaderBindingGeneration`; PID is a live lease.
- Worker recovery: service restart produces `dormant`; Claude/Codex reuse must
  resume the exact saved backend session. Failure is `needs_attention`.
- Crash handling: one durable event/Leader notification per Worker `runId`, no
  automatic restart.
- Web: `/teams/{teamId}` on the same 8786 listener as MCP/health/SSE.
- Windows Codex: managed UTF-8 environment plus optional `utf8-exec` command
  guard. Apparent mojibake is re-read explicitly before source modification.

## Active Decision Map

- ADR-020/021: durable HTTP service and blocking dispatch boundary.
- ADR-022/024/025: durable lead-pending queue, Web events, and safe migration.
- ADR-026/027/028/029: global installation, relay discovery, caller PID
  reference point, and hook base URL.
- ADR-031: one async-wake long-poll hook per Leader process.
- ADR-032: client-neutral Leader and Codex UTF-8 boundary.
- ADR-033: global `teamId`, fixed-port singleton, durable Leader session, exact
  Worker resume, idempotent crash notification, and safe legacy reconciliation.

ADR-023 (PID rebind) and ADR-030 (project-root ownership) are historical and
superseded by ADR-033 for session-aware teams. Their compatibility parsing and
discovery context remain, but new code must not restore PID/project ownership.

## Design And Execution History

These files explain why the current model exists. They are not current runtime
instructions:

- `../../../docs/superpowers/specs/2026-07-13-client-neutral-leader-and-codex-utf8-design.md`
- `../../../docs/superpowers/specs/2026-07-14-durable-team-global-singleton-design.md`
- `../../../docs/superpowers/plans/2026-07-14-durable-team-global-singleton-plan.md`
- `../backend-dev/task-v3.1-project-isolation/` (pre-ADR-033 implementation history)

## Agent Prompt Sources

- Root runtime rules: `../../../AGENTS.md` and `../../../CLAUDE.md`.
- Team setup generator: `../../../.claude/skills/agent-teams-mcp-setup/SKILL.md`.
- Worker prompt/reference sources:
  `../../../.claude/skills/agent-teams-mcp-setup/references/`.
- Runtime Worker protocol injection: `../../../src/team_mode/mcp/tools/worker.rs`.
- Codex UTF-8 invariant injection: `../../../src/backend/codex.rs`.

Any change to Leader authority, identity, ports, recovery, hooks, messaging, or
Worker lifecycle updates the relevant current docs and Agent prompt sources in
the same task.

## Terminology

- **Leader**: durable Claude/Codex session holding the team binding.
- **Worker**: managed backend profile plus a current runtime `runId`.
- **Coordinator**: the only `team_mode_service` process owning the listener and
  global runtime lock.
- **Relay**: short-lived/per-client stdio adapter to the coordinator.
- **Registry**: `~/.team-mode/registry/teams.json`, mapping global team IDs to
  authoritative team data directories.
- **Legacy daemon**: old project-level `team_mode_daemon`; migration/rollback
  only and never the default runtime.

## Maintenance Gates

- Update this index when current files or prompt sources move.
- Keep `AGENTS.md` and `CLAUDE.md` byte-identical.
- Run old-rule scans for Claude-only Leader, Web 8787, project/PID ownership,
  and fresh-memory recovery after architecture changes.
- Run `python scripts/run_ci.py`, the Web smoke suite, and `git diff --check`.
