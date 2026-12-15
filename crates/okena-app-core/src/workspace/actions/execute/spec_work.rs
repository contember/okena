//! Work driven by an OpenSpec change: starting one through the repository's
//! own process, the link from a session to its change, and reading where the
//! change stands.
//!
//! The process is the repository's — a `/build` skill interviews, writes the
//! change on a `spec/<id>` branch, files the Linear project and dispatches —
//! so okena starts it, hands it its sources, and shows it. It does not
//! scaffold the change (that is `specs::draft_change`, for a root without a
//! process of its own). See `docs/reference/specs.md#spec-work`.

use super::ActionResult;
use super::briefs;
use crate::workspace::persistence::AppSettings;
use crate::workspace::state::{ProjectData, WindowId, Workspace};
use okena_core::spec_work::{
    SpecChangeStatus, SpecLink, SpecPhase, SpecSource, change_from_brief, compile_sources,
};
use okena_knowledge::prompts::{Flow, Vars};
use okena_terminal::TerminalsRegistry;
use okena_terminal::backend::TerminalBackend;
use okena_workspace::context::WorkspaceCx;
use std::path::{Path, PathBuf};

/// Longest session name taken from a title.
const NAME_LIMIT: usize = 48;

/// Start an agent on `title` in the spec origin `root`.
#[allow(clippy::too_many_arguments)]
pub(super) fn start(
    ws: &mut Workspace,
    window_id: WindowId,
    root: String,
    title: String,
    description: String,
    sources: Vec<SpecSource>,
    kind: Option<String>,
    agent_command: Option<String>,
    model: Option<String>,
    context_refs: Vec<okena_core::context::ContextRef>,
    backend: &dyn TerminalBackend,
    terminals: &TerminalsRegistry,
    settings: &AppSettings,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    let title = title.trim().to_string();
    if title.is_empty() {
        return ActionResult::Err("give the spec a title first".into());
    }
    let root = match super::specs::resolve_root(&ws.data.projects, settings, Some(&root)) {
        Ok(r) => r,
        Err(e) => return ActionResult::Err(e),
    };
    let root_path = root.path.clone();
    let workflow = okena_openspec::workflow::detect(Path::new(&root_path));
    let context_items =
        super::context::resolve_for_launch(&ws.data.projects, settings, &context_refs);
    // The repository's own project, when it is one: the session goes in its
    // space, and its context lookups see what the repository follows.
    let repo_ids: Vec<String> = ws
        .data
        .projects
        .iter()
        .filter(|p| p.path == root_path && p.worktree_info.is_none() && !p.is_any_agent_session())
        .map(|p| p.id.clone())
        .take(1)
        .collect();

    let name = session_name(&title);
    let session_id = match ws.add_project(
        name.clone(),
        root_path.clone(),
        true,
        &settings.hooks,
        window_id,
        cx,
    ) {
        Ok(id) => id,
        Err(e) => return ActionResult::Err(format!("could not create the session: {e}")),
    };
    ws.place_in_space_of(&session_id, &repo_ids);

    let prompts = briefs::prompt_roots(&ws.data.projects, settings);
    let command = super::agent_context::launch_command(settings, agent_command.as_deref());
    let install = super::agent_context::install(&command, &context_items);
    let opening = brief(
        &title,
        &description,
        &sources,
        kind.as_deref(),
        &root_path,
        &workflow,
        &context_items,
        install.loaded(),
        &prompts,
    );
    let shell = super::specs::spec_agent_shell(
        settings,
        agent_command.as_deref(),
        &opening,
        &install,
        &briefs::launch_model(Flow::SpecBuild, &prompts, model),
    );
    if let Some(p) = ws.data.projects.iter_mut().find(|p| p.id == session_id) {
        // A free-form session by kind — no worktrees, not work in progress —
        // that is on a change from the first snapshot.
        p.custom_session = Some(format!("Spec: {title}"));
        p.agent.get_or_insert_with(Default::default).spec = Some(SpecLink {
            root: Some(root_path.clone()),
            title: Some(title.clone()),
            phase: Some(SpecPhase::Shaping),
            ..Default::default()
        });
        p.context_projects = super::context::scope_projects(&repo_ids, &context_items);
        if let Some(shell) = shell {
            p.default_shell = Some(shell);
        }
    }
    if let ActionResult::Err(e) =
        super::spawn_session_terminals(ws, &session_id, backend, terminals, settings, cx)
    {
        log::warn!("[specs] spec session terminal failed to spawn: {e}");
    }
    ws.notify_data(cx);
    ActionResult::Ok(Some(serde_json::json!({
        "project_id": session_id,
        "name": name,
        "root": root_path,
        "build_skill": workflow.build_skill,
    })))
}

fn session_name(title: &str) -> String {
    let mut name: String = title.chars().take(NAME_LIMIT).collect();
    if title.chars().count() > NAME_LIMIT {
        name = name.trim_end().to_string();
        name.push('…');
    }
    format!("Spec: {name}")
}

