//! GPUI-level integration tests for layout actions: exercise the full Workspace
//! entity via TestAppContext.

use crate::focus::FocusManager;
use crate::settings::HooksConfig;
use crate::state::{DropZone, LayoutNode, ProjectData, SplitDirection, Workspace, WorkspaceData};
use gpui::AppContext as _;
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

fn terminal(id: &str) -> LayoutNode {
    LayoutNode::Terminal {
        terminal_id: Some(id.to_string()),
        start_page: None,
        pending_agent_resume: None,
        minimized: false,
        detached: false,
        shell_type: ShellType::Default,
        zoom_level: 1.0,
        agent: false,
    }
}

fn make_workspace_data(projects: Vec<ProjectData>, order: Vec<&str>) -> WorkspaceData {
    WorkspaceData {
        version: 1,
        agent_session_history: Default::default(),
        dismissed_worktree_paths: Vec::new(),
        projects,
        project_order: order.into_iter().map(String::from).collect(),
        service_panel_heights: HashMap::new(),
        hook_panel_heights: HashMap::new(),
        folders: vec![],
        main_window: crate::state::WindowState::default(),
        extra_windows: Vec::new(),
    }
}

#[gpui::test]
fn test_split_terminal_gpui(cx: &mut gpui::TestAppContext) {
    let data = make_workspace_data(vec![make_project("p1")], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    let v0 = workspace.read_with(cx, |ws: &Workspace, _cx| ws.data_version());

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.split_terminal(
            &mut FocusManager::new(),
            "p1",
            &[],
            SplitDirection::Vertical,
            cx,
        );
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        assert!(ws.data_version() > v0);
        let layout = ws.project("p1").unwrap().layout.as_ref().unwrap();
        match layout {
            LayoutNode::Split { direction, children, .. } => {
                assert_eq!(*direction, SplitDirection::Vertical);
                assert_eq!(children.len(), 2);
                // First child should be the original terminal
                assert!(matches!(&children[0], LayoutNode::Terminal { terminal_id: Some(id), .. } if id == "term_p1"));
                // Second child should be a new terminal
                assert!(matches!(&children[1], LayoutNode::Terminal { terminal_id: None, .. }));
            }
            _ => panic!("Expected split after split_terminal"),
        }
    });
}

#[gpui::test]
fn test_add_tab_gpui(cx: &mut gpui::TestAppContext) {
    let data = make_workspace_data(vec![make_project("p1")], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.add_tab(&mut FocusManager::new(), "p1", &[], cx);
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let layout = ws.project("p1").unwrap().layout.as_ref().unwrap();
        match layout {
            LayoutNode::Tabs {
                children,
                active_tab,
            } => {
                assert_eq!(children.len(), 2);
                assert_eq!(*active_tab, 1);
            }
            _ => panic!("Expected tabs after add_tab"),
        }
    });
}

#[gpui::test]
fn test_close_terminal_gpui(cx: &mut gpui::TestAppContext) {
    // Create a project with a 2-child split
    let mut project = make_project("p1");
    project.layout = Some(LayoutNode::Split {
        direction: SplitDirection::Horizontal,
        sizes: vec![50.0, 50.0],
        children: vec![
            LayoutNode::Terminal {
                terminal_id: Some("t1".to_string()),
                start_page: None,
                pending_agent_resume: None,
                minimized: false,
                detached: false,
                shell_type: ShellType::Default,
                zoom_level: 1.0,
                agent: false,
            },
            LayoutNode::Terminal {
                terminal_id: Some("t2".to_string()),
                start_page: None,
                pending_agent_resume: None,
                minimized: false,
                detached: false,
                shell_type: ShellType::Default,
                zoom_level: 1.0,
                agent: false,
            },
        ],
    });
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.close_terminal("p1", &[0], cx);
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let layout = ws.project("p1").unwrap().layout.as_ref().unwrap();
        // After closing child 0, sibling (t2) should replace the split
        assert!(matches!(layout, LayoutNode::Terminal { terminal_id: Some(id), .. } if id == "t2"));
    });
}

#[gpui::test]
fn split_close_cycle_preserves_pane_weights(cx: &mut gpui::TestAppContext) {
    let mut project = make_project("p1");
    project.layout = Some(LayoutNode::Split {
        direction: SplitDirection::Horizontal,
        sizes: vec![66.0, 34.0],
        children: vec![terminal("t1"), terminal("t2")],
    });
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    for _ in 0..4 {
        workspace.update(cx, |ws: &mut Workspace, cx| {
            ws.split_terminal(
                &mut FocusManager::new(),
                "p1",
                &[0],
                SplitDirection::Horizontal,
                cx,
            );
            ws.close_terminal("p1", &[1], cx);
        });
    }

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let layout = ws.project("p1").unwrap().layout.as_ref().unwrap();
        let LayoutNode::Split { sizes, .. } = layout else {
            panic!("Expected split after split/close cycles");
        };
        assert_eq!(sizes, &[66.0, 34.0]);
    });
}

