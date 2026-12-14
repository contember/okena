use crate::action_dispatch::ActionDispatcher;
use crate::views::overlay_manager::{OverlayManager, OverlayManagerEvent};
use crate::views::overlays::diff_viewer::CommitNavigation;
use crate::views::overlays::file_viewer::{FilePosition, FileViewerScope};
use crate::views::overlays::project_inspector::ProjectInspectorContext;
use crate::workspace::requests::{
    FolderOverlay, FolderOverlayKind, OverlayRequest, ProjectOverlay, ProjectOverlayKind,
    SidebarRequest,
};
use crate::workspace::state::{LayoutNode, Workspace};
use gpui::*;

use okena_core::api::ActionRequest;
use okena_views_terminal::ActionDispatch;
use okena_workspace::settings::StartPageButton;

use super::WindowView;

/// Which space form a workbench request asked for. Separate from
/// `SpaceDialogMode` because the request carries an id and the dialog wants
/// the space itself, which is looked up here.
#[derive(Clone, Copy)]
pub(super) enum SpaceForm {
    Add,
    Rename,
    EditTasks,
    Delete,
}

fn start_page_shortcut_pane<'a>(
    layout: &'a LayoutNode,
    fullscreen_id: Option<&str>,
    focused_path: Option<&[usize]>,
) -> Option<&'a LayoutNode> {
    match fullscreen_id {
        Some(id) => layout
            .find_terminal_path(id)
            .and_then(|path| layout.get_at_path(&path)),
        None => layout.get_at_path(focused_path?),
    }
}

/// The window focus a Start Page command shortcut acts on.
#[derive(Clone, Copy, Default)]
struct StartPageShortcutFocus<'a> {
    /// Project and pane shown in Focus mode.
    fullscreen: Option<(&'a str, &'a str)>,
    /// Project and layout path of the focused pane.
    terminal: Option<(&'a str, &'a [usize])>,
    focused_project: Option<&'a str>,
}

/// Map a shortcut press to the project it targets and the launch to send.
///
/// `project_layout` returns `None` for an unknown project and `Some(None)` for
/// a project without panes.
fn start_page_shortcut_action<'a>(
    button: &StartPageButton,
    focus: StartPageShortcutFocus<'_>,
    project_layout: impl Fn(&str) -> Option<Option<&'a LayoutNode>>,
    show_start_page: bool,
) -> Option<Result<(String, ActionRequest), &'static str>> {
    let project_id = focus
        .fullscreen
        .map(|(project_id, _)| project_id)
        .or(focus.terminal.map(|(project_id, _)| project_id))
        .or(focus.focused_project)?;
    let node = match project_layout(project_id)? {
        Some(layout) => Some(start_page_shortcut_pane(
            layout,
            focus.fullscreen.map(|(_, pane_id)| pane_id),
            focus.terminal.map(|(_, path)| path),
        )?),
        None if show_start_page => None,
        None => return None,
    };

    let (terminal_id, page_id) = match node {
        Some(LayoutNode::Terminal {
            terminal_id: Some(terminal_id),
            ..
        }) => (Some(terminal_id), None),
        Some(node) => (None, Some(node.start_page()?.id.clone())),
        None => (None, None),
    };
    Some(button.launch().map(|(shell, command)| {
        let action = match terminal_id {
            Some(terminal_id) => ActionRequest::AddCommandTab {
                project_id: project_id.to_owned(),
                terminal_id: terminal_id.clone(),
                shell,
                command: command.unwrap_or_default(),
            },
            None => ActionRequest::LaunchStartPage {
                project_id: project_id.to_owned(),
                page_id,
                shell,
                command,
            },
        };
        (project_id.to_owned(), action)
    }))
}

impl WindowView {
    /// Open one of the space forms, resolving the space from the shared list
    /// the selector reads. A request naming a space that is gone is dropped:
    /// it was deleted between the click and the drain.
    pub(super) fn show_space_form(
        &mut self,
        space_id: Option<String>,
        form: SpaceForm,
        cx: &mut Context<Self>,
    ) {
        use crate::views::overlays::space_dialog::SpaceDialogMode;
        let Ok(client) = self.local_daemon_action_client(cx) else {
            return;
        };
        let space = space_id.and_then(|id| {
            okena_workspace::spaces_state::spaces(cx)
                .into_iter()
                .find(|s| s.id == id)
        });
        let mode = match (form, space) {
            (SpaceForm::Add, _) => SpaceDialogMode::Add,
            (SpaceForm::Rename, Some(space)) => SpaceDialogMode::Rename { space },
            (SpaceForm::EditTasks, Some(space)) => SpaceDialogMode::EditTasks { space },
            (SpaceForm::Delete, Some(space)) => SpaceDialogMode::Delete { space },
            (_, None) => return,
        };
        self.overlay_manager
            .update(cx, |overlays, cx| overlays.show_space_dialog(client, mode, cx));
    }

    /// Switch to the next (`+1`) or previous (`-1`) space, wrapping.
    pub(super) fn step_space(&mut self, by: i32, cx: &mut Context<Self>) {
        self.dispatch_space_action(okena_core::api::ActionRequest::SpaceStep { by }, cx);
    }

    /// Jump to the `n`th space, counting from 1. Past the end does nothing —
    /// Cmd+5 with four spaces should not land somewhere arbitrary.
    pub(super) fn switch_to_nth_space(&mut self, n: u32, cx: &mut Context<Self>) {
        self.dispatch_space_action(okena_core::api::ActionRequest::SpaceActivateNth { n }, cx);
    }

    /// Send a space action to the local daemon, which owns which space is
    /// showing. Silent when the daemon is unreachable: a shortcut that raised
    /// a toast on every press while reconnecting would be worse than one that
    /// did nothing.
    fn dispatch_space_action(
        &mut self,
        action: okena_core::api::ActionRequest,
        cx: &mut Context<Self>,
    ) {
        let Some(manager) = self.remote_manager.clone() else {
            return;
        };
        manager.update(cx, |manager, cx| {
            manager.send_action(
                okena_transport::client::LOCAL_DAEMON_CONNECTION_ID,
                action,
                cx,
            );
        });
    }

    /// Open or close the agent launcher, from the sidebar's + or its shortcut.
    pub(super) fn toggle_agent_launcher(&mut self, cx: &mut Context<Self>) {
        match self.local_daemon_action_client(cx) {
            Ok(client) => self
                .overlay_manager
                .update(cx, |om, cx| om.toggle_agent_launcher(client, cx)),
            Err(error) => crate::views::panels::toast::ToastManager::error(error, cx),
        }
    }

    /// Open the agent studio on `project_id` (with `for_change`, on the
    /// session driving its change) over the main area. Through the daemon
    /// that owns the session, so a devbox session reads the devbox.
    pub(super) fn open_agent_studio(
        &mut self,
        project_id: String,
        for_change: bool,
        cx: &mut Context<Self>,
    ) {
        let connection = self
            .workspace
            .read(cx)
            .project(&project_id)
            .and_then(|p| p.connection_id.clone());
        let client = connection
            .as_deref()
            .and_then(|c| self.remote_params("", c, cx).map(|(client, _)| client))
            .map(Ok)
            .unwrap_or_else(|| self.local_daemon_action_client(cx));
        let client = match client {
            Ok(client) => client,
            Err(e) => {
                crate::views::panels::toast::ToastManager::error(
                    format!("Could not open the studio: {e}"),
                    cx,
                );
                return;
            }
        };
        let ctx = crate::views::agent_session::InfoPanelContext {
            client,
            request_broker: self.request_broker.clone(),
            workspace: self.workspace.clone(),
            focus_manager: self.focus_manager.clone(),
            window_id: self.window_id,
            terminals: self.terminals.clone(),
            remote_manager: self.remote_manager.clone(),
        };
        let centre = if for_change {
            crate::views::agent_studio::AgentStudio::for_change(&project_id, &ctx, cx)
        } else {
            project_id
        };
        let show_empty = self.studio_show_empty;
        let studio = cx.new(|cx| {
            crate::views::agent_studio::AgentStudio::new(centre, ctx, show_empty, cx)
        });
        self.host_studio(studio, cx);
    }

    /// Open the project studio on `centre`, read from the machine the
    /// project's run is on.
    pub(super) fn open_project_studio(
        &mut self,
        connection_id: Option<String>,
        centre: okena_core::project_studio::StudioCentre,
        cx: &mut Context<Self>,
    ) {
        let client = match connection_id.as_deref() {
            Some(connection)
                if connection != okena_transport::client::LOCAL_DAEMON_CONNECTION_ID =>
            {
                okena_workspace::extensions_state::extensions_entity(cx)
                    .and_then(|e| e.read(cx).client(connection))
                    .ok_or_else(|| format!("{connection} is not connected"))
            }
            _ => self.local_daemon_action_client(cx),
        };
        let client = match client {
            Ok(client) => client,
            Err(e) => {
                crate::views::panels::toast::ToastManager::error(
                    format!("Could not open the studio: {e}"),
                    cx,
                );
                return;
            }
        };
        let ctx = crate::views::agent_session::InfoPanelContext {
            client,
            request_broker: self.request_broker.clone(),
            workspace: self.workspace.clone(),
            focus_manager: self.focus_manager.clone(),
            window_id: self.window_id,
            terminals: self.terminals.clone(),
            remote_manager: self.remote_manager.clone(),
        };
        let show_empty = self.studio_show_empty;
        let studio = cx.new(|cx| {
            crate::views::agent_studio::AgentStudio::for_project(centre, ctx, show_empty, cx)
        });
        self.host_studio(studio, cx);
    }

    /// Show `studio` over the main area, and drop it when it closes.
    fn host_studio(
        &mut self,
        studio: Entity<crate::views::agent_studio::AgentStudio>,
        cx: &mut Context<Self>,
    ) {
        cx.subscribe(
            &studio,
            |this, studio, event: &crate::views::agent_studio::AgentStudioEvent, cx| match event {
                crate::views::agent_studio::AgentStudioEvent::Close => {
                    if this.agent_studio.as_ref() == Some(&studio) {
                        // Leave on the session the studio was showing. A
                        // project studio has none: stay where it was opened.
                        let centre = studio.read(cx).project_id().to_string();
                        this.agent_studio = None;
                        if !centre.is_empty() {
                            this.studio_seen_focus = Some(centre.clone());
                            crate::views::components::project_nav::focus_project(
                                &this.workspace,
                                &this.focus_manager,
                                this.window_id,
                                &centre,
                                cx,
                            );
                        }
                        cx.notify();
                    }
                }
                crate::views::agent_studio::AgentStudioEvent::Left => {
                    if this.agent_studio.as_ref() == Some(&studio) {
                        this.agent_studio = None;
                        cx.notify();
                    }
                }
                crate::views::agent_studio::AgentStudioEvent::ShowEmpty(show) => {
                    this.studio_show_empty = *show;
                }
            },
        )
        .detach();
        self.studio_seen_focus = self.focus_manager.read(cx).focused_project_id().cloned();
        self.agent_studio = Some(studio);
        self.focus_agent_studio = true;
        cx.notify();
    }

