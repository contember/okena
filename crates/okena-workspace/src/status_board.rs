//! Status board: the pure grouping the sidebar captions and the main-area
//! lanes draw from. GPUI-free.
//!
//! A status is a user-set column id on a project (`ProjectData::status`),
//! typically on the worktrees of one parent project. Grouping resolves ids
//! against the ordered columns from settings, in their order, with an
//! unassigned bucket ("No status": no status, or a status whose column no
//! longer exists) standing after `no_status_at` of them (last by default,
//! see `StatusBoardSettings::no_status_index`). Input order is kept inside
//! every group.

use okena_core::types::BoardColumn;

/// One row of a grouped list: the item's original index and, on the first
/// row of each group, the caption to draw above it (`Some(None)` opens the
/// "No status" group).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct GroupedRow {
    pub index: usize,
    pub caption: Option<Option<BoardColumn>>,
}

/// One lane of the main area: a column (or `None` for "No status") and the
/// original indices of the items in it. Only non-empty lanes exist.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Lane {
    pub column: Option<BoardColumn>,
    pub indices: Vec<usize>,
}

impl Lane {
    pub fn label(&self) -> &str {
        caption_label(&self.column)
    }
}

/// Group the items whose statuses are `statuses` by column: columns in
/// settings order with the unassigned bucket after the first `no_status_at`
/// of them, empty groups skipped. Returns `None` when nothing resolves to a
/// column, so the caller keeps its flat list.
pub fn lanes(
    statuses: &[Option<&str>],
    columns: &[BoardColumn],
    no_status_at: usize,
) -> Option<Vec<Lane>> {
    let items: Vec<(Option<&str>, &[BoardColumn])> =
        statuses.iter().map(|status| (*status, columns)).collect();
    lanes_across(&items, columns, no_status_at)
}

/// [`lanes`] for items that may come from different daemons: each item is
/// its status and the columns of the daemon that owns it, which the status
/// id refers to. The lanes follow `board` (the view's columns) and its
/// "No status" place. A column of another daemon joins the lane of the same
/// name (case and surrounding whitespace ignored), since ids differ between
/// daemons for any column added by hand; a name `board` lacks gets a lane of
/// its own after `board`'s columns, in the order first met. "No status" set
/// last in `board` stays last.
pub fn lanes_across(
    items: &[(Option<&str>, &[BoardColumn])],
    board: &[BoardColumn],
    no_status_at: usize,
) -> Option<Vec<Lane>> {
    let mut columns: Vec<BoardColumn> = board.to_vec();
    let slots: Vec<Option<usize>> = items
        .iter()
        .map(|(status, own)| {
            let status = (*status)?;
            let column = own.iter().find(|c| c.id == status)?;
            Some(lane_slot(&mut columns, column))
        })
        .collect();
    if slots.iter().all(Option::is_none) {
        return None;
    }
    let no_status_at = if no_status_at >= board.len() {
        columns.len()
    } else {
        no_status_at
    };
    let mut lanes: Vec<Lane> = columns
        .into_iter()
        .map(|column| Lane {
            column: Some(column),
            indices: Vec::new(),
        })
        .collect();
    let mut unassigned = Vec::new();
    for (index, slot) in slots.into_iter().enumerate() {
        match slot {
            Some(slot) => lanes[slot].indices.push(index),
            None => unassigned.push(index),
        }
    }
    lanes.insert(
        no_status_at.min(lanes.len()),
        Lane {
            column: None,
            indices: unassigned,
        },
    );
    lanes.retain(|lane| !lane.indices.is_empty());
    Some(lanes)
}

/// The lane `column` sorts into among `columns`: the column itself (same id
/// and name, so a board's own items never merge two of its columns that
/// share a name), else the first of the same name, else a new lane.
fn lane_slot(columns: &mut Vec<BoardColumn>, column: &BoardColumn) -> usize {
    let key = name_key(&column.name);
    if let Some(slot) = columns
        .iter()
        .position(|c| c.id == column.id && name_key(&c.name) == key)
    {
        return slot;
    }
    if let Some(slot) = columns.iter().position(|c| name_key(&c.name) == key) {
        return slot;
    }
    columns.push(column.clone());
    columns.len() - 1
}

fn name_key(name: &str) -> String {
    name.trim().to_lowercase()
}

/// [`lanes`] flattened into rows, each group's first row carrying the
/// caption. `None` when nothing resolves to a column.
pub fn grouped_rows(
    statuses: &[Option<&str>],
    columns: &[BoardColumn],
    no_status_at: usize,
) -> Option<Vec<GroupedRow>> {
    let lanes = lanes(statuses, columns, no_status_at)?;
    let mut rows = Vec::with_capacity(statuses.len());
    for lane in lanes {
        for (i, index) in lane.indices.into_iter().enumerate() {
            rows.push(GroupedRow {
                index,
                caption: (i == 0).then(|| lane.column.clone()),
            });
        }
    }
    Some(rows)
}

