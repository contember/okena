//! The task list as a tree: which ancestors to load so every listed task can
//! sit under its parents, even when those parents are not in your queue.

use std::collections::HashSet;

use okena_core::tasks::{GroupAxis, GroupRole, MemberGroup, Task, TaskGroup};

use super::tasks_view::{TaskRow, order_rows};

/// A section's rows: its own tasks nested under their parents, with any
/// ancestor that is not one of them shown as a context row.
///
/// `real` are the section's tasks, in order; their count is the section's
/// count, and only they are ever real rows. `lookup` finds any other task okena
/// has loaded — the rest of your queue, whatever section or filter it falls
/// in, and the ancestors loaded for it.
///
/// Each context ancestor enters just before the first of its descendants, so
/// the tree lands where that task would have been.
///
/// `extra` are tasks to show beside the section's own without being of it —
/// the rest of a project somebody asked to see whole. They are context rows
/// too, after the section's tasks, nested under a parent when it is here.
pub(super) fn section_rows<'a>(
    real: Vec<Task>,
    extra: Vec<Task>,
    lookup: impl Fn(&str) -> Option<&'a Task>,
    collapsed: &HashSet<String>,
) -> Vec<TaskRow> {
    let real_ids: HashSet<String> = real.iter().map(|t| t.id.external_id.clone()).collect();
    let mut context: HashSet<String> = HashSet::new();
    let mut tasks: Vec<Task> = Vec::with_capacity(real.len());

    for task in real {
        // Nearest first; stops at the section's own tasks, at a context row
        // already added for a sibling, at a parent nobody loaded, and on a
        // cycle.
        let mut chain: Vec<Task> = Vec::new();
        let mut seen: HashSet<String> = HashSet::from([task.id.external_id.clone()]);
        let mut next = task.parent_id.clone();
        while let Some(parent_id) = next {
            if real_ids.contains(&parent_id)
                || context.contains(&parent_id)
                || !seen.insert(parent_id.clone())
            {
                break;
            }
            let Some(parent) = lookup(&parent_id) else {
                break;
            };
            next = parent.parent_id.clone();
            chain.push(parent.clone());
        }
        for ancestor in chain.into_iter().rev() {
            context.insert(ancestor.id.external_id.clone());
            tasks.push(ancestor);
        }
        tasks.push(task);
    }
    for task in extra {
        let id = task.id.external_id.clone();
        if !real_ids.contains(&id) && context.insert(id) {
            tasks.push(task);
        }
    }

    order_rows(tasks, &context, collapsed)
}

/// One project's share of a section: the subtrees that belong to it, by
/// milestone.
pub(super) struct ProjectRows {
    /// `None` for the tasks that are in no project.
    pub project: Option<TaskGroup>,
    /// How you stand in it when you lead it or are a member: "yours", as
    /// against a project that is only here because a task of yours is.
    pub role: Option<GroupRole>,
    /// How many of the rows are the section's own tasks. Context rows hold
    /// the tree together and are not counted, as in the section's own count.
    pub count: usize,
    /// In the order their first task comes, the tasks in no milestone last.
    pub milestones: Vec<MilestoneRows>,
}

impl ProjectRows {
    /// Whether any of it is in a milestone. When none is, the project's rows
    /// sit straight under it: a "No milestone" heading over all of them says
    /// nothing.
    pub fn has_milestones(&self) -> bool {
        self.milestones.iter().any(|m| m.milestone.is_some())
    }
}

/// One milestone's share of a project.
pub(super) struct MilestoneRows {
    /// `None` for the project's tasks that are in no milestone.
    pub milestone: Option<TaskGroup>,
    pub count: usize,
    pub rows: Vec<TaskRow>,
}

