use super::*;

pub(super) fn read_hook_event() -> Option<Value> {
    let mut raw = String::new();
    if io::stdin().read_to_string(&mut raw).is_err() {
        return None;
    }
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return None;
    }
    serde_json::from_str(trimmed).ok()
}

pub(super) fn fetch_my_teams(
    client: &reqwest::blocking::Client,
    service_url: &str,
    headers: &HttpHeaders,
    session_id: Option<&str>,
) -> Result<MyTeamsResponse, Box<dyn std::error::Error>> {
    // `service_url` is the MCP endpoint (e.g. `http://127.0.0.1:8786/mcp`)
    // stored in runtime JSON for stdio relay forwarding. The /lead-pending
    // routes hang off the service base, NOT under /mcp, so strip any /mcp
    // suffix before appending. Without this the request 404s and async-wake
    // exits before draining any pending replies.
    let base = service_url
        .trim_end_matches('/')
        .strip_suffix("/mcp")
        .unwrap_or_else(|| service_url.trim_end_matches('/'));
    let url = format!("{base}/lead-pending/my-teams");
    // Use the already-walked CC PID from headers (or walk fresh as fallback).
    // ADR-028: service trusts caller-supplied PID without re-walking, so
    // sending raw `std::process::id()` (the hook's own PID, not CC's) makes
    // service look up owner=hook_pid, never match real owner=cc_pid, and
    // return teams=[]. Hook then enters LONG_IDLE_SLEEP and never drains.
    let leader_pid = headers
        .leader_pid
        .or_else(|| resolve_leader_pid(headers.leader_client))
        .unwrap_or_else(std::process::id);
    let mut request = client.get(url).query(&[
        ("pid", leader_pid.to_string()),
        ("leader_client", headers.leader_client.as_str().to_string()),
    ]);
    if let Some(session_id) = session_id {
        request = request.query(&[("session_id", session_id)]);
    }
    request = request.header("Authorization", &headers.authorization);
    request = request.header("X-Team-Mode-Leader-Client", headers.leader_client.as_str());
    request = request.header("X-Team-Mode-Leader-Pid", leader_pid.to_string());
    request = request.header(
        "X-Team-Mode-Project-Root",
        headers.project_root.to_string_lossy().to_string(),
    );
    let response = request.send()?;
    let status = response.status();
    let text = response.text()?;
    if !status.is_success() {
        return Err(io::Error::other(format!("HTTP {}: {text}", status)).into());
    }
    Ok(serde_json::from_str(&text)?)
}

pub(super) fn fetch_my_teams_checked(
    client: &reqwest::blocking::Client,
    service_url: &str,
    headers: &HttpHeaders,
    session_id: Option<&str>,
    hook_name: &str,
) -> Result<MyTeamsResponse, HookExit> {
    fetch_my_teams(client, service_url, headers, session_id).map_err(|err| HookExit {
        code: 1,
        message: format!("{hook_name}: /my-teams query failed: {err}"),
    })
}

pub(super) fn identity_cache_path(
    project_root: &Path,
    leader_client: LeaderClient,
    session_id: &str,
) -> PathBuf {
    let safe = session_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .take(80)
        .collect::<String>();
    project_root.join(".agent-teams").join(format!(
        ".leader-identity.{}.{safe}.json",
        leader_client.as_str()
    ))
}

pub(super) fn legacy_identity_cache_path(project_root: &Path, session_id: &str) -> PathBuf {
    let safe = session_id
        .chars()
        .map(|ch| {
            if ch.is_ascii_alphanumeric() || matches!(ch, '.' | '-' | '_') {
                ch
            } else {
                '_'
            }
        })
        .take(80)
        .collect::<String>();
    project_root
        .join(".agent-teams")
        .join(format!(".cc-identity.{safe}.json"))
}

pub(super) fn read_identity_cache(
    project_root: &Path,
    leader_client: LeaderClient,
    session_id: &str,
) -> Result<Option<IdentityCache>, Box<dyn std::error::Error>> {
    let current = identity_cache_path(project_root, leader_client, session_id);
    let legacy = legacy_identity_cache_path(project_root, session_id);
    let path = if current.exists() {
        current
    } else if legacy.exists() {
        legacy
    } else {
        return Ok(None);
    };
    let value: IdentityCache =
        serde_json::from_str(&fs::read_to_string(&path)?).map_err(|err| {
            io::Error::other(format!(
                "failed to parse identity cache '{}': {err}",
                path.display()
            ))
        })?;
    if value.session_id == session_id {
        Ok(Some(value))
    } else {
        Ok(None)
    }
}