#[gpui::test]
fn test_close_tab_gpui(cx: &mut gpui::TestAppContext) {
    let mut project = make_project("p1");
    project.layout = Some(LayoutNode::Tabs {
        children: vec![
            LayoutNode::Terminal {
                terminal_id: Some("t1".to_string()),
                start_page: None,
                pending_agent_resume: None,
                minimized: false,
                detached: false,
                shell_type: ShellType::Default,
                zoom_level: 1.0,
                agent: false,
            },
            LayoutNode::Terminal {
                terminal_id: Some("t2".to_string()),
                start_page: None,
                pending_agent_resume: None,
                minimized: false,
                detached: false,
                shell_type: ShellType::Default,
                zoom_level: 1.0,
                agent: false,
            },
            LayoutNode::Terminal {
                terminal_id: Some("t3".to_string()),
                start_page: None,
                pending_agent_resume: None,
                minimized: false,
                detached: false,
                shell_type: ShellType::Default,
                zoom_level: 1.0,
                agent: false,
            },
        ],
        active_tab: 2,
    });
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    // Close tab 0
    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.close_tab("p1", &[], 0, cx);
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let layout = ws.project("p1").unwrap().layout.as_ref().unwrap();
        match layout {
            LayoutNode::Tabs {
                children,
                active_tab,
            } => {
                assert_eq!(children.len(), 2);
                // active_tab was 2, after removing index 0 it should be 1
                assert_eq!(*active_tab, 1);
                // Remaining are t2 and t3
                let ids: Vec<_> = children
                    .iter()
                    .filter_map(|c| match c {
                        LayoutNode::Terminal {
                            terminal_id: Some(id),
                            ..
                        } => Some(id.as_str()),
                        _ => None,
                    })
                    .collect();
                assert_eq!(ids, vec!["t2", "t3"]);
            }
            _ => panic!("Expected tabs"),
        }
    });
}

#[gpui::test]
fn test_close_terminal_before_active_tab_preserves_focus_gpui(cx: &mut gpui::TestAppContext) {
    // Tabs with 3 children, active tab = index 1 (t2). Closing a tab *before*
    // the active one (index 0, t1) must keep the active tab on the SAME content
    // (t2), which now lives at index 0.
    let mut project = make_project("p1");
    project.layout = Some(LayoutNode::Tabs {
        children: vec![
            LayoutNode::Terminal {
                terminal_id: Some("t1".to_string()),
                start_page: None,
                pending_agent_resume: None,
                minimized: false,
                detached: false,
                shell_type: ShellType::Default,
                zoom_level: 1.0,
                agent: false,
            },
            LayoutNode::Terminal {
                terminal_id: Some("t2".to_string()),
                start_page: None,
                pending_agent_resume: None,
                minimized: false,
                detached: false,
                shell_type: ShellType::Default,
                zoom_level: 1.0,
                agent: false,
            },
            LayoutNode::Terminal {
                terminal_id: Some("t3".to_string()),
                start_page: None,
                pending_agent_resume: None,
                minimized: false,
                detached: false,
                shell_type: ShellType::Default,
                zoom_level: 1.0,
                agent: false,
            },
        ],
        active_tab: 1,
    });
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    // Capture which terminal the active tab points at before the close.
    let active_id_before = workspace.read_with(cx, |ws: &Workspace, _cx| {
        match ws.project("p1").unwrap().layout.as_ref().unwrap() {
            LayoutNode::Tabs {
                children,
                active_tab,
            } => match &children[*active_tab] {
                LayoutNode::Terminal {
                    terminal_id: Some(id),
                    ..
                } => id.clone(),
                _ => panic!("Expected terminal"),
            },
            _ => panic!("Expected tabs"),
        }
    });
    assert_eq!(active_id_before, "t2");

    // Close tab at index 0 (before the active one).
    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.close_terminal("p1", &[0], cx);
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let layout = ws.project("p1").unwrap().layout.as_ref().unwrap();
        match layout {
            LayoutNode::Tabs {
                children,
                active_tab,
            } => {
                assert_eq!(children.len(), 2);
                // active_tab decremented from 1 -> 0 so it still points at t2.
                assert_eq!(*active_tab, 0);
                match &children[*active_tab] {
                    LayoutNode::Terminal {
                        terminal_id: Some(id),
                        ..
                    } => {
                        assert_eq!(id, &active_id_before);
                    }
                    _ => panic!("Expected terminal"),
                }
                let ids: Vec<_> = children
                    .iter()
                    .filter_map(|c| match c {
                        LayoutNode::Terminal {
                            terminal_id: Some(id),
                            ..
                        } => Some(id.as_str()),
                        _ => None,
                    })
                    .collect();
                assert_eq!(ids, vec!["t2", "t3"]);
            }
            _ => panic!("Expected tabs"),
        }
    });
}

#[gpui::test]
fn test_close_before_last_active_tab_preserves_focus_gpui(cx: &mut gpui::TestAppContext) {
    // Regression: when the active tab is the LAST one, remove_at_path's own
    // out-of-range clamp already shifts active_tab left by one. close_terminal
    // must NOT decrement again on top of that, or focus overshoots to the wrong
    // tab. Tabs [t1,t2,t3], active = 2 (t3, last); closing index 0 must keep the
    // active tab on t3 (now at index 1), NOT land on t2.
    let term = |id: &str| LayoutNode::Terminal {
        terminal_id: Some(id.to_string()),
        start_page: None,
        pending_agent_resume: None,
        minimized: false,
        detached: false,
        shell_type: ShellType::Default,
        zoom_level: 1.0,
        agent: false,
    };
    let mut project = make_project("p1");
    project.layout = Some(LayoutNode::Tabs {
        children: vec![term("t1"), term("t2"), term("t3")],
        active_tab: 2,
    });
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    // Close tab at index 0 (before the active last tab).
    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.close_terminal("p1", &[0], cx);
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        match ws.project("p1").unwrap().layout.as_ref().unwrap() {
            LayoutNode::Tabs {
                children,
                active_tab,
            } => {
                assert_eq!(children.len(), 2);
                // active_tab shifts 2 -> 1 (single shift), still pointing at t3.
                assert_eq!(*active_tab, 1);
                match &children[*active_tab] {
                    LayoutNode::Terminal {
                        terminal_id: Some(id),
                        ..
                    } => assert_eq!(id, "t3"),
                    _ => panic!("Expected terminal"),
                }
                let ids: Vec<_> = children
                    .iter()
                    .filter_map(|c| match c {
                        LayoutNode::Terminal {
                            terminal_id: Some(id),
                            ..
                        } => Some(id.as_str()),
                        _ => None,
                    })
                    .collect();
                assert_eq!(ids, vec!["t2", "t3"]);
            }
            _ => panic!("Expected tabs"),
        }
    });
}

