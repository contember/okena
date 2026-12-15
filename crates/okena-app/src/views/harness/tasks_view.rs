//! Tasks view — assigned work from the task manager, and a worktree per task.
//!
//! Every call goes to the daemon, which owns the provider credential. The
//! client never holds a task-manager token and never talks to Linear directly.

use crate::keybindings::Cancel;
use crate::theme::{theme, with_alpha};
use crate::ui::tokens::{ui_text, ui_text_md, ui_text_ms, ui_text_sm};
use crate::views::components::island::{
    ISLAND_CLEARANCE, island_bar, island_button, island_count, island_menu, island_search_box,
};
use crate::views::components::{SimpleInput, SimpleInputState};
use gpui::prelude::*;
use gpui::*;
use gpui_component::{h_flex, v_flex};
use okena_core::api::ActionRequest;
use okena_core::tasks::{
    GroupAxis, Task, TaskAuthState, TaskAuthStatusResponse, TaskKind, TaskState,
};
use okena_ui::agent_launcher::Launch;
use okena_ui::resize_handle::ResizeHandle;
use okena_views_terminal::layout::split_pane::DragState;

use super::new_task_form::TaskHelper;
use super::task_filter::{
    FacetValue, LABELS_HEADING, Narrowing, STATUS_HEADING, collect_facets, status_name,
};
use super::HarnessPane;

/// Accent colour for a workflow-state category.
///
/// Keyed on the normalized category, not the provider's state name, so a team
/// that renames "In Progress" to "Cooking" still gets the right colour.
pub(super) fn state_color(state: TaskState, t: &crate::theme::ThemeColors) -> u32 {
    match state {
        TaskState::InProgress => t.success,
        TaskState::InReview => t.warning,
        TaskState::Todo => t.button_primary_bg,
        TaskState::Backlog | TaskState::Canceled | TaskState::Unknown => t.text_secondary,
        TaskState::Done => t.success,
    }
}

/// Order a lane's tasks depth-first so each subtree stays together, returning
/// the nesting depth alongside each task.
///
/// Depth-first matters: a one-level pass puts a feature under its epic but
/// leaves that feature's own stories stranded at the end of the list, which
/// reads as no hierarchy at all.
///
/// Parents keep their incoming order (already newest-activity-first). Anything
/// whose parent isn't in this lane becomes a root so it can never be dropped,
/// and a parent cycle cannot loop forever — each task is emitted at most once.
pub(super) fn order_by_hierarchy(
    tasks: Vec<Task>,
    collapsed: &std::collections::HashSet<String>,
) -> Vec<TaskRow> {
    order_rows(tasks, &Default::default(), collapsed)
}

/// [`order_by_hierarchy`], with the tasks in `context` marked as context rows:
/// ancestors shown only to hold the tree together.
pub(super) fn order_rows(
    tasks: Vec<Task>,
    context: &std::collections::HashSet<String>,
    collapsed: &std::collections::HashSet<String>,
) -> Vec<TaskRow> {
    use std::collections::{HashMap, HashSet};

    let present: HashSet<String> = tasks.iter().map(|t| t.id.external_id.clone()).collect();
    let mut children: HashMap<String, Vec<usize>> = HashMap::new();
    let mut roots: Vec<usize> = Vec::new();
    for (i, task) in tasks.iter().enumerate() {
        match task
            .parent_id
            .as_ref()
            .filter(|parent| present.contains(*parent))
        {
            Some(parent) => children.entry(parent.clone()).or_default().push(i),
            None => roots.push(i),
        }
    }

    let mut emitted = vec![false; tasks.len()];
    // (task, depth, index of the root of its subtree)
    let mut ordered: Vec<(usize, usize, usize)> = Vec::new();
    // Explicit stack, not recursion: a malformed parent chain from a provider
    // must not be able to blow the render thread's stack.
    let mut stack: Vec<(usize, usize, usize)> =
        roots.into_iter().rev().map(|i| (i, 0, i)).collect();
    while let Some((index, depth, root)) = stack.pop() {
        if emitted[index] {
            continue;
        }
        emitted[index] = true;
        ordered.push((index, depth, root));
        if collapsed.contains(&tasks[index].id.external_id) {
            // A collapsed parent still renders; its subtree is hidden. Mark the
            // whole subtree as accounted for — otherwise the unreachable sweep
            // below, which exists to rescue tasks caught in a parent cycle,
            // would re-emit every hidden descendant as a flat row.
            let mut hidden: Vec<usize> = children
                .get(&tasks[index].id.external_id)
                .cloned()
                .unwrap_or_default();
            while let Some(node) = hidden.pop() {
                if emitted[node] {
                    continue;
                }
                emitted[node] = true;
                if let Some(kids) = children.get(&tasks[node].id.external_id) {
                    hidden.extend(kids.iter().copied());
                }
            }
        } else if let Some(kids) = children.get(&tasks[index].id.external_id) {
            for kid in kids.iter().rev() {
                stack.push((*kid, depth + 1, root));
            }
        }
    }
    // A task inside a parent cycle is reachable from no root; show it flat
    // rather than silently losing it.
    for (i, done) in emitted.iter().enumerate() {
        if !done {
            ordered.push((i, 0, i));
        }
    }

    // Recorded before the tasks are consumed: the chevron must show on a
    // collapsed parent too, and by then its children are no longer walked.
    let has_children: Vec<bool> = (0..slots_len(&tasks))
        .map(|i| {
            children
                .get(&tasks[i].id.external_id)
                .is_some_and(|kids| !kids.is_empty())
        })
        .collect();

    let ids: Vec<String> = tasks.iter().map(|t| t.id.external_id.clone()).collect();

    let mut slots: Vec<Option<Task>> = tasks.into_iter().map(Some).collect();
    ordered
        .into_iter()
        .filter_map(|(i, depth, root)| {
            slots[i].take().map(|task| TaskRow {
                context: context.contains(&task.id.external_id),
                task,
                depth,
                family: ids[root].clone(),
                has_children: has_children[i],
            })
        })
        .collect()
}

/// Whether a selection outlives a refresh of the list: while its task is still
/// listed, or while it is the task opened from outside the list, which was
/// never in it to begin with.
pub(super) fn selection_survives(selected: &str, tasks: &[Task], opened: Option<&Task>) -> bool {
    tasks.iter().any(|t| t.id.external_id == selected)
        || opened.is_some_and(|t| t.id.external_id == selected)
}

fn slots_len(tasks: &[Task]) -> usize {
    tasks.len()
}

/// A task as it appears in a lane: its nesting depth and whether it can be
/// expanded.
pub(super) struct TaskRow {
    pub task: Task,
    pub depth: usize,
    pub has_children: bool,
    /// External id of the top of its subtree in this lane. Rows are coloured
    /// by it, so a sub-task carries its parent's colour.
    pub family: String,
    /// Shown only to hold the tree together: an ancestor of a task in this
    /// section that is not itself one of the section's tasks — not yours, not
    /// open, filtered out, or in the other section. Dimmed and uncounted.
    pub context: bool,
}

/// Colour for a breakdown level.
///
/// Defects are the one level that must stand out at a glance; the rest shade
/// from broad to narrow so the hierarchy reads without being loud.
fn kind_color(kind: TaskKind, t: &crate::theme::ThemeColors) -> u32 {
    match kind {
        TaskKind::Defect => t.error,
        TaskKind::Epic => t.button_primary_bg,
        TaskKind::Feature => t.success,
        TaskKind::Story => t.text_secondary,
        TaskKind::Task => t.text_muted,
    }
}

/// Projects linked to a task, and what to do about them.
#[derive(Clone, Debug, Default)]
pub(super) struct TaskLinks {
    pub signals: TaskSignals,
    /// Project to focus when opening the task's existing session. Prefers the
    /// agent session (which spans the repos) over any single worktree.
    pub open_target: Option<String>,
    /// The agent session itself, when one exists. Distinct from `open_target`,
    /// which falls back to a worktree: only a session has session facts —
    /// a reported status, produced assets, the checkouts it was handed.
    pub session: Option<String>,
    /// Sessions running a detected coding agent.
    pub agents_running: usize,
    /// Sessions breaking this task down, by project id.
    ///
    /// Kept apart from `session`, like `refines`, because they answer a
    /// different question: one is where the work is happening, the other is
    /// who is helping think about it. Counting a helper as work would move the
    /// task into "in progress" the moment you asked an agent for a breakdown.
    pub breakdowns: Vec<String>,
    /// Sessions refining what this task says, by project id. Apart from
    /// `breakdowns` so the launcher can say which is which.
    pub refines: Vec<String>,
    /// Every agent session doing the work, by project id. A task can have
    /// several: a second run on a branch of its own, or a fan-out.
    pub work_sessions: Vec<String>,
}

/// What okena knows about the sessions linked to one task.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) struct TaskSignals {
    /// A worktree or agent session exists for this task.
    pub linked: bool,
    /// One of those sessions is waiting for input.
    pub waiting: bool,
    /// One of those projects has an open pull request.
    pub open_pr: bool,
}

/// The branch a start should use, given whether the task already has one.
///
/// git refuses two worktrees on one branch, so the provider's own name is only
/// free the first time. A second run is suffixed rather than refused: running
/// a second agent on a task is a reasonable thing to want, and the first one
/// having taken the obvious name is not a reason to say no.
pub(super) fn next_branch(provider_branch: &str, taken: bool) -> String {
    if !taken || provider_branch.is_empty() {
        return provider_branch.to_string();
    }
    format!("{provider_branch}-2")
}

/// Each ticked task's branch, by key, leaving out any left blank: those keep
/// the provider's own name.
pub(super) fn branch_map(
    tasks: &[Task],
    names: &[String],
) -> std::collections::BTreeMap<String, String> {
    tasks
        .iter()
        .zip(names)
        .filter_map(|(task, name)| {
            let name = name.trim();
            (!name.is_empty()).then(|| (task.display_key.clone(), name.to_string()))
        })
        .collect()
}

/// What starting the ticked tasks will create, and where.
///
/// Never a branch name: several tasks have several, and naming the first read
/// as if only it were being started. `projects` is how many will be worked in,
/// when that is already known.
pub(super) fn selection_subtitle(
    strategy: SelectionStrategy,
    tasks: usize,
    projects: Option<usize>,
    place: &str,
) -> String {
    match (strategy, projects) {
        (SelectionStrategy::Coordinated, _) => {
            format!("The coordinator creates worktrees as it starts agents · {place}")
        }
        (_, Some(n)) => format!("{} worktrees · {place}", tasks * n),
        (_, None) => format!("A worktree per task · {place}"),
    }
}

/// Whether a task belongs in the Active section.
///
/// One question, asked of okena rather than of the provider: is an agent
/// running on this right now. It deliberately ignores the provider's workflow
/// state — that is what the status chip and the status filter are for now —
/// and ignores helper sessions, which are agents thinking *about* a task
/// rather than doing it. A breakdown you asked for must not make a task look
/// like work in flight.
pub(super) fn is_active(agents_running: usize) -> bool {
    agents_running > 0
}

/// Where a one-click "start work" works, or `None` to ask.
///
/// In order: the projects the last start used, so a run of tasks in the same
/// repos is one click each; the repo you were last focused in; the only repo
/// there is. Anything past that is a guess, and a wrong guess starts work in a
/// repo nobody chose — so it asks instead.
pub(super) fn pick_start_projects(
    last: &[String],
    focused: Option<&str>,
    candidates: &[String],
) -> Option<Vec<String>> {
    let still_there: Vec<String> = last
        .iter()
        .filter(|id| candidates.contains(id))
        .cloned()
        .collect();
    if !still_there.is_empty() {
        return Some(still_there);
    }
    if let Some(focused) = focused.filter(|id| candidates.iter().any(|c| c == id)) {
        return Some(vec![focused.to_string()]);
    }
    match candidates {
        [only] => Some(vec![only.clone()]),
        _ => None,
    }
}

/// Which set of values a row of facet chips belongs to.
///
/// Three kinds rather than "a group axis or not", because status is neither a
/// grouping the provider defines nor a free tag: it is the workflow state the
/// list used to be split by, and it toggles its own half of the filter.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum Facet {
    Group(GroupAxis),
    Label,
    Status,
}

impl Facet {
    /// Distinguishes one chip's element id from another's. Only has to be
    /// stable and unique per facet; it is never shown.
    fn slug(&self) -> &str {
        match self {
            Facet::Group(axis) => axis.wire_name(),
            Facet::Label => "label",
            Facet::Status => "status",
        }
    }
}

pub(super) use crate::views::launch_briefs::describe_brief_source;

/// How to put agents on a task that has sub-tasks.
///
/// A parent with children can be worked three ways, and which one is right is
/// a judgement about the work, not a setting: three stories that touch
/// different files and can each be tested alone want three agents; three that
/// only make sense together want one; and often nobody knows which until
/// somebody has read them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum StartStrategy {
    /// One agent on the parent, doing the whole thing. What okena has always
    /// done, and right whenever the children are steps rather than pieces.
    #[default]
    Single,
    /// One agent per sub-task, started now. Deterministic: okena fans out and
    /// nothing decides anything.
    PerSubtask,
    /// One agent on the parent, briefed to read the children and start as many
    /// sub-agents as the work actually splits into — which may be fewer than
    /// there are children.
    Coordinated,
}

impl StartStrategy {
    pub(super) const fn label(self) -> &'static str {
        match self {
            StartStrategy::Single => "One agent",
            StartStrategy::PerSubtask => "One per sub-task",
            StartStrategy::Coordinated => "Let the parent split it",
        }
    }

    /// What choosing it will actually do, given `children` sub-tasks.
    pub(super) fn hint(self, children: usize) -> String {
        match self {
            StartStrategy::Single => {
                "One session on this task. The sub-tasks are context, not separate work."
                    .to_string()
            }
            StartStrategy::PerSubtask => format!(
                "{children} sessions, one per sub-task, each on its own branch. \
                 Pick this when they can be built and tested apart."
            ),
            StartStrategy::Coordinated => {
                "One coordinating session on a branch of its own, told to read the \
                 sub-tasks and start sub-agents for whatever groups can be tested \
                 independently."
                    .to_string()
            }
        }
    }

    /// Read a strategy back from the label a launcher mode carries.
    pub(super) fn from_label(label: &str) -> Option<StartStrategy> {
        [
            StartStrategy::Single,
            StartStrategy::PerSubtask,
            StartStrategy::Coordinated,
        ]
        .into_iter()
        .find(|s| s.label() == label)
    }

    /// The strategies worth offering for a task with `children` sub-tasks.
    ///
    /// Nothing to split with no children, so the choice is not shown at all
    /// rather than shown with two options that do the same thing. One child is
    /// the same case: fanning out to a single agent, or asking one to decide
    /// how to divide one thing, are both just "one agent" with extra steps.
    pub(super) fn offered(children: usize) -> &'static [StartStrategy] {
        if children < 2 {
            &[]
        } else {
            &[
                StartStrategy::Single,
                StartStrategy::PerSubtask,
                StartStrategy::Coordinated,
            ]
        }
    }
}

/// What the task's one launcher is set to do.
///
/// Three agents can be put on a task — one doing it, one sharpening what it
/// says, one splitting it into sub-tasks — and they are one choice on one card
/// rather than three cards, each with a pill of its own. Each keeps its own
/// brief, its own purpose and its own agent and model choice.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub(crate) enum TaskAction {
    StartWork,
    Refine,
    BreakDown,
}

impl TaskAction {
    pub(super) const ALL: [TaskAction; 3] =
        [TaskAction::StartWork, TaskAction::Refine, TaskAction::BreakDown];

    /// Its id on the launcher, and part of the key its agent choice is kept
    /// under.
    pub(super) const fn id(self) -> &'static str {
        match self {
            TaskAction::StartWork => "work",
            TaskAction::Refine => "refine",
            TaskAction::BreakDown => "breakdown",
        }
    }

    /// Its name in the launcher's choice row.
    pub(super) const fn label(self) -> &'static str {
        match self {
            TaskAction::StartWork => "Start work",
            TaskAction::Refine => "Refine",
            TaskAction::BreakDown => "Break down",
        }
    }

    pub(super) fn from_id(id: &str) -> Option<TaskAction> {
        Self::ALL.into_iter().find(|a| a.id() == id)
    }

    /// What the launcher does when nobody has picked: start the work, unless
    /// it has already started — then a second run is a deliberate act, and
    /// sharpening what the task says is the likelier next step.
    pub(super) fn default_for(has_work: bool) -> TaskAction {
        if has_work {
            TaskAction::Refine
        } else {
            TaskAction::StartWork
        }
    }

    /// The helper it starts, for the two that are not the work itself.
    pub(super) fn helper(self) -> Option<TaskHelper> {
        match self {
            TaskAction::StartWork => None,
            TaskAction::Refine => Some(TaskHelper::Refine),
            TaskAction::BreakDown => Some(TaskHelper::BreakDown),
        }
    }

    /// The launcher's title once this is chosen.
    pub(super) fn title(self, has_work: bool, has_children: bool) -> &'static str {
        match self {
            TaskAction::StartWork if has_work => "Start another run",
            TaskAction::StartWork => "Start work",
            TaskAction::Refine => "Refine with agent",
            // Same agent, same tools: it lists what exists before adding, so
            // refining is breaking down again with the children already there.
            TaskAction::BreakDown if has_children => "Refine sub-tasks",
            TaskAction::BreakDown => "Break down with agent",
        }
    }

    /// The one line under the title saying what this will do. Start work's is
    /// built by the caller: it names the branch and where.
    pub(super) fn hint(self, has_children: bool) -> Option<&'static str> {
        match self {
            TaskAction::StartWork => None,
            TaskAction::Refine => {
                Some("Asks what it would otherwise guess, then rewrites the title and description")
            }
            TaskAction::BreakDown if has_children => {
                Some("Reads the sub-tasks there are, then adds or sharpens them")
            }
            TaskAction::BreakDown => Some("Files sub-tasks under this one"),
        }
    }
}

/// What a session linked to a task was started to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum SessionKind {
    Implementation,
    Refinement,
    BreakDown,
}

impl SessionKind {
    pub(super) const fn label(self) -> &'static str {
        match self {
            SessionKind::Implementation => "implementation",
            SessionKind::Refinement => "refinement",
            SessionKind::BreakDown => "break-down",
        }
    }
}

/// Every session on a task, in the order the launcher lists them: the work
/// first, then the helpers.
///
/// The work is every agent session on the task; with none, the worktree okena
/// would open instead, so a task worked in plain worktrees still shows where.
pub(super) fn listed_sessions(links: &TaskLinks) -> Vec<(String, SessionKind)> {
    let work: Vec<String> = if links.work_sessions.is_empty() {
        links.open_target.iter().cloned().collect()
    } else {
        links.work_sessions.clone()
    };
    work.into_iter()
        .map(|id| (id, SessionKind::Implementation))
        .chain(links.refines.iter().map(|id| (id.clone(), SessionKind::Refinement)))
        .chain(links.breakdowns.iter().map(|id| (id.clone(), SessionKind::BreakDown)))
        .collect()
}

/// How to put agents on several tasks ticked to start together.
///
/// The same three answers as for a parent's sub-tasks, asked of a set the user
/// put together instead: it may be one piece of work, several, or something
/// only reading the tasks will tell.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum SelectionStrategy {
    /// One agent on all of them, each task in worktrees of its own on its own
    /// branch.
    #[default]
    Single,
    /// One agent per task, each on its own branch.
    PerTask,
    /// One agent with no worktree, briefed to group the tasks and start an
    /// agent per group. It changes nothing itself, and each group's worktrees
    /// are created as it starts that group.
    Coordinated,
}

impl SelectionStrategy {
    /// Always all three: a set of two or more always has something to split.
    pub(super) const ALL: [SelectionStrategy; 3] = [
        SelectionStrategy::Single,
        SelectionStrategy::PerTask,
        SelectionStrategy::Coordinated,
    ];

    pub(super) const fn label(self) -> &'static str {
        match self {
            SelectionStrategy::Single => "One agent",
            SelectionStrategy::PerTask => "One per task",
            SelectionStrategy::Coordinated => "Let a coordinator split it",
        }
    }

    /// What choosing it will do with `count` tasks.
    pub(super) fn hint(self, count: usize) -> String {
        match self {
            SelectionStrategy::Single => format!(
                "One session working on all {count} tasks, each in a worktree of its \
                 own on its own branch."
            ),
            SelectionStrategy::PerTask => format!(
                "{count} sessions, one per task, each on its own branch. \
                 Pick this when they can be built and tested apart."
            ),
            SelectionStrategy::Coordinated => format!(
                "One coordinating session with no worktree of its own, told to read \
                 the {count} tasks and start an agent for each group that can be \
                 tested independently. Each group's worktrees are created as it \
                 starts them."
            ),
        }
    }

    /// Read a strategy back from the label a launcher mode carries.
    pub(super) fn from_label(label: &str) -> Option<SelectionStrategy> {
        Self::ALL.into_iter().find(|s| s.label() == label)
    }

    /// The template that briefs the agent this starts.
    pub(super) const fn template(self) -> &'static str {
        match self {
            SelectionStrategy::Coordinated => "tasks-coordinate",
            // One agent is told which of its worktrees belongs to which task.
            SelectionStrategy::Single => "tasks-start",
            SelectionStrategy::PerTask => "task-start",
        }
    }
}

/// How a task stands to one already ticked, when the two cannot go together.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Relation {
    /// The ticked task is its parent, at any depth.
    Parent,
    /// The ticked task is its sub-task, at any depth.
    SubTask,
}

