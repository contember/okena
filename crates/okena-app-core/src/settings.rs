//! Global observable settings module
//!
//! Provides app-wide access to settings through the GlobalSettings global.
//! The desktop client publishes edits for its daemon to persist.

#[cfg(feature = "gpui")]
use crate::workspace::persistence::AppSettings;
use crate::workspace::persistence::{get_settings_path, load_settings, save_settings};
#[cfg(feature = "gpui")]
use gpui::*;
#[cfg(feature = "gpui")]
use okena_terminal::session_backend::SessionBackend;
#[cfg(feature = "gpui")]
use okena_terminal::shell_config::ShellType;
#[cfg(feature = "gpui")]
use okena_theme::ThemeMode;
#[cfg(feature = "gpui")]
use okena_workspace::settings::{
    MAX_FONT_SIZE, MAX_LINE_HEIGHT, MAX_TERMINAL_CLOSE_GRACE_SECS, MAX_UI_FONT_SIZE, MIN_FONT_SIZE,
    MIN_LINE_HEIGHT, MIN_UI_FONT_SIZE,
};
#[cfg(feature = "gpui")]
use okena_workspace::toast::ToastManager;

/// Global settings wrapper for app-wide access
#[cfg(feature = "gpui")]
#[derive(Clone)]
pub struct GlobalSettings(pub Entity<SettingsState>);

#[cfg(feature = "gpui")]
impl Global for GlobalSettings {}

/// Settings state that can be observed and updated
#[cfg(feature = "gpui")]
pub struct SettingsState {
    pub settings: AppSettings,
    /// The worktree path template that was active when settings were loaded or last migrated.
    /// Used to detect meaningful changes and suggest worktree migration.
    worktree_template_baseline: String,
    /// Debounced task for template migration toast (dropped/replaced on each keystroke)
    template_migration_task: Option<gpui::Task<()>>,
}

#[cfg(feature = "gpui")]
#[derive(Clone)]
pub enum SettingsEvent {
    Changed(AppSettings),
}

#[cfg(feature = "gpui")]
impl EventEmitter<SettingsEvent> for SettingsState {}

/// Macro to generate setter methods with clamping and daemon sync.
#[cfg(feature = "gpui")]
macro_rules! setting_setter {
    // For f32 values with min/max clamping
    ($fn_name:ident, $field:ident, f32, $min:expr, $max:expr) => {
        pub fn $fn_name(&mut self, value: f32, cx: &mut Context<Self>) {
            self.settings.$field = value.clamp($min, $max);
            self.save_and_notify(cx);
        }
    };
    // For u32 values with min/max clamping
    ($fn_name:ident, $field:ident, u32, $min:expr, $max:expr) => {
        pub fn $fn_name(&mut self, value: u32, cx: &mut Context<Self>) {
            self.settings.$field = value.clamp($min, $max);
            self.save_and_notify(cx);
        }
    };
    // For bool values (no clamping)
    ($fn_name:ident, $field:ident, bool) => {
        pub fn $fn_name(&mut self, value: bool, cx: &mut Context<Self>) {
            self.settings.$field = value;
            self.save_and_notify(cx);
        }
    };
    // For String values (no clamping)
    ($fn_name:ident, $field:ident, String) => {
        pub fn $fn_name(&mut self, value: String, cx: &mut Context<Self>) {
            self.settings.$field = value;
            self.save_and_notify(cx);
        }
    };
}

#[cfg(feature = "gpui")]
impl SettingsState {
    pub fn new(settings: AppSettings) -> Self {
        let baseline = settings.worktree.path_template.clone();
        Self {
            settings,
            worktree_template_baseline: baseline,
            template_migration_task: None,
        }
    }

    pub fn get(&self) -> &AppSettings {
        &self.settings
    }

    setting_setter!(
        set_show_active_terminal_title,
        show_active_terminal_title,
        bool
    );

    // Generate all setters using the macro
    setting_setter!(set_font_size, font_size, f32, MIN_FONT_SIZE, MAX_FONT_SIZE);
    setting_setter!(set_font_family, font_family, String);
    setting_setter!(
        set_line_height,
        line_height,
        f32,
        MIN_LINE_HEIGHT,
        MAX_LINE_HEIGHT
    );
    setting_setter!(
        set_ui_font_size,
        ui_font_size,
        f32,
        MIN_UI_FONT_SIZE,
        MAX_UI_FONT_SIZE
    );
    setting_setter!(set_ui_font_family, ui_font_family, String);
    setting_setter!(
        set_file_font_size,
        file_font_size,
        f32,
        MIN_UI_FONT_SIZE,
        MAX_UI_FONT_SIZE
    );
    setting_setter!(set_file_font_family, file_font_family, String);
    setting_setter!(
        set_file_line_height,
        file_line_height,
        f32,
        MIN_LINE_HEIGHT,
        MAX_LINE_HEIGHT
    );
    /// Set the cursor style (Block, Bar, Underline)
    pub fn set_cursor_style(
        &mut self,
        value: crate::workspace::settings::CursorShape,
        cx: &mut Context<Self>,
    ) {
        self.settings.cursor_style = value;
        self.save_and_notify(cx);
    }