/// The opening brief: the `spec-build` flow, with the repository's way of
/// running the process chosen here and worded by a partial.
#[allow(clippy::too_many_arguments)]
fn brief(
    title: &str,
    description: &str,
    sources: &[SpecSource],
    kind: Option<&str>,
    root_path: &str,
    workflow: &okena_openspec::workflow::SpecWorkflow,
    context_items: &[okena_core::context::ContextItem],
    loaded: bool,
    prompts: &briefs::PromptRoots,
) -> String {
    let mut vars = Vars::new();
    vars.insert("title", title.to_string());
    vars.insert(
        "kind",
        kind.map(str::trim)
            .filter(|k| !k.is_empty())
            .map(|k| briefs::block(&format!("Type: {k}")))
            .unwrap_or_default(),
    );
    vars.insert("description", briefs::block(description));
    let list = compile_sources(sources);
    vars.insert(
        "sources",
        if list.is_empty() {
            String::new()
        } else {
            briefs::block(&briefs::fragment(
                "spec-sources",
                prompts,
                &Vars::from([("list", list)]),
            ))
        },
    );
    vars.insert("root_path", root_path.to_string());
    vars.insert("workflow", workflow_note(workflow, prompts));
    vars.insert(
        "context",
        briefs::context_block(context_items, loaded, prompts),
    );
    briefs::build(Flow::SpecBuild, prompts, &vars).rendered.text
}

/// [`workflow_note`], for the other flows that run the repository's process.
pub(super) fn workflow_note_for(
    workflow: &okena_openspec::workflow::SpecWorkflow,
    prompts: &briefs::PromptRoots,
) -> String {
    workflow_note(workflow, prompts)
}

/// Which way to run the process: the repository's `/build`, or OpenSpec by
/// hand. The decision is here; the words are the partials'.
fn workflow_note(
    workflow: &okena_openspec::workflow::SpecWorkflow,
    prompts: &briefs::PromptRoots,
) -> String {
    let cli = workflow.cli.clone();
    if workflow.build_skill {
        let idea_note = if workflow.idea_skill {
            format!(
                "; {}",
                briefs::fragment("spec-build-idea", prompts, &Vars::new()).trim()
            )
        } else {
            String::new()
        };
        briefs::fragment(
            "spec-build-skill",
            prompts,
            &Vars::from([("cli", cli), ("idea_note", idea_note)]),
        )
    } else {
        briefs::fragment("spec-build-cli", prompts, &Vars::from([("cli", cli)]))
    }
}

/// Link a session started on `task` to the change its brief names.
pub(super) fn link_from_ticket(p: &mut ProjectData, task: &okena_core::tasks::Task) {
    let Some(change) = task.description.as_deref().and_then(change_from_brief) else {
        return;
    };
    p.agent
        .get_or_insert_with(Default::default)
        .spec
        .get_or_insert_with(Default::default)
        .merge(SpecLink {
            change: Some(change),
            ticket: Some(task.display_key.clone()),
            phase: Some(SpecPhase::Building),
            ..Default::default()
        });
}

/// What an agent said about its change, merged into what okena has.
pub(super) fn report(
    ws: &mut Workspace,
    project_id: String,
    spec: SpecLink,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    let Some(p) = ws.data.projects.iter_mut().find(|p| p.id == project_id) else {
        return ActionResult::Err(format!("project not found: {project_id}"));
    };
    if let Some(change) = spec.change.as_deref().map(str::trim).filter(|c| !c.is_empty())
        && !okena_core::specs::is_kebab_id(change)
    {
        return ActionResult::Err(format!(
            "`{change}` is not a change id: use its directory name under openspec/changes/"
        ));
    }
    let link = p
        .agent
        .get_or_insert_with(Default::default)
        .spec
        .get_or_insert_with(Default::default);
    link.merge(spec);
    let link = link.clone();
    ws.notify_data(cx);
    ActionResult::Ok(Some(serde_json::json!({
        "project_id": project_id,
        "spec": link,
    })))
}

/// Deepest `started_by` chain followed: a loop in the records must not hang
/// the daemon.
const MAX_ANCESTORS: usize = 8;

/// The link a session is on: its own, else its starter's, up the chain, else
/// the change okena scaffolded for it. With the id of the session it was
/// read from, when that is another.
pub fn resolve_link(
    projects: &[ProjectData],
    project_id: &str,
) -> Option<(SpecLink, Option<String>)> {
    let mut id = project_id.to_string();
    for _ in 0..MAX_ANCESTORS {
        let p = projects.iter().find(|p| p.id == id)?;
        let from = (p.id != project_id).then(|| p.id.clone());
        if let Some(link) = p.agent.as_ref().and_then(|a| a.spec.as_ref())
            && link.name().is_some()
        {
            let mut link = link.clone();
            // A child keeps only the change: its group and ticket are its own
            // to report, not its parent's.
            if from.is_some() {
                link.group = None;
                link.ticket = None;
            }
            return Some((link, from));
        }
        if let Some(change) = &p.spec_change {
            let link = SpecLink {
                root: Some(p.path.clone()),
                ..SpecLink::to_change(change.clone())
            };
            return Some((link, from));
        }
        id = p.started_by.clone()?;
    }
    None
}

