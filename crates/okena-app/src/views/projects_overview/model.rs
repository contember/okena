//! What each card of the Projects overview says, independent of drawing it.
//!
//! One card per repository the window shows. Worktrees and agent sessions are
//! projects of their own in okena; here they are folded into the repository
//! they belong to, and the same repository checked out on several machines
//! (this one and a devbox, say) is folded into one card too, so one real
//! project is one card. Everything is read from
//! the workspace mirror the daemon keeps up to date — git status, PRs, CI and
//! agent activity all arrive on its snapshot — plus, for "your own" pull
//! requests, the GitHub login the page asked the local daemon for once.

use crate::views::components::agent_state::session_state;
use crate::views::host_route::connection_of;
use crate::views::project_info::GitFacts;
use crate::workspace::state::active_agents::{
    ActiveAgent, CARD_RECENT_CAP, DEFAULT_IDLE_CUTOFF_MS, pick_for_card,
};
use crate::workspace::state::agent_links::{place_sessions, session_repos};
use crate::workspace::state::{AgentSortMode, ProjectData, WindowId, Workspace};
use okena_core::agent_activity::AgentActivity;
use okena_core::api::{
    ApiGitStatus, CiCheckSummary, CiStatus, MergeState, PrInfo, PrState, RepoPullRequest,
    ReviewDecision,
};
use okena_transport::client::LOCAL_DAEMON_CONNECTION_ID;
use okena_workspace::visibility::compute_visible_projects;
use std::collections::HashSet;

/// One repository and the checkouts of it the window shows: the ids a card
/// is made of, before anything is read about them.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardMembers {
    /// The checkout the card opens and takes its git facts from: the one on
    /// this machine when there is one, else the first listed.
    pub repo_id: String,
    /// Every machine's checkout of the repository, `repo_id` first.
    pub repo_ids: Vec<String>,
    /// Their worktrees that are not hidden in this window, in sidebar order.
    /// Not listed on the card; the search island matches them.
    pub worktree_ids: Vec<String>,
}

/// The repositories the Projects overview gives a card, in the order the
/// overview lists them.
///
/// The same filtering the column overview had — the active space, the
/// window's folder filter, its hidden set — through
/// [`compute_visible_projects`], then only the repositories are kept: a
/// worktree is listed on its repository's card, and an agent session on the
/// card of the repository it works in. A repository hidden in the window gets
/// no card, even when some of its worktrees are shown.
///
/// Repositories of the same name on different machines share a card, unless
/// their GitHub repositories are known and differ ([`github_repo`]).
pub fn card_members(ws: &Workspace, window_id: WindowId) -> Vec<CardMembers> {
    let data = ws.data();
    let Some(window) = data.window(window_id) else {
        return Vec::new();
    };
    // The cards are the projects overview whatever the window's last overview
    // was, and have nothing to do with terminals.
    let mut window = window.clone();
    window.agents_overview = false;
    let visible =
        compute_visible_projects(data, None, false, false, false, &window, ws.active_space());
    let shown: HashSet<&str> = visible.iter().map(|p| p.id.as_str()).collect();

    struct Group {
        name: String,
        github: Option<String>,
        members: CardMembers,
    }
    let mut groups: Vec<Group> = Vec::new();
    for repo in visible.iter().filter(|p| is_repository(p)) {
        let name = repo.name.to_lowercase();
        let github = ws
            .remote_snapshot(&repo.id)
            .and_then(|s| s.git_status.as_ref())
            .and_then(github_repo);
        let worktrees = repo
            .worktree_ids
            .iter()
            .filter(|id| shown.contains(id.as_str()))
            .cloned();
        let same = groups.iter_mut().find(|g| {
            g.name == name
                && match (&g.github, &github) {
                    (Some(a), Some(b)) => a == b,
                    _ => true,
                }
        });
        match same {
            Some(group) => {
                if group.github.is_none() {
                    group.github = github;
                }
                group.members.repo_ids.push(repo.id.clone());
                group.members.worktree_ids.extend(worktrees);
            }
            None => groups.push(Group {
                name,
                github,
                members: CardMembers {
                    repo_id: repo.id.clone(),
                    repo_ids: vec![repo.id.clone()],
                    worktree_ids: worktrees.collect(),
                },
            }),
        }
    }
    groups
        .into_iter()
        .map(|g| {
            let mut members = g.members;
            // This machine's checkout leads.
            if let Some(i) = members
                .repo_ids
                .iter()
                .position(|id| machine_of(id) == LOCAL_DAEMON_CONNECTION_ID)
            {
                let local = members.repo_ids.remove(i);
                members.repo_ids.insert(0, local);
            }
            members.repo_id = members.repo_ids[0].clone();
            members
        })
        .collect()
}

/// The connection a project lives on: a remote machine's id, or the local
/// daemon's for this machine's projects.
pub fn machine_of(project_id: &str) -> &str {
    connection_of(project_id).unwrap_or(LOCAL_DAEMON_CONNECTION_ID)
}

