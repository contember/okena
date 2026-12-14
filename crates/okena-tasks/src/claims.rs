//! Claiming a ticket before work starts on it, and letting it go after.
//!
//! The provider calls around [`okena_core::claims`], over any
//! [`TaskProvider`]: read the ticket, refuse it when it is claimed, write the
//! claim (label and comment), read the comments again to settle a race, and
//! later release it. Blocking: callers are on a worker thread.
//!
//! A provider that cannot carry a claim (no labels or no comments) starts
//! work unclaimed: [`Claimed::Unsupported`] says why.

use okena_core::claims::{self, Claimant, StartClaim};
use okena_core::tasks::{TaskComment, TaskId};

use crate::provider::{TaskError, TaskProvider};

/// What [`claim`] needs.
#[derive(Clone, Debug)]
pub struct ClaimRequest {
    /// The ticket's provider id or key.
    pub task: String,
    /// The label prefix (`automations.intake.label_prefix`).
    pub prefix: String,
    pub mode: StartClaim,
    /// This machine and the session; an empty session is named after the
    /// ticket's key, as the session the start makes is, and an empty branch
    /// is the provider's branch name for the ticket.
    pub who: Claimant,
    pub note: Option<String>,
}

/// A claim written on a ticket.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Held {
    /// The ticket's provider id.
    pub issue_id: String,
    pub key: String,
    pub token: String,
    /// The claim comment, when it was written and found again.
    pub comment_id: Option<String>,
    /// Whether this claim put the label on (it was not there before).
    pub added_label: bool,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Claimed {
    Held(Held),
    /// Started without a claim: the provider or the ticket's team cannot
    /// carry one. The reason, for the log.
    Unsupported(String),
}

/// How a claim ends.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Release {
    /// The work is done: `<prefix>:done` replaces the claim, and a comment
    /// says so with the PR.
    Done { pr_url: Option<String> },
    /// The session ended without work to show: the claim is taken back
    /// (label and comment), so the ticket can be picked up again.
    Free,
    /// The start never finished: take back what this claim wrote.
    Abort,
    /// The session moved to another machine, which claims it there: only
    /// this machine's comment goes.
    Handover,
}

fn describe(e: TaskError) -> String {
    e.to_string()
}

fn unsupported(e: &TaskError) -> bool {
    matches!(e, TaskError::Unsupported { .. })
}

/// Claim `req.task` for this machine, or say why not.
///
/// `Err` is a refusal (it begins with [`claims::REFUSED`]) or a failure to
/// read the ticket; either way nothing is left on it.
pub fn claim(p: &dyn TaskProvider, req: &ClaimRequest) -> Result<Claimed, String> {
    let id = TaskId::new(p.id(), req.task.clone());
    let task = match p.get_task(&id) {
        Ok(task) => task,
        // Nothing to read the claim from; the start reads the task its own way.
        Err(e) if unsupported(&e) => return Ok(Claimed::Unsupported(e.to_string())),
        Err(e) => return Err(describe(e)),
    };
    let id = TaskId::new(p.id(), task.id.external_id.clone());
    let key = task.display_key.clone();
    let claimed = claims::is_claimed(&task.labels, &req.prefix);

    let before = match p.list_comments(&id) {
        Ok(c) => c,
        Err(e) if unsupported(&e) => {
            return Ok(Claimed::Unsupported(e.to_string()));
        }
        Err(e) => {
            // A refusal then names no holder, and a race is told by the
            // comments read after writing alone.
            log::warn!("[claims] reading {key}'s comments: {e}");
            Vec::new()
        }
    };
    if !claims::may_start(req.mode, claimed) {
        return Err(claims::refusal(&key, &claims::holder(&before)));
    }

    let running = claims::running_label(&req.prefix);
    if !claimed && let Err(e) = p.edit_labels(&id, std::slice::from_ref(&running), &[]) {
        // No such label in the team, or no labels at all: nothing others
        // would respect, so no claim.
        return Ok(Claimed::Unsupported(format!("could not add `{running}`: {e}")));
    }

    let mut who = req.who.clone();
    if who.session.is_empty() {
        who.session = key.clone();
    }
    if who.branch.is_empty() {
        who.branch = p.branch_name(&task);
    }
    let token = claims::new_token();
    let body = claims::claim_comment(&who, &token, req.note.as_deref());
    if let Err(e) = p.add_comment(&id, &body) {
        // The label alone is the lock; the comment only says whose it is.
        log::warn!("[claims] commenting the claim on {key}: {e}");
    }

    let before_ids: Vec<String> = before.iter().map(|c| c.id.clone()).collect();
    let after: Vec<TaskComment> = p.list_comments(&id).unwrap_or_default();
    let comment_id = claims::comment_with(&after, &token);
    if let Some(winner) = claims::lost_race(&before_ids, &after, &token) {
        // The winner holds the label too: only this claim's comment goes.
        if let Some(c) = &comment_id
            && let Err(e) = p.delete_comment(c)
        {
            log::warn!("[claims] taking back the claim on {key}: {e}");
        }
        return Err(claims::refusal_race(&key, &winner));
    }
    Ok(Claimed::Held(Held {
        issue_id: task.id.external_id,
        key,
        token,
        comment_id,
        added_label: !claimed,
    }))
}