    pub(super) fn local_daemon_action_client(
        &self,
        cx: &Context<Self>,
    ) -> Result<okena_transport::remote_action::RemoteActionClient, String> {
        let manager = self
            .remote_manager
            .as_ref()
            .ok_or_else(|| "Local daemon connection is unavailable".to_string())?
            .read(cx);
        let config = manager
            .connections()
            .into_iter()
            .find(|(config, _, _)| config.id == okena_transport::client::LOCAL_DAEMON_CONNECTION_ID)
            .map(|(config, _, _)| config.clone())
            .ok_or_else(|| "Local daemon connection is unavailable".to_string())?;
        let token = config
            .effective_auth_token()
            .ok_or_else(|| "Local daemon authentication is unavailable".to_string())?;
        Ok(okena_transport::remote_action::RemoteActionClient::new(
            config, token,
        ))
    }

    /// Open the orchestrator of the daemon behind `connection_id` and focus
    /// its session. The daemon starts it when none is open, so the session
    /// may reach this window's mirror a moment after the reply: focusing
    /// waits for it, briefly.
    pub(super) fn open_orchestrator(&mut self, connection_id: String, cx: &mut Context<Self>) {
        use crate::workspace::toast::ToastManager;
        let Some((client, _)) = self.remote_params("", &connection_id, cx) else {
            ToastManager::error("That machine is not connected", cx);
            return;
        };
        let workspace = self.workspace.clone();
        let focus_manager = self.focus_manager.clone();
        let window_id = self.window_id;
        cx.spawn(async move |_this, cx| {
            let result = cx
                .background_executor()
                .spawn(async move { client.post_action(ActionRequest::OrchestratorOpen) })
                .await;
            let id = match result {
                Ok(Some(reply)) => reply["project_id"].as_str().map(str::to_string),
                Ok(None) => None,
                Err(e) => {
                    cx.update(|cx| {
                        ToastManager::error(format!("Could not open the orchestrator: {e}"), cx)
                    });
                    return;
                }
            };
            let Some(id) = id else { return };
            let id = okena_transport::client::make_prefixed_id(&connection_id, &id);
            for _ in 0..30 {
                let shown = cx.update(|cx| {
                    let known = workspace.read(cx).project(&id).is_some();
                    if known {
                        crate::views::components::project_nav::focus_project(
                            &workspace,
                            &focus_manager,
                            window_id,
                            &id,
                            cx,
                        );
                    }
                    known
                });
                if shown {
                    return;
                }
                cx.background_executor()
                    .timer(std::time::Duration::from_millis(100))
                    .await;
            }
        })
        .detach();
    }

    /// Resolve the local daemon's HTTP endpoint + bearer token, for the views
    /// that talk to its protected REST API directly (pairing, paired devices).
    /// `None` while the local daemon connection has not been established.
    pub(super) fn local_daemon_endpoint(
        &self,
        cx: &Context<Self>,
    ) -> Option<okena_remote_server::local::DaemonEndpoint> {
        let manager = self.remote_manager.as_ref()?.read(cx);
        let config = manager
            .connections()
            .into_iter()
            .find(|(config, _, _)| config.id == okena_transport::client::LOCAL_DAEMON_CONNECTION_ID)
            .map(|(config, _, _)| config)?;
        Some(okena_remote_server::local::DaemonEndpoint {
            host: config.host.clone(),
            port: config.port,
            token: config.effective_auth_token()?,
            local_endpoint: config.local_endpoint.clone(),
        })
    }

    /// Build an ActionDispatcher for the given project. Returns `None` if the
    /// project is unknown or its daemon connection is unavailable.
    pub(super) fn dispatcher_for_project(
        &self,
        project_id: &str,
        cx: &Context<Self>,
    ) -> Option<ActionDispatcher> {
        crate::action_dispatch::dispatcher_for_project(
            project_id,
            self.window_id,
            &self.workspace,
            &self.focus_manager,
            &self.remote_manager,
            cx,
        )
    }

    /// Build an ActionDispatcher for a folder. Folders carry no project to
    /// resolve a connection from, so extract the connection id from the folder
    /// id (`remote:<conn>:<id>` → `<conn>`, falling back to the local daemon for
    /// an unprefixed id) and target that connection directly. The dispatcher's
    /// `dispatch` strips the prefixed folder id automatically. Returns `None` if
    /// the remote manager is unavailable.
    pub(super) fn dispatcher_for_folder(
        &self,
        folder_id: &str,
        _cx: &Context<Self>,
    ) -> Option<ActionDispatcher> {
        let conn_id = folder_id
            .strip_prefix("remote:")
            .and_then(|r| r.split(':').next())
            .unwrap_or(okena_transport::client::LOCAL_DAEMON_CONNECTION_ID);
        crate::action_dispatch::dispatcher_for_connection(
            conn_id,
            self.window_id,
            &self.workspace,
            &self.focus_manager,
            &self.remote_manager,
        )
    }

    /// Resolve the shared action client and daemon-side id for a project.
    pub(super) fn remote_params(
        &self,
        project_id: &str,
        connection_id: &str,
        cx: &Context<Self>,
    ) -> Option<(okena_transport::remote_action::RemoteActionClient, String)> {
        project_action_client(
            self.remote_manager.as_ref()?.read(cx),
            project_id,
            connection_id,
        )
    }

    /// Build a GitProvider for the given project (served by the local daemon).
    pub(super) fn build_git_provider(
        &self,
        project_id: &str,
        cx: &Context<Self>,
    ) -> Option<std::sync::Arc<dyn crate::views::overlays::diff_viewer::provider::GitProvider>>
    {
        use crate::views::overlays::diff_viewer::provider::RemoteGitProvider;
        let ws = self.workspace.read(cx);
        let project = ws.project(project_id)?;
        let conn_id = project.connection_id.as_ref()?;
        let (client, actual_id) = self.remote_params(project_id, conn_id, cx)?;
        Some(std::sync::Arc::new(RemoteGitProvider::new(
            client,
            actual_id,
            project.path.clone(),
        )))
    }

    /// Resolve the focused terminal_id from this window's focus_manager and the
    /// project layout. Returns (project_id, terminal_id) or None if no terminal
    /// is focused or the path doesn't lead to a Terminal node with an assigned id.
    pub(super) fn focused_terminal_id(&self, cx: &Context<Self>) -> Option<(String, String)> {
        let state = self.focus_manager.read(cx).focused_terminal_state()?;
        let ws = self.workspace.read(cx);
        let project = ws.project(&state.project_id)?;
        let layout = project.layout.as_ref()?;
        let node = layout.get_at_path(&state.layout_path)?;
        if let LayoutNode::Terminal {
            terminal_id: Some(id),
            ..
        } = node
        {
            Some((state.project_id, id.clone()))
        } else {
            None
        }
    }

    pub(super) fn run_start_page_command_shortcut(&self, shortcut: &str, cx: &mut Context<Self>) {
        if self.focus_manager.read(cx).is_modal() {
            cx.propagate();
            return;
        }
        let (project_id, action) = match self.start_page_shortcut_request(shortcut, cx) {
            Some(Ok(request)) => request,
            Some(Err(error)) => {
                okena_workspace::toast::ToastManager::error(error, cx);
                return;
            }
            None => {
                cx.propagate();
                return;
            }
        };
        if let Some(dispatcher) = self.dispatcher_for_project(&project_id, cx) {
            dispatcher.dispatch(action, cx);
        }
    }