/// The GitHub repository a checkout belongs to, as `owner/repo` in lower
/// case, read off the pull request links its status carries. `None` when it
/// carries none (no PR open, not on github.com, or no poll answered yet).
pub fn github_repo(git: &ApiGitStatus) -> Option<String> {
    git.pr_info
        .iter()
        .map(|pr| pr.url.as_str())
        .chain(
            git.repo_pull_requests
                .iter()
                .flatten()
                .map(|p| p.pr.url.as_str()),
        )
        .find_map(|url| {
            let rest = url.split_once("github.com/")?.1;
            let mut parts = rest.split('/');
            let (owner, repo) = (parts.next()?, parts.next()?);
            (!owner.is_empty() && !repo.is_empty())
                .then(|| format!("{owner}/{repo}").to_lowercase())
        })
}

/// A top-level project: neither a worktree nor any kind of agent session.
fn is_repository(p: &ProjectData) -> bool {
    p.worktree_info.is_none() && p.agent_role().is_none() && !p.is_any_agent_session()
}

/// Everything one card shows.
#[derive(Clone, Debug)]
pub struct ProjectCard {
    pub project_id: String,
    pub name: String,
    /// Where the repository is checked out, one per machine, the card's own
    /// (`project_id`) first.
    pub checkouts: Vec<CardCheckout>,
    /// The repository's own checkout: branch, divergence, diff, its branch's
    /// PR.
    pub git: GitFacts,
    /// Its branch's PR, whole, for the CI chip's checks list.
    pub pr_info: Option<PrInfo>,
    /// Its branch's CI rollup.
    pub ci: Option<CiCheckSummary>,
    /// What wants you, most urgent first. Empty when nothing does.
    pub attention: Vec<Attention>,
    /// Every open session working in the repository or any of its
    /// worktrees, on any machine: the first [`agents_shown`] are what the
    /// card lists ([`pick_for_card`]: live ones wanting you first, then
    /// recent ones), the rest are older and wait behind its footer.
    ///
    /// [`agents_shown`]: ProjectCard::agents_shown
    pub agents: Vec<CardAgent>,
    /// How many of `agents` the card lists outright.
    pub agents_shown: usize,
    /// The repository's open pull requests, yours first. `None` when there
    /// is no list: not on github.com, no token, or no poll answered yet.
    pub pull_requests: Option<Vec<CardPullRequest>>,
    /// Where sections added later go.
    pub extras: CardExtras,
}

/// Room for what a card will show beyond today's sections — the merge queue,
/// the skills detected in the repository, its project map — so each slots in
/// as a field here and a block in `render_card_extras` without restructuring
/// the card. Empty today.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CardExtras {}

/// One agent session on a card.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardAgent {
    pub project_id: String,
    pub name: String,
    pub state: AgentActivity,
    /// The task it is on, as `KEY — title`, when it is linked to one.
    pub task: Option<String>,
    /// The worktree it works in, by name; `None` for the repository itself.
    pub checkout: Option<String>,
    /// The connection it runs on (see [`machine_of`]).
    pub machine: String,
    /// What it last said it is doing.
    pub status: Option<String>,
    /// Unix millis of its last meaningful activity, when one was recorded.
    pub last_activity_at: Option<u64>,
}

impl CardAgent {
    /// Whether anything runs in the session.
    pub fn running(&self) -> bool {
        self.state != AgentActivity::Stopped
    }
}

/// One machine's checkout of the repository.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CardCheckout {
    pub project_id: String,
    /// The connection it lives on (see [`machine_of`]).
    pub machine: String,
    pub path: String,
    pub branch: Option<String>,
}

impl ProjectCard {
    /// Whether the repository is checked out on more than one machine, so
    /// each agent row says which one it is on.
    pub fn spans_machines(&self) -> bool {
        self.checkouts
            .iter()
            .any(|c| c.machine != self.checkouts[0].machine)
    }

    /// The agents the card lists outright.
    pub fn shown_agents(&self) -> &[CardAgent] {
        &self.agents[..self.agents_shown]
    }

    /// The agents behind the card's "older agents" footer.
    pub fn older_agents(&self) -> &[CardAgent] {
        &self.agents[self.agents_shown..]
    }
}

/// One open pull request of the repository.
#[derive(Clone, Debug)]
pub struct CardPullRequest {
    pub pr: RepoPullRequest,
    /// Opened by the GitHub account the local daemon's `gh` is logged in as.
    pub mine: bool,
    /// Opened from a branch checked out in the repository or one of its
    /// worktrees.
    pub from_here: bool,
}

/// Something on a card that wants you.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Attention {
    /// An agent session waiting on you (a question, a permission prompt, work
    /// to review, a blocker) or saying it is done.
    Agent {
        project_id: String,
        name: String,
        state: AgentActivity,
    },
    /// A pull request of yours, or from one of this repository's checkouts,
    /// that cannot merge as it is.
    PullRequest {
        number: u32,
        title: String,
        url: String,
        problems: Vec<PrProblem>,
    },
}

/// Why a pull request cannot merge as it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PrProblem {
    /// This many checks failed.
    ChecksFailing(usize),
    Conflicts,
    ChangesRequested,
}

