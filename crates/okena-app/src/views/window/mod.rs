mod extension_views;
mod grid_layout;
mod handlers;
mod overview_bar;
mod harness_columns;
mod pane_switcher;
mod project_cards;
mod render;
mod sidebar;
mod terminal_actions;
mod tile_grid;

use crate::remote_client::manager::RemoteConnectionManager;
use crate::services::manager::ServiceManager;
use crate::settings::settings;
use crate::views::chrome::title_bar::TitleBar;
use crate::views::layout::pane_drag::PaneMoveState;
use crate::views::layout::split_pane::{ActiveDrag, new_active_drag};
use crate::views::overlay_manager::OverlayManager;
use crate::views::panels::project_column::ProjectColumn;
use crate::views::panels::sidebar::Sidebar;
use crate::views::panels::status_bar::StatusBar;
use crate::views::panels::toast::ToastOverlay;
use crate::views::sidebar_controller::SidebarController;
use crate::workspace::focus::FocusManager;
use crate::workspace::request_broker::RequestBroker;
use crate::workspace::state::{WindowBounds as PersistedWindowBounds, WindowId, Workspace};
use gpui::*;
use parking_lot::Mutex;
use std::cell::RefCell;
use std::collections::HashMap;
use std::rc::Rc;
use std::sync::Arc;

/// Shared terminals registry for PTY event routing (re-exported from okena-terminal)
pub use okena_terminal::TerminalsRegistry;

/// Registry mapping `terminal_id` to every `TerminalContent` weak handle that
/// renders that terminal. With multiple windows, the same terminal can render
/// in N project-column instances simultaneously (one per window whose visible
/// set includes the host project), so the PTY notify path must fan out to
/// every live entry. Dead weaks are pruned lazily on iteration.
pub type ContentPaneRegistry =
    Arc<Mutex<HashMap<String, Vec<WeakEntity<super::layout::terminal_pane::TerminalContent>>>>>;

/// Global content pane registry instance.
static CONTENT_PANE_REGISTRY: std::sync::OnceLock<ContentPaneRegistry> = std::sync::OnceLock::new();

/// Get or init the global content pane registry.
pub fn content_pane_registry() -> &'static ContentPaneRegistry {
    CONTENT_PANE_REGISTRY.get_or_init(|| Arc::new(Mutex::new(HashMap::new())))
}

/// Notify every weak entity in `weaks` via `cx.notify()`; drop dead weaks in
/// place. Returns `true` if at least one weak was alive (so callers can tell
/// whether any UI update was actually triggered). Generic over the target
/// type so the same helper services the multi-window terminal fan-out and is
/// testable without standing up a `TerminalContent`.
fn update_pane_weaks<T: 'static>(
    weaks: &mut Vec<WeakEntity<T>>,
    cx: &mut App,
    mut update: impl FnMut(&mut T, &mut Context<T>),
) -> bool {
    let mut any_alive = false;
    weaks.retain(|weak| match weak.update(cx, |pane, cx| update(pane, cx)) {
        Ok(_) => {
            any_alive = true;
            true
        }
        Err(_) => false,
    });
    any_alive
}

pub fn notify_pane_weaks<T: 'static>(weaks: &mut Vec<WeakEntity<T>>, cx: &mut App) -> bool {
    update_pane_weaks(weaks, cx, |_, cx| cx.notify())
}

/// Notify panes for terminals whose remote content actually advanced. Empty
/// registrations are removed so repeated activity cannot grow stale weak lists.
pub fn notify_registered_panes<T: 'static>(
    registry: &mut HashMap<String, Vec<WeakEntity<T>>>,
    terminal_ids: &[String],
    cx: &mut App,
) -> usize {
    update_registered_panes(registry, terminal_ids, cx, notify_pane_weaks)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ContentPaneRepaintStats {
    pub terminals: usize,
    pub panes: usize,
}

/// Request activity repaints from concrete terminal-content panes. Calls are
/// already limited by the app-wide presentation cadence, so every visible copy
/// remains live without each stream driving an independent clock. `admit`
/// sees each pane's terminal and window; a pane it refuses is left as is and
/// is not counted.
pub fn request_registered_content_pane_repaints(
    registry: &mut HashMap<String, Vec<WeakEntity<super::layout::terminal_pane::TerminalContent>>>,
    terminal_ids: &[String],
    cx: &mut App,
    mut admit: impl FnMut(&String, Option<WindowId>) -> bool,
) -> ContentPaneRepaintStats {
    update_registered_panes_with_stats(registry, terminal_ids, cx, |terminal_id, weaks, cx| {
        let mut repainted = 0;
        update_pane_weaks(weaks, cx, |pane, cx| {
            if pane.needs_activity_repaint()
                && admit(terminal_id, pane.window_id())
                && pane.request_activity_repaint(cx)
            {
                repainted += 1;
            }
        });
        repainted
    })
}

fn update_registered_panes<T: 'static>(
    registry: &mut HashMap<String, Vec<WeakEntity<T>>>,
    terminal_ids: &[String],
    cx: &mut App,
    mut update: impl FnMut(&mut Vec<WeakEntity<T>>, &mut App) -> bool,
) -> usize {
    update_registered_panes_with_stats(registry, terminal_ids, cx, |_, weaks, cx| {
        if update(weaks, cx) { weaks.len() } else { 0 }
    })
    .terminals
}

fn update_registered_panes_with_stats<T: 'static>(
    registry: &mut HashMap<String, Vec<WeakEntity<T>>>,
    terminal_ids: &[String],
    cx: &mut App,
    // Returns the number of panes it updated.
    mut update: impl FnMut(&String, &mut Vec<WeakEntity<T>>, &mut App) -> usize,
) -> ContentPaneRepaintStats {
    let mut stats = ContentPaneRepaintStats::default();
    let mut empty = Vec::new();
    for terminal_id in terminal_ids {
        if let Some(weaks) = registry.get_mut(terminal_id) {
            let updated = update(terminal_id, weaks, cx);
            if updated > 0 {
                stats.terminals = stats.terminals.saturating_add(1);
                stats.panes = stats.panes.saturating_add(updated);
            }
            if weaks.is_empty() {
                empty.push(terminal_id.clone());
            }
        }
    }
    for terminal_id in empty {
        registry.remove(&terminal_id);
    }
    stats
}

/// Per-window view of the application: one instance per OS window.
///
/// Owns the per-window UI state (sidebar, overlays, toasts, scroll handles,
/// drag state, project columns) and addresses window-scoped state on the
/// shared `Workspace` via its own `window_id`. The single OS window opened
/// today hosts a `WindowView` for `WindowId::Main`; slice 05 spawns extras
/// that mint distinct `WindowId::Extra(uuid)`s.
/// Events a `WindowView` raises to the `Okena` coordinator, which alone owns
/// every window's view + OS handle and can therefore act across windows.
#[derive(Clone)]
pub enum WindowViewEvent {
    /// Jump into an open project's first terminal: activate the window where it
    /// is open (`origin` preferred) and focus its first visible terminal,
    /// leaving the layout untouched.
    JumpToProject {
        origin: WindowId,
        project_id: String,
    },
    /// Rebuild the checkout release binary.
    RebuildLocal,
    /// Restart the UI-owned daemon and app with the rebuilt release binary.
    RestartLocalBuild,
    /// The OS window gained (`active`) or lost focus.
    ActivationChanged { active: bool },
}

