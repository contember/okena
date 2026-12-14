//! Loops: what the supervisor does about a looped session's PR, decided
//! from facts alone.
//!
//! Each minute the daemon reads the PR (one GraphQL call), looks at the
//! agent, and asks [`decide`] what to do. The answer is a short list of
//! [`LoopAction`]s: wake the agent with a nudge, arm auto-merge, ask a
//! reviewer, tell a person, or end the loop. No model is asked anything:
//! whether CI is green is a fact, and so is whether the agent has been told.
//!
//! The rules, in the order they are tried:
//!
//! - One nudge per new fact. A fact is remembered once told (a failing set on
//!   a head commit, a thread count, a conflict on a head commit, a "done"
//!   report), so the next minute does not repeat it.
//! - Only an idle agent is nudged; a working one is left to finish its turn,
//!   and the fact stays new until it stops.
//! - Waiting on CI, a reviewer or GitHub's merge spends nothing. The budget
//!   (`max_nudges`) counts nudges only, and running out ends the loop failed.
//! - `reviewed` ends when the PR is approved, CI is green and no thread is
//!   open. `merged` ends only when GitHub says MERGED.
//!
//! See `docs/reference/automations.md#loops`.

use std::collections::BTreeMap;

use okena_core::agent_loop::{AgentLoop, LoopGoal, LoopPhase};
use okena_core::api::{CiStatus, MergeState, PrState, ReviewDecision};
use serde::{Deserialize, Serialize};

use crate::config::LoopsConfig;

/// Finished loops kept for status, newest last.
pub const FINISHED_KEPT: usize = 30;

/// What the supervisor remembers of one looped session.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoopState {
    /// The agent session's project id.
    pub session: String,
    pub goal: LoopGoal,
    pub phase: LoopPhase,
    /// Unix seconds.
    pub started_at: i64,
    pub finished_at: Option<i64>,
    /// Why it ended, or the last thing it did.
    pub detail: String,
    /// Nudges sent, against `max_nudges`.
    pub nudges: u32,
    /// Where to look for the PR before one is known: the intake knows the
    /// branch it started the work on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hint: Option<BranchRef>,
    /// The PR followed, once found.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub pr: Option<PrRef>,
    /// Facts the agent has already been told.
    pub nudged: Nudged,
    /// Auto-merge armed by this loop, so cancelling disarms only its own.
    pub auto_merge_armed: bool,
    /// The head commit auto-merge was last armed on. GitHub clears auto-merge
    /// in some cases (a merge-queue eviction); it is armed again once per
    /// new head, never once a minute.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub armed_sha: Option<String>,
    /// The reviewer asked (or found already asked), and when.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reviewer: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub review_requested_at: Option<i64>,
    pub reminded: bool,
    pub escalated: bool,
    /// Since when the agent has been idle at its prompt, as seen by the ticks.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub idle_since: Option<i64>,
    /// The last tick the agent was seen working, or the loop started.
    pub last_activity: i64,
    /// Who the loop waits on: `agent`, `ci`, `reviewer` or `merge`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub waiting_on: Option<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct BranchRef {
    /// The repository's main checkout.
    pub repo_path: String,
    pub branch: String,
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrRef {
    /// A checkout of the PR's repository, for `gh` to run in.
    pub repo_path: String,
    pub number: u32,
    pub url: String,
}

/// What the agent has been told, so each fact is told once.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Nudged {
    /// `<head sha>:<failing checks>` of the last CI failure told.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ci: Option<String>,
    /// Unresolved threads told about. Falls with the count, so a thread
    /// opened after others were resolved is new again.
    pub threads: usize,
    /// Head commit a "changes requested" was told on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub changes_requested: Option<String>,
    /// Head commit a conflict was told on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub conflict: Option<String>,
    /// Head commit "behind base" was told on.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub behind: Option<String>,
    /// The `reported_at` of the "done" report last answered.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<u64>,
    /// The idle stretch (its `idle_since`) a stall was told about.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub stalled: Option<i64>,
}

impl LoopState {
    pub fn new(session: &str, goal: LoopGoal, now: i64) -> Self {
        Self {
            session: session.to_string(),
            goal,
            started_at: now,
            last_activity: now,
            ..Self::default()
        }
    }

    /// What the session's card shows.
    pub fn summary(&self, config: &LoopsConfig) -> AgentLoop {
        AgentLoop {
            goal: self.goal,
            phase: self.phase,
            nudges: self.nudges,
            max_nudges: config.max_nudges,
            waiting_on: if self.phase.is_finished() {
                None
            } else {
                self.waiting_on.clone()
            },
            detail: Some(self.detail.clone()).filter(|d| !d.is_empty()),
            pr_url: self.pr.as_ref().map(|p| p.url.clone()),
            reviewer: self.reviewer.clone(),
        }
    }
}

/// A PR as one read of it says.
#[derive(Clone, Debug, PartialEq)]
pub struct PrFacts {
    pub number: u32,
    pub url: String,
    pub state: PrState,
    pub head_sha: String,
    pub base: String,
    pub author: String,
    pub merge_state: MergeState,
    pub review_decision: Option<ReviewDecision>,
    /// Approved: the review decision says so, or, on a repo that requires no
    /// review, someone's latest review approves.
    pub approved: bool,
    pub unresolved_threads: usize,
    /// `None`: no checks at all.
    pub ci: Option<CiStatus>,
    /// Checks still running.
    pub pending: usize,
    /// Names of the failing checks, sorted.
    pub failing: Vec<String>,
    /// Actions run ids behind the failing checks, for their logs.
    pub failing_runs: Vec<u64>,
    pub auto_merge: bool,
    /// Logins whose review is requested and not yet given.
    pub requested_reviewers: Vec<String>,
}

/// The agent, as the daemon sees it this minute.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentFacts {
    /// The session was closed or deleted.
    pub gone: bool,
    /// Idle at its prompt: its turn has ended.
    pub idle: bool,
    /// It reported `done` or `ready_for_review`: the report's `reported_at`
    /// (0 when unstamped).
    pub claimed_done: Option<u64>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct Observed {
    /// Unix seconds.
    pub now: i64,
    pub agent: AgentFacts,
    /// `None`: no PR found for the session yet.
    pub pr: Option<PrFacts>,
}

/// Which nudge: each is a flow in the knowledge store (`loop-*`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NudgeKind {
    CiFailed,
    Review,
    Conflict,
    Behind,
    NotDone,
    Stalled,
}

#[derive(Clone, Debug, PartialEq)]
pub enum LoopAction {
    /// Wake the agent with this flow. For `CiFailed` the daemon fills `log`
    /// from `runs` before rendering.
    Nudge {
        kind: NudgeKind,
        vars: BTreeMap<&'static str, String>,
        runs: Vec<u64>,
    },
    /// `gh pr merge --auto --<method>`.
    ArmAutoMerge,
    /// `gh pr merge --disable-auto`.
    DisarmAutoMerge,
    /// `gh pr edit --add-reviewer <login>`.
    RequestReviewer(String),
    /// A comment on the PR mentioning the reviewer.
    RemindReviewer(String),
    /// Tell a person: a notification, and Slack when configured.
    Escalate(String),
    /// The loop ended in this phase.
    Finished(LoopPhase),
}

