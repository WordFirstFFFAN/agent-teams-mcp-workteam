use super::*;
use tempfile::tempdir;

#[test]
fn init_empty_project_writes_scripts_and_config() {
    let dir = tempdir().unwrap();

    init_project(dir.path()).unwrap();

    assert!(dir.path().join(MCP_HEADERS_HELPER).is_file());
    assert!(dir.path().join(STOP_HOOK_SCRIPT).is_file());
    assert!(dir.path().join(POST_TOOL_USE_HOOK_SCRIPT).is_file());
    let mcp = read_json_file(&dir.path().join(".mcp.json")).unwrap();
    assert_eq!(
        mcp["mcpServers"]["team-mode"]["headersHelper"],
        format!("node {MCP_HEADERS_HELPER}")
    );
    let settings = read_json_file(&dir.path().join(".claude/settings.json")).unwrap();
    assert!(json_contains_command(&settings, STOP_HOOK_SCRIPT));
    assert!(json_contains_command(&settings, POST_TOOL_USE_HOOK_SCRIPT));
    let gitignore = fs::read_to_string(dir.path().join(".gitignore")).unwrap();
    assert!(gitignore.lines().any(|line| line == ".agent-teams/"));
}

#[test]
fn init_merges_mcp_json_without_team_mode_server() {
    let dir = tempdir().unwrap();
    fs::write(
        dir.path().join(".mcp.json"),
        r#"{"mcpServers":{"other":{"type":"stdio","command":"x"}}}"#,
    )
    .unwrap();

    init_project(dir.path()).unwrap();

    let mcp = read_json_file(&dir.path().join(".mcp.json")).unwrap();
    assert_eq!(mcp["mcpServers"]["other"]["command"], "x");
    assert_eq!(
        mcp["mcpServers"]["team-mode"]["url"],
        format!("http://{DEFAULT_HOST}:{DEFAULT_PORT}/mcp")
    );
}

#[test]
fn init_errors_when_mcp_json_already_has_team_mode_server() {
    let dir = tempdir().unwrap();
    fs::write(
        dir.path().join(".mcp.json"),
        r#"{"mcpServers":{"team-mode":{"type":"http","url":"old"}}}"#,
    )
    .unwrap();

    let err = init_project(dir.path()).unwrap_err().to_string();

    assert!(err.contains("mcpServers.team-mode"), "got: {err}");
    assert!(!dir.path().join(MCP_HEADERS_HELPER).exists());
}

#[test]
fn init_merges_claude_settings_without_lead_pending_hook() {
    let dir = tempdir().unwrap();
    let settings_path = dir.path().join(".claude/settings.json");
    fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
    fs::write(
        &settings_path,
        r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"echo existing"}]}]}}"#,
    )
    .unwrap();

    init_project(dir.path()).unwrap();

    let settings = read_json_file(&settings_path).unwrap();
    let stop_entries = settings["hooks"]["Stop"].as_array().unwrap();
    assert_eq!(stop_entries.len(), 2);
    assert!(json_contains_command(&settings, STOP_HOOK_SCRIPT));
    assert!(json_contains_command(&settings, POST_TOOL_USE_HOOK_SCRIPT));
}

#[test]
fn merged_claude_settings_errors_when_existing_lead_pending_hook_conflicts() {
    let dir = tempdir().unwrap();
    let settings_path = dir.path().join(".claude/settings.json");
    fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
    fs::write(
            &settings_path,
            r#"{"hooks":{"PostToolUse":[{"hooks":[{"type":"command","command":"node .agent-teams/scripts/hooks/lead-pending-mid-turn.js"}]}]}}"#,
        )
        .unwrap();

    let err = merged_claude_settings_json(&settings_path)
        .unwrap_err()
        .to_string();

    assert!(err.contains(".claude/settings.json"), "got: {err}");
    assert!(err.contains("Team Mode lead-pending hooks"), "got: {err}");
    assert!(err.contains("merge manually"), "got: {err}");
}

