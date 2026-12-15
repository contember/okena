//! The project studio: a Linear project (or the OpenSpec change it builds) on
//! the agent studio's canvas, with its project run in the middle.
//!
//! Each ticket is a chain read left to right — ticket, the agent on it, its
//! PR with CI and loop — and the chains stand in bands by how deep they sit
//! in the blocked-by graph: tickets nothing blocks first, then what they
//! unblock. Fixes QA asked for follow, then QA: the Verify ticket, its agent,
//! the verification plan and the test environment. Blocked-by edges join the
//! bands, and every last build ticket points at the Verify ticket, since QA
//! waits for all of them.
//!
//! Pure: [`assemble`] builds a [`StudioGraph`] (the agent studio's cards and
//! edges) from a [`ProjectStudioInput`], and [`layout`] places it. The client
//! fills the input from the run the daemon reports and its workspace mirror.
//! See `docs/reference/agent-studio.md#project-studio`.

use crate::agent_activity::AgentActivity;
use crate::agent_loop::LoopPhase;
use crate::agent_studio::{
    AGENT, CARD_WIDTH, EdgeKind, GAP_X, GAP_Y, NodeKind, NodeRow, StudioAction, StudioEdge,
    StudioGraph, StudioNode, Tone, Urgency, activity_tone, cap_rows, ci_tone, node_size, step_tone,
    task_tone,
};
use crate::api::{CiCheckSummary, CiStatus, VerificationRun, VerificationVerdict};
use crate::project_run::{
    MAX_PARALLEL, ProjectRun, QaPhase, RunControl, RunStatus, RunTicket, TicketPhase, TicketRole,
};
use crate::studio_worktrees::WorktreeFacts;
use crate::test_env::{EnvState, Target, TestEnvRecord};
use std::collections::{BTreeMap, HashMap};

/// What a project's studio is centred on: a group of a task provider (a
/// Linear project), named for the toolbar.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct StudioCentre {
    /// The task connection the group is read from.
    pub provider: String,
    pub group_id: String,
    pub title: String,
    pub url: Option<String>,
}

/// What the client knows of an agent session the run started.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct SessionFacts {
    /// The client's id for it, which the studio's actions take.
    pub project_id: String,
    pub name: String,
    pub activity: Option<AgentActivity>,
    pub closed: bool,
    /// What it last reported.
    pub status: Option<String>,
    /// The question it is waiting on.
    pub question: Option<String>,
    /// CI on its PR, when the client has read it.
    pub ci: Option<CiCheckSummary>,
    /// Its verification runs (QA's test plan and results).
    pub runs: Vec<VerificationRun>,
    pub test_envs: Vec<TestEnvRecord>,
}

/// A project's studio, before it is cards.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ProjectStudioInput {
    /// The project's name and page.
    pub title: String,
    pub url: Option<String>,
    /// The run, when there is one.
    pub run: Option<ProjectRun>,
    /// The project's tickets when there is no run: shown with their state
    /// only, nothing to steer.
    pub tickets: Vec<RunTicket>,
    /// Sessions by the daemon's id, as a run's tickets name them.
    pub sessions: HashMap<String, SessionFacts>,
    /// The repository's project on this client, for its card's click.
    pub repo_project: Option<String>,
    /// The machine the run is on, by name.
    pub machine: String,
    /// The wireframes of the run's change, each with the session (client id)
    /// that holds it.
    pub wireframes: Vec<ChangeWireframe>,
    /// The checkouts the run's workers work in, each with its ticket as
    /// `owner`: compact cards under the repository
    /// ([`crate::studio_worktrees`]).
    pub worktrees: Vec<WorktreeFacts>,
    /// Worktrees the person hid on this studio, by client project id.
    pub hidden_worktrees: Vec<String>,
}

/// A wireframe of the run's change and the session it is kept on.
#[derive(Clone, Debug, PartialEq)]
pub struct ChangeWireframe {
    /// The session holding it (client id): the studio's actions on it go
    /// there.
    pub owner: String,
    pub record: crate::wireframe::WireframeRecord,
}

/// The id a project studio's wireframe actions carry: `owner#record`.
pub fn wireframe_ref(owner: &str, id: &str) -> String {
    format!("{owner}#{id}")
}

/// `owner` and record id back out of [`wireframe_ref`].
pub fn split_wireframe_ref(r: &str) -> Option<(&str, &str)> {
    r.rsplit_once('#')
}

/// Where a card goes: its column, and in that column's band, its chain
/// (one ticket's cards) and place in a stack.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct Slot {
    band: usize,
    chain: usize,
    /// Column within the band: 0 ticket, 1 agent, 2 PR or tests.
    lane: usize,
    stack: usize,
}

/// The id of a ticket's cards.
pub fn ticket_id(key: &str) -> String {
    format!("ticket:{key}")
}
fn worker_id(key: &str) -> String {
    format!("worker:{key}")
}
fn pr_id(key: &str) -> String {
    format!("pr:{key}")
}

/// How deep each ticket sits: 0 when none of the run's tickets block it,
/// else one more than its deepest blocker. A cycle is cut where it closes.
pub fn depths(tickets: &[RunTicket]) -> HashMap<String, usize> {
    fn depth(
        t: &RunTicket,
        all: &[RunTicket],
        memo: &mut HashMap<String, usize>,
        path: &mut Vec<String>,
    ) -> usize {
        if let Some(d) = memo.get(&t.issue_id) {
            return *d;
        }
        if path.contains(&t.issue_id) {
            return 0;
        }
        path.push(t.issue_id.clone());
        let d = t
            .blocked_by
            .iter()
            .filter_map(|b| all.iter().find(|o| o.issue_id == b.issue_id))
            .map(|o| depth(o, all, memo, path) + 1)
            .max()
            .unwrap_or(0);
        path.pop();
        memo.insert(t.issue_id.clone(), d);
        d
    }
    let mut memo = HashMap::new();
    for t in tickets {
        depth(t, tickets, &mut memo, &mut Vec::new());
    }
    memo
}