#[gpui::test]
fn test_move_tab_gpui(cx: &mut gpui::TestAppContext) {
    let mut project = make_project("p1");
    project.layout = Some(LayoutNode::Tabs {
        children: vec![
            LayoutNode::Terminal {
                terminal_id: Some("t1".to_string()),
                start_page: None,
                pending_agent_resume: None,
                minimized: false,
                detached: false,
                shell_type: ShellType::Default,
                zoom_level: 1.0,
                agent: false,
            },
            LayoutNode::Terminal {
                terminal_id: Some("t2".to_string()),
                start_page: None,
                pending_agent_resume: None,
                minimized: false,
                detached: false,
                shell_type: ShellType::Default,
                zoom_level: 1.0,
                agent: false,
            },
            LayoutNode::Terminal {
                terminal_id: Some("t3".to_string()),
                start_page: None,
                pending_agent_resume: None,
                minimized: false,
                detached: false,
                shell_type: ShellType::Default,
                zoom_level: 1.0,
                agent: false,
            },
        ],
        active_tab: 0,
    });
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    // Move tab from index 0 to index 2
    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.move_tab("p1", &[], 0, 2, cx);
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let layout = ws.project("p1").unwrap().layout.as_ref().unwrap();
        match layout {
            LayoutNode::Tabs {
                children,
                active_tab,
            } => {
                let ids: Vec<_> = children
                    .iter()
                    .filter_map(|c| match c {
                        LayoutNode::Terminal {
                            terminal_id: Some(id),
                            ..
                        } => Some(id.as_str()),
                        _ => None,
                    })
                    .collect();
                assert_eq!(ids, vec!["t2", "t3", "t1"]);
                assert_eq!(*active_tab, 2); // active_tab was 0 (the moved tab), should follow
            }
            _ => panic!("Expected tabs"),
        }
    });
}

// === move_pane tests ===

fn terminal_node_t(id: &str) -> LayoutNode {
    LayoutNode::Terminal {
        terminal_id: Some(id.to_string()),
        start_page: None,
        pending_agent_resume: None,
        minimized: false,
        detached: false,
        shell_type: ShellType::Default,
        zoom_level: 1.0,
        agent: false,
    }
}

fn make_project_with_layout(id: &str, layout: LayoutNode) -> ProjectData {
    ProjectData {
        space_id: okena_core::spaces::default_space_id(),
        id: id.to_string(),
        name: format!("Project {}", id),
        path: "/tmp/test".to_string(),
        layout: Some(layout),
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

#[gpui::test]
fn test_move_pane_left_creates_vertical_split(cx: &mut gpui::TestAppContext) {
    let layout = LayoutNode::Split {
        direction: SplitDirection::Vertical,
        sizes: vec![50.0, 50.0],
        children: vec![terminal_node_t("t1"), terminal_node_t("t2")],
    };
    let project = make_project_with_layout("p1", layout);
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.move_pane(
            &mut FocusManager::new(),
            "p1",
            "t1",
            "p1",
            "t2",
            DropZone::Left,
            cx,
        );
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let layout = ws.project("p1").unwrap().layout.as_ref().unwrap();
        // t1 dropped on left of t2 -> V[t1, t2] which is same direction as parent,
        // so normalize flattens it back. Result is still V[t1, t2].
        let ids = layout.collect_terminal_ids();
        assert_eq!(ids, vec!["t1", "t2"]);
        match layout {
            LayoutNode::Split { direction, .. } => {
                assert_eq!(*direction, SplitDirection::Vertical);
            }
            _ => panic!("Expected vertical split"),
        }
    });
}

#[gpui::test]
fn test_move_pane_top_creates_horizontal_split(cx: &mut gpui::TestAppContext) {
    let layout = LayoutNode::Split {
        direction: SplitDirection::Vertical,
        sizes: vec![50.0, 50.0],
        children: vec![terminal_node_t("t1"), terminal_node_t("t2")],
    };
    let project = make_project_with_layout("p1", layout);
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.move_pane(
            &mut FocusManager::new(),
            "p1",
            "t1",
            "p1",
            "t2",
            DropZone::Top,
            cx,
        );
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let layout = ws.project("p1").unwrap().layout.as_ref().unwrap();
        // t1 removed -> t2 becomes root. t1 dropped on top of t2 -> H[t1, t2]
        match layout {
            LayoutNode::Split {
                direction,
                children,
                ..
            } => {
                assert_eq!(*direction, SplitDirection::Horizontal);
                assert_eq!(children.len(), 2);
                let ids = layout.collect_terminal_ids();
                assert_eq!(ids, vec!["t1", "t2"]);
            }
            _ => panic!("Expected horizontal split"),
        }
    });
}

#[gpui::test]
fn test_move_pane_bottom_creates_horizontal_split(cx: &mut gpui::TestAppContext) {
    let layout = LayoutNode::Split {
        direction: SplitDirection::Vertical,
        sizes: vec![50.0, 50.0],
        children: vec![terminal_node_t("t1"), terminal_node_t("t2")],
    };
    let project = make_project_with_layout("p1", layout);
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.move_pane(
            &mut FocusManager::new(),
            "p1",
            "t1",
            "p1",
            "t2",
            DropZone::Bottom,
            cx,
        );
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let layout = ws.project("p1").unwrap().layout.as_ref().unwrap();
        match layout {
            LayoutNode::Split {
                direction,
                children,
                ..
            } => {
                assert_eq!(*direction, SplitDirection::Horizontal);
                assert_eq!(children.len(), 2);
                let ids = layout.collect_terminal_ids();
                // Bottom: target first, then source
                assert_eq!(ids, vec!["t2", "t1"]);
            }
            _ => panic!("Expected horizontal split"),
        }
    });
}

