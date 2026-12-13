//! Finding, linking and creating a session's spec work: the I/O around
//! `okena_core::spec_detect`.
//!
//! Detection reads git, GitHub and Linear, and the classifier runs a model
//! for up to two minutes, so the daemon runs [`first_pass`] and [`classify`]
//! on its blocking pool with the projects copied out, and writes what they
//! found back with [`write`] under a brief lock. The classifier is a headless
//! `claude -p` run: it never types into the session it classifies.

use super::ActionResult;
use super::briefs;
use crate::workspace::persistence::AppSettings;
use crate::workspace::state::{ProjectData, WindowId, Workspace};
use okena_core::harness::AgentSessionState;
use okena_core::spec_detect::{self, ClassifierAnswer, Evidence, TicketSpec};
use okena_core::spec_work::SpecLink;
use okena_core::tasks::{GroupAxis, Task, TaskId};
use okena_knowledge::prompts::{Flow, Vars};
use okena_terminal::TerminalsRegistry;
use okena_terminal::backend::TerminalBackend;
use okena_workspace::context::WorkspaceCx;
use std::path::Path;
use std::time::Duration;

/// The task connection spec tickets live in: Linear only (decided
/// 2026-12-13).
pub const TICKET_PROVIDER: &str = "linear";
/// Longest the classifier may run.
const CLASSIFY_TIMEOUT: Duration = Duration::from_secs(120);
/// How much of each input the classifier is shown.
const SCREEN_LIMIT: usize = 6_000;
const LIST_LIMIT: usize = 60;
const PR_LIMIT: usize = 4;

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

// ─── Reading the session ────────────────────────────────────────────────────

fn git(dir: &str, args: &[&str]) -> Option<String> {
    let mut cmd = okena_core::process::command("git");
    cmd.arg("-C").arg(dir).args(args);
    let out = okena_core::process::safe_output_with_timeout(&mut cmd, Duration::from_secs(15)).ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_string())
}

/// The base a branch's own commits are counted from.
fn base_ref(dir: &str) -> Option<String> {
    ["origin/HEAD", "origin/main", "origin/master", "main", "master"]
        .into_iter()
        .find(|r| git(dir, &["rev-parse", "--verify", "--quiet", r]).is_some())
        .map(str::to_string)
}

/// A checkout the session works in.
struct Checkout {
    path: String,
    branch: Option<String>,
}

/// The session's directory and its worktrees, with their branches.
fn checkouts(projects: &[ProjectData], session: &ProjectData) -> Vec<Checkout> {
    let mut paths: Vec<String> = vec![session.path.clone()];
    for id in session.worktree_ids.iter().chain(&session.repo_ids) {
        if let Some(p) = projects.iter().find(|p| &p.id == id)
            && !paths.contains(&p.path)
        {
            paths.push(p.path.clone());
        }
    }
    // A task session's worktrees carry its task rather than a worktree id.
    let tasks: Vec<&str> = session.linked_tasks().map(|t| t.id.external_id.as_str()).collect();
    for p in projects.iter().filter(|p| p.worktree_info.is_some()) {
        if p.linked_tasks().any(|t| tasks.contains(&t.id.external_id.as_str()))
            && !paths.contains(&p.path)
        {
            paths.push(p.path.clone());
        }
    }
    paths
        .into_iter()
        .filter(|p| Path::new(p).exists())
        .map(|path| {
            let branch = git(&path, &["rev-parse", "--abbrev-ref", "HEAD"])
                .filter(|b| b != "HEAD" && !b.is_empty());
            Checkout { path, branch }
        })
        .collect()
}

/// Files a checkout's branch touched since its base, and its uncommitted ones.
fn touched_files(dir: &str) -> Vec<String> {
    let mut files: Vec<String> = Vec::new();
    if let Some(base) = base_ref(dir)
        && let Some(out) = git(dir, &["diff", "--name-only", &format!("{base}...HEAD")])
    {
        files.extend(out.lines().map(str::to_string));
    }
    if let Some(out) = git(dir, &["diff", "--name-only", "HEAD"]) {
        files.extend(out.lines().map(str::to_string));
    }
    files.sort();
    files.dedup();
    files
}