#[test]
fn init_errors_when_claude_settings_already_has_lead_pending_hook() {
    let dir = tempdir().unwrap();
    let settings_path = dir.path().join(".claude/settings.json");
    fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
    fs::write(
            &settings_path,
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"node .agent-teams/scripts/hooks/lead-pending-async-wake.js"}]}]}}"#,
        )
        .unwrap();

    let err = merged_claude_settings_json(&settings_path)
        .unwrap_err()
        .to_string();

    assert!(err.contains(".claude/settings.json"), "got: {err}");
    assert!(err.contains("Team Mode lead-pending hooks"), "got: {err}");
    assert!(err.contains("merge manually"), "got: {err}");
}

#[test]
fn install_global_empty_home_writes_expected_config() {
    let home = tempdir().unwrap();

    let warning = install_global_at(home.path()).unwrap();
    assert!(warning.is_none());

    let mcp = read_json_file(&home.path().join(".claude.json")).unwrap();
    assert_eq!(
        mcp["mcpServers"]["team-mode"]["command"],
        "team_mode_service"
    );
    assert_eq!(
        mcp["mcpServers"]["team-mode"]["args"],
        json!(["relay", "--leader-client", "claude"])
    );

    let settings = read_json_file(&home.path().join(".claude/settings.json")).unwrap();
    assert_eq!(
        settings["hooks"]["Stop"][0]["hooks"][0]["command"],
        "team_mode_service hook async-wake --leader-client claude"
    );
    assert_eq!(
        settings["hooks"]["PostToolUse"][0]["hooks"][0]["command"],
        "team_mode_service hook mid-turn --leader-client claude"
    );
    let codex_config = fs::read_to_string(home.path().join(".codex/config.toml")).unwrap();
    assert!(codex_config.contains("args = [\"relay\", \"--leader-client\", \"codex\"]"));
    assert!(codex_config.contains("\"TEAM_MODE_MEMBER\""));
    let codex_hooks = read_json_file(&home.path().join(".codex/hooks.json")).unwrap();
    assert!(json_contains_command(
        &codex_hooks,
        "hook async-wake --leader-client codex"
    ));
    assert!(json_contains_command(
        &codex_hooks,
        "hook mid-turn --leader-client codex"
    ));
    assert!(json_contains_command(
        &codex_hooks,
        "hook utf8-guard --leader-client codex"
    ));
}

#[test]
fn install_global_migrates_known_legacy_codex_team_mode_section() {
    let home = tempdir().unwrap();
    let config_path = home.path().join(".codex/config.toml");
    fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    fs::write(
        &config_path,
        "model = \"gpt-5\"\n\n[mcp_servers.team-mode]\ntype = \"stdio\"\ncommand = 'E:\\\\old\\\\team_mode_mcp.exe'\nenv_vars = [\"TEAM_MODE_TEAM\"]\n\n[features]\nfoo = true\n",
    )
    .unwrap();

    install_global_at(home.path()).unwrap();

    let config = fs::read_to_string(config_path).unwrap();
    assert!(!config.contains("team_mode_mcp.exe"));
    assert!(config.contains(CODEX_CONFIG_BEGIN));
    assert!(config.contains("command = \"team_mode_service\""));
    assert!(config.contains("model = \"gpt-5\""));
    assert!(config.contains("[features]\nfoo = true"));
}

#[test]
fn install_global_rejects_custom_unmanaged_codex_team_mode_section() {
    let home = tempdir().unwrap();
    let config_path = home.path().join(".codex/config.toml");
    fs::create_dir_all(config_path.parent().unwrap()).unwrap();
    fs::write(
        &config_path,
        "[mcp_servers.team-mode]\ncommand = \"my-custom-wrapper\"\n",
    )
    .unwrap();

    let error = install_global_at(home.path()).unwrap_err().to_string();
    assert!(error.contains("custom mcp_servers.team-mode"));
    assert!(
        fs::read_to_string(config_path)
            .unwrap()
            .contains("my-custom-wrapper")
    );
}

