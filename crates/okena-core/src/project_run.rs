//! A project run: every ticket of one Linear project (an OpenSpec change's
//! tickets, as `/build` files them) built by agents in dependency order, a
//! few at a time, with the Verify ticket's QA last.
//!
//! These are the wire types: what the daemon keeps in
//! `automations_state.json` and answers `ProjectRunStatus` with. What a run
//! decides each minute is `okena_automations::project_run`; the daemon's
//! automations loop does the I/O. See
//! `docs/reference/automations.md#project-runs`.

use crate::agent_loop::{LoopGoal, LoopPhase};
use crate::tasks::TaskState;
use serde::{Deserialize, Serialize};

/// Workers at once when the form says nothing.
pub const DEFAULT_PARALLEL: usize = 3;
/// The most workers a run may keep going.
pub const MAX_PARALLEL: usize = 12;
/// QA rounds before a run gives up.
pub const DEFAULT_QA_ROUNDS: u32 = 3;

fn default_parallel() -> usize {
    DEFAULT_PARALLEL
}

fn default_qa_rounds() -> u32 {
    DEFAULT_QA_ROUNDS
}

/// What a person asked for when they started the run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRunSpec {
    /// The task connection the project lives in (`linear`, or a connection id).
    pub provider: String,
    /// The project's provider id.
    pub group_id: String,
    #[serde(default)]
    pub group_name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub group_url: Option<String>,
    /// The OpenSpec change the project carries, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub change: Option<String>,
    /// The repository the tickets are built in: a project on the daemon by
    /// id, name or path. Empty: `automations.intake.projects` by team.
    #[serde(default)]
    pub repo: String,
    #[serde(default = "default_parallel")]
    pub max_parallel: usize,
    /// Where each worker's loop carries its PR.
    #[serde(default)]
    pub goal: LoopGoal,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_command: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// The Verify ticket by key, when the caller knows it (the change's
    /// `SpecChangeStatus::verify`). Else told apart by its title.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub verify: Option<String>,
    #[serde(default = "default_qa_rounds")]
    pub max_qa_rounds: u32,
    /// Hold build tickets until a wireframe of the change is approved, even
    /// when no session on the change said one is wanted
    /// (`docs/reference/wireframes.md`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub wireframe: bool,
}

impl ProjectRunSpec {
    pub fn new(provider: impl Into<String>, group_id: impl Into<String>) -> Self {
        Self {
            provider: provider.into(),
            group_id: group_id.into(),
            group_name: String::new(),
            group_url: None,
            change: None,
            repo: String::new(),
            max_parallel: DEFAULT_PARALLEL,
            goal: LoopGoal::default(),
            agent_command: None,
            model: None,
            verify: None,
            max_qa_rounds: DEFAULT_QA_ROUNDS,
            wireframe: false,
        }
    }
}

/// Where the run as a whole is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunStatus {
    /// Starting tickets as they become ready.
    #[default]
    Running,
    /// Following what runs, starting nothing new.
    Paused,
    /// Ended by a person. Agents already working are left to finish.
    Stopped,
    /// QA passed, or every ticket finished when there is no Verify ticket.
    Done,
    /// QA failed more times than the run allows.
    Failed,
    /// A status a newer daemon wrote.
    #[serde(other)]
    Unknown,
}

impl RunStatus {
    /// Still followed each minute.
    pub const fn is_active(self) -> bool {
        matches!(self, RunStatus::Running | RunStatus::Paused)
    }

    pub const fn label(self) -> &'static str {
        match self {
            RunStatus::Running => "running",
            RunStatus::Paused => "paused",
            RunStatus::Stopped => "stopped",
            RunStatus::Done => "done",
            RunStatus::Failed => "failed",
            RunStatus::Unknown => "unknown",
        }
    }
}

/// What a ticket is to the run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketRole {
    /// A task group of the change: built by a worker.
    #[default]
    Build,
    /// The Verify ticket: QA, once every build is done.
    Verify,
    /// Filed after a failed QA round: built like any other, then QA again.
    Fix,
}

/// Where one ticket is in the run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum TicketPhase {
    /// A ticket it is blocked by is not finished yet.
    #[default]
    Waiting,
    /// Ready, waiting for a free worker.
    Queued,
    /// Its start was sent.
    Starting,
    /// An agent is on it, no PR yet.
    Building,
    /// Its PR is open: CI and reviews.
    InReview,
    /// It reached the run's goal, or was closed done.
    Done,
    Failed,
    /// Cancelled in the provider, or skipped by a person.
    Skipped,
    /// Someone else owns it (the label intake, another machine): followed
    /// by its state only.
    External,
    #[serde(other)]
    Unknown,
}

impl TicketPhase {
    /// An agent of the run is on it.
    pub const fn is_working(self) -> bool {
        matches!(
            self,
            TicketPhase::Starting | TicketPhase::Building | TicketPhase::InReview
        )
    }

