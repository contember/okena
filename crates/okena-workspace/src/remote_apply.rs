//! Pure reconciliation of remote connection state into `WorkspaceData`.
//!
//! This is the GPUI-free core of the remote-projects sync that used to live in
//! the desktop `RootView`. It materializes prefixed remote projects/folders into
//! the workspace data, merges locally-preserved visual layout state, prunes
//! stale remote entries, and computes which terminals should receive focus.
//!
//! The view layer is responsible only for snapshotting the connection data out
//! of the `RemoteConnectionManager` entity (to build `RemoteSnapshot`s) and for
//! applying the returned focus targets via `set_focused_terminal`. All of the
//! reconciliation logic is here so it can be unit-tested without GPUI.

use std::collections::{HashMap, HashSet};

use okena_core::api::StateResponse;
use okena_layout::LayoutNode;
use okena_state::{
    FolderData, HookTerminalEntry, HooksConfig, ProjectData, WindowId, WorkspaceData,
    WorktreeMetadata,
};
use okena_transport::client::RemoteConnectionConfig;

use crate::remote_sync::{RemoteSyncState, remote_connection_id};

/// Owned snapshot of a single remote connection, built by the view from the
/// `RemoteConnectionManager` so the pure core never touches a GPUI entity.
#[derive(Clone)]
pub struct RemoteSnapshot {
    pub config: RemoteConnectionConfig,
    pub state: Option<StateResponse>,
}

/// A terminal that should be focused after the sync, identified by the project
/// it lives in and the layout path to reach it.
///
/// Carries the terminal id as well as the path so the caller can go through
/// `focus_terminal_by_id` — a project created from a phone may be hidden or
/// outside this window's folder filter, and focusing it by path alone would
/// apply focus to a pane that renders nowhere.
#[derive(Clone, Debug, PartialEq)]
pub struct RemoteFocusTarget {
    pub project_id: String,
    pub layout_path: Vec<usize>,
}

/// A daemon's project ids, prefixed as they are on this client.
fn remote_ids(conn_id: &str, ids: &[String]) -> Vec<String> {
    ids.iter()
        .map(|id| format!("remote:{}:{}", conn_id, id))
        .collect()
}

/// One daemon project id as this client names it, prefixed like `remote_ids`.
fn remote_id(conn_id: &str, id: Option<&str>) -> Option<String> {
    id.map(|id| format!("remote:{}:{}", conn_id, id))
}

/// Result of applying a set of remote snapshots to the workspace data.
#[derive(Clone, Debug, Default)]
pub struct RemoteSyncOutcome {
    /// Terminals to focus (for projects that had a pending CreateTerminal and
    /// whose layout grew a new terminal during this sync).
    pub focus_targets: Vec<RemoteFocusTarget>,
    /// The space the local daemon says is showing, when its snapshot was in
    /// this batch. The daemon owns it; the client follows.
    pub local_active_space: Option<String>,
    /// Sidebar preferences were removed for a deleted project or removed connection.
    pub sidebar_tree_changed: bool,
}

/// The agent status each snapshot reports, keyed by the **client-side**
/// (connection-prefixed) terminal id, so the caller can apply it straight to
/// its terminal registry.
///
/// Every terminal in a snapshot's layout gets an entry — `None` when the daemon
/// reports no status for it. That is what makes reconnects converge: a snapshot
/// is the full truth, so a status the daemon has since cleared must be cleared
/// on the client rather than left behind.
///
/// Separate from [`apply_remote_snapshot`] because agent status is runtime-only:
/// it lives on `Terminal`, not in `WorkspaceData`. GPUI-free and unit-testable.
pub fn snapshot_agent_statuses(
    snapshots: &[RemoteSnapshot],
) -> Vec<(String, Option<okena_core::agent_status::AgentStatus>)> {
    let mut out = Vec::new();
    for snap in snapshots {
        let Some(state) = snap.state.as_ref() else {
            continue;
        };
        let conn_id = &snap.config.id;
        for api_project in &state.projects {
            let Some(layout) = api_project.layout.as_ref() else {
                continue;
            };
            for terminal_id in layout.collect_terminal_ids() {
                let status = api_project.terminal_agent_status.get(&terminal_id).cloned();
                out.push((format!("remote:{conn_id}:{terminal_id}"), status));
            }
        }
    }
    out
}

