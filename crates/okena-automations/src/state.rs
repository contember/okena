//! What the daemon remembers between ticks and across restarts:
//! `<profile>/automations_state.json`.

use std::collections::BTreeMap;
use std::path::Path;

use serde::{Deserialize, Serialize};

use crate::github::RunEvent;
use crate::intake::IntakeEntry;
use crate::loops::LoopState;

/// Run history kept per job, newest first.
pub const RUNS_KEPT: usize = 20;

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationsState {
    pub jobs: BTreeMap<String, JobState>,
    pub intake: Vec<IntakeEntry>,
    /// Looped sessions: running ones, and the newest finished.
    pub loops: Vec<LoopState>,
    /// The next turn in `loops.merge.reviewers`.
    pub reviewer_rotation: usize,
    /// This machine's orchestrator session and the wakes sessions set.
    pub orchestrator: crate::orchestrator::OrchestratorState,
    /// Project runs: active ones, then the newest that ended.
    pub runs: Vec<okena_core::project_run::ProjectRun>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct JobState {
    /// Newest first, at most [`RUNS_KEPT`].
    pub runs: Vec<RunRecord>,
    /// Agent sessions (project ids) this job started that may still be open,
    /// oldest first.
    pub sessions: Vec<String>,
    /// Firings appended into the newest session since it started.
    pub append_count: u32,
    /// A firing waiting for the newest session's agent to go idle.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pending: Option<Pending>,
    /// Per watch key, the run ids already looked at.
    pub github_seen: BTreeMap<String, Vec<u64>>,
    /// Unix seconds of the last GitHub poll.
    pub last_polled_at: Option<i64>,
    pub last_poll_error: Option<String>,
    /// `YYYY-MM-DDTHH:MM` of the last scheduled firing, so a restart inside
    /// that minute does not fire it again.
    pub last_fired_minute: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Pending {
    pub since: String,
    pub trigger: String,
    pub events: Vec<RunEvent>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct RunRecord {
    pub started_at: String,
    pub status: RunStatus,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// What fired it and anything worth knowing.
    #[serde(default)]
    pub detail: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    Launched,
    Appended,
    Held,
    Skipped,
    Error,
}

impl JobState {
    pub fn record(&mut self, run: RunRecord) {
        // A held firing that is held again is one row, not one a minute.
        if run.status == RunStatus::Held
            && self
                .runs
                .first()
                .is_some_and(|r| r.status == RunStatus::Held)
        {
            self.runs[0] = run;
            return;
        }
        self.runs.insert(0, run);
        self.runs.truncate(RUNS_KEPT);
    }

    /// Merge `events` into the held firing, oldest run first, once each.
    pub fn hold(&mut self, now: &str, trigger: &str, events: Vec<RunEvent>) {
        let pending = self.pending.get_or_insert_with(|| Pending {
            since: now.to_string(),
            trigger: trigger.to_string(),
            events: Vec::new(),
        });
        for e in events {
            if !pending.events.iter().any(|p| p.run_id == e.run_id) {
                pending.events.push(e);
            }
        }
        pending.events.sort_by_key(|e| e.run_id);
    }
}

impl AutomationsState {
    /// The state at `path`; empty when it is missing or unreadable, which
    /// costs a re-baseline of GitHub watches and nothing else.
    pub fn load(path: &Path) -> Self {
        match std::fs::read_to_string(path) {
            Ok(text) => serde_json::from_str(&text).unwrap_or_else(|e| {
                log::warn!(
                    "[automations] {} is unreadable, starting empty: {e}",
                    path.display()
                );
                Self::default()
            }),
            Err(_) => Self::default(),
        }
    }

    /// Write it whole, through a temporary file, so a crash never leaves half.
    pub fn save(&self, path: &Path) -> std::io::Result<()> {
        let tmp = path.with_extension("json.tmp");
        let mut text = serde_json::to_string_pretty(self).map_err(std::io::Error::other)?;
        text.push('\n');
        std::fs::write(&tmp, text)?;
        std::fs::rename(&tmp, path)
    }

    /// Drop the state of jobs no longer configured.
    pub fn retain_jobs(&mut self, keys: &[String]) {
        self.jobs.retain(|k, _| keys.contains(k));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rec(status: RunStatus, detail: &str) -> RunRecord {
        RunRecord {
            started_at: "t".into(),
            status,
            session: None,
            detail: detail.into(),
        }
    }

    #[test]
    fn history_is_capped_and_holds_collapse() {
        let mut s = JobState::default();
        for i in 0..25 {
            s.record(rec(RunStatus::Launched, &i.to_string()));
        }
        assert_eq!(s.runs.len(), RUNS_KEPT);
        assert_eq!(s.runs[0].detail, "24");
        s.record(rec(RunStatus::Held, "a"));
        s.record(rec(RunStatus::Held, "b"));
        assert_eq!(s.runs[0].detail, "b");
        assert_eq!(s.runs[1].detail, "24");
    }

    #[test]
    fn state_round_trips_through_a_file() {
        let dir = std::env::temp_dir().join(format!("okena-automations-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("automations_state.json");
        let mut state = AutomationsState::default();
        state
            .jobs
            .entry("qa".into())
            .or_default()
            .github_seen
            .insert("main.yml@main".into(), vec![3, 2]);
        state.save(&path).unwrap();
        assert_eq!(AutomationsState::load(&path), state);
        std::fs::write(&path, "not json").unwrap();
        assert_eq!(AutomationsState::load(&path), AutomationsState::default());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
