//! The automations loop: scheduled and GitHub-triggered agent runs, the
//! Linear label intake, PR auto-approve and Slack notifications.
//!
//! One task in the daemon's LocalSet. It wakes at each minute boundary (and
//! on an `automations_*` action), reads `settings.automations`, and does
//! everything else through the same `ActionRequest`s a client sends, over
//! the daemon's own bridge into its command loop, so a run started here gets
//! the locking, hooks and session bookkeeping a click would. Blocking I/O
//! (gh, Linear, Slack) goes to the blocking pool. What it remembers is in
//! `<profile>/automations_state.json`. The pure part, and what each piece
//! means, is the `okena-automations` crate; see
//! `docs/reference/automations.md`.

mod approve;
mod chores;
pub(crate) mod gh;
pub mod integrations;
mod intake;
mod jobs;
mod loops;
pub mod my_prs;
mod orchestrator;
pub mod project_run;
pub(crate) mod slack;

use std::path::PathBuf;
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use okena_automations::state::AutomationsState;
use okena_automations::{AutomationsConfig, SlackConfig};
use okena_core::agent_activity::AgentActivity;
use okena_core::api::{ActionRequest, CommandResult};
use okena_hooks::{HookMonitor, HookRunner};
use okena_remote_server::bridge::{BridgeMessage, BridgeSender, RemoteCommand};
use okena_workspace::persistence::AppSettings;
use okena_workspace::state::Workspace;
use parking_lot::Mutex;
use tokio::sync::{mpsc, oneshot, watch};

use crate::agent_activity::AgentActivityTracker;
use crate::workspace_cx::DaemonWorkspaceCx;

const STATE_FILE: &str = "automations_state.json";

/// The task connection the intake reads (and claims made without a
/// connection of their own fall back to).
pub fn intake_connection(config: &AutomationsConfig) -> String {
    intake::connection(config)
}

/// What an `automations_*` action asks the loop.
pub enum Request {
    Status(oneshot::Sender<serde_json::Value>),
    RunJob {
        job: String,
        reply: oneshot::Sender<Result<serde_json::Value, String>>,
    },
    RunIntake {
        dry_run: bool,
        reply: oneshot::Sender<Result<serde_json::Value, String>>,
    },
    RunApprove {
        dry_run: bool,
        reply: oneshot::Sender<Result<serde_json::Value, String>>,
    },
    /// Loop a session toward `goal` (empty: the default), or stop (`None`).
    LoopSet {
        project_id: String,
        goal: Option<String>,
        reply: oneshot::Sender<Result<serde_json::Value, String>>,
    },
    LoopStatus(oneshot::Sender<serde_json::Value>),
    /// Who could review a session's PR, for the picker.
    PrReviewCandidates {
        project_id: String,
        pr_url: String,
        reply: oneshot::Sender<Result<serde_json::Value, String>>,
    },
    /// Get a session's PR reviewed and loop it to merged.
    PrRequestReview {
        project_id: String,
        pr_url: String,
        reviewer: Option<String>,
        reply: oneshot::Sender<Result<serde_json::Value, String>>,
    },
    /// A tool call from the agent in `terminal_id`, checked against the
    /// orchestrator's mode.
    OrchestratorTool {
        terminal_id: String,
        tool: String,
        args: serde_json::Value,
        reply: oneshot::Sender<Result<serde_json::Value, String>>,
    },
    OrchestratorOpen(oneshot::Sender<Result<serde_json::Value, String>>),
    OrchestratorStatus(oneshot::Sender<serde_json::Value>),
    /// Start a project run; replies with it, then runs its first minute.
    ProjectRunStart {
        spec: okena_core::project_run::ProjectRunSpec,
        reply: oneshot::Sender<Result<serde_json::Value, String>>,
    },
    /// Steer a project run; replies with it, then runs a minute of it.
    ProjectRunControl {
        run_id: String,
        control: okena_core::project_run::RunControl,
        reply: oneshot::Sender<Result<serde_json::Value, String>>,
    },
}

static REQUESTS: OnceLock<mpsc::UnboundedSender<Request>> = OnceLock::new();