impl PrProblem {
    pub fn label(self) -> String {
        match self {
            PrProblem::ChecksFailing(n) => format!("{n} failing"),
            PrProblem::Conflicts => "conflicts".to_string(),
            PrProblem::ChangesRequested => "changes requested".to_string(),
        }
    }
}

/// Whether an agent in `state` goes into the card's "needs attention": what
/// Home calls needing you (`AgentActivity::wants_attention`), and an agent
/// that said it is done.
pub fn agent_needs_attention(state: AgentActivity) -> bool {
    state.wants_attention() || state == AgentActivity::Done
}

/// Why `pr` cannot merge as it is, given its head commit's CI. Nothing for a
/// merged or closed one.
pub fn pr_problems(pr: &PrInfo, ci: Option<&CiCheckSummary>) -> Vec<PrProblem> {
    if !matches!(pr.state, PrState::Open | PrState::Draft) {
        return Vec::new();
    }
    let mut problems = Vec::new();
    if let Some(ci) = ci
        && ci.status == CiStatus::Failure
    {
        problems.push(PrProblem::ChecksFailing(ci.failed));
    }
    if let Some(readiness) = &pr.readiness {
        if readiness.merge_state == MergeState::Conflicting {
            problems.push(PrProblem::Conflicts);
        }
        if readiness.review_decision == Some(ReviewDecision::ChangesRequested) {
            problems.push(PrProblem::ChangesRequested);
        }
    }
    problems
}

/// Build every card the window shows. `running` says whether a terminal is
/// alive in this client; `me` is the GitHub login, when known; `now` is the
/// clock (Unix millis) recent agents are measured against.
pub fn project_cards(
    ws: &Workspace,
    window_id: WindowId,
    running: &dyn Fn(&str) -> bool,
    me: Option<&str>,
    now: u64,
) -> Vec<ProjectCard> {
    card_members(ws, window_id)
        .iter()
        .filter_map(|members| project_card(ws, members, running, me, now))
        .collect()
}

/// Build one card, or `None` if its repository is gone.
pub fn project_card(
    ws: &Workspace,
    members: &CardMembers,
    running: &dyn Fn(&str) -> bool,
    me: Option<&str>,
    now: u64,
) -> Option<ProjectCard> {
    let repo = ws.project(&members.repo_id)?;
    let repos: Vec<&ProjectData> = members
        .repo_ids
        .iter()
        .filter_map(|id| ws.project(id))
        .collect();
    let projects = ws.projects();
    let git_of = |id: &str| ws.remote_snapshot(id).and_then(|s| s.git_status.as_ref());
    let repo_git = git_of(&repo.id);

    // Every worktree of every checkout counts as "here" for its PRs and its
    // agents, hidden or not.
    let worktrees_of = |r: &ProjectData| -> Vec<&ProjectData> {
        r.worktree_ids
            .iter()
            .filter_map(|id| ws.project(id))
            .collect()
    };
    let all_worktrees: Vec<&ProjectData> = repos.iter().flat_map(|r| worktrees_of(r)).collect();

    // ── Checkouts ───────────────────────────────────────────────────────────
    let checkouts: Vec<CardCheckout> = repos
        .iter()
        .map(|r| CardCheckout {
            project_id: r.id.clone(),
            machine: machine_of(&r.id).to_string(),
            path: r.path.clone(),
            branch: git_of(&r.id).and_then(|g| g.branch.clone()),
        })
        .collect();

    // ── Agents ──────────────────────────────────────────────────────────────
    let placement = place_sessions(projects, &ws.data().project_order, AgentSortMode::default());
    let mut agents: Vec<CardAgent> = Vec::new();
    for r in &repos {
        let worktrees = worktrees_of(r);
        let checkout_of = |session: &ProjectData| -> Option<String> {
            let path = session.path.trim_end_matches('/');
            worktrees
                .iter()
                .find(|wt| {
                    placement.for_worktree(&wt.id).contains(&session.id)
                        || wt.path.trim_end_matches('/') == path
                })
                .map(|wt| wt.name.clone())
        };
        agents.extend(
            projects
                .iter()
                .filter(|p| p.agent_role().is_some() && !p.is_closed())
                .filter(|p| p.space_id == r.space_id)
                .filter(|p| session_repos(p, projects).contains(&r.id))
                .map(|p| CardAgent {
                    project_id: p.id.clone(),
                    name: p.name.clone(),
                    state: session_state(ws, p, running),
                    task: p
                        .task_ref
                        .as_ref()
                        .map(|t| format!("{} — {}", t.display_key, t.title)),
                    checkout: checkout_of(p),
                    machine: machine_of(&p.id).to_string(),
                    status: p
                        .agent
                        .as_ref()
                        .and_then(|a| a.status.clone())
                        .filter(|s| !s.trim().is_empty()),
                    last_activity_at: p.last_activity_at,
                }),
        );
    }
    let picked = pick_for_card(
        agents
            .iter()
            .map(|a| ActiveAgent {
                id: a.project_id.clone(),
                activity: a.state,
                last_activity_at: a.last_activity_at,
            })
            .collect(),
        now,
        DEFAULT_IDLE_CUTOFF_MS,
        CARD_RECENT_CAP,
    );
    // One row per session, in the picked order.
    let mut by_id: std::collections::HashMap<String, CardAgent> = agents
        .into_iter()
        .map(|a| (a.project_id.clone(), a))
        .collect();
    let mut take = |ids: &[String]| -> Vec<CardAgent> {
        ids.iter().filter_map(|id| by_id.remove(id)).collect()
    };
    let mut agents = take(&picked.shown);
    let agents_shown = agents.len();
    agents.extend(take(&picked.older));

    // ── Pull requests ───────────────────────────────────────────────────────
    // One GitHub repository, so one list, whichever machine's poll brought it.
    let branches: HashSet<String> = repos
        .iter()
        .map(|r| git_of(&r.id))
        .chain(all_worktrees.iter().map(|wt| git_of(&wt.id)))
        .flatten()
        .filter_map(|g| g.branch.clone())
        .chain(
            all_worktrees
                .iter()
                .filter_map(|wt| wt.worktree_info.as_ref())
                .map(|info| info.branch_name.clone()),
        )
        .filter(|b| !b.is_empty())
        .collect();
    let pull_requests = repos
        .iter()
        .find_map(|r| repo_pull_requests(git_of(&r.id), &worktrees_of(r), &git_of))
        .map(|list| {
            order_pull_requests(
                list.into_iter()
                    .map(|pr| CardPullRequest {
                        mine: me.is_some() && pr.author.as_deref() == me,
                        from_here: branches.contains(&pr.head),
                        pr,
                    })
                    .collect(),
            )
        });

    // ── Needs attention ─────────────────────────────────────────────────────
    let mut attention: Vec<Attention> = agents
        .iter()
        .filter(|a| agent_needs_attention(a.state))
        .map(|a| Attention::Agent {
            project_id: a.project_id.clone(),
            name: a.name.clone(),
            state: a.state,
        })
        .collect();
    let mut flagged = HashSet::new();
    for r in &repos {
        for item in pr_attention(
            pull_requests.as_deref(),
            git_of(&r.id),
            &worktrees_of(r),
            &git_of,
        ) {
            let fresh = match &item {
                Attention::PullRequest { number, .. } => flagged.insert(*number),
                Attention::Agent { .. } => true,
            };
            if fresh {
                attention.push(item);
            }
        }
    }

    Some(ProjectCard {
        project_id: repo.id.clone(),
        name: repo.name.clone(),
        checkouts,
        git: GitFacts::collect(ws, &repo.id),
        pr_info: repo_git.and_then(|g| g.pr_info.clone()),
        ci: repo_git.and_then(|g| g.ci_checks.clone()),
        attention,
        agents,
        agents_shown,
        pull_requests,
        extras: CardExtras::default(),
    })
}

