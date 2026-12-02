//! Pure logic for computing the visible set of projects in the sidebar.
//!
//! Folder filter, focus override, and worktree grouping all interact non-trivially.
//! Keeping this in its own module lets us unit-test the tricky cases without
//! constructing a GPUI entity.

use std::collections::{HashMap, HashSet};

use crate::state::{ProjectData, WindowState, WorkspaceData};

/// Compute the ordered list of visible projects given current workspace state.
///
/// Rules:
/// - Only the active space's projects are ever shown. This one comes first
///   because it is not a filter you can widen from inside the window: a space
///   is a separate set, and a project in another one does not exist here.
/// - When a project is focused, only that project (and optionally its worktree
///   children) is shown.
/// - When `focus_individual` is true, a focused parent project does NOT expand
///   its worktree children.
/// - A non-individual focus shows only the members of the group (the project
///   itself and its worktrees) that are not hidden in this window, unless
///   `show_hidden_worktrees` is set. When every member is hidden, the focused
///   project is shown anyway so the zoom is never empty.
/// - When the window has a folder filter, top-level projects are hidden and
///   only projects inside the filtered folder are shown. Focus override still
///   wins.
/// - With `hide_projects_without_terminals`, projects with no terminal are
///   dropped unless they are pinned or being created. Each worktree is judged
///   on its own. The focused project itself is always kept, so selecting it
///   still offers Start Terminal; its empty siblings in a zoomed group are not.
/// - Worktree children are grouped directly after their parent project.
pub fn compute_visible_projects<'a>(
    data: &'a WorkspaceData,
    focused: Option<&String>,
    focus_individual: bool,
    show_hidden_worktrees: bool,
    hide_projects_without_terminals: bool,
    window: &WindowState,
    active_space: &str,
) -> Vec<&'a ProjectData> {
    let in_space = |p: &ProjectData| p.space_id == active_space;
    // Agents overview: the main area shows every agent session and nothing
    // else. Checked before anything folder-related because it selects a kind of
    // project rather than a place — folders group repos, and a session belongs
    // to no folder. A focused session still wins, exactly as it does for the
    // projects overview.
    if window.agents_overview && focused.is_none() {
        return data
            .projects
            .iter()
            .filter(|p| in_space(p))
            .filter(|p| p.is_any_agent_session())
            // A closed session lives in the Agents history, not the overview.
            .filter(|p| !p.is_closed())
            .filter(|p| !window.hidden_project_ids.contains(&p.id))
            .collect();
    }

    let folder_filter = window.folder_filter.as_ref();
    // Pre-compute worktree children whose parent lives in a folder.
    // These must only be added during folder expansion (not from project_order),
    // because their position in project_order may not reflect the folder ordering.
    let folder_owned_worktrees: HashSet<&str> = {
        let folder_project_ids: HashSet<&str> = data
            .folders
            .iter()
            .flat_map(|f| f.project_ids.iter().map(|id| id.as_str()))
            .collect();
        data.projects
            .iter()
            .filter(|p| {
                p.worktree_info
                    .as_ref()
                    .is_some_and(|wi| folder_project_ids.contains(wi.parent_project_id.as_str()))
            })
            .map(|p| p.id.as_str())
            .collect()
    };

    let mut result = Vec::new();
    // Track worktree children already added via their parent's folder
    let mut added_via_folder: HashSet<&str> = HashSet::new();
    for id in &data.project_order {
        if let Some(folder) = data.folders.iter().find(|f| f.id == *id) {
            // When folder filter is active, skip folders that don't match
            if let Some(filter_id) = folder_filter
                && &folder.id != filter_id
            {
                // Still allow the focused project (or its worktree) through
                if focused.is_some() {
                    for pid in &folder.project_ids {
                        if let Some(p) = data.projects.iter().find(|p| &p.id == pid) {
                            push_project_with_worktrees(
                                data,
                                p,
                                focused,
                                focus_individual,
                                show_hidden_worktrees,
                                window,
                                &mut result,
                            );
                        }
                    }
                }
                continue;
            }
            // Folder: include its projects and their worktree children.
            // Worktree children live in project_order (not folder.project_ids),
            // so we expand them here to keep them positioned within their folder's section.
            for pid in &folder.project_ids {
                // Skip if already added as a worktree child of a previous folder project
                if added_via_folder.contains(pid.as_str()) {
                    continue;
                }
                if let Some(p) = data.projects.iter().find(|p| p.id == *pid) {
                    push_project_with_worktrees(
                        data,
                        p,
                        focused,
                        focus_individual,
                        show_hidden_worktrees,
                        window,
                        &mut result,
                    );
                    if folder_filter.is_some() {
                        for wt_id in &p.worktree_ids {
                            added_via_folder.insert(wt_id.as_str());
                        }
                    }
                }
            }
        } else if let Some(p) = data.projects.iter().find(|p| p.id == *id) {
            // Skip worktree children that belong to folder projects —
            // they'll be added during their parent's folder expansion instead
            if folder_owned_worktrees.contains(p.id.as_str())
                || added_via_folder.contains(p.id.as_str())
            {
                continue;
            }
            // Top-level project: hide when folder filter is active
            if folder_filter.is_some() {
                // Still allow the focused project through
                if focused.is_some() {
                    push_project_with_worktrees(
                        data,
                        p,
                        focused,
                        focus_individual,
                        show_hidden_worktrees,
                        window,
                        &mut result,
                    );
                }
                continue;
            }
            push_project_with_worktrees(
                data,
                p,
                focused,
                focus_individual,
                show_hidden_worktrees,
                window,
                &mut result,
            );
        }
    }

    // Filtered before grouping so an orphaned worktree keeps its own
    // position, as it does when its parent is in the hidden set.
    if hide_projects_without_terminals {
        result.retain(|p| has_overview_presence(p) || focused == Some(&p.id));
    }

    // Group worktree children right after their parent project.
    // Only moves worktrees whose parent IS in the result; orphan worktrees
    // (parent not visible or in a folder) stay at their original position.
    let worktree_children: HashMap<&str, Vec<&ProjectData>> = {
        let result_ids: HashSet<&str> = result.iter().map(|p| p.id.as_str()).collect();
        let mut map: HashMap<&str, Vec<&ProjectData>> = HashMap::new();
        for p in &result {
            if let Some(ref wi) = p.worktree_info
                && result_ids.contains(wi.parent_project_id.as_str())
            {
                map.entry(wi.parent_project_id.as_str())
                    .or_default()
                    .push(p);
            }
        }
        map
    };
    if !worktree_children.is_empty() {
        let grouped_child_ids: HashSet<&str> = worktree_children
            .values()
            .flat_map(|children| children.iter().map(|p| p.id.as_str()))
            .collect();
        let mut grouped = Vec::with_capacity(result.len());
        for p in &result {
            if grouped_child_ids.contains(p.id.as_str()) {
                continue;
            }
            grouped.push(*p);
            if let Some(children) = worktree_children.get(p.id.as_str()) {
                grouped.extend(children);
            }
        }
        grouped.retain(|p| in_space(p));
        return grouped;
    }

    // The space filter is applied once, at the end, rather than at each of the
    // half-dozen places a project can enter `result`: everything above walks
    // `project_order` and folders, and a row from another space simply must not
    // survive any of those paths.
    result.retain(|p| in_space(p));
    result
}