/// Key context of the window's root element.
pub(crate) const WINDOW_CONTEXT: &str = "Window";

pub struct WindowView {
    /// Identifies which window-scoped slot on the shared `Workspace` this
    /// view addresses (folder filter, hidden set, widths, collapse, focus
    /// zoom). Always `WindowId::Main` in single-window runtime; slice 05
    /// spawns extras that mint distinct `WindowId::Extra(uuid)`s and thread
    /// them in here so each `WindowView` sees only its own per-window state.
    window_id: WindowId,
    /// Per-window focus state: terminal focus stack, project zoom,
    /// fullscreen, modal context. Slice 03 of the multi-window plan moves
    /// this off the shared `Workspace` entity onto each `WindowView` so
    /// every window can zoom and modal-stack independently. Wrapped in
    /// `Entity<FocusManager>` so child views (sidebar, project column,
    /// terminal pane, layout container) can hold a handle to the same
    /// instance and update it through `Entity::update` without needing
    /// to route through `WindowView` first. Workspace action methods that
    /// touched focus state (`set_focused_terminal`, `set_focused_project`,
    /// etc.) now take `focus_manager: &mut FocusManager` as a parameter
    /// so the focus mutation stays scoped to the window driving the action.
    focus_manager: Entity<FocusManager>,
    workspace: Entity<Workspace>,
    request_broker: Entity<RequestBroker>,
    terminals: TerminalsRegistry,
    sidebar: Entity<Sidebar>,
    /// Sidebar state controller
    sidebar_ctrl: SidebarController,
    /// Stored project column entities (created once, not during render)
    project_columns: HashMap<String, Entity<ProjectColumn>>,
    /// Title bar entity
    title_bar: Entity<TitleBar>,
    last_native_title: String,
    /// Status bar entity
    status_bar: Entity<StatusBar>,
    /// Centralized overlay manager
    overlay_manager: Entity<OverlayManager>,
    /// Toast notification overlay
    toast_overlay: Entity<ToastOverlay>,
    /// Shared drag state for resize operations
    active_drag: ActiveDrag,
    /// Source selected by the terminal menu's explicit move mode.
    pane_move: Entity<PaneMoveState>,
    /// Focus handle for capturing global keybindings
    focus_handle: FocusHandle,
    /// A check is queued for the next frame: whether the element holding
    /// the keyboard is still not drawn (see `repair_stale_focus`).
    focus_check_queued: bool,
    /// Scroll handle for horizontal scrolling of project columns
    projects_scroll_handle: ScrollHandle,
    /// Persistent container bounds for projects grid (used to compute pixel widths)
    projects_grid_bounds: Rc<RefCell<Bounds<Pixels>>>,
    /// Horizontal scrollbar drag state
    hscroll_dragging: bool,
    hscroll_bounds: Rc<RefCell<Option<Bounds<Pixels>>>>,
    /// Remote connection manager (set after creation)
    remote_manager: Option<Entity<RemoteConnectionManager>>,
    /// Whether the pane switcher overlay is active
    pane_switch_active: bool,
    /// Pane switcher overlay entity (separate entity for proper focus handling)
    pane_switcher_entity: Option<Entity<pane_switcher::PaneSwitcher>>,
    /// Service manager (set by Okena after creation)
    service_manager: Option<Entity<ServiceManager>>,
    /// Last focused project ID (for scroll-to-focused detection)
    last_scroll_project: Option<String>,
    /// Project of the focused terminal when the daemon was last asked to
    /// refresh its git status; switching projects asks again.
    last_git_refresh_project: Option<String>,
    /// Whether a project was zoomed/focused in the last observation (for detecting unfocus)
    was_project_focused: bool,
    /// Project ID whose grid scroll position should be restored after the next
    /// layout pass (set when exiting project focus). The overview is re-expanded
    /// asynchronously, so the restore is deferred until the grid reports overflow.
    pending_center_scroll: Option<String>,
    /// Harness view panes, cached so switching away and back keeps their
    /// loaded state. Only `active_harness` is rendered.
    /// Agent session awaiting delete confirmation, with whether the user has
    /// opted into discarding uncommitted work.
    harness_panes: Vec<(
        okena_core::harness::HarnessSection,
        Entity<crate::views::harness::HarnessPane>,
    )>,
    /// The harness view this window showed when okena last closed, until it
    /// has been reopened. Waits for the local daemon connection, which every
    /// pane needs; a view the user picks first replaces it.
    pending_harness_restore: Option<okena_core::harness::HarnessSection>,
    /// Extensions' own views, by extension key, kept like the harness panes.
    extension_panes: std::collections::HashMap<String, Entity<okena_views_extensions::ExtensionPane>>,
    /// The Extensions page, once opened. Kept like the panes, so an install
    /// form half filled in survives switching away.
    extensions_page: Option<Entity<crate::views::extensions_page::ExtensionsPage>>,
    /// Grid scroll offset captured when entering project focus, restored on exit
    /// so the project stays in the same place rather than jumping to center.
    /// (The offset is otherwise clamped to 0 while a single project is zoomed.)
    saved_grid_offset: Option<Point<Pixels>>,
    /// The projects overview as a canvas, created the first time this window
    /// shows it and kept so its view survives switching layouts.
    project_canvas: Option<Entity<crate::views::project_canvas::ProjectCanvas>>,
    /// The agent studio, while one is open: it covers the main area.
    agent_studio: Option<Entity<crate::views::agent_studio::AgentStudio>>,
    /// Hand the keyboard to the studio at the next frame: it was just opened.
    focus_agent_studio: bool,
    /// Whether this window's studios show cards for empty kinds; the last
    /// choice made in one, for the next.
    studio_show_empty: bool,
    /// The project focused when the studio last looked: a sidebar click
    /// that changes it moves the open studio to that session.
    studio_seen_focus: Option<String>,
    /// The Projects overview's cards, created the first time this window
    /// shows them.
    projects_overview: Option<Entity<crate::views::projects_overview::ProjectsOverview>>,
    /// Last-seen overview status-lanes flag. A flip regroups the overview
    /// columns, so the observer re-reveals the focused column (or, while
    /// zoomed, drops `saved_grid_offset`, which was taken on the old order).
    last_overview_lanes: bool,
    /// Set by an explicit "jump to project" (project switcher Tab) so the next
    /// focus-change observation centers the target. Other project switches
    /// (cmd+alt+arrow, mouse click) leave it unset and only ensure visibility.
    center_next_navigation: bool,
    /// Last-known on-disk paths per local project, used to detect renames
    /// so we can refresh cached git providers / service paths.
    last_project_paths: HashMap<String, String>,
    /// Last observed wholesale workspace data replacement epoch.
    last_data_replacement_epoch: u64,
}