fn phase_tone(phase: TicketPhase) -> Tone {
    match phase {
        TicketPhase::Done => Tone::Good,
        TicketPhase::Failed => Tone::Bad,
        TicketPhase::Starting | TicketPhase::Building => Tone::Live,
        TicketPhase::InReview => Tone::Accent,
        TicketPhase::Queued => Tone::Warn,
        _ => Tone::Muted,
    }
}

fn loop_words(phase: LoopPhase) -> &'static str {
    match phase {
        LoopPhase::Implementing => "implementing",
        LoopPhase::PrOpen => "PR open, CI running",
        LoopPhase::CiAndReviews => "CI and reviews",
        LoopPhase::Done => "reviewed",
        LoopPhase::Merged => "merged",
        LoopPhase::Failed => "loop failed",
        _ => "loop",
    }
}

/// A key's number, for ordering: `ENG-12` after `ENG-9`.
fn key_number(key: &str) -> u64 {
    key.rsplit('-')
        .next()
        .and_then(|n| n.parse().ok())
        .unwrap_or(u64::MAX)
}

fn pr_number(url: &str) -> Option<&str> {
    let (_, n) = url.rsplit_once("/pull/")?;
    let n = n.trim_end_matches('/');
    n.chars().all(|c| c.is_ascii_digit()).then_some(n)
}

/// An attention card's makings.
struct Ask {
    from: String,
    urgency: Urgency,
    title: String,
    rows: Vec<NodeRow>,
    buttons: Vec<(String, StudioAction)>,
}

/// Build the project's studio.
pub fn assemble(input: &ProjectStudioInput) -> StudioGraph {
    assemble_slotted(input).0
}

