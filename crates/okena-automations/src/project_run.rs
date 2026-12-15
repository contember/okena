//! What a project run decides each minute: which tickets the provider has
//! and what blocks them, where each agent got to, what to start next, when
//! QA runs and when the run is over. Pure: the daemon's automations loop
//! reads the provider and the sessions, calls these, and carries out the
//! [`Plan`]. Types are `okena_core::project_run`.
//!
//! See `docs/reference/automations.md#project-runs`.

use okena_core::agent_loop::{AgentLoop, LoopGoal, LoopPhase};
use okena_core::api::VerificationVerdict;
use okena_core::harness::AgentState;
use okena_core::project_run::{
    Blocker, MAX_PARALLEL, ProjectRun, QaPhase, RunControl, RunEvent, RunNote, RunStatus,
    RunTicket, TicketPhase, TicketRole,
};
use okena_core::tasks::{Task, TaskBlocker, TaskState};

/// Minutes a failed QA round waits for the QA agent's own fix tickets before
/// the run files one itself.
pub const FIX_GRACE_MINUTES: u32 = 2;
/// Finished runs kept in the state, newest first.
pub const FINISHED_KEPT: usize = 10;

/// Whether `task` is the project's Verify ticket: the key the caller named,
/// else a title starting "Verify" (as `/build` files it) or a `verify` label.
pub fn is_verify(task: &Task, verify_key: Option<&str>) -> bool {
    if let Some(key) = verify_key.filter(|k| !k.trim().is_empty()) {
        return task.display_key.eq_ignore_ascii_case(key.trim()) || task.id.external_id == key;
    }
    let title = task.title.trim_start().to_ascii_lowercase();
    title.starts_with("verify")
        || task.labels.iter().any(|l| {
            l.eq_ignore_ascii_case("verify") || l.to_ascii_lowercase().ends_with(":verify")
        })
}

/// The number in a key (`ENG-12` → 12): `/build` files a change's tickets in
/// task-group order, so it is the order groups were planned in.
fn key_number(key: &str) -> u64 {
    key.rsplit_once('-')
        .and_then(|(_, n)| n.parse().ok())
        .unwrap_or(u64::MAX)
}

fn closed_phase(state: TaskState) -> TicketPhase {
    if state == TaskState::Canceled {
        TicketPhase::Skipped
    } else {
        TicketPhase::Done
    }
}

/// Bring the run's tickets in line with what the provider says: new tickets
/// joined (as fixes once QA has run), titles and states refreshed, blockers
/// read again, tickets closed by hand finished.
pub fn merge_tickets(run: &mut ProjectRun, tasks: &[Task], blockers: &[TaskBlocker], now: i64) {
    let verify_key = run.spec.verify.clone();
    let has_verify = run.verify().is_some();
    let mut events = Vec::new();
    for task in tasks {
        let id = &task.id.external_id;
        let blocked_by: Vec<Blocker> = blockers
            .iter()
            .filter(|b| &b.task == id)
            .map(|b| {
                let state = tasks
                    .iter()
                    .find(|t| t.id.external_id == b.blocker)
                    .map(|t| t.state)
                    .unwrap_or(b.blocker_state);
                Blocker {
                    issue_id: b.blocker.clone(),
                    key: b.blocker_key.clone(),
                    state,
                }
            })
            .collect();
        let known = run.tickets.iter().any(|t| &t.issue_id == id);
        if !known {
            let mut t = RunTicket::new(id.clone(), task.display_key.clone());
            t.role = if !has_verify && is_verify(task, verify_key.as_deref()) {
                TicketRole::Verify
            } else if run.qa.rounds > 0 {
                TicketRole::Fix
            } else {
                TicketRole::Build
            };
            if task.state.is_closed() && t.role != TicketRole::Verify {
                t.phase = closed_phase(task.state);
                t.finished_at = Some(now);
            }
            if t.role == TicketRole::Fix && !t.phase.is_finished() {
                events.push(format!("Fix {} joined the run", task.display_key));
            }
            run.tickets.push(t);
        }
        let Some(t) = run.tickets.iter_mut().find(|t| &t.issue_id == id) else {
            continue;
        };
        t.key = task.display_key.clone();
        t.title = task.title.clone();
        t.url = task.url.clone();
        t.state = task.state;
        t.state_name = task.state_name.clone();
        t.blocked_by = blocked_by;
        // Closed by hand: it is finished, whatever the run thought.
        if task.state.is_closed() && !t.phase.is_finished() && t.role != TicketRole::Verify {
            t.phase = closed_phase(task.state);
            t.finished_at = Some(now);
            events.push(format!("{} was closed in the provider", t.key));
        }
    }
    // The Verify ticket closed done by a person passes QA.
    if let Some(v) = run.verify()
        && v.state == TaskState::Done
        && !matches!(run.qa.phase, QaPhase::Passed)
    {
        run.qa.phase = QaPhase::Passed;
        events.push("The Verify ticket was closed: QA counts as passed".to_string());
    }
    for e in events {
        run.log(now, e);
    }
}

/// The newest verification run of a session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Verification {
    pub id: String,
    /// Set once the agent finished the run.
    pub verdict: Option<VerificationVerdict>,
    pub summary: Option<String>,
    /// Titles of the steps that failed.
    pub failed: Vec<String>,
}

/// What the daemon sees of a ticket's agent session.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionView {
    pub closed: bool,
    pub reported: Option<AgentState>,
    pub looped: Option<AgentLoop>,
    pub verification: Option<Verification>,
}

