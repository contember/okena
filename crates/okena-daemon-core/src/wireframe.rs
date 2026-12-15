//! Wireframes, the daemon's half (`docs/reference/wireframes.md`): answers
//! `WireframeRegister` / `WireframeStatus` / `WireframeReview` /
//! `WireframeCreate` / `WireframeShare` / `WireframeOpen`.
//!
//! A record is kept on the session that waits on it
//! ([`okena_core::harness::AgentSessionState::wireframes`]); the session
//! drawing it is its `made_by` when that is another one. Everything that
//! decides is in [`okena_core::wireframe`]; this module finds the sessions,
//! keeps the records, words what each agent is told and posts to Linear. The
//! command loop sends the words with `agent_send_instruction` through the
//! self bridge, so nothing here waits on a terminal.

use std::collections::BTreeMap;
use std::path::Path;

use okena_core::harness::AgentSessionState;
use okena_core::wireframe::{
    self as wf, RelayRequest, ReviewVerdict, ScreenNote, WireframeRecord, WireframeStatus,
    WireframeUpdate,
};
use okena_workspace::context::WorkspaceCx;
use okena_workspace::state::Workspace;
use serde_json::{Value, json};

/// Something to type into a session's agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Message {
    pub session: String,
    pub text: String,
}

/// Renders a partial (`{>name}`) with variables: the machine's knowledge
/// roots in the daemon, plain built-ins in tests.
pub(crate) type Render<'r> = &'r (dyn Fn(&str, &BTreeMap<&str, String>) -> String + Sync);

pub(crate) fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64)
}

fn records(ws: &Workspace, session: &str) -> Vec<WireframeRecord> {
    ws.project(session)
        .and_then(|p| p.agent.as_ref())
        .map(|a| a.wireframes.clone())
        .unwrap_or_default()
}

fn agent_mut<'w>(
    ws: &'w mut Workspace,
    session: &str,
) -> Result<&'w mut AgentSessionState, String> {
    let project = ws
        .data
        .projects
        .iter_mut()
        .find(|p| p.id == session)
        .ok_or_else(|| format!("project not found: {session}"))?;
    Ok(project.agent.get_or_insert_with(Default::default))
}

/// The session keeping the record `caller` draws: one whose record names it
/// as maker (with `id`, that record), else the caller itself.
fn owner_for(ws: &Workspace, caller: &str, id: Option<&str>) -> Result<String, String> {
    let own = records(ws, caller);
    if let Some(id) = id {
        if own.iter().any(|r| r.id == id) {
            return Ok(caller.to_string());
        }
        return ws
            .data
            .projects
            .iter()
            .find(|p| {
                p.agent.as_ref().is_some_and(|a| {
                    a.wireframes
                        .iter()
                        .any(|r| r.id == id && r.made_by.as_deref() == Some(caller))
                })
            })
            .map(|p| p.id.clone())
            .ok_or_else(|| format!("no wireframe `{id}` for this session"));
    }
    Ok(ws
        .data
        .projects
        .iter()
        .filter(|p| p.id != caller && !p.is_closed())
        .find(|p| {
            p.agent.as_ref().is_some_and(|a| {
                a.wireframes.iter().any(|r| {
                    r.made_by.as_deref() == Some(caller) && r.status != WireframeStatus::Approved
                })
            })
        })
        .map_or_else(|| caller.to_string(), |p| p.id.clone()))
}

/// The change a session is on, its own link or its parent's.
fn change_of(ws: &Workspace, session: &str) -> Option<String> {
    okena_app_core::workspace::actions::execute::spec_link_of(&ws.data.projects, session)
        .and_then(|(link, _)| link.change)
}

/// Keep what `caller` registered. Returns the session keeping it and the
/// record.
pub(crate) fn register(
    ws: &mut Workspace,
    caller: &str,
    mut update: WireframeUpdate,
    now: u64,
    cx: &mut impl WorkspaceCx,
) -> Result<(String, WireframeRecord), String> {
    if ws.project(caller).is_none() {
        return Err(format!("project not found: {caller}"));
    }
    let owner = owner_for(ws, caller, update.id.as_deref())?;
    if update.change.is_none() {
        update.change = change_of(ws, &owner);
    }
    if update.tasks.is_empty()
        && let Some(p) = ws.project(&owner)
    {
        update.tasks = p.linked_tasks().map(|t| t.display_key.clone()).collect();
    }
    let made_by = (owner != caller).then_some(caller);
    let agent = agent_mut(ws, &owner)?;
    let record = wf::register(&mut agent.wireframes, update, made_by, now)?;
    ws.notify_data(cx);
    Ok((owner, record))
}

/// What `okena_wireframe_status` answers: the records the session keeps and
/// the ones it draws for others, each with the session keeping it.
pub(crate) fn status(ws: &Workspace, caller: &str) -> Result<Value, String> {
    if ws.project(caller).is_none() {
        return Err(format!("project not found: {caller}"));
    }
    let mut out = Vec::new();
    for p in &ws.data.projects {
        let Some(agent) = &p.agent else { continue };
        for r in &agent.wireframes {
            if p.id == caller || r.made_by.as_deref() == Some(caller) {
                let mut v = serde_json::to_value(r).map_err(|e| e.to_string())?;
                v["owner"] = json!(p.id);
                v["may_build_ui"] = json!(r.status == WireframeStatus::Approved);
                out.push(v);
            }
        }
    }
    Ok(json!({ "wireframes": out }))
}

/// Apply a person's verdict. `adopt` is the change's discovered draft, for a
/// `change:<id>` record not kept yet.
#[allow(clippy::too_many_arguments)]
pub(crate) fn review(
    ws: &mut Workspace,
    owner: &str,
    id: &str,
    verdict: ReviewVerdict,
    text: &str,
    screens: Vec<ScreenNote>,
    adopt: Option<WireframeRecord>,
    now: u64,
    cx: &mut impl WorkspaceCx,
) -> Result<WireframeRecord, String> {
    let agent = agent_mut(ws, owner)?;
    let i = match agent.wireframes.iter().position(|r| r.id == id) {
        Some(i) => i,
        None => match adopt.filter(|d| d.id == id) {
            Some(draft) => {
                agent.wireframes.push(wf::adopt(draft, now));
                agent.wireframes.len() - 1
            }
            None => return Err(format!("no wireframe `{id}` on this session")),
        },
    };
    let record = &mut agent.wireframes[i];
    wf::review(record, verdict, text, screens, now)?;
    let record = record.clone();
    ws.notify_data(cx);
    Ok(record)
}

