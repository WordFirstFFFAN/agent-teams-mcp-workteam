# Client-Neutral Leader and Codex UTF-8 Design

Status: implemented on 2026-07-15; recorded as ADR-032

This is design history. Current behavior is authoritative in
`.plans/agent-teams-v2/docs/{architecture,api-contracts,invariants}.md`.

Date: 2026-07-13

## Context

The current Team Mode implementation treats Claude Code as the only supported
leader client. Workers may use Claude Code, Codex, or Gemini, but team ownership,
process liveness, hook installation, pending-message routing, diagnostics, and
documentation use Claude-specific names and assumptions.

Current Codex releases support project and user lifecycle hooks, including
`Stop`, `PostToolUse`, and `PreToolUse`. This makes it possible to provide the
same worker-to-leader delivery model for Codex without introducing a separate
message broker.

Codex workers on Windows also encounter Chinese text corruption when shell
commands rely on the Windows PowerShell or CMD default code page. The app-server
JSON protocol is already UTF-8; the unreliable boundary is primarily shell
execution and BOM-less text-file decoding.

## Goals

- Make `leader` a client-neutral team role.
- Allow Claude Code or Codex to own and operate a team.
- Detect the current leader client automatically, with an explicit override.
- Deliver worker messages to both Claude and Codex leaders through hooks.
- Preserve existing Claude behavior and existing on-disk team data.
- Prevent common Chinese-text corruption in managed Codex workers on Windows.
- Fail visibly and preserve messages when real-time delivery is unavailable.

## Non-Goals

- Supporting Gemini CLI as a leader in this change.
- Replacing the file-backed message and pending queues.
- Building a remote or multi-host leader broker.
- Reworking the legacy workflow-oriented architecture.
- Guaranteeing interception of Codex shell paths that Codex hooks do not expose.
- Changing worker model selection, permission defaults, or team task semantics.

## Chosen Approach

Introduce a client-neutral leader identity and small client adapters. Keep the
existing service, file queues, and hook-based delivery architecture.

The alternatives rejected were:

1. Extending Claude-named fields with Codex conditionals. This is smaller but
   preserves the incorrect architectural assumption that Claude is the leader.
2. Driving leader sessions from an independent background broker. This would
   avoid hooks but requires new session-control protocols and substantially
   expands the scope.

## Leader Identity Model

Add a serializable `LeaderClient` enum:

```text
claude
codex
unknown
```

The normalized runtime identity is:

```text
LeaderIdentity
  client: LeaderClient
  process_pid: Option<u32>
  session_id: Option<String>
  project_root: PathBuf
```

The `Team` aggregate gains:

```text
leaderClient
leaderPid
leaderSessionId
```

### Backward Compatibility

- Continue deserializing `ownerCcPid`.
- If `leaderPid` is absent and `ownerCcPid` is present, normalize it to
  `leaderPid` and infer `leaderClient=claude`.
- During one compatibility release, serialize `ownerCcPid` as a mirror of
  `leaderPid` in addition to the new fields.
- All runtime decisions use the normalized identity, never the deprecated
  field directly.
- Existing team directories, messages, members, and pending queues remain in
  place and require no destructive migration.

## Client Detection and Overrides

Detection priority is:

1. Explicit CLI argument or `TEAM_MODE_LEADER_CLIENT` environment variable.
2. Client-specific installed MCP command/header helper argument.
3. Process-tree detection.
4. `unknown` with real-time delivery disabled.

Client-specific configuration should pass the identity explicitly even though
the user experiences this as automatic detection:

```text
Claude config -> team_mode_service relay --leader-client claude
Codex config  -> team_mode_service relay --leader-client codex
```

The process-tree fallback recognizes Claude (`claude`, qualifying `node`
launches) and Codex (`codex`, `codex-cli`) processes. Generic `node` processes
must not be classified as Claude without additional Claude-specific evidence.

## HTTP Context

Add the following headers:

```text
X-Team-Mode-Leader-Client
X-Team-Mode-Leader-Pid
X-Team-Mode-Leader-Session
```

Continue accepting `X-Team-Mode-Owner-CC-Pid`. New headers take precedence.
The HTTP layer converts either representation into `LeaderIdentity` before
calling tool or service code.

Internal MCP arguments follow the same normalized naming:

```text
_leader_client
_leader_pid
_leader_session_id
```

`_owner_cc_pid` remains an accepted compatibility argument.

## Team Ownership and Liveness

Team ownership remains one active team per leader process per project. The key
changes are:

- Use `leaderPid` instead of Claude-specific ownership names.
- Verify that the process name matches `leaderClient` when the client is known.
- Accept both Claude and Codex process stems in watchdog and hook liveness code.
- Rebind an existing active team when the previous leader process is dead.
- Never bind an unrecognized shell-wrapper or unrelated IDE process as leader.

Lock and cache files become client-neutral:

```text
stop-hook-<leader-pid>.lock
.leader-identity.<client>.<session-id>.json
.leader-sessions.json
```

Readers temporarily accept the previous `.cc-identity.*` and
`.lead-sessions.json` names.

## Hook Installation

### Claude

Preserve the existing `.claude/settings.json` integration and its current
`Stop`/`PostToolUse` behavior.

### Codex

Install or merge `.codex/hooks.json` for project installs and
`~/.codex/hooks.json` for global installs. Project hooks only operate in trusted
projects, so installation output must state that requirement.

The managed Codex entries are:

- `Stop`: `team_mode_service hook async-wake --leader-client codex`
- `PostToolUse`: `team_mode_service hook mid-turn --leader-client codex`
- `PreToolUse` for Bash on Windows: the UTF-8 command adapter described below.

Existing user hook entries are retained. If an existing managed Team Mode hook
has a conflicting command or incompatible shape, installation fails with the
exact file and event name instead of overwriting it.

## Worker-to-Leader Message Delivery

The durable path remains:

```text
worker send_message
  -> messages.jsonl
  -> lead_pending.jsonl
  -> leader-specific hook invocation
  -> leader model context
```

The queue format remains client-neutral. Routing uses the normalized team
leader identity.

### Stop Delivery

Both current Claude and Codex hooks support continuation through exit code `2`
and a reason on stderr. The existing async-wake polling loop can therefore be
shared after its Claude-specific identity and liveness assumptions are removed.

### Mid-Turn Delivery

Both clients accept `PostToolUse` JSON containing
`hookSpecificOutput.additionalContext`. Rendering is selected by the client
adapter so future wire-format differences remain isolated.

### Codex Hook Capability Handshake

The public Codex documentation does not provide a stable minimum version that
can safely be used as a hook-support cutoff. Installation therefore does not
guess support from a version string.

Each managed leader hook writes a small capability heartbeat after Codex invokes
it successfully:

```text
.agent-teams/runtime/leader-hooks/<client>-<leader-pid>.json
```

The record includes client, PID, session id, event name, and last invocation
time. Delivery state is reported as `configured`, `verified`, or `degraded`.

If hook support cannot be verified or hook invocation later becomes stale:

- Team creation and worker execution remain enabled.
- The response clearly states that real-time leader delivery is unverified or
  unavailable.
- Pending and inbox messages remain durable.
- The leader is instructed to use `inbox_read`.
- The system does not start an undocumented background session-control loop.

## Message-Loss Rules

- Pending entries are never deleted before they have been parsed and a valid
  client hook payload has been constructed.
- A failed render or malformed event restores the claimed pending file or
  preserves its entries in a retry file.
- Concurrent hooks retain the existing atomic-rename ownership mechanism.
- Malformed individual JSONL lines are logged and preserved for diagnostics;
  valid sibling entries remain deliverable.

## Codex UTF-8 Policy

The solution uses three layers because no single mechanism covers all shell and
file paths.

### Layer 1: Managed Process Environment

Before spawning a managed Codex worker, set defaults unless the caller supplied
an explicit value:

```text
PYTHONUTF8=1
PYTHONIOENCODING=utf-8
LANG=C.UTF-8
LC_ALL=C.UTF-8
```

`LANG` and `LC_ALL` are applied where supported. User-supplied worker environment
values take precedence.

### Layer 2: Windows PreToolUse Command Adapter

Add a `team_mode_service utf8-exec` subcommand. The Codex `PreToolUse` hook
rewrites supported Windows Bash tool calls to execute through this adapter.
The original command is transferred using a binary-safe encoding rather than
shell interpolation.

For PowerShell, the adapter initializes:

```powershell
$utf8 = [System.Text.UTF8Encoding]::new($false)
[Console]::InputEncoding = $utf8
[Console]::OutputEncoding = $utf8
$OutputEncoding = $utf8
$PSDefaultParameterValues['Get-Content:Encoding'] = 'utf8'
$PSDefaultParameterValues['Set-Content:Encoding'] = 'utf8'
$PSDefaultParameterValues['Out-File:Encoding'] = 'utf8'
```

For explicit CMD commands, it applies code page 65001 before executing the
original command. Exit status, stdout, and stderr are forwarded unchanged.

