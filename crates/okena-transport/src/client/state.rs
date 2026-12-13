use okena_core::api::{ApiLayoutNode, StateResponse};
use std::collections::HashSet;

/// Represents the differences between two remote state snapshots.
pub struct StateDiff {
    /// Terminal IDs that appeared in the new state but not the old
    pub added_terminals: Vec<String>,
    /// Terminal IDs that were in the old state but not the new
    pub removed_terminals: Vec<String>,
    /// Project IDs whose layouts changed between old and new states
    pub changed_projects: Vec<String>,
}

/// Compute the diff between two StateResponse snapshots.
///
/// Used when a `state_changed` WebSocket event arrives: the client re-fetches
/// `/v1/state` and diffs against the cached snapshot to determine which
/// terminals need to be subscribed/unsubscribed and which projects changed.
pub fn diff_states(old: &StateResponse, new: &StateResponse) -> StateDiff {
    let old_terminals = collect_all_terminal_ids(old);
    let new_terminals = collect_all_terminal_ids(new);

    let added_terminals: Vec<String> = new_terminals.difference(&old_terminals).cloned().collect();

    let removed_terminals: Vec<String> =
        old_terminals.difference(&new_terminals).cloned().collect();

    // Detect projects with layout changes by comparing serialized layouts
    let mut changed_projects = Vec::new();
    let old_projects: std::collections::HashMap<&str, _> =
        old.projects.iter().map(|p| (p.id.as_str(), p)).collect();

    for new_proj in &new.projects {
        let changed = match old_projects.get(new_proj.id.as_str()) {
            Some(old_proj) => {
                // Compare layouts by serialization (simple but correct)
                let old_layout = serde_json::to_string(&old_proj.layout).unwrap_or_default();
                let new_layout = serde_json::to_string(&new_proj.layout).unwrap_or_default();
                old_layout != new_layout
            }
            None => true, // entirely new project
        };
        if changed {
            changed_projects.push(new_proj.id.clone());
        }
    }

    StateDiff {
        added_terminals,
        removed_terminals,
        changed_projects,
    }
}

/// Collect all terminal IDs from all projects in a StateResponse (as a HashSet).
pub fn collect_all_terminal_ids(state: &StateResponse) -> HashSet<String> {
    let mut ids = HashSet::new();
    for project in &state.projects {
        if let Some(ref layout) = project.layout {
            ids.extend(collect_layout_terminal_ids(layout));
        }
        // Hook and service PTYs live outside the layout tree but are real daemon
        // terminals: unsubscribed they never stream, and omitted here a reconnect
        // prunes them from the registry under a live pane.
        for hook in &project.hook_terminals {
            ids.insert(hook.terminal_id.clone());
        }
        for service in &project.services {
            if let Some(ref terminal_id) = service.terminal_id {
                ids.insert(terminal_id.clone());
            }
        }
    }
    ids
}

/// Collect all terminal IDs from a StateResponse (as a Vec), first occurrence
/// first. Deduplicated: the same PTY may be reachable through more than one
/// projection, and a repeated id would double-subscribe it.
pub fn collect_state_terminal_ids(state: &StateResponse) -> Vec<String> {
    let mut ids = Vec::new();
    for project in &state.projects {
        if let Some(ref layout) = project.layout {
            collect_layout_terminal_ids_into(layout, &mut ids);
        }
        // See `collect_all_terminal_ids`: hook- and service-terminal PTYs must
        // be subscribed and retained too.
        for hook in &project.hook_terminals {
            ids.push(hook.terminal_id.clone());
        }
        for service in &project.services {
            if let Some(ref terminal_id) = service.terminal_id {
                ids.push(terminal_id.clone());
            }
        }
    }
    let mut seen = HashSet::new();
    ids.retain(|id| seen.insert(id.clone()));
    ids
}

/// Collect terminal IDs from a single layout tree in render order.
pub fn collect_layout_terminal_ids(node: &ApiLayoutNode) -> Vec<String> {
    let mut ids = Vec::new();
    collect_layout_terminal_ids_into(node, &mut ids);
    ids
}