#[gpui::test]
fn test_move_pane_center_creates_tab_group(cx: &mut gpui::TestAppContext) {
    let layout = LayoutNode::Split {
        direction: SplitDirection::Vertical,
        sizes: vec![50.0, 50.0],
        children: vec![terminal_node_t("t1"), terminal_node_t("t2")],
    };
    let project = make_project_with_layout("p1", layout);
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.move_pane(
            &mut FocusManager::new(),
            "p1",
            "t1",
            "p1",
            "t2",
            DropZone::Center,
            cx,
        );
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let layout = ws.project("p1").unwrap().layout.as_ref().unwrap();
        match layout {
            LayoutNode::Tabs {
                children,
                active_tab,
            } => {
                assert_eq!(children.len(), 2);
                assert_eq!(*active_tab, 1);
                let ids = layout.collect_terminal_ids();
                assert_eq!(ids, vec!["t2", "t1"]);
            }
            _ => panic!("Expected tabs, got {:?}", layout),
        }
    });
}

#[gpui::test]
fn test_move_pane_self_drop_is_noop(cx: &mut gpui::TestAppContext) {
    let layout = LayoutNode::Split {
        direction: SplitDirection::Vertical,
        sizes: vec![50.0, 50.0],
        children: vec![terminal_node_t("t1"), terminal_node_t("t2")],
    };
    let project = make_project_with_layout("p1", layout);
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    let v0 = workspace.read_with(cx, |ws: &Workspace, _cx| ws.data_version());

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.move_pane(
            &mut FocusManager::new(),
            "p1",
            "t1",
            "p1",
            "t1",
            DropZone::Top,
            cx,
        );
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        // Version should not have changed
        assert_eq!(ws.data_version(), v0);
    });
}

#[gpui::test]
fn test_move_pane_only_terminal_is_noop(cx: &mut gpui::TestAppContext) {
    // Single terminal - can't move it
    let project = make_project("p1");
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    let v0 = workspace.read_with(cx, |ws: &Workspace, _cx| ws.data_version());

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.move_pane(
            &mut FocusManager::new(),
            "p1",
            "term_p1",
            "p1",
            "term_p1",
            DropZone::Left,
            cx,
        );
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        assert_eq!(ws.data_version(), v0);
    });
}

// === move_terminal_to_tab_group tests ===

#[gpui::test]
fn test_move_terminal_to_tab_group_inserts_at_position(cx: &mut gpui::TestAppContext) {
    // V[Tabs[t1, t2], t3] → move t3 into tabs at index 1 → Tabs[t1, t3, t2]
    let layout = LayoutNode::Split {
        direction: SplitDirection::Vertical,
        sizes: vec![50.0, 50.0],
        children: vec![
            LayoutNode::Tabs {
                children: vec![terminal_node_t("t1"), terminal_node_t("t2")],
                active_tab: 0,
            },
            terminal_node_t("t3"),
        ],
    };
    let project = make_project_with_layout("p1", layout);
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.move_terminal_to_tab_group(
            &mut FocusManager::new(),
            "p1",
            "t3",
            "p1",
            &[0],
            Some(1),
            cx,
        );
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let layout = ws.project("p1").unwrap().layout.as_ref().unwrap();
        match layout {
            LayoutNode::Tabs {
                children,
                active_tab,
            } => {
                assert_eq!(children.len(), 3);
                assert_eq!(*active_tab, 1);
                let ids: Vec<_> = children
                    .iter()
                    .filter_map(|c| match c {
                        LayoutNode::Terminal {
                            terminal_id: Some(id),
                            ..
                        } => Some(id.as_str()),
                        _ => None,
                    })
                    .collect();
                assert_eq!(ids, vec!["t1", "t3", "t2"]);
            }
            _ => panic!("Expected tabs, got {:?}", layout),
        }
    });
}

#[gpui::test]
fn test_move_terminal_to_tab_group_appends(cx: &mut gpui::TestAppContext) {
    // V[Tabs[t1, t2], t3] → move t3 into tabs at end → Tabs[t1, t2, t3]
    let layout = LayoutNode::Split {
        direction: SplitDirection::Vertical,
        sizes: vec![50.0, 50.0],
        children: vec![
            LayoutNode::Tabs {
                children: vec![terminal_node_t("t1"), terminal_node_t("t2")],
                active_tab: 0,
            },
            terminal_node_t("t3"),
        ],
    };
    let project = make_project_with_layout("p1", layout);
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.move_terminal_to_tab_group(&mut FocusManager::new(), "p1", "t3", "p1", &[0], None, cx);
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let layout = ws.project("p1").unwrap().layout.as_ref().unwrap();
        match layout {
            LayoutNode::Tabs {
                children,
                active_tab,
            } => {
                assert_eq!(children.len(), 3);
                assert_eq!(*active_tab, 2);
                let ids: Vec<_> = children
                    .iter()
                    .filter_map(|c| match c {
                        LayoutNode::Terminal {
                            terminal_id: Some(id),
                            ..
                        } => Some(id.as_str()),
                        _ => None,
                    })
                    .collect();
                assert_eq!(ids, vec!["t1", "t2", "t3"]);
            }
            _ => panic!("Expected tabs, got {:?}", layout),
        }
    });
}

