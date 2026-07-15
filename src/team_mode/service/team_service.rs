use std::path::PathBuf;

use chrono::Utc;
use uuid::Uuid;

use crate::error::{Error, Result};
use crate::team_mode::domain::{LeaderClient, Team, TeamStatus};
use crate::team_mode::storage::{TeamDeleteMode, TeamStore};
use crate::util::validate_name;

#[derive(Debug, Clone)]
pub struct CreateTeamRequest {
    pub id: Option<String>,
    pub name: String,
    pub description: Option<String>,
    pub cwd: Option<String>,
    pub lead_member_id: Option<String>,
    /// Deprecated request name retained for source compatibility. It carries
    /// the normalized leader PID for Claude and Codex callers.
    pub owner_cc_pid: Option<u32>,
    pub overwrite: bool,
}

#[derive(Debug, Clone)]
pub struct CreateTeamOutcome {
    pub team: Team,
    pub revived: bool,
    pub leader_reconnected: bool,
    pub restored_from: Option<PathBuf>,
    pub discarded_teams: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct DeleteTeamOutcome {
    pub archived: bool,
    pub deleted: bool,
}

#[derive(Debug, Clone)]
pub struct TeamService {
    team_store: TeamStore,
}

impl TeamService {
    pub fn new(team_store: TeamStore) -> Self {
        Self { team_store }
    }

    pub fn create(&self, request: CreateTeamRequest) -> Result<Team> {
        Ok(self.create_with_outcome(request)?.team)
    }

    pub fn create_with_outcome(&self, request: CreateTeamRequest) -> Result<CreateTeamOutcome> {
        let client = legacy_request_client(&request);
        self.create_with_leader_outcome(request, client, None)
    }

    pub fn create_with_leader_outcome(
        &self,
        request: CreateTeamRequest,
        leader_client: LeaderClient,
        leader_session_id: Option<String>,
    ) -> Result<CreateTeamOutcome> {
        self.create_with_outcome_impl(request, leader_client, leader_session_id, None::<fn()>)
    }

    #[cfg(test)]
    pub(crate) fn create_with_outcome_with_hook<F>(
        &self,
        request: CreateTeamRequest,
        overwrite_hook: F,
    ) -> Result<CreateTeamOutcome>
    where
        F: FnOnce(),
    {
        let client = legacy_request_client(&request);
        self.create_with_outcome_impl(request, client, None, Some(overwrite_hook))
    }