impl WindowView {
    /// The column of the project that owns the focused terminal, or of the
    /// focused project when it has no terminal yet.
    pub(crate) fn focused_project_column(&self, cx: &App) -> Option<Entity<ProjectColumn>> {
        let fm = self.focus_manager.read(cx);
        let project_id = fm
            .focused_terminal_state()
            .map(|state| state.project_id)
            .or_else(|| fm.focused_project_id().map(String::from))?;
        self.project_columns.get(&project_id).cloned()
    }

    /// Go to the next or previous agent session, or with `waiting_only` the
    /// next one waiting on you, saying so when there is none.
    pub(crate) fn step_agent(&mut self, delta: isize, waiting_only: bool, cx: &mut Context<Self>) {
        let moved = self
            .sidebar
            .update(cx, |sidebar, cx| sidebar.step_agent(delta, waiting_only, cx));
        if !moved {
            crate::views::panels::toast::ToastManager::info(
                if waiting_only { "No agent is waiting on you" } else { "No agent sessions" },
                cx,
            );
        }
    }

    /// Run a session control on the focused project's column.
    pub(crate) fn run_session_command(
        &mut self,
        command: crate::views::agent_session::SessionCommand,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if let Some(col) = self.focused_project_column(cx) {
            col.update(cx, |col, cx| col.run_session_command(command, window, cx));
        }
    }

