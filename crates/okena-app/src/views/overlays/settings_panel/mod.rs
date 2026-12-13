//! Settings panel for visual settings configuration
//!
//! Provides a Zed-style settings dialog with sidebar categories, project selector,
//! and hooks configuration.

mod categories;
mod components;
mod controls;
mod footer;
mod header;
mod render_ai_proxy;
mod render_automations;
mod render_extensions;
mod render_font;
mod render_general;
mod render_github;
mod render_harness;
mod render_hooks;
mod render_library;
mod render_paired_devices;
mod render_start_page;
mod render_tasks;
mod render_terminal;
mod render_worktree;
mod sidebar;

mod board_columns;

use categories::SettingsCategory;
use components::opt_string;
pub(crate) use render_ai_proxy::{format_remaining, login_age_text, send_ai_proxy_command};

use crate::keybindings::Cancel;
use crate::remote::auth::TokenInfo;
use crate::remote::local::DaemonEndpoint;
use crate::remote_client::manager::RemoteConnectionManager;
use crate::settings::settings_entity;
use crate::terminal::shell_config::{AvailableShell, available_shells};
use crate::theme::theme;
use crate::views::components::simple_input::{InputChangedEvent, SimpleInputState};
use crate::views::components::{dropdown_anchored_below, modal_backdrop, modal_content};
use crate::workspace::state::Workspace;
use gpui::prelude::*;
use gpui::*;
use okena_extensions::ExtensionRegistry;
use okena_transport::client::LOCAL_DAEMON_CONNECTION_ID;
use okena_ui::scrollbar::vertical_scrollbar;
use std::collections::HashMap;

// ============================================================================
// Settings Panel
// ============================================================================

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum FontSetting {
    Ui,
    Terminal,
    File,
}

/// Settings panel overlay for configuring app settings
pub struct SettingsPanel {
    pub(super) workspace: Entity<Workspace>,
    focus_handle: FocusHandle,
    pub(super) active_category: SettingsCategory,
    /// None = "User" (global settings), Some(id) = per-project
    pub(super) selected_project_id: Option<String>,
    pub(super) project_dropdown_open: bool,
    pub(super) font_dropdown_open: Option<FontSetting>,
    pub(super) shell_dropdown_open: bool,
    pub(super) session_backend_dropdown_open: bool,
    pub(super) project_button_bounds: Option<Bounds<Pixels>>,
    pub(super) ui_font_button_bounds: Option<Bounds<Pixels>>,
    pub(super) terminal_font_button_bounds: Option<Bounds<Pixels>>,
    pub(super) file_font_button_bounds: Option<Bounds<Pixels>>,
    pub(super) shell_button_bounds: Option<Bounds<Pixels>>,
    pub(super) session_backend_button_bounds: Option<Bounds<Pixels>>,
    pub(super) available_shells: Vec<AvailableShell>,
    start_page_shell_dropdown_open: bool,
    start_page_shell_button_bounds: Option<Bounds<Pixels>>,
    start_page_button_draft: Option<render_start_page::StartPageButtonDraft>,
    remote_manager: Option<Entity<RemoteConnectionManager>>,
    // Global hook inputs
    pub(super) hook_project_open: Entity<SimpleInputState>,
    pub(super) hook_project_close: Entity<SimpleInputState>,
    pub(super) hook_worktree_create: Entity<SimpleInputState>,
    pub(super) hook_worktree_close: Entity<SimpleInputState>,
    // New global hook inputs
    pub(super) hook_pre_merge: Entity<SimpleInputState>,
    pub(super) hook_post_merge: Entity<SimpleInputState>,
    pub(super) hook_before_worktree_remove: Entity<SimpleInputState>,
    pub(super) hook_worktree_removed: Entity<SimpleInputState>,
    pub(super) hook_on_rebase_conflict: Entity<SimpleInputState>,
    pub(super) hook_on_dirty_worktree_close: Entity<SimpleInputState>,
    // Global terminal hook inputs
    pub(super) hook_terminal_on_create: Entity<SimpleInputState>,
    pub(super) hook_terminal_on_close: Entity<SimpleInputState>,
    pub(super) hook_terminal_shell_wrapper: Entity<SimpleInputState>,
    // Per-project hook inputs
    pub(super) project_hook_project_open: Entity<SimpleInputState>,
    pub(super) project_hook_project_close: Entity<SimpleInputState>,
    pub(super) project_hook_worktree_create: Entity<SimpleInputState>,
    pub(super) project_hook_worktree_close: Entity<SimpleInputState>,
    pub(super) project_hook_pre_merge: Entity<SimpleInputState>,
    pub(super) project_hook_post_merge: Entity<SimpleInputState>,
    pub(super) project_hook_before_worktree_remove: Entity<SimpleInputState>,
    pub(super) project_hook_worktree_removed: Entity<SimpleInputState>,
    pub(super) project_hook_on_rebase_conflict: Entity<SimpleInputState>,
    pub(super) project_hook_on_dirty_worktree_close: Entity<SimpleInputState>,
    // Per-project terminal hook inputs
    pub(super) project_hook_terminal_on_create: Entity<SimpleInputState>,
    pub(super) project_hook_terminal_on_close: Entity<SimpleInputState>,
    pub(super) project_hook_terminal_shell_wrapper: Entity<SimpleInputState>,
    // Worktree dir suffix input
    pub(super) worktree_dir_suffix_input: Entity<SimpleInputState>,
    /// The GitHub page: a host to add to the enterprise hosts.
    pub(super) github_host_input: Entity<SimpleInputState>,
    /// The GitHub page: where to run gh from.
    pub(super) gh_path_input: Entity<SimpleInputState>,
    pub(super) harness_agent_root_input: Entity<SimpleInputState>,
    /// The Library page: origins of every type, adding one, and discovery.
    library: render_library::LibraryPage,
    /// The Automations page: one machine's jobs, intake, approve and Slack.
    automations: render_automations::AutomationsPage,
    pub(super) harness_claude_extra_args_input: Entity<SimpleInputState>,
    pub(super) harness_copilot_extra_args_input: Entity<SimpleInputState>,
    pub(super) harness_codex_extra_args_input: Entity<SimpleInputState>,
    pub(super) harness_opencode_extra_args_input: Entity<SimpleInputState>,
    pub(super) harness_opencode_model_input: Entity<SimpleInputState>,
    pub(super) harness_agent_mcp_args_input: Entity<SimpleInputState>,
    // File opener input
    pub(super) file_opener_input: Entity<SimpleInputState>,
    // Remote listen address input
    pub(super) listen_address_input: Entity<SimpleInputState>,
    /// One name input per status board column, by column id.
    pub(super) board_column_inputs: Vec<(String, Entity<SimpleInputState>)>,
    // Paired devices. The remote server lives in the daemon process, so the list
    // is fetched over its REST API rather than read from an in-process store.
    pub(super) daemon_endpoint: Option<DaemonEndpoint>,
    /// Set by the window when it opens the panel. The Tasks page needs it to
    /// verify and store a provider credential, which only the daemon holds.
    pub(super) action_client: Option<okena_transport::remote_action::RemoteActionClient>,
    pub(super) tasks_api_key_input: Entity<SimpleInputState>,
    /// Organization URL for a provider whose tokens belong to one (Azure DevOps).
    pub(super) tasks_org_url_input: Entity<SimpleInputState>,
    /// Provider auth state, refreshed when the page opens. `None` until then.
    pub(super) tasks_status: Option<okena_core::tasks::TaskAuthStatusResponse>,
    pub(super) tasks_busy: bool,
    pub(super) tasks_error: Option<String>,
    /// Name for a connection being added. okena can hold any number of them,
    /// of either kind — a second Linear account is a new connection with its
    /// own login — so each one is named to be told apart.
    pub(super) tasks_new_name_input: Entity<SimpleInputState>,
    /// The connection whose name is being edited, and the field holding it.
    /// One shared input rather than one per row: only ever one is open.
    pub(super) tasks_renaming: Option<String>,
    pub(super) tasks_rename_input: Entity<SimpleInputState>,
    pub(super) paired_devices: PairedDevices,
    ai_proxy: render_ai_proxy::AiProxyPanel,
    /// Cached extension settings views (lazily created on first access).
    extension_views: HashMap<String, AnyView>,
    /// Extensions installed from git, made when the Extensions page first shows.
    pub(super) git_extensions: Option<Entity<okena_views_extensions::ExtensionsManager>>,
    /// The extension (by key) to open on the Extensions page.
    pub(super) git_extension_to_open: Option<String>,
    /// Scroll position of the content pane, shared with its overlay scrollbar.
    pub(super) content_scroll: ScrollHandle,
    /// The category list's scroll position.
    pub(super) sidebar_scroll: ScrollHandle,
}

