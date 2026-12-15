//! Unified action dispatch — routes terminal actions to the local daemon.
//!
//! Every project is a remote project of the local daemon, so `ActionDispatcher`
//! carries a single `Remote` variant. Callers simply call
//! `dispatcher.dispatch(action, cx)` without any conditionals.

use crate::remote_client::manager::RemoteConnectionManager;
use crate::workspace::focus::FocusManager;
use crate::workspace::state::{ProjectLayoutMode, WindowId, Workspace};

use okena_core::api::ActionRequest;
use okena_transport::client::{make_prefixed_id, strip_prefix};

use gpui::{AppContext, Entity};

fn canonicalize_layout_action(action: ActionRequest, mode: ProjectLayoutMode) -> ActionRequest {
    if !mode.is_rows() {
        return action;
    }

    match action {
        ActionRequest::SplitTerminal {
            start_page,
            project_id,
            path,
            direction,
            shell_type,
        } => ActionRequest::SplitTerminal {
            start_page,
            project_id,
            path,
            direction: direction.flipped(),
            shell_type,
        },
        ActionRequest::MovePaneTo {
            project_id,
            terminal_id,
            target_project_id,
            target_terminal_id,
            zone,
        } => ActionRequest::MovePaneTo {
            project_id,
            terminal_id,
            target_project_id,
            target_terminal_id,
            zone: match zone.as_str() {
                "top" => "left".to_string(),
                "bottom" => "right".to_string(),
                "left" => "top".to_string(),
                "right" => "bottom".to_string(),
                _ => zone,
            },
        },
        other => other,
    }
}

fn confirmed_terminal_id(response: &serde_json::Value) -> Option<&str> {
    response
        .get("terminal_ids")?
        .get(0)?
        .as_str()
        .filter(|id| !id.is_empty())
}

fn discovered_worktree_project_name(worktree_path: &str, branch: &str) -> String {
    let directory_name = std::path::Path::new(worktree_path)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("worktree");
    format!("{directory_name} ({branch})")
}

/// Build an ActionDispatcher for the given project.
///
/// Every project is a remote project of the local daemon, so this always
/// returns the `Remote` variant. Returns `None` if the project is unknown or
/// the connection/remote manager required to reach it is unavailable.
///
/// `window_id` carries the originating `WindowView`'s window id so per-window
/// state mutations triggered by UI actions (e.g. hide/show via the sidebar
/// context menu routed through `SetProjectShowInOverview`) land on the right
/// window's slot. A UI action issued in W2 against a project mutates W2's
/// per-window state on the local mirror, not main's.
pub fn dispatcher_for_project(
    project_id: &str,
    window_id: WindowId,
    workspace: &Entity<Workspace>,
    focus_manager: &Entity<FocusManager>,
    remote_manager: &Option<Entity<RemoteConnectionManager>>,
    cx: &gpui::App,
) -> Option<ActionDispatcher> {
    let ws = workspace.read(cx);
    let project = ws.project(project_id)?;
    let connection_id = project.connection_id.as_ref()?;
    let manager = remote_manager.as_ref()?;
    Some(ActionDispatcher::Remote {
        connection_id: connection_id.clone(),
        manager: manager.clone(),
        workspace: workspace.clone(),
        focus_manager: focus_manager.clone(),
        window_id,
    })
}

/// Build an ActionDispatcher targeting a specific connection by id.
///
/// Unlike [`dispatcher_for_project`], this needs no project — it's for
/// folder-scoped and workspace-global actions, which carry no project to
/// resolve a connection from. The caller supplies the connection id (e.g.
/// extracted from a `remote:<conn>:<id>` folder id, or
/// `LOCAL_DAEMON_CONNECTION_ID` for a brand-new folder). The returned
/// dispatcher's `dispatch` still runs id-stripping against this connection id.
/// Returns `None` if the remote manager is unavailable.
pub fn dispatcher_for_connection(
    connection_id: &str,
    window_id: WindowId,
    workspace: &Entity<Workspace>,
    focus_manager: &Entity<FocusManager>,
    remote_manager: &Option<Entity<RemoteConnectionManager>>,
) -> Option<ActionDispatcher> {
    let manager = remote_manager.as_ref()?;
    Some(ActionDispatcher::Remote {
        connection_id: connection_id.to_string(),
        manager: manager.clone(),
        workspace: workspace.clone(),
        focus_manager: focus_manager.clone(),
        window_id,
    })
}

/// Routes terminal and service actions to either local execution or remote HTTP.
///
/// Passed through the view hierarchy (ProjectColumn → LayoutContainer → TerminalPane)
/// so all action handlers dispatch through this without knowing if the project is
/// local or remote.
#[derive(Clone)]
pub enum ActionDispatcher {
    /// Remote project — send actions via HTTP to the remote server.
    /// Visual/presentation actions (split sizes, minimize, fullscreen, active tab, focus)
    /// are executed locally on the client workspace to avoid server round-trips
    /// and to survive state syncs. `window_id` carries the originating window
    /// for deferred focus after remote terminal creation.
    Remote {
        connection_id: String,
        manager: Entity<RemoteConnectionManager>,
        workspace: Entity<Workspace>,
        focus_manager: Entity<FocusManager>,
        window_id: WindowId,
    },
}

impl ActionDispatcher {
    pub fn shares_local_filesystem(&self) -> bool {
        let Self::Remote { connection_id, .. } = self;
        connection_id == okena_transport::client::LOCAL_DAEMON_CONNECTION_ID
    }

    pub fn supports_start_page(&self, cx: &gpui::App) -> bool {
        let Self::Remote {
            connection_id,
            manager,
            ..
        } = self;
        manager.read(cx).supports_start_page(connection_id)
    }

    fn dispatch_command_tab(
        &self,
        action: ActionRequest,
        project_id: String,
        cx: &mut impl AppContext,
    ) {
        let Self::Remote {
            connection_id,
            manager,
            workspace,
            focus_manager,
            window_id,
        } = self;
        let action = strip_remote_ids(action, connection_id);
        let connection_id = connection_id.clone();
        let focus_manager = focus_manager.downgrade();
        let workspace = workspace.downgrade();
        let window_id = *window_id;
        manager.update(cx, |manager, cx| {
            if !manager.supports_command_tabs(&connection_id) {
                crate::workspace::toast::ToastManager::error(
                    "Command tabs are unavailable on this daemon",
                    cx,
                );
                return;
            }
            let reveal_terminals = crate::settings::settings_entity(cx)
                .read(cx)
                .settings
                .expand_terminal_list_on_open;
            let result = manager.send_action_with_result(&connection_id, action, cx);
            cx.spawn(async move |_, cx| {
                // Request failures already reach the user as a connection warning.
                let value = match result.await {
                    Ok(value) => value,
                    Err(error) => {
                        log::warn!("Command tab launch failed: {error}");
                        return;
                    }
                };
                let Some(terminal_id) = confirmed_terminal_id(&value) else {
                    log::error!("Command tab action returned no terminal ID");
                    return;
                };
                let terminal_id = make_prefixed_id(&connection_id, terminal_id);
                let _ = focus_manager.update(cx, |fm, cx| {
                    let _ = workspace.update(cx, |ws, cx| {
                        ws.request_terminal_focus(
                            fm,
                            window_id,
                            project_id,
                            terminal_id,
                            reveal_terminals,
                            cx,
                        );
                    });
                    cx.notify();
                });
            })
            .detach();
        });
    }

    fn queue_focus_for_next_remote_terminal(
        workspace: &Entity<Workspace>,
        window_id: WindowId,
        project_id: &str,
        cx: &mut impl AppContext,
    ) {
        let pid = project_id.to_string();
        workspace.update(cx, |ws, _cx| {
            let old_terminal_ids = ws
                .project(&pid)
                .and_then(|p| p.layout.as_ref())
                .map(|layout| layout.collect_pane_ids())
                .unwrap_or_default();
            ws.queue_pending_remote_focus(window_id, &pid, old_terminal_ids);
        });
    }

    /// Capture where focus should land once the daemon applies a close.
    ///
    /// The close itself still goes to the daemon; only the focus intent is
    /// resolved here, while the client's layout still holds the pane being
    /// closed. See `Workspace::queue_focus_after_close`.
    fn queue_focus_after_close(
        workspace: &Entity<Workspace>,
        focus_manager: &Entity<FocusManager>,
        window_id: WindowId,
        project_id: &str,
        closing_terminal_ids: &[String],
        cx: &mut impl AppContext,
    ) {
        let focused = focus_manager.read_with(cx, |fm, _cx| fm.focused_terminal_state());
        workspace.update(cx, |ws, _cx| {
            ws.queue_focus_after_close(
                window_id,
                project_id,
                closing_terminal_ids,
                focused.as_ref(),
            );
        });
    }

