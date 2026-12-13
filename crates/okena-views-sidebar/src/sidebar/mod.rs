//! Sidebar view with project and terminal list
//!
//! The sidebar provides navigation for projects and terminals, with features for:
//! - Adding/managing projects
//! - Renaming terminals and projects
//! - Drag-and-drop project reordering
//! - Folder color customization
//! - Organizing projects into collapsible folders

mod active_agents_view;
mod agents_section;
mod bulk;
mod cursor;
mod harness_nav;
mod list_header;
mod project_agents;
mod renames;
mod render;
pub(crate) mod section_header;
pub(crate) mod sections;
pub(crate) mod status_groups;
mod space_selector;
mod worktree;

#[cfg(test)]
mod cursor_order_test;
#[cfg(test)]
mod from_project_test;
#[cfg(test)]
mod project_agents_test;
#[cfg(test)]
mod window_test;

pub use harness_nav::harness_nav_entries;

use gpui::*;
use okena_core::api::ActionRequest;
use okena_core::theme::FolderColor;
use okena_services::manager::ServiceManager;
use okena_terminal::TerminalsRegistry;
use okena_transport::client::{ConnectionStatus, RemoteConnectionConfig};
use okena_ui::click_detector::ClickDetector;
use okena_ui::rename_state::RenameState;
use okena_workspace::request_broker::RequestBroker;
use okena_workspace::state::{FolderData, ProjectData, WindowId, Workspace};
use std::collections::{HashMap, HashSet};

/// The projects the sidebar may draw, by id — the active space's, and nothing
/// else — plus the same ids as a set for the worktree-parent lookups.
///
/// The render walk and the cursor walk are two separate passes over
/// `project_order` that must agree about what is on screen, so they resolve
/// through this one map. An id `project_order` holds that is not in it belongs
/// to another space and is simply skipped.
pub(super) fn visible_projects_by_id(
    workspace: &Workspace,
) -> (HashMap<&str, &ProjectData>, HashSet<&str>) {
    let by_id: HashMap<&str, &ProjectData> = workspace
        .projects_in_active_space()
        .map(|p| (p.id.as_str(), p))
        .collect();
    let ids: HashSet<&str> = by_id.keys().copied().collect();
    (by_id, ids)
}

/// The folder `id` names, when it belongs to the space showing.
///
/// A folder from another space must not render at all — resolved through
/// `visible_projects_by_id` its projects would all be missing, leaving an
/// empty folder row with no way to tell why.
pub(super) fn visible_folder<'a>(workspace: &'a Workspace, id: &str) -> Option<&'a FolderData> {
    workspace
        .data()
        .folders
        .iter()
        .find(|f| f.id == id && f.space_id == workspace.active_space())
}

/// Callback for dispatching actions for a given project.
/// Arguments: (project_id, action, cx)
pub type DispatchActionFn = Box<dyn Fn(&str, ActionRequest, &mut App)>;

/// Callback to get current app settings needed by the sidebar.
pub type GetSettingsFn = Box<dyn Fn(&App) -> SidebarSettings>;

/// Settings needed by the sidebar.
#[derive(Clone)]
pub struct SidebarSettings {
    pub worktree_path_template: String,
    pub hooks: okena_workspace::settings::HooksConfig,
    /// Mixed list or one section per host.
    pub remote_layout: okena_workspace::settings::RemoteSidebarLayout,
    /// How CPU / memory per host is drawn, if at all.
    pub host_stats: okena_workspace::settings::HostStatsStyle,
    /// What the ring before a worktree row shows.
    pub worktree_marker: okena_workspace::settings::WorktreeMarker,
    /// Thin guide in the parent's colour down an expanded family.
    pub worktree_guide: bool,
    /// Bell on a worktree row while one of its terminals needs attention.
    pub worktree_attention: bool,
    /// Render the cross-project AGENTS section.
    pub show_agents: bool,
}

impl Default for SidebarSettings {
    fn default() -> Self {
        Self {
            worktree_path_template: String::new(),
            hooks: Default::default(),
            remote_layout: Default::default(),
            host_stats: Default::default(),
            worktree_marker: Default::default(),
            worktree_guide: false,
            worktree_attention: false,
            show_agents: true,
        }
    }
}

/// Snapshot of a remote connection for rendering.
pub struct RemoteConnectionSnapshot {
    pub config: RemoteConnectionConfig,
    pub status: ConnectionStatus,
    /// Latest `system_stats_changed` push from that daemon, if any.
    pub system_stats: Option<okena_core::api::ApiSystemStats>,
    /// Whether `automations.orchestrator.enabled` is on for this daemon.
    pub orchestrator_enabled: bool,
}

