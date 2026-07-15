use super::*;

fn global_home_dir() -> Result<PathBuf, Box<dyn std::error::Error>> {
    dirs::home_dir().ok_or_else(|| {
        std::io::Error::other("could not resolve home directory for global Team Mode install")
            .into()
    })
}

fn global_claude_json_path(home: &Path) -> PathBuf {
    home.join(".claude.json")
}

fn global_claude_settings_path(home: &Path) -> PathBuf {
    home.join(".claude").join("settings.json")
}

fn global_codex_config_path(home: &Path) -> PathBuf {
    home.join(".codex").join("config.toml")
}

fn global_codex_hooks_path(home: &Path) -> PathBuf {
    home.join(".codex").join("hooks.json")
}

pub(super) fn install_global() -> Result<(), Box<dyn std::error::Error>> {
    let home = global_home_dir()?;
    let warning = install_global_at(&home)?;
    println!("Team Mode global config installed at {}", home.display());
    if let Some(warning) = warning {
        println!();
        print!("{warning}");
    }
    println!("Next steps:");
    println!("  team_mode_service");
    println!("  claude  # or: codex");
    Ok(())
}

pub(super) fn uninstall_global() -> Result<(), Box<dyn std::error::Error>> {
    let home = global_home_dir()?;
    uninstall_global_at(&home)?;
    println!("Team Mode global config removed from {}", home.display());
    Ok(())
}

fn install_global_at(home: &Path) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let mcp_path = global_claude_json_path(home);
    let settings_path = global_claude_settings_path(home);
    if let Some(mcp_json) = merged_global_mcp_json(&mcp_path)? {
        write_json_pretty(&mcp_path, &mcp_json)?;
    }
    if let Some(settings_json) = merged_global_claude_settings_json(&settings_path)? {
        write_json_pretty(&settings_path, &settings_json)?;
    }
    let codex_config_path = global_codex_config_path(home);
    if let Some(config) = merged_global_codex_config(&codex_config_path)? {
        write_text_file(&codex_config_path, &config)?;
    }
    let codex_hooks_path = global_codex_hooks_path(home);
    if let Some(hooks) = merged_codex_hooks_json(&codex_hooks_path)? {
        write_json_pretty(&codex_hooks_path, &hooks)?;
    }
    install_skill_global_at(home)?;
    legacy_v2_hook_warning_section(home)
}

fn uninstall_global_at(home: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let mcp_path = global_claude_json_path(home);
    if mcp_path.exists() {
        let mut mcp_json = read_json_file(&mcp_path)?;
        remove_global_mcp_server(&mut mcp_json, &mcp_path)?;
        if global_mcp_json_is_empty_shell(&mcp_json, &mcp_path)? {
            fs::remove_file(&mcp_path)?;
        } else {
            write_json_pretty(&mcp_path, &mcp_json)?;
        }
    }

    let settings_path = global_claude_settings_path(home);
    if settings_path.exists() {
        let mut settings_json = read_json_file(&settings_path)?;
        remove_global_hooks(&mut settings_json, &settings_path)?;
        if global_settings_json_is_empty_shell(&settings_json, &settings_path)? {
            fs::remove_file(&settings_path)?;
        } else {
            write_json_pretty(&settings_path, &settings_json)?;
        }
    }

    let codex_config_path = global_codex_config_path(home);
    if codex_config_path.exists() {
        let existing = fs::read_to_string(&codex_config_path)?;
        let next = remove_managed_codex_config(&existing, &codex_config_path)?;
        if next.trim().is_empty() {
            fs::remove_file(&codex_config_path)?;
        } else if next != existing {
            write_text_file(&codex_config_path, &next)?;
        }
    }

    let codex_hooks_path = global_codex_hooks_path(home);
    if codex_hooks_path.exists() {
        let mut hooks = read_json_file(&codex_hooks_path)?;
        remove_codex_hooks(&mut hooks, &codex_hooks_path)?;
        if global_settings_json_is_empty_shell(&hooks, &codex_hooks_path)? {
            fs::remove_file(&codex_hooks_path)?;
        } else {
            write_json_pretty(&codex_hooks_path, &hooks)?;
        }
    }

    uninstall_skill_global_at(home)?;
    remove_empty_directory(&home.join(".claude").join("skills"))?;
    remove_empty_directory(&home.join(".claude"))?;
    remove_empty_directory(&home.join(".codex"))?;
    Ok(())
}

fn skill_install_root(home: &Path) -> PathBuf {
    home.join(".claude").join("skills").join(SKILL_INSTALL_NAME)
}