    /// Set the project column header density (Compact, Comfortable)
    pub fn set_header_density(
        &mut self,
        value: crate::workspace::settings::HeaderDensity,
        cx: &mut Context<Self>,
    ) {
        self.settings.header_density = value;
        self.save_and_notify(cx);
    }

    /// Set the status bar style (Detailed, Minimal)
    pub fn set_status_bar_style(
        &mut self,
        value: crate::workspace::settings::StatusBarStyle,
        cx: &mut Context<Self>,
    ) {
        self.settings.status_bar.style = value;
        self.save_and_notify(cx);
    }

    /// Toggle the CPU/MEM history graph in the status bar.
    pub fn set_status_bar_metrics_graph(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.status_bar.metrics_graph = value;
        self.save_and_notify(cx);
    }

    /// Show or hide the CPU/MEM readout in the status bar.
    pub fn set_status_bar_show_metrics(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.status_bar.show_metrics = value;
        self.save_and_notify(cx);
    }

    setting_setter!(set_cursor_blink, cursor_blink, bool);
    setting_setter!(
        set_scrollback_lines,
        scrollback_lines,
        u32,
        okena_terminal::terminal::MIN_SCROLLBACK_LINES,
        okena_terminal::terminal::MAX_SCROLLBACK_LINES
    );
    setting_setter!(
        set_terminal_close_grace_secs,
        terminal_close_grace_secs,
        u32,
        0,
        MAX_TERMINAL_CLOSE_GRACE_SECS
    );
    setting_setter!(set_show_focused_border, show_focused_border, bool);
    setting_setter!(
        set_show_whats_new_after_update,
        show_whats_new_after_update,
        bool
    );

    /// Record the version whose What's New the user has seen. A no-op when
    /// it is already recorded, so opening the overlay twice saves once.
    pub fn set_whats_new_seen_version(&mut self, version: Option<String>, cx: &mut Context<Self>) {
        if self.settings.whats_new_seen_version == version {
            return;
        }
        self.settings.whats_new_seen_version = version;
        self.save_and_notify(cx);
    }
    setting_setter!(set_color_tinted_background, color_tinted_background, bool);
    setting_setter!(
        set_detached_overlays_by_default,
        detached_overlays_by_default,
        bool
    );
    setting_setter!(set_cap_unfocused_window_fps, cap_unfocused_window_fps, bool);
    setting_setter!(
        set_hide_projects_without_terminals,
        hide_projects_without_terminals,
        bool
    );

    /// Persist the most recent detached overlay window bounds.
    pub fn set_detached_overlay_bounds(
        &mut self,
        bounds: crate::workspace::settings::DetachedWindowBounds,
        cx: &mut Context<Self>,
    ) {
        self.settings.detached_overlay_bounds = Some(bounds);
        self.save_and_notify(cx);
    }
    setting_setter!(set_show_shell_selector, show_shell_selector, bool);
    setting_setter!(
        set_auto_hide_single_terminal_header,
        auto_hide_single_terminal_header,
        bool
    );
    setting_setter!(
        set_show_terminal_name_when_inactive,
        show_terminal_name_when_inactive,
        bool
    );
    setting_setter!(
        set_auto_resume_agent_sessions,
        auto_resume_agent_sessions,
        bool
    );
    setting_setter!(
        set_expand_terminal_list_on_open,
        expand_terminal_list_on_open,
        bool
    );
    setting_setter!(set_claude_remote, claude_remote, bool);
    setting_setter!(set_claude_remote_channel, claude_remote_channel, bool);
    setting_setter!(set_ai_proxy_enabled, ai_proxy_enabled, bool);
    setting_setter!(
        set_terminal_ctrl_c_copies_selection,
        terminal_ctrl_c_copies_selection,
        bool
    );
    setting_setter!(
        set_terminal_right_click_opens_menu,
        terminal_right_click_opens_menu,
        bool
    );
    setting_setter!(
        set_terminal_drag_selects_in_mouse_mode,
        terminal_drag_selects_in_mouse_mode,
        bool
    );
    setting_setter!(
        set_terminal_double_click_selects_in_mouse_mode,
        terminal_double_click_selects_in_mouse_mode,
        bool
    );
    setting_setter!(set_terminal_option_as_meta, terminal_option_as_meta, bool);
    setting_setter!(set_blame_visible, blame_visible, bool);
    setting_setter!(
        set_close_file_viewer_on_open_externally,
        close_file_viewer_on_open_externally,
        bool
    );