/// Load state of the paired-device list. Fetching it is a round trip to the
/// daemon, so the panel renders progress and failures instead of silently
/// showing an empty list.
pub(super) enum PairedDevices {
    /// No local daemon connection to ask.
    Unavailable,
    Loading,
    Loaded(Vec<TokenInfo>),
    Failed(String),
}

impl SettingsPanel {
    pub fn new(
        workspace: Entity<Workspace>,
        daemon_endpoint: Option<DaemonEndpoint>,
        remote_manager: Option<Entity<RemoteConnectionManager>>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_options(workspace, None, None, daemon_endpoint, remote_manager, cx)
    }

    /// The one section slug `new_at` understands: a page's "add a store" form.
    pub const SECTION_ADD: &'static str = "add";

    /// Open the panel on a named page, landing on `section` of it.
    ///
    /// An unknown slug opens the default page rather than failing — a caller
    /// asking for a page this build does not have should still get settings —
    /// and an unknown section is simply not acted on. The only section today
    /// is `add`, which opens a page's "add a store" form.
    pub fn new_at(
        workspace: Entity<Workspace>,
        page: Option<&str>,
        section: Option<&str>,
        daemon_endpoint: Option<DaemonEndpoint>,
        remote_manager: Option<Entity<RemoteConnectionManager>>,
        cx: &mut Context<Self>,
    ) -> Self {
        // A built-in extension's page is named by its id.
        let category = page.and_then(SettingsCategory::from_slug).or_else(|| {
            let id = page?;
            cx.try_global::<okena_extensions::ExtensionRegistry>()?
                .extensions()
                .iter()
                .any(|ext| ext.manifest.id == id && ext.settings_view.is_some())
                .then(|| SettingsCategory::Extension(id.to_string()))
        });
        let mut panel = Self::new_with_options(workspace, None, category, daemon_endpoint, remote_manager, cx);
        if page == Some(okena_views_extensions::SETTINGS_PAGE)
            && let Some(key) = section
        {
            panel.git_extension_to_open = Some(key.to_string());
        }
        if section == Some(Self::SECTION_ADD) {
            // The form sits below the list of stores, and the panel has no
            // scroll-to-element machinery. Arriving here means the caller sent
            // you to add something, so the form leads the page rather than
            // being scrolled to.
            panel.library.add_first = true;
        }
        panel
    }

    /// Hand the panel a daemon client. Without one the Tasks page can display
    /// but not change anything, and says so.
    pub fn set_action_client(
        &mut self,
        client: okena_transport::remote_action::RemoteActionClient,
        cx: &mut Context<Self>,
    ) {
        self.action_client = Some(client);
        self.refresh_task_providers(cx);
    }

    pub fn new_for_project(
        workspace: Entity<Workspace>,
        project_id: String,
        daemon_endpoint: Option<DaemonEndpoint>,
        remote_manager: Option<Entity<RemoteConnectionManager>>,
        cx: &mut Context<Self>,
    ) -> Self {
        Self::new_with_options(
            workspace,
            Some(project_id),
            Some(SettingsCategory::Hooks),
            daemon_endpoint,
            remote_manager,
            cx,
        )
    }

