//! Project runs, the I/O half (`docs/reference/automations.md#project-runs`):
//! each minute, per active run, read the project's tickets and blockers off
//! the loop, follow every worker through its session and loop, write
//! finished outcomes back to the tickets, then carry out what
//! `okena_automations::project_run::plan` decided: start tickets through
//! `task_start_work`, start or re-run QA, file a fix.
//!
//! The runs are also published to a snapshot that `ProjectRunStatus` reads
//! without waiting on the loop, which may be busy starting worktrees.

use std::sync::OnceLock;

use okena_automations::AutomationsConfig;
use okena_automations::intake;
use okena_automations::project_run::{self as decide, ControlEffect, SessionView, Verification};
use okena_core::api::VerificationStepState;
use okena_core::project_run::{
    ProjectRun, ProjectRunSpec, QaPhase, RunControl, RunStatus, TicketPhase, TicketRole,
};
use okena_core::tasks::{GroupAxis, Task, TaskBlocker, TaskId, TaskKind, TaskState};
use okena_state::Toast;
use parking_lot::Mutex;

use super::{Engine, now_secs};

static SNAPSHOT: OnceLock<Mutex<Vec<ProjectRun>>> = OnceLock::new();

/// Publish the runs for `ProjectRunStatus`.
pub fn publish(runs: &[ProjectRun]) {
    let slot = SNAPSHOT.get_or_init(|| Mutex::new(Vec::new()));
    *slot.lock() = runs.to_vec();
}

/// The runs as last published, active first, then the newest finished; only
/// `group_id`'s when given.
pub fn snapshot(group_id: Option<&str>) -> serde_json::Value {
    let mut runs: Vec<ProjectRun> = SNAPSHOT
        .get()
        .map(|s| s.lock().clone())
        .unwrap_or_default()
        .into_iter()
        .filter(|r| group_id.is_none_or(|g| r.spec.group_id == g))
        .collect();
    runs.sort_by_key(|r| (!r.status.is_active(), -r.updated_at));
    serde_json::json!({ "runs": runs })
}

/// What a provider says of a project: its tickets (and the Verify ticket's
/// children, where QA files fixes) and their blockers.
async fn read_project(
    spec: &ProjectRunSpec,
    verify: Option<String>,
) -> Result<(Vec<Task>, Vec<TaskBlocker>), String> {
    let provider = spec.provider.clone();
    let group = spec.group_id.clone();
    tokio::task::spawn_blocking(move || {
        let p = okena_tasks::provider_for(&provider)
            .ok_or_else(|| format!("no task connection `{provider}`"))?;
        let mut tasks = p
            .group_detail(&GroupAxis::Project, &group)
            .map_err(|e| format!("reading the project: {e}"))?
            .tasks;
        let blockers = match p.group_blockers(&GroupAxis::Project, &group) {
            Ok(b) => b,
            Err(okena_tasks::provider::TaskError::Unsupported { .. }) => Vec::new(),
            Err(e) => return Err(format!("reading blockers: {e}")),
        };
        if let Some(verify) = verify {
            // Best effort: fixes filed under the Verify ticket but not put
            // in the project still join the run.
            if let Ok(children) = p.list_children(&TaskId::new("linear", verify)) {
                for child in children {
                    if !tasks.iter().any(|t| t.id.external_id == child.id.external_id) {
                        tasks.push(child);
                    }
                }
            }
        }
        Ok((tasks, blockers))
    })
    .await
    .map_err(|e| format!("the read panicked: {e}"))?
}

/// The project's write-up, for a lead that has to break it down; empty when
/// it cannot be read.
async fn read_description(spec: &ProjectRunSpec) -> String {
    let provider = spec.provider.clone();
    let group = spec.group_id.clone();
    tokio::task::spawn_blocking(move || {
        let p = okena_tasks::provider_for(&provider)?;
        p.group_detail(&GroupAxis::Project, &group)
            .map_err(|e| log::info!("[automations] reading project {group}: {e}"))
            .ok()?
            .description
    })
    .await
    .ok()
    .flatten()
    .unwrap_or_default()
}