/// Recursively yield every embedded file under `dir` (relative paths kept).
fn walk_embedded_files<'a>(dir: &'a Dir<'a>, out: &mut Vec<&'a include_dir::File<'a>>) {
    for f in dir.files() {
        out.push(f);
    }
    for sub in dir.dirs() {
        walk_embedded_files(sub, out);
    }
}

/// Write the embedded `agent-teams-mcp-setup` skill into `<home>/.claude/skills/`.
///
/// Idempotent: files whose on-disk bytes already match the embedded source are
/// left untouched. Fail-closed: if a target file exists with **different**
/// contents we refuse and surface the path, mirroring the
/// `mcpServers.team-mode` conflict policy. This keeps user-authored skill
/// edits safe from silent clobbering across reinstalls.
fn install_skill_global_at(home: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let root = skill_install_root(home);
    let mut files = Vec::new();
    walk_embedded_files(&EMBEDDED_SKILL_DIR, &mut files);
    for file in files {
        let rel = file.path();
        let target = root.join(rel);
        let bytes = file.contents();
        if target.exists() {
            let existing = fs::read(&target)?;
            if existing == bytes {
                continue;
            }
            return Err(format!(
                "Refusing to overwrite {} — file content differs from the embedded \
                 agent-teams-mcp-setup skill source. Save your local edits elsewhere, \
                 delete the file, then re-run install-global.",
                target.display()
            )
            .into());
        }
        if let Some(parent) = target.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(&target, bytes)?;
    }
    Ok(())
}

/// Symmetric removal: delete files whose on-disk bytes still match the
/// embedded source; preserve user-modified files (and report nothing — the
/// remaining file itself is the trace). Empty subdirectories are pruned.
fn uninstall_skill_global_at(home: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let root = skill_install_root(home);
    if !root.exists() {
        return Ok(());
    }
    let mut files = Vec::new();
    walk_embedded_files(&EMBEDDED_SKILL_DIR, &mut files);
    for file in files {
        let target = root.join(file.path());
        if !target.exists() {
            continue;
        }
        let existing = fs::read(&target)?;
        if existing == file.contents() {
            fs::remove_file(&target)?;
        }
    }
    remove_empty_dir_tree(&root)?;
    Ok(())
}

fn remove_empty_dir_tree(dir: &Path) -> std::io::Result<()> {
    if !dir.exists() {
        return Ok(());
    }
    for entry in fs::read_dir(dir)? {
        let entry = entry?;
        let path = entry.path();
        if path.is_dir() {
            remove_empty_dir_tree(&path)?;
        }
    }
    let _ = fs::remove_dir(dir);
    Ok(())
}

pub(super) fn runtime_dir_for_service(
    _args: &ServiceArgs,
) -> Result<PathBuf, Box<dyn std::error::Error>> {
    Ok(team_mode_service_doctor::team_mode_home()?.join("runtime"))
}