/// Callback to get remote connection snapshots for rendering.
pub type GetRemoteConnectionsFn = Box<dyn Fn(&App) -> Vec<RemoteConnectionSnapshot>>;

/// Callback to send a remote action to a connection.
/// Arguments: (conn_id, action, cx)
pub type SendRemoteActionFn = Box<dyn Fn(&str, ActionRequest, &mut App)>;

/// Callback to dispatch an action to a connection by id, with id-stripping (the
/// connection-targeted analog of [`DispatchActionFn`], for folder-scoped and
/// workspace-global actions that carry no project to resolve a connection from).
/// Arguments: (conn_id, action, cx)
pub type DispatchForConnectionFn = Box<dyn Fn(&str, ActionRequest, &mut App)>;

/// Callback to get the server folder ID for a remote folder reorder operation.
/// Arguments: (conn_id, prefixed_project_id, cx) -> Option<folder_id>
pub type GetRemoteFolderFn = Box<dyn Fn(&str, &str, &App) -> Option<String>>;

/// Sub-category group kind within an expanded project.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub enum GroupKind {
    Terminals,
    Services,
    Hooks,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum SidebarHeaderMenu {
    Create,
    /// View options for the current list: how it is ordered and laid out.
    Overflow,
}

impl GroupKind {
    pub fn label(&self) -> &'static str {
        match self {
            GroupKind::Terminals => "Terminals",
            GroupKind::Services => "Services",
            GroupKind::Hooks => "Hooks",
        }
    }
}

/// Identifies each visible row in the sidebar for keyboard cursor navigation.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum SidebarCursorItem {
    Folder {
        folder_id: String,
    },
    Project {
        project_id: String,
    },
    WorktreeProject {
        project_id: String,
    },
    /// An agent session shown under a worktree or repo in the Projects list.
    Agent {
        project_id: String,
    },
    GroupHeader {
        project_id: String,
        group: GroupKind,
    },
    Terminal {
        project_id: String,
        terminal_id: String,
    },
    Service {
        project_id: String,
        service_name: String,
    },
    #[allow(dead_code)]
    Hook {
        project_id: String,
        terminal_id: String,
    },
    #[allow(dead_code)]
    RemoteConnection {
        connection_id: String,
    },
    #[allow(dead_code)]
    RemoteProject {
        connection_id: String,
        project_id: String,
    },
}

/// Which list the sidebar body is showing.
///
/// Per-sidebar and not persisted: it is a view toggle, so every window opens
/// on the same list. That list is Agents: the running work is what you come
/// back to okena to check on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Default)]
pub enum SidebarList {
    Projects,
    #[default]
    Agents,
}

