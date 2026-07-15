use std::collections::{HashMap, HashSet};
use std::env;
use std::fmt::Write as _;
use std::fs;
use std::net::SocketAddr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use std::time::Instant;

use agent_teams::team_mode::data_dir;
use agent_teams::team_mode::mcp::http_transport::{HttpMcpState, router as http_mcp_router};
use agent_teams::team_mode::mcp::{TeamModeMcpRuntime, TeamModeToolset};
use agent_teams::team_mode::runtime_workers::RuntimeWorkerStore;
use agent_teams::team_mode::team_registry::TeamRegistry;
use axum::Router;
use clap::{Parser, Subcommand};
use include_dir::{Dir, include_dir};
use serde::Serialize;
use serde_json::{Map, Value, json};
use tracing_subscriber::EnvFilter;
use uuid::Uuid;

#[path = "team_mode_service/config.rs"]
mod team_mode_service_config;
#[path = "team_mode_service/doctor.rs"]
mod team_mode_service_doctor;
mod team_mode_service_shell;

use team_mode_service_config::{
    create_service_identity, init_project, install_global, read_or_create_token,
    runtime_dir_for_service, set_child_env, uninstall_global, write_runtime_info,
};

const DEFAULT_HOST: &str = "127.0.0.1";
const DEFAULT_PORT: u16 = 8786;
const LEAD_WATCH_INTERVAL: Duration = Duration::from_secs(5);
const WORKER_LIVENESS_INTERVAL: Duration = Duration::from_secs(5);
const MCP_HEADERS_HELPER: &str = ".agent-teams/scripts/mcp-http-headers.js";
const STOP_HOOK_SCRIPT: &str = ".agent-teams/scripts/hooks/lead-pending-async-wake.js";
const POST_TOOL_USE_HOOK_SCRIPT: &str = ".agent-teams/scripts/hooks/lead-pending-mid-turn.js";
const EMBEDDED_HEADERS_HELPER: &str = include_str!("../../scripts/mcp-http-headers.js");
const EMBEDDED_STOP_HOOK: &str = include_str!("../../scripts/hooks/lead-pending-async-wake.js");
const EMBEDDED_POST_TOOL_USE_HOOK: &str =
    include_str!("../../scripts/hooks/lead-pending-mid-turn.js");

const SKILL_INSTALL_NAME: &str = "agent-teams-mcp-setup";
static EMBEDDED_SKILL_DIR: Dir<'_> =
    include_dir!("$CARGO_MANIFEST_DIR/.claude/skills/agent-teams-mcp-setup");

#[derive(Debug, Parser)]
#[command(name = "team_mode_service")]
#[command(about = "Local HTTP Team Mode MCP service")]
struct Cli {
    #[command(subcommand)]
    command: Option<ServiceCommand>,

    #[arg(long)]
    data_dir: Option<PathBuf>,
    #[arg(long)]
    project_root: Option<PathBuf>,
    #[arg(long, default_value = DEFAULT_HOST)]
    host: String,
    #[arg(long, default_value_t = DEFAULT_PORT)]
    port: u16,
    #[arg(long)]
    token_file: Option<PathBuf>,
}

#[derive(Debug, Subcommand)]
enum ServiceCommand {
    /// Install global Team Mode config into user scope.
    InstallGlobal,
    /// Remove global Team Mode config from user scope.
    UninstallGlobal,
    /// Scaffold Team Mode config into a project directory.
    Init {
        /// Target project directory. Defaults to the current directory.
        target_project_dir: Option<PathBuf>,
    },
    /// Proxy stdio JSON-RPC to the HTTP service.
    Relay {
        /// Override automatic leader-client detection.
        #[arg(long)]
        leader_client: Option<String>,
    },
    /// Rewrite of the Stop hook.
    Hook {
        #[command(subcommand)]
        command: HookCommand,
    },
    /// Rewrite of the headers helper.
    Headers {
        /// Override automatic leader-client detection.
        #[arg(long)]
        leader_client: Option<String>,
    },
    /// Execute an encoded command through a UTF-8 configured Windows shell.
    Utf8Exec {
        #[arg(long, default_value = "powershell")]
        shell: String,
        #[arg(long)]
        hex: String,
    },
    /// Inspect singleton-service, team-registry, and worker lifecycle health.
    Doctor {
        /// Stop only verified legacy Team Mode services and remove stale runtime metadata.
        #[arg(long)]
        repair: bool,
    },
}