pub(super) fn read_or_create_token(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    if path.exists() {
        return Ok(std::fs::read_to_string(path)?.trim().to_string());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let token = Uuid::new_v4().to_string();
    std::fs::write(path, &token)?;
    Ok(token)
}

pub(super) fn create_service_identity(
    runtime_dir: &Path,
) -> Result<ServiceIdentity, Box<dyn std::error::Error>> {
    let installation_path = runtime_dir
        .parent()
        .unwrap_or(runtime_dir)
        .join("installation-id");
    let installation_id = if installation_path.exists() {
        std::fs::read_to_string(&installation_path)?
            .trim()
            .to_string()
    } else {
        let value = format!("install_{}", Uuid::new_v4());
        if let Some(parent) = installation_path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp = installation_path.with_extension("tmp");
        std::fs::write(&tmp, &value)?;
        match std::fs::rename(&tmp, &installation_path) {
            Ok(()) => value,
            Err(_) if installation_path.exists() => {
                let _ = std::fs::remove_file(&tmp);
                std::fs::read_to_string(&installation_path)?
                    .trim()
                    .to_string()
            }
            Err(err) => return Err(err.into()),
        }
    };
    if installation_id.is_empty() {
        return Err("Team Mode installation ID is empty".into());
    }
    Ok(ServiceIdentity {
        installation_id,
        instance_id: format!("instance_{}", Uuid::new_v4()),
        process_started_at: chrono::Utc::now().to_rfc3339(),
    })
}

pub(super) fn write_runtime_info(
    runtime_dir: &Path,
    args: &ServiceArgs,
    token_file: &Path,
    url: &str,
    identity: &ServiceIdentity,
) -> Result<(), Box<dyn std::error::Error>> {
    let info = RuntimeInfo {
        schema_version: 2,
        installation_id: identity.installation_id.clone(),
        instance_id: identity.instance_id.clone(),
        pid: std::process::id(),
        process_started_at: identity.process_started_at.clone(),
        host: args.host.clone(),
        port: args.port,
        url: url.to_string(),
        token_file: token_file.to_path_buf(),
        started_at: chrono::Utc::now().to_rfc3339(),
        binary_commit: env!("TEAM_MODE_GIT_REV").to_string(),
        runtime_dir: runtime_dir.to_path_buf(),
    };
    let path = runtime_dir.join("http-mcp.json");
    let tmp = path.with_extension("json.tmp");
    std::fs::write(&tmp, serde_json::to_vec_pretty(&info)?)?;
    std::fs::rename(tmp, path)?;
    Ok(())
}

pub(super) fn set_child_env(url: &str, token: &str) {
    // SAFETY: called during single-threaded startup before constructing
    // TeamModeToolset or spawning worker/runtime threads.
    unsafe {
        env::set_var("TEAM_MODE_HTTP_MCP_URL", url);
        env::set_var("TEAM_MODE_HTTP_MCP_TOKEN", token);
    }
}

pub(super) fn init_project(target: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let target = target.canonicalize().map_err(|err| {
        format!(
            "target project directory '{}' is not accessible: {err}",
            target.display()
        )
    })?;
    if !target.is_dir() {
        return Err(format!("target '{}' is not a directory", target.display()).into());
    }

    let scripts = embedded_script_targets(&target);
    for (path, _) in &scripts {
        if path.exists() {
            return Err(format!(
                "refusing to overwrite existing script '{}'; remove it or merge manually",
                path.display()
            )
            .into());
        }
    }

    let mcp_path = target.join(".mcp.json");
    let settings_path = target.join(".claude").join("settings.json");
    let codex_hooks_path = target.join(".codex").join("hooks.json");
    let mcp_json = merged_mcp_json(&mcp_path)?;
    let settings_json = merged_claude_settings_json(&settings_path)?;
    let codex_hooks_json = merged_codex_hooks_json(&codex_hooks_path)?.ok_or_else(|| {
        format!(
            "{} already contains managed Team Mode hooks",
            codex_hooks_path.display()
        )
    })?;

    for (path, content) in scripts {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::write(path, content)?;
    }

    write_json_pretty(&mcp_path, &mcp_json)?;
    write_json_pretty(&settings_path, &settings_json)?;
    write_json_pretty(&codex_hooks_path, &codex_hooks_json)?;
    ensure_gitignore_entry(&target.join(".gitignore"), ".agent-teams/")?;

    println!(
        "Team Mode project config initialized at {}",
        target.display()
    );
    println!("Next steps:");
    println!("  team_mode_service --project-root . --data-dir .agent-teams &");
    println!("  claude  # or run install-global once, then: codex");
    Ok(())
}

fn merged_global_mcp_json(path: &Path) -> Result<Option<Value>, Box<dyn std::error::Error>> {
    let mut value = if path.exists() {
        read_json_file(path)?
    } else {
        json!({
            "mcpServers": {}
        })
    };

    let root = value
        .as_object_mut()
        .ok_or_else(|| format!("{} must contain a JSON object", path.display()))?;
    let servers = ensure_object_field(root, "mcpServers", path)?;
    let expected = global_team_mode_mcp_server_json();
    if let Some(existing) = servers.get("team-mode") {
        if *existing == expected {
            return Ok(None);
        }
        return Err(format!(
            "{} already contains mcpServers.team-mode with different config; merge manually",
            path.display()
        )
        .into());
    }
    servers.insert("team-mode".into(), expected);
    Ok(Some(value))
}

fn merged_global_claude_settings_json(
    path: &Path,
) -> Result<Option<Value>, Box<dyn std::error::Error>> {
    let mut value = if path.exists() {
        read_json_file(path)?
    } else {
        json!({})
    };

    let root = value
        .as_object_mut()
        .ok_or_else(|| format!("{} must contain a JSON object", path.display()))?;
    let hooks = ensure_object_field(root, "hooks", path)?;
    let mut changed = false;
    if !hook_event_has_command(hooks, "Stop", "team_mode_service hook async-wake") {
        append_hook_entry(hooks, "Stop", global_stop_hook_entry(), path)?;
        changed = true;
    }
    if !hook_event_has_command(hooks, "PostToolUse", "team_mode_service hook mid-turn") {
        append_hook_entry(
            hooks,
            "PostToolUse",
            global_post_tool_use_hook_entry(),
            path,
        )?;
        changed = true;
    }
    if changed { Ok(Some(value)) } else { Ok(None) }
}

const CODEX_CONFIG_BEGIN: &str = "# === BEGIN agent-teams-mcp managed (team-mode) ===";
const CODEX_CONFIG_END: &str = "# === END agent-teams-mcp managed (team-mode) ===";

fn managed_codex_config_block() -> String {
    format!(
        "{CODEX_CONFIG_BEGIN}\n\
# Auto-managed by agent-teams-mcp. The relay detects Codex as leader and\n\
# forwards TEAM_MODE_* identity variables for managed workers.\n\
[mcp_servers.\"team-mode\"]\n\
command = \"team_mode_service\"\n\
args = [\"relay\", \"--leader-client\", \"codex\"]\n\
env_vars = [\"TEAM_MODE_TEAM\", \"TEAM_MODE_MEMBER\", \"TEAM_MODE_WORKER_ID\", \"TEAM_MODE_PROJECT_ROOT\", \"TEAM_MODE_HTTP_MCP_URL\", \"TEAM_MODE_HTTP_MCP_TOKEN\"]\n\
{CODEX_CONFIG_END}\n"
    )
}

fn legacy_codex_team_mode_section(existing: &str) -> Option<(usize, usize, bool)> {
    let mut offset = 0;
    let mut start = None;
    let mut end = existing.len();
    for line in existing.split_inclusive('\n') {
        let trimmed = line.trim();
        let is_team_mode = matches!(
            trimmed,
            "[mcp_servers.team-mode]" | "[mcp_servers.\"team-mode\"]"
        );
        if start.is_none() && is_team_mode {
            start = Some(offset);
        } else if start.is_some() && trimmed.starts_with('[') {
            end = offset;
            break;
        }
        offset += line.len();
    }
    let start = start?;
    let section = &existing[start..end];
    let mut command_is_legacy = false;
    let mut known_keys_only = true;
    for line in section.lines().skip(1) {
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        let Some((key, value)) = trimmed.split_once('=') else {
            known_keys_only = false;
            continue;
        };
        let key = key.trim();
        if !matches!(key, "type" | "command" | "args" | "env_vars") {
            known_keys_only = false;
        }
        if key == "command" {
            let value = value.trim().trim_matches(['\'', '"']);
            command_is_legacy = Path::new(value)
                .file_stem()
                .and_then(|stem| stem.to_str())
                .is_some_and(|stem| stem.eq_ignore_ascii_case("team_mode_mcp"));
        }
    }
    Some((start, end, command_is_legacy && known_keys_only))
}

fn merged_global_codex_config(path: &Path) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let existing = fs::read_to_string(path).unwrap_or_default();
    let block = managed_codex_config_block();
    match (
        existing.find(CODEX_CONFIG_BEGIN),
        existing.find(CODEX_CONFIG_END),
    ) {
        (Some(start), Some(end)) if end > start => {
            let end_byte = end + CODEX_CONFIG_END.len();
            let after_end = if existing[end_byte..].starts_with('\n') {
                end_byte + 1
            } else {
                end_byte
            };
            let next = format!("{}{}{}", &existing[..start], block, &existing[after_end..]);
            if next == existing {
                Ok(None)
            } else {
                Ok(Some(next))
            }
        }
        (None, None) => {
            let existing = match legacy_codex_team_mode_section(&existing) {
                Some((start, end, true)) => {
                    format!("{}{}", &existing[..start], &existing[end..])
                }
                Some((_, _, false)) => {
                    return Err(format!(
                        "{} already contains a custom mcp_servers.team-mode outside the managed block; merge manually",
                        path.display()
                    )
                    .into());
                }
                None => existing,
            };
            let existing = existing.trim_end_matches('\n');
            let separator = if existing.is_empty() { "" } else { "\n\n" };
            Ok(Some(format!("{existing}{separator}{block}")))
        }
        _ => Err(format!(
            "{} contains an incomplete Team Mode managed block; repair it manually",
            path.display()
        )
        .into()),
    }
}