/// The repository's open PR list: the repository's own, else the one any of
/// its worktrees carries (they all carry the same list).
fn repo_pull_requests<'a>(
    repo_git: Option<&'a ApiGitStatus>,
    worktrees: &[&ProjectData],
    git_of: &dyn Fn(&str) -> Option<&'a ApiGitStatus>,
) -> Option<Vec<RepoPullRequest>> {
    std::iter::once(repo_git)
        .chain(worktrees.iter().map(|wt| git_of(&wt.id)))
        .flatten()
        .find_map(|g| g.repo_pull_requests.clone())
}

/// Yours first, then those from this repository's branches, then the rest;
/// each group in the order GitHub listed it.
pub fn order_pull_requests(mut prs: Vec<CardPullRequest>) -> Vec<CardPullRequest> {
    prs.sort_by_key(|p| match (p.mine, p.from_here) {
        (true, _) => 0,
        (false, true) => 1,
        (false, false) => 2,
    });
    prs
}

/// Pull requests that want you. From the repository's list when there is
/// one: yours and those opened from its branches. Without a list, each
/// checkout's own branch PR, which is from here by definition.
fn pr_attention<'a>(
    list: Option<&[CardPullRequest]>,
    repo_git: Option<&'a ApiGitStatus>,
    worktrees: &[&ProjectData],
    git_of: &dyn Fn(&str) -> Option<&'a ApiGitStatus>,
) -> Vec<Attention> {
    let item = |number, title: String, url: String, problems: Vec<PrProblem>| {
        (!problems.is_empty()).then_some(Attention::PullRequest {
            number,
            title,
            url,
            problems,
        })
    };
    if let Some(list) = list {
        return list
            .iter()
            .filter(|p| p.mine || p.from_here)
            .filter_map(|p| {
                item(
                    p.pr.pr.number,
                    p.pr.title.clone(),
                    p.pr.pr.url.clone(),
                    pr_problems(&p.pr.pr, p.pr.ci.as_ref()),
                )
            })
            .collect();
    }
    let mut seen = HashSet::new();
    std::iter::once(repo_git)
        .chain(worktrees.iter().map(|wt| git_of(&wt.id)))
        .flatten()
        .filter_map(|g| {
            let pr = g.pr_info.as_ref()?;
            if !seen.insert(pr.number) {
                return None;
            }
            // No title without the list: the branch names it.
            let title = g.branch.clone().unwrap_or_default();
            item(
                pr.number,
                title,
                pr.url.clone(),
                pr_problems(pr, g.ci_checks.as_ref()),
            )
        })
        .collect()
}

