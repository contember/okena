//! Status board settings, read by views in any crate.
//!
//! The board lives in the app settings (`okena-workspace`), which this crate
//! does not depend on. The host registers a reader at startup, the way it
//! does for the status bar style in [`crate::metrics`]; unregistered (tests,
//! headless) reads as switched off with the built-in default columns.
//!
//! A status id belongs to the daemon that set it, so it resolves against
//! that daemon's columns: [`status_board_for`] takes the connection a
//! project comes from (`ProjectData::connection_id`). The master switch is
//! always the viewer's own.

use gpui::*;
use okena_core::api::ApiStatusBoard;
use okena_core::theme::FolderColor;
pub use okena_core::types::{BoardColumn, default_board_columns};
use std::sync::LazyLock;

/// The board as the settings hold it, borrowed for one read.
#[derive(Clone, Copy, Debug)]
pub struct StatusBoard<'a> {
    /// Master switch; off hides every status surface.
    pub enabled: bool,
    pub columns: &'a [BoardColumn],
    /// Colour of the "No status" group; `Default` draws it grey.
    pub no_status_color: FolderColor,
    /// The number of columns before the "No status" group in the board
    /// order (`columns.len()` = last).
    pub no_status_at: usize,
    /// The columns come from another daemon's snapshot, so this app's
    /// settings editor cannot change them.
    pub foreign: bool,
}

impl<'a> StatusBoard<'a> {
    /// The board a daemon's snapshot carried, under the viewer's master
    /// switch. Its "No status" position is clamped to its columns, so a
    /// malformed snapshot cannot index past them.
    pub fn from_daemon(enabled: bool, board: &'a ApiStatusBoard) -> Self {
        Self {
            enabled,
            columns: &board.columns,
            no_status_color: board.no_status_color,
            no_status_at: board.no_status_at.min(board.columns.len()),
            foreign: true,
        }
    }
}

impl StatusBoard<'_> {
    /// The colour a project's status lends it: the column's colour when the
    /// board is enabled, the status resolves to a column and that column has
    /// a colour. Views use it in place of the project's own colour so a
    /// status reads at a glance everywhere the project is drawn.
    pub fn status_color(&self, status: Option<&str>) -> Option<FolderColor> {
        let status = status?;
        if !self.enabled {
            return None;
        }
        self.columns
            .iter()
            .find(|c| c.id == status)
            .map(|c| c.color)
            .filter(|c| *c != FolderColor::Default)
    }

    /// The colour of a group caption: the column's own colour, or the
    /// "No status" colour for the unassigned group (`None`).
    pub fn group_color(&self, column: Option<&BoardColumn>) -> FolderColor {
        column.map_or(self.no_status_color, |c| c.color)
    }
}

/// Global function pointer that borrows a board from the host app: the
/// viewer's own for `None`, else the board of the daemon behind that
/// connection id (the viewer's own when the host knows no other).
pub struct GlobalStatusBoard(pub for<'a> fn(&'a App, Option<&str>) -> StatusBoard<'a>);

impl Global for GlobalStatusBoard {}

static DEFAULT_COLUMNS: LazyLock<Vec<BoardColumn>> = LazyLock::new(default_board_columns);

/// The viewer's own board: the one its settings hold.
pub fn status_board(cx: &App) -> StatusBoard<'_> {
    status_board_for(None, cx)
}

/// The board a project's status resolves against: that of the daemon behind
/// `connection_id` (the project's `connection_id`), with the viewer's master
/// switch.
pub fn status_board_for<'a>(connection_id: Option<&str>, cx: &'a App) -> StatusBoard<'a> {
    match cx.try_global::<GlobalStatusBoard>() {
        Some(reader) => (reader.0)(cx, connection_id),
        None => StatusBoard {
            enabled: false,
            columns: &DEFAULT_COLUMNS,
            no_status_color: FolderColor::Default,
            no_status_at: DEFAULT_COLUMNS.len(),
            foreign: false,
        },
    }
}

/// The viewer's master switch.
pub fn status_board_enabled(cx: &App) -> bool {
    status_board(cx).enabled
}

/// The columns a project from `connection_id` can be sorted into.
pub fn board_columns_for<'a>(connection_id: Option<&str>, cx: &'a App) -> &'a [BoardColumn] {
    status_board_for(connection_id, cx).columns
}

/// See [`StatusBoard::status_color`]; `connection_id` is the project's.
pub fn status_color(
    connection_id: Option<&str>,
    status: Option<&str>,
    cx: &App,
) -> Option<FolderColor> {
    status_board_for(connection_id, cx).status_color(status)
}

#[cfg(test)]
mod tests {
    use super::{ApiStatusBoard, BoardColumn, FolderColor, StatusBoard};

    fn daemon_board(no_status_at: usize) -> ApiStatusBoard {
        ApiStatusBoard {
            enabled: false,
            columns: vec![BoardColumn::new("qa", "QA")],
            no_status_color: FolderColor::Orange,
            no_status_at,
        }
    }

    #[test]
    fn a_daemon_board_is_foreign_under_the_viewer_switch() {
        let daemon = daemon_board(0);
        let board = StatusBoard::from_daemon(true, &daemon);
        assert!(
            board.enabled,
            "the master switch is the viewer's, not the daemon's"
        );
        assert!(board.foreign);
        assert_eq!(board.columns, daemon.columns.as_slice());
        assert_eq!(board.no_status_color, FolderColor::Orange);
        assert_eq!(board.no_status_at, 0);
        assert!(!StatusBoard::from_daemon(false, &daemon_board(0)).enabled);
    }

    #[test]
    fn a_daemon_no_status_position_past_its_columns_is_clamped() {
        let daemon = daemon_board(7);
        assert_eq!(StatusBoard::from_daemon(true, &daemon).no_status_at, 1);
    }
}