    fn create_with_outcome_impl<F>(
        &self,
        request: CreateTeamRequest,
        leader_client: LeaderClient,
        leader_session_id: Option<String>,
        overwrite_hook: Option<F>,
    ) -> Result<CreateTeamOutcome>
    where
        F: FnOnce(),
    {
        if request.name.trim().is_empty() {
            return Err(Error::InvalidName {
                name: request.name,
                reason: "name cannot be empty".into(),
            });
        }

        let request_id = request.id.as_deref();
        if let Some(id) = request_id {
            validate_name(id)?;
        }

        if request.overwrite {
            let request_id = request.id.clone();
            let request_name = request.name.clone();
            let request_description = request.description.clone();
            let request_cwd = request.cwd.clone();
            let request_lead_member_id = request.lead_member_id.clone();
            let request_owner_cc_pid = request.owner_cc_pid;
            let request_leader_session_id = leader_session_id.clone();
            return self.team_store.with_teams_lock(|store| {
                let existing = store.list_unlocked()?;
                let mut discarded_teams = Vec::new();
                for team in &existing {
                    store.delete_unlocked(&team.id, TeamDeleteMode::Permanent)?;
                    discarded_teams.push(team.id.clone());
                }
                if let Some(hook) = overwrite_hook {
                    hook();
                }
                let team_id = match request_id.clone() {
                    Some(id) => id,
                    None => loop {
                        let candidate = Uuid::new_v4().to_string();
                        if !existing.iter().any(|team| team.id == candidate) {
                            break candidate;
                        }
                    },
                };
                let now = Utc::now();
                let leader_binding_generation = u64::from(
                    request_leader_session_id.is_some() || request_owner_cc_pid.is_some(),
                );
                let team = Team {
                    id: team_id,
                    name: request_name,
                    description: request_description,
                    cwd: request_cwd,
                    status: TeamStatus::Active,
                    lead_member_id: request_lead_member_id,
                    leader_client,
                    leader_pid: request_owner_cc_pid,
                    leader_session_id: request_leader_session_id,
                    leader_binding_generation,
                    owner_cc_pid: request_owner_cc_pid,
                    created_at: now,
                    updated_at: now,
                };
                store.save_unlocked(&team)?;
                Ok(CreateTeamOutcome {
                    team,
                    revived: false,
                    leader_reconnected: false,
                    restored_from: None,
                    discarded_teams,
                })
            });
        }

        let existing = self.team_store.list()?;
        let discarded_teams = Vec::new();

        let same_name = existing.iter().find(|team| team.name == request.name);
        let same_id = request_id.and_then(|id| existing.iter().find(|team| team.id == id));

        if let Some(team) = same_name {
            let id_matches = request_id.map(|id| id == team.id).unwrap_or(true);
            if id_matches && team.status == TeamStatus::Active {
                let same_session_reconnect = team
                    .same_leader_session(leader_client, leader_session_id.as_deref())
                    && team.leader_pid != request.owner_cc_pid;
                let legacy_session_upgrade = team.leader_session_id.is_none()
                    && leader_session_id.is_some()
                    && team.leader_client == leader_client
                    && team.leader_pid == request.owner_cc_pid;
                let leader_reconnected = same_session_reconnect || legacy_session_upgrade;
                let team = self.rebind_existing_active_team(
                    team.clone(),
                    leader_client,
                    request.owner_cc_pid,
                    leader_session_id.clone(),
                )?;
                return Ok(CreateTeamOutcome {
                    team,
                    revived: false,
                    leader_reconnected,
                    restored_from: None,
                    discarded_teams,
                });
            }
            if id_matches && team.status == TeamStatus::Archived {
                let team = self.revive_archived_team(
                    team.clone(),
                    &request,
                    leader_client,
                    leader_session_id.clone(),
                )?;
                let restored_from = self.team_store.team_dir(&team.id);
                return Ok(CreateTeamOutcome {
                    team,
                    revived: true,
                    leader_reconnected: false,
                    restored_from: Some(restored_from),
                    discarded_teams,
                });
            }
            return Err(Error::TeamAlreadyExists {
                name: request.name.clone(),
            });
        }

        if let Some(team) = same_id {
            if team.name != request.name {
                return Err(Error::TeamAlreadyExists {
                    name: request.name.clone(),
                });
            }
            return Err(Error::Other(format!(
                "this project already has team '{}' (status={}). Pass overwrite=true to discard and create '{}', or call team_create({{name:'{}'}}) to revive.",
                team.name,
                team.status.as_str(),
                request.name,
                team.name
            )));
        }

        // Per-CC-per-project ownership cap: a single CC instance can own at
        // most one active team in a given project. Without this, a CC that
        // calls team_create twice with different names ends up owning two
        // active teams, which makes /lead-pending/my-teams ambiguous and
        // leaves Stop hook routing nondeterministic. The limit is keyed on
        // owner_cc_pid, so a CC restart (new PID) starts fresh; if the old
        // team's owner is dead, lead-watchdog archives it within 15s and the
        // check below stops matching.
        if let Some(owner_pid) = request.owner_cc_pid {
            if let Some(existing_team) = existing.iter().find(|t| {
                t.status == TeamStatus::Active
                    && t.name != request.name
                    && t.leader_pid == Some(owner_pid)
            }) {
                return Err(Error::Other(format!(
                    "your CC (pid={}) already owns active team '{}' in this project. \
                     A single CC may own only one active team per project — \
                     archive or delete '{}' first (e.g. team_delete({{name:'{}'}})), \
                     or pass overwrite=true to wipe everything.",
                    owner_pid, existing_team.name, existing_team.name, existing_team.name
                )));
            }
        }

        let team_id = match request.id {
            Some(id) => id,
            None => loop {
                let candidate = Uuid::new_v4().to_string();
                if !existing.iter().any(|team| team.id == candidate) {
                    break candidate;
                }
            },
        };

        let now = Utc::now();
        let leader_binding_generation =
            u64::from(leader_session_id.is_some() || request.owner_cc_pid.is_some());
        let team = Team {
            id: team_id,
            name: request.name,
            description: request.description,
            cwd: request.cwd,
            status: TeamStatus::Active,
            lead_member_id: request.lead_member_id,
            leader_client,
            leader_pid: request.owner_cc_pid,
            leader_session_id,
            leader_binding_generation,
            owner_cc_pid: request.owner_cc_pid,
            created_at: now,
            updated_at: now,
        };

        self.team_store.save(&team)?;
        Ok(CreateTeamOutcome {
            team,
            revived: false,
            leader_reconnected: false,
            restored_from: None,
            discarded_teams,
        })
    }

