# Contributing to agent-teams-mcp

Thanks for your interest. The current project is a Rust Team Mode service where
Claude Code or Codex can lead durable AI-worker teams. One signed localhost
coordinator serves MCP, Web, hooks, and SSE on a fixed port (8786 by default).

## Quick start

```bash
git clone https://github.com/jessepwj/agent-teams-mcp
cd agent-teams-mcp

# Bootstrap dependencies/config for a checkout.
bash scripts/setup.sh
# Windows: powershell -ExecutionPolicy Bypass -File scripts\setup.ps1

cargo build --offline --release --bin team_mode_service
cargo install --path . --force --offline --bin team_mode_service
team_mode_service install-global
```

Fully restart the Claude Code or Codex client after MCP/hook configuration
changes. Rebuilding the coordinator does not reload an already-running client.
For local operation:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File scripts\team-mode-service.ps1 start -Port 8786
team_mode_service --project-root . --port 8786 doctor
```

Do not start `team_mode_mcp`, `team_mode_daemon`, or a standalone Web listener
for normal development. They are compatibility/migration paths. Do not choose a
fallback port when 8786 is occupied; diagnose the owner first.

## Current architecture

- `teamId` is the only durable team routing key.
- `leaderClient + leaderSessionId + leaderBindingGeneration` is durable Leader
  ownership; PID is a live lease only.
- Claude Code and Codex have equal Leader authority.
- Service restart changes live Workers to `dormant`; reuse must resume the exact
  saved Claude/Codex backend session.
- Unexpected Worker exit produces one durable event per `runId` and never
  auto-restarts the Worker.
- `team_mode_service relay` processes are thin stdio adapters. Multiple relays
  are expected; only one coordinator may own the runtime lock/listener.

Read the current facts before changing behavior:

1. `.plans/agent-teams-v2/docs/architecture.md`
2. `.plans/agent-teams-v2/docs/api-contracts.md`
3. `.plans/agent-teams-v2/docs/invariants.md`
4. `.plans/agent-teams-v2/decisions.md` (ADR-031 through ADR-033)

Historical design docs explain prior failure modes but do not override these
files or the byte-identical root `AGENTS.md` / `CLAUDE.md` instructions.

## Project layout

```text
src/
├── backend/                         backend adapters and exact resume
├── bin/
│   ├── team_mode_service.rs         coordinator CLI/entry point
│   ├── team_mode_service/           install/config/doctor modules
│   └── team_mode_service_shell/     relay and hook runtime
├── team_mode/
│   ├── domain/                      team/member/message types
│   ├── service/                     domain services
│   ├── storage/                     durable team data
│   ├── team_registry.rs             global teamId registry
│   ├── runtime_workers.rs           Worker lifecycle/crash sidecar
│   └── mcp/                         nine-tool MCP surface + HTTP transport
├── team_mode_web/                   registry-backed Web read model/routes
└── team_mode_daemon/                legacy compatibility only
scripts/
├── hooks/                           legacy/project-local hook wrappers
└── team-mode-service.ps1            safe fixed-port service control
web/team-mode/                       browser assets and smoke tests
```

## Where to make changes

| Change | Primary locations | Required documentation |
|---|---|---|
| Leader identity/adoption | `domain/team.rs`, `service/team_service.rs`, MCP lifecycle tools | architecture, API contracts, invariants, both root Agent files |
| Worker resume/crash behavior | backend adapters, `runtime_workers.rs`, `agent_loop.rs` | architecture, API contracts, invariants |
| Relay/hooks/global install | `bin/team_mode_service*`, config/hook modules | README, contributing guide, setup skill |
| Team routing/registry | `team_registry.rs`, HTTP transport, storage | architecture, API contracts, invariants |
| Web UI/read model | `team_mode_web/`, `web/team-mode/` | API contracts when routes/DTOs change |
| MCP tool schema | `team_mode/mcp/tools*` | README tool table and API contracts |

Unknown custom MCP wrappers, ambiguous duplicate team IDs, and unverified port
owners must fail closed. Never add a convenience path that silently overwrites,
kills, adopts, or creates a fresh-memory replacement.

## Testing

```bash
python scripts/run_ci.py
node web/team-mode/app.smoke.test.mjs
git diff --check
```

The CI runner covers Golden Rules, `cargo fmt --check`, Clippy with warnings as
errors, both workspace test modes, integration tests, and doctests. For a live
smoke test, create or reconnect to a globally unique team ID, start a Worker,
send an `@mention`, and verify the reply in `/teams/<teamId>` and the durable
Leader queue.

When testing crash behavior, kill a known Worker process only, confirm exactly
one `Worker unexpected exit` notification and no automatic restart, then recover
explicitly with `worker_add(on_existing="reuse")` and verify the session ID is
unchanged.

## Coding and documentation rules

- Use explicit errors; avoid production `.unwrap()`.
- Preserve atomic writes and lock ordering for runtime/registry/team state.
- Treat Windows project text as UTF-8. Re-read apparent mojibake with explicit
  UTF-8 before rewriting a file.
- Keep bearer-token values out of config, logs, docs, and test output.
- Keep `AGENTS.md` and `CLAUDE.md` byte-identical.
- Architecture/API/lifecycle/Agent behavior changes update the current docs and
  Agent prompts in the same change.
- Preserve unrelated user changes in a dirty worktree.

## Before opening a PR

1. Run the full CI and Web smoke test above.
2. Run `team_mode_service --project-root . doctor` against a live smoke setup.
3. Check `git diff --check` and root Agent-file byte equality.
4. Update README plus the relevant current docs.
5. If behavior changes Agent decisions, update `.claude/skills/agent-teams-mcp-setup/`
   and its references.
6. Record durable architecture decisions in `.plans/agent-teams-v2/decisions.md`.

## License

Contributions are licensed under the project's MIT license.
