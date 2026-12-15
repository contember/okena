//! One round of the Linear label intake: follow the agents already working,
//! write finished outcomes back to their tickets, then pick up newly
//! labelled tickets while there is room.

use std::path::Path;

use okena_automations::AutomationsConfig;
use okena_automations::intake::{
    self, EntryStatus, IntakeEntry, LAUNCH_TIMEOUT_SECS, MAX_SYNC_FAILURES, Skip,
};
use okena_automations::claims::{End, SessionLook};
use okena_core::harness::AgentState;
use okena_core::tasks::{Task, TaskId, TaskState};
use okena_state::Toast;

use super::{Engine, gh, now_secs};

/// The task connection the intake reads: the configured one, else the first
/// Linear connection, else the legacy `linear` credential.
pub(super) fn connection(config: &AutomationsConfig) -> String {
    if !config.intake.connection.trim().is_empty() {
        return config.intake.connection.trim().to_string();
    }
    okena_tasks::store::connections()
        .into_iter()
        .find(|c| c.kind == "linear")
        .map(|c| c.id)
        .unwrap_or_else(|| "linear".to_string())
}

/// A ticket's id as the provider checks it: by kind, whatever the
/// connection is called.
fn task_id(_connection: &str, issue_id: &str) -> TaskId {
    TaskId::new("linear", issue_id)
}

pub async fn round(
    engine: &mut Engine,
    config: &AutomationsConfig,
    dry_run: bool,
) -> Result<serde_json::Value, String> {
    let conn = connection(config);
    if !dry_run {
        reconcile(engine, config).await;
        write_back(engine, config, &conn).await;
        intake::prune(&mut engine.state.intake, now_secs());
    }

    // Poll.
    let labels: Vec<String> = config
        .intake
        .triggers
        .iter()
        .map(|t| config.intake.label(&t.name))
        .collect();
    let mine_only = config.intake.require_assigned_to_me;
    let poll_conn = conn.clone();
    let tickets = tokio::task::spawn_blocking(move || {
        let provider = okena_tasks::provider_for(&poll_conn)
            .ok_or_else(|| format!("no task connection `{poll_conn}`"))?;
        let mut all: Vec<Task> = Vec::new();
        for label in &labels {
            for task in provider
                .list_labeled(label, mine_only)
                .map_err(|e| e.to_string())?
            {
                if !all.iter().any(|t| t.id.external_id == task.id.external_id) {
                    all.push(task);
                }
            }
        }
        Ok::<_, String>(all)
    })
    .await
    .map_err(|e| format!("the poll panicked: {e}"))??;

    let mut eligible: Vec<(Task, String, Option<String>, Vec<String>)> = Vec::new();
    let mut skipped = Vec::new();
    let mut ambiguous = Vec::new();
    for task in tickets {
        // A project run builds it: one agent per ticket.
        if okena_automations::project_run::owned_by_run(&engine.state.runs, &task.id.external_id) {
            skipped.push(serde_json::json!({ "ticket": task.display_key, "reason": "a project run owns it" }));
            continue;
        }
        match intake::eligible(
            &task.display_key,
            &task.id.external_id,
            &task.labels,
            &config.intake,
            &engine.state.intake,
        ) {
            Ok(pick) => {
                let trigger = pick.trigger.name.clone();
                eligible.push((task, trigger, pick.model, pick.ignored));
            }
            Err(Skip::Ambiguous(labels)) => {
                skipped
                    .push(serde_json::json!({ "ticket": task.display_key, "reason": "ambiguous" }));
                ambiguous.push((task, labels));
            }
            Err(reason) => {
                skipped.push(serde_json::json!({ "ticket": task.display_key, "reason": format!("{reason:?}") }));
            }
        }
    }
    // Oldest change first: a ticket labelled long ago has waited longest.
    eligible.sort_by(|a, b| a.0.updated_at.cmp(&b.0.updated_at));

    let working = engine
        .state
        .intake
        .iter()
        .filter(|e| e.status.is_active())
        .count();
    let room = config.intake.max_concurrent.saturating_sub(working);
    let queued: Vec<String> = eligible
        .iter()
        .skip(room)
        .map(|e| e.0.display_key.clone())
        .collect();
    let picks: Vec<String> = eligible
        .iter()
        .take(room)
        .map(|e| e.0.display_key.clone())
        .collect();

    if dry_run {
        return Ok(serde_json::json!({
            "dry_run": true, "would_start": picks, "queued": queued, "skipped": skipped,
        }));
    }

    for (task, labels) in ambiguous {
        // Once per ticket: a skipped row keeps it from being said again.
        if engine
            .state
            .intake
            .iter()
            .any(|e| e.issue_id == task.id.external_id)
        {
            continue;
        }
        let comment = intake::ambiguous_comment(&labels);
        let c = conn.clone();
        let id = task_id(&conn, &task.id.external_id);
        let _ = tokio::task::spawn_blocking(move || {
            okena_tasks::provider_for(&c).map(|p| p.add_comment(&id, &comment))
        })
        .await;
        engine.state.intake.push(IntakeEntry {
            issue_id: task.id.external_id.clone(),
            identifier: task.display_key.clone(),
            title: task.title.clone(),
            url: task.url.clone(),
            status: EntryStatus::Failed,
            reason: "more than one trigger label".into(),
            trigger: String::new(),
            session: None,
            branch: String::new(),
            repo: String::new(),
            picked_at: now_secs(),
            finished_at: Some(now_secs()),
            pr_url: None,
            synced: true,
            sync_failures: 0,
        });
    }

    let mut started = Vec::new();
    for (task, trigger, model, ignored) in eligible.into_iter().take(room) {
        match start(engine, config, &conn, &task, &trigger, model, &ignored).await {
            Ok(()) => started.push(task.display_key.clone()),
            Err(e) => skipped.push(serde_json::json!({ "ticket": task.display_key, "reason": e })),
        }
    }
    Ok(serde_json::json!({ "started": started, "queued": queued, "skipped": skipped }))
}