/// Split a section's rows by project and, inside one, by milestone, so the
/// list reads project → milestone → task → sub-task.
///
/// A subtree is never split: it goes, whole, under the project of the topmost
/// row in it that has one, and likewise for the milestone. A sub-task filed
/// elsewhere than its parent therefore stays with its parent — the parent tree
/// is the hierarchy the provider gave, and showing the task twice or tearing
/// it from its parent would both misreport it.
///
/// Projects come in the order their first task does, so the list's sort still
/// decides what is on top; tasks in no project go last. When no row is in a
/// project at all the rows come back as they were: a heading over everything
/// says nothing.
pub(super) fn by_project(rows: Vec<TaskRow>) -> Result<Vec<ProjectRows>, Vec<TaskRow>> {
    if !rows
        .iter()
        .any(|row| row.task.group(&GroupAxis::Project).is_some())
    {
        return Err(rows);
    }
    let mut subtrees: Vec<Vec<TaskRow>> = Vec::new();
    for row in rows {
        match subtrees.last_mut() {
            Some(subtree) if row.depth > 0 => subtree.push(row),
            _ => subtrees.push(vec![row]),
        }
    }

    let same = |a: &Option<TaskGroup>, b: &Option<TaskGroup>| {
        a.as_ref().map(|g| &g.id) == b.as_ref().map(|g| &g.id)
    };
    let mut groups: Vec<ProjectRows> = Vec::new();
    for subtree in subtrees {
        let of = |axis: GroupAxis| {
            subtree
                .iter()
                .find_map(|row| row.task.group(&axis))
                .cloned()
        };
        let project = of(GroupAxis::Project);
        // A milestone belongs to a project; one on a task with no project is
        // not something the provider can say, and is not drawn.
        let milestone = project.as_ref().and_then(|_| of(GroupAxis::Milestone));
        let count = subtree.iter().filter(|row| !row.context).count();

        let at = match groups.iter().position(|g| same(&g.project, &project)) {
            Some(at) => at,
            None => {
                groups.push(ProjectRows {
                    project,
                    role: None,
                    count: 0,
                    milestones: Vec::new(),
                });
                groups.len() - 1
            }
        };
        let group = &mut groups[at];
        group.count += count;
        let at = match group
            .milestones
            .iter()
            .position(|m| same(&m.milestone, &milestone))
        {
            Some(at) => at,
            None => {
                group.milestones.push(MilestoneRows {
                    milestone,
                    count: 0,
                    rows: Vec::new(),
                });
                group.milestones.len() - 1
            }
        };
        let part = &mut group.milestones[at];
        part.count += count;
        part.rows.extend(subtree);
    }
    // Stable, so first-seen order holds among the rest.
    for group in &mut groups {
        group.milestones.sort_by_key(|m| m.milestone.is_none());
    }
    groups.sort_by_key(|g| g.project.is_none());
    Ok(groups)
}

/// Add the projects you lead or are a member of to a section's projects.
///
/// A project already headed here is marked with your role. One that is not —
/// none of its tasks is yours, or every one of them is in `elsewhere` (the
/// other section's projects) — gets a heading of its own with no rows, so it
/// can still be selected, specced and run. Those come after the projects that
/// hold tasks, started first and then the most recently updated, and before
/// the tasks in no project. `members` is expected already narrowed by any
/// filter.
///
/// `grouped` is [`by_project`]'s answer: rows in no project at all stay as
/// they are unless a member project needs a heading, when they go under "No
/// project" last like anywhere else.
pub(super) fn with_member_projects(
    grouped: Result<Vec<ProjectRows>, Vec<TaskRow>>,
    members: &[MemberGroup],
    elsewhere: &HashSet<String>,
) -> Result<Vec<ProjectRows>, Vec<TaskRow>> {
    let mut groups = match grouped {
        Ok(groups) => groups,
        Err(rows) => {
            let headed = members.iter().any(|m| !elsewhere.contains(&m.group.id));
            if !headed {
                return Err(rows);
            }
            let mut groups = Vec::new();
            if !rows.is_empty() {
                groups.push(ProjectRows {
                    project: None,
                    role: None,
                    count: rows.iter().filter(|r| !r.context).count(),
                    milestones: vec![MilestoneRows {
                        milestone: None,
                        count: rows.iter().filter(|r| !r.context).count(),
                        rows,
                    }],
                });
            }
            groups
        }
    };
    for group in &mut groups {
        if let Some(project) = &group.project {
            group.role = members
                .iter()
                .find(|m| m.group.id == project.id)
                .map(|m| m.role);
        }
    }
    let mut empty: Vec<MemberGroup> = members
        .iter()
        .filter(|m| !elsewhere.contains(&m.group.id))
        .filter(|m| {
            !groups
                .iter()
                .any(|g| g.project.as_ref().is_some_and(|p| p.id == m.group.id))
        })
        .cloned()
        .collect();
    okena_core::tasks::sort_member_groups(&mut empty);
    let at = groups
        .iter()
        .position(|g| g.project.is_none())
        .unwrap_or(groups.len());
    groups.splice(
        at..at,
        empty.into_iter().map(|m| ProjectRows {
            project: Some(m.group),
            role: Some(m.role),
            count: 0,
            milestones: Vec::new(),
        }),
    );
    Ok(groups)
}