/// Sidebar view with project and terminal list
pub struct Sidebar {
    /// Identifies which window-scoped slot on the shared `Workspace` this
    /// sidebar addresses (folder filter, hidden set, widths, collapse, focus
    /// zoom). Today every reader of window-scoped state inside this entity's
    /// impl still passes the literal `WindowId::Main` at the call site;
    /// subsequent slice 03 commits migrate those readers (cursor.rs, mod.rs,
    /// folder_list.rs, project_list.rs -- all `impl Sidebar`) to route
    /// through `self.window_id`. Slice 05 then spawns extra windows that
    /// mint `WindowId::Extra(uuid)` and thread it in here so each `Sidebar`
    /// sees only its own per-window state.
    pub(crate) list: SidebarList,
    /// Whether the Agents tab shows the closed sessions — its history — in
    /// place of the live ones. Swapped by the header's history button.
    pub(crate) show_closed_agents: bool,
    pub(crate) window_id: WindowId,
    pub(crate) workspace: Entity<Workspace>,
    pub(crate) focus_manager: Entity<okena_workspace::focus::FocusManager>,
    pub request_broker: Entity<RequestBroker>,
    pub(crate) pending_bulk_cursor: Option<SidebarCursorItem>,
    pub terminals: TerminalsRegistry,
    /// Terminal rename state: (project_id, terminal_id)
    pub terminal_rename: Option<RenameState<(String, String)>>,
    /// Double-click detector for terminals
    pub(crate) terminal_click_detector: ClickDetector<String>,
    /// Project rename state
    pub project_rename: Option<RenameState<String>>,
    /// Double-click detector for projects
    pub(crate) project_click_detector: ClickDetector<String>,
    /// Folder rename state
    pub folder_rename: Option<RenameState<String>>,
    /// Double-click detector for folders
    pub(crate) folder_click_detector: ClickDetector<String>,
    /// Sidebar requests drained from Workspace by observer, applied in render() (needs Window)
    pub(crate) pending_sidebar_requests: Vec<okena_workspace::requests::SidebarRequest>,
    /// Focus handle for keyboard event capture
    pub(crate) focus_handle: FocusHandle,
    /// Scroll handle for programmatic scrolling
    pub(crate) scroll_handle: ScrollHandle,
    /// Current keyboard cursor position (index into flat item list)
    pub(crate) cursor_index: Option<usize>,
    /// Saved focus handle to restore when leaving sidebar
    pub saved_focus: Option<FocusHandle>,
    /// Collapsed state for remote connections
    pub collapsed_connections: HashMap<String, bool>,
    /// Callback for dispatching actions (replaces ActionDispatcher + backend)
    pub(crate) dispatch_action: Option<DispatchActionFn>,
    /// Service manager (optional - set after creation)
    pub service_manager: Option<Entity<ServiceManager>>,
    /// Collapsed state for group headers (Terminals/Services) per project
    pub(crate) collapsed_groups: HashSet<(String, GroupKind)>,
    /// Parent project IDs with in-flight worktree creation (debounce guard)
    pub(crate) creating_worktree: HashSet<String>,
    /// Callback to get remote connections
    pub(crate) get_remote_connections: Option<GetRemoteConnectionsFn>,
    /// Callback to read the app settings the sidebar depends on
    pub(crate) get_settings: Option<GetSettingsFn>,
    /// Callback to send remote actions
    pub(crate) send_remote_action: Option<SendRemoteActionFn>,
    /// Callback to dispatch a folder-scoped / workspace-global action to a
    /// connection by id (with id-stripping). See [`DispatchForConnectionFn`].
    pub(crate) dispatch_for_connection: Option<DispatchForConnectionFn>,
    /// Callback to get remote folder ID for reordering
    pub(crate) get_remote_folder: Option<GetRemoteFolderFn>,
    /// Last computed activity-view ordering `(tier, project_id)`. Reused while
    /// the pointer is inside the sidebar (hover-freeze) so rows don't reshuffle
    /// out from under the cursor; recomputed once the pointer leaves.
    pub(crate) activity_order_cache: Vec<(crate::activity_order::ActivityTier, String)>,
    /// True while the pointer is hovering the sidebar scroll area. Freezes the
    /// activity-view ordering so a finishing command / bell doesn't reshuffle
    /// rows mid-interaction.
    pub(crate) activity_pointer_inside: bool,
    /// Cursor-navigable items for the activity view, in exact rendered order
    /// (project rows + their expanded group/terminal children; tier headers
    /// and the attention mirror are not navigable). Rebuilt every render of the
    /// activity path; `build_cursor_items` returns this verbatim in activity
    /// mode so keyboard nav lines up 1:1 with what's on screen. Empty in manual
    /// mode.
    pub(crate) activity_cursor_items: Vec<SidebarCursorItem>,
    /// Scroll-child index for each `cursor_index`, populated every render by
    /// both paths. The scroll container interleaves non-navigable children
    /// (the leading drop zone and attention section in the manual view; tier
    /// headers in the activity view) with the navigable rows, so `cursor_index`
    /// is not the scroll-child index — this maps one to the other.
    pub(crate) cursor_scroll_indices: Vec<usize>,
    header_menu: Option<SidebarHeaderMenu>,
    pub(super) create_button_bounds: Bounds<Pixels>,
    /// The space-selector row's own bounds, measured as it paints, so the
    /// overflow arithmetic knows how many dots the sidebar's width allows.
    /// Zero on the first frame, which reads as "one dot" and self-corrects.
    pub(super) space_row_bounds: Bounds<Pixels>,
    /// The spaces behind the **+N** chip while its menu is open: id, name, and
    /// whether one of its agents is waiting.
    pub(super) space_overflow_menu: Option<Vec<(String, String, bool)>>,
    /// The space whose menu is open (rename / tasks / delete), and where its
    /// dot was, so the menu appears under it.
    pub(super) space_menu: Option<(String, Point<Pixels>)>,
    /// The agent whose menu is open (pin / rename), and where it was
    /// right-clicked.
    pub(super) agent_menu: Option<(String, Point<Pixels>)>,
    pub(super) overflow_button_bounds: Bounds<Pixels>,
    /// The Active agents view's rows as last drawn, `(tier, project id)`.
    /// Held while the pointer is over the list (`activity_pointer_inside`) so
    /// rows don't move under a click; see `active_agents::hold_order`.
    pub(crate) active_agents_order: Vec<(okena_workspace::state::active_agents::AgentTier, String)>,
    /// Whether the Active view also shows agents quiet for longer than the
    /// idle cutoff. A passing look, so not persisted.
    pub(crate) active_agents_show_all: bool,
}