/// Ask the running loop something; an error when there is none.
pub async fn ask<T>(make: impl FnOnce(oneshot::Sender<T>) -> Request) -> Result<T, String> {
    let tx = REQUESTS
        .get()
        .ok_or("automations are not running in this daemon")?;
    let (reply, answer) = oneshot::channel();
    tx.send(make(reply))
        .map_err(|_| "the automations loop has stopped".to_string())?;
    answer
        .await
        .map_err(|_| "the automations loop did not answer".to_string())
}

/// What the loop works with.
pub struct Engine {
    pub workspace: Arc<Mutex<Workspace>>,
    pub settings: Arc<Mutex<AppSettings>>,
    pub bridge: BridgeSender,
    pub activity: Arc<AgentActivityTracker>,
    pub hook_monitor: Option<HookMonitor>,
    /// For writing a loop's summary onto its session and telling clients.
    workspace_tick: watch::Sender<u64>,
    hook_runner: Option<HookRunner>,
    pub state: AutomationsState,
    state_path: Option<PathBuf>,
    /// The last intake round, unix seconds.
    intake_at: i64,
    /// The last auto-approve pass, unix seconds.
    approve_at: i64,
    /// The last main pull, unix seconds.
    main_pull_at: i64,
    /// What the last intake round and auto-approve pass did, for status.
    pub last_intake: Option<serde_json::Value>,
    pub last_approve: Option<serde_json::Value>,
}

impl Engine {
    /// The agent CLI a session the automations start runs: the one asked
    /// for, else the harness default, else `claude`. Without the last step a
    /// machine with no default set got a bare shell where its agent should
    /// be, in a session nobody is watching to notice.
    pub fn agent_command(&self, asked: Option<&str>) -> String {
        let configured = self.settings.lock().harness.agent_command.clone();
        pick_agent_command(asked, configured.as_deref())
    }

    /// Text a person wrote, with partials from this machine's knowledge
    /// roots filled in. A placeholder that names nothing stays as written.
    pub fn render_text(&self, template: &str, vars: &okena_knowledge::prompts::Vars<'_>) -> String {
        let projects = self.workspace.lock().data.projects.clone();
        let settings = self.settings.lock().clone();
        let out = okena_app_core::workspace::actions::execute::automation_prompts::text(
            &projects, &settings, template, vars,
        );
        if !out.unknown.is_empty() {
            log::warn!("[automations] prompt names unknown {:?}", out.unknown);
        }
        out.text
    }

    /// `flow`'s brief, from this machine's knowledge roots or okena's own.
    pub fn render_flow(
        &self,
        flow: okena_knowledge::prompts::Flow,
        vars: &okena_knowledge::prompts::Vars<'_>,
    ) -> String {
        let projects = self.workspace.lock().data.projects.clone();
        let settings = self.settings.lock().clone();
        okena_app_core::workspace::actions::execute::automation_prompts::brief(
            &projects, &settings, flow, vars,
        )
        .rendered
        .text
    }
}

pub async fn run_automations(
    workspace: Arc<Mutex<Workspace>>,
    settings: Arc<Mutex<AppSettings>>,
    bridge: BridgeSender,
    activity: Arc<AgentActivityTracker>,
    hook_monitor: Option<HookMonitor>,
    workspace_tick: watch::Sender<u64>,
    hook_runner: Option<HookRunner>,
) {
    let (tx, mut rx) = mpsc::unbounded_channel();
    if REQUESTS.set(tx).is_err() {
        log::warn!("[automations] a second loop was started; this one stays idle");
        return;
    }
    let state_path = okena_core::profiles::try_current().map(|p| p.root.join(STATE_FILE));
    let state = state_path
        .as_deref()
        .map(AutomationsState::load)
        .unwrap_or_default();
    project_run::publish(&state.runs);
    let mut engine = Engine {
        workspace,
        settings,
        bridge,
        activity,
        hook_monitor,
        workspace_tick,
        hook_runner,
        state,
        state_path,
        intake_at: 0,
        approve_at: 0,
        main_pull_at: 0,
        last_intake: None,
        last_approve: None,
    };
    // Let the daemon restore its sessions before the first look at them.
    tokio::time::sleep(Duration::from_secs(5)).await;
    loop {
        tokio::select! {
            _ = tokio::time::sleep(until_next_minute()) => {
                engine.minute().await;
            }
            request = rx.recv() => {
                let Some(request) = request else { return };
                engine.answer(request).await;
            }
        }
    }
}