#[cfg(test)]
mod tests {
    // Not `use super::*`: the gpui glob would shadow `#[test]` with
    // `gpui::test`, which expands into itself forever.
    use super::{Attention, PrProblem, card_members, project_cards};
    use crate::workspace::state::LayoutNode;
    use crate::workspace::state::{ProjectData, WindowId, Workspace, WorkspaceData};
    use okena_core::agent_activity::AgentActivity;
    use okena_core::api::{
        ApiGitStatus, CiCheckSummary, CiStatus, MergeState, PrInfo, PrReadiness, PrState,
        RepoPullRequest, ReviewDecision,
    };
    use okena_workspace::remote_sync::RemoteProjectSnapshot;

    const HOUR: u64 = 60 * 60 * 1000;
    /// The clock the cards are built at.
    const NOW: u64 = 1_000 * HOUR;

    fn project(json: serde_json::Value) -> ProjectData {
        serde_json::from_value(json).unwrap()
    }

    fn repo(id: &str, name: &str) -> ProjectData {
        project(serde_json::json!({ "id": id, "name": name, "path": format!("/src/{name}") }))
    }

    fn worktree(id: &str, parent: &str, branch: &str) -> ProjectData {
        project(serde_json::json!({
            "id": id, "name": format!("{parent}-{branch}"), "path": format!("/wt/{id}"),
            "worktree_info": {
                "parent_project_id": parent,
                "worktree_path": format!("/wt/{id}"),
                "branch_name": branch,
            },
        }))
    }

    /// A task session working the repo `repo_id`, with one terminal `term`.
    fn session(id: &str, repo_id: &str, term: &str) -> ProjectData {
        let mut p = project(serde_json::json!({
            "id": id, "name": format!("agent {id}"), "path": "/agents",
            "task_ref": {
                "id": { "provider": "linear", "external_id": format!("ext-{id}") },
                "display_key": format!("ABC-{id}"), "title": "Fix the widget", "url": "http://x",
            },
            "repo_ids": [repo_id],
        }));
        let mut node = LayoutNode::new_terminal();
        if let LayoutNode::Terminal { terminal_id, .. } = &mut node {
            *terminal_id = Some(term.to_string());
        }
        p.layout = Some(node);
        p
    }

    fn workspace(projects: Vec<ProjectData>) -> Workspace {
        workspace_with(projects, |_| {})
    }

    /// Every project in `project_order`, worktrees linked to their parent,
    /// then `tweak` before the workspace is built.
    fn workspace_with(
        projects: Vec<ProjectData>,
        tweak: impl FnOnce(&mut WorkspaceData),
    ) -> Workspace {
        let mut data = WorkspaceData::empty();
        data.project_order = projects.iter().map(|p| p.id.clone()).collect();
        let links: Vec<(String, String)> = projects
            .iter()
            .filter_map(|p| {
                let info = p.worktree_info.as_ref()?;
                Some((info.parent_project_id.clone(), p.id.clone()))
            })
            .collect();
        data.projects = projects;
        for (parent, child) in links {
            if let Some(p) = data.projects.iter_mut().find(|p| p.id == parent) {
                p.worktree_ids.push(child);
            }
        }
        tweak(&mut data);
        Workspace::new(data)
    }

    fn set_git(ws: &mut Workspace, id: &str, git: ApiGitStatus) {
        let mut snap = ws.remote_snapshot(id).cloned().unwrap_or_default();
        snap.git_status = Some(git);
        ws.remote_sync.set_snapshot(id, snap);
    }

    fn set_activity(ws: &mut Workspace, id: &str, term: &str, state: AgentActivity) {
        let mut snap: RemoteProjectSnapshot = ws.remote_snapshot(id).cloned().unwrap_or_default();
        snap.agent_activity.insert(term.to_string(), state);
        ws.remote_sync.set_snapshot(id, snap);
    }

    fn pr_info(number: u32) -> PrInfo {
        PrInfo {
            url: format!("https://github.com/acme/widgets/pull/{number}"),
            state: PrState::Open,
            number,
            base: Some("main".into()),
            readiness: None,
            readiness_unavailable: false,
            merge_queue: None,
        }
    }

    fn repo_pr(number: u32, author: &str, head: &str) -> RepoPullRequest {
        RepoPullRequest {
            pr: pr_info(number),
            title: format!("Change {number}"),
            author: Some(author.into()),
            head: head.into(),
            head_repo: None,
            ci: None,
        }
    }

    fn failing() -> CiCheckSummary {
        CiCheckSummary {
            status: CiStatus::Failure,
            passed: 3,
            failed: 2,
            pending: 0,
            total: 5,
            checks: Vec::new(),
        }
    }

    fn all_running(_: &str) -> bool {
        true
    }

    fn ids(ws: &Workspace) -> Vec<String> {
        card_members(ws, WindowId::Main)
            .into_iter()
            .map(|m| m.repo_id)
            .collect()
    }