    /// Dispatch a standard action (split, close, create terminal, service action, etc.).
    ///
    /// A close that would take an agent session's agent pane is held until
    /// the user confirms it: closing that pane stops the agent.
    pub fn dispatch(&self, action: ActionRequest, cx: &mut impl AppContext) {
        if let Some(agent) = self.closes_an_agent(&action, cx) {
            crate::agent_close::ask(self.clone(), action, agent, cx);
            return;
        }
        self.dispatch_confirmed(action, cx);
    }

    /// Whether `action` closes an agent session's running agent pane, and if
    /// so which agent it runs, when that is known.
    fn closes_an_agent(
        &self,
        action: &ActionRequest,
        cx: &mut impl AppContext,
    ) -> Option<Option<String>> {
        let (project_id, terminal_ids) = match action {
            ActionRequest::CloseTerminal {
                project_id,
                terminal_id,
            } => (project_id, std::slice::from_ref(terminal_id)),
            ActionRequest::CloseTerminals {
                project_id,
                terminal_ids,
            } => (project_id, terminal_ids.as_slice()),
            _ => return None,
        };
        let Self::Remote { workspace, .. } = self;
        workspace.read_with(cx, |ws, _cx| {
            let project = ws.project(project_id)?;
            let agent = project.layout.as_ref()?.agent_terminal_id()?;
            terminal_ids
                .contains(&agent)
                .then(|| project.agent_pane_agent())
        })
    }

    /// Dispatch without asking first — for a close the user already confirmed.
    pub fn dispatch_confirmed(&self, action: ActionRequest, cx: &mut impl AppContext) {
        let Self::Remote {
            connection_id,
            manager,
            workspace,
            focus_manager,
            window_id,
        } = self;
        let mode = workspace.read_with(cx, |ws, _cx| ws.grid_layout_mode(*window_id));
        let action = canonicalize_layout_action(action, mode);
        let mut opening_project = None;

        // Visual/presentation actions are executed locally on the client
        // workspace. They never reach the server, so each client has
        // independent visual state that survives state syncs.
        match &action {
            ActionRequest::UpdateSplitSizes {
                project_id,
                path,
                sizes,
            } => {
                let pid = project_id.clone();
                let p = path.clone();
                let s = sizes.clone();
                // Use UI-only notify during drag to avoid auto-save spam;
                // final sizes are persisted on mouse-up.
                workspace.update(cx, |ws, cx| {
                    ws.update_split_sizes_ui_only(&pid, &p, s, cx);
                });
                return;
            }
            ActionRequest::ToggleMinimized {
                project_id,
                terminal_id,
            } => {
                let pid = project_id.clone();
                let tid = terminal_id.clone();
                workspace.update(cx, |ws, cx| {
                    ws.toggle_terminal_minimized_by_id(&pid, &tid, cx);
                });
                return;
            }
            ActionRequest::SetFullscreen {
                project_id,
                terminal_id,
                ..
            } => {
                let pid = project_id.clone();
                let tid = terminal_id.clone();
                let focus_manager = focus_manager.clone();
                focus_manager.update(cx, |fm, cx| {
                    workspace.update(cx, |ws, cx| match tid {
                        Some(tid) => ws.set_fullscreen_terminal(fm, pid, tid, cx),
                        None => ws.exit_fullscreen(fm, cx),
                    });
                    cx.notify();
                });
                return;
            }
            ActionRequest::SetActiveTab {
                project_id,
                path,
                index,
            } => {
                let pid = project_id.clone();
                let p = path.clone();
                let idx = *index;
                workspace.update(cx, |ws, cx| {
                    ws.set_active_tab(&pid, &p, idx, cx);
                });
                return;
            }
            ActionRequest::FocusTerminal {
                project_id,
                terminal_id,
                ..
            } => {
                let pid = project_id.clone();
                let activity_pid = pid.clone();
                let tid = terminal_id.clone();
                let focus_manager = focus_manager.clone();
                focus_manager.update(cx, |fm, cx| {
                    workspace.update(cx, |ws, cx| {
                        if let Some(project) = ws.project(&pid)
                            && let Some(ref layout) = project.layout
                            && let Some(path) = layout.find_terminal_path(&tid)
                        {
                            ws.set_focused_terminal(fm, pid, path, cx);
                        }
                    });
                    cx.notify();
                });
                let action = strip_remote_ids(
                    ActionRequest::RecordProjectActivity {
                        project_id: activity_pid,
                    },
                    connection_id,
                );
                let cid = connection_id.clone();
                manager.update(cx, |rm, cx| {
                    rm.send_action(&cid, action, cx);
                });
                return;
            }
            ActionRequest::CloseTerminal {
                project_id,
                terminal_id,
            } => {
                Self::queue_focus_after_close(
                    workspace,
                    focus_manager,
                    *window_id,
                    project_id,
                    std::slice::from_ref(terminal_id),
                    cx,
                );
                // Don't return — the daemon still performs the close
            }
            ActionRequest::CloseTerminals {
                project_id,
                terminal_ids,
            } => {
                Self::queue_focus_after_close(
                    workspace,
                    focus_manager,
                    *window_id,
                    project_id,
                    terminal_ids,
                    cx,
                );
                // Don't return — the daemon still performs the close
            }
            ActionRequest::AddCommandTab { project_id, .. } => {
                self.dispatch_command_tab(action.clone(), project_id.clone(), cx);
                return;
            }
            ActionRequest::CreateTerminal { project_id, .. }
            | ActionRequest::LaunchStartPage { project_id, .. }
            | ActionRequest::SplitTerminal { project_id, .. }
            | ActionRequest::AddTab { project_id, .. } => {
                // Focus waits for the mirrored pane. The reveal waits for the
                // result of this particular action, independent of snapshots.
                Self::queue_focus_for_next_remote_terminal(workspace, *window_id, project_id, cx);
                opening_project = Some(project_id.clone());
            }
            ActionRequest::CreateWorktree { branch, .. } => {
                // Record pending project visibility — the server assigns
                // the new worktree project ID, so the next state sync
                // applies the spawning-window rule when the branch-named
                // project first appears.
                let window_id = *window_id;
                let cid = connection_id.clone();
                let branch = branch.clone();
                workspace.update(cx, |ws, _cx| {
                    ws.queue_pending_remote_project_visibility(window_id, &cid, &branch, None);
                });
                // Don't return — action proceeds to be sent to server below
            }
            ActionRequest::AddDiscoveredWorktree {
                worktree_path,
                branch,
                ..
            } => {
                let window_id = *window_id;
                let cid = connection_id.clone();
                let name = discovered_worktree_project_name(worktree_path, branch);
                workspace.update(cx, |ws, _cx| {
                    ws.queue_pending_remote_project_visibility(window_id, &cid, &name, None);
                });
                // Don't return — action proceeds to be sent to server below
            }
            _ => {}
        }

        let mut action = strip_remote_ids(action, connection_id);
        let cid = connection_id.clone();
        manager.update(cx, |rm, cx| {
            if matches!(
                action,
                ActionRequest::CreateTerminal { .. }
                    | ActionRequest::SplitTerminal { .. }
                    | ActionRequest::AddTab { .. }
                    | ActionRequest::CreateWorktree { .. }
                    | ActionRequest::AddDiscoveredWorktree { .. }
            ) {
                action.set_show_start_page(
                    crate::settings::settings_entity(cx)
                        .read(cx)
                        .settings
                        .show_start_page,
                );
            }
            if let Some(project_id) = opening_project
                && crate::settings::settings_entity(cx)
                    .read(cx)
                    .settings
                    .expand_terminal_list_on_open
            {
                let result = rm.send_user_action_with_result(&cid, action, cx);
                let workspace = workspace.downgrade();
                let window_id = *window_id;
                cx.spawn(async move |_, cx| match result.await {
                    Ok(value) if confirmed_terminal_id(&value).is_some() => {
                        let _ = workspace.update(cx, |ws, cx| {
                            ws.expand_terminal_list(window_id, &project_id, cx);
                        });
                    }
                    Err(error) => log::warn!("Terminal launch failed: {error}"),
                    Ok(_) => {}
                })
                .detach();
            } else {
                rm.send_action(&cid, action, cx);
            }
        });
    }

    /// Persist the final split sizes to the daemon after an interactive drag.
    ///
    /// During a drag, `dispatch(UpdateSplitSizes)` only updates the local mirror
    /// (`update_split_sizes_ui_only`) to avoid per-frame server round-trips. On
    /// mouse-up this sends the final ratios to the daemon so they're persisted to
    /// `workspace.json` and survive reconnect / restart and reach other clients.
    /// The mirror already holds these sizes; the daemon's state sync preserves
    /// them on this client via `LayoutNode::merge_visual_state`.
    pub fn commit_split_sizes(
        &self,
        project_id: &str,
        layout_path: &[usize],
        sizes: Vec<f32>,
        cx: &mut impl AppContext,
    ) {
        let Self::Remote {
            connection_id,
            manager,
            ..
        } = self;
        let action = strip_remote_ids(
            ActionRequest::UpdateSplitSizes {
                project_id: project_id.to_string(),
                path: layout_path.to_vec(),
                sizes,
            },
            connection_id,
        );
        let cid = connection_id.clone();
        manager.update(cx, |rm, cx| {
            rm.send_action(&cid, action, cx);
        });
    }