impl Sidebar {
    pub fn new(
        window_id: WindowId,
        workspace: Entity<Workspace>,
        focus_manager: Entity<okena_workspace::focus::FocusManager>,
        request_broker: Entity<RequestBroker>,
        terminals: TerminalsRegistry,
        cx: &mut Context<Self>,
    ) -> Self {
        // Re-render when the active harness view changes so the nav highlight
        // follows the window. Shared through a global entity because the
        // sidebar and the window hold no handle to each other.
        if let Some(harness) = okena_workspace::harness_state::harness_state_entity(cx) {
            cx.observe(&harness, |_this, _state, cx| cx.notify())
                .detach();
        }
        // And when an agent's memory figure changes.
        if let Some(memory) = okena_workspace::process_memory::process_memory_entity(cx) {
            cx.observe(&memory, |_this, _state, cx| cx.notify())
                .detach();
        }
        // And when extensions with views come and go.
        if let Some(extensions) = okena_workspace::extensions_state::extensions_entity(cx) {
            cx.observe(&extensions, |_this, _state, cx| cx.notify())
                .detach();
        }

        // Observe RequestBroker to drain sidebar requests outside of render().
        // Requests are stored in pending_sidebar_requests and applied in render()
        // where Window access is available (needed for focus/rename).
        cx.observe(&request_broker, |this, _broker, cx| {
            if !this.request_broker.read(cx).has_sidebar_requests() {
                return;
            }
            let requests = this
                .request_broker
                .update(cx, |broker, _cx| broker.drain_sidebar_requests());
            this.pending_sidebar_requests.extend(requests);
            cx.notify();
        })
        .detach();

        // The Sidebar renders inside a `.cached()` view (window render), so it
        // only repaints when a notify comes from an entity it observes. It
        // derives per-project state straight from the Workspace — project data,
        // git status, and transient lifecycle flags (`is_closing`/`is_creating`)
        // read via `is_project_closing`/`is_creating_project`. Without observing
        // the Workspace, a workspace-only mutation (e.g. `mark_closing_project`,
        // which notifies the Workspace but pushes no remote snapshot) never
        // invalidates the cache, so the row stays stale until an unrelated
        // snapshot happens to repaint. Matches status_bar/project_column, which
        // observe the workspace for the same reason.
        cx.observe(&workspace, |_this, _ws, cx| cx.notify())
            .detach();

        // Host CPU / memory arrives as a WS push that stores the value without
        // notifying anyone (the status bar repaints on its own timer). While
        // the sidebar shows those stats, poll at the same cadence so headers
        // and connection rows stay fresh; otherwise this loop is a no-op.
        cx.spawn(async move |this: WeakEntity<Sidebar>, cx| {
            let mut ticks: u32 = 0;
            loop {
                smol::Timer::after(std::time::Duration::from_secs(2)).await;
                ticks = ticks.wrapping_add(1);
                let result = this.update(cx, |this, cx| {
                    // The Active agents view says "5 min ago" and drops agents
                    // that pass the idle cutoff: redraw it twice a minute.
                    let active_view = this.list == SidebarList::Agents
                        && !this.show_closed_agents
                        && this.agent_list_view(cx).is_active();
                    if this.sidebar_settings(cx).host_stats.is_on()
                        || (active_view && ticks.is_multiple_of(15))
                    {
                        cx.notify();
                    }
                });
                if result.is_err() {
                    break;
                }
            }
        })
        .detach();

        // Hook terminals are displayed in the dedicated HookPanel, so we no
        // longer auto-expand the sidebar project when hooks appear.

        Self {
            list: SidebarList::default(),
            show_closed_agents: false,
            window_id,
            workspace,
            focus_manager,
            request_broker,
            pending_bulk_cursor: None,
            terminals,
            terminal_rename: None,
            terminal_click_detector: ClickDetector::new(),
            project_rename: None,
            project_click_detector: ClickDetector::new(),
            folder_rename: None,
            folder_click_detector: ClickDetector::new(),
            pending_sidebar_requests: Vec::new(),
            focus_handle: cx.focus_handle(),
            scroll_handle: ScrollHandle::new(),
            cursor_index: None,
            saved_focus: None,
            collapsed_connections: HashMap::new(),
            dispatch_action: None,
            service_manager: None,
            collapsed_groups: HashSet::new(),
            creating_worktree: HashSet::new(),
            get_remote_connections: None,
            get_settings: None,
            send_remote_action: None,
            dispatch_for_connection: None,
            get_remote_folder: None,
            activity_order_cache: Vec::new(),
            activity_pointer_inside: false,
            activity_cursor_items: Vec::new(),
            cursor_scroll_indices: Vec::new(),
            header_menu: None,
            create_button_bounds: Bounds::default(),
            space_row_bounds: Bounds::default(),
            space_overflow_menu: None,
            space_menu: None,
            agent_menu: None,
            overflow_button_bounds: Bounds::default(),
            active_agents_order: Vec::new(),
            active_agents_show_all: false,
        }
    }