    fn start_page_shortcut_request(
        &self,
        shortcut: &str,
        cx: &Context<Self>,
    ) -> Option<Result<(String, ActionRequest), &'static str>> {
        let settings = crate::settings::settings_entity(cx);
        let settings = &settings.read(cx).settings;
        let button = crate::keybindings::start_page_button_for_shortcut(
            shortcut,
            &settings.start_page_buttons,
            cx,
        )?;
        let fm = self.focus_manager.read(cx);
        let terminal = fm.focused_terminal_state();
        let focus = StartPageShortcutFocus {
            fullscreen: fm.fullscreen_state(),
            terminal: terminal
                .as_ref()
                .map(|state| (state.project_id.as_str(), state.layout_path.as_slice())),
            focused_project: fm.focused_project_id().map(String::as_str),
        };
        let workspace = self.workspace.read(cx);
        start_page_shortcut_action(
            button,
            focus,
            |project_id| {
                workspace
                    .project(project_id)
                    .map(|project| project.layout.as_ref())
            },
            settings.show_start_page,
        )
    }

    /// Paste a "Send to Terminal" payload into `target` — or, when the sender
    /// named no target, into the currently focused terminal.
    ///
    /// Resolves the receiving terminal's working directory (OSC 7-reported, else
    /// the PTY's initial cwd) and formats the payload relative to it before
    /// sending. Always wrapped in bracketed-paste sequences — see
    /// `Terminal::send_paste_force_bracketed` for rationale on why we don't
    /// trust the tracked DECSET 2004 mode flag. Toasts a warning if no
    /// terminal is focused.
    fn send_payload_to_terminal(
        &self,
        payload: okena_core::send_payload::SendPayload,
        target: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let terminal_id = match target {
            Some(id) => id,
            None => {
                let Some((_project_id, id)) = self.focused_terminal_id(cx) else {
                    okena_workspace::toast::ToastManager::warning(
                        "No active terminal to send selection to",
                        cx,
                    );
                    return;
                };
                id
            }
        };
        let terminals = self.terminals.lock();
        if let Some(terminal) = terminals.get(&terminal_id) {
            let cwd = terminal.current_cwd();
            let cwd_path = std::path::Path::new(&cwd);
            let text = payload.format(Some(cwd_path));
            if !text.is_empty() {
                terminal.send_paste_force_bracketed(&text);
            }
        }
    }

    /// Build a daemon filesystem provider rooted at the project's path.
    fn build_project_fs(
        &self,
        project_id: &str,
        cx: &Context<Self>,
    ) -> Option<std::sync::Arc<dyn okena_files::project_fs::ProjectFs>> {
        let ws = self.workspace.read(cx);
        let project = ws.project(project_id)?;
        let conn_id = project.connection_id.as_ref()?;
        let (client, _) = self.remote_params(project_id, conn_id, cx)?;
        Some(std::sync::Arc::new(
            okena_files::project_fs::RemotePathFs::new_unresolved(
                client,
                project.name.clone(),
                project.path.clone(),
            ),
        ))
    }

    fn open_terminal_path(
        &self,
        project_id: &str,
        terminal_id: &str,
        path: String,
        line: Option<u32>,
        column: Option<u32>,
        cx: &mut Context<Self>,
    ) {
        let Some(connection_id) = self
            .workspace
            .read(cx)
            .project(project_id)
            .and_then(|project| project.connection_id.clone())
        else {
            okena_workspace::toast::ToastManager::error(
                "The file's daemon connection is unavailable",
                cx,
            );
            return;
        };
        let Some((client, actual_project_id)) = self.remote_params(project_id, &connection_id, cx)
        else {
            okena_workspace::toast::ToastManager::error(
                "The file's daemon connection is unavailable",
                cx,
            );
            return;
        };
        let Some(inspector_context) = self.build_project_inspector_context(project_id, cx) else {
            okena_workspace::toast::ToastManager::error(
                "Cannot create the project file provider",
                cx,
            );
            return;
        };
        let actual_terminal_id = okena_transport::client::strip_prefix(terminal_id, &connection_id);
        let overlay_manager = self.overlay_manager.clone();
        let line = line.and_then(|value| usize::try_from(value).ok());
        let column = column.and_then(|value| usize::try_from(value).ok());
        cx.spawn(async move |_this, cx| {
            let request_path = path.clone();
            let action_client = client.clone();
            let action_terminal_id = actual_terminal_id.clone();
            let action_project_id = actual_project_id.clone();
            let result: Result<
                (
                    okena_core::api::ResolvedPath,
                    Option<okena_core::api::ResolvedPath>,
                ),
                String,
            > = cx
                .background_executor()
                .spawn(async move {
                    let value = action_client
                        .post_action(ActionRequest::ResolveTerminalPath {
                            terminal_id: action_terminal_id,
                            path: request_path,
                        })?
                        .ok_or_else(|| "Missing resolved path response".to_string())?;
                    let path = serde_json::from_value::<okena_core::api::ResolvedPath>(value)
                        .map_err(|error| format!("Invalid resolved path response: {error}"))?;
                    if path.kind == okena_core::api::ResolvedPathKind::File
                        && path.project_id.as_deref() == Some(action_project_id.as_str())
                        && path.relative_path.is_some()
                    {
                        return Ok((path, None));
                    }
                    if path.kind == okena_core::api::ResolvedPathKind::Directory {
                        return Ok((path.clone(), Some(path)));
                    }
                    let parent = path
                        .breadcrumbs
                        .iter()
                        .rev()
                        .nth(1)
                        .ok_or_else(|| "Resolved file has no parent directory".to_string())?;
                    let value = action_client
                        .post_action(ActionRequest::ResolvePath {
                            path: parent.canonical_path.clone(),
                        })?
                        .ok_or_else(|| "Missing parent directory response".to_string())?;
                    let scope = serde_json::from_value::<okena_core::api::ResolvedPath>(value)
                        .map_err(|error| format!("Invalid parent directory response: {error}"))?;
                    Ok((path, Some(scope)))
                })
                .await;
            match result {
                Ok((path, None)) => {
                    let relative_path = path.relative_path.unwrap_or_default();
                    overlay_manager.update(cx, |manager, cx| {
                        manager.show_file_viewer_at(
                            inspector_context,
                            relative_path,
                            FilePosition { line, column },
                            cx,
                        );
                    });
                }
                Ok((path, Some(scope))) => {
                    let relative_path =
                        (path.kind == okena_core::api::ResolvedPathKind::File).then_some(path.name);
                    let fs = std::sync::Arc::new(okena_files::project_fs::RemotePathFs::new(
                        client, scope,
                    ));
                    overlay_manager.update(cx, |manager, cx| {
                        manager.show_path_browser(
                            relative_path,
                            fs,
                            FilePosition { line, column },
                            cx,
                        );
                    });
                }
                Err(error) => {
                    cx.update(|cx| {
                        okena_workspace::toast::ToastManager::error(
                            format!("Cannot open path: {error}"),
                            cx,
                        );
                    });
                }
            }
        })
        .detach();
    }

    /// Evict cached project inspectors for projects that no longer exist.
    ///
    /// Rebuilds the set of `ProjectFs::project_id()` keys from the current
    /// workspace projects (using the same `build_project_fs` path that seeds
    /// the cache, so keys match exactly) and hands it to the OverlayManager,
    /// which drops any cached inspector whose project is gone. Called from the
    /// workspace observer so closing a project releases its viewers.
    pub(super) fn prune_project_inspector_cache(&self, cx: &mut Context<Self>) {
        let project_ids: Vec<String> = self
            .workspace
            .read(cx)
            .projects()
            .iter()
            .map(|p| p.id.clone())
            .collect();
        let valid_keys: std::collections::HashSet<String> = project_ids
            .iter()
            .filter_map(|id| self.build_project_fs(id, cx).map(|fs| fs.project_id()))
            .collect();
        self.overlay_manager.update(cx, |om, cx| {
            om.prune_project_inspector_cache(&valid_keys, cx);
        });
    }

    /// Build a BlameProvider for the given project (served by the local daemon).
    /// Returns `None` only when project lookup fails — the provider itself
    /// surfaces non-git / not-tracked errors at call time.
    pub(super) fn build_blame_provider(
        &self,
        project_id: &str,
        cx: &Context<Self>,
    ) -> Option<std::sync::Arc<dyn okena_files::blame::BlameProvider>> {
        let ws = self.workspace.read(cx);
        let project = ws.project(project_id)?;
        let conn_id = project.connection_id.as_ref()?;
        let (client, actual_id) = self.remote_params(project_id, conn_id, cx)?;
        Some(std::sync::Arc::new(
            okena_views_git::blame::RemoteBlameProvider::new(client, actual_id),
        ))
    }

    /// Build the file-viewer scope for a project: its filesystem plus the git
    /// providers behind blame and history. `None` when the project has no
    /// usable filesystem provider.
    pub(super) fn build_file_viewer_scope(
        &self,
        project_id: &str,
        cx: &Context<Self>,
    ) -> Option<FileViewerScope> {
        Some(FileViewerScope {
            project_fs: self.build_project_fs(project_id, cx)?,
            blame_provider: self.build_blame_provider(project_id, cx),
            history_provider: self.build_file_history_provider(project_id, cx),
        })
    }

    pub(super) fn build_project_inspector_context(
        &self,
        project_id: &str,
        cx: &Context<Self>,
    ) -> Option<ProjectInspectorContext> {
        Some(ProjectInspectorContext {
            project_id: project_id.to_string(),
            file_scope: self.build_file_viewer_scope(project_id, cx)?,
            git_provider: self.build_git_provider(project_id, cx)?,
        })
    }

    pub(super) fn build_file_history_provider(
        &self,
        project_id: &str,
        cx: &Context<Self>,
    ) -> Option<std::sync::Arc<dyn okena_files::history::FileHistoryProvider>> {
        let ws = self.workspace.read(cx);
        let project = ws.project(project_id)?;
        let conn_id = project.connection_id.as_ref()?;
        let (client, actual_id) = self.remote_params(project_id, conn_id, cx)?;
        Some(std::sync::Arc::new(
            okena_views_git::history::RemoteFileHistoryProvider::new(client, actual_id),
        ))
    }
}

impl WindowView {
    /// Handle events from the OverlayManager that require WindowView access.
    /// Handle a click on a toast action button (soft-close undo / close-now).
    pub(super) fn handle_toast_action(
        &mut self,
        _: Entity<crate::views::panels::toast::ToastOverlay>,
        event: &crate::views::panels::toast::ToastActionEvent,
        cx: &mut Context<Self>,
    ) {
        use crate::soft_close::{
            KILL_PREFIX, RESTART_DAEMON_CANCEL_PREFIX, RESTART_DAEMON_CONFIRM_PREFIX, UNDO_PREFIX,
            WHATS_NEW_OPEN_ACTION, decode_action,
        };
        use crate::workspace::toast::ToastManager;

        if event.action_id == WHATS_NEW_OPEN_ACTION {
            ToastManager::dismiss(&event.toast_id, cx);
            self.overlay_manager
                .update(cx, |om, cx| om.open_whats_new(cx));
            return;
        }

        // Restart-daemon confirmation toast: dismiss either way, and run the
        // restart only on confirm. Checked first since these action ids carry no
        // `:project:terminal` payload (so the soft-close decoders skip them).
        if event.action_id == RESTART_DAEMON_CONFIRM_PREFIX {
            ToastManager::dismiss(&event.toast_id, cx);
            self.perform_restart_daemon(cx);
            return;
        }
        if event.action_id == RESTART_DAEMON_CANCEL_PREFIX {
            ToastManager::dismiss(&event.toast_id, cx);
            return;
        }
        // Closing an agent's pane asks first; the held close goes on only on
        // confirm.
        // An agent asked an extension for something destructive.
        if crate::views::extension_agents::is_confirm_action(&event.action_id) {
            crate::views::extension_agents::answer(&event.toast_id, &event.action_id, cx);
            return;
        }
        if event.action_id == crate::agent_close::CONFIRM_ACTION
            || event.action_id == crate::agent_close::CANCEL_ACTION
        {
            crate::agent_close::answer(
                &event.toast_id,
                event.action_id == crate::agent_close::CONFIRM_ACTION,
                cx,
            );
            return;
        }
        // The daemon owns the grace deadlines + kept-alive PTYs, so dispatch the
        // undo/finalize to it (the project_id from `decode_action` is the
        // connection-prefixed id, so `dispatcher_for_project` resolves it; the
        // daemon does the alive-check + kill). The GUI mirror must not mutate
        // these directly.
        if let Some((project_id, terminal_id)) = decode_action(&event.action_id, UNDO_PREFIX) {
            if let Some(dispatcher) = self.dispatcher_for_project(&project_id, cx) {
                dispatcher.dispatch(ActionRequest::UndoSoftClose { terminal_id }, cx);
            }
            ToastManager::dismiss(&event.toast_id, cx);
        } else if let Some((project_id, terminal_id)) = decode_action(&event.action_id, KILL_PREFIX)
        {
            if let Some(dispatcher) = self.dispatcher_for_project(&project_id, cx) {
                dispatcher.dispatch(ActionRequest::CloseTerminalNow { terminal_id }, cx);
            }
            ToastManager::dismiss(&event.toast_id, cx);
        }
    }

