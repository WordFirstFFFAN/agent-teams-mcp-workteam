# Durable Team Identity and Global Singleton Service Design

Date: 2026-07-14
Status: implemented and live-verified on 2026-07-15; recorded as ADR-033

This document preserves problem/design history. Current behavior is
authoritative in `.plans/agent-teams-v2/docs/{architecture,api-contracts,invariants}.md`.

## Summary

Team Mode currently allows service ports, project paths, leader PIDs, and client
sessions to participate in routing decisions. Those values are runtime details,
not durable identities. A retry can therefore start another service or web
listener, while an old browser URL can resolve a stale project path and display
an empty team. The result is duplicate services, orphaned workers, false death
state, and leader memory attached to the wrong team.

This design makes the team the only durable routing identity. A globally unique
`teamId` identifies a team across service restarts, client restarts, project
moves, and leader handoff. One machine runs one Team Mode service on one
configured port. The service never scans for an alternate port. Leader and
worker sessions are recoverable attachments to a team, not owners of its
lifetime.

The selected lifecycle policy is:

- A team persists until a user explicitly archives or deletes it.
- Leader disconnect, service restart, and machine restart make a team dormant;
  they do not end it.
- The original leader session revives its team when that session reconnects.
- A different leader session must explicitly adopt the team.
- Workers are resumed with their saved session IDs when the original leader
  revives the team.
- An unexpected worker exit is persisted and reported to the leader through a
  hook. It is not restarted automatically.

## Current Failure Mode

There are currently three independent endpoint lifecycles:

1. The HTTP MCP service uses a configured port, normally `8786`.
2. The web server scans `8787..8799` and binds the first available port.
3. Each project daemon binds an ephemeral operating-system-selected port.

More than one HTTP MCP service can be alive at the same time. Each service can
also start its own web server. The web URL carries `project=<absolute path>`, so
an old tab continues to request a deleted, renamed, or mistakenly created
directory. The web state resolver accepts that path and constructs an empty
state, which looks like a valid service with no team.

The observed runtime contained both a global service and a project-specific
service, with two different web ports. The stale browser path pointed at an
empty legacy project directory while the live team data existed elsewhere.
This is a deterministic identity failure, not a UI refresh problem.

## Goals

- Make `teamId` the only durable team binding key.
- Run one Team Mode service per machine installation.
- Use one configured endpoint for MCP, web, health, and event delivery.
- Prevent retry logic from changing ports or creating another service.
- Preserve teams across leader, service, and machine restarts.
- Restore the original leader and worker sessions when possible.
- Require explicit confirmation before a new leader session adopts a team.
- Report unexpected worker exits exactly once and retain the report while the
  leader is offline.
- Detect and safely reconcile legacy services, stale runtime records, duplicate
  team IDs, and orphaned worker state.

## Non-Goals

- Running multiple isolated Team Mode services on one machine.
- Automatically selecting another port when the configured port is occupied.
- Automatically restarting a worker after an unexpected exit.
- Treating a project path, Git remote, PID, TCP port, or client type as a
  durable identity.
- Sharing one live team service across multiple machines.
- Silently resolving duplicate team IDs created by copying team data.

## Core Invariants

The implementation must preserve these invariants:

1. One installation has at most one active Team Mode service instance.
2. A team is resolved by `teamId`, never by port, PID, or project path.
3. A runtime retry cannot mutate team, leader, or worker bindings.
4. A team has at most one attached leader session at a time.
5. A team without a leader remains durable and becomes dormant.
6. An unexpected worker exit creates one durable crash event per worker
   `runId` and never triggers an automatic restart.
7. If exact worker session recovery is unavailable, the service reports
   `needs_attention`; it never creates a replacement with fresh memory without
   user approval.
8. A stale path or URL cannot create an empty project state.
9. Port conflict failure occurs before team or worker state is mutated.

## Architecture

### Global Service

The global `team_mode_service` is the only long-running coordinator. It serves
all projects and teams through one Axum listener:

- `/mcp` for MCP transport
- `/healthz` for identity and readiness checks
- `/api/...` for web API operations
- `/events` for server-sent events
- `/teams/{teamId}` for the Team Mode web application

The separate web listener and the `8787..8799` port scan are removed. The
per-project TCP daemon is also removed from the runtime path; the global service
keeps project and team contexts in-process and indexes them by `teamId`.
Project relays no longer spawn project-specific HTTP services. A relay either
reuses the verified global service or reports that the service is unavailable.

The default endpoint is `127.0.0.1:8786`. A user may override the port in one
global configuration file. The configured value is stable until the user
changes it; startup and retry paths do not choose another value.