#[derive(Debug, Subcommand)]
enum HookCommand {
    AsyncWake {
        #[arg(long)]
        leader_client: Option<String>,
    },
    MidTurn {
        #[arg(long)]
        leader_client: Option<String>,
    },
    Utf8Guard {
        #[arg(long)]
        leader_client: Option<String>,
    },
}

#[derive(Debug)]
struct ServiceArgs {
    data_dir: PathBuf,
    project_root: PathBuf,
    host: String,
    port: u16,
    token_file: Option<PathBuf>,
}

#[derive(Debug, Serialize)]
struct RuntimeInfo {
    schema_version: u32,
    installation_id: String,
    instance_id: String,
    pid: u32,
    process_started_at: String,
    host: String,
    port: u16,
    url: String,
    token_file: PathBuf,
    started_at: String,
    binary_commit: String,
    runtime_dir: PathBuf,
}

#[derive(Debug, Clone)]
struct ServiceIdentity {
    installation_id: String,
    instance_id: String,
    process_started_at: String,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let cli = Cli::parse();
    match cli.command {
        Some(ServiceCommand::InstallGlobal) => {
            install_global()?;
            return Ok(());
        }
        Some(ServiceCommand::UninstallGlobal) => {
            uninstall_global()?;
            return Ok(());
        }
        Some(ServiceCommand::Init { target_project_dir }) => {
            let target = target_project_dir.unwrap_or(env::current_dir()?);
            init_project(&target)?;
            return Ok(());
        }
        Some(ServiceCommand::Relay { leader_client }) => {
            return team_mode_service_shell::relay_stdio(
                cli.data_dir.clone(),
                cli.project_root.clone(),
                leader_client.as_deref(),
            );
        }
        Some(ServiceCommand::Hook { command }) => match command {
            HookCommand::AsyncWake { leader_client } => {
                team_mode_service_shell::run_async_wake_hook(leader_client.as_deref())
            }
            HookCommand::MidTurn { leader_client } => {
                team_mode_service_shell::run_mid_turn_hook(leader_client.as_deref())
            }
            HookCommand::Utf8Guard { leader_client } => {
                team_mode_service_shell::run_utf8_guard_hook(leader_client.as_deref())
            }
        },
        Some(ServiceCommand::Headers { leader_client }) => {
            return team_mode_service_shell::headers_stdout(
                cli.data_dir.clone(),
                leader_client.as_deref(),
            );
        }
        Some(ServiceCommand::Utf8Exec { shell, hex }) => {
            team_mode_service_shell::run_utf8_exec(&shell, &hex);
        }
        Some(ServiceCommand::Doctor { repair }) => {
            let project_root = cli.project_root.clone().unwrap_or(env::current_dir()?);
            let port = configured_service_port(cli.port)?;
            return team_mode_service_doctor::run(port, &project_root, repair);
        }
        None => {}
    }

    init_tracing();
    let args = service_args_from_cli(cli)?;
    tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?
        .block_on(run_service(args))
}