    pub(super) fn handle_overlay_manager_event(
        &mut self,
        _: Entity<OverlayManager>,
        event: &OverlayManagerEvent,
        cx: &mut Context<Self>,
    ) {
        match event {
            OverlayManagerEvent::SessionAction(action) => {
                // Sessions are workspace-global and the daemon owns the session
                // files + authoritative state, so route to the local daemon
                // connection directly (no project to resolve a dispatcher from).
                self.dispatch_to_local_daemon(action.clone(), cx);
            }
            OverlayManagerEvent::ProjectHooksChanged { project_id, hooks } => {
                // The settings panel edited a project's hooks. Route through the
                // project's dispatcher so the remote id prefix is stripped before
                // the daemon (the authoritative owner) applies them.
                if let Some(dispatcher) = self.dispatcher_for_project(project_id, cx) {
                    dispatcher.dispatch(
                        ActionRequest::UpdateProjectHooks {
                            project_id: project_id.clone(),
                            hooks: Box::new(hooks.clone()),
                        },
                        cx,
                    );
                }
            }
            OverlayManagerEvent::WorktreeCreateRequested {
                project_id,
                branch,
                create_branch,
            } => {
                // The daemon creates the worktree, its project and its terminals;
                // they mirror back. No local mirror mutation or PTY spawn here.
                if let Some(dispatcher) = self.dispatcher_for_project(project_id, cx) {
                    dispatcher.dispatch(
                        ActionRequest::CreateWorktree {
                            project_id: project_id.clone(),
                            branch: branch.clone(),
                            create_branch: *create_branch,
                            window: None,
                            layout: None,
                            terminal_name: None,
                            wait: false,
                            start_page: false,
                        },
                        cx,
                    );
                }
            }
            OverlayManagerEvent::ShellSelected {
                shell_type,
                project_id,
                terminal_id,
            } => {
                self.switch_terminal_shell(project_id, terminal_id, shell_type.clone(), cx);
            }
            OverlayManagerEvent::AddTerminal { project_id } => {
                if let Some(dispatcher) = self.dispatcher_for_project(project_id, cx) {
                    dispatcher.dispatch(
                        ActionRequest::CreateTerminal {
                            start_page: false,
                            project_id: project_id.clone(),
                        },
                        cx,
                    );
                }
            }
            OverlayManagerEvent::CreateWorktree { project_id } => {
                let params = self
                    .workspace
                    .read(cx)
                    .project(project_id)
                    .and_then(|project| project.connection_id.clone())
                    .and_then(|connection_id| self.remote_params(project_id, &connection_id, cx));
                if let Some(params) = params {
                    self.overlay_manager.update(cx, |om, cx| {
                        om.show_worktree_dialog(project_id.clone(), params, cx);
                    });
                }
            }
            OverlayManagerEvent::RenameProject {
                project_id,
                project_name,
            } => {
                self.request_broker.update(cx, |broker, cx| {
                    broker.push_sidebar_request(
                        SidebarRequest::RenameProject {
                            project_id: project_id.clone(),
                            project_name: project_name.clone(),
                        },
                        cx,
                    );
                });
            }
            OverlayManagerEvent::RenameDirectory {
                project_id,
                project_path,
            } => {
                self.overlay_manager.update(cx, |om, cx| {
                    om.show_rename_directory_dialog(project_id.clone(), project_path.clone(), cx);
                });
            }
            OverlayManagerEvent::ChangeProjectPath {
                project_id,
                project_path,
                shares_local_filesystem,
            } => {
                self.overlay_manager.update(cx, |om, cx| {
                    om.show_change_path_dialog(
                        project_id.clone(),
                        project_path.clone(),
                        *shares_local_filesystem,
                        cx,
                    );
                });
            }
            OverlayManagerEvent::CloseWorktree { project_id } => {
                let params = self
                    .workspace
                    .read(cx)
                    .project(project_id)
                    .and_then(|p| p.connection_id.clone())
                    .and_then(|cid| self.remote_params(project_id, &cid, cx));
                if let Some(params) = params {
                    self.overlay_manager.update(cx, |om, cx| {
                        om.show_close_worktree_dialog(project_id.clone(), params, cx);
                    });
                }
            }
            OverlayManagerEvent::ManageWorktrees {
                project_id,
                position,
            } => {
                let params = self
                    .workspace
                    .read(cx)
                    .project(project_id)
                    .and_then(|p| p.connection_id.clone())
                    .and_then(|cid| self.remote_params(project_id, &cid, cx));
                if let Some(params) = params {
                    self.overlay_manager.update(cx, |om, cx| {
                        om.show_worktree_list(project_id.clone(), *position, params, cx);
                    });
                }
            }
            OverlayManagerEvent::DeleteProject { project_id } => {
                // The daemon owns the project: dispatch DeleteProject and let the
                // removal (incl. hook terminals) mirror back. The GUI must not
                // mutate its read-only mirror directly.
                if let Some(dispatcher) = self.dispatcher_for_project(project_id, cx) {
                    dispatcher.dispatch(
                        ActionRequest::DeleteProject {
                            project_id: project_id.clone(),
                        },
                        cx,
                    );
                }
            }
            OverlayManagerEvent::ToggleProjectPinned { project_id } => {
                // The daemon owns the authoritative `pinned` flag: dispatch and
                // let the new state mirror back.
                if let Some(dispatcher) = self.dispatcher_for_project(project_id, cx) {
                    dispatcher.dispatch(
                        ActionRequest::ToggleProjectPinned {
                            project_id: project_id.clone(),
                        },
                        cx,
                    );
                }
            }
            OverlayManagerEvent::DeleteFolder { folder_id } => {
                // Folders are owned by the daemon; resolve the connection from
                // the folder id and dispatch DeleteFolder. The removal mirrors
                // back.
                if let Some(dispatcher) = self.dispatcher_for_folder(folder_id, cx) {
                    dispatcher.dispatch(
                        ActionRequest::DeleteFolder {
                            folder_id: folder_id.clone(),
                        },
                        cx,
                    );
                }
            }
            OverlayManagerEvent::RenameDirectoryConfirmed {
                project_id,
                new_name,
            } => {
                if let Some(dispatcher) = self.dispatcher_for_project(project_id, cx) {
                    dispatcher.dispatch(
                        ActionRequest::RenameProjectDirectory {
                            project_id: project_id.clone(),
                            new_name: new_name.clone(),
                        },
                        cx,
                    );
                }
            }
            OverlayManagerEvent::ChangeProjectPathConfirmed {
                project_id,
                new_path,
            } => {
                if let Some(dispatcher) = self.dispatcher_for_project(project_id, cx) {
                    dispatcher.dispatch(
                        ActionRequest::ChangeProjectPath {
                            project_id: project_id.clone(),
                            new_path: new_path.clone(),
                        },
                        cx,
                    );
                }
            }
            OverlayManagerEvent::AddDiscoveredWorktree {
                parent_project_id,
                worktree_path,
                branch,
            } => {
                // The daemon owns the project list: dispatch
                // AddDiscoveredWorktree (resolving the connection from the
                // parent project) and let the new worktree project mirror back.
                if let Some(dispatcher) = self.dispatcher_for_project(parent_project_id, cx) {
                    dispatcher.dispatch(
                        ActionRequest::AddDiscoveredWorktree {
                            parent_project_id: parent_project_id.clone(),
                            worktree_path: worktree_path.clone(),
                            branch: branch.clone(),
                            start_page: false,
                        },
                        cx,
                    );
                }
            }
            OverlayManagerEvent::ConfigureHooks { project_id } => {
                let endpoint = self.local_daemon_endpoint(cx);
                self.overlay_manager.update(cx, |om, cx| {
                    om.show_settings_for_project(project_id.clone(), endpoint, cx);
                });
            }
            OverlayManagerEvent::ReloadServices { project_id } => {
                if let Some(dispatcher) = self.dispatcher_for_project(project_id, cx) {
                    dispatcher.dispatch(
                        okena_core::api::ActionRequest::ReloadServices {
                            project_id: project_id.clone(),
                        },
                        cx,
                    );
                }
            }
            OverlayManagerEvent::QuickCreateWorktree { project_id } => {
                self.request_broker.update(cx, |broker, cx| {
                    broker.push_sidebar_request(
                        crate::workspace::requests::SidebarRequest::QuickCreateWorktree {
                            project_id: project_id.clone(),
                        },
                        cx,
                    );
                });
            }
            OverlayManagerEvent::ProjectColorChanged { project_id, color } => {
                self.sidebar.update(cx, |sidebar, cx| {
                    sidebar.sync_remote_color(project_id, *color, cx);
                });
            }
            OverlayManagerEvent::WorktreeColorReset { project_id } => {
                // The daemon owns the worktree color override: dispatch a clear
                // and let the reset mirror back.
                if let Some(dispatcher) = self.dispatcher_for_project(project_id, cx) {
                    dispatcher.dispatch(
                        ActionRequest::SetWorktreeColorOverride {
                            project_id: project_id.clone(),
                            color: None,
                        },
                        cx,
                    );
                }
            }
            OverlayManagerEvent::FolderColorChanged { folder_id, color } => {
                // The daemon owns the folder color: resolve the connection from
                // the folder id and dispatch SetFolderColor.
                if let Some(dispatcher) = self.dispatcher_for_folder(folder_id, cx) {
                    dispatcher.dispatch(
                        ActionRequest::SetFolderColor {
                            folder_id: folder_id.clone(),
                            color: *color,
                        },
                        cx,
                    );
                }
            }
            OverlayManagerEvent::FocusParent { project_id } => {
                let parent_id = self
                    .workspace
                    .read(cx)
                    .project(project_id)
                    .and_then(|p| p.worktree_info.as_ref())
                    .map(|wt| wt.parent_project_id.clone());

                if let Some(parent_id) = parent_id {
                    let window_id = self.window_id;
                    let workspace = self.workspace.clone();
                    self.focus_manager.update(cx, |fm, cx| {
                        workspace.update(cx, |ws, cx| {
                            ws.set_focused_project(fm, window_id, Some(parent_id), cx);
                        });
                        cx.notify();
                    });
                }
            }
            OverlayManagerEvent::FocusProject(project_id) => {
                let window_id = self.window_id;
                let workspace = self.workspace.clone();
                let pid = project_id.clone();
                self.focus_manager.update(cx, |fm, cx| {
                    workspace.update(cx, |ws, cx| {
                        ws.set_focused_project(fm, window_id, Some(pid), cx);
                    });
                    cx.notify();
                });
            }
            OverlayManagerEvent::JumpToProject(project_id) => {
                // Defer the cross-window work to Okena, which owns every
                // window's view + OS handle. `origin` is this window so it is
                // preferred when the project is open in more than one place.
                cx.emit(super::WindowViewEvent::JumpToProject {
                    origin: self.window_id,
                    project_id: project_id.clone(),
                });
            }
            OverlayManagerEvent::ToggleProjectVisibility(project_id) => {
                let window_id = self.window_id;
                let workspace = self.workspace.clone();
                let project_id = project_id.clone();
                self.focus_manager.update(cx, |fm, cx| {
                    workspace.update(cx, |ws, cx| {
                        ws.toggle_project_overview_visibility(fm, window_id, &project_id, cx);
                    });
                });
            }
            OverlayManagerEvent::MoveProjectToWindow { project_id, target } => {
                let from = self.window_id;
                let workspace = self.workspace.clone();
                let project_id = project_id.clone();
                let target = *target;
                self.focus_manager.update(cx, |fm, cx| {
                    workspace.update(cx, |ws, cx| {
                        // Okena's extra-window observer opens the OS window.
                        let to = target.unwrap_or_else(|| ws.spawn_extra_window(None, cx));
                        ws.move_project_to_window(fm, from, to, &project_id, cx);
                    });
                });
                // Raise the existing target window on the moved project.
                if let Some(origin) = target {
                    cx.emit(super::WindowViewEvent::JumpToProject { origin, project_id });
                }
            }
            OverlayManagerEvent::RemoteReconnect { connection_id } => {
                if let Some(ref rm) = self.remote_manager {
                    rm.update(cx, |rm, cx| {
                        rm.reconnect(connection_id, cx);
                    });
                }
            }
            OverlayManagerEvent::RemotePair {
                connection_id,
                connection_name,
            } => {
                self.overlay_manager.update(cx, |om, cx| {
                    om.show_remote_pair_dialog(connection_id.clone(), connection_name.clone(), cx);
                });
            }
            OverlayManagerEvent::RemoteUpgradeToTls {
                connection_id,
                connection_name,
            } => {
                // Flip the saved connection to TLS, then open the pair dialog: the
                // re-pair runs over TLS and pins the server cert (TOFU).
                if let Some(ref rm) = self.remote_manager {
                    rm.update(cx, |rm, cx| {
                        rm.set_connection_tls(connection_id, true, cx);
                    });
                }
                self.overlay_manager.update(cx, |om, cx| {
                    om.show_remote_pair_dialog(connection_id.clone(), connection_name.clone(), cx);
                });
            }
            OverlayManagerEvent::RemotePaired {
                connection_id,
                code,
            } => {
                if let Some(ref rm) = self.remote_manager {
                    rm.update(cx, |rm, cx| {
                        rm.pair(connection_id, code, cx);
                    });
                }
            }
            OverlayManagerEvent::RemoteRemoveConnection { connection_id } => {
                if let Some(ref rm) = self.remote_manager {
                    rm.update(cx, |rm, cx| {
                        rm.remove_connection(connection_id, cx);
                    });
                }
            }
            OverlayManagerEvent::TerminalCopy { terminal_id } => {
                let terminals = self.terminals.lock();
                if let Some(terminal) = terminals.get(terminal_id)
                    && let Some(text) = terminal.get_selected_text()
                {
                    cx.write_to_clipboard(ClipboardItem::new_string(text));
                }
            }
            OverlayManagerEvent::TerminalAnnotate {
                terminal_id,
                position,
            } => {
                self.open_send_composer(terminal_id, *position, cx);
            }
            OverlayManagerEvent::TerminalPaste { terminal_id } => {
                let text = cx
                    .read_from_clipboard()
                    .and_then(|item| item.text().map(|t| t.to_string()));
                if let Some(text) = text {
                    let terminals = self.terminals.lock();
                    if let Some(terminal) = terminals.get(terminal_id) {
                        terminal.send_paste(&text);
                    }
                }
            }
            OverlayManagerEvent::TerminalClear { terminal_id } => {
                let terminals = self.terminals.lock();
                if let Some(terminal) = terminals.get(terminal_id) {
                    terminal.clear();
                }
            }
            OverlayManagerEvent::EditStatusColumns => {
                let endpoint = self.local_daemon_endpoint(cx);
                let client = self.local_daemon_action_client(cx).ok();
                self.overlay_manager.update(cx, |om, cx| {
                    om.toggle_settings_panel(endpoint, client, cx);
                });
            }
            OverlayManagerEvent::TerminalToggleUnread { terminal_id } => {
                {
                    let terminals = self.terminals.lock();
                    if let Some(terminal) = terminals.get(terminal_id) {
                        terminal.toggle_unread();
                    }
                }
                cx.notify();
                // Same reason as the keybinding path: the sidebar row sits
                // behind a `.cached()` wrapper a plain notify won't reach.
                cx.refresh_windows();
            }
            OverlayManagerEvent::ProjectAction {
                project_id,
                request,
            } => {
                if let Some(dispatcher) = self.dispatcher_for_project(project_id, cx) {
                    dispatcher.dispatch(request.clone(), cx);
                }
            }
            OverlayManagerEvent::TerminalAddTab {
                project_id,
                layout_path,
            } => {
                if let Some(dispatcher) = self.dispatcher_for_project(project_id, cx) {
                    dispatcher.add_tab(project_id, layout_path, false, cx);
                }
            }
            OverlayManagerEvent::TerminalSelectAll { terminal_id } => {
                let terminals = self.terminals.lock();
                if let Some(terminal) = terminals.get(terminal_id) {
                    terminal.select_all();
                }
                cx.notify();
            }
            OverlayManagerEvent::TerminalExportBuffer {
                project_id,
                terminal_id,
            } => {
                if let Some(dispatcher) = self.dispatcher_for_project(project_id, cx) {
                    dispatcher.export_buffer_to_clipboard(terminal_id, cx);
                }
            }
            OverlayManagerEvent::TerminalDetach {
                project_id,
                layout_path,
            } => {
                self.workspace.update(cx, |workspace, cx| {
                    workspace.detach_terminal(project_id, layout_path, cx);
                });
            }
            OverlayManagerEvent::TerminalMove {
                project_id,
                terminal_id,
                layout_path,
                current_name,
            } => {
                self.pane_move.update(cx, |state, cx| {
                    state.begin(
                        crate::views::layout::pane_drag::PaneDrag {
                            project_id: project_id.clone(),
                            layout_path: layout_path.clone(),
                            terminal_id: terminal_id.clone(),
                            terminal_name: current_name.clone(),
                        },
                        cx,
                    );
                });
            }
            OverlayManagerEvent::TabClose {
                project_id,
                layout_path,
                tab_index,
            } => {
                let terminal_ids =
                    collect_tab_pane_ids(&self.workspace, project_id, layout_path, cx);
                if let Some(tid) = terminal_ids.get(*tab_index).and_then(|id| id.clone())
                    && let Some(dispatcher) = self.dispatcher_for_project(project_id, cx)
                {
                    dispatcher.dispatch(
                        ActionRequest::CloseTerminal {
                            project_id: project_id.clone(),
                            terminal_id: tid,
                        },
                        cx,
                    );
                }
            }
            OverlayManagerEvent::TabCloseOthers {
                project_id,
                layout_path,
                tab_index,
            } => {
                let terminal_ids =
                    collect_tab_pane_ids(&self.workspace, project_id, layout_path, cx);
                let to_close: Vec<String> = terminal_ids
                    .into_iter()
                    .enumerate()
                    .filter(|(i, _)| *i != *tab_index)
                    .filter_map(|(_, id)| id)
                    .collect();
                if !to_close.is_empty()
                    && let Some(dispatcher) = self.dispatcher_for_project(project_id, cx)
                {
                    dispatcher.dispatch(
                        ActionRequest::CloseTerminals {
                            project_id: project_id.clone(),
                            terminal_ids: to_close,
                        },
                        cx,
                    );
                }
            }
            OverlayManagerEvent::TabCloseToRight {
                project_id,
                layout_path,
                tab_index,
            } => {
                let terminal_ids =
                    collect_tab_pane_ids(&self.workspace, project_id, layout_path, cx);
                let to_close: Vec<String> = terminal_ids
                    .into_iter()
                    .skip(tab_index + 1)
                    .flatten()
                    .collect();
                if !to_close.is_empty()
                    && let Some(dispatcher) = self.dispatcher_for_project(project_id, cx)
                {
                    dispatcher.dispatch(
                        ActionRequest::CloseTerminals {
                            project_id: project_id.clone(),
                            terminal_ids: to_close,
                        },
                        cx,
                    );
                }
            }
            OverlayManagerEvent::OpenFileExternally { path, line, column } => {
                let path = path.clone();
                let line = line.and_then(|value| u32::try_from(value).ok());
                let column = column.and_then(|value| u32::try_from(value).ok());
                let opener = crate::settings::settings_entity(cx)
                    .read(cx)
                    .settings
                    .file_opener
                    .clone();
                cx.spawn(async move |_this, cx| {
                    let result = cx
                        .background_executor()
                        .spawn(async move {
                            okena_views_terminal::layout::terminal_pane::url_detector::UrlDetector::open_file(
                                &path, line, column, &opener,
                            )
                        })
                        .await;
                    if let Err(error) = result {
                        cx.update(|cx| {
                            crate::workspace::toast::ToastManager::error(
                                format!("Cannot open file: {error}"),
                                cx,
                            );
                        });
                    }
                })
                .detach();
            }
            OverlayManagerEvent::SwitchProfile(id) => {
                self.handle_switch_profile(id.clone(), cx);
            }
            OverlayManagerEvent::RemoteConnected { config } => {
                if let Some(ref rm) = self.remote_manager {
                    let config_clone = config.clone();
                    let result = rm.update(cx, |rm, cx| rm.add_connection(config.clone(), cx));
                    if let Err(msg) = result {
                        crate::views::panels::toast::ToastManager::warning(msg, cx);
                        return;
                    }
                    // Save connection config (with token) to settings (atomic update)
                    let _ = crate::workspace::settings::update_remote_connections(|conns| {
                        if !conns.iter().any(|c| c.id == config_clone.id) {
                            conns.push(config_clone);
                        }
                    });
                }
            }
        }
    }