fn assemble_slotted(input: &ProjectStudioInput) -> (StudioGraph, HashMap<String, Slot>) {
    let mut nodes: Vec<StudioNode> = Vec::new();
    let mut edges: Vec<StudioEdge> = Vec::new();
    let mut slots: HashMap<String, Slot> = HashMap::new();
    let mut asks: Vec<Ask> = Vec::new();
    let edge = |from: &str, to: &str, kind: EdgeKind, tone: Tone| StudioEdge {
        from: from.to_string(),
        to: to.to_string(),
        kind,
        tone,
    };
    let run = input.run.as_ref();
    let steer = run.is_some_and(|r| r.status.is_active());
    let tickets: &[RunTicket] = run.map(|r| r.tickets.as_slice()).unwrap_or(&input.tickets);

    // ── The run ──
    let mut hub = StudioNode::new(AGENT, NodeKind::Run, input.title.clone());
    match run {
        Some(r) => {
            hub.subtitle = Some(
                [
                    (!input.machine.is_empty()).then(|| format!("on {}", input.machine)),
                    r.spec.change.as_ref().map(|c| format!("change {c}")),
                ]
                .into_iter()
                .flatten()
                .collect::<Vec<_>>()
                .join(" · "),
            )
            .filter(|s| !s.is_empty());
            hub.status = Some(r.status.label().to_string());
            hub.tone = match r.status {
                RunStatus::Running => Tone::Live,
                RunStatus::Done => Tone::Good,
                RunStatus::Failed | RunStatus::Unknown => Tone::Bad,
                RunStatus::Paused | RunStatus::Stopped => Tone::Warn,
            };
            hub.progress = Some(r.progress());
            // The run's lead: the orchestrator its workers are nested under.
            if let Some(lead) = r.lead.as_ref().and_then(|l| input.sessions.get(l)) {
                let mut row = NodeRow::new(format!("Lead: {}", lead.name));
                if lead.closed {
                    row = row.detail("closed").tone(Tone::Muted);
                } else if let Some(a) = lead.activity {
                    row = row.detail(a.label()).tone(activity_tone(a));
                }
                hub.rows
                    .push(row.action(StudioAction::FocusSession(lead.project_id.clone())));
                if !lead.closed {
                    hub.buttons.push((
                        "Lead".into(),
                        StudioAction::FocusSession(lead.project_id.clone()),
                    ));
                }
            }
            let working = r.tickets.iter().filter(|t| t.phase.is_working()).count();
            hub.rows.push(
                NodeRow::new(format!(
                    "{working} of up to {} workers busy",
                    r.spec.max_parallel
                ))
                .detail(format!("goal: {}", r.spec.goal.label()))
                .tone(if working > 0 { Tone::Live } else { Tone::Muted }),
            );
            if r.verify().is_some() {
                hub.rows.push(
                    NodeRow::new(format!("QA {}", r.qa.phase.label()))
                        .detail(format!("round {} of {}", r.qa.rounds, r.spec.max_qa_rounds))
                        .tone(qa_tone(r.qa.phase)),
                );
            } else {
                hub.rows
                    .push(NodeRow::new("No Verify ticket: no QA at the end"));
            }
            for note in r.notes.iter().rev().take(2) {
                hub.rows.push(
                    NodeRow::new(note.text.clone())
                        .detail("note")
                        .tone(Tone::Accent),
                );
            }
            for event in r.events.iter().take(3) {
                hub.rows.push(NodeRow::new(event.text.clone()));
            }
            if let Some(url) = &input.url {
                hub.action = Some(StudioAction::OpenUrl(url.clone()));
            }
            match r.status {
                RunStatus::Running => hub
                    .buttons
                    .push(("Pause".into(), StudioAction::Run(RunControl::Pause))),
                _ => hub
                    .buttons
                    .push(("Resume".into(), StudioAction::Run(RunControl::Resume))),
            }
            if steer {
                hub.buttons
                    .push(("Stop".into(), StudioAction::Run(RunControl::Stop)));
                let n = r.spec.max_parallel;
                if n > 1 {
                    hub.buttons.push((
                        "−".into(),
                        StudioAction::Run(RunControl::SetParallel {
                            max_parallel: n - 1,
                        }),
                    ));
                }
                if n < MAX_PARALLEL {
                    hub.buttons.push((
                        "+".into(),
                        StudioAction::Run(RunControl::SetParallel {
                            max_parallel: n + 1,
                        }),
                    ));
                }
                hub.buttons.push(("Note".into(), StudioAction::RunNote));
            }
            if let Some(why) = &r.wireframe_gate {
                hub.rows.push(
                    NodeRow::new("Build tickets wait")
                        .detail(why.clone())
                        .tone(Tone::Warn),
                );
            }
            if let Some(e) = &r.last_error {
                asks.push(Ask {
                    from: AGENT.into(),
                    urgency: Urgency::Failing,
                    title: "The run hit a problem".into(),
                    rows: vec![NodeRow::new(e.clone()).tall()],
                    buttons: Vec::new(),
                });
            }
        }
        None => {
            hub.status = Some("not running".into());
            hub.rows
                .push(NodeRow::new("Start a run from the project's pane in Tasks").tall());
            if let Some(url) = &input.url {
                hub.action = Some(StudioAction::OpenUrl(url.clone()));
            }
        }
    }
    cap_rows(&mut hub.rows);
    nodes.push(hub);
    slots.insert(
        AGENT.into(),
        Slot {
            band: 0,
            chain: 0,
            lane: 0,
            stack: 0,
        },
    );

    // The change's wireframes, left of the run, under the repository.
    for w in &input.wireframes {
        let r = &w.record;
        let qualified = wireframe_ref(&w.owner, &r.id);
        let id = format!("wireframe:{qualified}");
        let mut card = StudioNode::new(&id, NodeKind::Wireframe, r.title.clone());
        card.subtitle = Some(format!(
            "rev {} · {} screen{}",
            r.revision,
            r.screens.len(),
            if r.screens.len() == 1 { "" } else { "s" }
        ));
        card.status = Some(r.status.label().to_string());
        card.tone = match r.status {
            crate::wireframe::WireframeStatus::Draft => Tone::Muted,
            crate::wireframe::WireframeStatus::InReview => Tone::Warn,
            crate::wireframe::WireframeStatus::ChangesRequested => Tone::Live,
            crate::wireframe::WireframeStatus::Approved => Tone::Good,
        };
        for screen in &r.screens {
            card.rows.push(NodeRow::new(
                screen.title.clone().unwrap_or_else(|| screen.name.clone()),
            ));
        }
        cap_rows(&mut card.rows);
        card.action = Some(StudioAction::OpenStudio(w.owner.clone()));
        let reviewable = !r.screens.is_empty() || r.made_on.is_some();
        let mut buttons: Vec<(String, StudioAction)> = Vec::new();
        if reviewable && r.status != crate::wireframe::WireframeStatus::Approved {
            buttons.push((
                "Approve".into(),
                StudioAction::ReviewWireframe {
                    id: qualified.clone(),
                    approve: true,
                },
            ));
        }
        if !r.screens.is_empty() {
            buttons.push((
                "Request changes".into(),
                StudioAction::ReviewWireframe {
                    id: qualified.clone(),
                    approve: false,
                },
            ));
        }
        buttons.push((
            "View large".into(),
            StudioAction::OpenStudio(w.owner.clone()),
        ));
        card.buttons = buttons.clone();
        if r.status.wants_review() {
            card.attention = Some(Urgency::Review);
            asks.push(Ask {
                from: id.clone(),
                urgency: Urgency::Review,
                title: format!("Wireframe to review: {} (rev {})", r.title, r.revision),
                rows: Vec::new(),
                buttons,
            });
        }
        nodes.push(card);
        edges.push(edge(&id, AGENT, EdgeKind::Structure, Tone::Muted));
    }

    // The repository, left of the run.
    if let Some(r) = run.filter(|r| !r.repo_path.is_empty()) {
        let name = r
            .repo_path
            .rsplit('/')
            .find(|s| !s.is_empty())
            .unwrap_or(&r.repo_path)
            .to_string();
        let mut repo = StudioNode::new("repo", NodeKind::Project, name);
        repo.subtitle = Some(r.repo_path.clone());
        repo.action = input.repo_project.clone().map(StudioAction::FocusProject);
        nodes.push(repo);
        edges.push(edge("repo", AGENT, EdgeKind::Structure, Tone::Muted));
        slots.insert(
            "repo".into(),
            Slot {
                band: 0,
                chain: 0,
                lane: 0,
                stack: 0,
            },
        );
    }

    // The workers' worktrees, compact, under the repository.
    let has_repo = nodes.iter().any(|n| n.id == "repo");
    for node in crate::studio_worktrees::cards(&input.worktrees, &input.hidden_worktrees) {
        let from = if has_repo { "repo" } else { AGENT };
        edges.push(edge(from, &node.id, EdgeKind::Structure, Tone::Muted));
        nodes.push(node);
    }

    // ── Tickets, by band ──
    let depth = depths(tickets);
    let builds: Vec<&RunTicket> = tickets
        .iter()
        .filter(|t| t.role == TicketRole::Build)
        .collect();
    let deepest = builds
        .iter()
        .filter_map(|t| depth.get(&t.issue_id))
        .max()
        .copied()
        .unwrap_or(0);
    let fix_band = deepest + 2;
    let qa_band = fix_band + 1;
    let mut chains: BTreeMap<usize, usize> = BTreeMap::new();
    let mut ordered: Vec<&RunTicket> = tickets.iter().collect();
    ordered.sort_by_key(|t| (key_number(&t.key), t.key.clone()));
    for t in ordered {
        let band = match t.role {
            TicketRole::Build => 1 + depth.get(&t.issue_id).copied().unwrap_or(0),
            TicketRole::Fix => fix_band,
            TicketRole::Verify => qa_band,
        };
        let chain = {
            let c = chains.entry(band).or_default();
            *c += 1;
            *c - 1
        };
        let slot = |lane: usize, stack: usize| Slot {
            band,
            chain,
            lane,
            stack,
        };
        let id = ticket_id(&t.key);
        let mut card = StudioNode::new(&id, NodeKind::Task, t.key.clone());
        if !t.title.is_empty() {
            card.subtitle = Some(t.title.clone());
        }
        if run.is_some() {
            card.status = Some(t.phase.label().to_string());
            card.tone = phase_tone(t.phase);
        } else {
            card.status = Some(if t.state_name.is_empty() {
                format!("{:?}", t.state).to_lowercase()
            } else {
                t.state_name.clone()
            });
            card.tone = task_tone(t.state);
        }
        if run.is_some() && !t.state_name.is_empty() {
            card.rows
                .push(NodeRow::new(t.state_name.clone()).detail("in the tracker"));
        }
        let open = t.open_blockers(tickets);
        if !open.is_empty() && !t.phase.is_finished() {
            card.rows
                .push(NodeRow::new(format!("waits on {}", open.join(", "))).tone(Tone::Warn));
        }
        if t.role == TicketRole::Fix {
            card.rows
                .push(NodeRow::new("filed by QA").tone(Tone::Accent));
        }
        if !t.reason.is_empty() {
            card.rows
                .push(NodeRow::new(t.reason.clone()).tone(Tone::Bad).tall());
        }
        if t.attempts > 1 {
            card.rows
                .push(NodeRow::new(format!("attempt {}", t.attempts)));
        }
        if !t.url.is_empty() {
            card.action = Some(StudioAction::OpenUrl(t.url.clone()));
        }
        let key = t.key.clone();
        if steer {
            let ticket = || key.clone();
            match t.phase {
                TicketPhase::Failed => {
                    card.buttons.push((
                        "Retry".into(),
                        StudioAction::Run(RunControl::Retry { ticket: ticket() }),
                    ));
                    card.buttons.push((
                        "Skip".into(),
                        StudioAction::Run(RunControl::Skip { ticket: ticket() }),
                    ));
                }
                TicketPhase::Waiting | TicketPhase::Queued if t.role != TicketRole::Verify => {
                    card.buttons.push((
                        "Start now".into(),
                        StudioAction::Run(RunControl::StartNow { ticket: ticket() }),
                    ));
                    card.buttons.push((
                        "Skip".into(),
                        StudioAction::Run(RunControl::Skip { ticket: ticket() }),
                    ));
                }
                p if p.is_working() => card
                    .buttons
                    .push(("Message".into(), StudioAction::RunMessage(ticket()))),
                _ => {}
            }
        }
        if run.is_some() && t.phase == TicketPhase::Failed {
            card.attention = Some(Urgency::Failing);
            asks.push(Ask {
                from: id.clone(),
                urgency: Urgency::Failing,
                title: format!("{} failed", t.key),
                rows: (!t.reason.is_empty())
                    .then(|| NodeRow::new(t.reason.clone()).tall())
                    .into_iter()
                    .collect(),
                buttons: if steer {
                    vec![
                        (
                            "Retry".into(),
                            StudioAction::Run(RunControl::Retry {
                                ticket: key.clone(),
                            }),
                        ),
                        (
                            "Skip".into(),
                            StudioAction::Run(RunControl::Skip {
                                ticket: key.clone(),
                            }),
                        ),
                    ]
                } else {
                    Vec::new()
                },
            });
        }
        nodes.push(card);
        slots.insert(id.clone(), slot(0, 0));

        // Blocked-by.
        for b in &t.blocked_by {
            if let Some(o) = tickets.iter().find(|o| o.issue_id == b.issue_id) {
                let done = o.phase.unblocks() || o.state.is_closed();
                edges.push(edge(
                    &ticket_id(&o.key),
                    &id,
                    EdgeKind::Structure,
                    if done { Tone::Good } else { Tone::Muted },
                ));
            }
        }
        if t.role == TicketRole::Fix
            && let Some(v) = tickets.iter().find(|v| v.role == TicketRole::Verify)
        {
            edges.push(edge(
                &ticket_id(&v.key),
                &id,
                EdgeKind::Structure,
                Tone::Warn,
            ));
        }
        if band == 1 {
            edges.push(edge(AGENT, &id, EdgeKind::Structure, Tone::Muted));
        }

        // The agent on it.
        let session = if t.role == TicketRole::Verify {
            run.and_then(|r| r.qa.session.clone()).or(t.session.clone())
        } else {
            t.session.clone()
        };
        let facts = session.as_ref().and_then(|s| input.sessions.get(s));
        if let Some(f) = facts {
            let wid = worker_id(&t.key);
            let mut worker = StudioNode::new(&wid, NodeKind::Worker, f.name.clone());
            let activity = f.activity.unwrap_or(AgentActivity::Unknown);
            worker.status = Some(if f.closed {
                "closed".into()
            } else {
                activity.label().to_string()
            });
            worker.tone = if f.closed {
                Tone::Muted
            } else {
                activity_tone(activity)
            };
            if let Some(s) = f.status.as_ref().filter(|s| !s.trim().is_empty()) {
                worker
                    .rows
                    .push(NodeRow::new(s.clone()).tone(Tone::Accent).tall());
            }
            let focus = StudioAction::FocusSession(f.project_id.clone());
            worker.action = Some(focus.clone());
            worker.buttons.push(("Terminal".into(), focus));
            worker.buttons.push((
                "Studio".into(),
                StudioAction::OpenStudio(f.project_id.clone()),
            ));
            if steer && !f.closed {
                worker
                    .buttons
                    .push(("Message".into(), StudioAction::RunMessage(key.clone())));
            }
            let question = f.question.as_ref().filter(|q| !q.trim().is_empty());
            if !f.closed
                && (activity == AgentActivity::NeedsInput || activity == AgentActivity::Blocked)
            {
                worker.attention = Some(Urgency::Blocking);
                let mut buttons = vec![(
                    "Open terminal".into(),
                    StudioAction::FocusSession(f.project_id.clone()),
                )];
                if steer && question.is_some() {
                    buttons.insert(0, ("Answer".into(), StudioAction::RunMessage(key.clone())));
                }
                asks.push(Ask {
                    from: wid.clone(),
                    urgency: Urgency::Blocking,
                    title: match (activity, question) {
                        (AgentActivity::Blocked, _) => format!("{} is blocked", t.key),
                        (_, Some(_)) => format!("{} asks a question", t.key),
                        _ => format!("{} waits for your approval", t.key),
                    },
                    rows: question
                        .map(|q| NodeRow::new(q.clone()).tall())
                        .into_iter()
                        .collect(),
                    buttons,
                });
            }
            nodes.push(worker);
            slots.insert(wid.clone(), slot(1, 0));
            edges.push(edge(&id, &wid, EdgeKind::Output, Tone::Muted));

            if t.role == TicketRole::Verify {
                qa_cards(
                    f, &wid, band, chain, &mut nodes, &mut edges, &mut slots, &mut asks,
                );
            }
        }

        // Its PR, with CI and the loop.
        if let Some(url) = &t.pr_url {
            let pid = pr_id(&t.key);
            let title = pr_number(url)
                .map(|n| format!("PR #{n}"))
                .unwrap_or_else(|| "Pull request".into());
            let mut pr = StudioNode::new(&pid, NodeKind::PullRequest, title);
            pr.action = Some(StudioAction::OpenUrl(url.clone()));
            if let Some(phase) = t.loop_phase {
                pr.status = Some(loop_words(phase).into());
                pr.tone = match phase {
                    LoopPhase::Merged | LoopPhase::Done => Tone::Good,
                    LoopPhase::Failed => Tone::Bad,
                    _ => Tone::Live,
                };
            }
            if !t.branch.is_empty() {
                pr.rows
                    .push(NodeRow::new(t.branch.clone()).detail("branch"));
            }
            if let Some(ci) = facts.and_then(|f| f.ci.as_ref()) {
                pr.rows.push(
                    NodeRow::new(match ci.status {
                        CiStatus::Success => format!("CI {}/{} passed", ci.passed, ci.total),
                        CiStatus::Failure => format!("CI: {} failed", ci.failed),
                        CiStatus::Pending => format!("CI: {} pending", ci.pending),
                    })
                    .tone(ci_tone(&ci.status)),
                );
                for c in ci
                    .checks
                    .iter()
                    .filter(|c| c.status == CiStatus::Failure && !c.is_skipped)
                    .take(3)
                {
                    let mut row = NodeRow::new(c.name.clone())
                        .detail("failed")
                        .tone(Tone::Bad);
                    row.action = c.link.clone().map(StudioAction::OpenUrl);
                    pr.rows.push(row);
                }
            }
            nodes.push(pr);
            slots.insert(pid.clone(), slot(2, 0));
            let from = if facts.is_some() {
                worker_id(&t.key)
            } else {
                id.clone()
            };
            edges.push(edge(&from, &pid, EdgeKind::Output, Tone::Muted));
        }
    }

    // QA waits for every build: an edge from each last one in its chain.
    if let Some(v) = tickets.iter().find(|t| t.role == TicketRole::Verify) {
        for t in &builds {
            let blocks_another = builds
                .iter()
                .any(|o| o.blocked_by.iter().any(|b| b.issue_id == t.issue_id));
            if !blocks_another {
                edges.push(edge(
                    &ticket_id(&t.key),
                    &ticket_id(&v.key),
                    EdgeKind::Structure,
                    if t.phase.unblocks() {
                        Tone::Good
                    } else {
                        Tone::Muted
                    },
                ));
            }
        }
    }

    // QA's own state, when it needs you.
    if let Some(r) = run {
        let qa = match r.qa.phase {
            QaPhase::Abandoned => Some("QA stopped without a verdict"),
            QaPhase::GaveUp => Some("QA failed every round; the run gave up"),
            _ => None,
        };
        if let (Some(title), Some(v)) = (qa, r.verify()) {
            asks.push(Ask {
                from: ticket_id(&v.key),
                urgency: Urgency::Failing,
                title: title.into(),
                rows: r
                    .qa
                    .summary
                    .clone()
                    .map(|s| NodeRow::new(s).tall())
                    .into_iter()
                    .collect(),
                buttons: vec![("Retry QA".into(), StudioAction::Run(RunControl::RetryQa))],
            });
        }
    }

    // ── What needs you, above the run ──
    asks.sort_by_key(|a| a.urgency);
    for (i, ask) in asks.into_iter().enumerate() {
        let id = format!("ask:{i}");
        let mut card = StudioNode::new(&id, NodeKind::Attention, ask.title);
        card.tone = ask.urgency.tone();
        card.attention = Some(ask.urgency);
        card.rows = ask.rows;
        card.buttons = ask.buttons;
        edges.push(edge(
            &id,
            &ask.from,
            EdgeKind::Attention,
            ask.urgency.tone(),
        ));
        nodes.push(card);
        slots.insert(
            id,
            Slot {
                band: 0,
                chain: 0,
                lane: 0,
                stack: 1 + i,
            },
        );
    }

    (StudioGraph { nodes, edges }, slots)
}