/// What to do this minute. Updates `state` as if every action is carried
/// out: a nudge counts once decided, so a failure to deliver one is not
/// retried every minute.
///
/// `rotation` is the shared cursor into `config.merge.reviewers`, so loops
/// take turns asking each reviewer.
pub fn decide(
    state: &mut LoopState,
    config: &LoopsConfig,
    observed: &Observed,
    rotation: &mut usize,
) -> Vec<LoopAction> {
    if state.phase.is_finished() {
        return Vec::new();
    }
    let now = observed.now;
    let mut out = Vec::new();

    if observed.agent.gone {
        if state.auto_merge_armed {
            out.push(LoopAction::DisarmAutoMerge);
            state.auto_merge_armed = false;
        }
        finish(
            state,
            LoopPhase::Cancelled,
            "the session was closed",
            now,
            &mut out,
        );
        return out;
    }

    if observed.agent.idle {
        state.idle_since.get_or_insert(now);
    } else {
        state.idle_since = None;
        state.last_activity = now;
    }

    let Some(pr) = &observed.pr else {
        state.phase = LoopPhase::Implementing;
        state.waiting_on = Some("agent".into());
        let missing = vec!["no pull request is open for this work yet".to_string()];
        let base = BTreeMap::from([
            ("pr", "this session's pull request".to_string()),
            ("number", String::new()),
            ("url", "not opened yet".to_string()),
        ]);
        nudge_agent(
            state, config, observed, None, &missing, &missing, base, &mut out,
        );
        return out;
    };

    match pr.state {
        PrState::Merged => {
            state.auto_merge_armed = false;
            finish(state, LoopPhase::Merged, "the PR merged", now, &mut out);
            return out;
        }
        PrState::Closed => {
            state.auto_merge_armed = false;
            out.push(LoopAction::Escalate(format!(
                "PR #{} ({}) was closed without merging; its loop has stopped.",
                pr.number, pr.url
            )));
            finish(
                state,
                LoopPhase::Failed,
                "the PR was closed without merging",
                now,
                &mut out,
            );
            return out;
        }
        PrState::Open | PrState::Draft => {}
    }

    if matches!(pr.ci, Some(CiStatus::Success | CiStatus::Failure))
        || state.phase == LoopPhase::CiAndReviews
    {
        state.phase = LoopPhase::CiAndReviews;
    } else {
        state.phase = LoopPhase::PrOpen;
    }
    state.nudged.threads = state.nudged.threads.min(pr.unresolved_threads);

    let draft = pr.state == PrState::Draft;
    let ci_green = matches!(pr.ci, None | Some(CiStatus::Success));
    let ci_failed = pr.ci == Some(CiStatus::Failure) && pr.pending == 0;
    let ci_running = pr.pending > 0 && !ci_failed;
    let conflicting = pr.merge_state == MergeState::Conflicting;
    let behind = pr.merge_state == MergeState::Behind;
    let changes_requested = pr.review_decision == Some(ReviewDecision::ChangesRequested);

    if state.goal == LoopGoal::Reviewed
        && pr.approved
        && ci_green
        && pr.unresolved_threads == 0
        && !conflicting
        && !draft
    {
        finish(
            state,
            LoopPhase::Done,
            "approved, green, no open threads",
            now,
            &mut out,
        );
        return out;
    }

    // What the agent has to do, and what everyone else does.
    let mut for_agent = Vec::new();
    if draft {
        for_agent.push("the PR is still a draft".to_string());
    }
    if conflicting {
        for_agent.push(format!("it conflicts with `{}`", pr.base));
    }
    if ci_failed {
        for_agent.push(format!("CI is failing: {}", pr.failing.join(", ")));
    }
    if pr.unresolved_threads > 0 {
        for_agent.push(format!(
            "{} unresolved review thread(s)",
            pr.unresolved_threads
        ));
    }
    if changes_requested {
        for_agent.push("a reviewer requested changes".to_string());
    }
    if behind {
        for_agent.push(format!("it is behind `{}`", pr.base));
    }
    let mut waiting = Vec::new();
    if ci_running || pr.ci == Some(CiStatus::Pending) {
        waiting.push("CI is still running".to_string());
    }
    if !pr.approved && !changes_requested {
        waiting.push("no approving review yet".to_string());
    }
    if state.goal == LoopGoal::Merged && waiting.is_empty() && for_agent.is_empty() {
        waiting.push("GitHub has not merged it yet".to_string());
    }
    state.waiting_on = Some(
        if !for_agent.is_empty() {
            "agent"
        } else if ci_running || pr.ci == Some(CiStatus::Pending) {
            "ci"
        } else if !pr.approved {
            "reviewer"
        } else {
            "merge"
        }
        .to_string(),
    );

    // Supervisor chores, which never spend the budget.
    if state.goal == LoopGoal::Merged
        && !draft
        && !pr.auto_merge
        && state.armed_sha.as_deref() != Some(pr.head_sha.as_str())
    {
        out.push(LoopAction::ArmAutoMerge);
        state.auto_merge_armed = true;
        state.armed_sha = Some(pr.head_sha.clone());
    }
    if !pr.approved && !draft {
        reviewer_ladder(
            state,
            config,
            pr,
            rotation,
            for_agent.is_empty(),
            now,
            &mut out,
        );
    }

    let mut missing = for_agent.clone();
    missing.extend(waiting);
    let base = BTreeMap::from([
        ("pr", format!("PR #{}", pr.number)),
        ("number", pr.number.to_string()),
        ("url", pr.url.clone()),
    ]);
    nudge_agent(
        state,
        config,
        observed,
        Some(pr),
        &for_agent,
        &missing,
        base,
        &mut out,
    );
    out
}

