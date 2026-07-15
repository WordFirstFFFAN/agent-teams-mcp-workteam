use std::fs;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::team_mode::data_dir;
use crate::team_mode::storage::TeamStore;
use crate::util::atomic_write::atomic_write_json;
use crate::util::file_lock::FileLock;

const REGISTRY_VERSION: u32 = 1;

#[derive(Debug, Clone)]
pub struct TeamRegistry {
    root: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TeamRegistryEntry {
    pub team_id: String,
    pub data_dir: PathBuf,
    pub project_root: PathBuf,
    pub display_name: String,
    pub registry_generation: u64,
    pub last_seen_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
struct TeamRegistryFile {
    version: u32,
    generation: u64,
    #[serde(default)]
    teams: Vec<TeamRegistryEntry>,
}

impl Default for TeamRegistryFile {
    fn default() -> Self {
        Self {
            version: REGISTRY_VERSION,
            generation: 0,
            teams: Vec::new(),
        }
    }
}

impl TeamRegistry {
    pub fn new(root: impl Into<PathBuf>) -> Self {
        Self { root: root.into() }
    }

    pub fn global() -> Result<Self> {
        if let Some(root) = std::env::var_os("TEAM_MODE_HOME") {
            return Ok(Self::new(root));
        }
        let home = dirs::home_dir()
            .ok_or_else(|| Error::Other("could not resolve Team Mode home".into()))?;
        Ok(Self::new(home.join(".team-mode")))
    }

    pub fn path(&self) -> PathBuf {
        self.root.join("registry").join("teams.json")
    }

    fn lock_path(&self) -> PathBuf {
        self.root.join("registry").join("teams.lock")
    }

    pub fn register_project(&self, project_root: &Path) -> Result<Vec<TeamRegistryEntry>> {
        let base_dir = data_dir::base_dir_for_project_root(project_root);
        if !base_dir.is_dir() {
            return Ok(Vec::new());
        }
        let teams = TeamStore::new(base_dir.clone()).list()?;
        let mut registered = Vec::with_capacity(teams.len());
        for team in teams {
            registered.push(self.register_team(&team.id, &team.name, &base_dir, project_root)?);
        }
        Ok(registered)
    }

    pub fn register_team(
        &self,
        team_id: &str,
        display_name: &str,
        base_dir: &Path,
        project_root: &Path,
    ) -> Result<TeamRegistryEntry> {
        if let Some(parent) = self.lock_path().parent() {
            fs::create_dir_all(parent)?;
        }
        let _lock = FileLock::acquire(&self.lock_path())?;
        let mut file = self.read_unlocked()?;
        let data_dir = data_dir::team_dir(base_dir, team_id);
        let now = Utc::now();
        let entry = if let Some(existing) =
            file.teams.iter_mut().find(|entry| entry.team_id == team_id)
        {
            if !same_path(&existing.data_dir, &data_dir)
                && existing.data_dir.exists()
                && data_dir.exists()
            {
                return Err(Error::Other(format!(
                    "duplicate teamId '{team_id}' is active at both '{}' and '{}'; choose the authoritative copy before continuing",
                    existing.data_dir.display(),
                    data_dir.display()
                )));
            }
            if !same_path(&existing.data_dir, &data_dir)
                || !same_path(&existing.project_root, project_root)
                || existing.display_name != display_name
            {
                existing.registry_generation = existing.registry_generation.saturating_add(1);
            }
            existing.data_dir = data_dir;
            existing.project_root = project_root.to_path_buf();
            existing.display_name = display_name.to_string();
            existing.last_seen_at = now;
            existing.clone()
        } else {
            let entry = TeamRegistryEntry {
                team_id: team_id.to_string(),
                data_dir,
                project_root: project_root.to_path_buf(),
                display_name: display_name.to_string(),
                registry_generation: 1,
                last_seen_at: now,
            };
            file.teams.push(entry.clone());
            entry
        };
        file.generation = file.generation.saturating_add(1);
        self.write_unlocked(&file)?;
        Ok(entry)
    }

    pub fn resolve(&self, team_id: &str) -> Result<Option<TeamRegistryEntry>> {
        Ok(self
            .read_unlocked()?
            .teams
            .into_iter()
            .find(|entry| entry.team_id == team_id))
    }

    pub fn assert_team_id_available(&self, team_id: &str, project_root: &Path) -> Result<()> {
        let Some(existing) = self.resolve(team_id)? else {
            return Ok(());
        };
        if same_path(&existing.project_root, project_root) || !existing.data_dir.exists() {
            return Ok(());
        }
        Err(Error::Other(format!(
            "teamId '{team_id}' already belongs to '{}' and cannot be recreated in '{}'",
            existing.project_root.display(),
            project_root.display()
        )))
    }

    pub fn list(&self) -> Result<Vec<TeamRegistryEntry>> {
        Ok(self.read_unlocked()?.teams)
    }

    fn read_unlocked(&self) -> Result<TeamRegistryFile> {
        let path = self.path();
        if !path.exists() {
            return Ok(TeamRegistryFile::default());
        }
        let mut file: TeamRegistryFile = serde_json::from_slice(&fs::read(path)?)?;
        if file.version == 0 {
            file.version = REGISTRY_VERSION;
        }
        Ok(file)
    }

    fn write_unlocked(&self, file: &TeamRegistryFile) -> Result<()> {
        atomic_write_json(&self.path(), file)
    }
}

fn same_path(left: &Path, right: &Path) -> bool {
    fn normalized(path: &Path) -> String {
        path.to_string_lossy().replace('/', "\\").to_lowercase()
    }
    normalized(left) == normalized(right)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::team_mode::domain::{LeaderClient, Team, TeamStatus};
    use tempfile::tempdir;

    fn write_team(project: &Path, id: &str) {
        let base = data_dir::base_dir_for_project_root(project);
        let now = Utc::now();
        TeamStore::new(base)
            .save(&Team {
                id: id.into(),
                name: id.into(),
                description: None,
                cwd: Some(project.display().to_string()),
                status: TeamStatus::Active,
                lead_member_id: Some("lead".into()),
                leader_client: LeaderClient::Codex,
                leader_pid: None,
                leader_session_id: Some("session".into()),
                leader_binding_generation: 1,
                owner_cc_pid: None,
                created_at: now,
                updated_at: now,
            })
            .unwrap();
    }

    #[test]
    fn team_id_resolves_after_project_move() {
        let dir = tempdir().unwrap();
        let registry = TeamRegistry::new(dir.path().join("home"));
        let old_project = dir.path().join("old");
        let new_project = dir.path().join("new");
        fs::create_dir_all(&old_project).unwrap();
        write_team(&old_project, "demo");
        registry.register_project(&old_project).unwrap();
        fs::rename(&old_project, &new_project).unwrap();
        registry.register_project(&new_project).unwrap();

        let entry = registry.resolve("demo").unwrap().unwrap();
        assert_eq!(entry.project_root, new_project);
    }

    #[test]
    fn duplicate_live_team_id_is_rejected() {
        let dir = tempdir().unwrap();
        let registry = TeamRegistry::new(dir.path().join("home"));
        let first = dir.path().join("first");
        let second = dir.path().join("second");
        fs::create_dir_all(&first).unwrap();
        fs::create_dir_all(&second).unwrap();
        write_team(&first, "demo");
        write_team(&second, "demo");
        registry.register_project(&first).unwrap();

        let error = registry.register_project(&second).unwrap_err();
        assert!(error.to_string().contains("duplicate teamId 'demo'"));
    }
}