/// A checkout's own commits, one line each.
fn commits(dir: &str) -> Vec<String> {
    let Some(base) = base_ref(dir) else {
        return Vec::new();
    };
    git(dir, &["log", "--oneline", "-n", "30", &format!("{base}..HEAD")])
        .map(|out| out.lines().map(str::to_string).collect())
        .unwrap_or_default()
}

/// The session's pull requests' URLs, with what okena last saw of them.
fn pr_urls(session: &ProjectData) -> Vec<(String, String)> {
    let mut out: Vec<(String, String)> = Vec::new();
    if let Some(agent) = &session.agent {
        for pr in &agent.tracked_prs {
            out.push((pr.url.clone(), format!("{:?}", pr.state).to_lowercase()));
        }
        for asset in &agent.assets {
            if let Some(url) = asset.url.as_deref()
                && url.contains("/pull/")
                && !out.iter().any(|(u, _)| u == url)
            {
                out.push((url.to_string(), String::new()));
            }
        }
    }
    out
}

/// A PR's title and body, from `gh`.
fn pr_text(url: &str) -> Option<String> {
    let mut cmd = okena_core::process::command("gh");
    cmd.args(["pr", "view", url, "--json", "title,body,headRefName"]);
    let out = okena_core::process::safe_output_with_timeout(&mut cmd, Duration::from_secs(20)).ok()?;
    if !out.status.success() {
        return None;
    }
    let v: serde_json::Value = serde_json::from_slice(&out.stdout).ok()?;
    Some(format!(
        "{}\n{}\n\n{}",
        v["title"].as_str().unwrap_or_default(),
        v["headRefName"].as_str().unwrap_or_default(),
        v["body"].as_str().unwrap_or_default()
    ))
}

/// Everything the first pass reads, and the session's PR URLs.
pub struct Gathered {
    pub evidence: Evidence,
    pub commits: Vec<String>,
    pub prs: Vec<(String, String)>,
}

/// Read the session. Blocking: git and `gh`.
pub fn gather(projects: &[ProjectData], project_id: &str) -> Result<Gathered, String> {
    gather_with(projects, project_id, true)
}

/// [`gather`], reading the PRs' text from GitHub only when `read_prs`: a
/// caller holding the workspace lock reads git alone.
pub fn gather_with(projects: &[ProjectData], project_id: &str, read_prs: bool) -> Result<Gathered, String> {
    let session = projects
        .iter()
        .find(|p| p.id == project_id)
        .ok_or_else(|| format!("project not found: {project_id}"))?;
    let checkouts = checkouts(projects, session);
    let mut evidence = Evidence {
        paths: checkouts.iter().map(|c| c.path.clone()).collect(),
        branches: checkouts.iter().filter_map(|c| c.branch.clone()).collect(),
        brief: session.custom_session.clone(),
        tasks: session.linked_tasks().map(|t| t.display_key.clone()).collect(),
        ..Default::default()
    };
    if let Some(agent) = &session.agent {
        for b in &agent.pushed_branches {
            if !evidence.branches.contains(&b.branch) {
                evidence.branches.push(b.branch.clone());
            }
        }
        for pr in &agent.tracked_prs {
            if let Some(b) = &pr.branch
                && !evidence.branches.contains(b)
            {
                evidence.branches.push(b.clone());
            }
        }
    }
    let mut commit_lines = Vec::new();
    for c in &checkouts {
        evidence.files.extend(touched_files(&c.path));
        commit_lines.extend(commits(&c.path));
    }
    let prs = pr_urls(session);
    evidence.prs = prs
        .iter()
        .filter(|_| read_prs)
        .take(PR_LIMIT)
        .filter_map(|(url, _)| pr_text(url))
        .collect();
    Ok(Gathered {
        evidence,
        commits: commit_lines,
        prs,
    })
}

// ─── Tickets ────────────────────────────────────────────────────────────────

fn ticket(key: &str) -> Option<Task> {
    let provider = okena_tasks::provider_for(TICKET_PROVIDER)?;
    provider
        .get_task(&TaskId::new(TICKET_PROVIDER.to_string(), key.to_string()))
        .ok()
}