    /// Master switch for native desktop notifications (opt-in).
    pub fn set_notifications_enabled(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.notifications.enabled = value;
        self.save_and_notify(cx);
    }
    /// Toggle notifications for OSC 9 / OSC 777 terminal alerts.
    pub fn set_notifications_osc(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.notifications.osc = value;
        self.save_and_notify(cx);
    }
    /// Toggle notifications for the terminal bell.
    pub fn set_notifications_bell(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.notifications.bell = value;
        self.save_and_notify(cx);
    }

    /// Allow or deny terminal apps reading the system clipboard via OSC 52.
    pub fn set_allow_clipboard_read(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.allow_clipboard_read = value;
        self.save_and_notify(cx);
    }

    /// Set file finder "show ignored" preference (persisted default for future opens).
    pub fn set_file_finder_show_ignored(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.file_finder.show_ignored = value;
        self.save_and_notify(cx);
    }
    setting_setter!(set_min_column_width, min_column_width, f32, 100.0, 2000.0);
    setting_setter!(set_min_tile_width, min_tile_width, f32, 100.0, 4000.0);
    setting_setter!(set_min_tile_height, min_tile_height, f32, 100.0, 4000.0);
    setting_setter!(set_idle_timeout_secs, idle_timeout_secs, u32, 0, 300);
    /// Set the default shell type for new terminals
    pub fn set_show_start_page(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.show_start_page = value;
        self.save_and_notify(cx);
    }

    pub fn set_start_page_buttons(
        &mut self,
        buttons: Vec<okena_workspace::settings::StartPageButton>,
        cx: &mut Context<Self>,
    ) {
        self.settings.start_page_buttons = buttons;
        self.save_and_notify(cx);
    }

    pub fn set_default_shell(&mut self, value: ShellType, cx: &mut Context<Self>) {
        self.settings.default_shell = value;
        self.save_and_notify(cx);
    }

    /// Set the session backend for terminal persistence
    pub fn set_session_backend(&mut self, value: SessionBackend, cx: &mut Context<Self>) {
        self.settings.session_backend = value;
        self.save_and_notify(cx);
    }

    /// Set remote server enabled/disabled
    pub fn set_remote_server_enabled(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.remote_server_enabled = value;
        self.save_and_notify(cx);
    }

    /// Set the remote server listen address
    pub fn set_remote_listen_address(&mut self, value: String, cx: &mut Context<Self>) {
        self.settings.remote_listen_address = value;
        self.save_and_notify(cx);
    }

    /// Enable/disable TLS for the remote server
    pub fn set_remote_tls_enabled(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.remote_tls_enabled = value;
        self.save_and_notify(cx);
    }

    /// Set per-extension settings blob (opaque JSON value).
    pub fn set_extension_setting(
        &mut self,
        extension_id: &str,
        value: serde_json::Value,
        cx: &mut Context<Self>,
    ) {
        self.settings
            .extension_settings
            .insert(extension_id.to_string(), value);
        self.save_and_notify(cx);
    }

    /// Enable or disable an extension by ID.
    pub fn set_extension_enabled(
        &mut self,
        extension_id: &str,
        enabled: bool,
        cx: &mut Context<Self>,
    ) {
        if enabled {
            self.settings
                .enabled_extensions
                .insert(extension_id.to_string());
        } else {
            self.settings.enabled_extensions.remove(extension_id);
        }
        self.save_and_notify(cx);
    }

    /// Set sidebar open state
    pub fn set_sidebar_open(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.sidebar.is_open = value;
        self.save_and_notify(cx);
    }

    /// Set sidebar auto-hide mode
    pub fn set_sidebar_auto_hide(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.sidebar.auto_hide = value;
        self.save_and_notify(cx);
    }

    /// Set how remote projects are laid out in the sidebar.
    pub fn set_sidebar_remote_layout(
        &mut self,
        value: crate::workspace::settings::RemoteSidebarLayout,
        cx: &mut Context<Self>,
    ) {
        self.settings.sidebar.remote_layout = value;
        self.save_and_notify(cx);
    }

    /// Set how the sidebar shows host CPU / memory.
    pub fn set_sidebar_host_stats(
        &mut self,
        value: crate::workspace::settings::HostStatsStyle,
        cx: &mut Context<Self>,
    ) {
        self.settings.sidebar.host_stats = value;
        self.save_and_notify(cx);
    }

