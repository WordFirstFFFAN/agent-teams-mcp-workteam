use super::*;
use std::sync::Arc;

use crate::ExecutionSessionState;
use crate::team_mode::domain::{LeaderClient, MemberKind, MemberStatus};
use crate::team_mode::mcp::resources::{inbox_uri, team_uri};
use crate::team_mode::runtime_workers::{STATE_DORMANT, STATE_STOPPED};
use crate::team_mode::service::{AddMemberRequest, CreateTeamRequest};

use super::TeamDeletionResult;
use super::web_open::open_team_web_ui;

impl TeamModeToolset {
    pub(super) fn team_adopt(&self, args: &Map<String, Value>) -> Result<ToolExecution> {
        let team_id = required_identifier(args, "team")?;
        let expected_generation = required_u64(args, "expected_generation")?;
        let leader_pid = optional_u32(args, "_leader_pid")?
            .or(optional_u32(args, "_owner_cc_pid")?)
            .or_else(current_cc_pid);
        let leader_client = optional_text(args, "_leader_client")?
            .as_deref()
            .and_then(LeaderClient::parse)
            .unwrap_or(LeaderClient::Unknown);
        let leader_session_id = optional_text(args, "_leader_session_id")?;

        let team = self.team_service.adopt(
            &team_id,
            expected_generation,
            leader_client,
            leader_pid,
            leader_session_id,
        )?;
        let web_status = open_team_web_ui(&self.base_dir, &team.id);
        let mut payload = serde_json::to_value(&team)?;
        if let Value::Object(object) = &mut payload {
            object.insert("adopted".into(), Value::Bool(true));
            object.insert("web".into(), web_status.to_json());
        }
        Ok(success_with_updates(
            payload,
            vec![team_uri(&team.id), inbox_uri(&team.id, LEAD_NAME)],
        ))
    }

    pub(super) fn team_create(&self, args: &Map<String, Value>) -> Result<ToolExecution> {
        let name = required_identifier(args, "name")?;
        if name == LEAD_NAME {
            return Err(Error::Other(
                "'lead' is reserved and cannot be used as a team name".into(),
            ));
        }
        // Strict slug check so the team name stays @mention-able and safe
        // for filesystem use across platforms. Catches uppercase, spaces,
        // unicode, leading dots/dashes, and >64-byte names — all of which
        // earlier silently slipped through and produced unreachable teams.
        crate::util::validate_slug_name(&name)?;

        // HTTP callers provide a normalized leader identity. The deprecated
        // owner argument remains accepted for existing Claude installations.
        let leader_pid = optional_u32(args, "_leader_pid")?
            .or(optional_u32(args, "_owner_cc_pid")?)
            .or_else(current_cc_pid);
        let explicit_client = optional_text(args, "_leader_client")?
            .or_else(|| std::env::var("TEAM_MODE_LEADER_CLIENT").ok());
        let leader_client = explicit_client
            .as_deref()
            .and_then(LeaderClient::parse)
            .unwrap_or_else(|| {
                if leader_pid.is_some() {
                    LeaderClient::Claude
                } else {
                    LeaderClient::Unknown
                }
            });
        let leader_session_id = optional_text(args, "_leader_session_id")?;
        let overwrite = optional_bool(args, "overwrite")?.unwrap_or(false);

        let outcome = self.team_service.create_with_leader_outcome(
            CreateTeamRequest {
                id: Some(name.clone()),
                name: name.clone(),
                description: None,
                cwd: optional_text(args, "cwd")?,
                lead_member_id: Some(LEAD_NAME.into()),
                owner_cc_pid: leader_pid,
                overwrite,
            },
            leader_client,
            leader_session_id,
        )?;
        let team = outcome.team.clone();

        if self.member_service.get(&team.id, LEAD_NAME)?.is_none() {
            self.member_service.add(AddMemberRequest {
                team_id: team.id.clone(),
                name: LEAD_NAME.into(),
                kind: MemberKind::Lead,
                role_label: "lead".into(),
                role_description: None,
                execution: None,
            })?;
        }

        self.room_service.ensure_main_room(&team.id)?;

        let (resumed_workers, worker_resume_failures) = if outcome.leader_reconnected {
            self.resume_dormant_workers(&team.id)
        } else {
            (Vec::new(), Vec::new())
        };

        let web_status = open_team_web_ui(&self.base_dir, &team.id);
        let mut response = json!(team.clone());
        if let Value::Object(obj) = &mut response {
            obj.insert("web".into(), web_status.to_json());
            if outcome.revived {
                obj.insert("revived".into(), Value::Bool(true));
            }
            if outcome.leader_reconnected {
                obj.insert("leader_reconnected".into(), Value::Bool(true));
                obj.insert("resumed_workers".into(), json!(resumed_workers));
                if !worker_resume_failures.is_empty() {
                    obj.insert(
                        "worker_resume_failures".into(),
                        json!(worker_resume_failures),
                    );
                }
            }
            if let Some(restored_from) = outcome.restored_from {
                obj.insert(
                    "restored_from".into(),
                    Value::String(restored_from.display().to_string()),
                );
            }
            if !outcome.discarded_teams.is_empty() {
                obj.insert("discarded_teams".into(), json!(outcome.discarded_teams));
            }
        }

        Ok(success_with_updates(
            response,
            vec![team_uri(&team.id), inbox_uri(&team.id, LEAD_NAME)],
        ))
    }