fn open_session(ws: &Workspace, id: &str) -> bool {
    ws.project(id)
        .is_some_and(|p| p.agent_role().is_some() && !p.is_closed())
}

/// Who is told what after a verdict: on changes, the maker (else the
/// session) with the feedback; on approval, the maker that it is done and
/// the waiting session that it may build.
pub(crate) fn review_messages(
    ws: &Workspace,
    owner: &str,
    record: &WireframeRecord,
    render: Render<'_>,
) -> Vec<Message> {
    let Some(last) = record.feedback.last() else {
        return Vec::new();
    };
    let maker = record.made_by.clone().filter(|m| m != owner);
    let mut vars: BTreeMap<&str, String> = BTreeMap::new();
    vars.insert("title", record.title.clone());
    vars.insert("revision", record.revision.to_string());
    vars.insert("next", (record.revision + 1).to_string());
    vars.insert("id", record.id.clone());
    let mut out = Vec::new();
    match last.verdict {
        ReviewVerdict::RequestChanges => {
            vars.insert("feedback", wf::feedback_text(last));
            let to = maker.unwrap_or_else(|| owner.to_string());
            if open_session(ws, &to) {
                out.push(Message {
                    text: render("{>wireframe-changes-requested}", &vars),
                    session: to,
                });
            }
        }
        ReviewVerdict::Approve => {
            let said = wf::feedback_text(last);
            vars.insert(
                "feedback",
                if said.trim().is_empty() {
                    String::new()
                } else {
                    format!(", with a note: {}", said.trim())
                },
            );
            if let Some(m) = maker.as_ref().filter(|m| open_session(ws, m)) {
                out.push(Message {
                    session: m.clone(),
                    text: render("{>wireframe-approved-maker}", &vars),
                });
            }
            let pull = match (&record.made_on, &record.branch) {
                (Some(machine), Some(branch)) => {
                    let mut p = vars.clone();
                    p.insert("machine", machine.clone());
                    p.insert("branch", branch.clone());
                    format!("{} ", render("{>wireframe-pull}", &p).trim())
                }
                _ => String::new(),
            };
            vars.insert("pull", pull);
            vars.insert(
                "where",
                record
                    .root
                    .clone()
                    .unwrap_or_else(|| wf::design_dir(record.change.as_deref())),
            );
            if open_session(ws, owner) {
                out.push(Message {
                    session: owner.to_string(),
                    text: render("{>wireframe-approved}", &vars),
                });
            }
        }
    }
    out
}

/// The `wireframe-create` variables for session `session`.
pub(crate) fn create_vars(
    ws: &Workspace,
    session: &str,
    note: &str,
    relay: Option<&RelayRequest>,
    render: Render<'_>,
) -> Result<BTreeMap<&'static str, String>, String> {
    let p = ws
        .project(session)
        .ok_or_else(|| format!("project not found: {session}"))?;
    let link =
        okena_app_core::workspace::actions::execute::spec_link_of(&ws.data.projects, session)
            .map(|(l, _)| l);
    let change = relay
        .and_then(|r| r.change.clone())
        .or_else(|| link.as_ref().and_then(|l| l.change.clone()));
    let tasks: Vec<&okena_core::tasks::TaskRef> = p.linked_tasks().collect();
    let title = relay
        .map(|r| r.title.clone())
        .filter(|t| !t.trim().is_empty())
        .or_else(|| link.as_ref().and_then(|l| l.title.clone()))
        .or_else(|| change.clone())
        .or_else(|| {
            tasks
                .first()
                .map(|t| format!("{} {}", t.display_key, t.title))
        })
        .unwrap_or_else(|| p.name.clone());
    let mut work = Vec::new();
    if let Some(c) = &change {
        work.push(format!("It is for OpenSpec change `{c}`."));
    }
    for t in &tasks {
        work.push(format!("Ticket {}: {} ({})", t.display_key, t.title, t.url));
    }
    if let Some(r) = relay {
        for t in &r.tasks {
            work.push(format!("Ticket {t}."));
        }
    }
    if work.is_empty() {
        work.push(format!("It is for the work of session {}.", p.name));
    }
    let note = note.trim();
    let mut vars = BTreeMap::new();
    vars.insert("title", title.clone());
    vars.insert("work", work.join("\n"));
    vars.insert(
        "note",
        if note.is_empty() {
            String::new()
        } else {
            format!(
                "\n\nWhat the person asked for:\n\n> {}",
                note.replace('\n', "\n> ")
            )
        },
    );
    vars.insert("change", change.clone().unwrap_or_default());
    let design_dir = relay
        .map(|r| r.design_dir.clone())
        .unwrap_or_else(|| wf::design_dir(change.as_deref()));
    vars.insert("design_dir", design_dir.clone());
    vars.insert(
        "relay",
        match relay {
            Some(r) => {
                let mut v: BTreeMap<&str, String> = BTreeMap::new();
                v.insert("machine", r.machine.clone());
                v.insert("branch", r.branch.clone());
                v.insert("design_dir", design_dir);
                v.insert("title", title);
                format!("\n\n{}", render("{>wireframe-relay}", &v).trim())
            }
            None => String::new(),
        },
    );
    Ok(vars)
}