    fn rebind_existing_active_team(
        &self,
        mut team: Team,
        leader_client: LeaderClient,
        leader_pid: Option<u32>,
        leader_session_id: Option<String>,
    ) -> Result<Team> {
        let Some(leader_pid) = leader_pid else {
            return Ok(team);
        };
        let same_session = team.same_leader_session(leader_client, leader_session_id.as_deref());
        let legacy_pid_match = team.leader_session_id.is_none()
            && team.leader_client == leader_client
            && team.leader_pid == Some(leader_pid);
        if same_session || legacy_pid_match {
            if team.leader_client != leader_client
                || team.leader_session_id != leader_session_id
                || team.leader_pid != Some(leader_pid)
            {
                if legacy_pid_match && leader_session_id.is_some() {
                    team.leader_binding_generation =
                        team.leader_binding_generation.saturating_add(1);
                }
                team.set_leader(leader_client, Some(leader_pid), leader_session_id);
                team.updated_at = Utc::now();
                self.team_store.save(&team)?;
            }
            return Ok(team);
        }
        if let Some(existing_owner) = team.leader_pid {
            if leader_pid_is_alive(existing_owner, team.leader_client) {
                return Err(Error::Other(format!(
                    "team '{}' is owned by another live lead PID {existing_owner}",
                    team.name
                )));
            }
        }

        Err(Error::Other(format!(
            "team '{}' is dormant and bound to a different leader session; use team_adopt with expected_generation={} to take control",
            team.name, team.leader_binding_generation
        )))
    }

    pub fn adopt(
        &self,
        team_id: &str,
        expected_generation: u64,
        leader_client: LeaderClient,
        leader_pid: Option<u32>,
        leader_session_id: Option<String>,
    ) -> Result<Team> {
        let Some(mut team) = self.team_store.get(team_id)? else {
            return Err(Error::TeamNotFound {
                name: team_id.to_string(),
            });
        };
        if team.status != TeamStatus::Active {
            return Err(Error::Other(format!(
                "team '{}' is archived and cannot be adopted",
                team.name
            )));
        }
        if team.leader_binding_generation != expected_generation {
            return Err(Error::Other(format!(
                "team '{}' binding changed: expected generation {}, current generation {}",
                team.name, expected_generation, team.leader_binding_generation
            )));
        }
        if let Some(existing_pid) = team.leader_pid {
            if existing_pid != leader_pid.unwrap_or_default()
                && leader_pid_is_alive(existing_pid, team.leader_client)
            {
                return Err(Error::Other(format!(
                    "team '{}' still has a live leader; adoption refused",
                    team.name
                )));
            }
        }
        team.adopt_leader(leader_client, leader_pid, leader_session_id);
        team.updated_at = Utc::now();
        self.team_store.save(&team)?;
        Ok(team)
    }

    /// Detach a dead process without changing the durable leader session or
    /// team lifecycle. Returns true when a matching lease was released.
    pub fn detach_leader_process(&self, team_id: &str, leader_pid: u32) -> Result<bool> {
        let Some(mut team) = self.team_store.get(team_id)? else {
            return Ok(false);
        };
        if team.leader_pid != Some(leader_pid) {
            return Ok(false);
        }
        team.detach_leader_process();
        team.updated_at = Utc::now();
        self.team_store.save(&team)?;
        Ok(true)
    }

