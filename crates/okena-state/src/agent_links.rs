//! Which repos and worktrees an agent session works in.
//!
//! A session is a project of its own, rooted above the repos, so nothing in
//! its path says where its work lands. It is tied to repos two ways: a task
//! session owns every worktree that works on one of its tasks, and a session
//! with no worktree of its own — a coordinator over picked tasks — records
//! the repos it was given in `repo_ids`. The projects a session was merely
//! handed context from (`context_projects`) are not a link.
//!
//! One definition for every place that asks, so the session panel's WORKTREES
//! list and the sidebar's tree cannot disagree about where an agent works.

use crate::{AgentSortMode, ProjectData, agent_order};
use okena_core::tasks::TaskRef;
use std::collections::{HashMap, HashSet};

/// Whether `candidate` works on any of the session's tasks, and isn't the
/// session itself.
///
/// Every task on both sides counts: a session started on several picked tasks
/// owns the worktrees of its second and later tasks too. Matched on the
/// provider's own task id rather than the display key, which changes when an
/// issue moves team and would silently drop the worktrees.
pub fn is_related<'a>(
    session_id: &str,
    session_tasks: &[String],
    candidate_id: &str,
    mut candidate_tasks: impl Iterator<Item = &'a TaskRef>,
) -> bool {
    candidate_id != session_id && candidate_tasks.any(|t| session_tasks.contains(&t.id.external_id))
}

/// Where each agent session sits among the repos, by session project id.
///
/// Every list is in display order: live sessions first, in the order asked
/// for, then closed ones, most recently closed first. A session appears under
/// every worktree it relates to, and under every repo it was given when it
/// relates to none.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SessionPlacement {
    by_worktree: HashMap<String, Vec<String>>,
    by_repo: HashMap<String, Vec<String>>,
    /// The live sessions in the pinned tier, as the Agents list has them.
    pinned: HashSet<String>,
}

impl SessionPlacement {
    /// Sessions working in the worktree `worktree_id`.
    pub fn for_worktree(&self, worktree_id: &str) -> &[String] {
        self.by_worktree
            .get(worktree_id)
            .map_or(&[], |v| v.as_slice())
    }

    /// Sessions sitting directly under the repo `repo_id`: ones given it in
    /// `repo_ids` that have no worktree of their own.
    pub fn for_repo(&self, repo_id: &str) -> &[String] {
        self.by_repo.get(repo_id).map_or(&[], |v| v.as_slice())
    }

    /// Whether `session_id` is in the Agents list's pinned tier: a top-level
    /// agent that is pinned, or a sub-agent of one.
    pub fn is_pinned(&self, session_id: &str) -> bool {
        self.pinned.contains(session_id)
    }

    /// Whether `session_id` is placed under anything.
    pub fn contains(&self, session_id: &str) -> bool {
        self.by_worktree
            .values()
            .chain(self.by_repo.values())
            .any(|ids| ids.iter().any(|id| id == session_id))
    }

    /// Whether no session is placed anywhere.
    pub fn is_empty(&self) -> bool {
        self.by_worktree.is_empty() && self.by_repo.is_empty()
    }
}

