//! Overlay management utilities and OverlayManager Entity.
//!
//! Provides traits, helpers, and a centralized manager for modal overlay components
//! with consistent toggle and close behavior.

use gpui::*;

use crate::remote_client::manager::RemoteConnectionManager;
use crate::terminal::shell_config::ShellType;
use crate::views::overlays::about::{AboutModal, AboutModalEvent};
use crate::views::overlays::add_project_dialog::{AddProjectDialog, AddProjectDialogEvent};
use crate::views::overlays::ai_proxy_activity::{AiProxyActivity, AiProxyActivityEvent};
use crate::views::overlays::change_path_dialog::{ChangePathDialog, ChangePathDialogEvent};
use crate::views::overlays::close_worktree_dialog::{
    CloseWorktreeDialog, CloseWorktreeDialogEvent,
};
use crate::views::overlays::agent_launcher::{AgentLauncher, AgentLauncherEvent};
use crate::views::overlays::command_palette::{CommandPalette, CommandPaletteEvent};
use crate::views::overlays::content_search::{ContentSearchDialog, ContentSearchDialogEvent};
use crate::views::overlays::context_menu::{ContextMenu, ContextMenuEvent};
use crate::views::overlays::diff_viewer::CommitNavigation;
use crate::views::overlays::file_search::{FileSearchDialog, FileSearchDialogEvent};
use crate::views::overlays::file_viewer::{
    FilePosition, FileViewer, FileViewerConfig, FileViewerEvent, FileViewerScope,
};
use crate::views::overlays::folder_context_menu::{FolderContextMenu, FolderContextMenuEvent};
use crate::views::overlays::hook_log::{HookLog, HookLogEvent};
use crate::views::overlays::keybindings_help::{KeybindingsHelp, KeybindingsHelpEvent};
use crate::views::overlays::log_console::{LogConsole, LogConsoleEvent};
use crate::views::overlays::new_agent_dialog::{NewAgentDialog, NewAgentDialogEvent};
use crate::views::overlays::pairing_dialog::{PairingDialog, PairingDialogEvent};
use crate::views::overlays::profile_manager::{ProfileManager, ProfileManagerEvent};
use crate::views::overlays::project_inspector::{
    ProjectInspector, ProjectInspectorContext, ProjectInspectorEvent,
};
use okena_views_remote::{MachineJoinDialog, MachineJoinDialogEvent};
use crate::views::overlays::remote_connect_dialog::{
    RemoteConnectDialog, RemoteConnectDialogEvent,
};
use crate::views::overlays::remote_context_menu::{RemoteContextMenu, RemoteContextMenuEvent};
use crate::views::overlays::remote_pair_dialog::{RemotePairDialog, RemotePairDialogEvent};
use crate::views::overlays::rename_directory_dialog::{
    RenameDirectoryDialog, RenameDirectoryDialogEvent,
};
use crate::views::overlays::rename_terminal_dialog::{
    RenameTerminalDialog, RenameTerminalDialogEvent,
};
use crate::views::overlays::send_composer::{SendComposer, SendComposerEvent};
use crate::views::overlays::session_manager::{SessionManager, SessionManagerEvent};
use crate::views::overlays::settings_panel::{SettingsPanel, SettingsPanelEvent};
use crate::views::overlays::tab_context_menu::{TabContextMenu, TabContextMenuEvent};
use crate::views::overlays::terminal_menu::{TerminalMenu, TerminalMenuEvent};
use crate::views::overlays::theme_selector::{ThemeSelector, ThemeSelectorEvent};
use crate::views::overlays::whats_new::{WhatsNewEvent, WhatsNewModal};
use crate::views::overlays::worktree_dialog::{WorktreeDialog, WorktreeDialogEvent};
use crate::views::overlays::{
    ProjectSwitcher, ProjectSwitcherEvent, ShellSelectorOverlay, ShellSelectorOverlayEvent,
};
use crate::workspace::request_broker::RequestBroker;
use crate::workspace::requests::TerminalMenuInvocation;
use crate::workspace::requests::{
    ContextMenuRequest, FolderContextMenuRequest, OverlayRequest, ProjectOverlay,
    ProjectOverlayKind, SidebarRequest,
};
use crate::workspace::state::{WindowId, Workspace};
use okena_core::api::ActionRequest;
use okena_remote_server::local::DaemonEndpoint;
use okena_transport::client::RemoteConnectionConfig;
use okena_views_sidebar::{ColorPickerPopover, ColorPickerPopoverEvent, ColorPickerTarget};
use okena_views_sidebar::{WorktreeListPopover, WorktreeListPopoverEvent};

// Re-export generic overlay utilities from okena-ui
pub use okena_ui::overlay::{CloseEvent, OverlaySlot};
pub use okena_ui::{open_overlay, toggle_overlay};

// CloseEvent impls for overlay events defined in src/ (local types)

impl CloseEvent for NewAgentDialogEvent {
    fn is_close(&self) -> bool {
        matches!(self, NewAgentDialogEvent::Close)
    }
}

impl CloseEvent for AddProjectDialogEvent {
    fn is_close(&self) -> bool {
        matches!(self, Self::Close)
    }
}
impl CloseEvent for AboutModalEvent {
    fn is_close(&self) -> bool {
        matches!(self, Self::Close)
    }
}
impl CloseEvent for KeybindingsHelpEvent {
    fn is_close(&self) -> bool {
        matches!(self, Self::Close)
    }
}
impl CloseEvent for WhatsNewEvent {
    fn is_close(&self) -> bool {
        matches!(self, Self::Close)
    }
}
impl CloseEvent for ThemeSelectorEvent {
    fn is_close(&self) -> bool {
        matches!(self, Self::Close)
    }
}
impl CloseEvent for CommandPaletteEvent {
    fn is_close(&self) -> bool {
        matches!(self, Self::Close)
    }
}
impl CloseEvent for SettingsPanelEvent {
    fn is_close(&self) -> bool {
        matches!(self, Self::Close)
    }
}
impl CloseEvent for PairingDialogEvent {
    fn is_close(&self) -> bool {
        matches!(self, Self::Close)
    }
}

// ============================================================================
// OverlayManager Entity
// ============================================================================

/// Events emitted by OverlayManager that require handling by WindowView.
///
/// These events are forwarded from individual overlays when they require
/// actions that need access to WindowView's state (terminals, PTY manager, etc.)
#[derive(Clone)]
pub enum OverlayManagerEvent {
    /// The status picker asked for the columns editor (Settings > General).
    EditStatusColumns,
    /// Session manager requested a session/workspace action (load/save/import/
    /// export). The host dispatches it to the local daemon, which owns session
    /// files + the authoritative workspace.
    SessionAction(okena_core::api::ActionRequest),

    /// Settings panel edited a project's per-project hooks. The host strips the
    /// remote prefix and dispatches `UpdateProjectHooks` to the daemon (which
    /// owns the authoritative `ProjectData.hooks`).
    ProjectHooksChanged {
        project_id: String,
        hooks: okena_core::api::ApiHooksConfig,
    },

    /// Worktree dialog confirmed: create a worktree on the parent project.
    /// The host dispatches `ActionRequest::CreateWorktree`; the daemon creates
    /// the worktree + its terminals, which mirror back.
    WorktreeCreateRequested {
        project_id: String,
        branch: String,
        create_branch: bool,
    },

    /// Shell selector selected a shell for a terminal
    ShellSelected {
        shell_type: ShellType,
        project_id: String,
        terminal_id: String,
    },

    /// Context menu: Add terminal to project
    AddTerminal {
        project_id: String,
    },

    /// Context menu: Create worktree from project
    CreateWorktree {
        project_id: String,
    },

    /// Context menu: Rename project
    RenameProject {
        project_id: String,
        project_name: String,
    },

    /// Context menu: Rename directory on disk
    RenameDirectory {
        project_id: String,
        project_path: String,
    },

    /// Rename-directory dialog confirmed: the host dispatches
    /// `ActionRequest::RenameProjectDirectory`; the daemon performs the rename,
    /// updates the record, and mirrors the new path+name back.
    RenameDirectoryConfirmed {
        project_id: String,
        new_name: String,
    },

    /// Context menu: point the project at a different existing directory
    ChangeProjectPath {
        project_id: String,
        project_path: String,
        /// Whether that directory is on this machine, so the dialog knows
        /// whether it may check the typed path itself.
        shares_local_filesystem: bool,
    },

    /// Change-path dialog confirmed: the host dispatches
    /// `ActionRequest::ChangeProjectPath`; the daemon rewrites the record —
    /// nothing on disk moves — and mirrors the new path back.
    ChangeProjectPathConfirmed {
        project_id: String,
        new_path: String,
    },

    /// Context menu: Close worktree project (opens the confirm dialog)
    CloseWorktree {
        project_id: String,
    },

    /// Context menu: Open the daemon-backed worktree list.
    ManageWorktrees {
        project_id: String,
        position: Point<Pixels>,
    },

    /// Worktree list: track an already-on-disk worktree. The host dispatches
    /// `ActionRequest::AddDiscoveredWorktree`; the new project mirrors back.
    AddDiscoveredWorktree {
        parent_project_id: String,
        worktree_path: String,
        branch: String,
    },

    /// Context menu: Delete project
    DeleteProject {
        project_id: String,
    },

    /// Context menu: Toggle a project's pinned flag
    ToggleProjectPinned {
        project_id: String,
    },

    /// Folder context menu: Delete folder
    DeleteFolder {
        folder_id: String,
    },

    /// Context menu: Configure hooks for a project
    ConfigureHooks {
        project_id: String,
    },

    /// Context menu: Quick create worktree (one-click)
    QuickCreateWorktree {
        project_id: String,
    },

    /// Color picker: project color was changed (for remote sync)
    ProjectColorChanged {
        project_id: String,
        color: okena_core::theme::FolderColor,
    },

    /// Color picker: a worktree project's color override was reset to its parent
    WorktreeColorReset {
        project_id: String,
    },

    /// Color picker: folder color was changed
    FolderColorChanged {
        folder_id: String,
        color: okena_core::theme::FolderColor,
    },

    /// Context menu: Reload services (okena.yaml) for a project
    ReloadServices {
        project_id: String,
    },

    /// Context menu: Focus parent project of a worktree
    FocusParent {
        project_id: String,
    },

    /// Project switcher: Focus a specific project
    FocusProject(String),

    /// Project switcher: jump into an open project's first terminal (Tab),
    /// switching windows if needed, without changing the layout.
    JumpToProject(String),

    /// Project switcher: Toggle project overview visibility
    ToggleProjectVisibility(String),

    /// Context menu: show the project in `target` (a new window when `None`)
    /// and hide it in this one.
    MoveProjectToWindow {
        project_id: String,
        target: Option<WindowId>,
    },

    /// Remote connect dialog: connection paired and ready
    RemoteConnected {
        config: RemoteConnectionConfig,
    },

    /// Remote context menu: reconnect to a connection
    RemoteReconnect {
        connection_id: String,
    },

    /// Remote context menu: open pair dialog
    RemotePair {
        connection_id: String,
        connection_name: String,
    },

    /// Remote context menu: flip the connection to TLS, then re-pair to pin the cert
    RemoteUpgradeToTls {
        connection_id: String,
        connection_name: String,
    },

    /// Remote pair dialog: user submitted a code
    RemotePaired {
        connection_id: String,
        code: String,
    },

    /// Remote context menu: remove a connection
    RemoteRemoveConnection {
        connection_id: String,
    },

    /// Terminal menu: copy
    TerminalCopy {
        terminal_id: String,
    },
    /// Terminal menu: annotate the selection and send it back.
    /// The host owns the terminals, so only it can snapshot the selected text.
    TerminalAnnotate {
        terminal_id: String,
        position: gpui::Point<gpui::Pixels>,
    },
    /// Terminal menu: paste
    TerminalPaste {
        terminal_id: String,
    },
    /// Terminal menu: clear
    TerminalClear {
        terminal_id: String,
    },
    TerminalToggleUnread {
        terminal_id: String,
    },
    /// Terminal menu entry that is just a project-scoped `ActionRequest`
    /// (split, zoom, minimize, close, rename). The host resolves the project's
    /// dispatcher and forwards it — one arm instead of one per menu item.
    ProjectAction {
        project_id: String,
        request: okena_core::api::ActionRequest,
    },

    /// Terminal menu: add a tab beside the focused terminal.
    TerminalAddTab {
        project_id: String,
        layout_path: Vec<usize>,
    },
    /// Terminal menu: select all
    TerminalSelectAll {
        terminal_id: String,
    },
    /// Terminal menu: export the selected terminal's scrollback.
    TerminalExportBuffer {
        project_id: String,
        terminal_id: String,
    },
    /// Terminal menu: detach the selected terminal.
    TerminalDetach {
        project_id: String,
        layout_path: Vec<usize>,
    },
    /// Terminal menu: enter destination selection for moving a pane.
    TerminalMove {
        project_id: String,
        terminal_id: String,
        layout_path: Vec<usize>,
        current_name: String,
    },