async fn run_service(args: ServiceArgs) -> Result<(), Box<dyn std::error::Error>> {
    if args.host != DEFAULT_HOST {
        return Err("team_mode_service only binds 127.0.0.1".into());
    }
    data_dir::ensure_scaffold(&args.data_dir)?;
    let runtime_dir = runtime_dir_for_service(&args)?;
    std::fs::create_dir_all(&runtime_dir)?;
    let _service_lock = match team_mode_service_shell::try_acquire_service_lock(&runtime_dir)? {
        Some(lock) => lock,
        None => {
            tracing::info!(
                lock_path = %team_mode_service_shell::service_lock_path(&runtime_dir).display(),
                "team_mode_service already holds runtime lock; exiting idempotently"
            );
            return Ok(());
        }
    };
    team_mode_service_doctor::startup_preflight(args.port, &args.project_root)?;

    let token_file = args
        .token_file
        .clone()
        .unwrap_or_else(|| runtime_dir.join("http-mcp.token"));
    let token = read_or_create_token(&token_file)?;
    let identity = create_service_identity(&runtime_dir)?;
    let registry_root = runtime_dir
        .parent()
        .unwrap_or(runtime_dir.as_path())
        .to_path_buf();
    let team_registry = TeamRegistry::new(registry_root);
    team_registry.register_project(&args.project_root)?;
    let url = format!("http://{}:{}/mcp", args.host, args.port);
    let addr: SocketAddr = format!("{}:{}", args.host, args.port).parse()?;
    let listener = tokio::net::TcpListener::bind(addr).await.map_err(|err| {
        std::io::Error::new(
            err.kind(),
            format!(
                "configured Team Mode port {addr} is unavailable; automatic fallback is disabled: {err}"
            ),
        )
    })?;
    write_runtime_info(&runtime_dir, &args, &token_file, &url, &identity)?;
    set_child_env(&url, &token);

    let mut worker_bases = HashSet::from([args.data_dir.clone()]);
    for entry in team_registry.list()? {
        if let Some(base_dir) = entry.data_dir.parent() {
            worker_bases.insert(base_dir.to_path_buf());
        }
    }
    let mut marked_dormant = 0;
    for base_dir in worker_bases {
        marked_dormant += RuntimeWorkerStore::new(base_dir).mark_service_restart_dormant()?;
    }
    tracing::info!(
        pid = std::process::id(),
        %url,
        marked_dormant,
        data_dir = %args.data_dir.display(),
        project_root = %args.project_root.display(),
        "Team Mode service starting"
    );

    let toolset = Arc::new(TeamModeToolset::new_with_project_root(
        args.data_dir.clone(),
        Some(args.project_root.clone()),
    ));
    spawn_watchdogs(Arc::clone(&toolset))?;

    let runtime = TeamModeMcpRuntime::with_tool_executor(
        args.data_dir.clone(),
        Box::new(Arc::clone(&toolset)),
    );
    let lock_holder_pid = std::process::id();
    let app = Router::new()
        .merge(http_mcp_router(
            HttpMcpState::new_with_identity(
                runtime,
                token,
                args.data_dir.clone(),
                runtime_dir.clone(),
                lock_holder_pid,
                Instant::now(),
                identity.installation_id,
                identity.instance_id,
                identity.process_started_at,
                env!("TEAM_MODE_GIT_REV"),
            )
            .with_team_registry(team_registry.clone())
            .with_toolset(Arc::clone(&toolset)),
        ))
        .merge(agent_teams::team_mode_web::axum_router_with_registry(
            args.data_dir.clone(),
            Some(team_registry),
        ));
    tracing::info!(%addr, "Team Mode MCP and Web service listening on one configured port");
    axum::serve(listener, app).await?;
    Ok(())
}

fn init_tracing() {
    tracing_subscriber::fmt()
        .with_env_filter(
            EnvFilter::try_from_env("RUST_LOG")
                .unwrap_or_else(|_| EnvFilter::new("info,agent_teams=debug")),
        )
        .with_writer(std::io::stderr)
        .with_target(true)
        .with_thread_ids(false)
        .init();
}

fn service_args_from_cli(cli: Cli) -> Result<ServiceArgs, Box<dyn std::error::Error>> {
    let project_root = cli.project_root.unwrap_or(env::current_dir()?);
    let data_dir = cli
        .data_dir
        .unwrap_or_else(|| data_dir::resolve_default_base_dir(&project_root));
    let port = configured_service_port(cli.port)?;
    Ok(ServiceArgs {
        data_dir,
        project_root,
        host: cli.host,
        port,
        token_file: cli.token_file,
    })
}

fn configured_service_port(cli_port: u16) -> Result<u16, Box<dyn std::error::Error>> {
    if cli_port != DEFAULT_PORT {
        return Ok(cli_port);
    }
    match env::var("TEAM_MODE_PORT") {
        Ok(value) => Ok(value
            .parse::<u16>()
            .map_err(|err| format!("TEAM_MODE_PORT must be a valid TCP port: {err}"))?),
        Err(env::VarError::NotPresent) => Ok(cli_port),
        Err(err) => Err(err.into()),
    }
}

fn spawn_watchdogs(toolset: Arc<TeamModeToolset>) -> Result<(), Box<dyn std::error::Error>> {
    let lead_toolset = Arc::clone(&toolset);
    tokio::spawn(async move {
        let mut interval = tokio::time::interval(LEAD_WATCH_INTERVAL);
        let mut dead_strikes: HashMap<String, u32> = HashMap::new();
        loop {
            interval.tick().await;
            let detached =
                tokio::task::block_in_place(|| lead_toolset.lead_watchdog_tick(&mut dead_strikes));
            if detached > 0 {
                tracing::info!(
                    detached,
                    "lead-watchdog: detached dead leader process lease(s)"
                );
            }
        }
    });
    std::thread::Builder::new()
        .name("worker-liveness".into())
        .spawn(move || run_worker_liveness_watchdog(toolset))?;
    Ok(())
}

fn run_worker_liveness_watchdog(toolset: Arc<TeamModeToolset>) {
    loop {
        std::thread::sleep(WORKER_LIVENESS_INTERVAL);
        let _ = toolset.worker_liveness_tick();
    }
}