    /// Identifies which window-scoped slot on the shared `Workspace` this
    /// sidebar addresses. Always `WindowId::Main` today (single-window
    /// runtime); slice 05 spawns extras that mint distinct
    /// `WindowId::Extra(uuid)`s. Field is read directly within the impl via
    /// `self.window_id`; this public getter exists for external callers
    /// (e.g. the slice 05 spawn flow on `Okena`) that need to address
    /// window-scoped state on `Workspace` in the same window this sidebar
    /// inhabits. Note: the dead_code lint tracks fields and methods as
    /// separate items, so a future runtime read of `self.window_id` does
    /// NOT mark this getter as used; the attribute stays until an external
    /// caller of the getter lands.
    #[allow(dead_code)]
    pub fn window_id(&self) -> WindowId {
        self.window_id
    }

    /// Set the dispatch action callback.
    pub fn set_dispatch_action(&mut self, f: DispatchActionFn) {
        self.dispatch_action = Some(f);
    }

    /// Set the remote connections callback.
    pub fn set_remote_connections(&mut self, f: GetRemoteConnectionsFn) {
        self.get_remote_connections = Some(f);
    }

    /// Set the settings callback.
    pub fn set_get_settings(&mut self, f: GetSettingsFn) {
        self.get_settings = Some(f);
    }

    /// Current sidebar-relevant settings (defaults when no callback is wired,
    /// e.g. in tests).
    pub(crate) fn sidebar_settings(&self, cx: &App) -> SidebarSettings {
        self.get_settings
            .as_ref()
            .map(|f| (f)(cx))
            .unwrap_or_default()
    }

    /// Owned snapshots of every connection, loopback included.
    pub(crate) fn remote_connection_snapshots(&self, cx: &App) -> Vec<RemoteConnectionSnapshot> {
        self.get_remote_connections
            .as_ref()
            .map(|f| (f)(cx))
            .unwrap_or_default()
    }

    /// Set the send remote action callback.
    pub fn set_send_remote_action(&mut self, f: SendRemoteActionFn) {
        self.send_remote_action = Some(f);
    }

    /// Set the connection-targeted dispatch callback.
    pub fn set_dispatch_for_connection(&mut self, f: DispatchForConnectionFn) {
        self.dispatch_for_connection = Some(f);
    }

    /// Set the get remote folder callback.
    pub fn set_get_remote_folder(&mut self, f: GetRemoteFolderFn) {
        self.get_remote_folder = Some(f);
    }

    /// Dispatch an action for a project using the dispatch callback.
    pub(crate) fn dispatch_action_for_project(
        &self,
        project_id: &str,
        action: ActionRequest,
        cx: &mut App,
    ) {
        if let Some(ref dispatch) = self.dispatch_action {
            (dispatch)(project_id, action, cx);
        }
    }

    /// Dispatch a folder-scoped action to the connection that owns the folder.
    /// Folder ids are `remote:<conn>:<id>`; the dispatcher strips the prefix
    /// against the resolved connection. Falls back to the local daemon for an
    /// unprefixed id.
    pub(crate) fn dispatch_action_for_folder(
        &self,
        folder_id: &str,
        action: ActionRequest,
        cx: &mut App,
    ) {
        let conn_id = folder_id
            .strip_prefix("remote:")
            .and_then(|rest| rest.split(':').next())
            .unwrap_or(okena_transport::client::LOCAL_DAEMON_CONNECTION_ID);
        if let Some(ref dispatch) = self.dispatch_for_connection {
            (dispatch)(conn_id, action, cx);
        }
    }

    /// Dispatch a workspace-global action (e.g. creating a folder) to the local
    /// daemon, which owns the authoritative workspace; the result mirrors back
    /// on the next snapshot.
    pub(crate) fn dispatch_daemon_action(&self, action: ActionRequest, cx: &mut App) {
        if let Some(ref dispatch) = self.dispatch_for_connection {
            (dispatch)(
                okena_transport::client::LOCAL_DAEMON_CONNECTION_ID,
                action,
                cx,
            );
        }
    }

    /// Check for double-click on terminal and return true if detected
    pub fn check_double_click(&mut self, terminal_id: &str) -> bool {
        self.terminal_click_detector.check(terminal_id.to_string())
    }

