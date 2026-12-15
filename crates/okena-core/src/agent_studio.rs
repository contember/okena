//! The agent studio: one agent session and everything related to it, as a
//! graph of cards.
//!
//! A pure function of facts every client already has — the session from the
//! workspace mirror, its change from `SpecChangeStatus`, its wireframes and
//! tickets — so what the studio shows, how it is laid out and what comes first
//! are unit tests rather than render code. The daemon's only part is the one
//! read only it can do, the change's files on its disk: [`StudioFacts`],
//! answered by `ActionRequest::AgentStudio`.
//!
//! See `docs/reference/agent-studio.md`.

use crate::agent_activity::AgentActivity;
use crate::agent_loop::{AgentLoop, LoopPhase};
use crate::api::{
    CiCheckSummary, CiStatus, MergeState, PrState, ReviewDecision, VerificationRun,
    VerificationStepState, VerificationVerdict,
};
use crate::canvas::{Rect, View};
use crate::harness::{AgentAssetKind, AgentState, AgentSuggestion};
use crate::session_assets::{DetectedState, SessionAsset};
use crate::spec_work::{SpecAttention, SpecChangeStatus, SpecPhase, TicketFacts, attention};
use crate::tasks::TaskState;
use crate::test_env::{EnvState, Target, TestEnvRecord};
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

// ─── What the daemon answers ────────────────────────────────────────────────

/// Where `/build` puts a change's UI designs, under the change's directory.
pub const DESIGN_DIR: &str = "design";

/// What only the daemon can read for a studio: the session's change, from its
/// disk, and the wireframes in the change's `design/`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StudioFacts {
    /// As `SpecChangeStatus` answers it; no `link` when the session is on no
    /// change.
    #[serde(default)]
    pub spec: SpecChangeStatus,
    /// The directory the wireframes' paths are relative to, on the daemon's
    /// machine. `None` when the change has no `design/` on disk.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub design_root: Option<String>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub wireframes: Vec<Wireframe>,
    /// Files the session changed in its checkout, uncommitted and on its
    /// branch: one of the signals that it is UI work. At most 200.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub changed: Vec<String>,
}

/// One screen `/build` designed: `design/<screen>.png`, and its `.jsx` when
/// there is one.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Wireframe {
    pub screen: String,
    /// The image, relative to [`StudioFacts::design_root`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub png: Option<String>,
    /// The component it was drawn from, relative likewise.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub jsx: Option<String>,
    /// The image's size in bytes and modification time (Unix millis): what a
    /// client keys its copy of the image on.
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub modified_ms: u64,
}

/// The wireframes in a `design/` listing of `(file name, size, modified)`:
/// one per screen with a `.png` or a `.jsx`, by screen name.
pub fn wireframes_from_listing(
    entries: impl IntoIterator<Item = (String, u64, u64)>,
) -> Vec<Wireframe> {
    let mut by_screen: HashMap<String, Wireframe> = HashMap::new();
    for (name, size, modified) in entries {
        let Some((stem, ext)) = name.rsplit_once('.') else {
            continue;
        };
        if stem.is_empty() || stem.starts_with('.') {
            continue;
        }
        let ext = ext.to_ascii_lowercase();
        if ext != "png" && ext != "jsx" {
            continue;
        }
        let w = by_screen
            .entry(stem.to_string())
            .or_insert_with(|| Wireframe {
                screen: stem.to_string(),
                ..Default::default()
            });
        if ext == "png" {
            w.png = Some(name.clone());
            w.size = size;
            w.modified_ms = modified;
        } else {
            w.jsx = Some(name.clone());
        }
    }
    let mut out: Vec<Wireframe> = by_screen.into_values().collect();
    out.sort_by(|a, b| a.screen.cmp(&b.screen));
    out
}

/// The model a launch asked for: `--model <m>` or `--model=<m>` in the agent
/// command's arguments. `None` when it runs the CLI's default.
pub fn model_from_args(args: &[String]) -> Option<String> {
    let mut it = args.iter();
    while let Some(arg) = it.next() {
        if let Some(m) = arg.strip_prefix("--model=") {
            return Some(m.to_string()).filter(|m| !m.is_empty());
        }
        if arg == "--model" || arg == "-m" {
            return it.next().cloned().filter(|m| !m.is_empty());
        }
    }
    None
}

// ─── What the studio is built from ──────────────────────────────────────────

/// The session in the middle.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct AgentFacts {
    pub project_id: String,
    pub name: String,
    /// What the daemon says it is doing; `Stopped` when no agent runs.
    pub activity: Option<AgentActivity>,
    /// Why it says it stopped.
    pub reported: Option<AgentState>,
    pub status: Option<String>,
    pub question: Option<String>,
    pub suggestions: Vec<AgentSuggestion>,
    /// The agent command, e.g. `claude`.
    pub agent: Option<String>,
    pub model: Option<String>,
    pub branch: Option<String>,
    /// The session's kind as a badge says it: `task`, `spec`, `agent`.
    pub kind: String,
    /// What it works on, in a line.
    pub subject: Option<String>,
    pub closed: bool,
    /// How long it has been idle, pre-formatted.
    pub idle: String,
    /// Tokens and cost, pre-formatted.
    pub usage: Option<String>,
}

impl AgentFacts {
    fn activity(&self) -> AgentActivity {
        self.activity.unwrap_or(AgentActivity::Stopped)
    }
}

/// How another session relates to the one in the middle.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Relation {
    /// It started this one, or is on this one's parent ticket.
    Parent,
    /// This one started it, or it is on one of this one's sub-tickets.
    Child,
    /// Another agent on the same OpenSpec change.
    SpecPeer,
}

#[derive(Clone, Debug, PartialEq)]
pub struct RelatedSession {
    pub project_id: String,
    pub name: String,
    /// The ticket it is on.
    pub key: Option<String>,
    pub activity: AgentActivity,
    pub relation: Relation,
    /// The change's task group it builds.
    pub group: Option<u32>,
    pub status: Option<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ProjectFacts {
    pub project_id: String,
    pub name: String,
    pub path: String,
}

pub use crate::studio_worktrees::WorktreeFacts;

#[derive(Clone, Debug, PartialEq)]
pub struct TaskFacts {
    pub key: String,
    pub title: String,
    pub url: Option<String>,
    /// From the provider, once read.
    pub state: Option<TaskState>,
    pub labels: Vec<String>,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SpecFacts {
    pub status: SpecChangeStatus,
    /// The change's tickets as the provider last said.
    pub tickets: Vec<TicketFacts>,
    /// The group this session builds, highlighted on the change.
    pub own_group: Option<u32>,
    /// Sessions on the change waiting on a decision or blocked.
    pub waiting_sessions: usize,
}

#[derive(Clone, Debug, PartialEq)]
pub struct ServiceFacts {
    pub name: String,
    /// `running`, `stopped`, `crashed`, `starting`, `restarting`.
    pub status: String,
    pub ports: Vec<u16>,
    /// The checkout it runs in.
    pub checkout: String,
}

/// Everything a studio is built from.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StudioInput {
    pub agent: AgentFacts,
    pub related: Vec<RelatedSession>,
    pub project: Option<ProjectFacts>,
    pub worktrees: Vec<WorktreeFacts>,
    /// Worktrees the person hid on this studio, by client project id
    /// ([`crate::studio_worktrees`]).
    pub hidden_worktrees: Vec<String>,
    pub tasks: Vec<TaskFacts>,
    pub spec: Option<SpecFacts>,
    /// The screens found in the change's `design/` folder.
    pub wireframes: Vec<Wireframe>,
    /// Where they are, on the session's daemon.
    pub design_root: Option<String>,
    /// The wireframes the session waits on or draws
    /// (`AgentSessionState::wireframes`), `made_by` as client ids.
    pub wireframe_records: Vec<crate::wireframe::WireframeRecord>,
    /// Whether its work looks like it needs a wireframe.
    pub wireframe_detection: crate::wireframe::Detection,
    /// What it produced: PRs, branches, registered documents.
    pub assets: Vec<SessionAsset>,
    pub looped: Option<AgentLoop>,
    pub runs: Vec<VerificationRun>,
    pub test_envs: Vec<TestEnvRecord>,
    pub services: Vec<ServiceFacts>,
}

// ─── The graph ──────────────────────────────────────────────────────────────

/// What a card is. Declared in the order the legend lists them.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum NodeKind {
    Agent,
    Attention,
    SubAgent,
    Peer,
    Project,
    Worktree,
    Task,
    Spec,
    Wireframe,
    PullRequest,
    Checks,
    Loop,
    Tests,
    TestEnv,
    Resource,
    /// A project run, in the middle of a project's studio.
    Run,
    /// An agent a project run started on one of its tickets.
    Worker,
}

impl NodeKind {
    pub const ALL: [NodeKind; 17] = [
        NodeKind::Agent,
        NodeKind::Attention,
        NodeKind::SubAgent,
        NodeKind::Peer,
        NodeKind::Project,
        NodeKind::Worktree,
        NodeKind::Task,
        NodeKind::Spec,
        NodeKind::Wireframe,
        NodeKind::PullRequest,
        NodeKind::Checks,
        NodeKind::Loop,
        NodeKind::Tests,
        NodeKind::TestEnv,
        NodeKind::Resource,
        NodeKind::Run,
        NodeKind::Worker,
    ];

    pub const fn label(self) -> &'static str {
        match self {
            NodeKind::Agent => "Agent",
            NodeKind::Attention => "Needs you",
            NodeKind::SubAgent => "Sub-agents",
            NodeKind::Peer => "Agents on the change",
            NodeKind::Project => "Project",
            NodeKind::Worktree => "Worktrees",
            NodeKind::Task => "Task",
            NodeKind::Spec => "Spec change",
            NodeKind::Wireframe => "Wireframes",
            NodeKind::PullRequest => "Pull requests",
            NodeKind::Checks => "CI",
            NodeKind::Loop => "Loop",
            NodeKind::Tests => "Tests",
            NodeKind::TestEnv => "Test environments",
            NodeKind::Resource => "Resources",
            NodeKind::Run => "Project run",
            NodeKind::Worker => "Workers",
        }
    }

    /// The small word over a card's title.
    pub const fn eyebrow(self) -> &'static str {
        match self {
            NodeKind::Agent => "AGENT",
            NodeKind::Attention => "NEEDS YOU",
            NodeKind::SubAgent => "SUB-AGENT",
            NodeKind::Peer => "ON THE CHANGE",
            NodeKind::Project => "PROJECT",
            NodeKind::Worktree => "WORKTREE",
            NodeKind::Task => "TASK",
            NodeKind::Spec => "SPEC CHANGE",
            NodeKind::Wireframe => "WIREFRAME",
            NodeKind::PullRequest => "PULL REQUEST",
            NodeKind::Checks => "CI",
            NodeKind::Loop => "LOOP",
            NodeKind::Tests => "TESTS",
            NodeKind::TestEnv => "TEST ENVIRONMENT",
            NodeKind::Resource => "RESOURCES",
            NodeKind::Run => "PROJECT RUN",
            NodeKind::Worker => "WORKER",
        }
    }

    /// Whether a filter can hide it. The agent and what needs you always show.
    pub const fn hideable(self) -> bool {
        !matches!(self, NodeKind::Agent | NodeKind::Attention | NodeKind::Run)
    }

    /// The card in the middle, drawn larger: the agent, or a project's run.
    pub const fn is_hero(self) -> bool {
        matches!(self, NodeKind::Agent | NodeKind::Run)
    }

    /// The lane it sits in: negative left of the agent (why it exists),
    /// positive right (what came out), zero the agent's own column.
    pub const fn column(self) -> i32 {
        match self {
            NodeKind::Spec | NodeKind::Wireframe => -2,
            NodeKind::Project | NodeKind::Worktree | NodeKind::Task => -1,
            NodeKind::Agent
            | NodeKind::Attention
            | NodeKind::SubAgent
            | NodeKind::Peer
            | NodeKind::Run
            | NodeKind::Worker => 0,
            NodeKind::PullRequest | NodeKind::TestEnv | NodeKind::Resource => 1,
            NodeKind::Checks | NodeKind::Loop | NodeKind::Tests => 2,
        }
    }
}

/// How a card or row is coloured.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Tone {
    Muted,
    /// Under way.
    Live,
    Good,
    Warn,
    Bad,
    /// Notable but not a state: the agent's own group, a link.
    Accent,
}

/// How much an attention item wants you, most first.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Urgency {
    /// Work is stopped until a person acts: a permission prompt, a question,
    /// a blocked agent, a failed ticket.
    Blocking,
    /// Something failed that a person should look at.
    Failing,
    /// Waiting on a person at the end of a step: review, test, archive.
    Review,
}

impl Urgency {
    pub const fn tone(self) -> Tone {
        match self {
            Urgency::Blocking => Tone::Bad,
            Urgency::Failing => Tone::Warn,
            Urgency::Review => Tone::Accent,
        }
    }
}

/// What clicking a card, row or button does. Carried out by the client.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum StudioAction {
    /// Show the session's terminal, focused (client project id).
    FocusSession(String),
    /// Centre the studio on another session.
    OpenStudio(String),
    OpenUrl(String),
    /// Show a wireframe large, by screen.
    OpenWireframe(String),
    /// Show what changed in a checkout.
    OpenDiff(String),
    /// Focus a project in its column.
    FocusProject(String),
    /// Let the person type an answer to the agent.
    Answer,
    /// Type this into the agent: one of its suggestions.
    Send(String),
    /// Open or shut a card's folded list, by card id.
    Toggle(String),
    /// Hide these worktrees on this studio (client project ids).
    HideWorktrees(Vec<String>),
    /// Show these hidden worktrees again.
    ShowWorktrees(Vec<String>),
    /// Steer the project run the studio is on.
    Run(crate::project_run::RunControl),
    /// Let the person type a note every later worker of the run is told.
    RunNote,
    /// Let the person type a message to the agent on this ticket (by key).
    RunMessage(String),
    /// Approve a wireframe (by record id), or let the person type what to
    /// change.
    ReviewWireframe {
        id: String,
        approve: bool,
    },
    /// Open a wireframe's screen in OpenPencil: its `.pen`, else ask its
    /// agent to render the `.jsx` there.
    OpenInPencil {
        id: String,
        screen: String,
    },
    /// Post a wireframe on its tickets.
    ShareWireframe(String),
    /// Start a wireframe for the session.
    CreateWireframe(crate::wireframe::CreateMode),
}

