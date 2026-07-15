use std::collections::HashSet;
use std::fs::OpenOptions;
use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use fs2::FileExt;
use serde::{Deserialize, Serialize};

use crate::error::{Error, Result};
use crate::team_mode::data_dir;

pub const WORKERS_FILE_VERSION: u32 = 2;
pub const STATE_STARTING: &str = "starting";
pub const STATE_RUNNING: &str = "running";
pub const STATE_DORMANT: &str = "dormant";
pub const STATE_STOPPED: &str = "stopped";
pub const STATE_FAILED: &str = "failed";
pub const STATE_CRASHED: &str = "crashed";
pub const STATE_NEEDS_ATTENTION: &str = "needs_attention";
/// Legacy label accepted while old sidecars are migrated.
pub const STATE_DEAD: &str = "dead";

#[derive(Debug, Clone)]
pub struct RuntimeWorkerStore {
    base_dir: PathBuf,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct RuntimeWorkersFile {
    pub version: u32,
    #[serde(default)]
    pub workers: Vec<RuntimeWorkerRecord>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RuntimeWorkerRecord {
    pub team: String,
    pub name: String,
    pub spawn_key: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub adapter: Option<String>,
    pub state: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub run_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub daemon_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_failure: Option<RuntimeWorkerFailure>,
    pub updated_at: DateTime<Utc>,
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq, Eq)]
pub struct RuntimeWorkerFailure {
    pub event_id: String,
    pub run_id: String,
    pub occurred_at: DateTime<Utc>,
    pub reason: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stderr_log: Option<String>,
    #[serde(default)]
    pub notification_delivered: bool,
}

impl RuntimeWorkerStore {
    pub fn new(base_dir: impl Into<PathBuf>) -> Self {
        Self {
            base_dir: base_dir.into(),
        }
    }

    pub fn path(&self) -> PathBuf {
        crate::team_mode_daemon::runtime_dir(&self.base_dir).join("workers.json")
    }

    pub fn mark_service_restart_dormant(&self) -> Result<usize> {
        let changed = self.update_file(|file| {
            let mut changed = 0;
            for worker in &mut file.workers {
                if matches!(worker.state.as_str(), STATE_STARTING | STATE_RUNNING) {
                    worker.state = STATE_DORMANT.into();
                    worker.daemon_pid = None;
                    worker.note = Some(
                        "service restarted; worker session is available for exact resume".into(),
                    );
                    worker.updated_at = Utc::now();
                    changed += 1;
                }
            }
            Ok(changed)
        })?;
        if changed > 0 {
            let member_store = crate::team_mode::storage::MemberStore::new(self.base_dir.clone());
            for worker in self
                .list_all()?
                .into_iter()
                .filter(|worker| worker.state == STATE_DORMANT)
            {
                let _ = member_store.update(&worker.team, &worker.name, |member| {
                    if let Some(execution) = member.execution.as_mut() {
                        execution.session_state = Some(crate::ExecutionSessionState::Dormant);
                    }
                });
            }
        }
        Ok(changed)
    }

    /// Migrate terminal states written by a verified legacy project daemon.
    /// Only records owned by that daemon, with a resumable backend session and
    /// a known daemon-watchdog note, are eligible. Ambiguous crashes stay put.
    pub fn migrate_verified_legacy_daemon_workers_dormant(
        &self,
        daemon_pid: u32,
        resumable: &HashSet<(String, String)>,
    ) -> Result<usize> {
        let changed_workers = self.update_file(|file| {
            let mut changed = Vec::new();
            for worker in &mut file.workers {
                let known_legacy_note = worker.note.as_deref().is_some_and(|note| {
                    note.starts_with("daemon restarted;")
                        || note.starts_with(
                            "liveness watchdog: orchestrator reported process gone",
                        )
                });
                let key = (worker.team.clone(), worker.name.clone());
                if worker.daemon_pid == Some(daemon_pid)
                    && matches!(worker.state.as_str(), STATE_DEAD | STATE_CRASHED)
                    && known_legacy_note
                    && resumable.contains(&key)
                {
                    worker.state = STATE_DORMANT.into();
                    worker.daemon_pid = None;
                    worker.note = Some(
                        "verified legacy daemon removed; saved backend session is ready for exact resume"
                            .into(),
                    );
                    worker.last_failure = None;
                    worker.updated_at = Utc::now();
                    changed.push(key);
                }
            }
            Ok(changed)
        })?;
        let member_store = crate::team_mode::storage::MemberStore::new(self.base_dir.clone());
        for (team, worker) in &changed_workers {
            let _ = member_store.update(team, worker, |member| {
                if let Some(execution) = member.execution.as_mut() {
                    execution.session_state = Some(crate::ExecutionSessionState::Dormant);
                }
            });
        }
        Ok(changed_workers.len())
    }

