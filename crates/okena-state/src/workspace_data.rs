//! Persistent workspace data — projects, folders, layouts.

use crate::hooks_config::HooksConfig;
use okena_core::worktree_setup::{AssignedPort, WorktreeSetup};
use crate::window_state::WindowState;
use okena_core::shell::ShellType;
use okena_core::theme::FolderColor;
use okena_layout::LayoutNode;
use serde::{Deserialize, Serialize};
use std::collections::HashMap;

/// A folder that groups projects in the sidebar
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct FolderData {
    pub id: String,
    pub name: String,
    /// Ordered project IDs inside this folder
    pub project_ids: Vec<String>,
    #[serde(default)]
    pub folder_color: FolderColor,
    /// The space this folder belongs to. Folders group projects *inside* one
    /// space's list; a space is above them, so each space has its own.
    /// Missing means Default, which is what every folder written before
    /// spaces existed is.
    #[serde(default = "default_space")]
    pub space_id: String,
}

/// The space an item with no recorded one belongs to.
///
/// Everything a profile had before spaces is in Default and nothing moves —
/// this serde default is what makes that true for a `workspace.json` written
/// by an older build.
fn default_space() -> String {
    okena_core::spaces::DEFAULT_SPACE_ID.to_string()
}

impl ProjectData {
    /// Whether this project is an agent session rather than a repo.
    ///
    /// Agent sessions are created at the configured projects root when a task
    /// spans several repos, so one agent can see every worktree it was handed.
    /// They are identified by carrying a task link while not themselves being a
    /// worktree — a plain project has no task, and a task's worktree has
    /// `worktree_info`. Derived rather than stored so an existing workspace
    /// gains the distinction without a migration.
    pub fn is_agent_session(&self) -> bool {
        self.task_ref.is_some() && self.worktree_info.is_none()
    }

    /// Every task this project was started for: its own, then the others it
    /// covers.
    pub fn linked_tasks(&self) -> impl Iterator<Item = &okena_core::tasks::TaskRef> {
        self.task_ref.iter().chain(self.also_tasks.iter())
    }

    /// Whether this project was started for the task with provider id
    /// `external_id`, as its own task or one of the others it covers.
    pub fn works_on(&self, external_id: &str) -> bool {
        self.linked_tasks().any(|t| t.id.external_id == external_id)
    }

    /// Whether this is an open agent session doing the work on the task
    /// `external_id`: what "one agent per task" counts (`okena_core::claims`).
    ///
    /// A coordinator over picked tasks is linked to every one of them and
    /// works on none (it keeps `repo_ids`, having no worktree); one an agent
    /// started is always doing its tasks. Helpers (refine, break down, a new
    /// agent in a group) are free-form sessions, not work.
    pub fn is_work_on(&self, external_id: &str) -> bool {
        self.is_agent_session()
            && !self.is_closed()
            && self.works_on(external_id)
            && self.purpose() == Some(okena_core::harness::AgentPurpose::Work)
            && (self.repo_ids.is_empty() || self.started_by.is_some())
    }

    /// Whether this project is a spec-writing session.
    ///
    /// Stored rather than derived from the project's name: the name is a slug
    /// the user can rename, and a session that stops being recognizable because
    /// someone retitled it would silently fall out of the Library.
    pub fn is_spec_session(&self) -> bool {
        self.spec_change.is_some()
    }

    /// Whether this project is a knowledge-writing session.
    pub fn is_knowledge_session(&self) -> bool {
        self.knowledge_root.is_some()
    }

    /// Whether this project is an agent drafting a task that does not exist
    /// yet.
    pub fn is_task_draft_session(&self) -> bool {
        self.task_draft.is_some()
    }

    /// Whether this project is a free-form agent session the user configured.
    pub fn is_custom_session(&self) -> bool {
        self.custom_session.is_some()
    }

    /// What an agent session was started to do, or `None` for a plain project.
    ///
    /// Derived from the markers rather than stored, because every one of them
    /// is already stored and a fifth field saying which of the four is set
    /// could only ever disagree with them.
    ///
    /// Order matters: a breakdown carries both `custom_session` and
    /// `task_ref`, and a work session carries `task_ref` alone, so the
    /// narrower markers have to be checked first.
    /// The agent command an agent session was launched with (its shell's
    /// program, e.g. `claude`), or `None` for a plain project or a session
    /// that runs only a shell. What another agent on the same work starts
    /// when nobody picked one.
    pub fn agent_command(&self) -> Option<&str> {
        self.agent_role()?;
        match &self.default_shell {
            Some(ShellType::Custom { path, .. }) if !path.trim().is_empty() => Some(path.as_str()),
            _ => None,
        }
    }

    pub fn agent_role(&self) -> Option<AgentRole> {
        use okena_core::harness::AgentPurpose;
        // A session refining a document carries only a goal, which on its own
        // would read as free-form.
        match self.agent_purpose {
            Some(AgentPurpose::SpecDraft { .. } | AgentPurpose::SpecEdit { .. }) => {
                return Some(AgentRole::Spec);
            }
            // A freeform origin's documents are docs too, so its sessions
            // share the badge.
            Some(
                AgentPurpose::KnowledgeDraft { .. }
                | AgentPurpose::KnowledgeEdit { .. }
                | AgentPurpose::FreeformDraft { .. }
                | AgentPurpose::FreeformEdit { .. },
            ) => {
                return Some(AgentRole::Knowledge);
            }
            _ => {}
        }
        if self.spec_change.is_some() {
            return Some(AgentRole::Spec);
        }
        if self.knowledge_root.is_some() {
            return Some(AgentRole::Knowledge);
        }
        if self.project_scan.is_some() {
            return Some(AgentRole::Scan);
        }
        // Drafting a ticket, or reshaping one that exists — both are agents
        // working *on* the ticket rather than on the work it describes.
        if self.task_draft.is_some() {
            return Some(AgentRole::Task);
        }
        if self.custom_session.is_some() {
            return Some(if self.task_ref.is_some() {
                AgentRole::Task
            } else {
                AgentRole::Custom
            });
        }
        self.is_agent_session().then_some(AgentRole::Implement)
    }

    /// What this session was started for, and on what.
    ///
    /// The stored purpose when there is one. A session started before purposes
    /// were stored gets the one its markers meant then, so every card keeps
    /// listing what it listed: any helper on a ticket was a breakdown, a spec
    /// session drafted its change, and a knowledge session wrote into its
    /// root. The spec root was never stored, so such a draft names none.
    pub fn purpose(&self) -> Option<okena_core::harness::AgentPurpose> {
        use okena_core::harness::AgentPurpose;
        if let Some(purpose) = &self.agent_purpose {
            return Some(purpose.clone());
        }
        if let Some(change) = &self.spec_change {
            return Some(AgentPurpose::SpecDraft {
                root: String::new(),
                change: change.clone(),
            });
        }
        if let Some(root) = &self.knowledge_root {
            return Some(AgentPurpose::KnowledgeDraft { root: root.clone() });
        }
        if self.project_scan.is_some() || self.task_draft.is_some() {
            return None;
        }
        if self.custom_session.is_some() {
            return self.task_ref.is_some().then_some(AgentPurpose::Breakdown);
        }
        self.is_agent_session().then_some(AgentPurpose::Work)
    }

    /// Whether this agent session was closed, and so belongs in the history
    /// rather than the Agents list. See [`ProjectData::closed_at`].
    pub fn is_closed(&self) -> bool {
        self.closed_at.is_some()
    }

    /// Whether this project is any kind of agent session.
    ///
    /// Both kinds are rooted above the repos rather than in one, so anything
    /// that lists sessions apart from repos wants this rather than either half.
    pub fn is_any_agent_session(&self) -> bool {
        self.is_agent_session()
            || self.is_spec_session()
            || self.is_custom_session()
            || self.is_knowledge_session()
            || self.is_task_draft_session()
    }

    /// The OpenSpec change this session works on: the one linked to it
    /// (`AgentSessionState::spec`), else the one it drafts. What groups the
    /// agents on one change in the Agents list.
    pub fn spec_key(&self) -> Option<&str> {
        self.agent
            .as_ref()
            .and_then(|a| a.spec.as_ref())
            .and_then(|link| link.change.as_deref())
            .or(self.spec_change.as_deref())
            .filter(|change| !change.trim().is_empty())
    }

    /// Which of this session's panes runs its own agent, and which other
    /// panes run agents of their own ("pane agents"), given which terminals
    /// run an agent at all. See [`crate::agent_groups::split_panes`].
    pub fn pane_split(&self, runs_agent: impl Fn(&str) -> bool) -> crate::agent_groups::PaneSplit {
        let Some(layout) = self.layout.as_ref() else {
            return crate::agent_groups::PaneSplit::default();
        };
        crate::agent_groups::split_panes(
            layout.agent_terminal_path().is_some(),
            layout.agent_terminal_id().as_deref(),
            &layout.collect_terminal_ids(),
            runs_agent,
        )
    }

    /// The shell a pane that inherits (`ShellType::Default`) takes from this
    /// project, before the global setting.
    ///
    /// An agent session's `default_shell` is its agent's launch, and only the
    /// agent's own pane runs it: every other pane there — a split, a new tab,
    /// one opened after the agent stopped — is an ordinary terminal on the
    /// global default shell.
    pub fn inherited_shell(&self, agent_pane: bool) -> Option<&ShellType> {
        if self.is_any_agent_session() && !agent_pane {
            return None;
        }
        self.default_shell.as_ref()
    }

    /// The shell `terminal_id` runs: its pane's own, or the one it inherits —
    /// resolved the way the spawn resolves it.
    pub fn terminal_shell(&self, terminal_id: &str) -> ShellType {
        let (node_shell, agent_pane) = self
            .layout
            .as_ref()
            .and_then(|layout| {
                let path = layout.find_terminal_path(terminal_id)?;
                layout.get_at_path(&path).cloned()
            })
            .and_then(|node| match node {
                LayoutNode::Terminal {
                    shell_type, agent, ..
                } => Some((shell_type, agent)),
                _ => None,
            })
            .unwrap_or_default();
        match node_shell {
            ShellType::Default => self
                .inherited_shell(agent_pane)
                .cloned()
                .unwrap_or_default(),
            explicit => explicit,
        }
    }

    /// The agent this session's agent pane runs, by the command okena
    /// launches there — known whether the agent is running or stopped.
    pub fn agent_pane_agent(&self) -> Option<String> {
        let layout = self.layout.as_ref()?;
        let path = layout.agent_terminal_path()?;
        let LayoutNode::Terminal { shell_type, .. } = layout.get_at_path(&path)? else {
            return None;
        };
        let shell = match shell_type {
            ShellType::Default => self.inherited_shell(true)?.clone(),
            explicit => explicit.clone(),
        };
        okena_core::agents::detect_session_agent(&shell, None, true)
    }

    /// The agent `terminal_id` runs, if okena can tell: a known agent by its
    /// command or title, or in an agent session whatever command it launched.
    pub fn terminal_agent(&self, terminal_id: &str, title: Option<&str>) -> Option<String> {
        okena_core::agents::detect_session_agent(
            &self.terminal_shell(terminal_id),
            title,
            self.is_any_agent_session(),
        )
    }
}

/// What an agent session was started to do.
///
/// The kinds okena can tell apart, which is what a reader scanning a mixed
/// list needs — not every distinction okena makes internally. Drafting a
/// ticket, breaking one down and updating one are all [`AgentRole::Task`]:
/// they differ in what the agent does to the ticket, not in what it is for,
/// and three badges for that would be noise in a sidebar.
///
/// Testing and review agents will be their own variants when they exist.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AgentRole {
    /// Doing the work a ticket describes, in its worktrees.
    Implement,
    /// Writing or reshaping a ticket: drafting a new one, breaking one down,
    /// filling one in.
    Task,
    /// Drafting an OpenSpec change.
    Spec,
    /// Writing into a knowledge root, or the documents of a freeform origin.
    Knowledge,
    /// Mapping a repository, or finding the links between several.
    Scan,
    /// A free-form session against a goal the user typed.
    Custom,
}

impl AgentRole {
    /// The word on the row's badge. Short, because it sits before a name that
    /// needs the width more.
    pub const fn badge(self) -> &'static str {
        match self {
            AgentRole::Implement => "build",
            AgentRole::Task => "task",
            AgentRole::Spec => "spec",
            AgentRole::Knowledge => "docs",
            AgentRole::Scan => "scan",
            AgentRole::Custom => "agent",
        }
    }

    /// The suffix okena used to append to these sessions' names.
    ///
    /// Kept only to strip it back off: the badge says the same thing, and a
    /// row reading "add-login (spec)" beside a badge reading "spec" says it
    /// twice. New sessions are not given one; sessions created before this
    /// still carry it in a name that is now the user's to rename.
    pub const fn legacy_name_suffix(self) -> Option<&'static str> {
        match self {
            AgentRole::Spec => Some(" (spec)"),
            AgentRole::Implement | AgentRole::Task | AgentRole::Custom => Some(" (agent)"),
            AgentRole::Knowledge | AgentRole::Scan => None,
        }
    }
}

