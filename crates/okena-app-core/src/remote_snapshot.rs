//! Shared, gpui-free assembly of the remote `GetState` snapshot.
//!
//! Both remote command loops answer `RemoteCommand::GetState` by projecting the
//! same [`WorkspaceData`] onto the same wire DTOs:
//!
//! * GUI: the daemon client command loop (reads an `Entity<Workspace>` /
//!   `Entity<ServiceManager>`).
//! * Headless: `okena-daemon-core`'s `command_loop.rs` `daemon_command_loop`
//!   (reads `Arc<Mutex<Workspace>>` / `Arc<Mutex<ServiceManager>>`).
//!
//! The two differ only in how they *gather* the inputs (entity reads vs. lock
//! guards) and in how they enumerate windows (GUI enumerates real OS windows;
//! the daemon serves a single synthetic `"main"` window). The pure projection —
//! ordered projects (following `project_order` + folder expansion + orphans),
//! folders, and the final [`StateResponse`] — is identical, so it lives here.
//!
//! Each caller pre-builds `services_by_project` (project id → wire
//! [`ApiServiceInfo`] list) from its own `ServiceManager` (via
//! `ServiceInstance::to_api`), keeping the `okena-services` dependency out of
//! `okena-app-core`, then hands plain data to these builders.

use std::collections::{HashMap, HashSet};

use okena_core::agent_activity::AgentActivity;
use okena_core::api::{
    ApiFolder, ApiFullscreen, ApiGitStatus, ApiHookExecution, ApiProject, ApiServiceInfo,
    ApiSpace, ApiWindow, ApiWorktreeMetadata, StateResponse,
};
use okena_core::spaces::SpaceData;
use okena_workspace::state::{FolderData, ProjectData, WorkspaceData};

/// Pure visibility projection for the remote `ApiProject.show_in_overview` wire
/// flag: a project is "shown in overview" iff it is absent from the per-window
/// hidden set (today: `main_window.hidden_project_ids`).
pub fn api_project_visibility(project_id: &str, hidden_project_ids: &HashSet<String>) -> bool {
    !hidden_project_ids.contains(project_id)
}