    fn revive_archived_team(
        &self,
        mut team: Team,
        request: &CreateTeamRequest,
        leader_client: LeaderClient,
        leader_session_id: Option<String>,
    ) -> Result<Team> {
        team.status = TeamStatus::Active;
        team.adopt_leader(leader_client, request.owner_cc_pid, leader_session_id);
        if let Some(description) = request.description.clone() {
            team.description = Some(description);
        }
        if let Some(cwd) = request.cwd.clone() {
            team.cwd = Some(cwd);
        }
        if let Some(lead_member_id) = request.lead_member_id.clone() {
            team.lead_member_id = Some(lead_member_id);
        }
        team.updated_at = Utc::now();
        self.team_store.save(&team)?;
        Ok(team)
    }

    pub fn get(&self, team_id: impl AsRef<str>) -> Result<Option<Team>> {
        self.team_store.get(team_id)
    }

    pub fn list(&self) -> Result<Vec<Team>> {
        self.team_store.list()
    }

    pub fn delete(&self, team_id: impl AsRef<str>, permanent: bool) -> Result<DeleteTeamOutcome> {
        let team_id = team_id.as_ref();
        match self.team_store.get(team_id)? {
            Some(_) => {
                let mode = if permanent {
                    TeamDeleteMode::Permanent
                } else {
                    TeamDeleteMode::Archive
                };
                self.team_store.delete(team_id, mode)?;
                Ok(DeleteTeamOutcome {
                    archived: !permanent,
                    deleted: permanent,
                })
            }
            None => Err(Error::TeamNotFound {
                name: team_id.to_string(),
            }),
        }
    }

    /// Set the team's lead member. Returns `Ok(true)` if the lead was actually
    /// written (no previous lead), `Ok(false)` if a lead already existed (no-op).
    pub fn set_lead_if_absent(
        &self,
        team_id: impl AsRef<str>,
        member_id: impl Into<String>,
    ) -> Result<bool> {
        let team_id = team_id.as_ref();
        let mut team = self
            .team_store
            .get(team_id)?
            .ok_or_else(|| Error::TeamNotFound {
                name: team_id.to_string(),
            })?;
        if team.lead_member_id.is_some() {
            return Ok(false);
        }
        team.lead_member_id = Some(member_id.into());
        team.updated_at = Utc::now();
        self.team_store.save(&team)?;
        Ok(true)
    }
}

fn leader_pid_is_alive(pid: u32, client: LeaderClient) -> bool {
    use sysinfo::{Pid, ProcessesToUpdate, System};

    let mut sys = System::new();
    sys.refresh_processes(ProcessesToUpdate::All, true);
    let Some(process) = sys.process(Pid::from_u32(pid)) else {
        return false;
    };
    let name = process.name().to_string_lossy().to_ascii_lowercase();
    let stem = name.trim_end_matches(".exe");
    match client {
        LeaderClient::Claude => matches!(stem, "claude" | "node"),
        LeaderClient::Codex => matches!(stem, "codex" | "codex-cli"),
        LeaderClient::Unknown => true,
    }
}

fn legacy_request_client(request: &CreateTeamRequest) -> LeaderClient {
    if request.owner_cc_pid.is_some() {
        LeaderClient::Claude
    } else {
        LeaderClient::Unknown
    }
}

impl TeamStatus {
    fn as_str(&self) -> &'static str {
        match self {
            TeamStatus::Active => "active",
            TeamStatus::Archived => "archived",
        }
    }
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;