#[test]
fn install_global_merges_existing_user_config_and_uninstall_restores_it() {
    let home = tempdir().unwrap();
    let mcp_path = home.path().join(".claude.json");
    let settings_path = home.path().join(".claude/settings.json");
    fs::write(
        &mcp_path,
        r#"{"mcpServers":{"other":{"command":"x"}},"extra":"keep-me"}"#,
    )
    .unwrap();
    fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
    fs::write(
            &settings_path,
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"echo existing"}]}]},"extra":"keep-me"}"#,
        )
        .unwrap();
    let original_mcp = read_json_file(&mcp_path).unwrap();
    let original_settings = read_json_file(&settings_path).unwrap();

    let warning = install_global_at(home.path()).unwrap();
    assert!(warning.is_none());
    let installed_mcp = read_json_file(&mcp_path).unwrap();
    assert_eq!(installed_mcp["mcpServers"]["other"]["command"], "x");
    assert_eq!(installed_mcp["extra"], json!("keep-me"));
    assert_eq!(
        installed_mcp["mcpServers"]["team-mode"]["command"],
        "team_mode_service"
    );
    assert_eq!(
        installed_mcp["mcpServers"]["team-mode"]["args"],
        json!(["relay", "--leader-client", "claude"])
    );
    let installed_settings = read_json_file(&settings_path).unwrap();
    assert!(json_contains_command(&installed_settings, "echo existing"));
    assert!(json_contains_command(
        &installed_settings,
        "team_mode_service hook async-wake"
    ));
    assert!(json_contains_command(
        &installed_settings,
        "team_mode_service hook mid-turn"
    ));
    assert_eq!(installed_settings["extra"], json!("keep-me"));

    uninstall_global_at(home.path()).unwrap();
    let restored_mcp = read_json_file(&mcp_path).unwrap();
    let restored_settings = read_json_file(&settings_path).unwrap();
    assert_eq!(restored_mcp, original_mcp);
    assert_eq!(restored_settings, original_settings);
}

#[test]
fn install_global_clean_home_round_trip_leaves_no_shells() {
    let home = tempdir().unwrap();

    let warning = install_global_at(home.path()).unwrap();
    assert!(warning.is_none());
    uninstall_global_at(home.path()).unwrap();

    assert!(!home.path().join(".claude.json").exists());
    assert!(!home.path().join(".claude/settings.json").exists());
    assert!(!home.path().join(".claude").exists());
}

#[test]
fn install_global_errors_when_user_mcp_team_mode_entry_differs() {
    // If user's ~/.claude.json has a `team-mode` entry with a different value
    // than what install-global would write, refuse to clobber.
    let home = tempdir().unwrap();
    let mcp_path = home.path().join(".claude.json");
    fs::write(
        &mcp_path,
        r#"{"mcpServers":{"team-mode":{"command":"some_other_binary","args":["relay"]}}}"#,
    )
    .unwrap();
    let settings_path = home.path().join(".claude/settings.json");
    fs::create_dir_all(settings_path.parent().unwrap()).unwrap();
    fs::write(&settings_path, "{}").unwrap();

    let err = install_global_at(home.path()).unwrap_err().to_string();

    assert!(err.contains(".claude.json"), "got: {err}");
    assert!(err.contains("mcpServers.team-mode"), "got: {err}");
    assert!(err.contains("different config"), "got: {err}");
}

#[test]
fn install_global_is_idempotent_when_already_installed() {
    // Re-running install-global on an already-installed home succeeds as a no-op
    // and leaves the files byte-identical (no spurious rewrites).
    let home = tempdir().unwrap();

    install_global_at(home.path()).unwrap();
    let mcp_after_first = fs::read_to_string(home.path().join(".claude.json")).unwrap();
    let settings_after_first =
        fs::read_to_string(home.path().join(".claude/settings.json")).unwrap();

    // Second invocation must not error and must not change file contents.
    let warning = install_global_at(home.path()).unwrap();
    assert!(warning.is_none());
    let mcp_after_second = fs::read_to_string(home.path().join(".claude.json")).unwrap();
    let settings_after_second =
        fs::read_to_string(home.path().join(".claude/settings.json")).unwrap();
    assert_eq!(mcp_after_first, mcp_after_second);
    assert_eq!(settings_after_first, settings_after_second);
}