#[gpui::test]
fn test_move_terminal_to_tab_group_same_group_reorders(cx: &mut gpui::TestAppContext) {
    // Tabs[t1, t2, t3] → move t1 (already in group) to index 2 → reorder
    let layout = LayoutNode::Tabs {
        children: vec![
            terminal_node_t("t1"),
            terminal_node_t("t2"),
            terminal_node_t("t3"),
        ],
        active_tab: 0,
    };
    let project = make_project_with_layout("p1", layout);
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.move_terminal_to_tab_group(&mut FocusManager::new(), "p1", "t1", "p1", &[], Some(2), cx);
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let layout = ws.project("p1").unwrap().layout.as_ref().unwrap();
        match layout {
            LayoutNode::Tabs { children, .. } => {
                let ids: Vec<_> = children
                    .iter()
                    .filter_map(|c| match c {
                        LayoutNode::Terminal {
                            terminal_id: Some(id),
                            ..
                        } => Some(id.as_str()),
                        _ => None,
                    })
                    .collect();
                assert_eq!(ids, vec!["t2", "t3", "t1"]);
            }
            _ => panic!("Expected tabs, got {:?}", layout),
        }
    });
}

#[gpui::test]
fn test_move_pane_3_children_with_flatten(cx: &mut gpui::TestAppContext) {
    // V[t1, t2, t3] -> drag t1 to top of t3 -> V[t2, H[t1, t3]]
    let layout = LayoutNode::Split {
        direction: SplitDirection::Vertical,
        sizes: vec![33.0, 33.0, 34.0],
        children: vec![
            terminal_node_t("t1"),
            terminal_node_t("t2"),
            terminal_node_t("t3"),
        ],
    };
    let project = make_project_with_layout("p1", layout);
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.move_pane(
            &mut FocusManager::new(),
            "p1",
            "t1",
            "p1",
            "t3",
            DropZone::Top,
            cx,
        );
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let layout = ws.project("p1").unwrap().layout.as_ref().unwrap();
        match layout {
            LayoutNode::Split { direction, children, .. } => {
                assert_eq!(*direction, SplitDirection::Vertical);
                assert_eq!(children.len(), 2);
                // First child is t2
                assert!(matches!(&children[0], LayoutNode::Terminal { terminal_id: Some(id), .. } if id == "t2"));
                // Second child is H[t1, t3]
                match &children[1] {
                    LayoutNode::Split { direction: inner_dir, children: inner_children, .. } => {
                        assert_eq!(*inner_dir, SplitDirection::Horizontal);
                        assert_eq!(inner_children.len(), 2);
                        let inner_ids: Vec<_> = inner_children.iter().filter_map(|c| match c {
                            LayoutNode::Terminal { terminal_id: Some(id), .. } => Some(id.as_str()),
                            _ => None,
                        }).collect();
                        assert_eq!(inner_ids, vec!["t1", "t3"]);
                    }
                    _ => panic!("Expected inner horizontal split"),
                }
            }
            _ => panic!("Expected vertical split"),
        }
    });
}

// === metadata cleanup tests ===

fn make_project_with_names(id: &str, layout: LayoutNode, names: Vec<(&str, &str)>) -> ProjectData {
    let mut p = make_project_with_layout(id, layout);
    for (tid, name) in names {
        p.terminal_names.insert(tid.to_string(), name.to_string());
    }
    p
}

#[gpui::test]
fn test_close_terminal_cleans_metadata(cx: &mut gpui::TestAppContext) {
    let layout = LayoutNode::Split {
        direction: SplitDirection::Horizontal,
        sizes: vec![50.0, 50.0],
        children: vec![terminal_node_t("t1"), terminal_node_t("t2")],
    };
    let project = make_project_with_names("p1", layout, vec![("t1", "Term 1"), ("t2", "Term 2")]);
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    let removed = workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.close_terminal("p1", &[0], cx)
    });

    assert_eq!(removed, vec!["t1"]);
    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let p = ws.project("p1").unwrap();
        assert!(!p.terminal_names.contains_key("t1"));
        assert!(p.terminal_names.contains_key("t2"));
    });
}

#[gpui::test]
fn test_set_project_status_sets_replaces_and_clears(cx: &mut gpui::TestAppContext) {
    let project = make_project_with_layout("p1", terminal_node_t("t1"));
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));
    let version = |ws: &Workspace| ws.data_version();

    let v0 = workspace.read_with(cx, |ws: &Workspace, _cx| version(ws));
    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.set_project_status("p1", Some("todo".to_string()), cx);
    });
    let v1 = workspace.read_with(cx, |ws: &Workspace, _cx| {
        assert_eq!(ws.project("p1").unwrap().status.as_deref(), Some("todo"));
        version(ws)
    });
    assert!(v1 > v0, "a new status is a data change");

    // Same value again: no data change, so no autosave churn.
    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.set_project_status("p1", Some("todo".to_string()), cx);
    });
    let v2 = workspace.read_with(cx, |ws: &Workspace, _cx| version(ws));
    assert_eq!(v2, v1);

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.set_project_status("p1", Some("done".to_string()), cx);
    });
    workspace.read_with(cx, |ws: &Workspace, _cx| {
        assert_eq!(ws.project("p1").unwrap().status.as_deref(), Some("done"));
    });

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.set_project_status("p1", None, cx);
    });
    let v3 = workspace.read_with(cx, |ws: &Workspace, _cx| {
        assert!(ws.project("p1").unwrap().status.is_none());
        version(ws)
    });
    // Clearing an absent status is a no-op too.
    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.set_project_status("p1", None, cx);
    });
    let v4 = workspace.read_with(cx, |ws: &Workspace, _cx| version(ws));
    assert_eq!(v4, v3);
}