/// What a ticket says about its spec work: its own "Part of OpenSpec change"
/// line, else a sibling's in the same Linear project. Blocking: Linear.
pub fn resolve_ticket(key: &str) -> Option<TicketSpec> {
    let task = ticket(key)?;
    let project = task.group(&GroupAxis::Project).cloned();
    let mut change = task
        .description
        .as_deref()
        .and_then(okena_core::spec_work::change_from_brief);
    if change.is_none()
        && let Some(group) = &project
        && let Some(provider) = okena_tasks::provider_for(TICKET_PROVIDER)
        && let Ok(siblings) = provider.list_group(&GroupAxis::Project, &group.id)
    {
        change = siblings.iter().find_map(|t| {
            t.description
                .as_deref()
                .and_then(okena_core::spec_work::change_from_brief)
        });
    }
    Some(TicketSpec {
        change,
        project: project.map(|g| g.name),
        title: Some(task.title),
    })
}

/// Fill in what a link to a ticket leaves out: its change and project.
pub fn complete_link(mut link: SpecLink) -> SpecLink {
    if link.change.is_none()
        && let Some(key) = link.ticket.clone()
        && let Some(spec) = resolve_ticket(&key)
    {
        link.change = spec.change;
        if link.linear_project.is_none() {
            link.linear_project = spec.project;
        }
        if link.title.is_none() {
            link.title = spec.title;
        }
    }
    link
}

// ─── Candidates ─────────────────────────────────────────────────────────────

/// An open change on disk.
#[derive(Clone, Debug)]
pub struct ChangeCandidate {
    pub change: String,
    pub title: Option<String>,
    pub root: String,
}

/// The open changes in `roots`: their `openspec/changes/<id>/` directories,
/// and the `origin/spec/<id>` branches `/build` writes a change on before it
/// is merged.
pub fn open_changes(roots: &[std::path::PathBuf]) -> Vec<ChangeCandidate> {
    let mut out: Vec<ChangeCandidate> = Vec::new();
    for root in roots {
        let dir = root.join("openspec").join("changes");
        let root_s = root.to_string_lossy().to_string();
        if let Ok(entries) = std::fs::read_dir(&dir) {
            let mut ids: Vec<String> = entries
                .flatten()
                .filter(|e| e.path().is_dir())
                .map(|e| e.file_name().to_string_lossy().to_string())
                .filter(|id| id != "archive" && okena_core::specs::is_kebab_id(id))
                .collect();
            ids.sort();
            for id in ids {
                if out.iter().any(|c| c.change == id) {
                    continue;
                }
                let title = std::fs::read_to_string(dir.join(&id).join("proposal.md"))
                    .ok()
                    .and_then(|md| okena_openspec::progress::proposal_title(&md));
                out.push(ChangeCandidate {
                    change: id,
                    title,
                    root: root_s.clone(),
                });
            }
        }
        if let Some(branches) = git(&root_s, &["branch", "-r", "--list", "origin/spec/*"]) {
            for b in branches.lines() {
                if let Some(id) = spec_detect::change_in_branch(b)
                    && !out.iter().any(|c| c.change == id)
                {
                    out.push(ChangeCandidate {
                        change: id,
                        title: None,
                        root: root_s.clone(),
                    });
                }
            }
        }
    }
    out
}

/// Where a session's candidates are looked for: its own roots, and every
/// root another session's spec link names.
fn candidate_roots(projects: &[ProjectData], project_id: &str) -> Vec<std::path::PathBuf> {
    let mut roots = super::spec_work::candidate_roots(projects, project_id, &SpecLink::default());
    for p in projects {
        if let Some(root) = p.agent.as_ref().and_then(|a| a.spec.as_ref()).and_then(|l| l.root.clone()) {
            let root = std::path::PathBuf::from(root);
            if !roots.contains(&root) {
                roots.push(root);
            }
        }
    }
    roots
}

/// The person's Linear tickets, or none when Linear is not connected.
fn my_tickets() -> Vec<Task> {
    okena_tasks::provider_for(TICKET_PROVIDER)
        .and_then(|p| p.list_assigned().ok())
        .unwrap_or_default()
}