    #[test]
    fn create_team_rejects_duplicate_id_and_name() {
        let dir = tempdir().unwrap();
        let service = TeamService::new(TeamStore::new(dir.path()));

        let first = service
            .create(CreateTeamRequest {
                id: Some("team-1".into()),
                name: "Main".into(),
                description: None,
                cwd: None,
                lead_member_id: None,
                owner_cc_pid: None,
                overwrite: false,
            })
            .unwrap();
        assert_eq!(first.id, "team-1");

        let duplicate_name = service.create(CreateTeamRequest {
            id: Some("team-2".into()),
            name: "Main".into(),
            description: None,
            cwd: None,
            lead_member_id: None,
            owner_cc_pid: None,
            overwrite: false,
        });
        assert!(matches!(
            duplicate_name,
            Err(Error::TeamAlreadyExists { .. })
        ));

        let duplicate_id = service.create(CreateTeamRequest {
            id: Some("team-1".into()),
            name: "Secondary".into(),
            description: None,
            cwd: None,
            lead_member_id: None,
            owner_cc_pid: None,
            overwrite: false,
        });
        assert!(matches!(duplicate_id, Err(Error::TeamAlreadyExists { .. })));
    }

    #[test]
    fn create_existing_active_team_reconnects_same_session_without_churn() {
        let dir = tempdir().unwrap();
        let store = TeamStore::new(dir.path());
        let service = TeamService::new(store.clone());

        let first = service
            .create_with_leader_outcome(
                CreateTeamRequest {
                    id: Some("team-1".into()),
                    name: "Main".into(),
                    description: None,
                    cwd: None,
                    lead_member_id: Some("lead".into()),
                    owner_cc_pid: Some(111),
                    overwrite: false,
                },
                LeaderClient::Codex,
                Some("session-1".into()),
            )
            .unwrap();
        let first = first.team;

        let same_owner = service
            .create_with_leader_outcome(
                CreateTeamRequest {
                    id: Some("team-1".into()),
                    name: "Main".into(),
                    description: None,
                    cwd: None,
                    lead_member_id: Some("lead".into()),
                    owner_cc_pid: Some(111),
                    overwrite: false,
                },
                LeaderClient::Codex,
                Some("session-1".into()),
            )
            .unwrap();
        let same_owner = same_owner.team;
        assert_eq!(same_owner.owner_cc_pid, Some(111));
        assert_eq!(same_owner.created_at, first.created_at);
        assert_eq!(same_owner.updated_at, first.updated_at);

        let mut stale = same_owner.clone();
        stale.updated_at -= chrono::Duration::seconds(60);
        store.save(&stale).unwrap();

        let rebound = service
            .create_with_leader_outcome(
                CreateTeamRequest {
                    id: Some("team-1".into()),
                    name: "Main".into(),
                    description: None,
                    cwd: None,
                    lead_member_id: Some("lead".into()),
                    owner_cc_pid: Some(222),
                    overwrite: false,
                },
                LeaderClient::Codex,
                Some("session-1".into()),
            )
            .unwrap();
        let rebound = rebound.team;

        assert_eq!(rebound.owner_cc_pid, Some(222));
        assert_eq!(rebound.created_at, first.created_at);
        assert!(rebound.updated_at > stale.updated_at);
    }

    #[test]
    fn legacy_pid_binding_upgrades_to_durable_session_as_reconnect() {
        let dir = tempdir().unwrap();
        let store = TeamStore::new(dir.path());
        let service = TeamService::new(store.clone());
        let now = Utc::now();
        store
            .save(&Team {
                id: "legacy".into(),
                name: "legacy".into(),
                description: None,
                cwd: None,
                status: TeamStatus::Active,
                lead_member_id: Some("lead".into()),
                leader_client: LeaderClient::Codex,
                leader_pid: Some(111),
                leader_session_id: None,
                leader_binding_generation: 0,
                owner_cc_pid: Some(111),
                created_at: now,
                updated_at: now,
            })
            .unwrap();

        let outcome = service
            .create_with_leader_outcome(
                CreateTeamRequest {
                    id: Some("legacy".into()),
                    name: "legacy".into(),
                    description: None,
                    cwd: None,
                    lead_member_id: Some("lead".into()),
                    owner_cc_pid: Some(111),
                    overwrite: false,
                },
                LeaderClient::Codex,
                Some("durable-session".into()),
            )
            .unwrap();

        assert!(outcome.leader_reconnected);
        assert_eq!(
            outcome.team.leader_session_id.as_deref(),
            Some("durable-session")
        );
        assert_eq!(outcome.team.leader_binding_generation, 1);
    }

