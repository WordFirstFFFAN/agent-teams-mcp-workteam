use std::collections::{HashMap, HashSet};
use std::env;
use std::fmt;
use std::fs;
use std::io::{self, BufRead, Read, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::thread;
use std::time::{Duration, Instant};

use agent_teams::team_mode::domain::LeaderClient;
use agent_teams::util::file_lock::FileLock;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value, json};

mod helpers;
mod hook_support;
mod relay_runtime;

use hook_support::*;
use relay_runtime::*;

use helpers::{
    exit_hook_error, exit_with_error, exit_with_hook_error, json_contains_string, read_json_file,
};

const DEFAULT_HOST: &str = "127.0.0.1";
const DEFAULT_PORT: u16 = 8786;
const RELAY_SPAWN_TIMEOUT_SECS: u64 = 30;
const RELAY_SPAWN_POLL_MS: u64 = 250;
const POLL_INTERVAL_MS: u64 = 500;
const BATCH_GRACE_MS: u64 = 2000;
const LONG_IDLE_SLEEP_SECS: u64 = 60;
const MAX_OWNER_WALK_DEPTH: usize = 40;
const SHELL_WRAPPER_NAMES: &[&str] = &["cmd", "sh", "bash", "zsh", "pwsh", "powershell", "conhost"];

#[derive(Debug, Deserialize)]
struct RuntimeInfo {
    pid: u32,
    #[serde(default, alias = "installationId")]
    installation_id: Option<String>,
    #[serde(default, alias = "instanceId")]
    instance_id: Option<String>,
    #[serde(default, alias = "processStartedAt")]
    process_started_at: Option<String>,
    #[serde(default)]
    host: Option<String>,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    url: Option<String>,
    #[serde(alias = "tokenFile")]
    token_file: PathBuf,
    /// Embedded git rev of the running service. `None` for legacy services
    /// (pre-version-check upgrade) so the mismatch check can no-op safely
    /// instead of treating the missing field as a divergence.
    #[serde(default)]
    binary_commit: Option<String>,
    #[serde(default, alias = "runtimeDir")]
    runtime_dir: Option<PathBuf>,
}

#[derive(Debug, Clone)]
struct HttpHeaders {
    authorization: String,
    leader_client: LeaderClient,
    leader_pid: Option<u32>,
    leader_session_id: Option<String>,
    caller_team: Option<String>,
    caller_member: Option<String>,
    caller_worker_id: Option<String>,
    project_root: PathBuf,
}

#[derive(Debug, Deserialize, Serialize, Clone)]
struct TeamEntry {
    id: String,
    pending_path: PathBuf,
}

#[derive(Debug, Deserialize)]
struct MyTeamsResponse {
    #[serde(default)]
    leader_pid: Option<u32>,
    #[serde(default)]
    leader_client: Option<LeaderClient>,
    #[serde(default)]
    cc_pid: Option<u32>,
    #[serde(default)]
    teams: Vec<TeamEntry>,
}

#[derive(Debug, Serialize, Deserialize)]
struct IdentityCache {
    session_id: String,
    cached_at: String,
    #[serde(default)]
    leader_client: LeaderClient,
    #[serde(default)]
    leader_pid: Option<u32>,
    #[serde(default)]
    cc_pid: Option<u32>,
    teams: Vec<TeamEntry>,
}

#[derive(Debug)]
struct ResolvedRuntime {
    info: RuntimeInfo,
}

#[derive(Debug)]
enum HealthProbeError {
    Transient(String),
    IdentityMismatch(String),
}

impl fmt::Display for HealthProbeError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            HealthProbeError::Transient(message) | HealthProbeError::IdentityMismatch(message) => {
                f.write_str(message)
            }
        }
    }
}

impl std::error::Error for HealthProbeError {}