/// The main workspace data structure (serializable)
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorkspaceData {
    /// Local conversation history survives terminal and project removal.
    #[serde(
        default,
        skip_serializing_if = "okena_core::agent_session::AgentSessionHistory::is_empty"
    )]
    pub agent_session_history: okena_core::agent_session::AgentSessionHistory,
    /// Schema version for migration support
    #[serde(default = "default_workspace_version")]
    pub version: u32,
    pub projects: Vec<ProjectData>,
    pub project_order: Vec<String>,
    /// Folders for grouping projects
    #[serde(default)]
    pub folders: Vec<FolderData>,
    /// Service panel heights in pixels (project_id -> height)
    #[serde(default)]
    pub service_panel_heights: HashMap<String, f32>,
    /// Hook panel heights in pixels (project_id -> height)
    #[serde(default)]
    pub hook_panel_heights: HashMap<String, f32>,
    /// Filter/UI state for the main window. Always present — schema invariant
    /// is that closing main quits the app, so a default `WindowState` is
    /// produced on missing/corrupt input.
    #[serde(default)]
    pub main_window: WindowState,
    /// Filter/UI state for any extra windows open at save time. Empty in the
    /// single-window case.
    #[serde(default)]
    pub extra_windows: Vec<WindowState>,
    /// Checkout roots of linked worktrees the user removed from the sidebar
    /// while the checkout stayed on disk. Worktree discovery skips these, so
    /// untracking one sticks instead of being undone by the next scan. An
    /// entry is pruned once its directory is gone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub dismissed_worktree_paths: Vec<String>,
}

impl WorkspaceData {
    /// An empty workspace: no projects, no folders. Used as the GUI client's
    /// starting state in `--daemon-client` mode — the daemon owns the real
    /// workspace and its projects arrive via the mirror snapshot
    /// (`apply_remote_snapshot`), so the client must not seed a default project.
    pub fn empty() -> Self {
        WorkspaceData {
            agent_session_history: Default::default(),
            dismissed_worktree_paths: Vec::new(),
            version: default_workspace_version(),
            projects: Vec::new(),
            project_order: Vec::new(),
            folders: Vec::new(),
            service_panel_heights: HashMap::new(),
            hook_panel_heights: HashMap::new(),
            main_window: WindowState::default(),
            extra_windows: Vec::new(),
        }
    }
}

/// Metadata for worktree projects.
///
/// `main_repo_path` and `branch_name` are kept only for backward-compatible
/// deserialization of old workspace.json files; both are resolved dynamically
/// from the parent project and git at runtime.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WorktreeMetadata {
    /// ID of the main repo project
    pub parent_project_id: String,
    /// Optional color override for this worktree (when None, inherits parent's color)
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub color_override: Option<FolderColor>,
    /// Whether the user renamed this worktree. A worktree is shown under its
    /// live git branch until renamed; after that the stored name wins.
    #[serde(default)]
    pub custom_name: bool,
    /// Deprecated: resolved dynamically from parent project path.
    #[serde(default, skip_serializing)]
    #[allow(dead_code)]
    pub main_repo_path: String,
    /// The checkout root. NOT interchangeable with `project.path`: a monorepo
    /// worktree's project is a subdirectory of it. Empty on rows written before
    /// it was persisted — `persistence::worktree_checkout_path` handles that.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub worktree_path: String,
    /// Deprecated: read from git at runtime.
    #[serde(default, skip_serializing)]
    #[allow(dead_code)]
    pub branch_name: String,
}

/// Status of a hook terminal in the service panel.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub enum HookTerminalStatus {
    Running,
    Succeeded,
    Failed { exit_code: i32 },
}

/// Entry for a hook terminal displayed in the service panel.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct HookTerminalEntry {
    pub label: String,
    pub status: HookTerminalStatus,
    /// Which hook triggered this terminal (e.g. "on_project_open").
    pub hook_type: String,
    /// The full command string with env vars baked in (ready to re-execute).
    pub command: String,
    /// Working directory for the hook command.
    pub cwd: String,
    /// Unix seconds at which the hook reached a terminal status, or `None`
    /// while it is still running (and on entries written before this field
    /// existed). Used to evict the oldest finished hooks — a finished hook
    /// holds a full terminal grid in the daemon and in every client mirroring
    /// it, and nothing else ever removes one.
    #[serde(default)]
    pub finished_at: Option<u64>,
}

/// Wall-clock seconds since the Unix epoch, for stamping `finished_at`.
pub fn now_unix_seconds() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

impl HookTerminalStatus {
    /// Project onto the wire mirror (`okena-core` can't reference this enum).
    pub fn to_api(&self) -> okena_core::api::ApiHookTerminalStatus {
        use okena_core::api::ApiHookTerminalStatus as A;
        match self {
            HookTerminalStatus::Running => A::Running,
            HookTerminalStatus::Succeeded => A::Succeeded,
            HookTerminalStatus::Failed { exit_code } => A::Failed {
                exit_code: *exit_code,
            },
        }
    }

    /// Reconstruct from the wire mirror.
    pub fn from_api(api: &okena_core::api::ApiHookTerminalStatus) -> Self {
        use okena_core::api::ApiHookTerminalStatus as A;
        match api {
            A::Running => HookTerminalStatus::Running,
            A::Succeeded => HookTerminalStatus::Succeeded,
            A::Failed { exit_code } => HookTerminalStatus::Failed {
                exit_code: *exit_code,
            },
        }
    }
}

impl HookTerminalEntry {
    /// Project onto the wire mirror, inlining the map key as `terminal_id`.
    pub fn to_api(&self, terminal_id: String) -> okena_core::api::ApiHookTerminalEntry {
        okena_core::api::ApiHookTerminalEntry {
            terminal_id,
            label: self.label.clone(),
            status: self.status.to_api(),
            hook_type: self.hook_type.clone(),
            command: self.command.clone(),
            cwd: self.cwd.clone(),
            finished_at: self.finished_at,
        }
    }

    /// Reconstruct the `(terminal_id, entry)` pair from the wire mirror.
    pub fn from_api(api: &okena_core::api::ApiHookTerminalEntry) -> (String, Self) {
        (
            api.terminal_id.clone(),
            HookTerminalEntry {
                label: api.label.clone(),
                status: HookTerminalStatus::from_api(&api.status),
                hook_type: api.hook_type.clone(),
                command: api.command.clone(),
                cwd: api.cwd.clone(),
                finished_at: api.finished_at,
            },
        )
    }
}

/// A single project with its layout tree
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct ProjectData {
    pub id: String,
    pub name: String,
    pub path: String,
    /// The space this project belongs to — and, since an agent session *is* a
    /// project, the space its agent belongs to. Missing means Default.
    #[serde(default = "default_space")]
    pub space_id: String,
    /// Layout tree for terminal panes. None means project is a bookmark without terminals.
    pub layout: Option<LayoutNode>,
    #[serde(default)]
    pub terminal_names: HashMap<String, String>,
    /// User-set status of this project / worktree: a board column id. A manual
    /// label, independent of any agent status its terminals report. Resolves
    /// against the global board columns in settings; an id with no column
    /// renders as unassigned. `None` for every project that never had one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    #[serde(default)]
    pub hidden_terminals: HashMap<String, bool>,
    /// Optional worktree metadata (only set for worktree projects)
    #[serde(default)]
    pub worktree_info: Option<WorktreeMetadata>,
    /// Ordered list of worktree child project IDs (for parent projects)
    #[serde(default)]
    pub worktree_ids: Vec<String>,
    /// The task this project was started for, when it came from the harness.
    ///
    /// Set on a worktree created via "start work on this task"; `None` for every
    /// ordinary project. Denormalized (key/title/url, not just the id) so the
    /// sidebar can label the worktree without a provider round-trip or a network
    /// connection — see [`okena_core::tasks::TaskRef`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_ref: Option<okena_core::tasks::TaskRef>,
    /// Other tasks this project was started for, beside `task_ref`.
    ///
    /// One agent can be put on several tasks at once. `task_ref` stays the one
    /// the branch and the session are named after — and the one a teardown or
    /// a second run keys on — while these make the project count as work on
    /// each of the others too.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub also_tasks: Vec<okena_core::tasks::TaskRef>,
    /// The repositories a session was given, by project id, when it has no
    /// worktrees to say so.
    ///
    /// A coordinator over picked tasks creates no checkout of its own, yet the
    /// agents it starts must work in the repos the user chose for the run.
    /// Empty for everything else, whose repos are its worktrees' parents.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub repo_ids: Vec<String>,
    /// The agent session that started this one, by project id.
    ///
    /// Set when an agent starts another through `okena_start_work`, which is
    /// what makes the new session its sub-agent. The tickets cannot say so:
    /// a coordinator over picked tasks starts agents on tickets that are not
    /// children of its own, and the lists would show them loose.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub started_by: Option<String>,
    /// Agent-reported state for this session: status and produced assets.
    ///
    /// Written by agents through okena's MCP server, never by the UI. Lives on
    /// the project so it dies with the session rather than leaking into a map
    /// nothing prunes.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent: Option<okena_core::harness::AgentSessionState>,
    /// The OpenSpec change this session is drafting, if it is a spec session.
    ///
    /// Holds the change's directory name, which is its identity in OpenSpec, so
    /// the Library can tie a running agent back to the change it is writing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub spec_change: Option<String>,
    /// The title a task-drafting session is working towards, if it is one.
    ///
    /// A task-create agent has no task to point at yet — that is what it is
    /// for — so it cannot be recognized by `task_ref` like the others. This
    /// holds whatever the user typed, which is also what the placeholder row
    /// in the task list has to show.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub task_draft: Option<String>,
    /// The knowledge root this session is writing into, if it is one.
    ///
    /// Holds the root's key. Stored rather than derived from the session's
    /// goal text for the same reason `spec_change` is: a session that stopped
    /// being recognizable because someone reworded it would silently fall out
    /// of the Library.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub knowledge_root: Option<String>,
    /// What a scanning session maps, if it is one: the repository's name
    /// for a map scan, the repositories' names for a links scan.
    ///
    /// Stored for the same reason `knowledge_root` is: the goal text of a
    /// session is not something to recognize it by.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_scan: Option<String>,
    /// What a free-form agent session was started to do.
    ///
    /// The third kind of session, alongside task work and spec writing: one the
    /// user configured themselves rather than deriving from a task or a change.
    /// Holds their own description of the goal, which is all okena knows about
    /// what it is for.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub custom_session: Option<String>,
    /// What the session was started for, and on what — which card started it.
    ///
    /// Stored, unlike the role, because the markers cannot say it: a breakdown
    /// and a refine of the same ticket carry identical ones. `None` on sessions
    /// started before it existed; read it through [`ProjectData::purpose`],
    /// which works those out from their markers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_purpose: Option<okena_core::harness::AgentPurpose>,
    /// The projects an agent session was pointed at, by id: the ones chosen
    /// in its launcher, and those owning the context it was handed.
    ///
    /// What its own context lookups (`okena_context_search`,
    /// `okena_context_read`) are scoped to — together with the stores those
    /// projects follow. Stored because a free-form session keeps no other
    /// record of them, and the scope must survive a daemon restart.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub context_projects: Vec<String>,
    /// When an agent session was closed, in Unix millis; `None` while it is
    /// open.
    ///
    /// Only the session panel's Close sets it: an agent that exits or is
    /// stopped stays open. A closed session leaves the Agents list for its
    /// history, keeping its record, worktrees and tracked PRs, and reopening
    /// it clears this. Persisted so it stays closed across restarts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub closed_at: Option<u64>,
    /// What the session's agent has used so far: its tokens, and its cost where
    /// the agent CLI reports one.
    ///
    /// Written by the daemon, which reads it from the agent CLI's own records
    /// while the agent runs. Persisted so a stopped or closed session still
    /// shows what it used, after the files it was read from are gone too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_usage: Option<okena_core::agent_usage::AgentUsage>,
    /// Folder icon color for this project
    #[serde(default)]
    pub folder_color: FolderColor,
    /// Per-project lifecycle hooks (overrides global settings)
    #[serde(default)]
    pub hooks: HooksConfig,
    /// What a new worktree of this project is set up with, on top of the
    /// repository's `okena.yaml` (`docs/reference/worktrees.md`). Per field,
    /// a non-empty value here wins over the repository's.
    #[serde(default, skip_serializing_if = "WorktreeSetup::is_empty")]
    pub worktree_setup: WorktreeSetup,
    /// The ports this worktree was given by its setup. Held here so they
    /// survive a restart and are free again once the worktree's row is gone.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub worktree_ports: Vec<AssignedPort>,
    /// Connection ID for remote projects (links to RemoteConnectionManager)
    #[serde(default)]
    pub connection_id: Option<String>,
    /// Saved terminal IDs for services (service_name -> terminal_id)
    /// Used to reconnect to persistent sessions across restarts
    #[serde(default)]
    pub service_terminals: HashMap<String, String>,
    /// Per-terminal AI agent session (terminal_id -> session) captured in-band
    /// via the agent-status OSC `lbl=`. Persisted so a pane can offer to resume
    /// its agent (`claude --resume <id>`, …) after a restart. Harness-agnostic:
    /// the session's `agent` field selects which harness resumes it.
    #[serde(default)]
    pub agent_sessions: HashMap<String, okena_core::agent_session::AgentSession>,
    /// Per-project default shell (overrides global default when ShellType::Default is used)
    #[serde(default)]
    pub default_shell: Option<ShellType>,
    /// Hook terminals displayed in the service panel (persisted across restarts)
    #[serde(default)]
    pub hook_terminals: HashMap<String, HookTerminalEntry>,
    /// Whether this project is pinned to the top of the activity-sorted view.
    /// Pinned projects keep their stable manual order; only non-pinned projects
    /// are reordered by activity. See [`crate::window_state::ProjectSortMode`].
    /// For an agent session it is the pin of the Agents list instead, which
    /// holds in either of that list's sorts. See [`crate::agent_order`].
    #[serde(default)]
    pub pinned: bool,
    /// Unix-millis timestamp of the project's last meaningful activity
    /// (focus, a finished command, or a bell/notification from one of its
    /// terminals). Drives the ordering of the activity-sorted view. `None`
    /// means no activity has been recorded yet (e.g. a freshly loaded
    /// workspace). Persisted so the activity view is sensible right after a
    /// restart rather than all-equal. NOT bumped on raw terminal output —
    /// output volume is deliberately not treated as activity.
    #[serde(default)]
    pub last_activity_at: Option<u64>,
    /// Explicit "worktree is still being checked out on disk" marker. Set while
    /// the optimistic create registers the row (layout `None`, no terminals) and
    /// cleared once the checkout finalizes or rolls back. Persisted so a daemon
    /// killed mid-create can distinguish a genuinely interrupted checkout from a
    /// deliberate `layout: None` bookmark (both otherwise look identical), and
    /// mirrored over the wire so clients render the "Setting up worktree…"
    /// placeholder instead of the empty-bookmark state.
    #[serde(default)]
    pub is_creating: bool,
    /// Transient "a before_worktree_remove hook-gated close is in progress"
    /// marker. Set by the daemon while it runs the before-remove hook + removal
    /// and cleared when the close is aborted (hook failed / hook terminal
    /// dismissed); mirrored over the wire so thin clients render the dimmed
    /// "Closing…" row authoritatively instead of relying only on client-local
    /// optimistic state that never heals on abort.
    ///
    /// Deliberately NOT persisted (`serde(skip)`), unlike `is_creating`: closing
    /// is a live operation with no restart self-heal (the pending-close tracker
    /// is in-memory only), so a daemon that died mid-close must not reload a
    /// project stranded "Closing…" forever.
    #[serde(skip)]
    pub is_closing: bool,
    /// Latest progress line for an in-flight clone, e.g. `Receiving objects:
    /// 42%`. Only ever set while `is_creating`; mirrored over the wire so thin
    /// clients show the same thing as the desktop.
    ///
    /// Not persisted, for the same reason as `is_closing`: it describes a live
    /// process, and reloading a stale percentage after a restart would claim
    /// progress that nothing is making.
    #[serde(skip)]
    pub creating_progress: Option<String>,
    /// Verification runs this session's agents reported over MCP, oldest first.
    ///
    /// Not persisted, for the same reason as `is_closing`: a run describes an
    /// agent working now, and one reloaded after a restart would show a step
    /// "running" that nothing is running. Mirrored over the wire so every
    /// client watches the same run. On the project so the runs go with the
    /// session instead of leaking into a map nothing prunes.
    #[serde(skip)]
    pub verification_runs: Vec<okena_core::api::VerificationRun>,
}