/// Apply remote connection snapshots to `data`, reconciling materialized remote
/// projects, folders, and project order, while preserving local visual state and
/// pruning stale remote entries.
///
/// `remote_sync` is updated in place (transient per-project snapshots written,
/// pending focus drained). The returned outcome carries the focus targets the
/// caller should apply via `set_focused_terminal`.
///
/// This function performs NO GPUI work and is fully unit-testable.
pub fn apply_remote_snapshot(
    data: &mut WorkspaceData,
    remote_sync: &mut RemoteSyncState,
    snapshots: &[RemoteSnapshot],
    window_id: WindowId,
    active_space: &str,
) -> RemoteSyncOutcome {
    // Another machine's projects are stamped with the space showing, so they
    // show in every space. When this very pass also carries the local
    // daemon's switch to another space, stamp them with that one; the
    // caller's `active_space` is still the space being left, and the rows
    // would hide until the next snapshot.
    let local_daemon_space = snapshots
        .iter()
        .filter(|s| s.config.id == okena_transport::LOCAL_DAEMON_CONNECTION_ID)
        .find_map(|s| s.state.as_ref().map(|state| state.active_space.clone()));
    let active_space = local_daemon_space.as_deref().unwrap_or(active_space);
    let mut local_active_space: Option<String> = None;
    let mut expected_remote_ids: HashSet<String> = HashSet::new();
    let mut synced_conn_ids: HashSet<String> = HashSet::new();
    let active_conn_ids: HashSet<String> = snapshots.iter().map(|s| s.config.id.clone()).collect();
    // A project absent from this set is materializing in this pass — on a
    // (re)connect, every project of the connection is.
    let previously_synced: HashSet<String> = data.projects.iter().map(|p| p.id.clone()).collect();

    for snap in snapshots {
        let conn_id = &snap.config.id;

        if let Some(ref state) = snap.state {
            synced_conn_ids.insert(conn_id.clone());
            // Only the local daemon's spaces are this profile's. A snapshot
            // from another machine describes that machine's spaces, which mean
            // nothing here.
            if conn_id == okena_transport::LOCAL_DAEMON_CONNECTION_ID {
                local_active_space = Some(state.active_space.clone());
            }
            remote_sync.set_status_board(conn_id, state.status_board.clone());
            // Build the server folder lookup
            let server_folder_map: HashMap<&str, &okena_core::api::ApiFolder> =
                state.folders.iter().map(|f| (f.id.as_str(), f)).collect();

            // Build prefixed project_order and folder entries that mirror the server structure
            let mut remote_order: Vec<String> = Vec::new();
            let mut remote_folders: Vec<FolderData> = Vec::new();

            if !state.project_order.is_empty() {
                for order_id in &state.project_order {
                    if let Some(sf) = server_folder_map.get(order_id.as_str()) {
                        // This is a folder — create a prefixed FolderData
                        let prefixed_folder_id = format!("remote:{}:{}", conn_id, sf.id);
                        let prefixed_project_ids: Vec<String> = sf
                            .project_ids
                            .iter()
                            .map(|pid| format!("remote:{}:{}", conn_id, pid))
                            .collect();
                        remote_folders.push(FolderData {
                            id: prefixed_folder_id.clone(),
                            name: sf.name.clone(),
                            project_ids: prefixed_project_ids,
                            folder_color: sf.folder_color,
                            // As for projects: the local daemon's folders keep
                            // their space, another machine's show wherever you
                            // are.
                            space_id: if conn_id
                                == okena_transport::LOCAL_DAEMON_CONNECTION_ID
                            {
                                sf.space_id.clone()
                            } else {
                                active_space.to_string()
                            },
                        });
                        remote_order.push(prefixed_folder_id);
                    } else {
                        // This is a top-level project
                        remote_order.push(format!("remote:{}:{}", conn_id, order_id));
                    }
                }
            } else {
                // Old server without project_order: put all projects as top-level
                for api_project in &state.projects {
                    remote_order.push(format!("remote:{}:{}", conn_id, api_project.id));
                }
            };

            for api_project in &state.projects {
                let prefixed_id = format!("remote:{}:{}", conn_id, api_project.id);
                expected_remote_ids.insert(prefixed_id.clone());

                let mut layout = api_project
                    .layout
                    .as_ref()
                    .map(|l| LayoutNode::from_api_prefixed(l, &format!("remote:{}", conn_id)));

                let terminal_names: HashMap<String, String> = api_project
                    .terminal_names
                    .iter()
                    .map(|(k, v)| (format!("remote:{}:{}", conn_id, k), v.clone()))
                    .collect();

                let project_color = api_project.folder_color;
                let conn_id_owned = conn_id.clone();

                // Build remote services with prefixed terminal IDs
                let remote_services: Vec<okena_core::api::ApiServiceInfo> = api_project
                    .services
                    .iter()
                    .map(|s| {
                        let mut svc = s.clone();
                        svc.terminal_id = s
                            .terminal_id
                            .as_ref()
                            .map(|tid| format!("remote:{}:{}", conn_id, tid));
                        svc
                    })
                    .collect();
                let remote_host = Some(snap.config.host.clone());
                let remote_git_status = api_project.git_status.clone();

                // Daemon-owned per-project data surfaced for rendering: pin
                // marker, activity-sort timestamp, shell-picker selection, and
                // the hook terminals shown in the service panel (keys prefixed
                // like terminal_names so they match the prefixed layout ids).
                let remote_hook_terminals: HashMap<String, HookTerminalEntry> = api_project
                    .hook_terminals
                    .iter()
                    .map(|api| {
                        let (tid, entry) = HookTerminalEntry::from_api(api);
                        (format!("remote:{}:{}", conn_id, tid), entry)
                    })
                    .collect();

                if let Some(existing) = data.projects.iter_mut().find(|p| p.id == prefixed_id) {
                    existing.name = api_project.name.clone();
                    existing.path = api_project.path.clone();
                    // Keep space membership current on subsequent snapshots:
                    // the local daemon's projects follow moves between spaces,
                    // and another machine's projects follow every space switch.
                    existing.space_id = if conn_id == okena_transport::LOCAL_DAEMON_CONNECTION_ID {
                        api_project.space_id.clone()
                    } else {
                        active_space.to_string()
                    };
                    // Merge server layout with locally-preserved visual state
                    // (split sizes, minimized, detached, active_tab).
                    existing.layout = match (&existing.layout, &layout) {
                        (Some(local), Some(server)) => {
                            Some(LayoutNode::merge_visual_state(server, local))
                        }
                        _ => layout,
                    };
                    existing.terminal_names = terminal_names;
                    existing.status = api_project.status.clone();
                    existing.folder_color = project_color;
                    existing.worktree_info =
                        api_project
                            .worktree_info
                            .as_ref()
                            .map(|wt| WorktreeMetadata {
                                parent_project_id: format!(
                                    "remote:{}:{}",
                                    conn_id, wt.parent_project_id
                                ),
                                color_override: wt.color_override,
                                custom_name: wt.custom_name,
                                // The paths stay the daemon's: a client has no
                                // filesystem of its own to resolve them
                                // against. The branch is meaningful anywhere.
                                main_repo_path: String::new(),
                                worktree_path: String::new(),
                                branch_name: wt.branch_name.clone(),
                            });
                    existing.worktree_ids = api_project
                        .worktree_ids
                        .iter()
                        .map(|id| format!("remote:{}:{}", conn_id, id))
                        .collect();
                    // Mirrored so a task link made daemon-side (or cleared there)
                    // reaches an already-materialized remote project. No id
                    // translation — see the push path below.
                    existing.task_ref = api_project.task_ref.clone();
                    existing.also_tasks = api_project.also_tasks.clone();
                    // Prefixed like `worktree_ids`: these are the daemon's project ids.
                    existing.repo_ids = remote_ids(conn_id, &api_project.repo_ids);
                    existing.started_by = remote_id(conn_id, api_project.started_by.as_deref());
                    existing.spec_change = api_project.spec_change.clone();
                    existing.knowledge_root = api_project.knowledge_root.clone();
                    existing.project_scan = api_project.project_scan.clone();
                    existing.task_draft = api_project.task_draft.clone();
                    existing.custom_session = api_project.custom_session.clone();
                    existing.agent_purpose = api_project.agent_purpose.clone();
                    existing.agent = api_project.agent.clone();
                    existing.closed_at = api_project.closed_at;
                    existing.agent_usage = api_project.agent_usage.clone();
                    existing.pinned = api_project.pinned;
                    existing.last_activity_at = api_project.last_activity_at;
                    existing.default_shell = api_project.default_shell.clone();
                    existing.hook_terminals = remote_hook_terminals;
                    // Mid-create marker: drives the "Setting up worktree…"
                    // placeholder. Mirrored (not derived from layout) so a
                    // deliberately-emptied worktree bookmark (layout None) isn't
                    // mistaken for a checkout in flight.
                    existing.is_creating = api_project.is_creating;
                    // Mirrored close-in-progress marker: drives the dimmed
                    // "Closing…" row. The Workspace wrapper reconciles the local
                    // optimistic closing flag against this after the snapshot
                    // applies (see `Workspace::apply_remote_snapshot`).
                    existing.is_closing = api_project.is_closing;
                    existing.verification_runs =
                        mirror_verification_runs(&api_project.verification_runs, conn_id);
                    // Per-project hooks are daemon-authoritative (it applies them on
                    // PTY spawn). The settings panel edits a separate input buffer and
                    // dispatches UpdateProjectHooks on close, so syncing here won't
                    // clobber an in-progress edit.
                    existing.hooks = HooksConfig::from_api(&api_project.hooks);
                    // Don't overwrite show_in_overview — it's client-side state
                    // (the user may have toggled visibility locally).
                } else {
                    if let Some(client_layout) = remote_sync.take_project_layout(&prefixed_id) {
                        layout = layout
                            .as_ref()
                            .map(|server| LayoutNode::merge_visual_state(server, &client_layout));
                    }
                    let worktree_info =
                        api_project
                            .worktree_info
                            .as_ref()
                            .map(|wt| WorktreeMetadata {
                                parent_project_id: format!(
                                    "remote:{}:{}",
                                    conn_id, wt.parent_project_id
                                ),
                                color_override: wt.color_override,
                                custom_name: wt.custom_name,
                                main_repo_path: String::new(),
                                worktree_path: String::new(),
                                branch_name: wt.branch_name.clone(),
                            });
                    let worktree_ids: Vec<String> = api_project
                        .worktree_ids
                        .iter()
                        .map(|id| format!("remote:{}:{}", conn_id, id))
                        .collect();
                    let synced_parent = worktree_info
                        .as_ref()
                        .map(|wt| wt.parent_project_id.as_str())
                        .filter(|parent| previously_synced.contains(*parent));
                    apply_initial_remote_project_visibility(
                        data,
                        remote_sync,
                        conn_id,
                        &prefixed_id,
                        &api_project.name,
                        &api_project.path,
                        synced_parent,
                    );
                    data.projects.push(ProjectData {
                        worktree_ports: Vec::new(),
                        worktree_setup: Default::default(),
                        id: prefixed_id.clone(),
                        name: api_project.name.clone(),
                        path: api_project.path.clone(),
                        // A project from this profile's own daemon belongs to
                        // the space the daemon put it in. One mirrored from
                        // another machine belongs to no space of ours, so it
                        // shows wherever you are — exactly as it did before
                        // spaces existed.
                        space_id: if conn_id == okena_transport::LOCAL_DAEMON_CONNECTION_ID {
                            api_project.space_id.clone()
                        } else {
                            active_space.to_string()
                        },
                        layout,
                        terminal_names,
                        status: api_project.status.clone(),
                        hidden_terminals: HashMap::new(),
                        worktree_info,
                        worktree_ids,
                        // No id translation: a TaskRef names the provider and
                        // that provider's own issue id, which are the same on
                        // every instance.
                        task_ref: api_project.task_ref.clone(),
                        also_tasks: api_project.also_tasks.clone(),
                        repo_ids: remote_ids(conn_id, &api_project.repo_ids),
                        started_by: remote_id(conn_id, api_project.started_by.as_deref()),
                        spec_change: api_project.spec_change.clone(),
                        knowledge_root: api_project.knowledge_root.clone(),
                        project_scan: api_project.project_scan.clone(),
                        task_draft: api_project.task_draft.clone(),
                        custom_session: api_project.custom_session.clone(),
                        agent_purpose: api_project.agent_purpose.clone(),
                        context_projects: api_project.context_projects.clone(),
                        closed_at: api_project.closed_at,
                        agent_usage: api_project.agent_usage.clone(),
                        agent: api_project.agent.clone(),
                        folder_color: project_color,
                        hooks: HooksConfig::from_api(&api_project.hooks),
                        connection_id: Some(conn_id_owned),
                        service_terminals: HashMap::new(),
                        agent_sessions: HashMap::new(),
                        default_shell: api_project.default_shell.clone(),
                        hook_terminals: remote_hook_terminals,
                        pinned: api_project.pinned,
                        last_activity_at: api_project.last_activity_at,
                        is_creating: api_project.is_creating,
                        is_closing: api_project.is_closing,
                        creating_progress: api_project.creating_progress.clone(),
                        verification_runs: mirror_verification_runs(
                            &api_project.verification_runs,
                            conn_id,
                        ),
                    });
                }
                // Update the transient remote snapshot regardless of create/update path.
                let snapshot = remote_sync.snapshot_mut(&prefixed_id);
                snapshot.services = remote_services;
                snapshot.host = remote_host;
                snapshot.git_status = remote_git_status;
                snapshot.cwd_missing = api_project.cwd_missing;
                // Keyed by terminal, so prefixed like the layout's ids.
                snapshot.agent_activity = api_project
                    .agent_activity
                    .iter()
                    .map(|(tid, activity)| (format!("remote:{}:{}", conn_id, tid), *activity))
                    .collect();
            }

            // Sync remote folders and project_order into workspace
            let remote_prefix = format!("remote:{}:", conn_id);
            // Scrub per-window state for remote folders that disappeared this sync.
            let next_remote_folder_ids: HashSet<String> =
                remote_folders.iter().map(|f| f.id.clone()).collect();
            let removed_folder_ids: Vec<String> = data
                .folders
                .iter()
                .filter(|f| {
                    f.id.starts_with(&remote_prefix) && !next_remote_folder_ids.contains(&f.id)
                })
                .map(|f| f.id.clone())
                .collect();
            for folder_id in removed_folder_ids {
                data.delete_folder_scrub_all_windows(&folder_id);
            }
            // Remove old remote folders for this connection
            data.folders.retain(|f| !f.id.starts_with(&remote_prefix));
            // Remove old remote entries from project_order for this connection
            data.project_order
                .retain(|id| !id.starts_with(&remote_prefix));

            // Add new remote folders
            for rf in remote_folders {
                data.folders.push(rf);
            }

            // Add new remote project_order entries
            data.project_order.extend(remote_order);
        } else {
            // No state (disconnected/connecting) — remove materialized projects
            // and folders, but keep per-window presentation state. The same
            // connection may reconnect with the same prefixed ids; scrubbing
            // hidden_project_ids here would make every project visible again.
            // Permanent removals still scrub below when a connection disappears
            // from `snapshots`, and server-side deletions scrub via the stale
            // project pass after a successful state snapshot.
            let prefix = format!("remote:{}:", conn_id);
            for project in data.projects.iter().filter(|p| p.id.starts_with(&prefix)) {
                if let Some(layout) = &project.layout {
                    remote_sync.preserve_project_layout(project.id.clone(), layout.clone());
                }
            }
            data.projects.retain(|p| !p.id.starts_with(&prefix));
            data.folders.retain(|f| !f.id.starts_with(&prefix));
            data.project_order.retain(|id| !id.starts_with(&prefix));
        }
    }

    // The restored sidebar can reference projects that were never materialized in
    // this process. Only a successful snapshot for their connection proves absence.
    let mut outcome = RemoteSyncOutcome {
        local_active_space,
        ..Default::default()
    };
    for window in std::iter::once(&mut data.main_window).chain(&mut data.extra_windows) {
        outcome.sidebar_tree_changed |= window.sidebar_tree.retain_projects(|id| {
            remote_connection_id(id).is_none_or(|connection_id| {
                !synced_conn_ids.contains(connection_id) || expected_remote_ids.contains(id)
            })
        });
    }

    remote_sync.retain_status_boards(&active_conn_ids);
    for project_id in
        remote_sync.prune_project_state(&active_conn_ids, &synced_conn_ids, &expected_remote_ids)
    {
        outcome.sidebar_tree_changed |= data.delete_project_scrub_all_windows(&project_id);
    }

    // Remove stale remote projects/folders from connections that no longer exist
    let removed_project_ids: Vec<String> = data
        .projects
        .iter()
        .filter(|p| !expected_remote_ids.contains(&p.id))
        .map(|p| p.id.clone())
        .collect();
    let removed_folder_ids: Vec<String> = data
        .folders
        .iter()
        .filter(|f| {
            if f.id.starts_with("remote:") {
                // Remote folder IDs are "remote:{conn_id}:{folder_id}"
                // Extract conn_id (second segment)
                let rest = f.id.strip_prefix("remote:").unwrap_or("");
                let conn_id = rest.split(':').next().unwrap_or("");
                !active_conn_ids.contains(conn_id)
            } else {
                false
            }
        })
        .map(|f| f.id.clone())
        .collect();
    for project_id in removed_project_ids {
        outcome.sidebar_tree_changed |= data.delete_project_scrub_all_windows(&project_id);
        remote_sync.remove_project(&project_id);
    }
    for folder_id in removed_folder_ids {
        data.delete_folder_scrub_all_windows(&folder_id);
    }
    data.projects
        .retain(|p| expected_remote_ids.contains(&p.id));
    data.folders.retain(|f| {
        if f.id.starts_with("remote:") {
            // Remote folder IDs are "remote:{conn_id}:{folder_id}"
            // Extract conn_id (second segment)
            let rest = f.id.strip_prefix("remote:").unwrap_or("");
            let conn_id = rest.split(':').next().unwrap_or("");
            active_conn_ids.contains(conn_id)
        } else {
            true
        }
    });
    let valid_ids: HashSet<&str> = data
        .projects
        .iter()
        .map(|p| p.id.as_str())
        .chain(data.folders.iter().map(|f| f.id.as_str()))
        .collect();
    data.project_order
        .retain(|id| valid_ids.contains(id.as_str()));

    // Land the window's focus after a close the daemon has now applied. Resolved
    // by terminal id rather than path: the removal reshapes the tree (tab groups
    // dissolve, splits collapse) so every surviving path may have moved.
    if let Some(pending) = remote_sync.take_close_focus(window_id) {
        match data.projects.iter().find(|p| p.id == pending.project_id) {
            // Project gone — nothing to focus, and nothing to wait for.
            None => {}
            Some(project) => {
                let layout = project.layout.as_ref();
                let closed = layout.is_none_or(|layout| {
                    pending
                        .closing_terminal_ids
                        .iter()
                        .all(|id| layout.find_terminal_path(id).is_none())
                });
                if closed {
                    // An empty project keeps focus on the project itself (empty
                    // path matches no pane), so the next action still targets it.
                    let layout_path = layout.map_or_else(Vec::new, |layout| {
                        pending
                            .next_terminal_id
                            .as_ref()
                            .and_then(|id| layout.find_terminal_path(id))
                            .unwrap_or_else(|| layout.find_visible_terminal_path())
                    });
                    outcome.focus_targets.push(RemoteFocusTarget {
                        project_id: pending.project_id,
                        layout_path,
                    });
                } else {
                    // This sync predates the close — try again on the next one.
                    remote_sync.retry_close_focus(window_id, pending);
                }
            }
        }
    }

    // Compute focus targets for projects that had a window-scoped pending
    // CreateTerminal and whose layout grew a new terminal during this sync.
    for pending_focus in remote_sync.drain_pending_focus(window_id) {
        let pid = pending_focus.project_id;
        let layout = match data
            .projects
            .iter()
            .find(|p| p.id == pid)
            .and_then(|p| p.layout.as_ref())
        {
            Some(layout) => layout,
            None => continue,
        };
        let new_ids = layout.collect_pane_ids();
        // Find the first terminal ID that wasn't present when the
        // CreateTerminal action originated in this window.
        let old_set: HashSet<&str> = pending_focus
            .old_terminal_ids
            .iter()
            .map(|s| s.as_str())
            .collect();
        if let Some(new_tid) = new_ids.iter().find(|id| !old_set.contains(id.as_str()))
            && let Some(path) = layout.find_terminal_path(new_tid)
        {
            outcome.focus_targets.push(RemoteFocusTarget {
                project_id: pid.clone(),
                layout_path: path,
            });
        }
    }

    // Selecting a tab is client-owned state (`SetActiveTab` never reaches the
    // daemon), so `merge_visual_state` keeps the *local* selection whenever the
    // group is still recognizable — and falls back to the daemon's whenever the
    // sync reshaped it. Either way the terminal we just resolved can end up
    // behind an inactive tab: a freshly added tab loses to the tab the user was
    // on, and a group that absorbed a collapsed split inherits whatever the
    // daemon had selected. Bring the target to the front so the pane taking
    // keyboard focus is the one on screen.
    for target in &outcome.focus_targets {
        if let Some(layout) = data
            .projects
            .iter_mut()
            .find(|p| p.id == target.project_id)
            .and_then(|p| p.layout.as_mut())
        {
            layout.activate_tabs_along_path(&target.layout_path);
        }
    }

    outcome
}