/// The ticked task `task_id` cannot be ticked alongside, and how they relate.
///
/// A task and its own parent or sub-task would put the same work in front of
/// two agents, or one agent's work inside another's. `parent_of` is the
/// hierarchy okena knows; a cycle in it ends the walk rather than looping.
pub(super) fn blocking_relative<'a>(
    task_id: &str,
    ticked: impl IntoIterator<Item = &'a str>,
    parent_of: impl Fn(&str) -> Option<String>,
) -> Option<(&'a str, Relation)> {
    let ancestors = |from: &str| {
        let mut out: Vec<String> = Vec::new();
        let mut next = parent_of(from);
        while let Some(parent) = next {
            if parent == from || out.contains(&parent) {
                break;
            }
            next = parent_of(&parent);
            out.push(parent);
        }
        out
    };
    let mine = ancestors(task_id);
    ticked
        .into_iter()
        .filter(|t| *t != task_id)
        .find_map(|other| {
            if mine.iter().any(|a| a == other) {
                Some((other, Relation::Parent))
            } else if ancestors(other).iter().any(|a| a == task_id) {
                Some((other, Relation::SubTask))
            } else {
                None
            }
        })
}

/// Ticked ids in the order `list` shows them, so "the first" is the one on top.
///
/// Any the list does not show — filtered out since — follow, in a stable order
/// rather than the set's arbitrary one.
pub(super) fn in_list_order(
    list: &[String],
    ticked: &std::collections::HashSet<String>,
) -> Vec<String> {
    let mut out: Vec<String> = list
        .iter()
        .filter(|id| ticked.contains(*id))
        .cloned()
        .collect();
    let mut unseen: Vec<String> = ticked
        .iter()
        .filter(|id| !list.contains(*id))
        .cloned()
        .collect();
    unseen.sort();
    out.extend(unseen);
    out
}

/// How the list is ordered within each section.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TaskSort {
    /// The provider's own order — most recently updated first. The default,
    /// because it is the order the queue arrives in.
    #[default]
    Updated,
    /// By workflow state, furthest along first.
    Status,
}

impl TaskSort {
    pub(super) const fn label(self) -> &'static str {
        match self {
            TaskSort::Updated => "Updated",
            TaskSort::Status => "Status",
        }
    }

    /// The other one. Two options, so the control is a toggle rather than a
    /// menu costing a click to show two words.
    pub(super) const fn next(self) -> TaskSort {
        match self {
            TaskSort::Updated => TaskSort::Status,
            TaskSort::Status => TaskSort::Updated,
        }
    }
}

/// Apply `sort` to a section's tasks.
///
/// Stable, and `Updated` reorders nothing: the provider already returns its
/// queue newest-first, and re-sorting on the timestamp string would only risk
/// disagreeing with it. Sorting by status keeps that recency within each
/// status, for the same reason.
pub(super) fn sort_tasks(tasks: &mut [Task], sort: TaskSort) {
    match sort {
        TaskSort::Updated => {}
        TaskSort::Status => tasks.sort_by_key(|t| t.state.sort_rank()),
    }
}

/// Marker set whenever a task-manager credential is stored or cleared.
///
/// Its value means nothing; setting it is the signal. Settings is the only
/// place that connects, and a Tasks pane observing this reads auth again
/// instead of waiting to be reopened.
pub(crate) struct TaskAuthChanged;

impl Global for TaskAuthChanged {}

/// Tell every open Tasks view that a provider was connected or disconnected.
pub(crate) fn notify_task_auth_changed(cx: &mut App) {
    cx.set_global(TaskAuthChanged);
}

/// A provider's name before the daemon has reported its own.
pub(crate) fn provider_label(provider: &str) -> &str {
    match provider {
        "linear" => "Linear",
        super::AZURE_DEVOPS => "Azure DevOps",
        other => other,
    }
}

impl HarnessPane {
    // ─── Data ────────────────────────────────────────────────────────────────

    /// Point the view at another provider.
    ///
    /// Everything read from the old one goes — tasks, breakdowns, selection,
    /// filters — since none of it means anything to the new one, and a queue
    /// briefly mixing the two would be exactly what one-provider-at-a-time
    /// rules out.
    pub(super) fn switch_provider(&mut self, provider: String, cx: &mut Context<Self>) {
        self.tasks.provider_display_name = provider_label(&provider).to_string();
        self.tasks.provider = provider;
        self.tasks.connection = TaskAuthState::Unknown;
        self.tasks.tasks.clear();
        self.tasks.children.clear();
        self.tasks.children_loading = None;
        self.tasks.ancestors.clear();
        self.tasks.whole_projects.clear();
        self.tasks.project_issues.clear();
        self.tasks.member_groups.clear();
        // Any walk still running was for the old provider.
        self.tasks.ancestors_generation += 1;
        self.tasks.selected = None;
        self.tasks.opened = None;
        self.tasks.selected_project = None;
        self.tasks.projects = Default::default();
        self.tasks.checked.clear();
        self.tasks.filter = super::task_filter::TaskFilter::default();
        self.tasks
            .search
            .update(cx, |input, cx| input.set_value("", cx));
        self.tasks.new_task = None;
        self.tasks.new_task_open = false;
        self.tasks.start_form = None;
        self.refresh_auth(cx);
        cx.notify();
    }