    pub fn new(
        window_id: WindowId,
        workspace: Entity<Workspace>,
        terminals: TerminalsRegistry,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Per-window UI request broker. Each window (slice 05 onward) owns its
        // own queue so overlay/sidebar requests stay scoped to the window that
        // produced them; closes slice 03 acceptance criterion that per-window
        // UI entities are constructed inside `WindowView::new` rather than
        // passed in from the `Okena` singleton.
        let request_broker = cx.new(|_| RequestBroker::new());

        // Per-window focus state: terminal focus stack, project zoom,
        // fullscreen, modal context. Wrapped in Entity<FocusManager> so
        // child views (sidebar, project column, terminal pane, layout
        // container) can hold handles and update through Entity::update.
        let focus_manager = cx.new(|_| FocusManager::new());
        let pane_move = cx.new(|_| PaneMoveState::default());
        cx.observe(&pane_move, |_this, _state, cx| cx.notify())
            .detach();

        // Sidebar open/closed state is per-window (persisted on WindowState).
        // Seed SidebarController from the calling window's persisted value;
        // fall back to the global setting for the very first launch where
        // no per-window value exists yet.
        let app_settings = settings(cx);
        let mut sidebar_ctrl = SidebarController::new(&app_settings);
        if let Some(window_state) = workspace.read(cx).data().window(window_id) {
            // Override open-state with the per-window persisted value.
            if let Some(sidebar_open) = window_state.sidebar_open
                && sidebar_ctrl.is_open() != sidebar_open
            {
                sidebar_ctrl.toggle();
            }
        }

        // Create sidebar entity once to preserve state
        let sidebar = cx.new(|cx| {
            Sidebar::new(
                window_id,
                workspace.clone(),
                focus_manager.clone(),
                request_broker.clone(),
                terminals.clone(),
                cx,
            )
        });

        // Create title bar entity (sync initial sidebar state)
        let sidebar_initially_open = sidebar_ctrl.is_open();
        let window_view = cx.entity().downgrade();
        let title_bar = cx.new(|cx| {
            let mut tb = TitleBar::new(
                "Okena",
                move |action, window, cx| {
                    let _ = window_view.update(cx, |view, cx| {
                        view.handle_app_menu_action(action, window, cx);
                    });
                },
                window,
                cx,
            );
            tb.set_sidebar_open(sidebar_initially_open, cx);
            tb
        });

        // Create status bar entity (sync initial sidebar state)
        let workspace_for_status = workspace.clone();
        let focus_manager_for_status = focus_manager.clone();
        let broker_for_status = request_broker.clone();
        let status_bar = cx.new(|cx| {
            let mut sb = StatusBar::new(
                window_id,
                workspace_for_status,
                focus_manager_for_status,
                broker_for_status,
                cx,
            );
            sb.set_sidebar_open(sidebar_initially_open, cx);
            sb
        });

        // Create overlay manager
        let overlay_manager = cx.new(|_cx| {
            OverlayManager::new(
                window_id,
                workspace.clone(),
                focus_manager.clone(),
                request_broker.clone(),
            )
        });

        // Create toast overlay
        let toast_overlay = cx.new(ToastOverlay::new);

        // Subscribe to overlay manager events
        cx.subscribe(&overlay_manager, Self::handle_overlay_manager_event)
            .detach();

        // Subscribe to toast action clicks (soft-close undo / close-now).
        cx.subscribe(&toast_overlay, Self::handle_toast_action)
            .detach();

        // Observe RequestBroker to process overlay, workbench + terminal-send requests
        // outside of render().
        cx.observe(&request_broker, |this, _broker, cx| {
            let broker = this.request_broker.read(cx);
            let has_overlay = broker.has_overlay_requests();
            let has_send = broker.has_send_to_terminal();
            // Workbench requests (sidebar HARNESS nav) are drained by the same
            // handler, so it must run for those too — otherwise a nav click
            // queues a request nothing ever picks up.
            let has_workbench = broker.has_workbench_requests();
            if has_overlay || has_workbench {
                this.process_pending_requests(cx);
            }
            if has_send {
                this.process_pending_send_to_terminal(cx);
            }
        })
        .detach();

        // The active harness view lives in shared state (the sidebar sets it
        // too), so this window must re-render when it changes — otherwise
        // selecting a project in the sidebar would clear the state without the
        // main area switching back to the grid.
        //
        // It is also where the choice is saved, so the window reopens on it:
        // every way of changing views — nav, a project click, a request — ends
        // in this state.
        if let Some(harness) = okena_workspace::harness_state::harness_state_entity(cx) {
            cx.observe(&harness, |this, state, cx| {
                let window_id = this.window_id;
                let section = state.read(cx).active(window_id);
                if section.is_some() {
                    this.pending_harness_restore = None;
                }
                // Until the saved view is back, "no view" is only startup, not
                // a choice to forget it.
                if this.pending_harness_restore.is_none() {
                    this.workspace.update(cx, |ws, cx| {
                        ws.set_harness_section(window_id, section, cx);
                    });
                }
                cx.notify()
            })
            .detach();
        }

        // Observe the shared project-hover state so this window re-renders its
        // project panels when the hovered project changes — including hovers
        // driven from another window's Switch Project overlay (multi-window
        // panel highlight).
        if let Some(hover) = cx
            .try_global::<crate::views::project_hover::GlobalProjectHover>()
            .map(|g| g.0.clone())
        {
            cx.observe(&hover, |_this, _hover, cx| cx.notify()).detach();
        }

        // Create focus handle for global keybindings
        let focus_handle = cx.focus_handle();

        let last_data_replacement_epoch = workspace.read(cx).data_replacement_epoch();

        // Wire up sidebar callbacks
        {
            let workspace_for_dispatch = workspace.clone();
            let focus_manager_for_dispatch = focus_manager.clone();
            sidebar.update(cx, |s, _cx| {
                // Dispatch action callback
                s.set_dispatch_action(Box::new(move |project_id, action, cx| {
                    if let Some(dispatcher) = crate::action_dispatch::dispatcher_for_project(
                        project_id,
                        window_id,
                        &workspace_for_dispatch,
                        &focus_manager_for_dispatch,
                        &None, // remote_manager - wired later
                        cx,
                    ) {
                        dispatcher.dispatch(action, cx);
                    }
                }));
            });
        }

        let pending_harness_restore = workspace
            .read(cx)
            .data()
            .window(window_id)
            .and_then(|w| w.harness_section);

        let mut view = Self {
            window_id,
            focus_manager,
            workspace,
            request_broker,
            terminals,
            sidebar,
            sidebar_ctrl,
            project_columns: HashMap::new(),
            title_bar,
            last_native_title: String::new(),
            status_bar,
            overlay_manager,
            toast_overlay,
            active_drag: new_active_drag(),
            pane_move,
            focus_handle,
            focus_check_queued: false,
            projects_scroll_handle: ScrollHandle::new(),
            harness_panes: Vec::new(),
            extension_panes: std::collections::HashMap::new(),
            extensions_page: None,
            pending_harness_restore,
            projects_grid_bounds: Rc::new(RefCell::new(Bounds {
                origin: Point::default(),
                size: Size {
                    width: px(800.0),
                    height: px(600.0),
                },
            })),
            hscroll_dragging: false,
            hscroll_bounds: Rc::new(RefCell::new(None)),
            service_manager: None,
            remote_manager: None,
            pane_switch_active: false,
            pane_switcher_entity: None,
            last_scroll_project: None,
            last_git_refresh_project: None,
            was_project_focused: false,
            pending_center_scroll: None,
            saved_grid_offset: None,
            project_canvas: None,
            agent_studio: None,
            focus_agent_studio: false,
            studio_show_empty: false,
            studio_seen_focus: None,
            projects_overview: None,
            last_overview_lanes: false,
            center_next_navigation: false,
            last_project_paths: HashMap::new(),
            last_data_replacement_epoch,
        };

        // Slice 07 cri 7: persist OS bounds back into this window's
        // `WindowState.os_bounds` whenever GPUI reports a bounds change
        // (move, resize, snap, monitor switch). The setter delegates to
        // `data.set_os_bounds` which silently no-ops on an unknown extra id
        // (close-race contract), so a debounced bounds-observer firing on
        // a window that's just been closed is safe. The auto-save observer
        // in `Okena::new` debounces persistence at 500ms; this observer
        // just bumps `data_version` per bounds change and lets the save
        // path coalesce. Conversion mirrors the inverse path in
        // `src/app/extras.rs::open_extra_window` (gpui `Bounds<Pixels>` ->
        // `PersistedWindowBounds` via four `f32::from(...)` calls).
        cx.observe_window_activation(window, |_this, window, cx| {
            // Refresh key-window chrome while activity-driven presentation stays
            // live in every visible window.
            cx.notify();
            cx.emit(WindowViewEvent::ActivationChanged {
                active: window.is_window_active(),
            });
        })
        .detach();

        cx.observe_window_bounds(window, |this, window, cx| {
            let bounds = window.window_bounds().get_bounds();
            let persisted = PersistedWindowBounds {
                origin_x: f32::from(bounds.origin.x),
                origin_y: f32::from(bounds.origin.y),
                width: f32::from(bounds.size.width),
                height: f32::from(bounds.size.height),
            };
            let window_id = this.window_id;
            this.workspace.update(cx, |ws, cx| {
                ws.set_os_bounds(window_id, Some(persisted), cx);
            });
        })
        .detach();

        // Observe focus_manager to scroll focused project into view.
        // (Workspace observers no longer fire on focus changes since
        // focus moved off the Workspace entity in slice 03.)
        cx.observe(&view.focus_manager, |this, fm, cx| {
            let fm = fm.read(cx);
            let is_project_focused = fm.focused_project_id().is_some();
            let focused_terminal_project =
                fm.focused_terminal_state().map(|f| f.project_id.clone());
            // Consumed once per observation: an explicit jump (switcher Tab)
            // centers the target; other switches just ensure it's visible.
            let center_navigation = std::mem::take(&mut this.center_next_navigation);

            // An open studio follows the sidebar: selecting another agent
            // session re-centres it there, and anything else closes it so
            // the selection shows.
            let focused_project = fm.focused_project_id().cloned();
            if let Some(studio) = this.agent_studio.clone()
                && focused_project.is_some()
                && focused_project != this.studio_seen_focus
            {
                this.studio_seen_focus = focused_project.clone();
                let id = focused_project.clone().unwrap_or_default();
                // The machine the session lives on; a local one has none.
                let session_on = this
                    .workspace
                    .read(cx)
                    .project(&id)
                    .filter(|p| p.is_agent_session())
                    .map(|p| {
                        p.connection_id.clone().unwrap_or_else(|| {
                            okena_transport::client::LOCAL_DAEMON_CONNECTION_ID.to_string()
                        })
                    });
                match session_on {
                    // The studio reads from one machine: a session on it is
                    // followed in place (Back returns), one on another
                    // machine gets a studio reading from there.
                    Some(on) if on == studio.read(cx).connection_id() => {
                        studio.update(cx, |studio, cx| studio.follow(id, cx));
                    }
                    Some(_) => this.open_agent_studio(id, false, cx),
                    None => this.agent_studio = None,
                }
            }

            // The daemon walks an idle project's worktree only every 30 s, so a
            // switch to it asks for a fresh status at once.
            if let Some(project_id) = &focused_terminal_project
                && this.last_git_refresh_project.as_ref() != Some(project_id)
            {
                this.request_git_poll_for_visible_project(project_id, cx);
                this.last_git_refresh_project = Some(project_id.clone());
            }

            // Entering project zoom: capture the grid scroll position now (before
            // the zoomed single-project layout clamps it to 0) so it can be
            // restored on exit.
            if !this.was_project_focused && is_project_focused {
                this.saved_grid_offset = Some(this.projects_scroll_handle.offset());
            }

            // When project zoom is cleared, defer the scroll restore until after
            // the next layout pass (the overview re-expands asynchronously).
            if this.was_project_focused && !is_project_focused {
                this.last_scroll_project = focused_terminal_project.clone();
                this.pending_center_scroll = focused_terminal_project;
            }
            // When the active terminal changes project, ensure it's visible
            else if focused_terminal_project != this.last_scroll_project
                && focused_terminal_project.is_some()
            {
                this.last_scroll_project = focused_terminal_project.clone();
                this.scroll_to_focused_project(
                    focused_terminal_project.as_deref(),
                    center_navigation,
                    cx,
                );
            }

            this.was_project_focused = is_project_focused;
            cx.notify();
        })
        .detach();

        // Observe workspace data changes so project path renames refresh
        // cached git providers / service paths.
        cx.observe(&view.workspace, |this, _workspace, cx| {
            let data_replacement_epoch = this.workspace.read(cx).data_replacement_epoch();
            if this.last_data_replacement_epoch != data_replacement_epoch {
                this.last_data_replacement_epoch = data_replacement_epoch;
                this.project_columns.clear();
                this.last_project_paths.clear();
                this.focus_manager.update(cx, |fm, cx| {
                    fm.clear_all();
                    cx.notify();
                });
                this.sync_project_columns(cx);
            }
            this.refresh_for_project_path_changes(cx);
            this.prune_project_inspector_cache(cx);

            let overview_lanes = this
                .workspace
                .read(cx)
                .status_lanes_overview(this.window_id);
            if overview_lanes != this.last_overview_lanes {
                this.last_overview_lanes = overview_lanes;
                let fm = this.focus_manager.read(cx);
                if fm.focused_project_id().is_some() {
                    // The offset saved on zoom-in belongs to the old order;
                    // unzoom falls back to revealing the focused column.
                    this.saved_grid_offset = None;
                } else {
                    let focused = fm.focused_terminal_state().map(|f| f.project_id.clone());
                    this.scroll_to_focused_project(focused.as_deref(), false, cx);
                }
            }
        })
        .detach();

        view.last_overview_lanes = view
            .workspace
            .read(cx)
            .status_lanes_overview(view.window_id);

        cx.observe_in(
            &crate::settings::settings_entity(cx),
            window,
            |this, _, window, cx| {
                this.sync_native_window_title(window, cx);
            },
        )
        .detach();
        cx.observe_in(&view.focus_manager, window, |this, _, window, cx| {
            this.sync_native_window_title(window, cx);
        })
        .detach();
        cx.observe_in(&view.workspace, window, |this, _, window, cx| {
            this.sync_native_window_title(window, cx);
        })
        .detach();

        // Initialize project columns
        view.sync_project_columns(cx);

        // Seed path snapshot so the observer only fires on real changes.
        view.last_project_paths = view.snapshot_project_paths(cx);

        view
    }