/// Start work on one ticket: ledger row first, then the start, then the
/// label and comment saying so.
async fn start(
    engine: &mut Engine,
    config: &AutomationsConfig,
    conn: &str,
    task: &Task,
    trigger_name: &str,
    model: Option<String>,
    ignored: &[String],
) -> Result<(), String> {
    let trigger = config
        .intake
        .triggers
        .iter()
        .find(|t| t.name == trigger_name)
        .cloned()
        .unwrap_or_default();
    let label = config.intake.label(&trigger.name);
    let team = intake::team_of(&task.display_key).to_string();
    let mut entry = IntakeEntry {
        issue_id: task.id.external_id.clone(),
        identifier: task.display_key.clone(),
        title: task.title.clone(),
        url: task.url.clone(),
        status: EntryStatus::Launching,
        reason: String::new(),
        trigger: trigger.name.clone(),
        session: None,
        branch: String::new(),
        repo: String::new(),
        picked_at: now_secs(),
        finished_at: None,
        pr_url: None,
        synced: false,
        sync_failures: 0,
    };

    let project = config
        .intake
        .project_for(&team)
        .and_then(|spec| engine.resolve_project(spec));
    let Some((project_id, repo)) = project else {
        entry.status = EntryStatus::Failed;
        entry.reason =
            format!("no project for team {team} on this machine (automations.intake.projects)");
        entry.finished_at = Some(now_secs());
        fail_start(engine, config, conn, entry).await;
        return Err(format!("no project for team {team}"));
    };
    entry.repo = repo;
    engine.state.intake.retain(|e| e.issue_id != entry.issue_id);
    engine.state.intake.push(entry.clone());
    engine.save();

    let model = model
        .map(|m| config.intake.cli_model(&m))
        .or_else(|| trigger.model.clone());
    let mut action = serde_json::json!({
        "action": "task_start_work",
        "provider": conn,
        "task_external_id": task.id.external_id,
        "project_ids": [project_id],
        // The start claims the ticket (label and comment) and refuses one
        // claimed elsewhere; the outcome is the intake's to write.
        "claim": "automation",
        "claim_note": intake::pickup_note(&label, model.as_deref(), ignored),
    });
    if let Some(model) = &model {
        action["model"] = model.clone().into();
    }
    if !trigger.note.trim().is_empty() {
        // Partials from this machine's knowledge: `{>intake-build}`.
        let vars = okena_knowledge::prompts::Vars::from([
            ("key", entry.identifier.clone()),
            ("title", entry.title.clone()),
            ("url", entry.url.clone()),
            ("trigger", trigger.name.clone()),
        ]);
        action["note"] = engine.render_text(&trigger.note, &vars).into();
    }
    // Always an agent: with none, the start cut a worktree, opened no
    // session, and the entry waited on nothing.
    action["agent_command"] = engine
        .agent_command(trigger.agent_command.as_deref())
        .into();
    let reply = engine.action(action).await.and_then(|reply| {
        let reply = reply.unwrap_or_default();
        match started_session(&reply) {
            Some(_) => Ok(reply),
            None => Err("the start opened no agent session, so nothing would build".to_string()),
        }
    });
    match reply {
        Ok(reply) => {
            entry.session = started_session(&reply);
            entry.branch = reply["branch"].as_str().unwrap_or_default().to_string();
            entry.status = EntryStatus::Running;
            if let Some(e) = engine
                .state
                .intake
                .iter_mut()
                .find(|e| e.issue_id == entry.issue_id)
            {
                *e = entry.clone();
            }
            engine.save();
            if let (Some(goal), Some(session)) = (trigger.loop_goal, &entry.session) {
                let hint = okena_automations::loops::BranchRef {
                    repo_path: entry.repo.clone(),
                    branch: entry.branch.clone(),
                };
                if let Err(e) = engine
                    .set_loop(config, session, Some(goal.label()), Some(hint))
                    .await
                {
                    log::warn!("[automations] intake: looping {}: {e}", entry.identifier);
                }
            }
            // The claim (label and comment) was written by the start.
            let c = conn.to_string();
            let id = task_id(conn, &entry.issue_id);
            let moved = tokio::task::spawn_blocking(move || {
                let p = okena_tasks::provider_for(&c).ok_or("no task connection")?;
                // Best effort: work has started whatever the ticket says.
                p.set_state(&id, TaskState::InProgress)
                    .map_err(|e| e.to_string())
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()));
            if let Err(e) = moved {
                log::warn!(
                    "[automations] intake: moving {} to in progress: {e}",
                    entry.identifier
                );
            }
            engine.toast(Toast::info(format!(
                "Started {} from its {label} label",
                entry.identifier
            )));
            if config.slack.events.intake_started {
                engine.slack(
                    &config.slack,
                    format!(
                        ":hammer_and_wrench: *{}* picked up on `{}` — {}\n{}",
                        entry.identifier,
                        engine.host(),
                        entry.title,
                        entry.url
                    ),
                );
            }
            Ok(())
        }
        // Claimed on another machine, or lost the claim to one: not a
        // failure, and nothing is written. It comes back once its claim goes.
        Err(e) if okena_core::claims::is_refusal(&e) => {
            entry.status = EntryStatus::Gone;
            entry.reason = e.clone();
            entry.finished_at = Some(now_secs());
            entry.synced = true;
            put(engine, entry);
            engine.save();
            Err(e)
        }
        Err(e) => {
            entry.status = EntryStatus::Failed;
            entry.reason = e.clone();
            entry.finished_at = Some(now_secs());
            fail_start(engine, config, conn, entry).await;
            Err(e)
        }
    }
}