    /// Which providers are connected. Local to the daemon — no network call.
    pub(super) fn refresh_auth(&mut self, cx: &mut Context<Self>) {
        let client = self.client.clone();
        let provider = self.tasks.provider.clone();

        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || {
                client
                    .post_action(ActionRequest::TasksAuthStatus)
                    .and_then(|v| v.ok_or_else(|| "Missing auth status".to_string()))
                    .and_then(|v| {
                        serde_json::from_value::<TaskAuthStatusResponse>(v)
                            .map_err(|e| format!("Invalid auth status: {e}"))
                    })
            })
            .await;

            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(status) => match status.provider(&this.tasks.provider) {
                            Some(entry) => {
                                this.tasks.provider_display_name = entry.display_name.clone();
                                this.tasks.connection = entry.auth.clone();
                                // Only fetch once a credential is known to
                                // exist — otherwise every open costs a
                                // guaranteed-failing round trip.
                                if entry.auth.is_connected() {
                                    this.refresh_tasks(cx);
                                }
                            }
                            None => {
                                this.report_error(
                                    format!("This daemon doesn't know `{provider}`"),
                                    cx,
                                );
                                this.tasks.connection = TaskAuthState::Disconnected;
                            }
                        },
                        Err(e) => {
                            this.report_error(e, cx);
                            this.tasks.connection = TaskAuthState::Disconnected;
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(super) fn refresh_tasks(&mut self, cx: &mut Context<Self>) {
        self.tasks.loading = true;
        cx.notify();
        // Beside the list, not after it: one provider request each, and
        // neither waits on the other.
        self.load_member_groups(cx);

        let client = self.client.clone();
        let provider = self.tasks.provider.clone();
        // The space's hard scope. Sent with the request so the daemon returns
        // only what the space may see — the filter bar below then narrows
        // inside a list that never held the rest.
        let scope = crate::settings::settings_entity(cx)
            .read(cx)
            .settings
            .active_space()
            .tasks
            .clone();

        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || {
                client
                    .post_action(ActionRequest::TasksList { provider, scope })
                    .and_then(|v| v.ok_or_else(|| "Missing task list".to_string()))
                    .and_then(|v| {
                        serde_json::from_value::<Vec<Task>>(v["tasks"].clone())
                            .map_err(|e| format!("Invalid task list: {e}"))
                    })
            })
            .await;

            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(tasks) => {
                            this.tasks.tasks = tasks;
                            crate::views::known_tasks::remember(&this.tasks.tasks, cx);
                            // Children may have been created since — by an
                            // agent through MCP, or by someone else entirely —
                            // so a refresh drops what was cached rather than
                            // showing a breakdown that is missing its newest
                            // half.
                            this.tasks.children.clear();
                            // Drop a selection whose task is gone — closed,
                            // reassigned, or filtered out by the provider.
                            // Leaving it would show detail for a task no
                            // longer in the list.
                            // A context row stays selectable while its
                            // ancestors are reloaded below.
                            if let Some(id) = this.tasks.selected.clone()
                                && !selection_survives(
                                    &id,
                                    &this.tasks.tasks,
                                    this.tasks.opened.as_ref(),
                                )
                                && !this.tasks.ancestors.contains_key(&id)
                            {
                                this.tasks.selected = None;
                            }
                            // And ticks: a task that left the list cannot be
                            // started from it.
                            let tasks = &this.tasks.tasks;
                            this.tasks
                                .checked
                                .retain(|id| tasks.iter().any(|t| &t.id.external_id == id));
                            // Same for the filter: a sprint that closed takes
                            // its tasks with it, and a selection nothing can
                            // satisfy reads as "you have no work" rather than
                            // "you are filtered to something that is gone".
                            this.tasks.filter.prune(&collect_facets(&this.tasks.tasks));
                            this.load_ancestors(cx);
                            for project in this.tasks.whole_projects.clone() {
                                this.load_project_issues(project, cx);
                            }
                            this.request_project_changes(cx);
                        }
                        Err(e) => {
                            // A rejected credential is the one failure with a
                            // specific fix, so flip to the rejected-key empty
                            // state rather than showing a bare error.
                            if e.contains("rejected the stored credential") {
                                this.tasks.connection = TaskAuthState::Expired;
                            }
                            this.report_error(e, cx);
                        }
                    }
                    this.tasks.loading = false;
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Load the open projects you lead or are a member of, so one with none
    /// of your tasks still has a heading. What was loaded stays on screen
    /// until the answer lands, and a failure keeps it: the list of your tasks
    /// is the part that has to be right.
    fn load_member_groups(&mut self, cx: &mut Context<Self>) {
        let client = self.client.clone();
        let provider = self.tasks.provider.clone();
        let scope = crate::settings::settings_entity(cx)
            .read(cx)
            .settings
            .active_space()
            .tasks
            .clone();
        cx.spawn(async move |this, cx| {
            let request = ActionRequest::TaskMemberGroups {
                provider: provider.clone(),
                scope,
            };
            let result = crate::blocking::unblock(move || {
                client
                    .post_action(request)
                    .and_then(|v| v.ok_or_else(|| "the answer had no projects".to_string()))
                    .and_then(|v| {
                        serde_json::from_value::<Vec<okena_core::tasks::MemberGroup>>(
                            v["groups"].clone(),
                        )
                        .map_err(|e| format!("unexpected projects: {e}"))
                    })
            })
            .await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    if this.tasks.provider != provider {
                        return;
                    }
                    match result {
                        Ok(groups) => {
                            this.tasks.member_groups = groups;
                            this.request_project_changes(cx);
                        }
                        // A daemon from before it: only the projects your
                        // tasks bring, as always.
                        Err(e) if crate::views::agent_session::is_older_daemon(&e) => {
                            this.tasks.member_groups.clear();
                        }
                        Err(e) => log::warn!("[tasks] could not load your projects: {e}"),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Load the ancestors of the listed tasks that your queue does not hold,
    /// so the list can nest every task under its parents.
    ///
    /// A level at a time, each in one `TaskGetMany`, off the render thread.
    /// The previous ancestors stay on screen until the walk lands, so a
    /// refresh does not flatten the tree for the length of a round trip.
    fn load_ancestors(&mut self, cx: &mut Context<Self>) {
        self.tasks.ancestors_generation += 1;
        let generation = self.tasks.ancestors_generation;
        let listed = self.tasks.tasks.clone();
        let client = self.client.clone();
        let provider = self.tasks.provider.clone();

        cx.spawn(async move |this, cx| {
            let label = provider.clone();
            let (found, error) = crate::blocking::unblock(move || {
                super::task_tree::walk_ancestors(&listed, |ids| {
                    client
                        .post_action(ActionRequest::TaskGetMany {
                            provider: provider.clone(),
                            task_external_ids: ids,
                        })
                        .and_then(|v| v.ok_or_else(|| "the answer had no tasks".to_string()))
                        .and_then(|v| {
                            serde_json::from_value::<Vec<Task>>(v["tasks"].clone())
                                .map_err(|e| format!("unexpected tasks: {e}"))
                        })
                })
            })
            .await;

            match error.as_deref() {
                None => {}
                // A daemon from before the batch: the list stays as flat as
                // it always was there, which is not worth a toast.
                Some(e) if crate::views::known_tasks::is_batch_unknown(e) => {
                    log::debug!("[tasks] the daemon cannot read tasks in bulk; parents not loaded")
                }
                Some(e) => log::warn!("[tasks] could not load the parents of {label} tasks: {e}"),
            }

            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    if this.tasks.ancestors_generation != generation {
                        return;
                    }
                    // Nothing loaded because the walk failed at once: what
                    // was on screen is a better tree than none.
                    if found.is_empty() && error.is_some() {
                        return;
                    }
                    crate::views::known_tasks::remember(&found, cx);
                    this.tasks.ancestors = found
                        .into_iter()
                        .map(|t| (t.id.external_id.clone(), t))
                        .collect();
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Show a project whole, or go back to your share of it.
    fn toggle_whole_project(&mut self, project_id: String, cx: &mut Context<Self>) {
        if self.tasks.whole_projects.remove(&project_id) {
            self.tasks.project_issues.remove(&project_id);
        } else {
            self.tasks.whole_projects.insert(project_id.clone());
            self.load_project_issues(project_id, cx);
        }
        cx.notify();
    }

    /// Load every open task in a project, whoever holds it. What was loaded
    /// before stays on screen until the answer lands.
    fn load_project_issues(&mut self, project_id: String, cx: &mut Context<Self>) {
        let client = self.client.clone();
        let provider = self.tasks.provider.clone();
        cx.spawn(async move |this, cx| {
            let request = ActionRequest::TaskGroupList {
                provider: provider.clone(),
                axis: GroupAxis::Project,
                group_id: project_id.clone(),
            };
            let result = crate::blocking::unblock(move || {
                client
                    .post_action(request)
                    .and_then(|v| v.ok_or_else(|| "the answer had no tasks".to_string()))
                    .and_then(|v| {
                        serde_json::from_value::<Vec<Task>>(v["tasks"].clone())
                            .map_err(|e| format!("unexpected tasks: {e}"))
                    })
            })
            .await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    // Turned off, or the provider switched, while it loaded.
                    if this.tasks.provider != provider
                        || !this.tasks.whole_projects.contains(&project_id)
                    {
                        return;
                    }
                    match result {
                        Ok(tasks) => {
                            crate::views::known_tasks::remember(&tasks, cx);
                            this.tasks.project_issues.insert(project_id, tasks);
                        }
                        Err(e) => {
                            // Nothing to show whole: say why, and do not leave
                            // the toggle claiming otherwise.
                            if !this.tasks.project_issues.contains_key(&project_id) {
                                this.tasks.whole_projects.remove(&project_id);
                            }
                            this.report_error(
                                format!("Could not load the project's tasks: {e}"),
                                cx,
                            );
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Open the "Start work" dialog for `task`.
    ///
    /// Pre-filled rather than blank: okena's branch name for the task
    /// (`<kind>/<key>-<title>`), and the projects a one-click
    /// start would have used. When those cannot be told, none are picked —
    /// guessing one would start work in a repo nobody chose.
    pub(super) fn open_start_form(&mut self, task: &Task, cx: &mut Context<Self>) {
        self.open_launch_form(task, super::LaunchFlow::Work, cx);
    }

    /// Open the launch dialog for one of a task's agents.
    ///
    /// The same dialog whichever agent it is, so the options sit in the same
    /// places. What differs is only what a flow genuinely needs: work wants a
    /// branch and a way to split, a breakdown wants neither.
    pub(super) fn open_launch_form(
        &mut self,
        task: &Task,
        flow: super::LaunchFlow,
        cx: &mut Context<Self>,
    ) {
        let coordinated = flow == super::LaunchFlow::Work
            && self.strategy_for(&task.id.external_id) == StartStrategy::Coordinated;
        let branch = self.launch_branch(task, coordinated, cx);
        let branch_input = cx.new(|cx| {
            SimpleInputState::new(cx)
                .placeholder("Branch / worktree name")
                .default_value(branch)
        });
        let pickers = self.form_pickers(cx);

        self.tasks.start_form = Some(super::StartWorkForm {
            task: task.clone(),
            flow,
            pickers,
            branch_input,
            brief_source: None,
            selection: Vec::new(),
            branch_inputs: Vec::new(),
        });
        cx.notify();
        self.load_brief_source(task, cx);
    }

    /// The template id that will brief the agent the dialog is configuring.
    fn launch_template(&self, form: &super::StartWorkForm) -> &'static str {
        match form.flow {
            super::LaunchFlow::BreakDown => TaskHelper::BreakDown.flow(),
            super::LaunchFlow::Refine => TaskHelper::Refine.flow(),
            super::LaunchFlow::Work if !form.selection.is_empty() => {
                self.tasks.selection_strategy.template()
            }
            super::LaunchFlow::Work => match self.strategy_for(&form.task.id.external_id) {
                StartStrategy::Coordinated => "task-coordinate",
                StartStrategy::Single | StartStrategy::PerSubtask => "task-start",
            },
        }
    }

    /// Ask the daemon which template the dialog's agent will be briefed from.
    ///
    /// Only the source, not the text: the dialog says where the instructions
    /// live so you know what to edit, and the body is rendered at start.
    fn load_brief_source(&mut self, task: &Task, cx: &mut Context<Self>) {
        let Some(form) = self.tasks.start_form.as_ref() else {
            return;
        };
        let flow = self.launch_template(form);
        let client = self.client.clone();
        let wanted = task.id.external_id.clone();
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || {
                client.post_action(ActionRequest::PromptRender {
                    flow: flow.to_string(),
                    vars: Default::default(),
                })
            })
            .await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    let Some(form) = this.tasks.start_form.as_mut() else {
                        return;
                    };
                    // The dialog may have moved on to another task meanwhile.
                    if form.task.id.external_id != wanted {
                        return;
                    }
                    form.brief_source = Some(match result {
                        Ok(Some(value)) => {
                            describe_brief_source(flow, value.get("source").unwrap_or(&value))
                        }
                        _ => format!("okena's built-in `{flow}` template"),
                    });
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Projects that can hold a task's worktrees: repos, not worktrees of
    /// them and not agent sessions.
    fn start_candidates(&self, cx: &App) -> Vec<String> {
        self.workspace
            .read(cx)
            .projects()
            .iter()
            .filter(|p| p.worktree_info.is_none() && !p.is_any_agent_session())
            .map(|p| p.id.clone())
            .collect()
    }

    /// Where a one-click start works, if okena can tell without asking.
    fn quick_start_projects(&self, cx: &App) -> Option<Vec<String>> {
        let ws = self.workspace.read(cx);
        let focused = self
            .focus_manager
            .read(cx)
            .focused_project_id()
            .and_then(|id| ws.project(id))
            .map(|p| match p.worktree_info.as_ref() {
                // Focus inside a worktree still says which repo you are in.
                Some(wi) => wi.parent_project_id.clone(),
                None => p.id.clone(),
            });
        pick_start_projects(
            &self.tasks.last_projects,
            focused.as_deref(),
            &self.start_candidates(cx),
        )
    }

    /// Projects and context for the launch dialog, preselected where a one-click
    /// start would go. Only the dialog picks them: the cards stay one click.
    fn form_pickers(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Entity<crate::views::components::launch_pickers::LaunchPickers> {
        use crate::views::components::launch_pickers::{LaunchPickers, LaunchPickersEvent};
        let (client, workspace) = (self.client.clone(), self.workspace.clone());
        // No hint of its own: the dialog words one from the flow and count.
        let pickers = cx.new(|cx| LaunchPickers::new("sw", client, workspace, "", cx));
        cx.subscribe(&pickers, |_: &mut Self, _, _: &LaunchPickersEvent, cx| {
            cx.notify()
        })
        .detach();
        let preselect = self.quick_start_projects(cx).unwrap_or_default();
        pickers.update(cx, |p, cx| p.set_project_ids(&preselect, cx));
        pickers
    }

    /// Start work on `task` with `agent_command` right away, or ask where when
    /// that cannot be told.
    pub(super) fn quick_start_work(
        &mut self,
        task: &Task,
        agent_command: String,
        model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(project_ids) = self.quick_start_projects(cx) else {
            // The dialog's own launcher says to pick a project, and offers
            // the agents once one is picked.
            self.open_start_form(task, cx);
            return;
        };
        match self.strategy_for(&task.id.external_id) {
            StartStrategy::Single => self.start_work(
                task,
                project_ids,
                None,
                agent_command,
                super::StartExtras {
                    model,
                    ..Default::default()
                },
                cx,
            ),
            StartStrategy::PerSubtask => {
                self.fan_out(task, project_ids, agent_command, model, Vec::new(), cx)
            }
            StartStrategy::Coordinated => {
                self.start_coordinator(task, project_ids, agent_command, model, Vec::new(), cx)
            }
        }
    }

    /// Begin the next queued start, if nothing is running.
    fn drain_starts(&mut self, cx: &mut Context<Self>) {
        if self.tasks.starting.is_some() || self.tasks.queued_starts.is_empty() {
            return;
        }
        let next = self.tasks.queued_starts.remove(0);
        self.start_work(
            &next.task,
            next.project_ids,
            next.branch,
            next.agent_command,
            next.extras,
            cx,
        );
    }

    /// One agent per sub-task, each on its own branch.    /// One agent per sub-task, each on its own branch.
    ///
    /// okena decides nothing here beyond "one each" — that is the point of
    /// offering it beside the coordinated option. Each child starts exactly as
    /// it would if you had opened it and pressed start yourself, so a failure
    /// on one is a failure on one.
    fn fan_out(
        &mut self,
        task: &Task,
        project_ids: Vec<String>,
        agent_command: String,
        model: Option<String>,
        context: Vec<okena_core::context::ContextRef>,
        cx: &mut Context<Self>,
    ) {
        let children = self.children_of(&task.id.external_id, cx);
        if children.is_empty() {
            self.report_error("No sub-tasks to fan out to.", cx);
            return;
        }
        let keys: Vec<String> = children.iter().map(|c| c.display_key.clone()).collect();
        for child in &children {
            // Each is told what the others are doing: they share a parent and
            // will meet in the same repos, and an agent that does not know
            // that goes looking for work already assigned.
            let siblings = keys
                .iter()
                .filter(|k| *k != &child.display_key)
                .cloned()
                .collect();
            self.start_work(
                child,
                project_ids.clone(),
                None,
                agent_command.clone(),
                super::StartExtras {
                    siblings,
                    context: context.clone(),
                    model: model.clone(),
                    ..Default::default()
                },
                cx,
            );
        }
    }

    /// One agent on the parent, briefed to split the work itself.
    ///
    /// It gets the parent's worktrees like any work session — it may well do
    /// some of the work — and the `task-coordinate` brief, which tells it how
    /// to group the children and to start them with `okena_start_work`.
    fn start_coordinator(
        &mut self,
        task: &Task,
        project_ids: Vec<String>,
        agent_command: String,
        model: Option<String>,
        context: Vec<okena_core::context::ContextRef>,
        cx: &mut Context<Self>,
    ) {
        // The daemon lists the sub-tasks and renders the `task-coordinate`
        // brief itself: the provider's list is the authority, and the words
        // are knowledge's, not this view's.
        self.start_work(
            task,
            project_ids,
            None,
            agent_command,
            super::StartExtras {
                coordinate: true,
                context,
                model,
                ..Default::default()
            },
            cx,
        );
    }

    // ─── Starting ticked tasks together ──────────────────────────────────────

    /// Ticked tasks in list order, leaving out any that can no longer start
    /// together — gone from the list, or picked up by an agent since.
    fn checked_tasks(&self, cx: &Context<Self>) -> Vec<Task> {
        if self.tasks.checked.is_empty() {
            return Vec::new();
        }
        // Active tasks cannot be ticked, so the order that matters is the
        // Tasks section's, as the list draws it.
        let (_, rest) = self.board(cx);
        let order: Vec<String> = order_by_hierarchy(rest, &Default::default())
            .into_iter()
            .map(|row| row.task.id.external_id)
            .collect();
        in_list_order(&order, &self.tasks.checked)
            .into_iter()
            .filter_map(|id| {
                self.tasks
                    .tasks
                    .iter()
                    .find(|t| t.id.external_id == id)
                    .cloned()
            })
            .filter(|t| !is_active(self.links_for(t, cx).agents_running))
            .collect()
    }

    /// Tick or untick a task. Never opens it: that is what clicking the row is.
    fn toggle_checked(&mut self, external_id: String, cx: &mut Context<Self>) {
        if !self.tasks.checked.remove(&external_id) {
            self.tasks.checked.insert(external_id);
        }
        cx.notify();
    }

    fn clear_checked(&mut self, cx: &mut Context<Self>) {
        self.tasks.checked.clear();
        cx.notify();
    }

    /// Why `task` cannot be ticked right now, worded for its checkbox, or
    /// `None` when it can.
    fn check_block(&self, task: &Task, active: bool) -> Option<String> {
        if active {
            return Some("An agent is already working on this task".to_string());
        }
        let parents: std::collections::HashMap<&str, &str> = self
            .tasks
            .tasks
            .iter()
            .chain(self.tasks.children.values().flatten())
            .filter_map(|t| Some((t.id.external_id.as_str(), t.parent_id.as_deref()?)))
            .collect();
        let (other, relation) = blocking_relative(
            &task.id.external_id,
            self.tasks.checked.iter().map(String::as_str),
            |id| parents.get(id).map(|p| p.to_string()),
        )?;
        let key = self
            .known_task(other)
            .map(|t| t.display_key)
            .unwrap_or_else(|| other.to_string());
        Some(match relation {
            Relation::Parent => format!("Its parent {key} is ticked; they can't start together"),
            Relation::SubTask => {
                format!("Its sub-task {key} is ticked; they can't start together")
            }
        })
    }

    /// The selection's split, as modes on its launcher.
    fn selection_modes(&self) -> Vec<okena_ui::agent_launcher::LaunchMode> {
        let current = self.tasks.selection_strategy;
        SelectionStrategy::ALL
            .iter()
            .map(|strategy| okena_ui::agent_launcher::LaunchMode {
                id: strategy.label().into(),
                label: strategy.label().into(),
                selected: *strategy == current,
            })
            .collect()
    }

    /// Start the ticked tasks with `agent_command` right away, or ask where
    /// when that cannot be told.
    fn quick_start_selection(
        &mut self,
        agent_command: String,
        model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let picked = self.checked_tasks(cx);
        if picked.is_empty() {
            return;
        }
        // Each task on its own branch; one an earlier run took gets the next
        // name, as a second start on it would.
        let names = self.selection_branches(&picked, cx);
        match self.quick_start_projects(cx) {
            Some(project_ids) => self.start_selection(
                &picked,
                project_ids,
                names,
                agent_command,
                model,
                Vec::new(),
                cx,
            ),
            None => self.open_selection_form(picked, cx),
        }
    }

    /// Open the launch dialog for the ticked tasks.
    fn open_selection_form(&mut self, picked: Vec<Task>, cx: &mut Context<Self>) {
        let Some(first) = picked.first().cloned() else {
            return;
        };
        let coordinated = self.tasks.selection_strategy == SelectionStrategy::Coordinated;
        let branch = self.launch_branch(&first, coordinated, cx);
        let branch_input = cx.new(|cx| {
            SimpleInputState::new(cx)
                .placeholder("Branch / worktree name")
                .default_value(branch)
        });
        let branch_inputs = self
            .selection_branches(&picked, cx)
            .into_iter()
            .map(|name| {
                cx.new(|cx| {
                    SimpleInputState::new(cx)
                        .placeholder("Branch / worktree name")
                        .default_value(name)
                })
            })
            .collect();
        let pickers = self.form_pickers(cx);
        self.tasks.start_form = Some(super::StartWorkForm {
            task: first.clone(),
            flow: super::LaunchFlow::Work,
            pickers,
            branch_input,
            brief_source: None,
            selection: picked,
            branch_inputs,
        });
        cx.notify();
        self.load_brief_source(&first, cx);
    }

    /// The branch each ticked task starts on: its own, or the next name when
    /// an earlier run already took it.
    fn selection_branches(&self, picked: &[Task], cx: &Context<Self>) -> Vec<String> {
        picked
            .iter()
            .map(|task| next_branch(&task.branch_name, self.links_for(task, cx).signals.linked))
            .collect()
    }

    /// The branch the dialog offers for starting `task`.
    ///
    /// A coordinator's is a branch of its own, so that none of the branches
    /// the agents it starts will need is taken. A second run cannot reuse the
    /// first's branch: git refuses two worktrees on one branch, so a name is
    /// only free the first time.
    fn launch_branch(&self, task: &Task, coordinated: bool, cx: &Context<Self>) -> String {
        let own = if coordinated {
            okena_core::tasks::coordinator_branch(&task.branch_name)
        } else {
            task.branch_name.clone()
        };
        next_branch(&own, self.links_for(task, cx).signals.linked)
    }

    /// Whether the open dialog would start a coordinator.
    fn form_coordinates(&self) -> bool {
        match self.tasks.start_form.as_ref() {
            Some(form) if form.flow != super::LaunchFlow::Work => false,
            Some(form) if !form.selection.is_empty() => {
                self.tasks.selection_strategy == SelectionStrategy::Coordinated
            }
            Some(form) => {
                self.strategy_for(&form.task.id.external_id) == StartStrategy::Coordinated
            }
            None => false,
        }
    }

    /// Put agents on tasks picked together, split as the selection says.
    ///
    /// Every agent works in `project_ids`: where is chosen once for the run.
    /// `names` is each task's branch, in `picked` order, and every task gets
    /// worktrees of its own on it; a blank one keeps the provider's own. A
    /// coordinator takes none — it has no worktree, and each group it starts
    /// gets its own. The ticks clear once the starts are asked for, and the
    /// tasks move to Active as their agents come up.
    #[allow(clippy::too_many_arguments)]
    fn start_selection(
        &mut self,
        picked: &[Task],
        project_ids: Vec<String>,
        names: Vec<String>,
        agent_command: String,
        model: Option<String>,
        context: Vec<okena_core::context::ContextRef>,
        cx: &mut Context<Self>,
    ) {
        let Some(first) = picked.first() else {
            return;
        };
        let keys: Vec<String> = picked.iter().map(|t| t.display_key.clone()).collect();
        let rest = keys[1..].to_vec();
        let branches = branch_map(picked, &names);
        let own = |task: &Task| branches.get(&task.display_key).cloned();
        match self.tasks.selection_strategy {
            // One agent, and a worktree per task on the branch named here.
            SelectionStrategy::Single => self.start_work(
                first,
                project_ids,
                own(first),
                agent_command,
                super::StartExtras {
                    also: rest,
                    branches: branches.clone(),
                    hand_picked: true,
                    context: context.clone(),
                    model: model.clone(),
                    ..Default::default()
                },
                cx,
            ),
            SelectionStrategy::PerTask => {
                for task in picked {
                    let siblings: Vec<String> = keys
                        .iter()
                        .filter(|k| **k != task.display_key)
                        .cloned()
                        .collect();
                    // Where the others work, so each agent's brief can say.
                    let sibling_branches = branches
                        .iter()
                        .filter(|(key, _)| siblings.contains(key))
                        .map(|(key, branch)| (key.clone(), branch.clone()))
                        .collect();
                    // Queued behind each other by `start_work`: git's index
                    // lock is the reason they go one at a time.
                    self.start_work(
                        task,
                        project_ids.clone(),
                        own(task),
                        agent_command.clone(),
                        super::StartExtras {
                            siblings,
                            branches: sibling_branches,
                            hand_picked: true,
                            context: context.clone(),
                            model: model.clone(),
                            ..Default::default()
                        },
                        cx,
                    );
                }
            }
            // The daemon reads every picked task and briefs the coordinator
            // with them; the words are knowledge's `tasks-coordinate`.
            SelectionStrategy::Coordinated => self.start_work(
                first,
                project_ids,
                None,
                agent_command,
                super::StartExtras {
                    coordinate: true,
                    also: rest,
                    hand_picked: true,
                    context: context.clone(),
                    model: model.clone(),
                    ..Default::default()
                },
                cx,
            ),
        }
        self.tasks.checked.clear();
        cx.notify();
    }

    /// Focus an existing session for a task and leave the harness view.
    pub(super) fn open_session(&mut self, project_id: String, cx: &mut Context<Self>) {
        crate::views::components::project_nav::focus_project(
            &self.workspace,
            &self.focus_manager,
            self.window_id,
            &project_id,
            cx,
        );
        cx.notify();
    }

    pub(super) fn close_start_form(&mut self, cx: &mut Context<Self>) {
        self.tasks.start_form = None;
        cx.notify();
    }

    /// Read the daemon's configured agent so launchers can mark it as the
    /// default.
    pub(super) fn refresh_default_agent(&mut self, cx: &mut Context<Self>) {
        let client = self.client.clone();
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || {
                client
                    .post_action(ActionRequest::GetSettings)
                    .and_then(|v| v.ok_or_else(|| "Missing settings".to_string()))
            })
            .await;

            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    if let Ok(v) = result {
                        this.tasks.default_agent = v
                            .get("harness")
                            .and_then(|h| h.get("agent_command"))
                            .and_then(|c| c.as_str())
                            .filter(|c| !c.trim().is_empty())
                            .map(str::to_string);
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Dispatch the configured run with `agent_command`.
    pub(super) fn confirm_start(
        &mut self,
        agent_command: String,
        model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = self.tasks.start_form.as_ref() else {
            return;
        };
        let task = form.task.clone();
        let (project_ids, context) = {
            let pickers = form.pickers.read(cx);
            (pickers.project_ids(cx), pickers.context_refs(cx))
        };
        match form.flow {
            super::LaunchFlow::BreakDown => {
                self.tasks.start_form = None;
                self.start_task_helper(
                    &task,
                    TaskHelper::BreakDown,
                    agent_command,
                    model,
                    project_ids,
                    context,
                    cx,
                );
            }
            super::LaunchFlow::Refine => {
                self.tasks.start_form = None;
                self.start_task_helper(
                    &task,
                    TaskHelper::Refine,
                    agent_command,
                    model,
                    project_ids,
                    context,
                    cx,
                );
            }
            super::LaunchFlow::Work => {
                if project_ids.is_empty() {
                    self.report_error("Pick at least one project to work in", cx);
                    return;
                }
                let branch = form.branch_input.read(cx).value().trim().to_string();
                let selection = form.selection.clone();
                // Each ticked task's branch, as the dialog last showed it.
                let names: Vec<String> = form
                    .branch_inputs
                    .iter()
                    .map(|input| input.read(cx).value().trim().to_string())
                    .collect();
                self.tasks.start_form = None;
                if !selection.is_empty() {
                    self.start_selection(
                        &selection,
                        project_ids,
                        names,
                        agent_command,
                        model,
                        context,
                        cx,
                    );
                    cx.notify();
                    return;
                }
                // The dialog honours the split exactly as the one-click start
                // does; configuring first must not quietly mean "one agent".
                match self.strategy_for(&task.id.external_id) {
                    StartStrategy::Single => self.start_work(
                        &task,
                        project_ids,
                        (!branch.is_empty()).then_some(branch),
                        agent_command,
                        super::StartExtras {
                            context,
                            model,
                            ..Default::default()
                        },
                        cx,
                    ),
                    StartStrategy::PerSubtask => {
                        self.fan_out(&task, project_ids, agent_command, model, context, cx)
                    }
                    StartStrategy::Coordinated => self.start_coordinator(
                        &task,
                        project_ids,
                        agent_command,
                        model,
                        context,
                        cx,
                    ),
                }
            }
        }
        cx.notify();
    }

    /// Create `task`'s worktrees in `project_ids` and start `agent_command` on
    /// them. An empty command creates the worktrees only; `branch` of `None`
    /// keeps the provider's branch name.
    fn start_work(
        &mut self,
        task: &Task,
        project_ids: Vec<String>,
        branch: Option<String>,
        agent_command: String,
        extras: super::StartExtras,
        cx: &mut Context<Self>,
    ) {
        if self.tasks.starting.is_some() {
            // Queued rather than dropped: a fan-out asks for several at once,
            // and git's index lock is the reason they go one at a time — not a
            // reason for the rest to vanish.
            self.tasks.queued_starts.push(super::QueuedStart {
                task: task.clone(),
                project_ids,
                branch,
                agent_command,
                extras,
            });
            cx.notify();
            return;
        }
        // One agent per task: a session this desktop shows (here or on a
        // connected machine) already working on it is offered instead.
        if extras.claim != okena_core::claims::StartClaim::Override
            && let Some((session, message)) = self.work_session_on(task, cx)
        {
            self.tasks.start_form = None;
            self.tasks.claim_refused = Some(super::ClaimRefused {
                start: super::QueuedStart {
                    task: task.clone(),
                    project_ids,
                    branch,
                    agent_command,
                    extras,
                },
                message,
                session: Some(session),
            });
            self.drain_starts(cx);
            cx.notify();
            return;
        }
        // Kept to send again as it was, should the daemon refuse it for its
        // claim and the person start anyway.
        let retry = super::QueuedStart {
            task: task.clone(),
            project_ids: project_ids.clone(),
            branch: branch.clone(),
            agent_command: agent_command.clone(),
            extras: extras.clone(),
        };
        self.tasks.last_projects = project_ids.clone();

        // The work runs where its projects are: this machine's daemon, or a
        // remote one such as a devbox. The ids go as that daemon knows them.
        let (client, project_ids) =
            match crate::views::host_route::route(&self.client, &project_ids, cx) {
                Ok(routed) => routed,
                Err(error) => {
                    crate::views::panels::toast::ToastManager::error(error, cx);
                    return;
                }
            };
        let external_id = task.id.external_id.clone();
        let display_key = task.display_key.clone();

        self.tasks.starting = Some(external_id.clone());
        // Deliberately no "starting…" toast: the button already says
        // "Starting…" while this runs, and a notification that something has
        // begun is noise when the outcome is seconds away.
        self.tasks.start_form = None;
        cx.notify();

        let provider = self.tasks.provider.clone();

        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || {
                client
                    .post_action(ActionRequest::TaskStartWork {
                        context: extras.context,
                        provider,
                        task_external_id: external_id,
                        project_ids,
                        agent_root: None,
                        branch,
                        // An empty string tells the daemon "no agent"
                        // explicitly, which is not the same as `None` (fall
                        // back to the configured default).
                        agent_command: Some(agent_command),
                        model: extras.model,
                        note: None,
                        coordinate: extras.coordinate,
                        also: extras.also,
                        siblings: extras.siblings,
                        branches: extras.branches,
                        hand_picked: extras.hand_picked,
                        // A person started this, not an agent.
                        started_by: None,
                        claim: extras.claim,
                        claim_note: None,
                    })
                    .and_then(|v| v.ok_or_else(|| "Missing start-work result".to_string()))
            })
            .await;

            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    this.tasks.starting = None;
                    // Whatever this one did, the next in the queue is now
                    // free to run: a failed start must not strand the rest of
                    // a fan-out behind it.
                    this.drain_starts(cx);
                    match result {
                        Ok(value) => {
                            // Several tasks have several branches, and a
                            // coordinator over picked tasks has none.
                            let branches = value
                                .get("branches")
                                .and_then(|v| v.as_array())
                                .map_or(0, |a| a.len());
                            let branch = match value.get("branch").and_then(|v| v.as_str()) {
                                _ if branches > 1 => format!("{branches} branches"),
                                Some(branch) => branch.to_string(),
                                None => "coordinator".to_string(),
                            };
                            let made = value
                                .get("created")
                                .and_then(|v| v.as_array())
                                .map(|a| a.len())
                                .unwrap_or(0);
                            let session = value
                                .get("agent_session")
                                .and_then(|v| v.get("root"))
                                .and_then(|v| v.as_str())
                                .map(|root| format!(", agent session in {root}"))
                                .unwrap_or_default();
                            this.report(
                                format!("{display_key} → {branch} · {made} worktree(s){session}"),
                                cx,
                            );
                            // Partial success is still a failure worth showing:
                            // dropping it silently would leave the user thinking
                            // every repo got a checkout.
                            let failures: Vec<String> = value
                                .get("failed")
                                .and_then(|v| v.as_array())
                                .map(|a| {
                                    a.iter()
                                        .filter_map(|f| {
                                            let name = f.get("project")?.as_str()?;
                                            let err = f.get("error")?.as_str()?;
                                            Some(format!("{name}: {err}"))
                                        })
                                        .collect()
                                })
                                .unwrap_or_default();
                            if !failures.is_empty() {
                                this.report_error(failures.join(" · "), cx);
                            }
                        }
                        // Claimed on another machine: say where, and offer to
                        // start anyway.
                        Err(e) if okena_core::claims::is_refusal(&e) => {
                            let message = e
                                .split_once(okena_core::claims::REFUSED)
                                .map(|(_, rest)| rest.to_string())
                                .unwrap_or(e);
                            this.tasks.claim_refused = Some(super::ClaimRefused {
                                start: retry,
                                message,
                                session: None,
                            });
                        }
                        Err(e) => this.report_error(e, cx),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// An open session doing the work on `task` that this desktop shows, and
    /// where it is, in words.
    fn work_session_on(&self, task: &Task, cx: &Context<Self>) -> Option<(String, String)> {
        let ws = self.workspace.read(cx);
        let busy = ws
            .projects()
            .iter()
            .find(|p| p.is_work_on(&task.id.external_id))?;
        let place = if busy.connection_id.is_some() {
            " on a connected machine"
        } else {
            ""
        };
        Some((
            busy.id.clone(),
            format!(
                "{} is being worked on{place}, by session `{}`",
                task.display_key, busy.name
            ),
        ))
    }

    /// "Start anyway": send the refused start again, overriding the claim.
    fn start_anyway(&mut self, cx: &mut Context<Self>) {
        let Some(refused) = self.tasks.claim_refused.take() else {
            return;
        };
        let mut start = refused.start;
        start.extras.claim = okena_core::claims::StartClaim::Override;
        self.start_work(
            &start.task,
            start.project_ids,
            start.branch,
            start.agent_command,
            start.extras,
            cx,
        );
    }

    /// The notice for a start refused for its task's claim.
    fn render_claim_refused(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let refused = self.tasks.claim_refused.as_ref()?;
        let t = theme(cx);
        let mut buttons = h_flex().gap(px(8.0)).justify_end().child(self.small_button(
            "claim-cancel",
            "Cancel",
            cx.listener(|this, _, _window, cx| {
                this.tasks.claim_refused = None;
                cx.notify();
            }),
            cx,
        ));
        if let Some(session) = refused.session.clone() {
            buttons = buttons.child(self.small_button(
                "claim-open",
                "Open session",
                cx.listener(move |this, _, _window, cx| {
                    this.tasks.claim_refused = None;
                    this.open_session(session.clone(), cx);
                }),
                cx,
            ));
        }
        buttons = buttons.child(self.primary_button(
            "claim-anyway",
            "Start anyway",
            cx.listener(|this, _, _window, cx| this.start_anyway(cx)),
            cx,
        ));
        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(with_alpha(0x000000, 0.45))
                .occlude()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    v_flex()
                        .w(px(480.0))
                        .gap(px(10.0))
                        .px(px(16.0))
                        .py(px(14.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(rgb(t.border))
                        .bg(rgb(t.bg_primary))
                        .child(
                            div()
                                .text_size(ui_text(14.0, cx))
                                .text_color(rgb(t.text_primary))
                                .child(format!(
                                    "{} is already being worked on",
                                    refused.start.task.display_key
                                )),
                        )
                        .child(
                            div()
                                .text_size(ui_text_sm(cx))
                                .text_color(rgb(t.text_secondary))
                                .child(refused.message.clone()),
                        )
                        .child(
                            div()
                                .text_size(ui_text_ms(cx))
                                .text_color(rgb(t.text_muted))
                                .child(
                                    "One agent works a task at a time. Start anyway only when \
                                     that work has stopped and its claim was left behind.",
                                ),
                        )
                        .child(buttons),
                )
                .into_any_element(),
        )
    }

    /// Collect okena's signals for one task from the projects linked to it.
    ///
    /// A task can have several linked projects (one worktree per repo, plus an
    /// agent session), so any blocked session marks the whole task blocked.
    fn links_for(&self, task: &Task, cx: &Context<Self>) -> TaskLinks {
        let ws = self.workspace.read(cx);
        let terminals = self.terminals.lock();
        let mut links = TaskLinks::default();

        for project in ws.projects() {
            // Linked as its own task or as one of the others it covers: a
            // session started on several tasks is work on each of them.
            if !project.works_on(&task.id.external_id) {
                continue;
            }
            // Only a project started on this very task holds its branch.
            let own = project
                .task_ref
                .as_ref()
                .is_some_and(|t| t.id.external_id == task.id.external_id);
            // A free-form session carries a task link so the task can list it,
            // but it is not work on the task: no worktrees, and it must not
            // move the task out of Todo.
            if project.is_custom_session() {
                // By the card that started it. A helper from before purposes
                // were stored reads as a breakdown, which is all it could be.
                match project.purpose() {
                    Some(okena_core::harness::AgentPurpose::Refine) => {
                        links.refines.push(project.id.clone())
                    }
                    _ => links.breakdowns.push(project.id.clone()),
                }
                continue;
            }

            links.signals.linked |= own;

            // The agent session spans every repo, so it is the better landing
            // place than an arbitrary one of the task's worktrees.
            if project.is_agent_session() {
                links.work_sessions.push(project.id.clone());
                links.session = Some(project.id.clone());
                links.open_target = Some(project.id.clone());
            } else if links.open_target.is_none() {
                links.open_target = Some(project.id.clone());
            }

            if ws
                .remote_snapshot(&project.id)
                .and_then(|s| s.git_status.as_ref())
                .and_then(|g| g.pr_info.as_ref())
                .is_some_and(|pr| pr.state == okena_core::api::PrState::Open)
            {
                links.signals.open_pr = true;
            }

            if let Some(layout) = project.layout.as_ref() {
                let mut has_agent = false;
                for id in layout.collect_terminal_ids() {
                    let Some(terminal) = terminals.get(&id) else {
                        continue;
                    };
                    // Same detection the Agents view uses, so the two never
                    // disagree about what is running.
                    let agent = project.terminal_agent(&id, terminal.title().as_deref());
                    has_agent |= agent.is_some();
                    // An agent is waiting when the daemon says so; a plain
                    // shell when its idle loop does.
                    let waiting = match agent {
                        Some(_) => ws
                            .agent_activity(&project.id, &id)
                            .is_some_and(|a| a.is_idle()),
                        None => terminal.is_waiting_for_input(),
                    };
                    if waiting {
                        links.signals.waiting = true;
                    }
                }
                if has_agent {
                    links.agents_running += 1;
                }
            }
        }
        links
    }

    /// Select a task and make sure its children are on the way.
    ///
    /// Every path into the detail pane goes through here, so a task reached by
    /// clicking its parent gets the same treatment as one clicked in the list.
    /// Select a task from outside the view: an agent panel's task card.
    ///
    /// The task is often not in the list — the list is the user's own open
    /// queue, and an agent's task may be a closed epic or somebody else's
    /// story — so one that is not already known is fetched on its own and
    /// kept as the opened task. Without that the view opened with nothing
    /// selected, which looked like the click had missed.
    pub(crate) fn open_task(
        &mut self,
        provider: String,
        external_id: String,
        cx: &mut Context<Self>,
    ) {
        if provider != self.tasks.provider {
            self.switch_provider(provider.clone(), cx);
        }
        self.select_task(external_id.clone(), cx);
        if self.known_task(&external_id).is_some() {
            return;
        }

        let client = self.client.clone();
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || {
                client
                    .post_action(ActionRequest::TaskGet {
                        provider,
                        task_external_id: external_id,
                    })
                    .and_then(|v| v.ok_or_else(|| "Missing task".to_string()))
                    .and_then(|v| {
                        serde_json::from_value::<Task>(v).map_err(|e| format!("Invalid task: {e}"))
                    })
            })
            .await;

            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    match result {
                        // Only if it is still the one selected: a row clicked
                        // while the fetch ran is the newer choice.
                        Ok(task) => {
                            if this.tasks.selected.as_deref() == Some(task.id.external_id.as_str())
                            {
                                this.tasks.opened = Some(task);
                            }
                        }
                        Err(e) => this.report_error(format!("Could not open the task: {e}"), cx),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    pub(super) fn select_task(&mut self, external_id: String, cx: &mut Context<Self>) {
        // The form and a task's detail share the one panel, so picking a row
        // hides the form. Only hides it: the draft comes back with New.
        self.tasks.new_task_open = false;
        self.tasks.selected_project = None;
        self.tasks.selected = Some(external_id.clone());
        self.fetch_children(external_id, cx);
        cx.notify();
    }

    /// Any task okena currently knows about, by provider id.
    ///
    /// Looks past the user's own queue into the fetched children: a sub-task
    /// assigned to somebody else is still one you can open from its parent,
    /// and refusing to show it would make the hierarchy a dead end.
    pub(super) fn known_task(&self, external_id: &str) -> Option<Task> {
        self.tasks
            .tasks
            .iter()
            .chain(self.tasks.children.values().flatten())
            .chain(self.tasks.ancestors.values())
            .chain(self.tasks.project_issues.values().flatten())
            .chain(self.tasks.opened.iter())
            .find(|t| t.id.external_id == external_id)
            .cloned()
    }

    /// The split choice, as modes on the work launcher.
    ///
    /// Inside the launcher rather than above it: these change what its buttons
    /// do, and a control that changes a button's meaning while sitting outside
    /// it is one people press by accident.
    ///
    /// Empty unless the task has enough sub-tasks for the question to mean
    /// anything, which is also how the launcher knows to draw no row.
    fn strategy_modes(
        &self,
        task: &Task,
        children: usize,
    ) -> Vec<okena_ui::agent_launcher::LaunchMode> {
        let current = self.strategy_for(&task.id.external_id);
        StartStrategy::offered(children)
            .iter()
            .map(|strategy| okena_ui::agent_launcher::LaunchMode {
                id: strategy.label().into(),
                label: strategy.label().into(),
                selected: *strategy == current,
            })
            .collect()
    }

    /// The chosen strategy for a task, or the default.
    fn strategy_for(&self, external_id: &str) -> StartStrategy {
        self.tasks
            .strategy
            .get(external_id)
            .copied()
            .unwrap_or_default()
    }

    /// A task's children: the ones fetched from the provider, plus any already    /// A task's children: the ones fetched from the provider, plus any already
    /// in your own queue.
    ///
    /// Both halves are needed and neither is enough. The fetch sees children
    /// assigned to other people, which your queue never will; your queue sees
    /// children the moment they load, which the fetch only does when it is
    /// asked again — and it is cached, so a breakdown filed after the fetch
    /// left the detail pane insisting the task had none while the list beside
    /// it showed three.
    ///
    /// Fetched order first, because that is the provider's own; anything only
    /// the queue knows about follows.
    fn children_of(&self, external_id: &str, cx: &Context<Self>) -> Vec<Task> {
        let _ = cx;
        let mut out: Vec<Task> = self
            .tasks
            .children
            .get(external_id)
            .cloned()
            .unwrap_or_default();
        for task in &self.tasks.tasks {
            if task.parent_id.as_deref() == Some(external_id)
                && !out.iter().any(|c| c.id == task.id)
            {
                out.push(task.clone());
            }
        }
        out
    }

    /// Read a task's sub-tasks, once.    /// Read a task's sub-tasks, once.
    fn fetch_children(&mut self, external_id: String, cx: &mut Context<Self>) {
        if self.tasks.children.contains_key(&external_id)
            || self.tasks.children_loading.as_deref() == Some(external_id.as_str())
        {
            return;
        }
        self.tasks.children_loading = Some(external_id.clone());

        let client = self.client.clone();
        let provider = self.tasks.provider.clone();
        let key = external_id.clone();
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || {
                client
                    .post_action(ActionRequest::TaskChildren {
                        provider,
                        task_external_id: external_id,
                    })
                    .and_then(|v| v.ok_or_else(|| "Missing sub-tasks".to_string()))
                    .map(|v| {
                        v.get("tasks")
                            .and_then(|t| serde_json::from_value::<Vec<Task>>(t.clone()).ok())
                            .unwrap_or_default()
                    })
            })
            .await;

            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    this.tasks.children_loading = None;
                    // Cache the empty answer too: a leaf task should not be
                    // asked about again every time it is selected.
                    let children = result.unwrap_or_default();
                    crate::views::known_tasks::remember(&children, cx);
                    this.tasks.children.insert(key, children);
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// A clickable row for a task in the hierarchy section.
    pub(super) fn render_related_task(&self, task: &Task, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let id = task.id.external_id.clone();
        let state_label = status_name(task).to_string();
        v_flex()
            .id(SharedString::from(format!(
                "related-{}",
                task.id.external_id
            )))
            .cursor_pointer()
            .w_full()
            .min_w_0()
            .gap(px(3.0))
            .px(px(8.0))
            .py(px(6.0))
            .rounded(px(4.0))
            .bg(rgb(t.bg_secondary))
            .hover(|s| s.bg(rgb(t.bg_hover)))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.0))
                    .flex_wrap()
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_secondary))
                            .child(task.display_key.clone()),
                    )
                    .child(self.chip(task.kind.label().to_string(), kind_color(task.kind, &t), cx))
                    .child(self.chip(state_label, state_color(task.state, &t), cx)),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .truncate()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_primary))
                    .child(task.title.clone()),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _window, cx| {
                    this.select_task(id.clone(), cx);
                }),
            )
            .into_any_element()
    }

    /// Split the loaded tasks into `(active, rest)`.
    ///
    /// A partition, not an overlap: a task with an agent on it appears in
    /// Active and nowhere else, so scrolling never shows the same row twice.
    fn board(&self, cx: &Context<Self>) -> (Vec<Task>, Vec<Task>) {
        let mut active = Vec::new();
        let mut rest = Vec::new();

        for task in self
            .tasks
            .tasks
            .iter()
            .filter(|t| self.tasks.filter.matches(t))
        {
            if is_active(self.links_for(task, cx).agents_running) {
                active.push(task.clone());
            } else {
                rest.push(task.clone());
            }
        }
        sort_tasks(&mut active, self.tasks.sort);
        sort_tasks(&mut rest, self.tasks.sort);
        (active, rest)
    }

    /// A collapsible section heading in the task list.
    fn render_section_header(
        &self,
        id: &'static str,
        label: &'static str,
        count: usize,
        accent: u32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let collapsed = self.tasks.sections_collapsed.contains(id);
        h_flex()
            .id(SharedString::from(format!("task-section-{id}")))
            .cursor_pointer()
            .w_full()
            .items_center()
            .gap(px(6.0))
            .px(px(12.0))
            .py(px(6.0))
            .bg(with_alpha(accent, 0.08))
            .border_b_1()
            .border_color(rgb(t.border))
            .hover(|s| s.bg(with_alpha(accent, 0.14)))
            .child(
                div()
                    .w(px(10.0))
                    .flex_shrink_0()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(accent))
                    .child(if collapsed { "›" } else { "⌄" }),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(ui_text(13.0, cx))
                    .text_color(rgb(accent))
                    .child(label),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(accent))
                    .child(format!("{count}")),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _window, cx| {
                    if !this.tasks.sections_collapsed.remove(id) {
                        this.tasks.sections_collapsed.insert(id.to_string());
                    }
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    /// A section's rows, under a heading per project when any task is in one
    /// and, inside a project that has them, per milestone.
    fn render_section_rows(
        &self,
        section: &'static str,
        rows: Vec<TaskRow>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        // Your projects get a heading under Tasks even with none of your
        // tasks in them; one already headed under Active is not repeated.
        let members: Vec<okena_core::tasks::MemberGroup> = if section == "tasks" {
            self.tasks
                .member_groups
                .iter()
                .filter(|g| self.tasks.filter.admits_group(g))
                .cloned()
                .collect()
        } else {
            Vec::new()
        };
        let elsewhere = if members.is_empty() {
            Default::default()
        } else {
            self.active_project_ids(cx)
        };
        let grouped = super::task_tree::by_project(rows);
        let grouped = if section == "tasks" {
            super::task_tree::with_member_projects(grouped, &members, &elsewhere)
        } else {
            grouped
        };
        let groups = match grouped {
            Ok(groups) => groups,
            Err(rows) => {
                return rows
                    .iter()
                    .map(|row| self.render_task_row(row, cx).into_any_element())
                    .collect();
            }
        };
        let mut out = Vec::new();
        for group in groups {
            // Per section: folding a project under Tasks must not hide what is
            // running in it under Active.
            let project_id = group.project.as_ref().map_or("", |p| p.id.as_str());
            let key = format!("project:{section}:{project_id}");
            let collapsed = self.tasks.sections_collapsed.contains(&key);
            out.push(self.render_project_header(key, &group, collapsed, cx));
            if collapsed {
                continue;
            }
            let headed = group.has_milestones();
            for part in &group.milestones {
                if headed {
                    let id = part.milestone.as_ref().map_or("", |m| m.id.as_str());
                    let key = format!("milestone:{section}:{project_id}:{id}");
                    let collapsed = self.tasks.sections_collapsed.contains(&key);
                    let name = part
                        .milestone
                        .as_ref()
                        .map_or_else(|| "No milestone".to_string(), |m| m.name.clone());
                    out.push(self.render_milestone_header(key, name, part.count, collapsed, cx));
                    if collapsed {
                        continue;
                    }
                }
                out.extend(
                    part.rows
                        .iter()
                        .map(|row| self.render_task_row(row, cx).into_any_element()),
                );
            }
        }
        out
    }

    /// Projects headed under Active: those of the running tasks, and of
    /// their ancestors shown with them.
    fn active_project_ids(&self, cx: &Context<Self>) -> std::collections::HashSet<String> {
        let (active, _) = self.board(cx);
        let mut ids = std::collections::HashSet::new();
        for task in active {
            let mut seen = std::collections::HashSet::new();
            let mut next = Some(task);
            while let Some(t) = next.take() {
                if !seen.insert(t.id.external_id.clone()) {
                    break;
                }
                if let Some(p) = t.group(&GroupAxis::Project) {
                    ids.insert(p.id.clone());
                }
                next = t.parent_id.as_deref().and_then(|id| self.known_task(id));
            }
        }
        ids
    }

    /// Fold or unfold a project or milestone heading.
    pub(super) fn toggle_list_heading(&mut self, key: &str, cx: &mut Context<Self>) {
        if !self.tasks.sections_collapsed.remove(key) {
            self.tasks.sections_collapsed.insert(key.to_string());
        }
        cx.notify();
    }

    /// A project's heading inside a section: its name, where the project
    /// stands, how many of its tasks are here, and the way to see the rest.
    fn render_project_header(
        &self,
        key: String,
        group: &super::task_tree::ProjectRows,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let project = group.project.as_ref();
        let name = project.map_or_else(|| "No project".to_string(), |p| p.name.clone());
        let dot: Hsla = match project {
            Some(p) => okena_ui::identity_color::identity_color(&p.name, 0.9),
            None => rgb(t.text_muted).into(),
        };
        let muted = |text: String| {
            div()
                .flex_shrink_0()
                .text_size(ui_text_ms(cx))
                .text_color(rgb(t.text_muted))
                .child(text)
        };
        // A small text button on the heading. It swallows the press, so
        // using it does not also fold the project.
        let button = |id: String, label: &'static str, on: bool| {
            div()
                .id(SharedString::from(id))
                .flex_shrink_0()
                .cursor_pointer()
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .text_size(ui_text_ms(cx))
                .text_color(rgb(if on { t.text_primary } else { t.text_muted }))
                .when(on, |d| d.bg(rgb(t.bg_selection)))
                .hover(|s| s.bg(rgb(t.bg_hover)))
                .child(label)
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        };

        let whole = project.is_some_and(|p| self.tasks.whole_projects.contains(&p.id));
        // How many of the project's open tasks are not yours, once loaded.
        let others = project
            .filter(|_| whole)
            .and_then(|p| self.tasks.project_issues.get(&p.id))
            .map(|all| {
                all.iter()
                    .filter(|t| {
                        !self
                            .tasks
                            .tasks
                            .iter()
                            .any(|m| m.id.external_id == t.id.external_id)
                    })
                    .count()
            });

        let toggle = key.clone();
        let fold_key = key.clone();
        let selected = project.is_some_and(|p| {
            self.tasks
                .selected_project
                .as_ref()
                .is_some_and(|s| s.id == p.id)
        });
        let spec_chip = project.and_then(|p| self.project_spec_chip(&key, p, cx));
        let select = project.cloned();
        h_flex()
            .id(SharedString::from(format!("task-{key}")))
            .cursor_pointer()
            .w_full()
            .items_center()
            .gap(px(6.0))
            .px(px(12.0))
            .py(px(5.0))
            .bg(rgb(if selected { t.bg_selection } else { t.bg_secondary }))
            .border_b_1()
            .border_color(rgb(t.border))
            .hover(|s| s.bg(rgb(t.bg_hover)))
            // The chevron folds; the rest of the heading selects the project.
            .child(
                div()
                    .id(SharedString::from(format!("task-{key}-fold")))
                    .w(px(14.0))
                    .flex_shrink_0()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .hover(|s| s.text_color(rgb(t.text_primary)))
                    .child(if collapsed { "›" } else { "⌄" })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _window, cx| {
                            cx.stop_propagation();
                            this.toggle_list_heading(&toggle, cx);
                        }),
                    ),
            )
            .child(div().size(px(7.0)).flex_shrink_0().rounded_full().bg(dot))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(ui_text(12.0, cx))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(if project.is_some() {
                        t.text_secondary
                    } else {
                        t.text_muted
                    }))
                    .child(name),
            )
            .children(
                project
                    .and_then(|p| p.status.clone())
                    .map(|status| muted(format!("· {status}"))),
            )
            .children(
                project
                    .and_then(|p| p.progress)
                    .map(|done| muted(format!("· {done}%"))),
            )
            .children(group.role.map(|role| {
                // "Yours": you lead it or are a member, as against a project
                // that is only here because a task of yours is.
                div()
                    .id(SharedString::from(format!("task-{key}-role")))
                    .flex_shrink_0()
                    .px(px(5.0))
                    .rounded(px(4.0))
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.term_blue))
                    .bg(with_alpha(t.term_blue, 0.12))
                    .child(role.label())
                    .tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(match role {
                            okena_core::tasks::GroupRole::Lead => "You lead this project",
                            okena_core::tasks::GroupRole::Member => "You are a member of this project",
                        })
                        .build(window, cx)
                    })
            }))
            .children(spec_chip)
            .child(div().flex_1())
            .children(project.map(|p| {
                let id = p.id.clone();
                button(
                    format!("task-{key}-whole"),
                    if whole { "Everyone's" } else { "Mine" },
                    whole,
                )
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(if whole {
                        "Showing every open task in this project. Click for yours only."
                    } else {
                        "Showing your tasks. Click for every open task in this project."
                    })
                    .build(window, cx)
                })
                .on_click(cx.listener(move |this, _, _window, cx| {
                    this.toggle_whole_project(id.clone(), cx);
                }))
            }))
            .children(project.and_then(|p| p.url.clone()).map(|url| {
                button(format!("task-{key}-open"), "↗", false)
                    .tooltip(|window, cx| gpui_component::tooltip::Tooltip::new("Open the project").build(window, cx))
                    .on_click(move |_, _, _| okena_core::process::open_url(&url))
            }))
            .child(muted(match others {
                Some(others) if others > 0 => format!("{} + {others}", group.count),
                _ => group.count.to_string(),
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _window, cx| match select.clone() {
                    Some(group) => this.select_project(group, cx),
                    // "No project" has nothing to show: it still folds.
                    None => this.toggle_list_heading(&fold_key, cx),
                }),
            )
            .into_any_element()
    }

    /// A milestone's heading inside a project: one step in, and quieter.
    fn render_milestone_header(
        &self,
        key: String,
        name: String,
        count: usize,
        collapsed: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let toggle = key.clone();
        h_flex()
            .id(SharedString::from(format!("task-{key}")))
            .cursor_pointer()
            .w_full()
            .items_center()
            .gap(px(6.0))
            .pl(px(28.0))
            .pr(px(12.0))
            .py(px(4.0))
            .border_b_1()
            .border_color(rgb(t.border))
            .hover(|s| s.bg(rgb(t.bg_hover)))
            .child(
                div()
                    .w(px(10.0))
                    .flex_shrink_0()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(if collapsed { "›" } else { "⌄" }),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child("◆"),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_secondary))
                    .child(name),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(count.to_string()),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _window, cx| this.toggle_list_heading(&toggle, cx)),
            )
            .into_any_element()
    }

    /// The Tasks island: the search box, the facets the loaded tasks offer,
    /// how the list is ordered, and — while anything narrows it — how much of
    /// it is showing.
    ///
    /// Everything the filter bar along the top of the list used to hold
    /// (QBL-436). The Filters button hides itself when the loaded tasks have
    /// nothing worth filtering by — a control that cannot change the list is
    /// worse than no control — and opens the filter menu above the bar.
    pub(super) fn render_tasks_island(&self, cx: &mut Context<Self>) -> AnyElement {
        let facets = collect_facets(&self.tasks.tasks);
        let has_facets = !facets.is_empty();
        let selected = self.tasks.filter.selected_count();
        // Search counts here where it does not count in the badge: "N of M"
        // and Clear are about the list, the badge about the facet panel.
        let filtering = !self.tasks.filter.is_empty();
        let (shown, total) = self.tasks_shown_of_total();

        let bar = island_bar("tasks-island", cx)
            .child(
                island_search_box("task-search", &self.tasks.search, cx).on_action(cx.listener(
                    |this, _: &Cancel, window, cx| this.cancel_island_search(window, cx),
                )),
            )
            .children(has_facets.then(|| self.island_filters_toggle(selected, cx)))
            .child(
                island_button("task-sort", format!("Sort: {}", self.tasks.sort.label()), cx)
                    .on_click(cx.listener(|this, _, _window, cx| {
                        this.tasks.sort = this.tasks.sort.next();
                        cx.notify();
                    })),
            )
            .children(filtering.then(|| island_count(shown, total, cx)))
            .children(filtering.then(|| {
                island_button("task-filter-clear", "Clear", cx).on_click(cx.listener(
                    |this, _, _window, cx| {
                        // Clearing is not also collapsing: you clear to pick
                        // something else.
                        this.tasks.filter.clear();
                        this.tasks
                            .search
                            .update(cx, |input, cx| input.set_value("", cx));
                        cx.notify();
                    },
                ))
            }))
            .child(self.island_close_button("tasks-island-close", cx));

        let menu = (self.island_menu_open && has_facets).then(|| {
            let mut panel = island_menu("task-facets", cx).w(px(560.0));
            for (axis, values) in &facets.axes {
                panel = panel.child(self.render_facet_group(
                    axis.label(),
                    values,
                    Facet::Group(axis.clone()),
                    cx,
                ));
            }
            // Status first among the non-group facets: it is the one the
            // list used to be split by, so it is the one people reach for.
            if !facets.statuses.is_empty() {
                panel = panel.child(self.render_facet_group(
                    STATUS_HEADING,
                    &facets.statuses,
                    Facet::Status,
                    cx,
                ));
            }
            if !facets.labels.is_empty() {
                panel = panel.child(self.render_facet_group(
                    LABELS_HEADING,
                    &facets.labels,
                    Facet::Label,
                    cx,
                ));
            }
            panel.into_any_element()
        });

        self.island_with_menu(menu, bar, cx)
    }

    /// How many of the loaded tasks the filter lets through, and how many
    /// there are — so the effect of a filter is legible without counting rows.
    pub(super) fn tasks_shown_of_total(&self) -> (usize, usize) {
        let shown = self
            .tasks
            .tasks
            .iter()
            .filter(|task| self.tasks.filter.matches(task))
            .count();
        (shown, self.tasks.tasks.len())
    }

    /// One heading and its values as togglable chips.
    ///
    /// Chips rather than a dropdown per axis: what is selected is the thing
    /// you most need to see while filtering, and a popover hides exactly that
    /// behind the control you just used.
    ///
    /// `facet` says which set the values belong to, and so which half of the
    /// filter a click toggles.
    fn render_facet_group(
        &self,
        heading: &str,
        values: &[FacetValue],
        facet: Facet,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let mut row = h_flex().gap(px(4.0)).flex_wrap();
        for value in values {
            let on = match &facet {
                Facet::Group(a) => self.tasks.filter.group_selected(a, &value.id),
                Facet::Label => self.tasks.filter.label_selected(&value.id),
                Facet::Status => self.tasks.filter.status_selected(&value.id),
            };
            let facet_for_click = facet.clone();
            let id = value.id.clone();
            row = row.child(
                h_flex()
                    .id(SharedString::from(format!(
                        "facet-{}-{}",
                        facet.slug(),
                        value.id
                    )))
                    .cursor_pointer()
                    .items_center()
                    .gap(px(4.0))
                    .px(px(7.0))
                    .py(px(2.0))
                    .rounded(px(3.0))
                    .border_1()
                    .text_size(ui_text_ms(cx))
                    .map(|el| {
                        if on {
                            el.bg(with_alpha(t.button_primary_bg, 0.22))
                                .border_color(rgb(t.border_active))
                                .text_color(rgb(t.text_primary))
                        } else {
                            el.border_color(rgb(t.border))
                                .text_color(rgb(t.text_secondary))
                                .hover(|s| s.bg(rgb(t.bg_hover)))
                        }
                    })
                    .child(value.name.clone())
                    .child(
                        div()
                            .text_size(ui_text_sm(cx))
                            .text_color(rgb(t.text_muted))
                            .child(format!("{}", value.count)),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _window, cx| {
                            match facet_for_click.clone() {
                                Facet::Group(a) => this.tasks.filter.toggle_group(a, &id),
                                Facet::Label => this.tasks.filter.toggle_label(&id),
                                Facet::Status => this.tasks.filter.toggle_status(&id),
                            }
                            cx.notify();
                        }),
                    ),
            );
        }
        v_flex()
            .w_full()
            .gap(px(4.0))
            .child(
                div()
                    .text_size(ui_text_sm(cx))
                    .text_color(rgb(t.text_muted))
                    .child(heading.to_uppercase()),
            )
            .child(row)
            .into_any_element()
    }

    /// The task list: what has an agent on it, then everything else.
    ///
    /// Split by whether okena is running something rather than by the
    /// provider's workflow state — which the list now carries as a chip you
    /// can filter and sort on, where one task has one answer rather than
    /// being scattered across headings. Active sits on top because it is what
    /// is happening now.
    fn render_task_list(
        &self,
        active: Vec<Task>,
        rest: Vec<Task>,
        share: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        // Everything a section can borrow a context row from: the rest of your
        // queue, whatever section or filter it is in, and the ancestors loaded
        // for it.
        let loaded: std::collections::HashMap<&str, &Task> = self
            .tasks
            .tasks
            .iter()
            .chain(self.tasks.ancestors.values())
            .chain(self.tasks.project_issues.values().flatten())
            .map(|t| (t.id.external_id.as_str(), t))
            .collect();
        let lookup = |id: &str| loaded.get(id).copied();
        // The rest of every project shown whole: what is in it and not in
        // your queue, narrowed like everything else. It lands under Tasks —
        // nothing of yours is running on it.
        let mine: std::collections::HashSet<&str> = self
            .tasks
            .tasks
            .iter()
            .map(|t| t.id.external_id.as_str())
            .collect();
        let others: Vec<Task> = self
            .tasks
            .whole_projects
            .iter()
            .filter_map(|id| self.tasks.project_issues.get(id))
            .flatten()
            .filter(|t| !mine.contains(t.id.external_id.as_str()) && self.tasks.filter.matches(t))
            .cloned()
            .collect();

        let mut body = v_flex()
            .id("tasks-list")
            .flex_1()
            .min_h_0()
            // So the last rows scroll clear of the island floating over them.
            .pb(px(ISLAND_CLEARANCE))
            .overflow_y_scroll();

        // Above both sections: a draft is not a task yet, so it belongs in
        // neither, and it is the thing you most recently asked for.
        for id in self.task_draft_ids(cx) {
            body = body.child(self.render_draft_row(&id, cx));
        }

        body = body.child(self.render_section_header(
            "active",
            "Active tasks",
            active.len(),
            t.success,
            cx,
        ));
        if !self.tasks.sections_collapsed.contains("active") {
            if active.is_empty() {
                body = body.child(self.list_note(
                    match self.tasks.filter.narrowing() {
                        Narrowing::Nothing => "No agent is running on anything.",
                        Narrowing::Facets => "Nothing active matches these filters.",
                        Narrowing::Search => "Nothing active matches this search.",
                        Narrowing::Both => "Nothing active matches this search and these filters.",
                    },
                    cx,
                ));
            }
            let rows = super::task_tree::section_rows(active, Vec::new(), lookup, &self.tasks.collapsed);
            body = body.children(self.render_section_rows("active", rows, cx));
        }

        body = body.child(self.render_section_header(
            "tasks",
            "Tasks",
            rest.len(),
            t.text_secondary,
            cx,
        ));
        if !self.tasks.sections_collapsed.contains("tasks") {
            if rest.is_empty() {
                // Said differently when a filter is on: an empty list and a
                // narrowed one look identical, and only one of them means you
                // are out of work.
                body = body.child(self.list_note(
                    match self.tasks.filter.narrowing() {
                        Narrowing::Nothing => "Nothing waiting.",
                        Narrowing::Facets => "Nothing here matches these filters.",
                        Narrowing::Search => "Nothing here matches this search.",
                        Narrowing::Both => "Nothing here matches this search and these filters.",
                    },
                    cx,
                ));
            }
            let rows = super::task_tree::section_rows(rest, others, lookup, &self.tasks.collapsed);
            body = body.children(self.render_section_rows("tasks", rows, cx));
        }

        v_flex()
            .w(relative(share))
            .min_w_0()
            .h_full()
            .child(body)
            .into_any_element()
    }

    /// Sessions drafting a task that does not exist yet.
    fn task_draft_ids(&self, cx: &App) -> Vec<String> {
        self.workspace
            .read(cx)
            .projects()
            .iter()
            .filter(|p| p.is_task_draft_session())
            .map(|p| p.id.clone())
            .collect()
    }

    /// A task that is being written, shown where it will land.
    ///
    /// Shaped like a task row rather than listed apart, because that is what
    /// it is about to be — but dashed and muted, because there is nothing to
    /// open in the provider yet and a solid row would invite a click that
    /// cannot go anywhere. Clicking opens the agent instead.
    fn render_draft_row(&self, project_id: &str, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let Some(info) = crate::views::agent_session::AgentSessionInfo::collect(
            self.workspace.read(cx),
            &self.terminals,
            project_id,
        ) else {
            return div().into_any_element();
        };
        let title = self
            .workspace
            .read(cx)
            .project(project_id)
            .and_then(|p| p.task_draft.clone())
            .unwrap_or_else(|| info.name.clone());
        let activity = info.activity();
        let id = project_id.to_string();

        v_flex()
            .id(SharedString::from(format!("task-draft-{project_id}")))
            .cursor_pointer()
            .gap(px(3.0))
            .px(px(12.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(rgb(t.border))
            .hover(|s| s.bg(rgb(t.bg_hover)))
            .child(
                h_flex()
                    .gap(px(8.0))
                    .items_center()
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(6.0))
                            .py(px(1.0))
                            .rounded(px(3.0))
                            .border_1()
                            .border_color(with_alpha(t.border_active, 0.6))
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child("Drafting"),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .size(px(6.0))
                            .rounded_full()
                            .bg(rgb(activity.color(&t))),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child(activity.label()),
                    )
                    .child({
                        let discard = project_id.to_string();
                        div()
                            .id(SharedString::from(format!("task-draft-close-{project_id}")))
                            .cursor_pointer()
                            .flex_shrink_0()
                            .px(px(4.0))
                            .rounded(px(3.0))
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .hover(|s| s.bg(rgb(t.bg_hover)).text_color(rgb(t.text_primary)))
                            .child("✕")
                            .tooltip(|window, cx| {
                                gpui_component::tooltip::Tooltip::new("Discard this draft")
                                    .build(window, cx)
                            })
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _window, cx| {
                                    // Discarding is not opening it.
                                    cx.stop_propagation();
                                    this.discard_draft(discard.clone(), cx);
                                }),
                            )
                    }),
            )
            .child(
                div()
                    .w_full()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_size(ui_text(13.0, cx))
                    .text_color(rgb(t.text_secondary))
                    .child(title),
            )
            .children(info.status.clone().map(|status| {
                div()
                    .w_full()
                    .overflow_hidden()
                    .text_ellipsis()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(status)
                    .into_any_element()
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _window, cx| {
                    this.open_session(id.clone(), cx);
                }),
            )
            .into_any_element()
    }

    /// Close a drafting session and remove it.
    ///
    /// A draft has no worktrees — it runs in its own directory — so there is
    /// nothing to lose but the conversation, and the alternative was a row
    /// that could not be got rid of at all: the placeholder had no control on
    /// it, and the session panel's own "Delete workspace…" is behind opening
    /// the very session you are trying to be done with.
    pub(super) fn discard_draft(&mut self, project_id: String, cx: &mut Context<Self>) {
        let client = self.client.clone();
        let daemon_id = okena_transport::client::strip_prefix(&project_id, client.connection_id());
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || {
                client
                    .post_action(ActionRequest::TaskDeleteWorkspace {
                        project_id: daemon_id,
                        // Nothing to refuse: no checkout to be dirty.
                        force: true,
                        remove_worktrees: true,
                        delete_branches: false,
                    })
                    .and_then(|v| v.ok_or_else(|| "Missing delete result".to_string()))
            })
            .await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    if let Err(e) = result {
                        this.report_error(e, cx);
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn list_note(&self, text: &'static str, cx: &Context<Self>) -> AnyElement {
        let t = theme(cx);
        div()
            .px(px(12.0))
            .py(px(10.0))
            .text_size(ui_text_ms(cx))
            .text_color(rgb(t.text_muted))
            .child(text)
            .into_any_element()
    }

    /// The detail pane: everything about the selected task, and what to do
    /// with it.
    ///
    /// The actions live here rather than on every row: one row's worth of
    /// buttons repeated down a list is noise, and a task you are deciding
    /// about is one you have selected.
    fn render_task_detail(&self, share: f32, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let selected = self
            .tasks
            .selected
            .as_ref()
            .and_then(|id| self.known_task(id));

        let Some(task) = selected else {
            return v_flex()
                .w(relative(share))
                .min_w_0()
                .h_full()
                .items_center()
                .justify_center()
                .border_l_1()
                .border_color(rgb(t.border))
                .child(
                    div()
                        .text_size(ui_text_md(cx))
                        .text_color(rgb(t.text_muted))
                        .child("Select a task."),
                )
                .into_any_element();
        };

        let links = self.links_for(&task, cx);
        let state_label = status_name(&task).to_string();

        let mut body = v_flex()
            .id("task-detail-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap(px(10.0))
            .px(px(16.0))
            .py(px(14.0))
            .child(
                h_flex()
                    .gap(px(6.0))
                    .flex_wrap()
                    .items_center()
                    .child(
                        div()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_secondary))
                            .child(task.display_key.clone()),
                    )
                    .child(self.chip(task.kind.label().to_string(), kind_color(task.kind, &t), cx))
                    .child(self.chip(state_label, state_color(task.state, &t), cx))
                    // Pushed to the right edge: these act on the task as a
                    // whole, not on the chips beside them.
                    .child(div().flex_1().min_w_0())
                    .children(task.group(&GroupAxis::Project).cloned().map(|group| {
                        self.link_button(
                            format!("task-studio-{}", task.id.external_id),
                            "icons/network.svg",
                            "Open its project's studio",
                            move |this, _, _window, cx| this.open_project_studio(&group, cx),
                            cx,
                        )
                    }))
                    .child({
                        let url = task.url.clone();
                        self.link_button(
                            format!("task-copy-{}", task.id.external_id),
                            "icons/copy.svg",
                            "Copy link",
                            move |_this, _, _window, cx| {
                                cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
                            },
                            cx,
                        )
                    })
                    .child({
                        let url = task.url.clone();
                        self.link_button(
                            format!("task-open-{}", task.id.external_id),
                            "icons/external-link.svg",
                            "Open in browser",
                            move |_this, _, _window, _cx| {
                                okena_core::process::open_url(&url);
                            },
                            cx,
                        )
                    }),
            )
            .child(
                div()
                    .text_size(ui_text(15.0, cx))
                    .text_color(rgb(t.text_primary))
                    .child(task.title.clone()),
            )
            // One launcher for every agent the task can have — doing it,
            // sharpening what it says, splitting it — and every session already
            // on it.
            .child(self.render_task_launcher(&task, &links, cx));

        // Where it sits in the breakdown. The parent is clickable when okena
        // knows it; when it does not — a parent assigned to somebody else and
        // never fetched — the key still says what it is.
        if let Some(parent_id) = task.parent_id.as_ref() {
            body = body.child(self.detail_label("PARENT", cx));
            match self.known_task(parent_id) {
                Some(parent) => body = body.child(self.render_related_task(&parent, cx)),
                None => {
                    body = body.child(
                        div()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_secondary))
                            .child(
                                task.parent_key
                                    .clone()
                                    .unwrap_or_else(|| "A parent task".to_string()),
                            ),
                    );
                }
            }
        }

        let fetched = self.tasks.children.get(&task.id.external_id);
        let loading_children =
            self.tasks.children_loading.as_deref() == Some(task.id.external_id.as_str());
        let children = self.children_of(&task.id.external_id, cx);
        // Only "not loaded" when okena knows of none by either route: a fetch
        // that has not landed is no reason to say there are none when three of
        // them are on screen in the list beside this.
        let unknown = fetched.is_none() && children.is_empty();
        body = body.child(self.detail_label_with_count(
            "SUB-TASKS",
            (!unknown).then_some(children.len()),
            cx,
        ));
        if unknown {
            body = body.child(
                div()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(if loading_children {
                        "Loading…"
                    } else {
                        "Not loaded."
                    }),
            );
        } else if children.is_empty() {
            body = body.child(
                div()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    // "Break down" on the launcher above is what does it.
                    .child("None yet — break it down, or add one."),
            );
        } else {
            for child in &children {
                body = body.child(self.render_related_task(child, cx));
            }
        }

        body = body.child(self.detail_label("BRANCH", cx)).child(
            div()
                .w_full()
                .min_w_0()
                .truncate()
                .text_size(ui_text_ms(cx))
                .text_color(rgb(t.text_secondary))
                .child(task.branch_name.clone()),
        );

        // Each axis on its own line, headed by the provider's word for it:
        // "Cycle 9" under ITERATION says something a bare chip in a row of
        // chips does not.
        for group in &task.groups {
            body = body
                .child(self.detail_label(group.axis.label().to_uppercase(), cx))
                .child(
                    div()
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_size(ui_text_ms(cx))
                        .text_color(rgb(t.text_secondary))
                        .child(group.name.clone()),
                );
        }

        if !task.labels.is_empty() {
            body = body.child(self.detail_label("LABELS", cx)).child(
                h_flex().gap(px(4.0)).flex_wrap().children(
                    task.labels
                        .iter()
                        .map(|l| self.chip(l.clone(), t.text_muted, cx))
                        .collect::<Vec<_>>(),
                ),
            );
        }

        // What the work left behind — its checkouts and its output. The
        // sessions themselves, and how they are doing, are on the launcher.
        let session_info = links.session.as_ref().and_then(|id| {
            crate::views::agent_session::AgentSessionInfo::collect(
                self.workspace.read(cx),
                &self.terminals,
                id,
            )
        });
        if let Some(info) = session_info.as_ref() {
            body = body.children(self.render_task_wireframes(&task, info, cx));
            body = body.child(self.render_session_facts(info, cx));
        }

        if let Some(description) = task
            .description
            .as_ref()
            .map(|d| d.trim())
            .filter(|d| !d.is_empty())
        {
            // Providers store descriptions as Markdown.
            let doc = self.tasks.description.get(description, t.is_dark());
            body = body.child(self.detail_label("DESCRIPTION", cx)).child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .children(self.render_markdown_blocks(&doc, cx)),
            );
        }

        v_flex()
            .w(relative(share))
            .min_w_0()
            .h_full()
            .border_l_1()
            .border_color(rgb(t.border))
            .child(body)
            .into_any_element()
    }

    /// The ticked tasks, and how to start them together.
    ///
    /// Stands where one task's detail stands once two are ticked: the set is
    /// what is being decided about now, and the launcher at its foot starts it.
    fn render_selection_pane(
        &self,
        picked: Vec<Task>,
        share: f32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let mut body = v_flex()
            .id("task-selection-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap(px(10.0))
            .px(px(16.0))
            .py(px(14.0))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(ui_text(15.0, cx))
                            .text_color(rgb(t.text_primary))
                            .child(format!("{} tasks selected", picked.len())),
                    )
                    .child(self.small_button(
                        "task-selection-clear",
                        "Clear selection",
                        cx.listener(|this, _, _window, cx| this.clear_checked(cx)),
                        cx,
                    )),
            )
            .child(self.detail_label("SELECTED", cx));
        for task in &picked {
            body = body.child(self.render_picked_task(task, cx));
        }

        v_flex()
            .w(relative(share))
            .min_w_0()
            .h_full()
            .border_l_1()
            .border_color(rgb(t.border))
            .child(body)
            .child(
                div()
                    .flex_shrink_0()
                    .px(px(16.0))
                    .py(px(12.0))
                    .border_t_1()
                    .border_color(rgb(t.border))
                    .child(self.render_selection_launcher(&picked, cx)),
            )
            .into_any_element()
    }

    /// One ticked task in the selection pane, with a way to untick it.
    fn render_picked_task(&self, task: &Task, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let id = task.id.external_id.clone();
        h_flex()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(8.0))
            .px(px(8.0))
            .py(px(6.0))
            .rounded(px(4.0))
            .bg(rgb(t.bg_secondary))
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .gap(px(3.0))
                    .child(
                        h_flex()
                            .items_center()
                            .gap(px(6.0))
                            .flex_wrap()
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(ui_text_ms(cx))
                                    .text_color(rgb(t.text_secondary))
                                    .child(task.display_key.clone()),
                            )
                            .child(self.chip(
                                task.kind.label().to_string(),
                                kind_color(task.kind, &t),
                                cx,
                            ))
                            .child(self.chip(
                                status_name(task).to_string(),
                                state_color(task.state, &t),
                                cx,
                            )),
                    )
                    .child(
                        div()
                            .w_full()
                            .min_w_0()
                            .truncate()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_primary))
                            .child(task.title.clone()),
                    ),
            )
            .child(
                div()
                    .id(SharedString::from(format!("task-unpick-{id}")))
                    .cursor_pointer()
                    .flex_shrink_0()
                    .px(px(4.0))
                    .rounded(px(3.0))
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .hover(|s| s.bg(rgb(t.bg_hover)).text_color(rgb(t.text_primary)))
                    .child("✕")
                    .tooltip(|window, cx| {
                        gpui_component::tooltip::Tooltip::new("Remove from the selection")
                            .build(window, cx)
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _window, cx| {
                            this.toggle_checked(id.clone(), cx);
                        }),
                    ),
            )
            .into_any_element()
    }

    /// Starting the ticked tasks: the same launcher as one task's, with the
    /// split always offered.
    fn render_selection_launcher(&self, picked: &[Task], cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        if picked.is_empty() {
            return div().into_any_element();
        }
        let count = picked.len();
        let strategy = self.tasks.selection_strategy;
        let projects = self.quick_start_projects(cx);
        let place = match &projects {
            Some(ids) => {
                let ws = self.workspace.read(cx);
                let names: Vec<String> = ids
                    .iter()
                    .filter_map(|id| ws.project(id).map(|p| p.name.clone()))
                    .collect();
                format!("in {}", names.join(", "))
            }
            None => "pick where to work".to_string(),
        };
        let subtitle = selection_subtitle(strategy, count, projects.as_ref().map(Vec::len), &place);

        let mut options =
            crate::views::agent_session::launch_options(self.tasks.default_agent.as_deref(), &t);
        // A coordinator creates no worktree, so without an agent it would
        // start nothing at all.
        if strategy != SelectionStrategy::Coordinated {
            options.push(crate::views::agent_session::no_agent_option(
                "Worktrees only",
                &t,
            ));
        }
        // Starts queue behind one another, so the launcher is busy until the
        // last of a run has gone.
        let busy = self.tasks.starting.is_some() || !self.tasks.queued_starts.is_empty();
        let for_configure = picked.to_vec();

        okena_ui::agent_launcher::AgentLauncher::new(
            "task-selection-work",
            format!("Start work on {count} tasks"),
        )
        .subtitle(subtitle)
        .options(options)
        .preferred(self.tasks.default_agent.clone())
        .modes(self.selection_modes())
        .mode_hint(strategy.hint(count))
        .on_mode(cx.listener(|this, id: &SharedString, _window, cx| {
            if let Some(choice) = SelectionStrategy::from_label(id) {
                this.tasks.selection_strategy = choice;
                cx.notify();
            }
        }))
        .busy(busy.then_some("Creating worktrees…"))
        .brief(crate::views::launch_briefs::brief_for(
            &self.client,
            strategy.template(),
            cx,
        ))
        .on_open_brief(self.open_brief())
        .on_launch(cx.listener(|this, launch: &Launch, _window, cx| {
            this.quick_start_selection(launch.command.to_string(), launch.model.clone(), cx);
        }))
        .on_configure(
            "Choose projects, context and branch…",
            cx.listener(move |this, _: &ClickEvent, _window, cx| {
                this.open_selection_form(for_configure.clone(), cx);
            }),
        )
        .into_any_element()
    }

    /// A task row's checkbox: tick it to start it together with others.
    ///
    /// `block` says why it cannot be ticked, shown as its tooltip; a blocked
    /// box stays visible, so the reason is there to find.
    fn render_checkbox(
        &self,
        task_id: &str,
        checked: bool,
        block: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let disabled = block.is_some();
        let tooltip: SharedString = block
            .unwrap_or_else(|| {
                if checked {
                    "Untick".to_string()
                } else {
                    "Tick to start together with other tasks".to_string()
                }
            })
            .into();
        let id = task_id.to_string();
        div()
            .id(SharedString::from(format!("task-check-{task_id}")))
            .flex_shrink_0()
            .size(px(13.0))
            .rounded(px(3.0))
            .border_1()
            .flex()
            .items_center()
            .justify_center()
            .map(|el| {
                if checked {
                    el.cursor_pointer()
                        .bg(rgb(t.button_primary_bg))
                        .border_color(rgb(t.button_primary_bg))
                } else if disabled {
                    el.border_color(with_alpha(t.text_muted, 0.35))
                } else {
                    el.cursor_pointer()
                        .border_color(rgb(t.text_muted))
                        .hover(|s| s.border_color(rgb(t.border_active)))
                }
            })
            .when(checked, |el| {
                el.child(
                    div()
                        .text_size(ui_text_sm(cx))
                        .text_color(rgb(t.button_primary_fg))
                        .child("✓"),
                )
            })
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _window, cx| {
                    // Ticking a task is not opening it.
                    cx.stop_propagation();
                    if !disabled {
                        this.toggle_checked(id.clone(), cx);
                    }
                }),
            )
            .into_any_element()
    }

    /// Sessions in `project_ids`, as a launcher lists them. A project that has
    /// gone since is skipped rather than shown blank.
    pub(super) fn launcher_sessions(
        &self,
        project_ids: impl IntoIterator<Item = String>,
        cx: &App,
    ) -> Vec<okena_ui::agent_launcher::LauncherSession> {
        let t = theme(cx);
        project_ids
            .into_iter()
            .filter_map(|id| {
                crate::views::agent_session::AgentSessionInfo::collect(
                    self.workspace.read(cx),
                    &self.terminals,
                    &id,
                )
            })
            .map(|info| crate::views::agent_session::launcher_session(&info, &t))
            .collect()
    }

    /// The task's sessions, each labelled with what it was started to do.
    fn task_sessions(
        &self,
        links: &TaskLinks,
        cx: &App,
    ) -> Vec<okena_ui::agent_launcher::LauncherSession> {
        let t = theme(cx);
        listed_sessions(links)
            .into_iter()
            .filter_map(|(id, kind)| {
                crate::views::agent_session::AgentSessionInfo::collect(
                    self.workspace.read(cx),
                    &self.terminals,
                    &id,
                )
                .map(|info| {
                    let mut session = crate::views::agent_session::launcher_session(&info, &t);
                    session.kind = Some(kind.label().into());
                    session
                })
            })
            .collect()
    }

    /// What the task's launcher is set to do: the pick, else the default.
    fn action_for(&self, external_id: &str, has_work: bool) -> TaskAction {
        self.tasks
            .action
            .get(external_id)
            .copied()
            .unwrap_or_else(|| TaskAction::default_for(has_work))
    }

    /// The one launcher on a task: what to do — start the work, refine what
    /// the task says, break it down — the agent and model to do it with, and
    /// every session already on the task, whatever it was started to do.
    ///
    /// Each kind keeps its own brief and its own agent and model choice; the
    /// launcher remembers those per kind while the task is shown.
    fn render_task_launcher(
        &self,
        task: &Task,
        links: &TaskLinks,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let external_id = task.id.external_id.clone();
        let sessions = self.task_sessions(links, cx);
        // Work already under way: a session doing it, or the worktrees it
        // left. A second start needs a branch of its own.
        let has_work = !links.work_sessions.is_empty() || links.open_target.is_some();
        let children = self.children_of(&external_id, cx).len();
        let action = self.action_for(&external_id, has_work);

        let kinds = TaskAction::ALL
            .iter()
            .map(|a| okena_ui::agent_launcher::LaunchMode {
                id: a.id().into(),
                label: a.label().into(),
                selected: *a == action,
            })
            .collect();
        let for_kind = external_id.clone();

        let title = action.title(has_work, children > 0);
        let subtitle: String = match action.hint(children > 0) {
            Some(hint) => hint.to_string(),
            None if has_work => format!("{} is taken · pick a new branch", task.branch_name),
            None => {
                let place = match self.quick_start_projects(cx) {
                    Some(ids) => {
                        let ws = self.workspace.read(cx);
                        let names: Vec<String> = ids
                            .iter()
                            .filter_map(|id| ws.project(id).map(|p| p.name.clone()))
                            .collect();
                        format!("in {}", names.join(", "))
                    }
                    None => "pick where to work".to_string(),
                };
                // A coordinator starts on a branch of its own; say which.
                let branch = if !StartStrategy::offered(children).is_empty()
                    && self.strategy_for(&external_id) == StartStrategy::Coordinated
                {
                    okena_core::tasks::coordinator_branch(&task.branch_name)
                } else {
                    task.branch_name.clone()
                };
                format!("{branch} · {place}")
            }
        };

        // Whichever start is in flight on this task, so a second click during
        // the wait cannot make a second agent.
        let busy = if self.tasks.starting.as_deref() == Some(external_id.as_str()) {
            Some("Creating worktrees…")
        } else if self.tasks.refining.as_deref() == Some(external_id.as_str()) {
            Some("Starting the refine…")
        } else if self.tasks.breaking_down.as_deref() == Some(external_id.as_str()) {
            Some("Starting the break-down…")
        } else {
            None
        };

        let mut options =
            crate::views::agent_session::launch_options(self.tasks.default_agent.as_deref(), &t);
        let flow = match action.helper() {
            Some(helper) => helper.flow(),
            None => {
                options.push(crate::views::agent_session::no_agent_option(
                    "Worktrees only",
                    &t,
                ));
                // A split among agents is briefed by the coordinator's template.
                match self.strategy_for(&external_id) {
                    StartStrategy::Coordinated => "task-coordinate",
                    StartStrategy::Single | StartStrategy::PerSubtask => "task-start",
                }
            }
        };

        // The split among agents is a question about doing the work only.
        let (modes, mode_hint) = if action == TaskAction::StartWork {
            let modes = self.strategy_modes(task, children);
            let hint =
                (!modes.is_empty()).then(|| self.strategy_for(&external_id).hint(children));
            (modes, hint)
        } else {
            (Vec::new(), None)
        };
        let for_mode = external_id.clone();

        let for_launch = task.clone();
        let for_configure = task.clone();
        let configure_tooltip = match action {
            TaskAction::StartWork => "Choose projects, context and branch…",
            TaskAction::Refine | TaskAction::BreakDown => "Choose projects and context…",
        };

        okena_ui::agent_launcher::AgentLauncher::new(format!("task-launcher-{external_id}"), title)
            .kinds(kinds)
            .on_kind(cx.listener(move |this, id: &SharedString, _window, cx| {
                if let Some(choice) = TaskAction::from_id(id) {
                    this.tasks.action.insert(for_kind.clone(), choice);
                    cx.notify();
                }
            }))
            .subtitle(subtitle)
            .options(options)
            .preferred(self.tasks.default_agent.clone())
            .sessions(sessions)
            // Several sessions on one task are expected — the work, a refine,
            // a break-down — so a running one never hides the way to start
            // another.
            .launch_alongside_sessions()
            .modes(modes)
            .when_some(mode_hint, |l, hint| l.mode_hint(hint))
            .on_mode(cx.listener(move |this, id: &SharedString, _window, cx| {
                if let Some(choice) = StartStrategy::from_label(id) {
                    this.tasks.strategy.insert(for_mode.clone(), choice);
                    cx.notify();
                }
            }))
            .busy(busy)
            .brief(crate::views::launch_briefs::brief_for(&self.client, flow, cx))
            .on_open_brief(self.open_brief())
            .on_launch(cx.listener(move |this, launch: &Launch, _window, cx| {
                match action.helper() {
                    Some(helper) => this.start_task_helper(
                        &for_launch,
                        helper,
                        launch.command.to_string(),
                        launch.model.clone(),
                        Vec::new(),
                        Vec::new(),
                        cx,
                    ),
                    // The branch is taken, so this one needs a name — and
                    // quick-starting onto it would only fail in git.
                    None if has_work => this.open_start_form(&for_launch, cx),
                    None => this.quick_start_work(
                        &for_launch,
                        launch.command.to_string(),
                        launch.model.clone(),
                        cx,
                    ),
                }
            }))
            .on_configure(
                configure_tooltip,
                cx.listener(move |this, _: &ClickEvent, _window, cx| match action {
                    TaskAction::StartWork => this.open_start_form(&for_configure, cx),
                    TaskAction::Refine => {
                        this.open_launch_form(&for_configure, super::LaunchFlow::Refine, cx)
                    }
                    TaskAction::BreakDown => {
                        this.open_launch_form(&for_configure, super::LaunchFlow::BreakDown, cx)
                    }
                }),
            )
            .on_open(cx.listener(|this, id: &SharedString, _window, cx| {
                this.open_session(id.to_string(), cx);
            }))
            .into_any_element()
    }

    /// What okena's own session for this task is doing.
    ///
    /// Read through the shared `AgentSessionInfo`, so this says exactly what
    /// the session's own panel says rather than a second derivation of it.
    /// The session's own state is in the AGENTS list above; this is what the
    /// work left behind — its checkouts and its output.
    fn render_session_facts(
        &self,
        info: &crate::views::agent_session::AgentSessionInfo,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let mut out = v_flex().gap(px(6.0));

        out = out.child(self.detail_label("WORKTREES", cx));
        if info.workspaces.is_empty() {
            out = out.child(
                div()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child("Runs directly in its project."),
            );
        }
        for w in &info.workspaces {
            let Some(summary) = crate::views::components::WorktreeSummary::collect(
                self.workspace.read(cx),
                &w.project_id,
            ) else {
                continue;
            };
            out = out.child(crate::views::components::render_worktree_card(
                &summary,
                &self.request_broker,
                |this, id, cx| this.open_session(id.to_string(), cx),
                |this, id, mode, cx| this.open_diff(id, mode, cx),
                cx,
            ));
        }

        out = out.child(self.detail_label("PRODUCED", cx));
        if info.assets.is_empty() {
            out = out.child(
                div()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(if info.mcp {
                        "Nothing produced yet."
                    } else {
                        "Nothing detected, and cannot report — no okena MCP."
                    }),
            );
        }
        for asset in &info.assets {
            out = out.child(crate::views::components::render_asset_row(
                asset,
                t.bg_secondary,
                cx,
            ));
        }

        out.into_any_element()
    }

    /// A small icon button for a task's link actions.
    ///
    /// The permalink used to be printed in full: a long opaque string nobody
    /// reads and could not click. Two icons do what the text only hinted at.
    pub(super) fn link_button(
        &self,
        id: String,
        icon: &'static str,
        tooltip: &'static str,
        on_click: impl Fn(&mut Self, &MouseDownEvent, &mut Window, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        div()
            .id(SharedString::from(id))
            .cursor_pointer()
            .flex_shrink_0()
            .size(px(22.0))
            .rounded(px(4.0))
            .hover(|s| s.bg(rgb(t.bg_hover)))
            .flex()
            .items_center()
            .justify_center()
            .child(
                svg()
                    .path(icon)
                    .size(px(13.0))
                    .text_color(rgb(t.text_secondary)),
            )
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(tooltip).build(window, cx)
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event, window, cx| {
                    // These sit on rows that select or open a task; the button
                    // must do its own thing and nothing else.
                    cx.stop_propagation();
                    on_click(this, event, window, cx);
                }),
            )
            .into_any_element()
    }

    /// A heading with a count beside it, when there is one to give.
    pub(super) fn detail_label_with_count(
        &self,
        label: &'static str,
        count: Option<usize>,
        cx: &Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        h_flex()
            .items_center()
            .justify_between()
            .pt(px(6.0))
            .child(
                div()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(label),
            )
            .children(count.map(|n| {
                div()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(format!("{n}"))
                    .into_any_element()
            }))
            .into_any_element()
    }

    /// A small heading in the detail pane.
    ///
    /// Takes an owned string as well as a literal: an axis heading is the
    /// provider's word for the thing, known only at runtime.
    pub(super) fn detail_label(&self, label: impl Into<SharedString>, cx: &Context<Self>) -> AnyElement {
        let t = theme(cx);
        div()
            .pt(px(6.0))
            .text_size(ui_text_ms(cx))
            .text_color(rgb(t.text_muted))
            .child(label.into())
            .into_any_element()
    }

    // ─── Render ──────────────────────────────────────────────────────────────

    /// What the view shows until the active provider is connected.
    ///
    /// No key field: Settings already has the provider choice and each
    /// provider's form, and a second form here was a second implementation
    /// that could only ever offer the one provider the setting named.
    fn render_not_connected(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        // Before the daemon answers there is nothing honest to say yet, and a
        // "not connected" message would flash for everyone who is.
        if self.tasks.connection == TaskAuthState::Unknown {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .px(px(16.0))
                .child(
                    div()
                        .text_size(ui_text_ms(cx))
                        .text_color(rgb(t.text_muted))
                        .child("Checking your task manager…"),
                )
                .into_any_element();
        }

        let (heading, explanation) = if self.tasks.connection == TaskAuthState::Expired {
            let name = &self.tasks.provider_display_name;
            (
                format!("{name} rejected your key"),
                format!(
                    "The key okena has for {name} no longer works. Replace it in \
                     Settings to see your assigned tasks again."
                ),
            )
        } else {
            // Named neutrally: the setting defaults to one provider, but
            // someone who has connected nothing has not chosen it.
            (
                "No task manager connected".to_string(),
                "okena reads your assigned work from Linear or Azure DevOps. \
                 Connect one in Settings."
                    .to_string(),
            )
        };

        // Centred both ways; the inner column is capped and may shrink, so a
        // narrow pane wraps the text rather than pushing it off the side.
        v_flex()
            .size_full()
            .items_center()
            .justify_center()
            .px(px(16.0))
            .child(
                v_flex()
                    .w_full()
                    .max_w(px(420.0))
                    .min_w_0()
                    .items_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .w_full()
                            .text_center()
                            .text_size(ui_text(15.0, cx))
                            .text_color(rgb(t.text_primary))
                            .child(heading),
                    )
                    .child(
                        div()
                            .w_full()
                            .text_center()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_secondary))
                            .child(explanation),
                    )
                    .child(div().pt(px(6.0)).child(self.primary_button(
                        "tasks-open-settings",
                        "Open settings",
                        cx.listener(|this, _, _window, cx| this.open_settings("tasks", cx)),
                        cx,
                    ))),
            )
            .into_any_element()
    }

    /// A task's groupings, as chips for its row.
    ///
    /// Team is left out on purpose. A row's chips are there to tell it apart
    /// from the rows around it, and almost everyone's queue is one team's
    /// work — a chip repeated down every row costs width and says nothing.
    /// The detail pane shows the team, where there is room and where you are
    /// asking about one task rather than scanning many.
    fn row_group_chips(&self, task: &Task, cx: &Context<Self>) -> Vec<AnyElement> {
        let t = theme(cx);
        task.groups
            .iter()
            .filter(|g| g.axis != GroupAxis::Team)
            .map(|g| {
                div()
                    .flex_shrink_0()
                    .px(px(6.0))
                    .py(px(1.0))
                    .rounded(px(3.0))
                    .border_1()
                    .border_color(rgb(t.border))
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(g.name.clone())
                    .into_any_element()
            })
            .collect()
    }

    /// The OpenSpec change a task belongs to, and the agents on it with how
    /// they are doing: its brief's change, else one a session linked to the
    /// ticket or to its Linear project names.
    fn row_spec_chip(&self, task: &Task, cx: &Context<Self>) -> Option<AnyElement> {
        let t = theme(cx);
        let project = task.group(&GroupAxis::Project).map(|g| g.name.as_str());
        let (change, sessions) = okena_app_core::workspace::actions::execute::task_change(
            self.workspace.read(cx).projects(),
            &task.display_key,
            project,
            task.description.as_deref(),
        )?;
        let waiting = sessions.iter().filter(|s| s.waiting).count();
        let mut text = format!("spec {change}");
        if !sessions.is_empty() {
            text.push_str(&format!(
                " · {} agent{}",
                sessions.len(),
                if sessions.len() == 1 { "" } else { "s" }
            ));
        }
        if waiting > 0 {
            text.push_str(&format!(" · {waiting} waiting"));
        }
        let tip: SharedString = if sessions.is_empty() {
            format!("OpenSpec change {change}: no agent on it").into()
        } else {
            sessions
                .iter()
                .map(|s| {
                    let part = s.link.ticket.as_deref().map(|k| format!(" · {k}")).unwrap_or_default();
                    let state = if s.waiting { " · waiting on you" } else { "" };
                    format!("{}{part}{state}", s.name)
                })
                .collect::<Vec<_>>()
                .join("\n")
                .into()
        };
        let color = if waiting > 0 { t.warning } else { t.term_cyan };
        Some(
            div()
                .id(SharedString::from(format!("task-spec-{}", task.id.external_id)))
                .flex_shrink_0()
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(3.0))
                .bg(with_alpha(color, 0.15))
                .text_size(ui_text_ms(cx))
                .text_color(rgb(color))
                .child(text)
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                })
                .into_any_element(),
        )
    }

    fn render_task_row(&self, row: &TaskRow, cx: &mut Context<Self>) -> impl IntoElement + use<> {
        let task = &row.task;
        let depth = row.depth;
        let t = theme(cx);
        let links = self.links_for(task, cx);
        let collapsed = self.tasks.collapsed.contains(&task.id.external_id);
        let state_label = status_name(task).to_string();

        // Indent per level. The family colour runs down the left edge of a
        // task and all of its sub-tasks, so where one subtree ends and the next
        // begins is visible rather than implied by a few pixels of whitespace.
        let indent = 16.0 * depth as f32;
        let tint = okena_ui::identity_color::identity_color(&row.family, 0.06);
        let tint_hover = okena_ui::identity_color::identity_color(&row.family, 0.12);
        let accent = okena_ui::identity_color::identity_color(&row.family, 0.75);
        let selected = self.tasks.selected.as_deref() == Some(task.id.external_id.as_str());
        let select_id = task.id.external_id.clone();
        let active = is_active(links.agents_running);
        // A context row is not one of this section's tasks, so there is
        // nothing to tick: it keeps the box's width so keys stay aligned.
        let checkbox = if row.context {
            div().size(px(13.0)).flex_shrink_0().into_any_element()
        } else {
            let checked = !active && self.tasks.checked.contains(&task.id.external_id);
            // A ticked box can always be unticked; only an unticked one is refused.
            let block = if checked {
                None
            } else {
                self.check_block(task, active)
            };
            self.render_checkbox(&task.id.external_id, checked, block, cx)
                .into_any_element()
        };
        h_flex()
            // Dimmed rather than hidden or turned into a heading: it is a real
            // task you can open, just not one of this section's.
            .when(row.context, |d| d.opacity(0.55))
            .id(SharedString::from(format!(
                "task-row-{}",
                task.id.external_id
            )))
            .cursor_pointer()
            .relative()
            .justify_between()
            .items_start()
            .gap(px(12.0))
            .pl(px(12.0 + indent))
            .pr(px(12.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(rgb(t.border))
            .when(selected, |d| d.bg(with_alpha(t.button_primary_bg, 0.14)))
            .when(!selected, |d| d.bg(tint).hover(move |s| s.bg(tint_hover)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _window, cx| {
                    this.select_task(select_id.clone(), cx);
                }),
            )
            .child(
                div()
                    .absolute()
                    .top_0()
                    .bottom_0()
                    .left_0()
                    .w(px(3.0))
                    .bg(accent),
            )
            .child(
                // `min_w_0` is load-bearing: a flex child defaults to a minimum
                // width of its content, so a long title would widen this column
                // past the lane and push the row's controls out of view instead
                // of wrapping or truncating.
                v_flex()
                    .gap(px(3.0))
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .child(
                        h_flex()
                            .gap(px(8.0))
                            .items_center()
                            .flex_shrink_0()
                            .child(checkbox)
                            .child(if row.has_children {
                                let id = task.id.external_id.clone();
                                div()
                                    .id(SharedString::from(format!("fold-{id}")))
                                    .cursor_pointer()
                                    .w(px(12.0))
                                    .flex_shrink_0()
                                    .text_size(ui_text_ms(cx))
                                    .text_color(rgb(t.text_muted))
                                    .child(if collapsed { "▸" } else { "▾" })
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(move |this, _, _window, cx| {
                                            // Folding a subtree is not selecting
                                            // the row it hangs off.
                                            cx.stop_propagation();
                                            if !this.tasks.collapsed.remove(&id) {
                                                this.tasks.collapsed.insert(id.clone());
                                            }
                                            cx.notify();
                                        }),
                                    )
                                    .into_any_element()
                            } else {
                                // Reserve the same width so keys stay aligned
                                // whether or not a row can fold.
                                div().w(px(12.0)).flex_shrink_0().into_any_element()
                            })
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(ui_text_ms(cx))
                                    .text_color(rgb(t.text_secondary))
                                    .child(task.display_key.clone()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded(px(3.0))
                                    .bg(with_alpha(kind_color(task.kind, &t), 0.15))
                                    .text_size(ui_text_ms(cx))
                                    .text_color(rgb(kind_color(task.kind, &t)))
                                    .child(task.kind.label()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded(px(3.0))
                                    .bg(with_alpha(state_color(task.state, &t), 0.15))
                                    .text_size(ui_text_ms(cx))
                                    .text_color(rgb(state_color(task.state, &t)))
                                    .child(state_label),
                            )
                            .children(self.row_group_chips(task, cx))
                            .children(self.row_spec_chip(task, cx))
                            // The parent's key, so a sub-task is readable on its
                            // own row even when the parent sits in another lane
                            // or isn't assigned to you at all.
                            // The section no longer says this: work used to
                            // sit under a "Needs attention" heading, and with
                            // one flat Active section the row has to carry it.
                            .children(links.signals.waiting.then(|| {
                                div()
                                    .flex_shrink_0()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded(px(3.0))
                                    .bg(with_alpha(t.warning, 0.15))
                                    .text_size(ui_text_ms(cx))
                                    .text_color(rgb(t.warning))
                                    .child("Waiting")
                                    .into_any_element()
                            }))
                            .children((links.agents_running > 0).then(|| {
                                div()
                                    .flex_shrink_0()
                                    .px(px(6.0))
                                    .py(px(1.0))
                                    .rounded(px(3.0))
                                    .bg(with_alpha(t.success, 0.15))
                                    .text_size(ui_text_ms(cx))
                                    .text_color(rgb(t.success))
                                    .child(format!("{} agent(s)", links.agents_running))
                                    .into_any_element()
                            }))
                            .children(task.parent_key.as_ref().map(|key| {
                                div()
                                    .flex_shrink_0()
                                    .text_size(ui_text_ms(cx))
                                    .text_color(rgb(t.text_muted))
                                    .child(format!("↳ {key}"))
                                    .into_any_element()
                            })),
                    )
                    .child(
                        div()
                            .w_full()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_size(ui_text(13.0, cx))
                            .text_color(rgb(t.text_primary))
                            .child(task.title.clone()),
                    )
                    .child(
                        div()
                            .w_full()
                            .overflow_hidden()
                            .text_ellipsis()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child(format!("branch: {}", task.branch_name)),
                    ),
            )
            .child({
                let url = task.url.clone();
                self.link_button(
                    format!("row-open-{}", task.id.external_id),
                    "icons/external-link.svg",
                    "Open in browser",
                    move |_this, _, _window, _cx| {
                        okena_core::process::open_url(&url);
                    },
                    cx,
                )
            })
    }

    /// The "Start work" dialog: projects, branch name, agent.
    fn render_start_form(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let form = self.tasks.start_form.as_ref()?;
        let t = theme(cx);
        let flow = form.flow;
        let work = flow == super::LaunchFlow::Work;
        let selected = form.pickers.read(cx).project_ids(cx);
        let external_id = form.task.id.external_id.clone();
        // Several ticked tasks rather than one: the same dialog, asking the
        // selection's split instead of the task's.
        let picked: Vec<Task> = form.selection.clone();
        let selecting = !picked.is_empty();
        let selection_strategy = self.tasks.selection_strategy;

        let pickers = form.pickers.clone();
        let count = selected.len();
        let coordinating_selection =
            selecting && selection_strategy == SelectionStrategy::Coordinated;
        // Several ticked tasks get a worktree each, in every selected project.
        let worktrees = count * picked.len().max(1);
        let project_hint = match (flow, count) {
            (super::LaunchFlow::Work, 0) => "No projects selected".to_string(),
            (super::LaunchFlow::Work, _) if coordinating_selection => {
                "Where the coordinator's agents will work. It creates no worktree itself."
                    .to_string()
            }
            (super::LaunchFlow::Work, _) if selecting => {
                format!("{worktrees} worktrees · one per task in each project")
            }
            (super::LaunchFlow::Work, 1) => "1 worktree".to_string(),
            (super::LaunchFlow::Work, n) => {
                format!("{n} worktrees · agent session rooted above them")
            }
            (super::LaunchFlow::BreakDown, 0) => {
                "Optional. Pick the repos the agent should read to break it down well.".to_string()
            }
            (super::LaunchFlow::Refine, 0) => {
                "Optional. Pick the repos the agent should read to refine it.".to_string()
            }
            (super::LaunchFlow::BreakDown | super::LaunchFlow::Refine, n) => {
                format!("{n} named in the brief as context — no worktrees are created")
            }
        };

        let (heading, launch_title) = match flow {
            super::LaunchFlow::Work => (
                if selecting {
                    format!("Start work on {} tasks", picked.len())
                } else {
                    format!("Start work on {}", form.task.display_key)
                },
                match count {
                    0 => "Pick a project to start".to_string(),
                    _ if coordinating_selection => "Start the coordinator".to_string(),
                    _ if selecting => format!("Start across {worktrees} worktrees"),
                    1 => "Start in 1 worktree".to_string(),
                    n => format!("Start across {n} worktrees"),
                },
            ),
            super::LaunchFlow::BreakDown => (
                format!("Break down {}", form.task.display_key),
                "Start the breakdown".to_string(),
            ),
            super::LaunchFlow::Refine => (
                format!("Refine {}", form.task.display_key),
                "Start refining".to_string(),
            ),
        };

        let mut options =
            crate::views::agent_session::launch_options(self.tasks.default_agent.as_deref(), &t);
        // Not for a coordinator over picked tasks: it creates no worktree, so
        // without an agent it would start nothing at all.
        if work && !coordinating_selection {
            options.push(crate::views::agent_session::no_agent_option(
                "Worktrees only",
                &t,
            ));
        }
        // Work has nothing to start until there is somewhere to start it; a
        // breakdown can run with no repos at all.
        let ready = !work || count > 0;

        // The split, inside the launcher exactly as on the task's own card.
        let children = self.children_of(&external_id, cx).len();
        let modes = if selecting {
            self.selection_modes()
        } else if work {
            self.strategy_modes(&form.task, children)
        } else {
            Vec::new()
        };
        let mode_hint = if selecting {
            Some(selection_strategy.hint(picked.len()))
        } else {
            (!modes.is_empty()).then(|| self.strategy_for(&external_id).hint(children))
        };
        let for_mode = external_id.clone();
        let task_for_mode = form.task.clone();
        let subtitle = if selecting {
            picked
                .iter()
                .map(|t| t.display_key.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        } else {
            form.task.title.clone()
        };
        let branch_hint = if self.form_coordinates() {
            "The coordinator's own branch, used for every selected project. It \
             makes no changes there, so every task's branch stays free for the \
             agents it starts."
                .to_string()
        } else {
            "Used for every selected project. The provider's own name keeps its \
             branch-to-issue link working."
                .to_string()
        };

        let launch_brief =
            crate::views::launch_briefs::brief_for(&self.client, self.launch_template(form), cx);
        let start_launcher =
            okena_ui::agent_launcher::AgentLauncher::new("sw-launcher", launch_title)
                .style(okena_ui::agent_launcher::LauncherStyle::Inline)
                .options(if ready { options } else { Vec::new() })
                .preferred(self.tasks.default_agent.clone())
                .modes(modes)
                .when_some(mode_hint, |l, hint| l.mode_hint(hint))
                .on_mode(cx.listener(move |this, id: &SharedString, _window, cx| {
                    let was_coordinating = this.form_coordinates();
                    if selecting {
                        let Some(choice) = SelectionStrategy::from_label(id) else {
                            return;
                        };
                        this.tasks.selection_strategy = choice;
                    } else {
                        let Some(choice) = StartStrategy::from_label(id) else {
                            return;
                        };
                        this.tasks.strategy.insert(for_mode.clone(), choice);
                    }
                    // A coordinator starts on a branch of its own, so the name
                    // offered follows the mode — unless it was typed over.
                    let coordinating = this.form_coordinates();
                    if coordinating != was_coordinating
                        && let Some(input) = this
                            .tasks
                            .start_form
                            .as_ref()
                            .map(|f| f.branch_input.clone())
                    {
                        let offered = this.launch_branch(&task_for_mode, was_coordinating, cx);
                        if input.read(cx).value() == offered {
                            let next = this.launch_branch(&task_for_mode, coordinating, cx);
                            input.update(cx, |input, cx| input.set_value(next, cx));
                        }
                    }
                    // A different split is briefed by a different template.
                    this.load_brief_source(&task_for_mode, cx);
                    cx.notify();
                }))
                .brief(launch_brief)
                .on_open_brief(self.open_brief())
                .on_launch(cx.listener(|this, launch: &Launch, _window, cx| {
                    this.confirm_start(launch.command.to_string(), launch.model.clone(), cx);
                }));

        let brief_line = form
            .brief_source
            .clone()
            .unwrap_or_else(|| "Finding the template…".to_string());

        let mut body = v_flex()
            .id("start-form-body")
            .flex_1()
            .overflow_y_scroll()
            .p(px(16.0))
            .gap(px(14.0))
            .child(
                v_flex()
                    .gap(px(5.0))
                    .child(self.form_label("Brief", cx))
                    .child(
                        div()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_secondary))
                            .child(format!("Briefed by {brief_line}.")),
                    )
                    .child(
                        div()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child(
                                "The instructions live in knowledge. Override the \
                                 template in your own store to change them for \
                                 everyone.",
                            ),
                    ),
            )
            .child(
                v_flex()
                    .gap(px(5.0))
                    // Projects and context, as chips searched by name.
                    .child(pickers)
                    .child(
                        div()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child(project_hint),
                    ),
            );
        if work && !selecting {
            body = body.child(
                v_flex()
                    .gap(px(5.0))
                    .child(self.form_label("Branch / worktree name", cx))
                    // Wrapped in `input_container` so it reads as an editable
                    // field; a bare SimpleInput draws no border or background
                    // and looks like static text.
                    .child(
                        okena_ui::input::input_container(&t, None)
                            .w_full()
                            .px(px(8.0))
                            .py(px(5.0))
                            .child(
                                SimpleInput::new(&form.branch_input).text_size(ui_text(13.0, cx)),
                            ),
                    )
                    .child(
                        div()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child(branch_hint),
                    ),
            );
        } else if coordinating_selection {
            body = body.child(
                v_flex()
                    .gap(px(5.0))
                    .child(self.form_label("Worktrees", cx))
                    .child(
                        div()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child(
                                "The coordinator has no worktree of its own. Each \
                                 group's worktrees are created as it starts that \
                                 group's agent.",
                            ),
                    ),
            );
        } else if work && selecting {
            // A branch per ticked task, each editable: every task gets a
            // worktree of its own on it, in every selected project.
            let rows: Vec<AnyElement> = picked
                .iter()
                .zip(&form.branch_inputs)
                .map(|(task, input)| {
                    h_flex()
                        .gap(px(8.0))
                        .items_center()
                        .child(
                            div()
                                .flex_shrink_0()
                                .w(px(90.0))
                                .overflow_hidden()
                                .text_ellipsis()
                                .text_size(ui_text_ms(cx))
                                .text_color(rgb(t.text_secondary))
                                .child(task.display_key.clone()),
                        )
                        .child(
                            okena_ui::input::input_container(&t, None)
                                .flex_1()
                                .min_w_0()
                                .px(px(8.0))
                                .py(px(5.0))
                                .child(SimpleInput::new(input).text_size(ui_text(13.0, cx))),
                        )
                        .into_any_element()
                })
                .collect();
            body = body.child(
                v_flex()
                    .gap(px(5.0))
                    .child(self.form_label("Branches / worktree names", cx))
                    .children(rows)
                    .child(
                        div()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child(
                                "Each task gets a worktree of its own on its branch, in \
                                 every selected project. The provider's own name keeps \
                                 its branch-to-issue link working.",
                            ),
                    ),
            );
        }

        Some(
            div()
                .absolute()
                .inset_0()
                .flex()
                .items_center()
                .justify_center()
                .bg(with_alpha(0x000000, 0.45))
                // Occluding: without it the wheel scrolled the task list behind the
                // dialog, and hovers and clicks reached it too.
                .occlude()
                .on_scroll(|_, _, cx| cx.stop_propagation())
                // Swallow clicks on the backdrop so they can't reach the board
                // behind it.
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    v_flex()
                        .w(px(760.0))
                        .max_h(px(620.0))
                        .rounded(px(8.0))
                        .border_1()
                        .border_color(rgb(t.border))
                        .bg(rgb(t.bg_primary))
                        .child(
                            h_flex()
                                .items_start()
                                .gap(px(8.0))
                                .px(px(16.0))
                                .py(px(12.0))
                                .border_b_1()
                                .border_color(rgb(t.border))
                                .child(
                                    v_flex()
                                        .flex_1()
                                        .min_w_0()
                                        .gap(px(2.0))
                                        .child(
                                            div()
                                                .text_size(ui_text(14.0, cx))
                                                .text_color(rgb(t.text_primary))
                                                .child(heading),
                                        )
                                        .child(
                                            div()
                                                .w_full()
                                                .overflow_hidden()
                                                .text_ellipsis()
                                                .text_size(ui_text_ms(cx))
                                                .text_color(rgb(t.text_muted))
                                                .child(subtitle),
                                        ),
                                )
                                // With the heading, matching the harness forms:
                                // leaving and starting are opposite intents and
                                // do not belong side by side.
                                .child(self.small_button(
                                    "sw-cancel",
                                    "Cancel",
                                    cx.listener(|this, _, _window, cx| this.close_start_form(cx)),
                                    cx,
                                )),
                        )
                        .child(body)
                        .child(
                            div()
                                .px(px(16.0))
                                .py(px(12.0))
                                .border_t_1()
                                .border_color(rgb(t.border))
                                .child(start_launcher),
                        ),
                )
                .into_any_element(),
        )
    }

    fn form_label(&self, text: &str, cx: &Context<Self>) -> AnyElement {
        let t = theme(cx);
        div()
            .text_size(ui_text_ms(cx))
            .text_color(rgb(t.text_secondary))
            .child(text.to_string())
            .into_any_element()
    }

    pub(super) fn render_tasks_view(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let connected = self.tasks.connection.is_connected();

        if !connected {
            return self.render_not_connected(cx);
        }

        let account = match &self.tasks.connection {
            TaskAuthState::Connected { account } => account.clone(),
            _ => None,
        };
        // The board renders the rows itself; only emptiness matters here.
        // Building a throwaway element per task would render every row twice.
        let has_rows = !self.tasks.tasks.is_empty();
        let composing = self.tasks.new_task_open && self.tasks.new_task.is_some();
        // The form stands where a task's detail stands, so the two columns
        // have to exist for it — including on a first run with no tasks yet,
        // which is exactly when someone reaches for "New task".
        let show_board = has_rows || composing || !self.task_draft_ids(cx).is_empty();
        let loading = self.tasks.loading;
        // Two or more ticked turns the detail pane into the selection; one
        // ticked is still just a task you may open.
        let picked = if show_board {
            self.checked_tasks(cx)
        } else {
            Vec::new()
        };

        let account_label = match &account {
            Some(name) => format!("{} · {name}", self.tasks.provider_display_name),
            None => self.tasks.provider_display_name.clone(),
        };
        // Same order as the Library: what the view is connected to,
        // then settings, then refresh, then the one primary action.
        let actions: Vec<AnyElement> = vec![
            div()
                .flex_shrink_0()
                .text_size(ui_text_ms(cx))
                .text_color(rgb(t.text_muted))
                .child(account_label)
                .into_any_element(),
            // Connecting and disconnecting live in Settings now: they are
            // configuration, and having them here as well meant two
            // implementations of the same thing.
            self.toolbar_icon(
                "tasks-settings",
                "icons/settings.svg",
                "Task manager settings",
                cx.listener(|this, _, _window, cx| this.open_settings("tasks", cx)),
                cx,
            ),
            self.small_button(
                "tasks-refresh",
                if loading { "Refreshing…" } else { "Refresh" },
                cx.listener(|this, _, _window, cx| this.refresh_tasks(cx)),
                cx,
            ),
            self.primary_button(
                "tasks-new",
                "New",
                cx.listener(|this, _, _window, cx| this.open_new_task(cx)),
                cx,
            ),
        ];

        v_flex()
            .size_full()
            .track_focus(&self.tasks.focus)
            // Capture, so it runs before a child takes focus for itself, and
            // only when focus is outside the view: a click here must not pull
            // the cursor out of the search box or a form field.
            .capture_any_mouse_down(cx.listener(|this, _, window, cx| {
                if !this.tasks.focus.contains_focused(window, cx) {
                    window.focus(&this.tasks.focus, cx);
                }
            }))
            .child(self.render_toolbar(actions, cx))
            .child(if show_board {
                let (active, rest) = self.board(cx);
                let fraction = self.tasks.lane_fraction;
                let board_width = self.board_width.clone();
                let active_drag = self.active_drag.clone();

                h_flex()
                    .id("tasks-board")
                    .flex_1()
                    .min_h_0()
                    // Measure the board so a drag can be converted into a
                    // fraction; without the width, a pixel delta means nothing.
                    .child(
                        canvas(
                            move |bounds, _window, _cx| {
                                *board_width.borrow_mut() = f32::from(bounds.size.width);
                            },
                            |_, _, _, _| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    .child(self.render_task_list(active, rest, fraction, cx))
                    .child({
                        let width = self.board_width.clone();
                        ResizeHandle::new(false, t.border, t.border_active, move |pos, _cx| {
                            *active_drag.borrow_mut() = Some(DragState::HarnessLane {
                                initial_mouse_x: f32::from(pos.x),
                                initial_fraction: fraction,
                                total_width: *width.borrow(),
                            });
                        })
                    })
                    .child(if composing {
                        self.render_new_task_form(1.0 - fraction, cx)
                    } else if picked.len() >= 2 {
                        self.render_selection_pane(picked, 1.0 - fraction, cx)
                    } else if self.tasks.selected_project.is_some() {
                        self.render_project_detail(1.0 - fraction, cx)
                    } else {
                        self.render_task_detail(1.0 - fraction, cx)
                    })
                    .into_any_element()
            } else {
                div()
                    .px(px(12.0))
                    .py(px(20.0))
                    .text_size(ui_text_sm(cx))
                    .text_color(rgb(t.text_secondary))
                    .child(if loading {
                        "Loading tasks…"
                    } else {
                        "No open tasks assigned to you."
                    })
                    .into_any_element()
            })
            .children(self.render_start_form(cx))
            .children(self.render_claim_refused(cx))
            .into_any_element()
    }
}

#[cfg(test)]
mod section_tests {
    // Explicit imports: `use super::*` would pull in the `gpui::*` glob, whose
    // `test` macro shadows the built-in one and recurses forever.
    use super::{
        StartStrategy, TaskSort, describe_brief_source, is_active, next_branch,
        pick_start_projects, sort_tasks,
    };
    use okena_core::tasks::{Task, TaskId, TaskKind, TaskState};

    fn ids(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_quick_start_reuses_the_last_projects() {
        let candidates = ids(&["a", "b", "c"]);
        assert_eq!(
            pick_start_projects(&ids(&["b", "c"]), Some("a"), &candidates),
            Some(ids(&["b", "c"]))
        );
    }

    #[test]
    fn a_last_project_since_removed_is_dropped() {
        let candidates = ids(&["a", "b"]);
        assert_eq!(
            pick_start_projects(&ids(&["gone", "b"]), None, &candidates),
            Some(ids(&["b"]))
        );
    }

    #[test]
    fn with_no_history_the_focused_repo_is_used() {
        let candidates = ids(&["a", "b"]);
        assert_eq!(
            pick_start_projects(&[], Some("b"), &candidates),
            Some(ids(&["b"]))
        );
    }

    #[test]
    fn focus_on_something_that_cannot_hold_worktrees_is_ignored() {
        // An agent session, say: focused, but not a repo.
        let candidates = ids(&["a"]);
        assert_eq!(
            pick_start_projects(&[], Some("session"), &candidates),
            Some(ids(&["a"]))
        );
    }

    #[test]
    fn several_repos_and_nothing_to_go_on_asks() {
        let candidates = ids(&["a", "b"]);
        assert_eq!(pick_start_projects(&[], None, &candidates), None);
        assert_eq!(pick_start_projects(&[], None, &[]), None);
    }

    fn task(key: &str, state: TaskState) -> Task {
        Task {
            id: TaskId::new("linear", key),
            display_key: key.into(),
            title: key.into(),
            description: None,
            state,
            state_name: state.label().into(),
            url: String::new(),
            branch_name: String::new(),
            updated_at: String::new(),
            kind: TaskKind::Task,
            parent_id: None,
            parent_key: None,
            labels: Vec::new(),
            groups: Vec::new(),
        }
    }

    fn keys(tasks: &[Task]) -> Vec<&str> {
        tasks.iter().map(|t| &*t.display_key).collect()
    }

    #[test]
    fn a_task_is_active_only_while_an_agent_runs_on_it() {
        assert!(is_active(1));
        assert!(is_active(3));
        assert!(!is_active(0));
    }

    #[test]
    fn the_providers_own_state_no_longer_decides_the_section() {
        // This is the change: a task Linear calls "In Progress" with nothing
        // of okena's running sits in Tasks, where its status chip says so.
        // The sections answer "is an agent on it", and only that.
        assert!(!is_active(0));
    }

    #[test]
    fn sorting_by_updated_leaves_the_providers_order_alone() {
        // Linear already returns the queue newest-first; re-deriving that from
        // a timestamp string could only disagree with it.
        let mut tasks = vec![
            task("A", TaskState::Backlog),
            task("B", TaskState::InReview),
            task("C", TaskState::Todo),
        ];
        sort_tasks(&mut tasks, TaskSort::Updated);
        assert_eq!(keys(&tasks), ["A", "B", "C"]);
    }

    #[test]
    fn sorting_by_status_puts_the_furthest_along_first() {
        let mut tasks = vec![
            task("A", TaskState::Backlog),
            task("B", TaskState::InReview),
            task("C", TaskState::Todo),
            task("D", TaskState::InProgress),
        ];
        sort_tasks(&mut tasks, TaskSort::Status);
        assert_eq!(keys(&tasks), ["B", "D", "C", "A"]);
    }

    #[test]
    fn tasks_sharing_a_status_keep_the_order_they_arrived_in() {
        // So within a status you still see the most recently updated first.
        let mut tasks = vec![
            task("A", TaskState::Todo),
            task("B", TaskState::InProgress),
            task("C", TaskState::Todo),
        ];
        sort_tasks(&mut tasks, TaskSort::Status);
        assert_eq!(keys(&tasks), ["B", "A", "C"]);
    }

    #[test]
    fn a_second_start_does_not_reuse_the_first_branch() {
        // git refuses two worktrees on one branch, so quick-starting onto the
        // provider's name a second time could only fail.
        assert_eq!(next_branch("qbl-1-thing", false), "qbl-1-thing");
        assert_eq!(next_branch("qbl-1-thing", true), "qbl-1-thing-2");
    }

    #[test]
    fn a_task_with_no_branch_name_stays_without_one() {
        // The daemon derives one; inventing "-2" here would hand it a name it
        // never chose.
        assert_eq!(next_branch("", true), "");
    }

    #[test]
    fn a_task_with_nothing_to_split_is_offered_no_choice() {
        // Two options that do the same thing is worse than no options: with
        // one child, fanning out and asking an agent to divide one thing are
        // both "one agent" with extra steps.
        assert!(StartStrategy::offered(0).is_empty());
        assert!(StartStrategy::offered(1).is_empty());
    }

    #[test]
    fn a_task_with_several_children_is_offered_all_three() {
        assert_eq!(StartStrategy::offered(2).len(), 3);
        assert_eq!(StartStrategy::offered(9)[0], StartStrategy::Single);
    }

    #[test]
    fn a_brief_source_names_what_to_edit() {
        assert_eq!(
            describe_brief_source(
                "break-down",
                &serde_json::json!({ "root": "store:acme", "path": "templates/break-down.md" })
            ),
            "`templates/break-down.md` in store:acme"
        );
        assert_eq!(
            describe_brief_source("task-start", &serde_json::json!({ "builtin": true })),
            "okena's built-in `task-start` template"
        );
    }

    #[test]
    fn a_mode_label_reads_back_as_the_strategy_it_names() {
        // The launcher hands back the label it was given, so a rename that
        // broke the round trip would silently stop the chips working.
        for strategy in StartStrategy::offered(3) {
            assert_eq!(StartStrategy::from_label(strategy.label()), Some(*strategy));
        }
        assert_eq!(StartStrategy::from_label("Nonsense"), None);
    }

    #[test]
    fn one_agent_is_what_happens_when_nobody_chooses() {
        // The strategy that has always been okena's behaviour, so a task
        // gaining children never changes what a plain click does.
        assert_eq!(StartStrategy::default(), StartStrategy::Single);
    }

    #[test]
    fn the_fan_out_hint_says_how_many_sessions_it_will_make() {
        let hint = StartStrategy::PerSubtask.hint(3);
        assert!(hint.starts_with("3 sessions"), "{hint}");
    }

    #[test]
    fn the_sort_toggle_returns_to_where_it_started() {
        assert_eq!(TaskSort::Updated.next(), TaskSort::Status);
        assert_eq!(TaskSort::Updated.next().next(), TaskSort::Updated);
    }
}

#[cfg(test)]
mod selection_tests {
    // Explicit imports: the `gpui::*` glob shadows `#[test]` with `gpui::test`.
    use super::{
        Relation, SelectionStrategy, blocking_relative, branch_map, in_list_order,
        selection_subtitle,
    };
    use std::collections::{HashMap, HashSet};

    fn hierarchy<'a>(pairs: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        let parents: HashMap<&str, &str> = pairs.iter().copied().collect();
        move |id| parents.get(id).map(|p| p.to_string())
    }

    #[test]
    fn unrelated_tasks_can_be_ticked_together() {
        let parent_of = hierarchy(&[("a1", "a")]);
        assert_eq!(blocking_relative("b", ["a", "a1"], parent_of), None);
    }

    #[test]
    fn a_ticked_parent_blocks_its_sub_tasks_at_any_depth() {
        let parent_of = hierarchy(&[("feat", "epic"), ("story", "feat")]);
        assert_eq!(
            blocking_relative("story", ["epic"], &parent_of),
            Some(("epic", Relation::Parent))
        );
        assert_eq!(
            blocking_relative("feat", ["epic"], &parent_of),
            Some(("epic", Relation::Parent))
        );
    }

    #[test]
    fn a_ticked_sub_task_blocks_its_parent() {
        let parent_of = hierarchy(&[("feat", "epic"), ("story", "feat")]);
        assert_eq!(
            blocking_relative("epic", ["other", "story"], parent_of),
            Some(("story", Relation::SubTask))
        );
    }

    #[test]
    fn a_task_does_not_block_itself() {
        // It is in the ticked set when its own box is drawn.
        let parent_of = hierarchy(&[]);
        assert_eq!(blocking_relative("a", ["a"], parent_of), None);
    }

    #[test]
    fn a_parent_cycle_ends_the_walk() {
        let parent_of = hierarchy(&[("a", "b"), ("b", "a")]);
        assert_eq!(
            blocking_relative("a", ["b"], parent_of),
            Some(("b", Relation::Parent))
        );
        let parent_of = hierarchy(&[("a", "b"), ("b", "a")]);
        assert_eq!(blocking_relative("c", ["a"], parent_of), None);
    }

    #[test]
    fn the_first_ticked_task_is_the_one_highest_in_the_list() {
        let list: Vec<String> = ["c", "a", "b"].iter().map(|s| s.to_string()).collect();
        let ticked: HashSet<String> = ["b", "c"].iter().map(|s| s.to_string()).collect();
        assert_eq!(in_list_order(&list, &ticked), ["c", "b"]);
    }

    #[test]
    fn ticked_tasks_the_list_no_longer_shows_follow_in_a_stable_order() {
        let list: Vec<String> = vec!["a".into()];
        let ticked: HashSet<String> = ["z", "a", "m"].iter().map(|s| s.to_string()).collect();
        assert_eq!(in_list_order(&list, &ticked), ["a", "m", "z"]);
    }

    #[test]
    fn a_selection_mode_label_reads_back_as_its_strategy() {
        for strategy in SelectionStrategy::ALL {
            assert_eq!(
                SelectionStrategy::from_label(strategy.label()),
                Some(strategy)
            );
        }
        assert_eq!(SelectionStrategy::from_label("One per sub-task"), None);
    }

    #[test]
    fn each_selection_mode_is_briefed_from_its_own_template() {
        assert_eq!(
            SelectionStrategy::Coordinated.template(),
            "tasks-coordinate"
        );
        // One agent is told which of its worktrees belongs to which task.
        assert_eq!(SelectionStrategy::Single.template(), "tasks-start");
        assert_eq!(SelectionStrategy::PerTask.template(), "task-start");
    }

    #[test]
    fn the_one_per_task_hint_says_how_many_sessions_it_will_make() {
        let hint = SelectionStrategy::PerTask.hint(3);
        assert!(hint.starts_with("3 sessions"), "{hint}");
    }

    #[test]
    fn the_selection_launcher_never_names_one_tasks_branch() {
        assert_eq!(
            selection_subtitle(SelectionStrategy::Single, 3, Some(1), "in okena"),
            "3 worktrees · in okena"
        );
        assert_eq!(
            selection_subtitle(SelectionStrategy::PerTask, 3, Some(2), "in okena, web"),
            "6 worktrees · in okena, web"
        );
        assert_eq!(
            selection_subtitle(SelectionStrategy::Coordinated, 3, Some(1), "in okena"),
            "The coordinator creates worktrees as it starts agents · in okena"
        );
        assert_eq!(
            selection_subtitle(SelectionStrategy::Single, 3, None, "pick where to work"),
            "A worktree per task · pick where to work"
        );
        // Nor does any hint put the work on a branch of the coordinator's own.
        for strategy in SelectionStrategy::ALL {
            let hint = strategy.hint(3);
            assert!(!hint.contains("branch of its own"), "{hint}");
        }
    }

    #[test]
    fn each_ticked_tasks_branch_is_sent_by_key_and_a_blank_one_is_left_alone() {
        let task = |key: &str| -> okena_core::tasks::Task {
            serde_json::from_value(serde_json::json!({
                "id": { "provider": "linear", "external_id": key.to_lowercase() },
                "display_key": key, "title": "t", "state": "todo", "state_name": "Todo",
                "url": "http://x", "branch_name": format!("feat/{}", key.to_lowercase()),
                "updated_at": "",
            }))
            .unwrap()
        };
        let picked = [task("QBL-12"), task("QBL-14"), task("QBL-15")];
        let names = [
            "feat/qbl-12".to_string(),
            "   ".to_string(),
            " fix/qbl-15-renamed ".to_string(),
        ];
        let map = branch_map(&picked, &names);
        assert_eq!(map.len(), 2, "{map:?}");
        assert_eq!(map["QBL-12"], "feat/qbl-12");
        assert_eq!(map["QBL-15"], "fix/qbl-15-renamed");
    }
}

#[cfg(test)]
mod lane_size_tests {
    use super::super::MIN_LANE_FRACTION;

    /// Mirrors `HarnessPane::set_lane_fraction`'s clamp, which needs a GPUI
    /// context and so can't be called directly here.
    fn clamp(f: f32) -> f32 {
        f.clamp(MIN_LANE_FRACTION, 1.0 - MIN_LANE_FRACTION)
    }

    #[test]
    fn a_lane_cannot_be_dragged_shut() {
        // Collapsing a lane to zero would hide its tasks with no way back.
        assert_eq!(clamp(0.0), MIN_LANE_FRACTION);
        assert_eq!(clamp(-3.0), MIN_LANE_FRACTION);
    }

    #[test]
    fn the_other_lane_cannot_be_dragged_shut_either() {
        assert_eq!(clamp(1.0), 1.0 - MIN_LANE_FRACTION);
        assert_eq!(clamp(4.2), 1.0 - MIN_LANE_FRACTION);
    }

    #[test]
    fn ordinary_positions_pass_through() {
        assert_eq!(clamp(0.5), 0.5);
        assert_eq!(clamp(0.25), 0.25);
    }

    #[test]
    fn both_lanes_always_fit() {
        // The lanes are sized `fraction` and `1 - fraction`, so any clamped
        // value must leave both above the minimum.
        for step in 0..=100 {
            let f = clamp(step as f32 / 100.0);
            assert!(f >= MIN_LANE_FRACTION, "todo lane too small at {f}");
            assert!(
                1.0 - f >= MIN_LANE_FRACTION - f32::EPSILON,
                "other lane too small at {f}"
            );
        }
    }
}

#[cfg(test)]
mod hierarchy_tests {
    // Explicit imports: the `gpui::*` glob shadows `#[test]` with `gpui::test`.
    use super::{order_by_hierarchy, selection_survives};
    use okena_core::tasks::{Task, TaskId, TaskKind, TaskState};

    fn task(id: &str, parent: Option<&str>) -> Task {
        Task {
            id: TaskId::new("linear", id),
            display_key: id.to_uppercase(),
            title: id.into(),
            description: None,
            state: TaskState::Todo,
            state_name: "Todo".into(),
            url: String::new(),
            branch_name: String::new(),
            updated_at: String::new(),
            kind: TaskKind::Task,
            parent_id: parent.map(str::to_string),
            parent_key: parent.map(str::to_uppercase),
            labels: Vec::new(),
            groups: Vec::new(),
        }
    }

    use std::collections::HashSet;

    fn ordered(tasks: Vec<Task>) -> Vec<super::TaskRow> {
        order_by_hierarchy(tasks, &HashSet::new())
    }

    fn ids(rows: &[super::TaskRow]) -> Vec<String> {
        rows.iter().map(|r| r.task.id.external_id.clone()).collect()
    }

    fn depths(rows: &[super::TaskRow]) -> Vec<usize> {
        rows.iter().map(|r| r.depth).collect()
    }

    #[test]
    fn children_follow_their_parent() {
        let ordered = ordered(vec![
            task("a", None),
            task("b", None),
            task("a1", Some("a")),
        ]);
        assert_eq!(ids(&ordered), ["a", "a1", "b"]);
    }

    #[test]
    fn parents_keep_their_incoming_order() {
        // The list arrives newest-activity-first; grouping must not resort it.
        let ordered = ordered(vec![task("b", None), task("a", None)]);
        assert_eq!(ids(&ordered), ["b", "a"]);
    }

    #[test]
    fn a_child_whose_parent_is_absent_stays_top_level() {
        // The parent may be in another lane, or not assigned to you at all.
        let ordered = ordered(vec![task("x", Some("missing"))]);
        assert_eq!(ids(&ordered), ["x"]);
    }

    #[test]
    fn no_task_is_ever_dropped() {
        let input = vec![
            task("a", None),
            task("a1", Some("a")),
            task("a2", Some("a")),
            task("orphan", Some("elsewhere")),
        ];
        let n = input.len();
        assert_eq!(ordered(input).len(), n);
    }

    #[test]
    fn a_task_opened_from_outside_the_list_keeps_its_selection() {
        let listed = vec![task("a", None)];
        let opened = task("closed-epic", None);
        assert!(selection_survives("closed-epic", &listed, Some(&opened)));
        assert!(selection_survives("a", &listed, None));
        // A selection that is neither listed nor opened still goes.
        assert!(!selection_survives("gone", &listed, Some(&opened)));
    }

    #[test]
    fn a_whole_subtree_stays_together() {
        // The bug this replaced: a one-level pass emitted the epic and its
        // features, then dumped the features' stories at the very end.
        let ordered = ordered(vec![
            task("epic", None),
            task("feat", Some("epic")),
            task("story", Some("feat")),
            task("other", None),
        ]);
        assert_eq!(ids(&ordered), ["epic", "feat", "story", "other"]);
        assert_eq!(depths(&ordered), [0, 1, 2, 0]);
    }

    #[test]
    fn a_subtree_shares_its_roots_colour_family() {
        let ordered = ordered(vec![
            task("epic", None),
            task("feat", Some("epic")),
            task("story", Some("feat")),
            task("other", None),
        ]);
        let families: Vec<&str> = ordered.iter().map(|r| r.family.as_str()).collect();
        assert_eq!(families, ["epic", "epic", "epic", "other"]);
    }

    #[test]
    fn a_parent_cycle_terminates_and_keeps_every_task() {
        // Provider data could name each other as parent; the render must not
        // hang or drop rows.
        let mut a = task("a", Some("b"));
        let b = task("b", Some("a"));
        a.parent_id = Some("b".into());
        let ordered = ordered(vec![a, b]);
        assert_eq!(ordered.len(), 2);
    }

    #[test]
    fn a_collapsed_parent_hides_its_subtree_but_stays_visible() {
        let mut collapsed = HashSet::new();
        collapsed.insert("epic".to_string());
        let rows = order_by_hierarchy(
            vec![
                task("epic", None),
                task("feat", Some("epic")),
                task("story", Some("feat")),
                task("other", None),
            ],
            &collapsed,
        );
        // The epic itself remains — collapsing hides descendants, not the row.
        assert_eq!(ids(&rows), ["epic", "other"]);
    }

    #[test]
    fn collapsing_a_middle_level_keeps_its_ancestors() {
        let mut collapsed = HashSet::new();
        collapsed.insert("feat".to_string());
        let rows = order_by_hierarchy(
            vec![
                task("epic", None),
                task("feat", Some("epic")),
                task("story", Some("feat")),
            ],
            &collapsed,
        );
        assert_eq!(ids(&rows), ["epic", "feat"]);
    }

    #[test]
    fn only_parents_are_foldable() {
        let rows = ordered(vec![task("epic", None), task("feat", Some("epic"))]);
        assert!(rows[0].has_children, "an epic with a child folds");
        assert!(!rows[1].has_children, "a leaf does not");
    }

    #[test]
    fn a_collapsed_parent_still_reports_children() {
        // Otherwise its chevron would vanish once collapsed, with no way back.
        let mut collapsed = HashSet::new();
        collapsed.insert("epic".to_string());
        let rows = order_by_hierarchy(
            vec![task("epic", None), task("feat", Some("epic"))],
            &collapsed,
        );
        assert!(rows[0].has_children);
    }

    #[test]
    fn siblings_stay_in_order_under_their_parent() {
        let ordered = ordered(vec![
            task("a", None),
            task("a1", Some("a")),
            task("a2", Some("a")),
        ]);
        assert_eq!(ids(&ordered), ["a", "a1", "a2"]);
    }
}

#[cfg(test)]
mod launcher_tests {
    // Explicit imports: the `gpui::*` glob shadows `#[test]` with `gpui::test`.
    use super::{SessionKind, TaskAction, TaskHelper, TaskLinks, listed_sessions};

    #[test]
    fn the_launcher_offers_the_three_things_an_agent_can_do_with_a_task() {
        let labels: Vec<&str> = TaskAction::ALL.iter().map(|a| a.label()).collect();
        assert_eq!(labels, ["Start work", "Refine", "Break down"]);
        // Each reads back from the id the launcher hands back.
        for action in TaskAction::ALL {
            assert_eq!(TaskAction::from_id(action.id()), Some(action));
        }
        assert_eq!(TaskAction::from_id("nonsense"), None);
    }

    #[test]
    fn each_kind_keeps_the_brief_it_had_on_a_card_of_its_own() {
        assert_eq!(TaskAction::StartWork.helper(), None);
        assert_eq!(TaskAction::Refine.helper(), Some(TaskHelper::Refine));
        assert_eq!(TaskAction::BreakDown.helper(), Some(TaskHelper::BreakDown));
        assert_eq!(TaskAction::Refine.helper().map(|h| h.flow()), Some("task-refine"));
        assert_eq!(TaskAction::BreakDown.helper().map(|h| h.flow()), Some("break-down"));
    }

    #[test]
    fn it_starts_the_work_until_the_work_has_started() {
        assert_eq!(TaskAction::default_for(false), TaskAction::StartWork);
        assert_eq!(TaskAction::default_for(true), TaskAction::Refine);
    }

    #[test]
    fn titles_and_hints_follow_what_the_task_already_has() {
        assert_eq!(TaskAction::StartWork.title(false, false), "Start work");
        assert_eq!(TaskAction::StartWork.title(true, false), "Start another run");
        assert_eq!(TaskAction::BreakDown.title(false, false), "Break down with agent");
        assert_eq!(TaskAction::BreakDown.title(false, true), "Refine sub-tasks");
        assert_eq!(TaskAction::Refine.title(true, true), "Refine with agent");
        // Start work's line names the branch, which only the caller knows.
        assert_eq!(TaskAction::StartWork.hint(false), None);
        assert!(TaskAction::Refine.hint(false).is_some());
        assert_ne!(
            TaskAction::BreakDown.hint(false),
            TaskAction::BreakDown.hint(true)
        );
    }

    #[test]
    fn every_session_on_a_task_is_listed_with_what_it_was_started_to_do() {
        let links = TaskLinks {
            open_target: Some("work-b".into()),
            work_sessions: vec!["work-a".into(), "work-b".into()],
            refines: vec!["refine-1".into()],
            breakdowns: vec!["split-1".into(), "split-2".into()],
            ..Default::default()
        };
        assert_eq!(
            listed_sessions(&links),
            vec![
                ("work-a".to_string(), SessionKind::Implementation),
                ("work-b".to_string(), SessionKind::Implementation),
                ("refine-1".to_string(), SessionKind::Refinement),
                ("split-1".to_string(), SessionKind::BreakDown),
                ("split-2".to_string(), SessionKind::BreakDown),
            ]
        );
        let labels: Vec<&str> = [
            SessionKind::Implementation,
            SessionKind::Refinement,
            SessionKind::BreakDown,
        ]
        .iter()
        .map(|k| k.label())
        .collect();
        assert_eq!(labels, ["implementation", "refinement", "break-down"]);
    }

    #[test]
    fn work_in_plain_worktrees_still_shows_where_it_is() {
        let links = TaskLinks {
            open_target: Some("acme-api-ENG-123".into()),
            ..Default::default()
        };
        assert_eq!(
            listed_sessions(&links),
            vec![("acme-api-ENG-123".to_string(), SessionKind::Implementation)]
        );
        assert!(listed_sessions(&TaskLinks::default()).is_empty());
    }
}