    /// Nothing more will happen to it unless a person says so.
    pub const fn is_finished(self) -> bool {
        matches!(
            self,
            TicketPhase::Done | TicketPhase::Failed | TicketPhase::Skipped
        )
    }

    /// Counts as finished for whatever it blocks.
    pub const fn unblocks(self) -> bool {
        matches!(self, TicketPhase::Done | TicketPhase::Skipped)
    }

    pub const fn label(self) -> &'static str {
        match self {
            TicketPhase::Waiting => "waiting on blockers",
            TicketPhase::Queued => "queued",
            TicketPhase::Starting => "starting",
            TicketPhase::Building => "building",
            TicketPhase::InReview => "PR open",
            TicketPhase::Done => "done",
            TicketPhase::Failed => "failed",
            TicketPhase::Skipped => "skipped",
            TicketPhase::External => "elsewhere",
            TicketPhase::Unknown => "unknown",
        }
    }
}

/// A ticket another ticket waits on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Blocker {
    pub issue_id: String,
    pub key: String,
    /// Its state in the provider when last read.
    pub state: TaskState,
}

/// One ticket of the run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunTicket {
    /// The provider's id.
    pub issue_id: String,
    pub key: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    #[serde(default)]
    pub role: TicketRole,
    #[serde(default)]
    pub phase: TicketPhase,
    /// The provider's state when last read.
    #[serde(default = "unknown_state")]
    pub state: TaskState,
    #[serde(default)]
    pub state_name: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub blocked_by: Vec<Blocker>,
    /// The agent session on it (daemon project id), once started.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub branch: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    /// Its loop's phase, as the session shows it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub loop_phase: Option<LoopPhase>,
    /// Starts the run made for it.
    #[serde(default)]
    pub attempts: u32,
    /// Why it failed or was skipped.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    /// A person asked for it now: it ignores its blockers and the worker cap.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub start_now: bool,
    /// Unix seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<i64>,
    /// Whether its outcome has been written to the ticket (labels, comment).
    #[serde(default)]
    pub synced: bool,
}

fn unknown_state() -> TaskState {
    TaskState::Unknown
}

impl RunTicket {
    pub fn new(issue_id: impl Into<String>, key: impl Into<String>) -> Self {
        Self {
            issue_id: issue_id.into(),
            key: key.into(),
            title: String::new(),
            url: String::new(),
            role: TicketRole::Build,
            phase: TicketPhase::Waiting,
            state: TaskState::Unknown,
            state_name: String::new(),
            blocked_by: Vec::new(),
            session: None,
            branch: String::new(),
            pr_url: None,
            loop_phase: None,
            attempts: 0,
            reason: String::new(),
            start_now: false,
            started_at: None,
            finished_at: None,
            synced: true,
        }
    }

    /// The keys it still waits on, given the run's own tickets.
    pub fn open_blockers<'a>(&'a self, run: &'a [RunTicket]) -> Vec<&'a str> {
        self.blocked_by
            .iter()
            .filter(|b| match run.iter().find(|t| t.issue_id == b.issue_id) {
                Some(t) => !t.phase.unblocks() && !t.state.is_closed(),
                None => !b.state.is_closed(),
            })
            .map(|b| b.key.as_str())
            .collect()
    }
}

/// Where QA is.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QaPhase {
    /// Builds are still going.
    #[default]
    Waiting,
    /// The QA agent is testing.
    Testing,
    Passed,
    /// The last round failed: fixes are being filed and built.
    Failed,
    /// The QA session went away without a verdict.
    Abandoned,
    /// Failed `max_qa_rounds` times.
    GaveUp,
    #[serde(other)]
    Unknown,
}

impl QaPhase {
    pub const fn label(self) -> &'static str {
        match self {
            QaPhase::Waiting => "waiting for the builds",
            QaPhase::Testing => "testing",
            QaPhase::Passed => "passed",
            QaPhase::Failed => "failed: fixing",
            QaPhase::Abandoned => "stopped without a verdict",
            QaPhase::GaveUp => "gave up",
            QaPhase::Unknown => "unknown",
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct QaState {
    pub phase: QaPhase,
    /// QA rounds started.
    pub rounds: u32,
    /// The QA agent's session.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The verification run last judged, by id, so a verdict counts once.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub judged: Option<String>,
    /// The last verdict's summary, or its failed steps.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub summary: Option<String>,
    /// The steps that failed in the last round.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub failed_steps: Vec<String>,
    /// Tickets the project had when the last round failed: anything newer is
    /// a fix.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub known: Vec<String>,
    /// The run filed a fix itself for the last failed round.
    pub fix_filed: bool,
    /// Minutes the failed round has waited for the agent's own fix tickets.
    pub waited: u32,
}

/// A line a person added for every worker started after it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunNote {
    /// Unix seconds.
    pub at: i64,
    pub text: String,
}

/// Something that happened, for the run's log.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct RunEvent {
    pub at: i64,
    pub text: String,
}