    /// Tab context menu: close tab
    TabClose {
        project_id: String,
        layout_path: Vec<usize>,
        tab_index: usize,
    },
    /// Tab context menu: close other tabs
    TabCloseOthers {
        project_id: String,
        layout_path: Vec<usize>,
        tab_index: usize,
    },
    /// Tab context menu: close tabs to the right
    TabCloseToRight {
        project_id: String,
        layout_path: Vec<usize>,
        tab_index: usize,
    },

    OpenFileExternally {
        path: String,
        line: Option<usize>,
        column: Option<usize>,
    },

    /// Profile manager: switch to a different profile (triggers relaunch)
    SwitchProfile(String),
}

/// Closure that, when invoked, detaches the currently active modal into a
/// separate OS window. Set by `open_modal_detachable` and consumed by
/// `detach_active_modal`. `None` means the active modal is not detachable.
type DetachFn = Box<dyn Fn(&mut OverlayManager, &mut Context<OverlayManager>) + 'static>;

/// Centralized overlay manager that handles all modal overlays.
///
/// Uses a single `active_modal` slot to enforce mutual exclusion -
/// only one modal can be open at a time. Context menus remain as
/// separate slots since they are positioned popups, not full-screen modals.
pub struct OverlayManager {
    /// Identifies which window-scoped slot on the shared `Workspace` this
    /// overlay manager addresses. Always `WindowId::Main` today (single-window
    /// runtime); slice 05 spawns extras that mint distinct
    /// `WindowId::Extra(uuid)`s. Read in-impl via `self.window_id` (hoisted
    /// to a local before any `self.workspace.update` closure to avoid the
    /// implicit borrow conflict between `&mut self.workspace` and reads
    /// through `self.`); also threaded as the first arg to
    /// `FolderContextMenu::new` in `show_folder_context_menu` and
    /// `ContextMenu::new` in `show_context_menu` (each hoisted to a local
    /// for the same `cx.new` capture reason that af0e312 pinned for the
    /// `WindowView::new` -> `OverlayManager::new` call site).
    pub(crate) window_id: WindowId,
    workspace: Entity<Workspace>,
    pub(crate) focus_manager: Entity<crate::workspace::focus::FocusManager>,
    request_broker: Entity<RequestBroker>,
    settings_remote_manager: Option<Entity<RemoteConnectionManager>>,

    /// The single active modal overlay (only one can be open at a time).
    active_modal: Option<AnyView>,

    /// TypeId of the active modal for toggle detection.
    modal_type_id: Option<std::any::TypeId>,

    /// The entity whose events may close the active modal. A modal that was
    /// replaced can still emit a close (its view outlives the slot until the
    /// next frame), which must not close its successor.
    modal_owner: Option<EntityId>,

    /// Detach closure for the active modal, if it supports detaching.
    detach_active_modal_fn: Option<DetachFn>,

    /// Active project inspector, used to ignore lifecycle events from detached inspectors.
    active_project_inspector: Option<Entity<ProjectInspector>>,

    // Context menus remain separate (positioned popups, not full-screen modals)
    context_menu: OverlaySlot<ContextMenu>,
    folder_context_menu: OverlaySlot<FolderContextMenu>,
    remote_context_menu: OverlaySlot<RemoteContextMenu>,
    terminal_menu: OverlaySlot<TerminalMenu>,
    tab_context_menu: OverlaySlot<TabContextMenu>,
    send_composer: OverlaySlot<SendComposer>,

    // Positioned popovers (like context menus, rendered at WindowView level)
    worktree_list: OverlaySlot<WorktreeListPopover>,
    color_picker: OverlaySlot<ColorPickerPopover>,
    status_picker: OverlaySlot<okena_views_sidebar::StatusPickerPopover>,

    /// Cached project inspectors preserve file tabs across close/reopen.
    cached_project_inspectors: std::collections::HashMap<String, Entity<ProjectInspector>>,
}

impl OverlayManager {
    /// Create a new OverlayManager.
    pub fn new(
        window_id: WindowId,
        workspace: Entity<Workspace>,
        focus_manager: Entity<crate::workspace::focus::FocusManager>,
        request_broker: Entity<RequestBroker>,
    ) -> Self {
        Self {
            window_id,
            workspace,
            focus_manager,
            request_broker,
            settings_remote_manager: None,
            active_modal: None,
            modal_type_id: None,
            modal_owner: None,
            detach_active_modal_fn: None,
            active_project_inspector: None,
            cached_project_inspectors: std::collections::HashMap::new(),
            context_menu: OverlaySlot::new(),
            folder_context_menu: OverlaySlot::new(),
            remote_context_menu: OverlaySlot::new(),
            terminal_menu: OverlaySlot::new(),
            tab_context_menu: OverlaySlot::new(),
            send_composer: OverlaySlot::new(),
            worktree_list: OverlaySlot::new(),
            color_picker: OverlaySlot::new(),
            status_picker: OverlaySlot::new(),
        }
    }

    /// Identifies which window-scoped slot on the shared `Workspace` this
    /// overlay manager addresses. Always `WindowId::Main` today (single-window
    /// runtime); slice 05 spawns extras that mint distinct `WindowId::Extra(uuid)`s.
    /// Field is read directly within the impl via `self.window_id` once readers
    /// land; this public getter exists for external callers (e.g. the slice 05
    /// spawn flow on `Okena`) that need to address window-scoped state on
    /// `Workspace` in the same window this overlay manager inhabits.
    /// `#[allow(dead_code)]` because no caller reads it yet -- rustc tracks
    /// fields and methods separately, so the field being used by the ctor does
    /// NOT mark the getter as used.
    #[allow(dead_code)]
    pub fn window_id(&self) -> WindowId {
        self.window_id
    }

    // ========================================================================
    // Modal management helpers
    // ========================================================================

    /// Close the active modal, restoring terminal focus if needed.
    fn close_modal(&mut self, cx: &mut Context<Self>) {
        if self.active_modal.is_some() {
            self.active_modal = None;
            self.modal_type_id = None;
            self.modal_owner = None;
            self.detach_active_modal_fn = None;
            self.active_project_inspector = None;
            // Clear any project-panel hover highlight published by the Switch
            // Project overlay. Harmless for other modals (only the switcher ever
            // sets it), and this is the single choke point all closes funnel
            // through (Esc, click-outside, focus-select).
            crate::views::project_hover::set_hovered_project(None, cx);
            let workspace = self.workspace.clone();
            self.focus_manager.update(cx, |fm, cx| {
                workspace.update(cx, |ws, cx| ws.restore_focused_terminal(fm, cx));
                cx.notify();
            });
            cx.notify();
        }
    }

    /// Close the active modal on an event from `emitter`, unless another
    /// modal has replaced it since.
    fn close_modal_from(&mut self, emitter: EntityId, cx: &mut Context<Self>) {
        if self.modal_owner == Some(emitter) {
            self.close_modal(cx);
        }
    }