/// Ask a reviewer once CI allows, remind, then tell a person.
fn reviewer_ladder(
    state: &mut LoopState,
    config: &LoopsConfig,
    pr: &PrFacts,
    rotation: &mut usize,
    nothing_for_agent: bool,
    now: i64,
    out: &mut Vec<LoopAction>,
) {
    let merge = &config.merge;
    match (&state.reviewer, state.review_requested_at) {
        (None, _) => {
            // Someone is already asked (CODEOWNERS, the agent, a person):
            // follow them rather than asking another.
            if let Some(login) = pr.requested_reviewers.first() {
                state.reviewer = Some(login.clone());
                state.review_requested_at = Some(now);
                return;
            }
            let ci_ready = matches!(pr.ci, None | Some(CiStatus::Success)) && pr.pending == 0;
            if merge.wait_for_ci_before_review && !ci_ready {
                return;
            }
            let Some(login) = next_in_rotation(&merge.reviewers, &pr.author, *rotation) else {
                return;
            };
            *rotation = rotation.wrapping_add(1);
            out.push(LoopAction::RequestReviewer(login.clone()));
            state.reviewer = Some(login);
            state.review_requested_at = Some(now);
        }
        (Some(login), Some(at)) => {
            // Only while the PR is truly waiting on them: a red PR or open
            // threads are the agent's to fix first.
            let waiting_on_them = nothing_for_agent
                && matches!(pr.ci, None | Some(CiStatus::Success))
                && pr.pending == 0;
            if !waiting_on_them {
                return;
            }
            let minutes = (now - at) / 60;
            if !state.reminded && minutes >= merge.remind_minutes as i64 {
                state.reminded = true;
                out.push(LoopAction::RemindReviewer(login.clone()));
            }
            if !state.escalated && minutes >= merge.escalate_minutes as i64 {
                state.escalated = true;
                out.push(LoopAction::Escalate(format!(
                    "PR #{} ({}) has waited {} for a review from @{login}. CI is green and nothing is left for the agent.",
                    pr.number,
                    pr.url,
                    duration(minutes)
                )));
            }
        }
        (Some(_), None) => state.review_requested_at = Some(now),
    }
}

/// The login the shared rotation asks next for a PR by `author`: the
/// configured reviewers, blanks and the author left out, taken in turn by
/// `rotation`. `None` when nobody is left. Advancing `rotation` is the
/// caller's, once it has asked.
pub fn next_in_rotation(reviewers: &[String], author: &str, rotation: usize) -> Option<String> {
    let candidates: Vec<&String> = reviewers
        .iter()
        .filter(|r| !r.trim().is_empty() && !r.eq_ignore_ascii_case(author))
        .collect();
    if candidates.is_empty() {
        return None;
    }
    Some(candidates[rotation % candidates.len()].trim().to_string())
}

/// A review a person asked for by hand ([`crate::review_request`]): the loop
/// is raised to `merged` and follows `login` from now, so the rotation asks
/// nobody else and reminders count from now. Returns what raising the goal
/// takes (nothing: only leaving `merged` disarms).
pub fn adopt_reviewer(state: &mut LoopState, login: &str, now: i64) -> Vec<LoopAction> {
    let out = set_goal(state, LoopGoal::Merged);
    state.reviewer = Some(login.to_string());
    state.review_requested_at = Some(now);
    state.reminded = false;
    state.escalated = false;
    state.detail = format!("review requested from @{login}");
    out
}

/// At most one nudge, the most blocking new fact first, and only to an idle
/// agent.
#[allow(clippy::too_many_arguments)]
fn nudge_agent(
    state: &mut LoopState,
    config: &LoopsConfig,
    observed: &Observed,
    pr: Option<&PrFacts>,
    for_agent: &[String],
    missing: &[String],
    mut vars: BTreeMap<&'static str, String>,
    out: &mut Vec<LoopAction>,
) {
    if !observed.agent.idle {
        return;
    }
    let now = observed.now;
    let head = pr.map(|p| p.head_sha.clone()).unwrap_or_default();
    let mut chosen: Option<(NudgeKind, Vec<u64>)> = None;

    if let Some(pr) = pr {
        let ci_failed = pr.ci == Some(CiStatus::Failure) && pr.pending == 0;
        let ci_key = format!("{}:{}", pr.head_sha, pr.failing.join(","));
        let changes_requested = pr.review_decision == Some(ReviewDecision::ChangesRequested);
        if pr.merge_state == MergeState::Conflicting
            && state.nudged.conflict.as_deref() != Some(&head)
        {
            state.nudged.conflict = Some(head.clone());
            vars.insert("base", pr.base.clone());
            chosen = Some((NudgeKind::Conflict, Vec::new()));
        } else if ci_failed && state.nudged.ci.as_deref() != Some(&ci_key) {
            state.nudged.ci = Some(ci_key);
            vars.insert("checks", bullets(&pr.failing));
            vars.insert("log", String::new());
            chosen = Some((NudgeKind::CiFailed, pr.failing_runs.clone()));
        } else if pr.unresolved_threads > state.nudged.threads
            || (changes_requested && state.nudged.changes_requested.as_deref() != Some(&head))
        {
            state.nudged.threads = pr.unresolved_threads;
            if changes_requested {
                state.nudged.changes_requested = Some(head.clone());
            }
            vars.insert("count", pr.unresolved_threads.to_string());
            vars.insert(
                "decision",
                if changes_requested {
                    ", and a reviewer requested changes".to_string()
                } else {
                    String::new()
                },
            );
            chosen = Some((NudgeKind::Review, Vec::new()));
        } else if pr.merge_state == MergeState::Behind
            && state.nudged.behind.as_deref() != Some(&head)
        {
            state.nudged.behind = Some(head.clone());
            vars.insert("base", pr.base.clone());
            chosen = Some((NudgeKind::Behind, Vec::new()));
        }
    }

    if chosen.is_none()
        && let Some(report) = observed.agent.claimed_done
        && state.nudged.report != Some(report)
    {
        // Answered either way; but stopping to wait on others is right,
        // and is not worth a nudge.
        state.nudged.report = Some(report);
        if !for_agent.is_empty() {
            vars.insert("goal", state.goal.label().to_string());
            vars.insert("missing", bullets(missing));
            chosen = Some((NudgeKind::NotDone, Vec::new()));
        }
    }

    if chosen.is_none()
        && !for_agent.is_empty()
        && let Some(since) = state.idle_since
        && now - since >= config.stall_minutes as i64 * 60
        && state.nudged.stalled != Some(since)
    {
        state.nudged.stalled = Some(since);
        vars.insert("goal", state.goal.label().to_string());
        vars.insert("missing", bullets(missing));
        vars.insert("minutes", ((now - since) / 60).to_string());
        chosen = Some((NudgeKind::Stalled, Vec::new()));
    }

    let Some((kind, runs)) = chosen else {
        return;
    };
    if state.nudges >= config.max_nudges {
        out.push(LoopAction::Escalate(format!(
            "The loop on {} spent its {} nudges and stopped: {}",
            vars.get("pr").cloned().unwrap_or_default(),
            config.max_nudges,
            for_agent.join("; ")
        )));
        if state.auto_merge_armed {
            out.push(LoopAction::DisarmAutoMerge);
            state.auto_merge_armed = false;
        }
        finish(state, LoopPhase::Failed, "nudge budget spent", now, out);
        return;
    }
    state.nudges += 1;
    // A report the nudge answers is answered.
    if let Some(report) = observed.agent.claimed_done {
        state.nudged.report = Some(report);
    }
    // The agent is woken now; a stall counts from here.
    state.idle_since = Some(now);
    state.detail = format!("nudged: {}", kind_label(kind));
    out.push(LoopAction::Nudge { kind, vars, runs });
}