    /// Dispatch a workspace-global action (e.g. a session load/save/import/export)
    /// to the local daemon connection. Unlike project actions there's no project
    /// to resolve a dispatcher from, so it targets `LOCAL_DAEMON_CONNECTION_ID`
    /// directly. The daemon owns session files + the authoritative workspace; for
    /// load/import the swapped state mirrors back via the next snapshot.
    pub(super) fn dispatch_to_local_daemon(&self, action: ActionRequest, cx: &mut Context<Self>) {
        if let Some(ref rm) = self.remote_manager {
            rm.update(cx, |rm, cx| {
                rm.send_action(
                    okena_transport::client::LOCAL_DAEMON_CONNECTION_ID,
                    action,
                    cx,
                );
            });
        }
    }

    /// Show a confirmation toast before restarting the local daemon. Restarting
    /// the daemon ends EVERY terminal session (the daemon owns all PTYs), so this
    /// is gated behind an explicit, unmissable confirm rather than firing
    /// immediately. The actual restart runs in [`Self::perform_restart_daemon`]
    /// when the user clicks "Restart" (routed via [`Self::handle_toast_action`]).
    pub(super) fn request_restart_daemon(&self, cx: &mut Context<Self>) {
        use crate::workspace::toast::{Toast, ToastAction, ToastActionStyle, ToastManager};

        let actions = vec![
            ToastAction::new(
                crate::soft_close::RESTART_DAEMON_CONFIRM_PREFIX,
                "Restart",
                ToastActionStyle::Danger,
            ),
            ToastAction::new(
                crate::soft_close::RESTART_DAEMON_CANCEL_PREFIX,
                "Cancel",
                ToastActionStyle::Default,
            ),
        ];
        let toast = Toast::warning("Restart the daemon?")
            .with_id(crate::soft_close::RESTART_DAEMON_TOAST_ID)
            .with_detail("This ends all terminal sessions in every window.")
            .with_ttl(std::time::Duration::from_secs(30))
            .with_actions(actions);
        ToastManager::post(toast, cx);
    }