    #[test]
    fn one_repository_on_two_machines_is_one_card_this_machines_first() {
        let mut ws = workspace(vec![
            repo("remote:dev:r1", "widgets"),
            repo("r1", "widgets"),
            repo("r2", "gadgets"),
            session("remote:dev:s1", "remote:dev:r1", "t1"),
            session("s2", "r1", "t2"),
        ]);
        set_git(
            &mut ws,
            "remote:dev:r1",
            ApiGitStatus {
                branch: Some("feat/x".into()),
                repo_pull_requests: Some(vec![repo_pr(5, "someone", "feat/x")]),
                ..Default::default()
            },
        );
        let members = card_members(&ws, WindowId::Main);
        assert_eq!(members.len(), 2);
        assert_eq!(members[0].repo_id, "r1", "this machine's checkout leads");
        assert_eq!(members[0].repo_ids, ["r1", "remote:dev:r1"]);

        let cards = project_cards(&ws, WindowId::Main, &all_running, None, NOW);
        let card = &cards[0];
        assert!(card.spans_machines());
        assert_eq!(card.checkouts.len(), 2);
        assert_eq!(card.checkouts[1].machine, "dev");
        assert_eq!(card.checkouts[1].branch.as_deref(), Some("feat/x"));
        let mut agents: Vec<(&str, &str)> = card
            .agents
            .iter()
            .map(|a| (a.project_id.as_str(), a.machine.as_str()))
            .collect();
        agents.sort();
        assert_eq!(
            agents,
            [
                ("remote:dev:s1", "dev"),
                ("s2", okena_transport::client::LOCAL_DAEMON_CONNECTION_ID)
            ]
        );
        // The devbox's poll brought the list; the card shows it once, and a
        // branch checked out on the devbox counts as from here.
        let prs = card.pull_requests.as_ref().unwrap();
        assert_eq!(prs.len(), 1);
        assert!(prs[0].from_here);
        assert!(!cards[1].spans_machines());
    }

    #[test]
    fn same_named_repositories_of_different_github_repos_keep_their_cards() {
        let mut ws = workspace(vec![repo("r1", "widgets"), repo("remote:dev:r1", "widgets")]);
        let on = |url: &str| ApiGitStatus {
            pr_info: Some(PrInfo {
                url: url.into(),
                ..pr_info(1)
            }),
            ..Default::default()
        };
        set_git(&mut ws, "r1", on("https://github.com/acme/widgets/pull/1"));
        set_git(&mut ws, "remote:dev:r1", on("https://github.com/other/widgets/pull/1"));
        assert_eq!(card_members(&ws, WindowId::Main).len(), 2);

        // The same repository whatever the case of its link.
        set_git(&mut ws, "remote:dev:r1", on("https://github.com/Acme/Widgets/pull/2"));
        assert_eq!(card_members(&ws, WindowId::Main).len(), 1);
    }

    #[test]
    fn a_failing_pr_flagged_on_two_machines_needs_you_once() {
        let mut ws = workspace(vec![repo("r1", "widgets"), repo("remote:dev:r1", "widgets")]);
        for id in ["r1", "remote:dev:r1"] {
            set_git(
                &mut ws,
                id,
                ApiGitStatus {
                    branch: Some("feat/a".into()),
                    pr_info: Some(pr_info(9)),
                    ci_checks: Some(failing()),
                    ..Default::default()
                },
            );
        }
        let cards = project_cards(&ws, WindowId::Main, &all_running, None, NOW);
        assert_eq!(cards.len(), 1);
        assert_eq!(cards[0].attention.len(), 1);
    }

    #[test]
    fn one_card_per_repository_with_worktrees_and_sessions_folded_in() {
        let ws = workspace(vec![
            repo("r1", "widgets"),
            repo("r2", "gadgets"),
            worktree("w1", "r1", "feat/a"),
            worktree("w2", "r1", "feat/b"),
            session("s1", "r1", "t1"),
        ]);
        assert_eq!(ids(&ws), ["r1", "r2"]);
        let members = card_members(&ws, WindowId::Main);
        assert_eq!(members[0].worktree_ids, ["w1", "w2"]);
        assert!(members[1].worktree_ids.is_empty());

        let cards = project_cards(&ws, WindowId::Main, &all_running, None, NOW);
        assert_eq!(cards.len(), 2);
        assert_eq!(cards[0].agents.len(), 1);
        assert_eq!(
            cards[0].agents[0].task.as_deref(),
            Some("ABC-s1 — Fix the widget")
        );
        assert!(cards[1].agents.is_empty());
    }

    #[test]
    fn only_the_active_space_gets_cards() {
        let mut other = repo("r2", "gadgets");
        other.space_id = "client-a".into();
        let ws = workspace(vec![repo("r1", "widgets"), other]);
        assert_eq!(ids(&ws), ["r1"]);
    }