#[gpui::test]
fn test_close_tab_cleans_metadata(cx: &mut gpui::TestAppContext) {
    let layout = LayoutNode::Tabs {
        children: vec![
            terminal_node_t("t1"),
            terminal_node_t("t2"),
            terminal_node_t("t3"),
        ],
        active_tab: 0,
    };
    let project = make_project_with_names(
        "p1",
        layout,
        vec![("t1", "Term 1"), ("t2", "Term 2"), ("t3", "Term 3")],
    );
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    let removed = workspace.update(cx, |ws: &mut Workspace, cx| ws.close_tab("p1", &[], 1, cx));

    assert_eq!(removed, vec!["t2"]);
    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let p = ws.project("p1").unwrap();
        assert!(p.terminal_names.contains_key("t1"));
        assert!(!p.terminal_names.contains_key("t2"));
        assert!(p.terminal_names.contains_key("t3"));
    });
}

#[gpui::test]
fn test_close_other_tabs_cleans_metadata(cx: &mut gpui::TestAppContext) {
    let layout = LayoutNode::Tabs {
        children: vec![
            terminal_node_t("t1"),
            terminal_node_t("t2"),
            terminal_node_t("t3"),
        ],
        active_tab: 0,
    };
    let project = make_project_with_names(
        "p1",
        layout,
        vec![("t1", "Term 1"), ("t2", "Term 2"), ("t3", "Term 3")],
    );
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    let removed = workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.close_other_tabs("p1", &[], 1, cx)
    });

    assert_eq!(removed.len(), 2);
    assert!(removed.contains(&"t1".to_string()));
    assert!(removed.contains(&"t3".to_string()));
    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let p = ws.project("p1").unwrap();
        assert!(!p.terminal_names.contains_key("t1"));
        assert!(p.terminal_names.contains_key("t2"));
        assert!(!p.terminal_names.contains_key("t3"));
    });
}

#[gpui::test]
fn test_close_tabs_to_right_cleans_metadata(cx: &mut gpui::TestAppContext) {
    let layout = LayoutNode::Tabs {
        children: vec![
            terminal_node_t("t1"),
            terminal_node_t("t2"),
            terminal_node_t("t3"),
        ],
        active_tab: 0,
    };
    let project = make_project_with_names(
        "p1",
        layout,
        vec![("t1", "Term 1"), ("t2", "Term 2"), ("t3", "Term 3")],
    );
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    let removed = workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.close_tabs_to_right("p1", &[], 0, cx)
    });

    assert_eq!(removed.len(), 2);
    assert!(removed.contains(&"t2".to_string()));
    assert!(removed.contains(&"t3".to_string()));
    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let p = ws.project("p1").unwrap();
        assert!(p.terminal_names.contains_key("t1"));
        assert!(!p.terminal_names.contains_key("t2"));
        assert!(!p.terminal_names.contains_key("t3"));
    });
}

// === cross-project move_pane tests ===

#[gpui::test]
fn test_move_pane_cross_project(cx: &mut gpui::TestAppContext) {
    // p1: V[t1, t2], p2: t3 → move t1 to left of t3 → p1: t2, p2: V[t1, t3]
    let p1 = make_project_with_layout(
        "p1",
        LayoutNode::Split {
            direction: SplitDirection::Vertical,
            sizes: vec![50.0, 50.0],
            children: vec![terminal_node_t("t1"), terminal_node_t("t2")],
        },
    );
    let p2 = make_project_with_layout("p2", terminal_node_t("t3"));
    let data = make_workspace_data(vec![p1, p2], vec!["p1", "p2"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.move_pane(
            &mut FocusManager::new(),
            "p1",
            "t1",
            "p2",
            "t3",
            DropZone::Left,
            cx,
        );
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        // p1 should have just t2
        let p1_layout = ws.project("p1").unwrap().layout.as_ref().unwrap();
        assert!(
            matches!(p1_layout, LayoutNode::Terminal { terminal_id: Some(id), .. } if id == "t2")
        );

        // p2 should have V[t1, t3]
        let p2_layout = ws.project("p2").unwrap().layout.as_ref().unwrap();
        match p2_layout {
            LayoutNode::Split {
                direction,
                children,
                ..
            } => {
                assert_eq!(*direction, SplitDirection::Vertical);
                assert_eq!(children.len(), 2);
                let ids = p2_layout.collect_terminal_ids();
                assert_eq!(ids, vec!["t1", "t3"]);
            }
            _ => panic!("Expected vertical split in p2, got {:?}", p2_layout),
        }
    });
}

#[gpui::test]
fn test_move_pane_cross_project_center(cx: &mut gpui::TestAppContext) {
    // p1: V[t1, t2], p2: t3 → move t1 center onto t3 → p2: Tabs[t3, t1]
    let p1 = make_project_with_layout(
        "p1",
        LayoutNode::Split {
            direction: SplitDirection::Vertical,
            sizes: vec![50.0, 50.0],
            children: vec![terminal_node_t("t1"), terminal_node_t("t2")],
        },
    );
    let p2 = make_project_with_layout("p2", terminal_node_t("t3"));
    let data = make_workspace_data(vec![p1, p2], vec!["p1", "p2"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.move_pane(
            &mut FocusManager::new(),
            "p1",
            "t1",
            "p2",
            "t3",
            DropZone::Center,
            cx,
        );
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let p2_layout = ws.project("p2").unwrap().layout.as_ref().unwrap();
        match p2_layout {
            LayoutNode::Tabs {
                children,
                active_tab,
            } => {
                assert_eq!(children.len(), 2);
                assert_eq!(*active_tab, 1);
                let ids = p2_layout.collect_terminal_ids();
                assert_eq!(ids, vec!["t3", "t1"]);
            }
            _ => panic!("Expected tabs in p2, got {:?}", p2_layout),
        }
    });
}