    /// Restart the local daemon and reconnect to it (possibly on a new port).
    ///
    /// 1. POST `/v1/restart` to the current local-daemon endpoint (blocking
    ///    reqwest, off the GPUI thread). The daemon spawns a replacement (which
    ///    waits for this one to exit) and exits itself.
    /// 2. Wait for the OLD daemon's pid to die, then poll `remote.json` until a
    ///    LIVE daemon advertises — this is the replacement, which may have bound
    ///    a DIFFERENT port (the old one can linger in TIME_WAIT).
    /// 3. Back on the GPUI thread, re-point the local connection at the new port
    ///    (keeping the existing token when TCP auth is needed) and reconnect.
    ///
    /// Failure at any step toasts an error and leaves the connection alone (its
    /// own reconnect/backoff still applies), so the GUI is never left wedged.
    pub(super) fn perform_restart_daemon(&self, cx: &mut Context<Self>) {
        use crate::workspace::toast::ToastManager;
        use okena_transport::client::LOCAL_DAEMON_CONNECTION_ID;

        let Some(rm) = self.remote_manager.clone() else {
            ToastManager::error("No local daemon connection to restart", cx);
            return;
        };

        // Resolve the current local-daemon endpoint (host, port, token) so the
        // background task can POST the restart and keep the token for reconnect.
        let endpoint = {
            let manager = rm.read(cx);
            manager
                .connections()
                .into_iter()
                .find(|(c, _, _)| c.id == LOCAL_DAEMON_CONNECTION_ID)
                .map(|(c, _, _)| {
                    (
                        c.host.clone(),
                        c.port,
                        c.saved_token.clone(),
                        c.local_endpoint.clone(),
                    )
                })
        };
        let Some((host, old_port, token, local_endpoint)) = endpoint else {
            ToastManager::error("Local daemon connection not found", cx);
            return;
        };

        ToastManager::info("Restarting daemon…", cx);

        let rm = rm.downgrade();
        cx.spawn(async move |_this, cx| {
            // The restart POST and the pid/discovery polling are blocking I/O,
            // so run them on the blocking pool.
            let outcome = cx
                .background_executor()
                .spawn(async move {
                    okena_remote_server::local::restart_local_daemon(
                        &host,
                        old_port,
                        local_endpoint.as_ref(),
                    )
                })
                .await;

            match outcome {
                Ok(daemon) => {
                    let _ = rm.update(cx, |rm, cx| {
                        let next_config = daemon.connection_config(token.clone());
                        rm.redirect_and_reconnect(
                            LOCAL_DAEMON_CONNECTION_ID,
                            next_config,
                            token,
                            cx,
                        );
                        crate::workspace::toast::ToastManager::success(
                            "Daemon restarted; reconnecting…",
                            cx,
                        );
                    });
                }
                Err(msg) => {
                    let _ = rm.update(cx, |_rm, cx| {
                        crate::workspace::toast::ToastManager::error(
                            format!("Daemon restart failed: {msg}"),
                            cx,
                        );
                    });
                }
            }
        })
        .detach();
    }

    /// Spawn a new, detached Okena process for `id`, then quit — same pattern
    /// as the updater's restart_app.
    pub(super) fn handle_switch_profile(&self, id: String, cx: &mut Context<Self>) {
        // NOTE: do NOT flush workspace.json here. The GUI is a daemon client and
        // its Workspace is a read-only mirror (prefixed ids) — the daemon is the
        // single writer (§5). Writing it would clobber the daemon's file with
        // mirror garbage (see the quit handlers in src/main.rs). The current
        // profile's daemon owns its own persistence; the relaunch below starts
        // the new profile's daemon.

        // The remembered path: after an in-place update, `current_exe()` names
        // the replaced (deleted) binary on Linux.
        match crate::remote::local::remember_current_executable() {
            Ok(exe) => {
                let args = okena_core::profiles::relaunch_args(std::env::args().skip(1), &id);
                let mut command = okena_core::process::app_launch_command(&exe, &args);
                if let Err(e) =
                    okena_core::process::spawn_detached(command.env("OKENA_ACTIVATE", "1"))
                {
                    log::error!(
                        "profile switch: relaunch from {} failed: {e}",
                        exe.display()
                    );
                }
            }
            Err(e) => {
                log::error!("profile switch: could not resolve current_exe, relaunch aborted: {e}");
            }
        }

        cx.quit();
    }