pub(super) fn resolve_mid_turn_identity(
    project_root: &Path,
    session_id: &str,
    client: &reqwest::blocking::Client,
    service_url: &str,
    headers: &HttpHeaders,
) -> Result<IdentityCache, HookExit> {
    if let Ok(Some(cache)) = read_identity_cache(project_root, headers.leader_client, session_id) {
        return Ok(cache);
    }

    let result = fetch_my_teams_checked(
        client,
        service_url,
        headers,
        Some(session_id),
        "lead-pending-mid-turn",
    )?;
    let cache = IdentityCache {
        session_id: session_id.to_string(),
        cached_at: chrono::Utc::now().to_rfc3339(),
        leader_client: result.leader_client.unwrap_or(headers.leader_client),
        leader_pid: result.leader_pid.or(result.cc_pid),
        cc_pid: result.cc_pid,
        teams: result.teams,
    };
    let _ = write_identity_cache(project_root, &cache);
    Ok(cache)
}

pub(super) fn write_identity_cache(
    project_root: &Path,
    cache: &IdentityCache,
) -> Result<(), Box<dyn std::error::Error>> {
    let path = identity_cache_path(project_root, cache.leader_client, &cache.session_id);
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("json.tmp");
    fs::write(&tmp, serde_json::to_string_pretty(cache)?)?;
    fs::rename(tmp, path)?;
    Ok(())
}

pub(super) fn write_hook_heartbeat(
    project_root: &Path,
    leader_client: LeaderClient,
    leader_pid: Option<u32>,
    session_id: Option<&str>,
    event_name: &str,
) -> Result<(), Box<dyn std::error::Error>> {
    let dir = project_root
        .join(".agent-teams")
        .join("runtime")
        .join("leader-hooks");
    fs::create_dir_all(&dir)?;
    let pid = leader_pid.unwrap_or_else(std::process::id);
    let path = dir.join(format!("{}-{pid}.json", leader_client.as_str()));
    let tmp = path.with_extension("json.tmp");
    let record = json!({
        "client": leader_client.as_str(),
        "pid": pid,
        "session_id": session_id,
        "event_name": event_name,
        "last_invoked_at": chrono::Utc::now().to_rfc3339(),
    });
    fs::write(&tmp, serde_json::to_vec_pretty(&record)?)?;
    fs::rename(tmp, path)?;
    Ok(())
}

pub(super) fn drain_pending_file(pending_path: &Path) -> Vec<Value> {
    if !pending_path.exists() {
        return Vec::new();
    }
    let tmp = pending_path.with_extension(format!(
        "draining-{}-{}",
        std::process::id(),
        chrono::Utc::now().timestamp_millis()
    ));
    if fs::rename(pending_path, &tmp).is_err() {
        return Vec::new();
    }
    let raw = match fs::read_to_string(&tmp) {
        Ok(raw) => raw,
        Err(_) => {
            let _ = fs::rename(&tmp, pending_path);
            return Vec::new();
        }
    };
    let mut valid = Vec::new();
    let mut malformed = Vec::new();
    for line in raw.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            continue;
        }
        match serde_json::from_str::<Value>(trimmed) {
            Ok(value) => valid.push(value),
            Err(err) => {
                tracing::warn!(
                    pending_path = %pending_path.display(),
                    error = %err,
                    "preserving malformed lead-pending JSONL line"
                );
                malformed.push(line);
            }
        }
    }
    if !malformed.is_empty() {
        let retry_path = pending_path.with_extension("malformed.jsonl");
        if let Ok(mut retry) = fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(retry_path)
        {
            for line in malformed {
                let _ = writeln!(retry, "{line}");
            }
        } else {
            let _ = fs::rename(&tmp, pending_path);
            return Vec::new();
        }
    }
    let _ = fs::remove_file(&tmp);
    valid
}