#[test]
fn install_global_repairs_partial_install_when_hook_was_removed() {
    // Real-world scenario: user ran install-global once (mcp + hooks both written).
    // Later something cleared `~/.claude/settings.json` hooks. Re-running
    // install-global must add the missing hook without erroring on the
    // already-present mcp entry.
    let home = tempdir().unwrap();
    install_global_at(home.path()).unwrap();
    // Simulate hook loss while mcp entry remains.
    fs::write(
        home.path().join(".claude/settings.json"),
        r#"{"effortLevel":"high"}"#,
    )
    .unwrap();

    let warning = install_global_at(home.path()).unwrap();
    assert!(warning.is_none());

    let settings = read_json_file(&home.path().join(".claude/settings.json")).unwrap();
    // Pre-existing user fields must survive.
    assert_eq!(settings["effortLevel"], "high");
    // Hooks must be re-added.
    assert!(json_contains_command(
        &settings,
        "team_mode_service hook async-wake"
    ));
    assert!(json_contains_command(
        &settings,
        "team_mode_service hook mid-turn"
    ));
}

#[test]
fn install_global_warns_about_legacy_v2_project_hooks_without_touching_other_projects() {
    let home = tempdir().unwrap();
    let legacy_project = home.path().join("legacy-project");
    let empty_project = home.path().join("empty-project");
    let v3_project = home.path().join("v3-project");
    let mut projects = Map::new();
    projects.insert(legacy_project.display().to_string(), json!({}));
    projects.insert(empty_project.display().to_string(), json!({}));
    projects.insert(v3_project.display().to_string(), json!({}));

    fs::create_dir_all(legacy_project.join(".claude")).unwrap();
    fs::write(
            legacy_project.join(".claude/settings.json"),
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"node scripts/hooks/lead-pending-async-wake.js"}]}],"PostToolUse":[{"hooks":[{"type":"command","command":"node scripts/hooks/lead-pending-mid-turn.js"}]}]}}"#,
        )
        .unwrap();
    fs::create_dir_all(empty_project.join(".claude")).unwrap();
    fs::write(
        empty_project.join(".claude/settings.json"),
        r#"{"theme":"dark"}"#,
    )
    .unwrap();
    fs::create_dir_all(v3_project.join(".claude")).unwrap();
    fs::write(
            v3_project.join(".claude/settings.json"),
            r#"{"hooks":{"Stop":[{"hooks":[{"type":"command","command":"team_mode_service hook async-wake","asyncRewake":true,"timeout":7200}]}],"PostToolUse":[{"hooks":[{"type":"command","command":"team_mode_service hook mid-turn"}]}]}}"#,
        )
        .unwrap();
    fs::write(
        home.path().join(".claude.json"),
        serde_json::to_string_pretty(&json!({
            "projects": projects,
            "mcpServers": {}
        }))
        .unwrap(),
    )
    .unwrap();

    let warnings = collect_legacy_v2_hook_warnings(home.path()).unwrap();
    assert_eq!(warnings.len(), 1);
    assert_eq!(
        warnings[0].project_settings_path,
        legacy_project.join(".claude/settings.json")
    );
    assert_eq!(
        warnings[0].stop_commands,
        vec!["node scripts/hooks/lead-pending-async-wake.js".to_string()]
    );
    assert_eq!(
        warnings[0].post_tool_use_commands,
        vec!["node scripts/hooks/lead-pending-mid-turn.js".to_string()]
    );

    let warning = legacy_v2_hook_warning_section(home.path())
        .unwrap()
        .unwrap();
    let warning = warning.replace('\\', "/");
    assert!(warning.contains("⚠ Found legacy v2 hooks in 1 project(s)"));
    assert!(warning.contains("legacy-project/.claude/settings.json"));
    assert!(warning.contains("Stop hook: node scripts/hooks/lead-pending-async-wake.js"));
    assert!(warning.contains("PostToolUse hook: node scripts/hooks/lead-pending-mid-turn.js"));
    assert!(warning.contains("Replace those `command` strings with:"));
    assert!(warning.contains("team_mode_service hook async-wake"));
    assert!(warning.contains("team_mode_service hook mid-turn"));
    assert!(!warning.contains("empty-project/.claude/settings.json"));
    assert!(!warning.contains("v3-project/.claude/settings.json"));
}

