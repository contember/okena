//! Ticket claims on this daemon (`docs/reference/automations.md#ticket-claims`).
//!
//! Every `TaskStartWork` passes through [`start_work`] before it runs: the
//! ticket (and every task the start covers) is claimed on the provider, off
//! the command loop and the workspace lock, and only then is the start sent
//! back into the loop as a `RemoteCommand::ClaimedStart`. A refusal or a lost
//! race answers the caller without starting anything; a start that fails
//! after its claim takes the claim back.
//!
//! A claim from a start that is not an automation's is kept in the ledger
//! (`<profile>/ticket_claims.json`) and followed each minute by [`tick`],
//! which ends it by the rule in `okena_automations::claims::end`. The label
//! intake and project runs end their own claims with their outcome.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use okena_automations::claims::{End, HeldClaim, MAX_RELEASE_FAILURES, SessionLook, end};
use okena_core::api::{ActionRequest, CommandResult};
use okena_core::claims::{Claimant, StartClaim};
use okena_core::harness::AgentState;
use okena_remote_server::bridge::{BridgeMessage, BridgeSender, RemoteCommand};
use okena_tasks::claims::{ClaimRequest, Claimed, Held, Release};
use okena_workspace::persistence::AppSettings;
use okena_workspace::state::Workspace;
use parking_lot::Mutex;
use tokio::sync::oneshot;

const LEDGER_FILE: &str = "ticket_claims.json";

/// The claims this daemon holds for starts it follows itself.
static LEDGER: Mutex<Option<Vec<HeldClaim>>> = Mutex::new(None);

fn ledger_path() -> Option<PathBuf> {
    okena_core::profiles::try_current().map(|p| p.root.join(LEDGER_FILE))
}

fn with_ledger<T>(f: impl FnOnce(&mut Vec<HeldClaim>) -> T) -> T {
    let mut guard = LEDGER.lock();
    let ledger = guard.get_or_insert_with(|| {
        ledger_path()
            .and_then(|p| std::fs::read_to_string(p).ok())
            .and_then(|t| serde_json::from_str(&t).ok())
            .unwrap_or_default()
    });
    let before = ledger.clone();
    let out = f(ledger);
    if *ledger != before
        && let Some(path) = ledger_path()
        && let Err(e) = save(&path, ledger)
    {
        log::warn!("[claims] saving {}: {e}", path.display());
    }
    out
}

fn save(path: &Path, ledger: &[HeldClaim]) -> std::io::Result<()> {
    let tmp = path.with_extension("json.tmp");
    let mut text = serde_json::to_string_pretty(ledger).map_err(std::io::Error::other)?;
    text.push('\n');
    std::fs::write(&tmp, text)?;
    std::fs::rename(&tmp, path)
}

/// The label prefix claims are written with: the intake's, whether or not
/// the intake runs here.
fn prefix(settings: &AppSettings) -> String {
    let p = settings.automations.intake.label_prefix.trim();
    if p.is_empty() { "okena".to_string() } else { p.to_string() }
}

/// What a start claims: its task and every task in `also`, by id or key,
/// each with the branch it was given. A coordinator over picked tasks works
/// none of them itself (each agent it starts claims its own) and claims
/// nothing.
pub fn tasks_to_claim(action: &ActionRequest) -> Vec<(String, String)> {
    let ActionRequest::TaskStartWork {
        task_external_id,
        branch,
        coordinate,
        hand_picked,
        also,
        branches,
        claim,
        ..
    } = action
    else {
        return Vec::new();
    };
    if *coordinate && *hand_picked || *claim == StartClaim::Keep {
        return Vec::new();
    }
    let named = |b: Option<&String>| b.map(|b| b.trim().to_string()).unwrap_or_default();
    std::iter::once((task_external_id.clone(), named(branch.as_ref())))
        .chain(
            also.iter()
                .map(|k| (k.clone(), named(branches.get(k)))),
        )
        .collect()
}