/// The caption text for a group.
pub fn caption_label(column: &Option<BoardColumn>) -> &str {
    column
        .as_ref()
        .map(|c| c.name.as_str())
        .unwrap_or("No status")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn columns() -> Vec<BoardColumn> {
        vec![
            BoardColumn::new("todo", "To do"),
            BoardColumn::new("review", "Review"),
            BoardColumn::new("done", "Done"),
        ]
    }

    #[test]
    fn no_resolvable_status_keeps_the_flat_list() {
        assert!(lanes(&[None, None], &columns(), 3).is_none());
        assert!(grouped_rows(&[None, None], &columns(), 3).is_none());
        // A status whose column is gone does not count.
        assert!(lanes(&[Some("gone"), None], &columns(), 3).is_none());
    }

    #[test]
    fn lanes_follow_column_order_skip_empty_and_put_unassigned_last() {
        let statuses = [Some("done"), None, Some("todo"), Some("done"), Some("gone")];
        let lanes = lanes(&statuses, &columns(), 3).unwrap();
        let shape: Vec<(Option<&str>, Vec<usize>)> = lanes
            .iter()
            .map(|l| (l.column.as_ref().map(|c| c.id.as_str()), l.indices.clone()))
            .collect();
        assert_eq!(
            shape,
            vec![
                (Some("todo"), vec![2]),
                (Some("done"), vec![0, 3]),
                (None, vec![1, 4]),
            ]
        );
        assert_eq!(lanes[2].label(), "No status");
    }

    fn lane_shape(lanes: &[Lane]) -> Vec<(Option<&str>, Vec<usize>)> {
        lanes
            .iter()
            .map(|l| (l.column.as_ref().map(|c| c.id.as_str()), l.indices.clone()))
            .collect()
    }

    #[test]
    fn no_status_stands_where_the_settings_put_it() {
        let statuses = [Some("done"), None, Some("todo"), Some("review")];
        let first = lanes(&statuses, &columns(), 0).unwrap();
        assert_eq!(
            lane_shape(&first),
            vec![
                (None, vec![1]),
                (Some("todo"), vec![2]),
                (Some("review"), vec![3]),
                (Some("done"), vec![0]),
            ]
        );
        let middle = lanes(&statuses, &columns(), 2).unwrap();
        assert_eq!(
            lane_shape(&middle),
            vec![
                (Some("todo"), vec![2]),
                (Some("review"), vec![3]),
                (None, vec![1]),
                (Some("done"), vec![0]),
            ]
        );
        // Past the end (a stale position) reads as last.
        let past = lanes(&statuses, &columns(), 9).unwrap();
        assert_eq!(lane_shape(&past).last().unwrap().0, None);
    }

    #[test]
    fn no_status_position_counts_empty_columns_too() {
        // "No status" after "todo" (position 1) stays before "done" even
        // when "todo" has no member.
        let statuses = [Some("done"), None];
        let rows = grouped_rows(&statuses, &columns(), 1).unwrap();
        let order: Vec<usize> = rows.iter().map(|r| r.index).collect();
        assert_eq!(order, vec![1, 0]);
    }

    #[test]
    fn lanes_across_daemons_merge_columns_by_name() {
        let local = columns();
        // Another daemon: "review" renamed to "QA" (same id, other name),
        // a hand-added "To Do" with a random id, and a column of its own.
        let remote = vec![
            BoardColumn::new("8f0c", " to do "),
            BoardColumn::new("review", "QA"),
            BoardColumn::new("a1b2", "Deployed"),
        ];
        let items: Vec<(Option<&str>, &[BoardColumn])> = vec![
            (Some("done"), &local),
            (Some("8f0c"), &remote),
            (Some("review"), &remote),
            (Some("todo"), &local),
            (Some("a1b2"), &remote),
            (None, &remote),
            (Some("gone"), &remote),
        ];
        let lanes = lanes_across(&items, &local, local.len()).unwrap();
        let shape: Vec<(Option<&str>, Vec<usize>)> = lanes
            .iter()
            .map(|l| {
                (
                    l.column.as_ref().map(|c| c.name.as_str()),
                    l.indices.clone(),
                )
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                (Some("To do"), vec![1, 3]),
                (Some("Done"), vec![0]),
                (Some("QA"), vec![2]),
                (Some("Deployed"), vec![4]),
                (None, vec![5, 6]),
            ],
            "a same-id column of another name is not this board's column"
        );
    }

    #[test]
    fn lanes_across_keep_a_set_no_status_place_among_the_board_columns() {
        let local = columns();
        let remote = vec![BoardColumn::new("x", "Deployed")];
        let items: Vec<(Option<&str>, &[BoardColumn])> =
            vec![(Some("x"), &remote), (None, &local), (Some("todo"), &local)];
        let lanes = lanes_across(&items, &local, 0).unwrap();
        let labels: Vec<&str> = lanes.iter().map(Lane::label).collect();
        assert_eq!(labels, vec!["No status", "To do", "Deployed"]);
    }

    #[test]
    fn lanes_across_stay_flat_when_no_status_resolves() {
        let local = columns();
        let remote = vec![BoardColumn::new("x", "Deployed")];
        // "todo" is not a column of the remote daemon that owns the item.
        let items: Vec<(Option<&str>, &[BoardColumn])> =
            vec![(Some("todo"), &remote), (None, &local)];
        assert!(lanes_across(&items, &local, 3).is_none());
    }

    #[test]
    fn rows_carry_one_caption_per_group() {
        let statuses = [Some("done"), None, Some("todo"), Some("done"), Some("gone")];
        let rows = grouped_rows(&statuses, &columns(), 3).unwrap();
        let shape: Vec<(usize, Option<Option<&str>>)> = rows
            .iter()
            .map(|r| {
                (
                    r.index,
                    r.caption
                        .as_ref()
                        .map(|c| c.as_ref().map(|c| c.id.as_str())),
                )
            })
            .collect();
        assert_eq!(
            shape,
            vec![
                (2, Some(Some("todo"))),
                (0, Some(Some("done"))),
                (3, None),
                (1, Some(None)),
                (4, None),
            ]
        );
        assert_eq!(
            caption_label(&rows[3].caption.clone().unwrap()),
            "No status"
        );
    }
}
