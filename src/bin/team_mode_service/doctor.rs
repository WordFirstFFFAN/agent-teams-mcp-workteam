use std::collections::{BTreeMap, BTreeSet, HashSet};
use std::env;
use std::fs;
use std::net::{IpAddr, Ipv4Addr, SocketAddr, TcpStream};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use agent_teams::team_mode::data_dir;
use agent_teams::team_mode::runtime_workers::{
    RuntimeWorkerStore, STATE_CRASHED, STATE_DORMANT, STATE_NEEDS_ATTENTION,
};
use agent_teams::team_mode::storage::{MemberStore, TeamStore};
use agent_teams::team_mode::team_registry::{TeamRegistry, TeamRegistryEntry};
use serde::Deserialize;
use serde_json::Value;
use sysinfo::{Pid, ProcessesToUpdate, System};

const LEGACY_PORT_START: u16 = 8786;
const LEGACY_PORT_END: u16 = 8799;
const CONNECT_TIMEOUT: Duration = Duration::from_millis(120);
const HTTP_TIMEOUT: Duration = Duration::from_millis(700);

#[derive(Debug, Clone, Deserialize)]
struct RuntimeMetadata {
    #[serde(default)]
    pid: Option<u32>,
    #[serde(default)]
    port: Option<u16>,
    #[serde(default)]
    url: Option<String>,
    #[serde(default, alias = "runtimeDir")]
    runtime_dir: Option<PathBuf>,
}

#[derive(Debug, Clone, Deserialize)]
struct LegacyDaemonMetadata {
    pid: u32,
    base_dir: PathBuf,
    project_root: PathBuf,
}

impl RuntimeMetadata {
    fn effective_port(&self) -> Option<u16> {
        self.port.or_else(|| {
            self.url
                .as_deref()
                .and_then(|url| reqwest::Url::parse(url).ok())
                .and_then(|url| url.port_or_known_default())
        })
    }
}

#[derive(Debug, Clone)]
struct ServiceProbe {
    port: u16,
    pid: Option<u32>,
    process_name: Option<String>,
    runtime_dir: Option<PathBuf>,
    signed: bool,
    process_matches: bool,
    runtime_matches: bool,
    verified: bool,
    detail: String,
}

#[derive(Debug, Clone)]
struct RuntimeFileProbe {
    path: PathBuf,
    pid: Option<u32>,
    port: Option<u16>,
    stale: bool,
    detail: String,
}

#[derive(Debug, Clone)]
struct WorkerIssue {
    team: String,
    worker: String,
    state: String,
    note: Option<String>,
}

#[derive(Debug, Clone)]
struct LegacyDaemonProbe {
    path: PathBuf,
    pid: Option<u32>,
    base_dir: PathBuf,
    project_root: PathBuf,
    process_name: Option<String>,
    paths_match: bool,
    stale: bool,
    verified: bool,
    detail: String,
}

#[derive(Debug)]
struct DoctorSnapshot {
    configured_port: u16,
    services: Vec<ServiceProbe>,
    runtime_files: Vec<RuntimeFileProbe>,
    registry_entries: Vec<TeamRegistryEntry>,
    registry_error: Option<String>,
    legacy_daemons: Vec<LegacyDaemonProbe>,
    duplicate_teams: BTreeMap<String, Vec<PathBuf>>,
    worker_issues: Vec<WorkerIssue>,
}

pub(super) fn team_mode_home() -> Result<PathBuf, Box<dyn std::error::Error>> {
    if let Some(value) = env::var_os("TEAM_MODE_HOME").filter(|value| !value.is_empty()) {
        return Ok(PathBuf::from(value));
    }
    let home = dirs::home_dir().ok_or("could not resolve home directory for Team Mode")?;
    Ok(home.join(".team-mode"))
}