    /// Split a terminal via the server.
    pub fn split_terminal(
        &self,
        project_id: &str,
        layout_path: &[usize],
        direction: crate::workspace::state::SplitDirection,
        cx: &mut impl AppContext,
    ) {
        self.dispatch(
            ActionRequest::SplitTerminal {
                start_page: false,
                project_id: project_id.to_string(),
                path: layout_path.to_vec(),
                direction,
                shell_type: None,
            },
            cx,
        );
    }

    /// Add a tab via the server.
    pub fn add_tab(
        &self,
        project_id: &str,
        layout_path: &[usize],
        in_group: bool,
        cx: &mut impl AppContext,
    ) {
        self.add_tab_with_shell(project_id, layout_path, in_group, None, cx);
    }

    /// Add a tab running a specific shell — a coding agent, say — instead of
    /// the project default.
    pub fn add_tab_with_shell(
        &self,
        project_id: &str,
        layout_path: &[usize],
        in_group: bool,
        shell_type: Option<okena_terminal::shell_config::ShellType>,
        cx: &mut impl AppContext,
    ) {
        self.dispatch(
            ActionRequest::AddTab {
                start_page: false,
                project_id: project_id.to_string(),
                path: layout_path.to_vec(),
                in_group,
                shell_type,
            },
            cx,
        );
    }
}

impl ActionDispatcher {
    /// Upload a pasted clipboard image to the remote server.
    ///
    /// The server writes the bytes to a temp file on its own filesystem and
    /// bracketed-pastes that path into the terminal, so a server-side TUI like
    /// Claude Code can read it. `terminal_id` is the local (prefixed) id; the
    /// `remote:{cid}:` prefix is stripped before upload.
    pub fn upload_remote_paste_image(
        &self,
        terminal_id: &str,
        mime: &str,
        bytes: Vec<u8>,
        cx: &mut impl AppContext,
    ) {
        let Self::Remote {
            connection_id,
            manager,
            ..
        } = self;
        let remote_terminal_id = strip_prefix(terminal_id, connection_id);
        let cid = connection_id.clone();
        let mime = mime.to_string();
        manager.update(cx, |rm, cx| {
            rm.upload_paste_image(&cid, &remote_terminal_id, &mime, bytes, cx);
        });
    }

    pub fn upload_remote_paste_files(
        &self,
        terminal_id: &str,
        files: Vec<okena_views_terminal::RemotePasteFile>,
        cx: &mut impl AppContext,
    ) {
        let Self::Remote {
            connection_id,
            manager,
            ..
        } = self;
        let remote_terminal_id = strip_prefix(terminal_id, connection_id);
        let cid = connection_id.clone();
        let files = files
            .into_iter()
            .map(|file| (file.extension, file.bytes))
            .collect();
        manager.update(cx, |rm, cx| {
            rm.upload_paste_files(&cid, &remote_terminal_id, files, cx);
        });
    }
}

impl okena_views_terminal::ActionDispatch for ActionDispatcher {
    fn dispatch(&self, action: ActionRequest, cx: &mut gpui::App) {
        self.dispatch(action, cx);
    }

    fn start_page_shortcut_label(&self, shortcut: &str, cx: &gpui::App) -> Option<String> {
        crate::keybindings::start_page_shortcut_label(shortcut, cx)
    }

    fn shares_local_filesystem(&self) -> bool {
        self.shares_local_filesystem()
    }

    fn split_terminal(
        &self,
        project_id: &str,
        layout_path: &[usize],
        direction: crate::workspace::state::SplitDirection,
        cx: &mut gpui::App,
    ) {
        self.split_terminal(project_id, layout_path, direction, cx);
    }

    fn add_tab(&self, project_id: &str, layout_path: &[usize], in_group: bool, cx: &mut gpui::App) {
        self.add_tab(project_id, layout_path, in_group, cx);
    }

    fn upload_remote_paste_image(
        &self,
        terminal_id: &str,
        mime: &str,
        bytes: Vec<u8>,
        cx: &mut gpui::App,
    ) {
        self.upload_remote_paste_image(terminal_id, mime, bytes, cx);
    }

    fn upload_remote_paste_files(
        &self,
        terminal_id: &str,
        files: Vec<okena_views_terminal::RemotePasteFile>,
        cx: &mut gpui::App,
    ) {
        self.upload_remote_paste_files(terminal_id, files, cx);
    }

    fn export_buffer(&self, terminal_id: &str, cx: &mut gpui::App) -> Option<std::path::PathBuf> {
        let Self::Remote {
            connection_id,
            manager,
            ..
        } = self;
        let remote_terminal_id = strip_prefix(terminal_id, connection_id);
        // Resolve the connection's HTTP params, then drop the borrow before the
        // blocking request.
        let (config, token) = {
            let rm = manager.read(cx);
            let (config, _, _) = rm
                .connections()
                .into_iter()
                .find(|(c, _, _)| &c.id == connection_id)?;
            (config.clone(), config.effective_auth_token()?)
        };
        let action = okena_core::api::ActionRequest::ExportBuffer {
            terminal_id: remote_terminal_id.clone(),
        };
        let value = okena_transport::remote_action::RemoteActionClient::new(config, token)
            .post_action(action)
            .ok()??;
        let content = value.get("content").and_then(|v| v.as_str())?;
        let mut path = std::env::temp_dir();
        path.push(format!(
            "{}.txt",
            export_file_stem(connection_id, &remote_terminal_id)
        ));
        std::fs::write(&path, content).ok()?;
        Some(path)
    }
}

/// Filename stem for an exported terminal buffer. Both ids are needed: a prefix
/// of the display id is `remote:l` for every local-daemon terminal, and the
/// colon it contains is not a portable path character.
fn export_file_stem(connection_id: &str, terminal_id: &str) -> String {
    fn sanitize(s: &str) -> String {
        s.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect()
    }
    format!(
        "terminal-{}-{}",
        sanitize(connection_id),
        sanitize(terminal_id)
    )
}

/// Strip the `remote:{connection_id}:` prefix from terminal and project IDs before sending to server.
/// Context refs with any okena-side project id stripped for the daemon.
fn strip_context_refs(
    refs: Vec<okena_core::context::ContextRef>,
    s: impl Fn(&str) -> String,
) -> Vec<okena_core::context::ContextRef> {
    use okena_core::context::ContextOwner;
    refs.into_iter()
        .map(|mut r| {
            if let ContextOwner::Project { project_id } = &r.owner {
                r.owner = ContextOwner::project(s(project_id));
            }
            r
        })
        .collect()
}