    fn new_with_options(
        workspace: Entity<Workspace>,
        project_id: Option<String>,
        category: Option<SettingsCategory>,
        daemon_endpoint: Option<DaemonEndpoint>,
        remote_manager: Option<Entity<RemoteConnectionManager>>,
        cx: &mut Context<Self>,
    ) -> Self {
        let s = settings_entity(cx).read(cx).settings.clone();

        // Create global hook inputs
        let hook_project_open = cx.new(|cx| {
            let state = SimpleInputState::new(cx)
                .multiline()
                .placeholder("e.g. echo \"opened $OKENA_PROJECT_NAME\"");
            match s.hooks.project.on_open {
                Some(ref v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let hook_project_close = cx.new(|cx| {
            let state = SimpleInputState::new(cx)
                .multiline()
                .placeholder("e.g. echo \"closed $OKENA_PROJECT_NAME\"");
            match s.hooks.project.on_close {
                Some(ref v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let hook_worktree_create = cx.new(|cx| {
            let state = SimpleInputState::new(cx)
                .multiline()
                .placeholder("e.g. npm install");
            match s.hooks.worktree.on_create {
                Some(ref v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let hook_worktree_close = cx.new(|cx| {
            let state = SimpleInputState::new(cx)
                .multiline()
                .placeholder("e.g. cleanup script");
            match s.hooks.worktree.on_close {
                Some(ref v) => state.default_value(v.clone()),
                None => state,
            }
        });

        // Create new global hook inputs
        let hook_pre_merge = cx.new(|cx| {
            let state = SimpleInputState::new(cx)
                .multiline()
                .placeholder("e.g. run linter before merge");
            match s.hooks.worktree.pre_merge {
                Some(ref v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let hook_post_merge = cx.new(|cx| {
            let state = SimpleInputState::new(cx)
                .multiline()
                .placeholder("e.g. notify team after merge");
            match s.hooks.worktree.post_merge {
                Some(ref v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let hook_before_worktree_remove = cx.new(|cx| {
            let state = SimpleInputState::new(cx)
                .multiline()
                .placeholder("e.g. backup work before removal");
            match s.hooks.worktree.before_remove {
                Some(ref v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let hook_worktree_removed = cx.new(|cx| {
            let state = SimpleInputState::new(cx)
                .multiline()
                .placeholder("e.g. cleanup after removal");
            match s.hooks.worktree.after_remove {
                Some(ref v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let hook_on_rebase_conflict = cx.new(|cx| {
            let state = SimpleInputState::new(cx)
                .multiline()
                .placeholder("e.g. notify on rebase conflict");
            match s.hooks.worktree.on_rebase_conflict {
                Some(ref v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let hook_on_dirty_worktree_close = cx.new(|cx| {
            let state = SimpleInputState::new(cx)
                .multiline()
                .placeholder("e.g. backup uncommitted changes");
            match s.hooks.worktree.on_dirty_close {
                Some(ref v) => state.default_value(v.clone()),
                None => state,
            }
        });

        // Create global terminal hook inputs
        let hook_terminal_on_create = cx.new(|cx| {
            let state = SimpleInputState::new(cx)
                .multiline()
                .placeholder("e.g. echo \"terminal created\"");
            match s.hooks.terminal.on_create {
                Some(ref v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let hook_terminal_on_close = cx.new(|cx| {
            let state = SimpleInputState::new(cx)
                .multiline()
                .placeholder("e.g. echo \"terminal closed\"");
            match s.hooks.terminal.on_close {
                Some(ref v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let hook_terminal_shell_wrapper = cx.new(|cx| {
            let state = SimpleInputState::new(cx)
                .multiline()
                .placeholder("e.g. devcontainer exec -- {shell}");
            match s.hooks.terminal.shell_wrapper {
                Some(ref v) => state.default_value(v.clone()),
                None => state,
            }
        });

        // Subscribe to global hook input changes
        cx.subscribe(
            &hook_project_open,
            |_this, entity, _: &InputChangedEvent, cx| {
                let val = opt_string(entity.read(cx).value());
                settings_entity(cx).update(cx, |state, cx| state.set_hook_project_on_open(val, cx));
            },
        )
        .detach();
        cx.subscribe(
            &hook_project_close,
            |_this, entity, _: &InputChangedEvent, cx| {
                let val = opt_string(entity.read(cx).value());
                settings_entity(cx)
                    .update(cx, |state, cx| state.set_hook_project_on_close(val, cx));
            },
        )
        .detach();
        cx.subscribe(
            &hook_worktree_create,
            |_this, entity, _: &InputChangedEvent, cx| {
                let val = opt_string(entity.read(cx).value());
                settings_entity(cx)
                    .update(cx, |state, cx| state.set_hook_worktree_on_create(val, cx));
            },
        )
        .detach();
        cx.subscribe(
            &hook_worktree_close,
            |_this, entity, _: &InputChangedEvent, cx| {
                let val = opt_string(entity.read(cx).value());
                settings_entity(cx)
                    .update(cx, |state, cx| state.set_hook_worktree_on_close(val, cx));
            },
        )
        .detach();
        cx.subscribe(
            &hook_pre_merge,
            |_this, entity, _: &InputChangedEvent, cx| {
                let val = opt_string(entity.read(cx).value());
                settings_entity(cx)
                    .update(cx, |state, cx| state.set_hook_worktree_pre_merge(val, cx));
            },
        )
        .detach();
        cx.subscribe(
            &hook_post_merge,
            |_this, entity, _: &InputChangedEvent, cx| {
                let val = opt_string(entity.read(cx).value());
                settings_entity(cx)
                    .update(cx, |state, cx| state.set_hook_worktree_post_merge(val, cx));
            },
        )
        .detach();
        cx.subscribe(
            &hook_before_worktree_remove,
            |_this, entity, _: &InputChangedEvent, cx| {
                let val = opt_string(entity.read(cx).value());
                settings_entity(cx).update(cx, |state, cx| {
                    state.set_hook_worktree_before_remove(val, cx)
                });
            },
        )
        .detach();
        cx.subscribe(
            &hook_worktree_removed,
            |_this, entity, _: &InputChangedEvent, cx| {
                let val = opt_string(entity.read(cx).value());
                settings_entity(cx).update(cx, |state, cx| {
                    state.set_hook_worktree_after_remove(val, cx)
                });
            },
        )
        .detach();
        cx.subscribe(
            &hook_on_rebase_conflict,
            |_this, entity, _: &InputChangedEvent, cx| {
                let val = opt_string(entity.read(cx).value());
                settings_entity(cx).update(cx, |state, cx| {
                    state.set_hook_worktree_on_rebase_conflict(val, cx)
                });
            },
        )
        .detach();
        cx.subscribe(
            &hook_on_dirty_worktree_close,
            |_this, entity, _: &InputChangedEvent, cx| {
                let val = opt_string(entity.read(cx).value());
                settings_entity(cx).update(cx, |state, cx| {
                    state.set_hook_worktree_on_dirty_close(val, cx)
                });
            },
        )
        .detach();
        cx.subscribe(
            &hook_terminal_on_create,
            |_this, entity, _: &InputChangedEvent, cx| {
                let val = opt_string(entity.read(cx).value());
                settings_entity(cx)
                    .update(cx, |state, cx| state.set_hook_terminal_on_create(val, cx));
            },
        )
        .detach();
        cx.subscribe(
            &hook_terminal_on_close,
            |_this, entity, _: &InputChangedEvent, cx| {
                let val = opt_string(entity.read(cx).value());
                settings_entity(cx)
                    .update(cx, |state, cx| state.set_hook_terminal_on_close(val, cx));
            },
        )
        .detach();
        cx.subscribe(
            &hook_terminal_shell_wrapper,
            |_this, entity, _: &InputChangedEvent, cx| {
                let val = opt_string(entity.read(cx).value());
                settings_entity(cx).update(cx, |state, cx| {
                    state.set_hook_terminal_shell_wrapper(val, cx)
                });
            },
        )
        .detach();

        // Create per-project hook inputs (initialized for selected project)
        let project_hooks = project_id
            .as_ref()
            .and_then(|pid| workspace.read(cx).project(pid).map(|p| p.hooks.clone()));
        let global_hooks = &s.hooks;

        let project_hook_project_open = cx.new(|cx| {
            let state = SimpleInputState::new(cx).multiline().placeholder(
                global_hooks
                    .project
                    .on_open
                    .as_deref()
                    .unwrap_or("No global hook set"),
            );
            match project_hooks
                .as_ref()
                .and_then(|h| h.project.on_open.as_ref())
            {
                Some(v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let project_hook_project_close = cx.new(|cx| {
            let state = SimpleInputState::new(cx).multiline().placeholder(
                global_hooks
                    .project
                    .on_close
                    .as_deref()
                    .unwrap_or("No global hook set"),
            );
            match project_hooks
                .as_ref()
                .and_then(|h| h.project.on_close.as_ref())
            {
                Some(v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let project_hook_worktree_create = cx.new(|cx| {
            let state = SimpleInputState::new(cx).multiline().placeholder(
                global_hooks
                    .worktree
                    .on_create
                    .as_deref()
                    .unwrap_or("No global hook set"),
            );
            match project_hooks
                .as_ref()
                .and_then(|h| h.worktree.on_create.as_ref())
            {
                Some(v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let project_hook_worktree_close = cx.new(|cx| {
            let state = SimpleInputState::new(cx).multiline().placeholder(
                global_hooks
                    .worktree
                    .on_close
                    .as_deref()
                    .unwrap_or("No global hook set"),
            );
            match project_hooks
                .as_ref()
                .and_then(|h| h.worktree.on_close.as_ref())
            {
                Some(v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let project_hook_pre_merge = cx.new(|cx| {
            let state = SimpleInputState::new(cx).multiline().placeholder(
                global_hooks
                    .worktree
                    .pre_merge
                    .as_deref()
                    .unwrap_or("No global hook set"),
            );
            match project_hooks
                .as_ref()
                .and_then(|h| h.worktree.pre_merge.as_ref())
            {
                Some(v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let project_hook_post_merge = cx.new(|cx| {
            let state = SimpleInputState::new(cx).multiline().placeholder(
                global_hooks
                    .worktree
                    .post_merge
                    .as_deref()
                    .unwrap_or("No global hook set"),
            );
            match project_hooks
                .as_ref()
                .and_then(|h| h.worktree.post_merge.as_ref())
            {
                Some(v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let project_hook_before_worktree_remove = cx.new(|cx| {
            let state = SimpleInputState::new(cx).multiline().placeholder(
                global_hooks
                    .worktree
                    .before_remove
                    .as_deref()
                    .unwrap_or("No global hook set"),
            );
            match project_hooks
                .as_ref()
                .and_then(|h| h.worktree.before_remove.as_ref())
            {
                Some(v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let project_hook_worktree_removed = cx.new(|cx| {
            let state = SimpleInputState::new(cx).multiline().placeholder(
                global_hooks
                    .worktree
                    .after_remove
                    .as_deref()
                    .unwrap_or("No global hook set"),
            );
            match project_hooks
                .as_ref()
                .and_then(|h| h.worktree.after_remove.as_ref())
            {
                Some(v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let project_hook_on_rebase_conflict = cx.new(|cx| {
            let state = SimpleInputState::new(cx).multiline().placeholder(
                global_hooks
                    .worktree
                    .on_rebase_conflict
                    .as_deref()
                    .unwrap_or("No global hook set"),
            );
            match project_hooks
                .as_ref()
                .and_then(|h| h.worktree.on_rebase_conflict.as_ref())
            {
                Some(v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let project_hook_on_dirty_worktree_close = cx.new(|cx| {
            let state = SimpleInputState::new(cx).multiline().placeholder(
                global_hooks
                    .worktree
                    .on_dirty_close
                    .as_deref()
                    .unwrap_or("No global hook set"),
            );
            match project_hooks
                .as_ref()
                .and_then(|h| h.worktree.on_dirty_close.as_ref())
            {
                Some(v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let project_hook_terminal_on_create = cx.new(|cx| {
            let state = SimpleInputState::new(cx).multiline().placeholder(
                global_hooks
                    .terminal
                    .on_create
                    .as_deref()
                    .unwrap_or("No global hook set"),
            );
            match project_hooks
                .as_ref()
                .and_then(|h| h.terminal.on_create.as_ref())
            {
                Some(v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let project_hook_terminal_on_close = cx.new(|cx| {
            let state = SimpleInputState::new(cx).multiline().placeholder(
                global_hooks
                    .terminal
                    .on_close
                    .as_deref()
                    .unwrap_or("No global hook set"),
            );
            match project_hooks
                .as_ref()
                .and_then(|h| h.terminal.on_close.as_ref())
            {
                Some(v) => state.default_value(v.clone()),
                None => state,
            }
        });
        let project_hook_terminal_shell_wrapper = cx.new(|cx| {
            let state = SimpleInputState::new(cx).multiline().placeholder(
                global_hooks
                    .terminal
                    .shell_wrapper
                    .as_deref()
                    .unwrap_or("e.g. devcontainer exec -- {shell}"),
            );
            match project_hooks
                .as_ref()
                .and_then(|h| h.terminal.shell_wrapper.as_ref())
            {
                Some(v) => state.default_value(v.clone()),
                None => state,
            }
        });

        // Subscribe to per-project hook input changes
        let ws = workspace.clone();
        cx.subscribe(&project_hook_project_open, {
            let ws = ws.clone();
            move |this, entity, _: &InputChangedEvent, cx| {
                if let Some(ref pid) = this.selected_project_id {
                    let val = opt_string(entity.read(cx).value());
                    let pid = pid.clone();
                    ws.update(cx, |ws, cx| {
                        ws.with_project(&pid, cx, |p| {
                            p.hooks.project.on_open = val;
                            true
                        });
                    });
                }
            }
        })
        .detach();
        cx.subscribe(&project_hook_project_close, {
            let ws = ws.clone();
            move |this, entity, _: &InputChangedEvent, cx| {
                if let Some(ref pid) = this.selected_project_id {
                    let val = opt_string(entity.read(cx).value());
                    let pid = pid.clone();
                    ws.update(cx, |ws, cx| {
                        ws.with_project(&pid, cx, |p| {
                            p.hooks.project.on_close = val;
                            true
                        });
                    });
                }
            }
        })
        .detach();
        cx.subscribe(&project_hook_worktree_create, {
            let ws = ws.clone();
            move |this, entity, _: &InputChangedEvent, cx| {
                if let Some(ref pid) = this.selected_project_id {
                    let val = opt_string(entity.read(cx).value());
                    let pid = pid.clone();
                    ws.update(cx, |ws, cx| {
                        ws.with_project(&pid, cx, |p| {
                            p.hooks.worktree.on_create = val;
                            true
                        });
                    });
                }
            }
        })
        .detach();
        cx.subscribe(&project_hook_worktree_close, {
            let ws = ws.clone();
            move |this, entity, _: &InputChangedEvent, cx| {
                if let Some(ref pid) = this.selected_project_id {
                    let val = opt_string(entity.read(cx).value());
                    let pid = pid.clone();
                    ws.update(cx, |ws, cx| {
                        ws.with_project(&pid, cx, |p| {
                            p.hooks.worktree.on_close = val;
                            true
                        });
                    });
                }
            }
        })
        .detach();
        cx.subscribe(&project_hook_pre_merge, {
            let ws = ws.clone();
            move |this, entity, _: &InputChangedEvent, cx| {
                if let Some(ref pid) = this.selected_project_id {
                    let val = opt_string(entity.read(cx).value());
                    let pid = pid.clone();
                    ws.update(cx, |ws, cx| {
                        ws.with_project(&pid, cx, |p| {
                            p.hooks.worktree.pre_merge = val;
                            true
                        });
                    });
                }
            }
        })
        .detach();
        cx.subscribe(&project_hook_post_merge, {
            let ws = ws.clone();
            move |this, entity, _: &InputChangedEvent, cx| {
                if let Some(ref pid) = this.selected_project_id {
                    let val = opt_string(entity.read(cx).value());
                    let pid = pid.clone();
                    ws.update(cx, |ws, cx| {
                        ws.with_project(&pid, cx, |p| {
                            p.hooks.worktree.post_merge = val;
                            true
                        });
                    });
                }
            }
        })
        .detach();
        cx.subscribe(&project_hook_before_worktree_remove, {
            let ws = ws.clone();
            move |this, entity, _: &InputChangedEvent, cx| {
                if let Some(ref pid) = this.selected_project_id {
                    let val = opt_string(entity.read(cx).value());
                    let pid = pid.clone();
                    ws.update(cx, |ws, cx| {
                        ws.with_project(&pid, cx, |p| {
                            p.hooks.worktree.before_remove = val;
                            true
                        });
                    });
                }
            }
        })
        .detach();
        cx.subscribe(&project_hook_worktree_removed, {
            let ws = ws.clone();
            move |this, entity, _: &InputChangedEvent, cx| {
                if let Some(ref pid) = this.selected_project_id {
                    let val = opt_string(entity.read(cx).value());
                    let pid = pid.clone();
                    ws.update(cx, |ws, cx| {
                        ws.with_project(&pid, cx, |p| {
                            p.hooks.worktree.after_remove = val;
                            true
                        });
                    });
                }
            }
        })
        .detach();
        cx.subscribe(&project_hook_on_rebase_conflict, {
            let ws = ws.clone();
            move |this, entity, _: &InputChangedEvent, cx| {
                if let Some(ref pid) = this.selected_project_id {
                    let val = opt_string(entity.read(cx).value());
                    let pid = pid.clone();
                    ws.update(cx, |ws, cx| {
                        ws.with_project(&pid, cx, |p| {
                            p.hooks.worktree.on_rebase_conflict = val;
                            true
                        });
                    });
                }
            }
        })
        .detach();
        cx.subscribe(&project_hook_on_dirty_worktree_close, {
            let ws = ws.clone();
            move |this, entity, _: &InputChangedEvent, cx| {
                if let Some(ref pid) = this.selected_project_id {
                    let val = opt_string(entity.read(cx).value());
                    let pid = pid.clone();
                    ws.update(cx, |ws, cx| {
                        ws.with_project(&pid, cx, |p| {
                            p.hooks.worktree.on_dirty_close = val;
                            true
                        });
                    });
                }
            }
        })
        .detach();
        cx.subscribe(&project_hook_terminal_on_create, {
            let ws = ws.clone();
            move |this, entity, _: &InputChangedEvent, cx| {
                if let Some(ref pid) = this.selected_project_id {
                    let val = opt_string(entity.read(cx).value());
                    let pid = pid.clone();
                    ws.update(cx, |ws, cx| {
                        ws.with_project(&pid, cx, |p| {
                            p.hooks.terminal.on_create = val;
                            true
                        });
                    });
                }
            }
        })
        .detach();
        cx.subscribe(&project_hook_terminal_on_close, {
            let ws = ws.clone();
            move |this, entity, _: &InputChangedEvent, cx| {
                if let Some(ref pid) = this.selected_project_id {
                    let val = opt_string(entity.read(cx).value());
                    let pid = pid.clone();
                    ws.update(cx, |ws, cx| {
                        ws.with_project(&pid, cx, |p| {
                            p.hooks.terminal.on_close = val;
                            true
                        });
                    });
                }
            }
        })
        .detach();
        cx.subscribe(&project_hook_terminal_shell_wrapper, {
            let ws = ws.clone();
            move |this, entity, _: &InputChangedEvent, cx| {
                if let Some(ref pid) = this.selected_project_id {
                    let val = opt_string(entity.read(cx).value());
                    let pid = pid.clone();
                    ws.update(cx, |ws, cx| {
                        ws.with_project(&pid, cx, |p| {
                            p.hooks.terminal.shell_wrapper = val;
                            true
                        });
                    });
                }
            }
        })
        .detach();

        // Worktree path template input
        let worktree_dir_suffix_input = cx.new(|cx| {
            SimpleInputState::new(cx)
                .placeholder("../{repo}-wt/{branch}")
                .highlight_vars()
                .default_value(s.worktree.path_template.clone())
        });
        cx.subscribe(
            &worktree_dir_suffix_input,
            |_this, entity, _: &InputChangedEvent, cx| {
                let val = entity.read(cx).value().to_string();
                settings_entity(cx)
                    .update(cx, |state, cx| state.set_worktree_path_template(val, cx));
            },
        )
        .detach();

        // Harness inputs. Multi-line where the value is a list, since an
        // argument may legitimately contain spaces and splitting on them would
        // mangle a prompt.
        let harness_agent_root_input = cx.new(|cx| {
            SimpleInputState::new(cx)
                .placeholder("e.g. ~/p")
                .default_value(s.harness.agent_root.clone().unwrap_or_default())
        });
        cx.subscribe(
            &harness_agent_root_input,
            |_this, entity, _: &InputChangedEvent, cx| {
                let val = entity.read(cx).value().to_string();
                settings_entity(cx).update(cx, |state, cx| state.set_harness_agent_root(val, cx));
            },
        )
        .detach();

        let tasks_api_key_input = cx.new(|cx| {
            SimpleInputState::new(cx).placeholder("Paste a personal API key or access token…")
        });
        let tasks_org_url_input = cx.new(|cx| {
            SimpleInputState::new(cx).placeholder("https://dev.azure.com/your-organization")
        });
        let tasks_new_name_input =
            cx.new(|cx| SimpleInputState::new(cx).placeholder("Acme Linear"));
        let tasks_rename_input = cx.new(SimpleInputState::new);

        let library = render_library::LibraryPage::new(&s.active_space().library, cx);
        let automations = render_automations::AutomationsPage::new(cx);

        // One per known agent, added to its launches alongside the brief.
        let extra_args_input =
            |agent: &'static str, value: &[String], placeholder: &'static str, cx: &mut Context<Self>| {
                let default = value.join("\n");
                let input = cx.new(|cx| {
                    SimpleInputState::new(cx)
                        .placeholder(placeholder)
                        .multiline()
                        .default_value(default)
                });
                cx.subscribe(&input, move |_this, entity, _: &InputChangedEvent, cx| {
                    let val = entity.read(cx).value().to_string();
                    settings_entity(cx)
                        .update(cx, |state, cx| state.set_agent_extra_args(agent, val, cx));
                })
                .detach();
                input
            };
        let agents = &s.harness.agents;
        let harness_claude_extra_args_input =
            extra_args_input("claude", &agents.claude.extra_args, "--verbose", cx);
        let harness_copilot_extra_args_input =
            extra_args_input("copilot", &agents.copilot.extra_args, "--no-ask-user", cx);
        let harness_codex_extra_args_input =
            extra_args_input("codex", &agents.codex.extra_args, "--search", cx);
        let harness_opencode_extra_args_input =
            extra_args_input("opencode", &agents.opencode.extra_args, "--continue", cx);
        let harness_opencode_model_input = cx.new(|cx| {
            SimpleInputState::new(cx)
                .placeholder("provider/model, e.g. anthropic/claude-sonnet-4-5")
                .default_value(agents.opencode.model.clone().unwrap_or_default())
        });
        cx.subscribe(
            &harness_opencode_model_input,
            |_this, entity, _: &InputChangedEvent, cx| {
                let val = entity.read(cx).value().to_string();
                settings_entity(cx).update(cx, |state, cx| state.set_opencode_model(val, cx));
            },
        )
        .detach();

        let harness_agent_mcp_args_input = cx.new(|cx| {
            SimpleInputState::new(cx)
                .placeholder("--mcp-config\n{config}")
                .multiline()
                .highlight_vars()
                .default_value(
                    s.harness
                        .agent_mcp_args
                        .clone()
                        .unwrap_or_default()
                        .join("\n"),
                )
        });
        cx.subscribe(
            &harness_agent_mcp_args_input,
            |_this, entity, _: &InputChangedEvent, cx| {
                let val = entity.read(cx).value().to_string();
                settings_entity(cx)
                    .update(cx, |state, cx| state.set_harness_agent_mcp_args(val, cx));
            },
        )
        .detach();

        let github_host_input = render_library::text_input(cx, "e.g. github.acme.corp", None);
        let gh_path_input =
            render_library::text_input(cx, "e.g. /opt/homebrew/bin/gh", s.gh_path.clone());
        cx.subscribe(&gh_path_input, |_this, entity, _: &InputChangedEvent, cx| {
            let val = entity.read(cx).value().to_string();
            settings_entity(cx).update(cx, |state, cx| state.set_gh_path(val, cx));
        })
        .detach();

        // File opener input
        let file_opener_input = cx.new(|cx| {
            let state = SimpleInputState::new(cx).placeholder("e.g. code, cursor, zed, vim");
            if !s.file_opener.is_empty() {
                state.default_value(s.file_opener.clone())
            } else {
                state
            }
        });
        cx.subscribe(
            &file_opener_input,
            |_this, entity, _: &InputChangedEvent, cx| {
                let val = entity.read(cx).value().to_string();
                settings_entity(cx).update(cx, |state, cx| state.set_file_opener(val, cx));
            },
        )
        .detach();

        // Remote listen address input
        let listen_address_input = cx.new(|cx| {
            let state = SimpleInputState::new(cx).placeholder("e.g. 127.0.0.1, 0.0.0.0");
            if !s.remote_listen_address.is_empty() {
                state.default_value(s.remote_listen_address.clone())
            } else {
                state
            }
        });
        cx.subscribe(
            &listen_address_input,
            |_this, entity, _: &InputChangedEvent, cx| {
                let val = entity.read(cx).value().to_string();
                settings_entity(cx)
                    .update(cx, |state, cx| state.set_remote_listen_address(val, cx));
            },
        )
        .detach();

        if let Some(manager) = &remote_manager {
            let mut supported = manager
                .read(cx)
                .supports_command_tabs(LOCAL_DAEMON_CONNECTION_ID);
            cx.observe(manager, move |panel, manager, cx| {
                let current = manager
                    .read(cx)
                    .supports_command_tabs(LOCAL_DAEMON_CONNECTION_ID);
                if current != supported {
                    supported = current;
                    if !current {
                        panel.stop_start_page_shortcut_recording(cx);
                    }
                    cx.notify();
                }
            })
            .detach();
        }

        let mut panel = Self {
            workspace,
            focus_handle: cx.focus_handle(),
            active_category: category.unwrap_or(SettingsCategory::General),
            selected_project_id: project_id,
            project_dropdown_open: false,
            font_dropdown_open: None,
            shell_dropdown_open: false,
            session_backend_dropdown_open: false,
            project_button_bounds: None,
            ui_font_button_bounds: None,
            terminal_font_button_bounds: None,
            file_font_button_bounds: None,
            shell_button_bounds: None,
            session_backend_button_bounds: None,
            available_shells: available_shells(),
            start_page_shell_dropdown_open: false,
            start_page_shell_button_bounds: None,
            start_page_button_draft: None,
            remote_manager,
            hook_project_open,
            hook_project_close,
            hook_worktree_create,
            hook_worktree_close,
            hook_pre_merge,
            hook_post_merge,
            hook_before_worktree_remove,
            hook_worktree_removed,
            hook_on_rebase_conflict,
            hook_on_dirty_worktree_close,
            hook_terminal_on_create,
            hook_terminal_on_close,
            hook_terminal_shell_wrapper,
            project_hook_project_open,
            project_hook_project_close,
            project_hook_worktree_create,
            project_hook_worktree_close,
            project_hook_pre_merge,
            project_hook_post_merge,
            project_hook_before_worktree_remove,
            project_hook_worktree_removed,
            project_hook_on_rebase_conflict,
            project_hook_on_dirty_worktree_close,
            project_hook_terminal_on_create,
            project_hook_terminal_on_close,
            project_hook_terminal_shell_wrapper,
            worktree_dir_suffix_input,
            github_host_input,
            gh_path_input,
            harness_agent_root_input,
            library,
            automations,
            harness_claude_extra_args_input,
            harness_copilot_extra_args_input,
            harness_codex_extra_args_input,
            harness_opencode_extra_args_input,
            harness_opencode_model_input,
            harness_agent_mcp_args_input,
            file_opener_input,
            listen_address_input,
            board_column_inputs: Vec::new(),
            paired_devices: PairedDevices::Loading,
            ai_proxy: render_ai_proxy::AiProxyPanel::new(cx),
            daemon_endpoint,
            action_client: None,
            tasks_api_key_input,
            tasks_org_url_input,
            tasks_status: None,
            tasks_busy: false,
            tasks_error: None,
            tasks_new_name_input,
            tasks_renaming: None,
            tasks_rename_input,
            extension_views: HashMap::new(),
            git_extensions: None,
            git_extension_to_open: None,
            content_scroll: ScrollHandle::new(),
            sidebar_scroll: ScrollHandle::new(),
        };

        panel.load_paired_devices(cx);
        panel
    }

    fn supports_start_page_shortcuts(&self, cx: &App) -> bool {
        self.remote_manager.as_ref().is_some_and(|manager| {
            manager
                .read(cx)
                .supports_command_tabs(LOCAL_DAEMON_CONNECTION_ID)
        })
    }

    /// Fetch the paired-device list from the local daemon (`GET /v1/tokens`).
    /// Blocking HTTP, so it runs on the background executor.
    pub(super) fn load_paired_devices(&mut self, cx: &mut Context<Self>) {
        let Some(endpoint) = self.daemon_endpoint.clone() else {
            self.paired_devices = PairedDevices::Unavailable;
            return;
        };

        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move { crate::remote::local::list_paired_devices(&endpoint) })
                .await;

            let _ = this.update(cx, |this, cx| {
                this.paired_devices = match outcome {
                    Ok(devices) => PairedDevices::Loaded(devices),
                    Err(e) => PairedDevices::Failed(e),
                };
                cx.notify();
            });
        })
        .detach();
    }

    /// Revoke one paired device, then reload the list so the panel reflects
    /// what the daemon actually holds.
    pub(super) fn revoke_paired_device(&self, id: String, cx: &mut Context<Self>) {
        let Some(endpoint) = self.daemon_endpoint.clone() else {
            return;
        };

        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let outcome = cx
                .background_executor()
                .spawn(async move { crate::remote::local::revoke_paired_device(&endpoint, &id) })
                .await;

            let _ = this.update(cx, |this, cx| {
                match outcome {
                    Ok(()) => this.load_paired_devices(cx),
                    Err(e) => this.paired_devices = PairedDevices::Failed(e),
                }
                cx.notify();
            });
        })
        .detach();
    }

    fn close(&self, cx: &mut Context<Self>) {
        // Flush any pending per-project hook edits to the daemon before closing.
        self.flush_project_hooks(cx);
        cx.emit(SettingsPanelEvent::Close);
    }

    /// Create a bounds tracking callback for dropdown buttons.
    pub(super) fn bounds_setter(
        cx: &mut Context<Self>,
        setter: fn(&mut Self, Option<Bounds<Pixels>>),
    ) -> impl Fn(Bounds<Pixels>, &mut Window, &mut App) + 'static {
        let entity = cx.entity().downgrade();
        move |bounds, _, cx: &mut App| {
            if let Some(entity) = entity.upgrade() {
                entity.update(cx, |this, _| setter(this, Some(bounds)));
            }
        }
    }

    pub(super) fn close_all_dropdowns(&mut self) {
        self.start_page_shell_dropdown_open = false;
        self.font_dropdown_open = None;
        self.shell_dropdown_open = false;
        self.session_backend_dropdown_open = false;
        self.project_dropdown_open = false;
    }

    fn has_open_dropdown(&self) -> bool {
        self.font_dropdown_open.is_some()
            || self.shell_dropdown_open
            || self.session_backend_dropdown_open
            || self.start_page_shell_dropdown_open
            || self.project_dropdown_open
    }

    /// Switch to a different project (or "User" if None)
    pub(super) fn select_project(&mut self, project_id: Option<String>, cx: &mut Context<Self>) {
        self.stop_start_page_shortcut_recording(cx);
        // Flush the outgoing project's hook edits before switching away.
        self.flush_project_hooks(cx);
        self.selected_project_id = project_id.clone();
        self.project_dropdown_open = false;

        // When switching to project mode, ensure Hooks is selected
        if project_id.is_some() {
            let available = SettingsCategory::project_categories();
            if !available.contains(&self.active_category) {
                self.active_category = SettingsCategory::Hooks;
            }
        }

        // Reload project hook inputs for the new project
        self.reload_project_hook_inputs(cx);
        self.content_scroll.set_offset(point(px(0.0), px(0.0)));
        cx.notify();
    }

    /// Switch the visible category, scrolling the content pane back to the top.
    pub(super) fn set_category(&mut self, category: SettingsCategory, cx: &mut Context<Self>) {
        self.stop_start_page_shortcut_recording(cx);
        self.active_category = category;
        self.close_all_dropdowns();
        self.content_scroll.set_offset(point(px(0.0), px(0.0)));
        cx.notify();
    }

    pub(crate) fn show_updater(&mut self, cx: &mut Context<Self>) {
        self.set_category(
            SettingsCategory::Extension(okena_ext_updater::EXTENSION_ID.to_string()),
            cx,
        );
    }

    /// Reload per-project hook inputs with values from the selected project
    fn reload_project_hook_inputs(&mut self, cx: &mut Context<Self>) {
        let global_hooks = settings_entity(cx).read(cx).settings.hooks.clone();
        let project_hooks = self.selected_project_id.as_ref().and_then(|pid| {
            self.workspace
                .read(cx)
                .project(pid)
                .map(|p| p.hooks.clone())
        });

        // Update placeholders and values
        self.project_hook_project_open.update(cx, |state, cx| {
            state.set_placeholder(
                global_hooks
                    .project
                    .on_open
                    .as_deref()
                    .unwrap_or("No global hook set"),
            );
            let val = project_hooks
                .as_ref()
                .and_then(|h| h.project.on_open.clone())
                .unwrap_or_default();
            state.set_value(val, cx);
        });
        self.project_hook_project_close.update(cx, |state, cx| {
            state.set_placeholder(
                global_hooks
                    .project
                    .on_close
                    .as_deref()
                    .unwrap_or("No global hook set"),
            );
            let val = project_hooks
                .as_ref()
                .and_then(|h| h.project.on_close.clone())
                .unwrap_or_default();
            state.set_value(val, cx);
        });
        self.project_hook_worktree_create.update(cx, |state, cx| {
            state.set_placeholder(
                global_hooks
                    .worktree
                    .on_create
                    .as_deref()
                    .unwrap_or("No global hook set"),
            );
            let val = project_hooks
                .as_ref()
                .and_then(|h| h.worktree.on_create.clone())
                .unwrap_or_default();
            state.set_value(val, cx);
        });
        self.project_hook_worktree_close.update(cx, |state, cx| {
            state.set_placeholder(
                global_hooks
                    .worktree
                    .on_close
                    .as_deref()
                    .unwrap_or("No global hook set"),
            );
            let val = project_hooks
                .as_ref()
                .and_then(|h| h.worktree.on_close.clone())
                .unwrap_or_default();
            state.set_value(val, cx);
        });
        self.project_hook_pre_merge.update(cx, |state, cx| {
            state.set_placeholder(
                global_hooks
                    .worktree
                    .pre_merge
                    .as_deref()
                    .unwrap_or("No global hook set"),
            );
            let val = project_hooks
                .as_ref()
                .and_then(|h| h.worktree.pre_merge.clone())
                .unwrap_or_default();
            state.set_value(val, cx);
        });
        self.project_hook_post_merge.update(cx, |state, cx| {
            state.set_placeholder(
                global_hooks
                    .worktree
                    .post_merge
                    .as_deref()
                    .unwrap_or("No global hook set"),
            );
            let val = project_hooks
                .as_ref()
                .and_then(|h| h.worktree.post_merge.clone())
                .unwrap_or_default();
            state.set_value(val, cx);
        });
        self.project_hook_before_worktree_remove
            .update(cx, |state, cx| {
                state.set_placeholder(
                    global_hooks
                        .worktree
                        .before_remove
                        .as_deref()
                        .unwrap_or("No global hook set"),
                );
                let val = project_hooks
                    .as_ref()
                    .and_then(|h| h.worktree.before_remove.clone())
                    .unwrap_or_default();
                state.set_value(val, cx);
            });
        self.project_hook_worktree_removed.update(cx, |state, cx| {
            state.set_placeholder(
                global_hooks
                    .worktree
                    .after_remove
                    .as_deref()
                    .unwrap_or("No global hook set"),
            );
            let val = project_hooks
                .as_ref()
                .and_then(|h| h.worktree.after_remove.clone())
                .unwrap_or_default();
            state.set_value(val, cx);
        });
        self.project_hook_on_rebase_conflict
            .update(cx, |state, cx| {
                state.set_placeholder(
                    global_hooks
                        .worktree
                        .on_rebase_conflict
                        .as_deref()
                        .unwrap_or("No global hook set"),
                );
                let val = project_hooks
                    .as_ref()
                    .and_then(|h| h.worktree.on_rebase_conflict.clone())
                    .unwrap_or_default();
                state.set_value(val, cx);
            });
        self.project_hook_on_dirty_worktree_close
            .update(cx, |state, cx| {
                state.set_placeholder(
                    global_hooks
                        .worktree
                        .on_dirty_close
                        .as_deref()
                        .unwrap_or("No global hook set"),
                );
                let val = project_hooks
                    .as_ref()
                    .and_then(|h| h.worktree.on_dirty_close.clone())
                    .unwrap_or_default();
                state.set_value(val, cx);
            });
        self.project_hook_terminal_on_create
            .update(cx, |state, cx| {
                state.set_placeholder(
                    global_hooks
                        .terminal
                        .on_create
                        .as_deref()
                        .unwrap_or("No global hook set"),
                );
                let val = project_hooks
                    .as_ref()
                    .and_then(|h| h.terminal.on_create.clone())
                    .unwrap_or_default();
                state.set_value(val, cx);
            });
        self.project_hook_terminal_on_close.update(cx, |state, cx| {
            state.set_placeholder(
                global_hooks
                    .terminal
                    .on_close
                    .as_deref()
                    .unwrap_or("No global hook set"),
            );
            let val = project_hooks
                .as_ref()
                .and_then(|h| h.terminal.on_close.clone())
                .unwrap_or_default();
            state.set_value(val, cx);
        });
        self.project_hook_terminal_shell_wrapper
            .update(cx, |state, cx| {
                state.set_placeholder(
                    global_hooks
                        .terminal
                        .shell_wrapper
                        .as_deref()
                        .unwrap_or("e.g. devcontainer exec -- {shell}"),
                );
                let val = project_hooks
                    .as_ref()
                    .and_then(|h| h.terminal.shell_wrapper.clone())
                    .unwrap_or_default();
                state.set_value(val, cx);
            });
    }

    /// Read the per-project hook input widgets and emit `ProjectHooksChanged`
    /// so the host dispatches `UpdateProjectHooks` to the daemon. Called on panel
    /// close and on project switch (not per keystroke — that would churn a full
    /// snapshot per character). Reading the input widgets (not the mirror) makes
    /// this robust against snapshots overwriting the mirror mid-edit; the daemon
    /// dirty-checks so an unchanged flush is a no-op.
    fn flush_project_hooks(&self, cx: &mut Context<Self>) {
        let Some(project_id) = self.selected_project_id.clone() else {
            return;
        };
        let on_open = opt_string(self.project_hook_project_open.read(cx).value());
        let on_close = opt_string(self.project_hook_project_close.read(cx).value());
        let wt_create = opt_string(self.project_hook_worktree_create.read(cx).value());
        let wt_close = opt_string(self.project_hook_worktree_close.read(cx).value());
        let pre_merge = opt_string(self.project_hook_pre_merge.read(cx).value());
        let post_merge = opt_string(self.project_hook_post_merge.read(cx).value());
        let before_remove = opt_string(self.project_hook_before_worktree_remove.read(cx).value());
        let after_remove = opt_string(self.project_hook_worktree_removed.read(cx).value());
        let on_rebase_conflict = opt_string(self.project_hook_on_rebase_conflict.read(cx).value());
        let on_dirty_close = opt_string(self.project_hook_on_dirty_worktree_close.read(cx).value());
        let term_on_create = opt_string(self.project_hook_terminal_on_create.read(cx).value());
        let term_on_close = opt_string(self.project_hook_terminal_on_close.read(cx).value());
        let shell_wrapper = opt_string(self.project_hook_terminal_shell_wrapper.read(cx).value());

        let hooks = okena_core::api::ApiHooksConfig {
            project: okena_core::api::ApiProjectHooks { on_open, on_close },
            terminal: okena_core::api::ApiTerminalHooks {
                on_create: term_on_create,
                on_close: term_on_close,
                shell_wrapper,
            },
            worktree: okena_core::api::ApiWorktreeHooks {
                on_create: wt_create,
                on_close: wt_close,
                pre_merge,
                post_merge,
                before_remove,
                after_remove,
                on_rebase_conflict,
                on_dirty_close,
            },
        };
        cx.emit(SettingsPanelEvent::ProjectHooksChanged {
            project_id,
            hooks: Box::new(hooks),
        });
    }

    fn render_content(&mut self, cx: &mut Context<Self>) -> impl IntoElement {
        let content = match &self.active_category {
            SettingsCategory::General => self.render_general(cx).into_any_element(),
            SettingsCategory::StartPage => self.render_start_page(cx).into_any_element(),
            SettingsCategory::Font => self.render_font(cx).into_any_element(),
            SettingsCategory::Terminal => self.render_terminal(cx).into_any_element(),
            SettingsCategory::Worktree => self.render_worktree(cx).into_any_element(),
            SettingsCategory::GitHub => self.render_github(cx).into_any_element(),
            SettingsCategory::Harness => self.render_harness(cx).into_any_element(),
            SettingsCategory::Library => self.render_library(cx),
            SettingsCategory::Tasks => self.render_tasks(cx).into_any_element(),
            SettingsCategory::Automations => self.render_automations(cx).into_any_element(),
            SettingsCategory::Hooks => self.render_hooks(cx).into_any_element(),
            SettingsCategory::Extensions => self.render_extensions(cx).into_any_element(),
            SettingsCategory::PairedDevices => self.render_paired_devices(cx).into_any_element(),
            SettingsCategory::AiProxy => self.render_ai_proxy(cx).into_any_element(),
            SettingsCategory::Extension(ext_id) => {
                self.render_extension_settings(ext_id.clone(), cx)
            }
        };

        let t = theme(cx);

        div()
            .relative()
            .flex_1()
            .min_w_0()
            .child(
                div()
                    .id("settings-content")
                    .size_full()
                    .overflow_y_scroll()
                    .track_scroll(&self.content_scroll)
                    .pb(px(16.0))
                    .child(content),
            )
            .child(vertical_scrollbar(
                "settings-content-scrollbar",
                &self.content_scroll,
                &t,
            ))
    }

    fn render_extension_settings(&mut self, ext_id: String, cx: &mut Context<Self>) -> AnyElement {
        // Lazily create and cache the extension's settings view
        if !self.extension_views.contains_key(&ext_id) {
            // Clone the factory out to avoid holding a borrow on cx
            let factory = cx.try_global::<ExtensionRegistry>().and_then(|registry| {
                registry
                    .extensions()
                    .iter()
                    .find(|ext| ext.manifest.id == ext_id)
                    .and_then(|ext| ext.settings_view.clone())
            });
            if let Some(factory) = factory {
                let view = factory(cx);
                self.extension_views.insert(ext_id.clone(), view);
            }
        }

        if let Some(view) = self.extension_views.get(&ext_id) {
            view.clone().into_any_element()
        } else {
            div().into_any_element()
        }
    }
}

pub enum SettingsPanelEvent {
    Close,
    /// The user edited a project's per-project hooks. Carries the (prefixed)
    /// project id + the full hook set; the host dispatches `UpdateProjectHooks`
    /// to the daemon, which owns the authoritative `ProjectData.hooks`.
    ProjectHooksChanged {
        project_id: String,
        // Boxed: the full hook set dwarfs the other variants and trips
        // `clippy::large_enum_variant` otherwise.
        hooks: Box<okena_core::api::ApiHooksConfig>,
    },
}

impl EventEmitter<SettingsPanelEvent> for SettingsPanel {}

impl Render for SettingsPanel {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let focus_handle = self.focus_handle.clone();

        if !focus_handle.contains_focused(window, cx) {
            window.focus(&focus_handle, cx);
        }
        let font_overlay = self.font_dropdown_open.and_then(|setting| {
            let bounds = match setting {
                FontSetting::Ui => self.ui_font_button_bounds,
                FontSetting::Terminal => self.terminal_font_button_bounds,
                FontSetting::File => self.file_font_button_bounds,
            }?;
            Some((setting, bounds))
        });

        modal_backdrop("settings-panel-backdrop", &t)
            .font_family(okena_ui::tokens::ui_font_family(cx))
            .track_focus(&focus_handle)
            .key_context("SettingsPanel")
            .items_center()
            .on_action(cx.listener(|this, _: &Cancel, _, cx| {
                if this.has_open_dropdown() {
                    this.close_all_dropdowns();
                    cx.notify();
                } else {
                    this.close(cx);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    if this.has_open_dropdown() {
                        this.close_all_dropdowns();
                        cx.notify();
                    } else {
                        this.close(cx);
                    }
                }),
            )
            .child(
                modal_content("settings-panel-modal", &t)
                    .relative()
                    .w(px(780.0))
                    .h(px(600.0))
                    // Header with project selector and edit button
                    .child(self.render_header(cx))
                    // Main body: sidebar + content
                    .child(
                        div()
                            .flex()
                            .flex_1()
                            .min_h_0()
                            .overflow_hidden()
                            .child(self.render_sidebar(cx))
                            .child(self.render_content(cx)),
                    )
                    // Footer
                    .child(self.render_footer(cx))
                    // Click-outside backdrop (covers the modal, under the dropdown)
                    .when(self.has_open_dropdown(), |modal| {
                        modal.child(
                            div()
                                .id("dropdown-backdrop")
                                .absolute()
                                .inset_0()
                                .on_mouse_down(
                                    MouseButton::Left,
                                    cx.listener(|this, _, _, cx| {
                                        this.close_all_dropdowns();
                                        cx.notify();
                                    }),
                                ),
                        )
                    })
                    // Dropdown overlays positioned below trigger button
                    .when_some(
                        self.project_dropdown_open
                            .then_some(self.project_button_bounds)
                            .flatten(),
                        |modal, bounds| {
                            modal.child(dropdown_anchored_below(
                                bounds,
                                self.render_project_dropdown_overlay(cx),
                            ))
                        },
                    )
                    .when_some(font_overlay, |modal, (setting, bounds)| {
                        let settings = settings_entity(cx).read(cx).settings.clone();
                        let current = match setting {
                            FontSetting::Ui => settings.ui_font_family.clone(),
                            FontSetting::Terminal => settings.font_family.clone(),
                            FontSetting::File => settings.file_font_family.clone(),
                        };
                        modal.child(dropdown_anchored_below(
                            bounds,
                            self.render_font_dropdown_overlay(setting, &current, cx),
                        ))
                    })
                    .when_some(
                        self.shell_dropdown_open
                            .then_some(self.shell_button_bounds)
                            .flatten(),
                        |modal, bounds| {
                            let current =
                                settings_entity(cx).read(cx).settings.default_shell.clone();
                            modal.child(dropdown_anchored_below(
                                bounds,
                                self.render_shell_dropdown_overlay(&current, cx),
                            ))
                        },
                    )
                    .when_some(
                        self.start_page_shell_dropdown_open
                            .then_some(self.start_page_shell_button_bounds)
                            .flatten(),
                        |modal, bounds| {
                            modal.child(dropdown_anchored_below(
                                bounds,
                                self.render_start_page_shell_overlay(cx),
                            ))
                        },
                    )
                    .when_some(
                        self.session_backend_dropdown_open
                            .then_some(self.session_backend_button_bounds)
                            .flatten(),
                        |modal, bounds| {
                            let current = settings_entity(cx).read(cx).settings.session_backend;
                            modal.child(dropdown_anchored_below(
                                bounds,
                                self.render_session_backend_dropdown_overlay(&current, cx),
                            ))
                        },
                    ),
            )
    }
}

impl_focusable!(SettingsPanel);