    #[test]
    fn create_existing_active_team_rejects_live_other_owner() {
        let dir = tempdir().unwrap();
        let service = TeamService::new(TeamStore::new(dir.path()));

        service
            .create_with_leader_outcome(
                CreateTeamRequest {
                    id: Some("team-1".into()),
                    name: "Main".into(),
                    description: None,
                    cwd: None,
                    lead_member_id: None,
                    owner_cc_pid: Some(std::process::id()),
                    overwrite: false,
                },
                LeaderClient::Unknown,
                None,
            )
            .unwrap();

        let err = service.create(CreateTeamRequest {
            id: Some("team-1".into()),
            name: "Main".into(),
            description: None,
            cwd: None,
            lead_member_id: None,
            owner_cc_pid: Some(std::process::id().saturating_add(1)),
            overwrite: false,
        });
        assert!(matches!(&err, Err(Error::Other(msg)) if msg.contains("another live lead PID")));
    }

    #[test]
    fn different_session_requires_generation_checked_adoption() {
        let dir = tempdir().unwrap();
        let service = TeamService::new(TeamStore::new(dir.path()));
        let created = service
            .create_with_leader_outcome(
                CreateTeamRequest {
                    id: Some("team-1".into()),
                    name: "Main".into(),
                    description: None,
                    cwd: None,
                    lead_member_id: Some("lead".into()),
                    owner_cc_pid: Some(u32::MAX),
                    overwrite: false,
                },
                LeaderClient::Codex,
                Some("session-1".into()),
            )
            .unwrap()
            .team;

        let rejected = service.create_with_leader_outcome(
            CreateTeamRequest {
                id: Some("team-1".into()),
                name: "Main".into(),
                description: None,
                cwd: None,
                lead_member_id: Some("lead".into()),
                owner_cc_pid: Some(42),
                overwrite: false,
            },
            LeaderClient::Claude,
            Some("session-2".into()),
        );
        assert!(rejected.unwrap_err().to_string().contains("team_adopt"));

        let same_pid_different_session = service.create_with_leader_outcome(
            CreateTeamRequest {
                id: Some("team-1".into()),
                name: "Main".into(),
                description: None,
                cwd: None,
                lead_member_id: Some("lead".into()),
                owner_cc_pid: Some(u32::MAX),
                overwrite: false,
            },
            LeaderClient::Codex,
            Some("session-2".into()),
        );
        assert!(
            same_pid_different_session
                .unwrap_err()
                .to_string()
                .contains("team_adopt")
        );

        let adopted = service
            .adopt(
                "team-1",
                created.leader_binding_generation,
                LeaderClient::Claude,
                Some(42),
                Some("session-2".into()),
            )
            .unwrap();
        assert_eq!(adopted.leader_session_id.as_deref(), Some("session-2"));
        assert_eq!(
            adopted.leader_binding_generation,
            created.leader_binding_generation + 1
        );

        let stale = service.adopt(
            "team-1",
            created.leader_binding_generation,
            LeaderClient::Codex,
            Some(99),
            Some("session-3".into()),
        );
        assert!(stale.unwrap_err().to_string().contains("binding changed"));
    }

    #[test]
    fn create_rejects_when_same_cc_already_owns_a_different_active_team() {
        // Per-CC-per-project ownership cap: a single CC may own at most one
        // active team in a given project. Without this guard, a CC that
        // calls team_create twice with different names ends up owning two
        // active teams, which makes /lead-pending/my-teams ambiguous and
        // leaves Stop hook routing nondeterministic.
        let dir = tempdir().unwrap();
        let service = TeamService::new(TeamStore::new(dir.path()));

        service
            .create(CreateTeamRequest {
                id: Some("team-a".into()),
                name: "Alpha".into(),
                description: None,
                cwd: None,
                lead_member_id: None,
                owner_cc_pid: Some(424242),
                overwrite: false,
            })
            .unwrap();

        let err = service.create(CreateTeamRequest {
            id: Some("team-b".into()),
            name: "Beta".into(),
            description: None,
            cwd: None,
            lead_member_id: None,
            owner_cc_pid: Some(424242),
            overwrite: false,
        });
        let msg = match err {
            Err(Error::Other(msg)) => msg,
            other => panic!("expected Error::Other, got {other:?}"),
        };
        assert!(
            msg.contains("already owns active team 'Alpha'"),
            "got: {msg}"
        );
        assert!(msg.contains("424242"), "got: {msg}");
    }