/// Follow a working build or fix ticket: its loop and session say where it
/// is. `None` for `view` is a session that no longer exists. Returns what to
/// log when the ticket finished.
pub fn follow(
    ticket: &mut RunTicket,
    view: Option<&SessionView>,
    goal: LoopGoal,
    now: i64,
) -> Option<String> {
    if !ticket.phase.is_working() || ticket.role == TicketRole::Verify {
        return None;
    }
    let finish = |t: &mut RunTicket, phase: TicketPhase, reason: String| {
        t.phase = phase;
        t.reason = reason;
        t.finished_at = Some(now);
        t.synced = false;
        let why = if t.reason.is_empty() {
            String::new()
        } else {
            format!(": {}", t.reason)
        };
        Some(format!("{} {}{why}", t.key, phase.label()))
    };
    if ticket.state.is_closed() {
        let phase = closed_phase(ticket.state);
        return finish(ticket, phase, String::new());
    }
    if ticket.session.is_none() {
        // A start that never answered: the daemon restarted mid-start.
        return finish(
            ticket,
            TicketPhase::Failed,
            "the start never finished".to_string(),
        );
    }
    let Some(view) = view else {
        return finish(
            ticket,
            TicketPhase::Failed,
            "its agent session was deleted".to_string(),
        );
    };
    if let Some(l) = &view.looped {
        if l.pr_url.is_some() {
            ticket.pr_url = l.pr_url.clone();
        }
        ticket.loop_phase = Some(l.phase);
        match l.phase {
            LoopPhase::Merged => return finish(ticket, TicketPhase::Done, String::new()),
            LoopPhase::Done => return finish(ticket, TicketPhase::Done, String::new()),
            LoopPhase::Failed => {
                let why = l
                    .detail
                    .clone()
                    .unwrap_or_else(|| "its loop gave up".to_string());
                return finish(ticket, TicketPhase::Failed, why);
            }
            LoopPhase::Implementing => ticket.phase = TicketPhase::Building,
            LoopPhase::PrOpen | LoopPhase::CiAndReviews => ticket.phase = TicketPhase::InReview,
            LoopPhase::Cancelled => {}
        }
    } else if view.reported == Some(AgentState::Done) {
        return finish(ticket, TicketPhase::Done, String::new());
    } else if ticket.phase == TicketPhase::Starting {
        ticket.phase = TicketPhase::Building;
    }
    if view.closed {
        return finish(
            ticket,
            TicketPhase::Failed,
            format!("its session was closed before its PR was {}", goal.label()),
        );
    }
    None
}

/// Follow QA while it tests: a new verdict passes or fails the round; a
/// session gone without one abandons it.
pub fn follow_qa(run: &mut ProjectRun, view: Option<&SessionView>, now: i64) {
    if run.qa.phase != QaPhase::Testing {
        sync_verify(run);
        return;
    }
    let verdict = view
        .and_then(|v| v.verification.as_ref())
        .filter(|v| v.verdict.is_some() && run.qa.judged.as_deref() != Some(v.id.as_str()));
    match verdict {
        Some(v) => {
            run.qa.judged = Some(v.id.clone());
            run.qa.summary = v.summary.clone();
            run.qa.failed_steps = v.failed.clone();
            if v.verdict == Some(VerificationVerdict::Passed) {
                run.qa.phase = QaPhase::Passed;
                run.log(now, format!("QA round {} passed", run.qa.rounds));
            } else if run.qa.rounds >= run.spec.max_qa_rounds.max(1) {
                run.qa.phase = QaPhase::GaveUp;
                run.log(
                    now,
                    format!("QA round {} failed; no rounds left", run.qa.rounds),
                );
            } else {
                run.qa.phase = QaPhase::Failed;
                run.qa.known = run.tickets.iter().map(|t| t.issue_id.clone()).collect();
                run.qa.fix_filed = false;
                run.qa.waited = 0;
                run.log(now, format!("QA round {} failed", run.qa.rounds));
            }
        }
        None if view.is_none_or(|v| v.closed) => {
            run.qa.phase = QaPhase::Abandoned;
            run.log(now, "The QA session ended without a verdict");
        }
        None => {}
    }
    sync_verify(run);
}

/// The Verify ticket's phase, from QA's.
fn sync_verify(run: &mut ProjectRun) {
    let phase = run.qa.phase;
    let session = run.qa.session.clone();
    if let Some(v) = run
        .tickets
        .iter_mut()
        .find(|t| t.role == TicketRole::Verify)
    {
        v.session = session;
        v.phase = match phase {
            QaPhase::Waiting | QaPhase::Failed | QaPhase::Unknown => TicketPhase::Waiting,
            QaPhase::Testing => TicketPhase::Building,
            QaPhase::Passed => TicketPhase::Done,
            QaPhase::Abandoned | QaPhase::GaveUp => TicketPhase::Failed,
        };
    }
}

/// What the daemon should do this minute.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Plan {
    /// Tickets to start, by issue id, in order.
    pub start: Vec<String>,
    /// Start the QA agent on the Verify ticket.
    pub start_qa: bool,
    /// Tell the QA agent to test again (or start it again).
    pub rerun_qa: bool,
    /// No fix ticket came after a failed round: file one.
    pub file_fix: bool,
    /// The run is over.
    pub finished: Option<RunStatus>,
}

/// Why a ticket is [`TicketPhase::External`] while another machine or
/// session claims it (`okena_core::claims`).
pub const CLAIMED_ELSEWHERE: &str = "claimed elsewhere";