/// Claim a start's tickets, run it, and keep or take back the claims.
pub async fn start_work(
    action: ActionRequest,
    bridge: BridgeSender,
    workspace: Arc<Mutex<Workspace>>,
    settings: Arc<Mutex<AppSettings>>,
) -> CommandResult {
    let ActionRequest::TaskStartWork {
        provider,
        project_ids,
        claim: mode,
        claim_note,
        ..
    } = &action
    else {
        return CommandResult::Err("not a start".into());
    };
    let (provider, mode, note) = (provider.clone(), *mode, claim_note.clone());
    let prefix = prefix(&settings.lock());
    let wanted = tasks_to_claim(&action);

    let claimed = {
        let provider = provider.clone();
        let prefix = prefix.clone();
        tokio::task::spawn_blocking(move || claim_all(&provider, &prefix, mode, note, &wanted))
            .await
            .unwrap_or_else(|e| Err(format!("the claim panicked: {e}")))
    };
    let held = match claimed {
        Ok(held) => held,
        Err(e) => return CommandResult::Err(e),
    };

    let (reply, answer) = oneshot::channel();
    let sent = bridge
        .send(BridgeMessage {
            command: RemoteCommand::ClaimedStart(action.clone()),
            reply: Some(reply),
        })
        .await;
    let result = match sent {
        Ok(()) => answer
            .await
            .unwrap_or_else(|_| CommandResult::Err("no answer from the daemon".into())),
        Err(_) => CommandResult::Err("the daemon is shutting down".into()),
    };

    match result {
        CommandResult::Ok(value) => {
            if !matches!(mode, StartClaim::Automation | StartClaim::Keep) {
                let value = value.clone().unwrap_or_default();
                let repo = project_ids
                    .first()
                    .and_then(|id| workspace.lock().project(id).map(|p| p.path.clone()))
                    .unwrap_or_default();
                let now = jiff::Timestamp::now().as_second();
                let rows: Vec<HeldClaim> = held
                    .iter()
                    .map(|h| HeldClaim {
                        provider: provider.clone(),
                        issue_id: h.issue_id.clone(),
                        key: h.key.clone(),
                        token: h.token.clone(),
                        comment_id: h.comment_id.clone(),
                        added_label: h.added_label,
                        prefix: prefix.clone(),
                        session: working_project(&value, &h.key),
                        repo: repo.clone(),
                        branch: branch_of(&value, &h.key),
                        claimed_at: now,
                        release_failures: 0,
                    })
                    .collect();
                with_ledger(|l| {
                    l.retain(|c| !rows.iter().any(|r| r.issue_id == c.issue_id));
                    l.extend(rows);
                });
            }
            let mut value = value.unwrap_or_default();
            if let Some(o) = value.as_object_mut() {
                let keys: Vec<&str> = held.iter().map(|h| h.key.as_str()).collect();
                o.insert("claimed".into(), keys.into());
            }
            CommandResult::Ok(Some(value))
        }
        other => {
            if !held.is_empty() {
                let _ = tokio::task::spawn_blocking(move || abort_all(&provider, &prefix, &held))
                    .await;
            }
            other
        }
    }
}

/// Claim each of `wanted` in order; on the first refusal take back the ones
/// already claimed.
fn claim_all(
    provider: &str,
    prefix: &str,
    mode: StartClaim,
    note: Option<String>,
    wanted: &[(String, String)],
) -> Result<Vec<Held>, String> {
    let Some(p) = okena_tasks::provider_for(provider) else {
        // The start reports the missing connection itself.
        return Ok(Vec::new());
    };
    let machine = okena_core::claims::machine_name();
    let mut held: Vec<Held> = Vec::new();
    for (task, branch) in wanted {
        let req = ClaimRequest {
            task: task.clone(),
            prefix: prefix.to_string(),
            mode,
            who: Claimant {
                machine: machine.clone(),
                // The session is named after the start's own task.
                session: held.first().map(|h| h.key.clone()).unwrap_or_default(),
                branch: branch.clone(),
            },
            note: note.clone(),
        };
        match okena_tasks::claims::claim(&*p, &req) {
            Ok(Claimed::Held(h)) => held.push(h),
            Ok(Claimed::Unsupported(why)) => {
                log::info!("[claims] {task} starts unclaimed: {why}");
            }
            Err(e) => {
                for h in &held {
                    if let Err(e) = okena_tasks::claims::release(&*p, h, prefix, &Release::Abort) {
                        log::warn!("[claims] taking back {}: {e}", h.key);
                    }
                }
                return Err(e);
            }
        }
    }
    Ok(held)
}

fn abort_all(provider: &str, prefix: &str, held: &[Held]) {
    let Some(p) = okena_tasks::provider_for(provider) else {
        return;
    };
    for h in held {
        if let Err(e) = okena_tasks::claims::release(&*p, h, prefix, &Release::Abort) {
            log::warn!("[claims] taking back {} after a failed start: {e}", h.key);
        }
    }
}