    pub(super) fn sidebar_tree<'a>(
        &self,
        cx: &'a App,
    ) -> Option<&'a okena_workspace::state::SidebarTreeState> {
        self.workspace
            .read(cx)
            .data()
            .window(self.window_id)
            .map(|window| &window.sidebar_tree)
    }

    pub(crate) fn is_project_expanded(&self, project_id: &str, cx: &App) -> bool {
        self.sidebar_tree(cx)
            .is_some_and(|tree| tree.expanded_projects.contains(project_id))
    }

    pub(crate) fn are_worktrees_expanded(&self, project_id: &str, cx: &App) -> bool {
        self.sidebar_tree(cx)
            .is_none_or(|tree| !tree.collapsed_worktrees.contains(project_id))
    }

    pub(crate) fn toggle_expanded(&mut self, project_id: &str, cx: &mut Context<Self>) {
        let expanded = !self.is_project_expanded(project_id, cx);
        self.workspace.update(cx, |ws, cx| {
            ws.update_sidebar_tree(
                self.window_id,
                |tree| {
                    tree.set_project_expanded(project_id, expanded);
                },
                cx,
            );
        });
    }

    pub(crate) fn toggle_worktrees_collapsed(&mut self, project_id: &str, cx: &mut Context<Self>) {
        self.workspace.update(cx, |ws, cx| {
            ws.update_sidebar_tree(
                self.window_id,
                |tree| {
                    if !tree.collapsed_worktrees.remove(project_id) {
                        tree.collapsed_worktrees.insert(project_id.to_owned());
                    }
                },
                cx,
            );
        });
    }

    pub(crate) fn toggle_group(
        &mut self,
        project_id: &str,
        group: GroupKind,
        cx: &mut Context<Self>,
    ) {
        if group == GroupKind::Terminals {
            self.workspace.update(cx, |ws, cx| {
                ws.update_sidebar_tree(
                    self.window_id,
                    |tree| {
                        if !tree.collapsed_terminals.remove(project_id) {
                            tree.collapsed_terminals.insert(project_id.to_owned());
                        }
                    },
                    cx,
                );
            });
        } else {
            let key = (project_id.to_owned(), group);
            if !self.collapsed_groups.remove(&key) {
                self.collapsed_groups.insert(key);
            }
        }
    }

    pub(crate) fn is_group_collapsed(&self, project_id: &str, group: &GroupKind, cx: &App) -> bool {
        if *group == GroupKind::Terminals {
            self.sidebar_tree(cx)
                .is_some_and(|tree| tree.collapsed_terminals.contains(project_id))
        } else {
            self.collapsed_groups
                .contains(&(project_id.to_owned(), group.clone()))
        }
    }

    pub(crate) fn request_context_menu(
        &mut self,
        project_id: String,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.request_broker.update(cx, |broker, cx| {
            broker.push_overlay_request(
                okena_workspace::requests::OverlayRequest::Project(
                    okena_workspace::requests::ProjectOverlay {
                        project_id,
                        kind: okena_workspace::requests::ProjectOverlayKind::ContextMenu {
                            position,
                        },
                    },
                ),
                cx,
            );
        });
    }

    /// Check for double-click on project and return true if detected
    pub fn check_project_double_click(&mut self, project_id: &str) -> bool {
        self.project_click_detector.check(project_id.to_string())
    }

    /// Check for double-click on folder and return true if detected
    pub fn check_folder_double_click(&mut self, folder_id: &str) -> bool {
        self.folder_click_detector.check(folder_id.to_string())
    }

    /// Public accessor for the focus handle (used by WindowView for FocusSidebar)
    pub fn focus_handle(&self) -> &FocusHandle {
        &self.focus_handle
    }

    pub fn set_service_manager(&mut self, manager: Entity<ServiceManager>, cx: &mut Context<Self>) {
        cx.observe(&manager, |_this, _sm, cx| {
            cx.notify();
        })
        .detach();
        self.service_manager = Some(manager);
        cx.notify();
    }

    /// Whether any of `terminal_ids` has an unseen bell or notification,
    /// ignoring the terminal the user is looking at.
    pub(crate) fn terminals_need_attention(
        &self,
        terminal_ids: &[String],
        focused_terminal_id: Option<&str>,
    ) -> bool {
        let terminals = self.terminals.lock();
        any_needs_attention(terminal_ids, focused_terminal_id, |id| {
            terminals
                .get(id)
                .is_some_and(|t| t.has_bell() || t.has_notification())
        })
    }

    /// Count how many terminals from the given IDs are currently waiting for input
    pub fn count_waiting_terminals(&self, terminal_ids: &[String]) -> usize {
        let terminals = self.terminals.lock();
        terminal_ids
            .iter()
            .filter(|id| {
                terminals
                    .get(id.as_str())
                    .is_some_and(|t| t.is_waiting_for_input())
            })
            .count()
    }
}

/// Service info for sidebar rendering.
#[derive(Clone)]
pub struct SidebarServiceInfo {
    pub name: String,
    pub status: okena_services::manager::ServiceStatus,
    pub ports: Vec<u16>,
    /// Host for port badge URLs ("localhost" for local, remote host for remote)
    pub port_host: String,
    /// Whether this service is a Docker Compose service
    pub is_docker: bool,
}

