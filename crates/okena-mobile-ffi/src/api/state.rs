//! Cached-state extraction into plain, FFI-friendly structs.
//!
//! Only the read-side accessors that `lib.rs` delegates to live here. Every
//! mutating action (terminal / git / service / project / layout) is exported
//! directly from `lib.rs` via uniffi against `ConnectionManager`, so it is not
//! duplicated here. The uniffi mirrors of these structs (with
//! `#[derive(uniffi::Record)]`) live in `crate::types`.

use std::collections::HashMap;

use crate::client::manager::ConnectionManager;
use okena_transport::client::collect_layout_terminal_ids;

/// Flat FFI-friendly project info.
#[derive(Debug, Clone)]
pub struct ProjectInfo {
    pub id: String,
    pub name: String,
    pub path: String,
    pub show_in_overview: bool,
    pub terminal_ids: Vec<String>,
    pub terminal_names: HashMap<String, String>,
    pub git_branch: Option<String>,
    pub git_lines_added: u32,
    pub git_lines_removed: u32,
    pub services: Vec<ServiceInfo>,
    pub folder_color: String,
    /// Per-terminal AI agent status, for terminals currently reporting one.
    /// Mirrors what the desktop shows on the tab and in the sidebar Agents list.
    pub terminal_agent_status: HashMap<String, AgentStatusInfo>,
    /// Parent project id when this project is a git worktree. The desktop
    /// sidebar nests worktrees under their parent instead of listing them at
    /// the top level.
    pub parent_project_id: Option<String>,
    /// Ids of this project's worktree children, in sidebar display order.
    pub worktree_ids: Vec<String>,
    /// Pinned in the desktop sidebar (top tier of the activity order).
    pub pinned: bool,
    /// Unix millis of the project's last meaningful activity, stamped by the
    /// daemon on focus, a finished command and a bell. `None` = never.
    pub last_activity_at: Option<u64>,
}

/// FFI-friendly agent status.
///
/// Flattens [`okena_core::agent_status::AgentStatus`]: `lifecycle` is the wire
/// token (`working` / `blocked` / `done` / `idle`) so the UI can map it to its
/// own colors, and `custom` is the agent's free-form text. The `labels` map is
/// deliberately left out — it is display detail no mobile surface renders yet.
#[derive(Debug, Clone)]
pub struct AgentStatusInfo {
    pub lifecycle: String,
    pub custom: Option<String>,
}

/// FFI-friendly service info.
#[derive(Debug, Clone)]
pub struct ServiceInfo {
    pub name: String,
    pub status: String,
    pub terminal_id: Option<String>,
    pub ports: Vec<u16>,
    pub exit_code: Option<u32>,
    pub kind: String,
    pub is_extra: bool,
}

/// FFI-friendly folder info.
#[derive(Debug, Clone)]
pub struct FolderInfo {
    pub id: String,
    pub name: String,
    pub project_ids: Vec<String>,
    pub folder_color: String,
}

/// FFI-friendly fullscreen info.
#[derive(Debug, Clone)]
pub struct FullscreenInfo {
    pub project_id: String,
    pub terminal_id: String,
}

/// One space: a separate set of projects, agents, tasks and roots (QBL-430).
#[derive(Debug, Clone)]
pub struct SpaceInfo {
    pub id: String,
    pub name: String,
    /// One of this space's agents is waiting on the user. Marks its dot even
    /// while another space is showing.
    pub agent_waiting: bool,
}

/// Which space the snapshot says is showing.
///
/// A daemon from before spaces sends none, which reads as Default — and every
/// project it sends has no `space_id`, which also reads as Default, so its
/// whole workspace stays visible.
fn active_space(state: &okena_core::api::StateResponse) -> String {
    if state.active_space.is_empty() {
        okena_core::spaces::default_space_id()
    } else {
        state.active_space.clone()
    }
}

/// The spaces the connected daemon holds, in selector order.
pub fn get_spaces(conn_id: String) -> Vec<SpaceInfo> {
    let mgr = ConnectionManager::get();
    let Some(state) = mgr.get_state(&conn_id) else {
        return Vec::new();
    };
    state
        .spaces
        .iter()
        .map(|s| SpaceInfo {
            id: s.id.clone(),
            name: s.name.clone(),
            agent_waiting: s.agent_waiting,
        })
        .collect()
}

