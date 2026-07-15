use super::*;

pub(super) fn global_runtime_dir() -> Result<PathBuf, Box<dyn std::error::Error>> {
    if let Some(value) = env::var_os("TEAM_MODE_HOME").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(value).join("runtime"));
    }
    let home = dirs::home_dir().ok_or_else(|| {
        "could not resolve home directory for global Team Mode runtime".to_string()
    })?;
    Ok(home.join(".team-mode").join("runtime"))
}

pub(super) fn runtime_info_path_candidates(
    _project_root: &Path,
    _data_dir_override: Option<&Path>,
) -> Result<Vec<PathBuf>, Box<dyn std::error::Error>> {
    Ok(vec![global_runtime_dir()?.join("http-mcp.json")])
}

pub(super) fn service_exe_path() -> Result<PathBuf, Box<dyn std::error::Error>> {
    if let Some(path) = env::var_os("TEAM_MODE_SERVICE_EXE").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(path));
    }
    Ok(env::current_exe()?)
}

pub(super) fn project_has_team_registration(
    project_root: &Path,
) -> Result<bool, Box<dyn std::error::Error>> {
    project_has_team_registration_with_home(project_root, dirs::home_dir().as_deref())
}

pub(super) fn project_has_team_registration_with_home(
    project_root: &Path,
    home: Option<&Path>,
) -> Result<bool, Box<dyn std::error::Error>> {
    let mcp = project_root.join(".mcp.json");
    if mcp.exists() {
        if let Ok(value) = read_json_file(&mcp) {
            if mcp_json_has_team_mode(&value) {
                return Ok(true);
            }
        }
    }

    for path in [
        project_root.join(".claude").join("settings.json"),
        project_root.join(".claude").join("settings.local.json"),
        project_root.join(".codex").join("hooks.json"),
    ] {
        if path.exists() {
            if let Ok(value) = read_json_file(&path) {
                if settings_has_team_mode_hooks(&value) {
                    return Ok(true);
                }
            }
        }
    }

    // Fallback: if Team Mode is installed at user scope (~/.claude.json mcpServers
    // or ~/.claude/settings.json hooks), every project participates by default.
    // Without this, projects that never ran `team_mode_service init` would have
    // their Stop hook silently exit — exactly the BUG-3 scenario from the
    // 2026-05-04 cross-project test handoff.
    if let Some(home) = home {
        let global_mcp = home.join(".claude.json");
        if global_mcp.exists() {
            if let Ok(value) = read_json_file(&global_mcp) {
                if mcp_json_has_team_mode(&value) {
                    return Ok(true);
                }
            }
        }
        let global_settings = home.join(".claude").join("settings.json");
        if global_settings.exists() {
            if let Ok(value) = read_json_file(&global_settings) {
                if settings_has_team_mode_hooks(&value) {
                    return Ok(true);
                }
            }
        }
        let global_codex_hooks = home.join(".codex").join("hooks.json");
        if global_codex_hooks.exists() {
            if let Ok(value) = read_json_file(&global_codex_hooks) {
                if settings_has_team_mode_hooks(&value) {
                    return Ok(true);
                }
            }
        }
        let global_codex_config = home.join(".codex").join("config.toml");
        if let Ok(config) = fs::read_to_string(global_codex_config) {
            if config.contains("[mcp_servers.\"team-mode\"]")
                && config.contains("team_mode_service")
            {
                return Ok(true);
            }
        }
    }

    Ok(false)
}

pub(super) fn mcp_json_has_team_mode(value: &Value) -> bool {
    value
        .get("mcpServers")
        .and_then(Value::as_object)
        .map(|servers| servers.contains_key("team-mode"))
        .unwrap_or(false)
}

pub(super) fn settings_has_team_mode_hooks(value: &Value) -> bool {
    json_contains_string(value, "lead-pending-async-wake.js")
        || json_contains_string(value, "lead-pending-mid-turn.js")
        || json_contains_string(value, "team_mode_service hook async-wake")
        || json_contains_string(value, "team_mode_service hook mid-turn")
        || json_contains_string(value, "team_mode_service hook utf8-guard")
}