/// An open agent session on a change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ChangeSession {
    pub project_id: String,
    pub name: String,
    pub link: SpecLink,
    /// It said it waits on a decision, or is blocked.
    pub waiting: bool,
}

/// Every open agent session on `change`, by its own link or its starter's.
pub fn sessions_on_change(projects: &[ProjectData], change: &str) -> Vec<ChangeSession> {
    use okena_core::harness::AgentState;
    projects
        .iter()
        .filter(|p| p.is_any_agent_session() && p.closed_at.is_none())
        .filter_map(|p| {
            let (link, _) = resolve_link(projects, &p.id)?;
            (link.change.as_deref() == Some(change)).then(|| ChangeSession {
                project_id: p.id.clone(),
                name: p.name.clone(),
                waiting: matches!(
                    p.agent.as_ref().and_then(|a| a.state),
                    Some(AgentState::NeedsInput | AgentState::Blocked)
                ),
                link,
            })
        })
        .collect()
}

/// The change a task belongs to, and the open sessions on it: from its own
/// "Part of OpenSpec change" line, else from a session linked to the ticket,
/// else from a session linked to its Linear project.
pub fn task_change(
    projects: &[ProjectData],
    key: &str,
    linear_project: Option<&str>,
    description: Option<&str>,
) -> Option<(String, Vec<ChangeSession>)> {
    let links = || {
        projects
            .iter()
            .filter_map(|p| p.agent.as_ref().and_then(|a| a.spec.as_ref()))
    };
    let change = description
        .and_then(change_from_brief)
        .or_else(|| {
            links()
                .find(|l| l.ticket.as_deref() == Some(key) && l.change.is_some())
                .and_then(|l| l.change.clone())
        })
        .or_else(|| {
            let project = linear_project?;
            links()
                .find(|l| l.linear_project.as_deref() == Some(project) && l.change.is_some())
                .and_then(|l| l.change.clone())
        })?;
    let sessions = sessions_on_change(projects, &change);
    Some((change, sessions))
}

/// How a Linear project's OpenSpec change was found.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProjectChangeSource {
    /// The project's own write-up names it.
    Description,
    /// A session's link names the project and the change.
    Session,
    /// The project's tickets name it ("Part of OpenSpec change `<id>`").
    Tickets,
    /// A session linked to one of the project's tickets is on it.
    TicketSession,
}

/// The OpenSpec change a Linear project carries.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProjectChange {
    pub change: String,
    pub source: ProjectChangeSource,
    /// The root a session on the change names, when one does.
    pub root: Option<String>,
}

/// Whether a link's `linear_project` (a name or a page URL) is this project.
fn names_project(link: &SpecLink, name: &str, url: Option<&str>) -> bool {
    link.linear_project
        .as_deref()
        .map(str::trim)
        .is_some_and(|p| !p.is_empty() && (p == name || Some(p) == url))
}

/// The change a Linear project belongs to, first match wins: the project's
/// own write-up naming one; a session linked to the project with a change;
/// the change most of the project's tickets name; a session linked to one of
/// its tickets with a change.
pub fn project_change(
    projects: &[ProjectData],
    name: &str,
    url: Option<&str>,
    description: Option<&str>,
    issues: &[okena_core::tasks::Task],
) -> Option<ProjectChange> {
    let links = || {
        projects
            .iter()
            .filter_map(|p| p.agent.as_ref().and_then(|a| a.spec.as_ref()))
    };
    let from_tickets = || {
        let mut counts: Vec<(String, usize)> = Vec::new();
        for change in issues
            .iter()
            .filter_map(|t| t.description.as_deref().and_then(change_from_brief))
        {
            match counts.iter_mut().find(|(c, _)| *c == change) {
                Some((_, n)) => *n += 1,
                None => counts.push((change, 1)),
            }
        }
        // The most named; on a tie, the first named.
        counts
            .into_iter()
            .rev()
            .max_by_key(|(_, n)| *n)
            .map(|(c, _)| c)
    };
    let (change, source) = description
        .and_then(change_from_brief)
        .map(|c| (c, ProjectChangeSource::Description))
        .or_else(|| {
            links()
                .find(|l| names_project(l, name, url) && l.change.is_some())
                .and_then(|l| l.change.clone())
                .map(|c| (c, ProjectChangeSource::Session))
        })
        .or_else(|| from_tickets().map(|c| (c, ProjectChangeSource::Tickets)))
        .or_else(|| {
            links()
                .find(|l| {
                    l.change.is_some()
                        && l.ticket.as_deref().is_some_and(|k| {
                            issues.iter().any(|t| t.display_key.eq_ignore_ascii_case(k))
                        })
                })
                .and_then(|l| l.change.clone())
                .map(|c| (c, ProjectChangeSource::TicketSession))
        })?;
    let root = sessions_on_change(projects, &change)
        .into_iter()
        .find_map(|s| s.link.root);
    Some(ProjectChange {
        change,
        source,
        root,
    })
}