    /// Get the terminals registry (for sharing with detached windows).
    // Forward-looking API for slice 05 (multi-window): detached windows will
    // share this registry. Unused until then.
    #[allow(dead_code)]
    pub fn terminals(&self) -> &TerminalsRegistry {
        &self.terminals
    }

    /// The window-scoped slot on the shared `Workspace` this view addresses.
    pub fn window_id(&self) -> WindowId {
        self.window_id
    }

    /// Per-window focus state, owned by this WindowView. Returned as an
    /// `Entity<FocusManager>` handle so callers (children, sibling views)
    /// can `update`/`read` it without going through `WindowView`. Workspace
    /// action methods that mutate focus (`set_focused_terminal`,
    /// `set_focused_project`, etc.) take `&mut FocusManager` as a parameter,
    /// supplied via `focus_manager.update(cx, |fm, cx| ws.method(fm, ...))`.
    pub fn focus_manager(&self) -> Entity<FocusManager> {
        self.focus_manager.clone()
    }

    /// Request that the next focus-change observation center the focused project
    /// in the overview. Used for explicit "jump to project" (project switcher
    /// Tab); arrow/click switches leave this unset and only ensure visibility.
    pub fn request_center_on_next_navigation(&mut self) {
        self.center_next_navigation = true;
    }

    /// Whether a project column of this window holds `terminal_id`.
    pub fn shows_terminal(&self, terminal_id: &str, cx: &App) -> bool {
        self.project_columns
            .values()
            .any(|column| column.read(cx).shows_terminal(terminal_id, cx))
    }

    /// Invalidate cached title-bearing views after the app admits this frame.
    pub fn refresh_terminal_titles(&mut self, ids: &[String], cx: &mut Context<Self>) {
        for column in self.project_columns.values() {
            column.update(cx, |column, cx| column.refresh_terminal_titles(ids, cx));
        }
    }

    /// Set the remote connection manager (called after creation by Okena).
    pub fn set_remote_manager(
        &mut self,
        manager: Entity<RemoteConnectionManager>,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        // Terminal output can change OSC titles without a workspace snapshot.
        cx.subscribe_in(&manager, window, |this, _, event, window, cx| {
            if let okena_remote_client::manager::RemoteManagerEvent::TerminalTitlesChanged(ids) =
                event
                && settings(cx).show_active_terminal_title
                && this
                    .focused_terminal_id(cx)
                    .is_some_and(|(_, id)| ids.contains(&id))
            {
                this.sync_native_window_title(window, cx);
            }
        })
        .detach();
        // Observe remote manager and sync remote projects into workspace
        let workspace = self.workspace.clone();
        let focus_manager = self.focus_manager.clone();
        let window_id = self.window_id;
        cx.observe(&manager, move |this, rm, cx| {
            Self::sync_remote_projects_into_workspace(
                window_id,
                &workspace,
                &focus_manager,
                &rm,
                &this.terminals,
                cx,
            );
            this.sync_project_columns(cx);
            this.restore_harness_view(cx);
            cx.notify();
        })
        .detach();

        // Wire up remote callbacks on sidebar
        {
            let rm_for_connections = manager.clone();
            let rm_for_send = manager.clone();
            let rm_for_folder = manager.clone();
            self.sidebar.update(cx, |sidebar, _cx| {
                // Get remote connections callback
                sidebar.set_remote_connections(Box::new(move |cx| {
                    rm_for_connections
                        .read(cx)
                        .connections_with_system_stats()
                        .into_iter()
                        .map(|(config, status, state, system_stats)| {
                            okena_views_sidebar::RemoteConnectionSnapshot {
                                config: config.clone(),
                                status: status.clone(),
                                system_stats: system_stats.cloned(),
                                orchestrator_enabled: state
                                    .map(|s| s.orchestrator_enabled)
                                    .unwrap_or(true),
                            }
                        })
                        .collect()
                }));

                // Settings the sidebar renders from (remote layout, host stats).
                sidebar.set_get_settings(Box::new(|cx| {
                    let s = settings(cx);
                    okena_views_sidebar::SidebarSettings {
                        worktree_path_template: String::new(),
                        hooks: s.hooks.clone(),
                        remote_layout: s.sidebar.remote_layout,
                        host_stats: s.sidebar.host_stats,
                        worktree_marker: s.sidebar.worktree_marker,
                        worktree_guide: s.sidebar.worktree_guide,
                        worktree_attention: s.sidebar.worktree_attention,
                        show_agents: s.sidebar.show_agents,
                    }
                }));

                // Send remote action callback
                sidebar.set_send_remote_action(Box::new(move |conn_id, action, cx| {
                    rm_for_send.update(cx, |rm, cx| {
                        rm.send_action(conn_id, action, cx);
                    });
                }));

                // Get remote folder callback
                sidebar.set_get_remote_folder(Box::new(move |conn_id, prefixed_project_id, cx| {
                    let server_project_id =
                        okena_transport::client::strip_prefix(prefixed_project_id, conn_id);
                    rm_for_folder
                        .read(cx)
                        .connections()
                        .iter()
                        .find(|(config, _, _)| config.id == conn_id)
                        .and_then(|(_, _, state)| state.as_ref())
                        .and_then(|state| {
                            state
                                .folders
                                .iter()
                                .find(|f| f.project_ids.contains(&server_project_id))
                                .map(|f| f.id.clone())
                        })
                }));
            });

            self.status_bar.update(cx, |status_bar, cx| {
                status_bar.set_remote_manager(manager.clone(), cx);
            });

            // Observe remote manager for sidebar updates
            let sidebar_for_observe = self.sidebar.clone();
            let status_bar_for_observe = self.status_bar.clone();
            cx.observe(&manager, move |_this, _rm, cx| {
                sidebar_for_observe.update(cx, |_, cx| cx.notify());
                status_bar_for_observe.update(cx, |_, cx| cx.notify());
            })
            .detach();

            // The sidebar is a `.cached()` view that reads its settings through
            // the callback above, so it never hears about a settings change on
            // its own. Repaint it when one of the values it renders from flips.
            let sidebar_for_settings = self.sidebar.clone();
            let sidebar_view_of = |s: &crate::workspace::persistence::AppSettings| {
                (
                    s.sidebar.show_agents,
                    s.sidebar.remote_layout,
                    s.sidebar.host_stats,
                    s.sidebar.worktree_marker,
                    s.sidebar.worktree_guide,
                    s.sidebar.worktree_attention,
                )
            };
            let mut last_sidebar_view = sidebar_view_of(&settings(cx));
            cx.observe(
                &crate::settings::settings_entity(cx),
                move |_this, settings_state, cx| {
                    let next = sidebar_view_of(&settings_state.read(cx).settings);
                    if next != last_sidebar_view {
                        last_sidebar_view = next;
                        sidebar_for_settings.update(cx, |_, cx| cx.notify());
                    }
                },
            )
            .detach();
        }

        self.overlay_manager.update(cx, |overlays, _| {
            overlays.set_settings_remote_manager(manager.clone());
        });
        self.remote_manager = Some(manager);
        self.restore_harness_view(cx);

        // Rebuild dispatch callback with remote manager
        self.rebuild_sidebar_dispatch(cx);
    }

