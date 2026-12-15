//! The orchestrator's I/O: the tools its MCP calls, the pinned session, and
//! the wake ticker (`docs/reference/automations.md#orchestrator`).
//!
//! Every tool call comes here as `OrchestratorTool`, with the terminal of the
//! agent that made it. The caller is resolved to its session and checked
//! against `automations.orchestrator.mode` before anything is done, so the
//! mode holds whatever the agent's prompt says. Tools that act go through the
//! same actions a client sends, over the daemon's own bridge; a loop is set
//! on the engine directly, because `LoopSet` over the bridge would come back
//! to this same loop and wait on itself.

use std::collections::HashMap;

use okena_automations::AutomationsConfig;
use okena_automations::orchestrator::{Caller, Tool, permit, started_under, wake_time};
use okena_core::agent_activity::AgentActivity;
use okena_state::ProjectData;
use serde_json::{Value, json};

use super::{Engine, now_secs};

/// Lines of an agent's screen `okena_read_session` returns by default, and
/// at most.
const SCREEN_LINES: usize = 60;
const SCREEN_LINES_MAX: usize = 200;

impl Engine {
    /// Answer one tool call from the agent in `terminal_id`.
    pub async fn orchestrator_tool(
        &mut self,
        config: &AutomationsConfig,
        terminal_id: &str,
        tool: &str,
        args: &Value,
    ) -> Result<Value, String> {
        let tool = Tool::from_name(tool).ok_or_else(|| format!("unknown tool `{tool}`"))?;
        let caller_session = self.session_of_terminal(terminal_id);
        let caller = match &caller_session {
            // A project run's lead is an orchestrator of its own run, held
            // to the same mode.
            Some(id)
                if config.orchestrator.enabled
                    && (self.is_orchestrator(id) || self.is_run_lead(id)) =>
            {
                Caller::Orchestrator(config.orchestrator.mode)
            }
            _ => Caller::Session,
        };
        if let Err(refusal) = permit(caller, tool) {
            // Any session may message and answer the sessions it started.
            let own = caller == Caller::Session
                && tool.for_own_sessions()
                && caller_session.as_deref().is_some_and(|me| {
                    self.target(args, Some(me))
                        .is_ok_and(|target| self.started_under(&target.id, me))
                });
            if !own {
                return Err(refusal);
            }
        }
        match tool {
            Tool::ListSessions => self.list_sessions(args).await,
            Tool::ReadSession => self.read_session(args).await,
            Tool::MessageSession => {
                let target = self.target(args, caller_session.as_deref())?;
                let text = required(args, "text")?;
                self.action(json!({
                    "action": "agent_send_instruction",
                    "project_id": target.id,
                    "text": text,
                }))
                .await?;
                Ok(json!({ "sent": true, "session": target.id, "name": target.name }))
            }
            Tool::AnswerQuestion => {
                let target = self.target(args, caller_session.as_deref())?;
                let answer = required(args, "answer")?;
                let activity = self.activity_of(&target);
                let reported = target
                    .agent
                    .as_ref()
                    .and_then(|a| a.state)
                    .is_some_and(|s| s == okena_core::harness::AgentState::NeedsInput);
                if activity != Some(AgentActivity::NeedsInput) && !reported {
                    return Err(format!(
                        "`{}` is not waiting on a question. Use okena_message_session to tell \
                         it something.",
                        target.name
                    ));
                }
                self.action(json!({
                    "action": "agent_send_instruction",
                    "project_id": target.id,
                    "text": answer,
                }))
                .await?;
                Ok(json!({ "answered": true, "session": target.id, "name": target.name }))
            }
            Tool::StopSession => {
                let target = self.target(args, caller_session.as_deref())?;
                let close = args.get("close").and_then(Value::as_bool).unwrap_or(false);
                self.action(json!({
                    "action": if close { "agent_close" } else { "agent_stop" },
                    "project_id": target.id,
                }))
                .await?;
                Ok(
                    json!({ "stopped": true, "closed": close, "session": target.id, "name": target.name }),
                )
            }
            Tool::StartSession => self.start_session(args, caller_session.as_deref()).await,
            Tool::LoopSession => {
                let target = self.target(args, caller_session.as_deref())?;
                let goal = args
                    .get("goal")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .unwrap_or("");
                // `off` stops the loop, as `okena project loop --goal off` does.
                let goal = (goal != "off").then_some(goal);
                self.set_loop(config, &target.id, goal, None).await
            }
            Tool::WakeMe => {
                let session = caller_session.ok_or("no session to wake")?;
                let now = now_secs();
                let at = args
                    .get("at")
                    .and_then(Value::as_str)
                    .map(|s| {
                        s.parse::<jiff::Timestamp>()
                            .map(|t| t.as_second())
                            .map_err(|e| format!("`at` is not an RFC 3339 time: {e}"))
                    })
                    .transpose()?;
                let in_minutes = args.get("in_minutes").and_then(Value::as_f64);
                let at = wake_time(now, in_minutes, at)?;
                let reason = required(args, "reason")?;
                let wake = self.state.orchestrator.set_wake(&session, now, at, &reason);
                self.save();
                Ok(json!({
                    "wake_at": rfc3339(wake.at),
                    "in_minutes": (wake.at - now + 59) / 60,
                    "reason": wake.reason,
                    "note": "Delivered once your session is idle; a new okena_wake_me replaces it.",
                }))
            }
            Tool::Notify => {
                let text = required(args, "text")?;
                let title = args
                    .get("title")
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
                    .unwrap_or("Orchestrator");
                self.toast(okena_state::Toast::info(title.to_string()).with_detail(text.clone()));
                let slack =
                    config.slack.events.orchestrator && super::slack::configured(&config.slack);
                if slack {
                    self.slack(
                        &config.slack,
                        format!("*{title}* ({})\n{text}", self.host()),
                    );
                }
                Ok(json!({ "notified": true, "slack": slack }))
            }
        }
    }