    /// Set what the ring before a worktree row shows.
    pub fn set_sidebar_worktree_marker(
        &mut self,
        value: crate::workspace::settings::WorktreeMarker,
        cx: &mut Context<Self>,
    ) {
        self.settings.sidebar.worktree_marker = value;
        self.save_and_notify(cx);
    }

    /// Show or hide the family guide in the sidebar.
    pub fn set_sidebar_worktree_guide(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.sidebar.worktree_guide = value;
        self.save_and_notify(cx);
    }

    /// Show or hide the bell on worktree rows whose terminals need attention.
    pub fn set_sidebar_worktree_attention(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.sidebar.worktree_attention = value;
        self.save_and_notify(cx);
    }

    /// Switch the status board feature on or off.
    pub fn set_status_board_enabled(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.status_board.enabled = value;
        self.save_and_notify(cx);
    }

    /// Replace the status board columns wholesale.
    pub fn set_status_board_columns(
        &mut self,
        columns: Vec<crate::workspace::settings::BoardColumn>,
        cx: &mut Context<Self>,
    ) {
        self.settings.status_board.columns = columns;
        self.save_and_notify(cx);
    }

    /// Append a column named `name` and return its id.
    pub fn add_status_board_column(&mut self, name: &str, cx: &mut Context<Self>) -> String {
        let id = self.settings.status_board.add_column(name);
        self.save_and_notify(cx);
        id
    }

    /// Rename a column, keeping its id (and every project's status).
    pub fn rename_status_board_column(&mut self, id: &str, name: String, cx: &mut Context<Self>) {
        if self.settings.status_board.rename_column(id, name) {
            self.save_and_notify(cx);
        }
    }

    /// Recolour a column.
    pub fn set_status_board_column_color(
        &mut self,
        id: &str,
        color: okena_core::theme::FolderColor,
        cx: &mut Context<Self>,
    ) {
        if self.settings.status_board.set_column_color(id, color) {
            self.save_and_notify(cx);
        }
    }

    /// Recolour the "No status" group.
    pub fn set_status_board_no_status_color(
        &mut self,
        color: okena_core::theme::FolderColor,
        cx: &mut Context<Self>,
    ) {
        if self.settings.status_board.no_status_color == color {
            return;
        }
        self.settings.status_board.no_status_color = color;
        self.save_and_notify(cx);
    }

    /// Remove a column. Projects in it keep their status id and render as
    /// unassigned until they are re-sorted.
    pub fn remove_status_board_column(&mut self, id: &str, cx: &mut Context<Self>) {
        if self.settings.status_board.remove_column(id) {
            self.save_and_notify(cx);
        }
    }

    /// Move a column, or "No status" (`None`), one step up (`-1`) or down
    /// (`1`) in the board order the settings list shows.
    pub fn step_status_board_entry(
        &mut self,
        id: Option<&str>,
        delta: i32,
        cx: &mut Context<Self>,
    ) {
        if self.settings.status_board.step_in_board_order(id, delta) {
            self.save_and_notify(cx);
        }
    }

    /// Set whether the sidebar shows the cross-project AGENTS section.
    pub fn set_sidebar_show_agents(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.sidebar.show_agents = value;
        self.save_and_notify(cx);
    }

    /// Set sidebar width (clamped to min/max bounds)
    pub fn set_sidebar_width(&mut self, value: f32, cx: &mut Context<Self>) {
        use crate::workspace::persistence::{MAX_SIDEBAR_WIDTH, MIN_SIDEBAR_WIDTH};
        self.settings.sidebar.width = value.clamp(MIN_SIDEBAR_WIDTH, MAX_SIDEBAR_WIDTH);
        self.save_and_notify(cx);
    }

    /// Open or close the Library's file sidebar.
    pub fn set_harness_files_open(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.harness_files.is_open = value;
        self.save_and_notify(cx);
    }

    /// Set the Library file sidebar's width (clamped to bounds).
    pub fn set_harness_files_width(&mut self, value: f32, cx: &mut Context<Self>) {
        use crate::workspace::persistence::HarnessFilesSettings;
        self.settings.harness_files.width = HarnessFilesSettings::clamp_width(value);
        self.save_and_notify(cx);
    }

    /// Set the theme mode and optional custom theme ID.
    pub fn set_theme_mode(&mut self, value: ThemeMode, cx: &mut Context<Self>) {
        self.settings.theme_mode = value;
        if value != ThemeMode::Custom {
            self.settings.custom_theme_id = None;
        }
        self.save_and_notify(cx);
    }