/// Place every agent session in `projects` under the worktrees and repos it
/// works in. Sessions linked to neither are left out.
///
/// The live sessions are ordered as the Agents list orders them
/// (`agent_order`): pinned ones first as arranged in `project_order`, the rest
/// by `live_order`, a sub-agent right after its parent. So a worktree's agents
/// read in the same order in both lists.
pub fn place_sessions(
    projects: &[ProjectData],
    project_order: &[String],
    live_order: AgentSortMode,
) -> SessionPlacement {
    let (live, mut closed): (Vec<&ProjectData>, Vec<&ProjectData>) = projects
        .iter()
        .filter(|p| p.worktree_info.is_none() && p.agent_role().is_some())
        .partition(|p| p.closed_at.is_none());
    closed.sort_by(|a, b| {
        b.closed_at
            .cmp(&a.closed_at)
            .then_with(|| a.name.cmp(&b.name))
    });
    let by_id: HashMap<&str, &ProjectData> = live.iter().map(|p| (p.id.as_str(), *p)).collect();
    let ordered = agent_order::order_live(&live, project_order, live_order);
    let pinned: HashSet<String> = ordered
        .iter()
        .filter(|placed| placed.pinned)
        .map(|placed| placed.id.clone())
        .collect();
    let sessions: Vec<&ProjectData> = ordered
        .iter()
        .filter_map(|placed| by_id.get(placed.id.as_str()).copied())
        .chain(closed)
        .collect();

    let worktrees: Vec<&ProjectData> = projects
        .iter()
        .filter(|p| p.worktree_info.is_some())
        .collect();

    let mut placement = SessionPlacement {
        pinned,
        ..Default::default()
    };
    for session in sessions {
        let tasks: Vec<String> = session
            .linked_tasks()
            .map(|t| t.id.external_id.clone())
            .collect();
        let mut related = false;
        if !tasks.is_empty() {
            for wt in &worktrees {
                if is_related(&session.id, &tasks, &wt.id, wt.linked_tasks()) {
                    related = true;
                    placement
                        .by_worktree
                        .entry(wt.id.clone())
                        .or_default()
                        .push(session.id.clone());
                }
            }
        }
        // Only a session with no worktree sits directly under a repo: one
        // with a worktree is already shown where its work is.
        if !related {
            for repo_id in &session.repo_ids {
                let under = placement.by_repo.entry(repo_id.clone()).or_default();
                if !under.contains(&session.id) {
                    under.push(session.id.clone());
                }
            }
        }
    }
    placement
}

/// The repos an agent session works in, as project ids, first the one it is
/// most about: the repos of the worktrees on its tasks, then the repos it was
/// given in `repo_ids`, and failing both the repo it runs in.
///
/// What the Agents list groups a session under and names on its card. The
/// last rule is for sessions started in a repo's own checkout (a scheduled
/// job, the orchestrator), which carry no task and no `repo_ids`. Only repos
/// on the session's own machine count: two machines can hold the same path.
pub fn session_repos(session: &ProjectData, projects: &[ProjectData]) -> Vec<String> {
    let machine = |id: &str| {
        id.strip_prefix("remote:")
            .and_then(|rest| rest.split_once(':'))
            .map(|(connection, _)| connection.to_string())
    };
    let here = machine(&session.id);
    let is_repo = |p: &ProjectData| {
        p.worktree_info.is_none() && p.agent_role().is_none() && machine(&p.id) == here
    };
    let tasks: Vec<String> = session
        .linked_tasks()
        .map(|t| t.id.external_id.clone())
        .collect();
    let mut repos: Vec<String> = Vec::new();
    let add = |repos: &mut Vec<String>, id: &str| {
        if !repos.iter().any(|r| r == id) {
            repos.push(id.to_string());
        }
    };
    if !tasks.is_empty() {
        for wt in projects.iter().filter(|p| p.worktree_info.is_some()) {
            if is_related(&session.id, &tasks, &wt.id, wt.linked_tasks())
                && let Some(info) = &wt.worktree_info
                && projects
                    .iter()
                    .any(|p| p.id == info.parent_project_id && is_repo(p))
            {
                add(&mut repos, &info.parent_project_id);
            }
        }
    }
    for id in &session.repo_ids {
        if projects.iter().any(|p| &p.id == id && is_repo(p)) {
            add(&mut repos, id);
        }
    }
    if repos.is_empty() {
        let path = session.path.trim_end_matches('/');
        // The checkout it runs in: the repo itself, or a worktree of it.
        let home = projects.iter().find_map(|p| {
            if p.id == session.id || p.path.trim_end_matches('/') != path || machine(&p.id) != here {
                return None;
            }
            match &p.worktree_info {
                Some(info) => Some(info.parent_project_id.clone()),
                None if is_repo(p) => Some(p.id.clone()),
                None => None,
            }
        });
        if let Some(id) = home
            && projects.iter().any(|p| p.id == id && is_repo(p))
        {
            add(&mut repos, &id);
        }
    }
    repos
}

#[cfg(test)]
mod tests {
    use super::{is_related, place_sessions, session_repos};
    use crate::{AgentSortMode, ProjectData};
    use okena_core::tasks::{TaskId, TaskRef};