#[derive(Debug, Clone)]
struct RelaySpawnSpec {
    service_exe: PathBuf,
    project_root: PathBuf,
    data_dir_override: Option<PathBuf>,
    runtime_dir: PathBuf,
    port: u16,
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct ProcessRow {
    ppid: u32,
    name: String,
}

pub(crate) fn relay_stdio(
    data_dir_override: Option<PathBuf>,
    cli_project_root: Option<PathBuf>,
    cli_leader_client: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    let (leader_client, leader_pid) = resolve_leader_identity(cli_leader_client)?;
    let project_root = project_root(cli_project_root.as_deref(), leader_pid)?;
    log_relay_startup_diagnostic(&project_root, cli_project_root.as_deref(), leader_pid);
    let client = http_client_for_relay_forward()?;
    let runtime = ensure_runtime_for_relay(&project_root, data_dir_override.as_deref(), &client)?;
    warn_on_version_mismatch("relay", &runtime);
    // Token is read from disk once: it doesn't change for the lifetime of
    // a service instance and the relay can recover from a service restart
    // by exiting cleanly when the service rejects a stale token.
    let static_headers = build_http_headers(&project_root, &runtime, leader_client, None)?;
    let service_url = runtime_url(&runtime);

    let stdin = io::stdin();
    let stdout = io::stdout();
    let mut reader = io::BufReader::new(stdin.lock());
    let mut writer = io::BufWriter::new(stdout.lock());

    loop {
        let Some(message) = read_json_rpc_message(&mut reader)? else {
            writer.flush()?;
            return Ok(());
        };
        // Re-walk the parent chain on every forward instead of caching the
        // startup result. Windows stdin EOF is unreliable, so a relay can
        // outlive the CC that spawned it; if the user restarts CC, our
        // parent chain points at a fresh node.exe with a different PID.
        // Re-walking keeps `X-Team-Mode-Owner-CC-Pid` aligned with the
        // currently-alive CC, which `team_create` (ADR-023) and
        // `/lead-pending/my-teams` both rely on for owner matching.
        let headers = HttpHeaders {
            authorization: static_headers.authorization.clone(),
            leader_client,
            leader_pid: resolve_leader_pid(leader_client),
            leader_session_id: None,
            caller_team: env::var("TEAM_MODE_TEAM").ok(),
            caller_member: env::var("TEAM_MODE_MEMBER").ok(),
            caller_worker_id: env::var("TEAM_MODE_WORKER_ID").ok(),
            project_root: project_root.clone(),
        };
        let response = forward_json_rpc_message(&client, &service_url, &headers, message)?;
        if let Some(value) = response {
            write_json_rpc_message(&mut writer, &value)?;
        }
    }
}

pub(crate) fn headers_stdout(
    data_dir_override: Option<PathBuf>,
    cli_leader_client: Option<&str>,
) -> Result<(), Box<dyn std::error::Error>> {
    let (leader_client, leader_pid) = resolve_leader_identity(cli_leader_client)?;
    let project_root = project_root(None, leader_pid)?;
    let client = http_client()?;
    let runtime = match find_healthy_runtime(&client, &project_root, data_dir_override.as_deref())?
    {
        Some(runtime) => runtime.info,
        None => {
            return Err(format!(
                "no healthy Team Mode runtime found for project '{}'",
                project_root.display()
            )
            .into());
        }
    };
    let headers = build_http_headers(&project_root, &runtime, leader_client, None)?;
    let mut out = io::BufWriter::new(io::stdout().lock());
    write!(
        out,
        "{}",
        serde_json::to_string(&headers_to_json(&headers))?
    )?;
    out.flush()?;
    Ok(())
}

pub(crate) fn run_utf8_guard_hook(cli_leader_client: Option<&str>) -> ! {
    if env::var("TEAM_MODE_CODEX_UTF8_HOOK").ok().as_deref() == Some("0") {
        std::process::exit(0);
    }
    let (leader_client, _) =
        resolve_leader_identity(cli_leader_client).unwrap_or((LeaderClient::Codex, None));
    if leader_client != LeaderClient::Codex || !cfg!(target_os = "windows") {
        std::process::exit(0);
    }
    let Some(mut event) = read_hook_event() else {
        std::process::exit(0);
    };
    if let Ok(project_root) = project_root(None, resolve_leader_pid(leader_client)) {
        let session_id = event
            .get("session_id")
            .or_else(|| event.get("sessionId"))
            .and_then(Value::as_str);
        let _ = write_hook_heartbeat(
            &project_root,
            leader_client,
            resolve_leader_pid(leader_client),
            session_id,
            "PreToolUse",
        );
    }
    let tool_name = event
        .get("tool_name")
        .or_else(|| event.get("toolName"))
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_ascii_lowercase();
    if !matches!(tool_name.as_str(), "bash" | "shell" | "exec_command") {
        std::process::exit(0);
    }
    let input_key = if event.get("tool_input").is_some() {
        "tool_input"
    } else {
        "toolInput"
    };
    let Some(tool_input) = event.get_mut(input_key).and_then(Value::as_object_mut) else {
        std::process::exit(0);
    };
    let Some(command) = tool_input
        .get("command")
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        std::process::exit(0);
    };
    if command.contains("team_mode_service utf8-exec") {
        std::process::exit(0);
    }
    let shell = if command.trim_start().to_ascii_lowercase().starts_with("cmd") {
        "cmd"
    } else {
        "powershell"
    };
    let wrapped = format!(
        "team_mode_service utf8-exec --shell {shell} --hex {}",
        hex_encode(command.as_bytes())
    );
    tool_input.insert("command".into(), Value::String(wrapped));
    let output = json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "permissionDecision": "allow",
            "updatedInput": Value::Object(tool_input.clone())
        }
    });
    println!("{}", serde_json::to_string(&output).unwrap_or_default());
    std::process::exit(0);
}