/// What the workspace says of `session`; `None` once it is gone.
fn view(engine: &Engine, session: &str) -> Option<SessionView> {
    let ws = engine.workspace.lock();
    let p = ws.project(session)?;
    let verification = p
        .verification_runs
        .iter()
        .max_by_key(|r| r.created_at)
        .map(|r| Verification {
            id: r.id.clone(),
            verdict: r.verdict.filter(|_| r.is_finished()),
            summary: r.summary.clone(),
            failed: r
                .steps
                .iter()
                .filter(|s| s.state == VerificationStepState::Failed)
                .map(|s| match &s.reason {
                    Some(why) => format!("{} — {why}", s.title),
                    None => s.title.clone(),
                })
                .collect(),
        });
    Some(SessionView {
        closed: p.closed_at.is_some(),
        reported: p.agent.as_ref().and_then(|a| a.state),
        looped: p.agent.as_ref().and_then(|a| a.looped.clone()),
        verification,
    })
}

fn is_open(engine: &Engine, session: &str) -> bool {
    view(engine, session).is_some_and(|v| !v.closed)
}

/// A start's reply, held to having opened an agent session: one without is
/// an error now, with the reason, rather than a ticket that later reads
/// "the start never finished".
fn with_session(
    reply: Result<Option<serde_json::Value>, String>,
) -> Result<serde_json::Value, String> {
    let reply = reply?.unwrap_or_default();
    match super::intake::started_session(&reply) {
        Some(_) => Ok(reply),
        None => Err(no_session_reason(&reply)),
    }
}

/// Why a start that answered opened no agent session, from its reply.
fn no_session_reason(reply: &serde_json::Value) -> String {
    let failed: Vec<String> = reply["failed"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|f| {
            let what = f["project"].as_str().unwrap_or("?");
            Some(format!("{what}: {}", f["error"].as_str()?))
        })
        .collect();
    if failed.is_empty() {
        "the start opened no agent session, so nothing would build".to_string()
    } else {
        format!("the start opened no agent session — {}", failed.join("; "))
    }
}

impl Engine {
    /// Start a run: refused while automations or loops are off here, or
    /// while the project has an active run.
    pub async fn project_run_start(
        &mut self,
        config: &AutomationsConfig,
        mut spec: ProjectRunSpec,
    ) -> Result<String, String> {
        if !config.enabled {
            return Err("automations are turned off on this machine (automations.enabled)".into());
        }
        if !config.loops.enabled {
            return Err("loops are turned off on this machine (automations.loops.enabled)".into());
        }
        if spec.group_id.trim().is_empty() {
            return Err("which project?".into());
        }
        if let Some(r) = self
            .state
            .runs
            .iter()
            .find(|r| r.status.is_active() && r.spec.group_id == spec.group_id)
        {
            return Err(format!("this project already has a run ({})", r.status.label()));
        }
        // The connection the client knows the project by may be named
        // differently here: fall back to this machine's Linear connection.
        let known = spec.provider.clone();
        let has = tokio::task::spawn_blocking(move || okena_tasks::provider_for(&known).is_some())
            .await
            .unwrap_or(false);
        if !has {
            spec.provider = super::intake::connection(config);
        }
        spec.max_parallel = spec
            .max_parallel
            .clamp(1, okena_core::project_run::MAX_PARALLEL);
        // A run always runs an agent, and keeps the one it resolved: a later
        // change to the default does not change who builds this run.
        let default = self.settings.lock().harness.agent_command.clone();
        spec.agent_command = Some(decide::resolve_agent(
            spec.agent_command.as_deref(),
            default.as_deref(),
        )?);
        // A project with no tickets yet still runs: its lead breaks it down
        // into tickets (`project-run-lead-empty`), which the run picks up
        // the next minute.
        let (tasks, blockers) = read_project(&spec, None).await?;
        let repo = if spec.repo.trim().is_empty() {
            let Some(team) = tasks
                .iter()
                .map(|t| intake::team_of(&t.display_key).to_string())
                .next()
            else {
                return Err(
                    "pick the repository to build in: the project has no tickets yet to tell \
                     its team by"
                        .into(),
                );
            };
            config
                .intake
                .project_for(&team)
                .and_then(|p| self.resolve_project(p))
                .ok_or_else(|| {
                    format!(
                        "pick the repository to build in: none is set for team {team} \
                         (automations.intake.projects)"
                    )
                })?
        } else {
            self.resolve_project(&spec.repo)
                .ok_or_else(|| format!("no project `{}` on this machine", spec.repo))?
        };
        let now = now_secs();
        let id = format!("run-{}", jiff::Timestamp::now().as_millisecond());
        let mut run = ProjectRun::new(id.clone(), spec, now);
        run.repo_id = repo.0;
        run.repo_path = repo.1;
        run.host = self.host();
        decide::merge_tickets(&mut run, &tasks, &blockers, now);
        let (_, total) = run.progress();
        let tickets = if total == 0 {
            "no tickets yet (its lead breaks the project down)".to_string()
        } else {
            format!("{total} tickets")
        };
        run.log(
            now,
            format!(
                "Started on {}: {tickets}, up to {} at a time, to {}, with {}",
                run.host,
                run.spec.max_parallel,
                run.spec.goal.label(),
                run.spec.agent_command.as_deref().unwrap_or_default()
            ),
        );
        self.state.runs.push(run);
        self.save();
        Ok(id)
    }

