use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Instant;

use axum::extract::{Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response, Sse};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{Value, json};
use tokio_stream::StreamExt;

use crate::team_mode::data_dir;
use crate::team_mode::domain::LeaderClient;
use crate::team_mode::mcp::runtime::TeamModeMcpRuntime;
use crate::team_mode::mcp::schemas::{JsonRpcErrorResponse, JsonRpcRequest};
use crate::team_mode::mcp::tools::TeamModeToolset;
use crate::team_mode::service::lead_pending::PENDING_FILENAME;
use crate::team_mode::storage::TeamStore;
use crate::team_mode::team_registry::TeamRegistry;
use crate::util::SHELL_WRAPPER_NAMES;

const ERR_PARSE: i32 = -32700;
const ERR_INVALID_REQUEST: i32 = -32600;

#[derive(Clone)]
pub struct HttpMcpState {
    runtime: Arc<Mutex<TeamModeMcpRuntime>>,
    token: Arc<str>,
    /// Service data directory — root for per-team subdirs containing
    /// `team.json` and `lead_pending.jsonl`. Used by the
    /// `/lead-pending/my-teams` endpoint to enumerate teams and resolve
    /// pending file paths the hook should watch.
    base_dir: Arc<PathBuf>,
    runtime_dir: Arc<PathBuf>,
    lock_holder_pid: u32,
    started_at: Instant,
    installation_id: Arc<str>,
    instance_id: Arc<str>,
    process_started_at: Arc<str>,
    binary_commit: Arc<str>,
    team_registry: Option<TeamRegistry>,
    toolset: Option<Arc<TeamModeToolset>>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HttpCallContext {
    pub leader_client: LeaderClient,
    pub leader_pid: Option<u32>,
    pub leader_session_id: Option<String>,
    /// Deprecated compatibility mirror.
    pub owner_cc_pid: Option<u32>,
    pub caller_team: Option<String>,
    pub caller_member: Option<String>,
    pub project_root: Option<PathBuf>,
}

impl HttpMcpState {
    pub fn new(
        runtime: TeamModeMcpRuntime,
        token: impl Into<String>,
        base_dir: impl Into<PathBuf>,
        runtime_dir: impl Into<PathBuf>,
        lock_holder_pid: u32,
        started_at: Instant,
    ) -> Self {
        Self::new_with_identity(
            runtime,
            token,
            base_dir,
            runtime_dir,
            lock_holder_pid,
            started_at,
            "test-installation",
            "test-instance",
            "unknown",
            env!("TEAM_MODE_GIT_REV"),
        )
    }

    #[allow(clippy::too_many_arguments)]
    pub fn new_with_identity(
        runtime: TeamModeMcpRuntime,
        token: impl Into<String>,
        base_dir: impl Into<PathBuf>,
        runtime_dir: impl Into<PathBuf>,
        lock_holder_pid: u32,
        started_at: Instant,
        installation_id: impl Into<String>,
        instance_id: impl Into<String>,
        process_started_at: impl Into<String>,
        binary_commit: impl Into<String>,
    ) -> Self {
        Self {
            runtime: Arc::new(Mutex::new(runtime)),
            token: Arc::from(token.into()),
            base_dir: Arc::new(base_dir.into()),
            runtime_dir: Arc::new(runtime_dir.into()),
            lock_holder_pid,
            started_at,
            installation_id: Arc::from(installation_id.into()),
            instance_id: Arc::from(instance_id.into()),
            process_started_at: Arc::from(process_started_at.into()),
            binary_commit: Arc::from(binary_commit.into()),
            team_registry: None,
            toolset: None,
        }
    }

    pub fn with_team_registry(mut self, registry: TeamRegistry) -> Self {
        self.team_registry = Some(registry);
        self
    }