impl ProjectData {
    /// The main project of a worktree; the project itself otherwise.
    pub fn root_project_id(&self) -> &str {
        self.worktree_info
            .as_ref()
            .map_or(&self.id, |worktree| &worktree.parent_project_id)
    }

    /// Get the display name for a terminal.
    /// Priority: user-set custom name > useful OSC title > directory-based fallback.
    /// Shell/runtime-generated titles are ignored in favor of the directory name.
    pub fn terminal_display_name(&self, terminal_id: &str, osc_title: Option<String>) -> String {
        if let Some(custom_name) = self.terminal_names.get(terminal_id) {
            return custom_name.clone();
        }
        if let Some(ref title) = osc_title
            && !is_generated_terminal_title(title)
        {
            return title.clone();
        }
        self.directory_name()
    }

    /// Get the directory name from the project path (used as terminal name fallback).
    pub fn directory_name(&self) -> String {
        std::path::Path::new(&self.path)
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or("Terminal")
            .to_string()
    }
}

/// Check if an OSC title looks like a bash/zsh prompt title (e.g. "user@host: ~/path").
/// These are auto-set by the shell and should not override the directory-based name.
pub fn is_bash_prompt_title(title: &str) -> bool {
    // Match pattern: non-whitespace@non-whitespace:
    let bytes = title.as_bytes();
    let mut i = 0;
    while i < bytes.len() && bytes[i] != b'@' && !bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    if i == 0 || i >= bytes.len() || bytes[i] != b'@' {
        return false;
    }
    i += 1;
    while i < bytes.len() && bytes[i] != b':' && !bytes[i].is_ascii_whitespace() {
        i += 1;
    }
    i > 1 && i < bytes.len() && bytes[i] == b':'
}

fn is_generated_terminal_title(title: &str) -> bool {
    title.is_empty() || is_bash_prompt_title(title) || title == "MainThread"
}