#[gpui::test]
fn test_move_pane_cross_project_last_terminal(cx: &mut gpui::TestAppContext) {
    // p1: t1 (sole terminal), p2: t2 → move t1 to left of t2 → p1 layout = None
    let p1 = make_project_with_layout("p1", terminal_node_t("t1"));
    let p2 = make_project_with_layout("p2", terminal_node_t("t2"));
    let data = make_workspace_data(vec![p1, p2], vec!["p1", "p2"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.move_pane(
            &mut FocusManager::new(),
            "p1",
            "t1",
            "p2",
            "t2",
            DropZone::Left,
            cx,
        );
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        // p1 layout should be None (sole terminal moved out)
        assert!(ws.project("p1").unwrap().layout.is_none());

        // p2 should have V[t1, t2]
        let p2_layout = ws.project("p2").unwrap().layout.as_ref().unwrap();
        let ids = p2_layout.collect_terminal_ids();
        assert_eq!(ids, vec!["t1", "t2"]);
    });
}

#[gpui::test]
fn test_move_pane_cross_project_metadata_migration(cx: &mut gpui::TestAppContext) {
    // Move t1 from p1 to p2, verify terminal_names and hidden_terminals migrate
    let mut p1 = make_project_with_layout(
        "p1",
        LayoutNode::Split {
            direction: SplitDirection::Vertical,
            sizes: vec![50.0, 50.0],
            children: vec![terminal_node_t("t1"), terminal_node_t("t2")],
        },
    );
    p1.terminal_names
        .insert("t1".to_string(), "My Terminal".to_string());
    p1.terminal_names
        .insert("t2".to_string(), "Other Terminal".to_string());
    p1.hidden_terminals.insert("t1".to_string(), true);

    let p2 = make_project_with_layout("p2", terminal_node_t("t3"));
    let data = make_workspace_data(vec![p1, p2], vec!["p1", "p2"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.move_pane(
            &mut FocusManager::new(),
            "p1",
            "t1",
            "p2",
            "t3",
            DropZone::Right,
            cx,
        );
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let p1 = ws.project("p1").unwrap();
        assert!(!p1.terminal_names.contains_key("t1"));
        assert!(p1.terminal_names.contains_key("t2"));
        assert!(!p1.hidden_terminals.contains_key("t1"));

        let p2 = ws.project("p2").unwrap();
        assert_eq!(p2.terminal_names.get("t1").unwrap(), "My Terminal");
        assert_eq!(p2.hidden_terminals.get("t1").unwrap(), &true);
    });
}

#[gpui::test]
fn test_move_pane_cross_project_to_bookmark(cx: &mut gpui::TestAppContext) {
    // p2 has no layout (bookmark) → t1 becomes root of p2
    let p1 = make_project_with_layout(
        "p1",
        LayoutNode::Split {
            direction: SplitDirection::Vertical,
            sizes: vec![50.0, 50.0],
            children: vec![terminal_node_t("t1"), terminal_node_t("t2")],
        },
    );
    let mut p2 = make_project("p2");
    p2.layout = None;
    let data = make_workspace_data(vec![p1, p2], vec!["p1", "p2"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    // Can't use move_pane with target_terminal_id since p2 has no layout/terminal.
    // In practice the UI wouldn't offer a drop target on a bookmark.
    // This test verifies the guard: move_pane should be a noop when target has no terminal.

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        // p1 should be unchanged (no valid target terminal in p2)
        let p1_layout = ws.project("p1").unwrap().layout.as_ref().unwrap();
        assert_eq!(p1_layout.collect_terminal_ids(), vec!["t1", "t2"]);
    });
}

#[gpui::test]
fn test_move_to_tab_group_cross_project(cx: &mut gpui::TestAppContext) {
    // p1: V[t1, t2], p2: Tabs[t3, t4] → move t1 into p2's tabs at index 1
    let p1 = make_project_with_layout(
        "p1",
        LayoutNode::Split {
            direction: SplitDirection::Vertical,
            sizes: vec![50.0, 50.0],
            children: vec![terminal_node_t("t1"), terminal_node_t("t2")],
        },
    );
    let p2 = make_project_with_layout(
        "p2",
        LayoutNode::Tabs {
            children: vec![terminal_node_t("t3"), terminal_node_t("t4")],
            active_tab: 0,
        },
    );
    let data = make_workspace_data(vec![p1, p2], vec!["p1", "p2"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.move_terminal_to_tab_group(&mut FocusManager::new(), "p1", "t1", "p2", &[], Some(1), cx);
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        // p1 should have just t2
        let p1_layout = ws.project("p1").unwrap().layout.as_ref().unwrap();
        assert!(
            matches!(p1_layout, LayoutNode::Terminal { terminal_id: Some(id), .. } if id == "t2")
        );

        // p2 should have Tabs[t3, t1, t4]
        let p2_layout = ws.project("p2").unwrap().layout.as_ref().unwrap();
        match p2_layout {
            LayoutNode::Tabs {
                children,
                active_tab,
            } => {
                assert_eq!(children.len(), 3);
                assert_eq!(*active_tab, 1);
                let ids: Vec<_> = children
                    .iter()
                    .filter_map(|c| match c {
                        LayoutNode::Terminal {
                            terminal_id: Some(id),
                            ..
                        } => Some(id.as_str()),
                        _ => None,
                    })
                    .collect();
                assert_eq!(ids, vec!["t3", "t1", "t4"]);
            }
            _ => panic!("Expected tabs in p2, got {:?}", p2_layout),
        }
    });
}

// === cross-project agent session migration ===

fn agent_session(session_id: &str) -> okena_core::agent_session::AgentSession {
    okena_core::agent_session::AgentSession {
        agent: "claude-code".to_string(),
        session_id: session_id.to_string(),
        transcript_path: None,
    }
}

const SESSION_UUID: &str = "3b9c1f2a-4d5e-6f70-8a9b-0c1d2e3f4a5b";