    /// Apply a person's control; the run as it now is.
    pub async fn project_run_control(
        &mut self,
        run_id: &str,
        control: RunControl,
    ) -> Result<ProjectRun, String> {
        let run = self
            .state
            .runs
            .iter_mut()
            .find(|r| r.id == run_id)
            .ok_or_else(|| format!("no run `{run_id}`"))?;
        let was_active = run.status.is_active();
        let effect = decide::control(run, control, now_secs())?;
        let run = run.clone();
        self.save();
        if was_active && !run.status.is_active() {
            self.tell_lead_the_end(&run).await;
        }
        if let ControlEffect::Message { session, text } = effect {
            self.action(serde_json::json!({
                "action": "agent_send_instruction", "project_id": session, "text": text,
            }))
            .await?;
        }
        Ok(run)
    }

    pub fn project_run(&self, run_id: &str) -> Option<ProjectRun> {
        self.state.runs.iter().find(|r| r.id == run_id).cloned()
    }

    /// One minute of every active run.
    pub async fn project_runs_tick(&mut self, config: &AutomationsConfig) {
        let ids: Vec<String> = self
            .state
            .runs
            .iter()
            .filter(|r| r.status.is_active())
            .map(|r| r.id.clone())
            .collect();
        for id in ids {
            self.project_run_tick(config, &id).await;
        }
        decide::prune(&mut self.state.runs);
        self.save();
    }

    /// One minute of one run.
    pub async fn project_run_tick(&mut self, config: &AutomationsConfig, id: &str) {
        let Some(mut run) = self.project_run(id) else {
            return;
        };
        if !run.status.is_active() {
            return;
        }
        let now = now_secs();
        // What the lead is told after this minute: the events from here on.
        let before = run.events.first().cloned();
        let verify = (run.qa.rounds > 0)
            .then(|| run.verify().map(|v| v.issue_id.clone()))
            .flatten();
        // Tickets claimed by another machine or a session started by hand
        // (the claim label), not by this run's own workers.
        let mut claimed: Vec<String> = Vec::new();
        match read_project(&run.spec, verify).await {
            Ok((tasks, blockers)) => {
                run.last_error = None;
                decide::merge_tickets(&mut run, &tasks, &blockers, now);
                let prefix = &config.intake.label_prefix;
                claimed = tasks
                    .iter()
                    .filter(|t| okena_core::claims::is_claimed(&t.labels, prefix))
                    .map(|t| t.id.external_id.clone())
                    .collect();
            }
            Err(e) => {
                log::warn!("[automations] run {}: {e}", run.id);
                run.last_error = Some(e);
            }
        }

        // Follow the workers and QA.
        let goal = run.spec.goal;
        for t in run.tickets.iter_mut() {
            let v = t.session.as_deref().and_then(|s| view(self, s));
            if let Some(event) = decide::follow(t, v.as_ref(), goal, now) {
                run.events.insert(
                    0,
                    okena_core::project_run::RunEvent {
                        at: now,
                        text: event,
                    },
                );
            }
        }
        run.events.truncate(okena_core::project_run::EVENTS_KEPT);
        let qa_view = run.qa.session.as_deref().and_then(|s| view(self, s));
        decide::follow_qa(&mut run, qa_view.as_ref(), now);

        // The run's lead, before anything new starts, so it nests under it.
        let lead_opened_now = self.lead_minute(config, &mut run, now).await;

        self.write_back(config, &mut run).await;

        let owned: Vec<String> = self
            .state
            .intake
            .iter()
            .filter(|e| e.status.is_active())
            .map(|e| e.issue_id.clone())
            .collect();
        // A change that wants a wireframe holds its build tickets until a
        // person approves one (docs/reference/wireframes.md).
        let gate = match run.spec.change.as_deref() {
            Some(change) => {
                crate::wireframe::change_gate(&self.workspace.lock(), change, run.spec.wireframe)
            }
            None if run.spec.wireframe => okena_core::wireframe::Gate::Waiting(
                "waiting on a wireframe (the run names no change to find it on)".into(),
            ),
            None => okena_core::wireframe::Gate::Open,
        };
        let waiting = match gate {
            okena_core::wireframe::Gate::Open => None,
            okena_core::wireframe::Gate::Waiting(why) => Some(why),
        };
        if waiting != run.wireframe_gate {
            let text = match &waiting {
                Some(why) => format!("Build tickets wait: {why}"),
                None if run.wireframe_gate.is_some() => {
                    "The wireframe is approved: build tickets start".into()
                }
                None => String::new(),
            };
            if !text.is_empty() {
                run.events
                    .insert(0, okena_core::project_run::RunEvent { at: now, text });
                run.events.truncate(okena_core::project_run::EVENTS_KEPT);
            }
            run.wireframe_gate = waiting;
        }
        let plan = decide::plan(&mut run, &owned, &claimed);
        for issue in &plan.start {
            self.start_ticket(config, &mut run, issue).await;
            self.store(&run);
        }
        if plan.start_qa {
            self.start_qa(&mut run).await;
        } else if plan.rerun_qa {
            self.rerun_qa(&mut run).await;
        }
        if plan.file_fix {
            self.file_fix(&mut run).await;
        }
        if let Some(status) = plan.finished {
            run.status = status;
            let text = match status {
                RunStatus::Done => format!("{} is done", run.spec.group_name),
                _ => format!("{}: QA gave up", run.spec.group_name),
            };
            run.log(now, text.clone());
            self.toast(match status {
                RunStatus::Done => Toast::success(text),
                _ => Toast::error(text),
            });
            self.tell_lead_the_end(&run).await;
        } else if !lead_opened_now {
            // Not the minute it opened: its agent is still coming up.
            let events = decide::fresh_events(&run, before.as_ref());
            if !events.is_empty() {
                let vars = okena_knowledge::prompts::Vars::from([("events", events.join("\n"))]);
                let text = self.render_text("{>project-run-lead-update}", &vars);
                self.tell_lead(&run, text).await;
            }
        }
        run.updated_at = now;
        self.store(&run);
    }