    #[test]
    fn create_allows_different_owners_to_have_separate_teams() {
        // The cap is per-CC, not per-project. Two distinct CCs (different
        // owner_cc_pid) can still create their own teams in the same
        // project. This is the multi-team-per-project use case and must
        // keep working.
        let dir = tempdir().unwrap();
        let service = TeamService::new(TeamStore::new(dir.path()));
        service
            .create(CreateTeamRequest {
                id: Some("team-a".into()),
                name: "Alpha".into(),
                description: None,
                cwd: None,
                lead_member_id: None,
                owner_cc_pid: Some(111),
                overwrite: false,
            })
            .unwrap();
        service
            .create(CreateTeamRequest {
                id: Some("team-b".into()),
                name: "Beta".into(),
                description: None,
                cwd: None,
                lead_member_id: None,
                owner_cc_pid: Some(222),
                overwrite: false,
            })
            .unwrap();
        assert_eq!(service.list().unwrap().len(), 2);
    }

    #[test]
    fn create_allows_anonymous_owner_to_create_unlimited_teams() {
        // When owner_cc_pid is None (legacy / non-CC callers), the cap is
        // skipped — there's no PID to bucket against.
        let dir = tempdir().unwrap();
        let service = TeamService::new(TeamStore::new(dir.path()));
        for (id, name) in [("a", "Alpha"), ("b", "Beta"), ("c", "Gamma")] {
            service
                .create(CreateTeamRequest {
                    id: Some(id.into()),
                    name: name.into(),
                    description: None,
                    cwd: None,
                    lead_member_id: None,
                    owner_cc_pid: None,
                    overwrite: false,
                })
                .unwrap();
        }
        assert_eq!(service.list().unwrap().len(), 3);
    }

    #[test]
    fn create_revives_archived_team() {
        let dir = tempdir().unwrap();
        let store = TeamStore::new(dir.path());
        let service = TeamService::new(store.clone());
        let archived = Team {
            id: "team-1".into(),
            name: "Main".into(),
            description: Some("old".into()),
            cwd: None,
            status: TeamStatus::Archived,
            lead_member_id: Some("lead".into()),
            leader_client: LeaderClient::Claude,
            leader_pid: Some(777),
            leader_session_id: None,
            leader_binding_generation: 1,
            owner_cc_pid: Some(777),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };
        store.save(&archived).unwrap();

        let outcome = service
            .create_with_outcome(CreateTeamRequest {
                id: Some("team-1".into()),
                name: "Main".into(),
                description: Some("new".into()),
                cwd: Some("E:/proj".into()),
                lead_member_id: Some("lead".into()),
                owner_cc_pid: Some(888),
                overwrite: false,
            })
            .unwrap();

        assert!(outcome.revived);
        assert_eq!(outcome.restored_from, Some(store.team_dir("team-1")));
        assert_eq!(outcome.team.status, TeamStatus::Active);
        assert_eq!(outcome.team.owner_cc_pid, Some(888));
        assert_eq!(outcome.team.description.as_deref(), Some("new"));
        assert_eq!(outcome.team.cwd.as_deref(), Some("E:/proj"));
    }