pub(super) fn run(
    configured_port: u16,
    current_project: &Path,
    repair: bool,
) -> Result<(), Box<dyn std::error::Error>> {
    let before = inspect(configured_port, current_project)?;
    print_snapshot(&before, "Team Mode doctor");
    if !repair {
        if repairable_service_pids(&before).is_empty()
            && before.runtime_files.iter().all(|runtime| !runtime.stale)
        {
            println!("\nNo automatic repairs are pending.");
        } else {
            println!(
                "\nRun `team_mode_service doctor --repair` to stop verified legacy duplicates and remove stale runtime metadata."
            );
        }
        return Ok(());
    }

    let actions = repair_snapshot(&before)?;
    println!("\nRepair actions:");
    if actions.is_empty() {
        println!("  none");
    } else {
        for action in actions {
            println!("  {action}");
        }
    }
    let after = inspect(configured_port, current_project)?;
    print_snapshot(&after, "Post-repair state");
    Ok(())
}

pub(super) fn startup_preflight(
    configured_port: u16,
    current_project: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let probes = scan_ports(configured_port)?;
    let conflicts: Vec<_> = probes
        .into_iter()
        .filter(|probe| probe.verified && probe.port != configured_port)
        .collect();
    if !conflicts.is_empty() {
        let summary = conflicts
            .iter()
            .map(|probe| format!("port {} pid {}", probe.port, probe.pid.unwrap_or_default()))
            .collect::<Vec<_>>()
            .join(", ");
        return Err(format!(
            "verified legacy Team Mode service detected on {summary}; refusing to start a duplicate. Run `team_mode_service doctor --repair`, then start the configured service on port {configured_port}."
        )
        .into());
    }
    let roots = project_roots(current_project, &[]);
    let daemons = inspect_legacy_daemons(&roots);
    if let Some(daemon) = daemons.iter().find(|daemon| daemon.verified) {
        return Err(format!(
            "verified legacy team_mode_daemon pid={} still owns project '{}'; refusing concurrent worker-state writers. Run `team_mode_service --project-root '{}' doctor --repair` first.",
            daemon.pid.unwrap_or_default(),
            daemon.project_root.display(),
            current_project.display()
        )
        .into());
    }
    Ok(())
}

fn inspect(
    configured_port: u16,
    current_project: &Path,
) -> Result<DoctorSnapshot, Box<dyn std::error::Error>> {
    let home = team_mode_home()?;
    let registry = TeamRegistry::new(home.clone());
    let (registry_entries, registry_error) = match registry.list() {
        Ok(entries) => (entries, None),
        Err(err) => (Vec::new(), Some(err.to_string())),
    };
    let services = scan_ports(configured_port)?;
    let runtime_paths = runtime_paths(&home, current_project, &registry_entries, &services);
    let runtime_files = inspect_runtime_files(runtime_paths, &services);
    let project_roots = project_roots(current_project, &registry_entries);
    let legacy_daemons = inspect_legacy_daemons(&project_roots);
    let duplicate_teams = find_duplicate_teams(&project_roots, &registry_entries);
    let worker_issues = find_worker_issues(&project_roots);
    Ok(DoctorSnapshot {
        configured_port,
        services,
        runtime_files,
        registry_entries,
        registry_error,
        legacy_daemons,
        duplicate_teams,
        worker_issues,
    })
}

fn inspect_legacy_daemons(project_roots: &BTreeSet<PathBuf>) -> Vec<LegacyDaemonProbe> {
    let mut system = System::new_all();
    system.refresh_all();
    project_roots
        .iter()
        .filter_map(|project_root| {
            let expected_base = data_dir::base_dir_for_project_root(project_root);
            let path = expected_base.join("runtime").join("daemon.json");
            if !path.exists() {
                return None;
            }
            let parsed = fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<LegacyDaemonMetadata>(&bytes).ok());
            let Some(info) = parsed else {
                return Some(LegacyDaemonProbe {
                    path,
                    pid: None,
                    base_dir: expected_base,
                    project_root: project_root.clone(),
                    process_name: None,
                    paths_match: false,
                    stale: false,
                    verified: false,
                    detail: "invalid legacy daemon metadata".into(),
                });
            };
            let process_name = process_label(&system, info.pid);
            let process_matches = process_name.as_deref().is_some_and(|label| {
                let label = label.to_ascii_lowercase();
                label.contains("team_mode_daemon") || label.contains("team-mode-daemon")
            });
            let paths_match = same_path(&info.base_dir, &expected_base)
                && same_path(&info.project_root, project_root);
            let alive = process_alive(info.pid);
            let verified = alive && process_matches && paths_match;
            let stale = !alive && paths_match;
            Some(LegacyDaemonProbe {
                path,
                pid: Some(info.pid),
                base_dir: info.base_dir,
                project_root: info.project_root,
                process_name,
                paths_match,
                stale,
                verified,
                detail: if verified {
                    "verified legacy project daemon".into()
                } else if alive {
                    "daemon metadata/process identity mismatch; manual review required".into()
                } else {
                    "stale legacy daemon metadata".into()
                },
            })
        })
        .collect()
}