/// From now to one second past the next minute boundary.
fn until_next_minute() -> Duration {
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default();
    let into = now.as_millis() % 60_000;
    Duration::from_millis((60_000 - into + 1_000) as u64)
}

pub fn now_secs() -> i64 {
    jiff::Timestamp::now().as_second()
}

pub fn now_rfc3339() -> String {
    jiff::Timestamp::now()
        .round(jiff::Unit::Second)
        .unwrap_or(jiff::Timestamp::now())
        .to_string()
}

impl Engine {
    pub fn config(&self) -> AutomationsConfig {
        self.settings.lock().automations.clone()
    }

    async fn minute(&mut self) {
        // Claims made by hand are followed whether or not automations run.
        crate::claims::tick(&self.workspace).await;
        let config = self.config();
        if !config.enabled {
            return;
        }
        jobs::tick(self, &config).await;
        let now = now_secs();
        if config.intake.enabled
            && now - self.intake_at >= config.intake.interval_seconds.max(30) as i64 - 5
        {
            self.intake_at = now;
            match intake::round(self, &config, false).await {
                Ok(summary) => self.last_intake = Some(summary),
                Err(e) => {
                    log::warn!("[automations] intake: {e}");
                    self.last_intake = Some(serde_json::json!({ "error": e }));
                }
            }
        }
        if config.auto_approve.enabled && now - self.approve_at >= 55 {
            self.approve_at = now;
            self.last_approve = Some(approve::pass(self, &config, false).await);
        }
        if config.fable_fallback {
            chores::fable(self).await;
        }
        if config.main_pull.enabled {
            chores::main_pull(self, &config).await;
        }
        loops::tick(self, &config).await;
        // After the loops, so each worker's loop phase is this minute's.
        self.project_runs_tick(&config).await;
        self.deliver_wakes().await;
        self.save();
    }

    async fn answer(&mut self, request: Request) {
        let config = self.config();
        match request {
            Request::Status(reply) => {
                let _ = reply.send(self.status(&config));
            }
            Request::RunJob { job, reply } => {
                let result = jobs::run_now(self, &config, &job).await;
                self.save();
                let _ = reply.send(result);
            }
            Request::RunIntake { dry_run, reply } => {
                let result = intake::round(self, &config, dry_run).await;
                if !dry_run {
                    self.intake_at = now_secs();
                    if let Ok(summary) = &result {
                        self.last_intake = Some(summary.clone());
                    }
                    self.save();
                }
                let _ = reply.send(result);
            }
            Request::RunApprove { dry_run, reply } => {
                let summary = approve::pass(self, &config, dry_run).await;
                if !dry_run {
                    self.approve_at = now_secs();
                    self.last_approve = Some(summary.clone());
                }
                let _ = reply.send(match summary.get("error").and_then(|e| e.as_str()) {
                    Some(e) => Err(e.to_string()),
                    None => Ok(summary),
                });
            }
            Request::LoopSet {
                project_id,
                goal,
                reply,
            } => {
                let result = self
                    .set_loop(&config, &project_id, goal.as_deref(), None)
                    .await;
                self.save();
                let _ = reply.send(result);
            }
            Request::LoopStatus(reply) => {
                let _ = reply.send(self.loop_status(&config));
            }
            Request::PrReviewCandidates {
                project_id,
                pr_url,
                reply,
            } => {
                let result = self.review_candidates(&config, &project_id, &pr_url).await;
                let _ = reply.send(result);
            }
            Request::PrRequestReview {
                project_id,
                pr_url,
                reviewer,
                reply,
            } => {
                let result = self
                    .request_review(&config, &project_id, &pr_url, reviewer.as_deref())
                    .await;
                self.save();
                let _ = reply.send(result);
            }
            Request::OrchestratorTool {
                terminal_id,
                tool,
                args,
                reply,
            } => {
                let result = self
                    .orchestrator_tool(&config, &terminal_id, &tool, &args)
                    .await;
                let _ = reply.send(result);
            }
            Request::OrchestratorOpen(reply) => {
                let _ = reply.send(self.orchestrator_open(&config).await);
            }
            Request::OrchestratorStatus(reply) => {
                let _ = reply.send(self.orchestrator_status(&config));
            }
            Request::ProjectRunStart { spec, reply } => {
                match self.project_run_start(&config, spec).await {
                    Ok(id) => {
                        let run = self.project_run(&id);
                        let _ = reply.send(Ok(serde_json::to_value(run).unwrap_or_default()));
                        // The first minute now, after the answer: starting
                        // worktrees takes a while.
                        self.project_run_tick(&config, &id).await;
                    }
                    Err(e) => {
                        let _ = reply.send(Err(e));
                    }
                }
            }
            Request::ProjectRunControl {
                run_id,
                control,
                reply,
            } => match self.project_run_control(&run_id, control).await {
                Ok(run) => {
                    let _ = reply.send(Ok(serde_json::to_value(&run).unwrap_or_default()));
                    if config.enabled && run.status == okena_core::project_run::RunStatus::Running {
                        self.project_run_tick(&config, &run_id).await;
                    }
                }
                Err(e) => {
                    let _ = reply.send(Err(e));
                }
            },
        }
    }