/// Stop the loop by hand. Disarms the auto-merge it armed.
pub fn cancel(state: &mut LoopState, now: i64) -> Vec<LoopAction> {
    let mut out = Vec::new();
    if state.phase.is_finished() {
        return out;
    }
    if state.auto_merge_armed {
        out.push(LoopAction::DisarmAutoMerge);
        state.auto_merge_armed = false;
    }
    finish(
        state,
        LoopPhase::Cancelled,
        "stopped by hand",
        now,
        &mut out,
    );
    out
}

/// Change a running loop's goal. Leaving `merged` disarms its auto-merge.
pub fn set_goal(state: &mut LoopState, goal: LoopGoal) -> Vec<LoopAction> {
    let mut out = Vec::new();
    if state.goal == LoopGoal::Merged && goal != LoopGoal::Merged && state.auto_merge_armed {
        out.push(LoopAction::DisarmAutoMerge);
        state.auto_merge_armed = false;
    }
    if state.goal != goal {
        state.armed_sha = None;
    }
    state.goal = goal;
    out
}

fn finish(state: &mut LoopState, phase: LoopPhase, why: &str, now: i64, out: &mut Vec<LoopAction>) {
    state.phase = phase;
    state.finished_at = Some(now);
    state.detail = why.to_string();
    state.waiting_on = None;
    out.push(LoopAction::Finished(phase));
}

pub fn kind_label(kind: NudgeKind) -> &'static str {
    match kind {
        NudgeKind::CiFailed => "CI failed",
        NudgeKind::Review => "review threads",
        NudgeKind::Conflict => "conflicts",
        NudgeKind::Behind => "behind base",
        NudgeKind::NotDone => "not done yet",
        NudgeKind::Stalled => "stalled",
    }
}

fn bullets(items: &[String]) -> String {
    items
        .iter()
        .map(|i| format!("- {i}"))
        .collect::<Vec<_>>()
        .join("\n")
}

fn duration(minutes: i64) -> String {
    if minutes < 60 {
        format!("{minutes} min")
    } else if minutes % 60 == 0 {
        format!("{} h", minutes / 60)
    } else {
        format!("{} h {} min", minutes / 60, minutes % 60)
    }
}

/// Keep running loops and the newest finished ones.
pub fn prune(loops: &mut Vec<LoopState>) {
    let finished = loops.iter().filter(|l| l.phase.is_finished()).count();
    let mut drop = finished.saturating_sub(FINISHED_KEPT);
    if drop == 0 {
        return;
    }
    loops.sort_by_key(|l| (l.phase.is_finished(), l.finished_at.unwrap_or(0)));
    loops.retain(|l| {
        if drop > 0 && l.phase.is_finished() {
            drop -= 1;
            false
        } else {
            true
        }
    });
}

/// Everything a tick reads of a PR, in one GraphQL request.
pub const PR_FACTS_QUERY: &str = r#"
query LoopPr($owner: String!, $name: String!, $number: Int!) {
  repository(owner: $owner, name: $name) {
    pullRequest(number: $number) {
      number url state isDraft headRefOid baseRefName mergeable mergeStateStatus reviewDecision
      author { login }
      autoMergeRequest { enabledAt }
      latestReviews(first: 30) { nodes { state } }
      reviewRequests(first: 20) { nodes { requestedReviewer { ... on User { login } } } }
      reviewThreads(first: 100) { nodes { isResolved } }
      commits(last: 1) { nodes { commit { statusCheckRollup { contexts(first: 100) { nodes {
        __typename
        ... on CheckRun { name status conclusion detailsUrl }
        ... on StatusContext { context state }
      } } } } } }
    }
  }
}"#;

/// `owner`, `name` and number of a PR from its URL.
pub fn parse_pr_url(url: &str) -> Option<(String, String, u32)> {
    let rest = url.split("://").nth(1).unwrap_or(url);
    let mut parts = rest.split('/');
    let _host = parts.next()?;
    let owner = parts.next()?.to_string();
    let name = parts.next()?.to_string();
    (parts.next()? == "pull").then_some(())?;
    let number = parts.next()?.parse().ok()?;
    Some((owner, name, number))
}

/// [`PrFacts`] from the answer to [`PR_FACTS_QUERY`].
pub fn parse_pr_facts(answer: &serde_json::Value) -> Option<PrFacts> {
    let pr = answer
        .pointer("/data/repository/pullRequest")
        .filter(|p| !p.is_null())?;
    let s = |key: &str| pr.get(key).and_then(|v| v.as_str()).unwrap_or_default();
    let draft = pr.get("isDraft").and_then(|v| v.as_bool()).unwrap_or(false);
    let state = match s("state") {
        "MERGED" => PrState::Merged,
        "CLOSED" => PrState::Closed,
        _ if draft => PrState::Draft,
        _ => PrState::Open,
    };
    let merge_state = match (s("mergeable"), s("mergeStateStatus")) {
        ("CONFLICTING", _) | (_, "DIRTY") => MergeState::Conflicting,
        (_, "BEHIND") => MergeState::Behind,
        ("MERGEABLE", _) => MergeState::Clean,
        _ => MergeState::Unknown,
    };
    let review_decision = match s("reviewDecision") {
        "APPROVED" => Some(ReviewDecision::Approved),
        "CHANGES_REQUESTED" => Some(ReviewDecision::ChangesRequested),
        "REVIEW_REQUIRED" => Some(ReviewDecision::ReviewRequired),
        "" => None,
        _ => Some(ReviewDecision::Other),
    };
    let nodes = |path: &str| {
        pr.pointer(path)
            .and_then(|v| v.as_array())
            .cloned()
            .unwrap_or_default()
    };
    let approved = match review_decision {
        Some(ReviewDecision::Approved) => true,
        None => nodes("/latestReviews/nodes")
            .iter()
            .any(|r| r["state"] == "APPROVED"),
        _ => false,
    };
    let unresolved_threads = nodes("/reviewThreads/nodes")
        .iter()
        .filter(|t| t["isResolved"] == false)
        .count();
    let requested_reviewers = nodes("/reviewRequests/nodes")
        .iter()
        .filter_map(|r| r.pointer("/requestedReviewer/login")?.as_str())
        .map(str::to_string)
        .collect();

    let contexts = pr
        .pointer("/commits/nodes/0/commit/statusCheckRollup/contexts/nodes")
        .and_then(|v| v.as_array())
        .cloned()
        .unwrap_or_default();
    let (mut passed, mut pending) = (0, 0);
    let mut failing = Vec::new();
    let mut failing_runs = Vec::new();
    for c in &contexts {
        let get = |k: &str| c.get(k).and_then(|v| v.as_str()).unwrap_or_default();
        match get("__typename") {
            "CheckRun" => {
                if get("status") != "COMPLETED" {
                    pending += 1;
                } else if matches!(
                    get("conclusion"),
                    "FAILURE" | "TIMED_OUT" | "CANCELLED" | "ACTION_REQUIRED" | "STARTUP_FAILURE"
                ) {
                    failing.push(get("name").to_string());
                    if let Some(id) = run_id(get("detailsUrl"))
                        && !failing_runs.contains(&id)
                    {
                        failing_runs.push(id);
                    }
                } else {
                    passed += 1;
                }
            }
            "StatusContext" => match get("state") {
                "FAILURE" | "ERROR" => failing.push(get("context").to_string()),
                "PENDING" | "EXPECTED" => pending += 1,
                _ => passed += 1,
            },
            _ => {}
        }
    }
    failing.sort();
    failing.dedup();
    let ci = if !failing.is_empty() {
        Some(CiStatus::Failure)
    } else if pending > 0 {
        Some(CiStatus::Pending)
    } else if passed > 0 {
        Some(CiStatus::Success)
    } else {
        None
    };

    Some(PrFacts {
        number: pr.get("number").and_then(|v| v.as_u64()).unwrap_or(0) as u32,
        url: s("url").to_string(),
        state,
        head_sha: s("headRefOid").to_string(),
        base: s("baseRefName").to_string(),
        author: pr
            .pointer("/author/login")
            .and_then(|v| v.as_str())
            .unwrap_or_default()
            .to_string(),
        merge_state,
        review_decision,
        approved,
        unresolved_threads,
        ci,
        pending,
        failing,
        failing_runs,
        auto_merge: pr.get("autoMergeRequest").is_some_and(|v| !v.is_null()),
        requested_reviewers,
    })
}