fn same_path(left: &Path, right: &Path) -> bool {
    fn normalized(path: &Path) -> String {
        path.to_string_lossy()
            .replace('/', "\\")
            .trim_start_matches(r"\\?\")
            .to_lowercase()
    }
    normalized(left) == normalized(right)
}

fn scan_ports(configured_port: u16) -> Result<Vec<ServiceProbe>, Box<dyn std::error::Error>> {
    let client = reqwest::blocking::Client::builder()
        .no_proxy()
        .timeout(HTTP_TIMEOUT)
        .build()?;
    let mut system = System::new_all();
    system.refresh_all();
    let mut ports: BTreeSet<u16> = (LEGACY_PORT_START..=LEGACY_PORT_END).collect();
    ports.insert(configured_port);
    let mut probes = Vec::new();
    for port in ports {
        let address = SocketAddr::new(IpAddr::V4(Ipv4Addr::LOCALHOST), port);
        if TcpStream::connect_timeout(&address, CONNECT_TIMEOUT).is_err() {
            continue;
        }
        probes.push(probe_open_port(&client, &system, port));
    }
    Ok(probes)
}

fn probe_open_port(client: &reqwest::blocking::Client, system: &System, port: u16) -> ServiceProbe {
    let unknown_pid = listening_pid(port);
    let response = client
        .get(format!("http://127.0.0.1:{port}/healthz"))
        .send();
    let Ok(response) = response else {
        return unknown_probe(
            port,
            unknown_pid,
            system,
            "port is open but /healthz is unreachable",
        );
    };
    let Ok(value) = response.json::<Value>() else {
        return unknown_probe(
            port,
            unknown_pid,
            system,
            "port is open but /healthz is not JSON",
        );
    };
    let pid = value
        .get("lock_holder_pid")
        .and_then(Value::as_u64)
        .and_then(|pid| u32::try_from(pid).ok())
        .or(unknown_pid);
    let process_name = pid.and_then(|pid| process_label(system, pid));
    let process_matches = process_name
        .as_deref()
        .is_some_and(is_team_mode_process_label);
    let runtime_dir = value
        .get("runtime_dir")
        .and_then(Value::as_str)
        .map(PathBuf::from);
    let signed =
        value.get("service_signature").and_then(Value::as_str) == Some("agent-teams-team-mode");
    let legacy_shape = value.get("status").and_then(Value::as_str) == Some("ok")
        && value.get("version").and_then(Value::as_str).is_some()
        && runtime_dir.is_some()
        && pid.is_some();
    let runtime_matches = match (runtime_dir.as_deref(), pid) {
        (Some(runtime_dir), Some(pid)) => runtime_metadata_matches(runtime_dir, pid, port),
        _ => false,
    };
    let verified = (signed || legacy_shape) && process_matches && runtime_matches;
    let detail = if verified {
        if signed {
            "verified Team Mode service".to_string()
        } else {
            "verified legacy Team Mode service".to_string()
        }
    } else if signed || legacy_shape {
        "Team Mode-like health response failed process/runtime identity verification".to_string()
    } else {
        "unrelated service on a monitored port".to_string()
    };
    ServiceProbe {
        port,
        pid,
        process_name,
        runtime_dir,
        signed,
        process_matches,
        runtime_matches,
        verified,
        detail,
    }
}

fn unknown_probe(port: u16, pid: Option<u32>, system: &System, detail: &str) -> ServiceProbe {
    ServiceProbe {
        port,
        pid,
        process_name: pid.and_then(|pid| process_label(system, pid)),
        runtime_dir: None,
        signed: false,
        process_matches: false,
        runtime_matches: false,
        verified: false,
        detail: detail.to_string(),
    }
}

fn runtime_metadata_matches(runtime_dir: &Path, pid: u32, port: u16) -> bool {
    let path = runtime_dir.join("http-mcp.json");
    let Ok(bytes) = fs::read(path) else {
        return false;
    };
    let Ok(info) = serde_json::from_slice::<RuntimeMetadata>(&bytes) else {
        return false;
    };
    let runtime_dir_matches = info
        .runtime_dir
        .as_deref()
        .is_none_or(|recorded| recorded == runtime_dir);
    info.pid == Some(pid) && info.effective_port() == Some(port) && runtime_dir_matches
}

fn process_label(system: &System, pid: u32) -> Option<String> {
    let process = system.process(Pid::from_u32(pid))?;
    let mut parts = vec![process.name().to_string_lossy().to_string()];
    if let Some(exe) = process.exe() {
        parts.push(exe.display().to_string());
    }
    if !process.cmd().is_empty() {
        parts.push(
            process
                .cmd()
                .iter()
                .map(|part| part.to_string_lossy())
                .collect::<Vec<_>>()
                .join(" "),
        );
    }
    Some(parts.join(" | "))
}

fn is_team_mode_process_label(label: &str) -> bool {
    let label = label.to_ascii_lowercase();
    label.contains("team_mode_service") || label.contains("team-mode-service")
}

#[cfg(target_os = "windows")]
fn listening_pid(port: u16) -> Option<u32> {
    let output = Command::new("netstat")
        .args(["-ano", "-p", "tcp"])
        .output()
        .ok()?;
    let text = String::from_utf8_lossy(&output.stdout);
    text.lines().find_map(|line| {
        let columns: Vec<_> = line.split_whitespace().collect();
        if columns.len() < 5 || !columns[1].ends_with(&format!(":{port}")) {
            return None;
        }
        if !columns[3].eq_ignore_ascii_case("LISTENING") {
            return None;
        }
        columns[4].parse().ok()
    })
}

#[cfg(not(target_os = "windows"))]
fn listening_pid(_port: u16) -> Option<u32> {
    None
}

fn runtime_paths(
    home: &Path,
    current_project: &Path,
    registry_entries: &[TeamRegistryEntry],
    services: &[ServiceProbe],
) -> BTreeSet<PathBuf> {
    let mut paths = BTreeSet::from([
        home.join("runtime").join("http-mcp.json"),
        current_project
            .join(data_dir::DEFAULT_NAME)
            .join("runtime")
            .join("http-mcp.json"),
        current_project
            .join(data_dir::LEGACY_NAME)
            .join("runtime")
            .join("http-mcp.json"),
    ]);
    for entry in registry_entries {
        paths.insert(
            entry
                .project_root
                .join(data_dir::DEFAULT_NAME)
                .join("runtime")
                .join("http-mcp.json"),
        );
        if let Some(base_dir) = entry.data_dir.parent() {
            paths.insert(base_dir.join("runtime").join("http-mcp.json"));
        }
    }
    for service in services {
        if let Some(runtime_dir) = service.runtime_dir.as_deref() {
            paths.insert(runtime_dir.join("http-mcp.json"));
        }
    }
    paths
        .into_iter()
        .map(|path| fs::canonicalize(&path).unwrap_or(path))
        .collect()
}

fn inspect_runtime_files(
    paths: BTreeSet<PathBuf>,
    services: &[ServiceProbe],
) -> Vec<RuntimeFileProbe> {
    paths
        .into_iter()
        .filter(|path| path.exists())
        .map(|path| {
            match fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<RuntimeMetadata>(&bytes).ok())
            {
                Some(info) => {
                    let pid = info.pid;
                    let port = info.effective_port();
                    let live_match = services.iter().any(|service| {
                        service.verified && service.pid == pid && Some(service.port) == port
                    });
                    let pid_alive = pid.is_some_and(process_alive);
                    let stale = !live_match && !pid_alive;
                    let detail = if live_match {
                        "matches a verified live service"
                    } else if pid_alive {
                        "PID is alive but service identity does not match; manual review required"
                    } else {
                        "stale runtime metadata"
                    };
                    RuntimeFileProbe {
                        path,
                        pid,
                        port,
                        stale,
                        detail: detail.into(),
                    }
                }
                None => RuntimeFileProbe {
                    path,
                    pid: None,
                    port: None,
                    stale: true,
                    detail: "invalid runtime metadata".into(),
                },
            }
        })
        .collect()
}