    fn task(external: &str, key: &str) -> TaskRef {
        TaskRef {
            id: TaskId::new("linear", external),
            display_key: key.to_string(),
            title: "Title".to_string(),
            url: "http://x".to_string(),
            parent_id: None,
            parent_key: None,
        }
    }

    fn ids(v: &[&str]) -> Vec<String> {
        v.iter().map(|s| s.to_string()).collect()
    }

    fn task_json(external: &str) -> serde_json::Value {
        serde_json::json!({
            "id": { "provider": "linear", "external_id": external },
            "display_key": external.to_uppercase(), "title": "t", "url": "http://x",
        })
    }

    fn repo(id: &str) -> ProjectData {
        serde_json::from_value(serde_json::json!({ "id": id, "name": id, "path": "/r" })).unwrap()
    }

    fn worktree(id: &str, parent: &str, tasks: &[&str]) -> ProjectData {
        let mut p: ProjectData = serde_json::from_value(serde_json::json!({
            "id": id, "name": id, "path": "/r/wt",
            "worktree_info": {
                "parent_project_id": parent, "color_override": null,
                "main_repo_path": "/r", "worktree_path": "/r/wt", "branch_name": id,
            },
        }))
        .unwrap();
        let mut refs = tasks
            .iter()
            .map(|t| serde_json::from_value(task_json(t)).unwrap());
        p.task_ref = refs.next();
        p.also_tasks = refs.collect();
        p
    }

    /// A task session on `tasks` (its own first, then the others picked
    /// with it).
    fn session(id: &str, tasks: &[&str]) -> ProjectData {
        let mut p: ProjectData = serde_json::from_value(serde_json::json!({
            "id": id, "name": id, "path": "/projects",
        }))
        .unwrap();
        let mut refs = tasks
            .iter()
            .map(|t| serde_json::from_value(task_json(t)).unwrap());
        p.task_ref = refs.next();
        p.also_tasks = refs.collect();
        p
    }

    fn custom(id: &str) -> ProjectData {
        serde_json::from_value(serde_json::json!({
            "id": id, "name": id, "path": "/projects", "custom_session": "goal",
        }))
        .unwrap()
    }

    #[test]
    fn a_worktree_on_the_same_task_is_related() {
        assert!(is_related(
            "s1",
            &ids(&["u1"]),
            "wt1",
            [task("u1", "QBL-1")].iter()
        ));
    }

    #[test]
    fn a_worktree_on_a_sessions_second_task_is_related() {
        // A session started on two picked tasks: the worktree Start work made
        // for the second one is as much this session's as the first's.
        assert!(is_related(
            "s1",
            &ids(&["u1", "u2"]),
            "wt2",
            [task("u2", "QBL-2")].iter()
        ));
        // And a worktree covering several tasks matches on any of them.
        assert!(is_related(
            "s1",
            &ids(&["u2"]),
            "wt1",
            [task("u1", "QBL-1"), task("u2", "QBL-2")].iter()
        ));
    }

    #[test]
    fn the_session_is_not_related_to_itself() {
        // It carries the same task as its worktrees, so it would otherwise
        // list itself as one of its own checkouts.
        assert!(!is_related(
            "s1",
            &ids(&["u1"]),
            "s1",
            [task("u1", "QBL-1")].iter()
        ));
    }

    #[test]
    fn a_different_task_is_not_related() {
        assert!(!is_related(
            "s1",
            &ids(&["u1", "u2"]),
            "wt1",
            [task("u9", "QBL-9")].iter()
        ));
    }

    #[test]
    fn an_unlinked_project_is_not_related() {
        assert!(!is_related("s1", &ids(&["u1"]), "p1", std::iter::empty()));
    }

    #[test]
    fn matching_is_by_provider_id_not_display_key() {
        // The display key changes when an issue moves team; the provider id
        // does not. Matching on the key would silently drop the worktrees.
        let mut moved = task("u1", "NEW-7");
        moved.title = "Moved".to_string();
        assert!(is_related("s1", &ids(&["u1"]), "wt1", [moved].iter()));
    }