fn remove_managed_codex_config(
    existing: &str,
    path: &Path,
) -> Result<String, Box<dyn std::error::Error>> {
    match (
        existing.find(CODEX_CONFIG_BEGIN),
        existing.find(CODEX_CONFIG_END),
    ) {
        (Some(start), Some(end)) if end > start => {
            let end_byte = end + CODEX_CONFIG_END.len();
            let after_end = if existing[end_byte..].starts_with('\n') {
                end_byte + 1
            } else {
                end_byte
            };
            Ok(format!("{}{}", &existing[..start], &existing[after_end..]))
        }
        (None, None) => Ok(existing.to_string()),
        _ => Err(format!(
            "{} contains an incomplete Team Mode managed block; repair it manually",
            path.display()
        )
        .into()),
    }
}

fn merged_codex_hooks_json(path: &Path) -> Result<Option<Value>, Box<dyn std::error::Error>> {
    let mut value = if path.exists() {
        read_json_file(path)?
    } else {
        json!({})
    };
    let root = value
        .as_object_mut()
        .ok_or_else(|| format!("{} must contain a JSON object", path.display()))?;
    let hooks = ensure_object_field(root, "hooks", path)?;
    let entries = [
        (
            "Stop",
            "team_mode_service hook async-wake --leader-client codex",
            codex_stop_hook_entry(),
        ),
        (
            "PostToolUse",
            "team_mode_service hook mid-turn --leader-client codex",
            codex_post_tool_use_hook_entry(),
        ),
        (
            "PreToolUse",
            "team_mode_service hook utf8-guard --leader-client codex",
            codex_utf8_hook_entry(),
        ),
    ];
    let mut changed = false;
    for (event, command, entry) in entries {
        let managed_needle = match event {
            "Stop" => "team_mode_service hook async-wake",
            "PostToolUse" => "team_mode_service hook mid-turn",
            _ => "team_mode_service hook utf8-guard",
        };
        if hook_event_has_command(hooks, event, command) {
            continue;
        }
        if hook_event_has_command(hooks, event, managed_needle) {
            return Err(format!(
                "{}.hooks.{event} contains a conflicting Team Mode command; merge manually",
                path.display()
            )
            .into());
        }
        append_hook_entry(hooks, event, entry, path)?;
        changed = true;
    }
    if changed { Ok(Some(value)) } else { Ok(None) }
}