    #[deprecated(note = "use mark_service_restart_dormant")]
    pub fn mark_daemon_restart_dead(&self, _daemon_pid: u32) -> Result<usize> {
        self.mark_service_restart_dormant()
    }

    pub fn upsert_state(
        &self,
        team: &str,
        name: &str,
        spawn_key: &str,
        adapter: Option<String>,
        state: &str,
        note: Option<String>,
    ) -> Result<()> {
        let daemon_pid = std::process::id();
        let reason = note.clone().unwrap_or_else(|| "unspecified".to_string());
        let result = self.update_file(|file| {
            let now = Utc::now();
            if let Some(worker) = file
                .workers
                .iter_mut()
                .find(|worker| worker.team == team && worker.name == name)
            {
                let prev_state = worker.state.clone();
                worker.spawn_key = spawn_key.into();
                worker.adapter = adapter.clone();
                worker.state = state.into();
                if state == STATE_STARTING {
                    worker.run_id = Some(format!("run_{}", uuid::Uuid::new_v4()));
                    worker.last_failure = None;
                }
                worker.daemon_pid = Some(daemon_pid);
                worker.note = note.clone();
                worker.updated_at = now;
                return Ok(prev_state);
            }

            file.workers.push(RuntimeWorkerRecord {
                team: team.into(),
                name: name.into(),
                spawn_key: spawn_key.into(),
                adapter: adapter.clone(),
                state: state.into(),
                run_id: (state == STATE_STARTING).then(|| format!("run_{}", uuid::Uuid::new_v4())),
                daemon_pid: Some(daemon_pid),
                note,
                last_failure: None,
                updated_at: now,
            });
            Ok("absent".to_string())
        });

        match result {
            Ok(prev_state) => {
                tracing::info!(
                    event = "runtime_worker.state_change",
                    team_id = %team,
                    worker_name = %name,
                    prev_state = %prev_state,
                    new_state = %state,
                    reason = %reason,
                    spawn_key = %spawn_key,
                    adapter = ?adapter,
                    daemon_pid,
                    "runtime worker state changed"
                );
                Ok(())
            }
            Err(err) => {
                tracing::error!(
                    event = "runtime_worker.state_change_failed",
                    team_id = %team,
                    worker_name = %name,
                    new_state = %state,
                    reason = %reason,
                    spawn_key = %spawn_key,
                    adapter = ?adapter,
                    daemon_pid,
                    error = %err,
                    "runtime worker state change failed"
                );
                Err(err)
            }
        }
    }

    /// Atomically transition a live worker to crashed. Competing watchdogs
    /// receive `None` after the first transition, so one run produces one
    /// durable failure event.
    pub fn mark_crashed_if_live(
        &self,
        team: &str,
        name: &str,
        reason: String,
        stderr_log: Option<String>,
    ) -> Result<Option<RuntimeWorkerFailure>> {
        self.update_file(|file| {
            let Some(worker) = file
                .workers
                .iter_mut()
                .find(|worker| worker.team == team && worker.name == name)
            else {
                return Ok(None);
            };
            if !matches!(worker.state.as_str(), STATE_STARTING | STATE_RUNNING) {
                return Ok(None);
            }
            let run_id = worker
                .run_id
                .clone()
                .unwrap_or_else(|| format!("run_{}", uuid::Uuid::new_v4()));
            let failure = RuntimeWorkerFailure {
                event_id: format!("worker-exit-{}", uuid::Uuid::new_v4()),
                run_id: run_id.clone(),
                occurred_at: Utc::now(),
                reason: reason.clone(),
                stderr_log,
                notification_delivered: false,
            };
            worker.state = STATE_CRASHED.into();
            worker.run_id = Some(run_id);
            worker.daemon_pid = None;
            worker.note = Some(reason);
            worker.last_failure = Some(failure.clone());
            worker.updated_at = Utc::now();
            Ok(Some(failure))
        })
    }