The rewrite is idempotent and can be disabled with
`TEAM_MODE_CODEX_UTF8_HOOK=0`.

Codex documentation notes that `PreToolUse` does not intercept every newer
`unified_exec` path. The next layer covers that gap behaviorally.

### Layer 3: Codex Worker Instructions

The managed Codex worker system prompt receives a concise Windows invariant:

- Treat project text as UTF-8.
- Use structured or encoding-aware readers.
- On Windows PowerShell, use `Get-Content -Encoding UTF8` when the hook cannot
  guarantee command rewriting.
- Do not repair apparent mojibake by rewriting source files until the file has
  been read through an explicit UTF-8 path.

## Error Handling

- Unknown leader client: create the team without real-time push and return a
  configuration warning.
- Conflicting hook configuration: fail installation without changing the file.
- Dead leader process: archive or allow takeover using the existing ownership
  rules, generalized to both clients.
- Hook runtime unavailable: retain pending entries and log the client, team,
  session, and retry path.
- Codex hooks configured but not yet observed: report `configured/unverified`,
  preserve pending entries, and expose a doctor command that checks config and
  the capability heartbeat without claiming end-to-end delivery succeeded.
- UTF-8 adapter unavailable: execute without rewrite only when explicitly
  configured; otherwise fail the tool call with an actionable message.
- Existing Claude installations must continue working without a new mandatory
  configuration field.

## Testing Strategy

### Unit Tests

- Deserialize legacy `ownerCcPid` teams and normalize them as Claude leaders.
- Round-trip new leader fields and compatibility mirror fields.
- Test explicit override, adapter argument, process detection, and unknown
  detection precedence.
- Test new and legacy HTTP header precedence.
- Test Claude and Codex liveness matching and PID-reuse protection.
- Test hook configuration merging without deleting user hooks.
- Test both client renderers for `Stop` and `PostToolUse`.
- Test pending-file restoration when rendering fails.
- Test UTF-8 command wrapping, idempotence, disable override, and exit-code
  forwarding.

### Integration Tests

- Claude leader creates a team and receives a worker reply through the existing
  path.
- Codex leader creates a team and receives a worker reply through `Stop`.
- Codex leader receives a reply during a tool-heavy turn through `PostToolUse`.
- A Codex installation whose hooks never produce a capability heartbeat creates
  a team, receives an unverified/degraded warning, and reads the reply through
  `inbox_read` without data loss.
- Claude and Codex leaders in the same project receive only their own teams'
  pending messages.
- Restart and rebind behavior works for both clients.

### Encoding Tests

- Read a BOM-less UTF-8 file containing Chinese text on Windows.
- Read and write a file whose path contains Chinese characters.
- Round-trip Chinese worker messages through MCP, `messages.jsonl`,
  `lead_pending.jsonl`, and both hook payloads.
- Verify PowerShell and explicit CMD output remains valid UTF-8.
- Verify a disabled UTF-8 hook leaves the original command unchanged.

### Regression Gates

- Existing Claude hook tests remain unchanged or are generalized without losing
  assertions.
- Existing MCP, Web, SSE, worker lifecycle, and project-isolation tests pass.
- README and Chinese README describe the client-neutral leader model.
- `CLAUDE.md` and `AGENTS.md` remain synchronized.
- Golden Rules and the standard Rust CI pipeline pass.

## Documentation Changes

- Replace "Lead must be Claude Code" with a client-neutral support table.
- Document automatic detection and `TEAM_MODE_LEADER_CLIENT` override.
- Document Codex capability verification, fallback, and trusted-project
  requirement.
- Add a Windows Chinese-text troubleshooting section.
- Rename Claude-specific diagnostics labels where they represent generic leader
  state, while preserving legacy field explanations during migration.

## Rollout Order

1. Introduce the compatibility data model and normalized HTTP context.
2. Generalize ownership, watchdog, diagnostics, and cache naming.
3. Add Codex MCP and hook installation.
4. Generalize pending-message injection and failure recovery.
5. Add the UTF-8 process defaults, command adapter, and worker instructions.
6. Update documentation and run the full regression suite.

## Acceptance Criteria

- A trusted project can be opened in either Claude Code or Codex, create a team,
  add workers, and receive worker replies without manually reading the inbox.
- Automatic client detection works for the managed Claude and Codex configs;
  explicit override wins.
- Existing Claude teams and installations continue to work.
- Codex installations without a working hook capability handshake degrade
  without message loss.
- BOM-less UTF-8 Chinese files and Chinese team messages survive the managed
  Codex path without mojibake in the covered Windows shell paths.
- No user hook configuration is silently overwritten.