#[test]
fn install_global_warns_only_when_claude_projects_are_present() {
    let home = tempdir().unwrap();

    let warning = install_global_at(home.path()).unwrap();

    assert!(warning.is_none());
    let mcp = read_json_file(&home.path().join(".claude.json")).unwrap();
    assert!(mcp.get("projects").is_none());
}

#[test]
fn install_global_writes_skill_to_user_skills_dir() {
    let home = tempdir().unwrap();

    install_global_at(home.path()).unwrap();

    let skill_root = home
        .path()
        .join(".claude")
        .join("skills")
        .join("agent-teams-mcp-setup");
    let skill_md = skill_root.join("SKILL.md");
    assert!(skill_md.exists(), "SKILL.md not written: {skill_md:?}");

    let on_disk = fs::read_to_string(&skill_md).unwrap();
    assert!(
        on_disk.contains("name: agent-teams-mcp-setup"),
        "SKILL.md frontmatter missing"
    );
    assert!(
        on_disk.contains("硬前置依赖"),
        "SKILL.md missing hard-dependency block — embedded skill bytes appear stale"
    );

    // references/ subtree must also land
    let onboarding = skill_root.join("references").join("onboarding.md");
    assert!(
        onboarding.exists(),
        "references/onboarding.md not written: {onboarding:?}"
    );
}

#[test]
fn install_global_skill_install_is_idempotent() {
    let home = tempdir().unwrap();
    install_global_at(home.path()).unwrap();
    let skill_md = home
        .path()
        .join(".claude/skills/agent-teams-mcp-setup/SKILL.md");
    let bytes_first = fs::read(&skill_md).unwrap();

    install_global_at(home.path()).unwrap();
    let bytes_second = fs::read(&skill_md).unwrap();

    assert_eq!(
        bytes_first, bytes_second,
        "skill file rewritten on second install"
    );
}

#[test]
fn install_global_skill_errors_when_user_modified_file_conflicts() {
    let home = tempdir().unwrap();
    let skill_md = home
        .path()
        .join(".claude/skills/agent-teams-mcp-setup/SKILL.md");
    fs::create_dir_all(skill_md.parent().unwrap()).unwrap();
    fs::write(&skill_md, "user-modified skill body, do not clobber").unwrap();

    let err = install_global_at(home.path()).unwrap_err().to_string();

    assert!(
        err.contains("agent-teams-mcp-setup"),
        "error should name the skill: {err}"
    );
    assert!(
        err.contains("Refusing to overwrite"),
        "error should refuse overwrite: {err}"
    );
    let after = fs::read_to_string(&skill_md).unwrap();
    assert_eq!(after, "user-modified skill body, do not clobber");
}

#[test]
fn uninstall_global_removes_skill_when_unmodified() {
    let home = tempdir().unwrap();
    install_global_at(home.path()).unwrap();
    let skill_root = home.path().join(".claude/skills/agent-teams-mcp-setup");
    assert!(skill_root.exists());

    uninstall_global_at(home.path()).unwrap();

    assert!(
        !skill_root.exists(),
        "skill dir should be gone after uninstall when files are unchanged"
    );
    // .claude/skills/ should also be pruned (no other skills installed in this temp home)
    assert!(
        !home.path().join(".claude/skills").exists(),
        "empty .claude/skills/ should be pruned"
    );
}

#[test]
fn uninstall_global_preserves_user_modified_skill_files() {
    let home = tempdir().unwrap();
    install_global_at(home.path()).unwrap();
    let skill_md = home
        .path()
        .join(".claude/skills/agent-teams-mcp-setup/SKILL.md");
    fs::write(&skill_md, "i edited this after install").unwrap();

    uninstall_global_at(home.path()).unwrap();

    // Modified SKILL.md must still be on disk; its dir must therefore survive.
    assert_eq!(
        fs::read_to_string(&skill_md).unwrap(),
        "i edited this after install"
    );
    // Sibling untouched files (references/onboarding.md etc.) should be cleaned
    // because they still match the embedded source.
    assert!(
        !home
            .path()
            .join(".claude/skills/agent-teams-mcp-setup/references/onboarding.md")
            .exists(),
        "unmodified sibling files should be removed even when SKILL.md kept"
    );
}