/// Project a single [`ProjectData`] onto its wire [`ApiProject`].
///
/// Inputs are already gathered by the caller:
/// * `git_statuses` — project id → latest [`ApiGitStatus`].
/// * `services_by_project` — project id → wire service list (built from the
///   caller's `ServiceManager`; absent ⇒ no services).
/// * `hidden_project_ids` — per-window hidden set driving `show_in_overview`.
/// * `size_map` — terminal id → `(cols, rows)` for `layout.to_api_with_sizes`.
/// * `agent_activity` — terminal id → what the agent in it is doing.
/// * `agent_statuses` — terminal id → current runtime-only agent status.
pub fn build_api_project(
    p: &ProjectData,
    git_statuses: &HashMap<String, ApiGitStatus>,
    services_by_project: &HashMap<String, Vec<ApiServiceInfo>>,
    hidden_project_ids: &HashSet<String>,
    size_map: &HashMap<String, (u16, u16)>,
    agent_activity: &HashMap<String, AgentActivity>,
    agent_statuses: &HashMap<String, okena_core::agent_status::AgentStatus>,
) -> ApiProject {
    ApiProject {
        space_id: p.space_id.clone(),
        agent_activity: p
            .layout
            .as_ref()
            .map(|layout| {
                layout
                    .collect_terminal_ids()
                    .into_iter()
                    .filter_map(|tid| agent_activity.get(&tid).map(|a| (tid, *a)))
                    .collect()
            })
            .unwrap_or_default(),
        id: p.id.clone(),
        name: p.name.clone(),
        path: p.path.clone(),
        show_in_overview: api_project_visibility(&p.id, hidden_project_ids),
        layout: p.layout.as_ref().map(|l| l.to_api_with_sizes(size_map)),
        terminal_names: p.terminal_names.clone(),
        status: p.status.clone(),
        terminal_agent_status: p
            .layout
            .as_ref()
            .map(|layout| {
                layout
                    .collect_terminal_ids()
                    .into_iter()
                    .filter_map(|terminal_id| {
                        agent_statuses
                            .get(&terminal_id)
                            .map(|status| (terminal_id, status.clone()))
                    })
                    .collect()
            })
            .unwrap_or_default(),
        git_status: git_statuses.get(&p.id).cloned(),
        folder_color: p.folder_color,
        services: services_by_project.get(&p.id).cloned().unwrap_or_default(),
        worktree_info: p.worktree_info.as_ref().map(|wt| ApiWorktreeMetadata {
            parent_project_id: wt.parent_project_id.clone(),
            color_override: wt.color_override,
            branch_name: wt.branch_name.clone(),
            custom_name: wt.custom_name,
        }),
        worktree_ids: p.worktree_ids.clone(),
        task_ref: p.task_ref.clone(),
        also_tasks: p.also_tasks.clone(),
        repo_ids: p.repo_ids.clone(),
        started_by: p.started_by.clone(),
        spec_change: p.spec_change.clone(),
        knowledge_root: p.knowledge_root.clone(),
        project_scan: p.project_scan.clone(),
        task_draft: p.task_draft.clone(),
        custom_session: p.custom_session.clone(),
        agent_purpose: p.agent_purpose.clone(),
        context_projects: p.context_projects.clone(),
        closed_at: p.closed_at,
        agent_usage: p.agent_usage.clone(),
        // Only a closed session asks: a live one is running in its directory,
        // and a stat for every project on every snapshot would buy nothing.
        cwd_missing: p.is_closed() && !std::path::Path::new(&p.path).is_dir(),
        agent: p.agent.clone(),
        verification_runs: p.verification_runs.clone(),
        pinned: p.pinned,
        last_activity_at: p.last_activity_at,
        default_shell: p.default_shell.clone(),
        hook_terminals: p
            .hook_terminals
            .iter()
            .map(|(tid, e)| e.to_api(tid.clone()))
            .collect(),
        hooks: p.hooks.to_api(),
        creating_progress: p.creating_progress.clone(),
        is_creating: p.is_creating,
        is_closing: p.is_closing,
    }
}

/// Build the ordered wire project list following `project_order` + folder
/// expansion, then appending orphan projects not referenced by any order entry.
///
/// Mirrors the historical inline loop shared by both command loops: for each id
/// in `project_order`, if it names a folder expand its `project_ids` in order,
/// otherwise treat it as a project id; a `seen` set dedupes so a project listed
/// both directly and via a folder appears once.
pub fn build_api_projects(
    data: &WorkspaceData,
    git_statuses: &HashMap<String, ApiGitStatus>,
    services_by_project: &HashMap<String, Vec<ApiServiceInfo>>,
    hidden_project_ids: &HashSet<String>,
    size_map: &HashMap<String, (u16, u16)>,
    agent_activity: &HashMap<String, AgentActivity>,
    agent_statuses: &HashMap<String, okena_core::agent_status::AgentStatus>,
) -> Vec<ApiProject> {
    let project_map: HashMap<&str, &ProjectData> =
        data.projects.iter().map(|p| (p.id.as_str(), p)).collect();

    let mut projects: Vec<ApiProject> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();

    let push = |projects: &mut Vec<ApiProject>, p: &ProjectData| {
        projects.push(build_api_project(
            p,
            git_statuses,
            services_by_project,
            hidden_project_ids,
            size_map,
            agent_activity,
            agent_statuses,
        ));
    };

    for id in &data.project_order {
        if let Some(folder) = data.folders.iter().find(|f| &f.id == id) {
            for pid in &folder.project_ids {
                if seen.insert(pid.clone())
                    && let Some(p) = project_map.get(pid.as_str())
                {
                    push(&mut projects, p);
                }
            }
        } else if seen.insert(id.clone())
            && let Some(p) = project_map.get(id.as_str())
        {
            push(&mut projects, p);
        }
    }

    // Append orphan projects not in any order.
    for p in &data.projects {
        if seen.insert(p.id.clone()) {
            push(&mut projects, p);
        }
    }

    projects
}