    #[test]
    fn hidden_projects_and_the_folder_filter_are_respected() {
        let ws = workspace_with(
            vec![
                repo("r1", "widgets"),
                repo("r2", "gadgets"),
                worktree("w1", "r1", "feat/a"),
                worktree("w2", "r1", "feat/b"),
            ],
            |data| {
                data.main_window.hidden_project_ids.insert("r2".into());
                data.main_window.hidden_project_ids.insert("w2".into());
            },
        );
        let members = card_members(&ws, WindowId::Main);
        assert_eq!(members.len(), 1);
        assert_eq!(members[0].repo_id, "r1");
        assert_eq!(
            members[0].worktree_ids,
            ["w1"],
            "a hidden worktree has no row"
        );

        // A folder filter shows only the folder's repositories.
        let ws = workspace_with(vec![repo("r1", "widgets"), repo("r2", "gadgets")], |data| {
            data.project_order.retain(|id| id != "r2");
            data.folders.push(
                serde_json::from_value(serde_json::json!({
                    "id": "f1", "name": "Tools", "project_ids": ["r2"],
                }))
                .unwrap(),
            );
            data.project_order.push("f1".into());
            data.main_window.folder_filter = Some("f1".into());
        });
        assert_eq!(ids(&ws), ["r2"]);
    }

    #[test]
    fn nothing_needs_attention_when_all_is_well() {
        let mut ws = workspace(vec![
            repo("r1", "widgets"),
            worktree("w1", "r1", "feat/a"),
            session("s1", "r1", "t1"),
        ]);
        set_activity(&mut ws, "s1", "t1", AgentActivity::Working);
        set_git(
            &mut ws,
            "r1",
            ApiGitStatus {
                branch: Some("main".into()),
                repo_pull_requests: Some(vec![repo_pr(7, "someone", "feat/a")]),
                ..Default::default()
            },
        );
        let cards = project_cards(&ws, WindowId::Main, &all_running, Some("me"), NOW);
        assert!(cards[0].attention.is_empty());
        assert_eq!(cards[0].agents[0].state, AgentActivity::Working);
    }

