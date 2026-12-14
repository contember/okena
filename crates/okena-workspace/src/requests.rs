//! UI request types for transient view-to-view communication.
//!
//! These types describe UI interactions (context menus, overlays, rename dialogs)
//! and are never persisted. They flow through `Workspace`'s request queues.

/// Request to show context menu at a position
#[derive(Clone, Debug)]
pub struct ContextMenuRequest {
    pub project_id: String,
    pub position: gpui::Point<gpui::Pixels>,
}

/// Request to show folder context menu at a position
#[derive(Clone, Debug)]
pub struct FolderContextMenuRequest {
    pub folder_id: String,
    pub folder_name: String,
    pub position: gpui::Point<gpui::Pixels>,
}

/// Project-scoped overlay request. Carries a `project_id` once;
/// the specific overlay is in `kind`.
#[derive(Clone, Debug)]
pub struct ProjectOverlay {
    pub project_id: String,
    pub kind: ProjectOverlayKind,
}

/// How the terminal menu was opened and which contextual sections it needs.
#[derive(Clone, Debug)]
pub enum TerminalMenuInvocation {
    Content {
        has_selection: bool,
        link_url: Option<String>,
    },
    Header {
        include_primary_actions: bool,
        /// Header split buttons may target the tab group instead of its active leaf.
        split_layout_path: Option<Vec<usize>>,
    },
}

impl TerminalMenuInvocation {
    /// Selection/clipboard entries only make sense on a right-click in the content.
    pub fn includes_content_actions(&self) -> bool {
        matches!(self, Self::Content { .. })
    }

    /// Add-tab/split/close: shown unless the trigger already sits next to them.
    pub fn includes_primary_actions(&self) -> bool {
        match self {
            Self::Content { .. } => true,
            Self::Header {
                include_primary_actions,
                ..
            } => *include_primary_actions,
        }
    }
}

/// The specific overlay to show for a project.
#[derive(Clone, Debug)]
pub enum ProjectOverlayKind {
    ContextMenu {
        position: gpui::Point<gpui::Pixels>,
    },
    ShellSelector {
        terminal_id: String,
        current_shell: okena_terminal::shell_config::ShellType,
    },
    DiffViewer {
        file: Option<String>,
        mode: Option<okena_core::types::DiffMode>,
        commit_message: Option<String>,
        /// Commit list for navigation (prev/next) in the diff viewer.
        commits: Option<Vec<okena_git::CommitLogEntry>>,
        /// Current index into the commits list.
        commit_index: Option<usize>,
    },
    TerminalMenu {
        terminal_id: String,
        layout_path: Vec<usize>,
        position: gpui::Point<gpui::Pixels>,
        /// Resolved at the trigger, which already holds the pane's backend.
        can_export_buffer: bool,
        invocation: TerminalMenuInvocation,
    },
    /// Annotate the terminal's current selection and send it back to it.
    /// `position` anchors the composer, normally just under the selection.
    AnnotateSelection {
        terminal_id: String,
        position: gpui::Point<gpui::Pixels>,
    },
    TabContextMenu {
        tab_index: usize,
        num_tabs: usize,
        layout_path: Vec<usize>,
        position: gpui::Point<gpui::Pixels>,
    },
    ShowServiceLog {
        service_name: String,
    },
    ShowHookTerminal {
        terminal_id: String,
    },
    FileSearch,
    ContentSearch,
    FileBrowser,
    /// Open a specific file (project-relative path) in the file viewer.
    FileViewer {
        relative_path: String,
    },
    /// Resolve a terminal-emitted path on the daemon that owns the terminal.
    TerminalPathViewer {
        terminal_id: String,
        path: String,
        line: Option<u32>,
        column: Option<u32>,
    },
    ColorPicker {
        position: gpui::Point<gpui::Pixels>,
    },
    WorktreeList {
        position: gpui::Point<gpui::Pixels>,
    },
    /// The status picker under a column header's status pill.
    StatusPicker {
        position: gpui::Point<gpui::Pixels>,
    },
    /// The Start a test environment dialog of an agent session.
    TestEnvStart,
}

/// Folder-scoped overlay request. Carries a `folder_id` once;
/// the specific overlay is in `kind`.
#[derive(Clone, Debug)]
pub struct FolderOverlay {
    pub folder_id: String,
    pub kind: FolderOverlayKind,
}

/// The specific overlay to show for a folder.
#[derive(Clone, Debug)]
pub enum FolderOverlayKind {
    ContextMenu {
        folder_name: String,
        position: gpui::Point<gpui::Pixels>,
    },
    ColorPicker {
        position: gpui::Point<gpui::Pixels>,
    },
}

/// What the New agent dialog opens with.
///
/// Empty for a session started from nothing. A launcher whose "configure"
/// hands off to the dialog fills in what it would have started, so configuring
/// is adjusting that rather than retyping it.
#[derive(Clone, Debug, Default)]
pub struct NewAgentPrefill {
    /// Replaces the dialog's "New agent" heading.
    pub heading: Option<String>,
    pub goal: String,
    /// The standing job the session is for, when the dialog was opened for
    /// one. It names the flow the brief comes from, which the launcher's chip
    /// shows, and makes `goal` the optional summary that flow wraps.
    pub brief: Option<okena_core::harness::SessionBrief>,
    pub name: String,
    /// Task the session is about, carried through to the start.
    pub task: Option<okena_core::tasks::TaskRef>,
    /// Where the agent works; empty leaves it to the daemon.
    pub root: String,
    /// Projects to pick, as the daemon names them.
    pub project_ids: Vec<String>,
    /// Context to hand the agent.
    pub context: Vec<okena_core::context::ContextRef>,
    /// Which card started it, carried through to the start.
    pub purpose: Option<okena_core::harness::AgentPurpose>,
    /// The daemon to start it on; `None` is this machine's.
    pub connection_id: Option<String>,
}