### Singleton Arbitration

Service startup is guarded by a machine-wide installation lock. On Windows the
implementation should use an OS-visible named mutex or an equivalent lock with
process ownership semantics. Other platforms may use the existing exclusive
file lock if it provides equivalent release-on-process-exit behavior.

Startup follows this order:

1. Read global configuration and runtime metadata.
2. Attempt to acquire the installation lock.
3. If another holder exists, probe its configured endpoint.
4. Reuse it only if health data matches the installation ID and live instance
   metadata.
5. Before the first upgraded start, probe known legacy runtime records and the
   legacy port range. If another verified Team Mode service is live, stop and
   require legacy reconciliation instead of creating a duplicate.
6. If the old process is dead, remove its stale runtime record and bind the
   configured port.
7. If an unrelated process owns the configured port, fail with its PID and
   executable when available.
8. If a verified Team Mode process is alive but unhealthy, enter
   `service_unavailable` and require controlled recovery. Do not start a second
   instance.

The port bind completes before the service publishes new runtime metadata and
before it changes any team or worker state.

### Service Runtime Identity

`~/.team-mode/runtime/service.json` is written atomically and contains:

```json
{
  "schemaVersion": 2,
  "installationId": "install_<uuid>",
  "instanceId": "instance_<uuid>",
  "pid": 1234,
  "processStartedAt": "2026-07-14T04:00:00Z",
  "host": "127.0.0.1",
  "port": 8786,
  "url": "http://127.0.0.1:8786/mcp",
  "tokenFile": "<absolute path>",
  "binaryCommit": "<revision>",
  "startedAt": "2026-07-14T04:00:00Z"
}
```

PID alone is not sufficient because operating systems reuse PIDs. Health
validation compares installation ID, instance ID, PID, and process start time.
The bearer token remains separate from this metadata.

### Team Registry

The global service maintains an atomic registry at
`~/.team-mode/registry/teams.json`. It maps a globally unique `teamId` to the
current team data directory and last known project root:

```json
{
  "schemaVersion": 1,
  "teams": [
    {
      "teamId": "workteam-dev",
      "dataDir": "<project>/.agent-teams/workteam-dev",
      "projectRoot": "<project>",
      "displayName": "workteam-dev",
      "registryGeneration": 7,
      "lastSeenAt": "2026-07-14T04:00:00Z"
    }
  ]
}
```

The registry is an index, not the source of truth. The team directory contains
the durable team manifest. If a project moves, a relay may supply its current
working directory as discovery context. The service scans only that project's
`.agent-teams` directory, reads team manifests, and repairs the registry by
`teamId`.

Project paths remain request context for team discovery and `team_create`, but
they never select an existing team once a `teamId` is known.

Existing team IDs are retained when globally unambiguous. If a copied project
introduces the same `teamId` from a second location, neither copy is silently
selected. The team enters a registry conflict state until the user chooses the
authoritative copy or explicitly forks one copy to a new `teamId`.

## Durable Team and Session Model

### Team State

Team lifecycle and runtime availability are separate:

- Durable lifecycle: `active`, `archived`, `deleted`
- Runtime state: `running`, `dormant`, `degraded`

`active` means the team is available for use. It does not imply that a leader
or worker process is currently alive. A service or machine restart changes an
active team's runtime state to `dormant`; it does not archive it.

`deleted` is an explicit user operation. Implementations may represent it as a
tombstone during registry reconciliation before permanent data removal.

### Leader Binding

The team manifest stores a leader attachment:

```json
{
  "client": "codex",
  "sessionId": "<durable client session id>",
  "bindingGeneration": 4,
  "attachedAt": "2026-07-14T04:00:00Z",
  "lastSeenAt": "2026-07-14T04:10:00Z"
}
```

Client type and session ID form the durable leader attachment. PID and process
start time are a live lease only and must not be used to recover ownership.

When the original session reconnects, the service matches
`client + sessionId + teamId`, renews the live lease, and revives the team.
When a different session requests the team, the service requires an explicit
`team_adopt(teamId, expectedBindingGeneration)` operation. The generation check
prevents concurrent takeover. A successful adoption increments the generation
and invalidates the previous session's authority.

If the previous leader later reconnects, it receives a clear adopted-by-other
session status and cannot overwrite the current binding.

### Worker Profiles and Runtime State

Each managed worker persists:

- stable member name
- adapter and model configuration
- durable backend session ID
- working directory
- system prompt and user-configured environment
- last successful activity
- current `runId`
- runtime state and last failure reference