/// Every open agent session on a Linear project: started on one of its
/// tickets (`issue_ids`, provider ids), linked to the project or one of its
/// tickets, or on its `change`.
pub fn project_sessions(
    projects: &[ProjectData],
    name: &str,
    url: Option<&str>,
    issues: &[okena_core::tasks::Task],
    change: Option<&str>,
) -> Vec<ChangeSession> {
    use okena_core::harness::AgentState;
    projects
        .iter()
        .filter(|p| p.is_any_agent_session() && p.closed_at.is_none())
        .filter_map(|p| {
            let own = p.agent.as_ref().and_then(|a| a.spec.clone());
            // A link to the project alone has no name to resolve by, so the
            // session's own link is read as it is.
            let link = resolve_link(projects, &p.id).map(|(l, _)| l).or(own);
            let on_ticket = issues.iter().any(|t| {
                p.works_on(&t.id.external_id)
                    || link
                        .as_ref()
                        .and_then(|l| l.ticket.as_deref())
                        .is_some_and(|k| t.display_key.eq_ignore_ascii_case(k))
            });
            let on_project = link.as_ref().is_some_and(|l| names_project(l, name, url));
            let on_change = change.is_some()
                && link.as_ref().and_then(|l| l.change.as_deref()) == change;
            (on_ticket || on_project || on_change).then(|| ChangeSession {
                project_id: p.id.clone(),
                name: p.name.clone(),
                waiting: matches!(
                    p.agent.as_ref().and_then(|a| a.state),
                    Some(AgentState::NeedsInput | AgentState::Blocked)
                ),
                link: link.unwrap_or_default(),
            })
        })
        .collect()
}

/// Where to look for a session's change: the root it was given, the
/// session's own directory, and the repositories its worktrees came from.
pub fn candidate_roots(projects: &[ProjectData], project_id: &str, link: &SpecLink) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut push = |path: &str| {
        let path = PathBuf::from(path);
        if !path.as_os_str().is_empty() && !roots.contains(&path) {
            roots.push(path);
        }
    };
    if let Some(root) = &link.root {
        push(root);
    }
    let Some(session) = projects.iter().find(|p| p.id == project_id) else {
        return roots;
    };
    push(&session.path);
    let parent_of = |p: &ProjectData| {
        p.worktree_info
            .as_ref()
            .and_then(|wi| projects.iter().find(|q| q.id == wi.parent_project_id))
    };
    if let Some(parent) = parent_of(session) {
        push(&parent.path);
    }
    // A task session is rooted above its repos; its checkouts carry its task.
    let tasks: Vec<&str> = session
        .linked_tasks()
        .map(|t| t.id.external_id.as_str())
        .collect();
    for repo in &session.repo_ids {
        if let Some(p) = projects.iter().find(|p| &p.id == repo) {
            push(&p.path);
        }
    }
    for p in projects.iter().filter(|p| p.worktree_info.is_some()) {
        if p.linked_tasks().any(|t| tasks.contains(&t.id.external_id.as_str()))
            && let Some(parent) = parent_of(p)
        {
            push(&p.path);
            push(&parent.path);
        }
    }
    roots
}

/// The status of a session's change, read from disk. Blocking: the daemon
/// runs it on its blocking pool with the projects copied out.
pub fn change_status(projects: &[ProjectData], project_id: &str) -> ActionResult {
    if !projects.iter().any(|p| p.id == project_id) {
        return ActionResult::Err(format!("project not found: {project_id}"));
    }
    let Some((link, inherited_from)) = resolve_link(projects, project_id) else {
        return to_result(SpecChangeStatus::default());
    };
    let roots = candidate_roots(projects, project_id, &link);
    let mut status =
        okena_openspec::progress::change_status(link, &roots, &okena_openspec::progress::git_show);
    status.inherited_from = inherited_from;
    to_result(status)
}

/// Find `change` with no session to start from: in the roots every session's
/// link and checkouts name, the workspace's projects that hold an `openspec/`
/// tree, and the machine's registered OpenSpec stores. Blocking, like
/// [`change_status`].
pub fn locate_change(projects: &[ProjectData], change: &str) -> ActionResult {
    if !okena_core::specs::is_kebab_id(change) {
        return ActionResult::Err(format!("not a change id: {change}"));
    }
    let stores = okena_openspec::registry::list(&okena_openspec::OpenSpecDirs::detect(None, None))
        .unwrap_or_default()
        .into_iter()
        .map(|s| s.root);
    let roots = locate_roots(projects, change, stores);
    let status = okena_openspec::progress::change_status(
        SpecLink::to_change(change),
        &roots,
        &okena_openspec::progress::git_show,
    );
    to_result(status)
}

/// Where [`locate_change`] looks, most likely first: roots the sessions on the
/// change name, then every session's root, then projects holding an
/// `openspec/` tree, then `stores`.
fn locate_roots(
    projects: &[ProjectData],
    change: &str,
    stores: impl IntoIterator<Item = PathBuf>,
) -> Vec<PathBuf> {
    let mut roots: Vec<PathBuf> = Vec::new();
    let mut push = |path: PathBuf| {
        if !path.as_os_str().is_empty() && !roots.contains(&path) {
            roots.push(path);
        }
    };
    for session in sessions_on_change(projects, change) {
        for root in candidate_roots(projects, &session.project_id, &session.link) {
            push(root);
        }
    }
    for root in projects
        .iter()
        .filter_map(|p| p.agent.as_ref()?.spec.as_ref()?.root.clone())
    {
        push(PathBuf::from(root));
    }
    for p in projects.iter().filter(|p| p.worktree_info.is_none()) {
        let path = PathBuf::from(&p.path);
        if path.join("openspec").is_dir() {
            push(path);
        }
    }
    for store in stores {
        push(store);
    }
    roots
}