pub(super) fn read_runtime_info_from_path(
    path: &Path,
) -> Result<RuntimeInfo, Box<dyn std::error::Error>> {
    let content = fs::read_to_string(path)?;
    let info: RuntimeInfo = serde_json::from_str(&content).map_err(|err| {
        io::Error::other(format!(
            "failed to parse runtime info '{}': {err}",
            path.display()
        ))
    })?;
    Ok(info)
}

pub(super) fn wait_for_runtime_info(
    path: &Path,
) -> Result<RuntimeInfo, Box<dyn std::error::Error>> {
    let deadline = Instant::now() + Duration::from_secs(RELAY_SPAWN_TIMEOUT_SECS);
    let mut last_error = None;
    while Instant::now() < deadline {
        match read_runtime_info_from_path(path) {
            Ok(info) => return Ok(info),
            Err(err) => last_error = Some(err.to_string()),
        }
        thread::sleep(Duration::from_millis(RELAY_SPAWN_POLL_MS));
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        format!(
            "service spawn failed: {}",
            last_error.unwrap_or_else(|| "runtime info file timed out".into())
        ),
    )
    .into())
}

pub(super) fn runtime_base_url(info: &RuntimeInfo) -> String {
    runtime_url(info)
        .trim_end_matches("/mcp")
        .trim_end_matches('/')
        .to_string()
}

pub(super) fn probe_healthz(
    client: &reqwest::blocking::Client,
    info: &RuntimeInfo,
    expected_runtime_dir: &Path,
) -> Result<(), HealthProbeError> {
    let url = format!("{}/healthz", runtime_base_url(info));
    let response = client
        .get(url)
        .send()
        .map_err(|err| HealthProbeError::Transient(err.to_string()))?;
    let status = response.status();
    let text = response
        .text()
        .map_err(|err| HealthProbeError::Transient(err.to_string()))?;
    if !status.is_success() {
        return Err(HealthProbeError::Transient(format!(
            "HTTP {}: {text}",
            status
        )));
    }
    let value: Value =
        serde_json::from_str(&text).map_err(|err| HealthProbeError::Transient(err.to_string()))?;
    if value.get("status").and_then(Value::as_str) != Some("ok") {
        return Err(HealthProbeError::Transient(
            "healthz response missing ok status".into(),
        ));
    }
    if info.installation_id.is_some()
        && value.get("service_signature").and_then(Value::as_str) != Some("agent-teams-team-mode")
    {
        return Err(HealthProbeError::IdentityMismatch(
            "service identity mismatch: healthz response has no Team Mode signature".into(),
        ));
    }
    let actual_runtime_dir = value
        .get("runtime_dir")
        .and_then(Value::as_str)
        .ok_or_else(|| {
            HealthProbeError::IdentityMismatch(
                "service identity mismatch: healthz response missing runtime_dir".into(),
            )
        })?;
    if Path::new(actual_runtime_dir) != expected_runtime_dir {
        return Err(HealthProbeError::IdentityMismatch(format!(
            "service identity mismatch: expected runtime_dir '{}' but healthz reported '{}'",
            expected_runtime_dir.display(),
            actual_runtime_dir
        )));
    }
    let actual_lock_holder_pid = value
        .get("lock_holder_pid")
        .and_then(Value::as_u64)
        .ok_or_else(|| {
            HealthProbeError::IdentityMismatch(
                "service identity mismatch: healthz response missing lock_holder_pid".into(),
            )
        })?;
    if actual_lock_holder_pid != u64::from(info.pid) {
        return Err(HealthProbeError::IdentityMismatch(format!(
            "service identity mismatch: expected lock_holder_pid {} but healthz reported {}",
            info.pid, actual_lock_holder_pid
        )));
    }
    for (field, expected) in [
        ("installation_id", info.installation_id.as_deref()),
        ("instance_id", info.instance_id.as_deref()),
        ("process_started_at", info.process_started_at.as_deref()),
    ] {
        if let Some(expected) = expected {
            let actual = value.get(field).and_then(Value::as_str).ok_or_else(|| {
                HealthProbeError::IdentityMismatch(format!(
                    "service identity mismatch: healthz response missing {field}"
                ))
            })?;
            if actual != expected {
                return Err(HealthProbeError::IdentityMismatch(format!(
                    "service identity mismatch: {field} expected '{expected}' but got '{actual}'"
                )));
            }
        }
    }
    if let Some(runtime_dir) = info.runtime_dir.as_deref() {
        if runtime_dir != expected_runtime_dir {
            return Err(HealthProbeError::IdentityMismatch(format!(
                "runtime metadata mismatch: expected '{}' but file records '{}'",
                expected_runtime_dir.display(),
                runtime_dir.display()
            )));
        }
    }
    Ok(())
}

