//! The studio's input, gathered from the workspace mirror and what the studio
//! read from the daemon. Everything that decides what is shown is in
//! `okena_core::agent_studio`; this only translates.

use crate::views::agent_session::{
    AgentSessionInfo, RelatedAgent, RelatedWorkspace, SessionActivity,
};
use crate::workspace::state::Workspace;
use okena_app_core::workspace::actions::execute::{sessions_on_change, spec_link_of};
use okena_core::agent_activity::AgentActivity;
use okena_core::agent_studio::{
    AgentFacts, ProjectFacts, RelatedSession, Relation, ServiceFacts, SpecFacts, StudioFacts,
    StudioInput, TaskFacts, WorktreeFacts, model_from_args,
};
use okena_core::harness::AgentState;
use okena_core::project_run::{ProjectRun, RunTicket};
use okena_core::project_studio::{ProjectStudioInput, SessionFacts, StudioCentre};
use okena_core::spec_work::TicketFacts;
use okena_core::tasks::Task;
use okena_terminal::TerminalsRegistry;
use std::collections::HashMap;

/// What the panel's activity says, as the daemon's word for it.
fn activity_of(info: &AgentSessionInfo) -> AgentActivity {
    if !info.running {
        return AgentActivity::Stopped;
    }
    info.live.unwrap_or(AgentActivity::Working)
}

fn related_activity(activity: &SessionActivity) -> AgentActivity {
    match activity {
        SessionActivity::Stopped => AgentActivity::Stopped,
        SessionActivity::Waiting { .. } => AgentActivity::Waiting,
        SessionActivity::Running => AgentActivity::Working,
        SessionActivity::NeedsAttention { reason } => match reason {
            AgentState::NeedsInput => AgentActivity::NeedsInput,
            AgentState::ReadyForReview => AgentActivity::ReadyForReview,
            AgentState::Blocked => AgentActivity::Blocked,
            _ => AgentActivity::Unknown,
        },
    }
}

/// The model the session's agent pane was launched with, when it said.
fn launch_model(ws: &Workspace, project_id: &str) -> Option<String> {
    let project = ws.project(project_id)?;
    let terminal = project.layout.as_ref()?.agent_terminal_id()?;
    match project.terminal_shell(&terminal) {
        okena_terminal::shell_config::ShellType::Custom { args, .. } => model_from_args(&args),
        _ => None,
    }
}

/// Whether `started_by` names `project_id`, however each is prefixed: a
/// remote session's ids are prefixed by its connection in this mirror.
fn same_session(started_by: &str, project_id: &str) -> bool {
    started_by == project_id
        || project_id.ends_with(&format!(":{started_by}"))
        || started_by.ends_with(&format!(":{project_id}"))
}