Worker runtime states are:

- `running`: verified live process and transport
- `dormant`: no process is expected after service or machine restart
- `stopped`: explicitly stopped by the user or leader
- `crashed`: unexpected process or transport exit
- `needs_attention`: saved session cannot be resumed exactly

On clean service shutdown, machine restart detection, or a newly started
service reading old runtime state, previously running workers become `dormant`,
not `crashed` or `dead`.

When the original leader revives the team, the service attempts to resume each
dormant worker using its saved backend session ID. A successful resume creates
a new `runId`. If the adapter cannot resume the exact session, the worker moves
to `needs_attention` and the leader receives a durable explanation. The service
does not create a fresh session automatically.

## Worker Exit Notification Hook

### Exit Classification

The worker supervisor classifies an exit before changing state:

- Explicit `worker_remove` or stop request: `stopped`, no crash notification.
- Service shutdown or machine restart reconciliation: `dormant`, no crash
  notification.
- Unexpected process exit, protocol termination, or unrecoverable adapter
  failure: `crashed`, emit `WorkerExited`.

Each worker process has a unique `runId`. The persistent event key is
`teamId + workerName + runId`, which makes notification idempotent even if more
than one watchdog observes the same exit.

### Persist-Before-Notify Flow

An unexpected exit is handled in this order:

1. Atomically persist `crashed` state and the `WorkerExited` event.
2. Append a system message to the team's durable message stream.
3. Append a notification to the team-scoped leader inbox.
4. Invoke the cross-client leader notification hook.
5. Record delivery acknowledgment without deleting the underlying event.

The hook generalizes the existing lead-pending wake path. Claude and Codex
install client-appropriate lifecycle hook adapters, while the service owns the
durable queue. If the leader is online, the adapter wakes it and drains the
notification. If the leader is offline, the event remains pending and is
drained when the original session reconnects or a new leader adopts the team.

Hook failure cannot lose a message because persistence precedes delivery.
Repeated drain attempts use the event key and delivery acknowledgment to avoid
duplicate visible notifications.

### Notification Payload

The leader-visible message includes:

- team ID and display name
- worker name and run ID
- occurrence time
- exit code or transport failure class
- concise failure reason
- last active task or message reference when known
- stderr log path
- explicit recovery choices

Example:

```text
[Worker unexpected exit]
Team: workteam-dev
Worker: dev-alpha
Run: run_<uuid>
Time: 2026-07-14 12:30:21 +08:00
Exit code: 1
Reason: Codex app-server connection closed
Last task: Fix Team Mode service binding
Log: <team-data>/runtime/dev-alpha/stderr.log
Action: inspect the log, then explicitly resume or stop this worker
```

The service does not automatically resume the worker after this notification.
The leader may recover it explicitly through the existing
`worker_add name=<worker> on_existing=reuse` operation after inspecting the
failure.

## Web Routing

The canonical team URL is `/teams/{teamId}`. API and event requests carry the
same `teamId`; they do not carry an arbitrary filesystem path.

Legacy `?project=<path>#team=<legacy id>` URLs are migration inputs only:

1. If the path exists and contains exactly one matching registered team, return
   a redirect to `/teams/{teamId}`.
2. If the path is stale, unknown, or ambiguous, return a specific stale-binding
   page.
3. Never construct a new web state or create `.agent-teams` content from a URL.

This prevents an old browser tab from displaying a valid-looking empty team.

## Retry and Failure Behavior

Relays discover the global endpoint through the global runtime record and
validate it through `/healthz`. Worker relays also carry the expected
installation and instance IDs. A mismatch causes rediscovery and a clear
transport error; it does not start another service.

All retry paths obey these rules:

- Retry the same verified endpoint.
- Do not change the configured port.
- Do not create, adopt, archive, or delete a team.
- Do not modify leader bindings.
- Do not replace worker session IDs.
- Stop retrying and report diagnostics when service identity is uncertain.

## Legacy Reconciliation

The upgrade includes a `team_mode_service doctor` inspection mode and an
explicit `team_mode_service doctor --repair` reconciliation mode.

Inspection searches known global and project runtime records and probes the
legacy `8786..8799` range. A process is treated as Team Mode only when its
health response carries a recognized service signature and matching runtime
metadata. The report includes:

- duplicate Team Mode services
- stale runtime manifests and lock files
- port ownership
- duplicate team IDs
- workers recorded as running without a live process
- live workers owned by a legacy service
- stale path-based browser bindings

Repair is serialized by a migration lock. It performs these steps:

1. Snapshot team, leader, worker, and session metadata.
2. Quiesce verified legacy services.
3. Persist live legacy workers as `dormant` and preserve their session IDs.
4. Stop those worker transports in a controlled manner so they are not left
   orphaned.
5. Remove only verified stale Team Mode runtime records.
6. Start the global service on the configured port.
7. Build the team registry and report any duplicate IDs for explicit user
   resolution.
8. Leave teams dormant until their original leaders reconnect.

An unrelated process is never terminated. A live legacy service that cannot be
verified is reported as a blocker rather than force-stopped.

## Security and Data Integrity

- All network listeners remain restricted to `127.0.0.1`.
- MCP continues to require a bearer token stored outside public runtime
  metadata.
- `teamId` is a routing key, not an authentication secret.
- Registry and team-manifest writes use file locks plus temporary-file rename.
- Web requests cannot supply arbitrary filesystem paths after legacy migration.
- Adoption uses binding generations to prevent lost updates.
- Repair mode verifies service identity before stopping any process.

## Observability

`/healthz` and `team_mode_service status` report:

- installation and instance IDs
- configured and bound endpoint
- PID and process start time
- binary revision
- singleton lock ownership
- registry generation
- counts of running, dormant, crashed, and conflicted teams or workers

Logs include `teamId`, leader session ID hash, worker name, run ID, instance ID,
and event ID where applicable. Raw tokens and full prompts are excluded.

The web diagnostics panel distinguishes:

- service unavailable
- stale legacy URL
- team dormant
- leader disconnected
- team adopted by another session
- worker crashed
- worker session needs attention
- duplicate team ID conflict

## Compatibility and Migration

The implementation accepts legacy team manifests without the new runtime and
binding fields. Migration fills fields conservatively:

- preserve the existing team ID when no registry conflict exists
- preserve display name and message history
- preserve known Claude or Codex session IDs
- convert unverifiable `running` workers to `dormant`
- retain old PID fields for diagnostics but stop treating them as ownership
- never archive a team solely because its leader PID is dead

Existing client-neutral leader and UTF-8 behavior remains in scope and must not
regress.

## Test Strategy

### Unit Tests

- singleton lock acquisition and stale lock recovery
- PID plus process-start identity validation
- fixed-port conflict with no fallback
- atomic registry updates
- team lookup by team ID only
- duplicate team ID conflict detection
- leader reconnect and adoption generation checks
- worker state transitions
- one `WorkerExited` event per run ID
- persist-before-notify behavior
- legacy URL redirect and stale URL rejection

### Integration Tests

- concurrent Claude and Codex relays reuse one service
- concurrent project relays route multiple teams by team ID
- service restart preserves team and leader binding
- original leader reconnect revives the team
- a new leader cannot control the team before explicit adoption
- dormant workers resume with the same backend session IDs
- unsupported exact resume produces `needs_attention`
- unexpected worker exit notifies an online leader exactly once
- unexpected worker exit remains queued while the leader is offline
- explicit worker stop produces no crash notification
- configured port owned by an unrelated process produces a diagnostic failure
- controlled legacy reconciliation preserves session metadata

### Windows Regression Tests

- Chinese and space-containing project paths
- project directory rename and move
- PID reuse does not validate stale runtime metadata
- named singleton ownership is released after process termination
- duplicate start attempts do not create extra console windows or services
- UTF-8 stderr content survives crash notification rendering

### Web Tests

- canonical `/teams/{teamId}` navigation
- old path URL redirects only when unambiguous
- stale paths never render a valid-looking empty team
- SSE and API calls remain scoped to the URL team ID
- diagnostics distinguish dormant, crashed, and unavailable states

## Acceptance Criteria

The change is complete when all of the following are true:

1. Repeated startup and retry attempts result in one global service process.
2. The service and web application use one configured port.
3. No code path scans for an alternate Team Mode service or web port.
4. Port conflict failure does not mutate team or worker state.
5. A team survives leader, service, and machine restart with the same team ID.
6. The original leader session revives the dormant team automatically.
7. A different leader session requires explicit, generation-checked adoption.
8. Recoverable workers resume their original sessions.
9. Unrecoverable sessions are reported without silent replacement.
10. Unexpected worker exit produces one durable leader notification and no
    automatic restart.
11. Offline leader notification is delivered after reconnect or adoption.
12. Legacy stale path URLs cannot create or display an empty project state.
13. Duplicate services, stale runtime records, and duplicate team IDs are
    detectable and repairable without terminating unrelated processes.
14. Existing Claude/Codex leader support and Windows UTF-8 protections pass
    regression tests.