    /// Set the custom theme ID (file stem, e.g. "example-theme").
    pub fn set_custom_theme_id(&mut self, id: Option<String>, cx: &mut Context<Self>) {
        self.settings.custom_theme_id = id;
        self.save_and_notify(cx);
    }

    /// Set the file opener command
    pub fn set_file_opener(&mut self, value: String, cx: &mut Context<Self>) {
        self.settings.file_opener = value;
        self.save_and_notify(cx);
    }

    // Project hooks
    pub fn set_hook_project_on_open(&mut self, value: Option<String>, cx: &mut Context<Self>) {
        self.settings.hooks.project.on_open = value;
        self.save_and_notify(cx);
    }
    pub fn set_hook_project_on_close(&mut self, value: Option<String>, cx: &mut Context<Self>) {
        self.settings.hooks.project.on_close = value;
        self.save_and_notify(cx);
    }

    // Terminal hooks
    pub fn set_hook_terminal_on_create(&mut self, value: Option<String>, cx: &mut Context<Self>) {
        self.settings.hooks.terminal.on_create = value;
        self.save_and_notify(cx);
    }
    pub fn set_hook_terminal_on_close(&mut self, value: Option<String>, cx: &mut Context<Self>) {
        self.settings.hooks.terminal.on_close = value;
        self.save_and_notify(cx);
    }
    pub fn set_hook_terminal_shell_wrapper(
        &mut self,
        value: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.settings.hooks.terminal.shell_wrapper = value;
        self.save_and_notify(cx);
    }

    // Worktree hooks
    pub fn set_hook_worktree_on_create(&mut self, value: Option<String>, cx: &mut Context<Self>) {
        self.settings.hooks.worktree.on_create = value;
        self.save_and_notify(cx);
    }
    pub fn set_hook_worktree_on_close(&mut self, value: Option<String>, cx: &mut Context<Self>) {
        self.settings.hooks.worktree.on_close = value;
        self.save_and_notify(cx);
    }
    pub fn set_hook_worktree_pre_merge(&mut self, value: Option<String>, cx: &mut Context<Self>) {
        self.settings.hooks.worktree.pre_merge = value;
        self.save_and_notify(cx);
    }
    pub fn set_hook_worktree_post_merge(&mut self, value: Option<String>, cx: &mut Context<Self>) {
        self.settings.hooks.worktree.post_merge = value;
        self.save_and_notify(cx);
    }
    pub fn set_hook_worktree_before_remove(
        &mut self,
        value: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.settings.hooks.worktree.before_remove = value;
        self.save_and_notify(cx);
    }
    pub fn set_hook_worktree_after_remove(
        &mut self,
        value: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.settings.hooks.worktree.after_remove = value;
        self.save_and_notify(cx);
    }
    pub fn set_hook_worktree_on_rebase_conflict(
        &mut self,
        value: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.settings.hooks.worktree.on_rebase_conflict = value;
        self.save_and_notify(cx);
    }
    pub fn set_hook_worktree_on_dirty_close(
        &mut self,
        value: Option<String>,
        cx: &mut Context<Self>,
    ) {
        self.settings.hooks.worktree.on_dirty_close = value;
        self.save_and_notify(cx);
    }

    // Note: diff_view_mode, diff_ignore_whitespace and diff_wrap_lines are managed via
    // ExtensionSettingsStore ("git" namespace). Changes are written back
    // to AppSettings fields by the store's setter callback in main.rs.

    /// Set worktree path template.
    /// Shows a migration suggestion toast when the template changes from its baseline value.
    pub fn set_worktree_path_template(&mut self, value: String, cx: &mut Context<Self>) {
        self.settings.worktree.path_template = value.clone();
        self.save_and_notify(cx);

        // Debounced check: after user stops typing, compare with baseline and suggest migration.
        // Storing the task handle cancels the previous debounce timer on each keystroke.
        let baseline = self.worktree_template_baseline.clone();
        self.template_migration_task = Some(cx.spawn(async move |_this, cx| {
            smol::Timer::after(std::time::Duration::from_millis(1500)).await;
            cx.update(|cx| {
                let current = crate::settings::settings(cx).worktree.path_template.clone();
                if current == value && current != baseline && !baseline.is_empty() {
                    ToastManager::info(
                        "Worktree path template changed. Existing worktrees can be migrated from the context menu.",
                        cx,
                    );
                }
            });
        }));
    }

    /// List every store in OpenSpec's machine registry in the Library.
    ///
    /// Origins are per space (QBL-430), so this and its siblings edit the
    /// space showing. Another space's origins are untouched.
    pub fn set_spec_discovery_registry(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.active_space_mut().library.spec.registry = value;
        self.save_and_notify(cx);
    }