    pub fn with_toolset(mut self, toolset: Arc<TeamModeToolset>) -> Self {
        self.toolset = Some(toolset);
        self
    }
}

pub fn router(state: HttpMcpState) -> Router {
    Router::new()
        .route("/mcp", post(post_mcp).get(get_mcp).delete(delete_mcp))
        .route("/lead-pending/my-teams", get(get_my_teams))
        .route("/healthz", get(get_healthz))
        .with_state(state)
}

pub async fn post_mcp(
    State(state): State<HttpMcpState>,
    headers: HeaderMap,
    Json(payload): Json<Value>,
) -> Response {
    if let Err(status) = validate_headers(&headers, &state.token) {
        return status.into_response();
    }

    let mut context = call_context_from_headers(&headers);
    let caller_project_root = context.project_root.clone();
    if let Some(registry) = state.team_registry.as_ref() {
        if let (Some(team_id), Some(project_root)) =
            (created_team_id(&payload), caller_project_root.as_deref())
        {
            if let Err(err) = registry.assert_team_id_available(&team_id, project_root) {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({"error": err.to_string()})),
                )
                    .into_response();
            }
        }
        if let Some(team_id) = routed_team_id(&payload) {
            match registry.resolve(&team_id) {
                Ok(Some(entry)) if entry.data_dir.is_dir() => {
                    context.project_root = Some(entry.project_root);
                }
                Ok(Some(entry)) => {
                    return (
                        StatusCode::CONFLICT,
                        Json(json!({
                            "error": format!(
                                "teamId '{}' has a stale data binding at '{}'",
                                team_id,
                                entry.data_dir.display()
                            )
                        })),
                    )
                        .into_response();
                }
                Ok(None) => {}
                Err(err) => {
                    return (
                        StatusCode::INTERNAL_SERVER_ERROR,
                        Json(json!({"error": err.to_string()})),
                    )
                        .into_response();
                }
            }
        }
    }
    if let (Some(registry), Some(project_root)) =
        (state.team_registry.clone(), context.project_root.clone())
    {
        let registration =
            tokio::task::spawn_blocking(move || registry.register_project(&project_root)).await;
        match registration {
            Ok(Ok(_)) => {}
            Ok(Err(err)) => {
                return (
                    StatusCode::CONFLICT,
                    Json(json!({"error": err.to_string()})),
                )
                    .into_response();
            }
            Err(err) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({"error": format!("team registry task failed: {err}")})),
                )
                    .into_response();
            }
        }
    }

    // Tool handlers (worker_add etc.) call `self.async_runtime.block_on(...)`
    // internally to bridge sync→async. If we ran them on the axum/tokio
    // worker thread directly, that nested `block_on` panics with
    // "Cannot start a runtime from within a runtime". Hand off to a blocking
    // thread so the synchronous tool dispatch sees no enclosing runtime.
    //
    // The Mutex is `std::sync::Mutex`; locking it inside the blocking task
    // keeps the lock duration scoped to the actual work and avoids holding
    // it across await points in the request handler.
    let refresh_project_root = context.project_root.clone();
    let runtime = state.runtime.clone();
    let join_outcome: Result<Result<Result<Option<Value>, Value>, StatusCode>, _> =
        tokio::task::spawn_blocking(move || match runtime.lock() {
            Ok(mut guard) => Ok(handle_payload(&mut guard, payload, &context)),
            Err(_) => Err(StatusCode::INTERNAL_SERVER_ERROR),
        })
        .await;

    let outcome = match join_outcome {
        Ok(Ok(result)) => result,
        Ok(Err(status)) => return status.into_response(),
        Err(_) => return StatusCode::INTERNAL_SERVER_ERROR.into_response(),
    };

    if let (Some(registry), Some(project_root)) =
        (state.team_registry.clone(), refresh_project_root)
    {
        match tokio::task::spawn_blocking(move || registry.register_project(&project_root)).await {
            Ok(Ok(_)) => {}
            Ok(Err(err)) => {
                tracing::error!(error = %err, "team registry refresh failed after MCP call")
            }
            Err(err) => tracing::error!(error = %err, "team registry refresh task failed"),
        }
    }

    match outcome {
        Ok(Some(value)) => (
            StatusCode::OK,
            [("MCP-Protocol-Version", "2025-06-18")],
            Json(value),
        )
            .into_response(),
        Ok(None) => StatusCode::ACCEPTED.into_response(),
        Err(value) => (StatusCode::OK, Json(value)).into_response(),
    }
}