/// End a claim this machine holds.
pub fn release(
    p: &dyn TaskProvider,
    held: &Held,
    prefix: &str,
    how: &Release,
) -> Result<(), String> {
    let id = TaskId::new(p.id(), held.issue_id.clone());
    let running = claims::running_label(prefix);
    // The comment by its token, when its id was not known.
    let comment = || {
        held.comment_id.clone().or_else(|| {
            p.list_comments(&id)
                .ok()
                .and_then(|c| claims::comment_with(&c, &held.token))
        })
    };
    let delete = |comment: Option<String>| {
        if let Some(c) = comment
            && let Err(e) = p.delete_comment(&c)
            && !unsupported(&e)
        {
            log::warn!("[claims] deleting the claim comment on {}: {e}", held.key);
        }
    };
    match how {
        Release::Done { pr_url } => {
            let done = format!("{}:done", prefix.trim());
            p.edit_labels(&id, &[done], &[running]).map_err(describe)?;
            let text = match pr_url {
                Some(url) => format!("✅ Done: {url}"),
                None => "✅ Done.".to_string(),
            };
            p.add_comment(&id, &text).map_err(describe)
        }
        Release::Free => {
            p.edit_labels(&id, &[], &[running]).map_err(describe)?;
            delete(comment());
            Ok(())
        }
        Release::Abort => {
            if held.added_label {
                p.edit_labels(&id, &[], &[running]).map_err(describe)?;
            }
            delete(comment());
            Ok(())
        }
        Release::Handover => {
            delete(comment());
            Ok(())
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::provider::AuthStatus;
    use okena_core::tasks::{Task, TaskKind, TaskState};
    use std::sync::Mutex;

    /// A ticket in memory: its labels and comments, and every call made.
    #[derive(Default)]
    struct Fake {
        labels: Mutex<Vec<String>>,
        comments: Mutex<Vec<TaskComment>>,
        /// Written by "another machine" right after this one comments.
        rival: Mutex<Option<TaskComment>>,
        no_labels: bool,
        clock: Mutex<u32>,
    }

    impl Fake {
        fn at(&self) -> String {
            let mut c = self.clock.lock().unwrap();
            *c += 1;
            format!("2026-01-05T10:00:{:02}.000Z", *c)
        }
    }

    impl TaskProvider for Fake {
        fn id(&self) -> &'static str {
            "linear"
        }
        fn display_name(&self) -> &'static str {
            "Fake"
        }
        fn auth_status(&self) -> AuthStatus {
            AuthStatus::Connected {
                account: Some("alice".into()),
            }
        }
        fn list_assigned(&self) -> Result<Vec<Task>, TaskError> {
            Ok(Vec::new())
        }
        fn set_state(&self, _: &TaskId, _: TaskState) -> Result<(), TaskError> {
            Ok(())
        }
        fn get_task(&self, _: &TaskId) -> Result<Task, TaskError> {
            Ok(Task {
                id: TaskId::new("linear", "uuid-1"),
                display_key: "ENG-123".into(),
                title: "Export".into(),
                description: None,
                state: TaskState::Todo,
                state_name: String::new(),
                url: String::new(),
                branch_name: String::new(),
                updated_at: String::new(),
                kind: TaskKind::default(),
                parent_id: None,
                parent_key: None,
                labels: self.labels.lock().unwrap().clone(),
                groups: Vec::new(),
            })
        }
        fn list_comments(&self, _: &TaskId) -> Result<Vec<TaskComment>, TaskError> {
            Ok(self.comments.lock().unwrap().clone())
        }
        fn delete_comment(&self, id: &str) -> Result<(), TaskError> {
            self.comments.lock().unwrap().retain(|c| c.id != id);
            Ok(())
        }
        fn add_comment(&self, _: &TaskId, body: &str) -> Result<(), TaskError> {
            // A rival that read the ticket at the same moment writes first.
            if let Some(r) = self.rival.lock().unwrap().take() {
                self.comments.lock().unwrap().push(r);
            }
            let at = self.at();
            let mut comments = self.comments.lock().unwrap();
            let id = format!("c{}", comments.len() + 1);
            comments.push(TaskComment {
                id,
                body: body.into(),
                created_at: at,
            });
            Ok(())
        }
        fn edit_labels(&self, _: &TaskId, add: &[String], remove: &[String]) -> Result<(), TaskError> {
            if self.no_labels && !add.is_empty() {
                return Err(TaskError::Protocol {
                    provider: "linear",
                    message: "no such label".into(),
                });
            }
            let mut labels = self.labels.lock().unwrap();
            labels.retain(|l| !remove.contains(l));
            for a in add {
                if !labels.contains(a) {
                    labels.push(a.clone());
                }
            }
            Ok(())
        }
    }

    fn request(mode: StartClaim) -> ClaimRequest {
        ClaimRequest {
            task: "ENG-123".into(),
            prefix: "okena".into(),
            mode,
            who: Claimant {
                machine: "laptop".into(),
                session: String::new(),
                branch: "feat/eng-123-export".into(),
            },
            note: None,
        }
    }

    fn held(c: Result<Claimed, String>) -> Held {
        match c {
            Ok(Claimed::Held(h)) => h,
            other => panic!("expected a claim, got {other:?}"),
        }
    }

    #[test]
    fn a_free_ticket_is_claimed_with_label_and_comment() {
        let p = Fake::default();
        let h = held(claim(&p, &request(StartClaim::Check)));
        assert_eq!(h.key, "ENG-123");
        assert!(h.added_label);
        assert_eq!(*p.labels.lock().unwrap(), ["okena:running"]);
        let comments = p.comments.lock().unwrap().clone();
        assert_eq!(comments.len(), 1);
        assert!(comments[0].body.contains("on `laptop` (session `ENG-123`"));
        assert_eq!(h.comment_id.as_deref(), Some("c1"));
    }

    #[test]
    fn a_claimed_ticket_is_refused_naming_its_holder() {
        let p = Fake::default();
        p.labels.lock().unwrap().push("okena:running".into());
        p.comments.lock().unwrap().push(TaskComment {
            id: "x".into(),
            body: "🛠 okena picked this up on `devbox` (`okena:build`)".into(),
            created_at: "2026-01-01T00:00:00.000Z".into(),
        });
        for mode in [StartClaim::Check, StartClaim::Automation] {
            let e = claim(&p, &request(mode)).unwrap_err();
            assert!(claims::is_refusal(&e), "{e}");
            assert!(e.contains("on `devbox`"), "{e}");
        }
        // Nothing written.
        assert_eq!(p.comments.lock().unwrap().len(), 1);
    }

    #[test]
    fn start_anyway_claims_over_a_stale_claim_and_keeps_the_label_on_abort() {
        let p = Fake::default();
        p.labels.lock().unwrap().push("okena:running".into());
        p.comments.lock().unwrap().push(TaskComment {
            id: "old".into(),
            body: claims::claim_comment(
                &Claimant {
                    machine: "devbox".into(),
                    session: "ENG-123".into(),
                    branch: String::new(),
                },
                "oldtoken",
                None,
            ),
            created_at: "2026-01-01T00:00:00.000Z".into(),
        });
        // The old claim was read before: it is no race.
        let h = held(claim(&p, &request(StartClaim::Override)));
        assert!(!h.added_label);
        release(&p, &h, "okena", &Release::Abort).unwrap();
        // The label was there before this claim, so it stays.
        assert_eq!(*p.labels.lock().unwrap(), ["okena:running"]);
        let ids: Vec<String> = p.comments.lock().unwrap().iter().map(|c| c.id.clone()).collect();
        assert_eq!(ids, ["old"]);
    }

    #[test]
    fn losing_a_race_backs_off_and_names_the_winner() {
        let p = Fake::default();
        *p.rival.lock().unwrap() = Some(TaskComment {
            id: "rival".into(),
            body: claims::claim_comment(
                &Claimant {
                    machine: "devbox".into(),
                    session: "ENG-123".into(),
                    branch: String::new(),
                },
                "000000",
                None,
            ),
            created_at: "2026-01-05T09:59:59.000Z".into(),
        });
        let e = claim(&p, &request(StartClaim::Automation)).unwrap_err();
        assert!(claims::is_refusal(&e) && e.contains("`devbox`"), "{e}");
        // Our comment is gone; the winner's and the label stay.
        let ids: Vec<String> = p.comments.lock().unwrap().iter().map(|c| c.id.clone()).collect();
        assert_eq!(ids, ["rival"]);
        assert_eq!(*p.labels.lock().unwrap(), ["okena:running"]);
    }

    #[test]
    fn a_team_without_the_label_starts_unclaimed() {
        let p = Fake {
            no_labels: true,
            ..Fake::default()
        };
        assert!(matches!(
            claim(&p, &request(StartClaim::Check)),
            Ok(Claimed::Unsupported(_))
        ));
        assert!(p.comments.lock().unwrap().is_empty());
    }

    #[test]
    fn releases() {
        // Free: label and comment go.
        let p = Fake::default();
        let h = held(claim(&p, &request(StartClaim::Check)));
        release(&p, &h, "okena", &Release::Free).unwrap();
        assert!(p.labels.lock().unwrap().is_empty());
        assert!(p.comments.lock().unwrap().is_empty());

        // Done: done replaces running; a comment with the PR.
        let p = Fake::default();
        let h = held(claim(&p, &request(StartClaim::Check)));
        release(
            &p,
            &h,
            "okena",
            &Release::Done {
                pr_url: Some("https://github.com/acme/app/pull/7".into()),
            },
        )
        .unwrap();
        assert_eq!(*p.labels.lock().unwrap(), ["okena:done"]);
        assert!(
            p.comments
                .lock()
                .unwrap()
                .iter()
                .any(|c| c.body == "✅ Done: https://github.com/acme/app/pull/7")
        );

        // Handover: only the comment goes; the label is the new machine's.
        let p = Fake::default();
        let mut h = held(claim(&p, &request(StartClaim::Check)));
        h.comment_id = None; // found again by its token
        release(&p, &h, "okena", &Release::Handover).unwrap();
        assert_eq!(*p.labels.lock().unwrap(), ["okena:running"]);
        assert!(p.comments.lock().unwrap().is_empty());
    }
}