/// Which space is showing. One per profile: switching it anywhere switches it
/// everywhere, so this follows the desktop too.
pub fn get_active_space(conn_id: String) -> String {
    let mgr = ConnectionManager::get();
    mgr.get_state(&conn_id)
        .map(|s| active_space(&s))
        .unwrap_or_else(okena_core::spaces::default_space_id)
}

/// Get all projects from the cached remote state.
///
/// Only the active space's. The snapshot carries every space's projects, so
/// the filter is here rather than in the RN layer: a project in another space
/// must not be reachable at all, not merely hidden from one list.
pub fn get_projects(conn_id: String) -> Vec<ProjectInfo> {
    let mgr = ConnectionManager::get();
    let state = match mgr.get_state(&conn_id) {
        Some(s) => s,
        None => return Vec::new(),
    };
    let space = active_space(&state);

    state
        .projects
        .iter()
        .filter(|p| p.space_id == space)
        .map(|p| {
            let terminal_ids = if let Some(ref layout) = p.layout {
                collect_layout_terminal_ids(layout)
            } else {
                Vec::new()
            };
            let (git_branch, git_lines_added, git_lines_removed) =
                if let Some(ref gs) = p.git_status {
                    (
                        gs.branch.clone(),
                        gs.lines_added as u32,
                        gs.lines_removed as u32,
                    )
                } else {
                    (None, 0, 0)
                };
            let services = p
                .services
                .iter()
                .map(|s| ServiceInfo {
                    name: s.name.clone(),
                    status: s.status.clone(),
                    terminal_id: s.terminal_id.clone(),
                    ports: s.ports.clone(),
                    exit_code: s.exit_code,
                    kind: s.kind.clone(),
                    is_extra: s.is_extra,
                })
                .collect();
            ProjectInfo {
                id: p.id.clone(),
                name: p.name.clone(),
                path: p.path.clone(),
                show_in_overview: p.show_in_overview,
                terminal_ids,
                terminal_names: p.terminal_names.clone(),
                git_branch,
                git_lines_added,
                git_lines_removed,
                services,
                folder_color: format!("{:?}", p.folder_color).to_lowercase(),
                terminal_agent_status: p
                    .terminal_agent_status
                    .iter()
                    .map(|(terminal_id, status)| {
                        (
                            terminal_id.clone(),
                            AgentStatusInfo {
                                // `token()`, not `label()` — the RN UI matches on
                                // these strings, so this is a protocol boundary.
                                lifecycle: status.lifecycle.token().to_string(),
                                custom: status.custom.clone(),
                            },
                        )
                    })
                    .collect(),
                parent_project_id: p
                    .worktree_info
                    .as_ref()
                    .map(|w| w.parent_project_id.clone()),
                worktree_ids: p.worktree_ids.clone(),
                pinned: p.pinned,
                last_activity_at: p.last_activity_at,
            }
        })
        .collect()
}

/// Get the focused project ID from the cached remote state.
pub fn get_focused_project_id(conn_id: String) -> Option<String> {
    let mgr = ConnectionManager::get();
    mgr.get_state(&conn_id)
        .and_then(|s| s.focused_project_id.clone())
}

/// Get the active space's folders from the cached remote state.
pub fn get_folders(conn_id: String) -> Vec<FolderInfo> {
    let mgr = ConnectionManager::get();
    let state = match mgr.get_state(&conn_id) {
        Some(s) => s,
        None => return Vec::new(),
    };
    let space = active_space(&state);
    state
        .folders
        .iter()
        .filter(|f| f.space_id == space)
        .map(|f| FolderInfo {
            id: f.id.clone(),
            name: f.name.clone(),
            project_ids: f.project_ids.clone(),
            folder_color: format!("{:?}", f.folder_color).to_lowercase(),
        })
        .collect()
}

/// Get the project order from the cached remote state.
pub fn get_project_order(conn_id: String) -> Vec<String> {
    let mgr = ConnectionManager::get();
    mgr.get_state(&conn_id)
        .map(|s| s.project_order.clone())
        .unwrap_or_default()
}

/// Get fullscreen terminal info.
pub fn get_fullscreen_terminal(conn_id: String) -> Option<FullscreenInfo> {
    let mgr = ConnectionManager::get();
    mgr.get_state(&conn_id).and_then(|s| {
        s.fullscreen_terminal.as_ref().map(|f| FullscreenInfo {
            project_id: f.project_id.clone(),
            terminal_id: f.terminal_id.clone(),
        })
    })
}