/// Apply one-shot per-window visibility for a freshly materialized remote
/// project. When a local window issued the create, the spawn intent ("visible
/// in this window, hidden everywhere else") is applied. A worktree another
/// client created (`okena worktree add`, web, mobile) under an already-synced
/// `parent_project_id` gets the same rule for the first window showing that
/// parent, else main — unless it asked for a window of this desktop
/// (`okena worktree add --window`). Otherwise the project is left visible in
/// every window.
/// External show/hide requests that arrived before the project did
/// (`okena project add --hidden`) are applied last.
///
/// `parent_project_id` must be `None` on a (re)connect sync: every project
/// materializes then, and re-deriving visibility would clobber the hidden sets
/// restored from window-layout.json.
///
/// Per-window project visibility is CLIENT-owned: each window's
/// `hidden_project_ids` is toggled locally (`toggle_project_overview_visibility`)
/// and persisted in window-layout.json. The daemon has a single synthetic main
/// window, so its wire `show_in_overview` must NOT drive client visibility —
/// re-applying the daemon's (frozen, single-window) hidden set on every
/// reconnect compounded across restarts until every project was hidden and the
/// main window came up empty.
fn apply_initial_remote_project_visibility(
    data: &mut WorkspaceData,
    remote_sync: &mut RemoteSyncState,
    connection_id: &str,
    prefixed_id: &str,
    name: &str,
    path: &str,
    parent_project_id: Option<&str>,
) {
    let requested_placement = remote_sync
        .take_requested_project_placement(prefixed_id)
        .filter(|window| data.window(*window).is_some());
    let spawning_window = remote_sync
        .take_project_visibility(connection_id, name, path)
        .or(requested_placement)
        .or_else(|| {
            parent_project_id
                .map(|parent| data.first_window_showing(parent).unwrap_or(WindowId::Main))
        });
    if let Some(spawning_window) = spawning_window {
        data.add_project_hide_in_other_windows(prefixed_id, spawning_window);
    }
    for (window_id, show) in remote_sync.take_requested_project_visibility(prefixed_id) {
        data.set_hidden(window_id, prefixed_id, !show);
    }
}

