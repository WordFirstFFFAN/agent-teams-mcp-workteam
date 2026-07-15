use chrono::{DateTime, Utc};
use serde::{Deserialize, Deserializer, Serialize};

/// Client currently occupying the team leader role.
#[derive(Debug, Clone, Copy, Default, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum LeaderClient {
    Claude,
    Codex,
    #[default]
    Unknown,
}

impl LeaderClient {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Unknown => "unknown",
        }
    }

    pub fn parse(value: &str) -> Option<Self> {
        match value.trim().to_ascii_lowercase().as_str() {
            "claude" | "claude-code" | "claude_code" => Some(Self::Claude),
            "codex" | "codex-cli" | "codex_cli" => Some(Self::Codex),
            "unknown" => Some(Self::Unknown),
            _ => None,
        }
    }
}

/// Team aggregate for the Team Mode runtime.
#[derive(Debug, Clone, Serialize, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct Team {
    pub id: String,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Team-level default working directory. Workers inherit this when
    /// their own `cwd` is not specified at spawn time.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cwd: Option<String>,
    pub status: TeamStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead_member_id: Option<String>,
    /// Client-neutral identity of the process occupying the leader role.
    #[serde(default)]
    pub leader_client: LeaderClient,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub leader_session_id: Option<String>,
    /// Monotonic generation for explicit leader adoption. Reconnecting the
    /// same durable session does not increment it; a different session must
    /// provide the current value and advances it atomically.
    #[serde(default)]
    pub leader_binding_generation: u64,
    /// Deprecated compatibility mirror of `leader_pid`. New runtime code
    /// must use `leader_pid`; this field remains serialized for old clients.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner_cc_pid: Option<u32>,
    pub created_at: DateTime<Utc>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct TeamWire {
    id: String,
    name: String,
    #[serde(default)]
    description: Option<String>,
    #[serde(default)]
    cwd: Option<String>,
    status: TeamStatus,
    #[serde(default)]
    lead_member_id: Option<String>,
    #[serde(default)]
    leader_client: Option<LeaderClient>,
    #[serde(default)]
    leader_pid: Option<u32>,
    #[serde(default)]
    leader_session_id: Option<String>,
    #[serde(default)]
    leader_binding_generation: u64,
    #[serde(default)]
    owner_cc_pid: Option<u32>,
    created_at: DateTime<Utc>,
    updated_at: DateTime<Utc>,
}

impl<'de> Deserialize<'de> for Team {
    fn deserialize<D>(deserializer: D) -> Result<Self, D::Error>
    where
        D: Deserializer<'de>,
    {
        let wire = TeamWire::deserialize(deserializer)?;
        let leader_pid = wire.leader_pid.or(wire.owner_cc_pid);
        let leader_client = wire.leader_client.unwrap_or_else(|| {
            if wire.owner_cc_pid.is_some() {
                LeaderClient::Claude
            } else {
                LeaderClient::Unknown
            }
        });
        Ok(Self {
            id: wire.id,
            name: wire.name,
            description: wire.description,
            cwd: wire.cwd,
            status: wire.status,
            lead_member_id: wire.lead_member_id,
            leader_client,
            leader_pid,
            leader_session_id: wire.leader_session_id,
            leader_binding_generation: wire.leader_binding_generation,
            owner_cc_pid: leader_pid,
            created_at: wire.created_at,
            updated_at: wire.updated_at,
        })
    }
}

impl Team {
    pub fn set_leader(
        &mut self,
        client: LeaderClient,
        pid: Option<u32>,
        session_id: Option<String>,
    ) {
        self.leader_client = client;
        self.leader_pid = pid;
        self.leader_session_id = session_id;
        self.owner_cc_pid = pid;
    }

    pub fn same_leader_session(&self, client: LeaderClient, session_id: Option<&str>) -> bool {
        session_id.is_some()
            && self.leader_client == client
            && self.leader_session_id.as_deref() == session_id
    }

    /// Release only the live process lease. The durable client/session
    /// attachment stays intact so the original conversation can reconnect.
    pub fn detach_leader_process(&mut self) {
        self.leader_pid = None;
        self.owner_cc_pid = None;
    }

    pub fn adopt_leader(
        &mut self,
        client: LeaderClient,
        pid: Option<u32>,
        session_id: Option<String>,
    ) {
        self.leader_binding_generation = self.leader_binding_generation.saturating_add(1);
        self.set_leader(client, pid, session_id);
    }
}

/// Lifecycle state of a team.
#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
#[serde(rename_all = "snake_case")]
pub enum TeamStatus {
    Active,
    Archived,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn team_round_trip() {
        let team = Team {
            id: "team-1".into(),
            name: "main".into(),
            description: Some("Team Mode".into()),
            cwd: Some("E:\\proj".into()),
            status: TeamStatus::Active,
            lead_member_id: Some("member-1".into()),
            leader_client: LeaderClient::Codex,
            leader_pid: Some(42),
            leader_session_id: Some("session-1".into()),
            leader_binding_generation: 1,
            owner_cc_pid: Some(42),
            created_at: Utc::now(),
            updated_at: Utc::now(),
        };

        let json = serde_json::to_string(&team).unwrap();
        let parsed: Team = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.id, "team-1");
        assert_eq!(parsed.status, TeamStatus::Active);
        assert_eq!(parsed.leader_client, LeaderClient::Codex);
        assert_eq!(parsed.leader_pid, Some(42));
        assert_eq!(parsed.owner_cc_pid, Some(42));
        assert_eq!(parsed.leader_binding_generation, 1);
    }

    #[test]
    fn legacy_owner_cc_pid_normalizes_to_claude_leader() {
        let json = r#"{
            "id":"team-1",
            "name":"main",
            "status":"active",
            "ownerCcPid":123,
            "createdAt":"2026-07-13T00:00:00Z",
            "updatedAt":"2026-07-13T00:00:00Z"
        }"#;
        let parsed: Team = serde_json::from_str(json).unwrap();
        assert_eq!(parsed.leader_client, LeaderClient::Claude);
        assert_eq!(parsed.leader_pid, Some(123));
        assert_eq!(parsed.owner_cc_pid, Some(123));
        assert_eq!(parsed.leader_binding_generation, 0);
    }
}