/// Project the workspace folder list onto the wire [`ApiFolder`] list.
pub fn build_folders(folders: &[FolderData]) -> Vec<ApiFolder> {
    folders
        .iter()
        .map(|f| ApiFolder {
            id: f.id.clone(),
            name: f.name.clone(),
            project_ids: f.project_ids.clone(),
            folder_color: f.folder_color,
            space_id: f.space_id.clone(),
        })
        .collect()
}

/// Assemble the final [`StateResponse`] from already-gathered inputs.
///
/// `windows` is supplied by the caller (GUI enumerates real OS windows; the
/// daemon passes a single synthetic `"main"` window). The back-compat flat
/// fields (`focused_project_id`, `fullscreen_terminal`) are derived here from
/// the active window so old clients keep a sensible focused project /
/// fullscreen.
#[allow(clippy::too_many_arguments)] // cohesive snapshot inputs, all already gathered by the caller
pub fn build_state_response(
    state_version: u64,
    data: &WorkspaceData,
    git_statuses: &HashMap<String, ApiGitStatus>,
    services_by_project: &HashMap<String, Vec<ApiServiceInfo>>,
    hidden_project_ids: &HashSet<String>,
    size_map: &HashMap<String, (u16, u16)>,
    agent_activity: &HashMap<String, AgentActivity>,
    agent_statuses: &HashMap<String, okena_core::agent_status::AgentStatus>,
    windows: Vec<ApiWindow>,
    hooks: Vec<ApiHookExecution>,
) -> StateResponse {
    let projects = build_api_projects(
        data,
        git_statuses,
        services_by_project,
        hidden_project_ids,
        size_map,
        agent_activity,
        agent_statuses,
    );
    let folders = build_folders(&data.folders);

    let focused_project_id: Option<String> = windows
        .iter()
        .find(|w| w.active)
        .and_then(|w| w.focused_project_id.clone());
    let fullscreen: Option<ApiFullscreen> = windows
        .iter()
        .find(|w| w.active)
        .and_then(|w| w.fullscreen.clone());

    StateResponse {
        state_version,
        supports_start_page: true,
        supports_command_tabs: true,
        supports_git_status_deltas: true,
        projects,
        focused_project_id,
        fullscreen_terminal: fullscreen,
        project_order: data.project_order.clone(),
        folders,
        windows,
        hooks,
        claude_dialogs: Default::default(),
        claude_sessions: Vec::new(),
        claude_pr_links: Default::default(),
        live_terminal_ids: Vec::new(),
        terminal_attention: Default::default(),
        status_board: None,
        // The daemon fills these in from its extension host.
        extensions: Vec::new(),
        // …and these from its settings, which this function does not take.
        spaces: Vec::new(),
        active_space: okena_core::spaces::default_space_id(),
        orchestrator_enabled: true,
    }
}

/// The spaces to put in a snapshot, in selector order, each flagged with
/// whether one of its agents is waiting on the user.
///
/// Takes the `ApiProject`s the same snapshot carries rather than the raw
/// workspace, so "waiting" means exactly what a client would conclude from the
/// rows it was sent — the daemon and the sidebar cannot disagree about which
/// dot is marked.
pub fn build_spaces(spaces: &[SpaceData], projects: &[ApiProject]) -> Vec<ApiSpace> {
    spaces
        .iter()
        .map(|space| ApiSpace {
            id: space.id.clone(),
            name: space.name.clone(),
            connection: space.connection.clone(),
            agent_waiting: projects
                .iter()
                .filter(|p| p.space_id == space.id)
                // A closed session is history; it is not waiting on anyone.
                .filter(|p| p.closed_at.is_none())
                .any(project_wants_attention),
        })
        .collect()
}