fn default_workspace_version() -> u32 {
    0 // pre-versioning workspace files
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::window_id::WindowId;
    use crate::window_state::WindowBounds;

    fn make_project(path: &str) -> ProjectData {
        ProjectData {
            worktree_ports: Vec::new(),
            worktree_setup: Default::default(),
            id: "test-id".to_string(),
            name: "test".to_string(),
            path: path.to_string(),
            space_id: default_space(),
            layout: None,
            terminal_names: HashMap::new(),
            status: None,
            hidden_terminals: HashMap::new(),
            worktree_info: None,
            worktree_ids: Vec::new(),
            task_ref: None,
            also_tasks: Vec::new(),
            repo_ids: Vec::new(),
            started_by: None,
            agent: None,
            spec_change: None,
            knowledge_root: None,
            project_scan: None,
            task_draft: None,
            custom_session: None,
            agent_purpose: None,
            context_projects: Vec::new(),
            closed_at: None,
            agent_usage: None,
            folder_color: Default::default(),
            hooks: Default::default(),
            connection_id: None,
            service_terminals: HashMap::new(),
            agent_sessions: HashMap::new(),
            default_shell: None,
            hook_terminals: HashMap::new(),
            pinned: false,
            last_activity_at: None,
            is_creating: false,
            is_closing: false,
            creating_progress: None,
            verification_runs: Vec::new(),
        }
    }

    #[test]
    fn directory_name_from_path() {
        assert_eq!(
            make_project("/home/user/myproject").directory_name(),
            "myproject"
        );
        assert_eq!(make_project("/").directory_name(), "Terminal");
    }

    #[test]
    fn terminal_display_name_prefers_custom_name() {
        let mut project = make_project("/home/user/myproject");
        project
            .terminal_names
            .insert("t1".to_string(), "My Terminal".to_string());
        assert_eq!(
            project.terminal_display_name("t1", Some("osc-title".to_string())),
            "My Terminal"
        );
    }

    #[test]
    fn terminal_display_name_uses_osc_title_when_no_custom() {
        let project = make_project("/home/user/myproject");
        assert_eq!(
            project.terminal_display_name("t1", Some("osc-title".to_string())),
            "osc-title"
        );
    }

    #[test]
    fn terminal_display_name_falls_back_to_directory() {
        let project = make_project("/home/user/myproject");
        assert_eq!(project.terminal_display_name("t1", None), "myproject");
    }

    #[test]
    fn terminal_display_name_ignores_bash_prompt_title() {
        let project = make_project("/home/user/myproject");
        assert_eq!(
            project.terminal_display_name(
                "t1",
                Some("alice42@alice-laptop: ~/projects/myproject".to_string())
            ),
            "myproject"
        );
        assert_eq!(
            project.terminal_display_name("t1", Some("root@server:/var/log".to_string())),
            "myproject"
        );
    }

    #[test]
    fn terminal_display_name_uses_directory_for_cleared_osc_title() {
        let project = make_project("/home/user/myproject");
        assert_eq!(
            project.terminal_display_name("t1", Some(String::new())),
            "myproject"
        );
    }

    #[test]
    fn terminal_display_name_ignores_codex_main_thread_title() {
        let project = make_project("/home/user/myproject");
        assert_eq!(
            project.terminal_display_name("t1", Some("MainThread".to_string())),
            "myproject"
        );
    }

    #[test]
    fn terminal_display_name_shows_explicit_osc_title() {
        let project = make_project("/home/user/myproject");
        assert_eq!(
            project.terminal_display_name("t1", Some("MOJE_JMENO".to_string())),
            "MOJE_JMENO"
        );
        assert_eq!(
            project.terminal_display_name("t1", Some("my-app dev server".to_string())),
            "my-app dev server"
        );
    }

    #[test]
    fn is_bash_prompt_title_detection() {
        assert!(is_bash_prompt_title("alice42@alice-laptop: ~/projects"));
        assert!(is_bash_prompt_title("root@server:/var/log"));
        assert!(is_bash_prompt_title("user@host:~"));
        assert!(!is_bash_prompt_title("MOJE_JMENO"));
        assert!(!is_bash_prompt_title("my-app dev server"));
        assert!(!is_bash_prompt_title("Terminal 1"));
        assert!(!is_bash_prompt_title(""));
    }

    #[test]
    fn project_data_ignores_the_retired_is_remote_flag() {
        // `is_remote` was persisted until the desktop became a thin client of
        // its daemon, at which point it could only ever be one value on each
        // side of the wire. Every workspace.json written before then still
        // carries it, so loading must not choke on it.
        let json = r#"{
            "id": "p1",
            "name": "Test",
            "path": "/tmp/test",
            "layout": null,
            "is_remote": true,
            "connection_id": "c1"
        }"#;

        let project: ProjectData = serde_json::from_str(json).unwrap();

        assert_eq!(project.id, "p1");
        assert_eq!(project.connection_id.as_deref(), Some("c1"));
    }

    #[test]
    fn project_status_defaults_to_none_and_serializes_only_when_set() {
        // A workspace.json written before statuses existed loads with none.
        let json = r#"{"id": "p1", "name": "Test", "path": "/tmp/test", "layout": null}"#;
        let project: ProjectData = serde_json::from_str(json).unwrap();
        assert!(project.status.is_none());

        // And saving it back does not grow the file for users who never set one.
        let out = serde_json::to_string(&project).unwrap();
        assert!(!out.contains("\"status\""));

        let mut project = make_project("/tmp/test");
        project.status = Some("review".to_string());
        let out = serde_json::to_string(&project).unwrap();
        let back: ProjectData = serde_json::from_str(&out).unwrap();
        assert_eq!(back.status.as_deref(), Some("review"));
    }

    #[test]
    fn worktree_metadata_round_trips_the_checkout_root() {
        // A monorepo worktree's `project.path` is a package subdirectory, so the
        // checkout root cannot be re-derived from it after a reload.
        let metadata = WorktreeMetadata {
            parent_project_id: "p1".to_string(),
            color_override: None,
            custom_name: false,
            main_repo_path: "/repo".to_string(),
            worktree_path: "/worktrees/feature".to_string(),
            branch_name: "feature".to_string(),
        };

        let json = serde_json::to_string(&metadata).unwrap();
        let restored: WorktreeMetadata = serde_json::from_str(&json).unwrap();

        assert_eq!(restored.worktree_path, "/worktrees/feature");
    }

    #[test]
    fn worktree_metadata_loads_without_a_checkout_root() {
        // Every workspace.json written while the field was skipped omits it.
        let json = r#"{ "parent_project_id": "p1" }"#;

        let metadata: WorktreeMetadata = serde_json::from_str(json).unwrap();

        assert_eq!(metadata.worktree_path, "");
    }

    #[test]
    fn hook_terminal_entry_loads_without_a_finish_time() {
        // Every workspace.json written before `finished_at` existed omits it.
        // Such entries must load and simply sort oldest for eviction.
        let json = r#"{
            "label": "on_project_open",
            "status": "Succeeded",
            "hook_type": "on_project_open",
            "command": "echo hi",
            "cwd": "/tmp"
        }"#;

        let entry: HookTerminalEntry = serde_json::from_str(json).unwrap();

        assert_eq!(entry.finished_at, None);
        assert_eq!(entry.status, HookTerminalStatus::Succeeded);
    }

    #[test]
    fn hook_terminal_entry_round_trips_its_finish_time() {
        let entry = HookTerminalEntry {
            label: "on_project_open".to_string(),
            status: HookTerminalStatus::Failed { exit_code: 2 },
            hook_type: "on_project_open".to_string(),
            command: "echo hi".to_string(),
            cwd: "/tmp".to_string(),
            finished_at: Some(1_700_000_000),
        };

        let json = serde_json::to_string(&entry).unwrap();
        let restored: HookTerminalEntry = serde_json::from_str(&json).unwrap();

        assert_eq!(restored.finished_at, Some(1_700_000_000));

        // And across the wire mirror, which carries the same field.
        let (id, from_wire) = HookTerminalEntry::from_api(&entry.to_api("h1".to_string()));
        assert_eq!(id, "h1");
        assert_eq!(from_wire.finished_at, Some(1_700_000_000));
    }

    #[test]
    fn project_data_with_legacy_hooks_migrates_on_load() {
        // Minimal workspace.json shape from a pre-grouped install — the
        // `hooks` block uses the old flat key names and must migrate
        // transparently when ProjectData is deserialized.
        let json = r#"{
            "id": "p1",
            "name": "Test",
            "path": "/tmp/test",
            "layout": null,
            "hooks": {
                "on_project_open": "init.sh",
                "pre_merge": "check.sh",
                "worktree_removed": "cleanup.sh"
            }
        }"#;

        let project: ProjectData = serde_json::from_str(json).unwrap();

        assert_eq!(project.id, "p1");
        assert!(project.layout.is_none());
        // Legacy hooks should be mapped to the new grouped layout.
        assert_eq!(project.hooks.project.on_open.as_deref(), Some("init.sh"));
        assert_eq!(
            project.hooks.worktree.pre_merge.as_deref(),
            Some("check.sh")
        );
        assert_eq!(
            project.hooks.worktree.after_remove.as_deref(),
            Some("cleanup.sh")
        );
        // Untouched fields remain default.
        assert!(project.hooks.project.on_close.is_none());
        assert!(project.hooks.worktree.on_create.is_none());
    }

    fn make_workspace() -> WorkspaceData {
        WorkspaceData {
            version: 1,
            agent_session_history: Default::default(),
            dismissed_worktree_paths: Vec::new(),
            projects: Vec::new(),
            project_order: Vec::new(),
            folders: Vec::new(),
            service_panel_heights: HashMap::new(),
            hook_panel_heights: HashMap::new(),
            main_window: WindowState::default(),
            extra_windows: Vec::new(),
        }
    }

    #[test]
    fn workspace_data_old_shape_loads_with_default_main_window() {
        // Pre-multi-window workspace.json shape — no main_window or
        // extra_windows fields. Schema invariant: load must always produce a
        // default main_window and an empty extras vec.
        let legacy_json = r#"{
            "version": 1,
            "projects": [],
            "project_order": []
        }"#;

        let data: WorkspaceData = serde_json::from_str(legacy_json).unwrap();

        assert!(data.main_window.hidden_project_ids.is_empty());
        assert!(data.main_window.folder_filter.is_none());
        assert!(data.main_window.project_widths.is_empty());
        assert!(data.main_window.folder_collapsed.is_empty());
        assert!(data.main_window.os_bounds.is_none());
        assert!(data.extra_windows.is_empty());
    }

    #[test]
    fn workspace_data_roundtrips_window_state() {
        let mut data = make_workspace();
        data.main_window.hidden_project_ids.insert("p1".to_string());
        data.main_window.folder_filter = Some("f1".to_string());
        data.extra_windows.push(WindowState::default());

        let json = serde_json::to_string(&data).unwrap();
        let reloaded: WorkspaceData = serde_json::from_str(&json).unwrap();

        assert_eq!(
            reloaded.main_window.hidden_project_ids,
            data.main_window.hidden_project_ids
        );
        assert_eq!(
            reloaded.main_window.folder_filter,
            data.main_window.folder_filter
        );
        assert_eq!(reloaded.extra_windows.len(), 1);
    }

    #[test]
    fn project_data_legacy_hooks_save_roundtrip_uses_grouped_format() {
        // Load legacy → save → reload. The saved JSON must be in the new
        // grouped format and the reload must preserve the migrated values.
        let legacy_json = r#"{
            "id": "p1",
            "name": "Test",
            "path": "/tmp/test",
            "layout": null,
            "hooks": { "on_project_open": "init.sh" }
        }"#;

        let project: ProjectData = serde_json::from_str(legacy_json).unwrap();
        let saved = serde_json::to_string(&project).unwrap();

        // After saving the migrated config, no legacy keys should remain.
        assert!(
            !saved.contains("\"on_project_open\""),
            "legacy key must not survive a save"
        );
        // The grouped key should be present.
        assert!(
            saved.contains("\"project\""),
            "expected grouped project key"
        );

        let reloaded: ProjectData = serde_json::from_str(&saved).unwrap();
        assert_eq!(reloaded.hooks.project.on_open.as_deref(), Some("init.sh"));
    }

    #[test]
    fn project_data_has_no_show_in_overview_field() {
        // Per-window visibility lives exclusively on
        // main_window.hidden_project_ids. The legacy ProjectData.show_in_overview
        // field has been removed from the struct entirely (not just tombstoned
        // for save) -- serialization must not produce a "show_in_overview" key.
        let project = make_project("/tmp/test");
        let saved = serde_json::to_string(&project).unwrap();
        let value: serde_json::Value = serde_json::from_str(&saved).unwrap();
        assert!(
            !value.as_object().unwrap().contains_key("show_in_overview"),
            "ProjectData.show_in_overview must not appear in serialized form (field removed)"
        );
    }

    #[test]
    fn folder_data_has_no_collapsed_field() {
        // Per-window sidebar collapse state lives exclusively on
        // main_window.folder_collapsed. The legacy FolderData.collapsed
        // field has been removed from the struct entirely (not just
        // tombstoned for save) -- serialization must not produce a
        // "collapsed" key.
        let folder = FolderData {
            id: "f1".to_string(),
            name: "F".to_string(),
            project_ids: Vec::new(),
            folder_color: Default::default(),
            space_id: default_space(),
        };
        let saved = serde_json::to_string(&folder).unwrap();
        let value: serde_json::Value = serde_json::from_str(&saved).unwrap();
        assert!(
            !value.as_object().unwrap().contains_key("collapsed"),
            "FolderData.collapsed must not appear in serialized form (field removed)"
        );
    }

    #[test]
    fn window_lookup_main_is_infallible() {
        // WindowId::Main always resolves to &main_window. This is the
        // compile-time invariant that the upcoming window-scoped setters rely
        // on -- main is never "closed" the way an extra can be, so calling
        // `data.window(WindowId::Main)` after construction must always succeed.
        let data = make_workspace();
        let w = data.window(WindowId::Main).expect("main always present");
        assert_eq!(w.id, data.main_window.id);
    }

    #[test]
    fn window_lookup_extra_by_id_round_trips() {
        // Mint an extra, push it into extra_windows, then look it up by its
        // own id. Returns the same WindowState (by id equality).
        let mut data = make_workspace();
        let extra = WindowState::default();
        let extra_id = extra.id;
        data.extra_windows.push(extra);

        let w = data
            .window(WindowId::Extra(extra_id))
            .expect("extra was just pushed");
        assert_eq!(w.id, extra_id);
    }

    #[test]
    fn window_lookup_unknown_extra_returns_none() {
        // The "targeted window was just closed" signal -- window-scoped setters
        // will treat None as a silent no-op rather than an error. Pin the
        // contract so a future refactor that switches the lookup to a
        // panicking variant has to own the breakage.
        let data = make_workspace();
        let unknown = uuid::Uuid::new_v4();
        assert!(data.window(WindowId::Extra(unknown)).is_none());
    }

    #[test]
    fn window_mut_extra_mutates_only_target() {
        // Mutable lookup must mutate the targeted extra without disturbing
        // siblings. Construct two extras, mutate one via window_mut, assert
        // the other is unchanged.
        let mut data = make_workspace();
        let a = WindowState::default();
        let b = WindowState::default();
        let a_id = a.id;
        let b_id = b.id;
        data.extra_windows.push(a);
        data.extra_windows.push(b);

        let target = data
            .window_mut(WindowId::Extra(a_id))
            .expect("extra a was just pushed");
        target.folder_filter = Some("f1".to_string());

        let after_a = data.window(WindowId::Extra(a_id)).unwrap();
        assert_eq!(after_a.folder_filter.as_deref(), Some("f1"));
        let after_b = data.window(WindowId::Extra(b_id)).unwrap();
        assert!(after_b.folder_filter.is_none());
    }

    #[test]
    fn window_mut_main_writes_to_main_slot() {
        // window_mut(WindowId::Main) returns &mut main_window. Pin the
        // contract so the upcoming window-scoped setters can rely on Main
        // always producing a writable handle.
        let mut data = make_workspace();
        let target = data
            .window_mut(WindowId::Main)
            .expect("main always present");
        target.hidden_project_ids.insert("p1".to_string());
        assert!(data.main_window.hidden_project_ids.contains("p1"));
    }

    #[test]
    fn set_folder_filter_writes_to_main_window() {
        // WindowId::Main routes the write through window_mut to the main slot.
        // Pins the smallest window-scoped setter contract: Main always succeeds
        // and Some(value) lands on main_window.folder_filter.
        let mut data = make_workspace();
        data.set_folder_filter(WindowId::Main, Some("f1".to_string()));
        assert_eq!(data.main_window.folder_filter.as_deref(), Some("f1"));
    }

    #[test]
    fn set_folder_filter_clears_with_none() {
        // Passing None must clear the filter. Without this, callers wanting to
        // exit folder-filter mode would have no API path -- the field would be
        // write-only.
        let mut data = make_workspace();
        data.main_window.folder_filter = Some("f1".to_string());
        data.set_folder_filter(WindowId::Main, None);
        assert!(data.main_window.folder_filter.is_none());
    }

    #[test]
    fn set_folder_filter_writes_to_targeted_extra() {
        // Mint two extras, set filter on one via its WindowId::Extra(uuid).
        // The targeted extra gets the filter; the sibling extra and the main
        // window are untouched. Defends against a regression that ignores the
        // id and writes to main, or scatters the write across all extras.
        let mut data = make_workspace();
        let a = WindowState::default();
        let b = WindowState::default();
        let a_id = a.id;
        let b_id = b.id;
        data.extra_windows.push(a);
        data.extra_windows.push(b);

        data.set_folder_filter(WindowId::Extra(a_id), Some("f1".to_string()));

        assert_eq!(
            data.window(WindowId::Extra(a_id))
                .unwrap()
                .folder_filter
                .as_deref(),
            Some("f1"),
        );
        assert!(
            data.window(WindowId::Extra(b_id))
                .unwrap()
                .folder_filter
                .is_none()
        );
        assert!(data.main_window.folder_filter.is_none());
    }

    #[test]
    fn set_folder_filter_unknown_extra_is_silent_noop() {
        // The "targeted window was just closed" race -- the upcoming Workspace
        // entity will treat unknown ids as a silent no-op rather than panic.
        // Mint an extra so there is a sibling to verify is left untouched, then
        // call with a fresh uuid that does not match any window.
        let mut data = make_workspace();
        let extra = WindowState::default();
        let extra_id = extra.id;
        data.extra_windows.push(extra);

        let unknown = uuid::Uuid::new_v4();
        data.set_folder_filter(WindowId::Extra(unknown), Some("f1".to_string()));

        assert!(
            data.window(WindowId::Extra(extra_id))
                .unwrap()
                .folder_filter
                .is_none()
        );
        assert!(data.main_window.folder_filter.is_none());
    }

    #[test]
    fn toggle_hidden_inserts_when_absent() {
        // First-toggle contract: an unhidden project becomes hidden. Pins the
        // smallest leg of the toggle semantics; without this a future
        // refactor that always-removes (or always-inserts) would silently
        // break the "Hide Project" sidebar action when invoked on a visible
        // project.
        let mut data = make_workspace();
        data.toggle_hidden(WindowId::Main, "p1");
        assert!(data.main_window.hidden_project_ids.contains("p1"));
    }

    #[test]
    fn toggle_hidden_removes_when_present() {
        // Second-toggle contract: an already-hidden project becomes visible.
        // Defends against a regression that always-inserts (which would
        // leave the project stuck hidden after the user clicks "Show
        // Project"). Pinned separately from the insert leg because the two
        // halves are easy to break independently.
        let mut data = make_workspace();
        data.main_window.hidden_project_ids.insert("p1".to_string());
        data.toggle_hidden(WindowId::Main, "p1");
        assert!(!data.main_window.hidden_project_ids.contains("p1"));
    }

    #[test]
    fn changing_the_visible_set_drops_the_scale_but_keeps_the_weights() {
        // Both legs of the toggle, and the folder filter, change which
        // projects the grid renders. The scale was captured over the previous
        // set, so keeping it would leave the survivors at their old pixels
        // and an empty strip where the hidden project used to be. Weights stay
        // — relative sizing survives the refit.
        fn sized() -> WorkspaceData {
            let mut data = make_workspace();
            data.set_project_width(WindowId::Main, "p2", 12.5);
            data.set_project_width_scale(WindowId::Main, 33.5);
            data
        }
        fn assert_refits(data: &WorkspaceData) {
            assert_eq!(data.main_window.project_width_scale, None);
            assert_eq!(
                data.main_window.project_widths.get("p2").copied(),
                Some(12.5)
            );
        }

        let mut hiding = sized();
        hiding.toggle_hidden(WindowId::Main, "p1");
        assert_refits(&hiding);

        let mut unhiding = sized();
        unhiding
            .main_window
            .hidden_project_ids
            .insert("p1".to_string());
        unhiding.toggle_hidden(WindowId::Main, "p1");
        assert_refits(&unhiding);

        let mut filtering = sized();
        filtering.set_folder_filter(WindowId::Main, Some("f1".to_string()));
        assert_refits(&filtering);
    }

    #[test]
    fn toggle_hidden_writes_to_targeted_extra() {
        // Mint two extras, toggle on one via WindowId::Extra(uuid). The
        // targeted extra's hidden set gains the project; the sibling extra
        // and the main window are untouched. Defends against a regression
        // that ignores the id and writes to main, or scatters the write
        // across all extras.
        let mut data = make_workspace();
        let a = WindowState::default();
        let b = WindowState::default();
        let a_id = a.id;
        let b_id = b.id;
        data.extra_windows.push(a);
        data.extra_windows.push(b);

        data.toggle_hidden(WindowId::Extra(a_id), "p1");

        assert!(
            data.window(WindowId::Extra(a_id))
                .unwrap()
                .hidden_project_ids
                .contains("p1")
        );
        assert!(
            !data
                .window(WindowId::Extra(b_id))
                .unwrap()
                .hidden_project_ids
                .contains("p1")
        );
        assert!(!data.main_window.hidden_project_ids.contains("p1"));
    }

    #[test]
    fn toggle_hidden_unknown_extra_is_silent_noop() {
        // The "targeted window was just closed" race -- the upcoming Workspace
        // entity will treat unknown ids as a silent no-op rather than panic.
        // Mint an extra to verify it is left untouched, then call with a
        // fresh uuid that does not match any window.
        let mut data = make_workspace();
        let extra = WindowState::default();
        let extra_id = extra.id;
        data.extra_windows.push(extra);

        let unknown = uuid::Uuid::new_v4();
        data.toggle_hidden(WindowId::Extra(unknown), "p1");

        assert!(
            data.window(WindowId::Extra(extra_id))
                .unwrap()
                .hidden_project_ids
                .is_empty()
        );
        assert!(data.main_window.hidden_project_ids.is_empty());
    }

    #[test]
    fn set_project_width_writes_to_main_window() {
        // WindowId::Main routes the write through window_mut to the main slot.
        // Pins the smallest leg of the per-window column-width contract: a
        // single (project_id, width) pair lands on main_window.project_widths.
        let mut data = make_workspace();
        data.set_project_width(WindowId::Main, "p1", 0.42);
        assert_eq!(
            data.main_window.project_widths.get("p1").copied(),
            Some(0.42)
        );
    }

    #[test]
    fn set_project_width_overwrites_existing_value() {
        // Re-setting a width for the same project replaces the previous value
        // rather than ignoring or appending. Defends against a regression that
        // uses HashMap::entry().or_insert (which would silently keep the old
        // value on a column-resize).
        let mut data = make_workspace();
        data.set_project_width(WindowId::Main, "p1", 0.25);
        data.set_project_width(WindowId::Main, "p1", 0.75);
        assert_eq!(
            data.main_window.project_widths.get("p1").copied(),
            Some(0.75)
        );
    }

    #[test]
    fn set_project_width_scale_rejects_invalid_values() {
        let mut data = make_workspace();

        data.set_project_width_scale(WindowId::Main, 16.0);
        assert_eq!(data.main_window.project_width_scale, Some(16.0));

        data.set_project_width_scale(WindowId::Main, f32::NAN);
        assert_eq!(data.main_window.project_width_scale, Some(16.0));
    }

    #[test]
    fn clear_project_sizes_drops_weights_and_scale_of_one_window() {
        // Equalize clears the window's sizes. Leaving the scale behind would
        // render the fallback weights (100 / n each) at the old pixels-per-unit,
        // so the grid would sum to 100 * scale instead of the viewport — the
        // stacked-rows overflow this test pins shut.
        let mut data = make_workspace();
        let extra = WindowState::default();
        let extra_id = extra.id;
        data.extra_windows.push(extra);

        for id in [WindowId::Main, WindowId::Extra(extra_id)] {
            data.set_project_width(id, "p1", 23.5);
            data.set_project_width_scale(id, 35.4);
        }

        data.clear_project_sizes(WindowId::Extra(extra_id));

        assert!(data.extra_windows[0].project_widths.is_empty());
        assert_eq!(data.extra_windows[0].project_width_scale, None);
        // Scoped to the targeted window.
        assert_eq!(
            data.main_window.project_widths.get("p1").copied(),
            Some(23.5)
        );
        assert_eq!(data.main_window.project_width_scale, Some(35.4));
    }

    #[test]
    fn set_project_width_writes_to_targeted_extra() {
        // Mint two extras, set width on one via WindowId::Extra(uuid). The
        // targeted extra's project_widths gains the entry; the sibling extra
        // and the main window are untouched. Defends against a regression
        // that ignores the id and writes to main, or scatters the write
        // across all extras.
        let mut data = make_workspace();
        let a = WindowState::default();
        let b = WindowState::default();
        let a_id = a.id;
        let b_id = b.id;
        data.extra_windows.push(a);
        data.extra_windows.push(b);

        data.set_project_width(WindowId::Extra(a_id), "p1", 0.42);

        assert_eq!(
            data.window(WindowId::Extra(a_id))
                .unwrap()
                .project_widths
                .get("p1")
                .copied(),
            Some(0.42),
        );
        assert!(
            data.window(WindowId::Extra(b_id))
                .unwrap()
                .project_widths
                .is_empty()
        );
        assert!(data.main_window.project_widths.is_empty());
    }

    #[test]
    fn set_project_width_unknown_extra_is_silent_noop() {
        // The "targeted window was just closed" race -- the upcoming Workspace
        // entity will treat unknown ids as a silent no-op rather than panic.
        // Mint an extra to verify it is left untouched, then call with a
        // fresh uuid that does not match any window.
        let mut data = make_workspace();
        let extra = WindowState::default();
        let extra_id = extra.id;
        data.extra_windows.push(extra);

        let unknown = uuid::Uuid::new_v4();
        data.set_project_width(WindowId::Extra(unknown), "p1", 0.42);

        assert!(
            data.window(WindowId::Extra(extra_id))
                .unwrap()
                .project_widths
                .is_empty()
        );
        assert!(data.main_window.project_widths.is_empty());
    }

    #[test]
    fn set_folder_collapsed_inserts_when_true() {
        // WindowId::Main + collapsed=true routes the write through window_mut to
        // the main slot, inserting (folder_id, true) into folder_collapsed. Pins
        // the smallest leg of the per-window folder-collapse contract.
        let mut data = make_workspace();
        data.set_folder_collapsed(WindowId::Main, "f1", true);
        assert_eq!(
            data.main_window.folder_collapsed.get("f1").copied(),
            Some(true)
        );
    }

    #[test]
    fn set_folder_collapsed_false_removes_existing_entry() {
        // The "absence == expanded" runtime convention -- the toggle entry point
        // (Workspace::toggle_folder_collapsed) removes the entry when collapsing
        // back to expanded rather than storing `false`. The pure setter mirrors
        // that convention: collapsed=false removes any existing entry. Defends
        // against a regression that uses `insert(folder_id, collapsed)`
        // unconditionally (which would store explicit `false` entries and
        // diverge from the runtime convention).
        let mut data = make_workspace();
        data.main_window
            .folder_collapsed
            .insert("f1".to_string(), true);
        data.set_folder_collapsed(WindowId::Main, "f1", false);
        assert!(!data.main_window.folder_collapsed.contains_key("f1"));
    }

    #[test]
    fn set_folder_collapsed_false_on_missing_entry_is_noop() {
        // Setting collapsed=false for a folder that is not in the map is a
        // no-op (it is already expanded). Defends against a regression that
        // panics or inserts a stub entry.
        let mut data = make_workspace();
        data.set_folder_collapsed(WindowId::Main, "f1", false);
        assert!(data.main_window.folder_collapsed.is_empty());
    }

    #[test]
    fn set_folder_collapsed_writes_to_targeted_extra() {
        // Mint two extras, set collapse on one via WindowId::Extra(uuid). The
        // targeted extra's folder_collapsed gains the entry; the sibling extra
        // and the main window are untouched. Defends against a regression that
        // ignores the id and writes to main, or scatters the write across all
        // extras.
        let mut data = make_workspace();
        let a = WindowState::default();
        let b = WindowState::default();
        let a_id = a.id;
        let b_id = b.id;
        data.extra_windows.push(a);
        data.extra_windows.push(b);

        data.set_folder_collapsed(WindowId::Extra(a_id), "f1", true);

        assert_eq!(
            data.window(WindowId::Extra(a_id))
                .unwrap()
                .folder_collapsed
                .get("f1")
                .copied(),
            Some(true),
        );
        assert!(
            data.window(WindowId::Extra(b_id))
                .unwrap()
                .folder_collapsed
                .is_empty()
        );
        assert!(data.main_window.folder_collapsed.is_empty());
    }

    #[test]
    fn set_folder_collapsed_unknown_extra_is_silent_noop() {
        // The "targeted window was just closed" race -- the upcoming Workspace
        // entity will treat unknown ids as a silent no-op rather than panic.
        // Mint an extra to verify it is left untouched, then call with a fresh
        // uuid that does not match any window.
        let mut data = make_workspace();
        let extra = WindowState::default();
        let extra_id = extra.id;
        data.extra_windows.push(extra);

        let unknown = uuid::Uuid::new_v4();
        data.set_folder_collapsed(WindowId::Extra(unknown), "f1", true);

        assert!(
            data.window(WindowId::Extra(extra_id))
                .unwrap()
                .folder_collapsed
                .is_empty()
        );
        assert!(data.main_window.folder_collapsed.is_empty());
    }

    #[test]
    fn set_os_bounds_writes_to_main_window() {
        // WindowId::Main + Some(bounds) routes the write through window_mut to
        // the main slot. Pins the smallest leg of the per-window os-bounds
        // contract: Some(WindowBounds) lands on main_window.os_bounds. Mirrors
        // the set_folder_filter shape since both fields are Option-typed.
        let mut data = make_workspace();
        let bounds = WindowBounds {
            origin_x: 100.0,
            origin_y: 50.0,
            width: 1280.0,
            height: 800.0,
        };
        data.set_os_bounds(WindowId::Main, Some(bounds));
        assert_eq!(data.main_window.os_bounds, Some(bounds));
    }

    #[test]
    fn set_os_bounds_clears_with_none() {
        // Passing None must clear the bounds. Without this, callers wanting to
        // forget a window's last position would have no API path -- the field
        // would be write-only. Mirrors set_folder_filter_clears_with_none.
        let mut data = make_workspace();
        data.main_window.os_bounds = Some(WindowBounds {
            origin_x: 0.0,
            origin_y: 0.0,
            width: 800.0,
            height: 600.0,
        });
        data.set_os_bounds(WindowId::Main, None);
        assert!(data.main_window.os_bounds.is_none());
    }

    #[test]
    fn set_os_bounds_writes_to_targeted_extra() {
        // Mint two extras, set bounds on one via WindowId::Extra(uuid). The
        // targeted extra gets the bounds; the sibling extra and the main
        // window are untouched. Defends against a regression that ignores the
        // id and writes to main, or scatters the write across all extras.
        let mut data = make_workspace();
        let a = WindowState::default();
        let b = WindowState::default();
        let a_id = a.id;
        let b_id = b.id;
        data.extra_windows.push(a);
        data.extra_windows.push(b);

        let bounds = WindowBounds {
            origin_x: 200.0,
            origin_y: 150.0,
            width: 1024.0,
            height: 768.0,
        };
        data.set_os_bounds(WindowId::Extra(a_id), Some(bounds));

        assert_eq!(
            data.window(WindowId::Extra(a_id)).unwrap().os_bounds,
            Some(bounds),
        );
        assert!(
            data.window(WindowId::Extra(b_id))
                .unwrap()
                .os_bounds
                .is_none()
        );
        assert!(data.main_window.os_bounds.is_none());
    }

    #[test]
    fn set_os_bounds_unknown_extra_is_silent_noop() {
        // The "targeted window was just closed" race -- the upcoming Workspace
        // entity will treat unknown ids as a silent no-op rather than panic.
        // Mint an extra to verify it is left untouched, then call with a fresh
        // uuid that does not match any window.
        let mut data = make_workspace();
        let extra = WindowState::default();
        let extra_id = extra.id;
        data.extra_windows.push(extra);

        let unknown = uuid::Uuid::new_v4();
        let bounds = WindowBounds {
            origin_x: 1.0,
            origin_y: 2.0,
            width: 3.0,
            height: 4.0,
        };
        data.set_os_bounds(WindowId::Extra(unknown), Some(bounds));

        assert!(
            data.window(WindowId::Extra(extra_id))
                .unwrap()
                .os_bounds
                .is_none()
        );
        assert!(data.main_window.os_bounds.is_none());
    }

    #[test]
    fn delete_project_scrub_all_windows_removes_from_main_hidden_and_widths() {
        // Pin the smallest leg of the contract: a project's id is removed from
        // both per-project storages on main_window. A regression that scrubbed
        // only one of the two would leave a tombstone in the other (e.g.
        // hidden_project_ids cleared but project_widths still pointing at a
        // gone project) -- a subtle bug that would only surface as orphan
        // entries in workspace.json over time.
        let mut data = make_workspace();
        data.main_window.hidden_project_ids.insert("p1".to_string());
        data.main_window
            .project_widths
            .insert("p1".to_string(), 0.42);
        data.main_window.project_width_scale = Some(16.0);
        data.service_panel_heights.insert("p1".to_string(), 180.0);
        data.hook_panel_heights.insert("p1".to_string(), 220.0);

        data.delete_project_scrub_all_windows("p1");

        assert!(!data.main_window.hidden_project_ids.contains("p1"));
        assert!(!data.main_window.project_widths.contains_key("p1"));
        assert_eq!(data.main_window.project_width_scale, None);
        assert!(!data.service_panel_heights.contains_key("p1"));
        assert!(!data.hook_panel_heights.contains_key("p1"));
    }

    #[test]
    fn delete_project_scrub_all_windows_removes_from_every_extra() {
        // Mint two extras with the project id present in both per-project
        // storages on each. After the scrub, every extra is clean. Defends
        // against a regression that scrubs only main, only the first extra,
        // or stops at the first match (a "found one, done" early-return).
        let mut data = make_workspace();
        let mut a = WindowState::default();
        a.hidden_project_ids.insert("p1".to_string());
        a.project_widths.insert("p1".to_string(), 0.30);
        a.sidebar_tree.set_project_expanded("p1", true);
        a.sidebar_tree.set_project_expanded("p2", true);
        let mut b = WindowState::default();
        b.hidden_project_ids.insert("p1".to_string());
        b.project_widths.insert("p1".to_string(), 0.70);
        b.sidebar_tree.collapsed_worktrees.insert("p1".into());
        b.sidebar_tree.collapsed_terminals.insert("p1".into());
        let a_id = a.id;
        let b_id = b.id;
        data.extra_windows.push(a);
        data.extra_windows.push(b);

        assert!(data.delete_project_scrub_all_windows("p1"));
        assert!(!data.delete_project_scrub_all_windows("p1"));

        let after_a = data.window(WindowId::Extra(a_id)).unwrap();
        assert!(!after_a.hidden_project_ids.contains("p1"));
        assert!(!after_a.project_widths.contains_key("p1"));
        assert!(!after_a.sidebar_tree.expanded_projects.contains("p1"));
        assert!(after_a.sidebar_tree.expanded_projects.contains("p2"));
        let after_b = data.window(WindowId::Extra(b_id)).unwrap();
        assert!(!after_b.hidden_project_ids.contains("p1"));
        assert!(!after_b.project_widths.contains_key("p1"));
        assert_eq!(after_b.sidebar_tree, Default::default());
    }

    #[test]
    fn delete_project_scrub_all_windows_leaves_other_projects_alone() {
        // A scrub of p1 must not disturb p2's entries on any window. Defends
        // against a regression that clears the entire hidden set / widths map
        // rather than removing the targeted id.
        let mut data = make_workspace();
        data.main_window.hidden_project_ids.insert("p1".to_string());
        data.main_window.hidden_project_ids.insert("p2".to_string());
        data.main_window
            .project_widths
            .insert("p1".to_string(), 0.25);
        data.main_window
            .project_widths
            .insert("p2".to_string(), 0.75);
        let mut extra = WindowState::default();
        extra.hidden_project_ids.insert("p2".to_string());
        extra.project_widths.insert("p2".to_string(), 0.50);
        let extra_id = extra.id;
        data.extra_windows.push(extra);

        data.delete_project_scrub_all_windows("p1");

        assert!(data.main_window.hidden_project_ids.contains("p2"));
        assert_eq!(
            data.main_window.project_widths.get("p2").copied(),
            Some(0.75)
        );
        let after = data.window(WindowId::Extra(extra_id)).unwrap();
        assert!(after.hidden_project_ids.contains("p2"));
        assert_eq!(after.project_widths.get("p2").copied(), Some(0.50));
    }

    #[test]
    fn delete_project_scrub_all_windows_unknown_id_is_noop() {
        // Idempotent contract: a project id absent from every window is a
        // no-op. Defends against a regression that panics on a missing-key
        // remove (HashMap/HashSet remove return Option/bool and never panic,
        // but a hypothetical refactor to a different data structure with
        // stricter semantics would). Pre-populate sibling state so the
        // assertion checks "nothing was touched", not "everything is empty".
        let mut data = make_workspace();
        data.main_window.hidden_project_ids.insert("p2".to_string());
        data.main_window
            .project_widths
            .insert("p2".to_string(), 0.42);
        let mut extra = WindowState::default();
        extra.hidden_project_ids.insert("p2".to_string());
        let extra_id = extra.id;
        data.extra_windows.push(extra);

        data.delete_project_scrub_all_windows("unknown_id");

        assert!(data.main_window.hidden_project_ids.contains("p2"));
        assert_eq!(
            data.main_window.project_widths.get("p2").copied(),
            Some(0.42)
        );
        let after = data.window(WindowId::Extra(extra_id)).unwrap();
        assert!(after.hidden_project_ids.contains("p2"));
    }

    #[test]
    fn delete_project_scrub_all_windows_does_not_touch_unrelated_per_window_fields() {
        // The scrub is scoped to per-project storage (hidden_project_ids,
        // project_widths). The folder_collapsed map is keyed by folder id (not
        // project id), folder_filter is a folder-id Option, and os_bounds is
        // not per-project. None of these may be cleared as a side-effect of
        // a project delete. Defends against a regression that "clear every
        // map on the targeted window" would silently break window state on
        // every project delete.
        let mut data = make_workspace();
        data.main_window.hidden_project_ids.insert("p1".to_string());
        data.main_window
            .project_widths
            .insert("p1".to_string(), 0.42);
        data.main_window
            .folder_collapsed
            .insert("f1".to_string(), true);
        data.main_window.folder_filter = Some("f1".to_string());
        data.main_window.os_bounds = Some(WindowBounds {
            origin_x: 1.0,
            origin_y: 2.0,
            width: 3.0,
            height: 4.0,
        });

        data.delete_project_scrub_all_windows("p1");

        assert_eq!(
            data.main_window.folder_collapsed.get("f1").copied(),
            Some(true)
        );
        assert_eq!(data.main_window.folder_filter.as_deref(), Some("f1"));
        assert!(data.main_window.os_bounds.is_some());
    }

    #[test]
    fn scrub_orphan_window_state_drops_refs_to_missing_projects_and_folders() {
        // Safety net: per-window state that references a project/folder no
        // longer present in the workspace (e.g. a project removed outside the
        // in-app delete path) must be cleaned on load. Pin every per-window
        // storage: hidden set, widths, folder-collapse, and folder_filter.
        let mut data = make_workspace();
        let mut present = make_project("/present");
        present.id = "present".to_string();
        data.projects.push(present);
        data.folders.push(FolderData {
            id: "live-folder".to_string(),
            name: "Live".to_string(),
            project_ids: Vec::new(),
            folder_color: Default::default(),
            space_id: default_space(),
        });

        // main_window: one live ref + several orphans across every storage.
        data.main_window
            .hidden_project_ids
            .insert("present".to_string());
        data.main_window
            .hidden_project_ids
            .insert("ghost".to_string());
        data.main_window
            .project_widths
            .insert("present".to_string(), 0.4);
        data.main_window
            .project_widths
            .insert("ghost".to_string(), 0.6);
        data.main_window
            .folder_collapsed
            .insert("live-folder".to_string(), true);
        data.main_window
            .folder_collapsed
            .insert("dead-folder".to_string(), true);
        data.main_window.folder_filter = Some("dead-folder".to_string());

        // An extra whose filter points at a live folder must be preserved.
        let mut extra = WindowState::default();
        extra.hidden_project_ids.insert("ghost".to_string());
        extra.folder_filter = Some("live-folder".to_string());
        let extra_id = extra.id;
        data.extra_windows.push(extra);

        data.scrub_orphan_window_state();

        // Live refs survive; orphans are gone.
        assert!(data.main_window.hidden_project_ids.contains("present"));
        assert!(!data.main_window.hidden_project_ids.contains("ghost"));
        assert!(data.main_window.project_widths.contains_key("present"));
        assert!(!data.main_window.project_widths.contains_key("ghost"));
        assert!(
            data.main_window
                .folder_collapsed
                .contains_key("live-folder")
        );
        assert!(
            !data
                .main_window
                .folder_collapsed
                .contains_key("dead-folder")
        );
        assert_eq!(data.main_window.folder_filter, None);

        let after = data.window(WindowId::Extra(extra_id)).unwrap();
        assert!(!after.hidden_project_ids.contains("ghost"));
        assert_eq!(after.folder_filter.as_deref(), Some("live-folder"));
    }

    #[test]
    fn scrub_orphan_window_state_is_noop_when_all_refs_are_live() {
        // No false positives: every reference resolves, so nothing is touched.
        let mut data = make_workspace();
        let mut p = make_project("/p");
        p.id = "p".to_string();
        data.projects.push(p);
        data.main_window.hidden_project_ids.insert("p".to_string());
        data.main_window.project_widths.insert("p".to_string(), 0.5);

        data.scrub_orphan_window_state();

        assert!(data.main_window.hidden_project_ids.contains("p"));
        assert_eq!(data.main_window.project_widths.get("p").copied(), Some(0.5));
    }

    #[test]
    fn workspace_data_has_no_top_level_project_widths_field() {
        // Per-window column widths live exclusively on main_window.project_widths.
        // The legacy top-level WorkspaceData.project_widths field has been
        // removed from the struct entirely (not just tombstoned for save) --
        // serialization must not produce a top-level "project_widths" key.
        let data = make_workspace();
        let saved = serde_json::to_string(&data).unwrap();
        let value: serde_json::Value = serde_json::from_str(&saved).unwrap();
        assert!(
            !value.as_object().unwrap().contains_key("project_widths"),
            "top-level project_widths must not appear in serialized form (field removed)"
        );
    }

    #[test]
    fn spawn_extra_window_starts_with_every_current_project_hidden() {
        // ADR `docs/decisions/0002-window-as-viewport.md`: "I want a new window to start
        // empty (no project columns visible) so that I can deliberately
        // curate what goes in it without inheriting noise from elsewhere."
        // Implementation: snapshot every current project ID into the new
        // window's hidden_project_ids set so the grid is empty at spawn.
        // Pins the behavior that the new extra is fully filtered, not a
        // copy of main's filter state and not an empty-hidden window.
        let mut data = make_workspace();
        let mut p1 = make_project("/p1");
        p1.id = "p1".to_string();
        let mut p2 = make_project("/p2");
        p2.id = "p2".to_string();
        data.projects = vec![p1, p2];

        let new_id = data.spawn_extra_window(None);

        let new_window = data
            .window(new_id)
            .expect("spawn_extra_window returns a live id");
        assert!(new_window.hidden_project_ids.contains("p1"));
        assert!(new_window.hidden_project_ids.contains("p2"));
        assert_eq!(new_window.hidden_project_ids.len(), 2);
    }

    #[test]
    fn spawn_extra_window_returns_extra_id_pointing_at_pushed_entry() {
        // Returned WindowId must be `WindowId::Extra(uuid)` (never Main) and
        // must address the just-pushed entry. Pins the contract that callers
        // can immediately use the returned id with `window_mut` to seed
        // bounds, folder_filter, etc. without re-walking `extra_windows` for
        // the entry they just created.
        let mut data = make_workspace();
        let new_id = data.spawn_extra_window(None);

        match new_id {
            WindowId::Main => panic!("spawn_extra_window must not return Main"),
            WindowId::Extra(uuid) => {
                assert_eq!(data.extra_windows.len(), 1);
                assert_eq!(data.extra_windows[0].id, uuid);
            }
        }
    }

    #[test]
    fn spawn_extra_window_appends_distinct_entries_per_call() {
        // Two consecutive spawn calls produce two distinct extras with
        // distinct ids -- not a single coalesced entry, not the same uuid.
        // Pins the contract that the spawn flow can be invoked repeatedly
        // (Cmd+Shift+N, Cmd+Shift+N) and each press yields its own window.
        let mut data = make_workspace();
        let id_a = data.spawn_extra_window(None);
        let id_b = data.spawn_extra_window(None);

        assert_ne!(id_a, id_b);
        assert_eq!(data.extra_windows.len(), 2);
    }

    #[test]
    fn spawn_extra_window_no_spawning_bounds_leaves_os_bounds_none() {
        // When no spawning bounds are supplied (e.g. the action handler
        // could not read its window's live bounds), the new entry's
        // os_bounds stays None so the OS picks a default position. Mirrors
        // the prior "leaves os_bounds at default" contract from before
        // the cascade-offset parameter landed.
        let mut data = make_workspace();
        let new_id = data.spawn_extra_window(None);
        let new_window = data.window(new_id).expect("spawn returns a live id");
        assert!(new_window.os_bounds.is_none());
    }

    #[test]
    fn spawn_extra_window_with_spawning_bounds_cascades_origin_by_30_30_preserves_size() {
        // PRD line 27 + slice 05 cri 2: "I want a new window to cascade-
        // offset from the spawning window's position so that it does not
        // stack invisibly on top." Cascade rule (slice 05 notes line 57):
        // shift origin by +30,+30, keep the same size, persist into the
        // new entry's os_bounds. Pins the cascade arithmetic at the data
        // layer so the observer can pass os_bounds straight into
        // cx.open_window without recomputing.
        let mut data = make_workspace();
        let spawning = WindowBounds {
            origin_x: 100.0,
            origin_y: 200.0,
            width: 1280.0,
            height: 800.0,
        };
        let new_id = data.spawn_extra_window(Some(spawning));
        let new_window = data.window(new_id).expect("spawn returns a live id");
        let bounds = new_window.os_bounds.expect("os_bounds seeded by cascade");
        assert_eq!(bounds.origin_x, 130.0);
        assert_eq!(bounds.origin_y, 230.0);
        assert_eq!(bounds.width, 1280.0);
        assert_eq!(bounds.height, 800.0);
    }

    #[test]
    fn add_project_hide_in_other_windows_main_spawn_inserts_in_extras_only() {
        // PRD user story 14 + slice 06 cri 6: "add_project_from_window with
        // two extras present -- project ID is in both extras' hidden set,
        // not in main_window.hidden_project_ids." Pin the rule's main-spawn
        // direction: id lands in every extra; main stays clean so the new
        // project is visible there.
        let mut data = make_workspace();
        let extra_a = WindowState::default();
        let extra_a_id = extra_a.id;
        let extra_b = WindowState::default();
        let extra_b_id = extra_b.id;
        data.extra_windows = vec![extra_a, extra_b];

        data.add_project_hide_in_other_windows("p1", WindowId::Main);

        assert!(!data.main_window.hidden_project_ids.contains("p1"));
        let after_a = data.window(WindowId::Extra(extra_a_id)).unwrap();
        assert!(after_a.hidden_project_ids.contains("p1"));
        let after_b = data.window(WindowId::Extra(extra_b_id)).unwrap();
        assert!(after_b.hidden_project_ids.contains("p1"));
    }

    #[test]
    fn add_project_hide_in_other_windows_extra_spawn_inserts_in_main_and_other_extras() {
        // PRD user story 14 + slice 06 cri 7: "same call with WindowId::Extra
        // -- main's hidden set gets it, the targeted extra's does not." Pin
        // the extra-spawn direction: id lands in main + every sibling extra,
        // but the spawning extra stays clean so the new project is visible
        // there. Defends against a regression that always writes to main or
        // skips the wrong extra.
        let mut data = make_workspace();
        let extra_a = WindowState::default();
        let extra_a_id = extra_a.id;
        let extra_b = WindowState::default();
        let extra_b_id = extra_b.id;
        data.extra_windows = vec![extra_a, extra_b];

        data.add_project_hide_in_other_windows("p1", WindowId::Extra(extra_a_id));

        assert!(data.main_window.hidden_project_ids.contains("p1"));
        let after_a = data.window(WindowId::Extra(extra_a_id)).unwrap();
        assert!(!after_a.hidden_project_ids.contains("p1"));
        let after_b = data.window(WindowId::Extra(extra_b_id)).unwrap();
        assert!(after_b.hidden_project_ids.contains("p1"));
    }

    #[test]
    fn add_project_hide_in_other_windows_no_extras_main_spawn_is_noop() {
        // Single-window case: zero extras + spawn from Main -> no other
        // window exists to hide in, main stays clean. Slice 06 notes line 41:
        // "If only main exists (zero extras), the helper degenerates to a
        // no-op for the hide-elsewhere step. Single-window users see no
        // behavior change." Pre-populate main with a sibling project's
        // hidden state to ensure the call doesn't accidentally touch other
        // entries on main.
        let mut data = make_workspace();
        data.main_window
            .hidden_project_ids
            .insert("sibling".to_string());

        data.add_project_hide_in_other_windows("p1", WindowId::Main);

        assert!(!data.main_window.hidden_project_ids.contains("p1"));
        // Sibling state preserved.
        assert!(data.main_window.hidden_project_ids.contains("sibling"));
    }

    #[test]
    fn add_project_hide_in_other_windows_unknown_extra_hides_everywhere() {
        // Defensive contract: an Extra(uuid) that does not match any live
        // extra (e.g. caller raced a close, or a sentinel id signaling "no
        // spawning window") falls through both the main-skip and the
        // extra-skip and inserts the id into every window. The new project
        // has no live viewport that would benefit from default visibility,
        // so the rule degenerates to fully hidden. Mirrors the silent-no-op
        // shape of window-scoped setters targeting unknown extras.
        let mut data = make_workspace();
        let extra = WindowState::default();
        let extra_id = extra.id;
        data.extra_windows = vec![extra];

        let unknown = uuid::Uuid::new_v4();
        data.add_project_hide_in_other_windows("p1", WindowId::Extra(unknown));

        assert!(data.main_window.hidden_project_ids.contains("p1"));
        let after = data.window(WindowId::Extra(extra_id)).unwrap();
        assert!(after.hidden_project_ids.contains("p1"));
    }

    #[test]
    fn hide_project_in_all_windows_inserts_in_main_and_extras() {
        let mut data = make_workspace();
        let extra_a = WindowState::default();
        let extra_a_id = extra_a.id;
        let extra_b = WindowState::default();
        let extra_b_id = extra_b.id;
        data.extra_windows = vec![extra_a, extra_b];

        data.hide_project_in_all_windows("p1");

        assert!(data.main_window.hidden_project_ids.contains("p1"));
        let after_a = data.window(WindowId::Extra(extra_a_id)).unwrap();
        assert!(after_a.hidden_project_ids.contains("p1"));
        let after_b = data.window(WindowId::Extra(extra_b_id)).unwrap();
        assert!(after_b.hidden_project_ids.contains("p1"));
    }

    #[test]
    fn add_project_hide_in_other_windows_idempotent_on_duplicate_call() {
        // Running the same rule twice for the same id is a no-op on the
        // second pass. Pins the contract that re-applying the rule (e.g.
        // a caller that defensively re-runs after a state-mutation path)
        // doesn't toggle visibility back on. HashSet::insert returns bool
        // but never panics on duplicate; the test pins that we don't rely
        // on first-insert semantics.
        let mut data = make_workspace();
        let extra = WindowState::default();
        let extra_id = extra.id;
        data.extra_windows = vec![extra];

        data.add_project_hide_in_other_windows("p1", WindowId::Main);
        data.add_project_hide_in_other_windows("p1", WindowId::Main);

        let after = data.window(WindowId::Extra(extra_id)).unwrap();
        assert!(after.hidden_project_ids.contains("p1"));
        assert_eq!(
            after
                .hidden_project_ids
                .iter()
                .filter(|id| *id == "p1")
                .count(),
            1
        );
    }

    #[test]
    fn add_project_hide_in_other_windows_does_not_touch_widths_or_filter() {
        // The rule is scoped to hidden_project_ids. Sibling per-window
        // storage (project_widths, folder_collapsed, folder_filter,
        // os_bounds) must not be touched. Defends against a regression that
        // "clear every map on the targeted window" would silently break
        // window state on every project add.
        let mut data = make_workspace();
        let mut extra = WindowState::default();
        extra.project_widths.insert("sibling".to_string(), 0.42);
        extra.folder_collapsed.insert("f1".to_string(), true);
        extra.folder_filter = Some("f1".to_string());
        let extra_id = extra.id;
        data.extra_windows = vec![extra];

        data.add_project_hide_in_other_windows("p1", WindowId::Main);

        let after = data.window(WindowId::Extra(extra_id)).unwrap();
        assert_eq!(after.project_widths.get("sibling").copied(), Some(0.42));
        assert_eq!(after.folder_collapsed.get("f1").copied(), Some(true));
        assert_eq!(after.folder_filter.as_deref(), Some("f1"));
    }

    #[test]
    fn close_extra_window_removes_matching_entry_only() {
        // Slice 07 cri 3: close-extra removes the entry from
        // `extra_windows`. Pin the lookup-by-id contract: the call removes
        // exactly the targeted entry, leaving siblings (and main) untouched.
        // Defends against a regression that walks the Vec by index (which
        // would silently target the wrong sibling after intermediate removes)
        // or that scrubs more than the targeted entry.
        let mut data = make_workspace();
        let id_a = data.spawn_extra_window(None);
        let id_b = data.spawn_extra_window(None);
        let id_c = data.spawn_extra_window(None);
        assert_eq!(data.extra_windows.len(), 3);

        data.close_extra_window(id_b);

        assert_eq!(data.extra_windows.len(), 2);
        assert!(data.window(id_a).is_some(), "sibling A survives");
        assert!(data.window(id_b).is_none(), "targeted B is gone");
        assert!(data.window(id_c).is_some(), "sibling C survives");
    }

    #[test]
    fn close_extra_window_main_is_silent_noop() {
        // PRD line 53 + slice 07 cri 4: main is the always-present slot;
        // closing main quits the app via `LastWindowClosed`, it does NOT
        // delete persisted main state. Targeting `WindowId::Main` at this
        // helper must be a silent no-op so a future caller that
        // unconditionally routes a close event through here cannot
        // accidentally erase main's hidden set / widths / folder filter.
        let mut data = make_workspace();
        data.main_window.hidden_project_ids.insert("p1".to_string());
        let id_extra = data.spawn_extra_window(None);

        data.close_extra_window(WindowId::Main);

        // Main untouched.
        assert!(data.main_window.hidden_project_ids.contains("p1"));
        // Extras untouched.
        assert_eq!(data.extra_windows.len(), 1);
        assert!(data.window(id_extra).is_some());
    }

    #[test]
    fn close_extra_window_unknown_extra_is_silent_noop() {
        // Close-race contract: a fresh uuid that does not match any live
        // extra (e.g. a double-close where two close events fire for the
        // same OS window, or a save-then-rebuild race where the entry was
        // already pruned) is a silent no-op. Mirrors the silent-no-op shape
        // of every other window-scoped operation in this module — callers
        // do not need to pre-check existence.
        let mut data = make_workspace();
        let id_extra = data.spawn_extra_window(None);

        data.close_extra_window(WindowId::Extra(uuid::Uuid::new_v4()));

        assert_eq!(data.extra_windows.len(), 1);
        assert!(data.window(id_extra).is_some());
    }

    #[test]
    fn spawn_extra_window_two_calls_with_same_spawning_bounds_cascade_independently() {
        // Each spawn computes the cascade offset from its own caller-
        // supplied bounds; the data layer does not track "previous spawn"
        // state to chain cascades automatically. Cri 5 ("no cap") + cri
        // 6 ("from extra cascades from that extra") rely on the caller
        // (action handler) reading its own window's live bounds at each
        // press -- so two presses from the same window produce two extras
        // both at the same +30,+30 from that window. Pins the data
        // layer's stateless contract.
        let mut data = make_workspace();
        let spawning = WindowBounds {
            origin_x: 100.0,
            origin_y: 100.0,
            width: 800.0,
            height: 600.0,
        };
        let _ = data.spawn_extra_window(Some(spawning));
        let _ = data.spawn_extra_window(Some(spawning));

        let a = data.extra_windows[0].os_bounds.expect("first cascade");
        let b = data.extra_windows[1].os_bounds.expect("second cascade");
        assert_eq!(a.origin_x, 130.0);
        assert_eq!(a.origin_y, 130.0);
        assert_eq!(b.origin_x, 130.0);
        assert_eq!(b.origin_y, 130.0);
    }

    #[test]
    fn a_spec_session_is_a_session_but_not_a_task_session() {
        // The two kinds are listed apart in the sidebar, so nothing may report
        // as both — a spec session carries no task link.
        let p: ProjectData = serde_json::from_value(serde_json::json!({
            "id": "s1",
            "name": "add-login (spec)",
            "path": "/repo",
            "spec_change": "add-login",
        }))
        .unwrap();
        assert!(p.is_spec_session());
        assert!(!p.is_agent_session());
        assert!(p.is_any_agent_session());
    }

    #[test]
    fn a_session_about_a_task_is_still_a_free_form_session() {
        // An agent asked to break a task down carries both markers: the task
        // link so the task can list it, and the custom marker so it is not
        // mistaken for work on the task. Reading it as a task session would
        // give it worktrees it should not have and move the task out of Todo.
        let p: ProjectData = serde_json::from_value(serde_json::json!({
            "id": "s1",
            "name": "QBL-1 breakdown (agent)",
            "path": "/p",
            "custom_session": "QBL-1 breakdown",
            "task_ref": {
                "id": { "provider": "linear", "external_id": "u1" },
                "display_key": "QBL-1", "title": "t", "url": "http://x",
            },
        }))
        .unwrap();
        assert!(p.is_custom_session());
        assert!(p.is_any_agent_session());
        assert!(
            p.task_ref.is_some(),
            "the link is what lets the task list it"
        );
    }

    #[test]
    fn a_plain_project_is_neither_kind_of_session() {
        let p: ProjectData = serde_json::from_value(serde_json::json!({
            "id": "p1",
            "name": "okena",
            "path": "/repo",
        }))
        .unwrap();
        assert!(!p.is_spec_session());
        assert!(!p.is_agent_session());
        assert!(!p.is_any_agent_session());
    }

    #[test]
    fn a_project_written_before_spec_sessions_still_loads() {
        // Every workspace.json from before this field must absorb its absence,
        // exactly as `task_ref` did.
        let json = serde_json::json!({
            "id": "p1",
            "name": "proj",
            "path": "/tmp/proj",
        });
        let p: ProjectData = serde_json::from_value(json).expect("legacy project should load");
        assert!(p.spec_change.is_none());
        assert!(!p.is_spec_session());
    }

    #[test]
    fn project_without_task_ref_still_loads() {
        // Every workspace.json written before the harness landed lacks the
        // field. `serde(default)` must absorb that — a hard error here would
        // make an existing workspace unloadable on upgrade.
        let json = serde_json::json!({
            "id": "p1",
            "name": "proj",
            "path": "/tmp/p1",
            "layout": null
        });
        let p: ProjectData = serde_json::from_value(json).expect("legacy project should load");
        assert_eq!(p.task_ref, None);
    }

    #[test]
    fn task_ref_round_trips_through_persistence() {
        use okena_core::tasks::{TaskId, TaskRef};

        let mut p = make_project("/tmp/p");
        p.task_ref = Some(TaskRef {
            id: TaskId::new("linear", "uuid-9"),
            display_key: "LIN-9".into(),
            title: "Ship the harness".into(),
            url: "https://linear.app/x/issue/LIN-9".into(),
            parent_id: None,
            parent_key: None,
        });

        let round: ProjectData =
            serde_json::from_str(&serde_json::to_string(&p).expect("serialize"))
                .expect("deserialize");
        let got = round
            .task_ref
            .expect("task_ref should survive the round trip");
        assert_eq!(got.id, TaskId::new("linear", "uuid-9"));
        assert_eq!(got.display_key, "LIN-9");
    }

    #[test]
    fn absent_task_ref_is_omitted_from_json() {
        // `skip_serializing_if` keeps a null out of every ordinary project —
        // this file is rewritten on every quit, for every project.
        let p = make_project("/tmp/p");
        let json = serde_json::to_value(&p).expect("serialize");
        assert!(
            json.get("task_ref").is_none(),
            "unlinked project should not carry a task_ref key"
        );
    }

    #[test]
    fn a_project_counts_as_work_on_every_task_it_was_started_for() {
        use okena_core::tasks::{TaskId, TaskRef};

        let task = |id: &str| TaskRef {
            id: TaskId::new("linear", id),
            display_key: id.to_uppercase(),
            title: "t".into(),
            url: String::new(),
            parent_id: None,
            parent_key: None,
        };
        let mut p = make_project("/tmp/p");
        assert!(!p.works_on("u1"));
        p.task_ref = Some(task("u1"));
        p.also_tasks = vec![task("u2")];
        assert!(p.works_on("u1"));
        assert!(p.works_on("u2"));
        assert!(!p.works_on("u3"));
        // Its own task first: that is the one its branch is named after.
        let keys: Vec<&str> = p.linked_tasks().map(|t| t.display_key.as_str()).collect();
        assert_eq!(keys, ["U1", "U2"]);
    }

    #[test]
    fn a_project_covering_no_other_tasks_writes_no_list_of_them() {
        let p = make_project("/tmp/p");
        let json = serde_json::to_value(&p).expect("serialize");
        assert!(json.get("also_tasks").is_none(), "{json}");
    }

    #[test]
    fn a_session_keeps_the_repos_it_was_given() {
        let mut p = make_project("/tmp/p");
        // Nothing to say for a project with worktrees, and a workspace.json
        // from before the field still loads.
        let json = serde_json::to_value(&p).expect("serialize");
        assert!(json.get("repo_ids").is_none(), "{json}");
        p.repo_ids = vec!["repo1".into(), "repo2".into()];
        let back: ProjectData =
            serde_json::from_value(serde_json::to_value(&p).expect("serialize")).expect("load");
        assert_eq!(back.repo_ids, ["repo1", "repo2"]);
    }

    #[test]
    fn a_session_keeps_what_its_agent_used() {
        let mut p = make_project("/tmp/p");
        // Nothing to say before the agent has used anything, and a
        // workspace.json from before the field still loads.
        let json = serde_json::to_value(&p).expect("serialize");
        assert!(json.get("agent_usage").is_none(), "{json}");
        let usage = okena_core::agent_usage::AgentUsage {
            tokens: 1_234_567,
            output_only: false,
            cost_usd: Some(1.25),
        };
        p.agent_usage = Some(usage.clone());
        // Closing a session is what its history is read after.
        p.closed_at = Some(7);
        let back: ProjectData =
            serde_json::from_value(serde_json::to_value(&p).expect("serialize")).expect("load");
        assert_eq!(back.agent_usage, Some(usage));
    }
}