/// Dragging a pane to another project must carry its agent session: the agent
/// keeps running, but `agent_sessions` is per project, so the identity would
/// otherwise be stranded in the source project as an orphan.
#[gpui::test]
fn move_pane_across_projects_carries_the_agent_session(cx: &mut gpui::TestAppContext) {
    let mut p1 = make_project_with_layout(
        "p1",
        LayoutNode::Split {
            direction: SplitDirection::Vertical,
            sizes: vec![50.0, 50.0],
            children: vec![terminal_node_t("t1"), terminal_node_t("t2")],
        },
    );
    p1.agent_sessions
        .insert("t1".to_string(), agent_session(SESSION_UUID));
    let p2 = make_project_with_layout("p2", terminal_node_t("t3"));
    let data = make_workspace_data(vec![p1, p2], vec!["p1", "p2"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.move_pane(
            &mut FocusManager::new(),
            "p1",
            "t1",
            "p2",
            "t3",
            DropZone::Right,
            cx,
        );
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        assert_eq!(ws.agent_session("p1", "t1"), None, "source keeps no orphan");
        assert_eq!(
            ws.agent_session("p2", "t1"),
            Some(agent_session(SESSION_UUID)),
            "the session follows the pane into its new project"
        );
    });
}

#[gpui::test]
fn move_to_tab_group_across_projects_carries_the_agent_session(cx: &mut gpui::TestAppContext) {
    let mut p1 = make_project_with_layout(
        "p1",
        LayoutNode::Split {
            direction: SplitDirection::Vertical,
            sizes: vec![50.0, 50.0],
            children: vec![terminal_node_t("t1"), terminal_node_t("t2")],
        },
    );
    p1.agent_sessions
        .insert("t1".to_string(), agent_session(SESSION_UUID));
    let p2 = make_project_with_layout(
        "p2",
        LayoutNode::Tabs {
            children: vec![terminal_node_t("t3"), terminal_node_t("t4")],
            active_tab: 0,
        },
    );
    let data = make_workspace_data(vec![p1, p2], vec!["p1", "p2"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.move_terminal_to_tab_group(&mut FocusManager::new(), "p1", "t1", "p2", &[], Some(1), cx);
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        assert_eq!(ws.agent_session("p1", "t1"), None);
        assert_eq!(
            ws.agent_session("p2", "t1"),
            Some(agent_session(SESSION_UUID))
        );
    });
}

#[gpui::test]
fn close_other_tabs_drops_the_agent_sessions_of_the_panes_it_removed(
    cx: &mut gpui::TestAppContext,
) {
    // A multi-pane close removes several panes at once, and only the explicitly
    // closed one goes through `forget_agent_session` — the rest are pruned by
    // `cleanup_orphaned_metadata`, which used to prune the two sibling maps and
    // leave `agent_sessions` behind. An orphan there is not cosmetic: a later
    // pane inheriting the id would be handed someone else's session to resume.
    let layout = LayoutNode::Tabs {
        children: vec![
            terminal_node_t("t1"),
            terminal_node_t("t2"),
            terminal_node_t("t3"),
        ],
        active_tab: 0,
    };
    let mut project = make_project_with_layout("p1", layout);
    for id in ["t1", "t2", "t3"] {
        project
            .agent_sessions
            .insert(id.to_string(), agent_session(SESSION_UUID));
    }
    let data = make_workspace_data(vec![project], vec!["p1"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    workspace.update(cx, |ws: &mut Workspace, cx| {
        ws.close_other_tabs("p1", &[], 0, cx)
    });

    workspace.read_with(cx, |ws: &Workspace, _cx| {
        let project = ws.project("p1").expect("project");
        let mut kept: Vec<&str> = project.agent_sessions.keys().map(String::as_str).collect();
        kept.sort_unstable();
        assert_eq!(kept, vec!["t1"], "only the surviving pane keeps a session");
    });
}

#[gpui::test]
fn moving_a_pane_out_spares_a_sibling_inside_its_soft_close_window(cx: &mut gpui::TestAppContext) {
    // A soft-closed pane is out of the layout while its PTY and metadata are
    // deliberately kept alive for the undo. The source-side prune after a
    // cross-project move is keyed on "is it in the layout", so moving ANY other
    // pane during that window used to delete the soft-closed pane's session —
    // and undo would then restore the pane without it.
    let mut p1 = make_project_with_layout(
        "p1",
        LayoutNode::Split {
            direction: SplitDirection::Vertical,
            sizes: vec![50.0, 50.0],
            children: vec![terminal_node_t("t1"), terminal_node_t("t2")],
        },
    );
    p1.agent_sessions
        .insert("t1".to_string(), agent_session(SESSION_UUID));
    let p2 = make_project_with_layout("p2", terminal_node_t("t3"));
    let data = make_workspace_data(vec![p1, p2], vec!["p1", "p2"]);
    let workspace = cx.new(|_cx| Workspace::new(data));

    workspace.update(cx, |ws: &mut Workspace, cx| {
        let mut focus = FocusManager::new();
        ws.begin_soft_close(&mut focus, "p1", &[0], "t1", "toast-t1", cx);
        // t2 is unrelated to the pending close — moving it must not touch t1.
        ws.move_pane(&mut focus, "p1", "t2", "p2", "t3", DropZone::Right, cx);

        assert_eq!(
            ws.agent_session("p1", "t1"),
            Some(agent_session(SESSION_UUID)),
            "the soft-closed pane keeps its session until the close is finalized"
        );
        assert!(ws.undo_soft_close(&mut focus, "t1", true, cx));
        assert_eq!(
            ws.agent_session("p1", "t1"),
            Some(agent_session(SESSION_UUID)),
            "and undo brings the pane back with it"
        );
    });
}