/// What a session's studio needs from this machine's disk: its change's
/// status, and the wireframes in the change's `design/` folder. Blocking, like
/// [`change_status`].
pub fn studio_facts(projects: &[ProjectData], project_id: &str) -> ActionResult {
    if !projects.iter().any(|p| p.id == project_id) {
        return ActionResult::Err(format!("project not found: {project_id}"));
    }
    let spec = match resolve_link(projects, project_id) {
        Some((link, inherited_from)) => {
            let roots = candidate_roots(projects, project_id, &link);
            let mut status = okena_openspec::progress::change_status(
                link,
                &roots,
                &okena_openspec::progress::git_show,
            );
            status.inherited_from = inherited_from;
            status
        }
        None => SpecChangeStatus::default(),
    };
    let mut facts = studio_facts_for(spec);
    facts.changed = changed_files(projects, project_id);
    match serde_json::to_value(facts) {
        Ok(v) => ActionResult::Ok(Some(v)),
        Err(e) => ActionResult::Err(format!("could not serialize the studio: {e}")),
    }
}

/// The files session `project_id` changed: uncommitted in its checkouts (its
/// own directory and its tasks' worktrees), and committed on the branch
/// since it left the default branch. Best effort, at most 200.
fn changed_files(projects: &[ProjectData], project_id: &str) -> Vec<String> {
    const MAX: usize = 200;
    let Some(session) = projects.iter().find(|p| p.id == project_id) else {
        return Vec::new();
    };
    let tasks: Vec<&str> = session
        .linked_tasks()
        .map(|t| t.id.external_id.as_str())
        .collect();
    let mut dirs: Vec<&str> = vec![session.path.as_str()];
    for p in projects {
        if p.worktree_info.is_some() && !p.is_closed() && tasks.iter().any(|t| p.works_on(t)) {
            dirs.push(p.path.as_str());
        }
    }
    let mut out: Vec<String> = Vec::new();
    for dir in dirs {
        let path = std::path::Path::new(dir);
        if !path.join(".git").exists() {
            continue;
        }
        out.extend(
            okena_git::get_diff_file_summary(path)
                .into_iter()
                .map(|f| f.path),
        );
        if let Some(base) = okena_git::repository::get_default_branch(path) {
            let range = format!("{base}...HEAD");
            if let Ok(o) = std::process::Command::new("git")
                .args(["-C", dir, "diff", "--name-only", &range])
                .output()
                && o.status.success()
            {
                out.extend(
                    String::from_utf8_lossy(&o.stdout)
                        .lines()
                        .map(str::to_string),
                );
            }
        }
        if out.len() >= MAX {
            break;
        }
    }
    out.sort();
    out.dedup();
    out.truncate(MAX);
    out
}

/// The studio facts for a change read as `spec`: its wireframes are listed
/// when the change was read from a directory (not only from its spec branch).
fn studio_facts_for(spec: SpecChangeStatus) -> okena_core::agent_studio::StudioFacts {
    use okena_core::agent_studio::{DESIGN_DIR, StudioFacts, wireframes_from_listing};
    let design = spec
        .source
        .as_deref()
        .map(|source| std::path::Path::new(source).join(DESIGN_DIR))
        .filter(|dir| dir.is_dir());
    let wireframes = design
        .as_ref()
        .and_then(|dir| std::fs::read_dir(dir).ok())
        .map(|entries| {
            wireframes_from_listing(entries.filter_map(|e| e.ok()).filter_map(|e| {
                let meta = e.metadata().ok().filter(|m| m.is_file())?;
                let modified = meta
                    .modified()
                    .ok()
                    .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
                    .map_or(0, |d| d.as_millis() as u64);
                Some((e.file_name().to_string_lossy().into_owned(), meta.len(), modified))
            }))
        })
        .unwrap_or_default();
    StudioFacts {
        spec,
        design_root: design
            .filter(|_| !wireframes.is_empty())
            .map(|d| d.to_string_lossy().into_owned()),
        wireframes,
        changed: Vec::new(),
    }
}

