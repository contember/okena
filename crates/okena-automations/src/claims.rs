//! Following a ticket claim to its end (`okena_core::claims`).
//!
//! Every start of work claims its ticket. The label intake and project runs
//! end their own claims with their outcome (`<prefix>:done` / `:failed`). A
//! claim any other start made (Tasks pane, launcher, an agent's
//! `okena_start_work`) is kept in the daemon's claim ledger and ended here,
//! by the same reading of session and PR the intake uses:
//!
//! - the PR merged, the agent reported `done`, or the session closed or went
//!   away (or waits for review) with its PR open: **done**;
//! - the session closed or went away with no PR, or its PR closed unmerged:
//!   **free** — the label and the claim comment are taken off, so the ticket
//!   can be picked up again. (The intake writes `failed` there instead, so
//!   its trigger label does not pick it up again at once.)
//! - otherwise the claim holds.

use serde::{Deserialize, Serialize};

/// A claim this machine holds for a start that is not an automation's.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct HeldClaim {
    /// The task connection it was claimed through.
    pub provider: String,
    pub issue_id: String,
    pub key: String,
    pub token: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_id: Option<String>,
    #[serde(default)]
    pub added_label: bool,
    /// The label prefix it was claimed with.
    pub prefix: String,
    /// The session (or, with no agent, the worktree) doing the work.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// Where its PR is looked up: the repository's main checkout.
    #[serde(default)]
    pub repo: String,
    #[serde(default)]
    pub branch: String,
    /// Unix seconds.
    pub claimed_at: i64,
    /// Releases tried and refused by the provider.
    #[serde(default)]
    pub release_failures: u32,
}

/// Releases tried before a claim is dropped from the ledger anyway.
pub const MAX_RELEASE_FAILURES: u32 = 5;

/// What the claim's session looks like now.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionLook {
    /// Deleted.
    Missing,
    Closed,
    /// Its agent reported `done`.
    Done,
    /// Its agent waits for the user's review.
    Review,
    Open,
}

/// How a claim stands.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum End {
    Hold,
    Done { pr_url: Option<String> },
    Free { reason: String },
}

/// The claim's end, from its session and its branch's PR (`state` as
/// GitHub writes it: `OPEN`, `MERGED`, `CLOSED`).
pub fn end(session: SessionLook, pr: Option<(&str, &str)>) -> End {
    let url = pr.map(|(_, u)| u.to_string());
    let state = pr.map(|(s, _)| s);
    match (session, state) {
        (_, Some("MERGED")) => End::Done { pr_url: url },
        (SessionLook::Done | SessionLook::Closed | SessionLook::Missing, Some("CLOSED")) => {
            End::Free {
                reason: "its PR was closed without merging".into(),
            }
        }
        (SessionLook::Done, _) => End::Done { pr_url: url },
        (SessionLook::Closed | SessionLook::Missing | SessionLook::Review, Some("OPEN")) => {
            End::Done { pr_url: url }
        }
        (SessionLook::Closed, _) => End::Free {
            reason: "the session was closed without a PR".into(),
        },
        (SessionLook::Missing, _) => End::Free {
            reason: "the session was deleted without a PR".into(),
        },
        (SessionLook::Open | SessionLook::Review, _) => End::Hold,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const PR: &str = "https://github.com/acme/app/pull/7";

    #[test]
    fn a_merged_pr_is_done_whatever_the_session() {
        for s in [
            SessionLook::Open,
            SessionLook::Closed,
            SessionLook::Missing,
            SessionLook::Review,
        ] {
            assert_eq!(
                end(s, Some(("MERGED", PR))),
                End::Done {
                    pr_url: Some(PR.into())
                }
            );
        }
    }

    #[test]
    fn a_session_that_ends_with_its_pr_open_is_done() {
        for s in [SessionLook::Closed, SessionLook::Missing, SessionLook::Review] {
            assert!(matches!(end(s, Some(("OPEN", PR))), End::Done { .. }));
        }
        assert_eq!(end(SessionLook::Done, None), End::Done { pr_url: None });
    }

    #[test]
    fn a_session_that_ends_with_nothing_to_show_frees_the_ticket() {
        assert!(matches!(end(SessionLook::Closed, None), End::Free { .. }));
        assert!(matches!(end(SessionLook::Missing, None), End::Free { .. }));
        assert!(matches!(
            end(SessionLook::Done, Some(("CLOSED", PR))),
            End::Free { .. }
        ));
    }

    #[test]
    fn work_in_progress_holds() {
        assert_eq!(end(SessionLook::Open, None), End::Hold);
        assert_eq!(end(SessionLook::Open, Some(("OPEN", PR))), End::Hold);
        assert_eq!(end(SessionLook::Review, None), End::Hold);
        // A closed PR while the agent still works: it may open another.
        assert_eq!(end(SessionLook::Open, Some(("CLOSED", PR))), End::Hold);
    }
}