    /// Check if the active modal is of a specific type.
    fn is_modal<T: 'static>(&self) -> bool {
        self.modal_type_id == Some(std::any::TypeId::of::<T>())
    }

    /// Open a modal, closing any existing one first.
    ///
    /// Automatically clears terminal focus so keyboard input goes to the modal.
    fn open_modal<T: Render + 'static>(&mut self, entity: Entity<T>, cx: &mut Context<Self>) {
        self.hide_send_composer(cx);
        self.close_modal(cx);
        self.modal_owner = Some(entity.entity_id());
        self.active_modal = Some(entity.into());
        self.modal_type_id = Some(std::any::TypeId::of::<T>());
        let workspace = self.workspace.clone();
        self.focus_manager.update(cx, |fm, cx| {
            workspace.update(cx, |ws, cx| ws.clear_focused_terminal(fm, cx));
            cx.notify();
        });
        cx.notify();
    }

    /// Open a modal that can be detached into a separate OS window.
    ///
    /// `before_detach` runs synchronously when the user requests detach,
    /// before the new window is opened. Use it to mark the entity as
    /// detached and to remove any cached references the manager holds.
    fn open_modal_detachable<T, E, F>(
        &mut self,
        entity: Entity<T>,
        title: impl Into<SharedString>,
        before_detach: F,
        cx: &mut Context<Self>,
    ) where
        T: Render + Focusable + EventEmitter<E> + 'static,
        E: CloseEvent + 'static,
        F: Fn(&mut Self, &Entity<T>, &mut Context<Self>) + 'static,
    {
        let active_view = entity.clone().into();
        self.open_modal_detachable_as(entity, active_view, title, before_detach, cx);
    }

    fn open_modal_detachable_as<T, E, F>(
        &mut self,
        entity: Entity<T>,
        active_view: AnyView,
        title: impl Into<SharedString>,
        before_detach: F,
        cx: &mut Context<Self>,
    ) where
        T: Render + Focusable + EventEmitter<E> + 'static,
        E: CloseEvent + 'static,
        F: Fn(&mut Self, &Entity<T>, &mut Context<Self>) + 'static,
    {
        self.close_modal(cx);
        self.active_modal = Some(active_view);
        self.modal_type_id = Some(std::any::TypeId::of::<T>());
        self.modal_owner = Some(entity.entity_id());

        let title = title.into();
        let entity_for_detach = entity.clone();
        self.detach_active_modal_fn =
            Some(Box::new(move |this: &mut Self, cx: &mut Context<Self>| {
                before_detach(this, &entity_for_detach, cx);
                // Clear modal slot — entity stays alive via the new window.
                this.active_modal = None;
                this.modal_type_id = None;
                this.modal_owner = None;
                this.detach_active_modal_fn = None;
                let workspace = this.workspace.clone();
                this.focus_manager.update(cx, |fm, cx| {
                    workspace.update(cx, |ws, cx| ws.restore_focused_terminal(fm, cx));
                    cx.notify();
                });
                crate::app::open_detached_overlay::<T, E>(
                    title.clone(),
                    entity_for_detach.clone(),
                    cx,
                );
                cx.notify();
            }));

        let workspace = self.workspace.clone();
        self.focus_manager.update(cx, |fm, cx| {
            workspace.update(cx, |ws, cx| ws.clear_focused_terminal(fm, cx));
            cx.notify();
        });
        cx.notify();

        // If the user prefers detached-by-default, immediately move the modal
        // into its own OS window.
        if crate::settings::settings(cx).detached_overlays_by_default {
            self.detach_active_modal(cx);
        }
    }

    /// Detach the active modal into a separate OS window, if it supports it.
    pub fn detach_active_modal(&mut self, cx: &mut Context<Self>) {
        if let Some(detach_fn) = self.detach_active_modal_fn.take() {
            detach_fn(self, cx);
        }
    }

    /// Get the active modal for rendering.
    pub fn render_modal(&self) -> Option<AnyView> {
        self.active_modal.clone()
    }

    // ========================================================================
    // Context menu visibility checks (kept separate)
    // ========================================================================

    /// Close all context menu slots (mutual exclusion).
    fn close_all_context_menus(&mut self, cx: &mut Context<Self>) {
        self.context_menu.close();
        self.folder_context_menu.close();
        self.remote_context_menu.close();
        self.terminal_menu.close();
        self.tab_context_menu.close();
        self.worktree_list.close();
        self.color_picker.close();
        // Not a plain slot close: the composer holds the modal focus context
        // and has to hand it back.
        self.hide_send_composer(cx);
    }

    /// Check if context menu is open.
    pub fn has_context_menu(&self) -> bool {
        self.context_menu.is_open()
    }

    /// Check if folder context menu is open.
    pub fn has_folder_context_menu(&self) -> bool {
        self.folder_context_menu.is_open()
    }

    /// Check if the adaptive terminal menu is open.
    pub fn has_terminal_menu(&self) -> bool {
        self.terminal_menu.is_open()
    }

    /// Check if tab context menu is open.
    pub fn has_tab_context_menu(&self) -> bool {
        self.tab_context_menu.is_open()
    }

    /// Check if the send composer is open.
    pub fn has_send_composer(&self) -> bool {
        self.send_composer.is_open()
    }

    // ========================================================================
    // Simple toggle overlays
    // ========================================================================

    pub fn toggle_about(&mut self, cx: &mut Context<Self>) {
        if self.is_modal::<AboutModal>() {
            self.close_modal(cx);
            return;
        }
        let entity = cx.new(AboutModal::new);
        cx.subscribe(
            &entity,
            |this, emitter, event: &AboutModalEvent, cx| match event {
                AboutModalEvent::Close => this.close_modal_from(emitter.entity_id(), cx),
                AboutModalEvent::ShowWhatsNew => {
                    this.close_modal_from(emitter.entity_id(), cx);
                    this.open_whats_new(cx);
                }
            },
        )
        .detach();
        self.open_modal(entity, cx);
    }

    /// Open the settings panel on a named page.
    ///
    /// Always opens rather than toggling: a caller asking for a specific page
    /// wants to see it, and toggling would close the panel when it happens to
    /// be open on a different one.
    pub fn open_settings_panel_at(
        &mut self,
        workspace: Entity<Workspace>,
        page: Option<String>,
        section: Option<String>,
        daemon_endpoint: Option<okena_remote_server::local::DaemonEndpoint>,
        client: Option<okena_transport::remote_action::RemoteActionClient>,
        cx: &mut Context<Self>,
    ) {
        let remote_manager = self.settings_remote_manager.clone();
        let entity = cx.new(|cx| {
            let mut panel = SettingsPanel::new_at(
                workspace,
                page.as_deref(),
                section.as_deref(),
                daemon_endpoint,
                remote_manager,
                cx,
            );
            if let Some(client) = client {
                panel.set_action_client(client, cx);
            }
            panel
        });
        self.subscribe_settings_panel(&entity, cx);
        self.active_modal = Some(entity.into());
        cx.notify();
    }

    /// Toggle the new-agent dialog.
    pub fn toggle_new_agent_dialog(
        &mut self,
        client: okena_transport::remote_action::RemoteActionClient,
        focus_manager: Entity<crate::workspace::focus::FocusManager>,
        default_agent: Option<String>,
        prefill: okena_workspace::requests::NewAgentPrefill,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        let window_id = self.window_id;
        toggle_overlay!(self, cx, NewAgentDialog, NewAgentDialogEvent, |cx| {
            NewAgentDialog::new(
                client,
                workspace,
                focus_manager,
                window_id,
                default_agent,
                prefill,
                cx,
            )
        });
    }

    /// Toggle add project dialog overlay.
    /// `target_connection_id` preselects a remote host in the dialog's target
    /// selector (`None` = local).
    pub fn toggle_add_project_dialog(
        &mut self,
        remote_manager: Option<Entity<RemoteConnectionManager>>,
        target_connection_id: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        let window_id = self.window_id;
        toggle_overlay!(self, cx, AddProjectDialog, AddProjectDialogEvent, |cx| {
            AddProjectDialog::new(
                workspace,
                remote_manager,
                window_id,
                target_connection_id,
                cx,
            )
        });
    }

    /// Toggle keybindings help overlay.
    pub fn toggle_keybindings_help(&mut self, cx: &mut Context<Self>) {
        if self.is_modal::<KeybindingsHelp>() {
            self.close_modal(cx);
        } else {
            let entity = cx.new(KeybindingsHelp::new);
            cx.subscribe(
                &entity,
                |this, emitter, event: &KeybindingsHelpEvent, cx| match event {
                    KeybindingsHelpEvent::Close => {
                        this.close_modal_from(emitter.entity_id(), cx);
                    }
                    KeybindingsHelpEvent::ReloadBindings => {
                        crate::keybindings::apply_current_keybindings(cx);
                    }
                },
            )
            .detach();
            self.open_modal(entity, cx);
        }
    }

    /// Toggle the What's New overlay (release notes from GitHub via the daemon).
    pub fn toggle_whats_new(&mut self, cx: &mut Context<Self>) {
        if self.is_modal::<WhatsNewModal>() {
            self.close_modal(cx);
        } else {
            self.open_whats_new(cx);
        }
    }

    /// Open What's New, or keep it open: the toast and About entry points must
    /// never close it. Opening records the running version as seen.
    pub fn open_whats_new(&mut self, cx: &mut Context<Self>) {
        if self.is_modal::<WhatsNewModal>() {
            return;
        }
        if let Some(running) = cx
            .try_global::<okena_ext_updater::GlobalUpdateInfo>()
            .map(|global| global.0.app_version())
        {
            crate::settings::settings_entity(cx).update(cx, |state, cx| {
                state.set_whats_new_seen_version(Some(running), cx);
            });
        }
        open_overlay!(self, cx, WhatsNewEvent, WhatsNewModal::new);
    }

    /// Toggle theme selector overlay.
    pub fn toggle_theme_selector(&mut self, cx: &mut Context<Self>) {
        toggle_overlay!(
            self,
            cx,
            ThemeSelector,
            ThemeSelectorEvent,
            ThemeSelector::new
        );
    }

    /// Toggle the agent launcher.
    pub fn toggle_agent_launcher(
        &mut self,
        client: okena_transport::remote_action::RemoteActionClient,
        cx: &mut Context<Self>,
    ) {
        if self.is_modal::<AgentLauncher>() {
            self.close_modal(cx);
            return;
        }
        let workspace = self.workspace.clone();
        let focus_manager = self.focus_manager.clone();
        let window_id = self.window_id;
        let entity = cx.new(|cx| {
            AgentLauncher::new(client, workspace, focus_manager, window_id, cx)
        });
        cx.subscribe(&entity, |this, emitter, event: &AgentLauncherEvent, cx| {
            this.close_modal_from(emitter.entity_id(), cx);
            if let AgentLauncherEvent::Configure(prefill) = event {
                // The full dialog, through the same request the sidebar used
                // to send, so it is opened on the right daemon's client.
                this.request_broker.update(cx, |broker, cx| {
                    broker.push_overlay_request(
                        OverlayRequest::NewAgentDialog(prefill.clone()),
                        cx,
                    );
                });
            }
        })
        .detach();
        self.open_modal(entity, cx);
    }

    /// Toggle command palette overlay.
    pub fn toggle_command_palette(&mut self, cx: &mut Context<Self>) {
        let ws = self.workspace.clone();
        let fm = self.focus_manager.clone();
        let window_id = self.window_id;
        toggle_overlay!(self, cx, CommandPalette, CommandPaletteEvent, |cx| {
            CommandPalette::new(ws, fm, window_id, cx)
        });
    }

    pub(super) fn set_settings_remote_manager(&mut self, manager: Entity<RemoteConnectionManager>) {
        self.settings_remote_manager = Some(manager);
    }

    /// Toggle settings panel overlay.
    pub fn toggle_settings_panel(
        &mut self,
        daemon_endpoint: Option<DaemonEndpoint>,
        client: Option<okena_transport::remote_action::RemoteActionClient>,
        cx: &mut Context<Self>,
    ) {
        if self.is_modal::<SettingsPanel>() {
            self.close_modal(cx);
        } else {
            let workspace = self.workspace.clone();
            let remote_manager = self.settings_remote_manager.clone();
            let entity = cx.new(|cx| {
                let mut panel = SettingsPanel::new(workspace, daemon_endpoint, remote_manager, cx);
                if let Some(client) = client {
                    panel.set_action_client(client, cx);
                }
                panel
            });
            self.subscribe_settings_panel(&entity, cx);
            self.open_modal(entity, cx);
        }
    }

    pub fn show_update_settings(
        &mut self,
        daemon_endpoint: Option<DaemonEndpoint>,
        client: Option<okena_transport::remote_action::RemoteActionClient>,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        let remote_manager = self.settings_remote_manager.clone();
        let entity = cx.new(|cx| {
            let mut panel = SettingsPanel::new(workspace, daemon_endpoint, remote_manager, cx);
            if let Some(client) = client {
                panel.set_action_client(client, cx);
            }
            panel.show_updater(cx);
            panel
        });
        self.subscribe_settings_panel(&entity, cx);
        self.open_modal(entity, cx);
    }

    /// Subscribe to a settings panel: close on `Close`, forward per-project hook
    /// edits as an `OverlayManagerEvent` the host dispatches to the daemon.
    fn subscribe_settings_panel(&mut self, entity: &Entity<SettingsPanel>, cx: &mut Context<Self>) {
        cx.subscribe(
            entity,
            |this, emitter, event: &SettingsPanelEvent, cx| match event {
                SettingsPanelEvent::Close => this.close_modal_from(emitter.entity_id(), cx),
                SettingsPanelEvent::ProjectHooksChanged { project_id, hooks } => {
                    cx.emit(OverlayManagerEvent::ProjectHooksChanged {
                        project_id: project_id.clone(),
                        hooks: (**hooks).clone(),
                    });
                }
            },
        )
        .detach();
    }

    /// Toggle hook log overlay.
    pub fn toggle_hook_log(&mut self, cx: &mut Context<Self>) {
        toggle_overlay!(self, cx, HookLog, HookLogEvent, HookLog::new);
    }

    /// Toggle the log console overlay (live in-app log viewer).
    pub fn toggle_log_console(&mut self, cx: &mut Context<Self>) {
        toggle_overlay!(self, cx, LogConsole, LogConsoleEvent, LogConsole::new);
    }

    pub fn toggle_ai_proxy_activity(
        &mut self,
        daemon_endpoint: Option<DaemonEndpoint>,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        toggle_overlay!(self, cx, AiProxyActivity, AiProxyActivityEvent, |cx| {
            AiProxyActivity::new(workspace, daemon_endpoint, cx)
        });
    }

    /// Toggle pairing dialog overlay.
    pub fn toggle_pairing_dialog(
        &mut self,
        endpoint: Option<DaemonEndpoint>,
        cx: &mut Context<Self>,
    ) {
        if self.is_modal::<PairingDialog>() {
            self.close_modal(cx);
        } else {
            let entity = cx.new(|cx| PairingDialog::new(endpoint, cx));
            cx.subscribe(&entity, |this, emitter, event: &PairingDialogEvent, cx| {
                if event.is_close() {
                    this.close_modal_from(emitter.entity_id(), cx);
                }
            })
            .detach();
            self.open_modal(entity, cx);
        }
    }

    /// Show settings panel opened to Hooks category for a specific project.
    pub fn show_settings_for_project(
        &mut self,
        project_id: String,
        daemon_endpoint: Option<DaemonEndpoint>,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        let remote_manager = self.settings_remote_manager.clone();
        let entity = cx.new(|cx| {
            SettingsPanel::new_for_project(
                workspace,
                project_id,
                daemon_endpoint,
                remote_manager,
                cx,
            )
        });
        self.subscribe_settings_panel(&entity, cx);
        self.open_modal(entity, cx);
    }

    /// Add, rename, re-scope or delete a space.
    ///
    /// All four go to the daemon, which owns both files a space spans; the
    /// dialog closes when the change lands and the selector follows on the
    /// next snapshot.
    pub fn show_space_dialog(
        &mut self,
        client: okena_transport::remote_action::RemoteActionClient,
        mode: crate::views::overlays::space_dialog::SpaceDialogMode,
        cx: &mut Context<Self>,
    ) {
        use crate::views::overlays::space_dialog::{SpaceDialog, SpaceDialogEvent};
        let dialog = cx.new(|cx| SpaceDialog::new(client, mode, cx));
        cx.subscribe(&dialog, |this, _, event: &SpaceDialogEvent, cx| match event {
            SpaceDialogEvent::Close => this.close_modal(cx),
        })
        .detach();
        self.open_modal(dialog, cx);
    }

    /// Toggle project switcher overlay.
    pub fn toggle_project_switcher(&mut self, cx: &mut Context<Self>) {
        if self.is_modal::<ProjectSwitcher>() {
            self.close_modal(cx);
        } else {
            let workspace = self.workspace.clone();
            let window_id = self.window_id;
            let entity = cx.new(|cx| ProjectSwitcher::new(window_id, workspace, cx));
            cx.subscribe(
                &entity,
                |this, emitter, event: &ProjectSwitcherEvent, cx| match event {
                    ProjectSwitcherEvent::Close => {
                        this.close_modal_from(emitter.entity_id(), cx);
                    }
                    ProjectSwitcherEvent::FocusProject(project_id) => {
                        cx.emit(OverlayManagerEvent::FocusProject(project_id.clone()));
                        this.close_modal_from(emitter.entity_id(), cx);
                    }
                    ProjectSwitcherEvent::JumpToProject(project_id) => {
                        cx.emit(OverlayManagerEvent::JumpToProject(project_id.clone()));
                        this.close_modal_from(emitter.entity_id(), cx);
                    }
                    ProjectSwitcherEvent::ToggleVisibility(project_id) => {
                        cx.emit(OverlayManagerEvent::ToggleProjectVisibility(
                            project_id.clone(),
                        ));
                        cx.notify();
                    }
                },
            )
            .detach();
            self.open_modal(entity, cx);
        }
    }

    // ========================================================================
    // Session manager (complex - emits SwitchWorkspace event)
    // ========================================================================

    /// Toggle session manager overlay.
    pub fn toggle_session_manager(
        &mut self,
        client: okena_transport::remote_action::RemoteActionClient,
        cx: &mut Context<Self>,
    ) {
        if self.is_modal::<SessionManager>() {
            self.close_modal(cx);
        } else {
            let manager = cx.new(|cx| SessionManager::new(client, cx));
            cx.subscribe(
                &manager,
                |this, emitter, event: &SessionManagerEvent, cx| {
                    match event {
                        SessionManagerEvent::Close => {
                            this.close_modal_from(emitter.entity_id(), cx);
                        }
                        SessionManagerEvent::Action(action) => {
                            cx.emit(OverlayManagerEvent::SessionAction((**action).clone()));
                            // Load/import close the manager (state swaps); save/export
                            // are quick fire-and-forget — close in all cases.
                            this.close_modal_from(emitter.entity_id(), cx);
                        }
                    }
                },
            )
            .detach();
            self.open_modal(manager, cx);
        }
    }

    // ========================================================================
    // Profile manager (switch / create / delete)
    // ========================================================================

    /// Toggle profile manager overlay.
    pub fn toggle_profile_manager(&mut self, cx: &mut Context<Self>) {
        if self.is_modal::<ProfileManager>() {
            self.close_modal(cx);
        } else {
            let manager = cx.new(ProfileManager::new);
            cx.subscribe(
                &manager,
                |this, emitter, event: &ProfileManagerEvent, cx| match event {
                    ProfileManagerEvent::Close => {
                        this.close_modal_from(emitter.entity_id(), cx);
                    }
                    ProfileManagerEvent::SwitchProfile(id) => {
                        cx.emit(OverlayManagerEvent::SwitchProfile(id.clone()));
                        this.close_modal_from(emitter.entity_id(), cx);
                    }
                },
            )
            .detach();
            self.open_modal(manager, cx);
        }
    }

    // ========================================================================
    // Shell selector (parametric)
    // ========================================================================

    /// Show shell selector overlay for a terminal.
    pub fn show_shell_selector(
        &mut self,
        current_shell: ShellType,
        project_id: String,
        terminal_id: String,
        cx: &mut Context<Self>,
    ) {
        let context = Some((project_id.clone(), terminal_id.clone()));
        let entity = cx.new(|cx| ShellSelectorOverlay::new(current_shell, context, cx));
        cx.subscribe(
            &entity,
            move |this, emitter, event: &ShellSelectorOverlayEvent, cx| match event {
                ShellSelectorOverlayEvent::Close => {
                    this.close_modal_from(emitter.entity_id(), cx);
                }
                ShellSelectorOverlayEvent::ShellSelected {
                    shell_type,
                    context,
                } => {
                    if let Some((project_id, terminal_id)) = context {
                        cx.emit(OverlayManagerEvent::ShellSelected {
                            shell_type: shell_type.clone(),
                            project_id: project_id.clone(),
                            terminal_id: terminal_id.clone(),
                        });
                    }
                    this.close_modal_from(emitter.entity_id(), cx);
                }
            },
        )
        .detach();
        self.open_modal(entity, cx);
    }

    // ========================================================================
    // Worktree dialog (parametric)
    // ========================================================================

    /// Show worktree dialog for a project.
    pub fn show_worktree_dialog(
        &mut self,
        project_id: String,
        params: (okena_transport::remote_action::RemoteActionClient, String),
        cx: &mut Context<Self>,
    ) {
        let (client, daemon_project_id) = params;
        let dialog = cx.new(|cx| WorktreeDialog::new(client, daemon_project_id, project_id, cx));
        cx.subscribe(
            &dialog,
            |this, emitter, event: &WorktreeDialogEvent, cx| match event {
                WorktreeDialogEvent::Close => {
                    this.close_modal_from(emitter.entity_id(), cx);
                }
                WorktreeDialogEvent::RequestCreate {
                    project_id,
                    branch,
                    create_branch,
                } => {
                    cx.emit(OverlayManagerEvent::WorktreeCreateRequested {
                        project_id: project_id.clone(),
                        branch: branch.clone(),
                        create_branch: *create_branch,
                    });
                    this.close_modal_from(emitter.entity_id(), cx);
                }
            },
        )
        .detach();
        self.open_modal(dialog, cx);
    }

    // ========================================================================
    // Close worktree dialog (parametric)
    // ========================================================================

    /// Show close worktree confirmation dialog.
    pub fn show_close_worktree_dialog(
        &mut self,
        project_id: String,
        params: (okena_transport::remote_action::RemoteActionClient, String),
        cx: &mut Context<Self>,
    ) {
        let (client, daemon_id) = params;
        let workspace = self.workspace.clone();
        let focus_manager = self.focus_manager.clone();
        let app_settings = crate::settings::settings(cx);
        let entity = cx.new(|cx| {
            CloseWorktreeDialog::new(
                client,
                daemon_id,
                workspace,
                focus_manager,
                project_id,
                app_settings.worktree,
                app_settings.hooks,
                cx,
            )
        });
        cx.subscribe(
            &entity,
            |this, emitter, event: &CloseWorktreeDialogEvent, cx| match event {
                CloseWorktreeDialogEvent::Closed => {
                    this.close_modal_from(emitter.entity_id(), cx);
                }
            },
        )
        .detach();
        self.open_modal(entity, cx);
    }

    // ========================================================================
    // Rename directory dialog (parametric)
    // ========================================================================

    /// Show rename directory dialog for a project.
    pub fn show_rename_directory_dialog(
        &mut self,
        project_id: String,
        project_path: String,
        cx: &mut Context<Self>,
    ) {
        let entity = cx.new(|cx| RenameDirectoryDialog::new(project_id, project_path, cx));
        cx.subscribe(
            &entity,
            |this, emitter, event: &RenameDirectoryDialogEvent, cx| {
                if let RenameDirectoryDialogEvent::Confirmed {
                    project_id,
                    new_name,
                } = event
                {
                    cx.emit(OverlayManagerEvent::RenameDirectoryConfirmed {
                        project_id: project_id.clone(),
                        new_name: new_name.clone(),
                    });
                }
                if event.is_close() {
                    this.close_modal_from(emitter.entity_id(), cx);
                }
            },
        )
        .detach();
        self.open_modal(entity, cx);
    }

    // ========================================================================
    // Change path dialog (parametric)
    // ========================================================================

    /// Show the change-folder-path dialog for a project.
    pub fn show_change_path_dialog(
        &mut self,
        project_id: String,
        project_path: String,
        shares_local_filesystem: bool,
        cx: &mut Context<Self>,
    ) {
        let entity = cx
            .new(|cx| ChangePathDialog::new(project_id, project_path, shares_local_filesystem, cx));
        cx.subscribe(
            &entity,
            |this, emitter, event: &ChangePathDialogEvent, cx| {
                if let ChangePathDialogEvent::Confirmed {
                    project_id,
                    new_path,
                } = event
                {
                    cx.emit(OverlayManagerEvent::ChangeProjectPathConfirmed {
                        project_id: project_id.clone(),
                        new_path: new_path.clone(),
                    });
                }
                if event.is_close() {
                    this.close_modal_from(emitter.entity_id(), cx);
                }
            },
        )
        .detach();
        self.open_modal(entity, cx);
    }

    // ========================================================================
    // Context menu (parametric - remains as separate OverlaySlot)
    // ========================================================================

    /// Show context menu for a project.
    pub fn show_context_menu(&mut self, request: ContextMenuRequest, cx: &mut Context<Self>) {
        self.close_modal(cx);
        self.close_all_context_menus(cx);

        let workspace = self.workspace.clone();
        let window_id = self.window_id;
        let menu = cx.new(|cx| ContextMenu::new(window_id, workspace.clone(), request, cx));

        cx.subscribe(&menu, |this, _, event: &ContextMenuEvent, cx| {
            match event {
                ContextMenuEvent::Close => {
                    this.hide_context_menu(cx);
                }
                ContextMenuEvent::AddTerminal { project_id } => {
                    this.hide_context_menu(cx);
                    cx.emit(OverlayManagerEvent::AddTerminal {
                        project_id: project_id.clone(),
                    });
                }
                ContextMenuEvent::CreateWorktree { project_id } => {
                    this.hide_context_menu(cx);
                    cx.emit(OverlayManagerEvent::CreateWorktree {
                        project_id: project_id.clone(),
                    });
                }
                ContextMenuEvent::ToggleStatusLanes { project_id } => {
                    this.hide_context_menu(cx);
                    let window_id = this.window_id;
                    let project_id = project_id.clone();
                    this.workspace.update(cx, |ws, cx| {
                        ws.toggle_status_lanes(window_id, &project_id, cx)
                    });
                }
                ContextMenuEvent::SetStatus { project_id, status } => {
                    this.hide_context_menu(cx);
                    this.emit_project_action(
                        project_id,
                        ActionRequest::SetProjectStatus {
                            project_id: project_id.clone(),
                            status: status.clone(),
                        },
                        cx,
                    );
                }
                ContextMenuEvent::RenameProject {
                    project_id,
                    project_name,
                } => {
                    this.hide_context_menu(cx);
                    cx.emit(OverlayManagerEvent::RenameProject {
                        project_id: project_id.clone(),
                        project_name: project_name.clone(),
                    });
                }
                ContextMenuEvent::RenameDirectory {
                    project_id,
                    project_path,
                } => {
                    this.hide_context_menu(cx);
                    cx.emit(OverlayManagerEvent::RenameDirectory {
                        project_id: project_id.clone(),
                        project_path: project_path.clone(),
                    });
                }
                ContextMenuEvent::ChangeProjectPath {
                    project_id,
                    project_path,
                    shares_local_filesystem,
                } => {
                    this.hide_context_menu(cx);
                    cx.emit(OverlayManagerEvent::ChangeProjectPath {
                        project_id: project_id.clone(),
                        project_path: project_path.clone(),
                        shares_local_filesystem: *shares_local_filesystem,
                    });
                }
                ContextMenuEvent::CloseWorktree { project_id } => {
                    this.hide_context_menu(cx);
                    cx.emit(OverlayManagerEvent::CloseWorktree {
                        project_id: project_id.clone(),
                    });
                }
                ContextMenuEvent::DeleteProject { project_id } => {
                    this.hide_context_menu(cx);
                    cx.emit(OverlayManagerEvent::DeleteProject {
                        project_id: project_id.clone(),
                    });
                }
                ContextMenuEvent::ToggleProjectPinned { project_id } => {
                    this.hide_context_menu(cx);
                    cx.emit(OverlayManagerEvent::ToggleProjectPinned {
                        project_id: project_id.clone(),
                    });
                }
                ContextMenuEvent::ConfigureHooks { project_id } => {
                    this.hide_context_menu(cx);
                    cx.emit(OverlayManagerEvent::ConfigureHooks {
                        project_id: project_id.clone(),
                    });
                }
                ContextMenuEvent::QuickCreateWorktree { project_id } => {
                    this.hide_context_menu(cx);
                    cx.emit(OverlayManagerEvent::QuickCreateWorktree {
                        project_id: project_id.clone(),
                    });
                }
                ContextMenuEvent::ManageWorktrees {
                    project_id,
                    position,
                } => {
                    this.hide_context_menu(cx);
                    cx.emit(OverlayManagerEvent::ManageWorktrees {
                        project_id: project_id.clone(),
                        position: *position,
                    });
                }
                ContextMenuEvent::ReloadServices { project_id } => {
                    this.hide_context_menu(cx);
                    cx.emit(OverlayManagerEvent::ReloadServices {
                        project_id: project_id.clone(),
                    });
                }
                ContextMenuEvent::FocusParent { project_id } => {
                    this.hide_context_menu(cx);
                    cx.emit(OverlayManagerEvent::FocusParent {
                        project_id: project_id.clone(),
                    });
                }
                ContextMenuEvent::CopyPath { .. } => {
                    // Path already copied to clipboard in the handler
                    this.hide_context_menu(cx);
                }
                ContextMenuEvent::BrowseFiles { project_id } => {
                    this.hide_context_menu(cx);
                    this.request_broker.update(cx, |broker, cx| {
                        broker.push_overlay_request(
                            OverlayRequest::Project(ProjectOverlay {
                                project_id: project_id.clone(),
                                kind: ProjectOverlayKind::FileBrowser,
                            }),
                            cx,
                        );
                    });
                }
                ContextMenuEvent::ShowDiff { project_id } => {
                    this.hide_context_menu(cx);
                    this.request_broker.update(cx, |broker, cx| {
                        broker.push_overlay_request(
                            OverlayRequest::Project(ProjectOverlay {
                                project_id: project_id.clone(),
                                kind: ProjectOverlayKind::DiffViewer {
                                    file: None,
                                    mode: None,
                                    commit_message: None,
                                    commits: None,
                                    commit_index: None,
                                },
                            }),
                            cx,
                        );
                    });
                }
                ContextMenuEvent::FocusProject { project_id } => {
                    this.hide_context_menu(cx);
                    cx.emit(OverlayManagerEvent::FocusProject(project_id.clone()));
                }
                ContextMenuEvent::HideProject { project_id } => {
                    this.hide_context_menu(cx);
                    cx.emit(OverlayManagerEvent::ToggleProjectVisibility(
                        project_id.clone(),
                    ));
                }
                ContextMenuEvent::MoveToWindow { project_id, target } => {
                    this.hide_context_menu(cx);
                    cx.emit(OverlayManagerEvent::MoveProjectToWindow {
                        project_id: project_id.clone(),
                        target: *target,
                    });
                }
            }
        })
        .detach();

        self.context_menu.set(menu);
        cx.notify();
    }

    /// Hide context menu.
    pub fn hide_context_menu(&mut self, cx: &mut Context<Self>) {
        self.context_menu.close();
        cx.notify();
    }

    /// Show folder context menu.
    pub fn show_folder_context_menu(
        &mut self,
        request: FolderContextMenuRequest,
        cx: &mut Context<Self>,
    ) {
        self.close_modal(cx);
        self.close_all_context_menus(cx);

        let workspace = self.workspace.clone();
        let window_id = self.window_id;
        let menu = cx.new(|cx| FolderContextMenu::new(window_id, workspace.clone(), request, cx));

        cx.subscribe(
            &menu,
            |this, _, event: &FolderContextMenuEvent, cx| match event {
                FolderContextMenuEvent::Close => {
                    this.hide_folder_context_menu(cx);
                }
                FolderContextMenuEvent::RenameFolder {
                    folder_id,
                    folder_name,
                } => {
                    this.hide_folder_context_menu(cx);
                    this.request_broker.update(cx, |broker, cx| {
                        broker.push_sidebar_request(
                            SidebarRequest::RenameFolder {
                                folder_id: folder_id.clone(),
                                folder_name: folder_name.clone(),
                            },
                            cx,
                        );
                    });
                }
                FolderContextMenuEvent::DeleteFolder { folder_id } => {
                    this.hide_folder_context_menu(cx);
                    cx.emit(OverlayManagerEvent::DeleteFolder {
                        folder_id: folder_id.clone(),
                    });
                }
                FolderContextMenuEvent::FilterToFolder { folder_id } => {
                    this.hide_folder_context_menu(cx);
                    let window_id = this.window_id;
                    let workspace = this.workspace.clone();
                    let fid = folder_id.clone();
                    this.focus_manager.update(cx, |fm, cx| {
                        workspace.update(cx, |ws, cx| {
                            ws.toggle_folder_focus(fm, window_id, &fid, cx);
                        });
                        cx.notify();
                    });
                }
            },
        )
        .detach();

        self.folder_context_menu.set(menu);
        cx.notify();
    }

    /// Hide folder context menu.
    pub fn hide_folder_context_menu(&mut self, cx: &mut Context<Self>) {
        self.folder_context_menu.close();
        cx.notify();
    }

    // ========================================================================
    // Remote connection context menu (positioned popup)
    // ========================================================================

    /// Check if remote context menu is open.
    pub fn has_remote_context_menu(&self) -> bool {
        self.remote_context_menu.is_open()
    }

    /// Show remote connection context menu.
    pub fn show_remote_context_menu(
        &mut self,
        connection_id: String,
        connection_name: String,
        is_pairing: bool,
        tls: bool,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.close_modal(cx);
        self.close_all_context_menus(cx);

        let conn_name = connection_name.clone();
        let menu = cx.new(|cx| {
            RemoteContextMenu::new(
                connection_id,
                connection_name,
                is_pairing,
                tls,
                position,
                cx,
            )
        });

        cx.subscribe(
            &menu,
            move |this, _, event: &RemoteContextMenuEvent, cx| match event {
                RemoteContextMenuEvent::Close => {
                    this.hide_remote_context_menu(cx);
                }
                RemoteContextMenuEvent::Reconnect { connection_id } => {
                    this.hide_remote_context_menu(cx);
                    cx.emit(OverlayManagerEvent::RemoteReconnect {
                        connection_id: connection_id.clone(),
                    });
                }
                RemoteContextMenuEvent::Pair { connection_id } => {
                    this.hide_remote_context_menu(cx);
                    cx.emit(OverlayManagerEvent::RemotePair {
                        connection_id: connection_id.clone(),
                        connection_name: conn_name.clone(),
                    });
                }
                RemoteContextMenuEvent::UpgradeToTls { connection_id } => {
                    this.hide_remote_context_menu(cx);
                    cx.emit(OverlayManagerEvent::RemoteUpgradeToTls {
                        connection_id: connection_id.clone(),
                        connection_name: conn_name.clone(),
                    });
                }
                RemoteContextMenuEvent::RemoveConnection { connection_id } => {
                    this.hide_remote_context_menu(cx);
                    cx.emit(OverlayManagerEvent::RemoteRemoveConnection {
                        connection_id: connection_id.clone(),
                    });
                }
            },
        )
        .detach();

        self.remote_context_menu.set(menu);
        cx.notify();
    }

    /// Hide remote context menu.
    pub fn hide_remote_context_menu(&mut self, cx: &mut Context<Self>) {
        self.remote_context_menu.close();
        cx.notify();
    }

    /// Get remote context menu entity for rendering.
    pub fn render_remote_context_menu(&self) -> Option<Entity<RemoteContextMenu>> {
        self.remote_context_menu.render()
    }

    // ========================================================================
    // Terminal menu (positioned popup)
    // ========================================================================

    /// Show the adaptive terminal menu for either a content or header invocation.
    #[allow(clippy::too_many_arguments)]
    pub fn show_terminal_menu(
        &mut self,
        terminal_id: String,
        project_id: String,
        layout_path: Vec<usize>,
        position: Point<Pixels>,
        current_name: String,
        current_shell: ShellType,
        can_export_buffer: bool,
        has_bell: bool,
        invocation: TerminalMenuInvocation,
        cx: &mut Context<Self>,
    ) {
        self.close_modal(cx);
        self.close_all_context_menus(cx);

        let is_start_page = self.workspace.read(cx).project(&project_id)
            .and_then(|project| project.layout.as_ref())
            .and_then(|layout| layout.get_at_path(&layout_path))
            .is_some_and(|node| matches!(node,
                okena_workspace::state::LayoutNode::Terminal { start_page: Some(page), .. } if page.id == terminal_id
            ));

        let current_name = if is_start_page {
            "Start Page".to_owned()
        } else {
            current_name
        };
        let menu = cx.new(|cx| {
            TerminalMenu::new(
                terminal_id,
                project_id,
                layout_path,
                position,
                current_name,
                current_shell,
                can_export_buffer,
                has_bell,
                is_start_page,
                invocation,
                cx,
            )
        });

        cx.subscribe(&menu, |this, _, event: &TerminalMenuEvent, cx| {
            this.handle_terminal_menu_event(event, cx);
        })
        .detach();

        self.terminal_menu.set(menu);
        cx.notify();
    }

    fn handle_terminal_menu_event(&mut self, event: &TerminalMenuEvent, cx: &mut Context<Self>) {
        // Every entry dismisses the menu; only the follow-up differs.
        self.hide_terminal_menu(cx);
        match event {
            TerminalMenuEvent::Close => {}
            TerminalMenuEvent::Copy { terminal_id } => {
                cx.emit(OverlayManagerEvent::TerminalCopy {
                    terminal_id: terminal_id.clone(),
                });
            }
            TerminalMenuEvent::AnnotateSelection {
                terminal_id,
                position,
            } => {
                cx.emit(OverlayManagerEvent::TerminalAnnotate {
                    terminal_id: terminal_id.clone(),
                    position: *position,
                });
            }
            TerminalMenuEvent::Paste { terminal_id } => {
                cx.emit(OverlayManagerEvent::TerminalPaste {
                    terminal_id: terminal_id.clone(),
                });
            }
            TerminalMenuEvent::Clear { terminal_id } => {
                cx.emit(OverlayManagerEvent::TerminalClear {
                    terminal_id: terminal_id.clone(),
                });
            }
            TerminalMenuEvent::SelectAll { terminal_id } => {
                cx.emit(OverlayManagerEvent::TerminalSelectAll {
                    terminal_id: terminal_id.clone(),
                });
            }
            TerminalMenuEvent::ToggleUnread { terminal_id } => {
                cx.emit(OverlayManagerEvent::TerminalToggleUnread {
                    terminal_id: terminal_id.clone(),
                });
            }
            TerminalMenuEvent::RenameTerminal {
                project_id,
                terminal_id,
                current_name,
            } => {
                self.show_rename_terminal_dialog(
                    project_id.clone(),
                    terminal_id.clone(),
                    current_name.clone(),
                    cx,
                );
            }
            TerminalMenuEvent::ChangeShell {
                project_id,
                terminal_id,
                current_shell,
            } => {
                self.show_shell_selector(
                    current_shell.clone(),
                    project_id.clone(),
                    terminal_id.clone(),
                    cx,
                );
            }
            TerminalMenuEvent::AddTab {
                project_id,
                layout_path,
            } => {
                cx.emit(OverlayManagerEvent::TerminalAddTab {
                    project_id: project_id.clone(),
                    layout_path: layout_path.clone(),
                });
            }
            TerminalMenuEvent::Split {
                project_id,
                layout_path,
                direction,
            } => {
                self.emit_project_action(
                    project_id,
                    ActionRequest::SplitTerminal {
                        start_page: false,
                        project_id: project_id.clone(),
                        path: layout_path.clone(),
                        direction: *direction,
                        // The terminal menu splits with the project's default
                        // shell; choosing an agent is the tab bar's right-click.
                        shell_type: None,
                    },
                    cx,
                );
            }
            TerminalMenuEvent::ZoomTerminal {
                project_id,
                terminal_id,
            } => {
                self.emit_project_action(
                    project_id,
                    ActionRequest::SetFullscreen {
                        project_id: project_id.clone(),
                        terminal_id: Some(terminal_id.clone()),
                        window: None,
                    },
                    cx,
                );
            }
            TerminalMenuEvent::MinimizeTerminal {
                project_id,
                terminal_id,
            } => {
                self.emit_project_action(
                    project_id,
                    ActionRequest::ToggleMinimized {
                        project_id: project_id.clone(),
                        terminal_id: terminal_id.clone(),
                    },
                    cx,
                );
            }
            TerminalMenuEvent::MoveTerminal {
                project_id,
                terminal_id,
                layout_path,
                current_name,
            } => {
                cx.emit(OverlayManagerEvent::TerminalMove {
                    project_id: project_id.clone(),
                    terminal_id: terminal_id.clone(),
                    layout_path: layout_path.clone(),
                    current_name: current_name.clone(),
                });
            }
            TerminalMenuEvent::ExportBuffer {
                project_id,
                terminal_id,
            } => {
                cx.emit(OverlayManagerEvent::TerminalExportBuffer {
                    project_id: project_id.clone(),
                    terminal_id: terminal_id.clone(),
                });
            }
            TerminalMenuEvent::Detach {
                project_id,
                layout_path,
            } => {
                cx.emit(OverlayManagerEvent::TerminalDetach {
                    project_id: project_id.clone(),
                    layout_path: layout_path.clone(),
                });
            }
            TerminalMenuEvent::CloseTerminal {
                project_id,
                terminal_id,
            } => {
                self.emit_project_action(
                    project_id,
                    ActionRequest::CloseTerminal {
                        project_id: project_id.clone(),
                        terminal_id: terminal_id.clone(),
                    },
                    cx,
                );
            }
            TerminalMenuEvent::OpenLink { url } => {
                crate::views::layout::terminal_pane::url_detector::UrlDetector::open_url(url);
            }
            TerminalMenuEvent::CopyLink { url } => {
                cx.write_to_clipboard(ClipboardItem::new_string(url.clone()));
            }
        }
    }

    /// Forward a menu entry that is just a project-scoped `ActionRequest`.
    fn emit_project_action(
        &self,
        project_id: &str,
        request: ActionRequest,
        cx: &mut Context<Self>,
    ) {
        cx.emit(OverlayManagerEvent::ProjectAction {
            project_id: project_id.to_string(),
            request,
        });
    }

    pub fn hide_terminal_menu(&mut self, cx: &mut Context<Self>) {
        self.terminal_menu.close();
        cx.notify();
    }

    pub fn render_terminal_menu(&self) -> Option<Entity<TerminalMenu>> {
        self.terminal_menu.render()
    }
    /// Show a rename dialog that remains reachable when the terminal header is hidden.
    pub fn show_rename_terminal_dialog(
        &mut self,
        project_id: String,
        terminal_id: String,
        current_name: String,
        cx: &mut Context<Self>,
    ) {
        let entity =
            cx.new(|cx| RenameTerminalDialog::new(project_id, terminal_id, current_name, cx));
        cx.subscribe(
            &entity,
            |this, emitter, event: &RenameTerminalDialogEvent, cx| {
                if let RenameTerminalDialogEvent::Confirmed {
                    project_id,
                    terminal_id,
                    new_name,
                } = event
                {
                    cx.emit(OverlayManagerEvent::ProjectAction {
                        project_id: project_id.clone(),
                        request: ActionRequest::RenameTerminal {
                            project_id: project_id.clone(),
                            terminal_id: terminal_id.clone(),
                            name: new_name.clone(),
                        },
                    });
                }
                if event.is_close() {
                    this.close_modal_from(emitter.entity_id(), cx);
                }
            },
        )
        .detach();
        self.open_modal(entity, cx);
    }

    // ========================================================================
    // Send composer (positioned popup)
    // ========================================================================

    /// Open the annotate-and-send composer over `quoted`, a snapshot of the
    /// terminal's selection taken by the caller (only it can reach the PTY).
    pub fn show_send_composer(
        &mut self,
        terminal_id: String,
        quoted: String,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.close_all_context_menus(cx);

        // Enter modal focus context, or the terminal pane grabs focus back on
        // its next render (see terminal_pane::render) — which for a streaming
        // agent is the next frame, mid-sentence.
        let workspace = self.workspace.clone();
        self.focus_manager.update(cx, |fm, cx| {
            workspace.update(cx, |ws, cx| ws.clear_focused_terminal(fm, cx));
            cx.notify();
        });

        let composer = cx.new(|cx| SendComposer::new(terminal_id, quoted, position, cx));

        cx.subscribe(&composer, |this, _, event: &SendComposerEvent, cx| {
            match event {
                SendComposerEvent::Close => this.hide_send_composer(cx),
                SendComposerEvent::Send {
                    terminal_id,
                    quoted,
                    note,
                } => {
                    let payload = okena_core::send_payload::SendPayload::output(
                        okena_core::send_payload::OutputBlock {
                            text: quoted.clone(),
                            // Source and target are the same pane — naming it
                            // back to itself would only be noise.
                            source_label: None,
                        },
                    )
                    .with_note(note.clone());
                    let terminal_id = terminal_id.clone();
                    this.request_broker.update(cx, |broker, cx| {
                        broker.push_send_to_terminal_targeted(payload, terminal_id, cx);
                    });
                    this.hide_send_composer(cx);
                }
            }
        })
        .detach();

        self.send_composer.set(composer);
        cx.notify();
    }

    /// Hide the send composer, handing focus back to the terminal so the user
    /// can review the pasted prompt and hit Enter.
    pub fn hide_send_composer(&mut self, cx: &mut Context<Self>) {
        if !self.send_composer.is_open() {
            return;
        }
        self.send_composer.close();
        let workspace = self.workspace.clone();
        self.focus_manager.update(cx, |fm, cx| {
            workspace.update(cx, |ws, cx| ws.restore_focused_terminal(fm, cx));
            cx.notify();
        });
        cx.notify();
    }

    /// Get send composer entity for rendering.
    pub fn render_send_composer(&self) -> Option<Entity<SendComposer>> {
        self.send_composer.render()
    }

    // ========================================================================
    // Tab context menu (positioned popup)
    // ========================================================================

    /// Show tab context menu.
    pub fn show_tab_context_menu(
        &mut self,
        tab_index: usize,
        num_tabs: usize,
        project_id: String,
        layout_path: Vec<usize>,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.close_modal(cx);
        self.close_all_context_menus(cx);

        let menu = cx.new(|cx| {
            TabContextMenu::new(tab_index, num_tabs, project_id, layout_path, position, cx)
        });

        cx.subscribe(
            &menu,
            |this, _, event: &TabContextMenuEvent, cx| match event {
                TabContextMenuEvent::Close => {
                    this.hide_tab_context_menu(cx);
                }
                TabContextMenuEvent::CloseTab {
                    project_id,
                    layout_path,
                    tab_index,
                } => {
                    this.hide_tab_context_menu(cx);
                    cx.emit(OverlayManagerEvent::TabClose {
                        project_id: project_id.clone(),
                        layout_path: layout_path.clone(),
                        tab_index: *tab_index,
                    });
                }
                TabContextMenuEvent::CloseOtherTabs {
                    project_id,
                    layout_path,
                    tab_index,
                } => {
                    this.hide_tab_context_menu(cx);
                    cx.emit(OverlayManagerEvent::TabCloseOthers {
                        project_id: project_id.clone(),
                        layout_path: layout_path.clone(),
                        tab_index: *tab_index,
                    });
                }
                TabContextMenuEvent::CloseTabsToRight {
                    project_id,
                    layout_path,
                    tab_index,
                } => {
                    this.hide_tab_context_menu(cx);
                    cx.emit(OverlayManagerEvent::TabCloseToRight {
                        project_id: project_id.clone(),
                        layout_path: layout_path.clone(),
                        tab_index: *tab_index,
                    });
                }
            },
        )
        .detach();

        self.tab_context_menu.set(menu);
        cx.notify();
    }

    /// Hide tab context menu.
    pub fn hide_tab_context_menu(&mut self, cx: &mut Context<Self>) {
        self.tab_context_menu.close();
        cx.notify();
    }

    /// Get tab context menu entity for rendering.
    pub fn render_tab_context_menu(&self) -> Option<Entity<TabContextMenu>> {
        self.tab_context_menu.render()
    }

    // ========================================================================
    // Worktree list popover (positioned popup)
    // ========================================================================

    /// Check if worktree list popover is open.
    pub fn has_worktree_list(&self) -> bool {
        self.worktree_list.is_open()
    }

    /// Show worktree list popover.
    pub fn show_worktree_list(
        &mut self,
        project_id: String,
        position: Point<Pixels>,
        params: (okena_transport::remote_action::RemoteActionClient, String),
        cx: &mut Context<Self>,
    ) {
        self.close_all_context_menus(cx);

        let (client, daemon_id) = params;
        let workspace = self.workspace.clone();
        let popover = cx.new(|cx| {
            WorktreeListPopover::new(client, daemon_id, workspace, project_id, position, cx)
        });

        cx.subscribe(
            &popover,
            |this, _, event: &WorktreeListPopoverEvent, cx| match event {
                WorktreeListPopoverEvent::Close => {
                    this.hide_worktree_list(cx);
                }
                WorktreeListPopoverEvent::DeleteProject { project_id } => {
                    this.hide_worktree_list(cx);
                    cx.emit(OverlayManagerEvent::DeleteProject {
                        project_id: project_id.clone(),
                    });
                }
                WorktreeListPopoverEvent::AddDiscoveredWorktree {
                    parent_project_id,
                    worktree_path,
                    branch,
                } => {
                    this.hide_worktree_list(cx);
                    cx.emit(OverlayManagerEvent::AddDiscoveredWorktree {
                        parent_project_id: parent_project_id.clone(),
                        worktree_path: worktree_path.clone(),
                        branch: branch.clone(),
                    });
                }
            },
        )
        .detach();

        self.worktree_list.set(popover);
        cx.notify();
    }

    /// Hide worktree list popover.
    pub fn hide_worktree_list(&mut self, cx: &mut Context<Self>) {
        self.worktree_list.close();
        cx.notify();
    }

    /// Get worktree list popover entity for rendering.
    pub fn render_worktree_list(&self) -> Option<Entity<WorktreeListPopover>> {
        self.worktree_list.render()
    }

    // ========================================================================
    // Color picker popover (positioned popup)
    // ========================================================================

    /// Check if color picker popover is open.
    pub fn has_color_picker(&self) -> bool {
        self.color_picker.is_open()
    }

    /// Show color picker popover.
    pub fn show_color_picker(
        &mut self,
        target: ColorPickerTarget,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        self.close_all_context_menus(cx);

        let workspace = self.workspace.clone();
        let popover = cx.new(|cx| ColorPickerPopover::new(workspace, target, position, cx));

        cx.subscribe(&popover, |this, _, event: &ColorPickerPopoverEvent, cx| {
            match event {
                ColorPickerPopoverEvent::Close => {
                    this.hide_color_picker(cx);
                }
                ColorPickerPopoverEvent::ProjectColorChanged { project_id, color } => {
                    // Emit for sidebar to handle remote sync
                    cx.emit(OverlayManagerEvent::ProjectColorChanged {
                        project_id: project_id.clone(),
                        color: *color,
                    });
                }
                ColorPickerPopoverEvent::WorktreeColorReset { project_id } => {
                    cx.emit(OverlayManagerEvent::WorktreeColorReset {
                        project_id: project_id.clone(),
                    });
                }
                ColorPickerPopoverEvent::FolderColorChanged { folder_id, color } => {
                    cx.emit(OverlayManagerEvent::FolderColorChanged {
                        folder_id: folder_id.clone(),
                        color: *color,
                    });
                }
            }
        })
        .detach();

        self.color_picker.set(popover);
        cx.notify();
    }

    // ========================================================================
    // Status picker popover (positioned popup)
    // ========================================================================

    pub fn has_status_picker(&self) -> bool {
        self.status_picker.is_open()
    }

    /// Show the status picker for a project under its column header pill.
    /// The Start a test environment dialog of an agent session.
    pub fn show_test_env_dialog(
        &mut self,
        client: okena_transport::remote_action::RemoteActionClient,
        project_id: String,
        cx: &mut Context<Self>,
    ) {
        use crate::views::agent_session::{TestEnvDialog, TestEnvDialogEvent};
        let workspace = self.workspace.clone();
        let entity = cx.new(|cx| TestEnvDialog::new(client, &workspace, project_id, cx));
        cx.subscribe(&entity, |this, emitter, event: &TestEnvDialogEvent, cx| {
            this.close_modal_from(emitter.entity_id(), cx);
            if let TestEnvDialogEvent::OpenProject(project_id) = event {
                crate::views::components::project_nav::focus_project(
                    &this.workspace,
                    &this.focus_manager,
                    this.window_id,
                    project_id,
                    cx,
                );
            }
        })
        .detach();
        self.open_modal(entity, cx);
    }

    pub fn show_status_picker(
        &mut self,
        project_id: String,
        position: Point<Pixels>,
        cx: &mut Context<Self>,
    ) {
        use okena_views_sidebar::{StatusPickerEvent, StatusPickerPopover};
        self.close_all_context_menus(cx);
        let workspace = self.workspace.clone();
        let popover = cx.new(|cx| StatusPickerPopover::new(workspace, project_id, position, cx));
        cx.subscribe(
            &popover,
            |this, _, event: &StatusPickerEvent, cx| match event {
                StatusPickerEvent::Close => this.hide_status_picker(cx),
                StatusPickerEvent::StatusChanged { project_id, status } => this
                    .emit_project_action(
                        project_id,
                        ActionRequest::SetProjectStatus {
                            project_id: project_id.clone(),
                            status: status.clone(),
                        },
                        cx,
                    ),
                StatusPickerEvent::EditColumns => cx.emit(OverlayManagerEvent::EditStatusColumns),
            },
        )
        .detach();
        self.status_picker.set(popover);
        cx.notify();
    }

    pub fn hide_status_picker(&mut self, cx: &mut Context<Self>) {
        self.status_picker.close();
        cx.notify();
    }

    pub fn render_status_picker(&self) -> Option<Entity<okena_views_sidebar::StatusPickerPopover>> {
        self.status_picker.render()
    }

    /// Hide color picker popover.
    pub fn hide_color_picker(&mut self, cx: &mut Context<Self>) {
        self.color_picker.close();
        cx.notify();
    }

    /// Get color picker popover entity for rendering.
    pub fn render_color_picker(&self) -> Option<Entity<ColorPickerPopover>> {
        self.color_picker.render()
    }

    // ========================================================================
    // File search (parametric)
    // ========================================================================

    /// Toggle the switcher: the agents and projects of the active space, and
    /// nothing else.
    pub fn toggle_quick_switcher(&mut self, cx: &mut Context<Self>) {
        if self.is_modal::<FileSearchDialog>() {
            self.close_modal(cx);
            return;
        }
        let targets = crate::views::agent_jump::switch_targets(self.workspace.read(cx));
        let dialog = cx.new(|cx| FileSearchDialog::switcher(targets, cx));
        cx.subscribe(
            &dialog,
            |this, emitter, event: &FileSearchDialogEvent, cx| match event {
                FileSearchDialogEvent::Close => this.close_modal_from(emitter.entity_id(), cx),
                FileSearchDialogEvent::JumpSelected(project_id) => {
                    let project_id = project_id.clone();
                    this.close_modal_from(emitter.entity_id(), cx);
                    // A harness view over the grid would hide where this went.
                    okena_workspace::harness_state::set_active_harness(this.window_id, None, cx);
                    cx.emit(OverlayManagerEvent::FocusProject(project_id));
                }
                // The switcher lists no files and has no file filters.
                FileSearchDialogEvent::FileSelected(_)
                | FileSearchDialogEvent::FiltersChanged { .. } => {}
            },
        )
        .detach();
        self.open_modal(dialog, cx);
    }

    /// Toggle file search dialog for a project.
    pub fn toggle_file_search(&mut self, context: ProjectInspectorContext, cx: &mut Context<Self>) {
        if self.is_modal::<FileSearchDialog>() {
            self.close_modal(cx);
        } else {
            self.show_file_search(context, cx);
        }
    }

    /// Show file search dialog for a project.
    pub fn show_file_search(&mut self, context: ProjectInspectorContext, cx: &mut Context<Self>) {
        let context_for_viewer = context.clone();
        let settings = crate::settings::settings(cx).file_finder.clone();
        // The finder also lists the agent sessions, so a query can land on one.
        let agents = crate::views::agent_jump::agent_jump_targets(self.workspace.read(cx));
        let dialog = cx.new(|cx| {
            FileSearchDialog::new(context.file_scope.project_fs, settings.show_ignored, cx)
                .with_jump_targets(agents, cx)
        });

        cx.subscribe(
            &dialog,
            move |this, emitter, event: &FileSearchDialogEvent, cx| match event {
                FileSearchDialogEvent::Close => {
                    this.close_modal_from(emitter.entity_id(), cx);
                }
                FileSearchDialogEvent::FileSelected(relative_path) => {
                    let relative_path = relative_path.clone();
                    this.close_modal_from(emitter.entity_id(), cx);
                    this.show_file_viewer(context_for_viewer.clone(), relative_path, cx);
                }
                FileSearchDialogEvent::JumpSelected(project_id) => {
                    let project_id = project_id.clone();
                    this.close_modal_from(emitter.entity_id(), cx);
                    // A harness view over the grid would hide where this went.
                    okena_workspace::harness_state::set_active_harness(this.window_id, None, cx);
                    cx.emit(OverlayManagerEvent::FocusProject(project_id));
                }
                FileSearchDialogEvent::FiltersChanged { show_ignored } => {
                    let show_ignored = *show_ignored;
                    crate::settings::settings_entity(cx).update(cx, |state, cx| {
                        state.set_file_finder_show_ignored(show_ignored, cx);
                    });
                }
            },
        )
        .detach();

        self.open_modal(dialog, cx);
    }

    // ========================================================================
    // Content search (Find in Files)
    // ========================================================================

    /// Toggle content search dialog for a project.
    pub fn toggle_content_search(
        &mut self,
        context: ProjectInspectorContext,
        is_dark: bool,
        cx: &mut Context<Self>,
    ) {
        if self.is_modal::<ContentSearchDialog>() {
            self.close_modal(cx);
        } else {
            self.show_content_search(context, is_dark, cx);
        }
    }

    /// Show content search dialog for a project.
    pub fn show_content_search(
        &mut self,
        context: ProjectInspectorContext,
        is_dark: bool,
        cx: &mut Context<Self>,
    ) {
        let context_for_viewer = context.clone();
        let dialog =
            cx.new(|cx| ContentSearchDialog::new(context.file_scope.project_fs, is_dark, cx));

        cx.subscribe(
            &dialog,
            move |this, emitter, event: &ContentSearchDialogEvent, cx| match event {
                ContentSearchDialogEvent::Close => {
                    this.close_modal_from(emitter.entity_id(), cx);
                }
                ContentSearchDialogEvent::FileSelected {
                    relative_path,
                    line: _,
                } => {
                    let relative_path = relative_path.clone();
                    this.close_modal_from(emitter.entity_id(), cx);
                    this.show_file_viewer(context_for_viewer.clone(), relative_path, cx);
                }
            },
        )
        .detach();

        self.open_modal(dialog, cx);
    }

    // ========================================================================
    // File browser / viewer (parametric)
    // ========================================================================

    /// Presentation settings for a file viewer, from user settings and theme.
    fn file_viewer_config(&self, cx: &mut Context<Self>) -> FileViewerConfig {
        let settings = crate::settings::settings_entity(cx)
            .read(cx)
            .settings
            .clone();
        FileViewerConfig {
            font_size: settings.file_font_size,
            line_height: settings.file_line_height,
            font_family: settings.file_font_family.into(),
            is_dark: crate::theme::theme(cx).is_dark(),
            blame_visible: settings.blame_visible,
        }
    }

    /// Show file browser for a project (no pre-selected file).
    pub fn show_file_browser(&mut self, context: ProjectInspectorContext, cx: &mut Context<Self>) {
        let config = self.file_viewer_config(cx);
        let inspector = self.project_inspector(context.clone(), config.clone(), cx);
        inspector.update(cx, |inspector, cx| {
            inspector.show_browse(context, config, cx)
        });
        self.open_project_inspector_modal(inspector, cx);
    }

    /// Show file viewer for a file.
    pub fn show_file_viewer(
        &mut self,
        context: ProjectInspectorContext,
        relative_path: String,
        cx: &mut Context<Self>,
    ) {
        self.show_file_target(
            context,
            okena_files::file_viewer::FileTarget::working_tree(
                relative_path,
                FilePosition::default(),
            ),
            cx,
        );
    }

    pub fn show_file_viewer_at(
        &mut self,
        context: ProjectInspectorContext,
        relative_path: String,
        position: FilePosition,
        cx: &mut Context<Self>,
    ) {
        self.show_file_target(
            context,
            okena_files::file_viewer::FileTarget::working_tree(relative_path, position),
            cx,
        );
    }

    fn show_file_target(
        &mut self,
        context: ProjectInspectorContext,
        target: okena_files::file_viewer::FileTarget,
        cx: &mut Context<Self>,
    ) {
        let config = self.file_viewer_config(cx);
        let inspector = self.project_inspector(context.clone(), config.clone(), cx);
        inspector.update(cx, |inspector, cx| {
            inspector.show_file(context, config, target, cx)
        });
        self.open_project_inspector_modal(inspector, cx);
    }

    pub fn show_path_browser(
        &mut self,
        relative_path: Option<String>,
        fs: std::sync::Arc<dyn okena_files::project_fs::ProjectFs>,
        position: FilePosition,
        cx: &mut Context<Self>,
    ) {
        // A bare path has no project git wiring, so blame stays off.
        let config = FileViewerConfig {
            blame_visible: false,
            ..self.file_viewer_config(cx)
        };
        let scope = FileViewerScope::plain(fs);
        let viewer = cx.new(|cx| match relative_path {
            Some(relative_path) => FileViewer::new_at(scope, config, relative_path, position, cx),
            None => FileViewer::new_browse(scope, config, cx),
        });
        self.subscribe_file_viewer(&viewer, cx);
        self.open_file_viewer_modal(viewer, cx);
    }

    /// Drop cached project inspectors whose project is no longer present.
    pub fn prune_project_inspector_cache(
        &mut self,
        valid_keys: &std::collections::HashSet<String>,
        cx: &mut Context<Self>,
    ) {
        // GPU image assets require explicit release before the cache drops its entity.
        let evicted: Vec<Entity<ProjectInspector>> = self
            .cached_project_inspectors
            .iter()
            .filter(|(key, _)| !valid_keys.contains(*key))
            .map(|(_, inspector)| inspector.clone())
            .collect();
        self.cached_project_inspectors
            .retain(|key, _| valid_keys.contains(key));
        for inspector in evicted {
            inspector.update(cx, |inspector, cx| inspector.release_all_image_assets(cx));
        }
    }

    /// Subscribe to a plain-path FileViewer, which has no project git context.
    fn subscribe_file_viewer(&mut self, viewer: &Entity<FileViewer>, cx: &mut Context<Self>) {
        cx.subscribe(
            viewer,
            move |this, emitter, event: &FileViewerEvent, cx| match event {
                FileViewerEvent::Close | FileViewerEvent::Back => {
                    this.close_modal_from(emitter.entity_id(), cx)
                }
                FileViewerEvent::Detach => {
                    this.detach_active_modal(cx);
                }
                FileViewerEvent::OpenCommit(_) | FileViewerEvent::OpenFileDiff { .. } => {}
                FileViewerEvent::BlamePreferenceChanged(visible) => {
                    crate::settings::settings_entity(cx).update(cx, |state, cx| {
                        state.set_blame_visible(*visible, cx);
                    });
                }
                FileViewerEvent::SendToTerminal(payload) => {
                    this.request_broker.update(cx, |broker, cx| {
                        broker.push_send_to_terminal(payload.clone(), cx);
                    });
                }
                FileViewerEvent::OpenExternally { path, line, column } => {
                    cx.emit(OverlayManagerEvent::OpenFileExternally {
                        path: path.clone(),
                        line: *line,
                        column: *column,
                    });
                    // Close through the viewer's own `Close` event so a
                    // detached window closes as well as the modal.
                    if crate::settings::settings(cx).close_file_viewer_on_open_externally {
                        emitter.update(cx, |_, cx| cx.emit(FileViewerEvent::Close));
                    }
                }
            },
        )
        .detach();
    }

    /// Open a FileViewer in the modal slot, registering its detach handler.
    fn open_file_viewer_modal(&mut self, viewer: Entity<FileViewer>, cx: &mut Context<Self>) {
        self.open_modal_detachable::<FileViewer, FileViewerEvent, _>(
            viewer,
            "File Viewer",
            |_this, viewer, cx| {
                viewer.update(cx, |v, cx| v.set_detached(true, cx));
            },
            cx,
        );
    }

    // ========================================================================
    // Diff viewer (parametric)
    // ========================================================================

    /// Show diff viewer for a project, optionally selecting a specific file and
    /// diff mode.
    pub fn show_diff_viewer(
        &mut self,
        context: ProjectInspectorContext,
        select_file: Option<String>,
        mode: Option<okena_core::types::DiffMode>,
        commit_nav: CommitNavigation,
        cx: &mut Context<Self>,
    ) {
        let config = self.file_viewer_config(cx);
        let inspector = self.project_inspector(context.clone(), config.clone(), cx);
        inspector.update(cx, |inspector, cx| {
            inspector.show_diff(context, config, select_file, mode, commit_nav, cx)
        });
        self.open_project_inspector_modal(inspector, cx);
    }

    fn project_inspector(
        &mut self,
        context: ProjectInspectorContext,
        config: FileViewerConfig,
        cx: &mut Context<Self>,
    ) -> Entity<ProjectInspector> {
        let cache_key = context.file_scope.project_fs.project_id();
        if let Some(inspector) = self.cached_project_inspectors.get(&cache_key) {
            return inspector.clone();
        }
        let inspector = cx.new(|cx| ProjectInspector::new(context, config, cx));
        cx.subscribe(
            &inspector,
            |this, inspector, event: &ProjectInspectorEvent, cx| match event {
                ProjectInspectorEvent::Close
                    if this.active_project_inspector.as_ref() == Some(&inspector) =>
                {
                    this.close_modal_from(inspector.entity_id(), cx)
                }
                ProjectInspectorEvent::Detach
                    if this.active_project_inspector.as_ref() == Some(&inspector) =>
                {
                    this.detach_active_modal(cx)
                }
                ProjectInspectorEvent::Close | ProjectInspectorEvent::Detach => {}
                ProjectInspectorEvent::ScreenChanged
                    if this.active_project_inspector.as_ref() == Some(&inspector) =>
                {
                    this.active_modal = Some(inspector.read(cx).current_view());
                    cx.notify();
                }
                ProjectInspectorEvent::ScreenChanged => {}
                ProjectInspectorEvent::SendToTerminal(payload) => {
                    this.request_broker.update(cx, |broker, cx| {
                        broker.push_send_to_terminal(payload.clone(), cx);
                    });
                }
                ProjectInspectorEvent::OpenExternally { path, line, column } => {
                    cx.emit(OverlayManagerEvent::OpenFileExternally {
                        path: path.clone(),
                        line: *line,
                        column: *column,
                    });
                }
            },
        )
        .detach();
        self.cached_project_inspectors
            .insert(cache_key, inspector.clone());
        inspector
    }

    fn open_project_inspector_modal(
        &mut self,
        inspector: Entity<ProjectInspector>,
        cx: &mut Context<Self>,
    ) {
        let active_view = inspector.read(cx).current_view();
        self.open_modal_detachable_as::<ProjectInspector, ProjectInspectorEvent, _>(
            inspector.clone(),
            active_view,
            "Project Inspector",
            |this, inspector, cx| {
                this.cached_project_inspectors
                    .retain(|_, cached| cached != inspector);
                this.active_project_inspector = None;
                inspector.update(cx, |inspector, cx| inspector.set_detached(true, cx));
            },
            cx,
        );
        if self.is_modal::<ProjectInspector>() {
            self.active_project_inspector = Some(inspector);
        }
    }

    // ========================================================================
    // Remote connect dialog (parametric)
    // ========================================================================

    /// Toggle remote connect dialog overlay.
    pub fn toggle_remote_connect(
        &mut self,
        remote_manager: Entity<RemoteConnectionManager>,
        cx: &mut Context<Self>,
    ) {
        if self.is_modal::<RemoteConnectDialog>() {
            self.close_modal(cx);
        } else {
            let entity = cx.new(|cx| RemoteConnectDialog::new(remote_manager.clone(), cx));
            cx.subscribe(
                &entity,
                move |this, emitter, event: &RemoteConnectDialogEvent, cx| match event {
                    RemoteConnectDialogEvent::Close => {
                        this.close_modal_from(emitter.entity_id(), cx);
                    }
                    RemoteConnectDialogEvent::Connected { config } => {
                        cx.emit(OverlayManagerEvent::RemoteConnected {
                            config: (**config).clone(),
                        });
                        this.close_modal_from(emitter.entity_id(), cx);
                    }
                    RemoteConnectDialogEvent::JoinOverSsh => {
                        this.close_modal_from(emitter.entity_id(), cx);
                        this.toggle_machine_join(remote_manager.clone(), cx);
                    }
                },
            )
            .detach();
            self.open_modal(entity, cx);
        }
    }

    // ========================================================================
    // Add machine (over SSH)
    // ========================================================================

    /// Toggle the "Add machine" dialog: the SSH join.
    pub fn toggle_machine_join(
        &mut self,
        remote_manager: Entity<RemoteConnectionManager>,
        cx: &mut Context<Self>,
    ) {
        if self.is_modal::<MachineJoinDialog>() {
            self.close_modal(cx);
        } else {
            let entity = cx.new(|cx| MachineJoinDialog::new(remote_manager.clone(), cx));
            cx.subscribe(
                &entity,
                move |this, emitter, event: &MachineJoinDialogEvent, cx| match event {
                    MachineJoinDialogEvent::Close => {
                        this.close_modal_from(emitter.entity_id(), cx);
                    }
                    MachineJoinDialogEvent::EnterAddress => {
                        this.close_modal_from(emitter.entity_id(), cx);
                        this.toggle_remote_connect(remote_manager.clone(), cx);
                    }
                },
            )
            .detach();
            self.open_modal(entity, cx);
        }
    }

    // ========================================================================
    // Remote pair dialog (re-pair existing connection)
    // ========================================================================

    /// Show remote pair dialog for an existing connection.
    pub fn show_remote_pair_dialog(
        &mut self,
        connection_id: String,
        connection_name: String,
        cx: &mut Context<Self>,
    ) {
        let entity = cx.new(|cx| RemotePairDialog::new(connection_id, connection_name, cx));
        cx.subscribe(
            &entity,
            |this, emitter, event: &RemotePairDialogEvent, cx| match event {
                RemotePairDialogEvent::Close => {
                    this.close_modal_from(emitter.entity_id(), cx);
                }
                RemotePairDialogEvent::Pair {
                    connection_id,
                    code,
                } => {
                    cx.emit(OverlayManagerEvent::RemotePaired {
                        connection_id: connection_id.clone(),
                        code: code.clone(),
                    });
                    this.close_modal_from(emitter.entity_id(), cx);
                }
            },
        )
        .detach();
        self.open_modal(entity, cx);
    }

    // ========================================================================
    // Render helpers (context menus only - modal uses render_modal())
    // ========================================================================

    /// Get context menu entity for rendering.
    pub fn render_context_menu(&self) -> Option<Entity<ContextMenu>> {
        self.context_menu.render()
    }

    /// Get folder context menu entity for rendering.
    pub fn render_folder_context_menu(&self) -> Option<Entity<FolderContextMenu>> {
        self.folder_context_menu.render()
    }
}