/// The run id in an Actions job URL: `…/actions/runs/<id>/job/<id>`.
fn run_id(url: &str) -> Option<u64> {
    let (_, rest) = url.split_once("/actions/runs/")?;
    rest.split('/').next()?.parse().ok()
}

#[cfg(test)]
mod tests {
    use super::*;

    const MIN: i64 = 60;

    fn config() -> LoopsConfig {
        let mut c = LoopsConfig::default();
        c.merge.reviewers = vec!["alice".into(), "bob".into()];
        c
    }

    fn pr() -> PrFacts {
        PrFacts {
            number: 7,
            url: "https://github.com/o/r/pull/7".into(),
            state: PrState::Open,
            head_sha: "a1".into(),
            base: "main".into(),
            author: "agent".into(),
            merge_state: MergeState::Clean,
            review_decision: Some(ReviewDecision::ReviewRequired),
            approved: false,
            unresolved_threads: 0,
            ci: Some(CiStatus::Pending),
            pending: 3,
            failing: vec![],
            failing_runs: vec![],
            auto_merge: false,
            requested_reviewers: vec![],
        }
    }

    fn red(pr: &mut PrFacts, checks: &[&str]) {
        pr.ci = Some(CiStatus::Failure);
        pr.pending = 0;
        pr.failing = checks.iter().map(|c| c.to_string()).collect();
        pr.failing_runs = vec![42];
    }

    fn green(pr: &mut PrFacts) {
        pr.ci = Some(CiStatus::Success);
        pr.pending = 0;
        pr.failing.clear();
        pr.failing_runs.clear();
    }

    fn idle() -> AgentFacts {
        AgentFacts {
            idle: true,
            ..AgentFacts::default()
        }
    }

    fn working() -> AgentFacts {
        AgentFacts::default()
    }

    /// A loop and the minutes that pass over it.
    struct Timeline {
        state: LoopState,
        config: LoopsConfig,
        rotation: usize,
        now: i64,
    }

    impl Timeline {
        fn new(goal: LoopGoal) -> Self {
            Self {
                state: LoopState::new("s1", goal, 0),
                config: config(),
                rotation: 0,
                now: 0,
            }
        }

        fn tick(&mut self, agent: AgentFacts, pr: Option<&PrFacts>) -> Vec<LoopAction> {
            self.now += MIN;
            let observed = Observed {
                now: self.now,
                agent,
                pr: pr.cloned(),
            };
            decide(&mut self.state, &self.config, &observed, &mut self.rotation)
        }
    }

    fn nudges(actions: &[LoopAction]) -> Vec<NudgeKind> {
        actions
            .iter()
            .filter_map(|a| match a {
                LoopAction::Nudge { kind, .. } => Some(*kind),
                _ => None,
            })
            .collect()
    }

    fn count(actions: &[LoopAction], pred: impl Fn(&LoopAction) -> bool) -> usize {
        actions.iter().filter(|a| pred(a)).count()
    }

    #[test]
    fn one_nudge_per_new_ci_failure() {
        let mut t = Timeline::new(LoopGoal::Reviewed);
        let mut p = pr();
        assert!(nudges(&t.tick(idle(), Some(&p))).is_empty(), "CI running");
        assert_eq!(t.state.phase, LoopPhase::PrOpen);
        red(&mut p, &["test"]);
        let a = t.tick(idle(), Some(&p));
        assert_eq!(nudges(&a), [NudgeKind::CiFailed]);
        assert_eq!(t.state.phase, LoopPhase::CiAndReviews);
        let LoopAction::Nudge { vars, runs, .. } = &a[0] else {
            panic!("{a:?}")
        };
        assert_eq!(vars["checks"], "- test");
        assert_eq!(vars["pr"], "PR #7");
        assert_eq!(runs, &[42]);
        // The same failure, minute after minute: told once (until the agent
        // sits idle on it past `stall_minutes`, a fact of its own).
        for _ in 0..15 {
            assert!(nudges(&t.tick(idle(), Some(&p))).is_empty());
        }
        // A push fails again on the new head: a new fact.
        p.head_sha = "b2".into();
        assert_eq!(nudges(&t.tick(idle(), Some(&p))), [NudgeKind::CiFailed]);
        // Another check fails on the same head after a rerun: new too.
        red(&mut p, &["lint", "test"]);
        assert_eq!(nudges(&t.tick(idle(), Some(&p))), [NudgeKind::CiFailed]);
        assert_eq!(t.state.nudges, 3);
    }

    #[test]
    fn a_failure_waits_for_the_agent_to_stop_working() {
        let mut t = Timeline::new(LoopGoal::Reviewed);
        let mut p = pr();
        red(&mut p, &["test"]);
        assert!(nudges(&t.tick(working(), Some(&p))).is_empty());
        assert!(nudges(&t.tick(working(), Some(&p))).is_empty());
        assert_eq!(nudges(&t.tick(idle(), Some(&p))), [NudgeKind::CiFailed]);
    }

    #[test]
    fn a_failure_while_other_checks_run_waits_for_them() {
        let mut t = Timeline::new(LoopGoal::Reviewed);
        let mut p = pr();
        red(&mut p, &["lint"]);
        p.pending = 2;
        assert!(nudges(&t.tick(idle(), Some(&p))).is_empty());
        red(&mut p, &["lint", "test"]);
        assert_eq!(nudges(&t.tick(idle(), Some(&p))), [NudgeKind::CiFailed]);
    }