/// Whether a session is asking for the user: either the agent said so itself,
/// or one of its terminals looks like it is sitting at a prompt.
fn project_wants_attention(p: &ApiProject) -> bool {
    p.agent
        .as_ref()
        .is_some_and(|a| a.state.is_some_and(|s| s.wants_attention()))
        || p.agent_activity.values().any(|a| a.wants_attention())
}

#[cfg(test)]
mod worktree_wire_tests {
    use okena_workspace::state::{ProjectData, WorktreeMetadata};

    fn worktree(branch: &str) -> ProjectData {
        let mut p: ProjectData = serde_json::from_value(serde_json::json!({
            "id": "wt1",
            "name": "okena (feat/x)",
            "path": "/p/wt",
        }))
        .unwrap();
        p.worktree_info = Some(WorktreeMetadata {
            parent_project_id: "repo1".into(),
            color_override: None,
            custom_name: false,
            main_repo_path: "/p/okena".into(),
            worktree_path: "/p/wt".into(),
            branch_name: branch.into(),
        });
        p
    }

    #[test]
    fn the_branch_crosses_the_wire() {
        // A thin client has no other way to learn a worktree's branch: the
        // paths are deliberately not sent, and git status is empty until the
        // first poll. Without this the branch is blank in every client view.
        let p = worktree("feat/x");
        let api = super::build_api_project(
            &p,
            &Default::default(),
            &Default::default(),
            &Default::default(),
            &Default::default(),
            &Default::default(),
            &Default::default(),
        );
        assert_eq!(
            api.worktree_info.expect("worktree info").branch_name,
            "feat/x"
        );
    }

    #[test]
    fn a_closed_session_says_whether_its_directory_is_gone() {
        let dir = tempfile::tempdir().unwrap();
        let api = |path: &std::path::Path, closed_at: Option<u64>| {
            let mut p: ProjectData = serde_json::from_value(serde_json::json!({
                "id": "s", "name": "session", "path": path, "custom_session": "audit",
            }))
            .unwrap();
            p.closed_at = closed_at;
            super::build_api_project(
                &p,
                &Default::default(),
                &Default::default(),
                &Default::default(),
                &Default::default(),
                &Default::default(),
                &Default::default(),
            )
        };
        let gone = dir.path().join("removed-worktree");

        let closed_gone = api(&gone, Some(5));
        assert_eq!(closed_gone.closed_at, Some(5));
        assert!(closed_gone.cwd_missing);
        assert!(!api(dir.path(), Some(5)).cwd_missing);
        // An open session is not asked: nothing reopens it.
        assert!(!api(&gone, None).cwd_missing);
    }

    #[test]
    fn a_sessions_usage_is_sent_open_or_closed() {
        let usage = okena_core::agent_usage::AgentUsage {
            tokens: 45_230,
            output_only: true,
            cost_usd: None,
        };
        let api = |closed_at: Option<u64>, usage: Option<okena_core::agent_usage::AgentUsage>| {
            let mut p: ProjectData = serde_json::from_value(serde_json::json!({
                "id": "s", "name": "session", "path": "/tmp", "custom_session": "audit",
            }))
            .unwrap();
            p.closed_at = closed_at;
            p.agent_usage = usage;
            super::build_api_project(
                &p,
                &Default::default(),
                &Default::default(),
                &Default::default(),
                &Default::default(),
                &Default::default(),
                &Default::default(),
            )
        };
        assert_eq!(api(None, Some(usage.clone())).agent_usage, Some(usage.clone()));
        assert_eq!(api(Some(5), Some(usage.clone())).agent_usage, Some(usage));
        assert_eq!(api(None, None).agent_usage, None);
    }
}