    /// Start or hand back this machine's orchestrator session.
    pub async fn orchestrator_open(&mut self, config: &AutomationsConfig) -> Result<Value, String> {
        let oc = &config.orchestrator;
        if !oc.enabled {
            return Err(
                "the orchestrator is turned off; turn it on in Settings → Automations → \
                 Orchestrator (automations.orchestrator.enabled)"
                    .into(),
            );
        }
        if let Some(id) = self.state.orchestrator.session.clone() {
            let open = self
                .workspace
                .lock()
                .project(&id)
                .map(|p| (p.closed_at.is_none(), p.clone()));
            match open {
                Some((true, project)) => {
                    // Open but its agent has gone (it was stopped): resume the
                    // same conversation rather than starting another.
                    if self.activity_of(&project) == Some(AgentActivity::Stopped) {
                        self.action(json!({ "action": "agent_restart", "project_id": id }))
                            .await?;
                    }
                    return Ok(json!({ "project_id": id, "started": false }));
                }
                // Closed or deleted: a new conversation, without the old alarm.
                _ => self.state.orchestrator.wakes.retain(|w| w.session != id),
            }
        }
        let (home_id, home_path) = if oc.project.trim().is_empty() {
            let ws = self.workspace.lock();
            let candidates: Vec<_> = ws
                .projects()
                .iter()
                .filter(|p| !p.is_any_agent_session() && p.worktree_info.is_none())
                .collect();
            // A git checkout first: the home folder (a box's "Default" project) makes
            // Claude ask to trust it on every start, and nobody is there to answer.
            let home = std::env::var("HOME").ok();
            candidates
                .iter()
                .find(|p| {
                    home.as_deref() != Some(p.path.trim_end_matches('/'))
                        && std::path::Path::new(&p.path).join(".git").exists()
                })
                .or_else(|| candidates.first())
                .map(|p| (p.id.clone(), p.path.clone()))
                .ok_or("there is no project on this machine for the orchestrator to run in")?
        } else {
            self.resolve_project(&oc.project)
                .ok_or_else(|| format!("no project `{}` on this machine", oc.project))?
        };
        let mut start = json!({
            "action": "agent_start_session",
            "goal": "",
            "brief": "orchestrator",
            "name": "Orchestrator",
            "root": home_path,
            "project_ids": [home_id],
            "purpose": { "kind": "orchestrator" },
        });
        start["agent_command"] = self.agent_command(oc.agent_command.as_deref()).into();
        if let Some(model) = oc.model.as_deref().filter(|m| !m.trim().is_empty()) {
            start["model"] = model.into();
        }
        let started = self.action(start).await?;
        let id = started
            .as_ref()
            .and_then(|v| v["project_id"].as_str())
            .ok_or("the session started without an id")?
            .to_string();
        self.state.orchestrator.session = Some(id.clone());
        self.save();
        Ok(json!({ "project_id": id, "started": true }))
    }