/// The project doing the work on `key`: the agent session, else (no agent)
/// the worktree cut for it.
fn working_project(reply: &serde_json::Value, key: &str) -> Option<String> {
    if let Some(id) = reply["agent_session"]["project_id"].as_str() {
        return Some(id.to_string());
    }
    reply["created"]
        .as_array()
        .into_iter()
        .flatten()
        .chain(reply["reused"].as_array().into_iter().flatten())
        .find(|c| c["task"].as_str() == Some(key))
        .and_then(|c| c["project_id"].as_str())
        .map(str::to_string)
}

fn branch_of(reply: &serde_json::Value, key: &str) -> String {
    reply["branches"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|b| b["task"].as_str() == Some(key))
        .and_then(|b| b["branch"].as_str())
        .or_else(|| reply["branch"].as_str())
        .unwrap_or_default()
        .to_string()
}

fn look(ws: &Workspace, session: Option<&str>) -> SessionLook {
    match session.and_then(|id| ws.project(id)) {
        None => SessionLook::Missing,
        Some(p) if p.closed_at.is_some() => SessionLook::Closed,
        Some(p) => match p.agent.as_ref().and_then(|a| a.state) {
            Some(AgentState::Done) => SessionLook::Done,
            Some(AgentState::ReadyForReview) => SessionLook::Review,
            _ => SessionLook::Open,
        },
    }
}

/// Follow every claim in the ledger to its end. Runs each minute, whether
/// or not automations are enabled.
pub async fn tick(workspace: &Arc<Mutex<Workspace>>) {
    let held = with_ledger(|l| l.clone());
    for claim in held {
        let session = look(&workspace.lock(), claim.session.as_deref());
        let (repo, branch) = (claim.repo.clone(), claim.branch.clone());
        let pr = if repo.is_empty() || branch.is_empty() {
            Ok(None)
        } else {
            tokio::task::spawn_blocking(move || {
                crate::automations::gh::pr_for_branch(Path::new(&repo), &branch)
            })
            .await
            .unwrap_or_else(|e| Err(e.to_string()))
        };
        let Ok(pr) = pr else {
            // GitHub unreachable: decide next minute.
            continue;
        };
        let how = match end(session, pr.as_ref().map(|(s, u)| (s.as_str(), u.as_str()))) {
            End::Hold => continue,
            End::Done { pr_url } => Release::Done { pr_url },
            End::Free { reason } => {
                log::info!("[claims] releasing {}: {reason}", claim.key);
                Release::Free
            }
        };
        let c = claim.clone();
        let released = tokio::task::spawn_blocking(move || {
            let p = okena_tasks::provider_for(&c.provider)
                .ok_or_else(|| format!("no task connection `{}`", c.provider))?;
            okena_tasks::claims::release(&*p, &held_of(&c), &c.prefix, &how)
        })
        .await
        .unwrap_or_else(|e| Err(e.to_string()));
        with_ledger(|l| match released {
            Ok(()) => l.retain(|c| c.token != claim.token),
            Err(e) => {
                log::warn!("[claims] releasing {}: {e}", claim.key);
                if let Some(c) = l.iter_mut().find(|c| c.token == claim.token) {
                    c.release_failures += 1;
                }
                // A release the provider refuses would fail every minute.
                l.retain(|c| c.release_failures < MAX_RELEASE_FAILURES);
            }
        });
    }
}

fn held_of(c: &HeldClaim) -> Held {
    Held {
        issue_id: c.issue_id.clone(),
        key: c.key.clone(),
        token: c.token.clone(),
        comment_id: c.comment_id.clone(),
        added_label: c.added_label,
    }
}

/// The session `session` moved to another machine, which claims its tickets
/// there: drop its claims here and take back only their comments.
pub async fn hand_over(session: &str) {
    let leaving: Vec<HeldClaim> = with_ledger(|l| {
        let (gone, kept): (Vec<_>, Vec<_>) = l
            .drain(..)
            .partition(|c| c.session.as_deref() == Some(session));
        *l = kept;
        gone
    });
    if leaving.is_empty() {
        return;
    }
    let _ = tokio::task::spawn_blocking(move || {
        for c in leaving {
            let Some(p) = okena_tasks::provider_for(&c.provider) else {
                continue;
            };
            if let Err(e) =
                okena_tasks::claims::release(&*p, &held_of(&c), &c.prefix, &Release::Handover)
            {
                log::warn!("[claims] handing over {}: {e}", c.key);
            }
        }
    })
    .await;
}