/// Record that a wireframe is being drawn for `owner`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn placeholder(
    ws: &mut Workspace,
    owner: &str,
    title: &str,
    made_by: Option<String>,
    made_on: Option<String>,
    branch: Option<String>,
    relay: Option<wf::WireframeRelay>,
    now: u64,
    cx: &mut impl WorkspaceCx,
) -> Result<WireframeRecord, String> {
    let change = change_of(ws, owner);
    let tasks: Vec<String> = ws
        .project(owner)
        .map(|p| p.linked_tasks().map(|t| t.display_key.clone()).collect())
        .unwrap_or_default();
    let agent = agent_mut(ws, owner)?;
    let mut record = wf::placeholder(
        &mut agent.wireframes,
        title,
        change,
        tasks,
        made_by,
        made_on,
        now,
    );
    if (branch.is_some() || relay.is_some())
        && let Some(r) = agent.wireframes.iter_mut().find(|r| r.id == record.id)
    {
        if branch.is_some() {
            r.branch = branch;
        }
        if relay.is_some() {
            r.relay = relay;
        }
        record = r.clone();
    }
    ws.notify_data(cx);
    Ok(record)
}

/// What a `mode: elsewhere` create answers, for the machine that draws it:
/// the branch, change, folder and repository of the session's checkout.
pub(crate) fn elsewhere_facts(ws: &Workspace, session: &str) -> Result<Value, String> {
    let p = ws
        .project(session)
        .ok_or_else(|| format!("project not found: {session}"))?;
    let checkout = crate::test_env::checkouts(ws, session)?
        .into_iter()
        .next()
        .map(|c| c.path)
        .unwrap_or_else(|| p.path.clone().into());
    let branch = okena_git::repository::get_current_branch(&checkout);
    let repo = crate::test_env::repo_of(&checkout);
    let change = change_of(ws, session);
    Ok(json!({
        "branch": branch,
        "repo": repo.key,
        "change": change,
        "design_dir": wf::design_dir(change.as_deref()),
        "title": p.name,
        "tasks": p.linked_tasks().map(|t| t.display_key.clone()).collect::<Vec<_>>(),
        "agent_command": p.agent_command(),
    }))
}

/// The project on this machine that is a checkout of `repo` (a
/// `github.com/owner/name` key): a main checkout, not a session or worktree.
pub(crate) fn local_clone_of(ws: &Workspace, repo: &str) -> Option<(String, String)> {
    ws.data
        .projects
        .iter()
        .filter(|p| p.agent_role().is_none() && p.worktree_info.is_none() && !p.is_closed())
        .find(|p| crate::test_env::repo_of(Path::new(&p.path)).key == repo)
        .map(|p| (p.id.clone(), p.path.clone()))
}

/// The record `id` kept on `owner`.
pub(crate) fn find(ws: &Workspace, owner: &str, id: &str) -> Result<WireframeRecord, String> {
    records(ws, owner)
        .into_iter()
        .find(|r| r.id == id)
        .ok_or_else(|| format!("no wireframe `{id}` on this session"))
}

// ─── Linear ─────────────────────────────────────────────────────────────────

/// What sharing needs, copied out under the lock.
#[derive(Clone, Debug)]
pub(crate) struct SharePlan {
    pub record: WireframeRecord,
    /// `(provider, key)` per ticket.
    pub tickets: Vec<(String, String)>,
    pub from: String,
}

pub(crate) fn share_plan(ws: &Workspace, owner: &str, id: &str) -> Result<SharePlan, String> {
    let record = find(ws, owner, id)?;
    let p = ws
        .project(owner)
        .ok_or_else(|| format!("project not found: {owner}"))?;
    let linked: Vec<(String, String)> = p
        .linked_tasks()
        .map(|t| (t.id.provider.clone(), t.display_key.clone()))
        .collect();
    let mut tickets: Vec<(String, String)> = record
        .tasks
        .iter()
        .map(|k| {
            linked
                .iter()
                .find(|(_, key)| key == k)
                .cloned()
                .unwrap_or_else(|| ("linear".to_string(), k.clone()))
        })
        .collect();
    if tickets.is_empty() {
        tickets = linked;
    }
    if tickets.is_empty() {
        return Err("this wireframe is on no ticket: the session has none to post it on".into());
    }
    Ok(SharePlan {
        record,
        tickets,
        from: format!("session {}", p.name),
    })
}

/// Where a share goes: uploads and comments. The daemon's is the task
/// provider; tests use a fake.
pub(crate) trait Poster {
    fn upload(&self, provider: &str, name: &str, bytes: Vec<u8>) -> Result<String, String>;
    fn comment(&self, provider: &str, key: &str, body: &str) -> Result<(), String>;
}

pub(crate) struct ProviderPoster;

impl Poster for ProviderPoster {
    fn upload(&self, provider: &str, name: &str, bytes: Vec<u8>) -> Result<String, String> {
        okena_tasks::provider_for(provider)
            .ok_or_else(|| format!("no task provider `{provider}`"))?
            .upload_file(name, "image/png", bytes)
            .map_err(|e| e.to_string())
    }

    fn comment(&self, provider: &str, key: &str, body: &str) -> Result<(), String> {
        okena_tasks::provider_for(provider)
            .ok_or_else(|| format!("no task provider `{provider}`"))?
            .add_comment(&okena_core::tasks::TaskId::new(provider, key), body)
            .map_err(|e| e.to_string())
    }
}

/// Post the wireframe on each ticket not already carrying this revision:
/// each PNG uploaded once per provider, one comment per ticket. Returns the
/// tickets posted on and what was skipped. Blocking.
pub(crate) fn share(plan: &SharePlan, poster: &dyn Poster) -> (Vec<String>, Vec<String>) {
    let mut shared = Vec::new();
    let mut skipped = Vec::new();
    let mut uploads: BTreeMap<String, Vec<(String, String)>> = BTreeMap::new();
    for (provider, key) in &plan.tickets {
        if plan.record.shared_on(key) {
            skipped.push(format!(
                "{key}: revision {} is already there",
                plan.record.revision
            ));
            continue;
        }
        if !uploads.contains_key(provider) {
            let mut images = Vec::new();
            for s in &plan.record.screens {
                let Some(image) = &s.image else { continue };
                let path = match &plan.record.root {
                    Some(root) if !Path::new(image).is_absolute() => Path::new(root).join(image),
                    _ => Path::new(image).to_path_buf(),
                };
                match std::fs::read(&path) {
                    Ok(bytes) => match poster.upload(provider, &format!("{}.png", s.name), bytes) {
                        Ok(url) => images.push((s.name.clone(), url)),
                        Err(e) => skipped.push(format!("{}: upload failed: {e}", s.name)),
                    },
                    Err(e) => skipped.push(format!(
                        "{}: {} could not be read: {e}",
                        s.name,
                        path.display()
                    )),
                }
            }
            uploads.insert(provider.clone(), images);
        }
        let images = uploads.get(provider).cloned().unwrap_or_default();
        let body = wf::linear_comment(&plan.record, &images, &plan.from);
        match poster.comment(provider, key, &body) {
            Ok(()) => shared.push(key.clone()),
            Err(e) => skipped.push(format!("{key}: {e}")),
        }
    }
    (shared, skipped)
}