    pub fn orchestrator_status(&self, config: &AutomationsConfig) -> Value {
        let oc = &config.orchestrator;
        let session = self.state.orchestrator.session.as_ref().and_then(|id| {
            let project = self.workspace.lock().project(id).cloned()?;
            Some(json!({
                "id": project.id,
                "name": project.name,
                "path": project.path,
                "closed": project.closed_at.is_some(),
                "activity": self.activity_of(&project),
            }))
        });
        let wakes: Vec<Value> = self
            .state
            .orchestrator
            .wakes
            .iter()
            .map(|w| json!({ "session": w.session, "at": rfc3339(w.at), "reason": w.reason }))
            .collect();
        json!({
            "enabled": oc.enabled,
            "mode": oc.mode,
            "mode_rule": oc.mode.rule(),
            "model": oc.model,
            "machine": self.host(),
            "session": session,
            "wakes": wakes,
        })
    }

    /// Send each due wake to its session, once its agent is idle.
    pub async fn deliver_wakes(&mut self) {
        if self.state.orchestrator.wakes.is_empty() {
            return;
        }
        let sessions: Vec<String> = self
            .state
            .orchestrator
            .wakes
            .iter()
            .map(|w| w.session.clone())
            .collect();
        let idle: HashMap<String, bool> = self
            .live(&sessions)
            .into_iter()
            .map(|l| (l.session, l.idle))
            .collect();
        let now = now_secs();
        let due = self
            .state
            .orchestrator
            .take_due(now, |s| idle.get(s).copied());
        // Saved before sending: a delivery that fails is not retried every
        // minute.
        self.save();
        for wake in due {
            let vars = okena_knowledge::prompts::Vars::from([
                ("reason", wake.reason.clone()),
                ("minutes", ((now - wake.set_at) / 60).max(1).to_string()),
            ]);
            let text = self.render_text("{>orchestrator-wake}", &vars);
            if let Err(e) = self
                .action(json!({
                    "action": "agent_send_instruction",
                    "project_id": wake.session,
                    "text": text,
                }))
                .await
            {
                log::warn!(
                    "[orchestrator] could not deliver a wake to {}: {e}",
                    wake.session
                );
            }
        }
    }

    /// Whether `session` was started by `starter`, or by a session it started.
    fn started_under(&self, session: &str, starter: &str) -> bool {
        let ws = self.workspace.lock();
        started_under(session, starter, |id| {
            ws.project(id).and_then(|p| p.started_by.clone())
        })
    }

    fn is_orchestrator(&self, session: &str) -> bool {
        self.state.orchestrator.session.as_deref() == Some(session)
    }

    /// Whether `session` is the lead an active project run opened.
    fn is_run_lead(&self, session: &str) -> bool {
        self.state
            .runs
            .iter()
            .any(|r| r.status.is_active() && r.lead_opened && r.lead.as_deref() == Some(session))
    }

    /// The session whose layout holds `terminal_id`.
    fn session_of_terminal(&self, terminal_id: &str) -> Option<String> {
        let terminal_id = terminal_id.trim();
        if terminal_id.is_empty() {
            return None;
        }
        let ws = self.workspace.lock();
        ws.projects()
            .iter()
            .find(|p| {
                p.layout
                    .as_ref()
                    .is_some_and(|l| l.find_terminal_path(terminal_id).is_some())
                    || p.terminal_names.contains_key(terminal_id)
            })
            .map(|p| p.id.clone())
    }

    fn activity_of(&self, project: &ProjectData) -> Option<AgentActivity> {
        let terminal = project.layout.as_ref()?.agent_terminal_id()?;
        self.activity.activities().get(&terminal).copied()
    }