pub(super) fn render_async_wake_reminder(entries: &[Value]) -> String {
    let banner = "─── [TEAM-MODE] 新团队消息 ───";
    let footer = "─── 你可以继续手头的任务 ───";
    if entries.len() == 1 {
        return render_entry(banner, footer, &entries[0], None);
    }
    let blocks = entries
        .iter()
        .map(|entry| render_entry("", "", entry, Some(false)))
        .collect::<Vec<_>>()
        .join("\n\n---\n\n");
    format!(
        "{banner}\n\n共 {} 条新消息：\n\n{blocks}\n\n{footer}\n",
        entries.len()
    )
}

pub(super) fn render_mid_turn_reminder(entries: &[Value]) -> String {
    let banner = "─── [TEAM-MODE] mid-turn 团队消息（worker 主动推送，可稍后响应）───";
    let footer = "─── 你可以继续手头的任务；turn 结束时如果未回应会再次提醒 ───";
    if entries.len() == 1 {
        return render_entry(banner, footer, &entries[0], None);
    }
    let blocks = entries
        .iter()
        .map(|entry| render_entry("", "", entry, Some(false)))
        .collect::<Vec<_>>()
        .join("\n\n---\n\n");
    format!(
        "{banner}\n\n共 {} 条新消息：\n\n{blocks}\n\n{footer}\n",
        entries.len()
    )
}

pub(super) fn render_entry(
    banner: &str,
    footer: &str,
    entry: &Value,
    suppress_banner_footer: Option<bool>,
) -> String {
    let team = entry.get("team").and_then(Value::as_str).unwrap_or("?");
    let from = entry
        .get("from")
        .or_else(|| entry.get("from_id"))
        .and_then(Value::as_str)
        .unwrap_or("?");
    let kind = entry
        .get("kind")
        .and_then(Value::as_str)
        .unwrap_or("message");
    let text = entry
        .get("text")
        .and_then(Value::as_str)
        .unwrap_or("")
        .trim();
    let body = format!("[team={team}] {from} ({kind}):\n{text}");
    if suppress_banner_footer == Some(false) {
        return body;
    }
    format!("{banner}\n\n{body}\n\n{footer}\n")
}

pub(super) fn resolve_leader_identity(
    cli_override: Option<&str>,
) -> Result<(LeaderClient, Option<u32>), Box<dyn std::error::Error>> {
    let configured = cli_override
        .map(str::to_string)
        .or_else(|| env::var("TEAM_MODE_LEADER_CLIENT").ok());
    if let Some(value) = configured {
        let client = LeaderClient::parse(&value).ok_or_else(|| {
            io::Error::new(
                io::ErrorKind::InvalidInput,
                format!("invalid leader client '{value}'; expected claude, codex, or unknown"),
            )
        })?;
        return Ok((client, resolve_leader_pid(client)));
    }

    let tree = snapshot_process_tree()?;
    Ok(detect_leader_from_tree(&tree, std::process::id()).unwrap_or((LeaderClient::Unknown, None)))
}

pub(super) fn resolve_leader_pid(client: LeaderClient) -> Option<u32> {
    let tree = snapshot_process_tree().ok()?;
    leader_pid_from_tree(&tree, std::process::id(), client).or_else(|| {
        if client == LeaderClient::Claude {
            owner_cc_pid_from_tree(&tree, std::process::id())
        } else {
            None
        }
    })
}

pub(super) fn detect_leader_from_tree(
    tree: &HashMap<u32, ProcessRow>,
    start_pid: u32,
) -> Option<(LeaderClient, Option<u32>)> {
    let mut seen = HashSet::new();
    let mut pid = start_pid;
    for _ in 0..MAX_OWNER_WALK_DEPTH {
        if !seen.insert(pid) {
            return None;
        }
        let current = tree.get(&pid)?;
        if current.ppid == 0 {
            return None;
        }
        let parent = tree.get(&current.ppid)?;
        match process_client(&parent.name) {
            LeaderClient::Claude => return Some((LeaderClient::Claude, Some(current.ppid))),
            LeaderClient::Codex => return Some((LeaderClient::Codex, Some(current.ppid))),
            LeaderClient::Unknown => pid = current.ppid,
        }
    }
    None
}