/// One line on a card.
#[derive(Clone, Debug, PartialEq)]
pub struct NodeRow {
    pub text: String,
    /// Right-aligned, quieter.
    pub detail: Option<String>,
    pub tone: Tone,
    /// Picked out: the agent's own group on its change.
    pub highlight: bool,
    /// Two lines instead of one.
    pub tall: bool,
    pub action: Option<StudioAction>,
    /// Small buttons at the end of the line, shown on its hover: a
    /// worktree's **Diff** and **Hide**.
    pub buttons: Vec<(String, StudioAction)>,
}

impl NodeRow {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            detail: None,
            tone: Tone::Muted,
            highlight: false,
            tall: false,
            action: None,
            buttons: Vec::new(),
        }
    }

    pub fn detail(mut self, detail: impl Into<String>) -> Self {
        self.detail = Some(detail.into());
        self
    }

    pub fn tone(mut self, tone: Tone) -> Self {
        self.tone = tone;
        self
    }

    pub fn tall(mut self) -> Self {
        self.tall = true;
        self
    }

    pub fn action(mut self, action: StudioAction) -> Self {
        self.action = Some(action);
        self
    }
}

/// One card.
#[derive(Clone, Debug, PartialEq)]
pub struct StudioNode {
    /// Stable across refreshes, so a card dragged somewhere stays there.
    pub id: String,
    pub kind: NodeKind,
    pub title: String,
    pub subtitle: Option<String>,
    /// The state chip in the corner.
    pub status: Option<String>,
    pub tone: Tone,
    pub rows: Vec<NodeRow>,
    /// Done and total, drawn as a bar under the title.
    pub progress: Option<(usize, usize)>,
    /// A wireframe's screen: its image is drawn on the card.
    pub image: Option<String>,
    /// What a click on the card does.
    pub action: Option<StudioAction>,
    /// Buttons along the bottom.
    pub buttons: Vec<(String, StudioAction)>,
    /// Set on a card that something needs you on: it pulses.
    pub attention: Option<Urgency>,
    /// A placeholder saying what would appear here.
    pub empty: bool,
    /// Rows shown in place of `rows` while the card is open
    /// ([`StudioGraph::opened`]).
    pub folded: Vec<NodeRow>,
    /// Dense rows: a list of many one-liners.
    pub compact: bool,
}

impl StudioNode {
    pub(crate) fn new(id: impl Into<String>, kind: NodeKind, title: impl Into<String>) -> Self {
        Self {
            id: id.into(),
            kind,
            title: title.into(),
            subtitle: None,
            status: None,
            tone: Tone::Muted,
            rows: Vec::new(),
            progress: None,
            image: None,
            action: None,
            buttons: Vec::new(),
            attention: None,
            empty: false,
            folded: Vec::new(),
            compact: false,
        }
    }