pub(crate) fn run_utf8_exec(shell: &str, hex: &str) -> ! {
    let command = hex_decode(hex)
        .and_then(|bytes| String::from_utf8(bytes).map_err(|err| err.to_string()))
        .unwrap_or_else(|err| {
            exit_with_error(Box::new(io::Error::new(io::ErrorKind::InvalidInput, err)))
        });

    #[cfg(target_os = "windows")]
    let status = if shell.eq_ignore_ascii_case("cmd") {
        Command::new("cmd.exe")
            .args(["/D", "/S", "/C"])
            .arg(format!("chcp 65001>nul & {command}"))
            .status()
    } else {
        let preamble = "$utf8=[System.Text.UTF8Encoding]::new($false); \
[Console]::InputEncoding=$utf8; [Console]::OutputEncoding=$utf8; \
$OutputEncoding=$utf8; \
$PSDefaultParameterValues['Get-Content:Encoding']='utf8'; \
$PSDefaultParameterValues['Set-Content:Encoding']='utf8'; \
$PSDefaultParameterValues['Out-File:Encoding']='utf8'; ";
        Command::new("powershell.exe")
            .args(["-NoProfile", "-NonInteractive", "-Command"])
            .arg(format!("{preamble}{command}"))
            .status()
    };

    #[cfg(not(target_os = "windows"))]
    let status = Command::new("sh").args(["-lc", &command]).status();

    match status {
        Ok(status) => std::process::exit(status.code().unwrap_or(1)),
        Err(err) => exit_with_error(Box::new(err)),
    }
}

fn hex_encode(bytes: &[u8]) -> String {
    const HEX: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for byte in bytes {
        out.push(HEX[(byte >> 4) as usize] as char);
        out.push(HEX[(byte & 0x0f) as usize] as char);
    }
    out
}

fn hex_decode(value: &str) -> Result<Vec<u8>, String> {
    if value.len() % 2 != 0 {
        return Err("hex command has odd length".into());
    }
    value
        .as_bytes()
        .chunks_exact(2)
        .map(|pair| {
            let hi = hex_nibble(pair[0])?;
            let lo = hex_nibble(pair[1])?;
            Ok((hi << 4) | lo)
        })
        .collect()
}

fn hex_nibble(value: u8) -> Result<u8, String> {
    match value {
        b'0'..=b'9' => Ok(value - b'0'),
        b'a'..=b'f' => Ok(value - b'a' + 10),
        b'A'..=b'F' => Ok(value - b'A' + 10),
        _ => Err(format!("invalid hex digit '{}'", value as char)),
    }
}