fn qa_tone(phase: QaPhase) -> Tone {
    match phase {
        QaPhase::Passed => Tone::Good,
        QaPhase::Testing => Tone::Live,
        QaPhase::Failed => Tone::Warn,
        QaPhase::Abandoned | QaPhase::GaveUp | QaPhase::Unknown => Tone::Bad,
        QaPhase::Waiting => Tone::Muted,
    }
}

/// The QA agent's verification plan and test environment, right of it.
#[allow(clippy::too_many_arguments)]
fn qa_cards(
    f: &SessionFacts,
    worker: &str,
    band: usize,
    chain: usize,
    nodes: &mut Vec<StudioNode>,
    edges: &mut Vec<StudioEdge>,
    slots: &mut HashMap<String, Slot>,
    asks: &mut Vec<Ask>,
) {
    let edge = |from: &str, to: &str, tone: Tone| StudioEdge {
        from: from.to_string(),
        to: to.to_string(),
        kind: EdgeKind::Output,
        tone,
    };
    let mut stack = 0;
    if let Some(run) = f.runs.iter().max_by(|x, y| {
        x.created_at
            .cmp(&y.created_at)
            .then_with(|| x.id.cmp(&y.id))
    }) {
        let mut node = StudioNode::new("qa:tests", NodeKind::Tests, "QA plan");
        let done = run.steps.iter().filter(|s| s.state.is_finished()).count();
        node.progress = Some((done, run.steps.len()));
        let (status, tone) = match run.verdict {
            Some(VerificationVerdict::Passed) => ("passed", Tone::Good),
            Some(VerificationVerdict::Failed) => ("failed", Tone::Bad),
            Some(VerificationVerdict::Inconclusive) => ("inconclusive", Tone::Warn),
            None if run.has_started() => ("running", Tone::Live),
            None => ("planned", Tone::Muted),
        };
        node.status = Some(status.into());
        node.tone = tone;
        node.subtitle = run.summary.clone();
        for step in &run.steps {
            let mut row = NodeRow::new(step.title.clone())
                .detail(step.state.label())
                .tone(step_tone(step.state));
            row.action = step.evidence.url.clone().map(StudioAction::OpenUrl);
            node.rows.push(row);
        }
        cap_rows(&mut node.rows);
        node.action = Some(StudioAction::FocusSession(f.project_id.clone()));
        nodes.push(node);
        edges.push(edge(worker, "qa:tests", tone));
        slots.insert(
            "qa:tests".into(),
            Slot {
                band,
                chain,
                lane: 2,
                stack,
            },
        );
        stack += 1;
    }
    for (i, env) in f.test_envs.iter().enumerate() {
        let id = format!("qa:env:{i}");
        let mut node = StudioNode::new(
            &id,
            NodeKind::TestEnv,
            match env.target {
                Target::Machine => "Dev server",
                Target::Preview => "Preview",
            },
        );
        let (status, tone) = match env.state {
            EnvState::Running => ("running", Tone::Good),
            EnvState::WaitingForAgent => ("agent starting it", Tone::Live),
            EnvState::Deploying => ("deploying", Tone::Live),
            EnvState::Stopped => ("stopped", Tone::Muted),
            EnvState::Failed => ("failed", Tone::Bad),
        };
        node.status = Some(status.into());
        node.tone = tone;
        for link in &env.links {
            node.rows.push(
                NodeRow::new(link.url.clone())
                    .detail(link.label.clone())
                    .tone(Tone::Accent)
                    .action(StudioAction::OpenUrl(link.url.clone())),
            );
        }
        if let Some(d) = &env.detail {
            node.rows.push(NodeRow::new(d.clone()).tall());
        }
        cap_rows(&mut node.rows);
        node.action = env
            .links
            .first()
            .map(|l| StudioAction::OpenUrl(l.url.clone()));
        if env.state == EnvState::Failed {
            node.attention = Some(Urgency::Failing);
            asks.push(Ask {
                from: id.clone(),
                urgency: Urgency::Failing,
                title: "QA's test environment failed".into(),
                rows: env
                    .detail
                    .clone()
                    .map(|d| NodeRow::new(d).tall())
                    .into_iter()
                    .collect(),
                buttons: Vec::new(),
            });
        }
        nodes.push(node);
        edges.push(edge(worker, &id, tone));
        slots.insert(
            id,
            Slot {
                band,
                chain,
                lane: 2,
                stack,
            },
        );
        stack += 1;
    }
}