    pub(crate) fn placeholder(kind: NodeKind, note: &str) -> Self {
        let mut node = Self::new(format!("empty:{kind:?}"), kind, kind.label());
        node.rows.push(NodeRow::new(note).tall());
        node.empty = true;
        node
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum EdgeKind {
    /// Part of the work's structure: task → spec, project → worktree.
    Structure,
    /// What came out of the work: agent → PR → CI.
    Output,
    /// Another session.
    Session,
    /// From what needs you to its card above the agent.
    Attention,
}

#[derive(Clone, Debug, PartialEq)]
pub struct StudioEdge {
    pub from: String,
    pub to: String,
    pub kind: EdgeKind,
    pub tone: Tone,
}

#[derive(Clone, Debug, Default, PartialEq)]
pub struct StudioGraph {
    pub nodes: Vec<StudioNode>,
    pub edges: Vec<StudioEdge>,
}

impl StudioGraph {
    pub fn node(&self, id: &str) -> Option<&StudioNode> {
        self.nodes.iter().find(|n| n.id == id)
    }

    /// The attention cards, most urgent first.
    pub fn attention(&self) -> Vec<&StudioNode> {
        self.nodes
            .iter()
            .filter(|n| n.kind == NodeKind::Attention)
            .collect()
    }

    /// The graph with the cards in `open` showing their folded lists.
    pub fn opened(mut self, open: &[String]) -> StudioGraph {
        for node in &mut self.nodes {
            if !node.folded.is_empty() && open.contains(&node.id) {
                node.rows = std::mem::take(&mut node.folded);
            }
        }
        self
    }

    /// The kinds with nothing to show, each with what would appear: the
    /// legend greys them out and says so on hover.
    pub fn empty_kinds(&self) -> Vec<(NodeKind, String)> {
        let mut out: Vec<(NodeKind, String)> = Vec::new();
        for node in self.nodes.iter().filter(|n| n.empty) {
            let real = self.nodes.iter().any(|n| n.kind == node.kind && !n.empty);
            if !real && !out.iter().any(|(k, _)| *k == node.kind) {
                let note = node
                    .rows
                    .first()
                    .map(|r| r.text.clone())
                    .unwrap_or_default();
                out.push((node.kind, note));
            }
        }
        out.sort_by_key(|(k, _)| *k);
        out
    }

    /// The graph with the kinds `hidden` left out, and the empty-state cards
    /// too unless `show_empty`. Edges to a hidden card go with it.
    pub fn filtered(&self, hidden: &[NodeKind], show_empty: bool) -> StudioGraph {
        let nodes: Vec<StudioNode> = self
            .nodes
            .iter()
            .filter(|n| !(n.kind.hideable() && hidden.contains(&n.kind)))
            .filter(|n| show_empty || !n.empty)
            .cloned()
            .collect();
        let has = |id: &str| nodes.iter().any(|n| n.id == id);
        let edges = self
            .edges
            .iter()
            .filter(|e| has(&e.from) && has(&e.to))
            .cloned()
            .collect();
        StudioGraph { nodes, edges }
    }
}

/// The agent's id in every graph.
pub const AGENT: &str = "agent";

pub(crate) fn activity_tone(a: AgentActivity) -> Tone {
    match a {
        AgentActivity::Working => Tone::Live,
        AgentActivity::Stopped => Tone::Muted,
        AgentActivity::Waiting | AgentActivity::Done => Tone::Good,
        AgentActivity::NeedsInput | AgentActivity::ReadyForReview | AgentActivity::Unknown => {
            Tone::Warn
        }
        AgentActivity::Blocked => Tone::Bad,
    }
}

pub(crate) fn task_tone(state: TaskState) -> Tone {
    match state {
        TaskState::Done => Tone::Good,
        TaskState::Canceled => Tone::Muted,
        TaskState::InProgress => Tone::Live,
        TaskState::InReview => Tone::Accent,
        _ => Tone::Muted,
    }
}

pub(crate) fn ci_tone(status: &CiStatus) -> Tone {
    match status {
        CiStatus::Success => Tone::Good,
        CiStatus::Failure => Tone::Bad,
        CiStatus::Pending => Tone::Live,
    }
}

pub(crate) fn step_tone(state: VerificationStepState) -> Tone {
    match state {
        VerificationStepState::Pending | VerificationStepState::Skipped => Tone::Muted,
        VerificationStepState::Running => Tone::Live,
        VerificationStepState::Passed => Tone::Good,
        VerificationStepState::Failed => Tone::Bad,
    }
}

/// Most rows a list card shows before it says how many more there are.
pub const MAX_ROWS: usize = 8;

pub(crate) fn cap_rows(rows: &mut Vec<NodeRow>) {
    if rows.len() > MAX_ROWS {
        let more = rows.len() - (MAX_ROWS - 1);
        rows.truncate(MAX_ROWS - 1);
        rows.push(NodeRow::new(format!("+{more} more")));
    }
}

/// An attention item before it becomes a card.
struct Ask {
    from: String,
    urgency: Urgency,
    title: String,
    rows: Vec<NodeRow>,
    buttons: Vec<(String, StudioAction)>,
    action: Option<StudioAction>,
}

/// The image key of a wireframe's screen: what `StudioNode::image` and
/// `StudioAction::OpenWireframe` carry.
pub fn wireframe_image_key(record_id: &str, screen: &str) -> String {
    format!("{record_id}/{screen}")
}

/// One card per wireframe the session waits on or draws, the change's
/// `design/` screens no record covers as a draft, or what to do when there is
/// none.
fn wireframe_cards(
    input: &StudioInput,
    nodes: &mut Vec<StudioNode>,
    edges: &mut Vec<StudioEdge>,
    asks: &mut Vec<Ask>,
    first_task: Option<&str>,
) {
    use crate::wireframe::{CreateMode, CreateOffer, WireframeStatus, offer, with_discovered};
    let change = input
        .spec
        .as_ref()
        .and_then(|s| s.status.link.as_ref())
        .and_then(|l| l.change.as_deref());
    let records = with_discovered(
        &input.wireframe_records,
        &input.wireframes,
        input.design_root.as_deref(),
        change,
    );
    let has_spec = nodes.iter().any(|n| n.id == "spec");
    let from = if has_spec {
        "spec"
    } else {
        first_task.unwrap_or(AGENT)
    };
    let edge = |from: &str, to: &str, kind: EdgeKind| StudioEdge {
        from: from.to_string(),
        to: to.to_string(),
        kind,
        tone: Tone::Muted,
    };
    for r in &records {
        let id = format!("wireframe:{}", r.id);
        let mut node = StudioNode::new(&id, NodeKind::Wireframe, r.title.clone());
        let mut sub = vec![format!("rev {}", r.revision)];
        sub.push(match r.screens.len() {
            0 => "no screens yet".to_string(),
            1 => "1 screen".to_string(),
            n => format!("{n} screens"),
        });
        if r.discovered {
            sub.push("found in design/".into());
        } else if let Some(on) = &r.made_on {
            sub.push(format!("drawn on {on}"));
        }
        node.subtitle = Some(sub.join(" · "));
        node.status = Some(r.status.label().to_string());
        node.tone = match r.status {
            WireframeStatus::Draft => Tone::Muted,
            WireframeStatus::InReview => Tone::Warn,
            WireframeStatus::ChangesRequested => Tone::Live,
            WireframeStatus::Approved => Tone::Good,
        };
        let first_image = r.screens.iter().find(|s| s.image.is_some());
        if let Some(s) = first_image {
            let key = wireframe_image_key(&r.id, &s.name);
            node.image = Some(key.clone());
            node.action = Some(StudioAction::OpenWireframe(key));
        }
        for s in &r.screens {
            let files: Vec<&str> = [
                s.image.as_ref().map(|_| "png"),
                s.source.as_ref().map(|_| "jsx"),
                s.pen.as_ref().map(|_| "pen"),
            ]
            .into_iter()
            .flatten()
            .collect();
            let mut row = NodeRow::new(s.title.clone().unwrap_or_else(|| s.name.clone()))
                .detail(files.join(" · "));
            if s.image.is_some() {
                row.action = Some(StudioAction::OpenWireframe(wireframe_image_key(
                    &r.id, &s.name,
                )));
            }
            node.rows.push(row);
        }
        if r.screens.is_empty() {
            node.rows.push(
                NodeRow::new(match &r.made_on {
                    Some(on) => format!("Being drawn on {on}; its screens come with the branch."),
                    None => "Being drawn: no screens registered yet.".to_string(),
                })
                .tall(),
            );
        }
        cap_rows(&mut node.rows);
        if let Some(f) = r.open_feedback() {
            node.rows.push(
                NodeRow::new(format!("Asked: {}", crate::wireframe::feedback_text(f)))
                    .tone(Tone::Accent)
                    .tall(),
            );
        }
        let shared = r.shared_now();
        if !shared.is_empty() {
            node.rows
                .push(NodeRow::new(format!("On {}", shared.join(", "))).detail("Linear"));
        }
        let reviewable = !r.screens.is_empty() || r.made_on.is_some();
        if reviewable && r.status != WireframeStatus::Approved {
            node.buttons.push((
                "Approve".into(),
                StudioAction::ReviewWireframe {
                    id: r.id.clone(),
                    approve: true,
                },
            ));
        }
        if !r.screens.is_empty() {
            node.buttons.push((
                "Request changes".into(),
                StudioAction::ReviewWireframe {
                    id: r.id.clone(),
                    approve: false,
                },
            ));
        }
        if let Some(s) = r
            .screens
            .iter()
            .find(|s| s.pen.is_some())
            .or_else(|| r.screens.iter().find(|s| s.source.is_some()))
        {
            node.buttons.push((
                "Open in OpenPencil".into(),
                StudioAction::OpenInPencil {
                    id: r.id.clone(),
                    screen: s.name.clone(),
                },
            ));
        }
        if first_image.is_some() && !r.discovered {
            node.buttons.push((
                "Add to Linear".into(),
                StudioAction::ShareWireframe(r.id.clone()),
            ));
        }
        if r.status.wants_review() {
            node.attention = Some(Urgency::Review);
            asks.push(Ask {
                from: id.clone(),
                urgency: Urgency::Review,
                title: format!("Wireframe to review: {} (rev {})", r.title, r.revision),
                rows: Vec::new(),
                buttons: vec![
                    (
                        "Approve".into(),
                        StudioAction::ReviewWireframe {
                            id: r.id.clone(),
                            approve: true,
                        },
                    ),
                    (
                        "Request changes".into(),
                        StudioAction::ReviewWireframe {
                            id: r.id.clone(),
                            approve: false,
                        },
                    ),
                ],
                action: node.action.clone(),
            });
        }
        nodes.push(node);
        edges.push(edge(from, &id, EdgeKind::Structure));
        if let Some(maker) = &r.made_by {
            let to = format!("session:{maker}");
            if nodes.iter().any(|n| n.id == to) {
                edges.push(edge(&id, &to, EdgeKind::Session));
            }
        }
    }
    if !records.is_empty() {
        return;
    }
    let create = vec![
        (
            "Ask this agent".into(),
            StudioAction::CreateWireframe(CreateMode::Agent),
        ),
        (
            "New wireframe agent".into(),
            StudioAction::CreateWireframe(CreateMode::NewAgent),
        ),
    ];
    match offer(&records, &input.wireframe_detection, input.agent.closed) {
        CreateOffer::Suggested(reasons) => {
            let mut node = StudioNode::new("wireframe:suggested", NodeKind::Wireframe, "Wireframe suggested");
            node.subtitle = Some("This looks like a UI change".into());
            node.status = Some("none yet".into());
            node.tone = Tone::Accent;
            for r in reasons {
                node.rows.push(NodeRow::new(r));
            }
            node.buttons = create;
            nodes.push(node);
            edges.push(edge(from, "wireframe:suggested", EdgeKind::Structure));
        }
        CreateOffer::Manual => {
            let mut node = StudioNode::placeholder(
                NodeKind::Wireframe,
                "No wireframes. One an agent registers, or /build's designs in the change's design/ folder, show here.",
            );
            node.buttons = create;
            nodes.push(node);
        }
        CreateOffer::None => nodes.push(StudioNode::placeholder(
            NodeKind::Wireframe,
            "No wireframes. One an agent registers, or /build's designs in the change's design/ folder, show here.",
        )),
    }
}

/// Build the studio for `input`.
pub fn assemble(input: &StudioInput) -> StudioGraph {
    let mut nodes: Vec<StudioNode> = Vec::new();
    let mut edges: Vec<StudioEdge> = Vec::new();
    let mut asks: Vec<Ask> = Vec::new();
    let edge = |from: &str, to: &str, kind: EdgeKind, tone: Tone| StudioEdge {
        from: from.to_string(),
        to: to.to_string(),
        kind,
        tone,
    };
    let a = &input.agent;
    let focus = StudioAction::FocusSession(a.project_id.clone());

    // ── The agent ──
    let activity = a.activity();
    let mut agent = StudioNode::new(AGENT, NodeKind::Agent, a.name.clone());
    agent.subtitle = a.subject.clone();
    agent.status = Some(if a.closed {
        "closed".to_string()
    } else if matches!(activity, AgentActivity::Waiting) && !a.idle.is_empty() {
        format!("waiting · {}", a.idle)
    } else {
        activity.label().to_string()
    });
    agent.tone = if a.closed {
        Tone::Muted
    } else {
        activity_tone(activity)
    };
    // The hero: what it is doing, what with, where, and what it last said.
    let doing = if a.closed {
        "The session is closed"
    } else {
        doing(activity)
    };
    let mut doing = NodeRow::new(doing).tone(agent.tone);
    if !a.idle.is_empty() && !a.closed {
        doing = doing.detail(format!("idle {}", a.idle));
    }
    agent.rows.push(doing);
    let runs_with = match (&a.agent, &a.model) {
        (Some(cmd), Some(model)) => Some(format!("{cmd} · {model}")),
        (Some(cmd), None) => Some(cmd.clone()),
        (None, Some(model)) => Some(model.clone()),
        (None, None) => None,
    };
    agent.rows.push(
        NodeRow::new(runs_with.unwrap_or_else(|| "no agent running".into())).detail(a.kind.clone()),
    );
    if let Some(branch) = &a.branch {
        agent.rows.push(branch_row(branch, &input.assets));
    }
    if let Some(changes) = input
        .assets
        .iter()
        .filter(|x| pr_place(x, Some(branch_or_empty(a))) == Some(PrPlace::OnAgent))
        .find_map(|x| x.uncommitted.filter(|c| c.added + c.removed > 0))
    {
        agent.rows.push(
            NodeRow::new(format!("+{} −{}", changes.added, changes.removed))
                .detail("uncommitted")
                .tone(Tone::Warn),
        );
    }
    if let Some(usage) = &a.usage {
        agent.rows.push(NodeRow::new(usage.clone()).detail("used"));
    }
    if let Some(status) = a.status.as_ref().filter(|s| !s.trim().is_empty()) {
        agent
            .rows
            .push(NodeRow::new(status.clone()).tone(Tone::Accent).tall());
    }
    agent.action = Some(focus.clone());
    agent.buttons.push(("Open terminal".into(), focus.clone()));
    nodes.push(agent);

    // What the agent itself is waiting on.
    if !a.closed {
        let question = a.question.as_ref().filter(|q| !q.trim().is_empty());
        let suggestions: Vec<(String, StudioAction)> = a
            .suggestions
            .iter()
            .take(2)
            .map(|s| (s.label.clone(), StudioAction::Send(s.instruction.clone())))
            .collect();
        let ask = match activity {
            AgentActivity::NeedsInput if question.is_some() => Some((
                Urgency::Blocking,
                "Asks you a question".to_string(),
                question.cloned(),
                true,
            )),
            AgentActivity::NeedsInput => Some((
                Urgency::Blocking,
                "Waiting for your approval".to_string(),
                Some("A permission prompt is open in its terminal.".to_string()),
                false,
            )),
            AgentActivity::Blocked => Some((
                Urgency::Blocking,
                "Blocked".to_string(),
                a.status.clone().or_else(|| question.cloned()),
                true,
            )),
            AgentActivity::ReadyForReview => Some((
                Urgency::Review,
                "Ready for your review".to_string(),
                a.status.clone(),
                true,
            )),
            AgentActivity::Unknown => Some((
                Urgency::Review,
                "Wants your attention".to_string(),
                a.status.clone(),
                true,
            )),
            _ => None,
        };
        if let Some((urgency, title, text, answerable)) = ask {
            let mut buttons = Vec::new();
            if answerable {
                buttons.push(("Answer".to_string(), StudioAction::Answer));
            }
            buttons.extend(suggestions);
            let mut rows: Vec<NodeRow> = text.map(|t| NodeRow::new(t).tall()).into_iter().collect();
            if !answerable {
                // The card opens the terminal; say that is where to approve.
                rows.push(NodeRow::new("Click to approve it in the terminal").tone(Tone::Muted));
            }
            asks.push(Ask {
                from: AGENT.into(),
                urgency,
                title,
                rows,
                buttons,
                action: Some(focus.clone()),
            });
        }
    }

    // ── Other sessions ──
    let mut any_child = false;
    for s in &input.related {
        let kind = match s.relation {
            Relation::SpecPeer => NodeKind::Peer,
            Relation::Parent | Relation::Child => NodeKind::SubAgent,
        };
        any_child |= s.relation == Relation::Child;
        let id = format!("session:{}", s.project_id);
        let mut node = StudioNode::new(&id, kind, s.name.clone());
        node.subtitle = match (&s.key, s.group, s.relation) {
            (_, _, Relation::Parent) => Some(match &s.key {
                Some(k) => format!("started this agent · {k}"),
                None => "started this agent".to_string(),
            }),
            (Some(k), Some(g), _) => Some(format!("{k} · group {g}")),
            (Some(k), None, _) => Some(k.clone()),
            (None, Some(g), _) => Some(format!("group {g}")),
            (None, None, _) => None,
        };
        node.status = Some(s.activity.label().to_string());
        node.tone = activity_tone(s.activity);
        if let Some(status) = s.status.as_ref().filter(|t| !t.trim().is_empty()) {
            node.rows.push(NodeRow::new(status.clone()).tall());
        }
        node.action = Some(StudioAction::FocusSession(s.project_id.clone()));
        node.buttons.push((
            "Open terminal".into(),
            StudioAction::FocusSession(s.project_id.clone()),
        ));
        node.buttons.push((
            "Studio".into(),
            StudioAction::OpenStudio(s.project_id.clone()),
        ));
        if s.activity.wants_attention() {
            node.attention = Some(Urgency::Blocking);
            asks.push(Ask {
                from: id.clone(),
                urgency: if matches!(s.activity, AgentActivity::ReadyForReview) {
                    Urgency::Review
                } else {
                    Urgency::Blocking
                },
                title: format!("{} {}", s.name, s.activity.label()),
                rows: s
                    .status
                    .clone()
                    .map(|t| NodeRow::new(t).tall())
                    .into_iter()
                    .collect(),
                buttons: vec![(
                    "Open terminal".into(),
                    StudioAction::FocusSession(s.project_id.clone()),
                )],
                action: Some(StudioAction::FocusSession(s.project_id.clone())),
            });
        }
        nodes.push(node);
        let (from, to) = match s.relation {
            Relation::Parent => (id.as_str(), AGENT),
            _ => (AGENT, id.as_str()),
        };
        edges.push(edge(from, to, EdgeKind::Session, Tone::Muted));
    }
    if !any_child {
        nodes.push(StudioNode::placeholder(
            NodeKind::SubAgent,
            "No sub-agents. Agents this one starts, or that work its sub-tickets, show here.",
        ));
    }

    // ── Project and worktrees ──
    if let Some(p) = &input.project {
        let mut node = StudioNode::new("project", NodeKind::Project, p.name.clone());
        node.subtitle = Some(p.path.clone());
        node.action = Some(StudioAction::FocusProject(p.project_id.clone()));
        nodes.push(node);
        edges.push(edge(AGENT, "project", EdgeKind::Structure, Tone::Muted));
    }
    // One compact card per repository, a row per worktree.
    for node in crate::studio_worktrees::cards(&input.worktrees, &input.hidden_worktrees) {
        let from = if input.project.is_some() {
            "project"
        } else {
            AGENT
        };
        edges.push(edge(from, &node.id, EdgeKind::Structure, Tone::Muted));
        nodes.push(node);
    }

    // ── Task ──
    let mut first_task: Option<String> = None;
    for t in &input.tasks {
        let id = format!("task:{}", t.key);
        let mut node = StudioNode::new(&id, NodeKind::Task, t.title.clone());
        node.subtitle = Some(t.key.clone());
        if let Some(state) = t.state {
            node.status = Some(state.label().to_string());
            node.tone = task_tone(state);
        }
        if !t.labels.is_empty() {
            node.rows
                .push(NodeRow::new(t.labels.join(", ")).detail("labels"));
        }
        if let Some(url) = &t.url {
            node.action = Some(StudioAction::OpenUrl(url.clone()));
        }
        nodes.push(node);
        edges.push(edge(AGENT, &id, EdgeKind::Structure, Tone::Muted));
        first_task.get_or_insert(id);
    }
    if input.tasks.is_empty() {
        nodes.push(StudioNode::placeholder(
            NodeKind::Task,
            "No task. A session started from a ticket shows its state and labels here.",
        ));
    }

    // ── Spec change and wireframes ──
    match input.spec.as_ref().filter(|s| s.status.link.is_some()) {
        Some(spec) => {
            let status = &spec.status;
            let link = status.link.clone().unwrap_or_default();
            let mut node = StudioNode::new(
                "spec",
                NodeKind::Spec,
                status
                    .title
                    .clone()
                    .or_else(|| link.title.clone())
                    .or_else(|| link.change.clone())
                    .unwrap_or_else(|| "A change not named yet".into()),
            );
            node.subtitle = link.change.clone();
            let phase = status.phase();
            node.status = Some(phase.label().to_string());
            node.tone = match phase {
                SpecPhase::Shaping => Tone::Accent,
                SpecPhase::Building => Tone::Live,
                SpecPhase::Testing => Tone::Warn,
                SpecPhase::Done => Tone::Good,
            };
            let (done, total) = status.progress();
            if total > 0 {
                node.progress = Some((done, total));
            }
            if !status.found() && link.change.is_some() {
                node.rows.push(
                    NodeRow::new("Its files were not found on this machine.").tone(Tone::Warn),
                );
            }
            for g in &status.groups {
                let ticket = g.ticket.as_ref();
                let state = ticket.and_then(|k| spec.tickets.iter().find(|t| &t.key == k));
                let mut row = NodeRow::new(format!("{}. {}", g.number, g.title));
                row.detail = Some(if g.cancelled.is_some() {
                    "cancelled".to_string()
                } else {
                    match (ticket, g.total) {
                        (Some(k), 0) => k.clone(),
                        (Some(k), _) => format!("{k} · {}/{}", g.done, g.total),
                        (None, 0) => String::new(),
                        (None, _) => format!("{}/{}", g.done, g.total),
                    }
                });
                row.tone = if g.cancelled.is_some() {
                    Tone::Muted
                } else if let Some(t) = state {
                    task_tone(t.state)
                } else if g.complete() {
                    Tone::Good
                } else {
                    Tone::Muted
                };
                row.highlight = spec.own_group == Some(g.number);
                if row.highlight {
                    row.tone = Tone::Accent;
                }
                row.action = ticket
                    .and_then(|k| input.tasks.iter().find(|t| &t.key == k))
                    .and_then(|t| t.url.clone())
                    .map(StudioAction::OpenUrl);
                node.rows.push(row);
            }
            cap_rows(&mut node.rows);
            if let Some(v) = &link.verify_ticket {
                node.rows
                    .push(NodeRow::new(format!("Verify: {v}")).tone(Tone::Accent));
            }
            if let Some(project) = link
                .linear_project
                .as_ref()
                .filter(|p| p.starts_with("http"))
            {
                node.buttons.push((
                    "Linear project".into(),
                    StudioAction::OpenUrl(project.clone()),
                ));
            }
            if let Some(found) = spec_work_attention(spec) {
                node.attention = Some(found.0);
                asks.push(Ask {
                    from: "spec".into(),
                    urgency: found.0,
                    title: found.1,
                    rows: Vec::new(),
                    buttons: Vec::new(),
                    action: None,
                });
            }
            nodes.push(node);
            let from = first_task.as_deref().unwrap_or(AGENT);
            edges.push(edge(from, "spec", EdgeKind::Structure, Tone::Muted));
        }
        None => nodes.push(StudioNode::placeholder(
            NodeKind::Spec,
            "Not on an OpenSpec change. A change's phase and task groups show here.",
        )),
    }

    // ── Wireframes ──
    wireframe_cards(
        input,
        &mut nodes,
        &mut edges,
        &mut asks,
        first_task.as_deref(),
    );

    // ── Pull requests, CI, loop ──
    // Only what is still in play gets a card: open and draft PRs, and the PR
    // of the branch the agent is on. Merged and closed PRs, and branches with
    // no PR, fold into one "Earlier PRs" card ([`pr_place`]).
    let mut first_pr: Option<String> = None;
    let mut out_index = 0;
    let mut earlier: Vec<&SessionAsset> = Vec::new();
    let mut seen_prs: Vec<u32> = Vec::new();
    for asset in &input.assets {
        let Some(place) = pr_place(asset, a.branch.as_deref()) else {
            continue;
        };
        // The same PR detected in two checkouts, or detected and registered.
        if let Some(n) = pr_number(asset) {
            if seen_prs.contains(&n) {
                continue;
            }
            seen_prs.push(n);
        }
        match place {
            PrPlace::Card => {}
            PrPlace::Earlier => {
                earlier.push(asset);
                continue;
            }
            // Said on the agent's own branch row, above.
            PrPlace::OnAgent => continue,
        }
        out_index += 1;
        let id = format!("pr:{out_index}");
        let mut node = StudioNode::new(&id, NodeKind::PullRequest, asset.title.clone());
        node.subtitle = match (&asset.project, &asset.branch) {
            (Some(p), Some(b)) => Some(format!("{p} · {b}")),
            (Some(p), None) => Some(p.clone()),
            (None, b) => b.clone(),
        };
        if let Some(pr) = &asset.pr {
            node.title = format!("#{} {}", pr.number, asset.title);
            node.status = Some(pr.state.label().to_lowercase());
            node.tone = pr_tone(&pr.state);
            if let Some(r) = &pr.readiness {
                let (text, tone) = match r.merge_state {
                    MergeState::Clean => ("merges cleanly", Tone::Good),
                    MergeState::Conflicting => ("has conflicts", Tone::Bad),
                    MergeState::Behind => ("behind its base", Tone::Warn),
                    MergeState::Unknown => ("mergeability unknown", Tone::Muted),
                };
                node.rows.push(NodeRow::new(text).tone(tone));
                if let Some(decision) = r.review_decision {
                    let (text, tone) = match decision {
                        ReviewDecision::Approved => ("approved", Tone::Good),
                        ReviewDecision::ChangesRequested => ("changes requested", Tone::Bad),
                        ReviewDecision::ReviewRequired => ("review required", Tone::Warn),
                        ReviewDecision::Other => ("review", Tone::Muted),
                    };
                    node.rows
                        .push(NodeRow::new(text).tone(tone).detail("review"));
                }
                if r.unresolved_threads > 0 {
                    let plus = if r.threads_truncated { "+" } else { "" };
                    node.rows.push(
                        NodeRow::new(format!(
                            "{}{plus} unresolved thread{}",
                            r.unresolved_threads,
                            if r.unresolved_threads == 1 { "" } else { "s" }
                        ))
                        .tone(Tone::Warn),
                    );
                }
                let needs_work = matches!(r.merge_state, MergeState::Conflicting)
                    || r.review_decision == Some(ReviewDecision::ChangesRequested);
                let looping = input
                    .looped
                    .as_ref()
                    .is_some_and(|l| !l.phase.is_finished());
                if needs_work && !looping && matches!(pr.state, PrState::Open | PrState::Draft) {
                    node.attention = Some(Urgency::Failing);
                    asks.push(Ask {
                        from: id.clone(),
                        urgency: Urgency::Failing,
                        title: format!("PR #{} needs work", pr.number),
                        rows: vec![NodeRow::new(if r.merge_state == MergeState::Conflicting {
                            "It conflicts with its base."
                        } else {
                            "A reviewer asked for changes."
                        })],
                        buttons: vec![("Open PR".into(), StudioAction::OpenUrl(pr.url.clone()))],
                        action: Some(StudioAction::OpenUrl(pr.url.clone())),
                    });
                }
            }
            if let Some(q) = &pr.merge_queue {
                node.rows.push(
                    NodeRow::new(format!("in merge queue · #{}", q.position)).tone(Tone::Live),
                );
            }
            node.action = Some(StudioAction::OpenUrl(pr.url.clone()));
            node.buttons
                .push(("Open PR".into(), StudioAction::OpenUrl(pr.url.clone())));
        } else if let Some(url) = &asset.url {
            node.action = Some(StudioAction::OpenUrl(url.clone()));
        }
        if let Some(changes) = asset.uncommitted.filter(|c| c.added + c.removed > 0) {
            node.rows.push(
                NodeRow::new(format!(
                    "+{} −{} uncommitted",
                    changes.added, changes.removed
                ))
                .tone(Tone::Warn),
            );
        }
        nodes.push(node);
        edges.push(edge(AGENT, &id, EdgeKind::Output, Tone::Muted));
        if let Some(ci) = &asset.ci {
            let checks_id = format!("checks:{out_index}");
            nodes.push(checks_node(&checks_id, ci));
            edges.push(edge(&id, &checks_id, EdgeKind::Output, ci_tone(&ci.status)));
        }
        first_pr.get_or_insert(id);
    }
    if !earlier.is_empty() {
        nodes.push(earlier_node(&earlier));
        edges.push(edge(AGENT, EARLIER, EdgeKind::Output, Tone::Muted));
    }
    if out_index == 0 && earlier.is_empty() {
        nodes.push(StudioNode::placeholder(
            NodeKind::PullRequest,
            "No pull request yet. Its CI, review and merge state show here once opened.",
        ));
    }
    if let Some(l) = &input.looped {
        let mut node = StudioNode::new(
            "loop",
            NodeKind::Loop,
            format!("Loop until {}", l.goal.label()),
        );
        node.status = Some(l.phase.label().to_string());
        node.tone = match l.phase {
            LoopPhase::Failed => Tone::Bad,
            LoopPhase::Cancelled => Tone::Muted,
            LoopPhase::Done | LoopPhase::Merged => Tone::Good,
            _ => Tone::Live,
        };
        if let Some(on) = &l.waiting_on {
            node.rows.push(NodeRow::new(format!("waiting on {on}")));
        }
        if l.max_nudges > 0 {
            node.rows.push(NodeRow::new(format!(
                "{} of {} nudges",
                l.nudges, l.max_nudges
            )));
        }
        if let Some(d) = &l.detail {
            node.rows.push(NodeRow::new(d.clone()).tall());
        }
        if let Some(url) = &l.pr_url {
            node.action = Some(StudioAction::OpenUrl(url.clone()));
        }
        if l.phase == LoopPhase::Failed {
            node.attention = Some(Urgency::Failing);
            asks.push(Ask {
                from: "loop".into(),
                urgency: Urgency::Failing,
                title: "The PR loop gave up".into(),
                rows: l
                    .detail
                    .clone()
                    .map(|d| NodeRow::new(d).tall())
                    .into_iter()
                    .collect(),
                buttons: Vec::new(),
                action: Some(focus.clone()),
            });
        }
        nodes.push(node);
        let from = first_pr.as_deref().unwrap_or(AGENT);
        edges.push(edge(from, "loop", EdgeKind::Output, Tone::Muted));
    }

    // ── Tests ──
    let latest = input.runs.iter().max_by(|x, y| {
        x.created_at
            .cmp(&y.created_at)
            .then_with(|| x.id.cmp(&y.id))
    });
    match latest {
        Some(run) => {
            let mut node = StudioNode::new("tests", NodeKind::Tests, "Verification");
            let done = run.steps.iter().filter(|s| s.state.is_finished()).count();
            node.progress = Some((done, run.steps.len()));
            let failed = run
                .steps
                .iter()
                .any(|s| s.state == VerificationStepState::Failed);
            let (status, tone) = match run.verdict {
                Some(VerificationVerdict::Passed) => ("passed", Tone::Good),
                Some(VerificationVerdict::Failed) => ("failed", Tone::Bad),
                Some(VerificationVerdict::Inconclusive) => ("inconclusive", Tone::Warn),
                None if failed => ("failing", Tone::Bad),
                None if run.has_started() => ("running", Tone::Live),
                None => ("planned", Tone::Muted),
            };
            node.status = Some(status.into());
            node.tone = tone;
            node.subtitle = run.summary.clone().or_else(|| {
                let others = input.runs.len() - 1;
                (others > 0).then(|| format!("latest of {} runs", input.runs.len()))
            });
            for step in &run.steps {
                let mut row = NodeRow::new(step.title.clone())
                    .detail(step.state.label())
                    .tone(step_tone(step.state));
                if let Some(url) = &step.evidence.url {
                    row.action = Some(StudioAction::OpenUrl(url.clone()));
                }
                node.rows.push(row);
            }
            cap_rows(&mut node.rows);
            if run.verdict == Some(VerificationVerdict::Failed) {
                node.attention = Some(Urgency::Failing);
                asks.push(Ask {
                    from: "tests".into(),
                    urgency: Urgency::Failing,
                    title: "Verification failed".into(),
                    rows: run
                        .steps
                        .iter()
                        .filter(|s| s.state == VerificationStepState::Failed)
                        .take(2)
                        .map(|s| {
                            NodeRow::new(match &s.reason {
                                Some(r) => format!("{}: {r}", s.title),
                                None => s.title.clone(),
                            })
                            .tall()
                        })
                        .collect(),
                    buttons: Vec::new(),
                    action: Some(focus.clone()),
                });
            }
            node.action = Some(focus.clone());
            nodes.push(node);
            let from = first_pr.as_deref().unwrap_or(AGENT);
            edges.push(edge(from, "tests", EdgeKind::Output, tone));
        }
        None => nodes.push(StudioNode::placeholder(
            NodeKind::Tests,
            "No verification run. The agent's test plan and each step's result show here.",
        )),
    }

    // ── Test environments ──
    for (i, env) in input.test_envs.iter().enumerate() {
        let id = format!("env:{i}");
        let name = input
            .worktrees
            .iter()
            .find(|w| w.project_id == env.checkout_id || env.checkout_id.ends_with(&w.project_id))
            .map(|w| w.name.clone());
        let mut node = StudioNode::new(
            &id,
            NodeKind::TestEnv,
            match env.target {
                Target::Machine => "Dev server",
                Target::Preview => "Preview",
            },
        );
        node.subtitle = match (name, env.backend.is_empty()) {
            (Some(n), false) => Some(format!("{n} · {}", env.backend)),
            (Some(n), true) => Some(n),
            (None, false) => Some(env.backend.clone()),
            (None, true) => None,
        };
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
        if let Some(first) = env.links.first() {
            node.action = Some(StudioAction::OpenUrl(first.url.clone()));
        }
        if env.state == EnvState::Failed {
            node.attention = Some(Urgency::Failing);
            asks.push(Ask {
                from: id.clone(),
                urgency: Urgency::Failing,
                title: "A test environment failed".into(),
                rows: env
                    .detail
                    .clone()
                    .map(|d| NodeRow::new(d).tall())
                    .into_iter()
                    .collect(),
                buttons: Vec::new(),
                action: None,
            });
        }
        nodes.push(node);
        edges.push(edge(AGENT, &id, EdgeKind::Output, tone));
    }
    if input.test_envs.is_empty() {
        nodes.push(StudioNode::placeholder(
            NodeKind::TestEnv,
            "No test environment. Start one from the session panel; its URLs show here.",
        ));
    }

    // ── Resources: what the agent registered, services and ports ──
    let mut resources = StudioNode::new("resources", NodeKind::Resource, "Resources");
    for asset in &input.assets {
        if asset.pr.is_some()
            || matches!(
                asset.kind,
                AgentAssetKind::PullRequest | AgentAssetKind::Branch
            )
        {
            continue;
        }
        let mut row = NodeRow::new(asset.title.clone()).detail(asset.kind.label());
        if let Some(url) = &asset.url {
            row.tone = Tone::Accent;
            row.action = Some(StudioAction::OpenUrl(url.clone()));
        }
        resources.rows.push(row);
    }
    for s in &input.services {
        let tone = match s.status.as_str() {
            "running" => Tone::Good,
            "crashed" => Tone::Bad,
            "starting" | "restarting" => Tone::Live,
            _ => Tone::Muted,
        };
        let ports = s
            .ports
            .iter()
            .map(|p| format!(":{p}"))
            .collect::<Vec<_>>()
            .join(" ");
        let detail = if ports.is_empty() {
            s.status.clone()
        } else {
            ports
        };
        resources.rows.push(
            NodeRow::new(format!("{} · {}", s.name, s.checkout))
                .detail(detail)
                .tone(tone),
        );
    }
    if resources.rows.is_empty() {
        nodes.push(StudioNode::placeholder(
            NodeKind::Resource,
            "No resources. Documents the agent registers and services with their ports show here.",
        ));
    } else {
        let running = input
            .services
            .iter()
            .filter(|s| s.status == "running")
            .count();
        if running > 0 {
            resources.status = Some(format!("{running} running"));
            resources.tone = Tone::Good;
        }
        cap_rows(&mut resources.rows);
        nodes.push(resources);
        edges.push(edge(AGENT, "resources", EdgeKind::Output, Tone::Muted));
    }

    // ── What needs you, most urgent first ──
    asks.sort_by_key(|ask| ask.urgency);
    for (i, ask) in asks.into_iter().enumerate() {
        let id = format!("attention:{i}");
        let mut node = StudioNode::new(&id, NodeKind::Attention, ask.title);
        node.status = Some(
            match ask.urgency {
                Urgency::Blocking => "blocking",
                Urgency::Failing => "failing",
                Urgency::Review => "your turn",
            }
            .into(),
        );
        node.tone = ask.urgency.tone();
        node.attention = Some(ask.urgency);
        node.rows = ask.rows;
        node.buttons = ask.buttons;
        node.action = ask.action;
        nodes.push(node);
        edges.push(edge(
            &ask.from,
            &id,
            EdgeKind::Attention,
            ask.urgency.tone(),
        ));
    }

    // The card itself acts on a click, so a button that does the same thing
    // ("Open terminal", "Open PR") is only noise.
    for node in &mut nodes {
        if let Some(action) = node.action.clone() {
            node.buttons.retain(|(_, b)| *b != action);
        }
    }

    StudioGraph { nodes, edges }
}

/// What the agent is doing, as the hero card's first line says it.
fn doing(activity: AgentActivity) -> &'static str {
    match activity {
        AgentActivity::Working => "Working on it",
        AgentActivity::Waiting => "Finished its turn",
        AgentActivity::NeedsInput => "Needs your input",
        AgentActivity::ReadyForReview => "Ready for your review",
        AgentActivity::Blocked => "Blocked, cannot continue",
        AgentActivity::Done => "Says it is done",
        AgentActivity::Stopped => "No agent running",
        AgentActivity::Unknown => "Wants your attention",
    }
}

fn branch_or_empty(a: &AgentFacts) -> &str {
    a.branch.as_deref().unwrap_or_default()
}

/// The agent's branch, saying how it stands when it has no PR yet.
fn branch_row(branch: &str, assets: &[SessionAsset]) -> NodeRow {
    let own = assets
        .iter()
        .find(|x| pr_place(x, Some(branch)) == Some(PrPlace::OnAgent));
    let mut row = NodeRow::new(branch.to_string());
    row.detail = Some(match own.and_then(|x| x.state.as_ref()) {
        Some(DetectedState::LocalOnly) => "local only · no PR".to_string(),
        Some(DetectedState::Pushed { unpushed, .. }) if *unpushed > 0 => {
            format!("{unpushed} not pushed · no PR")
        }
        Some(DetectedState::Pushed { .. }) => "pushed · no PR".to_string(),
        _ if own.is_some() => "no PR yet".to_string(),
        _ => "branch".to_string(),
    });
    if let Some(url) = own.and_then(|x| x.url.clone()) {
        row.action = Some(StudioAction::OpenUrl(url));
    }
    row
}

/// The change's own attention, as the panel computes it.
fn spec_work_attention(spec: &SpecFacts) -> Option<(Urgency, String)> {
    let found = attention(&spec.status, &spec.tickets, spec.waiting_sessions)?;
    let urgency = match &found {
        SpecAttention::NeedsInput { .. } => Urgency::Blocking,
        SpecAttention::Failed { .. } => Urgency::Failing,
        SpecAttention::ReadyToTest { .. } | SpecAttention::ReadyToArchive => Urgency::Review,
    };
    Some((urgency, found.headline()))
}

fn checks_node(id: &str, ci: &CiCheckSummary) -> StudioNode {
    let mut node = StudioNode::new(id, NodeKind::Checks, "Checks");
    node.status = Some(match ci.status {
        CiStatus::Success => format!("{}/{} passed", ci.passed, ci.total),
        CiStatus::Failure => format!("{} failed", ci.failed),
        CiStatus::Pending => format!("{} pending", ci.pending),
    });
    node.tone = ci_tone(&ci.status);
    if ci.total > 0 {
        node.progress = Some((ci.passed, ci.total));
    }
    // Failing first: what you open this card for.
    let mut checks: Vec<_> = ci.checks.iter().collect();
    checks.sort_by_key(|c| match c.status {
        CiStatus::Failure => 0,
        CiStatus::Pending => 1,
        CiStatus::Success => 2,
    });
    for c in checks {
        let mut row = NodeRow::new(c.name.clone())
            .detail(if c.is_skipped {
                "skipped"
            } else {
                match c.status {
                    CiStatus::Success => "passed",
                    CiStatus::Failure => "failed",
                    CiStatus::Pending => "pending",
                }
            })
            .tone(if c.is_skipped {
                Tone::Muted
            } else {
                ci_tone(&c.status)
            });
        if let Some(link) = &c.link {
            row.action = Some(StudioAction::OpenUrl(link.clone()));
        }
        node.rows.push(row);
    }
    cap_rows(&mut node.rows);
    node
}

// ─── Which PRs get a card ───────────────────────────────────────────────────

/// Where a PR or branch the agent produced goes on the canvas.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrPlace {
    /// A card of its own, with its CI: still in play.
    Card,
    /// A line on the one "Earlier PRs" card: merged, closed, or a branch the
    /// agent is no longer on that has no PR.
    Earlier,
    /// A line on the agent's card: the branch it is on, with no PR yet.
    OnAgent,
}