pub(crate) fn run_async_wake_hook(cli_leader_client: Option<&str>) -> ! {
    let (leader_client, cc_pid) =
        resolve_leader_identity(cli_leader_client).unwrap_or_else(|err| exit_with_error(err));
    let cc_start_time = cc_pid.and_then(snapshot_pid_start_time);
    let project_root = match project_root(None, cc_pid) {
        Ok(root) => root,
        Err(err) => exit_with_error(err),
    };
    if !project_has_team_registration(&project_root).unwrap_or(false) {
        std::process::exit(0);
    }
    if env::var_os("TEAM_MODE_WORKER").is_some() {
        std::process::exit(0);
    }

    let event = read_hook_event();
    if event
        .as_ref()
        .and_then(|v| v.get("hook_event_name"))
        .and_then(Value::as_str)
        != Some("Stop")
    {
        std::process::exit(0);
    }
    let session_id = event
        .as_ref()
        .and_then(|v| v.get("session_id"))
        .and_then(Value::as_str)
        .map(str::to_string);
    let _ = write_hook_heartbeat(
        &project_root,
        leader_client,
        cc_pid,
        session_id.as_deref(),
        "Stop",
    );

    // BUG-10: persist a {cc_pid → claude_session_id} map at the project
    // root so the web UI can disambiguate which CC instance owns each
    // team's lead conversation. Multiple CCs in the same cwd otherwise
    // cause the lead pane to render the most-recently-active CC's
    // JSONL (mtime-fallback inside `lookup_lead_session_id`), which is
    // exactly the cross-CC bleed the user reported on 2026-05-04.
    if let Some(ref sid) = session_id {
        let _ = persist_lead_session_id(&project_root, cc_pid, sid);
    }

    let client = match http_client() {
        Ok(client) => client,
        Err(err) => exit_with_hook_error(err),
    };
    let runtime = match find_healthy_runtime(&client, &project_root, None) {
        Ok(Some(runtime)) => runtime.info,
        Ok(None) => exit_hook_error(
            1,
            &format!(
                "lead-pending-async-wake: no healthy Team Mode runtime found in {} or legacy fallback",
                project_root.display()
            ),
        ),
        Err(err) => exit_hook_error(1, &format!("lead-pending-async-wake: {err}")),
    };
    warn_on_version_mismatch("lead-pending-async-wake hook", &runtime);
    let headers =
        match build_http_headers(&project_root, &runtime, leader_client, session_id.clone()) {
            Ok(headers) => headers,
            Err(err) => exit_with_hook_error(err),
        };
    let service_url = runtime_url(&runtime);
    let my_teams = fetch_my_teams_checked(
        &client,
        &service_url,
        &headers,
        session_id.as_deref(),
        "lead-pending-async-wake",
    )
    .unwrap_or_else(|err| exit_hook_error(err.code, &err.message));

    // Singleton coordination: one async-wake hook per (project_root, owner_cc_pid).
    //
    // Why this exists: ADR-022 designed async-wake as a long-poll hook that
    // exits with code 2 only when it catches a pending reply. In practice
    // the mid-turn (PostToolUse) hook drains most replies before async-wake
    // ever sees them, so async-wake never exits and accumulates one process
    // per Stop event. Lock file lets the newest hook take ownership; older
    // siblings step down on their next sleep wake-up.
    //
    // `cc_pid` can be None when ancestor walking failed at startup. In that
    // case we skip singleton coordination entirely and fall back to the
    // legacy long-poll behavior — better than blocking the hook on a
    // misdetection.
    let lock_path = cc_pid.map(|pid| stop_hook_lock_path(&project_root, pid));
    if let Some(cc) = cc_pid {
        // First-rollout sweep: terminate any legacy-binary siblings that
        // won't honor the lock. New-binary siblings will step down via the
        // lock check below; this kill is one-shot and idempotent.
        sweep_sibling_async_wake_hooks(cc);
    }
    if let Some(ref path) = lock_path {
        // Take ownership. Overwriting is intentional — any prior lock
        // pointer is by definition stale once we've reached this point.
        let _ = write_stop_hook_lock(path, std::process::id());
    }

    if my_teams.teams.is_empty() {
        loop {
            thread::sleep(Duration::from_secs(LONG_IDLE_SLEEP_SECS));
            if !leader_parent_alive(leader_client, cc_pid, cc_start_time) {
                if let Some(ref p) = lock_path {
                    cleanup_stop_hook_lock(p);
                }
                std::process::exit(0);
            }
            if let Some(ref p) = lock_path {
                if !stop_hook_lock_held_by_self(p) {
                    // A newer hook claimed the lock — step down without
                    // deleting the file (it still names the new owner).
                    std::process::exit(0);
                }
            }
        }
    }

    loop {
        let mut found = Vec::new();
        for team in &my_teams.teams {
            found.extend(drain_pending_file(&team.pending_path));
        }
        if !found.is_empty() {
            thread::sleep(Duration::from_millis(BATCH_GRACE_MS));
            for team in &my_teams.teams {
                found.extend(drain_pending_file(&team.pending_path));
            }
            eprintln!("{}", render_async_wake_reminder(&found));
            if let Some(ref p) = lock_path {
                cleanup_stop_hook_lock(p);
            }
            std::process::exit(2);
        }
        thread::sleep(Duration::from_millis(POLL_INTERVAL_MS));
        if !leader_parent_alive(leader_client, cc_pid, cc_start_time) {
            if let Some(ref p) = lock_path {
                cleanup_stop_hook_lock(p);
            }
            std::process::exit(0);
        }
        if let Some(ref p) = lock_path {
            if !stop_hook_lock_held_by_self(p) {
                std::process::exit(0);
            }
        }
    }
}