    #[test]
    fn agents_waiting_blocked_done_or_ready_need_attention() {
        let mut ws = workspace(vec![
            repo("r1", "widgets"),
            session("s1", "r1", "t1"),
            session("s2", "r1", "t2"),
            session("s3", "r1", "t3"),
            session("s4", "r1", "t4"),
            session("s5", "r1", "t5"),
            session("s6", "r1", "t6"),
        ]);
        for (id, term, state) in [
            ("s1", "t1", AgentActivity::NeedsInput),
            ("s2", "t2", AgentActivity::Blocked),
            ("s3", "t3", AgentActivity::Done),
            ("s4", "t4", AgentActivity::ReadyForReview),
            ("s5", "t5", AgentActivity::Working),
            ("s6", "t6", AgentActivity::Waiting),
        ] {
            set_activity(&mut ws, id, term, state);
        }
        let cards = project_cards(&ws, WindowId::Main, &all_running, None, NOW);
        let mut waiting: Vec<String> = cards[0]
            .attention
            .iter()
            .map(|a| match a {
                Attention::Agent { project_id, .. } => project_id.clone(),
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        waiting.sort();
        assert_eq!(waiting, ["s1", "s2", "s3", "s4"]);
        // The agent list has every live session, wanting you first.
        assert_eq!(cards[0].agents.len(), 6);
        assert!(cards[0].agents[0].state.wants_attention());
    }

    #[test]
    fn a_card_lists_live_and_recent_agents_and_keeps_old_ones_behind_its_footer() {
        let mut quiet = session("s2", "r1", "t2");
        quiet.last_activity_at = Some(NOW - HOUR);
        let mut old = session("s3", "r1", "t3");
        old.last_activity_at = Some(NOW - 72 * HOUR);
        let never = session("s4", "r1", "t4");
        let mut ws = workspace(vec![
            repo("r1", "widgets"),
            session("s1", "r1", "t1"),
            quiet,
            old,
            never,
        ]);
        set_activity(&mut ws, "s1", "t1", AgentActivity::Working);
        // Only s1's terminal runs; the others are stopped.
        let cards = project_cards(&ws, WindowId::Main, &|t| t == "t1", None, NOW);
        let card = &cards[0];
        let ids = |agents: &[super::CardAgent]| {
            agents
                .iter()
                .map(|a| a.project_id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(ids(card.shown_agents()), ["s1", "s2"]);
        assert_eq!(ids(card.older_agents()), ["s3", "s4"]);
        assert_eq!(card.agents.len(), 4, "the full list is still there");
    }

    #[test]
    fn a_stopped_agent_does_not_need_attention_whatever_it_last_said() {
        let mut ws = workspace(vec![repo("r1", "widgets"), session("s1", "r1", "t1")]);
        set_activity(&mut ws, "s1", "t1", AgentActivity::Blocked);
        let cards = project_cards(&ws, WindowId::Main, &|_| false, None, NOW);
        assert!(cards[0].attention.is_empty());
        assert!(!cards[0].agents[0].running());
    }

    #[test]
    fn an_agent_in_a_worktree_is_named_on_its_row() {
        let mut s = session("s1", "r1", "t1");
        s.repo_ids.clear();
        s.path = "/wt/w1".into();
        let ws = workspace(vec![
            repo("r1", "widgets"),
            worktree("w1", "r1", "feat/a"),
            s,
        ]);
        let cards = project_cards(&ws, WindowId::Main, &all_running, None, NOW);
        assert_eq!(
            cards[0].agents.len(),
            1,
            "a session in a worktree is its repo's"
        );
        assert_eq!(cards[0].agents[0].checkout.as_deref(), Some("r1-feat/a"));
    }

    #[test]
    fn closed_sessions_and_other_repos_sessions_are_left_out() {
        let mut closed = session("s1", "r1", "t1");
        closed.closed_at = Some(1);
        let ws = workspace(vec![
            repo("r1", "widgets"),
            repo("r2", "gadgets"),
            closed,
            session("s2", "r2", "t2"),
        ]);
        let cards = project_cards(&ws, WindowId::Main, &all_running, None, NOW);
        assert!(cards[0].agents.is_empty());
        assert_eq!(cards[1].agents.len(), 1);
    }

    #[test]
    fn prs_that_cannot_merge_need_attention_when_yours_or_from_here() {
        let mut ws = workspace(vec![repo("r1", "widgets"), worktree("w1", "r1", "feat/a")]);
        let mut ci_fails = repo_pr(1, "someone", "feat/a"); // from a worktree
        ci_fails.ci = Some(failing());
        let mut conflicts = repo_pr(2, "me", "elsewhere"); // yours
        conflicts.pr.readiness = Some(PrReadiness {
            merge_state: MergeState::Conflicting,
            review_decision: Some(ReviewDecision::ChangesRequested),
            unresolved_threads: 0,
            threads_truncated: false,
        });
        let mut not_ours = repo_pr(3, "someone", "other"); // neither
        not_ours.ci = Some(failing());
        let healthy = repo_pr(4, "me", "fine");
        set_git(
            &mut ws,
            "r1",
            ApiGitStatus {
                branch: Some("main".into()),
                repo_pull_requests: Some(vec![ci_fails, conflicts, not_ours, healthy]),
                ..Default::default()
            },
        );
        let cards = project_cards(&ws, WindowId::Main, &all_running, Some("me"), NOW);
        let prs: Vec<(u32, Vec<PrProblem>)> = cards[0]
            .attention
            .iter()
            .map(|a| match a {
                Attention::PullRequest {
                    number, problems, ..
                } => (*number, problems.clone()),
                other => panic!("unexpected {other:?}"),
            })
            .collect();
        assert_eq!(
            prs,
            [
                (2, vec![PrProblem::Conflicts, PrProblem::ChangesRequested]),
                (1, vec![PrProblem::ChecksFailing(2)]),
            ]
        );
    }

    #[test]
    fn without_a_pr_list_a_checkouts_own_failing_pr_still_shows() {
        let mut ws = workspace(vec![repo("r1", "widgets"), worktree("w1", "r1", "feat/a")]);
        set_git(
            &mut ws,
            "w1",
            ApiGitStatus {
                branch: Some("feat/a".into()),
                pr_info: Some(pr_info(9)),
                ci_checks: Some(failing()),
                ..Default::default()
            },
        );
        let cards = project_cards(&ws, WindowId::Main, &all_running, None, NOW);
        assert!(cards[0].pull_requests.is_none());
        assert_eq!(
            cards[0].attention,
            [Attention::PullRequest {
                number: 9,
                title: "feat/a".into(),
                url: "https://github.com/acme/widgets/pull/9".into(),
                problems: vec![PrProblem::ChecksFailing(2)],
            }]
        );
    }

    #[test]
    fn a_merged_pr_needs_nothing() {
        let mut pr = pr_info(5);
        pr.state = PrState::Merged;
        assert!(super::pr_problems(&pr, Some(&failing())).is_empty());
    }

    #[test]
    fn your_own_prs_come_first_then_those_from_here() {
        let mut ws = workspace(vec![repo("r1", "widgets"), worktree("w1", "r1", "feat/a")]);
        set_git(
            &mut ws,
            "r1",
            ApiGitStatus {
                branch: Some("main".into()),
                repo_pull_requests: Some(vec![
                    repo_pr(1, "someone", "x"),
                    repo_pr(2, "someone", "feat/a"),
                    repo_pr(3, "me", "y"),
                    repo_pr(4, "someone", "z"),
                ]),
                ..Default::default()
            },
        );
        let cards = project_cards(&ws, WindowId::Main, &all_running, Some("me"), NOW);
        let order: Vec<u32> = cards[0]
            .pull_requests
            .as_ref()
            .unwrap()
            .iter()
            .map(|p| p.pr.pr.number)
            .collect();
        assert_eq!(order, [3, 2, 1, 4]);

        // Without a login, nothing is "yours", and branches still lead.
        let cards = project_cards(&ws, WindowId::Main, &all_running, None, NOW);
        let first = &cards[0].pull_requests.as_ref().unwrap()[0];
        assert_eq!(first.pr.pr.number, 2);
        assert!(!first.mine && first.from_here);
    }
}