/// The "Earlier PRs" card's id.
pub const EARLIER: &str = "prs:earlier";

/// The PR state okena knows for `asset`, from the PR itself or from what the
/// branch poll detected.
pub fn pr_state(asset: &SessionAsset) -> Option<PrState> {
    asset
        .pr
        .as_ref()
        .map(|p| p.state.clone())
        .or(match &asset.state {
            Some(DetectedState::PullRequest { state, .. }) => Some(state.clone()),
            _ => None,
        })
}

fn pr_number(asset: &SessionAsset) -> Option<u32> {
    asset.pr.as_ref().map(|p| p.number).or(match &asset.state {
        Some(DetectedState::PullRequest { number, .. }) => Some(*number),
        _ => None,
    })
}

/// Where `asset` goes, `None` when it is no PR or branch (a resource).
///
/// Open and draft PRs get a card. So does the PR of `current_branch`, the
/// branch the agent is on, whatever its state: it is what the agent works
/// on. Every other PR — merged, closed, or a PR of unknown state on another
/// branch — is earlier work. A branch with no PR is a line on the agent's
/// card when it is the current one, else earlier work too.
pub fn pr_place(asset: &SessionAsset, current_branch: Option<&str>) -> Option<PrPlace> {
    let is_pr = asset.pr.is_some()
        || asset.kind == AgentAssetKind::PullRequest
        || matches!(asset.state, Some(DetectedState::PullRequest { .. }));
    let is_branch = !is_pr && asset.kind == AgentAssetKind::Branch;
    if !is_pr && !is_branch {
        return None;
    }
    let current = current_branch.is_some_and(|b| asset.branch.as_deref() == Some(b));
    Some(if is_branch {
        if current {
            PrPlace::OnAgent
        } else {
            PrPlace::Earlier
        }
    } else if current || matches!(pr_state(asset), Some(PrState::Open | PrState::Draft)) {
        PrPlace::Card
    } else {
        PrPlace::Earlier
    })
}