/// A session that arrived from another machine: claim its tickets here
/// over the sender's claim, and follow them as any other.
pub async fn arrive(
    tasks: Vec<okena_core::tasks::TaskRef>,
    session: String,
    session_name: String,
    repo: String,
    branch: String,
) {
    if tasks.is_empty() {
        return;
    }
    let rows = tokio::task::spawn_blocking(move || {
        let settings = okena_workspace::settings::load_settings();
        let prefix = prefix(&settings);
        let fallback = crate::automations::intake_connection(&settings.automations);
        let machine = okena_core::claims::machine_name();
        let mut rows = Vec::new();
        for t in tasks {
            let (provider, p) = match okena_tasks::provider_for(&t.id.provider) {
                Some(p) => (t.id.provider.clone(), p),
                None => match okena_tasks::provider_for(&fallback) {
                    Some(p) => (fallback.clone(), p),
                    None => continue,
                },
            };
            let req = ClaimRequest {
                task: t.id.external_id.clone(),
                prefix: prefix.clone(),
                mode: StartClaim::Override,
                who: Claimant {
                    machine: machine.clone(),
                    session: session_name.clone(),
                    branch: branch.clone(),
                },
                note: Some("Moved here from another machine.".into()),
            };
            match okena_tasks::claims::claim(&*p, &req) {
                Ok(Claimed::Held(h)) => rows.push(HeldClaim {
                    provider,
                    issue_id: h.issue_id,
                    key: h.key,
                    token: h.token,
                    comment_id: h.comment_id,
                    added_label: h.added_label,
                    prefix: prefix.clone(),
                    session: Some(session.clone()),
                    repo: repo.clone(),
                    branch: branch.clone(),
                    claimed_at: jiff::Timestamp::now().as_second(),
                    release_failures: 0,
                }),
                Ok(Claimed::Unsupported(why)) => {
                    log::info!("[claims] {} arrives unclaimed: {why}", t.display_key)
                }
                Err(e) => log::warn!("[claims] claiming {} on arrival: {e}", t.display_key),
            }
        }
        rows
    })
    .await
    .unwrap_or_default();
    with_ledger(|l| {
        l.retain(|c| !rows.iter().any(|r| r.issue_id == c.issue_id));
        l.extend(rows);
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    fn start(also: &[&str], coordinate: bool, hand_picked: bool) -> ActionRequest {
        serde_json::from_value(serde_json::json!({
            "action": "task_start_work", "provider": "linear",
            "task_external_id": "ENG-1", "project_ids": ["p1"],
            "also": also, "coordinate": coordinate, "hand_picked": hand_picked,
            "branches": { "ENG-2": "feat/eng-2-renamed" },
        }))
        .unwrap()
    }

    #[test]
    fn a_start_claims_its_task_and_every_task_it_covers() {
        assert_eq!(
            tasks_to_claim(&start(&["ENG-2"], false, false)),
            [
                ("ENG-1".to_string(), String::new()),
                ("ENG-2".to_string(), "feat/eng-2-renamed".to_string())
            ]
        );
        // A coordinator of a parent's sub-tasks works on the parent.
        assert_eq!(tasks_to_claim(&start(&[], true, false)).len(), 1);
        // A coordinator over picked tasks works on none of them itself.
        assert!(tasks_to_claim(&start(&["ENG-2"], true, true)).is_empty());
    }

    #[test]
    fn the_working_project_and_branch_are_read_from_the_reply() {
        let reply = serde_json::json!({
            "branch": "feat/eng-1-x",
            "branches": [
                { "task": "ENG-1", "branch": "feat/eng-1-x" },
                { "task": "ENG-2", "branch": "feat/eng-2-y" },
            ],
            "created": [ { "task": "ENG-2", "project_id": "w2" } ],
            "agent_session": null,
        });
        assert_eq!(working_project(&reply, "ENG-2").as_deref(), Some("w2"));
        assert_eq!(working_project(&reply, "ENG-9"), None);
        assert_eq!(branch_of(&reply, "ENG-2"), "feat/eng-2-y");
        let with_agent = serde_json::json!({ "agent_session": { "project_id": "s1" } });
        assert_eq!(working_project(&with_agent, "ENG-1").as_deref(), Some("s1"));
    }
}