    pub fn pending_crash_notifications(
        &self,
    ) -> Result<Vec<(String, String, RuntimeWorkerFailure)>> {
        Ok(self
            .read_file()?
            .workers
            .into_iter()
            .filter_map(|worker| {
                let failure = worker.last_failure?;
                (!failure.notification_delivered).then_some((worker.team, worker.name, failure))
            })
            .collect())
    }

    pub fn mark_crash_notification_delivered(
        &self,
        team: &str,
        name: &str,
        event_id: &str,
    ) -> Result<bool> {
        self.update_file(|file| {
            let Some(failure) = file
                .workers
                .iter_mut()
                .find(|worker| worker.team == team && worker.name == name)
                .and_then(|worker| worker.last_failure.as_mut())
            else {
                return Ok(false);
            };
            if failure.event_id != event_id || failure.notification_delivered {
                return Ok(false);
            }
            failure.notification_delivered = true;
            Ok(true)
        })
    }

    pub fn remove_team(&self, team: &str) -> Result<()> {
        self.update_file(|file| {
            file.workers.retain(|worker| worker.team != team);
            Ok(())
        })
    }

    pub fn state_for(&self, team: &str, name: &str) -> Result<Option<String>> {
        let file = self.read_file()?;
        Ok(file
            .workers
            .into_iter()
            .find(|worker| worker.team == team && worker.name == name)
            .map(|worker| worker.state))
    }

    /// Snapshot every worker record currently in the sidecar. Used by the
    /// background liveness watchdog to scan for processes that died
    /// externally (kill, OOM, host crash) so the sidecar's `state` field
    /// stays in sync with reality.
    pub fn list_all(&self) -> Result<Vec<RuntimeWorkerRecord>> {
        let file = self.read_file()?;
        Ok(file.workers)
    }

    fn update_file<F, T>(&self, f: F) -> Result<T>
    where
        F: FnOnce(&mut RuntimeWorkersFile) -> Result<T>,
    {
        std::fs::create_dir_all(crate::team_mode_daemon::runtime_dir(&self.base_dir))?;
        std::fs::create_dir_all(data_dir::locks_dir(&self.base_dir))?;
        let lock_path = data_dir::lock_path(&self.base_dir, "runtime-workers");
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)?;
        lock.lock_exclusive().map_err(|err| Error::LockFailed {
            path: lock_path.clone(),
            reason: err.to_string(),
        })?;

        let result = (|| {
            let mut file = self.read_file_unlocked()?;
            file.version = WORKERS_FILE_VERSION;
            let value = f(&mut file)?;
            self.write_file_unlocked(&file)?;
            Ok(value)
        })();

        let _ = fs2::FileExt::unlock(&lock);
        result
    }

    fn read_file(&self) -> Result<RuntimeWorkersFile> {
        std::fs::create_dir_all(crate::team_mode_daemon::runtime_dir(&self.base_dir))?;
        self.read_file_unlocked()
    }

    fn read_file_unlocked(&self) -> Result<RuntimeWorkersFile> {
        let path = self.path();
        if !path.exists() {
            return Ok(RuntimeWorkersFile {
                version: WORKERS_FILE_VERSION,
                workers: Vec::new(),
            });
        }
        let mut file: RuntimeWorkersFile = serde_json::from_slice(&std::fs::read(path)?)?;
        if file.version == 0 {
            file.version = WORKERS_FILE_VERSION;
        }
        Ok(file)
    }