    /// The session `args.session` names, never the caller itself: a session
    /// that messages, answers or stops itself is a mistake.
    fn target(&self, args: &Value, caller: Option<&str>) -> Result<ProjectData, String> {
        let spec = required(args, "session")?;
        let target = self.find_session(&spec)?;
        if caller == Some(target.id.as_str()) {
            return Err("that is your own session".into());
        }
        if target.closed_at.is_some() {
            return Err(format!("`{}` is closed", target.name));
        }
        Ok(target)
    }

    /// An agent session by id, name, task key or branch.
    fn find_session(&self, spec: &str) -> Result<ProjectData, String> {
        let spec = spec.trim();
        let sessions: Vec<ProjectData> = self
            .workspace
            .lock()
            .projects()
            .iter()
            .filter(|p| p.is_any_agent_session())
            .cloned()
            .collect();
        if let Some(p) = sessions.iter().find(|p| p.id == spec) {
            return Ok(p.clone());
        }
        let matches = |pred: &dyn Fn(&ProjectData) -> bool| -> Vec<&ProjectData> {
            // Open sessions first: a closed one of the same name is history.
            let open: Vec<_> = sessions
                .iter()
                .filter(|p| pred(p) && p.closed_at.is_none())
                .collect();
            if open.is_empty() {
                sessions.iter().filter(|p| pred(p)).collect()
            } else {
                open
            }
        };
        let candidates = [
            matches(&|p| p.name.eq_ignore_ascii_case(spec)),
            matches(&|p| {
                p.task_ref
                    .as_ref()
                    .is_some_and(|t| t.display_key.eq_ignore_ascii_case(spec))
            }),
            matches(&|p| {
                p.agent.as_ref().is_some_and(|a| {
                    a.pushed_branches.iter().any(|b| b.branch == spec)
                        || a.tracked_prs
                            .iter()
                            .any(|pr| pr.branch.as_deref() == Some(spec))
                })
            }),
        ];
        for found in candidates {
            match found.as_slice() {
                [] => continue,
                [one] => return Ok((*one).clone()),
                many => {
                    let ids: Vec<String> = many
                        .iter()
                        .map(|p| format!("{} ({})", p.name, p.id))
                        .collect();
                    return Err(format!(
                        "`{spec}` names several sessions: {}. Pass the id.",
                        ids.join(", ")
                    ));
                }
            }
        }
        Err(format!(
            "no session `{spec}`; okena_list_sessions lists them with their ids"
        ))
    }

    async fn list_sessions(&self, args: &Value) -> Result<Value, String> {
        let closed = args
            .get("include_closed")
            .and_then(Value::as_bool)
            .unwrap_or(false);
        let sessions: Vec<ProjectData> = self
            .workspace
            .lock()
            .projects()
            .iter()
            .filter(|p| p.is_any_agent_session() && (closed || p.closed_at.is_none()))
            .cloned()
            .collect();
        let branches = branches(&sessions).await;
        let list: Vec<Value> = sessions
            .iter()
            .map(|p| self.describe(p, branches.get(&p.id).cloned().flatten()))
            .collect();
        Ok(json!({ "machine": self.host(), "sessions": list }))
    }

    async fn read_session(&self, args: &Value) -> Result<Value, String> {
        let spec = required(args, "session")?;
        let session = self.find_session(&spec)?;
        let branch = branches(std::slice::from_ref(&session))
            .await
            .remove(&session.id)
            .flatten();
        let mut out = self.describe(&session, branch);
        let lines = args
            .get("lines")
            .and_then(Value::as_u64)
            .map(|n| (n as usize).clamp(1, SCREEN_LINES_MAX))
            .unwrap_or(SCREEN_LINES);
        if let Some(terminal) = session.layout.as_ref().and_then(|l| l.agent_terminal_id()) {
            let screen = self
                .action(json!({ "action": "read_content", "terminal_id": terminal }))
                .await
                .ok()
                .flatten()
                .and_then(|v| v["content"].as_str().map(str::to_string))
                .unwrap_or_default();
            out["screen"] = trim_screen(&screen, lines).into();
        }
        let ws = self.workspace.lock();
        let worktrees: Vec<Value> = session
            .worktree_ids
            .iter()
            .filter_map(|id| ws.project(id))
            .map(|w| json!({ "id": w.id, "name": w.name, "path": w.path }))
            .collect();
        drop(ws);
        out["path"] = session.path.clone().into();
        out["worktrees"] = worktrees.into();
        if let Some(agent) = &session.agent {
            out["suggestions"] = json!(agent.suggestions);
        }
        if let Some(w) = self.state.orchestrator.wake_of(&session.id) {
            out["wake"] = json!({ "at": rfc3339(w.at), "reason": w.reason });
        }
        Ok(out)
    }