/// Build the studio's input for `project_id`, or `None` when it is gone.
pub(super) fn collect(
    ws: &Workspace,
    terminals: &TerminalsRegistry,
    project_id: &str,
    facts: Option<&StudioFacts>,
    tickets: &HashMap<String, Task>,
) -> Option<StudioInput> {
    let info = AgentSessionInfo::collect(ws, terminals, project_id)?;
    let project = ws.project(project_id)?;

    let branch = info
        .workspaces
        .iter()
        .find_map(|w| w.branch.clone())
        .or_else(|| {
            ws.remote_snapshot(project_id)
                .and_then(|s| s.git_status.as_ref())
                .and_then(|g| g.branch.clone())
        });
    let usage = info.usage.as_ref().and_then(|u| {
        let parts: Vec<String> = [u.tokens_label(), u.cost_label()]
            .into_iter()
            .flatten()
            .collect();
        (!parts.is_empty()).then(|| parts.join(" · "))
    });
    let agent = AgentFacts {
        project_id: info.project_id.clone(),
        name: info.name.clone(),
        activity: Some(activity_of(&info)),
        reported: info.reported,
        status: info.status.clone(),
        question: info.question.clone(),
        suggestions: info.suggestions.clone(),
        agent: info.agent.clone(),
        model: launch_model(ws, project_id),
        branch,
        kind: info.kind.label().to_string(),
        subject: info.subject(),
        closed: info.closed(),
        idle: info.idle.clone(),
        usage,
    };

    // ── Other sessions: by ticket, by who started whom, by change ──
    let mut related: Vec<RelatedSession> = Vec::new();
    let mut seen: Vec<String> = vec![project_id.to_string()];
    let push = |related: &mut Vec<RelatedSession>,
                seen: &mut Vec<String>,
                id: &str,
                relation: Relation,
                key: Option<String>,
                group: Option<u32>| {
        if seen.iter().any(|s| s == id) {
            return;
        }
        let Some(other) = AgentSessionInfo::collect(ws, terminals, id) else {
            return;
        };
        seen.push(id.to_string());
        related.push(RelatedSession {
            project_id: id.to_string(),
            name: other.name.clone(),
            key: key.or_else(|| other.tasks.first().map(|t| t.display_key.clone())),
            activity: related_activity(&other.activity()),
            relation,
            group,
            status: other.status.clone(),
        });
    };
    let related_agent = |a: &RelatedAgent| (a.project_id.clone(), a.key.clone());
    if let Some((id, key)) = info.parent.as_ref().map(related_agent) {
        push(&mut related, &mut seen, &id, Relation::Parent, key, None);
    }
    if let Some(starter) = project.started_by.as_deref()
        && let Some(p) = ws.projects().iter().find(|p| same_session(starter, &p.id))
    {
        push(
            &mut related,
            &mut seen,
            &p.id.clone(),
            Relation::Parent,
            None,
            None,
        );
    }
    for (id, key) in info.children.iter().map(related_agent) {
        push(&mut related, &mut seen, &id, Relation::Child, key, None);
    }
    let started: Vec<String> = ws
        .projects()
        .iter()
        .filter(|p| p.closed_at.is_none())
        .filter(|p| {
            p.started_by
                .as_deref()
                .is_some_and(|s| same_session(s, project_id))
        })
        .map(|p| p.id.clone())
        .collect();
    for id in started {
        push(&mut related, &mut seen, &id, Relation::Child, None, None);
    }

    // ── The change, and who else is on it ──
    let link = spec_link_of(ws.projects(), project_id).map(|(l, _)| l);
    let on_change = link
        .as_ref()
        .and_then(|l| l.change.as_deref())
        .map(|change| sessions_on_change(ws.projects(), change))
        .unwrap_or_default();
    for s in &on_change {
        push(
            &mut related,
            &mut seen,
            &s.project_id,
            Relation::SpecPeer,
            s.link.ticket.clone(),
            s.link.group,
        );
    }
    let spec = facts.filter(|f| f.spec.link.is_some()).map(|f| SpecFacts {
        tickets: f
            .spec
            .ticket_keys()
            .iter()
            .filter_map(|k| tickets.get(k))
            .map(|t| TicketFacts {
                key: t.display_key.clone(),
                state: t.state,
                labels: t.labels.clone(),
            })
            .collect(),
        own_group: f
            .spec
            .link
            .as_ref()
            .and_then(|l| l.group)
            .or_else(|| link.as_ref().and_then(|l| l.group)),
        waiting_sessions: on_change.iter().filter(|s| s.waiting).count(),
        status: f.spec.clone(),
    });

    // ── Project and checkouts ──
    let repo_id = info
        .workspaces
        .iter()
        .filter_map(|w| ws.project(&w.project_id))
        .find_map(|p| {
            p.worktree_info
                .as_ref()
                .map(|wi| wi.parent_project_id.clone())
        })
        .or_else(|| project.repo_ids.first().cloned())
        .or_else(|| {
            project
                .worktree_info
                .as_ref()
                .map(|wi| wi.parent_project_id.clone())
        });
    let repo = repo_id
        .as_deref()
        .and_then(|id| ws.project(id))
        .map(|p| ProjectFacts {
            project_id: p.id.clone(),
            name: p.name.clone(),
            path: p.path.clone(),
        });
    let now = now_ms();
    let worktrees: Vec<WorktreeFacts> = info
        .workspaces
        .iter()
        .map(|w| worktree_facts(ws, w, None, now))
        .collect();

    let tasks: Vec<TaskFacts> = info
        .tasks
        .iter()
        .map(|t| {
            let known = tickets.get(&t.display_key);
            TaskFacts {
                key: t.display_key.clone(),
                title: t.title.clone(),
                url: Some(t.url.clone()).filter(|u| !u.is_empty()),
                state: known.map(|k| k.state),
                labels: known.map(|k| k.labels.clone()).unwrap_or_default(),
            }
        })
        .collect();
    // ── Services in the session's own directory and its checkouts ──
    let mut services = Vec::new();
    let checkouts = std::iter::once((project_id.to_string(), info.name.clone())).chain(
        info.workspaces
            .iter()
            .map(|w| (w.project_id.clone(), w.name.clone())),
    );
    for (id, name) in checkouts {
        if let Some(snapshot) = ws.remote_snapshot(&id) {
            for s in &snapshot.services {
                services.push(ServiceFacts {
                    name: s.name.clone(),
                    status: s.status.clone(),
                    ports: s.ports.clone(),
                    checkout: name.clone(),
                });
            }
        }
    }

    Some(StudioInput {
        agent,
        related,
        project: repo,
        worktrees,
        hidden_worktrees: Vec::new(),
        tasks,
        spec,
        wireframes: facts.map(|f| f.wireframes.clone()).unwrap_or_default(),
        design_root: facts.and_then(|f| f.design_root.clone()),
        wireframe_records: wireframe_records(ws, project_id),
        wireframe_detection: wireframe_detection(ws, project_id, facts, tickets, &info),
        assets: info.assets.clone(),
        looped: info.looped.clone(),
        runs: project.verification_runs.clone(),
        test_envs: project
            .agent
            .as_ref()
            .map(|a| a.test_envs.clone())
            .unwrap_or_default(),
        services,
    })
}