fn remove_codex_hooks(value: &mut Value, path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let root = value
        .as_object_mut()
        .ok_or_else(|| format!("{} must contain a JSON object", path.display()))?;
    let Some(hooks) = root.get_mut("hooks").and_then(Value::as_object_mut) else {
        return Ok(());
    };
    remove_hook_entry_command(hooks, "Stop", "team_mode_service hook async-wake", path)?;
    remove_hook_entry_command(
        hooks,
        "PostToolUse",
        "team_mode_service hook mid-turn",
        path,
    )?;
    remove_hook_entry_command(
        hooks,
        "PreToolUse",
        "team_mode_service hook utf8-guard",
        path,
    )?;
    Ok(())
}

fn hook_event_has_command(hooks: &Map<String, Value>, event: &str, needle: &str) -> bool {
    hooks
        .get(event)
        .map(|v| json_contains_command(v, needle))
        .unwrap_or(false)
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct LegacyV2HookWarning {
    project_settings_path: PathBuf,
    stop_commands: Vec<String>,
    post_tool_use_commands: Vec<String>,
}

fn legacy_v2_hook_warning_section(
    home: &Path,
) -> Result<Option<String>, Box<dyn std::error::Error>> {
    let warnings = collect_legacy_v2_hook_warnings(home)?;
    if warnings.is_empty() {
        return Ok(None);
    }
    Ok(Some(format_legacy_v2_hook_warning(&warnings)))
}

fn collect_legacy_v2_hook_warnings(
    home: &Path,
) -> Result<Vec<LegacyV2HookWarning>, Box<dyn std::error::Error>> {
    let mcp_path = global_claude_json_path(home);
    if !mcp_path.exists() {
        return Ok(Vec::new());
    }
    let mcp_json = read_json_file(&mcp_path)?;
    let Some(projects) = mcp_json.get("projects") else {
        return Ok(Vec::new());
    };

    let mut project_paths = collect_project_paths(projects, home);
    if project_paths.is_empty() {
        return Ok(Vec::new());
    }

    let mut warnings = Vec::new();
    for project_path in project_paths.drain(..) {
        let settings_path = project_path.join(".claude").join("settings.json");
        if !settings_path.exists() {
            continue;
        }
        let Ok(settings_json) = read_json_file(&settings_path) else {
            continue;
        };
        let stop_commands =
            legacy_v2_hook_commands(&settings_json, "Stop", "lead-pending-async-wake");
        let post_tool_use_commands =
            legacy_v2_hook_commands(&settings_json, "PostToolUse", "lead-pending-mid-turn");
        if stop_commands.is_empty() && post_tool_use_commands.is_empty() {
            continue;
        }
        warnings.push(LegacyV2HookWarning {
            project_settings_path: settings_path,
            stop_commands,
            post_tool_use_commands,
        });
    }

    Ok(warnings)
}

fn collect_project_paths(projects: &Value, home: &Path) -> Vec<PathBuf> {
    let mut paths = Vec::new();
    let mut seen = HashSet::new();

    let mut push_path = |path: PathBuf| {
        let resolved = if path.is_absolute() {
            path
        } else {
            home.join(path)
        };
        let key = resolved.display().to_string();
        if seen.insert(key) {
            paths.push(resolved);
        }
    };

    match projects {
        Value::Array(entries) => {
            for entry in entries {
                collect_project_paths_from_value(entry, &mut push_path);
            }
        }
        Value::Object(map) => {
            if let Some(Value::Array(entries)) = map.get("items") {
                for entry in entries {
                    collect_project_paths_from_value(entry, &mut push_path);
                }
            } else {
                for (key, value) in map {
                    if let Some(path) = project_path_from_value(value) {
                        push_path(path);
                    } else if !key.trim().is_empty() {
                        push_path(PathBuf::from(key));
                    }
                }
            }
        }
        Value::String(path) => push_path(PathBuf::from(path)),
        _ => {}
    }

    paths
}

fn collect_project_paths_from_value(value: &Value, push_path: &mut impl FnMut(PathBuf)) {
    match value {
        Value::String(path) => push_path(PathBuf::from(path)),
        Value::Object(map) => {
            if let Some(path) = project_path_from_value(value) {
                push_path(path);
                return;
            }
            for (key, nested) in map {
                if key == "path" || key == "project_path" || key == "projectPath" {
                    continue;
                }
                if let Some(path) = project_path_from_value(nested) {
                    push_path(path);
                }
            }
        }
        Value::Array(entries) => {
            for entry in entries {
                collect_project_paths_from_value(entry, push_path);
            }
        }
        _ => {}
    }
}

fn project_path_from_value(value: &Value) -> Option<PathBuf> {
    let Value::Object(map) = value else {
        return None;
    };
    for key in ["path", "project_path", "projectPath"] {
        if let Some(Value::String(path)) = map.get(key) {
            return Some(PathBuf::from(path));
        }
    }
    None
}

fn legacy_v2_hook_commands(settings_json: &Value, event: &str, needle: &str) -> Vec<String> {
    let Some(hooks) = settings_json.get("hooks").and_then(Value::as_object) else {
        return Vec::new();
    };
    let Some(entries) = hooks.get(event).and_then(Value::as_array) else {
        return Vec::new();
    };

    let mut commands = Vec::new();
    let mut seen = HashSet::new();
    for entry in entries {
        collect_command_matches(entry, needle, &mut seen, &mut commands);
    }
    commands
}

fn collect_command_matches(
    value: &Value,
    needle: &str,
    seen: &mut HashSet<String>,
    commands: &mut Vec<String>,
) {
    match value {
        Value::Object(map) => {
            if let Some(Value::String(command)) = map.get("command") {
                if command.contains(needle) && seen.insert(command.clone()) {
                    commands.push(command.clone());
                }
            }
            for (key, nested) in map {
                if key == "command" {
                    continue;
                }
                collect_command_matches(nested, needle, seen, commands);
            }
        }
        Value::Array(entries) => {
            for entry in entries {
                collect_command_matches(entry, needle, seen, commands);
            }
        }
        _ => {}
    }
}

fn format_legacy_v2_hook_warning(warnings: &[LegacyV2HookWarning]) -> String {
    let mut out = String::new();
    let _ = writeln!(
        out,
        "⚠ Found legacy v2 hooks in {} project(s) — these will conflict with v3 user-scope hooks:",
        warnings.len()
    );
    for warning in warnings {
        let _ = writeln!(out, "  - {}", warning.project_settings_path.display());
        for command in &warning.stop_commands {
            let _ = writeln!(out, "      Stop hook: {command}");
        }
        for command in &warning.post_tool_use_commands {
            let _ = writeln!(out, "      PostToolUse hook: {command}");
        }
    }
    let _ = writeln!(out, "  Replace those `command` strings with:");
    let _ = writeln!(out, "    - Stop:        team_mode_service hook async-wake");
    let _ = writeln!(out, "    - PostToolUse: team_mode_service hook mid-turn");
    let _ = writeln!(
        out,
        "  Keep `asyncRewake: true` and `timeout: 7200` on the Stop entry."
    );
    out
}

fn global_mcp_json_is_empty_shell(
    value: &Value,
    path: &Path,
) -> Result<bool, Box<dyn std::error::Error>> {
    let root = value
        .as_object()
        .ok_or_else(|| format!("{} must contain a JSON object", path.display()))?;
    Ok(root.is_empty()
        || (root.len() == 1
            && root
                .get("mcpServers")
                .and_then(Value::as_object)
                .is_some_and(|servers| servers.is_empty())))
}

fn global_settings_json_is_empty_shell(
    value: &Value,
    path: &Path,
) -> Result<bool, Box<dyn std::error::Error>> {
    let root = value
        .as_object()
        .ok_or_else(|| format!("{} must contain a JSON object", path.display()))?;
    Ok(root.is_empty()
        || (root.len() == 1
            && root
                .get("hooks")
                .and_then(Value::as_object)
                .is_some_and(|hooks| hooks.is_empty())))
}

fn embedded_script_targets(target: &Path) -> Vec<(PathBuf, &'static str)> {
    vec![
        (target.join(MCP_HEADERS_HELPER), EMBEDDED_HEADERS_HELPER),
        (target.join(STOP_HOOK_SCRIPT), EMBEDDED_STOP_HOOK),
        (
            target.join(POST_TOOL_USE_HOOK_SCRIPT),
            EMBEDDED_POST_TOOL_USE_HOOK,
        ),
    ]
}

fn merged_mcp_json(path: &Path) -> Result<Value, Box<dyn std::error::Error>> {
    let mut value = if path.exists() {
        read_json_file(path)?
    } else {
        json!({
            "mcpServers": {}
        })
    };

    let root = value
        .as_object_mut()
        .ok_or_else(|| format!("{} must contain a JSON object", path.display()))?;
    let servers = ensure_object_field(root, "mcpServers", path)?;
    if servers.contains_key("team-mode") {
        return Err(format!(
            "{} already contains mcpServers.team-mode; merge manually",
            path.display()
        )
        .into());
    }
    servers.insert("team-mode".into(), team_mode_mcp_server_json());
    Ok(value)
}

fn merged_claude_settings_json(path: &Path) -> Result<Value, Box<dyn std::error::Error>> {
    let mut value = if path.exists() {
        read_json_file(path)?
    } else {
        json!({})
    };

    if settings_has_lead_pending_hook(&value) {
        return Err(format!(
            "{} already contains Team Mode lead-pending hooks; merge manually",
            path.display()
        )
        .into());
    }

    let root = value
        .as_object_mut()
        .ok_or_else(|| format!("{} must contain a JSON object", path.display()))?;
    let hooks = ensure_object_field(root, "hooks", path)?;
    append_hook_entry(hooks, "Stop", stop_hook_entry(), path)?;
    append_hook_entry(hooks, "PostToolUse", post_tool_use_hook_entry(), path)?;
    Ok(value)
}

fn read_json_file(path: &Path) -> Result<Value, Box<dyn std::error::Error>> {
    let content = fs::read_to_string(path)?;
    Ok(serde_json::from_str(&content)
        .map_err(|err| format!("failed to parse JSON file '{}': {err}", path.display()))?)
}

fn write_json_pretty(path: &Path, value: &Value) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, format!("{}\n", serde_json::to_string_pretty(value)?))?;
    Ok(())
}