    #[test]
    fn no_nudge_while_waiting_on_review() {
        let mut t = Timeline::new(LoopGoal::Reviewed);
        let mut p = pr();
        green(&mut p);
        let a = t.tick(idle(), Some(&p));
        assert_eq!(
            a,
            [LoopAction::RequestReviewer("alice".into())],
            "asked once CI is green"
        );
        // A weekend of waiting: no nudge, no budget, even a "done" report and
        // a long idle are fine.
        let mut claimed = idle();
        claimed.claimed_done = Some(1);
        t.tick(claimed, Some(&p));
        for _ in 0..(3 * 24 * 60) {
            let a = t.tick(idle(), Some(&p));
            assert!(nudges(&a).is_empty(), "{a:?}");
        }
        assert_eq!(t.state.nudges, 0);
        assert_eq!(t.state.waiting_on.as_deref(), Some("reviewer"));
        assert!(!t.state.phase.is_finished());
    }

    #[test]
    fn reviewed_finishes_when_approved_green_and_no_threads() {
        let mut t = Timeline::new(LoopGoal::Reviewed);
        let mut p = pr();
        green(&mut p);
        p.unresolved_threads = 2;
        p.review_decision = Some(ReviewDecision::ChangesRequested);
        let a = t.tick(idle(), Some(&p));
        assert_eq!(nudges(&a), [NudgeKind::Review]);
        let LoopAction::Nudge { vars, .. } = a
            .iter()
            .find(|a| matches!(a, LoopAction::Nudge { .. }))
            .unwrap()
        else {
            unreachable!()
        };
        assert_eq!(vars["count"], "2");
        assert!(vars["decision"].contains("requested changes"));
        // Same threads, same head: told once.
        assert!(nudges(&t.tick(idle(), Some(&p))).is_empty());
        // One more thread: new.
        p.unresolved_threads = 3;
        assert_eq!(nudges(&t.tick(idle(), Some(&p))), [NudgeKind::Review]);
        // Resolved, then a fresh one: new again.
        p.unresolved_threads = 0;
        p.review_decision = Some(ReviewDecision::ReviewRequired);
        assert!(nudges(&t.tick(idle(), Some(&p))).is_empty());
        p.unresolved_threads = 1;
        assert_eq!(nudges(&t.tick(idle(), Some(&p))), [NudgeKind::Review]);
        p.unresolved_threads = 0;
        p.approved = true;
        p.review_decision = Some(ReviewDecision::Approved);
        let a = t.tick(working(), Some(&p));
        assert_eq!(a, [LoopAction::Finished(LoopPhase::Done)]);
        assert_eq!(t.state.phase, LoopPhase::Done);
        assert!(
            t.tick(idle(), Some(&p)).is_empty(),
            "finished loops stay quiet"
        );
    }

    #[test]
    fn the_budget_running_out_fails_the_loop() {
        let mut t = Timeline::new(LoopGoal::Reviewed);
        t.config.max_nudges = 2;
        let mut p = pr();
        red(&mut p, &["test"]);
        for sha in ["a", "b"] {
            p.head_sha = sha.into();
            assert_eq!(nudges(&t.tick(idle(), Some(&p))), [NudgeKind::CiFailed]);
        }
        p.head_sha = "c".into();
        let a = t.tick(idle(), Some(&p));
        assert!(nudges(&a).is_empty());
        assert_eq!(count(&a, |a| matches!(a, LoopAction::Escalate(_))), 1);
        assert_eq!(a.last(), Some(&LoopAction::Finished(LoopPhase::Failed)));
        assert_eq!(t.state.phase, LoopPhase::Failed);
        assert_eq!(t.state.nudges, 2);
    }

    #[test]
    fn merged_arms_auto_merge_once_and_ends_only_on_merged() {
        let mut t = Timeline::new(LoopGoal::Merged);
        let mut p = pr();
        let armed = |a: &[LoopAction]| count(a, |a| *a == LoopAction::ArmAutoMerge);
        assert_eq!(armed(&t.tick(idle(), Some(&p))), 1);
        // GitHub has not reported it yet, or refused: not again on this head.
        for _ in 0..10 {
            assert_eq!(armed(&t.tick(idle(), Some(&p))), 0);
        }
        green(&mut p);
        p.auto_merge = true;
        p.approved = true;
        p.review_decision = Some(ReviewDecision::Approved);
        // Approved, green, no threads: `reviewed` would end here; `merged` waits.
        let a = t.tick(idle(), Some(&p));
        assert_eq!(armed(&a), 0);
        assert!(nudges(&a).is_empty());
        assert!(!t.state.phase.is_finished());
        assert_eq!(t.state.waiting_on.as_deref(), Some("merge"));
        // Evicted from a queue: GitHub cleared auto-merge, the agent pushed a
        // fix. Armed again, once, on the new head.
        p.auto_merge = false;
        p.head_sha = "fix".into();
        assert_eq!(armed(&t.tick(idle(), Some(&p))), 1);
        assert_eq!(armed(&t.tick(idle(), Some(&p))), 0);
        p.state = PrState::Merged;
        let a = t.tick(idle(), Some(&p));
        assert_eq!(a, [LoopAction::Finished(LoopPhase::Merged)]);
        assert_eq!(t.state.nudges, 0);
    }

    #[test]
    fn a_draft_is_not_armed() {
        let mut t = Timeline::new(LoopGoal::Merged);
        let mut p = pr();
        p.state = PrState::Draft;
        assert!(!t.tick(idle(), Some(&p)).contains(&LoopAction::ArmAutoMerge));
    }

    #[test]
    fn reviewers_are_asked_in_turn_reminded_then_escalated() {
        let mut t = Timeline::new(LoopGoal::Merged);
        let mut p = pr();
        // CI running: nobody asked yet.
        let a = t.tick(idle(), Some(&p));
        assert_eq!(
            count(&a, |a| matches!(a, LoopAction::RequestReviewer(_))),
            0
        );
        green(&mut p);
        let a = t.tick(idle(), Some(&p));
        assert!(a.contains(&LoopAction::RequestReviewer("alice".into())));
        let ladder = |a: &LoopAction| {
            matches!(
                a,
                LoopAction::RemindReviewer(_)
                    | LoopAction::Escalate(_)
                    | LoopAction::RequestReviewer(_)
            )
        };
        let mut seen = Vec::new();
        for _ in 0..300 {
            seen.extend(t.tick(idle(), Some(&p)).into_iter().filter(ladder));
        }
        assert_eq!(seen.len(), 2, "{seen:?}");
        assert_eq!(seen[0], LoopAction::RemindReviewer("alice".into()));
        assert!(matches!(&seen[1], LoopAction::Escalate(t) if t.contains("@alice")));
        assert_eq!(t.state.nudges, 0);

        // The next loop asks the next reviewer.
        let mut other = LoopState::new("s2", LoopGoal::Merged, 0);
        let observed = Observed {
            now: 10,
            agent: idle(),
            pr: Some(p.clone()),
        };
        let a = decide(&mut other, &t.config, &observed, &mut t.rotation);
        assert!(a.contains(&LoopAction::RequestReviewer("bob".into())));
    }