fn to_result(status: SpecChangeStatus) -> ActionResult {
    match serde_json::to_value(status) {
        Ok(v) => ActionResult::Ok(Some(v)),
        Err(e) => ActionResult::Err(format!("could not serialize the change status: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn project(v: serde_json::Value) -> ProjectData {
        let mut base = serde_json::json!({
            "id": "x", "name": "x", "path": "/r/x",
            "is_visible": true, "layout": null,
        });
        base.as_object_mut()
            .unwrap()
            .extend(v.as_object().unwrap().clone());
        serde_json::from_value(base).expect("project")
    }

    #[test]
    fn the_studio_lists_a_changes_wireframes_from_its_design_folder() {
        let dir = tempfile::tempdir().expect("tempdir");
        let change = dir.path().join("openspec/changes/add-x");
        std::fs::create_dir_all(change.join("design")).unwrap();
        std::fs::write(change.join("tasks.md"), "## 1. A\n- [ ] 1.1 a\n").unwrap();
        std::fs::write(change.join("design/login.png"), b"\x89PNG").unwrap();
        std::fs::write(change.join("design/login.jsx"), "export default 1").unwrap();
        std::fs::write(change.join("design/notes.md"), "n").unwrap();
        let projects = vec![project(serde_json::json!({
            "id": "s1",
            "path": dir.path().to_string_lossy(),
            "agent": { "spec": { "change": "add-x" } }
        }))];
        let ActionResult::Ok(Some(v)) = studio_facts(&projects, "s1") else {
            panic!("no studio facts");
        };
        let facts: okena_core::agent_studio::StudioFacts =
            serde_json::from_value(v).expect("facts");
        assert_eq!(facts.spec.groups.len(), 1);
        assert_eq!(facts.wireframes.len(), 1);
        let w = &facts.wireframes[0];
        assert_eq!(
            (w.screen.as_str(), w.png.as_deref(), w.jsx.as_deref(), w.size),
            ("login", Some("login.png"), Some("login.jsx"), 4)
        );
        assert_eq!(
            facts.design_root.as_deref(),
            Some(change.join("design").to_string_lossy().as_ref())
        );
    }

    #[test]
    fn a_session_on_no_change_has_an_empty_studio() {
        let projects = vec![project(serde_json::json!({ "id": "s1" }))];
        let ActionResult::Ok(Some(v)) = studio_facts(&projects, "s1") else {
            panic!("no studio facts");
        };
        let facts: okena_core::agent_studio::StudioFacts =
            serde_json::from_value(v).expect("facts");
        assert!(facts.spec.link.is_none());
        assert!(facts.wireframes.is_empty() && facts.design_root.is_none());
        assert!(matches!(studio_facts(&projects, "nope"), ActionResult::Err(_)));
    }

    #[test]
    fn a_task_finds_its_change_from_its_brief_its_ticket_or_its_project() {
        let projects = vec![project(serde_json::json!({
            "id": "s1",
            "agent": { "spec": { "change": "add-x", "ticket": "ENG-2", "linear_project": "Login" } }
        }))];
        // The fixture is no agent session, so no session is listed on it.
        let (c, _) = task_change(&projects, "ENG-2", None, None).unwrap();
        assert_eq!(c, "add-x");
        assert_eq!(task_change(&projects, "ENG-9", Some("Login"), None).unwrap().0, "add-x");
        assert_eq!(
            task_change(&projects, "ENG-9", None, Some("Part of OpenSpec change `other`.")).unwrap().0,
            "other"
        );
        assert!(task_change(&projects, "ENG-9", Some("Billing"), None).is_none());
    }

    fn issue(id: &str, key: &str, description: Option<&str>) -> okena_core::tasks::Task {
        serde_json::from_value(serde_json::json!({
            "id": { "provider": "linear", "external_id": id },
            "display_key": key,
            "title": key,
            "description": description,
            "state": "todo",
            "state_name": "Todo",
            "url": "",
            "branch_name": "",
            "updated_at": "",
        }))
        .expect("task")
    }

    #[test]
    fn a_project_names_its_change_in_its_write_up_first() {
        let projects = vec![project(serde_json::json!({
            "id": "s1",
            "agent": { "spec": { "change": "add-y", "linear_project": "Export" } }
        }))];
        let found = project_change(
            &projects,
            "Export",
            None,
            Some("See openspec/changes/add-x/ for the plan."),
            &[],
        )
        .expect("found");
        assert_eq!(found.change, "add-x");
        assert_eq!(found.source, ProjectChangeSource::Description);
    }

    #[test]
    fn a_project_is_on_the_change_a_session_linked_to_it_by_name_or_page() {
        let projects = vec![project(serde_json::json!({
            "id": "s1",
            "agent": { "spec": {
                "change": "add-x", "root": "/r/plans",
                "linear_project": "https://linear.app/acme/project/export"
            } }
        }))];
        let by_url = project_change(
            &projects,
            "Export",
            Some("https://linear.app/acme/project/export"),
            None,
            &[],
        )
        .expect("found");
        assert_eq!(by_url.change, "add-x");
        assert_eq!(by_url.source, ProjectChangeSource::Session);
        assert!(project_change(&projects, "Export", None, None, &[]).is_none());
    }

    #[test]
    fn a_project_is_on_the_change_most_of_its_tickets_name() {
        let issues = [
            issue("u1", "ENG-1", Some("Part of OpenSpec change `add-a`.")),
            issue("u2", "ENG-2", Some("Part of OpenSpec change `add-b`.")),
            issue("u3", "ENG-3", Some("Part of OpenSpec change `add-b`.")),
            issue("u4", "ENG-4", None),
        ];
        let found = project_change(&[], "Export", None, None, &issues).expect("found");
        assert_eq!(found.change, "add-b");
        assert_eq!(found.source, ProjectChangeSource::Tickets);
        // On a tie the first named wins.
        let found = project_change(&[], "Export", None, None, &issues[..2]).expect("found");
        assert_eq!(found.change, "add-a");
    }

    #[test]
    fn a_project_is_on_the_change_of_a_session_on_one_of_its_tickets() {
        let projects = vec![project(serde_json::json!({
            "id": "s1",
            "agent": { "spec": { "change": "add-x", "ticket": "ENG-2" } }
        }))];
        let issues = [issue("u2", "ENG-2", None)];
        let found = project_change(&projects, "Export", None, None, &issues).expect("found");
        assert_eq!(found.change, "add-x");
        assert_eq!(found.source, ProjectChangeSource::TicketSession);
        assert!(project_change(&projects, "Export", None, None, &[]).is_none());
    }

    #[test]
    fn a_projects_agents_are_on_its_tickets_its_project_or_its_change() {
        let projects = vec![
            project(serde_json::json!({
                "id": "on-ticket", "name": "ENG-1", "custom_session": "ENG-1",
                "task_ref": { "id": { "provider": "linear", "external_id": "u1" },
                              "display_key": "ENG-1", "title": "A", "url": "" },
            })),
            project(serde_json::json!({
                "id": "on-project", "name": "p", "custom_session": "p",
                "agent": { "spec": { "linear_project": "Export" }, "state": "blocked" }
            })),
            project(serde_json::json!({
                "id": "on-change", "name": "c", "custom_session": "c",
                "agent": { "spec": { "change": "add-x" } }
            })),
            project(serde_json::json!({
                "id": "elsewhere", "name": "e", "custom_session": "e",
                "agent": { "spec": { "change": "add-y", "linear_project": "Billing" } }
            })),
            project(serde_json::json!({ "id": "plain" })),
        ];
        let issues = [issue("u1", "ENG-1", None)];
        let on = project_sessions(&projects, "Export", None, &issues, Some("add-x"));
        let ids: Vec<&str> = on.iter().map(|s| s.project_id.as_str()).collect();
        assert_eq!(ids, ["on-ticket", "on-project", "on-change"]);
        assert!(on[1].waiting && !on[0].waiting);
        assert!(project_sessions(&projects, "Export", None, &[], None)
            .iter()
            .all(|s| s.project_id == "on-project"));
    }

    #[test]
    fn a_change_is_looked_for_where_sessions_point_then_in_projects_then_stores() {
        let dir = tempfile::tempdir().expect("tempdir");
        let repo = dir.path().join("repo");
        std::fs::create_dir_all(repo.join("openspec/changes/add-x")).unwrap();
        std::fs::write(repo.join("openspec/changes/add-x/tasks.md"), "## 1. A\n- [x] 1.1 a\n- [ ] 1.2 b\n")
            .unwrap();
        let bare = dir.path().join("bare");
        std::fs::create_dir_all(&bare).unwrap();
        let projects = vec![
            project(serde_json::json!({ "id": "bare", "path": bare.to_string_lossy() })),
            project(serde_json::json!({ "id": "repo", "path": repo.to_string_lossy() })),
            project(serde_json::json!({
                "id": "s1", "path": "/elsewhere",
                "agent": { "spec": { "change": "add-z", "root": "/plans" } }
            })),
        ];
        let roots = locate_roots(&projects, "add-x", [PathBuf::from("/store")]);
        assert_eq!(roots, [PathBuf::from("/plans"), repo.clone(), PathBuf::from("/store")]);

        let status = okena_openspec::progress::change_status(
            SpecLink::to_change("add-x"),
            &roots,
            &|_, _| None,
        );
        assert!(status.found());
        assert_eq!(status.progress(), (1, 2));
        assert!(matches!(locate_change(&projects, "../nope"), ActionResult::Err(_)));
    }

    #[test]
    fn a_session_reads_its_own_link_first() {
        let projects = vec![project(serde_json::json!({
            "id": "s1",
            "agent": { "spec": { "change": "add-x", "group": 2, "ticket": "ENG-2" } }
        }))];
        let (link, from) = resolve_link(&projects, "s1").expect("linked");
        assert_eq!(link.change.as_deref(), Some("add-x"));
        assert_eq!(link.group, Some(2));
        assert_eq!(from, None);
    }

    #[test]
    fn a_sub_agent_inherits_the_change_but_not_the_ticket() {
        let projects = vec![
            project(serde_json::json!({
                "id": "parent",
                "agent": { "spec": { "change": "add-x", "ticket": "ENG-1", "verify_ticket": "ENG-9" } }
            })),
            project(serde_json::json!({ "id": "child", "started_by": "parent" })),
            project(serde_json::json!({ "id": "grandchild", "started_by": "child" })),
        ];
        let (link, from) = resolve_link(&projects, "grandchild").expect("inherited");
        assert_eq!(link.change.as_deref(), Some("add-x"));
        assert_eq!(link.verify_ticket.as_deref(), Some("ENG-9"));
        assert_eq!(link.ticket, None);
        assert_eq!(from.as_deref(), Some("parent"));
    }

    #[test]
    fn a_scaffolded_spec_session_is_on_its_change() {
        let projects = vec![project(serde_json::json!({
            "id": "s", "path": "/plans", "spec_change": "add-login"
        }))];
        let (link, _) = resolve_link(&projects, "s").expect("linked");
        assert_eq!(link.change.as_deref(), Some("add-login"));
        assert_eq!(link.root.as_deref(), Some("/plans"));
    }

    #[test]
    fn an_unlinked_session_or_a_loop_of_starters_is_on_nothing() {
        let projects = vec![
            project(serde_json::json!({ "id": "a", "started_by": "b" })),
            project(serde_json::json!({ "id": "b", "started_by": "a" })),
        ];
        assert!(resolve_link(&projects, "a").is_none());
        assert!(resolve_link(&projects, "missing").is_none());
    }

    #[test]
    fn sessions_on_a_change_include_sub_agents_and_say_who_waits() {
        let projects = vec![
            project(serde_json::json!({
                "id": "shaper", "name": "Spec: X", "custom_session": "Spec: X",
                "agent": { "spec": { "change": "add-x" } }
            })),
            project(serde_json::json!({
                "id": "ticket", "name": "ENG-1", "custom_session": "ENG-1",
                "started_by": "shaper",
                "agent": { "state": "needs_input" }
            })),
            project(serde_json::json!({
                "id": "other", "name": "other", "custom_session": "o",
                "agent": { "spec": { "change": "add-y" } }
            })),
            project(serde_json::json!({
                "id": "closed", "name": "closed", "custom_session": "c",
                "closed_at": 1, "agent": { "spec": { "change": "add-x" } }
            })),
        ];
        let on = sessions_on_change(&projects, "add-x");
        let ids: Vec<&str> = on.iter().map(|s| s.project_id.as_str()).collect();
        assert_eq!(ids, ["shaper", "ticket"]);
        assert!(!on[0].waiting && on[1].waiting);
    }

    #[test]
    fn a_ticket_brief_links_its_session() {
        let mut p = project(serde_json::json!({ "id": "s" }));
        let task: okena_core::tasks::Task = serde_json::from_value(serde_json::json!({
            "id": { "provider": "linear", "external_id": "u1" },
            "display_key": "ENG-7",
            "title": "Export endpoint",
            "description": "Part of OpenSpec change `add-board-export`. Project: x",
            "state": "todo",
            "state_name": "Todo",
            "url": "https://linear.app/x/ENG-7",
            "branch_name": "eng-7",
            "updated_at": "",
        }))
        .expect("task");
        link_from_ticket(&mut p, &task);
        let link = p.agent.and_then(|a| a.spec).expect("linked");
        assert_eq!(link.change.as_deref(), Some("add-board-export"));
        assert_eq!(link.ticket.as_deref(), Some("ENG-7"));
        assert_eq!(link.phase, Some(SpecPhase::Building));
    }

    #[test]
    fn a_long_title_is_cut_for_the_session_name() {
        assert_eq!(session_name("Add exports"), "Spec: Add exports");
        let long = "a".repeat(60);
        let name = session_name(&long);
        assert!(name.ends_with('…'));
        assert_eq!(name.chars().count(), "Spec: ".len() + NAME_LIMIT + 1);
    }

    #[test]
    fn the_repos_own_build_skill_is_what_the_brief_runs() {
        let prompts = briefs::PromptRoots::default();
        let with_skill = okena_openspec::workflow::SpecWorkflow {
            openspec: true,
            build_skill: true,
            idea_skill: true,
            cli: "scripts/openspec.sh".into(),
        };
        let text = brief(
            "Board exports",
            "Monthly, as PDF.",
            &[SpecSource::link("https://acme.slack.com/archives/C1/p2")],
            Some("feature"),
            "/r/webapp",
            &with_skill,
            &[],
            false,
            &prompts,
        );
        assert!(text.contains("Run `/build`"), "{text}");
        assert!(text.contains("scripts/openspec.sh"), "{text}");
        assert!(text.contains("`/idea`"), "{text}");
        assert!(text.contains("Type: feature"), "{text}");
        assert!(text.contains("Monthly, as PDF."), "{text}");
        assert!(text.contains("slack_read_thread"), "{text}");
        assert!(text.contains("okena_report_spec"), "{text}");
        for var in ["{title}", "{workflow}", "{sources}", "{cli}", "{idea_note}", "{>"] {
            assert!(!text.contains(var), "{var} left unfilled: {text}");
        }

        let bare = okena_openspec::workflow::SpecWorkflow {
            cli: "openspec".into(),
            ..Default::default()
        };
        let text = brief(
            "Board exports",
            "",
            &[],
            None,
            "/r/x",
            &bare,
            &[],
            false,
            &prompts,
        );
        assert!(text.contains("no `/build` skill"), "{text}");
        assert!(text.contains("openspec new change"), "{text}");
        assert!(!text.contains("Sources."), "no sources, no heading: {text}");
    }
}
