use serde_json::{Value, json};

const DEFAULT_SERVICE_BASE_URL: &str = "http://127.0.0.1:8786";

#[derive(Debug, Clone)]
pub(super) struct TeamWebStatus {
    enabled: bool,
    url: Option<String>,
    opened: bool,
    error: Option<String>,
}

impl TeamWebStatus {
    fn disabled(reason: impl Into<String>) -> Self {
        Self {
            enabled: false,
            url: None,
            opened: false,
            error: Some(reason.into()),
        }
    }

    pub(super) fn to_json(&self) -> Value {
        json!({
            "enabled": self.enabled,
            "url": self.url,
            "opened": self.opened,
            "error": self.error,
        })
    }
}

pub(super) fn open_team_web_ui(base_dir: &std::path::Path, team_id: &str) -> TeamWebStatus {
    if let Some(reason) = web_auto_open_disabled_reason() {
        return TeamWebStatus::disabled(reason);
    }

    let base_url = match ensure_team_web_server(base_dir) {
        Ok(url) => url,
        Err(err) => {
            return TeamWebStatus {
                enabled: true,
                url: None,
                opened: false,
                error: Some(err),
            };
        }
    };
    let _ = base_dir;
    let url = format!("{base_url}/teams/{team_id}#team={team_id}");

    match open_url_in_browser(&url) {
        Ok(()) => TeamWebStatus {
            enabled: true,
            url: Some(url),
            opened: true,
            error: None,
        },
        Err(err) => TeamWebStatus {
            enabled: true,
            url: Some(url),
            opened: false,
            error: Some(err),
        },
    }
}

fn web_auto_open_disabled_reason() -> Option<String> {
    match std::env::var("TEAM_MODE_WEB_AUTO_OPEN") {
        Ok(value) if matches!(value.as_str(), "0" | "false" | "FALSE" | "off" | "OFF") => {
            return Some("TEAM_MODE_WEB_AUTO_OPEN disabled".into());
        }
        _ => {}
    }

    if std::env::var_os("CI").is_some() || looks_like_cargo_test_process() {
        return Some("disabled in test/CI process".into());
    }

    None
}

fn looks_like_cargo_test_process() -> bool {
    let Ok(exe) = std::env::current_exe() else {
        return false;
    };
    let in_deps_dir = exe
        .parent()
        .and_then(|parent| parent.file_name())
        .and_then(|name| name.to_str())
        == Some("deps");
    let has_cargo_test_hash = exe
        .file_stem()
        .and_then(|name| name.to_str())
        .map(|name| name.rsplit_once('-').is_some())
        .unwrap_or(false);
    in_deps_dir && has_cargo_test_hash
}

/// Return the web base URL served by the same listener as MCP. This function
/// no longer binds a socket and never scans for an alternate port.
pub fn ensure_team_web_server_public(
    base_dir: &std::path::Path,
) -> std::result::Result<String, String> {
    ensure_team_web_server(base_dir)
}

fn ensure_team_web_server(base_dir: &std::path::Path) -> std::result::Result<String, String> {
    let _ = base_dir;
    let mcp_url = std::env::var("TEAM_MODE_HTTP_MCP_URL")
        .unwrap_or_else(|_| format!("{DEFAULT_SERVICE_BASE_URL}/mcp"));
    let base_url = mcp_url
        .trim_end_matches('/')
        .strip_suffix("/mcp")
        .unwrap_or(mcp_url.trim_end_matches('/'));
    if !base_url.starts_with("http://127.0.0.1:") {
        return Err(format!(
            "refusing non-loopback Team Mode Web URL '{base_url}'"
        ));
    }
    Ok(base_url.to_string())
}

fn open_url_in_browser(url: &str) -> std::result::Result<(), String> {
    #[cfg(target_os = "windows")]
    let mut command = {
        let mut command = std::process::Command::new("cmd");
        command.args(["/C", "start", "", url]);
        command
    };

    #[cfg(target_os = "macos")]
    let mut command = {
        let mut command = std::process::Command::new("open");
        command.arg(url);
        command
    };

    #[cfg(all(unix, not(target_os = "macos")))]
    let mut command = {
        let mut command = std::process::Command::new("xdg-open");
        command.arg(url);
        command
    };

    command
        .spawn()
        .map(|_| ())
        .map_err(|err| format!("failed to open browser: {err}"))
}
