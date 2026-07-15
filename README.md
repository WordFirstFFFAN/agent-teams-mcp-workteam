<p align="right">
  <a href="README.zh-CN.md">中文文档 →</a>
</p>

<p align="center">
  <em>An MCP server that lets Claude Code or Codex lead a team of AI workers, with live worker-to-leader delivery and an observable web UI.</em>
</p>

<p align="center">
  <a href="https://github.com/jessepwj/agent-teams-mcp/blob/main/LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue.svg"></a>
  <img alt="Rust" src="https://img.shields.io/badge/rust-1.85%2B-orange.svg">
  <img alt="MCP" src="https://img.shields.io/badge/protocol-MCP-purple.svg">
  <img alt="Tests" src="https://img.shields.io/badge/tests-350%2B%20passing-brightgreen.svg">
  <img alt="Push" src="https://img.shields.io/badge/worker--reply%20%E2%86%92%20lead-%7E50ms-brightgreen.svg">
</p>

# agent-teams-mcp

A Rust [MCP](https://modelcontextprotocol.io) server that lets a Claude Code or Codex session **lead** a durable team of AI workers. Leader hooks deliver worker replies automatically. If hooks are unavailable, messages remain durable and can be read with `inbox_read`. MCP and the live Web UI share the configured singleton port; a team opens at `http://127.0.0.1:8786/teams/<teamId>` by default.

## Install

Prerequisites: Rust 1.85+, Node.js 14+.

```bash
git clone https://github.com/jessepwj/agent-teams-mcp
cd agent-teams-mcp
cargo install --path .
team_mode_service install-global
```

Fully restart the client that will act as Leader. In Claude Code, `/mcp` should show `team-mode connected`. For Codex, trust the project and restart Codex so `~/.codex/config.toml` and `~/.codex/hooks.json` are loaded.

The default local run path is `scripts/team-mode-service.ps1 start`, which starts one global `team_mode_service` and exposes MCP at `http://127.0.0.1:8786/mcp`. The port is fixed by `--port` or `TEAM_MODE_PORT`; automatic fallback ports are deliberately disabled.

`install-global` upgrades known legacy Codex entries that directly launch `team_mode_mcp` to the managed `team_mode_service relay` block. It refuses to overwrite an unrecognized custom `mcp_servers.team-mode` wrapper; remove or merge that entry explicitly, then run the installer again. When developing from a checkout, also install the freshly built relay on `PATH` with `cargo install --path . --force --offline --bin team_mode_service` before restarting Codex workers.

> **The one pitfall to remember:** any edit to `.mcp.json` or `.claude/settings.json` needs a full CC restart. `/mcp reconnect` does NOT reload hooks. See [Troubleshooting](#troubleshooting).

## Why this exists

Claude Code exposes MCP tool calls but does not auto-react to MCP `resources/updated` notifications. The official [Channels API](https://code.claude.com/docs/en/channels) needs claude.ai OAuth — many people run Claude Code with an API key.

This project uses Claude Code and Codex `Stop` / `PostToolUse` hooks to push worker replies into the active Leader session:

```
Worker reply or crash
  → service appends to .agent-teams/<team>/lead_pending.jsonl
  → the Leader client's Stop/PostToolUse hook fires
  → hook drains the per-team file, writes stderr, exits 2
  → the Leader receives the durable notification
```

Median end-to-end latency: ~50 ms. No polling, no token burn.

## Architecture

```
┌───────────────────────────────────────────────────┐
│  Claude Code or Codex — the LEADER                │
│  client-neutral relay ──► 127.0.0.1:8786/mcp     │
│  .claude/ or .codex/ ──► lifecycle hooks         │
└──────────────┬────────────────────────────────────┘
               │ Streamable HTTP
┌──────────────▼────────────────────────────────────┐
│  team_mode_service (durable localhost daemon)     │
│   • 9 MCP tools                                   │
│   • TeamService / MessageService / InboxService   │
│   • Worker subprocess orchestrator                │
│   • MCP + Web UI on the same :8786 listener       │
│   • Storage under .agent-teams/<team>/            │
└──────────────┬────────────────────────────────────┘
               │ spawns
   ┌───────────┼───────────┬──────────────┐
   ▼           ▼           ▼              ▼
 alice       bob        carol         lead-pending
(claude)   (codex)    (gemini)      (per-team queue)
```

The service stays up across Leader-client reconnects and owns all worker state. Teams are bound by global `teamId`, not by a transient process or port. The original Leader session reconnects automatically; a different session must call `team_adopt` with the current binding generation.

## What's in the box

- **9 MCP tools** — `team_create / team_list / team_adopt / team_delete / worker_add / worker_list / worker_remove / send_message / inbox_read`.
- **Push to the lead's terminal** — replies arrive as `<system-reminder>` automatically. No polling.
- **Live web UI** (`127.0.0.1:8786/teams/<teamId>`) — three-pane layout, per-sender colors, `@mention` highlighting, full Claude Code / Codex JSONL session transcripts, sticky composer for human input.
- **Client-neutral Leader** — Claude Code and Codex are supported, with automatic detection and `TEAM_MODE_LEADER_CLIENT=claude|codex` override.
- **Multi-backend workers** — `claude-code` / `codex` / `gemini-cli`.
- **Strict routing** — `@mention` validation, caller-attributed senders, workers can only send into their bound team. No forging.
- **Global team identity** — one durable service hosts multiple projects and routes every team-scoped request through the global `teamId` registry.
- **Exact worker resume** — service restart marks live workers `dormant`; reconnecting the original Leader resumes only the saved backend session. Failed exact resume becomes `needs_attention`, never a silent fresh-memory worker.
- **Durable crash delivery** — an unexpected Worker exit becomes `crashed`, is queued to the Leader with run ID/reason/log, and is not automatically restarted.
- **Mid-turn delivery** — when the lead is busy with tools, replies surface via `PostToolUse` hook within ~3 s instead of waiting for turn end.
- **Full Rust unit, integration, and doctest regression suite.**

## MCP tools

| Tool | Required | Optional | Purpose |
|---|---|---|---|
| `team_create` | `name` | `cwd` | Create team; lead member auto-added. Auto-launches web UI. |
| `team_list` | — | — | List globally registered teams with Leader session status and binding generation. |
| `team_adopt` | `team`, `expected_generation` | — | Explicitly transfer a dormant team to a different Leader session. |
| `team_delete` | `name` | — | Stop workers + remove team. Returns `shutdown_failures`. |
| `worker_add` | `team`, `name` | `adapter`, `model`, `cwd`, `system_prompt`, `env`, `on_existing` | Spawn worker. `on_existing` required if profile exists. |
| `worker_list` | `team` | — | List workers with `running/dormant/crashed/needs_attention/stopped` lifecycle state. |
| `worker_remove` | `team`, `name` | — | Soft-remove; profile retained. |
| `send_message` | `team`, `text` | — | Send into the team room. `sender` derived from caller. `@mention` required. |
| `inbox_read` | `team` | `limit`, `unread_only`, `auto_ack` | Pull-mode fallback for audits. Not the canonical channel. |

Full schemas are in [`.plans/agent-teams-v2/docs/api-contracts.md`](.plans/agent-teams-v2/docs/api-contracts.md).

## Backend matrix

| | `claude-code` | `codex` | `gemini-cli` |
|---|---|---|---|
| Persistent process | ✓ | ✓ | — (per-turn) |
| `session_id` capture | ✓ | ✓ (thread.id) | — |
| Web UI session transcript | ✓ | ✓ | — |
| Full-access mode | ✓ (`bypassPermissions`) | ✓ (`danger-full-access`) | n/a |
| Multi-turn memory | native | native | rolling 50-turn window |

Exact resume after a service restart is supported for Claude Code and Codex. Gemini CLI cannot guarantee backend-session identity, so reuse fails closed as `needs_attention`.

Claude Code workers need `CLAUDE_CODE_GIT_BASH_PATH` on Windows (auto-detected from common Git paths; set manually if non-standard). On Windows MSVC, source `vcvars64.bat` before starting the service so workers inherit the MSVC linker — easiest way is to use `scripts/team-mode-service.ps1 start`.

Managed Codex workers default to UTF-8 language-runtime variables. On Windows, the Codex `PreToolUse` hook routes PowerShell/CMD commands through `utf8-exec`, which configures UTF-8 console and file-command defaults. Set `TEAM_MODE_CODEX_UTF8_HOOK=0` to disable command rewriting.

## Troubleshooting

`send_message` returns success but no `<system-reminder>` arrives. Triage in this order:

1. **Did you fully restart the client after changing hooks?** Check `.claude/settings.json` for Claude or `.codex/hooks.json` / `~/.codex/hooks.json` for Codex. Codex project hooks also require a trusted project.
2. **Is the worker actually replying?** `tail -f ~/.team-mode/runtime/service.log` should show appends to `lead_pending`. If not, the backend CLI may be missing from PATH.
3. **Is the Stop hook firing?** `tail -f .agent-teams/.lead-pending-wake.log` should show injection lines. None → hook not loaded → step 1.
4. **Still stuck?** See the current [API/error contracts](.plans/agent-teams-v2/docs/api-contracts.md) and [runtime invariants](.plans/agent-teams-v2/docs/invariants.md), then run `team_mode_service --project-root . doctor`.

For duplicate ports, stale runtime files, registry conflicts, legacy project daemons, or dormant/crashed workers, run `team_mode_service --project-root . doctor`. `doctor --repair` migrates legacy daemon-owned workers to `dormant` for exact resume and removes verified or stale Team Mode metadata. It only stops live processes that pass Team Mode health/runtime/process-identity checks; unrelated or ambiguous processes are never killed.

## Codex as Leader

Supported. `install-global` installs the Codex MCP relay plus `Stop`, `PostToolUse`, and Windows `PreToolUse` hooks. Detection priority is CLI override, `TEAM_MODE_LEADER_CLIENT`, then process-tree detection. Unknown clients degrade to durable inbox delivery without dropping messages.

Successful Codex hook calls write capability heartbeats under `.agent-teams/runtime/leader-hooks/`. Missing heartbeats mean live delivery is unverified; `inbox_read` remains the fallback.

## Agent and maintainer context

AI agents must read the byte-identical root `AGENTS.md` / `CLAUDE.md` before
changing Team Mode. Current runtime facts live in
`.plans/agent-teams-v2/docs/{architecture,api-contracts,invariants}.md`; ADR-033
supersedes historical PID/project ownership. The project setup prompt source is
`.claude/skills/agent-teams-mcp-setup/` and must be updated whenever Leader,
team identity, recovery, hook, or Worker behavior changes.

## Development

```bash
git clone https://github.com/jessepwj/agent-teams-mcp
cd agent-teams-mcp
bash scripts/setup.sh    # or: powershell -ExecutionPolicy Bypass -File scripts\setup.ps1
cargo test --offline
cargo build --release --bin team_mode_service
```

Adding a backend? See `src/backend/{claude_code,codex,gemini}.rs` for reference impls. `AgentLoop` drives all backends uniformly. Read [`CONTRIBUTING.md`](CONTRIBUTING.md) for conventions.

Design docs worth reading:
- [`.plans/agent-teams-v2/decisions.md`](.plans/agent-teams-v2/decisions.md) — ADRs for current HTTP service + async wake
- [`.plans/agent-teams-v2/docs/architecture.md`](.plans/agent-teams-v2/docs/architecture.md) — current coordinator, hook, identity, and recovery architecture

## Credits

Derived from and builds on [`github.com/ZhangHanDong/agent-teams-rs`](https://github.com/ZhangHanDong/agent-teams-rs) (MIT, © 2025 Zhang Han Dong), which provides the core runtime, backends, and domain. This fork adds:

- The Stop-hook + `asyncRewake` push architecture
- A global single-port localhost service that survives Leader reconnects
- The live web UI (per-sender colors, session transcripts, human-in-the-loop)
- Per-team data layout, unified `members.json` v=1, caller-attributed senders
- Global `teamId` routing, exact session resume, crash hooks, explicit Leader adoption, and Windows Codex UTF-8 protection

## License

MIT — see [`LICENSE`](LICENSE).