    /// The run's lead this minute: open it when the run has none of its own
    /// yet, notice when it was closed. Whether it was opened now.
    async fn lead_minute(
        &mut self,
        config: &AutomationsConfig,
        run: &mut ProjectRun,
        now: i64,
    ) -> bool {
        let open = run.lead.as_deref().is_some_and(|l| is_open(self, l));
        match decide::lead_step(run, open) {
            decide::LeadStep::Open => match self.open_lead(config, run, now).await {
                Ok(()) => return true,
                Err(e) => {
                    log::warn!("[automations] run {}: opening its lead: {e}", run.id);
                    run.last_error = Some(format!("could not open the run's lead: {e}"));
                }
            },
            decide::LeadStep::Gone => {
                run.lead = None;
                run.log(
                    now,
                    "The run's lead was closed: the run carries on without one",
                );
            }
            decide::LeadStep::Keep | decide::LeadStep::Nothing => {}
        }
        false
    }

    /// Open the run's lead: an orchestrator scoped to this run, in the
    /// repository's main checkout, briefed by `project-run-lead`. The run's
    /// sessions still open are nested under it.
    async fn open_lead(
        &mut self,
        config: &AutomationsConfig,
        run: &mut ProjectRun,
        now: i64,
    ) -> Result<(), String> {
        let agent = self.run_agent(run)?;
        // With no tickets the lead files them, from the project's write-up.
        let description = if run.tickets.is_empty() {
            read_description(&run.spec).await
        } else {
            String::new()
        };
        let brief = self.lead_brief(config, run, &description);
        let name = if run.spec.group_name.trim().is_empty() {
            run.spec.group_id.clone()
        } else {
            run.spec.group_name.clone()
        };
        let mut start = serde_json::json!({
            "action": "agent_start_session",
            "goal": brief,
            "name": format!("Run: {name}"),
            "root": run.repo_path,
            "project_ids": [run.repo_id],
            // An automation's session, not the machine's orchestrator: that
            // one stays the machine's, and its placeholder stays offered.
            "purpose": { "kind": "automation", "job": okena_core::project_run::lead_job(&run.id) },
            "agent_command": agent,
        });
        if let Some(model) = run.spec.model.as_deref().filter(|m| !m.trim().is_empty()) {
            start["model"] = model.into();
        }
        let lead = self
            .action(start)
            .await?
            .and_then(|v| v["project_id"].as_str().map(str::to_string))
            .ok_or("the lead's session started without an id")?;
        run.lead = Some(lead.clone());
        run.lead_opened = true;
        run.log(now, "Opened the run's lead");
        let mut sessions: Vec<String> = run
            .tickets
            .iter()
            .filter_map(|t| t.session.clone())
            .chain(run.qa.session.clone())
            .filter(|s| s != &lead && is_open(self, s))
            .collect();
        sessions.dedup();
        for session in sessions {
            self.set_started_by(run, &session, &lead).await;
        }
        Ok(())
    }