    /// Find OpenSpec roots and `store:` pointers in okena projects.
    pub fn set_spec_discovery_projects(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.active_space_mut().library.spec.projects = value;
        self.save_and_notify(cx);
    }

    /// Replace the active space's extra spec folders.
    pub fn set_spec_folders(&mut self, folders: Vec<String>, cx: &mut Context<Self>) {
        let mut cleaned: Vec<String> = Vec::new();
        for folder in folders.into_iter().filter_map(opt_trimmed) {
            if !cleaned.contains(&folder) {
                cleaned.push(folder);
            }
        }
        self.settings.active_space_mut().library.spec.folders = cleaned;
        self.save_and_notify(cx);
    }

    /// Replace the GitHub Enterprise hosts, trimmed and without duplicates.
    pub fn set_github_enterprise_hosts(&mut self, hosts: Vec<String>, cx: &mut Context<Self>) {
        let mut cleaned: Vec<String> = Vec::new();
        for host in hosts.into_iter().filter_map(opt_trimmed) {
            if !cleaned.iter().any(|known| known.eq_ignore_ascii_case(&host)) {
                cleaned.push(host);
            }
        }
        self.settings.github_enterprise_hosts = cleaned;
        self.save_and_notify(cx);
    }

    /// Replace this machine's automations configuration (Settings →
    /// Automations). The daemon reads it each minute.
    pub fn set_automations(
        &mut self,
        config: okena_automations::AutomationsConfig,
        cx: &mut Context<Self>,
    ) {
        self.settings.automations = config;
        self.save_and_notify(cx);
    }

    /// Run gh from this path (or directory). Blank looks it up.
    pub fn set_gh_path(&mut self, value: String, cx: &mut Context<Self>) {
        self.settings.gh_path = opt_trimmed(value);
        self.save_and_notify(cx);
    }

    /// Override where OpenSpec's store registry lives. Blank follows the CLI's
    /// own resolution.
    pub fn set_spec_data_dir(&mut self, value: String, cx: &mut Context<Self>) {
        self.settings.active_space_mut().library.spec.data_dir = opt_trimmed(value);
        self.save_and_notify(cx);
    }

    /// Override where OpenSpec's `config.json` lives. Blank follows the CLI's
    /// own resolution.
    pub fn set_spec_config_dir(&mut self, value: String, cx: &mut Context<Self>) {
        self.settings.active_space_mut().library.spec.config_dir = opt_trimmed(value);
        self.save_and_notify(cx);
    }

    /// Find knowledge in okena projects' `.okena/` folders.
    pub fn set_knowledge_discovery_projects(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.active_space_mut().library.knowledge.projects = value;
        self.save_and_notify(cx);
    }

    /// The one order knowledge roots layer in, top first (QBL-425).
    ///
    /// Saved whole rather than as a move, because the list is what resolution
    /// reads: writing it in one go is what makes "reordering saves at once"
    /// true, and what a restart reads back.
    pub fn set_knowledge_root_order(&mut self, order: Vec<String>, cx: &mut Context<Self>) {
        if self.settings.active_space().library.knowledge.order == order {
            return;
        }
        self.settings.active_space_mut().library.knowledge.order = order;
        self.save_and_notify(cx);
    }

    /// Where a store is cloned when no destination is given. Blank is
    /// `~/knowledge`.
    pub fn set_knowledge_clone_dir(&mut self, value: String, cx: &mut Context<Self>) {
        self.settings.active_space_mut().library.knowledge.clone_dir = opt_trimmed(value);
        self.save_and_notify(cx);
    }

    pub fn set_spec_clone_dir(&mut self, value: String, cx: &mut Context<Self>) {
        self.settings.active_space_mut().library.spec.clone_dir = opt_trimmed(value);
        self.save_and_notify(cx);
    }

    /// Where a freeform origin is cloned when no destination is given. Blank
    /// is `~/library`.
    pub fn set_freeform_clone_dir(&mut self, value: String, cx: &mut Context<Self>) {
        self.settings.active_space_mut().library.freeform.clone_dir = opt_trimmed(value);
        self.save_and_notify(cx);
    }

    pub fn set_harness_agent_root(&mut self, value: String, cx: &mut Context<Self>) {
        // Blank means "unset", not a literal empty path — the daemon falls back
        // to the first project's parent directory.
        self.settings.harness.agent_root = opt_trimmed(value);
        self.save_and_notify(cx);
    }