    /// Process pending overlay requests from workspace state.
    ///
    /// Drains the overlay request queue and dispatches each request to the
    /// OverlayManager. Requests for already-open overlays are silently dropped.
    pub(super) fn process_pending_requests(&mut self, cx: &mut Context<Self>) {
        // Sidebar HARNESS nav clicks arrive here: the sidebar and the window
        // never hold each other's entities, so the broker is the only channel.
        let workbench: Vec<_> = self
            .request_broker
            .update(cx, |broker, _cx| broker.drain_workbench_requests());
        for request in workbench {
            match request {
                crate::workspace::requests::WorkbenchRequest::OpenHarnessView(section) => {
                    self.show_harness_view(section, cx);
                }
                crate::workspace::requests::WorkbenchRequest::AddSpace => {
                    self.show_space_form(None, SpaceForm::Add, cx);
                }
                crate::workspace::requests::WorkbenchRequest::RenameSpace { space_id } => {
                    self.show_space_form(Some(space_id), SpaceForm::Rename, cx);
                }
                crate::workspace::requests::WorkbenchRequest::DeleteSpace { space_id } => {
                    self.show_space_form(Some(space_id), SpaceForm::Delete, cx);
                }
                crate::workspace::requests::WorkbenchRequest::EditSpaceTasks { space_id } => {
                    self.show_space_form(Some(space_id), SpaceForm::EditTasks, cx);
                }
                crate::workspace::requests::WorkbenchRequest::OpenExtensionView { key } => {
                    self.show_extension_view(key, cx);
                }
                crate::workspace::requests::WorkbenchRequest::OpenExtensionsPage { open } => {
                    self.show_extensions_page(open, cx);
                }
                crate::workspace::requests::WorkbenchRequest::OpenLibraryDoc {
                    root_key,
                    path,
                } => {
                    self.show_harness_view(okena_core::harness::HarnessSection::Library, cx);
                    if let Some(pane) = self.active_harness_pane(cx) {
                        pane.update(cx, |pane, cx| pane.open_library_doc(root_key, path, cx));
                    }
                }
                crate::workspace::requests::WorkbenchRequest::OpenLibraryRoot { root_key } => {
                    self.show_harness_view(okena_core::harness::HarnessSection::Library, cx);
                    if let Some(pane) = self.active_harness_pane(cx) {
                        pane.update(cx, |pane, cx| pane.open_library_root(root_key, cx));
                    }
                }
                crate::workspace::requests::WorkbenchRequest::ShowProjectInfo { project_id } => {
                    // Leaves the harness view for the project's own column,
                    // then makes that column show its info rather than its
                    // terminal.
                    crate::views::components::project_nav::focus_project(
                        &self.workspace,
                        &self.focus_manager,
                        self.window_id,
                        &project_id,
                        cx,
                    );
                    if let Some(col) = self.project_columns.get(&project_id).cloned() {
                        col.update(cx, |col, cx| col.show_info_panel(cx));
                    }
                }
                crate::workspace::requests::WorkbenchRequest::OpenOrchestrator {
                    connection_id,
                } => {
                    self.open_orchestrator(connection_id, cx);
                }
                crate::workspace::requests::WorkbenchRequest::OpenTask {
                    provider,
                    external_id,
                } => {
                    self.show_harness_view(okena_core::harness::HarnessSection::Tasks, cx);
                    if let Some(pane) = self.active_harness_pane(cx) {
                        pane.update(cx, |pane, cx| pane.open_task(provider, external_id, cx));
                    }
                }
            }
        }

        let requests: Vec<_> = self
            .request_broker
            .update(cx, |broker, _cx| broker.drain_overlay_requests());

        for request in requests {
            match request {
                OverlayRequest::Project(ProjectOverlay { project_id, kind }) => match kind {
                    ProjectOverlayKind::ContextMenu { position } => {
                        if !self.overlay_manager.read(cx).has_context_menu() {
                            self.overlay_manager.update(cx, |om, cx| {
                                om.show_context_menu(
                                    crate::workspace::requests::ContextMenuRequest {
                                        project_id,
                                        position,
                                    },
                                    cx,
                                );
                            });
                        }
                    }
                    ProjectOverlayKind::ShellSelector {
                        terminal_id,
                        current_shell,
                    } => {
                        self.overlay_manager.update(cx, |om, cx| {
                            om.show_shell_selector(current_shell, project_id, terminal_id, cx);
                        });
                    }
                    ProjectOverlayKind::DiffViewer {
                        file,
                        mode,
                        commit_message,
                        commits,
                        commit_index,
                    } => {
                        if let Some(context) = self.build_project_inspector_context(&project_id, cx)
                        {
                            self.overlay_manager.update(cx, |om, cx| {
                                om.show_diff_viewer(
                                    context,
                                    file,
                                    mode,
                                    CommitNavigation {
                                        message: commit_message,
                                        commits: commits.unwrap_or_default(),
                                        index: commit_index.unwrap_or(0),
                                    },
                                    cx,
                                );
                            });
                        }
                    }
                    ProjectOverlayKind::TerminalMenu {
                        terminal_id,
                        layout_path,
                        position,
                        can_export_buffer,
                        invocation,
                    } => {
                        let (has_bell, osc_title) = {
                            let terminals = self.terminals.lock();
                            terminals
                                .get(&terminal_id)
                                .map_or((false, None), |terminal| {
                                    (terminal.has_bell(), terminal.title())
                                })
                        };
                        let (current_name, current_shell) = {
                            let workspace = self.workspace.read(cx);
                            let name = workspace
                                .project(&project_id)
                                .map(|project| {
                                    project.terminal_display_name(&terminal_id, osc_title)
                                })
                                .unwrap_or_else(|| "Terminal".to_string());
                            let shell = workspace
                                .get_terminal_shell(&project_id, &layout_path)
                                .unwrap_or_default();
                            (name, shell)
                        };
                        self.overlay_manager.update(cx, |manager, cx| {
                            manager.show_terminal_menu(
                                terminal_id,
                                project_id,
                                layout_path,
                                position,
                                current_name,
                                current_shell,
                                can_export_buffer,
                                has_bell,
                                invocation,
                                cx,
                            );
                        });
                    }
                    ProjectOverlayKind::AnnotateSelection {
                        terminal_id,
                        position,
                    } => {
                        self.open_send_composer(&terminal_id, position, cx);
                    }
                    ProjectOverlayKind::TabContextMenu {
                        tab_index,
                        num_tabs,
                        layout_path,
                        position,
                    } => {
                        self.overlay_manager.update(cx, |om, cx| {
                            om.show_tab_context_menu(
                                tab_index,
                                num_tabs,
                                project_id,
                                layout_path,
                                position,
                                cx,
                            );
                        });
                    }
                    ProjectOverlayKind::ShowServiceLog { service_name } => {
                        self.handle_show_service_log(project_id, service_name, cx);
                    }
                    ProjectOverlayKind::ShowHookTerminal { terminal_id } => {
                        if let Some(col) = self.project_columns.get(&project_id).cloned() {
                            col.update(cx, |col, cx| {
                                col.show_hook_terminal(&terminal_id, cx);
                            });
                        }
                    }
                    ProjectOverlayKind::FileSearch => {
                        if let Some(context) = self.build_project_inspector_context(&project_id, cx)
                        {
                            self.overlay_manager.update(cx, |om, cx| {
                                om.toggle_file_search(context, cx);
                            });
                        }
                    }
                    ProjectOverlayKind::ContentSearch => {
                        if let Some(context) = self.build_project_inspector_context(&project_id, cx)
                        {
                            let is_dark = crate::theme::theme(cx).is_dark();
                            self.overlay_manager.update(cx, |om, cx| {
                                om.toggle_content_search(context, is_dark, cx);
                            });
                        }
                    }
                    ProjectOverlayKind::FileBrowser => {
                        if let Some(context) = self.build_project_inspector_context(&project_id, cx)
                        {
                            self.overlay_manager.update(cx, |om, cx| {
                                om.show_file_browser(context, cx);
                            });
                        }
                    }
                    ProjectOverlayKind::FileViewer { relative_path } => {
                        if let Some(context) = self.build_project_inspector_context(&project_id, cx)
                        {
                            self.overlay_manager.update(cx, |om, cx| {
                                om.show_file_viewer(context, relative_path, cx);
                            });
                        }
                    }
                    ProjectOverlayKind::TerminalPathViewer {
                        terminal_id,
                        path,
                        line,
                        column,
                    } => {
                        self.open_terminal_path(&project_id, &terminal_id, path, line, column, cx);
                    }
                    ProjectOverlayKind::StatusPicker { position } => {
                        self.overlay_manager.update(cx, |om, cx| {
                            om.show_status_picker(project_id, position, cx);
                        });
                    }
                    ProjectOverlayKind::TestEnvStart => {
                        // On the session's own daemon, which runs it.
                        let client = self
                            .workspace
                            .read(cx)
                            .project(&project_id)
                            .and_then(|p| p.connection_id.clone())
                            .and_then(|cid| self.remote_params(&project_id, &cid, cx))
                            .map(|(client, _)| client);
                        match client {
                            Some(client) => self.overlay_manager.update(cx, |om, cx| {
                                om.show_test_env_dialog(client, project_id, cx);
                            }),
                            None => crate::views::panels::toast::ToastManager::error(
                                "This session's machine is not connected",
                                cx,
                            ),
                        }
                    }
                    ProjectOverlayKind::ColorPicker { position } => {
                        self.overlay_manager.update(cx, |om, cx| {
                            om.show_color_picker(
                                okena_views_sidebar::ColorPickerTarget::Project { project_id },
                                position,
                                cx,
                            );
                        });
                    }
                    ProjectOverlayKind::WorktreeList { position } => {
                        let params = self
                            .workspace
                            .read(cx)
                            .project(&project_id)
                            .and_then(|p| p.connection_id.clone())
                            .and_then(|cid| self.remote_params(&project_id, &cid, cx));
                        if let Some(params) = params {
                            self.overlay_manager.update(cx, |om, cx| {
                                om.show_worktree_list(project_id, position, params, cx);
                            });
                        }
                    }
                },
                OverlayRequest::Folder(FolderOverlay { folder_id, kind }) => match kind {
                    FolderOverlayKind::ContextMenu {
                        folder_name,
                        position,
                    } => {
                        if !self.overlay_manager.read(cx).has_folder_context_menu() {
                            self.overlay_manager.update(cx, |om, cx| {
                                om.show_folder_context_menu(
                                    crate::workspace::requests::FolderContextMenuRequest {
                                        folder_id,
                                        folder_name,
                                        position,
                                    },
                                    cx,
                                );
                            });
                        }
                    }
                    FolderOverlayKind::ColorPicker { position } => {
                        self.overlay_manager.update(cx, |om, cx| {
                            om.show_color_picker(
                                okena_views_sidebar::ColorPickerTarget::Folder { folder_id },
                                position,
                                cx,
                            );
                        });
                    }
                },
                OverlayRequest::Settings { page, section } => {
                    let endpoint = self.local_daemon_endpoint(cx);
                    let client = self.local_daemon_action_client(cx).ok();
                    let workspace = self.workspace.clone();
                    self.overlay_manager.update(cx, |om, cx| {
                        om.open_settings_panel_at(workspace, page, section, endpoint, client, cx);
                    });
                }
                OverlayRequest::AgentLauncher => self.toggle_agent_launcher(cx),
                OverlayRequest::AgentStudio {
                    project_id,
                    for_change,
                } => self.open_agent_studio(project_id, for_change, cx),
                OverlayRequest::ProjectStudio {
                    connection_id,
                    centre,
                } => self.open_project_studio(connection_id, centre, cx),
                OverlayRequest::NewAgentDialog(prefill) => {
                    let client = match prefill.connection_id.as_deref() {
                        Some(connection) if connection != okena_transport::client::LOCAL_DAEMON_CONNECTION_ID => {
                            okena_workspace::extensions_state::extensions_entity(cx)
                                .and_then(|e| e.read(cx).client(connection))
                                .ok_or_else(|| format!("{connection} is not connected"))
                        }
                        _ => self.local_daemon_action_client(cx),
                    };
                    match client {
                        Ok(client) => {
                            let fm = self.focus_manager.clone();
                            // Default to the configured agent, the way every
                            // other launch path does.
                            let default_agent = crate::settings::settings(cx)
                                .harness
                                .agent_command
                                .clone()
                                .map(|c| c.trim().to_string())
                                .filter(|c| !c.is_empty());
                            self.overlay_manager.update(cx, |om, cx| {
                                om.toggle_new_agent_dialog(client, fm, default_agent, *prefill, cx);
                            });
                        }
                        Err(error) => {
                            crate::views::panels::toast::ToastManager::error(error, cx);
                        }
                    }
                }
                OverlayRequest::CloseWorktree { project_id } => {
                    // The same dialog the sidebar's context menu opens, so
                    // uncommitted work gets the same stash and force choices.
                    let params = self
                        .workspace
                        .read(cx)
                        .project(&project_id)
                        .and_then(|p| p.connection_id.clone())
                        .and_then(|cid| self.remote_params(&project_id, &cid, cx));
                    if let Some(params) = params {
                        self.overlay_manager.update(cx, |om, cx| {
                            om.show_close_worktree_dialog(project_id, params, cx);
                        });
                    }
                }
                OverlayRequest::AddProjectDialog {
                    target_connection_id,
                } => {
                    let rm = self.remote_manager.clone();
                    self.overlay_manager.update(cx, |om, cx| {
                        om.toggle_add_project_dialog(rm, target_connection_id, cx);
                    });
                }
                OverlayRequest::RemoteConnect => {
                    if let Some(ref rm) = self.remote_manager {
                        let rm = rm.clone();
                        self.overlay_manager.update(cx, |om, cx| {
                            om.toggle_remote_connect(rm, cx);
                        });
                    }
                }
                OverlayRequest::MachineJoin => {
                    if let Some(ref rm) = self.remote_manager {
                        let rm = rm.clone();
                        self.overlay_manager.update(cx, |om, cx| {
                            om.toggle_machine_join(rm, cx);
                        });
                    }
                }
                OverlayRequest::RemoteConnectionContextMenu {
                    connection_id,
                    connection_name,
                    is_pairing,
                    tls,
                    position,
                } => {
                    if !self.overlay_manager.read(cx).has_remote_context_menu() {
                        self.overlay_manager.update(cx, |om, cx| {
                            om.show_remote_context_menu(
                                connection_id,
                                connection_name,
                                is_pairing,
                                tls,
                                position,
                                cx,
                            );
                        });
                    }
                }
            }
        }
    }