/// Remember which tickets carry the record's current revision.
pub(crate) fn record_shares(
    ws: &mut Workspace,
    owner: &str,
    id: &str,
    revision: u32,
    tickets: &[String],
    now: u64,
    cx: &mut impl WorkspaceCx,
) {
    if tickets.is_empty() {
        return;
    }
    let Ok(agent) = agent_mut(ws, owner) else {
        return;
    };
    let Some(r) = agent.wireframes.iter_mut().find(|r| r.id == id) else {
        return;
    };
    for t in tickets {
        r.shared.push(wf::WireframeShare {
            ticket: t.clone(),
            revision,
            at: now,
        });
    }
    ws.notify_data(cx);
}

/// What the maker of `record` is asked to open `screen` in OpenPencil with.
pub(crate) fn open_message(
    ws: &Workspace,
    owner: &str,
    record: &WireframeRecord,
    screen: &str,
    render: Render<'_>,
) -> Result<Message, String> {
    let s = if screen.is_empty() {
        record.screens.first()
    } else {
        record.screen(screen)
    }
    .ok_or_else(|| format!("no screen `{screen}` on this wireframe"))?;
    let source = s
        .source
        .clone()
        .ok_or_else(|| format!("screen `{}` has no .jsx to render", s.name))?;
    let to = record.made_by.clone().unwrap_or_else(|| owner.to_string());
    if !open_session(ws, &to) {
        return Err("the agent that drew it is not running".into());
    }
    let mut vars: BTreeMap<&str, String> = BTreeMap::new();
    vars.insert("title", record.title.clone());
    vars.insert("screen", s.name.clone());
    vars.insert(
        "source",
        match &record.root {
            Some(root) if !Path::new(&source).is_absolute() => {
                Path::new(root).join(&source).to_string_lossy().into_owned()
            }
            _ => source,
        },
    );
    Ok(Message {
        session: to,
        text: render("{>wireframe-open}", &vars),
    })
}

/// The `wireframe-wait` words for the session waiting on a wireframe being
/// drawn `by` someone else.
pub(crate) fn wait_message(
    owner: &str,
    record: &WireframeRecord,
    by: &str,
    render: Render<'_>,
) -> Message {
    let mut vars: BTreeMap<&str, String> = BTreeMap::new();
    vars.insert("title", record.title.clone());
    vars.insert("by", by.to_string());
    Message {
        session: owner.to_string(),
        text: render("{>wireframe-wait}", &vars),
    }
}

/// Approved wireframes gate a project run on change `change`: whether one is
/// wanted (a session on it said so) and the gate over every record on it.
pub(crate) fn change_gate(ws: &Workspace, change: &str, spec_wants: bool) -> wf::Gate {
    let mut wanted = spec_wants;
    let mut on_change: Vec<WireframeRecord> = Vec::new();
    for p in &ws.data.projects {
        let Some(a) = &p.agent else { continue };
        if a.spec.as_ref().and_then(|l| l.change.as_deref()) == Some(change)
            && a.spec.as_ref().and_then(|l| l.wireframe) == Some(true)
        {
            wanted = true;
        }
        on_change.extend(
            a.wireframes
                .iter()
                .filter(|r| r.change.as_deref() == Some(change))
                .cloned(),
        );
    }
    wf::gate(wanted, &on_change.iter().collect::<Vec<_>>())
}

// ─── The command loop's arm ─────────────────────────────────────────────────

/// What the handler needs from the command loop.
pub(crate) struct Ctx {
    pub workspace: std::sync::Arc<parking_lot::Mutex<Workspace>>,
    pub settings: std::sync::Arc<parking_lot::Mutex<okena_workspace::settings::AppSettings>>,
    pub workspace_tick: tokio::sync::watch::Sender<u64>,
    pub hook_runner: Option<okena_hooks::HookRunner>,
    pub hook_monitor: Option<okena_hooks::HookMonitor>,
    pub bridge: Option<okena_remote_server::bridge::BridgeSender>,
    pub runtime: tokio::runtime::Handle,
}