    pub(crate) fn resume_dormant_workers(&self, team_id: &str) -> (Vec<String>, Vec<Value>) {
        let members = match self.member_service.list_active(team_id) {
            Ok(members) => members,
            Err(err) => {
                return (
                    Vec::new(),
                    vec![json!({"team": team_id, "reason": err.to_string()})],
                );
            }
        };
        let mut resumed = Vec::new();
        let mut failures = Vec::new();
        for member in members {
            if matches!(member.profile.kind, MemberKind::Lead) {
                continue;
            }
            let state = self
                .runtime_workers
                .state_for(team_id, &member.profile.name)
                .ok()
                .flatten();
            if state.as_deref() != Some(STATE_DORMANT) {
                continue;
            }
            let worker_name = member.profile.name.clone();
            let mut args = Map::new();
            args.insert("team".into(), json!(team_id));
            args.insert("name".into(), json!(worker_name));
            args.insert("on_existing".into(), json!("reuse"));
            match self.worker_add(&args) {
                Ok(_) => resumed.push(worker_name),
                Err(err) => failures.push(json!({
                    "worker": worker_name,
                    "reason": err.to_string(),
                })),
            }
        }
        (resumed, failures)
    }

    pub(crate) fn resume_dormant_workers_for_project(
        &self,
        project_root: PathBuf,
        team_id: &str,
    ) -> (Vec<String>, Vec<Value>) {
        self.scoped_to_project_root(project_root)
            .resume_dormant_workers(team_id)
    }