    /// Snapshot a terminal's selection and open the annotate composer over it.
    /// Shared by the context-menu item and the keyboard action.
    ///
    /// Alacritty already drops grid padding and rejoins wrapped lines; only the
    /// trailing blank line needs to go, or it would sit inside the fence.
    fn open_send_composer(
        &mut self,
        terminal_id: &str,
        position: gpui::Point<gpui::Pixels>,
        cx: &mut Context<Self>,
    ) {
        let quoted = {
            let terminals = self.terminals.lock();
            terminals
                .get(terminal_id)
                .and_then(|terminal| terminal.get_selected_text())
                .map(|text| text.trim_end().to_string())
        };
        let Some(quoted) = quoted.filter(|q| !q.is_empty()) else {
            return;
        };
        let terminal_id = terminal_id.to_string();
        self.overlay_manager.update(cx, |om, cx| {
            om.show_send_composer(terminal_id, quoted, position, cx);
        });
    }

    /// Drain the broker's "send to terminal" queue and paste each payload into
    /// the currently focused terminal. Resolves the terminal's CWD per call so
    /// queued payloads sent while the user navigates use the latest known cwd.
    pub(super) fn process_pending_send_to_terminal(&mut self, cx: &mut Context<Self>) {
        let payloads = self
            .request_broker
            .update(cx, |broker, _cx| broker.drain_send_to_terminal());
        for (payload, target) in payloads {
            self.send_payload_to_terminal(payload, target, cx);
        }
    }

    /// Handle a ShowServiceLog request: delegate to the correct ProjectColumn.
    fn handle_show_service_log(
        &mut self,
        project_id: String,
        service_name: String,
        cx: &mut Context<Self>,
    ) {
        if let Some(col) = self.project_columns.get(&project_id).cloned() {
            col.update(cx, |col, cx| {
                col.show_service(&service_name, cx);
            });
        }
    }
}

/// Collect the first pane ID in each tab, preserving tab indices for id-less panes.
fn collect_tab_pane_ids(
    workspace: &Entity<Workspace>,
    project_id: &str,
    layout_path: &[usize],
    cx: &Context<WindowView>,
) -> Vec<Option<String>> {
    let ws = workspace.read(cx);
    let Some(project) = ws.project(project_id) else {
        return Vec::new();
    };
    let Some(ref layout) = project.layout else {
        return Vec::new();
    };
    let Some(node) = layout.get_at_path(layout_path) else {
        return Vec::new();
    };
    match node {
        LayoutNode::Tabs { children, .. } => children
            .iter()
            .map(|child| child.collect_pane_ids().into_iter().next())
            .collect(),
        LayoutNode::Terminal { .. } => vec![node.collect_pane_ids().into_iter().next()],
        _ => Vec::new(),
    }
}

/// The client of the connection `connection_id`, and `project_id` as that
/// daemon knows it.
pub(super) fn project_action_client(
    manager: &crate::remote_client::manager::RemoteConnectionManager,
    project_id: &str,
    connection_id: &str,
) -> Option<(okena_transport::remote_action::RemoteActionClient, String)> {
    let connections = manager.connections();
    let (config, _, _) = connections
        .into_iter()
        .find(|(config, _, _)| config.id == connection_id)?;
    let token = config.effective_auth_token()?;
    let actual_id = okena_transport::client::strip_prefix(project_id, connection_id);
    let client = okena_transport::remote_action::RemoteActionClient::new(config.clone(), token);
    Some((client, actual_id))
}

#[cfg(test)]
mod start_page_shortcut_tests {
    use super::{
        LayoutNode, StartPageButton, StartPageShortcutFocus, start_page_shortcut_action,
        start_page_shortcut_pane,
    };
    use okena_core::shell::ShellType;
    use serde_json::{Value, json};

    fn running(terminal_id: &str) -> LayoutNode {
        let mut node = LayoutNode::new_terminal();
        if let LayoutNode::Terminal {
            terminal_id: id, ..
        } = &mut node
        {
            *id = Some(terminal_id.into());
        }
        node
    }

    fn start_page(id: &str) -> LayoutNode {
        LayoutNode::new_start_page(okena_core::api::StartPage {
            id: id.into(),
            cwd: "project".into(),
        })
    }

    fn button() -> StartPageButton {
        StartPageButton {
            name: "Check".into(),
            command: "git status".into(),
            shell: Some(ShellType::Custom {
                path: "/bin/sh".into(),
                args: vec![],
            }),
            shortcut: Some("ctrl-alt-shift-x".into()),
            run_directly: false,
        }
    }

    /// Resolve a press against projects `a` (running terminal, Start Page and a
    /// pending pane in tabs) and `empty` (no panes).
    fn press(focus: StartPageShortcutFocus<'_>, show_start_page: bool) -> Option<Value> {
        let layout = LayoutNode::Tabs {
            active_tab: 0,
            children: vec![
                running("t1"),
                start_page("page"),
                LayoutNode::new_terminal(),
            ],
        };
        start_page_shortcut_action(
            &button(),
            focus,
            |project_id| match project_id {
                "a" => Some(Some(&layout)),
                "empty" => Some(None),
                _ => None,
            },
            show_start_page,
        )
        .map(|request| {
            let (project_id, action) = request.unwrap();
            let mut value = serde_json::to_value(action).unwrap();
            value["target_project"] = project_id.into();
            value
        })
    }

    fn terminal<'a>(project_id: &'a str, path: &'a [usize]) -> StartPageShortcutFocus<'a> {
        StartPageShortcutFocus {
            terminal: Some((project_id, path)),
            ..Default::default()
        }
    }

    #[test]
    fn running_terminal_opens_a_command_tab_beside_it() {
        assert_eq!(
            press(terminal("a", &[0]), true),
            Some(json!({
                "action": "add_command_tab",
                "project_id": "a",
                "terminal_id": "t1",
                "shell": button().shell,
                "command": "git status",
                "target_project": "a",
            }))
        );
    }

    #[test]
    fn start_page_launches_the_command_in_place() {
        let launched = press(terminal("a", &[1]), true).unwrap();
        assert_eq!(launched["action"], "launch_start_page");
        assert_eq!(launched["page_id"], "page");
        assert_eq!(launched["command"], "git status");
    }

    #[test]
    fn direct_program_shortcut_preserves_argv_in_both_panes() {
        let direct = StartPageButton {
            command: r#"codex.exe --no-daemon "two words""#.into(),
            run_directly: true,
            ..button()
        };
        let program = ShellType::Program {
            path: "codex.exe".into(),
            args: vec!["--no-daemon".into(), "two words".into()],
        };
        let layout = LayoutNode::Tabs {
            active_tab: 0,
            children: vec![running("t1"), start_page("page")],
        };
        for (index, action_name) in [(0, "add_command_tab"), (1, "launch_start_page")] {
            let (_, action) = start_page_shortcut_action(
                &direct,
                terminal("a", &[index]),
                |_| Some(Some(&layout)),
                true,
            )
            .unwrap()
            .unwrap();
            let launch = serde_json::to_value(action).unwrap();
            assert_eq!(launch["action"], action_name);
            assert_eq!(launch["shell"], json!(program));
            assert_eq!(
                launch["command"],
                if index == 0 { json!("") } else { Value::Null }
            );
        }
    }

    #[test]
    fn focus_mode_pane_wins_over_the_focused_path() {
        let focus = StartPageShortcutFocus {
            fullscreen: Some(("a", "page")),
            terminal: Some(("other", &[0])),
            focused_project: Some("other"),
        };
        let launched = press(focus, true).unwrap();
        assert_eq!(launched["target_project"], "a");
        assert_eq!(launched["page_id"], "page");
    }

    #[test]
    fn empty_project_launches_only_with_start_pages_enabled() {
        let focus = StartPageShortcutFocus {
            focused_project: Some("empty"),
            ..Default::default()
        };
        let launched = press(focus, true).unwrap();
        assert_eq!(launched["action"], "launch_start_page");
        assert_eq!(launched["page_id"], Value::Null);
        assert_eq!(launched["target_project"], "empty");
        assert_eq!(press(focus, false), None);
    }

    #[test]
    fn presses_without_a_launchable_target_pass_through() {
        // A pane that has not started yet, a missing path, an unknown project,
        // a project without a focused pane and no focus at all.
        assert_eq!(press(terminal("a", &[2]), true), None);
        assert_eq!(press(terminal("a", &[7]), true), None);
        assert_eq!(press(terminal("gone", &[0]), true), None);
        let project_only = StartPageShortcutFocus {
            focused_project: Some("a"),
            ..Default::default()
        };
        assert_eq!(press(project_only, true), None);
        assert_eq!(press(StartPageShortcutFocus::default(), true), None);
    }

    #[test]
    fn fullscreen_shortcut_targets_the_displayed_start_page_id() {
        let layout = LayoutNode::Tabs {
            active_tab: 1,
            children: vec![LayoutNode::new_terminal(), start_page("page")],
        };
        let pane = start_page_shortcut_pane(&layout, Some("page"), Some(&[0]));
        assert_eq!(pane.and_then(LayoutNode::pane_id), Some("page"));
        assert!(start_page_shortcut_pane(&layout, Some("gone"), Some(&[0])).is_none());
    }
}