    /// One session, as `okena_list_sessions` shows it.
    fn describe(&self, p: &ProjectData, branch: Option<String>) -> Value {
        let agent = p.agent.as_ref();
        let mut prs: Vec<Value> = agent
            .map(|a| {
                a.tracked_prs
                    .iter()
                    .map(|pr| {
                        json!({
                            "number": pr.number,
                            "url": pr.url,
                            "state": pr.state,
                            "branch": pr.branch,
                            "project": pr.project,
                        })
                    })
                    .collect()
            })
            .unwrap_or_default();
        let looped = agent.and_then(|a| a.looped.as_ref());
        if let Some(url) = looped.and_then(|l| l.pr_url.as_deref())
            && !prs.iter().any(|pr| pr["url"] == url)
        {
            prs.push(json!({ "url": url }));
        }
        json!({
            "id": p.id,
            "name": p.name,
            "project": self.project_of(p),
            "machine": self.host(),
            "branch": branch,
            "task": p.task_ref.as_ref().map(|t| json!({ "key": t.display_key, "title": t.title, "url": t.url })),
            "activity": self.activity_of(p),
            "state": agent.and_then(|a| a.state),
            "status": agent.and_then(|a| a.status.clone()),
            "question": agent.and_then(|a| a.question.clone()),
            "prs": prs,
            "loop": looped.map(|l| json!({
                "goal": l.goal,
                "phase": l.phase,
                "waiting_on": l.waiting_on,
                "nudges": l.nudges,
                "max_nudges": l.max_nudges,
                "detail": l.detail,
            })),
            "closed": p.closed_at.is_some(),
            "started_by": p.started_by,
            "orchestrator": self.is_orchestrator(&p.id),
            // The OpenSpec change it works on, as okena or the agent said.
            "spec": agent.and_then(|a| a.spec.clone()),
        })
    }

    /// The repository a session works in, by name: the repos its worktrees
    /// were cut from, else the project it was pointed at, else the project
    /// whose checkout holds it.
    fn project_of(&self, p: &ProjectData) -> Option<String> {
        let ws = self.workspace.lock();
        let names = |ids: &[String]| -> Vec<String> {
            ids.iter()
                .filter_map(|id| ws.project(id))
                .map(|p| p.name.clone())
                .collect()
        };
        for ids in [&p.repo_ids, &p.context_projects] {
            let found = names(ids);
            if !found.is_empty() {
                return Some(found.join(", "));
            }
        }
        ws.projects()
            .iter()
            .filter(|r| !r.is_any_agent_session() && r.worktree_info.is_none())
            .filter(|r| std::path::Path::new(&p.path).starts_with(&r.path))
            .max_by_key(|r| r.path.len())
            .map(|r| r.name.clone())
    }