impl EventEmitter<OverlayManagerEvent> for OverlayManager {}

#[cfg(test)]
mod send_composer_tests {
    use super::OverlayManager;
    use crate::workspace::focus::{FocusContext, FocusManager};
    use crate::workspace::request_broker::RequestBroker;
    use crate::workspace::state::{WindowId, Workspace, WorkspaceData};
    use gpui::AppContext as _;
    use gpui::{Entity, TestAppContext};

    struct Harness {
        overlay: Entity<OverlayManager>,
        focus: Entity<FocusManager>,
        broker: Entity<RequestBroker>,
    }

    fn harness(cx: &mut TestAppContext) -> Harness {
        cx.update(|cx| {
            let workspace = cx.new(|_| Workspace::new(WorkspaceData::empty()));
            let focus = cx.new(|_| FocusManager::new());
            let broker = cx.new(|_| RequestBroker::new());
            let overlay = cx.new(|_| {
                OverlayManager::new(
                    WindowId::Main,
                    workspace.clone(),
                    focus.clone(),
                    broker.clone(),
                )
            });
            Harness {
                overlay,
                focus,
                broker,
            }
        })
    }

    fn open(h: &Harness, quoted: &str, cx: &mut TestAppContext) {
        h.overlay.update(cx, |om, cx| {
            om.show_send_composer(
                "term-1".into(),
                quoted.into(),
                gpui::point(gpui::px(10.0), gpui::px(20.0)),
                cx,
            );
        });
    }