/// A start that failed: label and comment the ticket so nobody waits on it.
async fn fail_start(
    engine: &mut Engine,
    config: &AutomationsConfig,
    conn: &str,
    mut entry: IntakeEntry,
) {
    let comment = intake::start_failed_comment(&config.intake.label_prefix, &entry.reason);
    let failed = config.intake.label(intake::FAILED);
    let c = conn.to_string();
    let id = task_id(conn, &entry.issue_id);
    let _ = tokio::task::spawn_blocking(move || {
        let p = okena_tasks::provider_for(&c)?;
        let _ = p.edit_labels(&id, &[failed], &[]);
        p.add_comment(&id, &comment).ok()
    })
    .await;
    entry.synced = true;
    engine.toast(
        Toast::error(format!("Could not start {}", entry.identifier))
            .with_detail(entry.reason.clone()),
    );
    if config.slack.events.errors {
        engine.slack(
            &config.slack,
            format!(
                ":warning: Could not start *{}* on `{}`: {}",
                entry.identifier,
                engine.host(),
                entry.reason
            ),
        );
    }
    engine.state.intake.retain(|e| e.issue_id != entry.issue_id);
    engine.state.intake.push(entry);
}

/// What an agent session looks like now.
enum Session {
    Missing,
    Closed,
    Done,
    /// Waiting for the user's review: finished once its PR is open.
    Review,
    Open,
}