fn strip_remote_ids(action: ActionRequest, connection_id: &str) -> ActionRequest {
    let s = |id: &str| strip_prefix(id, connection_id);
    match action {
        ActionRequest::ReportAgentSession {
            terminal_id,
            agent,
            event,
        } => ActionRequest::ReportAgentSession {
            terminal_id: s(&terminal_id),
            agent,
            event,
        },
        ActionRequest::GetAgentSession { terminal_id } => ActionRequest::GetAgentSession {
            terminal_id: s(&terminal_id),
        },
        ActionRequest::SendText { terminal_id, text } => ActionRequest::SendText {
            terminal_id: s(&terminal_id),
            text,
        },
        ActionRequest::SendBytes { terminal_id, data } => ActionRequest::SendBytes {
            terminal_id: s(&terminal_id),
            data,
        },
        ActionRequest::RunCommand {
            terminal_id,
            command,
        } => ActionRequest::RunCommand {
            terminal_id: s(&terminal_id),
            command,
        },
        ActionRequest::SendSpecialKey { terminal_id, key } => ActionRequest::SendSpecialKey {
            terminal_id: s(&terminal_id),
            key,
        },
        ActionRequest::SplitTerminal {
            start_page,
            project_id,
            path,
            direction,
            shell_type,
        } => ActionRequest::SplitTerminal {
            start_page,
            project_id: s(&project_id),
            path,
            direction,
            shell_type,
        },
        ActionRequest::CloseTerminal {
            project_id,
            terminal_id,
        } => ActionRequest::CloseTerminal {
            project_id: s(&project_id),
            terminal_id: s(&terminal_id),
        },
        ActionRequest::CloseTerminals {
            project_id,
            terminal_ids,
        } => ActionRequest::CloseTerminals {
            project_id: s(&project_id),
            terminal_ids: terminal_ids.iter().map(|id| s(id)).collect(),
        },
        ActionRequest::FocusTerminal {
            project_id,
            terminal_id,
            window,
        } => ActionRequest::FocusTerminal {
            project_id: s(&project_id),
            terminal_id: s(&terminal_id),
            window,
        },
        ActionRequest::RecordProjectActivity { project_id } => {
            ActionRequest::RecordProjectActivity {
                project_id: s(&project_id),
            }
        }
        ActionRequest::ReadContent {
            terminal_id,
            scrollback,
        } => ActionRequest::ReadContent {
            terminal_id: s(&terminal_id),
            scrollback,
        },
        ActionRequest::UndoSoftClose { terminal_id } => ActionRequest::UndoSoftClose {
            terminal_id: s(&terminal_id),
        },
        ActionRequest::CloseTerminalNow { terminal_id } => ActionRequest::CloseTerminalNow {
            terminal_id: s(&terminal_id),
        },
        ActionRequest::ExportBuffer { terminal_id } => ActionRequest::ExportBuffer {
            terminal_id: s(&terminal_id),
        },
        ActionRequest::Resize {
            terminal_id,
            cols,
            rows,
        } => ActionRequest::Resize {
            terminal_id: s(&terminal_id),
            cols,
            rows,
        },
        ActionRequest::LaunchStartPage {
            project_id,
            page_id,
            shell,
            command,
        } => ActionRequest::LaunchStartPage {
            project_id: s(&project_id),
            page_id: page_id.map(|id| s(&id)),
            shell,
            command,
        },
        ActionRequest::CreateTerminal {
            start_page,
            project_id,
        } => ActionRequest::CreateTerminal {
            start_page,
            project_id: s(&project_id),
        },
        ActionRequest::UpdateSplitSizes {
            project_id,
            path,
            sizes,
        } => ActionRequest::UpdateSplitSizes {
            project_id: s(&project_id),
            path,
            sizes,
        },
        ActionRequest::ToggleMinimized {
            project_id,
            terminal_id,
        } => ActionRequest::ToggleMinimized {
            project_id: s(&project_id),
            terminal_id: s(&terminal_id),
        },
        ActionRequest::SetFullscreen {
            project_id,
            terminal_id,
            window,
        } => ActionRequest::SetFullscreen {
            project_id: s(&project_id),
            terminal_id: terminal_id.map(|id| s(&id)),
            window,
        },
        ActionRequest::SetProjectLayout { mode, window } => {
            ActionRequest::SetProjectLayout { mode, window }
        }
        ActionRequest::SetOverviewStatusLanes { on, window } => {
            ActionRequest::SetOverviewStatusLanes { on, window }
        }
        ActionRequest::RenameTerminal {
            project_id,
            terminal_id,
            name,
        } => ActionRequest::RenameTerminal {
            project_id: s(&project_id),
            terminal_id: s(&terminal_id),
            name,
        },
        ActionRequest::SetProjectStatus { project_id, status } => ActionRequest::SetProjectStatus {
            project_id: s(&project_id),
            status,
        },
        ActionRequest::SetStatusLanes {
            project_id,
            on,
            window,
        } => ActionRequest::SetStatusLanes {
            project_id: s(&project_id),
            on,
            window,
        },
        ActionRequest::SwitchTerminalShell {
            project_id,
            terminal_id,
            shell,
        } => ActionRequest::SwitchTerminalShell {
            project_id: s(&project_id),
            terminal_id: s(&terminal_id),
            shell,
        },
        ActionRequest::AddTab {
            start_page,
            project_id,
            path,
            in_group,
            shell_type,
        } => ActionRequest::AddTab {
            start_page,
            project_id: s(&project_id),
            path,
            in_group,
            // A shell is a program name, not an okena id.
            shell_type,
        },
        ActionRequest::AddCommandTab {
            project_id,
            terminal_id,
            shell,
            command,
        } => ActionRequest::AddCommandTab {
            project_id: s(&project_id),
            terminal_id: s(&terminal_id),
            shell,
            command,
        },
        ActionRequest::SetActiveTab {
            project_id,
            path,
            index,
        } => ActionRequest::SetActiveTab {
            project_id: s(&project_id),
            path,
            index,
        },
        ActionRequest::MoveTab {
            project_id,
            path,
            from_index,
            to_index,
        } => ActionRequest::MoveTab {
            project_id: s(&project_id),
            path,
            from_index,
            to_index,
        },
        ActionRequest::MoveTerminalToTabGroup {
            project_id,
            terminal_id,
            target_path,
            position,
            target_project_id,
        } => ActionRequest::MoveTerminalToTabGroup {
            project_id: s(&project_id),
            terminal_id: s(&terminal_id),
            target_path,
            position,
            target_project_id: target_project_id.map(|id| s(&id)),
        },
        ActionRequest::MovePaneTo {
            project_id,
            terminal_id,
            target_project_id,
            target_terminal_id,
            zone,
        } => ActionRequest::MovePaneTo {
            project_id: s(&project_id),
            terminal_id: s(&terminal_id),
            target_project_id: s(&target_project_id),
            target_terminal_id: s(&target_terminal_id),
            zone,
        },
        ActionRequest::GitStatus { project_id } => ActionRequest::GitStatus {
            project_id: s(&project_id),
        },
        ActionRequest::GitPrChecks { project_id, number } => ActionRequest::GitPrChecks {
            project_id: s(&project_id),
            number,
        },
        ActionRequest::GitDiffSummary { project_id } => ActionRequest::GitDiffSummary {
            project_id: s(&project_id),
        },
        ActionRequest::GitDiff {
            project_id,
            mode,
            ignore_whitespace,
        } => ActionRequest::GitDiff {
            project_id: s(&project_id),
            mode,
            ignore_whitespace,
        },
        ActionRequest::GitDiffFiles {
            project_id,
            mode,
            ignore_whitespace,
        } => ActionRequest::GitDiffFiles {
            project_id: s(&project_id),
            mode,
            ignore_whitespace,
        },
        ActionRequest::GitFileDiff {
            project_id,
            mode,
            ignore_whitespace,
            old_path,
            new_path,
        } => ActionRequest::GitFileDiff {
            project_id: s(&project_id),
            mode,
            ignore_whitespace,
            old_path,
            new_path,
        },
        ActionRequest::ReviewComposition {
            project_id,
            mode,
            ignore_whitespace,
        } => ActionRequest::ReviewComposition {
            project_id: s(&project_id),
            mode,
            ignore_whitespace,
        },
        ActionRequest::GitBranches { project_id } => ActionRequest::GitBranches {
            project_id: s(&project_id),
        },
        ActionRequest::GitListPullRequests {
            project_id,
            limit,
            query,
        } => ActionRequest::GitListPullRequests {
            project_id: s(&project_id),
            limit,
            query,
        },
        ActionRequest::GitFileContents {
            project_id,
            file_path,
            mode,
        } => ActionRequest::GitFileContents {
            project_id: s(&project_id),
            file_path,
            mode,
        },
        ActionRequest::GitBinaryFileContents {
            project_id,
            old_path,
            new_path,
            mode,
        } => ActionRequest::GitBinaryFileContents {
            project_id: s(&project_id),
            old_path,
            new_path,
            mode,
        },
        ActionRequest::AddProject {
            start_page,
            name,
            path,
            nest_worktree,
        } => ActionRequest::AddProject {
            start_page,
            name,
            path,
            nest_worktree,
        },
        ActionRequest::CloneProject {
            start_page,
            url,
            parent_dir,
            directory,
            name,
        } => ActionRequest::CloneProject {
            start_page,
            url,
            parent_dir,
            directory,
            name,
        },
        ActionRequest::ReorderProjectInFolder {
            folder_id,
            project_id,
            new_index,
        } => ActionRequest::ReorderProjectInFolder {
            folder_id: s(&folder_id),
            project_id: s(&project_id),
            new_index,
        },
        ActionRequest::SetProjectColor { project_id, color } => ActionRequest::SetProjectColor {
            project_id: s(&project_id),
            color,
        },
        ActionRequest::SetFolderColor { folder_id, color } => ActionRequest::SetFolderColor {
            folder_id: s(&folder_id),
            color,
        },
        ActionRequest::StartService {
            project_id,
            service_name,
        } => ActionRequest::StartService {
            project_id: s(&project_id),
            service_name,
        },
        ActionRequest::StopService {
            project_id,
            service_name,
        } => ActionRequest::StopService {
            project_id: s(&project_id),
            service_name,
        },
        ActionRequest::RestartService {
            project_id,
            service_name,
        } => ActionRequest::RestartService {
            project_id: s(&project_id),
            service_name,
        },
        ActionRequest::StartAllServices { project_id } => ActionRequest::StartAllServices {
            project_id: s(&project_id),
        },
        ActionRequest::StopAllServices { project_id } => ActionRequest::StopAllServices {
            project_id: s(&project_id),
        },
        ActionRequest::ReloadServices { project_id } => ActionRequest::ReloadServices {
            project_id: s(&project_id),
        },
        ActionRequest::CreateWorktree {
            project_id,
            branch,
            create_branch,
            window,
            layout,
            terminal_name,
            wait,
            start_page,
        } => ActionRequest::CreateWorktree {
            project_id: s(&project_id),
            branch,
            create_branch,
            window,
            layout,
            terminal_name,
            wait,
            start_page,
        },
        // Harness task actions. Only `TaskStartWork` carries an okena-side id;
        // the rest are provider-scoped and have nothing to translate. Task ids
        // are never stripped — they name the provider's own issue, which is
        // identical on every instance.
        ActionRequest::TaskStartWork {
            provider,
            task_external_id,
            project_ids,
            agent_root,
            branch,
            agent_command,
            model,
            note,
            coordinate,
            also,
            siblings,
            branches,
            hand_picked,
            context,
            started_by,
            claim,
            claim_note,
        } => ActionRequest::TaskStartWork {
            provider,
            task_external_id,
            // Every assigned project is an okena-side id and needs stripping.
            project_ids: project_ids.iter().map(|id| s(id)).collect(),
            // A filesystem path, branch names and a program name — none are
            // okena ids, so none are translated.
            agent_root,
            branch,
            agent_command,
            model,
            note,
            coordinate,
            also,
            siblings,
            branches,
            hand_picked,
            context: strip_context_refs(context, s),
            // The starting session is an okena-side id too.
            started_by: started_by.map(|id| s(&id)),
            claim,
            claim_note,
        },
        ActionRequest::TestEnvStart {
            project_id,
            checkout_id,
            backend,
            target,
        } => ActionRequest::TestEnvStart {
            project_id: s(&project_id),
            checkout_id: checkout_id.map(|id| s(&id)),
            backend,
            target,
        },
        ActionRequest::TestEnvStop {
            project_id,
            checkout_id,
            target,
            remove,
        } => ActionRequest::TestEnvStop {
            project_id: s(&project_id),
            checkout_id: checkout_id.map(|id| s(&id)),
            target,
            remove,
        },
        ActionRequest::TestEnvReport {
            project_id,
            url,
            label,
            checkout_id,
            role,
            tags,
            description,
        } => ActionRequest::TestEnvReport {
            project_id: s(&project_id),
            url,
            label,
            checkout_id: checkout_id.map(|id| s(&id)),
            role,
            tags,
            description,
        },
        ActionRequest::TestEnvStatus {
            project_id,
            refresh,
        } => ActionRequest::TestEnvStatus {
            project_id: s(&project_id),
            refresh,
        },
        ActionRequest::TestEnvDetect {
            project_id,
            checkout_id,
            start,
            backend,
        } => ActionRequest::TestEnvDetect {
            project_id: s(&project_id),
            checkout_id: checkout_id.map(|id| s(&id)),
            start,
            backend,
        },
        ActionRequest::TestEnvPropose {
            project_id,
            config,
            done,
            verified,
            notes,
        } => ActionRequest::TestEnvPropose {
            project_id: s(&project_id),
            config,
            done,
            verified,
            notes,
        },
        ActionRequest::TestEnvSave {
            project_id,
            checkout_id,
        } => ActionRequest::TestEnvSave {
            project_id: s(&project_id),
            checkout_id: checkout_id.map(|id| s(&id)),
        },
        ActionRequest::AgentRegisterAsset {
            project_id,
            kind,
            title,
            url,
            project,
            branch,
        } => ActionRequest::AgentRegisterAsset {
            project_id: s(&project_id),
            kind,
            title,
            url,
            // `project` is a human-facing repo label from the agent, not an
            // okena id — nothing to translate.
            project,
            branch,
        },
        ActionRequest::AgentReportStatus {
            project_id,
            status,
            state,
            question,
            suggestions,
            terminal_id,
        } => ActionRequest::AgentReportStatus {
            project_id: s(&project_id),
            status,
            state,
            question,
            suggestions,
            terminal_id: terminal_id.map(|id| s(&id)),
        },
        ActionRequest::AgentTestPlan {
            project_id,
            terminal_id,
            steps,
        } => ActionRequest::AgentTestPlan {
            project_id: s(&project_id),
            terminal_id: s(&terminal_id),
            steps,
        },
        ActionRequest::AgentTestStepStart {
            project_id,
            terminal_id,
            step,
        } => ActionRequest::AgentTestStepStart {
            project_id: s(&project_id),
            terminal_id: s(&terminal_id),
            step,
        },
        ActionRequest::AgentTestStepResult {
            project_id,
            terminal_id,
            step,
            outcome,
            reason,
            evidence,
        } => ActionRequest::AgentTestStepResult {
            project_id: s(&project_id),
            terminal_id: s(&terminal_id),
            step,
            outcome,
            reason,
            // Paths and URLs on the agent's host — not okena ids.
            evidence,
        },
        ActionRequest::AgentTestRunFinish {
            project_id,
            terminal_id,
            verdict,
            summary,
        } => ActionRequest::AgentTestRunFinish {
            project_id: s(&project_id),
            terminal_id: s(&terminal_id),
            verdict,
            summary,
        },
        ActionRequest::AgentSendInstruction { project_id, text } => {
            ActionRequest::AgentSendInstruction {
                project_id: s(&project_id),
                text,
            }
        }
        ActionRequest::LoopSet { project_id, goal } => ActionRequest::LoopSet {
            project_id: s(&project_id),
            goal,
        },
        ActionRequest::PrReviewCandidates { project_id, pr_url } => {
            ActionRequest::PrReviewCandidates {
                project_id: s(&project_id),
                pr_url,
            }
        }
        ActionRequest::PrRequestReview {
            project_id,
            pr_url,
            reviewer,
        } => ActionRequest::PrRequestReview {
            project_id: s(&project_id),
            pr_url,
            reviewer,
        },
        ActionRequest::AgentHookEvent {
            terminal_id,
            event,
            pushed_from,
        } => ActionRequest::AgentHookEvent {
            terminal_id: s(&terminal_id),
            event,
            pushed_from,
        },
        ActionRequest::AgentUsageReport {
            terminal_id,
            cost_usd,
            transcript_path,
        } => ActionRequest::AgentUsageReport {
            terminal_id: s(&terminal_id),
            cost_usd,
            transcript_path,
        },
        ActionRequest::AgentRestart { project_id } => ActionRequest::AgentRestart {
            project_id: s(&project_id),
        },
        ActionRequest::AgentStart { project_id } => ActionRequest::AgentStart {
            project_id: s(&project_id),
        },
        ActionRequest::AgentStop { project_id } => ActionRequest::AgentStop {
            project_id: s(&project_id),
        },
        ActionRequest::AgentClose { project_id } => ActionRequest::AgentClose {
            project_id: s(&project_id),
        },
        ActionRequest::AgentReopen { project_id, fresh } => ActionRequest::AgentReopen {
            project_id: s(&project_id),
            fresh,
        },
        ActionRequest::AgentMoveToSpace { project_id, space } => ActionRequest::AgentMoveToSpace {
            project_id: s(&project_id),
            space,
        },
        ActionRequest::TaskDeleteWorkspace {
            project_id,
            force,
            remove_worktrees,
            delete_branches,
        } => ActionRequest::TaskDeleteWorkspace {
            project_id: s(&project_id),
            force,
            remove_worktrees,
            delete_branches,
        },
        // Project ids are client-side and must be stripped for the daemon.
        ActionRequest::AgentStartSession {
            goal,
            brief,
            name,
            root,
            project_ids,
            agent_command,
            model,
            task_draft,
            task,
            purpose,
            context,
        } => ActionRequest::AgentStartSession {
            goal,
            brief,
            name,
            root,
            project_ids: project_ids.iter().map(|id| s(id)).collect(),
            agent_command,
            model,
            task_draft,
            task,
            purpose,
            context: strip_context_refs(context, s),
        },
        // Launch context: chosen projects, a context ref's owning project and
        // a terminal are okena-side ids. Store root keys and paths are the
        // daemon's own and cross unchanged.
        ActionRequest::ContextSearch {
            query,
            project_ids,
            terminal_id,
            limit,
        } => ActionRequest::ContextSearch {
            query,
            project_ids: project_ids.iter().map(|id| s(id)).collect(),
            terminal_id: terminal_id.as_deref().map(s),
            limit,
        },
        ActionRequest::ContextHit { item } => ActionRequest::ContextHit {
            item: strip_context_refs(vec![item.clone()], s)
                .pop()
                .unwrap_or(item),
        },
        ActionRequest::ContextRead { terminal_id, path } => ActionRequest::ContextRead {
            terminal_id: s(&terminal_id),
            path,
        },
        // Carries no ids, so nothing to strip.
        ActionRequest::PromptRender { flow, vars } => ActionRequest::PromptRender { flow, vars },
        // Library actions carry no ids — origin keys, paths and URLs are the
        // daemon's own, discovered and checked on its side.
        passthrough @ (ActionRequest::LibraryOrigins
        | ActionRequest::LibraryTree { .. }
        | ActionRequest::LibraryRead { .. }
        | ActionRequest::LibrarySearch { .. }
        | ActionRequest::LibraryWrite { .. }
        | ActionRequest::LibraryFileCreate { .. }
        | ActionRequest::LibraryFolderCreate { .. }
        | ActionRequest::LibraryFileRename { .. }
        | ActionRequest::LibraryFileDelete { .. }
        | ActionRequest::LibraryOverrides { .. }
        | ActionRequest::LibraryOverride { .. }
        | ActionRequest::LibraryLayering
        | ActionRequest::LibraryStoreClone { .. }
        | ActionRequest::LibraryStoreRegister { .. }
        | ActionRequest::LibraryStoreUnregister { .. }
        | ActionRequest::LibraryStoreSetup { .. }
        | ActionRequest::LibrarySetDefaultStore { .. }
        | ActionRequest::LibraryStoreFetch { .. }
        | ActionRequest::LibraryStorePull { .. }
        | ActionRequest::LibraryStoreCommit { .. }
        | ActionRequest::LibraryStorePush { .. }) => passthrough,
        // The two that start an agent carry the context picked for it, whose
        // refs name projects by this client's ids.
        ActionRequest::LibraryRefineDocument {
            root,
            path,
            request,
            agent_command,
            model,
            context,
        } => ActionRequest::LibraryRefineDocument {
            root,
            path,
            request,
            agent_command,
            model,
            context: strip_context_refs(context, s),
        },
        ActionRequest::LibraryDraft {
            root,
            request,
            name,
            agent_command,
            model,
            context,
        } => ActionRequest::LibraryDraft {
            root,
            request,
            name,
            agent_command,
            model,
            context: strip_context_refs(context, s),
        },
        // Project ids are client-side and must be stripped for the daemon.
        ActionRequest::ProjectScan {
            project_id,
            agent_command,
            model,
        } => ActionRequest::ProjectScan {
            project_id: s(&project_id),
            agent_command,
            model,
        },
        ActionRequest::ProjectMapRead { project_id } => ActionRequest::ProjectMapRead {
            project_id: s(&project_id),
        },
        ActionRequest::ProjectsScan {
            project_ids,
            agent_command,
            model,
        } => ActionRequest::ProjectsScan {
            project_ids: project_ids.iter().map(|id| s(id)).collect(),
            agent_command,
            model,
        },
        ActionRequest::ProjectLinks => ActionRequest::ProjectLinks,
        // Task actions carry provider ids, not okena ids, so they cross
        // unchanged.
        ActionRequest::TaskContainers { provider, scope } => {
            ActionRequest::TaskContainers { provider, scope }
        }
        ActionRequest::TaskCreate {
            provider,
            title,
            description,
            kind,
            parent_external_id,
            container_id,
            project_id,
        } => ActionRequest::TaskCreate {
            provider,
            title,
            description,
            kind,
            parent_external_id,
            container_id,
            // The session to record it on is an okena-side id.
            project_id: project_id.as_deref().map(s),
        },
        ActionRequest::TaskChildren {
            provider,
            task_external_id,
        } => ActionRequest::TaskChildren {
            provider,
            task_external_id,
        },
        passthrough @ (ActionRequest::TaskGet { .. }
        | ActionRequest::TaskUpdate { .. }
        | ActionRequest::TaskSetState { .. }
        | ActionRequest::TaskComment { .. }
        | ActionRequest::TaskGetMany { .. }
        | ActionRequest::TaskGroupList { .. }
        | ActionRequest::TaskGroupDetail { .. }
        | ActionRequest::TaskMemberGroups { .. }
        | ActionRequest::SpecChangeLocate { .. }) => passthrough,
        ActionRequest::TasksAuthStatus => ActionRequest::TasksAuthStatus,
        ActionRequest::TasksConnectApiKey {
            provider,
            api_key,
            organization_url,
        } => ActionRequest::TasksConnectApiKey {
            provider,
            api_key,
            organization_url,
        },
        ActionRequest::TasksDisconnect { provider } => ActionRequest::TasksDisconnect { provider },
        ActionRequest::TasksList { provider, scope } => ActionRequest::TasksList { provider, scope },
        ActionRequest::AddDiscoveredWorktree {
            parent_project_id,
            worktree_path,
            branch,
            start_page,
        } => ActionRequest::AddDiscoveredWorktree {
            parent_project_id: s(&parent_project_id),
            worktree_path,
            branch,
            start_page,
        },
        ActionRequest::SetProjectParent {
            project_id,
            parent_project_id,
        } => ActionRequest::SetProjectParent {
            project_id: s(&project_id),
            parent_project_id: parent_project_id.as_deref().map(s),
        },
        ActionRequest::RerunHook {
            project_id,
            terminal_id,
        } => ActionRequest::RerunHook {
            project_id: s(&project_id),
            terminal_id: s(&terminal_id),
        },
        ActionRequest::DismissHook {
            project_id,
            terminal_id,
        } => ActionRequest::DismissHook {
            project_id: s(&project_id),
            terminal_id: s(&terminal_id),
        },
        ActionRequest::GitCommitGraph {
            project_id,
            count,
            branch,
        } => ActionRequest::GitCommitGraph {
            project_id: s(&project_id),
            count,
            branch,
        },
        ActionRequest::GitListBranches { project_id } => ActionRequest::GitListBranches {
            project_id: s(&project_id),
        },
        ActionRequest::GitListWorktrees { project_id } => ActionRequest::GitListWorktrees {
            project_id: s(&project_id),
        },
        ActionRequest::WorktreeCloseInfo { project_id } => ActionRequest::WorktreeCloseInfo {
            project_id: s(&project_id),
        },
        ActionRequest::GenerateWorktreeBranchName { project_id } => {
            ActionRequest::GenerateWorktreeBranchName {
                project_id: s(&project_id),
            }
        }
        ActionRequest::GitListBranchesClassified { project_id } => {
            ActionRequest::GitListBranchesClassified {
                project_id: s(&project_id),
            }
        }
        ActionRequest::GitCheckoutLocalBranch { project_id, branch } => {
            ActionRequest::GitCheckoutLocalBranch {
                project_id: s(&project_id),
                branch,
            }
        }
        ActionRequest::GitCheckoutRemoteBranch {
            project_id,
            remote_branch,
        } => ActionRequest::GitCheckoutRemoteBranch {
            project_id: s(&project_id),
            remote_branch,
        },
        ActionRequest::GitCreateAndCheckoutBranch {
            project_id,
            new_name,
            start_point,
        } => ActionRequest::GitCreateAndCheckoutBranch {
            project_id: s(&project_id),
            new_name,
            start_point,
        },
        ActionRequest::GitStageFile {
            project_id,
            file_path,
        } => ActionRequest::GitStageFile {
            project_id: s(&project_id),
            file_path,
        },
        ActionRequest::GitUnstageFile {
            project_id,
            file_path,
        } => ActionRequest::GitUnstageFile {
            project_id: s(&project_id),
            file_path,
        },
        ActionRequest::GitDiscardFile {
            project_id,
            file_path,
        } => ActionRequest::GitDiscardFile {
            project_id: s(&project_id),
            file_path,
        },
        ActionRequest::GitBlame {
            project_id,
            relative_path,
        } => ActionRequest::GitBlame {
            project_id: s(&project_id),
            relative_path,
        },
        ActionRequest::GitFileHistory {
            project_id,
            relative_path,
            count,
        } => ActionRequest::GitFileHistory {
            project_id: s(&project_id),
            relative_path,
            count,
        },
        ActionRequest::ListFiles {
            project_id,
            show_ignored,
        } => ActionRequest::ListFiles {
            project_id: s(&project_id),
            show_ignored,
        },
        ActionRequest::ListDirectory {
            project_id,
            relative_path,
            show_ignored,
        } => ActionRequest::ListDirectory {
            project_id: s(&project_id),
            relative_path,
            show_ignored,
        },
        ActionRequest::ReadFile {
            project_id,
            relative_path,
        } => ActionRequest::ReadFile {
            project_id: s(&project_id),
            relative_path,
        },
        ActionRequest::ReadFileBytes {
            project_id,
            relative_path,
        } => ActionRequest::ReadFileBytes {
            project_id: s(&project_id),
            relative_path,
        },
        ActionRequest::ResolveProjectPath {
            project_id,
            relative_path,
        } => ActionRequest::ResolveProjectPath {
            project_id: s(&project_id),
            relative_path,
        },
        ActionRequest::ResolveTerminalPath { terminal_id, path } => {
            ActionRequest::ResolveTerminalPath {
                terminal_id: s(&terminal_id),
                path,
            }
        }
        ActionRequest::ResolvePath { path } => ActionRequest::ResolvePath { path },
        ActionRequest::ResolvePathInScope {
            root,
            relative_path,
        } => ActionRequest::ResolvePathInScope {
            root,
            relative_path,
        },
        ActionRequest::ListPathFiles { root, show_ignored } => {
            ActionRequest::ListPathFiles { root, show_ignored }
        }
        ActionRequest::ListPathDirectory {
            root,
            relative_path,
            show_ignored,
        } => ActionRequest::ListPathDirectory {
            root,
            relative_path,
            show_ignored,
        },
        ActionRequest::ReadPathFile {
            root,
            relative_path,
        } => ActionRequest::ReadPathFile {
            root,
            relative_path,
        },
        ActionRequest::ReadPathFileBytes {
            root,
            relative_path,
        } => ActionRequest::ReadPathFileBytes {
            root,
            relative_path,
        },
        ActionRequest::PathFileSize {
            root,
            relative_path,
        } => ActionRequest::PathFileSize {
            root,
            relative_path,
        },
        ActionRequest::SearchPathContent {
            root,
            query,
            case_sensitive,
            mode,
            max_results,
            file_glob,
            context_lines,
            show_ignored,
        } => ActionRequest::SearchPathContent {
            root,
            query,
            case_sensitive,
            mode,
            max_results,
            file_glob,
            context_lines,
            show_ignored,
        },
        ActionRequest::RenamePath {
            root,
            relative_path,
            new_name,
        } => ActionRequest::RenamePath {
            root,
            relative_path,
            new_name,
        },
        ActionRequest::DeletePath {
            root,
            relative_path,
        } => ActionRequest::DeletePath {
            root,
            relative_path,
        },
        ActionRequest::ReadTerminalFile { terminal_id, path } => ActionRequest::ReadTerminalFile {
            terminal_id: s(&terminal_id),
            path,
        },
        ActionRequest::ReadTerminalFileBytes { terminal_id, path } => {
            ActionRequest::ReadTerminalFileBytes {
                terminal_id: s(&terminal_id),
                path,
            }
        }
        ActionRequest::TerminalFileSize { terminal_id, path } => ActionRequest::TerminalFileSize {
            terminal_id: s(&terminal_id),
            path,
        },
        ActionRequest::FileSize {
            project_id,
            relative_path,
        } => ActionRequest::FileSize {
            project_id: s(&project_id),
            relative_path,
        },
        ActionRequest::SearchContent {
            project_id,
            query,
            case_sensitive,
            mode,
            max_results,
            file_glob,
            context_lines,
            show_ignored,
        } => ActionRequest::SearchContent {
            project_id: s(&project_id),
            query,
            case_sensitive,
            mode,
            max_results,
            file_glob,
            context_lines,
            show_ignored,
        },
        ActionRequest::RenameFile {
            project_id,
            relative_path,
            new_name,
        } => ActionRequest::RenameFile {
            project_id: s(&project_id),
            relative_path,
            new_name,
        },
        ActionRequest::DeleteFile {
            project_id,
            relative_path,
        } => ActionRequest::DeleteFile {
            project_id: s(&project_id),
            relative_path,
        },
        ActionRequest::CreateFile {
            project_id,
            relative_path,
        } => ActionRequest::CreateFile {
            project_id: s(&project_id),
            relative_path,
        },
        ActionRequest::CreateDirectory {
            project_id,
            relative_path,
        } => ActionRequest::CreateDirectory {
            project_id: s(&project_id),
            relative_path,
        },
        ActionRequest::RenameProject { project_id, name } => ActionRequest::RenameProject {
            project_id: s(&project_id),
            name,
        },
        ActionRequest::UpdateProjectHooks { project_id, hooks } => {
            ActionRequest::UpdateProjectHooks {
                project_id: s(&project_id),
                hooks,
            }
        }
        ActionRequest::RenameProjectDirectory {
            project_id,
            new_name,
        } => ActionRequest::RenameProjectDirectory {
            project_id: s(&project_id),
            new_name,
        },
        ActionRequest::ChangeProjectPath {
            project_id,
            new_path,
        } => ActionRequest::ChangeProjectPath {
            project_id: s(&project_id),
            new_path,
        },
        ActionRequest::DeleteProject { project_id } => ActionRequest::DeleteProject {
            project_id: s(&project_id),
        },
        ActionRequest::SetProjectShowInOverview {
            project_id,
            show,
            window,
        } => ActionRequest::SetProjectShowInOverview {
            project_id: s(&project_id),
            show,
            window,
        },
        ActionRequest::RemoveWorktreeProject { project_id, force } => {
            ActionRequest::RemoveWorktreeProject {
                project_id: s(&project_id),
                force,
            }
        }
        ActionRequest::ForceRemoveWorktreeProject { project_id } => {
            ActionRequest::ForceRemoveWorktreeProject {
                project_id: s(&project_id),
            }
        }
        ActionRequest::CloseWorktree {
            project_id,
            merge,
            stash,
            fetch,
            push,
            delete_branch,
        } => ActionRequest::CloseWorktree {
            project_id: s(&project_id),
            merge,
            stash,
            fetch,
            push,
            delete_branch,
        },
        ActionRequest::CreateFolder { name } => ActionRequest::CreateFolder { name },
        ActionRequest::DeleteFolder { folder_id } => ActionRequest::DeleteFolder {
            folder_id: s(&folder_id),
        },
        ActionRequest::RenameFolder { folder_id, name } => ActionRequest::RenameFolder {
            folder_id: s(&folder_id),
            name,
        },
        ActionRequest::MoveProjectToFolder {
            project_id,
            folder_id,
            position,
        } => ActionRequest::MoveProjectToFolder {
            project_id: s(&project_id),
            folder_id: s(&folder_id),
            position,
        },
        ActionRequest::MoveProjectOutOfFolder {
            project_id,
            top_level_index,
        } => ActionRequest::MoveProjectOutOfFolder {
            project_id: s(&project_id),
            top_level_index,
        },
        ActionRequest::MoveProject {
            project_id,
            new_index,
        } => ActionRequest::MoveProject {
            project_id: s(&project_id),
            new_index,
        },
        ActionRequest::MoveItemInOrder { item_id, new_index } => ActionRequest::MoveItemInOrder {
            // `item_id` is a folder or top-level project id; strip_prefix is a
            // no-op on an already-local id.
            item_id: s(&item_id),
            new_index,
        },
        ActionRequest::ToggleProjectPinned { project_id } => ActionRequest::ToggleProjectPinned {
            project_id: s(&project_id),
        },
        ActionRequest::WireframeRegister {
            project_id,
            wireframe,
        } => ActionRequest::WireframeRegister {
            project_id: s(&project_id),
            wireframe,
        },
        ActionRequest::WireframeStatus { project_id } => ActionRequest::WireframeStatus {
            project_id: s(&project_id),
        },
        ActionRequest::WireframeReview {
            project_id,
            wireframe_id,
            verdict,
            text,
            screens,
        } => ActionRequest::WireframeReview {
            project_id: s(&project_id),
            wireframe_id,
            verdict,
            text,
            screens,
        },
        ActionRequest::WireframeCreate {
            project_id,
            mode,
            note,
            machine,
            relay,
        } => ActionRequest::WireframeCreate {
            project_id: s(&project_id),
            mode,
            note,
            machine,
            relay,
        },
        ActionRequest::WireframeShare {
            project_id,
            wireframe_id,
        } => ActionRequest::WireframeShare {
            project_id: s(&project_id),
            wireframe_id,
        },
        ActionRequest::WireframeOpen {
            project_id,
            wireframe_id,
            screen,
        } => ActionRequest::WireframeOpen {
            project_id: s(&project_id),
            wireframe_id,
            screen,
        },
        ActionRequest::AgentStartInGroup {
            project_id,
            agent_command,
            goal,
        } => ActionRequest::AgentStartInGroup {
            project_id: s(&project_id),
            agent_command,
            goal,
        },
        ActionRequest::AgentSetStartedBy {
            project_id,
            started_by,
        } => ActionRequest::AgentSetStartedBy {
            project_id: s(&project_id),
            started_by: started_by.map(|id| s(&id)),
        },
        ActionRequest::ReorderWorktree {
            parent_id,
            worktree_id,
            new_index,
        } => ActionRequest::ReorderWorktree {
            parent_id: s(&parent_id),
            worktree_id: s(&worktree_id),
            new_index,
        },
        ActionRequest::SetWorktreeColorOverride { project_id, color } => {
            ActionRequest::SetWorktreeColorOverride {
                project_id: s(&project_id),
                color,
            }
        }
        // Session + app-scoped actions carry no project/terminal ids to remap.
        a @ (ActionRequest::ListSessions
        | ActionRequest::LoadSession { .. }
        | ActionRequest::SaveSession { .. }
        | ActionRequest::RenameSession { .. }
        | ActionRequest::DeleteSession { .. }
        | ActionRequest::ImportWorkspace { .. }
        | ActionRequest::ExportWorkspace { .. }
        | ActionRequest::GetSettings
        | ActionRequest::GetSettingsSchema
        | ActionRequest::SetSettings { .. }
        | ActionRequest::GetThemes
        | ActionRequest::GetTheme { .. }
        | ActionRequest::SetTheme { .. }
        | ActionRequest::SetSystemAppearance { .. }
        | ActionRequest::SaveCustomTheme { .. }
        | ActionRequest::ListActions
        | ActionRequest::InvokeAction { .. }
        // Extension ids and row ids are the extension's own, not okena's.
        | ActionRequest::ExtensionPreview { .. }
        | ActionRequest::ExtensionInstall { .. }
        | ActionRequest::ExtensionPreviewUpdate { .. }
        | ActionRequest::ExtensionUpdate { .. }
        | ActionRequest::ExtensionCheckUpdates
        | ActionRequest::ExtensionReload { .. }
        | ActionRequest::ExtensionRemove { .. }
        | ActionRequest::ExtensionRefresh { .. }
        | ActionRequest::ExtensionRecheck { .. }
        | ActionRequest::ExtensionRunAction { .. }
        | ActionRequest::ExtensionQuery { .. }
        | ActionRequest::ExtensionAgentCall { .. }
        | ActionRequest::ExtensionAgentTools { .. }
        | ActionRequest::ExtensionConfirm { .. }
        // A space id and a connection id mean the same thing on both sides.
        | ActionRequest::SpaceCreate { .. }
        | ActionRequest::SpaceRename { .. }
        | ActionRequest::SpaceContents { .. }
        | ActionRequest::SpaceDelete { .. }
        | ActionRequest::SpaceActivate { .. }
        | ActionRequest::SpaceStep { .. }
        | ActionRequest::SpaceActivateNth { .. }
        | ActionRequest::SpaceSetConnection { .. }
        | ActionRequest::SpaceSetFilters { .. }
        | ActionRequest::TaskConnections
        | ActionRequest::TaskConnectionAdd { .. }
        | ActionRequest::TaskConnectionRename { .. }
        | ActionRequest::TaskConnectionRemove { .. }
        | ActionRequest::AiProxy { .. }
        | ActionRequest::AutomationsStatus
        | ActionRequest::AutomationsRun { .. }
        | ActionRequest::AutomationsIntakeRun { .. }
        | ActionRequest::AutomationsApproveRun { .. }
        | ActionRequest::AutomationsSetSecret { .. }
        | ActionRequest::AutomationsIntegrations
        | ActionRequest::PullRequestsMine
        | ActionRequest::LoopStatus
        | ActionRequest::OrchestratorTool { .. }
        | ActionRequest::OrchestratorOpen
        | ActionRequest::OrchestratorStatus
        | ActionRequest::AgentHandover { .. }
        | ActionRequest::AgentHandoverUpload { .. }
        | ActionRequest::AgentHandoverReceive { .. }
        | ActionRequest::AgentHandoverAttach { .. }
        | ActionRequest::MachineJoin { .. }
        | ActionRequest::MachineJoinStatus { .. }
        | ActionRequest::MachineList
        | ActionRequest::MachineRemove { .. }
        | ActionRequest::MachineSetupStatus
        | ActionRequest::MachineSetupApply { .. }
        | ActionRequest::MachineSetupExport
        | ActionRequest::MachineImport { .. }
        | ActionRequest::AgentAdoptSession { .. }
        | ActionRequest::GetWorktreeSetup { .. }
        | ActionRequest::SetWorktreeSetup { .. }
        | ActionRequest::WorktreeSetupSyncSecrets { .. }) => a,
        ActionRequest::AgentReportSpec { project_id, spec } => ActionRequest::AgentReportSpec {
            project_id: s(&project_id),
            spec,
        },
        ActionRequest::SpecChangeStatus { project_id } => ActionRequest::SpecChangeStatus {
            project_id: s(&project_id),
        },
        ActionRequest::AgentStudio { project_id } => ActionRequest::AgentStudio {
            project_id: s(&project_id),
        },
        // A run names its repository as a project of the daemon it runs on.
        ActionRequest::ProjectRunStart { mut spec } => {
            spec.repo = s(&spec.repo);
            ActionRequest::ProjectRunStart { spec }
        }
        a @ (ActionRequest::ProjectRunStatus { .. } | ActionRequest::ProjectRunControl { .. }) => a,
        ActionRequest::SpecDetect { project_id, again } => ActionRequest::SpecDetect {
            project_id: s(&project_id),
            again,
        },
        ActionRequest::SpecLinkSet { project_id, link } => ActionRequest::SpecLinkSet {
            project_id: s(&project_id),
            link,
        },
        ActionRequest::SpecDetectAnswer { project_id, answer } => {
            ActionRequest::SpecDetectAnswer {
                project_id: s(&project_id),
                answer,
            }
        }
        ActionRequest::SpecCandidates { project_id } => ActionRequest::SpecCandidates {
            project_id: s(&project_id),
        },
        ActionRequest::SpecFromSession {
            project_id,
            mode,
            root,
            agent_command,
            model,
        } => ActionRequest::SpecFromSession {
            project_id: s(&project_id),
            mode,
            root,
            agent_command,
            model,
        },
        ActionRequest::SpecBuildStart {
            root,
            title,
            description,
            sources,
            kind,
            agent_command,
            model,
            context,
        } => ActionRequest::SpecBuildStart {
            root,
            title,
            description,
            sources,
            kind,
            agent_command,
            model,
            context: strip_context_refs(context, s),
        },
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::workspace::state::SplitDirection;

    #[test]
    fn reveal_requires_a_terminal_id_from_the_action_response() {
        use serde_json::json;

        assert_eq!(
            confirmed_terminal_id(&json!({"terminal_ids": ["new-id"]})),
            Some("new-id")
        );
        for response in [
            json!({"ok": true}),
            json!({"terminal_ids": []}),
            json!({"terminal_ids": [""]}),
            json!({"terminal_ids": [null]}),
        ] {
            assert_eq!(confirmed_terminal_id(&response), None);
        }
    }

    #[test]
    fn export_stems_are_distinct_per_terminal_and_connection() {
        let a = export_file_stem("local-daemon", "1111aaaa");
        let b = export_file_stem("local-daemon", "2222bbbb");
        let c = export_file_stem("box.lan:8443", "1111aaaa");

        assert_ne!(a, b);
        assert_ne!(a, c);
        assert_eq!(a, "terminal-local-daemon-1111aaaa");
    }

    #[test]
    fn export_stems_contain_only_portable_characters() {
        let stem = export_file_stem("box.lan:8443", "remote/id with space");

        assert!(
            stem.chars()
                .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_'),
            "not portable: {stem}"
        );
    }

    #[test]
    fn rows_map_visual_split_axis_back_to_canonical_axis() {
        let action = canonicalize_layout_action(
            ActionRequest::SplitTerminal {
                start_page: false,
                project_id: "project".to_string(),
                path: vec![0],
                direction: SplitDirection::Horizontal,
                shell_type: None,
            },
            ProjectLayoutMode::Rows,
        );

        assert!(matches!(
            action,
            ActionRequest::SplitTerminal {
                direction: SplitDirection::Vertical,
                ..
            }
        ));
    }

    #[test]
    fn rows_map_visual_drop_zone_back_to_canonical_edge() {
        let action = canonicalize_layout_action(
            ActionRequest::MovePaneTo {
                project_id: "source".to_string(),
                terminal_id: "one".to_string(),
                target_project_id: "target".to_string(),
                target_terminal_id: "two".to_string(),
                zone: "left".to_string(),
            },
            ProjectLayoutMode::Rows,
        );

        assert!(matches!(
            action,
            ActionRequest::MovePaneTo { zone, .. } if zone == "top"
        ));
    }

    #[test]
    fn discovered_worktree_visibility_name_matches_daemon_project_name() {
        assert_eq!(
            discovered_worktree_project_name("/repo/worktrees/payments", "feature/payments"),
            "payments (feature/payments)"
        );
        assert_eq!(
            discovered_worktree_project_name("/", "feature/fallback"),
            "worktree (feature/fallback)"
        );
    }
}