fn pr_tone(state: &PrState) -> Tone {
    match state {
        PrState::Open => Tone::Live,
        PrState::Draft | PrState::Closed => Tone::Muted,
        PrState::Merged => Tone::Good,
    }
}

/// "3 merged · 9 closed · 1 branch".
fn earlier_summary(earlier: &[&SessionAsset]) -> String {
    let count = |state: &PrState| {
        earlier
            .iter()
            .filter(|a| pr_place_is_pr(a) && pr_state(a).as_ref() == Some(state))
            .count()
    };
    let other_prs = earlier
        .iter()
        .filter(|a| {
            pr_place_is_pr(a) && !matches!(pr_state(a), Some(PrState::Merged | PrState::Closed))
        })
        .count();
    let branches = earlier.iter().filter(|a| !pr_place_is_pr(a)).count();
    let mut parts = Vec::new();
    for (n, word) in [
        (count(&PrState::Merged), "merged"),
        (count(&PrState::Closed), "closed"),
        (other_prs, "other"),
    ] {
        if n > 0 {
            parts.push(format!("{n} {word}"));
        }
    }
    if branches > 0 {
        parts.push(format!(
            "{branches} branch{}",
            if branches == 1 { "" } else { "es" }
        ));
    }
    parts.join(" · ")
}

fn pr_place_is_pr(asset: &SessionAsset) -> bool {
    pr_number(asset).is_some() || asset.kind == AgentAssetKind::PullRequest
}

/// Most lines the open "Earlier PRs" card lists.
pub const EARLIER_MAX_ROWS: usize = 24;

/// The one card the earlier PRs and other branches fold into. Shut, it says
/// how many of each; open ([`StudioGraph::opened`]), one dense line each,
/// newest PR first, a click opening it.
fn earlier_node(earlier: &[&SessionAsset]) -> StudioNode {
    let prs = earlier.iter().filter(|a| pr_place_is_pr(a)).count();
    let mut node = StudioNode::new(
        EARLIER,
        NodeKind::PullRequest,
        if prs > 0 {
            "Earlier PRs"
        } else {
            "Other branches"
        },
    );
    node.subtitle = Some(earlier_summary(earlier));
    node.status = Some(earlier.len().to_string());
    node.action = Some(StudioAction::Toggle(EARLIER.into()));
    node.compact = true;
    let mut sorted: Vec<&&SessionAsset> = earlier.iter().collect();
    // Newest PR first, branches last.
    sorted.sort_by_key(|a| (pr_number(a).is_none(), std::cmp::Reverse(pr_number(a))));
    let mut rows: Vec<NodeRow> = sorted
        .into_iter()
        .map(|asset| {
            let (text, chip, tone) = match pr_number(asset) {
                Some(n) => {
                    let state = pr_state(asset);
                    (
                        format!("#{n} {}", asset.title),
                        state.as_ref().map_or("pr", |s| match s {
                            PrState::Open => "open",
                            PrState::Draft => "draft",
                            PrState::Merged => "merged",
                            PrState::Closed => "closed",
                        }),
                        state.as_ref().map_or(Tone::Muted, pr_tone),
                    )
                }
                None => (
                    asset.branch.clone().unwrap_or_else(|| asset.title.clone()),
                    match asset.state {
                        Some(DetectedState::LocalOnly) => "local",
                        _ => "branch",
                    },
                    Tone::Accent,
                ),
            };
            let mut row = NodeRow::new(text).detail(chip).tone(tone);
            row.action = asset
                .pr
                .as_ref()
                .map(|p| p.url.clone())
                .or_else(|| asset.url.clone())
                .map(StudioAction::OpenUrl);
            row
        })
        .collect();
    if rows.len() > EARLIER_MAX_ROWS {
        let more = rows.len() - (EARLIER_MAX_ROWS - 1);
        rows.truncate(EARLIER_MAX_ROWS - 1);
        rows.push(NodeRow::new(format!("+{more} more")));
    }
    rows.push(
        NodeRow::new("Hide the list")
            .tone(Tone::Accent)
            .action(StudioAction::Toggle(EARLIER.into())),
    );
    node.folded = rows;
    node.rows.push(
        NodeRow::new("Show the list")
            .tone(Tone::Accent)
            .action(StudioAction::Toggle(EARLIER.into())),
    );
    node
}

// ─── Layout ─────────────────────────────────────────────────────────────────

/// Width of a card; the agent's is wider. Sized, with the fonts the client
/// draws them in, to read at 100%.
pub const CARD_WIDTH: f32 = 288.0;
pub const AGENT_WIDTH: f32 = 400.0;
/// Eyebrow, title and subtitle.
pub const HEADER_HEIGHT: f32 = 64.0;
/// The agent's, with its larger title.
pub const AGENT_HEADER_HEIGHT: f32 = 78.0;
pub const ROW_HEIGHT: f32 = 22.0;
/// The agent's rows, a size up.
pub const AGENT_ROW_HEIGHT: f32 = 26.0;
/// A dense list's rows: the "Earlier PRs" card open.
pub const DENSE_ROW_HEIGHT: f32 = 19.0;
pub const PROGRESS_HEIGHT: f32 = 14.0;
pub const IMAGE_HEIGHT: f32 = 160.0;
pub const BUTTONS_HEIGHT: f32 = 36.0;
pub const CARD_PADDING: f32 = 14.0;
/// Between lanes: room for a lane's trunk and branches.
pub const GAP_X: f32 = 120.0;
/// Between cards in a lane.
pub const GAP_Y: f32 = 22.0;
/// Fit never zooms out further than this: past it nothing reads. A studio
/// bigger than the window at this zoom is centred on the agent and what
/// needs you instead ([`fit_view`]).
pub const MIN_FIT_ZOOM: f32 = 0.7;

/// How tall one of `node`'s rows is.
pub fn row_height(node: &StudioNode, row: &NodeRow) -> f32 {
    let base = if node.kind.is_hero() {
        AGENT_ROW_HEIGHT
    } else if node.compact {
        DENSE_ROW_HEIGHT
    } else {
        ROW_HEIGHT
    };
    if row.tall { 2.0 * base } else { base }
}

/// The height of `node`'s header.
pub fn header_height(node: &StudioNode) -> f32 {
    if node.kind.is_hero() {
        AGENT_HEADER_HEIGHT
    } else {
        HEADER_HEIGHT
    }
}

/// How big a card is.
pub fn node_size(node: &StudioNode) -> (f32, f32) {
    let w = if node.kind.is_hero() {
        AGENT_WIDTH
    } else {
        CARD_WIDTH
    };
    let rows: f32 = node.rows.iter().map(|r| row_height(node, r)).sum();
    let mut h = header_height(node) + rows + CARD_PADDING;
    if node.progress.is_some() {
        h += PROGRESS_HEIGHT;
    }
    if node.image.is_some() {
        h += IMAGE_HEIGHT;
    }
    if !node.buttons.is_empty() {
        h += BUTTONS_HEIGHT;
    }
    (w, h)
}

/// Where every card goes, by id: its top-left corner, in canvas units, with
/// the agent's centre at the origin.
///
/// Lanes by kind ([`NodeKind::column`]): spec and wireframes far left, task,
/// project and worktrees left, PRs, environments and resources right, CI,
/// loop and tests far right. In the agent's own lane what needs you is
/// stacked above it — most urgent nearest — and the other sessions below.
/// Every other lane is centred on the agent.
pub fn layout(graph: &StudioGraph) -> HashMap<String, (f32, f32)> {
    let mut lanes: std::collections::BTreeMap<i32, Vec<&StudioNode>> = Default::default();
    for node in &graph.nodes {
        lanes.entry(node.kind.column()).or_default().push(node);
    }
    // Inside a lane, by kind, then as assembled.
    for lane in lanes.values_mut() {
        lane.sort_by_key(|n| n.kind);
    }
    let width = |col: i32| -> f32 {
        lanes
            .get(&col)
            .map(|l| l.iter().map(|n| node_size(n).0).fold(0.0, f32::max))
            .unwrap_or(0.0)
    };
    // Lane centres, out from the agent's.
    let mut centre: HashMap<i32, f32> = HashMap::from([(0, 0.0)]);
    let (min, max) = (
        lanes.keys().next().copied().unwrap_or(0).min(0),
        lanes.keys().last().copied().unwrap_or(0).max(0),
    );
    let mut edge = width(0) / 2.0;
    for col in 1..=max {
        let w = width(col);
        if w == 0.0 {
            continue;
        }
        centre.insert(col, edge + GAP_X + w / 2.0);
        edge += GAP_X + w;
    }
    let mut edge = width(0) / 2.0;
    for col in (min..0).rev() {
        let w = width(col);
        if w == 0.0 {
            continue;
        }
        centre.insert(col, -(edge + GAP_X + w / 2.0));
        edge += GAP_X + w;
    }

    let mut out = HashMap::new();
    for (col, lane) in &lanes {
        let cx = centre[col];
        if *col == 0 {
            let agent_h = lane
                .iter()
                .find(|n| n.kind == NodeKind::Agent)
                .map(|n| node_size(n).1)
                .unwrap_or(0.0);
            let mut above = -agent_h / 2.0;
            let mut below = agent_h / 2.0;
            for node in lane {
                let (w, h) = node_size(node);
                let y = match node.kind {
                    NodeKind::Agent => -agent_h / 2.0,
                    NodeKind::Attention => {
                        above -= GAP_Y + h;
                        above
                    }
                    _ => {
                        let y = below + GAP_Y;
                        below = y + h;
                        y
                    }
                };
                out.insert(node.id.clone(), (cx - w / 2.0, y));
            }
        } else {
            let total: f32 = lane.iter().map(|n| node_size(n).1).sum::<f32>()
                + GAP_Y * (lane.len().saturating_sub(1)) as f32;
            let mut y = -total / 2.0;
            for node in lane {
                let (w, h) = node_size(node);
                out.insert(node.id.clone(), (cx - w / 2.0, y));
                y += h + GAP_Y;
            }
        }
    }
    out
}