    /// The pane re-grabs focus on every render unless the focus context is
    /// Modal, so an unbalanced enter/exit here means typing lands in the PTY.
    #[gpui::test]
    fn open_enters_modal_focus_and_close_leaves_it(cx: &mut TestAppContext) {
        let h = harness(cx);
        open(&h, "boom", cx);

        assert!(h.overlay.read_with(cx, |om, _| om.has_send_composer()));
        assert_eq!(
            h.focus.read_with(cx, |fm, _| fm.context().clone()),
            FocusContext::Modal
        );

        h.overlay.update(cx, |om, cx| om.hide_send_composer(cx));

        assert!(!h.overlay.read_with(cx, |om, _| om.has_send_composer()));
        assert_eq!(
            h.focus.read_with(cx, |fm, _| fm.context().clone()),
            FocusContext::Terminal
        );
    }

    /// Reopening must not stack a second modal entry on the focus stack.
    #[gpui::test]
    fn reopening_does_not_leak_a_modal_entry(cx: &mut TestAppContext) {
        let h = harness(cx);
        open(&h, "first", cx);
        open(&h, "second", cx);

        h.overlay.update(cx, |om, cx| om.hide_send_composer(cx));

        assert_eq!(
            h.focus.read_with(cx, |fm, _| fm.context().clone()),
            FocusContext::Terminal,
            "one close should be enough to leave modal focus"
        );
    }