fn process_alive(pid: u32) -> bool {
    let mut system = System::new();
    let pid = Pid::from_u32(pid);
    system.refresh_processes(ProcessesToUpdate::Some(&[pid]), true);
    system.process(pid).is_some()
}

fn project_roots(
    current_project: &Path,
    registry_entries: &[TeamRegistryEntry],
) -> BTreeSet<PathBuf> {
    let mut roots = BTreeSet::from([
        fs::canonicalize(current_project).unwrap_or_else(|_| current_project.to_path_buf())
    ]);
    roots.extend(registry_entries.iter().map(|entry| {
        fs::canonicalize(&entry.project_root).unwrap_or_else(|_| entry.project_root.clone())
    }));
    roots
}

fn find_duplicate_teams(
    project_roots: &BTreeSet<PathBuf>,
    registry_entries: &[TeamRegistryEntry],
) -> BTreeMap<String, Vec<PathBuf>> {
    let mut locations: BTreeMap<String, BTreeSet<PathBuf>> = BTreeMap::new();
    for root in project_roots {
        let base_dir = data_dir::base_dir_for_project_root(root);
        if let Ok(teams) = TeamStore::new(base_dir.clone()).list() {
            for team in teams {
                let team_id = team.id;
                locations.entry(team_id.clone()).or_default().insert(
                    fs::canonicalize(base_dir.join(&team_id))
                        .unwrap_or_else(|_| base_dir.join(team_id)),
                );
            }
        }
    }
    for entry in registry_entries {
        locations
            .entry(entry.team_id.clone())
            .or_default()
            .insert(fs::canonicalize(&entry.data_dir).unwrap_or_else(|_| entry.data_dir.clone()));
    }
    locations
        .into_iter()
        .filter_map(|(team, paths)| {
            let live: Vec<_> = paths.into_iter().filter(|path| path.exists()).collect();
            (live.len() > 1).then_some((team, live))
        })
        .collect()
}