pub(super) fn wait_for_healthz(
    client: &reqwest::blocking::Client,
    info: &RuntimeInfo,
    expected_runtime_dir: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let deadline = Instant::now() + Duration::from_secs(RELAY_SPAWN_TIMEOUT_SECS);
    let mut last_error = None;
    while Instant::now() < deadline {
        match probe_healthz(client, info, expected_runtime_dir) {
            Ok(()) => return Ok(()),
            Err(HealthProbeError::Transient(err)) => last_error = Some(err),
            Err(HealthProbeError::IdentityMismatch(err)) => {
                return Err(io::Error::other(err).into());
            }
        }
        thread::sleep(Duration::from_millis(RELAY_SPAWN_POLL_MS));
    }
    Err(io::Error::new(
        io::ErrorKind::TimedOut,
        format!(
            "service spawn failed: {}",
            last_error.unwrap_or_else(|| "healthz probe timed out".into())
        ),
    )
    .into())
}

pub(super) fn find_healthy_runtime(
    client: &reqwest::blocking::Client,
    project_root: &Path,
    data_dir_override: Option<&Path>,
) -> Result<Option<ResolvedRuntime>, Box<dyn std::error::Error>> {
    for path in runtime_info_path_candidates(project_root, data_dir_override)? {
        if !path.exists() {
            continue;
        }
        let Ok(info) = read_runtime_info_from_path(&path) else {
            continue;
        };
        let Some(runtime_dir) = path.parent() else {
            continue;
        };
        match probe_healthz(client, &info, runtime_dir) {
            Ok(()) => return Ok(Some(ResolvedRuntime { info })),
            Err(HealthProbeError::Transient(_)) => continue,
            Err(HealthProbeError::IdentityMismatch(err)) => {
                return Err(io::Error::other(err).into());
            }
        }
    }
    Ok(None)
}

pub(super) fn build_relay_spawn_spec(
    project_root: &Path,
    data_dir_override: Option<&Path>,
    runtime_dir: &Path,
    port: u16,
) -> Result<RelaySpawnSpec, Box<dyn std::error::Error>> {
    Ok(RelaySpawnSpec {
        service_exe: service_exe_path()?,
        project_root: project_root.to_path_buf(),
        data_dir_override: data_dir_override.map(Path::to_path_buf),
        runtime_dir: runtime_dir.to_path_buf(),
        port,
    })
}

pub(super) fn ensure_runtime_for_relay(
    project_root: &Path,
    data_dir_override: Option<&Path>,
    client: &reqwest::blocking::Client,
) -> Result<RuntimeInfo, Box<dyn std::error::Error>> {
    ensure_runtime_for_relay_with_spawn(
        project_root,
        data_dir_override,
        client,
        spawn_service_detached,
    )
}

pub(super) fn ensure_runtime_for_relay_with_spawn<F>(
    project_root: &Path,
    data_dir_override: Option<&Path>,
    client: &reqwest::blocking::Client,
    spawn_service: F,
) -> Result<RuntimeInfo, Box<dyn std::error::Error>>
where
    F: Fn(&RelaySpawnSpec) -> Result<(), Box<dyn std::error::Error>>,
{
    let configured_port = configured_service_port()?;
    let runtime_dir = global_runtime_dir()?;
    ensure_runtime_for_relay_with_spawn_at(
        project_root,
        data_dir_override,
        client,
        &runtime_dir,
        configured_port,
        spawn_service,
    )
}