pub(super) fn leader_pid_from_tree(
    tree: &HashMap<u32, ProcessRow>,
    start_pid: u32,
    client: LeaderClient,
) -> Option<u32> {
    if client == LeaderClient::Unknown {
        return None;
    }
    let mut seen = HashSet::new();
    let mut pid = start_pid;
    for _ in 0..MAX_OWNER_WALK_DEPTH {
        if !seen.insert(pid) {
            return None;
        }
        let current = tree.get(&pid)?;
        if current.ppid == 0 {
            return None;
        }
        let parent = tree.get(&current.ppid)?;
        let stem = process_stem(&parent.name);
        let matches = match client {
            LeaderClient::Claude => matches!(stem.as_str(), "claude" | "node"),
            LeaderClient::Codex => matches!(stem.as_str(), "codex" | "codex-cli"),
            LeaderClient::Unknown => false,
        };
        if matches {
            return Some(current.ppid);
        }
        pid = current.ppid;
    }
    None
}

pub(super) fn process_client(name: &str) -> LeaderClient {
    match process_stem(name).as_str() {
        "claude" => LeaderClient::Claude,
        "codex" | "codex-cli" => LeaderClient::Codex,
        _ => LeaderClient::Unknown,
    }
}

pub(super) fn process_stem(name: &str) -> String {
    name.to_ascii_lowercase()
        .trim_end_matches(".exe")
        .to_string()
}

/// Path of the per-CC stop-hook singleton lock. Each owner_cc_pid gets its
/// own file so multiple Claude Code instances under the same project_root
/// don't fight each other's hook generations.
pub(super) fn stop_hook_lock_path(project_root: &Path, owner_cc_pid: u32) -> PathBuf {
    project_root
        .join(".agent-teams")
        .join("runtime")
        .join(format!("stop-hook-{owner_cc_pid}.lock"))
}

/// Atomically write `pid` into the singleton-lock file. Subsequent
/// `stop_hook_lock_held_by_self` calls compare this value against
/// `std::process::id()`; mismatches signal "another hook took over, please
/// step down".
pub(super) fn write_stop_hook_lock(path: &Path, pid: u32) -> io::Result<()> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("lock.tmp");
    fs::write(&tmp, pid.to_string())?;
    fs::rename(tmp, path)?;
    Ok(())
}

/// Returns true when the lock file still names this process. Designed to
/// fail open (return true) on missing / unreadable / malformed lock files
/// so a transient I/O blip never causes an in-flight hook to exit
/// prematurely — the worst outcome of that mistake is silently losing the
/// next worker reply, which is far costlier than the lock occasionally
/// disagreeing about ownership.
pub(super) fn stop_hook_lock_held_by_self(path: &Path) -> bool {
    match fs::read_to_string(path) {
        Ok(content) => content
            .trim()
            .parse::<u32>()
            .ok()
            .map(|pid| pid == std::process::id())
            .unwrap_or(true),
        Err(_) => true,
    }
}

/// Best-effort lock cleanup at exit. Failures are ignored: the next hook to
/// boot will overwrite the file with its own PID anyway.
pub(super) fn cleanup_stop_hook_lock(path: &Path) {
    let _ = fs::remove_file(path);
}