    /// Request the sidebar half of the app-wide terminal activity frame.
    /// Parsing and notifications already ran; this only presents current bell /
    /// idle state at the shared capped cadence.
    pub(crate) fn request_sidebar_activity_repaint(&mut self, cx: &mut Context<Self>) {
        okena_core::render_probe::sidebar_activity_invalidation();
        self.sidebar.update(cx, |_, cx| cx.notify());
    }

    /// Set the service manager entity (called by Okena after creation).
    pub fn set_service_manager(&mut self, manager: Entity<ServiceManager>, cx: &mut Context<Self>) {
        cx.observe(&manager, |_this, _sm, cx| {
            cx.notify();
        })
        .detach();

        self.sidebar.update(cx, |sidebar, cx| {
            sidebar.set_service_manager(manager.clone(), cx);
        });

        // Rebuild dispatch callback with service manager
        self.rebuild_sidebar_dispatch(cx);

        // Wire service manager into existing project columns
        for col in self.project_columns.values() {
            col.update(cx, |col, cx| {
                col.set_service_manager(manager.clone(), cx);
            });
        }

        self.service_manager = Some(manager);
    }

    /// Rebuild the sidebar dispatch action callback with the current remote manager.
    fn rebuild_sidebar_dispatch(&self, cx: &mut Context<Self>) {
        let workspace = self.workspace.clone();
        let focus_manager = self.focus_manager.clone();
        let remote_manager = self.remote_manager.clone();
        let window_id = self.window_id;
        // Separate clones for the connection-targeted dispatch closure below.
        let workspace_conn = self.workspace.clone();
        let focus_manager_conn = self.focus_manager.clone();
        let remote_manager_conn = self.remote_manager.clone();
        self.sidebar.update(cx, |s, _cx| {
            s.set_dispatch_action(Box::new(move |project_id, action, cx| {
                if let Some(dispatcher) = crate::action_dispatch::dispatcher_for_project(
                    project_id,
                    window_id,
                    &workspace,
                    &focus_manager,
                    &remote_manager,
                    cx,
                ) {
                    dispatcher.dispatch(action, cx);
                }
            }));
            // Folder-scoped / workspace-global dispatch (no project to resolve a
            // connection from). The sidebar resolves the connection id from the
            // folder prefix (or uses the local daemon) and calls this.
            s.set_dispatch_for_connection(Box::new(move |conn_id, action, cx| {
                if let Some(dispatcher) = crate::action_dispatch::dispatcher_for_connection(
                    conn_id,
                    window_id,
                    &workspace_conn,
                    &focus_manager_conn,
                    &remote_manager_conn,
                ) {
                    dispatcher.dispatch(action, cx);
                }
            }));
        });
    }

    /// Sync remote connection state into workspace as materialized ProjectData entries.
    ///
    /// This is the GPUI/view-layer shell: it snapshots the connection data out of
    /// the `RemoteConnectionManager` entity (to release the `cx` borrow), then hands
    /// the owned snapshots to `Workspace::apply_remote_snapshot`, which runs the pure
    /// reconciliation core and applies focus/notify side-effects.
    fn sync_remote_projects_into_workspace(
        window_id: WindowId,
        workspace: &Entity<Workspace>,
        focus_manager: &Entity<FocusManager>,
        rm: &Entity<RemoteConnectionManager>,
        terminals: &TerminalsRegistry,
        cx: &mut Context<Self>,
    ) {
        use okena_workspace::remote_apply::RemoteSnapshot;

        // Snapshot all connection data into owned structures to release the borrow on cx
        let snapshots: Vec<RemoteSnapshot> = {
            let rm_read = rm.read(cx);
            rm_read
                .connections()
                .iter()
                .map(|(config, _status, state)| RemoteSnapshot {
                    config: (*config).clone(),
                    state: state.cloned(),
                })
                .collect()
        };

        focus_manager.update(cx, |fm, cx| {
            workspace.update(cx, |ws, cx| {
                ws.apply_remote_snapshot(&snapshots, window_id, fm, cx)
            });
        });

        // Every daemon's extensions, for the nav, the status bar and the views.
        let extension_sources: Vec<_> = snapshots
            .iter()
            .map(|s| (s.config.clone(), s.state.clone()))
            .collect();
        extension_views::sync_extensions(&extension_sources, cx);
        // Agent status is runtime-only, so it rides the snapshot rather than
        // `WorkspaceData`. A client normally learns it by parsing `OSC 9001`
        // out of the live stream, but the initial (and every reconnect)
        // snapshot is a rendered grid with that OSC long since consumed —
        // without this the tab indicator and the sidebar Agents list stay empty
        // until the agent happens to report again.
        {
            let registry = terminals.lock();
            for (terminal_id, status) in
                okena_workspace::remote_apply::snapshot_agent_statuses(&snapshots)
            {
                if let Some(terminal) = registry.get(&terminal_id) {
                    terminal.hydrate_agent_status(status);
                }
            }
        }

        // Mirror the local daemon's hook execution history into the client-side
        // `HookMonitor` global so the Hook Log overlay reflects hooks that ran on
        // the daemon. Only the local daemon connection feeds this global — remote
        // connections carry their own, unrelated hook state — and the hooks run
        // remotely, so without this the client's monitor would stay empty.
        if let Some(local) = snapshots
            .iter()
            .find(|s| s.config.id == okena_transport::client::LOCAL_DAEMON_CONNECTION_ID)
            && let Some(state) = local.state.as_ref()
            && let Some(monitor) = cx.try_global::<okena_workspace::hook_monitor::HookMonitor>()
        {
            let monitor = monitor.clone();
            monitor.replace_history(
                state
                    .hooks
                    .iter()
                    .map(okena_workspace::hook_monitor::HookExecution::from_api)
                    .collect(),
            );
        }
    }