    #[test]
    fn the_author_is_not_asked_and_an_existing_request_is_followed() {
        let mut t = Timeline::new(LoopGoal::Reviewed);
        let mut p = pr();
        green(&mut p);
        p.author = "alice".into();
        assert!(
            t.tick(idle(), Some(&p))
                .contains(&LoopAction::RequestReviewer("bob".into()))
        );

        let mut t = Timeline::new(LoopGoal::Reviewed);
        p.requested_reviewers = vec!["carol".into()];
        let a = t.tick(idle(), Some(&p));
        assert!(
            !a.iter()
                .any(|a| matches!(a, LoopAction::RequestReviewer(_)))
        );
        assert_eq!(t.state.reviewer.as_deref(), Some("carol"));
    }

    #[test]
    fn no_reminder_while_the_pr_is_the_agents_to_fix() {
        let mut t = Timeline::new(LoopGoal::Reviewed);
        let mut p = pr();
        green(&mut p);
        t.tick(idle(), Some(&p));
        p.unresolved_threads = 1;
        let mut seen = Vec::new();
        for _ in 0..300 {
            seen.extend(
                t.tick(working(), Some(&p)).into_iter().filter(|a| {
                    matches!(a, LoopAction::RemindReviewer(_) | LoopAction::Escalate(_))
                }),
            );
        }
        assert!(seen.is_empty(), "{seen:?}");
    }

    #[test]
    fn cancel_disarms_auto_merge() {
        let mut t = Timeline::new(LoopGoal::Merged);
        let p = pr();
        t.tick(idle(), Some(&p));
        assert!(t.state.auto_merge_armed);
        let a = cancel(&mut t.state, t.now);
        assert_eq!(
            a,
            [
                LoopAction::DisarmAutoMerge,
                LoopAction::Finished(LoopPhase::Cancelled)
            ]
        );
        assert!(cancel(&mut t.state, t.now).is_empty());

        // Nothing armed, nothing to disarm.
        let mut s = LoopState::new("s", LoopGoal::Reviewed, 0);
        assert_eq!(
            cancel(&mut s, 1),
            [LoopAction::Finished(LoopPhase::Cancelled)]
        );
    }

    #[test]
    fn leaving_merged_disarms() {
        let mut t = Timeline::new(LoopGoal::Merged);
        t.tick(idle(), Some(&pr()));
        assert_eq!(
            set_goal(&mut t.state, LoopGoal::Reviewed),
            [LoopAction::DisarmAutoMerge]
        );
        assert!(set_goal(&mut t.state, LoopGoal::Merged).is_empty());
        // Back on merged: armed again on the same head.
        assert!(
            t.tick(idle(), Some(&pr()))
                .contains(&LoopAction::ArmAutoMerge)
        );
    }

    #[test]
    fn a_done_report_before_the_goal_holds_is_answered_once() {
        let mut t = Timeline::new(LoopGoal::Reviewed);
        let mut p = pr();
        red(&mut p, &["test"]);
        assert_eq!(nudges(&t.tick(idle(), Some(&p))), [NudgeKind::CiFailed]);
        // The agent says it is done, with CI still red.
        let mut claimed = idle();
        claimed.claimed_done = Some(100);
        let a = t.tick(claimed.clone(), Some(&p));
        assert_eq!(nudges(&a), [NudgeKind::NotDone]);
        let LoopAction::Nudge { vars, .. } = &a[0] else {
            panic!()
        };
        assert_eq!(vars["goal"], "reviewed");
        assert!(
            vars["missing"].contains("CI is failing: test"),
            "{}",
            vars["missing"]
        );
        // The same report is not answered twice.
        assert!(nudges(&t.tick(claimed, Some(&p))).is_empty());
    }

    #[test]
    fn no_pr_yet_a_done_report_is_not_done() {
        let mut t = Timeline::new(LoopGoal::Reviewed);
        assert!(nudges(&t.tick(working(), None)).is_empty());
        assert_eq!(t.state.phase, LoopPhase::Implementing);
        let mut claimed = idle();
        claimed.claimed_done = Some(5);
        let a = t.tick(claimed, None);
        assert_eq!(nudges(&a), [NudgeKind::NotDone]);
        let LoopAction::Nudge { vars, .. } = &a[0] else {
            panic!()
        };
        assert!(vars["missing"].contains("no pull request"));
    }

    #[test]
    fn an_idle_agent_with_work_left_is_nudged_once_per_stall() {
        let mut t = Timeline::new(LoopGoal::Reviewed);
        let mut p = pr();
        p.merge_state = MergeState::Conflicting;
        assert_eq!(nudges(&t.tick(idle(), Some(&p))), [NudgeKind::Conflict]);
        let mut stalls = 0;
        for _ in 0..19 {
            stalls += nudges(&t.tick(idle(), Some(&p))).len();
        }
        assert_eq!(stalls, 0, "not before stall_minutes");
        let a = t.tick(idle(), Some(&p));
        assert_eq!(nudges(&a), [NudgeKind::Stalled]);
        let LoopAction::Nudge { vars, .. } = &a[0] else {
            panic!()
        };
        assert_eq!(vars["minutes"], "20");
        // It works for a while, then stops again: a new stretch.
        t.tick(working(), Some(&p));
        for _ in 0..20 {
            assert!(nudges(&t.tick(idle(), Some(&p))).is_empty());
        }
        assert_eq!(nudges(&t.tick(idle(), Some(&p))), [NudgeKind::Stalled]);
    }

    #[test]
    fn behind_and_conflict_are_told_once_per_head() {
        let mut t = Timeline::new(LoopGoal::Merged);
        let mut p = pr();
        green(&mut p);
        p.merge_state = MergeState::Behind;
        let a = t.tick(idle(), Some(&p));
        assert_eq!(nudges(&a), [NudgeKind::Behind]);
        let LoopAction::Nudge { vars, .. } = a
            .iter()
            .find(|a| matches!(a, LoopAction::Nudge { .. }))
            .unwrap()
        else {
            unreachable!()
        };
        assert_eq!(vars["base"], "main");
        assert!(nudges(&t.tick(idle(), Some(&p))).is_empty());
        p.head_sha = "b".into();
        p.merge_state = MergeState::Conflicting;
        assert_eq!(nudges(&t.tick(idle(), Some(&p))), [NudgeKind::Conflict]);
    }

    #[test]
    fn a_closed_pr_or_session_ends_the_loop() {
        let mut t = Timeline::new(LoopGoal::Reviewed);
        let mut p = pr();
        p.state = PrState::Closed;
        let a = t.tick(idle(), Some(&p));
        assert!(matches!(a[0], LoopAction::Escalate(_)));
        assert_eq!(t.state.phase, LoopPhase::Failed);

        let mut t = Timeline::new(LoopGoal::Merged);
        t.tick(idle(), Some(&pr()));
        let gone = AgentFacts {
            gone: true,
            ..AgentFacts::default()
        };
        assert_eq!(
            t.tick(gone, Some(&pr())),
            [
                LoopAction::DisarmAutoMerge,
                LoopAction::Finished(LoopPhase::Cancelled)
            ]
        );
    }