    #[test]
    fn a_session_sits_under_the_worktree_on_its_task() {
        let projects = vec![
            repo("okena"),
            worktree("wt1", "okena", &["u1"]),
            session("s1", &["u1"]),
        ];
        let placed = place_sessions(&projects, &[], AgentSortMode::Activity);
        assert_eq!(placed.for_worktree("wt1"), ["s1"]);
        // Not also under the repo: it is shown where its work is.
        assert!(placed.for_repo("okena").is_empty());
    }

    #[test]
    fn a_session_sits_under_the_worktree_of_its_second_task() {
        let projects = vec![
            worktree("wt2", "okena", &["u2"]),
            session("s1", &["u1", "u2"]),
        ];
        let placed = place_sessions(&projects, &[], AgentSortMode::Activity);
        assert_eq!(placed.for_worktree("wt2"), ["s1"]);
    }

    #[test]
    fn a_session_with_worktrees_in_two_repos_sits_under_both() {
        let projects = vec![
            worktree("wt-a", "repo-a", &["u1"]),
            worktree("wt-b", "repo-b", &["u2"]),
            session("s1", &["u1", "u2"]),
        ];
        let placed = place_sessions(&projects, &[], AgentSortMode::Activity);
        assert_eq!(placed.for_worktree("wt-a"), ["s1"]);
        assert_eq!(placed.for_worktree("wt-b"), ["s1"]);
    }

    #[test]
    fn a_worktree_shared_by_two_sessions_shows_both() {
        let mut older = session("s-old", &["u1"]);
        older.last_activity_at = Some(10);
        let mut newer = session("s-new", &["u1"]);
        newer.last_activity_at = Some(20);
        let projects = vec![worktree("wt1", "okena", &["u1"]), older, newer];
        let placed = place_sessions(&projects, &[], AgentSortMode::Activity);
        // Two agents on one task are one group, under the one started first,
        // however recently the other was active.
        assert_eq!(placed.for_worktree("wt1"), ["s-old", "s-new"]);
    }

    #[test]
    fn a_coordinator_with_no_worktree_sits_under_each_repo_it_was_given() {
        let mut coordinator = custom("coord");
        coordinator.repo_ids = ids(&["repo-a", "repo-b"]);
        let projects = vec![repo("repo-a"), repo("repo-b"), coordinator];
        let placed = place_sessions(&projects, &[], AgentSortMode::Activity);
        assert_eq!(placed.for_repo("repo-a"), ["coord"]);
        assert_eq!(placed.for_repo("repo-b"), ["coord"]);
    }

    #[test]
    fn a_session_with_a_worktree_is_not_repeated_under_its_repo_ids() {
        let mut s = session("s1", &["u1"]);
        s.repo_ids = ids(&["okena"]);
        let projects = vec![worktree("wt1", "okena", &["u1"]), s];
        let placed = place_sessions(&projects, &[], AgentSortMode::Activity);
        assert_eq!(placed.for_worktree("wt1"), ["s1"]);
        assert!(placed.for_repo("okena").is_empty());
    }

    #[test]
    fn context_projects_are_not_a_link() {
        let mut s = custom("spec");
        s.context_projects = ids(&["okena"]);
        let projects = vec![repo("okena"), s];
        let placed = place_sessions(&projects, &[], AgentSortMode::Activity);
        assert!(placed.for_repo("okena").is_empty());
        assert!(
            placed.is_empty(),
            "a session with neither link is not placed"
        );
    }

    #[test]
    fn a_worktree_carrying_a_task_with_no_session_has_no_agents() {
        let projects = vec![
            worktree("wt1", "okena", &["u1"]),
            session("s1", &["u9"]),
            repo("okena"),
        ];
        let placed = place_sessions(&projects, &[], AgentSortMode::Activity);
        assert!(placed.for_worktree("wt1").is_empty());
        assert!(placed.is_empty());
    }