/// Decide what to start. `intake_owned` are the issue ids the label intake is
/// working on, `claimed` the ones whose ticket carries the claim label
/// (another machine, or a session started by hand): the run leaves both
/// alone. A ticket left for its claim comes back once the claim is gone.
pub fn plan(run: &mut ProjectRun, intake_owned: &[String], claimed: &[String]) -> Plan {
    let mut out = Plan::default();
    // Waiting or queued, from the blockers.
    let snapshot = run.tickets.clone();
    for t in run
        .tickets
        .iter_mut()
        .filter(|t| t.role != TicketRole::Verify)
    {
        if t.phase == TicketPhase::External
            && t.reason == CLAIMED_ELSEWHERE
            && !claimed.contains(&t.issue_id)
            && !intake_owned.contains(&t.issue_id)
        {
            t.phase = TicketPhase::Waiting;
            t.reason.clear();
        }
        if matches!(t.phase, TicketPhase::Waiting | TicketPhase::Queued) {
            if intake_owned.contains(&t.issue_id) {
                t.phase = TicketPhase::External;
                continue;
            }
            if claimed.contains(&t.issue_id) {
                t.phase = TicketPhase::External;
                t.reason = CLAIMED_ELSEWHERE.to_string();
                continue;
            }
            t.phase = if t.start_now || t.open_blockers(&snapshot).is_empty() {
                TicketPhase::Queued
            } else {
                TicketPhase::Waiting
            };
        }
    }
    if run.status != RunStatus::Running {
        return out;
    }
    let working = run.tickets.iter().filter(|t| t.phase.is_working()).count();
    let mut slots = run
        .spec
        .max_parallel
        .clamp(1, MAX_PARALLEL)
        .saturating_sub(working);
    let mut queued: Vec<&RunTicket> = run
        .tickets
        .iter()
        .filter(|t| t.phase == TicketPhase::Queued && t.role != TicketRole::Verify)
        .collect();
    queued.sort_by(|a, b| {
        (!a.start_now, key_number(&a.key), &a.key).cmp(&(!b.start_now, key_number(&b.key), &b.key))
    });
    // A change that wants a wireframe nobody approved yet starts no build
    // ticket on its own; a person's Start now still does.
    let gated = run.wireframe_gate.is_some();
    for t in queued {
        if t.start_now {
            out.start.push(t.issue_id.clone());
        } else if gated {
            continue;
        } else if slots > 0 {
            slots -= 1;
            out.start.push(t.issue_id.clone());
        }
    }

    let builds: Vec<&RunTicket> = run
        .tickets
        .iter()
        .filter(|t| t.role != TicketRole::Verify)
        .collect();
    let builds_done = builds.iter().all(|t| t.phase.unblocks());
    if !builds_done || run.tickets.is_empty() {
        return out;
    }
    if run.verify().is_none() {
        out.finished = Some(RunStatus::Done);
        return out;
    }
    match run.qa.phase {
        QaPhase::Waiting => out.start_qa = true,
        QaPhase::Passed => out.finished = Some(RunStatus::Done),
        QaPhase::GaveUp => out.finished = Some(RunStatus::Failed),
        QaPhase::Failed => {
            let fixes = run
                .tickets
                .iter()
                .any(|t| t.role != TicketRole::Verify && !run.qa.known.contains(&t.issue_id));
            if fixes {
                out.rerun_qa = true;
            } else if !run.qa.fix_filed {
                run.qa.waited += 1;
                if run.qa.waited > FIX_GRACE_MINUTES {
                    out.file_fix = true;
                }
            }
        }
        QaPhase::Testing | QaPhase::Abandoned | QaPhase::Unknown => {}
    }
    out
}

/// What a control asks the daemon to do beyond changing the run.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ControlEffect {
    None,
    /// Send `text` to the agent session `session`.
    Message {
        session: String,
        text: String,
    },
}

/// Apply a person's control to the run.
pub fn control(
    run: &mut ProjectRun,
    control: RunControl,
    now: i64,
) -> Result<ControlEffect, String> {
    let find = |run: &ProjectRun, key: &str| {
        run.ticket(key)
            .map(|t| t.issue_id.clone())
            .ok_or_else(|| format!("no ticket `{key}` in this run"))
    };
    match control {
        RunControl::Pause => {
            if run.status != RunStatus::Running {
                return Err(format!("the run is {}", run.status.label()));
            }
            run.status = RunStatus::Paused;
            run.log(now, "Paused");
        }
        RunControl::Resume => {
            if run.status == RunStatus::Running {
                return Err("the run is already running".into());
            }
            if run.status == RunStatus::Done {
                return Err("the run is done".into());
            }
            run.status = RunStatus::Running;
            run.log(now, "Resumed");
        }
        RunControl::Stop => {
            if !run.status.is_active() {
                return Err(format!("the run is {}", run.status.label()));
            }
            run.status = RunStatus::Stopped;
            run.log(now, "Stopped: nothing new starts; agents at work carry on");
        }
        RunControl::SetParallel { max_parallel } => {
            let n = max_parallel.clamp(1, MAX_PARALLEL);
            run.spec.max_parallel = n;
            run.log(now, format!("Up to {n} workers"));
        }
        RunControl::Retry { ticket } => {
            let id = find(run, &ticket)?;
            if run
                .ticket(&id)
                .is_some_and(|t| t.role == TicketRole::Verify)
            {
                return self::control(run, RunControl::RetryQa, now);
            }
            let t = run.ticket_mut(&id).expect("found above");
            if !matches!(
                t.phase,
                TicketPhase::Failed | TicketPhase::Skipped | TicketPhase::External
            ) {
                return Err(format!("{} is {}, not failed", t.key, t.phase.label()));
            }
            t.phase = TicketPhase::Waiting;
            t.reason.clear();
            t.session = None;
            t.pr_url = None;
            t.loop_phase = None;
            t.finished_at = None;
            let key = t.key.clone();
            if run.status == RunStatus::Failed {
                run.status = RunStatus::Running;
            }
            run.log(now, format!("{key} will be started again"));
        }
        RunControl::Skip { ticket } => {
            let id = find(run, &ticket)?;
            let t = run.ticket_mut(&id).expect("found above");
            if t.role == TicketRole::Verify {
                return Err("QA cannot be skipped; stop the run instead".into());
            }
            if t.phase == TicketPhase::Done {
                return Err(format!("{} is done", t.key));
            }
            t.phase = TicketPhase::Skipped;
            t.reason = "skipped by you".to_string();
            t.finished_at = Some(now);
            let key = t.key.clone();
            run.log(now, format!("{key} skipped"));
        }
        RunControl::StartNow { ticket } => {
            let id = find(run, &ticket)?;
            let t = run.ticket_mut(&id).expect("found above");
            if t.role == TicketRole::Verify {
                return Err("QA starts once every build is done".into());
            }
            if !matches!(t.phase, TicketPhase::Waiting | TicketPhase::Queued) {
                return Err(format!("{} is {}", t.key, t.phase.label()));
            }
            t.start_now = true;
            let key = t.key.clone();
            run.log(now, format!("{key} starts now"));
        }
        RunControl::Note { text } => {
            let text = text.trim().to_string();
            if text.is_empty() {
                return Err("the note is empty".into());
            }
            run.notes.push(RunNote { at: now, text });
            run.log(now, "Note added for later workers");
        }
        RunControl::Message { ticket, text } => {
            let id = find(run, &ticket)?;
            let t = run.ticket(&id).expect("found above");
            let session = t
                .session
                .clone()
                .or_else(|| {
                    (t.role == TicketRole::Verify)
                        .then(|| run.qa.session.clone())
                        .flatten()
                })
                .ok_or_else(|| format!("no agent is on {}", t.key))?;
            if text.trim().is_empty() {
                return Err("the message is empty".into());
            }
            return Ok(ControlEffect::Message {
                session,
                text: text.trim().to_string(),
            });
        }
        RunControl::RetryQa => {
            if !matches!(
                run.qa.phase,
                QaPhase::Abandoned | QaPhase::GaveUp | QaPhase::Failed
            ) {
                return Err(format!("QA is {}", run.qa.phase.label()));
            }
            if run.qa.rounds >= run.spec.max_qa_rounds {
                run.spec.max_qa_rounds = run.qa.rounds + 1;
            }
            run.qa.phase = QaPhase::Waiting;
            run.qa.session = None;
            if matches!(run.status, RunStatus::Failed | RunStatus::Stopped) {
                run.status = RunStatus::Running;
            }
            sync_verify(run);
            run.log(now, "QA will run again");
        }
    }
    run.updated_at = now;
    Ok(ControlEffect::None)
}