pub(super) fn ensure_runtime_for_relay_with_spawn_at<F>(
    project_root: &Path,
    data_dir_override: Option<&Path>,
    client: &reqwest::blocking::Client,
    runtime_dir: &Path,
    configured_port: u16,
    spawn_service: F,
) -> Result<RuntimeInfo, Box<dyn std::error::Error>>
where
    F: Fn(&RelaySpawnSpec) -> Result<(), Box<dyn std::error::Error>>,
{
    let runtime_path = runtime_dir.join("http-mcp.json");
    let healthy = if runtime_path.exists() {
        match read_runtime_info_from_path(&runtime_path) {
            Ok(info) => match probe_healthz(client, &info, runtime_dir) {
                Ok(()) => Some(ResolvedRuntime { info }),
                Err(HealthProbeError::Transient(err)) if service_pid_alive(info.pid) => {
                    return Err(io::Error::other(format!(
                        "registered Team Mode service pid={} is alive but unavailable: {err}; refusing to start a duplicate instance",
                        info.pid
                    ))
                    .into());
                }
                Err(HealthProbeError::Transient(_)) => {
                    let _ = fs::remove_file(&runtime_path);
                    None
                }
                Err(HealthProbeError::IdentityMismatch(err)) => {
                    return Err(io::Error::other(err).into());
                }
            },
            Err(_) => None,
        }
    } else {
        None
    };
    if let Some(runtime) = healthy {
        let actual_port = runtime.info.port.unwrap_or(DEFAULT_PORT);
        if actual_port != configured_port {
            return Err(io::Error::other(format!(
                "configured Team Mode port is {configured_port}, but the registered service uses {actual_port}; automatic port adoption is disabled"
            ))
            .into());
        }
        return Ok(runtime.info);
    }

    let spawn_spec = build_relay_spawn_spec(
        project_root,
        data_dir_override,
        runtime_dir,
        configured_port,
    )?;
    spawn_service(&spawn_spec)?;
    let spawned_runtime = wait_for_runtime_info(&spawn_spec.runtime_dir.join("http-mcp.json"))?;
    wait_for_healthz(client, &spawned_runtime, &spawn_spec.runtime_dir)?;
    Ok(spawned_runtime)
}

pub(super) fn service_pid_alive(pid: u32) -> bool {
    use sysinfo::{Pid, ProcessesToUpdate, System};
    let mut system = System::new();
    let target = Pid::from_u32(pid);
    system.refresh_processes(ProcessesToUpdate::Some(&[target]), true);
    system.process(target).is_some()
}

pub(super) fn configured_service_port() -> Result<u16, Box<dyn std::error::Error>> {
    match env::var("TEAM_MODE_PORT") {
        Ok(value) => value.parse::<u16>().map_err(|err| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("TEAM_MODE_PORT must be a valid TCP port: {err}"),
            )
            .into()
        }),
        Err(env::VarError::NotPresent) => Ok(DEFAULT_PORT),
        Err(err) => Err(io::Error::other(err.to_string()).into()),
    }
}

pub(super) fn runtime_url(info: &RuntimeInfo) -> String {
    if let Some(url) = &info.url {
        return url.clone();
    }
    let host = info.host.as_deref().unwrap_or(DEFAULT_HOST);
    let port = info.port.unwrap_or(DEFAULT_PORT);
    format!("http://{host}:{port}/mcp")
}

pub(super) fn runtime_token_path(project_root: &Path, info: &RuntimeInfo) -> PathBuf {
    if info.token_file.is_absolute() {
        info.token_file.clone()
    } else {
        project_root.join(&info.token_file)
    }
}