    /// Closing a composer that was never open must not pop the focus stack.
    #[gpui::test]
    fn hiding_a_closed_composer_is_a_noop(cx: &mut TestAppContext) {
        let h = harness(cx);
        h.overlay.update(cx, |om, cx| om.hide_send_composer(cx));

        assert_eq!(
            h.focus.read_with(cx, |fm, _| fm.context().clone()),
            FocusContext::Terminal
        );
    }

    #[gpui::test]
    fn send_queues_the_quote_and_note_for_the_source_terminal(cx: &mut TestAppContext) {
        let h = harness(cx);
        open(&h, "error: boom", cx);

        let composer = h
            .overlay
            .read_with(cx, |om, _| om.render_send_composer())
            .expect("composer is open");
        composer.update(cx, |c, cx| {
            c.set_note("fix it", cx);
            c.send(cx);
        });

        let queued = h
            .broker
            .update(cx, |broker, _| broker.drain_send_to_terminal());
        assert_eq!(queued.len(), 1);
        let (payload, target) = &queued[0];
        assert_eq!(
            target.as_deref(),
            Some("term-1"),
            "annotation goes back to the terminal it came from, not to whatever has focus"
        );
        assert_eq!(payload.format(None), "```\nerror: boom\n```\n\nfix it");

        assert!(
            !h.overlay.read_with(cx, |om, _| om.has_send_composer()),
            "sending closes the composer"
        );
    }