/// Where every card goes, by id: its top-left corner in canvas units, the
/// run's card centred on the origin.
///
/// The run with what needs you above it and the repository left of it, the
/// workers' worktrees under the repository; then one band per blocked-by
/// depth, fixes, and QA, left to right. A band is up to three lanes — tickets, their agents, their PRs (QA: its plan and test
/// environment) — and holds its chains top to bottom, centred on the run.
pub fn layout(input: &ProjectStudioInput, graph: &StudioGraph) -> HashMap<String, (f32, f32)> {
    let (_, slots) = assemble_slotted(input);
    let size = |id: &str| graph.node(id).map(node_size);
    let mut out = HashMap::new();

    // The run, what needs you above it, the repository left of it.
    let (hub_w, hub_h) = size(AGENT).unwrap_or((CARD_WIDTH, 0.0));
    out.insert(AGENT.to_string(), (-hub_w / 2.0, -hub_h / 2.0));
    let mut above = -hub_h / 2.0;
    let mut asks: Vec<(&String, &Slot)> = slots
        .iter()
        .filter(|(id, s)| s.band == 0 && s.stack > 0 && graph.node(id).is_some())
        .collect();
    asks.sort_by_key(|(_, s)| s.stack);
    for (id, _) in asks {
        let (w, h) = size(id).unwrap_or_default();
        above -= GAP_Y + h;
        out.insert(id.clone(), (-w / 2.0, above));
    }
    let left = -hub_w / 2.0 - GAP_X;
    let mut below = match size("repo") {
        Some((w, h)) => {
            out.insert("repo".into(), (left - w, -h / 2.0));
            h / 2.0 + GAP_Y
        }
        None => -hub_h / 2.0,
    };
    // The worktrees cards stacked under it, right-aligned with it.
    for node in graph.nodes.iter().filter(|n| n.kind == NodeKind::Worktree) {
        let (w, h) = node_size(node);
        out.insert(node.id.clone(), (left - w, below));
        below += h + GAP_Y;
    }
    // The change's wireframes under them.
    for w in &input.wireframes {
        let id = format!("wireframe:{}", wireframe_ref(&w.owner, &w.record.id));
        if let Some((cw, h)) = size(&id) {
            out.insert(id, (left - cw, below));
            below += h + GAP_Y;
        }
    }

    // Lane widths, per band.
    let mut bands: BTreeMap<usize, BTreeMap<usize, f32>> = BTreeMap::new();
    for (id, s) in &slots {
        if s.band == 0 {
            continue;
        }
        if let Some((w, _)) = size(id) {
            let lane = bands.entry(s.band).or_default().entry(s.lane).or_default();
            *lane = lane.max(w);
        }
    }
    // Chain heights: the tallest stack among its lanes.
    let mut chain_h: BTreeMap<(usize, usize), f32> = BTreeMap::new();
    let mut stacks: BTreeMap<(usize, usize, usize), f32> = BTreeMap::new();
    let mut ordered: Vec<(&String, &Slot)> = slots
        .iter()
        .filter(|(id, s)| s.band > 0 && graph.node(id).is_some())
        .collect();
    ordered.sort_by_key(|(id, s)| (**s, (*id).clone()));
    for (id, s) in &ordered {
        let h = size(id).map(|(_, h)| h).unwrap_or(0.0);
        let stack = stacks.entry((s.band, s.chain, s.lane)).or_default();
        *stack += if *stack > 0.0 { GAP_Y } else { 0.0 } + h;
        let ch = chain_h.entry((s.band, s.chain)).or_default();
        *ch = ch.max(*stack);
    }

    let mut x = hub_w / 2.0 + GAP_X;
    for (band, lanes) in &bands {
        let mut lane_x: BTreeMap<usize, f32> = BTreeMap::new();
        for (lane, w) in lanes {
            lane_x.insert(*lane, x);
            x += w + GAP_X;
        }
        let chains: Vec<f32> = chain_h
            .iter()
            .filter(|((b, _), _)| b == band)
            .map(|(_, h)| *h)
            .collect();
        let total =
            chains.iter().sum::<f32>() + GAP_Y * 2.0 * chains.len().saturating_sub(1) as f32;
        let mut top: BTreeMap<usize, f32> = BTreeMap::new();
        let mut y = -total / 2.0;
        for ((b, c), h) in &chain_h {
            if b == band {
                top.insert(*c, y);
                y += h + 2.0 * GAP_Y;
            }
        }
        let mut filled: BTreeMap<(usize, usize), f32> = BTreeMap::new();
        for (id, s) in ordered.iter().filter(|(_, s)| s.band == *band) {
            let h = size(id).map(|(_, h)| h).unwrap_or(0.0);
            let at = filled.entry((s.chain, s.lane)).or_insert(top[&s.chain]);
            out.insert((*id).clone(), (lane_x[&s.lane], *at));
            *at += h + GAP_Y;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::agent_studio::node_rect;
    use crate::project_run::{Blocker, ProjectRunSpec};
    use crate::tasks::TaskState;

    fn ticket(key: &str, blocked_by: &[&str]) -> RunTicket {
        let mut t = RunTicket::new(format!("id-{key}"), key);
        t.title = format!("Do {key}");
        t.blocked_by = blocked_by
            .iter()
            .map(|b| Blocker {
                issue_id: format!("id-{b}"),
                key: b.to_string(),
                state: TaskState::Todo,
            })
            .collect();
        t
    }

    #[test]
    fn a_change_wireframe_holds_the_run_and_asks_for_review() {
        let mut i = input();
        let run = i.run.as_mut().unwrap();
        run.wireframe_gate = Some("waiting on wireframe review: Login".into());
        i.wireframes = vec![ChangeWireframe {
            owner: "s1".into(),
            record: crate::wireframe::WireframeRecord {
                id: "wf-1".into(),
                title: "Login".into(),
                status: crate::wireframe::WireframeStatus::InReview,
                revision: 1,
                screens: vec![crate::wireframe::WireframeScreen {
                    name: "login".into(),
                    image: Some("login.png".into()),
                    ..Default::default()
                }],
                ..Default::default()
            },
        }];
        let g = assemble(&i);
        let card = g
            .node("wireframe:s1#wf-1")
            .expect("a card for the wireframe");
        assert_eq!(card.status.as_deref(), Some("in review"));
        assert_eq!(
            card.buttons[0].1,
            StudioAction::ReviewWireframe {
                id: "s1#wf-1".into(),
                approve: true
            }
        );
        assert_eq!(
            split_wireframe_ref("remote:s1#wf-1"),
            Some(("remote:s1", "wf-1"))
        );
        assert!(
            g.node(AGENT)
                .unwrap()
                .rows
                .iter()
                .any(|r| r.text == "Build tickets wait")
        );
        assert!(
            g.attention()
                .iter()
                .any(|n| n.title.starts_with("Wireframe to review"))
        );
        let at = layout(&i, &g);
        assert!(at.contains_key("wireframe:s1#wf-1"), "placed");
    }

    fn input() -> ProjectStudioInput {
        let mut run = ProjectRun::new("r", ProjectRunSpec::new("linear", "p"), 0);
        let mut verify = ticket("ENG-9", &[]);
        verify.role = TicketRole::Verify;
        let mut a = ticket("ENG-1", &[]);
        a.phase = TicketPhase::Done;
        let mut b = ticket("ENG-2", &["ENG-1"]);
        b.phase = TicketPhase::Building;
        b.session = Some("s2".into());
        b.pr_url = Some("https://github.com/acme/web/pull/42".into());
        b.loop_phase = Some(LoopPhase::PrOpen);
        let c = ticket("ENG-3", &["ENG-1"]);
        run.tickets = vec![verify, a, b, c];
        let mut sessions = HashMap::new();
        sessions.insert(
            "s2".to_string(),
            SessionFacts {
                project_id: "remote:local:s2".into(),
                name: "ENG-2 add search".into(),
                activity: Some(AgentActivity::Working),
                ..Default::default()
            },
        );
        ProjectStudioInput {
            title: "Add search".into(),
            run: Some(run),
            sessions,
            machine: "This machine".into(),
            ..Default::default()
        }
    }

    #[test]
    fn depth_follows_blocked_by_and_survives_a_cycle() {
        let d = depths(&[
            ticket("ENG-1", &[]),
            ticket("ENG-2", &["ENG-1"]),
            ticket("ENG-3", &["ENG-2"]),
        ]);
        assert_eq!((d["id-ENG-1"], d["id-ENG-2"], d["id-ENG-3"]), (0, 1, 2));
        let d = depths(&[ticket("ENG-1", &["ENG-2"]), ticket("ENG-2", &["ENG-1"])]);
        assert!(d["id-ENG-1"] <= 2 && d["id-ENG-2"] <= 2);
    }

    #[test]
    fn a_ticket_chains_to_its_agent_and_pr_and_qa_waits_for_the_last_builds() {
        let g = assemble(&input());
        let has = |from: &str, to: &str| g.edges.iter().any(|e| e.from == from && e.to == to);
        assert!(has("ticket:ENG-1", "ticket:ENG-2"), "blocked-by");
        assert!(has("ticket:ENG-2", "worker:ENG-2"), "ticket → agent");
        assert!(has("worker:ENG-2", "pr:ENG-2"), "agent → PR");
        assert!(has("ticket:ENG-2", "ticket:ENG-9") && has("ticket:ENG-3", "ticket:ENG-9"));
        assert!(
            !has("ticket:ENG-1", "ticket:ENG-9"),
            "ENG-1 reaches QA through what it blocks"
        );
        assert_eq!(g.node("pr:ENG-2").unwrap().title, "PR #42");
        let hub = g.node(AGENT).unwrap();
        assert_eq!(hub.kind, NodeKind::Run);
        assert!(hub.buttons.iter().any(|(l, _)| l == "Pause"));
    }

    #[test]
    fn the_hub_shows_the_runs_lead_and_opens_it() {
        let mut i = input();
        i.run.as_mut().unwrap().lead = Some("lead".into());
        i.sessions.insert(
            "lead".to_string(),
            SessionFacts {
                project_id: "remote:local:lead".into(),
                name: "Run: Add search".into(),
                activity: Some(AgentActivity::Waiting),
                ..Default::default()
            },
        );
        let g = assemble(&i);
        let hub = g.node(AGENT).unwrap();
        let open = StudioAction::FocusSession("remote:local:lead".into());
        let row = hub.rows.iter().find(|r| r.text == "Lead: Run: Add search");
        assert_eq!(row.and_then(|r| r.action.clone()), Some(open.clone()));
        assert!(hub.buttons.contains(&("Lead".into(), open)));
    }

    #[test]
    fn a_failed_ticket_and_a_question_need_you_with_their_actions() {
        let mut i = input();
        let run = i.run.as_mut().unwrap();
        let c = run.ticket_mut("ENG-3").unwrap();
        c.phase = TicketPhase::Failed;
        c.reason = "its PR was closed".into();
        let s = i.sessions.get_mut("s2").unwrap();
        s.activity = Some(AgentActivity::NeedsInput);
        s.question = Some("Which index?".into());
        let g = assemble(&i);
        let asks = g.attention();
        assert_eq!(asks.len(), 2);
        assert_eq!(asks[0].title, "ENG-2 asks a question", "blocking first");
        assert!(
            asks[0]
                .buttons
                .contains(&("Answer".into(), StudioAction::RunMessage("ENG-2".into())))
        );
        assert!(asks[1].buttons.contains(&(
            "Retry".into(),
            StudioAction::Run(RunControl::Retry {
                ticket: "ENG-3".into()
            })
        )));
    }

    #[test]
    fn a_finished_run_offers_no_steering() {
        let mut i = input();
        i.run.as_mut().unwrap().status = RunStatus::Done;
        let g = assemble(&i);
        assert!(
            g.nodes
                .iter()
                .all(|n| !n.buttons.iter().any(|(_, a)| matches!(
                    a,
                    StudioAction::RunMessage(_) | StudioAction::Run(RunControl::StartNow { .. })
                )))
        );
        assert!(
            g.node(AGENT)
                .unwrap()
                .buttons
                .iter()
                .any(|(l, _)| l == "Resume")
        );
    }

    #[test]
    fn without_a_run_the_tickets_show_their_state_only() {
        let mut t = ticket("ENG-1", &[]);
        t.state = TaskState::Done;
        t.state_name = "Done".into();
        let i = ProjectStudioInput {
            title: "Add search".into(),
            tickets: vec![t, ticket("ENG-2", &["ENG-1"])],
            ..Default::default()
        };
        let g = assemble(&i);
        assert_eq!(
            g.node("ticket:ENG-1").unwrap().status.as_deref(),
            Some("Done")
        );
        assert!(g.nodes.iter().all(|n| n.buttons.is_empty()));
        assert!(g.attention().is_empty());
    }

    #[test]
    fn the_workers_worktrees_are_one_card_under_the_repository() {
        let mut i = input();
        i.run.as_mut().unwrap().repo_path = "/src/acme".into();
        i.worktrees = (0..6)
            .map(|n| WorktreeFacts {
                project_id: format!("w{n}"),
                name: format!("acme (ENG-{n})"),
                repo: Some("acme".into()),
                branch: Some(format!("eng-{n}")),
                last_activity_ms: Some(n),
                owner: Some(format!("ENG-{n}")),
                ..Default::default()
            })
            .collect();
        i.hidden_worktrees = vec!["w5".into()];
        let g = assemble(&i);
        let card = g.node("worktrees").expect("one card");
        assert_eq!(card.title, "Worktrees (5)");
        assert!(
            g.edges
                .iter()
                .any(|e| e.from == "repo" && e.to == "worktrees")
        );
        let at = layout(&i, &g);
        let (repo, wt) = (
            node_rect(g.node("repo").unwrap(), at["repo"]),
            node_rect(card, at["worktrees"]),
        );
        assert!(wt.y >= repo.bottom(), "under the repository");
        assert!(wt.right() <= at[AGENT].0, "left of the run");
    }

    #[test]
    fn bands_go_left_to_right_and_no_cards_overlap() {
        let mut i = input();
        i.run.as_mut().unwrap().repo_path = "/src/acme".into();
        i.worktrees = (0..9)
            .map(|n| WorktreeFacts {
                project_id: format!("w{n}"),
                name: format!("w{n}"),
                repo: Some(if n % 2 == 0 { "web" } else { "api" }.into()),
                last_activity_ms: Some(n),
                ..Default::default()
            })
            .collect();
        let g = assemble(&i);
        let at = layout(&i, &g);
        assert_eq!(at.len(), g.nodes.len(), "every card placed");
        let x = |id: &str| at[id].0;
        assert!(
            x("ticket:ENG-1") < x("ticket:ENG-2"),
            "a blocker left of what it blocks"
        );
        assert!(x("ticket:ENG-2") < x("worker:ENG-2") && x("worker:ENG-2") < x("pr:ENG-2"));
        assert!(x("pr:ENG-2") < x("ticket:ENG-9"), "QA last");
        let rects: Vec<_> = g
            .nodes
            .iter()
            .map(|n| (n.id.clone(), node_rect(n, at[&n.id])))
            .collect();
        for (i, (a, ra)) in rects.iter().enumerate() {
            for (b, rb) in &rects[i + 1..] {
                let apart = ra.right() <= rb.x
                    || rb.right() <= ra.x
                    || ra.bottom() <= rb.y
                    || rb.bottom() <= ra.y;
                assert!(apart, "{a} overlaps {b}");
            }
        }
    }
}