    /// Snapshot every project's current path (keyed by project_id).
    fn snapshot_project_paths(&self, cx: &Context<Self>) -> HashMap<String, String> {
        self.workspace
            .read(cx)
            .projects()
            .iter()
            .map(|p| (p.id.clone(), p.path.clone()))
            .collect()
    }

    /// Detect project directory renames and refresh caches that hold a
    /// snapshotted path (git provider inside GitHeader, ServiceManager paths).
    fn refresh_for_project_path_changes(&mut self, cx: &mut Context<Self>) {
        let current = self.snapshot_project_paths(cx);

        let changed: Vec<(String, String)> = current
            .iter()
            .filter(|(id, path)| self.last_project_paths.get(id.as_str()) != Some(*path))
            .map(|(id, path)| (id.clone(), path.clone()))
            .collect();

        if changed.is_empty() {
            self.last_project_paths
                .retain(|id, _| current.contains_key(id));
            return;
        }

        for (id, new_path) in &changed {
            if let Some(column) = self.project_columns.get(id).cloned()
                && let Some(provider) = self.build_git_provider(id, cx)
            {
                column.update(cx, |col, cx| col.set_git_provider(provider, cx));
            }
            let services_converged = if let Some(sm) = self.service_manager.clone() {
                let id = id.clone();
                let new_path = new_path.clone();
                sm.update(cx, move |sm, cx| sm.update_project_path(&id, &new_path, cx))
            } else {
                true
            };
            if services_converged {
                self.last_project_paths.insert(id.clone(), new_path.clone());
            }
        }

        self.last_project_paths
            .retain(|id, _| current.contains_key(id));
    }

    /// Ensure project columns exist for all visible projects
    fn sync_project_columns(&mut self, cx: &mut Context<Self>) {
        let visible_projects: Vec<(String, Option<String>)> = {
            let ws = self.workspace.read(cx);
            let fm = self.focus_manager.read(cx);
            ws.visible_projects(
                self.window_id,
                fm.focused_project_id(),
                fm.is_focus_individual(),
            )
            .iter()
            .map(|p| (p.id.clone(), p.connection_id.clone()))
            .collect()
        };

        // Clean up columns for projects that no longer exist
        let visible_ids: std::collections::HashSet<&str> =
            visible_projects.iter().map(|(id, _)| id.as_str()).collect();
        self.project_columns
            .retain(|id, _| visible_ids.contains(id.as_str()));

        // Create columns for new projects. Every project is a remote project
        // of the local daemon.
        for (project_id, connection_id) in &visible_projects {
            if !self.project_columns.contains_key(project_id)
                && let Some(entity) =
                    self.create_remote_column(project_id, connection_id.as_deref(), cx)
            {
                self.project_columns.insert(project_id.clone(), entity);
                self.request_git_poll_for_visible_project(project_id, cx);
            }
        }
    }

    /// Ask the daemon to refresh a project's git/PR/CI status now that it just
    /// became visible in this window. Per-window visibility is client-owned, so
    /// the daemon doesn't otherwise know the project is on screen until a
    /// terminal subscribes — without this, its badge waits for the next poll
    /// cycle. Mirrors the web client's request-on-visible. Fire-and-forget: the
    /// fresh status arrives over the git-status stream, not this action's reply.
    fn request_git_poll_for_visible_project(&self, project_id: &str, cx: &mut Context<Self>) {
        if let Some(dispatcher) = crate::action_dispatch::dispatcher_for_project(
            project_id,
            self.window_id,
            &self.workspace,
            &self.focus_manager,
            &self.remote_manager,
            cx,
        ) {
            dispatcher.dispatch(
                okena_core::api::ActionRequest::GitStatus {
                    project_id: project_id.to_string(),
                },
                cx,
            );
        }
    }

    /// Create a ProjectColumn for a remote project.
    fn create_remote_column(
        &self,
        project_id: &str,
        connection_id: Option<&str>,
        cx: &mut Context<Self>,
    ) -> Option<Entity<ProjectColumn>> {
        let conn_id = connection_id?;
        let backend = self
            .remote_manager
            .as_ref()
            .and_then(|rm| rm.read(cx).backend_for(conn_id))?;

        let workspace_clone = self.workspace.clone();
        let focus_manager_clone = self.focus_manager.clone();
        let request_broker_clone = self.request_broker.clone();
        let terminals_clone = self.terminals.clone();
        let active_drag_clone = self.active_drag.clone();
        let pane_move_clone = self.pane_move.clone();
        let id = project_id.to_string();
        let workspace_for_dispatch = self.workspace.clone();
        let focus_manager_for_dispatch = self.focus_manager.clone();
        let window_id = self.window_id;
        let action_dispatcher = self.remote_manager.as_ref().map(|rm| {
            crate::action_dispatch::ActionDispatcher::Remote {
                connection_id: conn_id.to_string(),
                manager: rm.clone(),
                workspace: workspace_for_dispatch,
                focus_manager: focus_manager_for_dispatch,
                window_id,
            }
        });
        // The panel acts on the session where it lives: a devbox session's
        // close, stop and delete go to the devbox's daemon, which knows it by
        // its own id, not to the local one, which knows it only as a mirror.
        let info_panel_client = self
            .remote_params("", conn_id, cx)
            .map(|(client, _)| client)
            .ok_or(())
            .or_else(|_| self.local_daemon_action_client(cx).map_err(|_| ()));
        let info_panel_ctx = info_panel_client.ok().map(|client| {
            crate::views::agent_session::InfoPanelContext {
                client,
                request_broker: self.request_broker.clone(),
                workspace: self.workspace.clone(),
                focus_manager: self.focus_manager.clone(),
                window_id,
                terminals: self.terminals.clone(),
                remote_manager: self.remote_manager.clone(),
            }
        });
        let ws_for_observe = self.workspace.clone();

        let git_provider = self.build_git_provider(project_id, cx)?;

        Some(cx.new(move |cx| {
            let mut col = ProjectColumn::new(
                window_id,
                workspace_clone,
                focus_manager_clone,
                request_broker_clone,
                id,
                backend,
                terminals_clone,
                active_drag_clone,
                pane_move_clone,
                git_provider,
                cx,
            );
            col.set_action_dispatcher(action_dispatcher);
            // Lets the column show its project's or session's info beside its
            // terminal. Absent until the daemon connection is up, in which case
            // the column simply offers no toggle.
            if let Some(ctx) = info_panel_ctx {
                col.set_info_panel_context(ctx);
            }
            // Observe workspace for remote service state changes
            // (instead of local ServiceManager which has no data for remote projects)
            col.observe_remote_services(ws_for_observe, cx);
            col
        }))
    }
}

impl_focusable!(WindowView);