/// Events kept per run, newest first.
pub const EVENTS_KEPT: usize = 40;

/// One run.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectRun {
    pub id: String,
    pub spec: ProjectRunSpec,
    #[serde(default)]
    pub status: RunStatus,
    #[serde(default)]
    pub tickets: Vec<RunTicket>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub notes: Vec<RunNote>,
    #[serde(default)]
    pub qa: QaState,
    /// The session every agent of the run is nested under (`started_by`):
    /// the run's own lead (see [`ProjectRun::lead_opened`]). A run from
    /// before leads used the first worker it started that was still open.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub lead: Option<String>,
    /// The run opened its own lead session, an orchestrator scoped to this
    /// run in the repository's main checkout. Stays set once it was opened:
    /// a lead a person closed is not opened again, and the run goes on
    /// without one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub lead_opened: bool,
    /// The repository's project on the daemon, and its path.
    #[serde(default)]
    pub repo_id: String,
    #[serde(default)]
    pub repo_path: String,
    /// The machine it runs on, by name.
    #[serde(default)]
    pub host: String,
    pub created_at: i64,
    #[serde(default)]
    pub updated_at: i64,
    /// The last thing that went wrong reading or starting, until it works.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_error: Option<String>,
    /// Newest first, at most [`EVENTS_KEPT`].
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<RunEvent>,
    /// What the run's build tickets wait on while the change wants a
    /// wireframe no person approved yet ("waiting on wireframe review").
    /// `None`: nothing; refreshed every minute.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wireframe_gate: Option<String>,
}

impl ProjectRun {
    pub fn new(id: impl Into<String>, spec: ProjectRunSpec, now: i64) -> Self {
        Self {
            id: id.into(),
            spec,
            status: RunStatus::Running,
            tickets: Vec::new(),
            notes: Vec::new(),
            qa: QaState::default(),
            lead: None,
            lead_opened: false,
            repo_id: String::new(),
            repo_path: String::new(),
            host: String::new(),
            created_at: now,
            updated_at: now,
            last_error: None,
            events: Vec::new(),
            wireframe_gate: None,
        }
    }

    pub fn ticket(&self, key_or_id: &str) -> Option<&RunTicket> {
        self.tickets
            .iter()
            .find(|t| t.key.eq_ignore_ascii_case(key_or_id) || t.issue_id == key_or_id)
    }

    pub fn ticket_mut(&mut self, key_or_id: &str) -> Option<&mut RunTicket> {
        self.tickets
            .iter_mut()
            .find(|t| t.key.eq_ignore_ascii_case(key_or_id) || t.issue_id == key_or_id)
    }

    pub fn verify(&self) -> Option<&RunTicket> {
        self.tickets.iter().find(|t| t.role == TicketRole::Verify)
    }

    /// Record `text` in the log.
    pub fn log(&mut self, now: i64, text: impl Into<String>) {
        self.events.insert(
            0,
            RunEvent {
                at: now,
                text: text.into(),
            },
        );
        self.events.truncate(EVENTS_KEPT);
    }

    /// The tickets counted by phase, in a fixed order, phases with none left
    /// out: `[("building", 2), ("done", 3)]`.
    pub fn counts(&self) -> Vec<(TicketPhase, usize)> {
        const ORDER: [TicketPhase; 9] = [
            TicketPhase::Failed,
            TicketPhase::Starting,
            TicketPhase::Building,
            TicketPhase::InReview,
            TicketPhase::Queued,
            TicketPhase::Waiting,
            TicketPhase::External,
            TicketPhase::Done,
            TicketPhase::Skipped,
        ];
        ORDER
            .iter()
            .map(|p| (*p, self.tickets.iter().filter(|t| t.phase == *p).count()))
            .filter(|(_, n)| *n > 0)
            .collect()
    }

    /// Finished and total build tickets (the Verify ticket aside).
    pub fn progress(&self) -> (usize, usize) {
        let builds: Vec<&RunTicket> = self
            .tickets
            .iter()
            .filter(|t| t.role != TicketRole::Verify)
            .collect();
        (
            builds.iter().filter(|t| t.phase.unblocks()).count(),
            builds.len(),
        )
    }

    /// What needs a person, most urgent first, in a line each.
    pub fn attention(&self) -> Vec<String> {
        let mut out = Vec::new();
        for t in self
            .tickets
            .iter()
            .filter(|t| t.phase == TicketPhase::Failed)
        {
            let why = if t.reason.is_empty() {
                String::new()
            } else {
                format!(": {}", t.reason)
            };
            out.push(format!("{} failed{why}", t.key));
        }
        match self.qa.phase {
            QaPhase::Abandoned => out.push("QA stopped without a verdict".to_string()),
            QaPhase::GaveUp => out.push(format!(
                "QA failed {} times; the run gave up",
                self.qa.rounds
            )),
            _ => {}
        }
        if let Some(e) = &self.last_error {
            out.push(e.clone());
        }
        out
    }
}