    /// Program launched when starting work on a task.
    pub fn set_harness_agent_command(&mut self, value: Option<String>, cx: &mut Context<Self>) {
        self.settings.harness.agent_command = value.and_then(opt_trimmed);
        self.save_and_notify(cx);
    }

    /// Claude's `--permission-mode`; `None` passes nothing.
    pub fn set_claude_permission_mode(
        &mut self,
        value: Option<okena_workspace::settings::ClaudePermissionMode>,
        cx: &mut Context<Self>,
    ) {
        self.settings.harness.agents.claude.permission_mode = value;
        self.save_and_notify(cx);
    }

    pub fn set_claude_skip_permissions(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.harness.agents.claude.skip_permissions = value;
        self.save_and_notify(cx);
    }

    pub fn set_copilot_mode(
        &mut self,
        value: Option<okena_workspace::settings::CopilotMode>,
        cx: &mut Context<Self>,
    ) {
        self.settings.harness.agents.copilot.mode = value;
        self.save_and_notify(cx);
    }

    pub fn set_copilot_tool_permissions(
        &mut self,
        value: Option<okena_workspace::settings::CopilotToolPermissions>,
        cx: &mut Context<Self>,
    ) {
        self.settings.harness.agents.copilot.tool_permissions = value;
        self.save_and_notify(cx);
    }

    pub fn set_codex_approvals(
        &mut self,
        value: Option<okena_workspace::settings::CodexApprovals>,
        cx: &mut Context<Self>,
    ) {
        self.settings.harness.agents.codex.approvals = value;
        self.save_and_notify(cx);
    }

    pub fn set_opencode_auto_approve(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.harness.agents.opencode.auto_approve = value;
        self.save_and_notify(cx);
    }

    /// OpenCode's default model, `provider/model`. Blank clears it, leaving
    /// the model to OpenCode's own config.
    pub fn set_opencode_model(&mut self, value: String, cx: &mut Context<Self>) {
        let value = Some(value.trim().to_string()).filter(|v| !v.is_empty());
        if self.settings.harness.agents.opencode.model == value {
            return;
        }
        self.settings.harness.agents.opencode.model = value;
        self.save_and_notify(cx);
    }

    /// Extra arguments for `agent` (`claude`, `copilot`, `codex` or
    /// `opencode`). One per
    /// line in the UI, since an argument may legitimately contain spaces.
    pub fn set_agent_extra_args(&mut self, agent: &str, value: String, cx: &mut Context<Self>) {
        let args: Vec<String> = value
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        let agents = &mut self.settings.harness.agents;
        match agent {
            "claude" => agents.claude.extra_args = args,
            "copilot" => agents.copilot.extra_args = args,
            "codex" => agents.codex.extra_args = args,
            "opencode" => agents.opencode.extra_args = args,
            _ => return,
        }
        self.save_and_notify(cx);
    }

    /// Which task backend connection the active space reads. Blank leaves it
    /// as it was: a space reads exactly one connection.
    pub fn set_space_connection(&mut self, value: String, cx: &mut Context<Self>) {
        let value = value.trim().to_string();
        if value.is_empty() || self.settings.active_space().connection.as_deref() == Some(&value) {
            return;
        }
        self.settings.active_space_mut().connection = Some(value);
        self.save_and_notify(cx);
    }

    /// Replace the active space's hard task scope.
    pub fn set_space_task_scope(
        &mut self,
        scope: okena_core::tasks::TaskScope,
        cx: &mut Context<Self>,
    ) {
        if self.settings.active_space().tasks == scope {
            return;
        }
        self.settings.active_space_mut().tasks = scope;
        self.save_and_notify(cx);
    }

    pub fn set_harness_agent_mcp_injection(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.harness.agent_mcp_injection = value;
        self.save_and_notify(cx);
    }

    /// Override the flags used to hand an agent its MCP config. Empty restores
    /// the built-in per-agent default.
    pub fn set_harness_agent_mcp_args(&mut self, value: String, cx: &mut Context<Self>) {
        let args: Vec<String> = value
            .lines()
            .map(str::trim)
            .filter(|l| !l.is_empty())
            .map(str::to_string)
            .collect();
        self.settings.harness.agent_mcp_args = (!args.is_empty()).then_some(args);
        self.save_and_notify(cx);
    }

    pub fn set_worktree_default_merge(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.worktree.default_merge = value;
        self.save_and_notify(cx);
    }

    /// Set worktree default stash
    pub fn set_worktree_default_stash(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.worktree.default_stash = value;
        self.save_and_notify(cx);
    }

    /// Set worktree default fetch
    pub fn set_worktree_default_fetch(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.worktree.default_fetch = value;
        self.save_and_notify(cx);
    }