impl EventEmitter<WindowViewEvent> for WindowView {}

#[cfg(test)]
mod tests {
    use super::{notify_pane_weaks, notify_registered_panes, update_registered_panes_with_stats};
    use gpui::AppContext as _;
    use std::collections::HashMap;

    struct Stub;

    #[gpui::test]
    fn activity_notifies_only_registered_terminal_panes(cx: &mut gpui::TestAppContext) {
        let (target, other, mut registry) = cx.update(|cx| {
            let target = cx.new(|_| Stub);
            let other = cx.new(|_| Stub);
            let registry = HashMap::from([
                ("target".to_string(), vec![target.downgrade()]),
                ("other".to_string(), vec![other.downgrade()]),
            ]);
            (target, other, registry)
        });

        cx.update(|cx| {
            assert_eq!(
                notify_registered_panes(&mut registry, &["target".to_string()], cx),
                1
            );
            assert_eq!(registry.len(), 2, "unrelated registrations stay intact");
        });

        drop(target);
        cx.update(|cx| {
            assert_eq!(
                notify_registered_panes(&mut registry, &["target".to_string()], cx),
                0
            );
            assert!(!registry.contains_key("target"), "dead pane key is pruned");
        });
        drop(other);
    }

    #[gpui::test]
    fn activity_stats_count_each_live_viewer(cx: &mut gpui::TestAppContext) {
        let (_a, _b, _other, mut registry) = cx.update(|cx| {
            let a = cx.new(|_| Stub);
            let b = cx.new(|_| Stub);
            let other = cx.new(|_| Stub);
            let registry = HashMap::from([
                ("target".to_string(), vec![a.downgrade(), b.downgrade()]),
                ("other".to_string(), vec![other.downgrade()]),
            ]);
            (a, b, other, registry)
        });

        cx.update(|cx| {
            let stats = update_registered_panes_with_stats(
                &mut registry,
                &["target".to_string()],
                cx,
                |_, weaks, cx| {
                    if notify_pane_weaks(weaks, cx) {
                        weaks.len()
                    } else {
                        0
                    }
                },
            );
            assert_eq!(stats.terminals, 1);
            assert_eq!(stats.panes, 2);
            assert_eq!(registry.len(), 2, "unrelated registrations stay intact");
        });
    }

    #[gpui::test]
    fn fans_out_to_every_alive_weak_and_prunes_dead(cx: &mut gpui::TestAppContext) {
        let (a, b, mut weaks) = cx.update(|cx| {
            let a = cx.new(|_| Stub);
            let b = cx.new(|_| Stub);
            let weaks = vec![a.downgrade(), b.downgrade()];
            (a, b, weaks)
        });

        cx.update(|cx| {
            assert!(notify_pane_weaks(&mut weaks, cx));
            assert_eq!(weaks.len(), 2, "both alive entries kept");
        });

        drop(b);

        cx.update(|cx| {
            assert!(notify_pane_weaks(&mut weaks, cx));
            assert_eq!(weaks.len(), 1, "dead entry pruned, live entry kept");
        });

        drop(a);

        cx.update(|cx| {
            assert!(!notify_pane_weaks(&mut weaks, cx));
            assert!(weaks.is_empty(), "all dead entries pruned");
        });
    }
}

#[cfg(test)]
mod title_only_content_tests {
    use super::request_registered_content_pane_repaints;
    use gpui::AppContext as _;
    use okena_terminal::terminal::{Terminal, TerminalSize, TerminalTransport};
    use okena_views_terminal::layout::terminal_pane::TerminalContent;
    use okena_workspace::request_broker::RequestBroker;
    use okena_workspace::state::{Workspace, WorkspaceData};
    use std::collections::HashMap;
    use std::sync::Arc;

    struct NoTransport;
    impl TerminalTransport for NoTransport {
        fn send_input(&self, _: &str, _: &[u8]) {}
        fn resize(&self, _: &str, _: u16, _: u16) {}
        fn uses_mouse_backend(&self) -> bool {
            false
        }
    }

    fn terminal() -> Arc<Terminal> {
        Arc::new(Terminal::new(
            "test".into(),
            TerminalSize::default(),
            Arc::new(NoTransport),
            "/tmp".into(),
        ))
    }

    #[gpui::test]
    fn title_only_activity_skips_content_but_preserves_deferred_and_replaced_panes(
        cx: &mut gpui::TestAppContext,
    ) {
        cx.update(|cx| {
            let workspace = cx.new(|_| Workspace::new(WorkspaceData::empty()));
            let broker = cx.new(|_| RequestBroker::new());
            let panes: Vec<_> = (0..2)
                .map(|_| {
                    cx.new(|cx| {
                        TerminalContent::new(
                            cx.focus_handle(),
                            None,
                            "project".into(),
                            vec![],
                            workspace.clone(),
                            broker.clone(),
                            cx,
                        )
                    })
                })
                .collect();
            let terminal = terminal();
            for pane in &panes {
                pane.update(cx, |pane, cx| pane.set_terminal(Some(terminal.clone()), cx));
            }
            let mut registry = HashMap::from([(
                "test".into(),
                panes.iter().map(|pane| pane.downgrade()).collect(),
            )]);
            let ids = vec!["test".to_owned()];
            let first =
                request_registered_content_pane_repaints(&mut registry, &ids, cx, |_, _| true);
            assert_eq!(first.panes, 2);
            for _ in 0..1000 {
                terminal.enqueue_output(b"\x1b]2;spinner\x07");
                terminal.process_pending_output();
                let stats =
                    request_registered_content_pane_repaints(&mut registry, &ids, cx, |_, _| {
                        panic!("unchanged content must not consume a pacing slot")
                    });
                assert_eq!(stats.panes, 0);
            }
            panes[0].update(cx, |pane, cx| pane.set_terminal(Some(terminal.clone()), cx));
            assert!(!panes[0].read(cx).needs_activity_repaint());
            // A title event must not erase content still waiting on the pacer.
            terminal.process_output(b"new content");
            let blocked =
                request_registered_content_pane_repaints(&mut registry, &ids, cx, |_, _| false);
            assert_eq!(blocked.panes, 0);
            terminal.process_output(b"\x1b]2;done\x07");
            let trailing =
                request_registered_content_pane_repaints(&mut registry, &ids, cx, |_, _| true);
            assert_eq!(trailing.panes, 2);
            assert_eq!(
                request_registered_content_pane_repaints(&mut registry, &ids, cx, |_, _| true)
                    .panes,
                0
            );
            // Same ID and same counter must not hide a replacement terminal.
            let replacement = Arc::new(Terminal::new(
                "test".into(),
                TerminalSize::default(),
                Arc::new(NoTransport),
                "/tmp".into(),
            ));
            replacement.process_output(b"replacement");
            assert_eq!(
                replacement.content_repaint_generation(),
                terminal.content_repaint_generation()
            );
            panes[0].update(cx, |pane, cx| pane.set_terminal(Some(replacement), cx));
            assert_eq!(
                request_registered_content_pane_repaints(&mut registry, &ids, cx, |_, _| true)
                    .panes,
                1
            );
        });
    }
}