/// Whether a project earns an overview column when projects without terminals
/// are hidden: it has a terminal, is pinned, or shows creation progress.
/// Closing is not counted, so closing a hidden empty worktree does not pop it in.
fn has_overview_presence(p: &ProjectData) -> bool {
    p.layout.is_some() || p.pinned || p.is_creating
}

/// Push a project and its worktree children into the result list, respecting
/// focus filtering: when a project is focused, only show that project (not
/// sibling worktrees). When a worktree is focused, only show that worktree.
/// When `individual` is true, even a focused parent shows only itself;
/// otherwise it shows the group's non-hidden members (all of them with
/// `show_hidden_worktrees`), falling back to the project alone.
fn push_project_with_worktrees<'a>(
    data: &'a WorkspaceData,
    p: &'a ProjectData,
    focused: Option<&String>,
    individual: bool,
    show_hidden_worktrees: bool,
    window: &WindowState,
    result: &mut Vec<&'a ProjectData>,
) {
    match focused {
        None => {
            if !window.hidden_project_ids.contains(&p.id) {
                result.push(p);
            }
            for wt_id in &p.worktree_ids {
                if let Some(wt) = data.projects.iter().find(|pp| &pp.id == wt_id)
                    && !window.hidden_project_ids.contains(&wt.id)
                {
                    result.push(wt);
                }
            }
        }
        Some(fid) => {
            if &p.id == fid {
                if individual {
                    result.push(p);
                    return;
                }
                let shown =
                    |id: &String| show_hidden_worktrees || !window.hidden_project_ids.contains(id);
                let start = result.len();
                if shown(&p.id) {
                    result.push(p);
                }
                for wt_id in &p.worktree_ids {
                    if let Some(wt) = data.projects.iter().find(|pp| &pp.id == wt_id)
                        && shown(&wt.id)
                    {
                        result.push(wt);
                    }
                }
                if result.len() == start {
                    result.push(p);
                }
            } else if p.worktree_ids.contains(fid)
                && let Some(wt) = data.projects.iter().find(|pp| &pp.id == fid)
            {
                result.push(wt);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::settings::HooksConfig;
    use okena_core::spaces::DEFAULT_SPACE_ID;
    use crate::state::{FolderData, LayoutNode, WorktreeMetadata};
    use okena_core::theme::FolderColor;
    use okena_terminal::shell_config::ShellType;
    use std::collections::HashMap;

    fn make_project(id: &str) -> ProjectData {
        ProjectData {
            space_id: okena_core::spaces::default_space_id(),
            id: id.to_string(),
            name: format!("Project {}", id),
            path: "/tmp/test".to_string(),
            layout: Some(LayoutNode::Terminal {
                terminal_id: Some(format!("term_{}", id)),
                start_page: None,
                pending_agent_resume: None,
                minimized: false,
                detached: false,
                shell_type: ShellType::Default,
                zoom_level: 1.0,
                agent: false,
            }),
            terminal_names: HashMap::new(),
            status: None,
            hidden_terminals: HashMap::new(),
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
            agent: None,
            folder_color: FolderColor::default(),
            hooks: HooksConfig::default(),
            connection_id: None,
            service_terminals: HashMap::new(),
            agent_sessions: Default::default(),
            default_shell: None,
            hook_terminals: HashMap::new(),
            pinned: false,
            last_activity_at: None,
            is_creating: false,
            is_closing: false,
            creating_progress: None,
            verification_runs: Vec::new(),
        }
    }

    fn make_wt(id: &str, parent: &str) -> ProjectData {
        let mut p = make_project(id);
        p.worktree_info = Some(WorktreeMetadata {
            parent_project_id: parent.to_string(),
            color_override: None,
            custom_name: false,
            main_repo_path: "/tmp/repo".to_string(),
            worktree_path: format!("/tmp/{}", id),
            branch_name: format!("branch-{}", id),
        });
        p
    }

    fn make_data(projects: Vec<ProjectData>, order: Vec<&str>, hidden: &[&str]) -> WorkspaceData {
        // Per-window viewport model: hidden state is set explicitly via
        // `main_window.hidden_project_ids`. Tests that don't exercise hidden
        // behavior pass an empty `hidden` slice.
        let main_window = WindowState {
            hidden_project_ids: hidden.iter().map(|s| s.to_string()).collect(),
            ..WindowState::default()
        };
        WorkspaceData {
            version: 1,
            agent_session_history: Default::default(),
            dismissed_worktree_paths: Vec::new(),
            projects,
            project_order: order.into_iter().map(String::from).collect(),
            service_panel_heights: HashMap::new(),
            hook_panel_heights: HashMap::new(),
            folders: Vec::new(),
            main_window,
            extra_windows: Vec::new(),
        }
    }

    fn make_agent_session(id: &str, task_key: &str) -> ProjectData {
        let mut p = make_project(id);
        p.task_ref = Some(okena_core::tasks::TaskRef {
            id: okena_core::tasks::TaskId::new("linear", format!("uuid-{id}")),
            display_key: task_key.to_string(),
            title: "t".to_string(),
            url: "http://x".to_string(),
            parent_id: None,
            parent_key: None,
        });
        p
    }

    fn make_spec_session(id: &str, change: &str) -> ProjectData {
        let mut p = make_project(id);
        p.spec_change = Some(change.to_string());
        p
    }

    /// Turn the agents overview on for the main window.
    fn agents_overview(mut data: WorkspaceData) -> WorkspaceData {
        data.main_window.agents_overview = true;
        data
    }

    #[test]
    fn agents_overview_shows_every_session_and_no_repos() {
        let data = agents_overview(make_data(
            vec![
                make_project("repo1"),
                make_agent_session("a1", "QBL-1"),
                make_project("repo2"),
                make_spec_session("s1", "add-login"),
            ],
            vec!["repo1", "a1", "repo2", "s1"],
            &[],
        ));
        let window = data.main_window.clone();
        let visible = compute_visible_projects(&data, None, false, false, false, &window, DEFAULT_SPACE_ID);
        assert_eq!(
            visible.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["a1", "s1"],
            "both kinds of session, no repos"
        );
    }

    #[test]
    fn agents_overview_leaves_closed_sessions_out_until_one_is_focused() {
        let mut data = agents_overview(make_data(
            vec![
                make_agent_session("a1", "QBL-1"),
                make_agent_session("a2", "QBL-2"),
            ],
            vec!["a1", "a2"],
            &[],
        ));
        data.projects[0].closed_at = Some(1);
        let window = data.main_window.clone();
        let visible = compute_visible_projects(&data, None, false, false, false, &window, DEFAULT_SPACE_ID);
        assert_eq!(
            visible.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["a2"]
        );
        // Opened from the history, it shows like any focused session.
        let focused = "a1".to_string();
        let visible = compute_visible_projects(&data, Some(&focused), true, false, false, &window, DEFAULT_SPACE_ID);
        assert_eq!(
            visible.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["a1"]
        );
    }

    #[test]
    fn agents_overview_shows_a_worktree_free_repo_as_nothing() {
        // With no sessions running the overview is empty rather than falling
        // back to the repos — showing every project would be a different view
        // than the one the user asked for.
        let data = agents_overview(make_data(
            vec![make_project("repo1"), make_project("repo2")],
            vec!["repo1", "repo2"],
            &[],
        ));
        let window = data.main_window.clone();
        assert!(compute_visible_projects(&data, None, false, false, false, &window, DEFAULT_SPACE_ID).is_empty());
    }

    #[test]
    fn a_focused_session_still_wins_over_the_agents_overview() {
        // Same contract as the projects overview: focusing one narrows to it.
        let data = agents_overview(make_data(
            vec![
                make_agent_session("a1", "QBL-1"),
                make_agent_session("a2", "QBL-2"),
            ],
            vec!["a1", "a2"],
            &[],
        ));
        let window = data.main_window.clone();
        let focused = "a2".to_string();
        let visible = compute_visible_projects(&data, Some(&focused), true, false, false, &window, DEFAULT_SPACE_ID);
        assert_eq!(
            visible.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["a2"]
        );
    }

    #[test]
    fn agents_overview_still_respects_hidden_projects() {
        // Hiding is a per-window viewport choice; the overview must not
        // resurrect something the user closed out of the view.
        let data = agents_overview(make_data(
            vec![
                make_agent_session("a1", "QBL-1"),
                make_agent_session("a2", "QBL-2"),
            ],
            vec!["a1", "a2"],
            &["a1"],
        ));
        let window = data.main_window.clone();
        let visible = compute_visible_projects(&data, None, false, false, false, &window, DEFAULT_SPACE_ID);
        assert_eq!(
            visible.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["a2"]
        );
    }

    #[test]
    fn without_the_agents_overview_sessions_appear_among_the_projects() {
        // The flag must be the only thing that changes the view — off, a
        // session is an ordinary project in the grid.
        let data = make_data(
            vec![make_project("repo1"), make_agent_session("a1", "QBL-1")],
            vec!["repo1", "a1"],
            &[],
        );
        let window = data.main_window.clone();
        let visible = compute_visible_projects(&data, None, false, false, false, &window, DEFAULT_SPACE_ID);
        assert_eq!(
            visible.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["repo1", "a1"]
        );
    }

    #[test]
    fn filters_hidden_projects() {
        let data = make_data(
            vec![make_project("p1"), make_project("p2"), make_project("p3")],
            vec!["p1", "p2", "p3"],
            &["p2"],
        );
        let visible = compute_visible_projects(&data, None, false, false, false, &data.main_window, DEFAULT_SPACE_ID);
        assert_eq!(visible.len(), 2);
        assert_eq!(visible[0].id, "p1");
        assert_eq!(visible[1].id, "p3");
    }

    #[test]
    fn focused_project_shown_even_when_hidden() {
        let data = make_data(
            vec![make_project("p1"), make_project("p2"), make_project("p3")],
            vec!["p1", "p2", "p3"],
            &["p3"],
        );
        let focused = "p3".to_string();
        let visible = compute_visible_projects(
            &data,
            Some(&focused),
            false,
            false,
            false,
            &data.main_window,
            DEFAULT_SPACE_ID,
        );
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].id, "p3");
    }

    #[test]
    fn folder_expands_children() {
        let mut data = make_data(
            vec![make_project("p1"), make_project("p2")],
            vec!["f1"],
            &[],
        );
        data.folders.push(FolderData {
            space_id: okena_core::spaces::default_space_id(),
            id: "f1".to_string(),
            name: "Folder".to_string(),
            project_ids: vec!["p1".to_string(), "p2".to_string()],
            folder_color: FolderColor::default(),
        });
        let visible =
            compute_visible_projects(&data, None, false, false, false, &WindowState::default(), DEFAULT_SPACE_ID);
        assert_eq!(visible.len(), 2);
    }

    #[test]
    fn folder_filter_hides_top_level() {
        let mut data = make_data(
            vec![make_project("p1"), make_project("p2"), make_project("p3")],
            vec!["f1", "p3"],
            &[],
        );
        data.folders.push(FolderData {
            space_id: okena_core::spaces::default_space_id(),
            id: "f1".to_string(),
            name: "Folder".to_string(),
            project_ids: vec!["p1".to_string(), "p2".to_string()],
            folder_color: FolderColor::default(),
        });
        let window = WindowState {
            folder_filter: Some("f1".to_string()),
            ..WindowState::default()
        };
        let visible = compute_visible_projects(&data, None, false, false, false, &window, DEFAULT_SPACE_ID);
        assert_eq!(visible.len(), 2);
        assert!(visible.iter().all(|p| p.id != "p3"));
    }

    #[test]
    fn worktree_children_grouped_after_parent() {
        let mut parent = make_project("parent");
        parent.worktree_ids = vec!["wt1".to_string()];
        let wt1 = make_wt("wt1", "parent");
        let data = make_data(vec![parent, wt1], vec!["parent"], &[]);
        let visible =
            compute_visible_projects(&data, None, false, false, false, &WindowState::default(), DEFAULT_SPACE_ID);
        assert_eq!(visible.len(), 2);
        assert_eq!(visible[0].id, "parent");
        assert_eq!(visible[1].id, "wt1");
    }

    #[test]
    fn hiding_projects_without_terminals_judges_each_worktree_on_its_own() {
        let mut parent = make_project("parent");
        parent.layout = None;
        parent.worktree_ids = vec!["wt-active".to_string(), "wt-empty".to_string()];
        let mut empty = make_wt("wt-empty", "parent");
        empty.layout = None;
        let data = make_data(
            vec![parent, make_wt("wt-active", "parent"), empty],
            vec!["parent"],
            &[],
        );
        let visible: Vec<&str> =
            compute_visible_projects(&data, None, false, false, true, &WindowState::default(), DEFAULT_SPACE_ID)
                .iter()
                .map(|p| p.id.as_str())
                .collect();
        assert_eq!(visible, vec!["wt-active"]);
    }

    #[test]
    fn hiding_projects_without_terminals_keeps_creation_progress() {
        let mut creating = make_project("creating");
        creating.layout = None;
        creating.is_creating = true;
        creating.creating_progress = Some("Checking out files 42%".to_string());
        let mut closing = make_project("closing");
        closing.layout = None;
        closing.is_closing = true;
        let data = make_data(vec![creating, closing], vec!["creating", "closing"], &[]);
        let visible: Vec<&str> =
            compute_visible_projects(&data, None, false, false, true, &WindowState::default(), DEFAULT_SPACE_ID)
                .iter()
                .map(|p| p.id.as_str())
                .collect();
        assert_eq!(visible, vec!["creating"]);
    }

    #[test]
    fn zoomed_group_drops_empty_siblings_but_keeps_the_focused_project() {
        let mut parent = make_project("parent");
        parent.layout = None;
        parent.worktree_ids = vec!["wt-active".to_string(), "wt-empty".to_string()];
        let mut empty = make_wt("wt-empty", "parent");
        empty.layout = None;
        let data = make_data(
            vec![parent, make_wt("wt-active", "parent"), empty],
            vec!["parent"],
            &[],
        );
        let focused = "parent".to_string();
        let ids = |focused: &String, individual: bool| -> Vec<String> {
            compute_visible_projects(&data, Some(focused), individual, false, true, &WindowState::default(), DEFAULT_SPACE_ID)
            .iter()
            .map(|p| p.id.clone())
            .collect()
        };
        assert_eq!(ids(&focused, false), vec!["parent", "wt-active"]);
        assert_eq!(ids(&focused, true), vec!["parent"]);
        assert_eq!(ids(&"wt-empty".to_string(), false), vec!["wt-empty"]);
    }

    #[test]
    fn focus_worktree_shows_only_worktree() {
        let mut parent = make_project("parent");
        parent.worktree_ids = vec!["wt1".to_string()];
        let wt1 = make_wt("wt1", "parent");
        let data = make_data(vec![parent, wt1], vec!["parent"], &[]);
        let focused = "wt1".to_string();
        let visible = compute_visible_projects(
            &data,
            Some(&focused),
            false,
            false,
            false,
            &WindowState::default(),
            DEFAULT_SPACE_ID,
        );
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].id, "wt1");
    }

    fn parent_with_two_worktrees(hidden: &[&str]) -> WorkspaceData {
        let mut parent = make_project("parent");
        parent.worktree_ids = vec!["wt1".to_string(), "wt2".to_string()];
        let wt1 = make_wt("wt1", "parent");
        let wt2 = make_wt("wt2", "parent");
        make_data(vec![parent, wt1, wt2], vec!["parent"], hidden)
    }

    #[test]
    fn focus_parent_skips_hidden_worktrees() {
        let data = parent_with_two_worktrees(&["wt2"]);
        let focused = "parent".to_string();
        let visible = compute_visible_projects(&data, Some(&focused), false, false, false, &data.main_window, DEFAULT_SPACE_ID);
        let ids: Vec<&str> = visible.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["parent", "wt1"]);
    }

    #[test]
    fn focus_parent_shows_hidden_worktrees_when_enabled() {
        let data = parent_with_two_worktrees(&["wt2"]);
        let focused = "parent".to_string();
        let visible =
            compute_visible_projects(&data, Some(&focused), false, true, false, &data.main_window, DEFAULT_SPACE_ID);
        let ids: Vec<&str> = visible.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["parent", "wt1", "wt2"]);
    }

    #[test]
    fn focus_hidden_parent_shows_only_its_visible_worktrees() {
        let data = parent_with_two_worktrees(&["parent", "wt1"]);
        let focused = "parent".to_string();
        let visible = compute_visible_projects(&data, Some(&focused), false, false, false, &data.main_window, DEFAULT_SPACE_ID);
        let ids: Vec<&str> = visible.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["wt2"]);
    }

    #[test]
    fn focus_fully_hidden_group_falls_back_to_the_project() {
        let data = parent_with_two_worktrees(&["parent", "wt1", "wt2"]);
        let focused = "parent".to_string();
        let visible = compute_visible_projects(&data, Some(&focused), false, false, false, &data.main_window, DEFAULT_SPACE_ID);
        let ids: Vec<&str> = visible.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["parent"]);
    }

    #[test]
    fn focus_hidden_parent_shows_whole_group_when_enabled() {
        let data = parent_with_two_worktrees(&["parent", "wt1"]);
        let focused = "parent".to_string();
        let visible =
            compute_visible_projects(&data, Some(&focused), false, true, false, &data.main_window, DEFAULT_SPACE_ID);
        let ids: Vec<&str> = visible.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["parent", "wt1", "wt2"]);
    }

    #[test]
    fn focus_hidden_parent_individual_still_shows_it() {
        let data = parent_with_two_worktrees(&["parent"]);
        let focused = "parent".to_string();
        let visible =
            compute_visible_projects(&data, Some(&focused), true, false, false, &data.main_window, DEFAULT_SPACE_ID);
        let ids: Vec<&str> = visible.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["parent"]);
    }

    #[test]
    fn focus_on_hidden_worktree_still_shows_it() {
        let data = parent_with_two_worktrees(&["wt2"]);
        let focused = "wt2".to_string();
        let visible = compute_visible_projects(&data, Some(&focused), false, false, false, &data.main_window, DEFAULT_SPACE_ID);
        let ids: Vec<&str> = visible.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["wt2"]);
    }

    #[test]
    fn focus_parent_individual_hides_worktrees() {
        let mut parent = make_project("parent");
        parent.worktree_ids = vec!["wt1".to_string()];
        let wt1 = make_wt("wt1", "parent");
        let data = make_data(vec![parent, wt1], vec!["parent"], &[]);
        let focused = "parent".to_string();
        let visible = compute_visible_projects(
            &data,
            Some(&focused),
            true,
            false,
            false,
            &WindowState::default(),
            DEFAULT_SPACE_ID,
        );
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].id, "parent");
    }

    #[test]
    fn orphan_worktree_shown_when_parent_hidden() {
        // Hidden parent without worktree_ids — the child still has worktree_info
        // pointing at it and lives in project_order as an independent entry.
        let parent = make_project("p1");
        let w1 = make_wt("w1", "p1");
        let data = make_data(vec![parent, w1], vec!["p1", "w1"], &["p1"]);
        let visible = compute_visible_projects(&data, None, false, false, false, &data.main_window, DEFAULT_SPACE_ID);
        assert_eq!(visible.len(), 1);
        assert_eq!(visible[0].id, "w1");
    }

    #[test]
    fn hidden_project_ids_hides_projects() {
        // hidden_project_ids on the window state hides projects -- the per-
        // window hidden set is the sole visibility mechanism after the
        // legacy ProjectData.show_in_overview field was removed.
        let data = make_data(
            vec![make_project("p1"), make_project("p2"), make_project("p3")],
            vec!["p1", "p2", "p3"],
            &[],
        );
        let mut window = WindowState::default();
        window.hidden_project_ids.insert("p2".to_string());
        let visible = compute_visible_projects(&data, None, false, false, false, &window, DEFAULT_SPACE_ID);
        let ids: Vec<&str> = visible.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["p1", "p3"]);
    }

    #[test]
    fn hidden_worktree_id_hides_worktree_under_visible_parent() {
        // Worktree visibility also routes through hidden_project_ids: when the
        // parent is visible but a worktree's id is in the hidden set, the
        // worktree is dropped from the result.
        let mut parent = make_project("parent");
        parent.worktree_ids = vec!["wt1".to_string()];
        let wt1 = make_wt("wt1", "parent");
        let data = make_data(vec![parent, wt1], vec!["parent"], &[]);
        let mut window = WindowState::default();
        window.hidden_project_ids.insert("wt1".to_string());
        let visible = compute_visible_projects(&data, None, false, false, false, &window, DEFAULT_SPACE_ID);
        let ids: Vec<&str> = visible.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["parent"]);
    }

    #[test]
    fn folder_filter_sourced_from_window_state() {
        // Same fixture as folder_filter_hides_top_level but routed via
        // WindowState.folder_filter instead of the prior loose argument —
        // verifies the new signature reads filter from the window.
        let mut data = make_data(
            vec![make_project("p1"), make_project("p2"), make_project("p3")],
            vec!["f1", "p3"],
            &[],
        );
        data.folders.push(FolderData {
            space_id: okena_core::spaces::default_space_id(),
            id: "f1".to_string(),
            name: "Folder".to_string(),
            project_ids: vec!["p1".to_string(), "p2".to_string()],
            folder_color: FolderColor::default(),
        });
        let window = WindowState {
            folder_filter: Some("f1".to_string()),
            ..Default::default()
        };
        let visible = compute_visible_projects(&data, None, false, false, false, &window, DEFAULT_SPACE_ID);
        let ids: Vec<&str> = visible.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["p1", "p2"]);
    }

    #[test]
    fn focus_override_pierces_folder_filter_for_top_level_project() {
        // Filter pins f1 (p1, p2). A top-level project p3 outside the folder
        // is focused. Focus override must still surface p3 even though the
        // active filter hides every top-level project, and focus semantics
        // mean ONLY the focused project shows. This filter+focus interaction
        // is called out in the PRD and was not covered by any other test.
        let mut data = make_data(
            vec![make_project("p1"), make_project("p2"), make_project("p3")],
            vec!["f1", "p3"],
            &[],
        );
        data.folders.push(FolderData {
            space_id: okena_core::spaces::default_space_id(),
            id: "f1".to_string(),
            name: "Folder".to_string(),
            project_ids: vec!["p1".to_string(), "p2".to_string()],
            folder_color: FolderColor::default(),
        });
        let window = WindowState {
            folder_filter: Some("f1".to_string()),
            ..WindowState::default()
        };
        let focused = "p3".to_string();
        let visible = compute_visible_projects(&data, Some(&focused), false, false, false, &window, DEFAULT_SPACE_ID);
        let ids: Vec<&str> = visible.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["p3"]);
    }

    #[test]
    fn focus_override_surfaces_project_from_non_matching_folder_under_filter() {
        // Two folders; filter pins f1, but the focused project lives in f2.
        // The non-matching-folder branch must let the focused project through
        // (the focused.is_some() path inside a skipped folder), and nothing
        // from f1 leaks because focus shows only the focused project.
        let mut data = make_data(
            vec![make_project("a1"), make_project("b1")],
            vec!["f1", "f2"],
            &[],
        );
        data.folders.push(FolderData {
            space_id: okena_core::spaces::default_space_id(),
            id: "f1".to_string(),
            name: "F1".to_string(),
            project_ids: vec!["a1".to_string()],
            folder_color: FolderColor::default(),
        });
        data.folders.push(FolderData {
            space_id: okena_core::spaces::default_space_id(),
            id: "f2".to_string(),
            name: "F2".to_string(),
            project_ids: vec!["b1".to_string()],
            folder_color: FolderColor::default(),
        });
        let window = WindowState {
            folder_filter: Some("f1".to_string()),
            ..WindowState::default()
        };
        let focused = "b1".to_string();
        let visible = compute_visible_projects(&data, Some(&focused), false, false, false, &window, DEFAULT_SPACE_ID);
        let ids: Vec<&str> = visible.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids, vec!["b1"]);
    }

    // ---- spaces (QBL-430) ----

    fn in_space(id: &str, space: &str) -> ProjectData {
        let mut p = make_project(id);
        p.space_id = space.to_string();
        p
    }

    #[test]
    fn only_the_active_spaces_projects_are_shown() {
        let mut data = WorkspaceData::empty();
        data.projects.push(in_space("p1", DEFAULT_SPACE_ID));
        data.projects.push(in_space("p2", "client-a"));
        data.project_order = vec!["p1".into(), "p2".into()];

        let here = compute_visible_projects(&data, None, false, false, false, &WindowState::default(), DEFAULT_SPACE_ID);
        assert_eq!(here.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["p1"]);

        let there = compute_visible_projects(&data, None, false, false, false, &WindowState::default(), "client-a");
        assert_eq!(there.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["p2"]);
    }

    #[test]
    fn a_space_with_nothing_in_it_shows_nothing() {
        let mut data = WorkspaceData::empty();
        data.projects.push(in_space("p1", DEFAULT_SPACE_ID));
        data.project_order = vec!["p1".into()];
        let visible =
            compute_visible_projects(&data, None, false, false, false, &WindowState::default(), "client-a");
        assert!(visible.is_empty());
    }

    #[test]
    fn the_agents_overview_is_the_active_spaces_agents_only() {
        let mut data = WorkspaceData::empty();
        let mut mine = in_space("a1", "client-a");
        mine.task_ref = Some(okena_core::tasks::TaskRef {
            id: okena_core::tasks::TaskId {
                provider: "linear".into(),
                external_id: "t1".into(),
            },
            display_key: "QBL-1".into(),
            title: "t".into(),
            url: String::new(),
            parent_id: None,
            parent_key: None,
        });
        let mut theirs = mine.clone();
        theirs.id = "a2".into();
        theirs.space_id = DEFAULT_SPACE_ID.to_string();
        data.projects.push(mine);
        data.projects.push(theirs);
        data.project_order = vec!["a1".into(), "a2".into()];

        let window = WindowState {
            agents_overview: true,
            ..Default::default()
        };
        let visible = compute_visible_projects(&data, None, false, false, false, &window, "client-a");
        assert_eq!(visible.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(), ["a1"]);
    }

    #[test]
    fn a_folder_from_another_space_contributes_nothing() {
        let mut data = WorkspaceData::empty();
        data.projects.push(in_space("p1", "client-a"));
        data.folders.push(FolderData {
            id: "f1".into(),
            name: "Theirs".into(),
            project_ids: vec!["p1".into()],
            folder_color: FolderColor::default(),
            space_id: "client-a".into(),
        });
        data.project_order = vec!["f1".into()];
        let visible = compute_visible_projects(&data, None, false, false, false, &WindowState::default(), DEFAULT_SPACE_ID);
        assert!(visible.is_empty());
    }

    #[test]
    fn a_focused_project_in_another_space_does_not_leak_through() {
        // Focus is a window-level override; a space is not something a window
        // can reach past.
        let mut data = WorkspaceData::empty();
        data.projects.push(in_space("p1", "client-a"));
        data.project_order = vec!["p1".into()];
        let focused = "p1".to_string();
        let visible = compute_visible_projects(&data, Some(&focused), false, false, false, &WindowState::default(), DEFAULT_SPACE_ID);
        assert!(visible.is_empty());
    }

    #[test]
    fn a_worktree_is_shown_beside_its_parent_within_the_space() {
        let mut data = WorkspaceData::empty();
        let mut parent = in_space("p1", "client-a");
        parent.worktree_ids = vec!["w1".into()];
        let mut wt = in_space("w1", "client-a");
        wt.worktree_info = Some(WorktreeMetadata {
            custom_name: false,
            parent_project_id: "p1".into(),
            color_override: None,
            main_repo_path: String::new(),
            worktree_path: "/tmp/w1".into(),
            branch_name: String::new(),
        });
        data.projects.push(parent);
        data.projects.push(wt);
        // The parent alone goes in `project_order`; the worktree reaches the
        // list through `worktree_ids`, as it does everywhere else.
        data.project_order = vec!["p1".into()];

        let visible =
            compute_visible_projects(&data, None, false, false, false, &WindowState::default(), "client-a");
        assert_eq!(
            visible.iter().map(|p| p.id.as_str()).collect::<Vec<_>>(),
            ["p1", "w1"]
        );
        assert!(
            compute_visible_projects(&data, None, false, false, false, &WindowState::default(), DEFAULT_SPACE_ID)
                .is_empty()
        );
    }
}