fn write_text_file(path: &Path, value: &str) -> Result<(), Box<dyn std::error::Error>> {
    if let Some(parent) = path.parent() {
        fs::create_dir_all(parent)?;
    }
    fs::write(path, value)?;
    Ok(())
}

fn ensure_object_field<'a>(
    root: &'a mut Map<String, Value>,
    key: &str,
    path: &Path,
) -> Result<&'a mut Map<String, Value>, Box<dyn std::error::Error>> {
    if !root.contains_key(key) {
        root.insert(key.to_string(), json!({}));
    }
    root.get_mut(key)
        .and_then(Value::as_object_mut)
        .ok_or_else(|| format!("{}.{} must be a JSON object", path.display(), key).into())
}

fn append_hook_entry(
    hooks: &mut Map<String, Value>,
    event: &str,
    entry: Value,
    path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    if !hooks.contains_key(event) {
        hooks.insert(event.to_string(), json!([]));
    }
    let entries = hooks
        .get_mut(event)
        .and_then(Value::as_array_mut)
        .ok_or_else(|| format!("{}.hooks.{event} must be a JSON array", path.display()))?;
    entries.push(entry);
    Ok(())
}

fn settings_has_lead_pending_hook(value: &Value) -> bool {
    json_contains_command(value, "lead-pending-async-wake.js")
        || json_contains_command(value, "lead-pending-mid-turn.js")
}