    /// Start a session in a project, on a worktree of its own when a branch
    /// is given.
    ///
    /// The new session is listed under `caller`, the session that asked for
    /// it, as a sub-agent is under the agent that started it.
    async fn start_session(&self, args: &Value, caller: Option<&str>) -> Result<Value, String> {
        let project = required(args, "project")?;
        let goal = required(args, "goal")?;
        let (mut project_id, mut root) = self.resolve_project(&project).ok_or_else(|| {
            format!("no project `{project}`; okena_list_projects lists the `repo` ones")
        })?;
        let branch = args
            .get("branch")
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .map(str::to_string);
        let mut worktree = None;
        if let Some(branch) = &branch {
            let exists = {
                let (path, branch) = (root.clone(), branch.clone());
                tokio::task::spawn_blocking(move || branch_exists(&path, &branch))
                    .await
                    .unwrap_or(false)
            };
            let created = self
                .action(json!({
                    "action": "create_worktree",
                    "project_id": project_id,
                    "branch": branch,
                    "create_branch": !exists,
                    "wait": true,
                }))
                .await?
                .unwrap_or_default();
            project_id = created["project_id"]
                .as_str()
                .ok_or("the worktree was made without an id")?
                .to_string();
            root = created["path"].as_str().unwrap_or(&root).to_string();
            worktree = Some(json!({ "project_id": project_id, "path": root, "branch": branch }));
        }
        let mut start = json!({
            "action": "agent_start_session",
            "goal": goal,
            "root": root,
            "project_ids": [project_id],
        });
        start["agent_command"] = self
            .agent_command(args.get("agent_command").and_then(Value::as_str))
            .into();
        for key in ["name", "model"] {
            if let Some(v) = args
                .get(key)
                .and_then(Value::as_str)
                .filter(|v| !v.trim().is_empty())
            {
                start[key] = v.into();
            }
        }
        let started = self.action(start).await?.unwrap_or_default();
        if let (Some(caller), Some(id)) = (caller, started["project_id"].as_str()) {
            // Only the list's nesting rides on it: a failure here leaves a
            // started session standing on its own, not a failed start.
            if let Err(e) = self
                .action(json!({
                    "action": "agent_set_started_by",
                    "project_id": id,
                    "started_by": caller,
                }))
                .await
            {
                log::warn!("orchestrator: could not nest {id} under {caller}: {e}");
            }
        }
        Ok(json!({ "started": started, "worktree": worktree }))
    }
}

fn required(args: &Value, key: &str) -> Result<String, String> {
    args.get(key)
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
        .ok_or_else(|| format!("`{key}` is required"))
}

fn rfc3339(secs: i64) -> String {
    jiff::Timestamp::from_second(secs)
        .map(|t| t.to_string())
        .unwrap_or_default()
}

/// The last `lines` lines of a screen, without the blank rows below the
/// prompt, which are most of an idle agent's screen.
fn trim_screen(screen: &str, lines: usize) -> String {
    let rows: Vec<&str> = screen.lines().map(str::trim_end).collect();
    let end = rows
        .iter()
        .rposition(|r| !r.is_empty())
        .map_or(0, |i| i + 1);
    let start = end.saturating_sub(lines);
    rows[start..end].join("\n")
}

/// Each session's checked-out branch, read with `git` off the loop.
async fn branches(sessions: &[ProjectData]) -> HashMap<String, Option<String>> {
    let paths: Vec<(String, String)> = sessions
        .iter()
        .map(|p| (p.id.clone(), p.path.clone()))
        .collect();
    tokio::task::spawn_blocking(move || {
        paths
            .into_iter()
            .map(|(id, path)| (id, current_branch(&path)))
            .collect()
    })
    .await
    .unwrap_or_default()
}

fn current_branch(path: &str) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(["-C", path, "rev-parse", "--abbrev-ref", "HEAD"])
        .stderr(std::process::Stdio::null())
        .output()
        .ok()?;
    let branch = String::from_utf8_lossy(&out.stdout).trim().to_string();
    (out.status.success() && !branch.is_empty() && branch != "HEAD").then_some(branch)
}

fn branch_exists(path: &str, branch: &str) -> bool {
    std::process::Command::new("git")
        .args(["-C", path, "rev-parse", "--verify", "--quiet"])
        .arg(format!("refs/heads/{branch}"))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .is_ok_and(|s| s.success())
}

#[cfg(test)]
mod tests {
    use super::trim_screen;
    use crate::automations::Engine;
    use okena_automations::AutomationsConfig;
    use okena_automations::orchestrator::Mode;
    use okena_core::api::{ActionRequest, CommandResult};
    use okena_remote_server::bridge::{BridgeReceiver, RemoteCommand, bridge_channel};
    use okena_state::{LayoutNode, ProjectData};
    use okena_terminal::shell_config::ShellType;
    use okena_workspace::persistence::AppSettings;
    use okena_workspace::state::Workspace;
    use parking_lot::Mutex;
    use serde_json::{Value, json};
    use std::sync::Arc;