#[cfg(test)]
mod agent_session_tests {
    use super::*;

    fn project() -> ProjectData {
        ProjectData {
            worktree_ports: Vec::new(),
            worktree_setup: Default::default(),
            status: None,
            id: "p1".into(),
            name: "p".into(),
            path: "/tmp/p".into(),
            space_id: default_space(),
            layout: None,
            terminal_names: HashMap::new(),
            hidden_terminals: HashMap::new(),
            worktree_info: None,
            worktree_ids: Vec::new(),
            task_ref: None,
            also_tasks: Vec::new(),
            repo_ids: Vec::new(),
            started_by: None,
            spec_change: None,
            knowledge_root: None,
            project_scan: None,
            task_draft: None,
            custom_session: None,
            agent_purpose: None,
            context_projects: Vec::new(),
            closed_at: None,
            agent_usage: None,
            agent: None,
            folder_color: Default::default(),
            hooks: Default::default(),
            connection_id: None,
            service_terminals: HashMap::new(),
            default_shell: None,
            agent_sessions: HashMap::new(),
            hook_terminals: HashMap::new(),
            pinned: false,
            last_activity_at: None,
            is_creating: false,
            is_closing: false,
            creating_progress: None,
            verification_runs: Vec::new(),
        }
    }

    fn task() -> okena_core::tasks::TaskRef {
        okena_core::tasks::TaskRef {
            id: okena_core::tasks::TaskId::new("linear", "u1"),
            display_key: "LIN-1".into(),
            title: "t".into(),
            url: "u".into(),
            parent_id: None,
            parent_key: None,
        }
    }

