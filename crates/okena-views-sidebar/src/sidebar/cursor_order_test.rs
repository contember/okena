//! The keyboard cursor walks a family (main checkout and worktrees) in the
//! order the rows are drawn: main first and data order while the status
//! board is off, grouped by status, the main checkout included, while it is
//! on.

use super::{Sidebar, SidebarCursorItem};
use gpui::{App, AppContext as _, Entity, TestAppContext};
use okena_core::types::BoardColumn;
use okena_ui::board::{GlobalStatusBoard, StatusBoard};
use okena_workspace::focus::FocusManager;
use okena_workspace::request_broker::RequestBroker;
use okena_workspace::state::{WindowId, Workspace, WorkspaceData};
use std::sync::LazyLock;

static COLUMNS: LazyLock<Vec<BoardColumn>> = LazyLock::new(|| {
    vec![
        BoardColumn::new("todo", "To do"),
        BoardColumn::new("done", "Done"),
    ]
});

/// Another daemon's board: its own ids, a column this app does not have.
static REMOTE_COLUMNS: LazyLock<Vec<BoardColumn>> = LazyLock::new(|| {
    vec![
        BoardColumn::new("r-done", "Done"),
        BoardColumn::new("r-qa", "QA"),
    ]
});

fn board_on<'a>(_: &'a App, _: Option<&str>) -> StatusBoard<'a> {
    StatusBoard {
        enabled: true,
        columns: &COLUMNS,
        no_status_color: okena_core::theme::FolderColor::Default,
        no_status_at: usize::MAX,
        foreign: false,
    }
}

fn board_off<'a>(_: &'a App, _: Option<&str>) -> StatusBoard<'a> {
    StatusBoard {
        enabled: false,
        columns: &COLUMNS,
        no_status_color: okena_core::theme::FolderColor::Default,
        no_status_at: usize::MAX,
        foreign: false,
    }
}

/// The board on, with the `remote` connection's projects resolving against
/// [`REMOTE_COLUMNS`].
fn board_on_with_remote<'a>(cx: &'a App, connection_id: Option<&str>) -> StatusBoard<'a> {
    match connection_id {
        Some("remote") => StatusBoard {
            columns: &REMOTE_COLUMNS,
            foreign: true,
            ..board_on(cx, None)
        },
        _ => board_on(cx, None),
    }
}

/// A parent (status `parent_status`) with worktrees `a`, `b` and `c`, in that
/// data order, with the statuses given, all from `connection` (`None` = no
/// connection).
fn family_with(
    connection: Option<&str>,
    parent_status: Option<&str>,
    [a, b, c]: [Option<&str>; 3],
) -> WorkspaceData {
    let worktree = |id: &str, status: Option<&str>| {
        serde_json::json!({
            "id": id,
            "name": id,
            "path": format!("/tmp/{id}"),
            "status": status,
            "connection_id": connection,
            "worktree_info": { "parent_project_id": "parent" },
        })
    };
    serde_json::from_value(serde_json::json!({
        "version": 1,
        "projects": [
            {
                "id": "parent",
                "name": "parent",
                "path": "/tmp/parent",
                "status": parent_status,
                "connection_id": connection,
                "worktree_ids": ["a", "b", "c"],
            },
            worktree("a", a),
            worktree("b", b),
            worktree("c", c),
        ],
        "project_order": ["parent"],
    }))
    .unwrap()
}

/// [`family_with`] on no connection: `a` done, `b` none, `c` todo.
fn family(parent_status: Option<&str>) -> WorkspaceData {
    family_with(None, parent_status, [Some("done"), None, Some("todo")])
}

fn new_sidebar(parent_status: Option<&str>, cx: &mut TestAppContext) -> Entity<Sidebar> {
    sidebar_over(family(parent_status), cx)
}

fn sidebar_over(data: WorkspaceData, cx: &mut TestAppContext) -> Entity<Sidebar> {
    cx.update(|cx| {
        let workspace = cx.new(|_| Workspace::new(data));
        let focus_manager = cx.new(|_| FocusManager::new());
        let request_broker = cx.new(|_| RequestBroker::new());
        cx.new(|cx| {
            Sidebar::new(
                WindowId::Main,
                workspace,
                focus_manager,
                request_broker,
                Default::default(),
                cx,
            )
        })
    })
}

fn worktree_cursor_order(sidebar: &Entity<Sidebar>, cx: &mut TestAppContext) -> Vec<String> {
    sidebar.update(cx, |sidebar, cx| {
        sidebar
            .build_cursor_items(cx)
            .into_iter()
            .filter_map(|item| match item {
                SidebarCursorItem::WorktreeProject { project_id } => Some(project_id),
                _ => None,
            })
            .collect()
    })
}

#[gpui::test]
fn board_off_cursor_walks_worktrees_in_data_order(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_global(GlobalStatusBoard(board_off)));
    let sidebar = new_sidebar(Some("todo"), cx);
    assert_eq!(
        worktree_cursor_order(&sidebar, cx),
        vec!["parent", "a", "b", "c"]
    );
}

#[gpui::test]
fn board_on_cursor_walks_worktrees_grouped_by_status(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_global(GlobalStatusBoard(board_on)));
    let sidebar = new_sidebar(None, cx);
    // To do (c), Done (a), then No status: the main checkout, then b.
    assert_eq!(
        worktree_cursor_order(&sidebar, cx),
        vec!["c", "a", "parent", "b"]
    );
}

#[gpui::test]
fn board_on_cursor_puts_the_main_checkout_in_its_status_group(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_global(GlobalStatusBoard(board_on)));
    let sidebar = new_sidebar(Some("done"), cx);
    // To do (c), Done (the main checkout, then a), then No status (b).
    assert_eq!(
        worktree_cursor_order(&sidebar, cx),
        vec!["c", "parent", "a", "b"]
    );
}

#[gpui::test]
fn a_remote_family_groups_by_its_own_daemons_columns(cx: &mut TestAppContext) {
    cx.update(|cx| cx.set_global(GlobalStatusBoard(board_on_with_remote)));
    // The ids are the remote daemon's; against this app's columns none of
    // them resolves and the family would stay flat.
    let data = family_with(Some("remote"), None, [Some("r-qa"), None, Some("r-done")]);
    let sidebar = sidebar_over(data, cx);
    // Done (c), QA (a), then No status: the main checkout, then b.
    assert_eq!(
        worktree_cursor_order(&sidebar, cx),
        vec!["c", "a", "parent", "b"]
    );
}