impl Ctx {
    /// Run `f` on the workspace with a reactor context, under the lock.
    fn with_ws<T>(
        &self,
        f: impl FnOnce(&mut Workspace, &mut crate::workspace_cx::DaemonWorkspaceCx<'_>) -> T,
    ) -> T {
        let mut cx = crate::workspace_cx::DaemonWorkspaceCx::new(
            &self.workspace_tick,
            &self.hook_runner,
            &self.hook_monitor,
        );
        let mut ws = self.workspace.lock();
        f(&mut ws, &mut cx)
    }

    /// Render `template` (a partial) over this machine's knowledge roots.
    fn render(&self, template: &str, vars: &BTreeMap<&str, String>) -> String {
        let projects = self.workspace.lock().data.projects.clone();
        let settings = self.settings.lock().clone();
        let out = okena_app_core::workspace::actions::execute::automation_prompts::text(
            &projects, &settings, template, vars,
        );
        if !out.unknown.is_empty() {
            log::warn!("[wireframe] prompt names unknown {:?}", out.unknown);
        }
        out.text
    }

    fn brief(&self, vars: &BTreeMap<&str, String>) -> String {
        let projects = self.workspace.lock().data.projects.clone();
        let settings = self.settings.lock().clone();
        okena_app_core::workspace::actions::execute::automation_prompts::brief(
            &projects,
            &settings,
            okena_knowledge::prompts::Flow::WireframeCreate,
            vars,
        )
        .rendered
        .text
    }

    /// Run an action through the command loop.
    async fn action(
        &self,
        request: okena_core::api::ActionRequest,
    ) -> Result<Option<Value>, String> {
        use okena_core::api::CommandResult;
        use okena_remote_server::bridge::{BridgeMessage, RemoteCommand};
        let bridge = self
            .bridge
            .as_ref()
            .ok_or_else(|| "this okena cannot reach its own agents".to_string())?;
        let (reply, answer) = tokio::sync::oneshot::channel();
        bridge
            .send(BridgeMessage {
                command: RemoteCommand::Action(request),
                reply: Some(reply),
            })
            .await
            .map_err(|_| "the daemon is shutting down".to_string())?;
        match answer
            .await
            .map_err(|_| "no answer from the daemon".to_string())?
        {
            CommandResult::Ok(v) => Ok(v),
            CommandResult::Err(e) => Err(e),
            other => Err(format!("unexpected answer: {other:?}")),
        }
    }

    /// Type each message into its agent; returns who was told.
    async fn tell(&self, messages: Vec<Message>) -> Vec<String> {
        let mut told = Vec::new();
        for m in messages {
            let request = okena_core::api::ActionRequest::AgentSendInstruction {
                project_id: m.session.clone(),
                text: m.text,
            };
            match self.action(request).await {
                Ok(_) => told.push(m.session),
                Err(e) => log::info!("[wireframe] {} not told: {e}", m.session),
            }
        }
        told
    }

    /// Post a wireframe on its tickets, off the loop.
    async fn share(&self, owner: &str, id: &str) -> Result<(Vec<String>, Vec<String>), String> {
        let plan = share_plan(&self.workspace.lock(), owner, id)?;
        let revision = plan.record.revision;
        let (shared, skipped) = self
            .runtime
            .spawn_blocking(move || share(&plan, &ProviderPoster))
            .await
            .map_err(|e| format!("share worker failed: {e}"))?;
        self.with_ws(|ws, cx| record_shares(ws, owner, id, revision, &shared, now_millis(), cx));
        Ok((shared, skipped))
    }
}

/// Answer a wireframe action.
pub(crate) async fn handle(
    action: okena_core::api::ActionRequest,
    ctx: Ctx,
) -> okena_core::api::CommandResult {
    use okena_core::api::CommandResult;
    match run(action, &ctx).await {
        Ok(v) => CommandResult::Ok(Some(v)),
        Err(e) => CommandResult::Err(e),
    }
}

async fn run(action: okena_core::api::ActionRequest, ctx: &Ctx) -> Result<Value, String> {
    use okena_core::api::ActionRequest as A;
    let render = |t: &str, v: &BTreeMap<&str, String>| ctx.render(t, v);
    match action {
        A::WireframeRegister {
            project_id,
            wireframe,
        } => {
            let (owner, record) =
                ctx.with_ws(|ws, cx| register(ws, &project_id, wireframe, now_millis(), cx))?;
            Ok(json!({ "owner": owner, "wireframe": record }))
        }
        A::WireframeStatus { project_id } => status(&ctx.workspace.lock(), &project_id),
        A::WireframeReview {
            project_id,
            wireframe_id,
            verdict,
            text,
            screens,
        } => {
            // A draft of the change's design/ folder is read from disk first,
            // off the lock.
            let adopt = if wireframe_id.starts_with("change:")
                && find(&ctx.workspace.lock(), &project_id, &wireframe_id).is_err()
            {
                let projects = ctx.workspace.lock().data.projects.clone();
                let owner = project_id.clone();
                ctx.runtime
                    .spawn_blocking(move || discovered(&projects, &owner))
                    .await
                    .map_err(|e| format!("design worker failed: {e}"))?
            } else {
                None
            };
            let record = ctx.with_ws(|ws, cx| {
                review(
                    ws,
                    &project_id,
                    &wireframe_id,
                    verdict,
                    &text,
                    screens,
                    adopt,
                    now_millis(),
                    cx,
                )
            })?;
            let messages = review_messages(&ctx.workspace.lock(), &project_id, &record, &render);
            let told = ctx.tell(messages).await;
            let mut shared = Vec::new();
            let mut skipped = Vec::new();
            if verdict == ReviewVerdict::Approve && ctx.settings.lock().wireframes.share_on_approve
            {
                match ctx.share(&project_id, &record.id).await {
                    Ok((s, k)) => {
                        shared = s;
                        skipped = k;
                    }
                    Err(e) => skipped.push(e),
                }
            }
            let record = find(&ctx.workspace.lock(), &project_id, &record.id).unwrap_or(record);
            Ok(json!({
                "wireframe": record,
                "told": told,
                "shared": shared,
                "skipped": skipped,
            }))
        }
        A::WireframeCreate {
            project_id,
            mode,
            note,
            machine,
            relay,
        } => create(ctx, project_id, mode, note, machine, relay, &render).await,
        A::WireframeShare {
            project_id,
            wireframe_id,
        } => {
            let (shared, skipped) = ctx.share(&project_id, &wireframe_id).await?;
            if shared.is_empty() && !skipped.is_empty() {
                return Err(skipped.join("; "));
            }
            Ok(json!({ "shared": shared, "skipped": skipped }))
        }
        A::WireframeOpen {
            project_id,
            wireframe_id,
            screen,
        } => {
            let message = {
                let ws = ctx.workspace.lock();
                let record = find(&ws, &project_id, &wireframe_id)?;
                open_message(&ws, &project_id, &record, &screen, &render)?
            };
            let told = ctx.tell(vec![message]).await;
            if told.is_empty() {
                return Err("the agent that drew it could not be reached".into());
            }
            Ok(json!({ "told": told }))
        }
        other => Err(format!("not a wireframe action: {other:?}")),
    }
}

/// The change's `design/` screens as a draft, for adopting on review.
fn discovered(
    projects: &[okena_workspace::state::ProjectData],
    owner: &str,
) -> Option<WireframeRecord> {
    let okena_app_core::workspace::actions::execute::ActionResult::Ok(Some(v)) =
        okena_app_core::workspace::actions::execute::agent_studio_facts(projects, owner)
    else {
        return None;
    };
    let facts: okena_core::agent_studio::StudioFacts = serde_json::from_value(v).ok()?;
    let change = facts.spec.link.as_ref().and_then(|l| l.change.clone());
    wf::with_discovered(
        &[],
        &facts.wireframes,
        facts.design_root.as_deref(),
        change.as_deref(),
    )
    .into_iter()
    .find(|r| r.discovered)
}

#[allow(clippy::too_many_arguments)]
async fn create(
    ctx: &Ctx,
    project_id: String,
    mode: wf::CreateMode,
    note: String,
    machine: Option<String>,
    relay: Option<RelayRequest>,
    render: Render<'_>,
) -> Result<Value, String> {
    use okena_core::api::ActionRequest as A;
    // Drawn here for a session on another machine: a session of its own in
    // this machine's clone of the repository.
    if let Some(relay) = relay {
        let (local_id, local_path) = local_clone_of(&ctx.workspace.lock(), &relay_repo(&relay))
            .ok_or_else(|| {
                format!(
                    "this machine has no clone of {}: add the repository here to draw its wireframes",
                    relay_repo(&relay)
                )
            })?;
        let vars = create_vars(
            &ctx.workspace.lock(),
            &local_id,
            &note,
            Some(&relay),
            render,
        )?;
        let goal = ctx.brief(&vars);
        let agent_command = relay_agent(
            relay.agent_command.as_deref(),
            ctx.settings.lock().harness.agent_command.as_deref(),
        )?;
        let started = ctx
            .action(A::AgentStartSession {
                goal,
                brief: None,
                name: format!("{} (wireframe)", relay.title),
                root: local_path,
                project_ids: vec![local_id],
                agent_command: Some(agent_command),
                model: None,
                task_draft: None,
                task: None,
                purpose: None,
                context: Vec::new(),
            })
            .await?
            .unwrap_or_default();
        let new_id = started
            .get("project_id")
            .and_then(|v| v.as_str())
            .ok_or("the wireframe agent did not start")?
            .to_string();
        let record = ctx.with_ws(|ws, cx| {
            // Its record says which change it is for, so the agent's
            // registration lands on it.
            if let Some(change) = &relay.change
                && let Ok(agent) = agent_mut(ws, &new_id)
            {
                agent.spec = Some(okena_core::spec_work::SpecLink::to_change(change.clone()));
            }
            placeholder(
                ws,
                &new_id,
                &relay.title,
                None,
                None,
                Some(relay.branch.clone()),
                Some(relay.target.clone()),
                now_millis(),
                cx,
            )
        })?;
        return Ok(json!({ "wireframe": record, "started": new_id }));
    }

    let title = {
        let ws = ctx.workspace.lock();
        create_vars(&ws, &project_id, "", None, render)?
            .remove("title")
            .unwrap_or_default()
    };
    match mode {
        wf::CreateMode::Agent => {
            let vars = create_vars(&ctx.workspace.lock(), &project_id, &note, None, render)?;
            let text = ctx.brief(&vars);
            let record = ctx.with_ws(|ws, cx| {
                placeholder(
                    ws,
                    &project_id,
                    &title,
                    None,
                    None,
                    None,
                    None,
                    now_millis(),
                    cx,
                )
            })?;
            let told = ctx
                .tell(vec![Message {
                    session: project_id.clone(),
                    text,
                }])
                .await;
            if told.is_empty() {
                return Err(
                    "the session's agent is not running: start a wireframe agent instead".into(),
                );
            }
            Ok(json!({ "wireframe": record, "told": told }))
        }
        wf::CreateMode::NewAgent => {
            let vars = create_vars(&ctx.workspace.lock(), &project_id, &note, None, render)?;
            let goal = ctx.brief(&vars);
            let started = ctx
                .action(A::AgentStartInGroup {
                    project_id: project_id.clone(),
                    agent_command: None,
                    goal,
                })
                .await?
                .unwrap_or_default();
            let new_id = started
                .get("project_id")
                .and_then(|v| v.as_str())
                .ok_or("the wireframe agent did not start")?
                .to_string();
            let name = started
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("another agent")
                .to_string();
            let record = ctx.with_ws(|ws, cx| {
                placeholder(
                    ws,
                    &project_id,
                    &title,
                    Some(new_id.clone()),
                    None,
                    None,
                    None,
                    now_millis(),
                    cx,
                )
            })?;
            let told = ctx
                .tell(vec![wait_message(
                    &project_id,
                    &record,
                    &format!("by {name}"),
                    render,
                )])
                .await;
            Ok(json!({ "wireframe": record, "started": new_id, "told": told }))
        }
        wf::CreateMode::Elsewhere => {
            let machine = machine.unwrap_or_else(|| "another machine".into());
            let facts = elsewhere_facts(&ctx.workspace.lock(), &project_id)?;
            let branch = facts["branch"].as_str().map(str::to_string);
            if branch.is_none() {
                return Err("the session's checkout is on no branch to push the screens to".into());
            }
            let record = ctx.with_ws(|ws, cx| {
                placeholder(
                    ws,
                    &project_id,
                    &title,
                    None,
                    Some(machine.clone()),
                    branch,
                    None,
                    now_millis(),
                    cx,
                )
            })?;
            let told = ctx
                .tell(vec![wait_message(
                    &project_id,
                    &record,
                    &format!("on {machine}"),
                    render,
                )])
                .await;
            let mut out = facts;
            out["wireframe"] = serde_json::to_value(&record).map_err(|e| e.to_string())?;
            out["told"] = json!(told);
            Ok(out)
        }
    }
}

/// The repository a relay is for.
/// The agent that draws a relayed wireframe: the waiting session's, else
/// this machine's default. Neither is refused, so it never opens a bare
/// shell that draws nothing.
fn relay_agent(session: Option<&str>, default: Option<&str>) -> Result<String, String> {
    [session, default]
        .into_iter()
        .flatten()
        .map(str::trim)
        .find(|c| !c.is_empty())
        .map(str::to_string)
        .ok_or_else(|| {
            "no agent to draw it with: the session names none and no default agent is set here (Settings › Harness)".into()
        })
}

fn relay_repo(relay: &RelayRequest) -> String {
    relay.repo.clone()
}

#[cfg(test)]
mod tests {
    use super::*;
    use okena_core::wireframe::WireframeScreen;