/// The card's rectangle at `origin`.
pub fn node_rect(node: &StudioNode, origin: (f32, f32)) -> Rect {
    let (w, h) = node_size(node);
    Rect {
        x: origin.0,
        y: origin.1,
        w,
        h,
    }
}

/// The curve an edge follows between two cards: across, between facing
/// sides, when they sit in different lanes; up or down, between facing top
/// and bottom, when one is above the other.
pub fn studio_edge_curve(from: Rect, to: Rect) -> [(f32, f32); 4] {
    let stacked = to.x < from.right() && from.x < to.right();
    if !stacked {
        return crate::canvas::edge_curve(from, to);
    }
    let (fx, _) = from.center();
    let (tx, _) = to.center();
    let (start, end) = if to.y >= from.bottom() {
        ((fx, from.bottom()), (tx, to.y))
    } else {
        ((fx, from.y), (tx, to.bottom()))
    };
    let pull = ((end.1 - start.1).abs() / 2.0).max(24.0);
    let direction = if end.1 >= start.1 { 1.0 } else { -1.0 };
    [
        start,
        (start.0, start.1 + pull * direction),
        (end.0, end.1 - pull * direction),
        end,
    ]
}

// ─── Edges, lane headers, the first view ────────────────────────────────────

/// How far a lane's branches reach from its trunk to the cards.
pub const BRANCH_LENGTH: f32 = 30.0;

/// One stroke to draw, in canvas units.
#[derive(Clone, Debug, PartialEq)]
pub struct Route {
    pub curve: [(f32, f32); 4],
    pub kind: EdgeKind,
    pub tone: Tone,
    /// An arrowhead at the end: on what an edge points at, not on a trunk.
    pub arrow: bool,
}

fn line(from: (f32, f32), to: (f32, f32)) -> [(f32, f32); 4] {
    let at = |f: f32| (from.0 + (to.0 - from.0) * f, from.1 + (to.1 - from.1) * f);
    [from, at(1.0 / 3.0), at(2.0 / 3.0), to]
}

/// Where a branch meets a card: level with its title, so the branches into
/// a lane of cards of different heights stay parallel.
fn branch_y(rect: Rect) -> f32 {
    rect.y + (HEADER_HEIGHT / 2.0).min(rect.h / 2.0)
}

/// The strokes for `graph`'s edges with its cards at `at`.
///
/// Edges from one card into another lane are bundled when there are two or
/// more: one trunk from the card to a spine beside the lane, then a short
/// branch to each card, never N long curves. Edges to cards stacked below
/// their source run card to card down the stack. What needs you keeps its
/// own curve, so it stays distinct.
pub fn routes(graph: &StudioGraph, at: &HashMap<String, (f32, f32)>) -> Vec<Route> {
    let rect = |id: &str| {
        let node = graph.node(id)?;
        Some((node, node_rect(node, *at.get(id)?)))
    };
    let mut out = Vec::new();
    let mut groups: std::collections::BTreeMap<(String, i32), Vec<&StudioEdge>> =
        Default::default();
    let mut singles: Vec<&StudioEdge> = Vec::new();
    for e in &graph.edges {
        let Some((to, _)) = rect(&e.to) else { continue };
        if e.kind == EdgeKind::Attention {
            singles.push(e);
        } else {
            groups
                .entry((e.from.clone(), to.kind.column()))
                .or_default()
                .push(e);
        }
    }
    for ((from, _), edges) in groups {
        let Some((_, source)) = rect(&from) else {
            continue;
        };
        let mut targets: Vec<(&StudioEdge, Rect)> = edges
            .iter()
            .filter_map(|e| Some((*e, rect(&e.to)?.1)))
            .collect();
        if targets.len() < 2 {
            singles.extend(edges);
            continue;
        }
        let right = targets
            .iter()
            .all(|(_, t)| t.x >= source.right() + 2.0 * BRANCH_LENGTH);
        let left = targets
            .iter()
            .all(|(_, t)| t.right() + 2.0 * BRANCH_LENGTH <= source.x);
        let below = targets
            .iter()
            .all(|(_, t)| t.y >= source.bottom() && t.x < source.right() && source.x < t.right());
        if right || left {
            let spine_x = if right {
                targets.iter().map(|(_, t)| t.x).fold(f32::MAX, f32::min) - BRANCH_LENGTH
            } else {
                targets
                    .iter()
                    .map(|(_, t)| t.right())
                    .fold(f32::MIN, f32::max)
                    + BRANCH_LENGTH
            };
            let start = (
                if right { source.right() } else { source.x },
                source.center().1,
            );
            let ys: Vec<f32> = targets.iter().map(|(_, t)| branch_y(*t)).collect();
            let (top, bottom) = ys
                .iter()
                .fold((f32::MAX, f32::MIN), |(lo, hi), y| (lo.min(*y), hi.max(*y)));
            let join = start.1.clamp(top, bottom);
            let mid = (start.0 + spine_x) / 2.0;
            let kind = targets[0].0.kind;
            out.push(Route {
                curve: [start, (mid, start.1), (mid, join), (spine_x, join)],
                kind,
                tone: Tone::Muted,
                arrow: false,
            });
            out.push(Route {
                curve: line((spine_x, top), (spine_x, bottom)),
                kind,
                tone: Tone::Muted,
                arrow: false,
            });
            for ((e, t), y) in targets.iter().zip(ys) {
                let end = if right { t.x } else { t.right() };
                out.push(Route {
                    curve: line((spine_x, y), (end, y)),
                    kind: e.kind,
                    tone: e.tone,
                    arrow: true,
                });
            }
        } else if below {
            targets.sort_by(|a, b| a.1.y.total_cmp(&b.1.y));
            let mut previous = source;
            for (e, t) in targets {
                let x = previous.center().0;
                out.push(Route {
                    curve: line((x, previous.bottom()), (x, t.y)),
                    kind: e.kind,
                    tone: e.tone,
                    arrow: true,
                });
                previous = t;
            }
        } else {
            singles.extend(edges);
        }
    }
    for e in singles {
        let (Some((_, from)), Some((_, to))) = (rect(&e.from), rect(&e.to)) else {
            continue;
        };
        out.push(Route {
            curve: studio_edge_curve(from, to),
            kind: e.kind,
            tone: e.tone,
            arrow: true,
        });
    }
    out
}

/// A small muted heading over a lane of cards.
#[derive(Clone, Debug, PartialEq)]
pub struct LaneHeader {
    pub text: String,
    /// Its baseline's left end, in canvas units: just above the lane's top
    /// card.
    pub x: f32,
    pub y: f32,
    pub w: f32,
}

/// How far above its top card a lane's header sits.
pub const LANE_HEADER_OFFSET: f32 = 26.0;

/// A header over every lane but the agent's, naming the kinds in it.
pub fn lane_headers(graph: &StudioGraph, at: &HashMap<String, (f32, f32)>) -> Vec<LaneHeader> {
    let mut lanes: std::collections::BTreeMap<i32, Vec<(&StudioNode, Rect)>> = Default::default();
    for node in &graph.nodes {
        if let Some(origin) = at.get(&node.id) {
            lanes
                .entry(node.kind.column())
                .or_default()
                .push((node, node_rect(node, *origin)));
        }
    }
    lanes
        .into_iter()
        .filter(|(col, _)| *col != 0)
        .map(|(_, cards)| {
            let mut kinds: Vec<NodeKind> = cards.iter().map(|(n, _)| n.kind).collect();
            kinds.sort();
            kinds.dedup();
            let x = cards.iter().map(|(_, r)| r.x).fold(f32::MAX, f32::min);
            let right = cards
                .iter()
                .map(|(_, r)| r.right())
                .fold(f32::MIN, f32::max);
            let y = cards.iter().map(|(_, r)| r.y).fold(f32::MAX, f32::min);
            LaneHeader {
                text: kinds
                    .iter()
                    .map(|k| k.label())
                    .collect::<Vec<_>>()
                    .join(" · "),
                x,
                y: y - LANE_HEADER_OFFSET,
                w: right - x,
            }
        })
        .collect()
}