    #[test]
    fn overwrite_discards_existing_teams_before_create() {
        let dir = tempdir().unwrap();
        let service = TeamService::new(TeamStore::new(dir.path()));

        service
            .create(CreateTeamRequest {
                id: Some("team-1".into()),
                name: "Old".into(),
                description: None,
                cwd: None,
                lead_member_id: None,
                owner_cc_pid: None,
                overwrite: false,
            })
            .unwrap();
        service
            .create(CreateTeamRequest {
                id: Some("team-2".into()),
                name: "AlsoOld".into(),
                description: None,
                cwd: None,
                lead_member_id: None,
                owner_cc_pid: None,
                overwrite: false,
            })
            .unwrap();

        let outcome = service
            .create_with_outcome(CreateTeamRequest {
                id: Some("team-new".into()),
                name: "Fresh".into(),
                description: None,
                cwd: None,
                lead_member_id: None,
                owner_cc_pid: None,
                overwrite: true,
            })
            .unwrap();

        assert_eq!(
            outcome.discarded_teams,
            vec!["team-1".to_string(), "team-2".to_string()]
        );
        let teams = service.list().unwrap();
        assert_eq!(teams.len(), 1);
        assert_eq!(teams[0].name, "Fresh");
    }

    #[test]
    fn overwrite_holds_project_scope_lock_across_snapshot_delete_and_create() {
        use std::sync::{Arc, Barrier, mpsc};
        use std::thread;
        use std::time::Duration;

        let dir = tempdir().unwrap();
        let service = TeamService::new(TeamStore::new(dir.path()));

        service
            .create(CreateTeamRequest {
                id: Some("stale".into()),
                name: "Stale".into(),
                description: None,
                cwd: None,
                lead_member_id: None,
                owner_cc_pid: None,
                overwrite: false,
            })
            .unwrap();

        let overwrite_service = service.clone();
        let create_service = service.clone();
        let listed = Arc::new(Barrier::new(2));
        let release = Arc::new(Barrier::new(2));
        let (done_tx, done_rx) = mpsc::channel();

        let overwrite_handle = {
            let listed = Arc::clone(&listed);
            let release = Arc::clone(&release);
            thread::spawn(move || {
                overwrite_service
                    .create_with_outcome_with_hook(
                        CreateTeamRequest {
                            id: Some("fresh".into()),
                            name: "Fresh".into(),
                            description: None,
                            cwd: None,
                            lead_member_id: None,
                            owner_cc_pid: None,
                            overwrite: true,
                        },
                        move || {
                            listed.wait();
                            release.wait();
                        },
                    )
                    .unwrap()
            })
        };

        listed.wait();
        let create_handle = thread::spawn(move || {
            let outcome = create_service
                .create(CreateTeamRequest {
                    id: Some("late".into()),
                    name: "Late".into(),
                    description: None,
                    cwd: None,
                    lead_member_id: None,
                    owner_cc_pid: None,
                    overwrite: false,
                })
                .unwrap();
            done_tx.send(outcome.id.clone()).unwrap();
            outcome
        });

        assert!(
            done_rx.recv_timeout(Duration::from_millis(150)).is_err(),
            "concurrent create finished before overwrite released the project-scope lock"
        );

        release.wait();
        let overwrite_outcome = overwrite_handle.join().unwrap();
        let create_outcome = create_handle.join().unwrap();

        assert_eq!(overwrite_outcome.discarded_teams, vec!["stale".to_string()]);
        assert_eq!(overwrite_outcome.team.name, "Fresh");
        assert_eq!(create_outcome.name, "Late");

        let teams = service.list().unwrap();
        assert!(!teams.iter().any(|team| team.name == "Stale"));
        assert!(teams.iter().any(|team| team.name == "Fresh"));
        assert!(teams.iter().any(|team| team.name == "Late"));
    }

    #[test]
    fn delete_archives_by_default_and_permanently_deletes_when_requested() {
        let dir = tempdir().unwrap();
        let service = TeamService::new(TeamStore::new(dir.path()));

        service
            .create(CreateTeamRequest {
                id: Some("team-1".into()),
                name: "Demo".into(),
                description: None,
                cwd: None,
                lead_member_id: None,
                owner_cc_pid: None,
                overwrite: false,
            })
            .unwrap();

        let archived = service.delete("team-1", false).unwrap();
        assert!(archived.archived);
        assert!(!archived.deleted);
        assert_eq!(
            service.get("team-1").unwrap().unwrap().status,
            TeamStatus::Archived
        );

        let deleted = service.delete("team-1", true).unwrap();
        assert!(!deleted.archived);
        assert!(deleted.deleted);
        assert!(service.get("team-1").unwrap().is_none());
    }
}