    #[gpui::test]
    fn send_without_a_note_queues_the_bare_quote(cx: &mut TestAppContext) {
        let h = harness(cx);
        open(&h, "error: boom", cx);

        let composer = h
            .overlay
            .read_with(cx, |om, _| om.render_send_composer())
            .expect("composer is open");
        composer.update(cx, |c, cx| c.send(cx));

        let queued = h
            .broker
            .update(cx, |broker, _| broker.drain_send_to_terminal());
        assert_eq!(queued[0].0.format(None), "```\nerror: boom\n```");
    }
}

#[cfg(test)]
mod whats_new_tests {
    use super::OverlayManager;
    use crate::views::overlays::whats_new::WhatsNewModal;
    use crate::workspace::focus::FocusManager;
    use crate::workspace::request_broker::RequestBroker;
    use crate::workspace::state::{WindowId, Workspace, WorkspaceData};
    use gpui::AppContext as _;
    use gpui::{Entity, TestAppContext};

    fn overlay_manager(cx: &mut TestAppContext) -> Entity<OverlayManager> {
        cx.update(|cx| {
            let workspace = cx.new(|_| Workspace::new(WorkspaceData::empty()));
            let focus = cx.new(|_| FocusManager::new());
            let broker = cx.new(|_| RequestBroker::new());
            cx.new(|_| OverlayManager::new(WindowId::Main, workspace, focus, broker))
        })
    }