/// The view Fit gives: everything, when it fits at [`MIN_FIT_ZOOM`] or
/// closer; otherwise that zoom, centred on the agent and what needs you —
/// their top in sight when even they are taller than the window.
pub fn fit_view(
    graph: &StudioGraph,
    at: &HashMap<String, (f32, f32)>,
    size: (f32, f32),
) -> Option<View> {
    let rect = |n: &StudioNode| at.get(&n.id).map(|o| node_rect(n, *o));
    let content = crate::canvas::content_bounds(graph.nodes.iter().filter_map(rect))?;
    let all = View::fit(content, size);
    if all.zoom >= MIN_FIT_ZOOM {
        return Some(all);
    }
    let focus = crate::canvas::content_bounds(
        graph
            .nodes
            .iter()
            .filter(|n| n.kind.is_hero() || n.kind == NodeKind::Attention)
            .filter_map(rect),
    )
    .unwrap_or(content);
    // Room for the toolbar above and the legend below.
    const MARGIN: f32 = 64.0;
    let zoom = MIN_FIT_ZOOM;
    let (fx, fy) = focus.center();
    let y = if focus.h * zoom + 2.0 * MARGIN <= size.1 {
        size.1 / 2.0 - fy * zoom
    } else {
        MARGIN - focus.y * zoom
    };
    Some(View {
        x: size.0 / 2.0 - fx * zoom,
        y,
        zoom,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::api::{CiCheck, PrInfo, PrReadiness, VerificationEvidence, VerificationStep};
    use crate::spec_work::{SpecGroup, SpecLink};
    use crate::test_env::Link;

    fn agent(activity: AgentActivity) -> AgentFacts {
        AgentFacts {
            project_id: "s1".into(),
            name: "Fix export".into(),
            activity: Some(activity),
            agent: Some("claude".into()),
            model: Some("opus".into()),
            branch: Some("feat/export".into()),
            kind: "task".into(),
            ..Default::default()
        }
    }

    fn input(activity: AgentActivity) -> StudioInput {
        StudioInput {
            agent: agent(activity),
            ..Default::default()
        }
    }

    fn pr(number: u32, readiness: Option<PrReadiness>, ci: Option<CiCheckSummary>) -> SessionAsset {
        SessionAsset {
            kind: AgentAssetKind::PullRequest,
            title: "Export a board pack".into(),
            project: Some("web".into()),
            branch: Some("feat/export".into()),
            pr: Some(PrInfo {
                url: format!("https://github.com/o/r/pull/{number}"),
                state: PrState::Open,
                number,
                base: None,
                readiness,
                readiness_unavailable: false,
                merge_queue: None,
            }),
            ci,
            ..Default::default()
        }
    }

    fn spec(groups: Vec<SpecGroup>, own: Option<u32>) -> SpecFacts {
        SpecFacts {
            status: SpecChangeStatus {
                link: Some(SpecLink {
                    change: Some("add-export".into()),
                    verify_ticket: Some("ENG-9".into()),
                    ..Default::default()
                }),
                source: Some("/r/openspec/changes/add-export".into()),
                title: Some("Board export".into()),
                groups,
                ..Default::default()
            },
            tickets: Vec::new(),
            own_group: own,
            waiting_sessions: 0,
        }
    }

    fn group(n: u32, done: usize, total: usize) -> SpecGroup {
        SpecGroup {
            number: n,
            title: format!("Group {n}"),
            ticket: Some(format!("NAN-{n}")),
            done,
            total,
            ..Default::default()
        }
    }

    fn kinds(g: &StudioGraph) -> Vec<NodeKind> {
        g.nodes
            .iter()
            .filter(|n| !n.empty)
            .map(|n| n.kind)
            .collect()
    }

    fn has_edge(g: &StudioGraph, from: &str, to: &str) -> bool {
        g.edges.iter().any(|e| e.from == from && e.to == to)
    }

    #[test]
    fn a_bare_session_is_the_agent_and_says_what_would_appear_around_it() {
        let g = assemble(&input(AgentActivity::Working));
        assert_eq!(kinds(&g), [NodeKind::Agent]);
        let agent = g.node(AGENT).unwrap();
        assert_eq!(agent.status.as_deref(), Some("working"));
        assert_eq!(agent.tone, Tone::Live);
        assert_eq!(agent.rows[0].text, "Working on it");
        assert_eq!(agent.rows[1].text, "claude · opus");
        assert_eq!(agent.rows[2].text, "feat/export");
        let empties: Vec<NodeKind> = g.nodes.iter().filter(|n| n.empty).map(|n| n.kind).collect();
        for kind in [
            NodeKind::SubAgent,
            NodeKind::Task,
            NodeKind::Spec,
            NodeKind::PullRequest,
            NodeKind::Tests,
            NodeKind::TestEnv,
            NodeKind::Resource,
        ] {
            assert!(empties.contains(&kind), "no empty state for {kind:?}");
        }
        assert!(g.edges.is_empty(), "placeholders are not connected");
        assert!(g.filtered(&[], false).nodes.len() == 1);
    }

    #[test]
    fn every_related_entity_becomes_a_card_with_its_edge() {
        let mut i = input(AgentActivity::Working);
        i.project = Some(ProjectFacts {
            project_id: "p".into(),
            name: "web".into(),
            path: "/r/web".into(),
        });
        i.worktrees = vec![WorktreeFacts {
            project_id: "w1".into(),
            name: "web (export)".into(),
            repo: Some("web".into()),
            branch: Some("feat/export".into()),
            ..Default::default()
        }];
        i.tasks = vec![TaskFacts {
            key: "ENG-2".into(),
            title: "Export button".into(),
            url: Some("https://linear.app/x/ENG-2".into()),
            state: Some(TaskState::InProgress),
            labels: vec!["okena:agent".into()],
        }];
        i.spec = Some(spec(vec![group(1, 3, 3), group(2, 1, 4)], Some(2)));
        i.wireframes = wireframes_from_listing([
            ("login.png".to_string(), 10, 1),
            ("login.jsx".to_string(), 5, 1),
        ]);
        i.design_root = Some("/r/openspec/changes/add-export/design".into());
        i.assets = vec![pr(
            12,
            None,
            Some(CiCheckSummary {
                status: CiStatus::Pending,
                passed: 1,
                failed: 0,
                pending: 1,
                total: 2,
                checks: Vec::new(),
            }),
        )];
        i.runs = vec![VerificationRun {
            id: "r".into(),
            terminal_id: "t".into(),
            task: None,
            worktree: None,
            created_at: 1,
            finished_at: None,
            verdict: None,
            summary: None,
            steps: vec![VerificationStep {
                title: "exports".into(),
                proves: String::new(),
                state: VerificationStepState::Running,
                started_at: None,
                ended_at: None,
                reason: None,
                evidence: VerificationEvidence::default(),
            }],
        }];
        i.test_envs = vec![TestEnvRecord {
            checkout_id: "w1".into(),
            links: vec![Link {
                label: "web".into(),
                url: "http://devbox:41000".into(),
                ..Default::default()
            }],
            ..Default::default()
        }];
        i.related = vec![RelatedSession {
            project_id: "s2".into(),
            name: "Export endpoint".into(),
            key: Some("ENG-1".into()),
            activity: AgentActivity::Waiting,
            relation: Relation::SpecPeer,
            group: Some(1),
            status: None,
        }];
        let g = assemble(&i);

        assert!(has_edge(&g, AGENT, "project"));
        assert!(has_edge(&g, "project", "worktrees"));
        assert!(has_edge(&g, AGENT, "task:ENG-2"));
        assert!(has_edge(&g, "task:ENG-2", "spec"), "task → spec");
        assert!(has_edge(&g, "spec", "wireframe:change:add-export"));
        assert!(has_edge(&g, AGENT, "pr:1"));
        assert!(has_edge(&g, "pr:1", "checks:1"), "PR → CI");
        assert!(has_edge(&g, "pr:1", "tests"), "PR → tests");
        assert!(has_edge(&g, AGENT, "env:0"));
        assert!(has_edge(&g, AGENT, "session:s2"));

        let spec = g.node("spec").unwrap();
        assert_eq!(spec.progress, Some((4, 7)));
        let own: Vec<&NodeRow> = spec.rows.iter().filter(|r| r.highlight).collect();
        assert_eq!(own.len(), 1);
        assert!(own[0].text.starts_with("2."));
        let wireframe = g.node("wireframe:change:add-export").unwrap();
        assert_eq!(wireframe.image.as_deref(), Some("change:add-export/login"));
        assert_eq!(
            wireframe.action,
            Some(StudioAction::OpenWireframe(
                "change:add-export/login".into()
            ))
        );
        assert_eq!(wireframe.status.as_deref(), Some("draft"));
        let env = g.node("env:0").unwrap();
        assert_eq!(env.subtitle.as_deref(), Some("web (export)"));
        assert_eq!(
            env.action,
            Some(StudioAction::OpenUrl("http://devbox:41000".into()))
        );
        assert_eq!(g.node("tests").unwrap().status.as_deref(), Some("running"));
        assert!(g.attention().is_empty(), "nothing here needs anyone");
    }

    #[test]
    fn a_permission_prompt_is_an_approval_in_the_terminal_not_an_answer() {
        let g = assemble(&input(AgentActivity::NeedsInput));
        let asks = g.attention();
        assert_eq!(asks.len(), 1);
        assert_eq!(asks[0].title, "Waiting for your approval");
        assert!(
            !asks[0]
                .buttons
                .iter()
                .any(|(_, a)| *a == StudioAction::Answer)
        );
        // The card opens the terminal; a button doing the same is not drawn.
        assert_eq!(asks[0].action, Some(StudioAction::FocusSession("s1".into())));
        assert!(asks[0].buttons.is_empty());
        assert!(asks[0].rows.iter().any(|r| r.text.contains("approve it in the terminal")));
        assert!(has_edge(&g, AGENT, &asks[0].id));
    }

    #[test]
    fn no_card_has_a_button_that_does_what_clicking_the_card_does() {
        for activity in [AgentActivity::NeedsInput, AgentActivity::Working] {
            let g = assemble(&input(activity));
            for node in &g.nodes {
                if let Some(action) = &node.action {
                    assert!(
                        node.buttons.iter().all(|(_, b)| b != action),
                        "{} repeats its own click as a button",
                        node.id
                    );
                }
            }
        }
    }

    #[test]
    fn a_question_offers_an_answer_and_the_agents_suggestions() {
        let mut i = input(AgentActivity::NeedsInput);
        i.agent.question = Some("Which bucket?".into());
        i.agent.suggestions = vec![AgentSuggestion {
            label: "Use staging".into(),
            instruction: "Use the staging bucket.".into(),
        }];
        let g = assemble(&i);
        let ask = g.attention()[0];
        assert_eq!(ask.title, "Asks you a question");
        assert_eq!(ask.rows[0].text, "Which bucket?");
        assert_eq!(ask.buttons[0].1, StudioAction::Answer);
        assert_eq!(
            ask.buttons[1],
            (
                "Use staging".to_string(),
                StudioAction::Send("Use the staging bucket.".into())
            )
        );
    }

    #[test]
    fn attention_is_ordered_most_urgent_first_whatever_found_it_first() {
        let mut i = input(AgentActivity::ReadyForReview);
        i.assets = vec![pr(
            3,
            Some(PrReadiness {
                merge_state: MergeState::Conflicting,
                review_decision: None,
                unresolved_threads: 0,
                threads_truncated: false,
            }),
            None,
        )];
        i.related = vec![RelatedSession {
            project_id: "child".into(),
            name: "Sub".into(),
            key: None,
            activity: AgentActivity::Blocked,
            relation: Relation::Child,
            group: None,
            status: Some("no creds".into()),
        }];
        let g = assemble(&i);
        let urgencies: Vec<Urgency> = g.attention().iter().map(|n| n.attention.unwrap()).collect();
        assert_eq!(
            urgencies,
            [Urgency::Blocking, Urgency::Failing, Urgency::Review]
        );
        assert_eq!(g.attention()[0].title, "Sub blocked");
        assert!(has_edge(&g, "session:child", &g.attention()[0].id));
        assert_eq!(g.node("pr:1").unwrap().attention, Some(Urgency::Failing));
        assert_eq!(
            g.node("session:child").unwrap().attention,
            Some(Urgency::Blocking)
        );
    }

    #[test]
    fn a_pr_a_running_loop_works_on_is_not_asked_about() {
        let mut i = input(AgentActivity::Working);
        i.assets = vec![pr(
            3,
            Some(PrReadiness {
                merge_state: MergeState::Clean,
                review_decision: Some(ReviewDecision::ChangesRequested),
                unresolved_threads: 2,
                threads_truncated: false,
            }),
            None,
        )];
        i.looped = Some(AgentLoop {
            goal: crate::agent_loop::LoopGoal::Merged,
            phase: LoopPhase::CiAndReviews,
            nudges: 1,
            max_nudges: 5,
            waiting_on: Some("agent".into()),
            detail: None,
            pr_url: None,
            reviewer: None,
        });
        let g = assemble(&i);
        assert!(g.attention().is_empty());
        assert!(has_edge(&g, "pr:1", "loop"), "PR → loop");
        let pr = g.node("pr:1").unwrap();
        assert!(pr.rows.iter().any(|r| r.text == "changes requested"));
        assert!(pr.rows.iter().any(|r| r.text == "2 unresolved threads"));
    }

    #[test]
    fn the_changes_needs_you_reaches_the_studio() {
        let mut i = input(AgentActivity::Working);
        let mut s = spec(vec![group(1, 2, 2)], Some(1));
        s.tickets = vec![TicketFacts {
            key: "ENG-1".into(),
            state: TaskState::Done,
            labels: Vec::new(),
        }];
        i.spec = Some(s);
        let g = assemble(&i);
        let ask = g.attention()[0];
        assert_eq!(ask.attention, Some(Urgency::Review));
        assert!(ask.title.starts_with("Ready to test"), "{}", ask.title);
        assert!(has_edge(&g, "spec", &ask.id));
    }

    #[test]
    fn failing_checks_come_first_on_the_ci_card() {
        let check = |name: &str, status| CiCheck {
            name: name.into(),
            workflow: None,
            status,
            is_skipped: false,
            link: None,
            description: None,
            elapsed_ms: 0,
        };
        let node = checks_node(
            "c",
            &CiCheckSummary {
                status: CiStatus::Failure,
                passed: 1,
                failed: 1,
                pending: 0,
                total: 2,
                checks: vec![
                    check("lint", CiStatus::Success),
                    check("test", CiStatus::Failure),
                ],
            },
        );
        assert_eq!(node.rows[0].text, "test");
        assert_eq!(node.tone, Tone::Bad);
        assert_eq!(node.status.as_deref(), Some("1 failed"));
    }

    #[test]
    fn long_lists_say_how_many_more() {
        let mut i = input(AgentActivity::Working);
        i.spec = Some(spec((1..=12).map(|n| group(n, 0, 1)).collect(), None));
        let g = assemble(&i);
        let spec = g.node("spec").unwrap();
        assert_eq!(spec.rows[MAX_ROWS - 1].text, "+5 more");
    }

    #[test]
    fn wireframes_pair_an_image_with_its_component() {
        let w = wireframes_from_listing([
            ("settings.jsx".to_string(), 3, 0),
            ("login.png".to_string(), 10, 7),
            ("login.jsx".to_string(), 5, 1),
            ("notes.md".to_string(), 5, 1),
            (".DS_Store".to_string(), 5, 1),
            ("Board.PNG".to_string(), 9, 2),
        ]);
        let screens: Vec<&str> = w.iter().map(|w| w.screen.as_str()).collect();
        assert_eq!(screens, ["Board", "login", "settings"]);
        assert_eq!(w[1].png.as_deref(), Some("login.png"));
        assert_eq!(w[1].jsx.as_deref(), Some("login.jsx"));
        assert_eq!((w[1].size, w[1].modified_ms), (10, 7));
        assert_eq!(w[2].png, None);
    }

    #[test]
    fn the_model_comes_from_the_launch_args() {
        let args = |a: &[&str]| a.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        assert_eq!(
            model_from_args(&args(&["--model", "opus"])).as_deref(),
            Some("opus")
        );
        assert_eq!(
            model_from_args(&args(&["-p", "--model=sonnet"])).as_deref(),
            Some("sonnet")
        );
        assert_eq!(model_from_args(&args(&["--model"])), None);
        assert_eq!(model_from_args(&args(&["--resume", "x"])), None);
    }

    fn full_graph() -> StudioGraph {
        let mut i = input(AgentActivity::NeedsInput);
        i.agent.question = Some("Which?".into());
        i.tasks = vec![TaskFacts {
            key: "ENG-2".into(),
            title: "t".into(),
            url: None,
            state: None,
            labels: Vec::new(),
        }];
        i.spec = Some(spec(vec![group(1, 0, 2), group(2, 1, 1)], Some(1)));
        i.wireframes =
            wireframes_from_listing([("a.png".to_string(), 1, 1), ("b.png".to_string(), 1, 1)]);
        i.design_root = Some("/r/design".into());
        i.assets = vec![pr(1, None, None), pr(2, None, None)];
        i.related = (0..3)
            .map(|n| RelatedSession {
                project_id: format!("c{n}"),
                name: format!("child {n}"),
                key: None,
                activity: AgentActivity::Working,
                relation: Relation::Child,
                group: None,
                status: None,
            })
            .collect();
        assemble(&i)
    }

    #[test]
    fn the_layout_puts_the_agent_in_the_middle_and_never_overlaps() {
        let g = full_graph();
        let at = layout(&g);
        assert_eq!(at.len(), g.nodes.len());
        let rects: Vec<(String, Rect)> = g
            .nodes
            .iter()
            .map(|n| (n.id.clone(), node_rect(n, at[&n.id])))
            .collect();
        let agent = rects.iter().find(|(id, _)| id == AGENT).unwrap().1;
        let (cx, cy) = agent.center();
        assert!(cx.abs() < 0.01 && cy.abs() < 0.01, "{cx},{cy}");
        for (i, (a, ra)) in rects.iter().enumerate() {
            for (b, rb) in &rects[i + 1..] {
                assert!(!ra.overlaps(rb), "{a} overlaps {b}");
            }
        }
    }

    #[test]
    fn the_layout_reads_left_to_right_and_puts_what_needs_you_above() {
        let g = full_graph();
        let at = layout(&g);
        let x = |id: &str| at[id].0;
        let y = |id: &str| at[id].1;
        assert!(x("spec") < x("task:ENG-2"));
        assert!(x("task:ENG-2") < x(AGENT));
        assert!(x(AGENT) < x("pr:1"));
        assert!(x("pr:1") < x("empty:Tests"), "tests right of the PRs");
        let ask = &g.attention()[0].id;
        assert!(y(ask) < y(AGENT), "attention above the agent");
        assert!(y("session:c0") > y(AGENT), "sub-agents below");
        assert!(y("session:c0") < y("session:c1"));
        // The same graph lays out the same.
        assert_eq!(layout(&g), at);
    }

    #[test]
    fn the_most_urgent_ask_sits_nearest_the_agent() {
        let mut i = input(AgentActivity::NeedsInput);
        i.runs = vec![VerificationRun {
            id: "r".into(),
            terminal_id: "t".into(),
            task: None,
            worktree: None,
            created_at: 1,
            finished_at: Some(2),
            verdict: Some(VerificationVerdict::Failed),
            summary: None,
            steps: Vec::new(),
        }];
        let g = assemble(&i);
        let at = layout(&g);
        let asks = g.attention();
        assert_eq!(asks.len(), 2);
        assert_eq!(asks[0].attention, Some(Urgency::Blocking));
        assert!(
            at[&asks[0].id].1 > at[&asks[1].id].1,
            "blocking is lower, so nearer"
        );
    }

    fn registered(
        status: crate::wireframe::WireframeStatus,
        made_by: Option<&str>,
    ) -> crate::wireframe::WireframeRecord {
        crate::wireframe::WireframeRecord {
            id: "wf-1".into(),
            title: "Login".into(),
            status,
            revision: 2,
            screens: vec![crate::wireframe::WireframeScreen {
                name: "login".into(),
                image: Some("login.png".into()),
                source: Some("login.jsx".into()),
                ..Default::default()
            }],
            root: Some("/r/design".into()),
            made_by: made_by.map(str::to_string),
            ..Default::default()
        }
    }

    #[test]
    fn a_wireframe_in_review_is_a_card_that_needs_you() {
        use crate::wireframe::WireframeStatus;
        let mut i = input(AgentActivity::Working);
        i.related = vec![RelatedSession {
            project_id: "s9".into(),
            name: "Login #2".into(),
            key: None,
            activity: AgentActivity::Working,
            relation: Relation::Child,
            group: None,
            status: None,
        }];
        i.wireframe_records = vec![registered(WireframeStatus::InReview, Some("s9"))];
        let g = assemble(&i);
        let card = g.node("wireframe:wf-1").unwrap();
        assert_eq!(card.status.as_deref(), Some("in review"));
        assert_eq!(card.subtitle.as_deref(), Some("rev 2 · 1 screen"));
        assert_eq!(card.image.as_deref(), Some("wf-1/login"));
        let labels: Vec<&str> = card.buttons.iter().map(|(l, _)| l.as_str()).collect();
        assert_eq!(
            labels,
            [
                "Approve",
                "Request changes",
                "Open in OpenPencil",
                "Add to Linear"
            ]
        );
        assert_eq!(card.attention, Some(Urgency::Review));
        assert!(
            has_edge(&g, AGENT, "wireframe:wf-1"),
            "agent → wireframe without a spec"
        );
        assert!(
            has_edge(&g, "wireframe:wf-1", "session:s9"),
            "wireframe → the agent drawing it"
        );
        assert!(
            g.attention()
                .iter()
                .any(|n| n.title.starts_with("Wireframe to review: Login (rev 2)")),
            "it needs you"
        );

        i.wireframe_records = vec![registered(WireframeStatus::Approved, None)];
        let g = assemble(&i);
        let card = g.node("wireframe:wf-1").unwrap();
        assert!(card.attention.is_none());
        assert!(!card.buttons.iter().any(|(l, _)| l == "Approve"));
        assert!(g.attention().is_empty());
    }

    #[test]
    fn a_detected_ui_change_without_a_wireframe_suggests_one() {
        let mut i = input(AgentActivity::Working);
        i.wireframe_detection = crate::wireframe::Detection {
            needed: true,
            score: 3,
            reasons: vec!["labelled `frontend`".into()],
        };
        let g = assemble(&i);
        let card = g.node("wireframe:suggested").unwrap();
        assert!(!card.empty);
        assert_eq!(
            card.buttons[1].1,
            StudioAction::CreateWireframe(crate::wireframe::CreateMode::NewAgent)
        );
        i.wireframe_detection = Default::default();
        let g = assemble(&i);
        assert!(g.node("wireframe:suggested").is_none());
        let empty = g
            .nodes
            .iter()
            .find(|n| n.kind == NodeKind::Wireframe)
            .unwrap();
        assert!(
            empty.empty,
            "not detected: only the faded card, with its buttons"
        );
        assert_eq!(empty.buttons.len(), 2);
    }

    #[test]
    fn hiding_a_kind_takes_its_edges_with_it() {
        let g = full_graph();
        let f = g.filtered(&[NodeKind::Spec, NodeKind::Agent], true);
        assert!(f.node("spec").is_none());
        assert!(f.node(AGENT).is_some(), "the agent cannot be hidden");
        assert!(!f.edges.iter().any(|e| e.from == "spec" || e.to == "spec"));
        assert!(f.node("wireframe:change:add-export").is_some());
    }

    #[test]
    fn a_card_below_another_is_joined_top_to_bottom() {
        let top = Rect {
            x: 0.0,
            y: -200.0,
            w: 100.0,
            h: 50.0,
        };
        let agent = Rect {
            x: -10.0,
            y: 0.0,
            w: 120.0,
            h: 80.0,
        };
        let curve = studio_edge_curve(agent, top);
        assert_eq!(curve[0], (50.0, 0.0));
        assert_eq!(curve[3], (50.0, -150.0));
        let side = Rect {
            x: 400.0,
            y: 0.0,
            w: 100.0,
            h: 50.0,
        };
        assert_eq!(studio_edge_curve(agent, side)[0], (110.0, 40.0));
    }

    fn pr_in(number: u32, state: PrState, branch: &str) -> SessionAsset {
        let mut asset = pr(number, None, None);
        asset.title = format!("PR {number}");
        asset.branch = Some(branch.into());
        asset.pr.as_mut().unwrap().state = state;
        asset
    }

    fn branch(name: &str, state: Option<DetectedState>) -> SessionAsset {
        SessionAsset {
            kind: AgentAssetKind::Branch,
            title: name.into(),
            branch: Some(name.into()),
            state,
            ..Default::default()
        }
    }

    #[test]
    fn only_prs_still_in_play_get_a_card() {
        let current = Some("feat/export");
        let place = |a: &SessionAsset| pr_place(a, current);
        assert_eq!(place(&pr_in(1, PrState::Open, "old")), Some(PrPlace::Card));
        assert_eq!(place(&pr_in(2, PrState::Draft, "old")), Some(PrPlace::Card));
        assert_eq!(
            place(&pr_in(3, PrState::Merged, "old")),
            Some(PrPlace::Earlier)
        );
        assert_eq!(
            place(&pr_in(4, PrState::Closed, "old")),
            Some(PrPlace::Earlier)
        );
        // The current branch's PR, whatever its state.
        assert_eq!(
            place(&pr_in(5, PrState::Merged, "feat/export")),
            Some(PrPlace::Card)
        );
        assert_eq!(
            place(&pr_in(6, PrState::Closed, "feat/export")),
            Some(PrPlace::Card)
        );
        // A branch with no PR: on the agent when current, else earlier.
        assert_eq!(place(&branch("feat/export", None)), Some(PrPlace::OnAgent));
        assert_eq!(place(&branch("spike", None)), Some(PrPlace::Earlier));
        // Not a PR or branch at all: a resource.
        let doc = SessionAsset {
            kind: AgentAssetKind::Document,
            title: "notes".into(),
            ..Default::default()
        };
        assert_eq!(place(&doc), None);
        // A PR the branch poll found, no details read.
        let detected = SessionAsset {
            kind: AgentAssetKind::Branch,
            branch: Some("old".into()),
            state: Some(DetectedState::PullRequest {
                number: 7,
                state: PrState::Merged,
            }),
            ..Default::default()
        };
        assert_eq!(place(&detected), Some(PrPlace::Earlier));
        assert_eq!(
            pr_place(&pr_in(8, PrState::Merged, "x"), None),
            Some(PrPlace::Earlier)
        );
    }

    #[test]
    fn merged_and_closed_prs_fold_into_one_card_that_opens_into_a_list() {
        let mut i = input(AgentActivity::Working);
        i.assets = vec![
            pr_in(5008, PrState::Draft, "feat/export"),
            pr_in(5010, PrState::Open, "feat/other"),
        ];
        for n in 4700..4703 {
            i.assets.push(pr_in(n, PrState::Merged, "old"));
        }
        for n in 4600..4609 {
            i.assets.push(pr_in(n, PrState::Closed, "old"));
        }
        i.assets
            .push(branch("spike", Some(DetectedState::LocalOnly)));
        // The same PR twice: one line.
        i.assets.push(pr_in(4600, PrState::Closed, "old"));
        let g = assemble(&i);
        let cards: Vec<&str> = g
            .nodes
            .iter()
            .filter(|n| n.kind == NodeKind::PullRequest)
            .map(|n| n.id.as_str())
            .collect();
        assert_eq!(cards, ["pr:1", "pr:2", EARLIER]);
        let earlier = g.node(EARLIER).unwrap();
        assert_eq!(earlier.title, "Earlier PRs");
        assert_eq!(
            earlier.subtitle.as_deref(),
            Some("3 merged · 9 closed · 1 branch")
        );
        // Shut: one line to open it.
        assert_eq!(earlier.rows.len(), 1);
        assert_eq!(earlier.action, Some(StudioAction::Toggle(EARLIER.into())));
        assert!(has_edge(&g, AGENT, EARLIER));

        let open = g.clone().opened(&[EARLIER.to_string()]);
        let rows = &open.node(EARLIER).unwrap().rows;
        assert_eq!(
            rows.len(),
            3 + 9 + 1 + 1,
            "one line each, and one to shut it"
        );
        assert_eq!(rows[0].text, "#4702 PR 4702", "newest first");
        assert_eq!(rows[0].detail.as_deref(), Some("merged"));
        assert_eq!(rows[0].tone, Tone::Good);
        assert_eq!(
            rows[0].action,
            Some(StudioAction::OpenUrl(
                "https://github.com/o/r/pull/4702".into()
            ))
        );
        assert_eq!(rows[3].detail.as_deref(), Some("closed"));
        assert_eq!(rows[12].text, "spike");
        assert_eq!(rows[12].detail.as_deref(), Some("local"));
        assert!(node_size(open.node(EARLIER).unwrap()).1 > node_size(earlier).1);
    }

    #[test]
    fn the_current_branch_without_a_pr_is_a_line_on_the_agent() {
        let mut i = input(AgentActivity::Working);
        i.assets = vec![branch(
            "feat/export",
            Some(DetectedState::Pushed {
                unpushed: 2,
                ahead: Some(3),
                behind: None,
            }),
        )];
        let g = assemble(&i);
        assert!(
            g.nodes
                .iter()
                .all(|n| n.kind != NodeKind::PullRequest || n.empty)
        );
        let row = &g.node(AGENT).unwrap().rows[2];
        assert_eq!(row.text, "feat/export");
        assert_eq!(row.detail.as_deref(), Some("2 not pushed · no PR"));
    }

    #[test]
    fn empty_kinds_say_what_would_appear() {
        let g = assemble(&input(AgentActivity::Working));
        let empty = g.empty_kinds();
        assert!(
            empty
                .iter()
                .any(|(k, note)| *k == NodeKind::Tests && note.contains("verification"))
        );
        let mut i = input(AgentActivity::Working);
        i.assets = vec![pr(1, None, None)];
        let g = assemble(&i);
        assert!(
            !g.empty_kinds()
                .iter()
                .any(|(k, _)| *k == NodeKind::PullRequest)
        );
    }

    #[test]
    fn a_lane_of_cards_shares_one_trunk() {
        let mut i = input(AgentActivity::Working);
        i.assets = vec![
            pr_in(1, PrState::Open, "a"),
            pr_in(2, PrState::Open, "b"),
            pr_in(3, PrState::Merged, "c"),
        ];
        i.test_envs = vec![TestEnvRecord {
            checkout_id: "s1".into(),
            target: Target::Machine,
            source: Default::default(),
            state: EnvState::Running,
            backend: String::new(),
            links: Vec::new(),
            services: Vec::new(),
            detail: None,
            updated_at: 0,
        }];
        let g = assemble(&i).filtered(&[], false);
        let at = layout(&g);
        let routes = routes(&g, &at);
        // Four cards in the PR lane: one trunk, one spine, four branches.
        let trunks = routes.iter().filter(|r| !r.arrow).count();
        assert_eq!(trunks, 2);
        let branches: Vec<&Route> = routes.iter().filter(|r| r.arrow).collect();
        assert_eq!(branches.len(), 4);
        let agent = node_rect(g.node(AGENT).unwrap(), at[AGENT]);
        for b in branches {
            // Short: from the spine beside the lane, not from the agent.
            assert!((b.curve[3].0 - b.curve[0].0).abs() <= BRANCH_LENGTH + 0.1);
            assert!(b.curve[0].0 > agent.right());
        }
    }

    #[test]
    fn what_needs_you_keeps_its_own_curve() {
        let mut i = input(AgentActivity::NeedsInput);
        i.agent.question = Some("Which format?".into());
        let g = assemble(&i).filtered(&[], false);
        let at = layout(&g);
        let r = routes(&g, &at);
        assert_eq!(r.len(), 1);
        assert_eq!(r[0].kind, EdgeKind::Attention);
        assert!(r[0].arrow);
    }

    #[test]
    fn lanes_are_headed_by_what_is_in_them() {
        let g = full_graph().filtered(&[], false);
        let at = layout(&g);
        let headers = lane_headers(&g, &at);
        assert!(headers.iter().any(|h| h.text.starts_with("Pull requests")));
        assert!(headers.iter().all(|h| !h.text.contains("Agent")));
    }

    #[test]
    fn fit_never_goes_below_the_readable_zoom() {
        // Small: everything, as close as 100%.
        let g = assemble(&input(AgentActivity::Working)).filtered(&[], false);
        let at = layout(&g);
        let v = fit_view(&g, &at, (1600.0, 1000.0)).unwrap();
        assert!((v.zoom - 1.0).abs() < 1e-3);
        // Big: the readable zoom, centred on the agent and what needs you.
        let mut i = input(AgentActivity::NeedsInput);
        i.agent.question = Some("Which?".into());
        for n in 0..12 {
            i.assets.push(pr_in(n, PrState::Open, "x"));
        }
        let g = assemble(&i).filtered(&[], false);
        let at = layout(&g);
        let v = fit_view(&g, &at, (900.0, 700.0)).unwrap();
        assert!((v.zoom - MIN_FIT_ZOOM).abs() < 1e-3);
        let agent = v.rect_to_screen(node_rect(g.node(AGENT).unwrap(), at[AGENT]));
        assert!((agent.center().0 - 450.0).abs() < 1.0, "centred across");
        let ask = v.rect_to_screen(node_rect(g.attention()[0], at[&g.attention()[0].id]));
        assert!(ask.y >= 0.0, "what needs you is in sight");
    }
}