    #[test]
    fn a_screen_is_trimmed_to_its_last_lines_without_trailing_blanks() {
        let screen = "a\nb\nc  \n\n   \n\n";
        assert_eq!(trim_screen(screen, 2), "b\nc");
        assert_eq!(trim_screen(screen, 10), "a\nb\nc");
        assert_eq!(trim_screen("", 5), "");
    }

    fn project(id: &str, path: &str, terminal: Option<&str>, session: bool) -> ProjectData {
        let mut p: ProjectData =
            serde_json::from_value(json!({ "id": id, "name": id, "path": path })).unwrap();
        if session {
            p.custom_session = Some(id.into());
        }
        p.layout = terminal.map(|t| LayoutNode::Terminal {
            terminal_id: Some(t.into()),
            minimized: false,
            detached: false,
            shell_type: ShellType::Default,
            zoom_level: 1.0,
            agent: session,
            pending_agent_resume: None,
            start_page: None,
        });
        p
    }

    /// An engine over a workspace with a repo, the orchestrator and one
    /// worker session; the receiving end of its bridge, to see what it sent.
    fn engine() -> (Engine, BridgeReceiver) {
        let mut data = crate::test_support::empty_workspace_data();
        data.projects = vec![
            project("repo", "/work/repo", Some("t-repo"), false),
            project("orch", "/work/repo", Some("t-orch"), true),
            project("worker", "/work/repo", Some("t-worker"), true),
        ];
        data.project_order = data.projects.iter().map(|p| p.id.clone()).collect();
        let (bridge, rx) = bridge_channel();
        let (workspace_tick, _) = tokio::sync::watch::channel(0);
        let mut engine = Engine {
            workspace: Arc::new(Mutex::new(Workspace::new(data))),
            settings: Arc::new(Mutex::new(AppSettings::default())),
            bridge,
            activity: Arc::default(),
            hook_monitor: None,
            workspace_tick,
            hook_runner: None,
            state: Default::default(),
            state_path: None,
            intake_at: 0,
            approve_at: 0,
            main_pull_at: 0,
            last_intake: None,
            last_approve: None,
        };
        engine.state.orchestrator.session = Some("orch".into());
        (engine, rx)
    }

    fn config(mode: Mode) -> AutomationsConfig {
        let mut c = AutomationsConfig::default();
        c.orchestrator.mode = mode;
        c
    }

    /// Answer every action the engine sends with `Ok`, and hand back what
    /// was sent.
    fn answer_all(rx: BridgeReceiver) -> Arc<Mutex<Vec<ActionRequest>>> {
        let sent = Arc::new(Mutex::new(Vec::new()));
        let seen = sent.clone();
        tokio::spawn(async move {
            while let Ok(msg) = rx.recv().await {
                if let RemoteCommand::Action(action) = msg.command {
                    seen.lock().push(action);
                }
                if let Some(reply) = msg.reply {
                    let _ = reply.send(CommandResult::Ok(None));
                }
            }
        });
        sent
    }

    #[tokio::test]
    async fn list_returns_the_sessions_the_workspace_holds() {
        let (mut engine, _rx) = engine();
        let c = config(Mode::Observe);
        let out = engine
            .orchestrator_tool(&c, "t-worker", "okena_list_sessions", &json!({}))
            .await
            .unwrap();
        let ids: Vec<&str> = out["sessions"]
            .as_array()
            .unwrap()
            .iter()
            .map(|s| s["id"].as_str().unwrap())
            .collect();
        assert_eq!(ids, ["orch", "worker"]);
        assert_eq!(out["sessions"][0]["orchestrator"], true);
        assert_eq!(out["sessions"][1]["project"], "repo");
    }