fn remove_global_mcp_server(
    value: &mut Value,
    path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let root = value
        .as_object_mut()
        .ok_or_else(|| format!("{} must contain a JSON object", path.display()))?;
    if let Some(servers) = root.get_mut("mcpServers").and_then(Value::as_object_mut) {
        servers.remove("team-mode");
    }
    Ok(())
}

fn remove_global_hooks(value: &mut Value, path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    let root = value
        .as_object_mut()
        .ok_or_else(|| format!("{} must contain a JSON object", path.display()))?;
    let Some(hooks_value) = root.get_mut("hooks") else {
        return Ok(());
    };
    let hooks = hooks_value
        .as_object_mut()
        .ok_or_else(|| format!("{}.hooks must be a JSON object", path.display()))?;
    remove_hook_entry_command(hooks, "Stop", "team_mode_service hook async-wake", path)?;
    remove_hook_entry_command(
        hooks,
        "PostToolUse",
        "team_mode_service hook mid-turn",
        path,
    )?;
    Ok(())
}

fn remove_hook_entry_command(
    hooks: &mut Map<String, Value>,
    event: &str,
    command: &str,
    path: &Path,
) -> Result<(), Box<dyn std::error::Error>> {
    let Some(entries_value) = hooks.get_mut(event) else {
        return Ok(());
    };
    let entries = entries_value
        .as_array_mut()
        .ok_or_else(|| format!("{}.hooks.{event} must be a JSON array", path.display()))?;
    entries.retain(|entry| !json_contains_command(entry, command));
    if entries.is_empty() {
        hooks.remove(event);
    }
    Ok(())
}