    struct TestCx;

    impl WorkspaceCx for TestCx {
        fn notify(&mut self) {}
        fn refresh_views(&mut self) {}
        fn hook_runner(&self) -> Option<okena_hooks::HookRunner> {
            None
        }
        fn hook_monitor(&self) -> Option<okena_hooks::HookMonitor> {
            None
        }
    }

    /// Two agent sessions on change `add-login`: `s1` builds, `s2` draws.
    fn workspace() -> Workspace {
        let mut data = okena_state::WorkspaceData::empty();
        let session = |id: &str, started_by: Option<&str>| {
            let mut p: okena_workspace::state::ProjectData = serde_json::from_value(json!({
                "id": id, "name": format!("session {id}"), "path": "/r/app",
                "agent_session": { "goal": "Add login" },
                "agent": { "spec": { "change": "add-login" } },
                "task_ref": { "id": { "provider": "linear", "external_id": "u-1" },
                              "display_key": "ENG-123", "title": "Login page", "url": "https://linear.app/x" },
            }))
            .unwrap();
            p.started_by = started_by.map(str::to_string);
            p
        };
        data.projects = vec![session("s1", None), session("s2", Some("s1"))];
        data.project_order = vec!["s1".into(), "s2".into()];
        Workspace::new(data)
    }