/// What a session can be linked to. Blocking: disk, git, Linear.
pub fn candidates(projects: &[ProjectData], project_id: &str) -> ActionResult {
    if !projects.iter().any(|p| p.id == project_id) {
        return ActionResult::Err(format!("project not found: {project_id}"));
    }
    let changes: Vec<serde_json::Value> = open_changes(&candidate_roots(projects, project_id))
        .into_iter()
        .map(|c| serde_json::json!({ "change": c.change, "title": c.title, "root": c.root }))
        .collect();
    let tickets: Vec<serde_json::Value> = my_tickets()
        .into_iter()
        .filter(|t| !matches!(t.state, okena_core::tasks::TaskState::Done | okena_core::tasks::TaskState::Canceled))
        .map(|t| {
            serde_json::json!({
                "key": t.display_key,
                "title": t.title,
                "project": t.group(&GroupAxis::Project).map(|g| g.name.clone()),
                "change": t.description.as_deref().and_then(okena_core::spec_work::change_from_brief),
            })
        })
        .collect();
    ActionResult::Ok(Some(serde_json::json!({
        "changes": changes,
        "tickets": tickets,
    })))
}

// ─── The two passes ─────────────────────────────────────────────────────────

/// The first pass. Blocking.
pub fn first_pass(gathered: &Gathered) -> Option<SpecLink> {
    spec_detect::detect(&gathered.evidence, &mut |key| resolve_ticket(key))
}

fn lines(items: impl IntoIterator<Item = String>) -> String {
    let v: Vec<String> = items.into_iter().take(LIST_LIMIT).collect();
    if v.is_empty() { "(none)".into() } else { v.join("\n") }
}

/// The end of `text`, at most `limit` bytes, cut on a character boundary.
fn tail(text: &str, limit: usize) -> &str {
    if text.len() <= limit {
        return text;
    }
    let mut at = text.len() - limit;
    while !text.is_char_boundary(at) {
        at += 1;
    }
    &text[at..]
}

/// The classifier's prompt.
pub fn classifier_prompt(
    projects: &[ProjectData],
    settings: &AppSettings,
    session: &ProjectData,
    gathered: &Gathered,
    screen: &str,
    changes: &[ChangeCandidate],
    tickets: &[Task],
) -> String {
    let prompts = briefs::prompt_roots(projects, settings);
    let mut vars = Vars::new();
    vars.insert("session", session.name.clone());
    vars.insert(
        "brief",
        session.custom_session.as_deref().map(briefs::block).unwrap_or_default(),
    );
    vars.insert("branches", lines(gathered.evidence.branches.iter().cloned()));
    vars.insert("files", lines(gathered.evidence.files.iter().cloned()));
    vars.insert(
        "prs",
        lines(gathered.evidence.prs.iter().map(|t| tail(t, 1_500).to_string())),
    );
    vars.insert("screen", tail(screen, SCREEN_LIMIT).to_string());
    vars.insert(
        "changes",
        lines(changes.iter().map(|c| match &c.title {
            Some(t) => format!("{}: {t}", c.change),
            None => c.change.clone(),
        })),
    );
    vars.insert(
        "tickets",
        lines(tickets.iter().map(|t| {
            let project = t.group(&GroupAxis::Project).map(|g| g.name.as_str()).unwrap_or("no project");
            format!("{}: {}, {project}", t.display_key, t.title)
        })),
    );
    briefs::build(Flow::SpecDetect, &prompts, &vars).rendered.text
}