fn created_team_id(payload: &Value) -> Option<String> {
    tool_argument(payload, "team_create", "name")
}

fn routed_team_id(payload: &Value) -> Option<String> {
    for (tool, field) in [
        ("team_adopt", "team"),
        ("team_delete", "name"),
        ("worker_add", "team"),
        ("worker_remove", "team"),
        ("worker_list", "team"),
        ("send_message", "team"),
        ("inbox_read", "team"),
    ] {
        if let Some(value) = tool_argument(payload, tool, field) {
            return Some(value);
        }
    }
    None
}

fn tool_argument(payload: &Value, tool_name: &str, field: &str) -> Option<String> {
    match payload {
        Value::Array(items) => items
            .iter()
            .find_map(|item| tool_argument(item, tool_name, field)),
        Value::Object(request)
            if request.get("method").and_then(Value::as_str) == Some("tools/call")
                && request
                    .get("params")
                    .and_then(|params| params.get("name"))
                    .and_then(Value::as_str)
                    == Some(tool_name) =>
        {
            request
                .get("params")
                .and_then(|params| params.get("arguments"))
                .and_then(|arguments| arguments.get(field))
                .and_then(Value::as_str)
                .map(str::to_string)
        }
        _ => None,
    }
}

pub async fn get_mcp(State(state): State<HttpMcpState>, headers: HeaderMap) -> Response {
    if let Err(status) = validate_headers(&headers, &state.token) {
        return status.into_response();
    }
    let stream = tokio_stream::iter([Ok::<_, std::convert::Infallible>(
        axum::response::sse::Event::default().comment("connected"),
    )])
    .throttle(std::time::Duration::from_millis(1));
    Sse::new(stream).into_response()
}

pub async fn delete_mcp(State(state): State<HttpMcpState>, headers: HeaderMap) -> Response {
    if let Err(status) = validate_headers(&headers, &state.token) {
        return status.into_response();
    }
    StatusCode::ACCEPTED.into_response()
}

pub async fn get_healthz(State(state): State<HttpMcpState>) -> Response {
    (
        StatusCode::OK,
        Json(json!({
            "status": "ok",
            "version": env!("CARGO_PKG_VERSION"),
            "service_signature": "agent-teams-team-mode",
            "uptime_seconds": state.started_at.elapsed().as_secs(),
            "runtime_dir": state.runtime_dir.display().to_string(),
            "lock_holder_pid": state.lock_holder_pid,
            "installation_id": state.installation_id.as_ref(),
            "instance_id": state.instance_id.as_ref(),
            "process_started_at": state.process_started_at.as_ref(),
            "binary_commit": state.binary_commit.as_ref(),
        })),
    )
        .into_response()
}

fn validate_headers(headers: &HeaderMap, token: &str) -> Result<(), StatusCode> {
    validate_origin(headers)?;
    let Some(auth) = headers.get(axum::http::header::AUTHORIZATION) else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    let Ok(auth) = auth.to_str() else {
        return Err(StatusCode::UNAUTHORIZED);
    };
    if auth == format!("Bearer {token}") {
        Ok(())
    } else {
        Err(StatusCode::UNAUTHORIZED)
    }
}

fn validate_origin(headers: &HeaderMap) -> Result<(), StatusCode> {
    let Some(origin) = headers.get(axum::http::header::ORIGIN) else {
        return Ok(());
    };
    let Ok(origin) = origin.to_str() else {
        return Err(StatusCode::FORBIDDEN);
    };
    let allowed = origin == "null"
        || origin.starts_with("http://127.0.0.1:")
        || origin.starts_with("http://localhost:");
    if allowed {
        Ok(())
    } else {
        Err(StatusCode::FORBIDDEN)
    }
}