    fn lead_brief(&self, config: &AutomationsConfig, run: &ProjectRun, description: &str) -> String {
        let repo = self
            .workspace
            .lock()
            .project(&run.repo_id)
            .map(|p| p.name.clone())
            .unwrap_or_else(|| run.repo_path.clone());
        let oc = &config.orchestrator;
        let mode_rule = if oc.enabled {
            format!(
                "{} (the orchestrator's mode, {}).",
                oc.mode.rule(),
                oc.mode.id()
            )
        } else {
            "you may look at sessions, and message and answer the agents nested under you; \
             nothing more while the orchestrator is turned off."
                .to_string()
        };
        let vars = okena_knowledge::prompts::Vars::from([
            ("project", run.spec.group_name.clone()),
            ("url", run.spec.group_url.clone().unwrap_or_default()),
            ("change", self.change_clause(run)),
            ("machine", self.host()),
            ("repo", repo),
            ("goal", run.spec.goal.label().to_string()),
            ("max_parallel", run.spec.max_parallel.to_string()),
            ("tickets", self.lead_tickets(run, description)),
            ("mode_rule", mode_rule),
        ]);
        self.render_flow(okena_knowledge::prompts::Flow::ProjectRunLead, &vars)
    }

    /// The run's tickets for its lead's brief; with none yet, what the lead
    /// does about that (`project-run-lead-empty`).
    fn lead_tickets(&self, run: &ProjectRun, description: &str) -> String {
        if !run.tickets.is_empty() {
            return decide::ticket_lines(run);
        }
        let description = description.trim();
        let vars = okena_knowledge::prompts::Vars::from([
            ("project", run.spec.group_name.clone()),
            (
                "description",
                if description.is_empty() {
                    "(The project has no write-up: read its page, and ask the person what it is for.)"
                        .to_string()
                } else {
                    description.to_string()
                },
            ),
        ]);
        self.render_text("{>project-run-lead-empty}", &vars)
    }

    /// Send `text` to the run's lead, when it is open.
    async fn tell_lead(&mut self, run: &ProjectRun, text: String) {
        let Some(lead) = run
            .lead
            .clone()
            .filter(|l| run.lead_opened && is_open(self, l))
        else {
            return;
        };
        if let Err(e) = self
            .action(serde_json::json!({
                "action": "agent_send_instruction", "project_id": lead, "text": text,
            }))
            .await
        {
            log::info!("[automations] run {}: telling its lead: {e}", run.id);
        }
    }

    /// The run ended (stopped, done, failed): its lead stays open and writes
    /// the person a summary.
    async fn tell_lead_the_end(&mut self, run: &ProjectRun) {
        let vars =
            okena_knowledge::prompts::Vars::from([("status", run.status.label().to_string())]);
        let text = self.render_text("{>project-run-lead-end}", &vars);
        self.tell_lead(run, text).await;
    }

    /// The agent the run's sessions launch: the run's own, else this
    /// machine's default, kept on the run once resolved. A run from before
    /// runs resolved theirs at the start may have none.
    fn run_agent(&self, run: &mut ProjectRun) -> Result<String, String> {
        let default = self.settings.lock().harness.agent_command.clone();
        let agent = decide::resolve_agent(run.spec.agent_command.as_deref(), default.as_deref())?;
        run.spec.agent_command = Some(agent.clone());
        Ok(agent)
    }

    /// Put `run` back in the state and save it.
    fn store(&mut self, run: &ProjectRun) {
        if let Some(slot) = self.state.runs.iter_mut().find(|r| r.id == run.id) {
            *slot = run.clone();
        }
        self.save();
    }