pub(super) fn build_http_headers(
    project_root: &Path,
    info: &RuntimeInfo,
    leader_client: LeaderClient,
    leader_session_id: Option<String>,
) -> Result<HttpHeaders, Box<dyn std::error::Error>> {
    let token_path = runtime_token_path(project_root, info);
    let token = fs::read_to_string(&token_path)?.trim().to_string();
    if token.is_empty() {
        return Err(
            io::Error::other(format!("token file '{}' is empty", token_path.display())).into(),
        );
    }

    let leader_pid = resolve_leader_pid(leader_client);
    Ok(HttpHeaders {
        authorization: format!("Bearer {token}"),
        leader_client,
        leader_pid,
        leader_session_id,
        caller_team: env::var("TEAM_MODE_TEAM").ok(),
        caller_member: env::var("TEAM_MODE_MEMBER").ok(),
        caller_worker_id: env::var("TEAM_MODE_WORKER_ID").ok(),
        project_root: project_root.to_path_buf(),
    })
}

pub(super) fn headers_to_json(headers: &HttpHeaders) -> Value {
    let mut map = Map::new();
    map.insert("Authorization".into(), json!(headers.authorization));
    map.insert(
        "X-Team-Mode-Leader-Client".into(),
        json!(headers.leader_client.as_str()),
    );
    if let Some(pid) = headers.leader_pid {
        map.insert("X-Team-Mode-Leader-Pid".into(), json!(pid));
        map.insert("X-Team-Mode-Owner-CC-Pid".into(), json!(pid));
    }
    if let Some(session_id) = headers.leader_session_id.as_deref() {
        map.insert("X-Team-Mode-Leader-Session".into(), json!(session_id));
    }
    if let Some(team) = headers.caller_team.as_deref() {
        map.insert("X-Team-Mode-Team".into(), json!(team));
    }
    if let Some(member) = headers.caller_member.as_deref() {
        map.insert("X-Team-Mode-Member".into(), json!(member));
    }
    if let Some(worker_id) = headers.caller_worker_id.as_deref() {
        map.insert("X-Team-Mode-Worker-Id".into(), json!(worker_id));
    }
    map.insert(
        "X-Team-Mode-Project-Root".into(),
        json!(headers.project_root.to_string_lossy().to_string()),
    );
    Value::Object(map)
}

pub(super) fn http_client() -> Result<reqwest::blocking::Client, Box<dyn std::error::Error>> {
    http_client_with_timeout(Duration::from_secs(5))
}

/// Relay forwards tool calls (worker_add, team_create, etc.) over this client.
/// Some tools (notably `worker_add` with codex spawn) take 5-15s normally and
/// can exceed 30s on slow disks. The default 5s `http_client()` cuts those
/// requests short, the relay returns Err, exits, and the CC sees
/// `MCP error -32000: Connection closed` — even though the service-side spawn
/// kept running and the worker came up. Use a generous ceiling here so
/// long-running tool dispatches can complete and the relay can deliver the
/// real response back to the CC.
pub(super) fn http_client_for_relay_forward()
-> Result<reqwest::blocking::Client, Box<dyn std::error::Error>> {
    http_client_with_timeout(Duration::from_secs(120))
}

pub(super) fn http_client_with_timeout(
    timeout: Duration,
) -> Result<reqwest::blocking::Client, Box<dyn std::error::Error>> {
    Ok(reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(timeout)
        .build()?)
}