    #[test]
    fn closed_sessions_follow_live_ones_newest_closed_first() {
        // Each on a task of its own, all in one worktree: not one group.
        let mut closed_old = session("closed-old", &["u1"]);
        closed_old.closed_at = Some(100);
        let mut closed_new = session("closed-new", &["u2"]);
        closed_new.closed_at = Some(300);
        let mut live_idle = session("live-idle", &["u3"]);
        live_idle.last_activity_at = None;
        let mut live_busy = session("live-busy", &["u4"]);
        live_busy.last_activity_at = Some(50);
        let projects = vec![
            closed_old,
            live_idle,
            worktree("wt1", "okena", &["u1", "u2", "u3", "u4"]),
            closed_new,
            live_busy,
        ];
        let placed = place_sessions(&projects, &[], AgentSortMode::Activity);
        assert_eq!(
            placed.for_worktree("wt1"),
            ["live-busy", "live-idle", "closed-new", "closed-old"]
        );
        let by_name = place_sessions(&projects, &[], AgentSortMode::Name);
        assert_eq!(
            by_name.for_worktree("wt1"),
            ["live-busy", "live-idle", "closed-new", "closed-old"]
        );
    }

    #[test]
    fn pinned_sessions_lead_a_worktrees_agents_as_they_lead_the_agents_list() {
        // Three sessions share the worktree. `quiet` and `old` are pinned and
        // arranged quiet-then-old; `busy` is the most recent and not pinned.
        // Each on a task of its own, so none is grouped under another.
        let mut busy = session("busy", &["u1"]);
        busy.last_activity_at = Some(90);
        let mut old = session("old", &["u2"]);
        old.last_activity_at = Some(50);
        old.pinned = true;
        let mut quiet = session("quiet", &["u3"]);
        quiet.last_activity_at = Some(10);
        quiet.pinned = true;
        let mut closed = session("closed", &["u4"]);
        closed.closed_at = Some(5);
        closed.pinned = true;
        let projects = vec![
            busy,
            closed,
            old,
            worktree("wt1", "okena", &["u1", "u2", "u3", "u4"]),
            quiet,
        ];
        let arranged = ids(&["quiet", "busy", "old"]);
        for mode in [AgentSortMode::Activity, AgentSortMode::Name] {
            // A pin is for live work: the closed session stays in the history.
            assert_eq!(
                place_sessions(&projects, &arranged, mode).for_worktree("wt1"),
                ["quiet", "old", "busy", "closed"],
                "{mode:?}"
            );
            let placed = place_sessions(&projects, &arranged, mode);
            let pins: Vec<bool> = ["quiet", "old", "busy", "closed"]
                .iter()
                .map(|id| placed.is_pinned(id))
                .collect();
            assert_eq!(pins, [true, true, false, false]);
        }
    }

    #[test]
    fn a_sessions_repos_come_from_its_worktrees_then_its_given_repos() {
        let mut given = session("s2", &[]);
        given.repo_ids = ids(&["web"]);
        let projects = vec![
            repo("okena"),
            repo("web"),
            worktree("wt1", "okena", &["u1"]),
            session("s1", &["u1"]),
            given,
        ];
        assert_eq!(session_repos(&projects[3], &projects), ["okena"]);
        assert_eq!(session_repos(&projects[4], &projects), ["web"]);
    }

    #[test]
    fn a_session_without_links_belongs_to_the_checkout_it_runs_in() {
        let mut job = custom("job");
        job.path = "/r".to_string();
        let mut in_worktree = custom("fix");
        in_worktree.path = "/r/wt".to_string();
        let mut nowhere = custom("free");
        nowhere.path = "/elsewhere".to_string();
        let projects = vec![
            repo("okena"),
            worktree("wt1", "okena", &[]),
            job,
            in_worktree,
            nowhere,
        ];
        assert_eq!(session_repos(&projects[2], &projects), ["okena"]);
        assert_eq!(session_repos(&projects[3], &projects), ["okena"]);
        assert!(session_repos(&projects[4], &projects).is_empty());
    }

    #[test]
    fn a_repo_on_another_machine_is_not_a_sessions_checkout() {
        let mut remote_job = custom("remote:box:job");
        remote_job.path = "/r".to_string();
        let projects = vec![repo("okena"), remote_job];
        assert!(session_repos(&projects[1], &projects).is_empty());
    }
}