/// The wireframes session `project_id` waits on or draws, with the session
/// that draws each named by its id in this mirror (a remote session's ids are
/// prefixed by its connection).
pub(crate) fn wireframe_records(
    ws: &Workspace,
    project_id: &str,
) -> Vec<okena_core::wireframe::WireframeRecord> {
    let Some(agent) = ws.project(project_id).and_then(|p| p.agent.as_ref()) else {
        return Vec::new();
    };
    agent
        .wireframes
        .iter()
        .cloned()
        .map(|mut r| {
            r.made_by = r.made_by.as_deref().map(|m| {
                ws.projects()
                    .iter()
                    .find(|p| same_session(m, &p.id))
                    .map_or_else(|| m.to_string(), |p| p.id.clone())
            });
            r
        })
        .collect()
}

/// Whether session `project_id`'s work looks like it needs a wireframe:
/// the change's decision, its tickets' labels and titles, what it is doing,
/// the files it changed and screens already designed.
pub(crate) fn wireframe_detection(
    ws: &Workspace,
    project_id: &str,
    facts: Option<&StudioFacts>,
    tickets: &HashMap<String, Task>,
    info: &AgentSessionInfo,
) -> okena_core::wireframe::Detection {
    let spec_wants = facts
        .and_then(|f| f.spec.link.as_ref())
        .and_then(|l| l.wireframe)
        .or_else(|| spec_link_of(ws.projects(), project_id).and_then(|(l, _)| l.wireframe));
    let known: Vec<&Task> = info
        .tasks
        .iter()
        .filter_map(|t| tickets.get(&t.display_key))
        .collect();
    let subject = info.subject();
    let mut texts: Vec<&str> = info.tasks.iter().map(|t| t.title.as_str()).collect();
    texts.extend(subject.as_deref());
    texts.extend(info.status.as_deref());
    let signals = okena_core::wireframe::Signals {
        spec_wants,
        labels: known
            .iter()
            .flat_map(|t| t.labels.iter().map(String::as_str))
            .collect(),
        texts,
        changed: facts
            .map(|f| f.changed.iter().map(String::as_str).collect())
            .unwrap_or_default(),
        design_screens: facts.map_or(0, |f| f.wireframes.len()),
    };
    okena_core::wireframe::detect(&signals)
}

fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// A checkout as its worktrees row shows it: when it was last active, and
/// what its git status already says — uncommitted changes, unpushed
/// commits, its branch's PR.
fn worktree_facts(
    ws: &Workspace,
    w: &RelatedWorkspace,
    owner: Option<String>,
    now: u64,
) -> WorktreeFacts {
    let git = ws
        .remote_snapshot(&w.project_id)
        .and_then(|s| s.git_status.as_ref());
    let last = ws.project(&w.project_id).and_then(|p| p.last_activity_at);
    WorktreeFacts {
        project_id: w.project_id.clone(),
        name: w.name.clone(),
        repo: w.repo.clone(),
        branch: w.branch.clone(),
        last_activity_ms: last,
        age: last.map(|t| okena_core::studio_worktrees::age(now, t)),
        dirty: git.is_some_and(|g| g.lines_added + g.lines_removed > 0),
        unpushed: git.and_then(|g| g.unpushed),
        pr: git
            .and_then(|g| g.pr_info.as_ref())
            .map(|p| (p.number, p.state.clone())),
        owner,
    }
}

/// A project's tickets as the tracker has them, for a studio with no run.
pub(super) fn plain_tickets(tasks: &[Task]) -> Vec<RunTicket> {
    tasks
        .iter()
        .map(|t| {
            let mut r = RunTicket::new(t.id.external_id.clone(), t.display_key.clone());
            r.title = t.title.clone();
            r.url = t.url.clone();
            r.state = t.state;
            r.state_name = t.state_name.clone();
            r
        })
        .collect()
}