/// Load the ancestors of `listed` that are not listed themselves, all the way
/// to the top of each chain.
///
/// One `fetch` per level, never one per task: every parent a level is missing
/// goes in the same batch. An id is asked for once, so a parent the provider
/// does not return — deleted, or out of reach — ends that chain rather than
/// being asked for again, and a parent cycle ends when it comes back round.
///
/// Returns what was loaded, top levels last, and the error that stopped the
/// walk if one did: the levels loaded before it still hold the tree together
/// that far.
pub(super) fn walk_ancestors<E>(
    listed: &[Task],
    mut fetch: impl FnMut(Vec<String>) -> Result<Vec<Task>, E>,
) -> (Vec<Task>, Option<E>) {
    let mut known: HashSet<String> = listed.iter().map(|t| t.id.external_id.clone()).collect();
    let mut asked: HashSet<String> = HashSet::new();
    let mut found: Vec<Task> = Vec::new();

    let mut level = next_level(listed, &known, &asked);
    while !level.is_empty() {
        asked.extend(level.iter().cloned());
        let fresh: Vec<Task> = match fetch(level) {
            Ok(tasks) => tasks
                .into_iter()
                .filter(|t| known.insert(t.id.external_id.clone()))
                .collect(),
            Err(e) => return (found, Some(e)),
        };
        level = next_level(&fresh, &known, &asked);
        found.extend(fresh);
    }
    (found, None)
}