/// Decide the entries still working.
async fn reconcile(engine: &mut Engine, _config: &AutomationsConfig) {
    let now = now_secs();
    let entries: Vec<IntakeEntry> = engine
        .state
        .intake
        .iter()
        .filter(|e| e.status.is_active())
        .cloned()
        .collect();
    for mut entry in entries {
        if entry.status == EntryStatus::Launching {
            if now - entry.picked_at > LAUNCH_TIMEOUT_SECS {
                entry.status = EntryStatus::Failed;
                entry.reason = "the start never finished".into();
                entry.finished_at = Some(now);
                // Nothing was started; nothing to tell the ticket.
                entry.synced = true;
                put(engine, entry);
            }
            continue;
        }
        let session = {
            let ws = engine.workspace.lock();
            match entry.session.as_deref().and_then(|id| ws.project(id)) {
                None => Session::Missing,
                Some(p) if p.closed_at.is_some() => Session::Closed,
                Some(p) => match p.agent.as_ref().and_then(|a| a.state) {
                    Some(AgentState::Done) => Session::Done,
                    Some(AgentState::ReadyForReview) => Session::Review,
                    _ => Session::Open,
                },
            }
        };
        let (repo, branch) = (entry.repo.clone(), entry.branch.clone());
        let pr = if branch.is_empty() || repo.is_empty() {
            Ok(None)
        } else {
            tokio::task::spawn_blocking(move || gh::pr_for_branch(Path::new(&repo), &branch))
                .await
                .unwrap_or_else(|e| Err(e.to_string()))
        };
        let Ok(pr) = pr else {
            // GitHub unreachable: decide next round.
            continue;
        };
        let state = pr.as_ref().map(|(s, _)| s.as_str());
        let url = pr.as_ref().map(|(_, u)| u.clone());
        // One rule for every claim (`okena_automations::claims::end`); where
        // a claim made by hand is freed, the intake writes `failed`, so its
        // trigger label does not pick the ticket up again at once.
        let look = match session {
            Session::Missing => SessionLook::Missing,
            Session::Closed => SessionLook::Closed,
            Session::Done => SessionLook::Done,
            Session::Review => SessionLook::Review,
            Session::Open => SessionLook::Open,
        };
        let outcome = match okena_automations::claims::end(look, state.zip(url.as_deref())) {
            End::Hold => None,
            End::Done { .. } => Some((EntryStatus::Done, String::new())),
            End::Free { reason } => Some((EntryStatus::Failed, reason)),
        };
        if let Some((status, reason)) = outcome {
            entry.status = status;
            entry.reason = reason;
            entry.pr_url = url;
            entry.finished_at = Some(now);
            entry.synced = false;
            put(engine, entry);
        }
    }
}

/// Write finished outcomes to their tickets.
async fn write_back(engine: &mut Engine, config: &AutomationsConfig, conn: &str) {
    let pending: Vec<IntakeEntry> = engine
        .state
        .intake
        .iter()
        .filter(|e| matches!(e.status, EntryStatus::Done | EntryStatus::Failed) && !e.synced)
        .cloned()
        .collect();
    for mut entry in pending {
        let (add, remove) = intake::outcome_labels(&config.intake, entry.status);
        let comment = intake::outcome_comment(&config.intake.label_prefix, &entry);
        let c = conn.to_string();
        let id = task_id(conn, &entry.issue_id);
        let written = tokio::task::spawn_blocking(move || {
            let p = okena_tasks::provider_for(&c).ok_or("no task connection".to_string())?;
            p.edit_labels(&id, &add, &remove)
                .map_err(|e| e.to_string())?;
            p.add_comment(&id, &comment).map_err(|e| e.to_string())
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        match written {
            Ok(()) => {
                entry.synced = true;
                if config.slack.events.intake_finished {
                    let icon = if entry.status == EntryStatus::Done {
                        ":white_check_mark:"
                    } else {
                        ":x:"
                    };
                    let tail = entry.pr_url.clone().unwrap_or_else(|| entry.reason.clone());
                    engine.slack(
                        &config.slack,
                        format!("{icon} *{}* — {}\n{tail}", entry.identifier, entry.title),
                    );
                }
            }
            Err(e) => {
                entry.sync_failures += 1;
                log::warn!(
                    "[automations] intake: writing the outcome to {}: {e}",
                    entry.identifier
                );
                // A write Linear refuses would fail every round alike.
                if entry.sync_failures >= MAX_SYNC_FAILURES {
                    entry.synced = true;
                }
            }
        }
        put(engine, entry);
    }
}

fn put(engine: &mut Engine, entry: IntakeEntry) {
    match engine
        .state
        .intake
        .iter_mut()
        .find(|e| e.issue_id == entry.issue_id)
    {
        Some(slot) => *slot = entry,
        None => engine.state.intake.push(entry),
    }
}

/// The session a `task_start_work` reply says it started:
/// `agent_session.project_id`.
pub(super) fn started_session(reply: &serde_json::Value) -> Option<String> {
    reply["agent_session"]["project_id"]
        .as_str()
        .map(str::to_string)
}

#[cfg(test)]
mod started_tests {
    #[test]
    fn the_session_is_read_from_the_start_reply() {
        let reply = serde_json::json!({
            "branch": "chore/nan-1-x",
            "agent_session": { "project_id": "s1", "name": "NAN-1", "root": "/w" },
        });
        assert_eq!(super::started_session(&reply).as_deref(), Some("s1"));
        assert_eq!(super::started_session(&serde_json::json!({})), None);
    }
}