/// A daemon's verification runs, with terminal ids in the mirror's prefixed
/// form so a run can be matched to the terminal it names.
fn mirror_verification_runs(
    runs: &[okena_core::api::VerificationRun],
    conn_id: &str,
) -> Vec<okena_core::api::VerificationRun> {
    runs.iter()
        .cloned()
        .map(|mut run| {
            run.terminal_id = format!("remote:{}:{}", conn_id, run.terminal_id);
            run
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;
    use okena_core::spaces::DEFAULT_SPACE_ID;
    use okena_core::api::{
        ApiFolder, ApiHookTerminalEntry, ApiHookTerminalStatus, ApiLayoutNode, ApiProject,
        StateResponse,
    };
    use okena_core::theme::FolderColor;

    fn empty_data() -> WorkspaceData {
        WorkspaceData {
            version: 1,
            agent_session_history: Default::default(),
            dismissed_worktree_paths: Vec::new(),
            projects: Vec::new(),
            project_order: Vec::new(),
            folders: Vec::new(),
            service_panel_heights: HashMap::new(),
            hook_panel_heights: HashMap::new(),
            main_window: okena_state::WindowState::default(),
            extra_windows: Vec::new(),
        }
    }

    fn config(id: &str) -> RemoteConnectionConfig {
        RemoteConnectionConfig {
            id: id.to_string(),
            name: format!("conn-{id}"),
            host: format!("{id}.example.com"),
            port: 19100,
            saved_token: None,
            token_obtained_at: None,
            tls: false,
            pinned_cert_sha256: None,
            local_endpoint: None,
            ssh: None,
        }
    }

    fn api_project(id: &str, layout: Option<ApiLayoutNode>) -> ApiProject {
        ApiProject {
            space_id: okena_core::spaces::default_space_id(),
            id: id.to_string(),
            name: format!("proj-{id}"),
            path: format!("/srv/{id}"),
            show_in_overview: true,
            layout,
            terminal_names: HashMap::new(),
            status: None,
            terminal_agent_status: HashMap::new(),
            git_status: None,
            folder_color: FolderColor::Default,
            services: Vec::new(),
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
            cwd_missing: false,
            agent: None,
            agent_activity: Default::default(),
            pinned: false,
            last_activity_at: None,
            default_shell: None,
            hook_terminals: Vec::new(),
            hooks: Default::default(),
            is_creating: false,
            is_closing: false,
            creating_progress: None,
            verification_runs: Vec::new(),
        }
    }

    fn terminal(id: &str) -> ApiLayoutNode {
        ApiLayoutNode::Terminal {
            start_page: None,
            terminal_id: Some(id.to_string()),
            minimized: false,
            detached: false,
            shell_type: Default::default(),
            cols: None,
            rows: None,
            agent: false,
        }
    }

    fn state_with(
        projects: Vec<ApiProject>,
        order: Vec<String>,
        folders: Vec<ApiFolder>,
    ) -> StateResponse {
        StateResponse {
            spaces: Vec::new(),
            active_space: okena_core::spaces::default_space_id(),
            orchestrator_enabled: true,
            state_version: 1,
            supports_start_page: false,
            supports_command_tabs: false,
            supports_git_status_deltas: false,
            projects,
            focused_project_id: None,
            fullscreen_terminal: None,
            project_order: order,
            folders,
            windows: vec![],
            hooks: Vec::new(),
            extensions: Vec::new(),
            claude_dialogs: Default::default(),
            claude_sessions: Vec::new(),
            claude_pr_links: Default::default(),
            live_terminal_ids: Vec::new(),
            terminal_attention: Default::default(),
            status_board: None,
        }
    }

    // ---- spaces (QBL-430) ----

    #[test]
    fn the_local_daemons_projects_keep_the_space_it_put_them_in() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        let mut client_a = api_project("a", Some(terminal("ta")));
        client_a.space_id = "client-a".into();
        let mut state = state_with(vec![client_a], vec!["a".into()], vec![]);
        state.active_space = "client-a".into();
        let snap = RemoteSnapshot {
            config: config(okena_transport::LOCAL_DAEMON_CONNECTION_ID),
            state: Some(state),
        };

        let outcome =
            apply_remote_snapshot(&mut data, &mut rs, &[snap], WindowId::Main, DEFAULT_SPACE_ID);

        assert_eq!(data.projects[0].space_id, "client-a");
        assert_eq!(outcome.local_active_space.as_deref(), Some("client-a"));
    }

    #[test]
    fn another_machines_projects_show_wherever_you_are() {
        // A remote connection mirrors someone else's profile; its space ids
        // name spaces that do not exist here, so the rows would vanish if they
        // were taken at face value.
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        let mut theirs = api_project("a", Some(terminal("ta")));
        theirs.space_id = "their-space".into();
        let mut folder_owner = api_project("b", Some(terminal("tb")));
        folder_owner.space_id = "their-space".into();
        let mut state = state_with(
            vec![theirs, folder_owner],
            vec!["a".into(), "f1".into()],
            vec![ApiFolder {
                id: "f1".into(),
                name: "Theirs".into(),
                project_ids: vec!["b".into()],
                folder_color: FolderColor::Default,
                space_id: "their-space".into(),
            }],
        );
        state.active_space = "their-space".into();
        let snap = RemoteSnapshot {
            config: config("c1"),
            state: Some(state),
        };

        let outcome =
            apply_remote_snapshot(&mut data, &mut rs, &[snap], WindowId::Main, "client-a");

        assert!(data.projects.iter().all(|p| p.space_id == "client-a"), "{:?}",
            data.projects.iter().map(|p| (&p.id, &p.space_id)).collect::<Vec<_>>());
        assert!(data.folders.iter().all(|f| f.space_id == "client-a"));
        // And it does not drag the local selector along with it.
        assert!(outcome.local_active_space.is_none());
    }

    #[test]
    fn another_machines_projects_follow_a_space_switch_in_the_same_pass() {
        // The pass that carries the local daemon's switch to "client-b" is
        // applied while "client-a" is still showing. Stamped with "client-a",
        // the other machine's rows would hide until the next snapshot.
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        let mut local = state_with(vec![], vec![], vec![]);
        local.active_space = "client-b".into();
        let local = RemoteSnapshot {
            config: config(okena_transport::LOCAL_DAEMON_CONNECTION_ID),
            state: Some(local),
        };
        let theirs = RemoteSnapshot {
            config: config("c1"),
            state: Some(state_with(
                vec![api_project("a", Some(terminal("ta")))],
                vec!["a".into()],
                vec![],
            )),
        };

        let outcome = apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[theirs, local],
            WindowId::Main,
            "client-a",
        );

        assert_eq!(outcome.local_active_space.as_deref(), Some("client-b"));
        let remote = data.projects.iter().find(|p| p.id == "remote:c1:a").unwrap();
        assert_eq!(remote.space_id, "client-b");
    }

    #[test]
    fn already_synced_remote_projects_follow_subsequent_space_switches() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        let mut local_a = state_with(vec![], vec![], vec![]);
        local_a.active_space = "client-a".into();
        let theirs = RemoteSnapshot {
            config: config("c1"),
            state: Some(state_with(
                vec![api_project("a", Some(terminal("ta")))],
                vec!["a".into()],
                vec![],
            )),
        };

        apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[
                theirs.clone(),
                RemoteSnapshot {
                    config: config(okena_transport::LOCAL_DAEMON_CONNECTION_ID),
                    state: Some(local_a),
                },
            ],
            WindowId::Main,
            "client-a",
        );
        assert_eq!(
            data.projects.iter().find(|p| p.id == "remote:c1:a").unwrap().space_id,
            "client-a"
        );

        let mut local_b = state_with(vec![], vec![], vec![]);
        local_b.active_space = "client-b".into();
        let outcome = apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[
                theirs,
                RemoteSnapshot {
                    config: config(okena_transport::LOCAL_DAEMON_CONNECTION_ID),
                    state: Some(local_b),
                },
            ],
            WindowId::Main,
            "client-a",
        );

        assert_eq!(outcome.local_active_space.as_deref(), Some("client-b"));
        assert_eq!(
            data.projects.iter().find(|p| p.id == "remote:c1:a").unwrap().space_id,
            "client-b"
        );
    }

    #[test]
    fn local_daemon_project_space_change_updates_existing_row() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        let mut proj = api_project("a", Some(terminal("ta")));
        proj.space_id = "default".into();
        let local_snap = |p: ApiProject| RemoteSnapshot {
            config: config(okena_transport::LOCAL_DAEMON_CONNECTION_ID),
            state: Some(state_with(vec![p], vec!["a".into()], vec![])),
        };

        apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[local_snap(proj.clone())],
            WindowId::Main,
            "default",
        );
        assert_eq!(data.projects[0].space_id, "default");

        proj.space_id = "client-a".into();
        apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[local_snap(proj)],
            WindowId::Main,
            "default",
        );
        assert_eq!(data.projects[0].space_id, "client-a");
    }

    #[test]
    fn project_status_is_mirrored_and_cleared() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        let mut project = api_project("a", Some(terminal("ta")));
        project.status = Some("review".to_string());
        let snap = RemoteSnapshot {
            config: config("c1"),
            state: Some(state_with(vec![project], vec!["a".into()], vec![])),
        };

        apply_remote_snapshot(&mut data, &mut rs, &[snap], WindowId::Main, DEFAULT_SPACE_ID);
        assert_eq!(data.projects[0].status.as_deref(), Some("review"));

        // A later snapshot that cleared the status clears the mirror too.
        let snap = RemoteSnapshot {
            config: config("c1"),
            state: Some(state_with(
                vec![api_project("a", Some(terminal("ta")))],
                vec!["a".into()],
                vec![],
            )),
        };
        apply_remote_snapshot(&mut data, &mut rs, &[snap], WindowId::Main, DEFAULT_SPACE_ID);
        assert!(data.projects[0].status.is_none());
    }

    #[test]
    fn each_daemons_status_board_is_kept_by_connection() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        let board = |name: &str| okena_core::api::ApiStatusBoard {
            enabled: true,
            columns: vec![okena_core::types::BoardColumn::new("x", name)],
            no_status_color: FolderColor::Default,
            no_status_at: 1,
        };
        let snap = |id: &str, board: Option<okena_core::api::ApiStatusBoard>| {
            let mut state = state_with(vec![api_project("a", None)], vec!["a".into()], vec![]);
            state.status_board = board;
            RemoteSnapshot {
                config: config(id),
                state: Some(state),
            }
        };

        apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[snap("c1", Some(board("QA"))), snap("c2", None)],
            WindowId::Main,
            DEFAULT_SPACE_ID,
        );
        assert_eq!(rs.status_board("c1"), Some(&board("QA")));
        assert!(
            rs.status_board("c2").is_none(),
            "an older daemon sends none"
        );

        // A connection that is configured but not connected keeps its last
        // board; a newer snapshot replaces it.
        apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[
                RemoteSnapshot {
                    config: config("c1"),
                    state: None,
                },
                snap("c2", Some(board("Deployed"))),
            ],
            WindowId::Main,
            DEFAULT_SPACE_ID,
        );
        assert_eq!(rs.status_board("c1"), Some(&board("QA")));
        assert_eq!(rs.status_board("c2"), Some(&board("Deployed")));

        // A connection that is gone takes its board with it.
        apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[snap("c2", None)],
            WindowId::Main,
            DEFAULT_SPACE_ID,
        );
        assert!(rs.status_board("c1").is_none());
        assert!(rs.status_board("c2").is_none());
    }

    #[test]
    fn adds_prefixed_projects_in_server_order() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        let snap = RemoteSnapshot {
            config: config("c1"),
            state: Some(state_with(
                vec![
                    api_project("a", Some(terminal("ta"))),
                    api_project("b", Some(terminal("tb"))),
                ],
                vec!["a".into(), "b".into()],
                vec![],
            )),
        };

        apply_remote_snapshot(&mut data, &mut rs, &[snap], WindowId::Main, DEFAULT_SPACE_ID);

        assert_eq!(data.project_order, vec!["remote:c1:a", "remote:c1:b"]);
        let ids: Vec<&str> = data.projects.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["remote:c1:a", "remote:c1:b"]);
        assert_eq!(data.projects[0].connection_id.as_deref(), Some("c1"));
        // Terminal IDs in the layout are prefixed.
        assert_eq!(
            data.projects[0]
                .layout
                .as_ref()
                .unwrap()
                .collect_terminal_ids(),
            vec!["remote:c1:ta"]
        );
        // Transient snapshot host recorded.
        assert_eq!(
            rs.snapshot("remote:c1:a").unwrap().host.as_deref(),
            Some("c1.example.com")
        );
    }

    #[test]
    fn applies_pinned_activity_shell_and_prefixed_hook_terminals() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        let mut p = api_project("a", Some(terminal("ta")));
        p.pinned = true;
        p.last_activity_at = Some(1_700_000_000_000);
        p.default_shell = Some(okena_core::shell::ShellType::Default);
        p.hook_terminals = vec![ApiHookTerminalEntry {
            terminal_id: "h1".into(),
            label: "on_project_open".into(),
            status: ApiHookTerminalStatus::Failed { exit_code: 3 },
            hook_type: "on_project_open".into(),
            command: "make".into(),
            cwd: "/srv/a".into(),
            finished_at: None,
        }];
        let snap = RemoteSnapshot {
            config: config("c1"),
            state: Some(state_with(vec![p], vec!["a".into()], vec![])),
        };

        apply_remote_snapshot(&mut data, &mut rs, &[snap], WindowId::Main, DEFAULT_SPACE_ID);

        let proj = &data.projects[0];
        assert!(proj.pinned);
        assert_eq!(proj.last_activity_at, Some(1_700_000_000_000));
        assert_eq!(
            proj.default_shell,
            Some(okena_core::shell::ShellType::Default)
        );
        // Hook-terminal map key is prefixed like the layout terminal ids.
        let entry = proj
            .hook_terminals
            .get("remote:c1:h1")
            .expect("prefixed hook terminal");
        assert_eq!(entry.command, "make");
        assert!(matches!(
            entry.status,
            okena_state::HookTerminalStatus::Failed { exit_code: 3 }
        ));
    }

    #[test]
    fn a_closed_mark_and_a_missing_directory_are_mirrored_and_cleared() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        let snap = |closed_at: Option<u64>, cwd_missing: bool| {
            let mut p = api_project("s", None);
            p.custom_session = Some("audit".into());
            p.closed_at = closed_at;
            p.cwd_missing = cwd_missing;
            RemoteSnapshot {
                config: config("c1"),
                state: Some(state_with(vec![p], vec!["s".into()], vec![])),
            }
        };

        // Added closed, then updated back open: both paths carry the mark.
        apply_remote_snapshot(&mut data, &mut rs, &[snap(Some(7), true)], WindowId::Main, DEFAULT_SPACE_ID);
        assert_eq!(data.projects[0].closed_at, Some(7));
        assert!(rs.snapshot("remote:c1:s").unwrap().cwd_missing);

        apply_remote_snapshot(&mut data, &mut rs, &[snap(None, false)], WindowId::Main, DEFAULT_SPACE_ID);
        assert_eq!(data.projects[0].closed_at, None);
        assert!(!rs.snapshot("remote:c1:s").unwrap().cwd_missing);
    }

    #[test]
    fn a_sessions_usage_is_mirrored_on_add_and_on_update() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        let usage = |tokens: u64, cost_usd: Option<f64>| okena_core::agent_usage::AgentUsage {
            tokens,
            output_only: false,
            cost_usd,
        };
        let snap = |usage: Option<okena_core::agent_usage::AgentUsage>| {
            let mut p = api_project("s", None);
            p.custom_session = Some("audit".into());
            p.agent_usage = usage;
            RemoteSnapshot {
                config: config("c1"),
                state: Some(state_with(vec![p], vec!["s".into()], vec![])),
            }
        };

        apply_remote_snapshot(&mut data, &mut rs, &[snap(Some(usage(1000, None)))], WindowId::Main, DEFAULT_SPACE_ID);
        assert_eq!(data.projects[0].agent_usage, Some(usage(1000, None)));

        apply_remote_snapshot(&mut data, &mut rs, &[snap(Some(usage(9000, Some(0.5))))], WindowId::Main, DEFAULT_SPACE_ID);
        assert_eq!(data.projects[0].agent_usage, Some(usage(9000, Some(0.5))));

        // The daemon is the one that knows: what it stops saying, the client
        // stops showing.
        apply_remote_snapshot(&mut data, &mut rs, &[snap(None)], WindowId::Main, DEFAULT_SPACE_ID);
        assert_eq!(data.projects[0].agent_usage, None);
    }

    #[test]
    fn who_started_a_session_is_prefixed_on_add_and_on_update() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        let snap = |starter: Option<&str>| {
            let mut p = api_project("sub", Some(terminal("t1")));
            p.started_by = starter.map(str::to_string);
            RemoteSnapshot {
                config: config("c1"),
                state: Some(state_with(vec![p], vec!["sub".into()], vec![])),
            }
        };

        apply_remote_snapshot(&mut data, &mut rs, &[snap(Some("coord"))], WindowId::Main, DEFAULT_SPACE_ID);
        // The coordinator's id as this client has it, or the tree finds no parent.
        assert_eq!(data.projects[0].started_by.as_deref(), Some("remote:c1:coord"));

        apply_remote_snapshot(&mut data, &mut rs, &[snap(None)], WindowId::Main, DEFAULT_SPACE_ID);
        assert_eq!(data.projects[0].started_by, None);

        apply_remote_snapshot(&mut data, &mut rs, &[snap(Some("other"))], WindowId::Main, DEFAULT_SPACE_ID);
        assert_eq!(data.projects[0].started_by.as_deref(), Some("remote:c1:other"));
    }

    #[test]
    fn a_sessions_repos_are_prefixed_on_add_and_on_update() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        let snap = |repos: &[&str]| {
            let mut p = api_project("coord", Some(terminal("t1")));
            p.repo_ids = repos.iter().map(|r| r.to_string()).collect();
            RemoteSnapshot {
                config: config("c1"),
                state: Some(state_with(vec![p], vec!["coord".into()], vec![])),
            }
        };

        apply_remote_snapshot(&mut data, &mut rs, &[snap(&["r1"])], WindowId::Main, DEFAULT_SPACE_ID);
        assert_eq!(data.projects[0].repo_ids, ["remote:c1:r1"]);

        apply_remote_snapshot(&mut data, &mut rs, &[snap(&["r1", "r2"])], WindowId::Main, DEFAULT_SPACE_ID);
        assert_eq!(data.projects[0].repo_ids, ["remote:c1:r1", "remote:c1:r2"]);
    }

    #[test]
    fn builds_prefixed_folders_from_server_order() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        let snap = RemoteSnapshot {
            config: config("c1"),
            state: Some(state_with(
                vec![api_project("a", None), api_project("b", None)],
                vec!["f1".into(), "b".into()],
                vec![ApiFolder {
                    space_id: okena_core::spaces::default_space_id(),
                    id: "f1".into(),
                    name: "Group".into(),
                    project_ids: vec!["a".into()],
                    folder_color: FolderColor::Red,
                }],
            )),
        };

        apply_remote_snapshot(&mut data, &mut rs, &[snap], WindowId::Main, DEFAULT_SPACE_ID);

        assert_eq!(data.project_order, vec!["remote:c1:f1", "remote:c1:b"]);
        assert_eq!(data.folders.len(), 1);
        assert_eq!(data.folders[0].id, "remote:c1:f1");
        assert_eq!(data.folders[0].project_ids, vec!["remote:c1:a"]);
    }

    #[test]
    fn merge_visual_state_preserves_local_presentation_on_resync() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();

        // First sync: a Tabs layout with two terminals, active_tab 0.
        let layout = ApiLayoutNode::Tabs {
            active_tab: 0,
            children: vec![terminal("t1"), terminal("t2")],
        };
        let first = RemoteSnapshot {
            config: config("c1"),
            state: Some(state_with(
                vec![api_project("a", Some(layout.clone()))],
                vec!["a".into()],
                vec![],
            )),
        };
        apply_remote_snapshot(&mut data, &mut rs, &[first], WindowId::Main, DEFAULT_SPACE_ID);

        // Locally the user switched tabs and zoomed the first terminal.
        if let Some(LayoutNode::Tabs {
            active_tab,
            children,
        }) = data.projects[0].layout.as_mut()
        {
            *active_tab = 1;
            let LayoutNode::Terminal { zoom_level, .. } = &mut children[0] else {
                panic!("expected terminal");
            };
            *zoom_level = 1.5;
        } else {
            panic!("expected tabs layout");
        }

        // Re-sync with the daemon defaults. Client-owned presentation must win.
        let second = RemoteSnapshot {
            config: config("c1"),
            state: Some(state_with(
                vec![api_project("a", Some(layout))],
                vec!["a".into()],
                vec![],
            )),
        };
        apply_remote_snapshot(&mut data, &mut rs, &[second], WindowId::Main, DEFAULT_SPACE_ID);

        match data.projects[0].layout.as_ref().unwrap() {
            LayoutNode::Tabs {
                active_tab,
                children,
            } => {
                assert_eq!(*active_tab, 1, "local active_tab preserved");
                let LayoutNode::Terminal { zoom_level, .. } = &children[0] else {
                    panic!("expected terminal");
                };
                assert_eq!(*zoom_level, 1.5, "local zoom preserved");
            }
            _ => panic!("expected tabs layout"),
        }
        // Still only one materialized project (update, not duplicate).
        assert_eq!(data.projects.len(), 1);
    }

    #[test]
    fn reordered_tabs_preserve_selected_terminal_and_terminal_presentation() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        let initial_layout = ApiLayoutNode::Tabs {
            active_tab: 0,
            children: vec![terminal("t1"), terminal("t2")],
        };
        apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[RemoteSnapshot {
                config: config("c1"),
                state: Some(state_with(
                    vec![api_project("a", Some(initial_layout))],
                    vec!["a".into()],
                    vec![],
                )),
            }],
            WindowId::Main,
        DEFAULT_SPACE_ID,
    );

        let Some(LayoutNode::Tabs {
            children,
            active_tab,
        }) = data.projects[0].layout.as_mut()
        else {
            panic!("expected tabs");
        };
        *active_tab = 0;
        let LayoutNode::Terminal { zoom_level, .. } = &mut children[0] else {
            panic!("expected terminal");
        };
        *zoom_level = 1.5;
        let LayoutNode::Terminal { minimized, .. } = &mut children[1] else {
            panic!("expected terminal");
        };
        *minimized = true;

        let reordered = ApiLayoutNode::Tabs {
            active_tab: 1,
            children: vec![terminal("t2"), terminal("t1")],
        };
        apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[RemoteSnapshot {
                config: config("c1"),
                state: Some(state_with(
                    vec![api_project("a", Some(reordered))],
                    vec!["a".into()],
                    vec![],
                )),
            }],
            WindowId::Main,
        DEFAULT_SPACE_ID,
    );

        let Some(LayoutNode::Tabs {
            children,
            active_tab,
        }) = data.projects[0].layout.as_ref()
        else {
            panic!("expected tabs");
        };
        assert_eq!(*active_tab, 1);
        assert!(matches!(
            &children[0],
            LayoutNode::Terminal {
                terminal_id: Some(id),
                minimized: true,
                ..
            } if id == "remote:c1:t2"
        ));
        assert!(matches!(
            &children[1],
            LayoutNode::Terminal {
                terminal_id: Some(id),
                zoom_level,
                ..
            } if id == "remote:c1:t1" && (*zoom_level - 1.5).abs() < f32::EPSILON
        ));
    }

    #[test]
    fn restores_client_layout_on_first_snapshot() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        let server_layout = ApiLayoutNode::Tabs {
            active_tab: 0,
            children: vec![terminal("t1"), terminal("t2")],
        };
        rs.seed_project_layouts(HashMap::from([(
            "remote:c1:a".to_string(),
            LayoutNode::Tabs {
                active_tab: 1,
                children: vec![
                    LayoutNode::from_api_prefixed(&terminal("t1"), "remote:c1"),
                    LayoutNode::from_api_prefixed(&terminal("t2"), "remote:c1"),
                ],
            },
        )]));

        apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[RemoteSnapshot {
                config: config("c1"),
                state: Some(state_with(
                    vec![api_project("a", Some(server_layout))],
                    vec!["a".into()],
                    vec![],
                )),
            }],
            WindowId::Main,
        DEFAULT_SPACE_ID,
    );

        assert!(matches!(
            data.projects[0].layout,
            Some(LayoutNode::Tabs { active_tab: 1, .. })
        ));
    }

    #[test]
    fn prunes_stale_remote_projects_when_connection_gone() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();

        // Sync two connections.
        let c1 = RemoteSnapshot {
            config: config("c1"),
            state: Some(state_with(
                vec![api_project("a", None)],
                vec!["a".into()],
                vec![],
            )),
        };
        let c2 = RemoteSnapshot {
            config: config("c2"),
            state: Some(state_with(
                vec![api_project("x", None)],
                vec!["x".into()],
                vec![],
            )),
        };
        apply_remote_snapshot(&mut data, &mut rs, &[c1, c2], WindowId::Main, DEFAULT_SPACE_ID);
        assert_eq!(data.projects.len(), 2);

        // Re-sync with only c1 present — c2's projects must be pruned.
        let c1_only = RemoteSnapshot {
            config: config("c1"),
            state: Some(state_with(
                vec![api_project("a", None)],
                vec!["a".into()],
                vec![],
            )),
        };
        apply_remote_snapshot(&mut data, &mut rs, &[c1_only], WindowId::Main, DEFAULT_SPACE_ID);

        let ids: Vec<&str> = data.projects.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["remote:c1:a"]);
        assert_eq!(data.project_order, vec!["remote:c1:a"]);
    }

    #[test]
    fn disconnected_connection_removes_its_materialized_projects() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();

        apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[RemoteSnapshot {
                config: config("c1"),
                state: Some(state_with(
                    vec![api_project("a", None)],
                    vec!["a".into()],
                    vec![],
                )),
            }],
            WindowId::Main,
        DEFAULT_SPACE_ID,
    );
        assert_eq!(data.projects.len(), 1);

        // Same connection now reports no state (disconnected).
        apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[RemoteSnapshot {
                config: config("c1"),
                state: None,
            }],
            WindowId::Main,
        DEFAULT_SPACE_ID,
    );
        assert!(data.projects.is_empty());
        assert!(data.project_order.is_empty());
    }

    #[test]
    fn transient_disconnect_preserves_per_window_visibility_for_reconnect() {
        let mut data = empty_data();
        let extra = okena_state::WindowState::default();
        let extra_id = extra.id;
        data.extra_windows = vec![extra];
        let mut rs = RemoteSyncState::new();
        let layout = ApiLayoutNode::Tabs {
            active_tab: 0,
            children: vec![terminal("t1"), terminal("t2")],
        };

        apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[RemoteSnapshot {
                config: config("c1"),
                state: Some(state_with(
                    vec![api_project("a", Some(layout.clone()))],
                    vec!["a".into()],
                    vec![],
                )),
            }],
            WindowId::Main,
        DEFAULT_SPACE_ID,
    );
        if let Some(LayoutNode::Tabs { active_tab, .. }) = data.projects[0].layout.as_mut() {
            *active_tab = 1;
        }
        data.main_window
            .hidden_project_ids
            .insert("remote:c1:a".to_string());
        data.window_mut(WindowId::Extra(extra_id))
            .unwrap()
            .hidden_project_ids
            .insert("remote:c1:a".to_string());

        apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[RemoteSnapshot {
                config: config("c1"),
                state: None,
            }],
            WindowId::Main,
        DEFAULT_SPACE_ID,
    );

        assert!(data.projects.is_empty());
        assert!(rs.preserved_project_layouts().contains_key("remote:c1:a"));
        assert!(data.main_window.hidden_project_ids.contains("remote:c1:a"));
        assert!(
            data.window(WindowId::Extra(extra_id))
                .unwrap()
                .hidden_project_ids
                .contains("remote:c1:a")
        );

        apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[RemoteSnapshot {
                config: config("c1"),
                state: Some(state_with(
                    vec![api_project("a", Some(layout))],
                    vec!["a".into()],
                    vec![],
                )),
            }],
            WindowId::Main,
        DEFAULT_SPACE_ID,
    );

        assert_eq!(data.projects.len(), 1);
        assert!(data.main_window.hidden_project_ids.contains("remote:c1:a"));
        assert!(
            data.window(WindowId::Extra(extra_id))
                .unwrap()
                .hidden_project_ids
                .contains("remote:c1:a")
        );
        assert!(matches!(
            data.projects[0].layout.as_ref(),
            Some(LayoutNode::Tabs { active_tab: 1, .. })
        ));
        assert!(rs.preserved_project_layouts().is_empty());
    }

    #[test]
    fn saved_sidebar_tree_is_pruned_only_after_a_successful_snapshot() {
        let mut data = empty_data();
        data.extra_windows.push(okena_state::WindowState::default());
        let mut rs = RemoteSyncState::new();
        let gone = "remote:c1:gone";
        let bookmark = "remote:c1:bookmark";
        data.main_window
            .sidebar_tree
            .set_project_expanded(gone, true);
        data.main_window
            .sidebar_tree
            .set_project_expanded(bookmark, true);
        let extra_tree = &mut data.extra_windows[0].sidebar_tree;
        extra_tree.collapsed_worktrees.insert(gone.into());
        extra_tree.collapsed_terminals.insert(gone.into());

        let mut snapshot = RemoteSnapshot {
            config: config("c1"),
            state: None,
        };
        let outcome = apply_remote_snapshot(
            &mut data,
            &mut rs,
            std::slice::from_ref(&snapshot),
            WindowId::Main,
            DEFAULT_SPACE_ID,
        );
        assert!(!outcome.sidebar_tree_changed);
        assert!(
            data.main_window
                .sidebar_tree
                .expanded_projects
                .contains(gone)
        );
        assert!(
            data.extra_windows[0]
                .sidebar_tree
                .collapsed_worktrees
                .contains(gone)
        );

        snapshot.state = Some(state_with(
            vec![api_project("bookmark", None)],
            vec!["bookmark".into()],
            vec![],
        ));
        let outcome = apply_remote_snapshot(&mut data, &mut rs, &[snapshot], WindowId::Main, DEFAULT_SPACE_ID);
        assert!(outcome.sidebar_tree_changed);
        assert_eq!(
            data.main_window.sidebar_tree.expanded_projects,
            HashSet::from([bookmark.into()])
        );
        assert_eq!(data.extra_windows[0].sidebar_tree, Default::default());
    }

    #[test]
    fn permanent_disconnect_prunes_presentation_and_panel_state() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[RemoteSnapshot {
                config: config("c1"),
                state: Some(state_with(
                    vec![api_project("a", Some(terminal("t1")))],
                    vec!["a".into()],
                    vec![],
                )),
            }],
            WindowId::Main,
        DEFAULT_SPACE_ID,
    );
        data.service_panel_heights
            .insert("remote:c1:a".to_string(), 180.0);
        data.hook_panel_heights
            .insert("remote:c1:a".to_string(), 220.0);
        data.main_window
            .sidebar_tree
            .set_project_expanded("remote:c1:a", true);
        data.main_window
            .sidebar_tree
            .collapsed_terminals
            .insert("remote:c1:a".into());

        let dropped = apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[RemoteSnapshot {
                config: config("c1"),
                state: None,
            }],
            WindowId::Main,
            DEFAULT_SPACE_ID,
        );
        // A dropped connection keeps the preference for its return.
        assert!(!dropped.sidebar_tree_changed);
        assert!(
            data.main_window
                .sidebar_tree
                .expanded_projects
                .contains("remote:c1:a")
        );

        let removed = apply_remote_snapshot(&mut data, &mut rs, &[], WindowId::Main, DEFAULT_SPACE_ID);

        assert!(removed.sidebar_tree_changed);
        assert_eq!(data.main_window.sidebar_tree, Default::default());
        assert!(rs.preserved_project_layouts().is_empty());
        assert!(!data.service_panel_heights.contains_key("remote:c1:a"));
        assert!(!data.hook_panel_heights.contains_key("remote:c1:a"));
    }

    #[test]
    fn pending_focus_detects_new_terminal() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();

        // Initial sync: project with one terminal.
        apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[RemoteSnapshot {
                config: config("c1"),
                state: Some(state_with(
                    vec![api_project("a", Some(terminal("t1")))],
                    vec!["a".into()],
                    vec![],
                )),
            }],
            WindowId::Main,
        DEFAULT_SPACE_ID,
    );

        // Queue pending focus for the project (as a CreateTerminal dispatch would).
        rs.queue_focus(
            WindowId::Main,
            "remote:c1:a",
            vec!["remote:c1:t1".to_string()],
        );

        // Next sync grows the layout with a second terminal.
        let grown = ApiLayoutNode::Split {
            direction: okena_core::types::SplitDirection::Horizontal,
            sizes: vec![50.0, 50.0],
            children: vec![terminal("t1"), terminal("t2")],
        };
        let outcome = apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[RemoteSnapshot {
                config: config("c1"),
                state: Some(state_with(
                    vec![api_project("a", Some(grown))],
                    vec!["a".into()],
                    vec![],
                )),
            }],
            WindowId::Main,
        DEFAULT_SPACE_ID,
    );

        assert_eq!(outcome.focus_targets.len(), 1);
        let target = &outcome.focus_targets[0];
        assert_eq!(target.project_id, "remote:c1:a");
        // The new terminal is the second child of the split → path [1].
        assert_eq!(target.layout_path, vec![1]);
        // Pending focus drained.
        assert!(rs.drain_pending_focus(WindowId::Main).is_empty());
    }

    #[test]
    fn no_focus_target_when_no_new_terminal() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();

        apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[RemoteSnapshot {
                config: config("c1"),
                state: Some(state_with(
                    vec![api_project("a", Some(terminal("t1")))],
                    vec!["a".into()],
                    vec![],
                )),
            }],
            WindowId::Main,
        DEFAULT_SPACE_ID,
    );
        rs.queue_focus(
            WindowId::Main,
            "remote:c1:a",
            vec!["remote:c1:t1".to_string()],
        );

        // Re-sync with the identical layout — nothing new appeared.
        let outcome = apply_remote_snapshot(
            &mut data,
            &mut rs,
            &[RemoteSnapshot {
                config: config("c1"),
                state: Some(state_with(
                    vec![api_project("a", Some(terminal("t1")))],
                    vec!["a".into()],
                    vec![],
                )),
            }],
            WindowId::Main,
        DEFAULT_SPACE_ID,
    );

        assert!(outcome.focus_targets.is_empty());
        assert!(rs.drain_pending_focus(WindowId::Main).is_empty());
    }

    /// Sync a project layout for connection `c1` and return the outcome.
    fn sync_layout(
        data: &mut WorkspaceData,
        rs: &mut RemoteSyncState,
        layout: Option<ApiLayoutNode>,
    ) -> RemoteSyncOutcome {
        apply_remote_snapshot(
            data,
            rs,
            &[RemoteSnapshot {
                config: config("c1"),
                state: Some(state_with(
                    vec![api_project("a", layout)],
                    vec!["a".into()],
                    vec![],
                )),
            }],
            WindowId::Main,
        DEFAULT_SPACE_ID,
    )
    }

    fn api_tabs(children: Vec<ApiLayoutNode>, active_tab: usize) -> ApiLayoutNode {
        ApiLayoutNode::Tabs {
            children,
            active_tab,
        }
    }

    /// Active tab of the tab group at `path` in the synced project layout.
    fn active_tab_at(data: &WorkspaceData, path: &[usize]) -> usize {
        match data
            .projects
            .iter()
            .find(|p| p.id == "remote:c1:a")
            .and_then(|p| p.layout.as_ref())
            .and_then(|layout| layout.get_at_path(path))
        {
            Some(LayoutNode::Tabs { active_tab, .. }) => *active_tab,
            other => panic!("expected a tab group at {path:?}, got {other:?}"),
        }
    }

    fn split(children: Vec<ApiLayoutNode>) -> ApiLayoutNode {
        ApiLayoutNode::Split {
            direction: okena_core::types::SplitDirection::Horizontal,
            sizes: vec![100.0 / children.len() as f32; children.len()],
            children,
        }
    }

    #[test]
    fn close_focus_lands_once_the_daemon_applies_the_close() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        sync_layout(
            &mut data,
            &mut rs,
            Some(split(vec![terminal("t1"), terminal("t2")])),
        );
        rs.queue_close_focus(
            WindowId::Main,
            "remote:c1:a",
            vec!["remote:c1:t1".to_string()],
            Some("remote:c1:t2".to_string()),
        );

        // A sync that predates the close leaves the intent queued.
        let outcome = sync_layout(
            &mut data,
            &mut rs,
            Some(split(vec![terminal("t1"), terminal("t2")])),
        );
        assert!(outcome.focus_targets.is_empty());

        // The close lands: t2 is now the whole layout, at the root path.
        let outcome = sync_layout(&mut data, &mut rs, Some(terminal("t2")));
        assert_eq!(
            outcome.focus_targets,
            vec![RemoteFocusTarget {
                project_id: "remote:c1:a".to_string(),
                layout_path: vec![],
            }]
        );
        // Resolved exactly once.
        assert!(
            sync_layout(&mut data, &mut rs, Some(terminal("t2")))
                .focus_targets
                .is_empty()
        );
    }

    #[test]
    fn close_focus_falls_back_when_the_intended_terminal_also_went_away() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        sync_layout(
            &mut data,
            &mut rs,
            Some(split(vec![terminal("t1"), terminal("t2")])),
        );
        rs.queue_close_focus(
            WindowId::Main,
            "remote:c1:a",
            vec!["remote:c1:t1".to_string()],
            Some("remote:c1:t2".to_string()),
        );

        // Both panes are gone by the time the sync lands; a third one exists.
        let outcome = sync_layout(&mut data, &mut rs, Some(terminal("t3")));
        assert_eq!(
            outcome.focus_targets,
            vec![RemoteFocusTarget {
                project_id: "remote:c1:a".to_string(),
                layout_path: vec![],
            }]
        );
    }

    #[test]
    fn close_focus_on_an_emptied_project_targets_the_project_itself() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        sync_layout(&mut data, &mut rs, Some(terminal("t1")));
        rs.queue_close_focus(
            WindowId::Main,
            "remote:c1:a",
            vec!["remote:c1:t1".to_string()],
            None,
        );

        // Closing the last terminal drops the layout — focus stays on the
        // project (empty path matches no pane) so the next action targets it.
        let outcome = sync_layout(&mut data, &mut rs, None);
        assert_eq!(
            outcome.focus_targets,
            vec![RemoteFocusTarget {
                project_id: "remote:c1:a".to_string(),
                layout_path: vec![],
            }]
        );
    }

    #[test]
    fn close_focus_is_given_up_on_when_the_close_never_lands() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        sync_layout(
            &mut data,
            &mut rs,
            Some(split(vec![terminal("t1"), terminal("t2")])),
        );
        rs.queue_close_focus(
            WindowId::Main,
            "remote:c1:a",
            vec!["remote:c1:t1".to_string()],
            Some("remote:c1:t2".to_string()),
        );

        // The daemon rejected the close: t1 stays put through many syncs.
        for _ in 0..60 {
            assert!(
                sync_layout(
                    &mut data,
                    &mut rs,
                    Some(split(vec![terminal("t1"), terminal("t2")])),
                )
                .focus_targets
                .is_empty()
            );
        }

        // A much later, unrelated close of t1 must not resurrect the intent.
        assert!(
            sync_layout(&mut data, &mut rs, Some(terminal("t2")))
                .focus_targets
                .is_empty()
        );
    }

    #[test]
    fn a_newly_added_tab_is_brought_to_the_front_when_focused() {
        // Selecting a tab is client-owned, so `merge_visual_state` keeps the
        // tab the user is on. Without an explicit activation the daemon's new
        // tab would stay behind it and the focused pane would be off screen —
        // the reason a second Cmd+T appeared to do nothing.
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        sync_layout(
            &mut data,
            &mut rs,
            Some(api_tabs(vec![terminal("t1"), terminal("t2")], 1)),
        );
        // The user switches back to the first tab (client-local state).
        sync_layout(
            &mut data,
            &mut rs,
            Some(api_tabs(vec![terminal("t1"), terminal("t2")], 1)),
        );
        match data.projects[0].layout.as_mut().expect("layout") {
            LayoutNode::Tabs { active_tab, .. } => *active_tab = 0,
            other => panic!("expected tabs, got {other:?}"),
        }

        rs.queue_focus(
            WindowId::Main,
            "remote:c1:a",
            vec!["remote:c1:t1".to_string(), "remote:c1:t2".to_string()],
        );
        let outcome = sync_layout(
            &mut data,
            &mut rs,
            Some(api_tabs(
                vec![terminal("t1"), terminal("t2"), terminal("t3")],
                2,
            )),
        );

        assert_eq!(
            outcome.focus_targets,
            vec![RemoteFocusTarget {
                project_id: "remote:c1:a".to_string(),
                layout_path: vec![2],
            }]
        );
        assert_eq!(active_tab_at(&data, &[]), 2);
    }

    #[test]
    fn close_focus_brings_its_tab_to_the_front() {
        // Closing the last pane of a split collapses the tree onto the
        // neighbouring tab group. The local selection can't survive that
        // reshape, so the merge falls back to the daemon's active tab — which
        // is whichever tab was created last, not the one the user was on.
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        sync_layout(
            &mut data,
            &mut rs,
            Some(split(vec![
                terminal("t1"),
                api_tabs(vec![terminal("t2"), terminal("t3")], 0),
            ])),
        );
        rs.queue_close_focus(
            WindowId::Main,
            "remote:c1:a",
            vec!["remote:c1:t1".to_string()],
            Some("remote:c1:t2".to_string()),
        );

        let outcome = sync_layout(
            &mut data,
            &mut rs,
            Some(api_tabs(vec![terminal("t2"), terminal("t3")], 1)),
        );

        assert_eq!(
            outcome.focus_targets,
            vec![RemoteFocusTarget {
                project_id: "remote:c1:a".to_string(),
                layout_path: vec![0],
            }]
        );
        assert_eq!(active_tab_at(&data, &[]), 0);
    }

    #[test]
    fn initial_visibility_consumes_pending_create_window() {
        let mut data = empty_data();
        let extra_a = okena_state::WindowState::default();
        let extra_a_id = extra_a.id;
        let extra_b = okena_state::WindowState::default();
        let extra_b_id = extra_b.id;
        data.extra_windows = vec![extra_a, extra_b];
        let mut rs = RemoteSyncState::new();
        rs.queue_project_visibility(
            WindowId::Extra(extra_a_id),
            "conn",
            "Project",
            Some("/repo/project"),
        );

        apply_initial_remote_project_visibility(
            &mut data,
            &mut rs,
            "conn",
            "remote:conn:p1",
            "Project",
            "/repo/project",
            None,
        );

        assert!(
            data.main_window
                .hidden_project_ids
                .contains("remote:conn:p1")
        );
        assert!(
            !data
                .window(WindowId::Extra(extra_a_id))
                .unwrap()
                .hidden_project_ids
                .contains("remote:conn:p1")
        );
        assert!(
            data.window(WindowId::Extra(extra_b_id))
                .unwrap()
                .hidden_project_ids
                .contains("remote:conn:p1")
        );
        // The pending create-visibility request was consumed.
        assert_eq!(
            rs.take_project_visibility("conn", "Project", "/repo/project"),
            None
        );
    }

    #[test]
    fn initial_visibility_without_pending_leaves_project_visible() {
        // Per-window visibility is client-owned: without a spawn intent a freshly
        // synced project is left visible in every window. The daemon's
        // single-window `show_in_overview` must NOT hide it (that compounded into
        // an all-hidden main window across restarts).
        let mut data = empty_data();
        let extra = okena_state::WindowState::default();
        let extra_id = extra.id;
        data.extra_windows = vec![extra];
        let mut rs = RemoteSyncState::new();

        apply_initial_remote_project_visibility(
            &mut data,
            &mut rs,
            "conn",
            "remote:conn:p1",
            "Project",
            "/repo/project",
            None,
        );

        assert!(
            !data
                .main_window
                .hidden_project_ids
                .contains("remote:conn:p1")
        );
        assert!(
            !data
                .window(WindowId::Extra(extra_id))
                .unwrap()
                .hidden_project_ids
                .contains("remote:conn:p1")
        );
    }

    #[test]
    fn visibility_request_waiting_for_its_project_applies_once_on_materialization() {
        // `okena project add --hidden`: the hide push can reach the client
        // before the snapshot carrying the new project.
        let mut data = empty_data();
        let extra = okena_state::WindowState::default();
        let extra_id = extra.id;
        data.extra_windows = vec![extra];
        let mut rs = RemoteSyncState::new();
        rs.queue_requested_project_visibility("remote:c1:a", WindowId::Main, true);
        rs.queue_requested_project_visibility("remote:c1:a", WindowId::Main, false);
        let snapshot = || RemoteSnapshot {
            config: config("c1"),
            state: Some(state_with(
                vec![api_project("a", None)],
                vec!["a".into()],
                vec![],
            )),
        };

        apply_remote_snapshot(&mut data, &mut rs, &[snapshot()], WindowId::Main, DEFAULT_SPACE_ID);

        // The latest request for the window wins; other windows are untouched.
        assert!(data.main_window.hidden_project_ids.contains("remote:c1:a"));
        assert!(
            !data
                .window(WindowId::Extra(extra_id))
                .unwrap()
                .hidden_project_ids
                .contains("remote:c1:a")
        );

        // Consumed: a later sync never replays it over the user's own toggle.
        data.toggle_hidden(WindowId::Main, "remote:c1:a");
        apply_remote_snapshot(&mut data, &mut rs, &[snapshot()], WindowId::Main, DEFAULT_SPACE_ID);
        assert!(!data.main_window.hidden_project_ids.contains("remote:c1:a"));
        assert!(
            rs.take_requested_project_visibility("remote:c1:a")
                .is_empty()
        );
    }

    fn worktree_of(id: &str, parent: &str) -> ApiProject {
        let mut project = api_project(id, None);
        project.worktree_info = Some(okena_core::api::ApiWorktreeMetadata {
            branch_name: String::new(),
            parent_project_id: parent.to_string(),
            color_override: None,
            custom_name: false,
        });
        project
    }

    fn hidden_in(data: &WorkspaceData, window: WindowId, project_id: &str) -> bool {
        data.window(window)
            .unwrap()
            .hidden_project_ids
            .contains(project_id)
    }

    #[test]
    fn mirrors_worktree_custom_name_on_insert_and_update() {
        let mut data = empty_data();
        let mut rs = RemoteSyncState::new();
        let parent = api_project("main", None);
        let snap = |custom_name: bool| {
            let mut wt = worktree_of("wt", "main");
            wt.worktree_info.as_mut().unwrap().custom_name = custom_name;
            RemoteSnapshot {
                config: config("c1"),
                state: Some(state_with(
                    vec![parent.clone(), wt],
                    vec!["main".into()],
                    vec![],
                )),
            }
        };
        let custom_name = |data: &WorkspaceData| {
            data.projects
                .iter()
                .find(|p| p.id == "remote:c1:wt")
                .and_then(|p| p.worktree_info.as_ref())
                .map(|wt| wt.custom_name)
        };

        apply_remote_snapshot(&mut data, &mut rs, &[snap(true)], WindowId::Main, DEFAULT_SPACE_ID);
        assert_eq!(custom_name(&data), Some(true));

        apply_remote_snapshot(&mut data, &mut rs, &[snap(false)], WindowId::Main, DEFAULT_SPACE_ID);
        assert_eq!(custom_name(&data), Some(false));
    }

    #[test]
    fn externally_created_worktree_lands_in_first_window_showing_its_parent() {
        // `okena worktree add` (or a web/mobile client) creates the worktree:
        // no local window queued a spawn intent for it.
        let mut data = empty_data();
        let extra_a = okena_state::WindowState::default();
        let extra_a_id = WindowId::Extra(extra_a.id);
        let extra_b = okena_state::WindowState::default();
        let extra_b_id = WindowId::Extra(extra_b.id);
        data.extra_windows = vec![extra_a, extra_b];
        let mut rs = RemoteSyncState::new();
        let parent_only = RemoteSnapshot {
            config: config("c1"),
            state: Some(state_with(
                vec![api_project("p", None)],
                vec!["p".into()],
                vec![],
            )),
        };
        apply_remote_snapshot(&mut data, &mut rs, &[parent_only], WindowId::Main, DEFAULT_SPACE_ID);
        data.toggle_hidden(WindowId::Main, "remote:c1:p");

        let mut parent = api_project("p", None);
        parent.worktree_ids = vec!["w".into()];
        let with_worktree = RemoteSnapshot {
            config: config("c1"),
            state: Some(state_with(
                vec![parent, worktree_of("w", "p")],
                vec!["p".into()],
                vec![],
            )),
        };
        apply_remote_snapshot(&mut data, &mut rs, &[with_worktree], WindowId::Main, DEFAULT_SPACE_ID);

        assert!(hidden_in(&data, WindowId::Main, "remote:c1:w"));
        assert!(!hidden_in(&data, extra_a_id, "remote:c1:w"));
        assert!(hidden_in(&data, extra_b_id, "remote:c1:w"));
    }

    #[test]
    fn worktree_whose_parent_is_hidden_everywhere_lands_in_main() {
        let mut data = empty_data();
        let extra = okena_state::WindowState::default();
        let extra_id = WindowId::Extra(extra.id);
        data.extra_windows = vec![extra];
        data.toggle_hidden(WindowId::Main, "remote:c1:p");
        data.toggle_hidden(extra_id, "remote:c1:p");
        let mut rs = RemoteSyncState::new();
        let parent_only = RemoteSnapshot {
            config: config("c1"),
            state: Some(state_with(
                vec![api_project("p", None)],
                vec!["p".into()],
                vec![],
            )),
        };
        apply_remote_snapshot(&mut data, &mut rs, &[parent_only], WindowId::Main, DEFAULT_SPACE_ID);

        let with_worktree = RemoteSnapshot {
            config: config("c1"),
            state: Some(state_with(
                vec![api_project("p", None), worktree_of("w", "p")],
                vec!["p".into()],
                vec![],
            )),
        };
        apply_remote_snapshot(&mut data, &mut rs, &[with_worktree], WindowId::Main, DEFAULT_SPACE_ID);

        assert!(!hidden_in(&data, WindowId::Main, "remote:c1:w"));
        assert!(hidden_in(&data, extra_id, "remote:c1:w"));
    }

    #[test]
    fn requested_placement_overrides_the_parent_window() {
        // `okena worktree add --window <extra>`: the push can outrun the sync.
        let mut data = empty_data();
        let extra = okena_state::WindowState::default();
        let extra_id = WindowId::Extra(extra.id);
        data.extra_windows = vec![extra];
        let mut rs = RemoteSyncState::new();
        let parent_only = RemoteSnapshot {
            config: config("c1"),
            state: Some(state_with(
                vec![api_project("p", None)],
                vec!["p".into()],
                vec![],
            )),
        };
        apply_remote_snapshot(&mut data, &mut rs, &[parent_only], WindowId::Main, DEFAULT_SPACE_ID);
        rs.queue_requested_project_placement("remote:c1:w", extra_id);

        let with_worktree = RemoteSnapshot {
            config: config("c1"),
            state: Some(state_with(
                vec![api_project("p", None), worktree_of("w", "p")],
                vec!["p".into()],
                vec![],
            )),
        };
        apply_remote_snapshot(&mut data, &mut rs, &[with_worktree], WindowId::Main, DEFAULT_SPACE_ID);

        assert!(hidden_in(&data, WindowId::Main, "remote:c1:w"));
        assert!(!hidden_in(&data, extra_id, "remote:c1:w"));
        assert_eq!(rs.take_requested_project_placement("remote:c1:w"), None);
    }

    #[test]
    fn connect_sync_keeps_restored_worktree_visibility() {
        // On (re)connect the parent and its worktree materialize together; the
        // hidden sets restored from window-layout.json must stay as they are.
        let mut data = empty_data();
        let extra = okena_state::WindowState::default();
        let extra_id = WindowId::Extra(extra.id);
        data.extra_windows = vec![extra];
        let mut rs = RemoteSyncState::new();
        let snapshot = RemoteSnapshot {
            config: config("c1"),
            state: Some(state_with(
                vec![api_project("p", None), worktree_of("w", "p")],
                vec!["p".into()],
                vec![],
            )),
        };

        apply_remote_snapshot(&mut data, &mut rs, &[snapshot], WindowId::Main, DEFAULT_SPACE_ID);

        assert!(!hidden_in(&data, WindowId::Main, "remote:c1:w"));
        assert!(!hidden_in(&data, extra_id, "remote:c1:w"));
    }

    // === snapshot_agent_statuses ===

    fn working(custom: &str) -> okena_core::agent_status::AgentStatus {
        okena_core::agent_status::AgentStatus {
            lifecycle: okena_core::agent_status::AgentLifecycle::Working,
            custom: Some(custom.to_string()),
            labels: Default::default(),
        }
    }

    #[test]
    fn snapshot_agent_statuses_prefixes_ids_and_clears_the_rest() {
        let mut project = api_project(
            "p1",
            Some(ApiLayoutNode::Split {
                direction: okena_state::SplitDirection::Horizontal,
                sizes: vec![50.0, 50.0],
                children: vec![terminal("t1"), terminal("t2")],
            }),
        );
        project
            .terminal_agent_status
            .insert("t1".to_string(), working("running tests"));
        let snap = RemoteSnapshot {
            config: config("c1"),
            state: Some(state_with(
                vec![project],
                vec!["p1".to_string()],
                Vec::new(),
            )),
        };

        let statuses = snapshot_agent_statuses(&[snap]);

        assert_eq!(
            statuses,
            vec![
                ("remote:c1:t1".to_string(), Some(working("running tests"))),
                // Reported for every pane in the layout, so a status the daemon
                // has cleared gets cleared on the client instead of lingering.
                ("remote:c1:t2".to_string(), None),
            ]
        );
    }

    #[test]
    fn snapshot_agent_statuses_ignores_a_connection_with_no_state() {
        let snap = RemoteSnapshot {
            config: config("c1"),
            state: None,
        };
        assert!(snapshot_agent_statuses(&[snap]).is_empty());
    }
}