    pub fn delete_team_with_cleanup(
        &self,
        team_name: &str,
        permanent: bool,
    ) -> Result<TeamDeletionResult> {
        let mut shutdown_failures: Vec<Value> = Vec::new();

        // Best-effort shutdown for every managed worker; collect failures
        // so the caller can clean up orphan processes if any.
        //
        // Skip rules:
        //   - Members already in `Removed` status had `worker_remove` called
        //     earlier; their orchestrator slot was cleaned up at that point.
        //     Re-attempting shutdown only produces a noisy "session not
        //     registered" error in the response that confuses the lead.
        //   - "session not registered" / "MemberNotFound" failures during the
        //     loop are also benign — they just mean the orchestrator already
        //     forgot the spawn_key (daemon restart or earlier remove). We
        //     drop those from `shutdown_failures` so only real shutdown
        //     errors (a still-alive child the OS refused to kill) surface.
        if let Ok(members) = self.member_service.list_by_team(team_name) {
            for record in members {
                if matches!(record.profile.status, MemberStatus::Removed) {
                    continue;
                }
                let key = spawn_key(&self.base_dir, team_name, &record.profile.name);
                let orch = Arc::clone(&self.runtime_orchestrator);
                let key_clone = key.clone();
                let result = self.async_runtime.block_on(async move {
                    orch.lock().await.shutdown_managed_member(&key_clone).await
                });
                if let Err(err) = result {
                    let msg = err.to_string();
                    // Filter benign "this session was already gone" errors
                    // so the response only flags REAL shutdown failures
                    // (a still-alive child the OS refused to kill). The
                    // orchestrator surfaces session-not-found as either of
                    // these two strings depending on which call path missed:
                    //   - "no managed session registered for spawn_key '...'"
                    //   - "Member '...' not found in team 'runtime'" (legacy
                    //     path before the orchestrator dropped the "runtime"
                    //     placeholder team — kept for older daemons)
                    let is_already_gone = msg.contains("no managed session registered")
                        || (msg.contains("not found") && msg.contains("'runtime'"));
                    if !matches!(record.profile.kind, MemberKind::Lead) && !is_already_gone {
                        shutdown_failures.push(json!({
                            "team": team_name,
                            "member": record.profile.name,
                            "reason": msg,
                        }));
                    }
                }
                if let Some(h) = self.lock_loop_handles()?.remove(&key) {
                    let _ = h.shutdown_tx.send(());
                }
                if !matches!(record.profile.kind, MemberKind::Lead) {
                    let _ = self.runtime_workers.upsert_state(
                        team_name,
                        &record.profile.name,
                        &key,
                        record.execution.clone().and_then(|e| e.adapter),
                        STATE_STOPPED,
                        None,
                    );
                    // Also flip `members.json` execution.session_state to
                    // Stopped so reads (web UI, MCP tool responses) don't
                    // keep advertising the worker as "running" after its
                    // owner CC died and the team was archived. Previously
                    // only the runtime-workers sidecar was updated, leaving
                    // members.json showing stale `running` state for
                    // archived teams — the BUG-9 we caught while debugging
                    // the stale smoke-test fixture on 2026-05-04.
                    let _ = self
                        .member_store
                        .update(team_name, &record.profile.name, |m| {
                            if let Some(exec) = m.execution.as_mut() {
                                exec.session_state = Some(ExecutionSessionState::Stopped);
                            }
                        });
                }
            }
        }

        let outcome = self.team_service.delete(team_name, permanent)?;
        let _ = self.runtime_workers.remove_team(team_name);
        // Per-team pending file lives under `<base_dir>/<team_id>/`.
        // Archive mode keeps the directory so the team can be revived later;
        // permanent mode still prunes it through TeamStore::delete().

        Ok(TeamDeletionResult {
            archived: outcome.archived,
            deleted: outcome.deleted,
            shutdown_failures,
        })
    }

    pub(super) fn team_delete(&self, args: &Map<String, Value>) -> Result<ToolExecution> {
        let team_name = required_identifier(args, "name")?;
        let permanent = optional_bool(args, "permanent")?.unwrap_or(false);

        let result = self.delete_team_with_cleanup(&team_name, permanent)?;
        let payload = json!({
            "ok": true,
            "name": team_name.clone(),
            "archived": result.archived,
            "deleted": result.deleted,
            "shutdown_failures": result.shutdown_failures,
        });

        Ok(success_with_updates(payload, vec![team_uri(&team_name)]))
    }

    pub(super) fn member_store_members_file_hint(&self, team_name: &str) -> String {
        crate::team_mode::data_dir::members_file(&self.base_dir_of(), team_name)
            .to_string_lossy()
            .to_string()
    }

    fn base_dir_of(&self) -> PathBuf {
        self.base_dir.clone()
    }
}