pub(super) fn spawn_service_detached(
    spec: &RelaySpawnSpec,
) -> Result<(), Box<dyn std::error::Error>> {
    let mut command = Command::new(&spec.service_exe);
    // Redirect the service's stderr to a persistent log file under
    // `~/.team-mode/runtime/service.log`. The service emits structured
    // tracing (INFO `event=http_call_context` per MCP request, etc.) to
    // stderr; without this, the lazy-spawn flow piped stderr to
    // /dev/null and every diagnostic line vanished — making routing
    // failures (BUG-11 cross-project header drop) impossible to debug
    // post-mortem. Append mode so existing log history survives a
    // service restart.
    let stderr_target: Stdio = dirs::home_dir()
        .map(|home| home.join(".team-mode").join("runtime").join("service.log"))
        .and_then(|path| {
            if let Some(parent) = path.parent() {
                let _ = fs::create_dir_all(parent);
            }
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)
                .ok()
                .map(Stdio::from)
        })
        .unwrap_or_else(Stdio::null);
    command
        .arg("--project-root")
        .arg(&spec.project_root)
        .arg("--port")
        .arg(spec.port.to_string())
        .current_dir(&spec.project_root)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(stderr_target);
    if let Some(data_dir) = &spec.data_dir_override {
        command.arg("--data-dir").arg(data_dir);
    }

    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const DETACHED_PROCESS: u32 = 0x0000_0008;
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_BREAKAWAY_FROM_JOB: u32 = 0x0100_0000;
        command.creation_flags(
            DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP | CREATE_BREAKAWAY_FROM_JOB,
        );
    }

    match command.spawn() {
        Ok(_child) => Ok(()),
        #[cfg(target_os = "windows")]
        Err(err) if err.raw_os_error() == Some(5) => {
            use std::os::windows::process::CommandExt;
            const DETACHED_PROCESS: u32 = 0x0000_0008;
            const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
            tracing::warn!(
                "relay spawn with CREATE_BREAKAWAY_FROM_JOB denied; retrying without it"
            );
            let mut retry = Command::new(&spec.service_exe);
            // Mirror the primary spawn's stderr redirect so the
            // fallback path (without CREATE_BREAKAWAY_FROM_JOB) also
            // captures the tracing log.
            let retry_stderr: Stdio = dirs::home_dir()
                .map(|home| home.join(".team-mode").join("runtime").join("service.log"))
                .and_then(|path| {
                    if let Some(parent) = path.parent() {
                        let _ = fs::create_dir_all(parent);
                    }
                    std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(path)
                        .ok()
                        .map(Stdio::from)
                })
                .unwrap_or_else(Stdio::null);
            retry
                .arg("--project-root")
                .arg(&spec.project_root)
                .arg("--port")
                .arg(spec.port.to_string())
                .current_dir(&spec.project_root)
                .stdin(Stdio::null())
                .stdout(Stdio::null())
                .stderr(retry_stderr);
            if let Some(data_dir) = &spec.data_dir_override {
                retry.arg("--data-dir").arg(data_dir);
            }
            retry.creation_flags(DETACHED_PROCESS | CREATE_NEW_PROCESS_GROUP);
            retry.spawn().map(|_child| ()).map_err(|err| {
                io::Error::other(format!("failed to spawn team_mode_service: {err}")).into()
            })
        }
        Err(err) => {
            Err(io::Error::other(format!("failed to spawn team_mode_service: {err}")).into())
        }
    }
}

pub(super) fn forward_json_rpc_message(
    client: &reqwest::blocking::Client,
    service_url: &str,
    headers: &HttpHeaders,
    payload: Value,
) -> Result<Option<Value>, Box<dyn std::error::Error>> {
    let mut request = client.post(service_url).json(&payload);
    request = request.header("Authorization", &headers.authorization);
    request = request.header("X-Team-Mode-Leader-Client", headers.leader_client.as_str());
    if let Some(pid) = headers.leader_pid {
        request = request.header("X-Team-Mode-Leader-Pid", pid.to_string());
        request = request.header("X-Team-Mode-Owner-CC-Pid", pid.to_string());
    }
    if let Some(session_id) = headers.leader_session_id.as_deref() {
        request = request.header("X-Team-Mode-Leader-Session", session_id);
    }
    if let Some(team) = headers.caller_team.as_deref() {
        request = request.header("X-Team-Mode-Team", team);
    }
    if let Some(member) = headers.caller_member.as_deref() {
        request = request.header("X-Team-Mode-Member", member);
    }
    if let Some(worker_id) = headers.caller_worker_id.as_deref() {
        request = request.header("X-Team-Mode-Worker-Id", worker_id);
    }
    request = request.header(
        "X-Team-Mode-Project-Root",
        headers.project_root.to_string_lossy().to_string(),
    );
    let response = request.send()?;
    let status = response.status();
    if status.as_u16() == 202 {
        return Ok(None);
    }
    let text = response.text()?;
    if !status.is_success() {
        return Err(io::Error::other(format!("HTTP {}: {text}", status)).into());
    }
    if text.trim().is_empty() {
        return Ok(None);
    }
    Ok(Some(serde_json::from_str(&text)?))
}