    /// Start one ticket the way the intake does: `task_start_work`, a loop
    /// on the run's goal, the `running` label, nested under the run's lead.
    async fn start_ticket(&mut self, config: &AutomationsConfig, run: &mut ProjectRun, issue: &str) {
        let now = now_secs();
        let agent = self.run_agent(run);
        let note = self.worker_note(run);
        let Some(t) = run.tickets.iter_mut().find(|t| t.issue_id == issue) else {
            return;
        };
        t.phase = TicketPhase::Starting;
        t.attempts += 1;
        t.started_at = Some(now);
        t.start_now = false;
        t.reason.clear();
        let key = t.key.clone();
        let mut action = serde_json::json!({
            "action": "task_start_work",
            "provider": run.spec.provider,
            "task_external_id": issue,
            "project_ids": [run.repo_id],
            "note": note,
            // The run writes the outcome itself, and never starts a ticket
            // claimed elsewhere.
            "claim": "automation",
            "claim_note": format!("Project run: {}.", run.spec.group_name),
        });
        if let Some(model) = &run.spec.model {
            action["model"] = model.clone().into();
        }
        let reply = match agent {
            Ok(agent) => {
                action["agent_command"] = agent.into();
                with_session(self.action(action).await)
            }
            Err(e) => Err(e),
        };
        let Some(t) = run.tickets.iter_mut().find(|t| t.issue_id == issue) else {
            return;
        };
        match reply {
            Ok(reply) => {
                t.session = super::intake::started_session(&reply);
                t.branch = reply["branch"].as_str().unwrap_or_default().to_string();
                t.phase = TicketPhase::Building;
                t.synced = true;
                let (session, branch) = (t.session.clone(), t.branch.clone());
                run.log(now, format!("Started {key} on `{branch}`"));
                if let Some(session) = session {
                    let hint = okena_automations::loops::BranchRef {
                        repo_path: run.repo_path.clone(),
                        branch: branch.clone(),
                    };
                    if let Err(e) = self
                        .set_loop(config, &session, Some(run.spec.goal.label()), Some(hint))
                        .await
                    {
                        log::warn!("[automations] run {}: looping {key}: {e}", run.id);
                    }
                    self.nest(run, &session).await;
                }
                self.mark_started(run, issue).await;
            }
            // Claimed on another machine, or lost the claim to one: left to
            // it until its claim goes.
            Err(e) if okena_core::claims::is_refusal(&e) => {
                t.phase = TicketPhase::External;
                t.reason = decide::CLAIMED_ELSEWHERE.to_string();
                t.attempts = t.attempts.saturating_sub(1);
                t.started_at = None;
                run.log(now, format!("{key} is claimed elsewhere: {e}"));
            }
            Err(e) => {
                t.phase = TicketPhase::Failed;
                t.reason = format!("could not start: {e}");
                t.finished_at = Some(now);
                t.synced = false;
                run.log(now, format!("Could not start {key}: {e}"));
                self.toast(Toast::error(format!("Could not start {key}")).with_detail(e));
            }
        }
    }

    /// Nest `session` under the run's lead (or, while the run has none of
    /// its own yet, make it the lead).
    async fn nest(&mut self, run: &mut ProjectRun, session: &str) {
        match decide::nest_under(run, session) {
            Ok(Some(lead)) => self.set_started_by(run, session, &lead).await,
            Ok(None) => {}
            Err(first) => run.lead = Some(first),
        }
    }

    async fn set_started_by(&mut self, run: &ProjectRun, session: &str, lead: &str) {
        if let Err(e) = self
            .action(serde_json::json!({
                "action": "agent_set_started_by",
                "project_id": session,
                "started_by": lead,
            }))
            .await
        {
            log::warn!("[automations] run {}: nesting {session}: {e}", run.id);
        }
    }

    /// The note beside every worker's ticket brief: the run, the change, the
    /// person's notes.
    fn worker_note(&self, run: &ProjectRun) -> String {
        let change = self.change_clause(run);
        let notes = if run.notes.is_empty() {
            String::new()
        } else {
            let list = run
                .notes
                .iter()
                .map(|n| format!("- {}", n.text))
                .collect::<Vec<_>>()
                .join("\n");
            let vars = okena_knowledge::prompts::Vars::from([("list", list)]);
            format!("\n\n{}", self.render_text("{>project-run-notes}", &vars))
        };
        let vars = okena_knowledge::prompts::Vars::from([
            ("project", run.spec.group_name.clone()),
            ("change", change),
            ("goal", run.spec.goal.label().to_string()),
            ("notes", notes),
        ]);
        self.render_text("{>project-run-note}", &vars)
    }