/// Hook terminal info for sidebar rendering.
#[derive(Clone)]
pub struct SidebarHookInfo {
    pub terminal_id: String,
    pub label: String,
    pub status: okena_workspace::state::HookTerminalStatus,
    pub command: String,
    pub cwd: String,
}

/// Lightweight projection of ProjectData for sidebar rendering.
/// Avoids cloning the full LayoutNode tree, path, hidden_terminals, and hooks
/// which are never used by the sidebar.
pub struct SidebarProjectInfo {
    pub id: String,
    pub name: String,
    pub show_in_overview: bool,
    pub folder_color: FolderColor,
    pub has_layout: bool,
    /// Panes listed in the tree, including Start Pages and excluding hook overlays.
    pub terminal_ids: Vec<String>,
    pub terminal_names: HashMap<String, String>,
    /// User-set board status of this project (a column id).
    pub status: Option<String>,
    /// The connection of the daemon the project comes from, whose columns
    /// `status` refers to.
    pub connection_id: Option<String>,
    /// Terminal IDs that are behind a non-active tab (not currently visible)
    pub inactive_tab_terminals: HashSet<String>,
    /// Terminal IDs that belong to a tab group (Tabs node with 2+ children)
    pub tab_group_terminals: HashSet<String>,
    /// True if this is a worktree whose parent project no longer exists
    pub is_orphan: bool,
    /// Total number of active worktree children (for badge display and expand arrow logic)
    pub worktree_count: usize,
    /// Parent project ID (for worktree children, used for drag-and-drop reordering)
    pub parent_project_id: Option<String>,
    /// Services defined in okena.yaml for this project
    pub services: Vec<SidebarServiceInfo>,
    /// Hook terminals currently running for this project
    pub hook_terminals: Vec<SidebarHookInfo>,
    /// True if this worktree is being closed (hook running or git remove in progress)
    pub is_closing: bool,
    /// True if this worktree is being created (git fetch + worktree add in progress)
    pub is_creating: bool,
    /// How far the in-flight create has got, when it reports progress at all
    /// (clones do, worktree checkouts do not). Replaces the generic
    /// "Creating…" label so a long clone does not look stuck.
    pub creating_progress: Option<String>,
    /// Whether this project is itself a worktree
    pub is_worktree: bool,
    /// Whether this project is pinned (shows a pin marker; drives the pinned
    /// tier in the activity-sorted view).
    pub pinned: bool,
}

impl SidebarProjectInfo {
    fn listed_pane_ids(project: &ProjectData) -> Vec<String> {
        project
            .layout
            .as_ref()
            .map(|layout| {
                layout
                    .collect_pane_ids()
                    .into_iter()
                    .filter(|id| !project.hook_terminals.contains_key(id))
                    .collect()
            })
            .unwrap_or_default()
    }

    /// The label a project is listed under. A worktree follows its live git
    /// branch (falling back to the stored name until the first git poll lands)
    /// unless the user renamed it; every other project shows its stored name.
    pub(crate) fn display_name(project: &ProjectData, branch: Option<&str>) -> String {
        match (&project.worktree_info, branch) {
            (Some(wt), Some(branch)) if !wt.custom_name => branch.to_string(),
            _ => project.name.clone(),
        }
    }