fn call_context_from_headers(headers: &HeaderMap) -> HttpCallContext {
    let raw_project_root = header_str(headers, "x-team-mode-project-root");
    let project_root_present = headers.contains_key("x-team-mode-project-root");
    let project_root = raw_project_root
        .map(percent_decode_lossy)
        .map(PathBuf::from);
    // BUG-11 deep-debug: log per-call routing input. The client (codex /
    // claude-code MCP) may silently strip headers with non-ASCII bytes
    // (RFC 7230 forbids them in field-content), and the user observed
    // "team not found" failures that lined up with the service falling
    // back to its `--project-root` whenever the resolution path missed.
    // Persisting one INFO line per call gives a paper trail to diagnose
    // future routing surprises without a debugger.
    tracing::info!(
        event = "http_call_context",
        project_root_header_present = project_root_present,
        project_root_header_raw_len = raw_project_root.map(|s| s.len()).unwrap_or(0),
        project_root_resolved = ?project_root.as_ref().map(|p| p.display().to_string()),
        "received MCP call routing context"
    );
    let legacy_pid =
        header_str(headers, "x-team-mode-owner-cc-pid").and_then(|value| value.parse::<u32>().ok());
    let leader_pid = header_str(headers, "x-team-mode-leader-pid")
        .and_then(|value| value.parse::<u32>().ok())
        .or(legacy_pid);
    let leader_client = header_str(headers, "x-team-mode-leader-client")
        .and_then(LeaderClient::parse)
        .unwrap_or_else(|| {
            if legacy_pid.is_some() {
                LeaderClient::Claude
            } else {
                LeaderClient::Unknown
            }
        });
    HttpCallContext {
        leader_client,
        leader_pid,
        leader_session_id: header_str(headers, "x-team-mode-leader-session").map(str::to_string),
        owner_cc_pid: leader_pid,
        caller_team: header_str(headers, "x-team-mode-team").map(str::to_string),
        caller_member: header_str(headers, "x-team-mode-worker-id")
            .or_else(|| header_str(headers, "x-team-mode-member"))
            .map(str::to_string),
        project_root,
    }
}

/// Decode percent-encoded bytes (RFC 3986) plus pass through any UTF-8
/// already in the header. Codex / claude-code may send the project_root
/// either as raw chinese characters (rejected by strict HTTP/1.1
/// validators) or percent-encoded ASCII, depending on the client. Try
/// to recover both. Falls through unchanged on decode failure so the
/// caller can still see whatever the client transmitted.
fn percent_decode_lossy(input: &str) -> String {
    if !input.contains('%') {
        return input.to_string();
    }
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            let hi = decode_hex_digit(bytes[i + 1]);
            let lo = decode_hex_digit(bytes[i + 2]);
            if let (Some(hi), Some(lo)) = (hi, lo) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn decode_hex_digit(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn header_str<'a>(headers: &'a HeaderMap, name: &str) -> Option<&'a str> {
    let value = headers.get(name)?;
    // Fast path: visible ASCII (HTTP/1.1 spec). `HeaderValue::to_str()`
    // bails on bytes >= 0x80, which silently drops Windows paths that
    // contain CJK characters (e.g. `E:\aigc内容整理\...`). When that
    // happens the service falls back to `--project-root`, defeating
    // per-project isolation — exactly the BUG-6 we hit on 2026-05-04
    // when projectA team_list returned projectB's smoke. Fall back to
    // a UTF-8 view of the raw bytes so non-ASCII paths route correctly;
    // axum/hyper accept these bytes inbound and `HeaderValue::from_bytes`
    // accepts them outbound, so client and server stay symmetric.
    if let Ok(s) = value.to_str() {
        if !s.is_empty() {
            return Some(s);
        }
    }
    std::str::from_utf8(value.as_bytes())
        .ok()
        .filter(|s| !s.is_empty())
}