    #[test]
    fn a_plain_project_is_not_an_agent_session() {
        assert!(!project().is_agent_session());
    }

    #[test]
    fn a_task_linked_non_worktree_is_an_agent_session() {
        let mut p = project();
        p.task_ref = Some(task());
        assert!(p.is_agent_session());
    }

    #[test]
    fn a_tasks_worktree_is_not_an_agent_session() {
        // Single-project work links the worktree itself; that is a repo
        // checkout, not the session rooted above several of them.
        let mut p = project();
        p.task_ref = Some(task());
        p.worktree_info = Some(WorktreeMetadata {
            custom_name: false,
            parent_project_id: "parent".into(),
            color_override: None,
            main_repo_path: String::new(),
            worktree_path: String::new(),
            branch_name: String::new(),
        });
        assert!(!p.is_agent_session());
    }
}

#[cfg(test)]
mod agent_role_tests {
    use super::{AgentRole, ProjectData};

    /// Built the way the neighbouring tests do: from the JSON a persisted
    /// project actually is, so a marker renamed on the wire fails here too.
    fn project(extra: serde_json::Value) -> ProjectData {
        let mut v = serde_json::json!({ "id": "p1", "name": "p", "path": "/p" });
        let map = v.as_object_mut().expect("object");
        for (k, value) in extra.as_object().expect("object") {
            map.insert(k.clone(), value.clone());
        }
        serde_json::from_value(v).expect("decode")
    }