/// Whether an active run is working on `issue_id`: the label intake leaves
/// such a ticket alone.
pub fn owned_by_run(runs: &[ProjectRun], issue_id: &str) -> bool {
    runs.iter().filter(|r| r.status.is_active()).any(|r| {
        r.tickets
            .iter()
            .any(|t| t.issue_id == issue_id && t.phase != TicketPhase::External)
    })
}

/// Drop all but the newest [`FINISHED_KEPT`] finished runs.
pub fn prune(runs: &mut Vec<ProjectRun>) {
    let mut finished: Vec<(i64, String)> = runs
        .iter()
        .filter(|r| !r.status.is_active())
        .map(|r| (r.updated_at, r.id.clone()))
        .collect();
    finished.sort_by(|a, b| b.cmp(a));
    let drop: Vec<String> = finished
        .into_iter()
        .skip(FINISHED_KEPT)
        .map(|(_, id)| id)
        .collect();
    runs.retain(|r| !drop.contains(&r.id));
}

/// The text a QA failure files as a fix ticket: the failed steps and the
/// summary, as Markdown.
pub fn fix_description(run: &ProjectRun) -> String {
    let mut text = String::new();
    if let Some(change) = &run.spec.change {
        text.push_str(&format!("Part of OpenSpec change `{change}`.\n\n"));
    }
    text.push_str(&format!("QA round {} failed.\n", run.qa.rounds));
    if !run.qa.failed_steps.is_empty() {
        text.push_str("\nFailed steps:\n");
        for s in &run.qa.failed_steps {
            text.push_str(&format!("- {s}\n"));
        }
    }
    if let Some(summary) = &run.qa.summary {
        text.push_str(&format!("\n{summary}\n"));
    }
    text
}

/// Why a run cannot start, or a ticket of it cannot: no agent to run.
pub const NO_AGENT: &str =
    "pick an agent for the run, or set a default agent in Settings › Harness";

/// The agent a run's sessions launch: the run's own, else this machine's
/// default (`settings.harness.agent_command`). A run always runs an agent:
/// with neither, the start is refused with [`NO_AGENT`], since a worker
/// started with none gets a worktree and no session, and nothing builds.
pub fn resolve_agent(run_agent: Option<&str>, default: Option<&str>) -> Result<String, String> {
    [run_agent, default]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|c| !c.is_empty())
        .map(str::to_string)
        .ok_or_else(|| NO_AGENT.to_string())
}

/// What the run does about its lead session this minute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LeadStep {
    /// Open the run's lead (and nest the run's open sessions under it).
    Open,
    /// The lead is there: nest new sessions under it.
    Keep,
    /// The lead the run opened was closed: forget it and say so once. The
    /// run goes on without one; nothing new is nested.
    Gone,
    /// Nothing: the run is over, or its lead already went.
    Nothing,
}

/// Decide the lead: an active run that never opened its own lead opens one
/// (a run from before leads too, whose lead was its first worker); one whose
/// lead was closed carries on without it. `lead_open` is whether
/// `run.lead` names a session that is still open.
pub fn lead_step(run: &ProjectRun, lead_open: bool) -> LeadStep {
    if !run.status.is_active() {
        return LeadStep::Nothing;
    }
    if !run.lead_opened {
        return LeadStep::Open;
    }
    match (&run.lead, lead_open) {
        (Some(_), true) => LeadStep::Keep,
        (Some(_), false) => LeadStep::Gone,
        (None, _) => LeadStep::Nothing,
    }
}

/// The session a new agent of the run nests under (`started_by`), if any:
/// the run's lead, never the session itself. A run whose own lead could not
/// be opened yet falls back to its first worker, as runs before leads did,
/// and returns `Err(session)` to make that worker the lead.
pub fn nest_under(run: &ProjectRun, session: &str) -> Result<Option<String>, String> {
    match &run.lead {
        Some(lead) if lead == session => Ok(None),
        Some(lead) => Ok(Some(lead.clone())),
        None if run.lead_opened => Ok(None),
        None => Err(session.to_string()),
    }
}