fn handle_payload(
    runtime: &mut TeamModeMcpRuntime,
    payload: Value,
    context: &HttpCallContext,
) -> Result<Option<Value>, Value> {
    match payload {
        Value::Array(items) => {
            let mut responses = Vec::new();
            for item in items {
                if let Some(response) = handle_one(runtime, item, context)? {
                    responses.push(response);
                }
            }
            if responses.is_empty() {
                Ok(None)
            } else {
                Ok(Some(Value::Array(responses)))
            }
        }
        item => handle_one(runtime, item, context),
    }
}

fn handle_one(
    runtime: &mut TeamModeMcpRuntime,
    mut payload: Value,
    context: &HttpCallContext,
) -> Result<Option<Value>, Value> {
    inject_http_context(&mut payload, context);
    let request: JsonRpcRequest = serde_json::from_value(payload).map_err(|err| {
        json_rpc_error(
            Value::Null,
            ERR_PARSE,
            format!("invalid JSON-RPC request: {err}"),
        )
    })?;
    runtime
        .handle_request(request)
        .map(|(response, _notifications)| response)
        .map_err(|err| json_rpc_error(Value::Null, ERR_INVALID_REQUEST, err.to_string()))
}

pub fn inject_http_context(payload: &mut Value, context: &HttpCallContext) {
    let Value::Object(request) = payload else {
        return;
    };
    if request.get("method").and_then(Value::as_str) != Some("tools/call") {
        return;
    }
    let params = request
        .entry("params")
        .or_insert_with(|| json!({}))
        .as_object_mut();
    let Some(params) = params else {
        return;
    };
    let arguments = params.entry("arguments").or_insert_with(|| json!({}));
    let Value::Object(arguments) = arguments else {
        return;
    };
    arguments.insert(
        "_leader_client".into(),
        json!(context.leader_client.as_str()),
    );
    if let Some(pid) = context.leader_pid {
        arguments.insert("_leader_pid".into(), json!(pid));
        arguments.insert("_owner_cc_pid".into(), json!(pid));
    }
    if let Some(session_id) = context.leader_session_id.as_deref() {
        arguments.insert("_leader_session_id".into(), json!(session_id));
    }
    let caller = context
        .caller_member
        .as_deref()
        .filter(|s| !s.is_empty())
        .unwrap_or("lead");
    arguments.insert("_caller_member".into(), json!(caller));
    if let Some(team) = context.caller_team.as_deref().filter(|s| !s.is_empty()) {
        arguments.insert("_caller_team".into(), json!(team));
    }
    if let Some(project_root) = context.project_root.as_ref() {
        arguments.insert(
            "_project_root".into(),
            json!(project_root.to_string_lossy().to_string()),
        );
    }
}

// ---------------------------------------------------------------------------
// Lead-pending identity endpoint
// ---------------------------------------------------------------------------

#[derive(Debug, Deserialize)]
pub struct MyTeamsQuery {
    /// Caller process PID (the hook's `process.pid`). Service walks its
    /// ancestor chain via sysinfo to find the owning Claude Code PID,
    /// then matches that PID against `team.owner_cc_pid` for each known
    /// team to decide which teams the caller owns.
    pub pid: u32,
    /// Optional Claude Code session_id. Currently echoed back for hook
    /// caching; future versions may use it for cross-validation.
    #[serde(default)]
    pub session_id: Option<String>,
    #[serde(default)]
    pub leader_client: Option<String>,
}