    fn task_ref() -> serde_json::Value {
        serde_json::json!({
            "id": { "provider": "linear", "external_id": "uuid" },
            "display_key": "QBL-1",
            "title": "t",
            "url": ""
        })
    }

    #[test]
    fn a_plain_project_has_no_role() {
        assert_eq!(project(serde_json::json!({})).agent_role(), None);
    }

    #[test]
    fn a_worktree_on_a_task_is_not_a_session() {
        // Its agent runs in the worktree; the session is the thing above them.
        let p = project(serde_json::json!({
            "task_ref": task_ref(),
            "worktree_info": { "parent_project_id": "p0" },
        }));
        assert_eq!(p.agent_role(), None);
    }

    #[test]
    fn a_task_session_is_implementing() {
        let p = project(serde_json::json!({ "task_ref": task_ref() }));
        assert_eq!(p.agent_role(), Some(AgentRole::Implement));
    }

    #[test]
    fn a_helper_about_a_task_is_working_on_the_ticket_not_the_work() {
        // A breakdown carries both markers. Reading it as `Implement` would
        // say an agent is doing the work when it is only deciding what it is.
        let p = project(serde_json::json!({
            "task_ref": task_ref(),
            "custom_session": "QBL-1 breakdown",
        }));
        assert_eq!(p.agent_role(), Some(AgentRole::Task));
    }