    #[gpui::test]
    fn opening_an_open_whats_new_keeps_it_open(cx: &mut TestAppContext) {
        let overlay = overlay_manager(cx);
        overlay.update(cx, |om, cx| om.open_whats_new(cx));
        overlay.update(cx, |om, cx| om.open_whats_new(cx));
        assert!(overlay.read_with(cx, |om, _| om.is_modal::<WhatsNewModal>()));

        overlay.update(cx, |om, cx| om.toggle_whats_new(cx));
        assert!(!overlay.read_with(cx, |om, _| om.is_modal::<WhatsNewModal>()));
    }
}

#[cfg(test)]
mod stale_close_tests {
    use super::OverlayManager;
    use crate::keybindings::ShowAiProxyActivity;
    use crate::views::chrome::repaint::test_support::init_appearance_globals;
    use crate::views::overlays::ai_proxy_activity::AiProxyActivity;
    use crate::workspace::focus::FocusManager;
    use crate::workspace::request_broker::RequestBroker;
    use crate::workspace::state::{WindowId, Workspace, WorkspaceData};
    use gpui::{
        AppContext as _, Context, Entity, EventEmitter, FocusHandle, InteractiveElement,
        IntoElement, ParentElement, Render, Styled, TestAppContext, Window, div,
    };
    use okena_ui::overlay::CloseEvent as _;

    /// Stands in for the command palette: a modal that dispatches an action
    /// and then asks to be closed.
    struct Palette;

    enum PaletteEvent {
        Close,
    }

    impl okena_ui::overlay::CloseEvent for PaletteEvent {
        fn is_close(&self) -> bool {
            matches!(self, Self::Close)
        }
    }

    impl EventEmitter<PaletteEvent> for Palette {}

    impl Render for Palette {
        fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
            div().size_full()
        }
    }

    /// Renders the modal slot and opens the AI proxy overlay on its action,
    /// like the window view.
    struct Root {
        overlays: Entity<OverlayManager>,
        focus: FocusHandle,
    }

    impl Render for Root {
        fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
            div()
                .size_full()
                .track_focus(&self.focus)
                .on_action(cx.listener(|this, _: &ShowAiProxyActivity, _, cx| {
                    this.overlays
                        .update(cx, |om, cx| om.toggle_ai_proxy_activity(None, cx));
                }))
                .children(self.overlays.read(cx).render_modal())
        }
    }

    #[gpui::test]
    fn a_modal_opened_from_the_palette_survives_the_palettes_close(cx: &mut TestAppContext) {
        init_appearance_globals(cx);
        let overlays = cx.update(|cx| {
            let workspace = cx.new(|_| Workspace::new(WorkspaceData::empty()));
            let focus = cx.new(|_| FocusManager::new());
            let broker = cx.new(|_| RequestBroker::new());
            cx.new(|_| OverlayManager::new(WindowId::Main, workspace, focus, broker))
        });
        let window = {
            let overlays = overlays.clone();
            cx.add_window(move |window, cx| {
                let focus = cx.focus_handle();
                window.focus(&focus, cx);
                Root { overlays, focus }
            })
        };

        overlays.update(cx, |om, cx| {
            super::open_overlay!(om, cx, PaletteEvent, |_| Palette);
        });
        cx.run_until_parked();
        let palette = overlays
            .read_with(cx, |om, _| om.render_modal())
            .and_then(|view| view.downcast::<Palette>().ok())
            .expect("palette is open");

        // What `CommandPalette::execute_command` does.
        window
            .update(cx, move |_, window, cx| {
                palette.update(cx, |_, cx| {
                    window.dispatch_action(Box::new(ShowAiProxyActivity), cx);
                    cx.emit(PaletteEvent::Close);
                });
            })
            .expect("window is open");
        cx.run_until_parked();

        assert!(
            overlays.read_with(cx, |om, _| om.is_modal::<AiProxyActivity>()),
            "the palette's close must not close the modal its action opened"
        );
    }

    #[gpui::test]
    fn the_active_modals_own_close_still_closes_it(cx: &mut TestAppContext) {
        init_appearance_globals(cx);
        let overlays = cx.update(|cx| {
            let workspace = cx.new(|_| Workspace::new(WorkspaceData::empty()));
            let focus = cx.new(|_| FocusManager::new());
            let broker = cx.new(|_| RequestBroker::new());
            cx.new(|_| OverlayManager::new(WindowId::Main, workspace, focus, broker))
        });
        overlays.update(cx, |om, cx| {
            super::open_overlay!(om, cx, PaletteEvent, |_| Palette);
        });
        let palette = overlays
            .read_with(cx, |om, _| om.render_modal())
            .and_then(|view| view.downcast::<Palette>().ok())
            .expect("palette is open");

        palette.update(cx, |_, cx| cx.emit(PaletteEvent::Close));
        cx.run_until_parked();

        assert!(overlays.read_with(cx, |om, _| om.render_modal().is_none()));
    }
}