/// `GET /lead-pending/my-teams?pid=<n>&session_id=<sid>`
///
/// Returns the list of teams whose `owner_cc_pid` matches the CC process
/// resolved from the caller's PID. Hook scripts call this once at startup
/// to learn which `<team_id>/lead_pending.jsonl` files to poll.
///
/// Response shape:
/// ```json
/// {
///   "cc_pid": 12345,
///   "session_id": "abc-...",  // echoed
///   "teams": [
///     {"id": "agent-teams-v2", "pending_path": "<base>/agent-teams-v2/lead_pending.jsonl"}
///   ]
/// }
/// ```
///
/// Auth: same Bearer token + Origin checks as `/mcp`. No fallback — if
/// sysinfo or storage fails, returns 5xx so the hook fails loudly.
pub async fn get_my_teams(
    State(state): State<HttpMcpState>,
    headers: HeaderMap,
    Query(q): Query<MyTeamsQuery>,
) -> Response {
    if let Err(status) = validate_headers(&headers, &state.token) {
        return status.into_response();
    }

    let context = call_context_from_headers(&headers);
    let base_dir = base_dir_from_context(&state, &context);
    let resume_project_root = context.project_root.clone().or_else(|| {
        base_dir
            .parent()
            .map(|project_root| project_root.to_path_buf())
    });
    let result: Result<Value, String> = tokio::task::spawn_blocking(move || {
        use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System};
        let mut sys = System::new_with_specifics(
            RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing()),
        );
        sys.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing(),
        );
        // Trust the caller's already-resolved CC PID. Hook/relay run the same
        // ancestor walk before calling us; re-walking from `q.pid` would
        // climb past the CC into IDE/terminal hosts (e.g. `Cursor.exe` above
        // `node.exe`), breaking owner matching. Sanity-check it isn't an
        // obvious shell wrapper to catch buggy callers loudly instead of
        // silently mis-routing.
        let leader_pid = q.pid;
        let proc = sys
            .process(Pid::from_u32(leader_pid))
            .ok_or_else(|| format!("caller-supplied leader_pid={leader_pid} not found in process list"))?;
        let name_lc = proc.name().to_string_lossy().to_lowercase();
        let stem = name_lc.trim_end_matches(".exe");
        if SHELL_WRAPPER_NAMES.contains(&stem) {
            return Err(format!(
                "caller-supplied leader_pid={leader_pid} is a shell wrapper ({stem}); \
                 caller must walk past wrappers before calling /my-teams"
            ));
        }
        let requested_client = q
            .leader_client
            .as_deref()
            .and_then(LeaderClient::parse);
        let process_matches_client = match requested_client {
            Some(LeaderClient::Claude) => matches!(stem, "claude" | "node"),
            Some(LeaderClient::Codex) => matches!(stem, "codex" | "codex-cli"),
            Some(LeaderClient::Unknown) | None => true,
        };
        if !process_matches_client {
            return Err(format!(
                "caller-supplied leader_pid={leader_pid} process '{stem}' does not match leader client {:?}",
                requested_client
            ));
        }

        let store = TeamStore::new((*base_dir).clone());
        let mut teams = store
            .list()
            .map_err(|err| format!("team_store.list failed: {err}"))?;
        for team in teams.iter_mut().filter(|team| {
            let session_match = q.session_id.as_deref().is_some_and(|session_id| {
                team.leader_session_id.as_deref() == Some(session_id)
                    && requested_client
                        .map(|client| client == team.leader_client)
                        .unwrap_or(true)
            });
            if q.session_id.is_some() {
                session_match
            } else {
                team.leader_pid == Some(leader_pid) && team.leader_session_id.is_none()
            }
        }) {
            let next_client = requested_client.unwrap_or(team.leader_client);
            if team.leader_session_id != q.session_id
                || team.leader_client != next_client
                || team.leader_pid != Some(leader_pid)
            {
                team.set_leader(next_client, Some(leader_pid), q.session_id.clone());
                team.updated_at = chrono::Utc::now();
                store
                    .save(team)
                    .map_err(|err| format!("team_store.save failed: {err}"))?;
            }
        }

        let matched: Vec<Value> = teams
            .into_iter()
            .filter(|team| {
                team.leader_pid == Some(leader_pid)
                    && q.session_id.as_deref().is_none_or(|session_id| {
                        team.leader_session_id.as_deref() == Some(session_id)
                    })
            })
            .map(|t| {
                let pending_path = base_dir.join(&t.id).join(PENDING_FILENAME);
                json!({
                    "id": t.id,
                    "pending_path": pending_path,
                })
            })
            .collect();

        tracing::info!(
            event = "lead_pending.my_teams_query",
            caller_pid = q.pid,
            resolved_leader_pid = leader_pid,
            leader_client = ?q.leader_client,
            session_id = ?q.session_id,
            team_count = matched.len(),
            "served /lead-pending/my-teams"
        );

        Ok(json!({
            "leader_pid": leader_pid,
            "leader_client": q.leader_client,
            "cc_pid": leader_pid,
            "session_id": q.session_id,
            "teams": matched,
        }))
    })
    .await
    .map_err(|err| format!("spawn_blocking join failed: {err}"))
    .and_then(|inner| inner);

    match result {
        Ok(value) => {
            if let (Some(toolset), Some(project_root)) =
                (state.toolset.clone(), resume_project_root)
            {
                let team_ids = value
                    .get("teams")
                    .and_then(Value::as_array)
                    .into_iter()
                    .flatten()
                    .filter_map(|team| team.get("id").and_then(Value::as_str))
                    .map(str::to_string)
                    .collect::<Vec<_>>();
                if !team_ids.is_empty() {
                    tokio::task::spawn_blocking(move || {
                        for team_id in team_ids {
                            let (resumed, failures) = toolset
                                .resume_dormant_workers_for_project(project_root.clone(), &team_id);
                            tracing::info!(
                                event = "team.leader_session_revived",
                                team_id = %team_id,
                                resumed_workers = resumed.len(),
                                resume_failures = failures.len(),
                                "original leader session reconnected; dormant worker resume attempted"
                            );
                        }
                    });
                }
            }
            (StatusCode::OK, Json(value)).into_response()
        }
        Err(message) => {
            tracing::error!(
                event = "lead_pending.my_teams_failed",
                caller_pid = q.pid,
                error = %message,
            );
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({"error": message})),
            )
                .into_response()
        }
    }
}