    fn update(submit: bool) -> WireframeUpdate {
        WireframeUpdate {
            title: Some("Login".into()),
            screens: vec![WireframeScreen {
                name: "login".into(),
                image: Some("login.png".into()),
                source: Some("login.jsx".into()),
                ..Default::default()
            }],
            root: Some("/r/app/openspec/changes/add-login/design".into()),
            submit,
            ..Default::default()
        }
    }

    fn render(template: &str, vars: &BTreeMap<&str, String>) -> String {
        let name = template.trim_start_matches("{>").trim_end_matches('}');
        let out = okena_knowledge::prompts::fragment(name, &[], vars);
        assert!(out.is_complete(), "{name}: {:?}", out.unknown);
        out.text
    }

    #[test]
    fn a_relayed_wireframe_is_drawn_by_the_sessions_agent_never_a_bare_shell() {
        assert_eq!(relay_agent(Some("claude"), Some("codex")).unwrap(), "claude");
        assert_eq!(relay_agent(None, Some("codex")).unwrap(), "codex");
        assert_eq!(relay_agent(Some("  "), Some("codex")).unwrap(), "codex");
        assert!(relay_agent(None, None).is_err());
        assert!(relay_agent(None, Some("")).is_err());
    }

    #[test]
    fn a_registration_lands_on_the_session_waiting_for_it() {
        let mut ws = workspace();
        let wait = placeholder(
            &mut ws,
            "s1",
            "Login",
            Some("s2".into()),
            None,
            None,
            None,
            1,
            &mut TestCx,
        )
        .unwrap();
        assert_eq!(wait.status, WireframeStatus::Draft);
        assert_eq!(wait.tasks, vec!["ENG-123".to_string()]);
        let (owner, record) = register(&mut ws, "s2", update(true), 2, &mut TestCx).unwrap();
        assert_eq!(owner, "s1");
        assert_eq!(record.id, wait.id);
        assert_eq!(record.status, WireframeStatus::InReview);
        assert_eq!(record.change.as_deref(), Some("add-login"));
        assert!(records(&ws, "s2").is_empty());
        let st = status(&ws, "s2").unwrap();
        assert_eq!(st["wireframes"][0]["owner"], "s1");
        assert_eq!(st["wireframes"][0]["may_build_ui"], false);
    }

    #[test]
    fn a_session_drawing_its_own_keeps_it() {
        let mut ws = workspace();
        let (owner, record) = register(&mut ws, "s1", update(false), 1, &mut TestCx).unwrap();
        assert_eq!(owner, "s1");
        assert!(record.made_by.is_none());
        assert_eq!(record.status, WireframeStatus::Draft);
    }

    #[test]
    fn changes_go_to_the_maker_and_approval_to_both() {
        let mut ws = workspace();
        placeholder(
            &mut ws,
            "s1",
            "Login",
            Some("s2".into()),
            None,
            None,
            None,
            1,
            &mut TestCx,
        )
        .unwrap();
        let (_, r) = register(&mut ws, "s2", update(true), 2, &mut TestCx).unwrap();
        let changed = review(
            &mut ws,
            "s1",
            &r.id,
            ReviewVerdict::RequestChanges,
            "Calmer",
            vec![ScreenNote {
                screen: "login".into(),
                text: "no logo".into(),
            }],
            None,
            3,
            &mut TestCx,
        )
        .unwrap();
        let told = review_messages(&ws, "s1", &changed, &render);
        assert_eq!(told.len(), 1);
        assert_eq!(told[0].session, "s2");
        assert!(
            told[0].text.contains("Calmer\n- login: no logo"),
            "{}",
            told[0].text
        );
        assert!(told[0].text.contains("revision 2"), "{}", told[0].text);

        let mut next = update(true);
        next.id = Some(r.id.clone());
        let (_, r2) = register(&mut ws, "s2", next, 4, &mut TestCx).unwrap();
        assert_eq!(r2.revision, 2);
        let approved = review(
            &mut ws,
            "s1",
            &r.id,
            ReviewVerdict::Approve,
            "",
            vec![],
            None,
            5,
            &mut TestCx,
        )
        .unwrap();
        let told = review_messages(&ws, "s1", &approved, &render);
        assert_eq!(
            told.iter().map(|m| m.session.as_str()).collect::<Vec<_>>(),
            ["s2", "s1"]
        );
        assert!(told[1].text.contains("Build the UI"), "{}", told[1].text);
        assert!(
            told[1]
                .text
                .contains("/r/app/openspec/changes/add-login/design")
        );
    }