/// Run the classifier headless. Blocking, up to [`CLASSIFY_TIMEOUT`].
///
/// `claude -p` with the flow's model (haiku): a single answer, nothing typed
/// into any session. Agents other than Claude Code have no equivalent okena
/// drives yet, so the classifier always runs `claude`.
pub fn run_classifier(prompt: &str, model: Option<&str>, cwd: &str) -> Result<Option<ClassifierAnswer>, String> {
    let mut cmd = okena_core::process::command("claude");
    cmd.arg("-p").arg(prompt);
    if let Some(model) = model {
        cmd.args(["--model", model]);
    }
    if Path::new(cwd).is_dir() {
        cmd.current_dir(cwd);
    }
    for var in okena_core::process::AGENT_SESSION_VARS {
        cmd.env_remove(var);
    }
    cmd.env_remove("OKENA_TERMINAL_ID");
    let out = okena_core::process::safe_output_with_timeout(&mut cmd, CLASSIFY_TIMEOUT)
        .map_err(|e| format!("could not run claude: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr);
        return Err(format!(
            "claude failed: {}",
            err.lines().last().unwrap_or("no output").trim()
        ));
    }
    Ok(spec_detect::parse_answer(&String::from_utf8_lossy(&out.stdout)))
}

/// Both inputs the classifier needs beyond the session. Blocking.
pub fn classify(
    projects: &[ProjectData],
    settings: &AppSettings,
    project_id: &str,
    gathered: &Gathered,
    screen: &str,
) -> Result<(Option<ClassifierAnswer>, Vec<String>), String> {
    let session = projects
        .iter()
        .find(|p| p.id == project_id)
        .ok_or_else(|| format!("project not found: {project_id}"))?;
    let changes = open_changes(&candidate_roots(projects, project_id));
    let tickets = my_tickets();
    let prompt = classifier_prompt(projects, settings, session, gathered, screen, &changes, &tickets);
    let prompts = briefs::prompt_roots(projects, settings);
    let model = briefs::launch_model(Flow::SpecDetect, &prompts, None).for_agent("claude");
    let answer = run_classifier(&prompt, model.as_deref(), &session.path)?;
    Ok((answer, changes.into_iter().map(|c| c.change).collect()))
}

// ─── Writing back ───────────────────────────────────────────────────────────

/// Change a session's agent state under the lock, and tell clients.
pub fn write(
    ws: &mut Workspace,
    project_id: &str,
    cx: &mut impl WorkspaceCx,
    f: impl FnOnce(&mut AgentSessionState) -> Result<(), String>,
) -> ActionResult {
    let Some(p) = ws.data.projects.iter_mut().find(|p| p.id == project_id) else {
        return ActionResult::Err(format!("project not found: {project_id}"));
    };
    let state = p.agent.get_or_insert_with(Default::default);
    if let Err(e) = f(state) {
        return ActionResult::Err(e);
    }
    let out = serde_json::json!({
        "project_id": project_id,
        "spec": state.spec,
        "detect": state.spec_detect,
    });
    ws.notify_data(cx);
    ActionResult::Ok(Some(out))
}

/// A pass started.
pub fn mark_running(ws: &mut Workspace, project_id: &str, cx: &mut impl WorkspaceCx) -> ActionResult {
    write(ws, project_id, cx, |s| {
        spec_detect::begin(s, now_ms());
        Ok(())
    })
}

/// The first pass's result.
pub fn record_found(ws: &mut Workspace, project_id: &str, link: Option<SpecLink>, cx: &mut impl WorkspaceCx) -> ActionResult {
    write(ws, project_id, cx, |s| {
        spec_detect::found(s, link, now_ms());
        Ok(())
    })
}

/// The classifier's result, or why it could not run.
pub fn record_classified(
    ws: &mut Workspace,
    project_id: &str,
    result: Result<(Option<ClassifierAnswer>, Vec<String>), String>,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    write(ws, project_id, cx, |s| {
        match result {
            Ok((answer, known)) => spec_detect::classified(s, answer.as_ref(), &known, now_ms()),
            Err(e) => {
                if let Some(d) = s.spec_detect.as_mut() {
                    d.classified = true;
                }
                spec_detect::failed(s, e, now_ms());
            }
        }
        Ok(())
    })
}

/// Whether the classifier should run after an empty first pass: once on its
/// own, again whenever asked.
pub fn wants_classifier(state: Option<&AgentSessionState>, again: bool) -> bool {
    again || !state.and_then(|s| s.spec_detect.as_ref()).is_some_and(|d| d.classified)
}

/// The person linked or unlinked the session. The link is already completed
/// from its ticket (`complete_link`, off the lock).
pub fn set_link(ws: &mut Workspace, project_id: &str, link: Option<SpecLink>, cx: &mut impl WorkspaceCx) -> ActionResult {
    if let Some(change) = link.as_ref().and_then(|l| l.change.as_deref())
        && !okena_core::specs::is_kebab_id(change)
    {
        return ActionResult::Err(format!("`{change}` is not a change id"));
    }
    write(ws, project_id, cx, |s| {
        spec_detect::set_by_person(s, link, now_ms());
        Ok(())
    })
}

/// The person answered detection.
pub fn answer(ws: &mut Workspace, project_id: &str, answer: &str, cx: &mut impl WorkspaceCx) -> ActionResult {
    let now = now_ms();
    write(ws, project_id, cx, |s| match answer {
        "accept" => spec_detect::accept(s),
        "dismiss" => {
            spec_detect::dismiss(s, now);
            Ok(())
        }
        "undo" => spec_detect::undo(s, now),
        other => Err(format!("unknown answer `{other}`: accept, dismiss or undo")),
    })
}

// ─── Making tracked work of a session ───────────────────────────────────────

/// What the session did, for a retro brief: branches, commits, PRs, tickets.
pub fn work_summary(session: &ProjectData, gathered: &Gathered) -> String {
    let mut out = String::new();
    let mut section = |title: &str, items: &[String]| {
        if !items.is_empty() {
            out.push_str(&format!("{title}:\n"));
            for i in items.iter().take(LIST_LIMIT) {
                out.push_str(&format!("- {i}\n"));
            }
        }
    };
    if let Some(goal) = &session.custom_session {
        section("Its goal", std::slice::from_ref(goal));
    }
    section("Branches", &gathered.evidence.branches);
    section("Commits", &gathered.commits);
    let prs: Vec<String> = gathered
        .prs
        .iter()
        .map(|(url, state)| if state.is_empty() { url.clone() } else { format!("{url} ({state})") })
        .collect();
    section("Pull requests", &prs);
    let tickets: Vec<String> = session
        .linked_tasks()
        .map(|t| format!("{} {}", t.display_key, t.title))
        .collect();
    section("Tickets it is linked to", &tickets);
    if out.is_empty() {
        out.push_str("(okena found no branches, commits or pull requests; ask the session's agent or me)\n");
    }
    out.trim_end().to_string()
}

/// Start the agent that turns a session's work into a spec or a task. The
/// session's work was read off the lock (`gather`); this creates the agent's
/// session and spawns it.
#[allow(clippy::too_many_arguments)]
pub fn from_session(
    ws: &mut Workspace,
    window_id: WindowId,
    project_id: &str,
    mode: &str,
    root: Option<String>,
    work: String,
    agent_command: Option<String>,
    model: Option<String>,
    backend: &dyn TerminalBackend,
    terminals: &TerminalsRegistry,
    settings: &AppSettings,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    let flow = match mode {
        "spec" => Flow::SessionToSpec,
        "task" => Flow::SessionToTask,
        other => return ActionResult::Err(format!("unknown mode `{other}`: spec or task")),
    };
    let Some(session) = ws.data.projects.iter().find(|p| p.id == project_id).cloned() else {
        return ActionResult::Err(format!("project not found: {project_id}"));
    };
    // A spec is written in an OpenSpec root: the one asked for, else the
    // session's own checkout when it has `openspec/`.
    let root_path = match (flow, root) {
        (Flow::SessionToSpec, Some(key)) => {
            match super::specs::resolve_root(&ws.data.projects, settings, Some(&key)) {
                Ok(r) => r.path,
                Err(e) => return ActionResult::Err(e),
            }
        }
        (Flow::SessionToSpec, None) => {
            // The session's own checkouts first, then the roots other
            // sessions' specs live in.
            let roots = candidate_roots(&ws.data.projects, project_id);
            match roots.into_iter().find(|r| r.join("openspec").is_dir()) {
                Some(r) => r.to_string_lossy().to_string(),
                None => {
                    return ActionResult::Err(
                        "the session's checkout has no openspec/ folder: pick the repository to write the spec in".into(),
                    );
                }
            }
        }
        _ => session.path.clone(),
    };
    let prompts = briefs::prompt_roots(&ws.data.projects, settings);
    let mut vars = Vars::new();
    vars.insert("session", session.name.clone());
    vars.insert("session_id", session.id.clone());
    vars.insert("work", work);
    vars.insert("root_path", root_path.clone());
    if flow == Flow::SessionToSpec {
        let workflow = okena_openspec::workflow::detect(Path::new(&root_path));
        vars.insert("workflow", super::spec_work::workflow_note_for(&workflow, &prompts));
    }
    let opening = briefs::build(flow, &prompts, &vars).rendered.text;

    let label = match flow {
        Flow::SessionToSpec => format!("Spec: {}", session.name),
        _ => format!("Task: {}", session.name),
    };
    let name: String = label.chars().take(56).collect();
    let new_id = match ws.add_project(name.clone(), root_path.clone(), true, &settings.hooks, window_id, cx) {
        Ok(id) => id,
        Err(e) => return ActionResult::Err(format!("could not create the session: {e}")),
    };
    ws.place_in_space_of(&new_id, std::slice::from_ref(&session.id));
    let command = super::agent_context::launch_command(settings, agent_command.as_deref());
    let install = super::agent_context::install(&command, &[]);
    let shell = super::specs::spec_agent_shell(
        settings,
        agent_command.as_deref(),
        &opening,
        &install,
        &briefs::launch_model(flow, &prompts, model),
    );
    if let Some(p) = ws.data.projects.iter_mut().find(|p| p.id == new_id) {
        p.custom_session = Some(label);
        if flow == Flow::SessionToSpec {
            p.agent.get_or_insert_with(Default::default).spec = Some(SpecLink {
                root: Some(root_path.clone()),
                title: Some(session.name.clone()),
                phase: Some(okena_core::spec_work::SpecPhase::Shaping),
                source: Some(format!("made from session {}", session.name)),
                ..Default::default()
            });
        }
        if let Some(shell) = shell {
            p.default_shell = Some(shell);
        }
    }
    if let ActionResult::Err(e) = super::spawn_session_terminals(ws, &new_id, backend, terminals, settings, cx) {
        log::warn!("[specs] session-to-{mode} terminal failed to spawn: {e}");
    }
    ws.notify_data(cx);
    ActionResult::Ok(Some(serde_json::json!({
        "project_id": new_id,
        "name": name,
        "root": root_path,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_classifier_runs_once_on_its_own_and_again_when_asked() {
        let mut s = AgentSessionState::default();
        assert!(wants_classifier(Some(&s), false));
        spec_detect::classified(&mut s, None, &[], 1);
        assert!(!wants_classifier(Some(&s), false));
        assert!(wants_classifier(Some(&s), true));
    }

    #[test]
    fn a_tail_is_cut_on_a_character_boundary() {
        assert_eq!(tail("abc", 10), "abc");
        assert_eq!(tail("aéb", 2), "b");
        assert_eq!(tail("abcdef", 3), "def");
    }

    #[test]
    fn open_changes_skip_the_archive_and_read_titles() {
        let dir = tempfile::tempdir().expect("tempdir");
        let changes = dir.path().join("openspec/changes");
        std::fs::create_dir_all(changes.join("archive/2026-01-01-old")).unwrap();
        std::fs::create_dir_all(changes.join("add-login")).unwrap();
        std::fs::write(changes.join("add-login/proposal.md"), "# Add login\n\nWhy").unwrap();
        let found = open_changes(&[dir.path().to_path_buf()]);
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].change, "add-login");
        assert_eq!(found[0].title.as_deref(), Some("Add login"));
    }

    #[test]
    fn the_work_summary_lists_what_okena_found() {
        let session: ProjectData = serde_json::from_value(serde_json::json!({
            "id": "s", "name": "s", "path": "/r", "is_visible": true, "layout": null,
            "custom_session": "Fix invoices",
        }))
        .unwrap();
        let gathered = Gathered {
            evidence: Evidence {
                branches: vec!["fix-invoices".into()],
                ..Default::default()
            },
            commits: vec!["abc123 Fix totals".into()],
            prs: vec![("https://github.com/o/r/pull/7".into(), "merged".into())],
        };
        let text = work_summary(&session, &gathered);
        assert!(text.contains("- Fix invoices"), "{text}");
        assert!(text.contains("- fix-invoices"), "{text}");
        assert!(text.contains("- abc123 Fix totals"), "{text}");
        assert!(text.contains("pull/7 (merged)"), "{text}");
    }
}