fn remove_empty_directory(path: &Path) -> Result<(), Box<dyn std::error::Error>> {
    if !path.is_dir() {
        return Ok(());
    }
    if fs::read_dir(path)?.next().is_none() {
        fs::remove_dir(path)?;
    }
    Ok(())
}

fn json_contains_command(value: &Value, needle: &str) -> bool {
    match value {
        Value::String(s) => s.contains(needle),
        Value::Array(values) => values
            .iter()
            .any(|value| json_contains_command(value, needle)),
        Value::Object(map) => map
            .values()
            .any(|value| json_contains_command(value, needle)),
        _ => false,
    }
}

fn team_mode_mcp_server_json() -> Value {
    json!({
        "type": "http",
        "url": format!("http://{DEFAULT_HOST}:{DEFAULT_PORT}/mcp"),
        "headersHelper": format!("node {MCP_HEADERS_HELPER}")
    })
}

fn global_team_mode_mcp_server_json() -> Value {
    json!({
        "command": "team_mode_service",
        "args": ["relay", "--leader-client", "claude"],
        "env": {}
    })
}

fn stop_hook_entry() -> Value {
    json!({
        "hooks": [
            {
                "type": "command",
                "command": format!("node {STOP_HOOK_SCRIPT}"),
                "asyncRewake": true,
                "timeout": 7200
            }
        ]
    })
}

fn post_tool_use_hook_entry() -> Value {
    json!({
        "hooks": [
            {
                "type": "command",
                "command": format!("node {POST_TOOL_USE_HOOK_SCRIPT}")
            }
        ]
    })
}

fn global_stop_hook_entry() -> Value {
    json!({
        "hooks": [
            {
                "type": "command",
                "command": "team_mode_service hook async-wake --leader-client claude",
                "asyncRewake": true,
                "timeout": 7200
            }
        ]
    })
}

fn global_post_tool_use_hook_entry() -> Value {
    json!({
        "hooks": [
            {
                "type": "command",
                "command": "team_mode_service hook mid-turn --leader-client claude"
            }
        ]
    })
}

fn codex_stop_hook_entry() -> Value {
    json!({
        "hooks": [
            {
                "type": "command",
                "command": "team_mode_service hook async-wake --leader-client codex",
                "asyncRewake": true,
                "timeout": 7200
            }
        ]
    })
}

fn codex_post_tool_use_hook_entry() -> Value {
    json!({
        "hooks": [
            {
                "type": "command",
                "command": "team_mode_service hook mid-turn --leader-client codex"
            }
        ]
    })
}

fn codex_utf8_hook_entry() -> Value {
    json!({
        "hooks": [
            {
                "type": "command",
                "command": "team_mode_service hook utf8-guard --leader-client codex"
            }
        ]
    })
}

fn ensure_gitignore_entry(path: &Path, entry: &str) -> Result<(), Box<dyn std::error::Error>> {
    let existing = if path.exists() {
        fs::read_to_string(path)?
    } else {
        String::new()
    };
    if existing.lines().any(|line| line.trim() == entry) {
        return Ok(());
    }
    let mut next = existing;
    if !next.is_empty() && !next.ends_with('\n') {
        next.push('\n');
    }
    next.push_str(entry);
    next.push('\n');
    fs::write(path, next)?;
    Ok(())
}

#[cfg(test)]
#[path = "config/tests.rs"]
mod tests;