    /// Build a sidebar projection of a project.
    ///
    /// `show_in_overview` on the projection is derived from
    /// `workspace.is_project_hidden(window_id, &project.id)` (the per-window
    /// viewport model — each window has its own `hidden_project_ids`). The
    /// `window_id` is the id of the window that owns the sidebar instance
    /// rendering this projection.
    pub(crate) fn from_project(
        project: &ProjectData,
        workspace: &Workspace,
        window_id: WindowId,
    ) -> Self {
        let layout = project.layout.as_ref();
        // The branch comes from the daemon's git poll over the wire
        // (`remote_snapshot().git_status.branch`) — a local `get_git_status` would
        // return None in client mode since the daemon owns the working tree.
        let branch = workspace
            .remote_snapshot(&project.id)
            .and_then(|s| s.git_status.as_ref())
            .and_then(|g| g.branch.as_deref());
        let name = Self::display_name(project, branch);
        Self {
            id: project.id.clone(),
            name,
            show_in_overview: !workspace.is_project_hidden(window_id, &project.id),
            // A worktree's own override, else its parent's colour — the same
            // rule the terminal area and project column use.
            folder_color: workspace.effective_folder_color(project),
            has_layout: layout.is_some(),
            terminal_ids: Self::listed_pane_ids(project),
            inactive_tab_terminals: layout
                .map(|l| l.collect_inactive_tab_pane_ids())
                .unwrap_or_default(),
            tab_group_terminals: layout
                .map(|l| l.collect_tab_group_pane_ids())
                .unwrap_or_default(),
            terminal_names: project.terminal_names.clone(),
            status: project.status.clone(),
            connection_id: project.connection_id.clone(),
            is_orphan: false,
            worktree_count: 0,
            parent_project_id: project
                .worktree_info
                .as_ref()
                .map(|w| w.parent_project_id.clone()),
            services: Vec::new(),
            hook_terminals: project
                .hook_terminals
                .iter()
                .map(|(tid, entry)| SidebarHookInfo {
                    terminal_id: tid.clone(),
                    label: entry.label.clone(),
                    status: entry.status.clone(),
                    command: entry.command.clone(),
                    cwd: entry.cwd.clone(),
                })
                .collect(),
            is_closing: false,
            // Explicit mid-create marker, set by the daemon while the git
            // checkout is in flight and mirrored over the wire. NOT derived from
            // `layout.is_none()` — a fully-created worktree whose last terminal
            // the user closed is a legitimate bookmark with layout None, and must
            // not render the "Setting up worktree…" placeholder.
            is_creating: project.is_creating,
            creating_progress: project.creating_progress.clone(),
            is_worktree: project.worktree_info.is_some(),
            pinned: project.pinned,
        }
    }
}

/// An item in the sidebar's top-level ordering: a project, a folder, or (in
/// the Separate remote layout) a host section header. Headers are not cursor
/// targets.
pub(crate) enum SidebarItem {
    SectionHeader {
        section: sections::SidebarSectionInfo,
    },
    Project {
        project: Box<SidebarProjectInfo>,
        index: usize,
        worktree_children: Vec<SidebarProjectInfo>,
    },
    Folder {
        folder: FolderData,
        index: usize,
        projects: Vec<SidebarProjectInfo>,
        worktree_children: HashMap<String, Vec<SidebarProjectInfo>>,
    },
}

/// True when a terminal other than the focused one is ringing. The focused
/// terminal is skipped because its bell clears on the next pane render, so
/// counting it would flash the marker for a single frame.
fn any_needs_attention(
    terminal_ids: &[String],
    focused_terminal_id: Option<&str>,
    is_ringing: impl Fn(&str) -> bool,
) -> bool {
    terminal_ids
        .iter()
        .any(|id| Some(id.as_str()) != focused_terminal_id && is_ringing(id))
}

#[cfg(test)]
mod attention_tests {
    use super::{SidebarProjectInfo, any_needs_attention};
    use okena_workspace::state::{LayoutNode, ProjectData, WindowId, Workspace, WorkspaceData};

    #[test]
    fn sidebar_lists_start_pages_as_tab_peers() {
        let mut terminal = LayoutNode::new_terminal();
        if let LayoutNode::Terminal { terminal_id, .. } = &mut terminal {
            *terminal_id = Some("t1".into());
        }
        let page = LayoutNode::new_start_page(okena_core::api::StartPage {
            id: "page".into(),
            cwd: ".".into(),
        });
        let layout = LayoutNode::Tabs {
            children: vec![terminal, page],
            active_tab: 0,
        };
        let project: ProjectData = serde_json::from_value(serde_json::json!({
            "id": "p", "name": "Project", "path": ".", "layout": layout,
        }))
        .unwrap();
        let workspace = Workspace::new(WorkspaceData::empty());

        let info = SidebarProjectInfo::from_project(&project, &workspace, WindowId::Main);
        assert_eq!(info.terminal_ids, ["t1", "page"]);
        assert!(info.inactive_tab_terminals.contains("page"));
        assert!(info.tab_group_terminals.contains("page"));
        assert_eq!(project.layout.unwrap().collect_terminal_ids(), ["t1"]);
    }

    fn ids(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn a_ringing_terminal_marks_the_worktree() {
        let terminals = ids(&["a", "b"]);
        assert!(any_needs_attention(&terminals, None, |id| id == "b"));
    }

    #[test]
    fn quiet_terminals_leave_the_worktree_unmarked() {
        let terminals = ids(&["a", "b"]);
        assert!(!any_needs_attention(&terminals, None, |_| false));
    }

    #[test]
    fn the_focused_terminal_never_marks_the_worktree() {
        let terminals = ids(&["a", "b"]);
        assert!(!any_needs_attention(&terminals, Some("b"), |id| id == "b"));
        assert!(any_needs_attention(&terminals, Some("a"), |id| id == "b"));
    }

    #[test]
    fn a_worktree_without_terminals_is_unmarked() {
        assert!(!any_needs_attention(&[], None, |_| true));
    }
}