    #[test]
    fn a_found_draft_is_adopted_on_its_first_review() {
        let mut ws = workspace();
        let draft = wf::with_discovered(
            &[],
            &okena_core::agent_studio::wireframes_from_listing([("login.png".to_string(), 1, 1)]),
            Some("/r/design"),
            Some("add-login"),
        )
        .remove(0);
        assert!(
            review(
                &mut ws,
                "s1",
                "change:add-login",
                ReviewVerdict::Approve,
                "",
                vec![],
                None,
                1,
                &mut TestCx
            )
            .is_err()
        );
        let r = review(
            &mut ws,
            "s1",
            "change:add-login",
            ReviewVerdict::Approve,
            "",
            vec![],
            Some(draft),
            1,
            &mut TestCx,
        )
        .unwrap();
        assert_eq!(r.status, WireframeStatus::Approved);
        assert!(!r.discovered);
        assert_eq!(records(&ws, "s1").len(), 1);
    }

    #[test]
    fn a_relayed_placeholder_approves_and_says_to_pull() {
        let mut ws = workspace();
        let p = placeholder(
            &mut ws,
            "s1",
            "Login",
            None,
            Some("this Mac".into()),
            Some("feat/login".into()),
            None,
            1,
            &mut TestCx,
        )
        .unwrap();
        let r = review(
            &mut ws,
            "s1",
            &p.id,
            ReviewVerdict::Approve,
            "",
            vec![],
            None,
            2,
            &mut TestCx,
        )
        .unwrap();
        let told = review_messages(&ws, "s1", &r, &render);
        assert!(
            told[0]
                .text
                .contains("pushed to `feat/login`: pull it first"),
            "{}",
            told[0].text
        );
    }

    #[test]
    fn the_brief_names_the_change_ticket_and_folder() {
        let ws = workspace();
        let vars = create_vars(&ws, "s1", "Two screens", None, &render).unwrap();
        assert_eq!(vars["design_dir"], "openspec/changes/add-login/design");
        assert!(vars["work"].contains("Ticket ENG-123: Login page"));
        assert!(vars["note"].contains("> Two screens"));
        assert_eq!(vars["relay"], "");
        let relay = RelayRequest {
            branch: "feat/login".into(),
            design_dir: "design".into(),
            machine: "devbox-a".into(),
            ..Default::default()
        };
        let vars = create_vars(&ws, "s1", "", Some(&relay), &render).unwrap();
        assert!(
            vars["relay"].contains("push to `feat/login`"),
            "{}",
            vars["relay"]
        );
        let brief = okena_knowledge::prompts::brief(
            okena_knowledge::prompts::Flow::WireframeCreate,
            &[],
            &vars.iter().map(|(k, v)| (*k, v.clone())).collect(),
        );
        assert!(brief.rendered.is_complete(), "{:?}", brief.rendered.unknown);
    }

    struct FakePoster(std::cell::RefCell<Vec<String>>);

    impl Poster for FakePoster {
        fn upload(&self, provider: &str, name: &str, bytes: Vec<u8>) -> Result<String, String> {
            self.0
                .borrow_mut()
                .push(format!("upload {provider} {name} {}", bytes.len()));
            Ok(format!("https://uploads.example.com/{name}"))
        }
        fn comment(&self, provider: &str, key: &str, body: &str) -> Result<(), String> {
            self.0
                .borrow_mut()
                .push(format!("comment {provider} {key}"));
            assert!(body.contains("![login](https://uploads.example.com/login.png)"));
            Ok(())
        }
    }

    #[test]
    fn sharing_uploads_once_and_comments_per_ticket() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("login.png"), [1u8, 2, 3]).unwrap();
        let mut ws = workspace();
        let mut u = update(true);
        u.root = Some(dir.path().to_string_lossy().into_owned());
        u.tasks = vec!["ENG-123".into(), "ENG-124".into()];
        let (_, r) = register(&mut ws, "s1", u, 1, &mut TestCx).unwrap();
        let plan = share_plan(&ws, "s1", &r.id).unwrap();
        assert_eq!(
            plan.tickets,
            vec![
                ("linear".into(), "ENG-123".into()),
                ("linear".into(), "ENG-124".into())
            ]
        );
        let poster = FakePoster(Default::default());
        let (shared, skipped) = share(&plan, &poster);
        assert_eq!(shared, vec!["ENG-123", "ENG-124"]);
        assert!(skipped.is_empty(), "{skipped:?}");
        assert_eq!(
            *poster.0.borrow(),
            [
                "upload linear login.png 3",
                "comment linear ENG-123",
                "comment linear ENG-124"
            ]
        );
        record_shares(&mut ws, "s1", &r.id, r.revision, &shared, 2, &mut TestCx);
        let again = share(&share_plan(&ws, "s1", &r.id).unwrap(), &poster);
        assert!(
            again.0.is_empty() && again.1.len() == 2,
            "a revision is posted once"
        );
    }

    #[test]
    fn a_run_waits_while_a_wanted_wireframe_is_not_approved() {
        let mut ws = workspace();
        assert!(change_gate(&ws, "add-login", false).is_open());
        assert!(!change_gate(&ws, "add-login", true).is_open());
        ws.data.projects[0]
            .agent
            .as_mut()
            .unwrap()
            .spec
            .as_mut()
            .unwrap()
            .wireframe = Some(true);
        assert!(
            !change_gate(&ws, "add-login", false).is_open(),
            "a session said it is wanted"
        );
        let (_, r) = register(&mut ws, "s1", update(true), 1, &mut TestCx).unwrap();
        review(
            &mut ws,
            "s1",
            &r.id,
            ReviewVerdict::Approve,
            "",
            vec![],
            None,
            2,
            &mut TestCx,
        )
        .unwrap();
        assert!(change_gate(&ws, "add-login", false).is_open());
    }
}