    #[test]
    fn the_summary_says_where_it_is() {
        let mut t = Timeline::new(LoopGoal::Reviewed);
        let mut p = pr();
        red(&mut p, &["test"]);
        t.tick(idle(), Some(&p));
        t.state.pr = Some(PrRef {
            repo_path: "/r".into(),
            number: 7,
            url: p.url.clone(),
        });
        let s = t.state.summary(&t.config);
        assert_eq!(s.phase, LoopPhase::CiAndReviews);
        assert_eq!((s.nudges, s.max_nudges), (1, 8));
        assert_eq!(s.waiting_on.as_deref(), Some("agent"));
        assert_eq!(s.pr_url.as_deref(), Some(p.url.as_str()));
    }

    #[test]
    fn finished_loops_are_pruned_oldest_first() {
        let mut loops: Vec<LoopState> = (0..40)
            .map(|i| {
                let mut l = LoopState::new(&i.to_string(), LoopGoal::Reviewed, 0);
                l.phase = LoopPhase::Done;
                l.finished_at = Some(i);
                l
            })
            .collect();
        loops.push(LoopState::new("live", LoopGoal::Reviewed, 0));
        prune(&mut loops);
        assert_eq!(loops.len(), FINISHED_KEPT + 1);
        assert!(loops.iter().any(|l| l.session == "live"));
        assert!(!loops.iter().any(|l| l.session == "0"));
    }

    #[test]
    fn a_pr_url_names_its_repository() {
        assert_eq!(
            parse_pr_url("https://github.com/nance-ai/okena/pull/12"),
            Some(("nance-ai".into(), "okena".into(), 12))
        );
        assert_eq!(parse_pr_url("https://github.com/o/r/issues/12"), None);
    }

    #[test]
    fn facts_are_read_from_the_graphql_answer() {
        let answer = serde_json::json!({ "data": { "repository": { "pullRequest": {
            "number": 12, "url": "https://github.com/o/r/pull/12", "state": "OPEN",
            "isDraft": false, "headRefOid": "abc", "baseRefName": "main",
            "mergeable": "MERGEABLE", "mergeStateStatus": "BEHIND", "reviewDecision": null,
            "author": { "login": "me" },
            "autoMergeRequest": { "enabledAt": "2026-01-01T00:00:00Z" },
            "latestReviews": { "nodes": [ { "state": "APPROVED" } ] },
            "reviewRequests": { "nodes": [ { "requestedReviewer": { "login": "bob" } }, { "requestedReviewer": {} } ] },
            "reviewThreads": { "nodes": [ { "isResolved": true }, { "isResolved": false } ] },
            "commits": { "nodes": [ { "commit": { "statusCheckRollup": { "contexts": { "nodes": [
                { "__typename": "CheckRun", "name": "test", "status": "COMPLETED", "conclusion": "FAILURE",
                  "detailsUrl": "https://github.com/o/r/actions/runs/991/job/5" },
                { "__typename": "CheckRun", "name": "lint", "status": "COMPLETED", "conclusion": "SUCCESS", "detailsUrl": "" },
                { "__typename": "CheckRun", "name": "e2e", "status": "IN_PROGRESS", "conclusion": null, "detailsUrl": "" },
                { "__typename": "StatusContext", "context": "vercel", "state": "ERROR" }
            ] } } } } ] }
        } } } });
        let f = parse_pr_facts(&answer).unwrap();
        assert_eq!(f.number, 12);
        assert_eq!(f.state, PrState::Open);
        assert_eq!(f.merge_state, MergeState::Behind);
        assert!(f.approved, "no review required, but approved");
        assert_eq!(f.unresolved_threads, 1);
        assert_eq!(f.ci, Some(CiStatus::Failure));
        assert_eq!(f.pending, 1);
        assert_eq!(f.failing, ["test", "vercel"]);
        assert_eq!(f.failing_runs, [991]);
        assert!(f.auto_merge);
        assert_eq!(f.requested_reviewers, ["bob"]);
        assert_eq!(f.author, "me");

        let none = serde_json::json!({ "data": { "repository": { "pullRequest": null } } });
        assert_eq!(parse_pr_facts(&none), None);
        let bare = serde_json::json!({ "data": { "repository": { "pullRequest": {
            "number": 1, "state": "MERGED", "mergeable": "UNKNOWN", "commits": { "nodes": [] }
        } } } });
        let f = parse_pr_facts(&bare).unwrap();
        assert_eq!(
            (f.state, f.ci, f.merge_state),
            (PrState::Merged, None, MergeState::Unknown)
        );
    }

    #[test]
    fn state_round_trips() {
        let mut t = Timeline::new(LoopGoal::Merged);
        t.state.hint = Some(BranchRef {
            repo_path: "/r".into(),
            branch: "feat/x".into(),
        });
        t.tick(idle(), Some(&pr()));
        let json = serde_json::to_string(&t.state).unwrap();
        let back: LoopState = serde_json::from_str(&json).unwrap();
        assert_eq!(back, t.state);
    }

    #[test]
    fn the_rotation_skips_blanks_and_the_author() {
        let list = vec![
            "alice".to_string(),
            " ".into(),
            "Bob".into(),
            "carol".into(),
        ];
        assert_eq!(next_in_rotation(&list, "bob", 0).as_deref(), Some("alice"));
        assert_eq!(next_in_rotation(&list, "bob", 1).as_deref(), Some("carol"));
        assert_eq!(next_in_rotation(&list, "bob", 2).as_deref(), Some("alice"));
        assert_eq!(next_in_rotation(&["bob".into()], "bob", 0), None);
        assert_eq!(next_in_rotation(&[], "bob", 0), None);
    }

    #[test]
    fn an_adopted_reviewer_is_followed_not_rotated_past() {
        let mut t = Timeline::new(LoopGoal::Reviewed);
        let mut p = pr();
        t.tick(idle(), Some(&p));
        assert!(adopt_reviewer(&mut t.state, "carol", t.now).is_empty());
        assert_eq!(t.state.goal, LoopGoal::Merged);
        assert_eq!(
            t.state.summary(&t.config).reviewer.as_deref(),
            Some("carol")
        );
        green(&mut p);
        p.requested_reviewers = vec!["carol".into()];
        let mut seen = Vec::new();
        for _ in 0..300 {
            seen.extend(t.tick(idle(), Some(&p)).into_iter().filter(|a| {
                matches!(
                    a,
                    LoopAction::RemindReviewer(_) | LoopAction::RequestReviewer(_)
                )
            }));
        }
        assert_eq!(seen, [LoopAction::RemindReviewer("carol".into())]);
        assert_eq!(t.rotation, 0, "the rotation was not used");
    }
}