    fn status(&self, config: &AutomationsConfig) -> serde_json::Value {
        let jobs: Vec<serde_json::Value> = config
            .jobs
            .iter()
            .map(|job| {
                let key = job.key();
                let state = self.state.jobs.get(&key);
                serde_json::json!({
                    "id": key,
                    "name": job.name,
                    "enabled": job.enabled,
                    "problem": job.problem(),
                    "next_run": jobs::next_run(job),
                    "open_sessions": state.map(|s| s.sessions.clone()).unwrap_or_default(),
                    "pending": state.and_then(|s| s.pending.clone()),
                    "last_poll_error": state.and_then(|s| s.last_poll_error.clone()),
                    "runs": state.map(|s| s.runs.clone()).unwrap_or_default(),
                })
            })
            .collect();
        serde_json::json!({
            "enabled": config.enabled,
            "jobs": jobs,
            "intake": {
                "enabled": config.intake.enabled,
                "last_round": self.last_intake,
                "entries": self.state.intake,
            },
            "auto_approve": {
                "enabled": config.auto_approve.enabled,
                "last_pass": self.last_approve,
            },
            "slack": { "configured": slack::configured(&config.slack) },
            "loops": self.loop_status(config),
            "orchestrator": self.orchestrator_status(config),
            "runs": self.state.runs,
        })
    }

    pub fn save(&self) {
        project_run::publish(&self.state.runs);
        if let Some(path) = &self.state_path
            && let Err(e) = self.state.save(path)
        {
            log::warn!("[automations] could not save {}: {e}", path.display());
        }
    }

    /// Run `action` (an `ActionRequest` as JSON) through the command loop.
    pub async fn action(
        &self,
        action: serde_json::Value,
    ) -> Result<Option<serde_json::Value>, String> {
        let request: ActionRequest =
            serde_json::from_value(action).map_err(|e| format!("bad action: {e}"))?;
        let (reply, answer) = oneshot::channel();
        self.bridge
            .send(BridgeMessage {
                command: RemoteCommand::Action(request),
                reply: Some(reply),
            })
            .await
            .map_err(|_| "the daemon is shutting down".to_string())?;
        match answer
            .await
            .map_err(|_| "no answer from the daemon".to_string())?
        {
            CommandResult::Ok(value) => Ok(value),
            CommandResult::Err(e) => Err(e),
            other => Err(format!("unexpected answer: {other:?}")),
        }
    }