/// Requests consumed by WindowView::process_pending_requests().
///
/// Project-scoped and folder-scoped variants are grouped into
/// `ProjectOverlay` and `FolderOverlay` to avoid duplicating
/// `project_id` / `folder_id` across every variant. Global and
/// remote variants remain flat.
#[derive(Clone, Debug)]
pub enum OverlayRequest {
    Project(ProjectOverlay),
    Folder(FolderOverlay),
    /// Open the "New project" dialog; `target_connection_id` preselects a
    /// remote host (`None` keeps the local target).
    AddProjectDialog {
        target_connection_id: Option<String>,
    },
    /// Configure and start a free-form agent session, starting from `prefill`.
    NewAgentDialog(Box<NewAgentPrefill>),
    /// The agent launcher: pick where, and start.
    AgentLauncher,
    /// The agent studio for a session: a canvas of everything related to it.
    /// With `for_change`, centred on the session that drives the session's
    /// OpenSpec change instead, so every agent on it is around the middle.
    AgentStudio {
        project_id: String,
        for_change: bool,
    },
    /// The project studio: a Linear project and its project run on the
    /// studio's canvas, read from the machine `connection_id` names (`None`:
    /// this machine's daemon).
    ProjectStudio {
        connection_id: Option<String>,
        centre: okena_core::project_studio::StudioCentre,
    },
    /// Offer to remove a worktree, through the close-worktree dialog.
    CloseWorktree {
        project_id: String,
    },
    /// Open the settings modal, optionally on a named page and at a named
    /// section of it.
    ///
    /// Strings rather than the panel's own enum: that type lives in the app
    /// crate, and this one is shared with crates that cannot see it. An
    /// unknown page or section opens settings anyway — landing somewhere is
    /// better than not opening.
    Settings {
        page: Option<String>,
        /// A part of the page to land on, e.g. `add` for a store form.
        section: Option<String>,
    },
    /// "Add machine by address": pair with a daemon that already runs.
    RemoteConnect,
    /// "Add machine": join a Linux box over SSH through the local daemon.
    MachineJoin,
    RemoteConnectionContextMenu {
        connection_id: String,
        connection_name: String,
        is_pairing: bool,
        /// Whether the connection currently uses TLS (drives the Upgrade item).
        tls: bool,
        position: gpui::Point<gpui::Pixels>,
    },
}

/// Requests consumed by Sidebar::render()
#[derive(Clone, Debug)]
pub enum SidebarRequest {
    SetActiveProjectsExpanded {
        expanded: bool,
    },
    RenameProject {
        project_id: String,
        project_name: String,
    },
    RenameFolder {
        folder_id: String,
        folder_name: String,
    },
    QuickCreateWorktree {
        project_id: String,
    },
    /// Show the live Agents list, leaving the closed agents' history: a
    /// closed session was reopened, and belongs there again.
    ShowLiveAgents,
}

/// Requests from the sidebar to the window's main content area.
///
/// The sidebar and the window live in different crates and never hold each
/// other's entities, so nav clicks travel through the same `RequestBroker` the
/// overlay and sidebar requests already use.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum WorkbenchRequest {
    /// Open the harness view as a tab in the main area (or focus it if the tab
    /// is already open).
    OpenHarnessView(okena_core::harness::HarnessSection),
    /// Open an extension's view, by its
    /// [`extension_key`](crate::extensions_state::extension_key).
    OpenExtensionView { key: String },
    /// Open the Extensions page, where extensions are installed, turned on
    /// and off, configured and removed. `open` shows that extension's details,
    /// by key.
    OpenExtensionsPage { open: Option<String> },
    /// Open Harness → Library on one document: `path` inside the origin with
    /// the Library key `root_key` (`knowledge:store:eng`,
    /// `spec:path:/work/app`). How the project info panel opens a project
    /// map's docs, a project's specs and its changes' proposals, and how a
    /// launcher opens its brief.
    OpenLibraryDoc { root_key: String, path: String },
    /// Open Harness → Library on an origin with nothing selected, by its
    /// Library key. How a project info panel's store chip opens the store the
    /// project follows.
    OpenLibraryRoot { root_key: String },
    /// Show one project's info panel, focusing its column. How a link on one
    /// project's panel opens the other project's.
    ShowProjectInfo { project_id: String },
    /// Open Harness → Tasks with one task selected, by its provider and its
    /// id there. How an agent panel's task card opens the task it works on —
    /// often one that is not in the list, like a closed epic.
    OpenTask {
        provider: String,
        external_id: String,
    },
    /// Open the form that adds a space: a name, a task backend connection
    /// (reused or new) and the filters to scope it to.
    AddSpace,
    /// Rename a space. Never Default, which the selector does not offer it on.
    RenameSpace { space_id: String },
    /// Confirm deleting a space, after naming the projects and agents in it.
    DeleteSpace { space_id: String },
    /// Edit a space's task backend connection and its filters.
    EditSpaceTasks { space_id: String },
    /// Open the orchestrator of the daemon behind `connection_id` (the local
    /// one is `LOCAL_DAEMON_CONNECTION_ID`): start it there if it is not
    /// open, then focus its session.
    OpenOrchestrator { connection_id: String },
}