    fn write_file_unlocked(&self, file: &RuntimeWorkersFile) -> Result<()> {
        let path = self.path();
        let parent = path.parent().unwrap_or_else(|| Path::new("."));
        std::fs::create_dir_all(parent)?;
        let tmp = path.with_extension("json.tmp");
        std::fs::write(&tmp, serde_json::to_vec_pretty(file)?)?;
        std::fs::rename(tmp, path)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use tempfile::tempdir;

    use super::*;
    use crate::team_mode::tracing_capture::capture_events;

    #[test]
    fn service_restart_marks_live_workers_dormant() {
        let dir = tempdir().unwrap();
        let store = RuntimeWorkerStore::new(dir.path());
        store
            .upsert_state("team", "worker", "team__worker", None, STATE_RUNNING, None)
            .unwrap();

        let changed = store.mark_service_restart_dormant().unwrap();

        assert_eq!(changed, 1);
        assert_eq!(
            store.state_for("team", "worker").unwrap().as_deref(),
            Some(STATE_DORMANT)
        );
    }

    #[test]
    fn crash_transition_is_idempotent_per_run() {
        let dir = tempdir().unwrap();
        let store = RuntimeWorkerStore::new(dir.path());
        store
            .upsert_state("team", "worker", "team__worker", None, STATE_STARTING, None)
            .unwrap();
        store
            .upsert_state("team", "worker", "team__worker", None, STATE_RUNNING, None)
            .unwrap();

        let first = store
            .mark_crashed_if_live("team", "worker", "pipe closed".into(), None)
            .unwrap();
        let second = store
            .mark_crashed_if_live("team", "worker", "pipe closed".into(), None)
            .unwrap();

        assert!(first.is_some());
        assert!(second.is_none());
        assert_eq!(store.pending_crash_notifications().unwrap().len(), 1);
    }

    #[test]
    fn verified_legacy_daemon_state_migrates_only_resumable_owned_worker() {
        let dir = tempdir().unwrap();
        let store = RuntimeWorkerStore::new(dir.path());
        store
            .upsert_state(
                "team",
                "worker",
                "key",
                Some("codex".into()),
                STATE_STARTING,
                None,
            )
            .unwrap();
        store
            .update_file(|file| {
                let worker = &mut file.workers[0];
                worker.state = STATE_DEAD.into();
                worker.daemon_pid = Some(42);
                worker.note = Some("daemon restarted; previous process ownership was lost".into());
                Ok(())
            })
            .unwrap();
        let resumable = HashSet::from([("team".to_string(), "worker".to_string())]);

        assert_eq!(
            store
                .migrate_verified_legacy_daemon_workers_dormant(42, &resumable)
                .unwrap(),
            1
        );
        let file = store.read_file().unwrap();
        assert_eq!(file.version, WORKERS_FILE_VERSION);
        assert_eq!(file.workers[0].state, STATE_DORMANT);
        assert_eq!(file.workers[0].daemon_pid, None);
    }

    #[test]
    fn runtime_worker_upsert_emits_state_change_info_log() {
        let mut last_events = Vec::new();
        let event = (0..25)
            .find_map(|_| {
                let dir = tempdir().unwrap();
                let store = RuntimeWorkerStore::new(dir.path());
                let (result, events) = capture_events(|| {
                    store.upsert_state(
                        "team",
                        "worker",
                        "team__worker",
                        Some("codex".into()),
                        STATE_RUNNING,
                        Some("spawned by worker_add".into()),
                    )
                });
                result.unwrap();
                let event = events
                    .iter()
                    .find(|event| event.field("event") == Some("runtime_worker.state_change"))
                    .cloned();
                last_events = events;
                event
            })
            .unwrap_or_else(|| {
                panic!(
                    "runtime worker state_change log should be emitted; last captured events: {last_events:?}"
                )
            });
        assert_eq!(event.field("team_id"), Some("team"));
        assert_eq!(event.field("worker_name"), Some("worker"));
        assert_eq!(event.field("prev_state"), Some("absent"));
        assert_eq!(event.field("new_state"), Some(STATE_RUNNING));
        assert_eq!(event.field("reason"), Some("spawned by worker_add"));
        assert_eq!(event.field("adapter"), Some("Some(\"codex\")"));
        assert_eq!(event.field("spawn_key"), Some("team__worker"));
    }
}