/// The run a project shows: the active one, else the one changed last.
pub fn shown(runs: Vec<ProjectRun>) -> Option<ProjectRun> {
    let active = runs.iter().position(|r| r.status.is_active());
    match active {
        Some(i) => runs.into_iter().nth(i),
        None => runs.into_iter().max_by_key(|r| r.updated_at),
    }
}

/// The `AgentPurpose::Automation` job a run's lead session carries:
/// `project-run:<run id>`.
pub fn lead_job(run_id: &str) -> String {
    format!("project-run:{run_id}")
}

/// What a person does to a run.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum RunControl {
    Pause,
    Resume,
    Stop,
    /// Keep up to this many workers going.
    SetParallel {
        max_parallel: usize,
    },
    /// Start a failed ticket again, with a new agent.
    Retry {
        ticket: String,
    },
    /// Leave a ticket out: it counts as finished for what it blocks.
    Skip {
        ticket: String,
    },
    /// Start a ticket now, whatever its blockers and the worker cap say.
    StartNow {
        ticket: String,
    },
    /// A line every worker started from now on is told.
    Note {
        text: String,
    },
    /// Send a message to the agent on a ticket.
    Message {
        ticket: String,
        text: String,
    },
    /// Run QA again after it stopped, failed or gave up.
    RetryQa,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_spec_from_an_older_client_takes_the_defaults() {
        let spec: ProjectRunSpec = serde_json::from_value(serde_json::json!({
            "provider": "linear", "group_id": "p1",
        }))
        .unwrap();
        assert_eq!(spec, ProjectRunSpec::new("linear", "p1"));
    }

    #[test]
    fn unknown_values_from_a_newer_daemon_still_read() {
        let t: RunTicket = serde_json::from_value(serde_json::json!({
            "issue_id": "i", "key": "ENG-1", "phase": "teleporting", "role": "build",
        }))
        .unwrap();
        assert_eq!(t.phase, TicketPhase::Unknown);
        let s: RunStatus = serde_json::from_value(serde_json::json!("hibernating")).unwrap();
        assert_eq!(s, RunStatus::Unknown);
    }

    #[test]
    fn a_control_is_tagged_by_kind() {
        let c: RunControl = serde_json::from_value(serde_json::json!({
            "kind": "message", "ticket": "ENG-2", "text": "use the new client",
        }))
        .unwrap();
        assert_eq!(
            c,
            RunControl::Message {
                ticket: "ENG-2".into(),
                text: "use the new client".into()
            }
        );
        assert_eq!(
            serde_json::to_value(RunControl::SetParallel { max_parallel: 2 }).unwrap(),
            serde_json::json!({ "kind": "set_parallel", "max_parallel": 2 })
        );
    }

    #[test]
    fn blockers_open_until_finished_in_the_run_or_closed_outside_it() {
        let mut a = RunTicket::new("a", "ENG-1");
        a.phase = TicketPhase::Building;
        let mut b = RunTicket::new("b", "ENG-2");
        b.blocked_by = vec![
            Blocker {
                issue_id: "a".into(),
                key: "ENG-1".into(),
                state: TaskState::InProgress,
            },
            Blocker {
                issue_id: "x".into(),
                key: "OPS-9".into(),
                state: TaskState::Done,
            },
        ];
        let run = vec![a.clone(), b.clone()];
        assert_eq!(b.open_blockers(&run), vec!["ENG-1"]);
        a.phase = TicketPhase::Done;
        assert!(b.open_blockers(&[a, b.clone()]).is_empty());
    }

    #[test]
    fn counts_progress_and_attention() {
        let mut run = ProjectRun::new("r", ProjectRunSpec::new("linear", "p"), 0);
        let mut a = RunTicket::new("a", "ENG-1");
        a.phase = TicketPhase::Done;
        let mut b = RunTicket::new("b", "ENG-2");
        b.phase = TicketPhase::Failed;
        b.reason = "closed without a PR".into();
        let mut v = RunTicket::new("v", "ENG-3");
        v.role = TicketRole::Verify;
        run.tickets = vec![a, b, v];
        assert_eq!(run.progress(), (1, 2));
        assert_eq!(
            run.counts(),
            vec![
                (TicketPhase::Failed, 1),
                (TicketPhase::Waiting, 1),
                (TicketPhase::Done, 1)
            ]
        );
        assert_eq!(run.attention(), vec!["ENG-2 failed: closed without a PR"]);
    }
}