fn collect_layout_terminal_ids_into(node: &ApiLayoutNode, ids: &mut Vec<String>) {
    match node {
        ApiLayoutNode::Terminal { terminal_id, .. } => {
            if let Some(id) = terminal_id {
                ids.push(id.clone());
            }
        }
        ApiLayoutNode::Split { children, .. } | ApiLayoutNode::Tabs { children, .. } => {
            for child in children {
                collect_layout_terminal_ids_into(child, ids);
            }
        }
    }
}

/// Collect terminal sizes from all projects in a StateResponse.
///
/// Returns a map of terminal_id → (cols, rows) for terminals that have
/// size information in the layout tree.
pub fn collect_terminal_sizes(
    state: &StateResponse,
) -> std::collections::HashMap<String, (u16, u16)> {
    let mut sizes = std::collections::HashMap::new();
    for project in &state.projects {
        if let Some(ref layout) = project.layout {
            collect_layout_terminal_sizes(layout, &mut sizes);
        }
    }
    sizes
}

fn collect_layout_terminal_sizes(
    node: &ApiLayoutNode,
    sizes: &mut std::collections::HashMap<String, (u16, u16)>,
) {
    match node {
        ApiLayoutNode::Terminal {
            terminal_id,
            cols,
            rows,
            ..
        } => {
            if let (Some(id), Some(c), Some(r)) = (terminal_id, cols, rows) {
                sizes.insert(id.clone(), (*c, *r));
            }
        }
        ApiLayoutNode::Split { children, .. } | ApiLayoutNode::Tabs { children, .. } => {
            for child in children {
                collect_layout_terminal_sizes(child, sizes);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use okena_core::api::{ApiLayoutNode, ApiProject, StateResponse};
    use okena_core::theme::FolderColor;
    use okena_core::types::SplitDirection;

    fn make_state(projects: Vec<ApiProject>) -> StateResponse {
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
            project_order: vec![],
            folders: vec![],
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

    fn make_project(id: &str, terminal_ids: Vec<&str>) -> ApiProject {
        let layout = if terminal_ids.is_empty() {
            None
        } else if terminal_ids.len() == 1 {
            Some(ApiLayoutNode::Terminal {
                start_page: None,
                terminal_id: Some(terminal_ids[0].to_string()),
                minimized: false,
                detached: false,
                shell_type: Default::default(),
                cols: None,
                rows: None,
                agent: false,
            })
        } else {
            Some(ApiLayoutNode::Split {
                direction: SplitDirection::Horizontal,
                sizes: vec![50.0; terminal_ids.len()],
                children: terminal_ids
                    .iter()
                    .map(|tid| ApiLayoutNode::Terminal {
                        start_page: None,
                        terminal_id: Some(tid.to_string()),
                        minimized: false,
                        detached: false,
                        shell_type: Default::default(),
                        cols: None,
                        rows: None,
                        agent: false,
                    })
                    .collect(),
            })
        };
        ApiProject {
            space_id: okena_core::spaces::default_space_id(),
            id: id.to_string(),
            name: id.to_string(),
            path: "/tmp".to_string(),
            show_in_overview: true,
            layout,
            terminal_names: Default::default(),
            status: None,
            terminal_agent_status: Default::default(),
            git_status: None,
            folder_color: Default::default(),
            services: vec![],
            worktree_info: None,
            worktree_ids: vec![],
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

    fn hook_entry(terminal_id: &str) -> okena_core::api::ApiHookTerminalEntry {
        okena_core::api::ApiHookTerminalEntry {
            terminal_id: terminal_id.to_string(),
            label: "on_worktree_create".to_string(),
            status: okena_core::api::ApiHookTerminalStatus::Running,
            hook_type: "on_worktree_create".to_string(),
            command: "echo hi".to_string(),
            cwd: "/tmp".to_string(),
            finished_at: None,
        }
    }

    #[test]
    fn diff_states_detects_added_terminals() {
        let old = make_state(vec![make_project("p1", vec!["t1"])]);
        let new = make_state(vec![make_project("p1", vec!["t1", "t2"])]);
        let diff = diff_states(&old, &new);
        assert_eq!(diff.added_terminals, vec!["t2"]);
        assert!(diff.removed_terminals.is_empty());
    }

    #[test]
    fn diff_states_detects_removed_terminals() {
        let old = make_state(vec![make_project("p1", vec!["t1", "t2"])]);
        let new = make_state(vec![make_project("p1", vec!["t1"])]);
        let diff = diff_states(&old, &new);
        assert!(diff.added_terminals.is_empty());
        assert_eq!(diff.removed_terminals, vec!["t2"]);
    }

    /// Hook terminals live outside the layout tree; the client must still
    /// subscribe to them or their PTY output never streams (the pane renders a
    /// live-but-empty terminal — e.g. an on_worktree_create hook).
    #[test]
    fn collectors_include_hook_terminal_ids() {
        let mut proj = make_project("p1", vec!["t1"]);
        proj.hook_terminals.push(hook_entry("hook-1"));
        let state = make_state(vec![proj]);

        assert!(
            collect_state_terminal_ids(&state).contains(&"hook-1".to_string()),
            "initial-subscribe seed must include hook terminal ids"
        );
        assert!(
            collect_all_terminal_ids(&state).contains("hook-1"),
            "diff base must include hook terminal ids"
        );

        // A newly-appearing hook terminal must show up in diff.added_terminals so
        // the client sends a Subscribe for it.
        let before = make_state(vec![make_project("p1", vec!["t1"])]);
        let diff = diff_states(&before, &state);
        assert!(
            diff.added_terminals.contains(&"hook-1".to_string()),
            "a new hook terminal must be diffed as added so it gets subscribed"
        );
    }

    fn service(name: &str, terminal_id: Option<&str>) -> okena_core::api::ApiServiceInfo {
        okena_core::api::ApiServiceInfo {
            name: name.to_string(),
            status: "running".to_string(),
            terminal_id: terminal_id.map(str::to_string),
            ports: Vec::new(),
            exit_code: None,
            kind: "okena".to_string(),
            is_extra: false,
        }
    }

    /// Service PTYs live outside the layout tree. Omitted from the collectors,
    /// `remove_terminals_except` prunes a service pane's registry entry on the
    /// next reconnect while the panel still holds its `Arc<Terminal>`.
    #[test]
    fn collectors_include_service_terminal_ids() {
        let mut proj = make_project("p1", vec!["t1"]);
        proj.services.push(service("api", Some("svc-1")));
        let state = make_state(vec![proj]);

        assert!(
            collect_state_terminal_ids(&state).contains(&"svc-1".to_string()),
            "initial-subscribe seed must include service terminal ids"
        );
        assert!(
            collect_all_terminal_ids(&state).contains("svc-1"),
            "reconnect retention set must include service terminal ids"
        );

        let before = make_state(vec![make_project("p1", vec!["t1"])]);
        let diff = diff_states(&before, &state);
        assert!(
            diff.added_terminals.contains(&"svc-1".to_string()),
            "a service that just started must be diffed as added so it gets subscribed"
        );

        let after = diff_states(&state, &before);
        assert!(
            after.removed_terminals.contains(&"svc-1".to_string()),
            "a stopped service must be diffed as removed so its stream is released"
        );
    }

    /// A stopped service reports no PTY; nothing to subscribe or retain for it.
    #[test]
    fn collectors_skip_services_without_a_terminal() {
        let mut proj = make_project("p1", vec!["t1"]);
        proj.services.push(service("api", None));
        let state = make_state(vec![proj]);

        assert_eq!(collect_state_terminal_ids(&state), vec!["t1"]);
        assert_eq!(collect_all_terminal_ids(&state).len(), 1);
    }

    /// The same PTY can be reachable through two projections (a service whose
    /// terminal is also placed in the pane grid). Subscribing it twice would
    /// open a second stream for one terminal.
    #[test]
    fn collect_state_terminal_ids_deduplicates_across_projections() {
        let mut proj = make_project("p1", vec!["t1", "t2"]);
        proj.services.push(service("api", Some("t2")));
        proj.hook_terminals.push(hook_entry("t1"));
        let state = make_state(vec![proj]);

        assert_eq!(
            collect_state_terminal_ids(&state),
            vec!["t1", "t2"],
            "each terminal is seeded once, in first-seen order"
        );
    }

    #[test]
    fn diff_states_detects_changed_projects() {
        let old = make_state(vec![make_project("p1", vec!["t1"])]);
        let new = make_state(vec![make_project("p1", vec!["t1", "t2"])]);
        let diff = diff_states(&old, &new);
        assert_eq!(diff.changed_projects, vec!["p1"]);
    }

    #[test]
    fn diff_states_empty_to_empty() {
        let old = make_state(vec![]);
        let new = make_state(vec![]);
        let diff = diff_states(&old, &new);
        assert!(diff.added_terminals.is_empty());
        assert!(diff.removed_terminals.is_empty());
        assert!(diff.changed_projects.is_empty());
    }

    #[test]
    fn collect_layout_terminal_ids_preserves_layout_order_and_skips_empty_ids() {
        let layout = ApiLayoutNode::Tabs {
            active_tab: 0,
            children: vec![
                ApiLayoutNode::Terminal {
                    start_page: None,
                    terminal_id: Some("t1".to_string()),
                    minimized: false,
                    detached: false,
                    shell_type: Default::default(),
                    cols: None,
                    rows: None,
                    agent: false,
                },
                ApiLayoutNode::Terminal {
                    start_page: None,
                    terminal_id: None,
                    minimized: false,
                    detached: false,
                    shell_type: Default::default(),
                    cols: None,
                    rows: None,
                    agent: false,
                },
                ApiLayoutNode::Split {
                    direction: SplitDirection::Vertical,
                    sizes: vec![50.0, 50.0],
                    children: vec![
                        ApiLayoutNode::Terminal {
                            start_page: None,
                            terminal_id: Some("t2".to_string()),
                            minimized: false,
                            detached: false,
                            shell_type: Default::default(),
                            cols: None,
                            rows: None,
                            agent: false,
                        },
                        ApiLayoutNode::Terminal {
                            start_page: None,
                            terminal_id: Some("t3".to_string()),
                            minimized: false,
                            detached: false,
                            shell_type: Default::default(),
                            cols: None,
                            rows: None,
                            agent: false,
                        },
                    ],
                },
            ],
        };

        assert_eq!(collect_layout_terminal_ids(&layout), vec!["t1", "t2", "t3"]);
    }

    #[test]
    fn collect_terminal_sizes_extracts_from_layout() {
        let state = make_state(vec![ApiProject {
            space_id: okena_core::spaces::default_space_id(),
            id: "p1".into(),
            name: "p1".into(),
            path: "/tmp".into(),
            show_in_overview: true,
            layout: Some(ApiLayoutNode::Split {
                direction: SplitDirection::Horizontal,
                sizes: vec![50.0, 50.0],
                children: vec![
                    ApiLayoutNode::Terminal {
                        start_page: None,
                        terminal_id: Some("t1".into()),
                        minimized: false,
                        detached: false,
                        shell_type: Default::default(),
                        cols: Some(120),
                        rows: Some(40),
                        agent: false,
                    },
                    ApiLayoutNode::Terminal {
                        start_page: None,
                        terminal_id: Some("t2".into()),
                        minimized: false,
                        detached: false,
                        shell_type: Default::default(),
                        cols: None,
                        rows: None,
                        agent: false,
                    },
                ],
            }),
            terminal_names: Default::default(),
            status: None,
            terminal_agent_status: Default::default(),
            git_status: None,
            folder_color: FolderColor::default(),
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
        }]);
        let sizes = collect_terminal_sizes(&state);
        assert_eq!(sizes.get("t1"), Some(&(120, 40)));
        assert_eq!(sizes.get("t2"), None);
    }
}