/// The run's tickets as lines for its lead: key, title, phase and why.
pub fn ticket_lines(run: &ProjectRun) -> String {
    run.tickets
        .iter()
        .map(|t| {
            let role = match t.role {
                TicketRole::Verify => " (QA)",
                TicketRole::Fix => " (fix)",
                TicketRole::Build => "",
            };
            let mut line = format!("- {} {}{role}: {}", t.key, t.title, t.phase.label());
            let blockers = t.open_blockers(&run.tickets);
            if t.phase == TicketPhase::Waiting && !blockers.is_empty() {
                line.push_str(&format!(" (blocked by {})", blockers.join(", ")));
            }
            if !t.reason.is_empty() {
                line.push_str(&format!(" — {}", t.reason));
            }
            line
        })
        .collect::<Vec<_>>()
        .join("\n")
}

/// The events logged since `before` (the newest event before the minute),
/// oldest first: what the lead is told after a minute.
pub fn fresh_events(run: &ProjectRun, before: Option<&RunEvent>) -> Vec<String> {
    let mut out: Vec<String> = run
        .events
        .iter()
        .take_while(|e| Some(*e) != before)
        .map(|e| e.text.clone())
        .collect();
    out.reverse();
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use okena_core::project_run::ProjectRunSpec;
    use okena_core::tasks::TaskId;

    fn task(id: &str, key: &str, title: &str, state: TaskState) -> Task {
        Task {
            id: TaskId::new("linear", id),
            display_key: key.into(),
            title: title.into(),
            description: None,
            state,
            state_name: String::new(),
            url: format!("https://linear.app/acme/issue/{key}"),
            branch_name: String::new(),
            updated_at: String::new(),
            kind: Default::default(),
            parent_id: None,
            parent_key: None,
            labels: Vec::new(),
            groups: Vec::new(),
        }
    }

    fn blocks(blocker: &str, key: &str, task: &str) -> TaskBlocker {
        TaskBlocker {
            task: task.into(),
            blocker: blocker.into(),
            blocker_key: key.into(),
            blocker_state: TaskState::Todo,
        }
    }

    /// ENG-1 and ENG-2 independent, ENG-3 blocked by both, ENG-4 Verify.
    fn run() -> ProjectRun {
        let mut spec = ProjectRunSpec::new("linear", "p1");
        spec.max_parallel = 2;
        let mut r = ProjectRun::new("r1", spec, 0);
        let tasks = vec![
            task("a", "ENG-1", "Data model", TaskState::Todo),
            task("b", "ENG-2", "Search API", TaskState::Todo),
            task("c", "ENG-3", "Search page", TaskState::Todo),
            task("v", "ENG-4", "Verify add-search", TaskState::Todo),
        ];
        merge_tickets(
            &mut r,
            &tasks,
            &[blocks("a", "ENG-1", "c"), blocks("b", "ENG-2", "c")],
            0,
        );
        r
    }

    fn phase(r: &ProjectRun, key: &str) -> TicketPhase {
        r.ticket(key).unwrap().phase
    }

    fn started(r: &mut ProjectRun, key: &str, session: &str) {
        let t = r.ticket_mut(key).unwrap();
        t.phase = TicketPhase::Starting;
        t.session = Some(session.into());
        t.attempts += 1;
    }

    fn looped(phase: LoopPhase) -> SessionView {
        SessionView {
            looped: Some(AgentLoop {
                phase,
                pr_url: Some("https://github.com/acme/app/pull/7".into()),
                ..Default::default()
            }),
            ..Default::default()
        }
    }

    #[test]
    fn a_run_waiting_on_a_wireframe_starts_nothing_but_start_now() {
        let mut r = run();
        r.wireframe_gate = Some("waiting on wireframe review".into());
        assert!(plan(&mut r, &[], &[]).start.is_empty());
        assert_eq!(
            phase(&r, "ENG-1"),
            TicketPhase::Queued,
            "queued, not failed"
        );
        r.ticket_mut("ENG-2").unwrap().start_now = true;
        assert_eq!(plan(&mut r, &[], &[]).start, vec!["b"]);
        r.wireframe_gate = None;
        assert!(plan(&mut r, &[], &[]).start.contains(&"a".to_string()));
    }

    #[test]
    fn the_verify_ticket_is_told_apart_by_key_title_or_label() {
        let v = task("v", "ENG-4", "Verify add-search", TaskState::Todo);
        assert!(is_verify(&v, None));
        assert!(!is_verify(&v, Some("ENG-9")));
        let mut other = task("x", "ENG-9", "QA pass", TaskState::Todo);
        assert!(is_verify(&other, Some("eng-9")));
        assert!(!is_verify(&other, None));
        other.labels = vec!["okena:verify".into()];
        assert!(is_verify(&other, None));
    }

    #[test]
    fn tickets_start_in_order_up_to_the_cap_and_wait_on_blockers() {
        let mut r = run();
        assert_eq!(r.verify().unwrap().key, "ENG-4");
        let p = plan(&mut r, &[], &[]);
        assert_eq!(p.start, vec!["a", "b"]);
        assert_eq!(phase(&r, "ENG-3"), TicketPhase::Waiting);
        assert!(!p.start_qa);

        started(&mut r, "ENG-1", "s1");
        started(&mut r, "ENG-2", "s2");
        // Both slots taken: nothing more.
        assert!(plan(&mut r, &[], &[]).start.is_empty());

        // One merges: ENG-3 still waits on ENG-2.
        follow(
            r.ticket_mut("ENG-1").unwrap(),
            Some(&looped(LoopPhase::Merged)),
            LoopGoal::Merged,
            5,
        );
        assert_eq!(phase(&r, "ENG-1"), TicketPhase::Done);
        assert!(plan(&mut r, &[], &[]).start.is_empty());
        assert_eq!(phase(&r, "ENG-3"), TicketPhase::Waiting);

        follow(
            r.ticket_mut("ENG-2").unwrap(),
            Some(&looped(LoopPhase::Merged)),
            LoopGoal::Merged,
            6,
        );
        assert_eq!(plan(&mut r, &[], &[]).start, vec!["c"]);
    }

    #[test]
    fn a_blocker_outside_the_run_counts_by_its_state() {
        let mut r = ProjectRun::new("r", ProjectRunSpec::new("linear", "p"), 0);
        let tasks = vec![task("a", "ENG-1", "One", TaskState::Todo)];
        let mut outside = blocks("x", "OPS-9", "a");
        merge_tickets(&mut r, &tasks, std::slice::from_ref(&outside), 0);
        assert!(plan(&mut r, &[], &[]).start.is_empty());
        outside.blocker_state = TaskState::Done;
        merge_tickets(&mut r, &tasks, &[outside], 1);
        assert_eq!(plan(&mut r, &[], &[]).start, vec!["a"]);
    }

    #[test]
    fn a_ticket_the_intake_owns_is_left_to_it() {
        let mut r = run();
        let p = plan(&mut r, &["a".to_string()], &[]);
        assert_eq!(p.start, vec!["b"]);
        assert_eq!(phase(&r, "ENG-1"), TicketPhase::External);
        assert!(owned_by_run(std::slice::from_ref(&r), "b"));
        assert!(!owned_by_run(std::slice::from_ref(&r), "a"));
        // Closed by the intake's agent: done for the run too.
        let tasks = vec![task("a", "ENG-1", "Data model", TaskState::Done)];
        merge_tickets(&mut r, &tasks, &[], 3);
        assert_eq!(phase(&r, "ENG-1"), TicketPhase::Done);
    }

    #[test]
    fn a_ticket_claimed_elsewhere_waits_for_its_claim_to_go() {
        let mut r = run();
        let claimed = vec!["a".to_string()];
        let p = plan(&mut r, &[], &claimed);
        assert_eq!(p.start, vec!["b"]);
        assert_eq!(phase(&r, "ENG-1"), TicketPhase::External);
        assert_eq!(r.ticket_mut("ENG-1").unwrap().reason, CLAIMED_ELSEWHERE);
        // Still claimed: still left alone.
        assert!(!plan(&mut r, &[], &claimed).start.contains(&"a".to_string()));
        // The claim was released without the work done: the run takes it.
        assert!(plan(&mut r, &[], &[]).start.contains(&"a".to_string()));
    }

    #[test]
    fn a_ticket_the_intake_owned_stays_external_after_it() {
        let mut r = run();
        plan(&mut r, &["a".to_string()], &[]);
        plan(&mut r, &[], &[]);
        assert_eq!(phase(&r, "ENG-1"), TicketPhase::External);
    }

    #[test]
    fn a_reviewed_goal_finishes_at_reviewed_and_a_closed_session_fails() {
        let mut r = run();
        started(&mut r, "ENG-1", "s1");
        let t = r.ticket_mut("ENG-1").unwrap();
        follow(
            t,
            Some(&looped(LoopPhase::CiAndReviews)),
            LoopGoal::Reviewed,
            1,
        );
        assert_eq!(t.phase, TicketPhase::InReview);
        assert!(t.pr_url.is_some());
        follow(t, Some(&looped(LoopPhase::Done)), LoopGoal::Reviewed, 2);
        assert_eq!(t.phase, TicketPhase::Done);
        assert!(!t.synced);

        started(&mut r, "ENG-2", "s2");
        let t = r.ticket_mut("ENG-2").unwrap();
        let mut view = looped(LoopPhase::Implementing);
        view.closed = true;
        follow(t, Some(&view), LoopGoal::Merged, 3);
        assert_eq!(t.phase, TicketPhase::Failed);
        assert!(t.reason.contains("merged"), "{}", t.reason);

        started(&mut r, "ENG-3", "s3");
        let t = r.ticket_mut("ENG-3").unwrap();
        follow(t, None, LoopGoal::Merged, 4);
        assert_eq!(t.reason, "its agent session was deleted");
    }

    #[test]
    fn qa_waits_for_every_build_then_fixes_then_runs_again() {
        let mut r = run();
        for (key, s) in [("ENG-1", "s1"), ("ENG-2", "s2"), ("ENG-3", "s3")] {
            started(&mut r, key, s);
            follow(
                r.ticket_mut(key).unwrap(),
                Some(&looped(LoopPhase::Merged)),
                LoopGoal::Merged,
                1,
            );
        }
        let p = plan(&mut r, &[], &[]);
        assert!(p.start_qa);
        // The daemon started it.
        r.qa.phase = QaPhase::Testing;
        r.qa.rounds = 1;
        r.qa.session = Some("qa".into());
        follow_qa(&mut r, Some(&SessionView::default()), 2);
        assert_eq!(phase(&r, "ENG-4"), TicketPhase::Building);

        let failed = SessionView {
            verification: Some(Verification {
                id: "v1".into(),
                verdict: Some(VerificationVerdict::Failed),
                summary: Some("search shows no results".into()),
                failed: vec!["Search returns matches".into()],
            }),
            ..Default::default()
        };
        follow_qa(&mut r, Some(&failed), 3);
        assert_eq!(r.qa.phase, QaPhase::Failed);
        // The same verdict is not judged twice.
        follow_qa(&mut r, Some(&failed), 4);
        assert_eq!(r.qa.phase, QaPhase::Failed);

        // No fix ticket from the agent: after the grace, the run files one.
        let mut filed = false;
        for _ in 0..=FIX_GRACE_MINUTES {
            filed |= plan(&mut r, &[], &[]).file_fix;
        }
        assert!(filed);
        assert!(fix_description(&r).contains("- Search returns matches"));
        r.qa.fix_filed = true;

        // A fix arrives, is built, and QA runs again.
        let mut tasks: Vec<Task> = ["a", "b", "c"]
            .iter()
            .zip(["ENG-1", "ENG-2", "ENG-3"])
            .map(|(id, key)| task(id, key, "x", TaskState::Done))
            .collect();
        tasks.push(task("v", "ENG-4", "Verify add-search", TaskState::Todo));
        tasks.push(task("f", "ENG-5", "Fix search", TaskState::Todo));
        merge_tickets(&mut r, &tasks, &[], 5);
        assert_eq!(r.ticket("ENG-5").unwrap().role, TicketRole::Fix);
        let p = plan(&mut r, &[], &[]);
        assert_eq!(p.start, vec!["f"]);
        assert!(!p.rerun_qa);
        started(&mut r, "ENG-5", "s5");
        follow(
            r.ticket_mut("ENG-5").unwrap(),
            Some(&looped(LoopPhase::Merged)),
            LoopGoal::Merged,
            6,
        );
        assert!(plan(&mut r, &[], &[]).rerun_qa);

        r.qa.phase = QaPhase::Testing;
        r.qa.rounds = 2;
        let passed = SessionView {
            verification: Some(Verification {
                id: "v2".into(),
                verdict: Some(VerificationVerdict::Passed),
                ..Default::default()
            }),
            ..Default::default()
        };
        follow_qa(&mut r, Some(&passed), 7);
        assert_eq!(phase(&r, "ENG-4"), TicketPhase::Done);
        assert_eq!(plan(&mut r, &[], &[]).finished, Some(RunStatus::Done));
    }

    #[test]
    fn qa_gives_up_after_its_rounds_and_a_failed_build_holds_it() {
        let mut r = run();
        r.spec.max_qa_rounds = 1;
        for key in ["ENG-1", "ENG-2"] {
            started(&mut r, key, "s");
            follow(
                r.ticket_mut(key).unwrap(),
                Some(&looped(LoopPhase::Merged)),
                LoopGoal::Merged,
                1,
            );
        }
        started(&mut r, "ENG-3", "s3");
        follow(
            r.ticket_mut("ENG-3").unwrap(),
            Some(&looped(LoopPhase::Failed)),
            LoopGoal::Merged,
            2,
        );
        assert!(!plan(&mut r, &[], &[]).start_qa, "a failed build holds QA");
        assert_eq!(r.attention(), vec!["ENG-3 failed: its loop gave up"]);

        control(
            &mut r,
            RunControl::Skip {
                ticket: "eng-3".into(),
            },
            3,
        )
        .unwrap();
        assert!(plan(&mut r, &[], &[]).start_qa);
        r.qa.phase = QaPhase::Testing;
        r.qa.rounds = 1;
        let failed = SessionView {
            verification: Some(Verification {
                id: "v1".into(),
                verdict: Some(VerificationVerdict::Inconclusive),
                ..Default::default()
            }),
            ..Default::default()
        };
        follow_qa(&mut r, Some(&failed), 4);
        assert_eq!(r.qa.phase, QaPhase::GaveUp);
        assert_eq!(plan(&mut r, &[], &[]).finished, Some(RunStatus::Failed));

        // Retry QA gives it one more round.
        control(&mut r, RunControl::RetryQa, 5).unwrap();
        assert_eq!(r.qa.phase, QaPhase::Waiting);
        assert_eq!(r.spec.max_qa_rounds, 2);
        assert!(plan(&mut r, &[], &[]).start_qa);
    }

    #[test]
    fn a_qa_session_gone_without_a_verdict_is_abandoned() {
        let mut r = run();
        r.qa.phase = QaPhase::Testing;
        r.qa.session = Some("qa".into());
        follow_qa(&mut r, None, 1);
        assert_eq!(r.qa.phase, QaPhase::Abandoned);
        assert_eq!(phase(&r, "ENG-4"), TicketPhase::Failed);
    }

    #[test]
    fn pause_stops_starts_and_start_now_jumps_the_queue_and_the_cap() {
        let mut r = run();
        control(&mut r, RunControl::Pause, 1).unwrap();
        assert!(plan(&mut r, &[], &[]).start.is_empty());
        assert!(control(&mut r, RunControl::Pause, 1).is_err());
        control(&mut r, RunControl::Resume, 2).unwrap();

        started(&mut r, "ENG-1", "s1");
        started(&mut r, "ENG-2", "s2");
        control(
            &mut r,
            RunControl::StartNow {
                ticket: "ENG-3".into(),
            },
            3,
        )
        .unwrap();
        assert_eq!(plan(&mut r, &[], &[]).start, vec!["c"]);

        control(&mut r, RunControl::Stop, 4).unwrap();
        assert!(plan(&mut r, &[], &[]).start.is_empty());
        assert!(!r.status.is_active());
    }

    #[test]
    fn retry_parallelism_notes_and_messages() {
        let mut r = run();
        started(&mut r, "ENG-1", "s1");
        follow(r.ticket_mut("ENG-1").unwrap(), None, LoopGoal::Merged, 1);
        assert!(
            control(
                &mut r,
                RunControl::Retry {
                    ticket: "ENG-2".into()
                },
                2
            )
            .is_err()
        );
        control(
            &mut r,
            RunControl::Retry {
                ticket: "ENG-1".into(),
            },
            2,
        )
        .unwrap();
        let t = r.ticket("ENG-1").unwrap();
        assert_eq!(
            (t.phase, t.session.as_deref(), t.attempts),
            (TicketPhase::Waiting, None, 1)
        );

        control(&mut r, RunControl::SetParallel { max_parallel: 99 }, 3).unwrap();
        assert_eq!(r.spec.max_parallel, MAX_PARALLEL);

        control(
            &mut r,
            RunControl::Note {
                text: " use the v2 client ".into(),
            },
            4,
        )
        .unwrap();
        assert_eq!(r.notes[0].text, "use the v2 client");
        assert!(control(&mut r, RunControl::Note { text: " ".into() }, 4).is_err());

        assert!(
            control(
                &mut r,
                RunControl::Message {
                    ticket: "ENG-2".into(),
                    text: "hi".into()
                },
                5
            )
            .is_err()
        );
        started(&mut r, "ENG-2", "s2");
        assert_eq!(
            control(
                &mut r,
                RunControl::Message {
                    ticket: "ENG-2".into(),
                    text: "hi".into()
                },
                5
            ),
            Ok(ControlEffect::Message {
                session: "s2".into(),
                text: "hi".into()
            })
        );
        assert!(
            control(
                &mut r,
                RunControl::Skip {
                    ticket: "ENG-4".into()
                },
                6
            )
            .is_err()
        );
    }

    #[test]
    fn a_ticket_already_done_when_the_run_starts_is_done_and_a_restart_mid_start_fails() {
        let mut r = ProjectRun::new("r", ProjectRunSpec::new("linear", "p"), 0);
        merge_tickets(
            &mut r,
            &[task("a", "ENG-1", "One", TaskState::Done)],
            &[],
            0,
        );
        assert_eq!(phase(&r, "ENG-1"), TicketPhase::Done);
        // No Verify ticket: the run ends when the builds do.
        assert_eq!(plan(&mut r, &[], &[]).finished, Some(RunStatus::Done));

        let mut t = RunTicket::new("b", "ENG-2");
        t.phase = TicketPhase::Starting;
        follow(&mut t, None, LoopGoal::Merged, 1);
        assert_eq!(t.reason, "the start never finished");
    }

    #[test]
    fn only_the_newest_finished_runs_are_kept() {
        let mut runs: Vec<ProjectRun> = (0..15)
            .map(|i| {
                let mut r = ProjectRun::new(format!("r{i}"), ProjectRunSpec::new("linear", "p"), i);
                r.updated_at = i;
                r.status = if i == 0 {
                    RunStatus::Running
                } else {
                    RunStatus::Done
                };
                r
            })
            .collect();
        prune(&mut runs);
        assert_eq!(runs.len(), 1 + FINISHED_KEPT);
        assert!(runs.iter().any(|r| r.id == "r0"));
        assert!(!runs.iter().any(|r| r.id == "r1"));
    }

    #[test]
    fn a_run_runs_its_own_agent_else_the_default_else_none_at_all() {
        assert_eq!(
            resolve_agent(Some("codex"), Some("claude")).unwrap(),
            "codex"
        );
        assert_eq!(resolve_agent(Some("  "), Some("claude")).unwrap(), "claude");
        assert_eq!(resolve_agent(None, Some(" claude ")).unwrap(), "claude");
        // No silent "none": a run with no agent would cut worktrees with
        // nobody in them.
        assert_eq!(resolve_agent(None, None).unwrap_err(), NO_AGENT);
        assert_eq!(resolve_agent(Some(""), Some("")).unwrap_err(), NO_AGENT);
    }

    #[test]
    fn a_run_opens_its_lead_once_and_carries_on_when_it_is_closed() {
        let mut r = run();
        assert_eq!(lead_step(&r, false), LeadStep::Open);
        // A run from before leads, nested under its first worker, still
        // opens its own.
        r.lead = Some("s1".into());
        assert_eq!(lead_step(&r, true), LeadStep::Open);
        r.lead = Some("lead".into());
        r.lead_opened = true;
        assert_eq!(lead_step(&r, true), LeadStep::Keep);
        assert_eq!(lead_step(&r, false), LeadStep::Gone);
        r.lead = None;
        assert_eq!(lead_step(&r, false), LeadStep::Nothing, "not opened again");
        // A finished run leaves its lead alone.
        r.lead_opened = false;
        r.status = RunStatus::Stopped;
        assert_eq!(lead_step(&r, false), LeadStep::Nothing);
    }

    #[test]
    fn workers_nest_under_the_lead_and_never_under_themselves() {
        let mut r = run();
        // No lead yet (it could not be opened): the first worker leads.
        assert_eq!(nest_under(&r, "s1"), Err("s1".to_string()));
        r.lead = Some("lead".into());
        r.lead_opened = true;
        assert_eq!(nest_under(&r, "s1"), Ok(Some("lead".into())));
        assert_eq!(nest_under(&r, "lead"), Ok(None));
        // The lead was closed: nothing to nest under, and no worker takes
        // its place.
        r.lead = None;
        assert_eq!(nest_under(&r, "s2"), Ok(None));
    }

    #[test]
    fn the_lead_is_told_each_ticket_and_what_happened_since_last_time() {
        let mut r = run();
        let lines = ticket_lines(&r);
        assert!(lines.contains("- ENG-3 Search page: "), "{lines}");
        assert!(lines.contains("ENG-4 Verify add-search (QA)"), "{lines}");
        let before = r.events.first().cloned();
        r.log(5, "Started ENG-1 on `feat/eng-1`");
        r.log(5, "Started ENG-2 on `feat/eng-2`");
        assert_eq!(
            fresh_events(&r, before.as_ref()),
            [
                "Started ENG-1 on `feat/eng-1`",
                "Started ENG-2 on `feat/eng-2`"
            ]
        );
        let last = r.events.first().cloned();
        assert!(fresh_events(&r, last.as_ref()).is_empty());
    }

    #[test]
    fn a_ticket_whose_starts_failed_is_started_again_on_retry() {
        // A run whose every start failed ("the start never finished", then a
        // worktree left behind): Retry puts each ticket back in line.
        let mut r = run();
        for key in ["ENG-1", "ENG-2"] {
            let t = r.ticket_mut(key).unwrap();
            t.phase = TicketPhase::Failed;
            t.attempts = 2;
            t.reason = "could not start: no worktrees were created".into();
        }
        assert!(plan(&mut r, &[], &[]).start.is_empty());
        control(
            &mut r,
            RunControl::Retry {
                ticket: "ENG-1".into(),
            },
            9,
        )
        .unwrap();
        assert_eq!(plan(&mut r, &[], &[]).start, vec!["a"]);
        assert_eq!(
            r.ticket("ENG-1").unwrap().attempts,
            2,
            "attempts are not capped"
        );
    }
}