/// The project studio's input: the run (or the tickets), and what the
/// mirror knows of each session the run started.
pub(super) fn collect_project(
    ws: &Workspace,
    terminals: &TerminalsRegistry,
    connection_id: &str,
    centre: &StudioCentre,
    run: Option<&ProjectRun>,
    tickets: &[RunTicket],
    cx: &gpui::App,
) -> ProjectStudioInput {
    // A session as the mirror names it: prefixed by its connection, or bare.
    let client_id = |daemon_id: &str| {
        let prefixed = okena_transport::client::make_prefixed_id(connection_id, daemon_id);
        if ws.project(&prefixed).is_some() {
            Some(prefixed)
        } else {
            ws.project(daemon_id).map(|p| p.id.clone())
        }
    };
    let mut sessions = HashMap::new();
    // Each session the run started, with the ticket it is on.
    let mut wanted: Vec<(String, Option<String>, String)> = Vec::new();
    if let Some(run) = run {
        for t in &run.tickets {
            if let Some(s) = &t.session {
                wanted.push((s.clone(), t.pr_url.clone(), t.key.clone()));
            }
        }
        if let Some(s) = &run.qa.session {
            wanted.push((s.clone(), None, "QA".to_string()));
        }
    }
    let now = now_ms();
    let mut worktrees: Vec<WorktreeFacts> = Vec::new();
    for (daemon_id, pr_url, key) in wanted {
        let Some(id) = client_id(&daemon_id) else {
            continue;
        };
        let Some(info) = AgentSessionInfo::collect(ws, terminals, &id) else {
            continue;
        };
        let Some(project) = ws.project(&id) else {
            continue;
        };
        for w in &info.workspaces {
            if !worktrees.iter().any(|o| o.project_id == w.project_id) {
                worktrees.push(worktree_facts(ws, w, Some(key.clone()), now));
            }
        }
        let ci = pr_url.as_deref().and_then(|url| {
            info.assets
                .iter()
                .find(|a| a.pr.as_ref().is_some_and(|p| p.url == url))
                .and_then(|a| a.ci.clone())
        });
        sessions.insert(
            daemon_id,
            SessionFacts {
                project_id: id.clone(),
                name: info.name.clone(),
                activity: Some(activity_of(&info)),
                closed: info.closed(),
                status: info.status.clone(),
                question: info.question.clone(),
                ci,
                runs: project.verification_runs.clone(),
                test_envs: project
                    .agent
                    .as_ref()
                    .map(|a| a.test_envs.clone())
                    .unwrap_or_default(),
            },
        );
    }
    // The run's lead: shown on the hub, not as a chain of its own.
    if let Some(lead) = run.and_then(|r| r.lead.clone())
        && !sessions.contains_key(&lead)
        && let Some(id) = client_id(&lead)
        && let Some(info) = AgentSessionInfo::collect(ws, terminals, &id)
    {
        sessions.insert(
            lead,
            SessionFacts {
                project_id: id,
                name: info.name.clone(),
                activity: Some(activity_of(&info)),
                closed: info.closed(),
                status: info.status.clone(),
                question: info.question.clone(),
                ..Default::default()
            },
        );
    }
    let repo_project = run
        .filter(|r| !r.repo_id.is_empty())
        .and_then(|r| client_id(&r.repo_id));
    // The change's wireframes, on the sessions of this machine.
    let wireframes = run
        .and_then(|r| r.spec.change.as_deref())
        .map(|change| {
            ws.projects()
                .iter()
                .filter(|p| {
                    let daemon = okena_transport::client::strip_prefix(&p.id, connection_id);
                    client_id(&daemon).as_deref() == Some(p.id.as_str())
                })
                .flat_map(|p| {
                    wireframe_records(ws, &p.id)
                        .into_iter()
                        .filter(|r| r.change.as_deref() == Some(change))
                        .map(|record| okena_core::project_studio::ChangeWireframe {
                            owner: p.id.clone(),
                            record,
                        })
                        .collect::<Vec<_>>()
                })
                .collect()
        })
        .unwrap_or_default();
    ProjectStudioInput {
        title: centre.title.clone(),
        url: centre.url.clone(),
        run: run.cloned(),
        tickets: tickets.to_vec(),
        sessions,
        repo_project,
        machine: crate::views::host_route::host_name(connection_id, cx),
        wireframes,
        worktrees,
        hidden_worktrees: Vec::new(),
    }
}

/// Who a change's studio is about: the session that shaped the change (on it
/// with no group of its own), else `asking`.
pub(super) fn change_owner(ws: &Workspace, asking: &str) -> String {
    let Some(change) = spec_link_of(ws.projects(), asking).and_then(|(l, _)| l.change) else {
        return asking.to_string();
    };
    sessions_on_change(ws.projects(), &change)
        .into_iter()
        .find(|s| s.link.group.is_none() && s.link.ticket.is_none())
        .map(|s| s.project_id)
        .unwrap_or_else(|| asking.to_string())
}

#[cfg(test)]
mod tests {
    use super::same_session;

    #[test]
    fn a_starter_is_matched_with_or_without_its_connection_prefix() {
        assert!(same_session("s1", "s1"));
        assert!(same_session("s1", "remote:devbox:s1"));
        assert!(same_session("remote:devbox:s1", "s1"));
        assert!(!same_session("s1", "s10"));
    }
}