/// Force-terminate any other `team_mode_service hook async-wake` processes
/// whose ancestor chain resolves to the same `own_cc_pid` we resolved. This
/// is the one-shot cleanup path: new binaries coordinate via the lock file
/// (see `stop_hook_lock_held_by_self`), but legacy binaries from before this
/// fix won't read the lock — sweep kills them on startup so a single hook
/// fire converges the system to one async-wake hook per CC even on first
/// rollout.
///
/// Safety scope:
///   - Only kills processes whose resolved CC ancestor equals `own_cc_pid`.
///     Processes belonging to a different CC (or where the ancestor chain
///     can't be resolved) are left alone.
///   - Skips `self_pid`.
///   - Best-effort: any `proc.kill()` failure is silently ignored;
///     subsequent hook fires will retry.
///
/// Race window: a target hook can be mid-drain (atomic rename → read → write
/// stderr → exit 2) when killed, dropping that batch of pending entries.
/// drain is sub-millisecond, all currently-observed siblings are in the
/// sleep phase, so the practical risk is negligible. The graceful-exit
/// path (lock check on each sleep wake-up) avoids this race for any hook
/// running the same binary as this one.
pub(super) fn sweep_sibling_async_wake_hooks(own_cc_pid: u32) {
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System};
    let mut sys = System::new_with_specifics(
        RefreshKind::nothing()
            .with_processes(ProcessRefreshKind::nothing().with_cmd(sysinfo::UpdateKind::Always)),
    );
    sys.refresh_processes_specifics(
        ProcessesToUpdate::All,
        true,
        ProcessRefreshKind::nothing().with_cmd(sysinfo::UpdateKind::Always),
    );
    let self_pid = std::process::id();
    let mut tree: HashMap<u32, ProcessRow> = HashMap::new();
    for (pid, proc) in sys.processes() {
        let name = proc.name().to_string_lossy().to_string();
        let ppid = proc.parent().map(|p| p.as_u32()).unwrap_or(0);
        tree.insert(pid.as_u32(), ProcessRow { ppid, name });
    }
    for (pid, proc) in sys.processes() {
        let pid_u32 = pid.as_u32();
        if pid_u32 == self_pid {
            continue;
        }
        let name_lc = proc.name().to_string_lossy().to_lowercase();
        let stem = name_lc.trim_end_matches(".exe");
        if stem != "team_mode_service" {
            continue;
        }
        let mut has_hook = false;
        let mut has_async_wake = false;
        for arg in proc.cmd() {
            let arg_str = arg.to_string_lossy();
            if arg_str == "hook" {
                has_hook = true;
            } else if arg_str == "async-wake" {
                has_async_wake = true;
            }
        }
        if !(has_hook && has_async_wake) {
            continue;
        }
        let Some(their_cc) = owner_cc_pid_from_tree(&tree, pid_u32) else {
            continue;
        };
        if their_cc != own_cc_pid {
            continue;
        }
        if proc.kill() {
            eprintln!(
                "[lead-pending-async-wake] swept stale sibling hook pid={pid_u32} owner_cc_pid={own_cc_pid}"
            );
        }
    }
}

/// Compare the embedded git rev of this binary against the rev reported by
/// the running service. When they diverge, write a single-line warning to
/// stderr (which lands in the service.log via the relay/hook stderr
/// redirect) so the user knows a `cargo install` / restart is pending.
///
/// Silent when:
/// - service does not report `binary_commit` (legacy service, can't
///   compare — better than spamming false positives during rollouts);
/// - either side reports `unknown` (build.rs ran without git available);
/// - the two strings match exactly.
pub(super) fn warn_on_version_mismatch(context: &str, runtime: &RuntimeInfo) {
    let own = env!("TEAM_MODE_GIT_REV");
    let Some(service) = runtime.binary_commit.as_deref() else {
        return;
    };
    if own == "unknown" || service == "unknown" || own == service {
        return;
    }
    eprintln!(
        "[team-mode] WARNING: {context} binary is at commit '{own}' but the \
         running service is at commit '{service}'. Restart the service to \
         pick up the latest changes (stop the service, then re-run the \
         service launcher; chatr / active teams resume on the next session)."
    );
}

/// Snapshot the start_time of `pid` for later use as a PID-recycling guard.
/// Returns None if the process is gone or sysinfo can't read it.
pub(super) fn snapshot_pid_start_time(pid: u32) -> Option<u64> {
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System};
    let mut sys = System::new_with_specifics(
        RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing()),
    );
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    sys.process(Pid::from_u32(pid)).map(|p| p.start_time())
}

/// True iff `cc_pid` is still the original CC process (PID + start_time
/// match, and its name stem is `node` or `claude`). When `cc_pid` is None
/// (ancestor walk failed at hook startup) we conservatively return true so
/// the hook keeps polling — better than silently exiting on a misdetection.
pub(super) fn leader_parent_alive(
    leader_client: LeaderClient,
    leader_pid: Option<u32>,
    expected_start_time: Option<u64>,
) -> bool {
    let Some(pid) = leader_pid else { return true };
    use sysinfo::{Pid, ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System};
    let mut sys = System::new_with_specifics(
        RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing()),
    );
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let Some(proc) = sys.process(Pid::from_u32(pid)) else {
        return false;
    };
    if let Some(expected) = expected_start_time {
        if proc.start_time() != expected {
            return false;
        }
    }
    let name_lc = proc.name().to_string_lossy().to_lowercase();
    let stem = name_lc.trim_end_matches(".exe");
    match leader_client {
        LeaderClient::Claude => matches!(stem, "node" | "claude"),
        LeaderClient::Codex => matches!(stem, "codex" | "codex-cli"),
        LeaderClient::Unknown => !SHELL_WRAPPER_NAMES.contains(&stem),
    }
}