fn find_worker_issues(project_roots: &BTreeSet<PathBuf>) -> Vec<WorkerIssue> {
    let mut issues = Vec::new();
    for root in project_roots {
        let base_dir = data_dir::base_dir_for_project_root(root);
        if let Ok(workers) = RuntimeWorkerStore::new(base_dir).list_all() {
            for worker in workers.into_iter().filter(|worker| {
                matches!(
                    worker.state.as_str(),
                    STATE_DORMANT | STATE_CRASHED | STATE_NEEDS_ATTENTION
                )
            }) {
                issues.push(WorkerIssue {
                    team: worker.team,
                    worker: worker.name,
                    state: worker.state,
                    note: worker.note,
                });
            }
        }
    }
    issues.sort_by(|left, right| (&left.team, &left.worker).cmp(&(&right.team, &right.worker)));
    issues
}

fn repairable_service_pids(snapshot: &DoctorSnapshot) -> Vec<u32> {
    snapshot
        .services
        .iter()
        .filter(|service| {
            service.verified && (service.port != snapshot.configured_port || !service.signed)
        })
        .filter_map(|service| service.pid)
        .filter(|pid| *pid != std::process::id())
        .collect()
}

fn repair_snapshot(snapshot: &DoctorSnapshot) -> Result<Vec<String>, Box<dyn std::error::Error>> {
    let repairable = repairable_service_pids(snapshot);
    let repairable_daemons: Vec<_> = snapshot
        .legacy_daemons
        .iter()
        .filter(|daemon| daemon.verified)
        .filter_map(|daemon| daemon.pid)
        .filter(|pid| *pid != std::process::id())
        .collect();
    let mut actions = Vec::new();
    if !repairable.is_empty() {
        let mut system = System::new_all();
        system.refresh_all();
        for pid in &repairable {
            let Some(process) = system.process(Pid::from_u32(*pid)) else {
                continue;
            };
            let label = process_label(&system, *pid).unwrap_or_default();
            if !is_team_mode_process_label(&label) {
                actions.push(format!("skipped pid {pid}: process identity changed"));
                continue;
            }
            if process.kill() {
                actions.push(format!(
                    "stopped verified legacy Team Mode service pid {pid}"
                ));
            } else {
                actions.push(format!(
                    "failed to stop verified Team Mode service pid {pid}"
                ));
            }
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && repairable.iter().any(|pid| process_alive(*pid)) {
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    if !repairable_daemons.is_empty() {
        let mut system = System::new_all();
        system.refresh_all();
        for pid in &repairable_daemons {
            let Some(process) = system.process(Pid::from_u32(*pid)) else {
                continue;
            };
            let label = process_label(&system, *pid).unwrap_or_default();
            let matches = {
                let label = label.to_ascii_lowercase();
                label.contains("team_mode_daemon") || label.contains("team-mode-daemon")
            };
            if !matches {
                actions.push(format!(
                    "skipped legacy daemon pid {pid}: process identity changed"
                ));
                continue;
            }
            if process.kill() {
                actions.push(format!("stopped verified legacy project daemon pid {pid}"));
            } else {
                actions.push(format!(
                    "failed to stop verified legacy project daemon pid {pid}"
                ));
            }
        }
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline && repairable_daemons.iter().any(|pid| process_alive(*pid))
        {
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    for daemon in &snapshot.legacy_daemons {
        let Some(pid) = daemon.pid else { continue };
        let stopped_verified = repairable_daemons.contains(&pid) && !process_alive(pid);
        if !(stopped_verified || daemon.stale) || !daemon.paths_match {
            continue;
        }
        let mut resumable = HashSet::new();
        let team_store = TeamStore::new(daemon.base_dir.clone());
        let member_store = MemberStore::new(daemon.base_dir.clone());
        for team in team_store.list()? {
            for member in member_store.list_active(&team.id)? {
                if member
                    .execution
                    .as_ref()
                    .and_then(|execution| execution.session_id.as_deref())
                    .is_some()
                {
                    resumable.insert((team.id.clone(), member.profile.name));
                }
            }
        }
        let migrated = RuntimeWorkerStore::new(daemon.base_dir.clone())
            .migrate_verified_legacy_daemon_workers_dormant(pid, &resumable)?;
        if migrated > 0 {
            actions.push(format!(
                "migrated {migrated} legacy daemon worker state(s) to dormant for exact resume"
            ));
        }
        if daemon.path.exists() {
            fs::remove_file(&daemon.path)?;
            actions.push(format!(
                "removed legacy daemon metadata {}",
                daemon.path.display()
            ));
        }
    }

    for runtime in &snapshot.runtime_files {
        let killed_owner = runtime
            .pid
            .is_some_and(|pid| repairable.contains(&pid) && !process_alive(pid));
        if (runtime.stale || killed_owner) && runtime.path.exists() {
            fs::remove_file(&runtime.path)?;
            actions.push(format!(
                "removed stale runtime metadata {}",
                runtime.path.display()
            ));
        }
    }
    Ok(actions)
}

fn print_snapshot(snapshot: &DoctorSnapshot, title: &str) {
    println!("\n{title}");
    println!("  configured port: {}", snapshot.configured_port);
    if snapshot.services.is_empty() {
        println!("  monitored ports: no listeners");
    } else {
        println!("  monitored ports:");
        for service in &snapshot.services {
            println!(
                "    {} pid={} verified={} signed={} process_match={} runtime_match={} - {}",
                service.port,
                service
                    .pid
                    .map(|pid| pid.to_string())
                    .unwrap_or_else(|| "unknown".into()),
                service.verified,
                service.signed,
                service.process_matches,
                service.runtime_matches,
                service.detail
            );
            if let Some(name) = service.process_name.as_deref() {
                println!("      process: {name}");
            }
        }
    }
    println!("  runtime metadata:");
    if snapshot.runtime_files.is_empty() {
        println!("    none");
    } else {
        for runtime in &snapshot.runtime_files {
            println!(
                "    {} pid={} port={} stale={} - {}",
                runtime.path.display(),
                runtime
                    .pid
                    .map(|pid| pid.to_string())
                    .unwrap_or_else(|| "unknown".into()),
                runtime
                    .port
                    .map(|port| port.to_string())
                    .unwrap_or_else(|| "unknown".into()),
                runtime.stale,
                runtime.detail
            );
        }
    }
    println!(
        "  team registry: {} entries",
        snapshot.registry_entries.len()
    );
    if let Some(error) = snapshot.registry_error.as_deref() {
        println!("    ERROR: {error}");
    }
    for entry in snapshot
        .registry_entries
        .iter()
        .filter(|entry| !entry.data_dir.exists())
    {
        println!(
            "    stale binding: {} -> {}",
            entry.team_id,
            entry.data_dir.display()
        );
    }
    println!("  legacy project daemons:");
    if snapshot.legacy_daemons.is_empty() {
        println!("    none");
    } else {
        for daemon in &snapshot.legacy_daemons {
            println!(
                "    {} pid={} verified={} stale={} project={} - {}",
                daemon.path.display(),
                daemon
                    .pid
                    .map(|pid| pid.to_string())
                    .unwrap_or_else(|| "unknown".into()),
                daemon.verified,
                daemon.stale,
                daemon.project_root.display(),
                daemon.detail
            );
            if let Some(name) = daemon.process_name.as_deref() {
                println!("      process: {name}");
            }
        }
    }
    println!("  duplicate team IDs:");
    if snapshot.duplicate_teams.is_empty() {
        println!("    none among registered/current projects");
    } else {
        for (team, paths) in &snapshot.duplicate_teams {
            println!("    {team}");
            for path in paths {
                println!("      {}", path.display());
            }
        }
    }
    println!("  workers requiring lifecycle attention:");
    if snapshot.worker_issues.is_empty() {
        println!("    none");
    } else {
        for worker in &snapshot.worker_issues {
            println!(
                "    {}/{} state={}{}",
                worker.team,
                worker.worker,
                worker.state,
                worker
                    .note
                    .as_deref()
                    .map(|note| format!(" note={note}"))
                    .unwrap_or_default()
            );
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn service(port: u16, pid: u32, signed: bool, verified: bool) -> ServiceProbe {
        ServiceProbe {
            port,
            pid: Some(pid),
            process_name: Some("team_mode_service".into()),
            runtime_dir: None,
            signed,
            process_matches: verified,
            runtime_matches: verified,
            verified,
            detail: String::new(),
        }
    }

    #[test]
    fn repair_candidates_keep_only_signed_configured_service() {
        let snapshot = DoctorSnapshot {
            configured_port: 8786,
            services: vec![
                service(8786, 10, true, true),
                service(8786, 11, false, true),
                service(8788, 12, true, true),
                service(8799, 13, false, false),
            ],
            runtime_files: Vec::new(),
            registry_entries: Vec::new(),
            registry_error: None,
            legacy_daemons: Vec::new(),
            duplicate_teams: BTreeMap::new(),
            worker_issues: Vec::new(),
        };
        assert_eq!(repairable_service_pids(&snapshot), vec![11, 12]);
    }

    #[test]
    fn process_identity_requires_team_mode_service_name() {
        assert!(is_team_mode_process_label(
            r#"team_mode_service.exe | C:\bin\team_mode_service.exe"#
        ));
        assert!(is_team_mode_process_label("team-mode-service"));
        assert!(!is_team_mode_process_label("node.exe web-server.js"));
    }

    #[test]
    fn runtime_metadata_port_falls_back_to_url() {
        let info = RuntimeMetadata {
            pid: Some(1),
            port: None,
            url: Some("http://127.0.0.1:8799/mcp".into()),
            runtime_dir: None,
        };
        assert_eq!(info.effective_port(), Some(8799));
    }
}