    /// A project on this daemon by id, name or path: its id and path.
    /// Agent sessions and worktrees are not projects a run points at.
    pub fn resolve_project(&self, spec: &str) -> Option<(String, String)> {
        let spec = spec.trim();
        let expanded = expand_home(spec);
        let ws = self.workspace.lock();
        let candidates: Vec<_> = ws
            .projects()
            .iter()
            .filter(|p| !p.is_any_agent_session() && p.worktree_info.is_none())
            .collect();
        candidates
            .iter()
            .find(|p| p.id == spec)
            .or_else(|| {
                candidates
                    .iter()
                    .find(|p| p.name.eq_ignore_ascii_case(spec))
            })
            .or_else(|| {
                candidates
                    .iter()
                    .find(|p| p.path.trim_end_matches('/') == expanded.trim_end_matches('/'))
            })
            .map(|p| (p.id.clone(), p.path.clone()))
    }

    /// Which of `sessions` are still open agent sessions, oldest first, and
    /// whether each one's agent is idle at its prompt.
    pub fn live(&self, sessions: &[String]) -> Vec<okena_automations::plan::Live> {
        let activities = self.activity.activities();
        let ws = self.workspace.lock();
        sessions
            .iter()
            .filter_map(|id| {
                let p = ws.project(id)?;
                if p.closed_at.is_some() {
                    return None;
                }
                let idle = p
                    .layout
                    .as_ref()
                    .and_then(|l| l.agent_terminal_id())
                    .and_then(|t| activities.get(&t).copied())
                    .is_some_and(|a| {
                        matches!(
                            a,
                            AgentActivity::Waiting
                                | AgentActivity::ReadyForReview
                                | AgentActivity::Done
                        )
                    });
                Some(okena_automations::plan::Live {
                    session: id.clone(),
                    idle,
                })
            })
            .collect()
    }

    /// Show `summary` on `session`'s card; tell clients only when it changed.
    pub fn set_session_loop(
        &self,
        session: &str,
        summary: Option<okena_core::agent_loop::AgentLoop>,
    ) {
        let mut ws = self.workspace.lock();
        let Some(p) = ws.data.projects.iter_mut().find(|p| p.id == session) else {
            return;
        };
        let agent = p.agent.get_or_insert_with(Default::default);
        if agent.looped == summary {
            return;
        }
        agent.looped = summary;
        let mut cx =
            DaemonWorkspaceCx::new(&self.workspace_tick, &self.hook_runner, &self.hook_monitor);
        ws.notify_data(&mut cx);
    }

    /// A toast on every connected client.
    pub fn toast(&self, toast: okena_state::Toast) {
        if let Some(monitor) = &self.hook_monitor {
            monitor.push_toast(toast);
        }
    }

    /// Post to Slack off the loop; failures go to the log.
    pub fn slack(&self, config: &SlackConfig, text: String) {
        let config = config.clone();
        tokio::task::spawn_blocking(move || {
            if slack::configured(&config)
                && let Err(e) = slack::post(&config, &text)
            {
                log::warn!("[automations] Slack: {e}");
            }
        });
    }

    /// This machine's name, for comments and messages.
    pub fn host(&self) -> String {
        hostname()
    }
}

fn expand_home(path: &str) -> String {
    match (path.strip_prefix("~/"), std::env::var("HOME")) {
        (Some(rest), Ok(home)) => format!("{home}/{rest}"),
        _ => path.to_string(),
    }
}

fn hostname() -> String {
    std::process::Command::new("hostname")
        .output()
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_string())
        .filter(|h| !h.is_empty())
        .map(|h| h.split('.').next().unwrap_or(&h).to_string())
        .unwrap_or_else(|| "this machine".into())
}

/// See [`Engine::agent_command`].
fn pick_agent_command(asked: Option<&str>, configured: Option<&str>) -> String {
    [asked, configured]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|c| !c.is_empty())
        .unwrap_or("claude")
        .to_string()
}

#[cfg(test)]
mod agent_command_tests {
    use super::pick_agent_command;

    #[test]
    fn a_session_gets_an_agent_even_with_no_default_set() {
        assert_eq!(pick_agent_command(None, None), "claude");
        assert_eq!(pick_agent_command(Some(" "), Some("")), "claude");
        assert_eq!(pick_agent_command(None, Some("codex")), "codex");
        assert_eq!(pick_agent_command(Some("copilot"), Some("codex")), "copilot");
    }
}