    #[test]
    fn drafting_a_ticket_is_a_ticket_agent_even_with_no_ticket_yet() {
        let p = project(serde_json::json!({
            "task_draft": "Add SSO",
            "custom_session": "Draft: Add SSO",
        }));
        assert_eq!(p.agent_role(), Some(AgentRole::Task));
    }

    #[test]
    fn spec_and_knowledge_are_told_apart_from_free_form() {
        assert_eq!(
            project(serde_json::json!({ "spec_change": "add-login" })).agent_role(),
            Some(AgentRole::Spec)
        );
        assert_eq!(
            project(serde_json::json!({
                "knowledge_root": "store:acme",
                "custom_session": "Knowledge: ci",
            }))
            .agent_role(),
            Some(AgentRole::Knowledge)
        );
        assert_eq!(
            project(serde_json::json!({ "custom_session": "audit unwraps" })).agent_role(),
            Some(AgentRole::Custom)
        );
    }

    #[test]
    fn a_scan_session_is_a_scan_agent_not_a_free_form_one() {
        // It is started as a custom session too; the scan marker is the
        // narrower one and has to win.
        let p = project(serde_json::json!({
            "project_scan": "acme-api",
            "custom_session": "Map acme-api",
        }));
        assert_eq!(p.agent_role(), Some(AgentRole::Scan));
        assert!(p.is_any_agent_session());
        assert_eq!(AgentRole::Scan.badge(), "scan");
    }

    #[test]
    fn a_stored_purpose_tells_two_helpers_on_one_ticket_apart() {
        use okena_core::harness::AgentPurpose;
        let helper = |purpose: &str| {
            project(serde_json::json!({
                "task_ref": task_ref(),
                "custom_session": "QBL-1",
                "agent_purpose": { "kind": purpose },
            }))
        };
        assert_eq!(helper("breakdown").purpose(), Some(AgentPurpose::Breakdown));
        assert_eq!(helper("refine").purpose(), Some(AgentPurpose::Refine));
        // Both are still agents on the ticket rather than on its work.
        assert_eq!(helper("refine").agent_role(), Some(AgentRole::Task));
    }

    #[test]
    fn a_session_from_before_purposes_keeps_what_its_markers_meant() {
        use okena_core::harness::AgentPurpose;
        let breakdown = project(serde_json::json!({
            "task_ref": task_ref(),
            "custom_session": "QBL-1 breakdown",
        }));
        assert_eq!(breakdown.purpose(), Some(AgentPurpose::Breakdown));
        assert_eq!(
            project(serde_json::json!({ "task_ref": task_ref() })).purpose(),
            Some(AgentPurpose::Work)
        );
        assert_eq!(
            project(serde_json::json!({ "spec_change": "add-login" })).purpose(),
            Some(AgentPurpose::SpecDraft {
                root: String::new(),
                change: "add-login".into(),
            })
        );
        assert_eq!(
            project(serde_json::json!({
                "knowledge_root": "store:eng",
                "custom_session": "Knowledge: ci",
            }))
            .purpose(),
            Some(AgentPurpose::KnowledgeDraft {
                root: "store:eng".into()
            })
        );
        // No card lists these.
        for p in [
            serde_json::json!({ "task_draft": "Add SSO", "custom_session": "Draft: Add SSO" }),
            serde_json::json!({ "custom_session": "audit unwraps" }),
            serde_json::json!({}),
        ] {
            assert_eq!(project(p).purpose(), None);
        }
    }

    #[test]
    fn a_session_refining_a_document_takes_its_section_s_role() {
        let spec = project(serde_json::json!({
            "custom_session": "openspec/specs/auth/spec.md: tighten",
            "agent_purpose": {
                "kind": "spec_edit",
                "root": "store:plans",
                "path": "openspec/specs/auth/spec.md",
            },
        }));
        assert_eq!(spec.agent_role(), Some(AgentRole::Spec));
        let freeform = project(serde_json::json!({
            "custom_session": "adr/0001.md: tighten",
            "agent_purpose": {
                "kind": "freeform_edit",
                "root": "freeform:path:/notes",
                "path": "adr/0001.md",
            },
        }));
        assert_eq!(freeform.agent_role(), Some(AgentRole::Knowledge));
    }

    #[test]
    fn every_role_has_a_distinct_badge() {
        let roles = [
            AgentRole::Implement,
            AgentRole::Task,
            AgentRole::Spec,
            AgentRole::Knowledge,
            AgentRole::Scan,
            AgentRole::Custom,
        ];
        let mut badges: Vec<&str> = roles.iter().map(|r| r.badge()).collect();
        badges.sort_unstable();
        badges.dedup();
        assert_eq!(badges.len(), roles.len(), "two roles share a badge");
    }
}

#[cfg(test)]
mod space_id_tests {
    use super::{FolderData, ProjectData, WorkspaceData};

    #[test]
    fn a_project_written_before_spaces_belongs_to_default() {
        // The whole "nothing is lost or moves" promise, at the row level.
        let json = r#"{
            "id": "p1", "name": "repo", "path": "/tmp/repo", "layout": null
        }"#;
        let p: ProjectData = serde_json::from_str(json).expect("an old row still loads");
        assert_eq!(p.space_id, "default");
    }

    #[test]
    fn a_folder_written_before_spaces_belongs_to_default() {
        let json = r#"{ "id": "f1", "name": "Work", "project_ids": ["p1"] }"#;
        let f: FolderData = serde_json::from_str(json).expect("an old folder still loads");
        assert_eq!(f.space_id, "default");
    }

    #[test]
    fn a_whole_workspace_file_from_before_spaces_lands_in_default() {
        let json = r#"{
            "version": 1,
            "projects": [
                { "id": "p1", "name": "a", "path": "/a", "layout": null },
                { "id": "p2", "name": "b", "path": "/b", "layout": null }
            ],
            "project_order": ["p1", "p2"],
            "folders": [{ "id": "f1", "name": "Work", "project_ids": [] }]
        }"#;
        let data: WorkspaceData = serde_json::from_str(json).expect("an old workspace loads");
        assert!(data.projects.iter().all(|p| p.space_id == "default"));
        assert!(data.folders.iter().all(|f| f.space_id == "default"));
        assert_eq!(data.project_order, ["p1", "p2"]);
    }

    #[test]
    fn a_space_id_survives_a_round_trip() {
        let json = r#"{
            "id": "p1", "name": "repo", "path": "/tmp/repo", "layout": null,
            "space_id": "client-a"
        }"#;
        let p: ProjectData = serde_json::from_str(json).expect("loads");
        assert_eq!(p.space_id, "client-a");
        let saved = serde_json::to_string(&p).expect("serialize");
        let back: ProjectData = serde_json::from_str(&saved).expect("reload");
        assert_eq!(back.space_id, "client-a");
    }
}