/// Parents of `tasks` that nobody has loaded or asked for yet, each once, in
/// the order they are first named.
fn next_level(tasks: &[Task], known: &HashSet<String>, asked: &HashSet<String>) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for parent in tasks.iter().filter_map(|t| t.parent_id.as_ref()) {
        if !known.contains(parent) && !asked.contains(parent) && !out.contains(parent) {
            out.push(parent.clone());
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::walk_ancestors;
    use okena_core::tasks::{Task, TaskId, TaskKind, TaskState};
    use std::collections::HashMap;

    fn task(id: &str, parent: Option<&str>) -> Task {
        Task {
            id: TaskId::new("linear", id),
            display_key: id.to_uppercase(),
            title: format!("Task {id}"),
            description: None,
            state: TaskState::Todo,
            state_name: "Todo".into(),
            url: String::new(),
            branch_name: String::new(),
            updated_at: String::new(),
            kind: TaskKind::Task,
            parent_id: parent.map(str::to_string),
            parent_key: parent.map(str::to_uppercase),
            labels: Vec::new(),
            groups: Vec::new(),
        }
    }

    /// A provider holding `tasks`, recording every batch it is asked for.
    fn provider(tasks: &[Task]) -> (HashMap<String, Task>, std::cell::RefCell<Vec<Vec<String>>>) {
        let by_id = tasks
            .iter()
            .map(|t| (t.id.external_id.clone(), t.clone()))
            .collect();
        (by_id, std::cell::RefCell::new(Vec::new()))
    }

    fn ids(tasks: &[Task]) -> Vec<&str> {
        tasks.iter().map(|t| t.id.external_id.as_str()).collect()
    }

    #[test]
    fn the_whole_chain_loads_one_level_per_batch() {
        let (remote, asked) = provider(&[task("feature", Some("epic")), task("epic", None)]);
        let listed = [task("story", Some("feature"))];

        let (found, error) = walk_ancestors::<()>(&listed, |level| {
            asked.borrow_mut().push(level.clone());
            Ok(level
                .iter()
                .filter_map(|id| remote.get(id).cloned())
                .collect())
        });

        assert!(error.is_none());
        assert_eq!(ids(&found), ["feature", "epic"]);
        assert_eq!(*asked.borrow(), [vec!["feature"], vec!["epic"]]);
    }

    #[test]
    fn a_level_is_one_batch_however_many_tasks_need_it() {
        let (remote, asked) = provider(&[
            task("f1", Some("epic")),
            task("f2", Some("epic")),
            task("epic", None),
        ]);
        let listed = [
            task("s1", Some("f1")),
            task("s2", Some("f1")),
            task("s3", Some("f2")),
        ];

        let (found, _) = walk_ancestors::<()>(&listed, |level| {
            asked.borrow_mut().push(level.clone());
            Ok(level
                .iter()
                .filter_map(|id| remote.get(id).cloned())
                .collect())
        });

        assert_eq!(ids(&found), ["f1", "f2", "epic"]);
        assert_eq!(*asked.borrow(), [vec!["f1", "f2"], vec!["epic"]]);
    }

    #[test]
    fn a_parent_already_listed_is_not_loaded() {
        let listed = [
            task("story", Some("feature")),
            task("feature", Some("epic")),
            task("epic", None),
        ];
        let (found, error) = walk_ancestors::<()>(&listed, |level| {
            panic!("nothing is missing, yet {level:?} was asked for")
        });
        assert!(found.is_empty());
        assert!(error.is_none());
    }

    #[test]
    fn only_what_is_missing_is_loaded_above_a_listed_parent() {
        let (remote, asked) = provider(&[task("epic", None)]);
        let listed = [
            task("story", Some("feature")),
            task("feature", Some("epic")),
        ];

        let (found, _) = walk_ancestors::<()>(&listed, |level| {
            asked.borrow_mut().push(level.clone());
            Ok(level
                .iter()
                .filter_map(|id| remote.get(id).cloned())
                .collect())
        });

        assert_eq!(ids(&found), ["epic"]);
        assert_eq!(*asked.borrow(), [vec!["epic"]]);
    }

    #[test]
    fn a_parent_cycle_ends_the_walk() {
        let (remote, asked) = provider(&[task("a", Some("b")), task("b", Some("a"))]);
        let listed = [task("story", Some("a"))];

        let (found, _) = walk_ancestors::<()>(&listed, |level| {
            asked.borrow_mut().push(level.clone());
            Ok(level
                .iter()
                .filter_map(|id| remote.get(id).cloned())
                .collect())
        });

        assert_eq!(ids(&found), ["a", "b"]);
        assert_eq!(*asked.borrow(), [vec!["a"], vec!["b"]]);
    }

    #[test]
    fn a_cycle_back_into_the_listed_tasks_ends_the_walk() {
        let (remote, asked) = provider(&[task("feature", Some("story"))]);
        let listed = [task("story", Some("feature"))];

        let (found, _) = walk_ancestors::<()>(&listed, |level| {
            asked.borrow_mut().push(level.clone());
            Ok(level
                .iter()
                .filter_map(|id| remote.get(id).cloned())
                .collect())
        });

        assert_eq!(ids(&found), ["feature"]);
        assert_eq!(asked.borrow().len(), 1);
    }

    #[test]
    fn a_parent_the_provider_does_not_return_is_not_asked_for_again() {
        let asked = std::cell::RefCell::new(Vec::new());
        let listed = [task("s1", Some("gone")), task("s2", Some("gone"))];

        let (found, error) = walk_ancestors::<()>(&listed, |level| {
            asked.borrow_mut().push(level);
            Ok(Vec::new())
        });

        assert!(found.is_empty());
        assert!(error.is_none());
        assert_eq!(*asked.borrow(), [vec!["gone"]]);
    }

    #[test]
    fn a_failed_level_keeps_the_levels_loaded_before_it() {
        let listed = [task("story", Some("feature"))];
        let mut calls = 0;

        let (found, error) = walk_ancestors(&listed, |level| {
            calls += 1;
            match level.as_slice() {
                [id] if id == "feature" => Ok(vec![task("feature", Some("epic"))]),
                _ => Err("provider is down"),
            }
        });

        assert_eq!(ids(&found), ["feature"]);
        assert_eq!(error, Some("provider is down"));
        assert_eq!(calls, 2);
    }

    // ── Section rows ─────────────────────────────────────────────────────────

    use super::section_rows;
    use std::collections::HashSet;

    /// (id, depth, context) per row, in display order.
    fn rows(real: Vec<Task>, pool: &[Task], collapsed: &[&str]) -> Vec<(String, usize, bool)> {
        let collapsed: HashSet<String> = collapsed.iter().map(|s| s.to_string()).collect();
        section_rows(
            real,
            Vec::new(),
            |id| pool.iter().find(|t| t.id.external_id == id),
            &collapsed,
        )
        .into_iter()
        .map(|r| (r.task.id.external_id, r.depth, r.context))
        .collect()
    }

    fn row(id: &str, depth: usize, context: bool) -> (String, usize, bool) {
        (id.to_string(), depth, context)
    }

    #[test]
    fn a_section_holding_the_whole_chain_nests_three_deep_with_no_context() {
        let real = vec![
            task("story", Some("feature")),
            task("epic", None),
            task("feature", Some("epic")),
        ];
        assert_eq!(
            rows(real, &[], &[]),
            [
                row("epic", 0, false),
                row("feature", 1, false),
                row("story", 2, false)
            ]
        );
    }

    #[test]
    fn ancestors_outside_the_section_are_context_rows_above_it() {
        let pool = [task("feature", Some("epic")), task("epic", None)];
        let real = vec![task("other", None), task("story", Some("feature"))];

        let got = rows(real, &pool, &[]);
        assert_eq!(
            got,
            [
                row("other", 0, false),
                row("epic", 0, true),
                row("feature", 1, true),
                row("story", 2, false),
            ]
        );
        // The section counts what is its own.
        assert_eq!(got.iter().filter(|(_, _, context)| !context).count(), 2);
    }

    #[test]
    fn a_running_childs_parent_is_context_in_active_and_real_in_tasks() {
        // The feature is in your queue with no agent; the story has one.
        let feature = task("feature", Some("epic"));
        let epic = task("epic", None);
        let story = task("story", Some("feature"));
        let queue = [feature.clone(), epic.clone(), story.clone()];

        let active = rows(vec![story], &queue, &[]);
        assert_eq!(
            active,
            [
                row("epic", 0, true),
                row("feature", 1, true),
                row("story", 2, false)
            ]
        );

        let rest = rows(vec![feature, epic], &queue, &[]);
        assert_eq!(rest, [row("epic", 0, false), row("feature", 1, false)]);
    }

    #[test]
    fn a_filtered_out_ancestor_keeps_the_match_nested_under_it() {
        // Filtering to the story's iteration: the feature is in your queue,
        // in another iteration, so it did not match.
        let queue = [
            task("feature", None),
            task("story", Some("feature")),
            task("sibling", Some("feature")),
        ];
        let matched = vec![task("story", Some("feature"))];

        assert_eq!(
            rows(matched, &queue, &[]),
            [row("feature", 0, true), row("story", 1, false)]
        );
    }

    #[test]
    fn a_real_parent_between_context_rows_stays_real() {
        let pool = [task("epic", None)];
        let real = vec![
            task("story", Some("feature")),
            task("feature", Some("epic")),
        ];

        assert_eq!(
            rows(real, &pool, &[]),
            [
                row("epic", 0, true),
                row("feature", 1, false),
                row("story", 2, false)
            ]
        );
    }

    #[test]
    fn siblings_share_one_context_parent() {
        let pool = [task("feature", None)];
        let real = vec![task("s1", Some("feature")), task("s2", Some("feature"))];

        assert_eq!(
            rows(real, &pool, &[]),
            [
                row("feature", 0, true),
                row("s1", 1, false),
                row("s2", 1, false)
            ]
        );
    }

    #[test]
    fn a_folded_context_row_hides_its_subtree_and_can_still_unfold() {
        let pool = [task("feature", Some("epic")), task("epic", None)];
        let real = vec![task("story", Some("feature"))];
        let collapsed: HashSet<String> = HashSet::from(["feature".to_string()]);

        let got = section_rows(
            real,
            Vec::new(),
            |id| pool.iter().find(|t| t.id.external_id == id),
            &collapsed,
        );
        let shown: Vec<_> = got
            .iter()
            .map(|r| (r.task.id.external_id.as_str(), r.context, r.has_children))
            .collect();
        assert_eq!(shown, [("epic", true, true), ("feature", true, true)]);
    }

    #[test]
    fn an_unloaded_parent_leaves_the_task_a_root() {
        let real = vec![task("story", Some("not-loaded"))];
        assert_eq!(rows(real, &[], &[]), [row("story", 0, false)]);
    }

    #[test]
    fn a_parent_cycle_among_loaded_tasks_does_not_loop() {
        let pool = [task("a", Some("b")), task("b", Some("a"))];
        let real = vec![task("story", Some("a"))];

        let got = rows(real, &pool, &[]);
        assert_eq!(got.len(), 3, "{got:?}");
        assert_eq!(got.iter().filter(|(_, _, context)| !context).count(), 1);
    }
}

#[cfg(test)]
mod project_tests {
    use super::{by_project, section_rows, with_member_projects};
    use okena_core::tasks::{
        GroupAxis, GroupRole, GroupStage, MemberGroup, Task, TaskGroup, TaskId, TaskKind, TaskState,
    };
    use std::collections::HashSet;

    fn task(id: &str, parent: Option<&str>, project: Option<&str>) -> Task {
        Task {
            id: TaskId::new("linear", id),
            display_key: id.to_uppercase(),
            title: format!("Task {id}"),
            description: None,
            state: TaskState::Todo,
            state_name: "Todo".into(),
            url: String::new(),
            branch_name: String::new(),
            updated_at: String::new(),
            kind: TaskKind::Task,
            parent_id: parent.map(str::to_string),
            parent_key: parent.map(str::to_uppercase),
            labels: Vec::new(),
            groups: project
                .map(|p| TaskGroup::new(GroupAxis::Project, p, p.to_uppercase()))
                .into_iter()
                .collect(),
        }
    }

    fn in_milestone(mut task: Task, milestone: &str) -> Task {
        task.groups
            .push(TaskGroup::new(GroupAxis::Milestone, milestone, milestone));
        task
    }

    /// (project, its count, [(milestone, task ids)])
    type Shape = Vec<(Option<String>, usize, Vec<(Option<String>, Vec<String>)>)>;

    fn shape(tasks: Vec<Task>) -> Shape {
        let rows = section_rows(tasks, Vec::new(), |_| None, &Default::default());
        by_project(rows)
            .ok()
            .expect("some task is in a project")
            .into_iter()
            .map(|g| {
                (
                    g.project.map(|p| p.id),
                    g.count,
                    g.milestones
                        .into_iter()
                        .map(|m| {
                            (
                                m.milestone.map(|m| m.id),
                                m.rows.into_iter().map(|r| r.task.id.external_id).collect(),
                            )
                        })
                        .collect(),
                )
            })
            .collect()
    }

    fn ids(ids: &[&str]) -> Vec<String> {
        ids.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn tasks_gather_under_their_project_in_first_seen_order_with_unfiled_last() {
        let got = shape(vec![
            task("a", None, Some("p2")),
            task("b", None, None),
            task("c", None, Some("p1")),
            task("d", None, Some("p2")),
        ]);
        assert_eq!(
            got,
            [
                (Some("p2".into()), 2, vec![(None, ids(&["a", "d"]))]),
                (Some("p1".into()), 1, vec![(None, ids(&["c"]))]),
                (None, 1, vec![(None, ids(&["b"]))]),
            ]
        );
    }

    #[test]
    fn a_subtree_stays_whole_under_its_parents_project() {
        // The child is filed elsewhere, and the parent tree still wins.
        let got = shape(vec![
            task("epic", None, Some("p1")),
            task("child", Some("epic"), Some("p2")),
        ]);
        assert_eq!(
            got,
            [(Some("p1".into()), 2, vec![(None, ids(&["epic", "child"]))])]
        );
    }

    #[test]
    fn a_parent_in_no_project_follows_its_first_child_that_has_one() {
        let got = shape(vec![
            task("epic", None, None),
            task("child", Some("epic"), Some("p1")),
        ]);
        assert_eq!(got[0].0.as_deref(), Some("p1"));
        assert_eq!(got.len(), 1);
    }

    #[test]
    fn a_projects_tasks_split_by_milestone_with_the_rest_last() {
        let got = shape(vec![
            task("loose", None, Some("p1")),
            in_milestone(task("b1", None, Some("p1")), "beta"),
            in_milestone(task("a1", None, Some("p1")), "alpha"),
            in_milestone(task("b2", None, Some("p1")), "beta"),
        ]);
        assert_eq!(
            got,
            [(
                Some("p1".into()),
                4,
                vec![
                    (Some("beta".into()), ids(&["b1", "b2"])),
                    (Some("alpha".into()), ids(&["a1"])),
                    (None, ids(&["loose"])),
                ]
            )]
        );
    }

    #[test]
    fn a_context_ancestor_is_shown_but_not_counted() {
        let parent = task("epic", None, Some("p1"));
        let rows = section_rows(
            vec![task("child", Some("epic"), Some("p1"))],
            Vec::new(),
            |id| (id == "epic").then_some(&parent),
            &Default::default(),
        );
        let groups = by_project(rows).ok().expect("in a project");
        assert_eq!(groups[0].count, 1);
        assert_eq!(groups[0].milestones[0].rows.len(), 2);
    }

    #[test]
    fn the_rest_of_a_project_joins_as_context_under_a_parent_that_is_here() {
        let rows = section_rows(
            vec![task("mine", None, Some("p1"))],
            vec![
                task("theirs", Some("mine"), Some("p1")),
                task("other", None, Some("p1")),
                // Already one of the section's own: not shown twice.
                task("mine", None, Some("p1")),
            ],
            |_| None,
            &Default::default(),
        );
        let got: Vec<(&str, usize, bool)> = rows
            .iter()
            .map(|r| (r.task.id.external_id.as_str(), r.depth, r.context))
            .collect();
        assert_eq!(
            got,
            [("mine", 0, false), ("theirs", 1, true), ("other", 0, true)]
        );
    }

    #[test]
    fn with_no_project_anywhere_there_is_nothing_to_head() {
        let rows = section_rows(
            vec![task("a", None, None), task("b", None, None)],
            Vec::new(),
            |_| None,
            &Default::default(),
        );
        assert_eq!(by_project(rows).err().map(|rows| rows.len()), Some(2));
    }

    fn member(id: &str, role: GroupRole, stage: GroupStage, updated_at: &str) -> MemberGroup {
        MemberGroup {
            group: TaskGroup::new(GroupAxis::Project, id, id.to_uppercase()),
            role,
            stage,
            updated_at: updated_at.into(),
            teams: Vec::new(),
        }
    }

    /// (project, role, count, row ids)
    type Merged = Vec<(Option<String>, Option<GroupRole>, usize, Vec<String>)>;

    fn merged(
        tasks: Vec<Task>,
        members: &[MemberGroup],
        elsewhere: &[&str],
    ) -> Option<Merged> {
        let rows = section_rows(tasks, Vec::new(), |_| None, &Default::default());
        let elsewhere: HashSet<String> = elsewhere.iter().map(|s| s.to_string()).collect();
        with_member_projects(by_project(rows), members, &elsewhere)
            .ok()
            .map(|groups| {
                groups
                    .into_iter()
                    .map(|g| {
                        (
                            g.project.map(|p| p.id),
                            g.role,
                            g.count,
                            g.milestones
                                .into_iter()
                                .flat_map(|m| m.rows)
                                .map(|r| r.task.id.external_id)
                                .collect(),
                        )
                    })
                    .collect()
            })
    }

    #[test]
    fn your_projects_without_your_tasks_get_empty_headings_after_the_rest() {
        let got = merged(
            vec![task("a", None, Some("p1")), task("b", None, None)],
            &[
                member("quiet", GroupRole::Member, GroupStage::Planned, "2026-12-10T00:00:00Z"),
                member("busy", GroupRole::Lead, GroupStage::Started, "2026-12-01T00:00:00Z"),
            ],
            &[],
        )
        .expect("headed");
        assert_eq!(
            got,
            [
                (Some("p1".into()), None, 1, ids(&["a"])),
                (Some("busy".into()), Some(GroupRole::Lead), 0, vec![]),
                (Some("quiet".into()), Some(GroupRole::Member), 0, vec![]),
                (None, None, 1, ids(&["b"])),
            ]
        );
    }

    #[test]
    fn a_project_with_your_tasks_that_is_also_yours_is_marked_not_repeated() {
        let got = merged(
            vec![task("a", None, Some("p1"))],
            &[member("p1", GroupRole::Lead, GroupStage::Started, "")],
            &[],
        )
        .expect("headed");
        assert_eq!(got, [(Some("p1".into()), Some(GroupRole::Lead), 1, ids(&["a"]))]);
    }

    #[test]
    fn a_project_headed_in_the_other_section_is_not_added_empty() {
        let got = merged(
            vec![task("a", None, Some("p1"))],
            &[member("p2", GroupRole::Member, GroupStage::Started, "")],
            &["p2"],
        )
        .expect("headed");
        assert_eq!(got, [(Some("p1".into()), None, 1, ids(&["a"]))]);
    }

    #[test]
    fn with_no_tasks_at_all_your_projects_are_still_listed() {
        let got = merged(
            Vec::new(),
            &[member("p1", GroupRole::Member, GroupStage::Started, "")],
            &[],
        )
        .expect("headed");
        assert_eq!(got, [(Some("p1".into()), Some(GroupRole::Member), 0, vec![])]);
    }

    #[test]
    fn unfiled_tasks_and_no_projects_of_yours_stay_unheaded() {
        assert!(merged(vec![task("a", None, None)], &[], &[]).is_none());
        let only_elsewhere = [member("p1", GroupRole::Member, GroupStage::Started, "")];
        assert!(merged(vec![task("a", None, None)], &only_elsewhere, &["p1"]).is_none());
    }

    #[test]
    fn unfiled_tasks_go_last_under_no_project_beside_your_projects() {
        let got = merged(
            vec![task("a", None, None)],
            &[member("p1", GroupRole::Member, GroupStage::Started, "")],
            &[],
        )
        .expect("headed");
        assert_eq!(
            got,
            [
                (Some("p1".into()), Some(GroupRole::Member), 0, vec![]),
                (None, None, 1, ids(&["a"])),
            ]
        );
    }
}
