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
    let facts = studio_facts_for(spec);
    match serde_json::to_value(facts) {
        Ok(v) => ActionResult::Ok(Some(v)),
        Err(e) => ActionResult::Err(format!("could not serialize the studio: {e}")),
    }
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