    /// Set worktree default push
    pub fn set_worktree_default_push(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.worktree.default_push = value;
        self.save_and_notify(cx);
    }

    /// Set worktree default delete branch
    pub fn set_worktree_default_delete_branch(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.worktree.default_delete_branch = value;
        self.save_and_notify(cx);
    }

    /// Set whether worktrees created outside Okena are added to the sidebar
    pub fn set_worktree_auto_track(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.worktree.auto_track = value;
        self.save_and_notify(cx);
    }

    /// Set whether focusing a project also shows its hidden worktrees
    pub fn set_worktree_show_hidden_when_focused(&mut self, value: bool, cx: &mut Context<Self>) {
        self.settings.worktree.show_hidden_when_focused = value;
        self.save_and_notify(cx);
    }

    /// Replace the local mirror without publishing the change back to the daemon.
    pub fn replace_from_daemon(&mut self, mut settings: AppSettings, cx: &mut Context<Self>) {
        settings.remote_connections = self.settings.remote_connections.clone();
        self.worktree_template_baseline = settings.worktree.path_template.clone();
        self.settings = settings;
        cx.notify();
    }

    /// Publish and notify — the daemon is the sole settings writer.
    /// Pin `id` beside the agent panel's ⋯ menu, or unpin it. Returns `false`
    /// (and changes nothing) when pinning it would go past the limit.
    pub fn toggle_agent_panel_pin(&mut self, id: &str, cx: &mut Context<Self>) -> bool {
        let pins = &mut self.settings.agent_panel_pins;
        if let Some(at) = pins.iter().position(|p| p == id) {
            pins.remove(at);
        } else if pins.len() >= okena_workspace::settings::MAX_AGENT_PANEL_PINS {
            return false;
        } else {
            pins.push(id.to_string());
        }
        self.save_and_notify(cx);
        true
    }

    pub fn save_and_notify(&mut self, cx: &mut Context<Self>) {
        cx.emit(SettingsEvent::Changed(self.settings.clone()));
        cx.notify();
    }
}

/// Get the global settings entity
#[cfg(feature = "gpui")]
pub fn settings_entity(cx: &App) -> Entity<SettingsState> {
    cx.global::<GlobalSettings>().0.clone()
}

/// Get a copy of the current settings
#[cfg(feature = "gpui")]
pub fn settings(cx: &App) -> AppSettings {
    settings_entity(cx).read(cx).settings.clone()
}

/// Open the settings file in the default editor
pub fn open_settings_file() {
    let path = get_settings_path();

    if !path.exists() {
        let settings = load_settings();
        if let Err(e) = save_settings(&settings) {
            log::error!("Failed to write settings file before opening it: {}", e);
        }
    }

    #[cfg(target_os = "macos")]
    {
        let _ = okena_core::process::spawn_and_reap(
            okena_core::process::command("open").arg("-t").arg(&path),
        );
    }

    #[cfg(target_os = "linux")]
    {
        let _ = okena_core::process::spawn_and_reap(
            okena_core::process::command("xdg-open").arg(&path),
        );
    }

    #[cfg(target_os = "windows")]
    {
        let _ =
            okena_core::process::spawn_and_reap(okena_core::process::command("notepad").arg(&path));
    }
}

/// Initialize global settings - call this at app startup
#[cfg(feature = "gpui")]
pub fn init_settings(cx: &mut App) -> Entity<SettingsState> {
    let settings = load_settings();
    // Terminals are built from a dozen places that have no route to settings,
    // so the scrollback depth travels as a process-wide default (same shape as
    // the terminal palette). Set it before any terminal exists; the daemon's
    // value replaces it when the connection delivers `SettingsChanged`.
    okena_terminal::terminal::set_process_scrollback_lines(settings.scrollback_lines);
    let entity = cx.new(|_cx| SettingsState::new(settings));
    cx.set_global(GlobalSettings(entity.clone()));
    entity
}

/// `None` for a blank or whitespace-only value, so an empty settings field
/// reads as "unset" rather than an empty string the daemon would try to use.
fn opt_trimmed(value: String) -> Option<String> {
    let t = value.trim();
    (!t.is_empty()).then(|| t.to_string())
}

#[cfg(test)]
mod harness_setting_tests {
    use super::opt_trimmed;

    #[test]
    fn blank_values_become_unset() {
        assert_eq!(opt_trimmed(String::new()), None);
        assert_eq!(opt_trimmed("   ".into()), None);
    }

    #[test]
    fn real_values_are_trimmed_and_kept() {
        assert_eq!(
            opt_trimmed("  /Users/me/p  ".into()),
            Some("/Users/me/p".into())
        );
    }
}