    #[tokio::test]
    async fn a_tool_above_the_mode_is_refused_and_nothing_is_sent() {
        let (mut engine, rx) = engine();
        let sent = answer_all(rx);
        let args = json!({ "session": "worker" });
        let e = engine
            .orchestrator_tool(&config(Mode::Nudge), "t-orch", "okena_stop_session", &args)
            .await
            .unwrap_err();
        assert!(e.contains("`act`"), "{e}");
        // Another session gets only the read tools, whatever the mode.
        let e = engine
            .orchestrator_tool(
                &config(Mode::Act),
                "t-worker",
                "message_session",
                &json!({ "session": "orch", "text": "hi" }),
            )
            .await
            .unwrap_err();
        assert!(e.contains("sessions you started"), "{e}");
        assert!(sent.lock().is_empty());

        engine
            .orchestrator_tool(&config(Mode::Act), "t-orch", "okena_stop_session", &args)
            .await
            .unwrap();
        assert!(matches!(
            sent.lock().as_slice(),
            [ActionRequest::AgentStop { project_id }] if project_id == "worker"
        ));
    }

    #[tokio::test]
    async fn a_coordinator_messages_the_agents_it_started_and_no_others() {
        let (mut engine, rx) = engine();
        let sent = answer_all(rx);
        {
            let mut ws = engine.workspace.lock();
            let mut lead = project("lead", "/work/repo", Some("t-lead"), true);
            lead.started_by = None;
            let mut child = project("child", "/work/repo", Some("t-child"), true);
            child.started_by = Some("lead".into());
            let mut grandchild = project("grandchild", "/work/repo", Some("t-gc"), true);
            grandchild.started_by = Some("child".into());
            let mut data = ws.data().clone();
            data.projects.extend([lead, child, grandchild]);
            data.project_order = data.projects.iter().map(|p| p.id.clone()).collect();
            *ws = Workspace::new(data);
        }
        // The orchestrator's mode does not limit a coordinator.
        let c = config(Mode::Observe);
        for to in ["child", "grandchild"] {
            let out = engine
                .orchestrator_tool(
                    &c,
                    "t-lead",
                    "okena_message_session",
                    &json!({ "session": to, "text": "keep to netsuite.md" }),
                )
                .await
                .unwrap();
            assert_eq!(out["session"], to);
        }
        assert!(matches!(
            sent.lock().as_slice(),
            [
                ActionRequest::AgentSendInstruction { project_id: a, .. },
                ActionRequest::AgentSendInstruction { project_id: b, .. },
            ] if a == "child" && b == "grandchild"
        ));

        // Not a session it started, and not a tool beyond talking to one.
        let e = engine
            .orchestrator_tool(
                &c,
                "t-lead",
                "okena_message_session",
                &json!({ "session": "worker", "text": "hi" }),
            )
            .await
            .unwrap_err();
        assert!(e.contains("sessions you started"), "{e}");
        let e = engine
            .orchestrator_tool(&c, "t-child", "okena_message_session", &json!({ "session": "lead", "text": "hi" }))
            .await
            .unwrap_err();
        assert!(e.contains("sessions you started"), "{e}");
        let e = engine
            .orchestrator_tool(&c, "t-lead", "okena_stop_session", &json!({ "session": "child" }))
            .await
            .unwrap_err();
        assert!(e.contains("only for this machine's orchestrator"), "{e}");
        assert_eq!(sent.lock().len(), 2);
    }

    #[tokio::test]
    async fn a_wake_is_kept_for_the_caller_and_waits_for_it_to_be_idle() {
        let (mut engine, rx) = engine();
        let sent = answer_all(rx);
        let out: Value = engine
            .orchestrator_tool(
                &config(Mode::Nudge),
                "t-orch",
                "okena_wake_me",
                &json!({ "in_minutes": 0, "reason": "check #12" }),
            )
            .await
            .unwrap();
        assert_eq!(out["reason"], "check #12");
        let wake = engine.state.orchestrator.wake_of("orch").unwrap().clone();
        // Due, but its agent has reported nothing, so it is not idle: kept.
        engine.state.orchestrator.wakes[0].at = 0;
        engine.deliver_wakes().await;
        assert!(sent.lock().is_empty());
        assert_eq!(engine.state.orchestrator.wakes.len(), 1);
        assert_eq!(engine.state.orchestrator.wakes[0].reason, wake.reason);
    }
}