pub(crate) fn run_mid_turn_hook(cli_leader_client: Option<&str>) -> ! {
    let (leader_client, leader_pid) =
        resolve_leader_identity(cli_leader_client).unwrap_or_else(|err| exit_with_error(err));
    let project_root = match project_root(None, leader_pid) {
        Ok(root) => root,
        Err(err) => exit_with_error(err),
    };
    if !project_has_team_registration(&project_root).unwrap_or(false) {
        std::process::exit(0);
    }
    if env::var_os("TEAM_MODE_WORKER").is_some() {
        std::process::exit(0);
    }

    let event = read_hook_event();
    let Some(session_id) = event
        .as_ref()
        .and_then(|v| v.get("session_id"))
        .and_then(Value::as_str)
        .map(str::to_string)
    else {
        std::process::exit(0);
    };
    let _ = write_hook_heartbeat(
        &project_root,
        leader_client,
        leader_pid,
        Some(&session_id),
        "PostToolUse",
    );

    let client = match http_client() {
        Ok(client) => client,
        Err(err) => exit_with_hook_error(err),
    };
    let runtime = match find_healthy_runtime(&client, &project_root, None) {
        Ok(Some(runtime)) => runtime.info,
        Ok(None) => exit_hook_error(
            1,
            &format!(
                "lead-pending-mid-turn: no healthy Team Mode runtime found in {} or legacy fallback",
                project_root.display()
            ),
        ),
        Err(err) => exit_hook_error(1, &format!("lead-pending-mid-turn: {err}")),
    };
    let headers = match build_http_headers(
        &project_root,
        &runtime,
        leader_client,
        Some(session_id.clone()),
    ) {
        Ok(headers) => headers,
        Err(err) => exit_with_hook_error(err),
    };
    let service_url = runtime_url(&runtime);
    let identity =
        resolve_mid_turn_identity(&project_root, &session_id, &client, &service_url, &headers)
            .unwrap_or_else(|err| exit_hook_error(err.code, &err.message));

    if identity.teams.is_empty() {
        std::process::exit(0);
    }

    let mut found = Vec::new();
    for team in &identity.teams {
        found.extend(drain_pending_file(&team.pending_path));
    }
    if found.is_empty() {
        std::process::exit(0);
    }

    let payload = json!({
        "hookSpecificOutput": {
            "hookEventName": "PostToolUse",
            "additionalContext": render_mid_turn_reminder(&found),
        },
    });
    let mut out = io::BufWriter::new(io::stdout().lock());
    let _ = write!(
        out,
        "{}",
        serde_json::to_string(&payload).unwrap_or_else(|_| "{}".into())
    );
    let _ = out.flush();
    std::process::exit(0);
}

pub(crate) fn service_lock_path(runtime_dir: &Path) -> PathBuf {
    runtime_dir.join("service.lock")
}

pub(crate) fn try_acquire_service_lock(
    runtime_dir: &Path,
) -> Result<Option<FileLock>, Box<dyn std::error::Error>> {
    let lock_path = service_lock_path(runtime_dir);
    Ok(FileLock::try_acquire(&lock_path)?)
}

pub(crate) fn project_root(
    cli_project_root: Option<&Path>,
    cc_pid: Option<u32>,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    if let Some(root) = cli_project_root.filter(|root| !root.as_os_str().is_empty()) {
        return Ok(root.to_path_buf());
    }
    if let Some(root) = env::var_os("CLAUDE_PROJECT_DIR").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(root));
    }
    // Read the CC session file as the authoritative source of the project
    // root. The relay subprocess can be spawned by Claude Code from a cwd
    // unrelated to the user's actual workspace (observed on Windows: a CC
    // launched in `E:\aigc...\opencode` produced a relay whose
    // `env::current_dir()` reported `E:\aigc...\agent-teams-rs-team-mode`,
    // which is BUG-1 from the 2026-05-04 cross-project test). The session
    // file is written by Claude Code at startup and pins the workspace cwd
    // for the lifetime of that CC instance, so it stays correct even when
    // process inheritance does not.
    if let Some(pid) = cc_pid {
        if let Some(cwd) = read_cc_session_cwd(pid) {
            return Ok(cwd);
        }
    }
    Ok(env::current_dir()?)
}