fn base_dir_from_context(state: &HttpMcpState, context: &HttpCallContext) -> Arc<PathBuf> {
    match context.project_root.as_ref() {
        Some(project_root) => Arc::new(data_dir::base_dir_for_project_root(project_root)),
        None => state.base_dir.clone(),
    }
}

fn json_rpc_error(id: Value, code: i32, message: String) -> Value {
    serde_json::to_value(JsonRpcErrorResponse::new(id, code, message)).unwrap_or_else(
        |_| json!({"jsonrpc":"2.0","id":null,"error":{"code":code,"message":"internal error"}}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::TeamModeToolset;
    use axum::body::{Body, to_bytes};
    use axum::http::Request;
    use futures::executor::block_on;
    use tower::util::ServiceExt;

    #[test]
    fn header_str_decodes_non_ascii_utf8_bytes() {
        // BUG-6 regression: Windows project paths frequently contain CJK
        // characters (e.g. `E:\aigc内容整理\agent-teams-rs-team-mode`).
        // `HeaderValue::to_str()` rejects bytes >= 0x80, so without the
        // UTF-8 fallback the service silently treats the header as missing
        // and routes the request to its `--project-root` fallback,
        // breaking per-project isolation.
        let mut headers = HeaderMap::new();
        let chinese_path = "E:\\aigc内容整理\\agent-teams-rs-team-mode";
        headers.insert(
            "x-team-mode-project-root",
            axum::http::HeaderValue::from_bytes(chinese_path.as_bytes())
                .expect("HeaderValue::from_bytes accepts non-ASCII"),
        );
        let resolved = header_str(&headers, "x-team-mode-project-root");
        assert_eq!(resolved, Some(chinese_path));
    }

    #[test]
    fn header_str_still_handles_pure_ascii_fast_path() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-team-mode-project-root",
            axum::http::HeaderValue::from_static("C:/projects/foo"),
        );
        assert_eq!(
            header_str(&headers, "x-team-mode-project-root"),
            Some("C:/projects/foo")
        );
    }

    #[test]
    fn header_str_returns_none_for_empty_value() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-team-mode-project-root",
            axum::http::HeaderValue::from_static(""),
        );
        assert_eq!(header_str(&headers, "x-team-mode-project-root"), None);
    }

    #[test]
    fn new_leader_headers_override_legacy_owner_header() {
        let mut headers = HeaderMap::new();
        headers.insert(
            "x-team-mode-leader-client",
            axum::http::HeaderValue::from_static("codex"),
        );
        headers.insert(
            "x-team-mode-leader-pid",
            axum::http::HeaderValue::from_static("222"),
        );
        headers.insert(
            "x-team-mode-owner-cc-pid",
            axum::http::HeaderValue::from_static("111"),
        );
        let context = call_context_from_headers(&headers);
        assert_eq!(context.leader_client, LeaderClient::Codex);
        assert_eq!(context.leader_pid, Some(222));
        assert_eq!(context.owner_cc_pid, Some(222));
    }

    #[test]
    fn injects_owner_and_worker_context_into_tools_call() {
        let mut payload = json!({
            "jsonrpc": "2.0",
            "id": 7,
            "method": "tools/call",
            "params": {
                "name": "team_create",
                "arguments": { "name": "demo" }
            }
        });
        let context = HttpCallContext {
            leader_client: LeaderClient::Codex,
            leader_pid: Some(1234),
            leader_session_id: Some("session-1".into()),
            owner_cc_pid: Some(1234),
            caller_team: Some("demo".into()),
            caller_member: Some("alice".into()),
            project_root: Some(PathBuf::from("E:/project-alpha")),
        };

        inject_http_context(&mut payload, &context);

        let args = &payload["params"]["arguments"];
        assert_eq!(args["_leader_client"], json!("codex"));
        assert_eq!(args["_leader_pid"], json!(1234));
        assert_eq!(args["_leader_session_id"], json!("session-1"));
        assert_eq!(args["_owner_cc_pid"], json!(1234));
        assert_eq!(args["_caller_member"], json!("alice"));
        assert_eq!(args["_caller_team"], json!("demo"));
        assert_eq!(args["_project_root"], json!("E:/project-alpha"));
    }

    #[test]
    fn rejects_cross_origin_requests() {
        let mut headers = HeaderMap::new();
        headers.insert(
            axum::http::header::ORIGIN,
            "https://example.com".parse().unwrap(),
        );
        assert_eq!(validate_origin(&headers), Err(StatusCode::FORBIDDEN));
    }

    #[test]
    fn healthz_returns_expected_json_shape() {
        let dir = tempfile::tempdir().unwrap();
        let toolset =
            TeamModeToolset::new_with_project_root(dir.path(), Some(dir.path().to_path_buf()));
        let runtime = TeamModeMcpRuntime::with_tool_executor(dir.path(), Box::new(toolset));
        let app = router(HttpMcpState::new(
            runtime,
            "test-token",
            dir.path().to_path_buf(),
            dir.path().join("runtime"),
            std::process::id(),
            Instant::now(),
        ));

        block_on(async {
            let response = app
                .oneshot(
                    Request::builder()
                        .method("GET")
                        .uri("/healthz")
                        .body(Body::empty())
                        .unwrap(),
                )
                .await
                .unwrap();
            assert_eq!(response.status(), StatusCode::OK);
            let body = to_bytes(response.into_body(), usize::MAX).await.unwrap();
            let json: Value = serde_json::from_slice(&body).unwrap();
            assert_eq!(json["status"], json!("ok"));
            assert_eq!(json["version"], json!(env!("CARGO_PKG_VERSION")));
            assert_eq!(
                json["runtime_dir"],
                json!(dir.path().join("runtime").display().to_string())
            );
            assert_eq!(json["lock_holder_pid"], json!(std::process::id()));
            assert!(json["uptime_seconds"].as_u64().unwrap() <= 1);
        });
    }
}