    fn change_clause(&self, run: &ProjectRun) -> String {
        match &run.spec.change {
            Some(change) => {
                let vars = okena_knowledge::prompts::Vars::from([("change", change.clone())]);
                self.render_text("{>project-run-change}", &vars)
            }
            None => String::new(),
        }
    }

    /// Move a started ticket to In Progress. Its claim (the `running` label
    /// and a comment naming this machine) was written by the start.
    async fn mark_started(&self, run: &ProjectRun, issue: &str) {
        let provider = run.spec.provider.clone();
        let id = TaskId::new("linear", issue);
        let _ = tokio::task::spawn_blocking(move || {
            let p = okena_tasks::provider_for(&provider)?;
            if let Err(e) = p.set_state(&id, TaskState::InProgress) {
                log::warn!("[automations] run: moving {} to in progress: {e}", id.external_id);
            }
            Some(())
        })
        .await;
    }

    /// Write finished tickets' outcomes to them: the intake's labels and a
    /// comment. One try each: the run does not wait on Linear.
    async fn write_back(&self, config: &AutomationsConfig, run: &mut ProjectRun) {
        for t in run.tickets.iter_mut().filter(|t| !t.synced) {
            t.synced = true;
            let status = match t.phase {
                TicketPhase::Done => intake::EntryStatus::Done,
                TicketPhase::Failed => intake::EntryStatus::Failed,
                _ => continue,
            };
            let (add, remove) = intake::outcome_labels(&config.intake, status);
            let comment = match (&t.pr_url, status) {
                (Some(url), intake::EntryStatus::Done) => format!("✅ Done: {url}"),
                (None, intake::EntryStatus::Done) => "✅ Done.".to_string(),
                _ => format!("❌ The project run's agent failed: {}.", t.reason),
            };
            let provider = run.spec.provider.clone();
            let id = TaskId::new("linear", t.issue_id.clone());
            let written = tokio::task::spawn_blocking(move || {
                let p = okena_tasks::provider_for(&provider).ok_or("no task connection")?;
                let _ = p.edit_labels(&id, &add, &remove);
                p.add_comment(&id, &comment).map_err(|e| e.to_string())
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            if let Err(e) = written {
                log::warn!("[automations] run {}: writing {}'s outcome: {e}", run.id, t.key);
            }
        }
    }

    /// Start QA on the Verify ticket: its brief, a test environment.
    async fn start_qa(&mut self, run: &mut ProjectRun) {
        let now = now_secs();
        let Some(verify) = run.verify().cloned() else {
            return;
        };
        let round = run.qa.rounds + 1;
        let agent = self.run_agent(run);
        let brief = self.qa_brief(run, &verify.key, &verify.title, round);
        let mut action = serde_json::json!({
            "action": "task_start_work",
            "provider": run.spec.provider,
            "task_external_id": verify.issue_id,
            "project_ids": [run.repo_id],
            "note": brief,
            // QA tests what the run built; the Verify ticket is the run's
            // own and is neither checked nor claimed.
            "claim": "keep",
        });
        if let Some(model) = &run.spec.model {
            action["model"] = model.clone().into();
        }
        let reply = match agent {
            Ok(agent) => {
                action["agent_command"] = agent.into();
                with_session(self.action(action).await)
            }
            Err(e) => Err(e),
        };
        match reply {
            Ok(reply) => {
                let session = super::intake::started_session(&reply);
                run.qa.session = session.clone();
                run.qa.phase = QaPhase::Testing;
                run.qa.rounds = round;
                run.log(now, format!("QA round {round} started on {}", verify.key));
                if let Some(session) = session {
                    self.nest(run, &session).await;
                    // Best effort: the brief tells the agent to start one if
                    // none is running.
                    if let Err(e) = self
                        .action(serde_json::json!({
                            "action": "test_env_start", "project_id": session,
                        }))
                        .await
                    {
                        log::info!("[automations] run {}: test environment: {e}", run.id);
                    }
                }
            }
            Err(e) => {
                run.qa.phase = QaPhase::Abandoned;
                run.last_error = Some(format!("could not start QA: {e}"));
                run.log(now, format!("Could not start QA: {e}"));
            }
        }
        if let Some(v) = run.tickets.iter_mut().find(|t| t.role == TicketRole::Verify) {
            v.session = run.qa.session.clone();
        }
    }

    fn qa_brief(&self, run: &ProjectRun, key: &str, title: &str, round: u32) -> String {
        let tickets = run
            .tickets
            .iter()
            .filter(|t| t.role != TicketRole::Verify && t.phase != TicketPhase::Skipped)
            .map(|t| match &t.pr_url {
                Some(pr) => format!("- {} {} — {pr}", t.key, t.title),
                None => format!("- {} {}", t.key, t.title),
            })
            .collect::<Vec<_>>()
            .join("\n");
        let previous = if run.qa.failed_steps.is_empty() {
            String::new()
        } else {
            let list = run
                .qa
                .failed_steps
                .iter()
                .map(|s| format!("- {s}"))
                .collect::<Vec<_>>()
                .join("\n");
            let vars = okena_knowledge::prompts::Vars::from([("list", list)]);
            format!("\n{}\n", self.render_text("{>project-verify-previous}", &vars))
        };
        let vars = okena_knowledge::prompts::Vars::from([
            ("project", run.spec.group_name.clone()),
            ("url", run.spec.group_url.clone().unwrap_or_default()),
            ("project_id", run.spec.group_id.clone()),
            ("change", self.change_clause(run)),
            ("key", key.to_string()),
            ("title", title.to_string()),
            ("tickets", tickets),
            ("round", round.to_string()),
            ("previous", previous),
        ]);
        self.render_flow(okena_knowledge::prompts::Flow::ProjectVerify, &vars)
    }

    /// The fixes are in: tell the QA agent to test again, or start it again.
    async fn rerun_qa(&mut self, run: &mut ProjectRun) {
        let now = now_secs();
        let session = run.qa.session.clone().filter(|s| is_open(self, s));
        let Some(session) = session else {
            run.qa.phase = QaPhase::Waiting;
            self.start_qa(run).await;
            return;
        };
        let Some(verify) = run.verify().cloned() else {
            return;
        };
        let fixes = run
            .tickets
            .iter()
            .filter(|t| t.role != TicketRole::Verify && !run.qa.known.contains(&t.issue_id))
            .map(|t| t.key.clone())
            .collect::<Vec<_>>()
            .join(", ");
        let round = run.qa.rounds + 1;
        let vars = okena_knowledge::prompts::Vars::from([
            ("fixes", fixes),
            ("round", round.to_string()),
            ("key", verify.key.clone()),
        ]);
        let text = self.render_text("{>project-verify-again}", &vars);
        match self
            .action(serde_json::json!({
                "action": "agent_send_instruction", "project_id": session, "text": text,
            }))
            .await
        {
            Ok(_) => {
                run.qa.phase = QaPhase::Testing;
                run.qa.rounds = round;
                run.log(now, format!("QA round {round}: the QA agent tests again"));
            }
            Err(e) => {
                run.last_error = Some(format!("could not reach the QA agent: {e}"));
            }
        }
    }

    /// No fix ticket came after a failed round: file one under the Verify
    /// ticket, in the project.
    async fn file_fix(&mut self, run: &mut ProjectRun) {
        let now = now_secs();
        let Some(verify) = run.verify().cloned() else {
            return;
        };
        let draft = okena_tasks::provider::TaskDraft {
            title: format!("Fix what QA round {} found", run.qa.rounds),
            description: Some(decide::fix_description(run)),
            kind: TaskKind::Defect,
            parent_external_id: Some(verify.issue_id.clone()),
            container_id: None,
            group_id: Some(run.spec.group_id.clone()),
        };
        let provider = run.spec.provider.clone();
        let created = tokio::task::spawn_blocking(move || {
            let p = okena_tasks::provider_for(&provider)
                .ok_or_else(|| "no task connection".to_string())?;
            p.create_task(&draft).map_err(|e| e.to_string())
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        match created {
            Ok(task) => {
                run.qa.fix_filed = true;
                run.log(now, format!("Filed {} for the failed QA round", task.display_key));
                decide::merge_tickets(run, &[task], &[], now);
            }
            Err(e) => {
                run.last_error = Some(format!("could not file a fix: {e}"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_snapshot_filters_by_project_and_puts_active_runs_first() {
        let mut done = ProjectRun::new("a", ProjectRunSpec::new("linear", "p1"), 0);
        done.status = RunStatus::Done;
        done.updated_at = 50;
        let mut running = ProjectRun::new("b", ProjectRunSpec::new("linear", "p1"), 0);
        running.updated_at = 10;
        let other = ProjectRun::new("c", ProjectRunSpec::new("linear", "p2"), 0);
        publish(&[done, running, other]);
        let all = snapshot(Some("p1"));
        let ids: Vec<&str> = all["runs"]
            .as_array()
            .unwrap()
            .iter()
            .map(|r| r["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["b", "a"]);
    }
}