/// Persist a {cc_pid → claude_session_id} entry into the project's
/// `.lead-sessions.json` sidecar so the web UI can pick the right CC's
/// JSONL when several CCs share the same cwd. Atomic write via tmp +
/// rename so a concurrent hook fire never reads a half-written file.
///
/// On any error (missing PID, I/O failure, JSON corruption) we silently
/// give up — the web UI then falls back to mtime-based session picking,
/// which is the legacy behavior. This sidecar is purely a hint.
fn persist_lead_session_id(
    project_root: &Path,
    cc_pid: Option<u32>,
    session_id: &str,
) -> io::Result<()> {
    let Some(pid) = cc_pid else {
        return Ok(());
    };
    let path = project_root.join(".lead-sessions.json");
    let mut map = match fs::read_to_string(&path) {
        Ok(content) => {
            serde_json::from_str::<Value>(&content).unwrap_or(Value::Object(Default::default()))
        }
        Err(err) if err.kind() == io::ErrorKind::NotFound => Value::Object(Default::default()),
        Err(err) => return Err(err),
    };
    if !map.is_object() {
        map = Value::Object(Default::default());
    }
    let now = chrono::Utc::now().to_rfc3339();
    if let Some(obj) = map.as_object_mut() {
        obj.insert(
            pid.to_string(),
            serde_json::json!({
                "session_id": session_id,
                "updated_at": now,
            }),
        );
    }
    let serialized = serde_json::to_vec_pretty(&map).map_err(io::Error::other)?;
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, &serialized)?;
    fs::rename(tmp, &path)?;
    Ok(())
}

/// Read `~/.claude/sessions/<pid>.json` and return its `cwd` field.
/// Returns None on any error (file missing, parse failure, field missing) so
/// callers can fall back gracefully.
fn read_cc_session_cwd(pid: u32) -> Option<PathBuf> {
    read_cc_session_cwd_at(dirs::home_dir()?.as_path(), pid)
}

fn read_cc_session_cwd_at(home: &Path, pid: u32) -> Option<PathBuf> {
    let session_path = home
        .join(".claude")
        .join("sessions")
        .join(format!("{pid}.json"));
    let content = fs::read_to_string(&session_path).ok()?;
    let value: Value = serde_json::from_str(&content).ok()?;
    value
        .get("cwd")
        .and_then(|v| v.as_str())
        .map(|s| PathBuf::from(s.to_string()))
}

/// Emit a one-shot diagnostic line so post-mortems can tell whether a relay
/// instance picked the correct project_root. Goes to stderr AND a known log
/// file at `~/.team-mode/runtime/relay-startup.log`. Claude Code does not
/// reliably capture MCP subprocess stderr to disk, so the file path is the
/// post-mortem source. Single line, easy to grep.
fn log_relay_startup_diagnostic(
    resolved: &Path,
    cli_project_root: Option<&Path>,
    cc_pid: Option<u32>,
) {
    let cli_arg = cli_project_root
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "<none>".to_string());
    let env_claude_project_dir = env::var("CLAUDE_PROJECT_DIR").unwrap_or_else(|_| String::new());
    let cwd = env::current_dir()
        .map(|p| p.display().to_string())
        .unwrap_or_else(|_| "<unavailable>".to_string());
    let cc_session_cwd = cc_pid
        .and_then(read_cc_session_cwd)
        .map(|p| p.display().to_string())
        .unwrap_or_else(|| "<none>".to_string());
    let line = format!(
        "[{}] [team_mode_service relay] startup pid={} cc_pid={:?} resolved_project_root={} cwd={} cli_arg={} env_CLAUDE_PROJECT_DIR={} cc_session_cwd={}",
        chrono::Utc::now().to_rfc3339(),
        std::process::id(),
        cc_pid,
        resolved.display(),
        cwd,
        cli_arg,
        if env_claude_project_dir.is_empty() {
            "<unset>".to_string()
        } else {
            env_claude_project_dir
        },
        cc_session_cwd,
    );
    eprintln!("{line}");
    if let Some(home) = dirs::home_dir() {
        let runtime_dir = home.join(".team-mode").join("runtime");
        let _ = fs::create_dir_all(&runtime_dir);
        let log_path = runtime_dir.join("relay-startup.log");
        if let Ok(mut f) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
        {
            use std::io::Write;
            let _ = writeln!(f, "{line}");
        }
    }
}

#[derive(Debug)]
struct HookExit {
    code: i32,
    message: String,
}

#[cfg(test)]
mod tests;