pub(super) fn snapshot_process_tree() -> Result<HashMap<u32, ProcessRow>, Box<dyn std::error::Error>>
{
    use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, RefreshKind, System};

    let mut sys = System::new_with_specifics(
        RefreshKind::nothing().with_processes(ProcessRefreshKind::nothing()),
    );
    sys.refresh_processes_specifics(ProcessesToUpdate::All, true, ProcessRefreshKind::nothing());
    let mut map = HashMap::new();
    for (pid, proc) in sys.processes() {
        let name = proc.name().to_string_lossy().to_string();
        let ppid = proc.parent().map(|value| value.as_u32()).unwrap_or(0);
        map.insert(pid.as_u32(), ProcessRow { ppid, name });
    }
    Ok(map)
}

pub(super) fn owner_cc_pid_from_tree(
    tree: &HashMap<u32, ProcessRow>,
    start_pid: u32,
) -> Option<u32> {
    let mut seen = HashSet::new();
    let mut pid = start_pid;
    for _ in 0..MAX_OWNER_WALK_DEPTH {
        if !seen.insert(pid) {
            return None;
        }
        let current = tree.get(&pid)?;
        if current.ppid == 0 {
            return None;
        }
        let parent = tree.get(&current.ppid)?;
        let stem = parent
            .name
            .to_lowercase()
            .trim_end_matches(".exe")
            .to_string();
        if !SHELL_WRAPPER_NAMES.contains(&stem.as_str()) {
            return Some(current.ppid);
        }
        pid = current.ppid;
    }
    None
}

pub(super) fn write_json_rpc_message<W, T>(
    writer: &mut W,
    payload: &T,
) -> Result<(), Box<dyn std::error::Error>>
where
    W: Write,
    T: Serialize,
{
    let body = serde_json::to_vec(payload)?;
    writer.write_all(&body)?;
    writer.write_all(b"\n")?;
    writer.flush()?;
    Ok(())
}

pub(super) fn read_json_rpc_message<R>(
    reader: &mut R,
) -> Result<Option<Value>, Box<dyn std::error::Error>>
where
    R: BufRead + Read,
{
    let mut first_line = String::new();
    loop {
        first_line.clear();
        let bytes = reader.read_line(&mut first_line)?;
        if bytes == 0 {
            return Ok(None);
        }
        if first_line.trim().is_empty() {
            continue;
        }
        break;
    }

    if first_line.trim_start().starts_with('{') || first_line.trim_start().starts_with('[') {
        return Ok(Some(serde_json::from_str(first_line.trim())?));
    }

    let mut content_length = parse_content_length_header(&first_line)?;
    let mut header = String::new();
    loop {
        header.clear();
        let bytes = reader.read_line(&mut header)?;
        if bytes == 0 {
            return Err(io::Error::new(
                io::ErrorKind::UnexpectedEof,
                "unexpected EOF while reading JSON-RPC headers",
            )
            .into());
        }
        if header == "\r\n" || header == "\n" {
            break;
        }
        if header.to_ascii_lowercase().starts_with("content-length:") {
            content_length = Some(
                header
                    .split_once(':')
                    .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                    .ok_or_else(|| {
                        io::Error::new(io::ErrorKind::InvalidData, "invalid Content-Length header")
                    })?,
            );
        }
    }

    let length = content_length.ok_or_else(|| {
        io::Error::new(io::ErrorKind::InvalidData, "missing Content-Length header")
    })?;
    let mut body = vec![0_u8; length];
    reader.read_exact(&mut body)?;
    Ok(Some(serde_json::from_slice(&body)?))
}

pub(super) fn parse_content_length_header(
    line: &str,
) -> Result<Option<usize>, Box<dyn std::error::Error>> {
    if line.to_ascii_lowercase().starts_with("content-length:") {
        Ok(Some(
            line.split_once(':')
                .and_then(|(_, value)| value.trim().parse::<usize>().ok())
                .ok_or_else(|| {
                    io::Error::new(io::ErrorKind::InvalidData, "invalid Content-Length header")
                })?,
        ))
    } else if line.contains(':') {
        Ok(None)
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidData,
            "invalid JSON-RPC transport header or body",
        )
        .into())
    }
}
