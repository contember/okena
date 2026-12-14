//! Ticket claims: the lock that keeps two machines from working one ticket.
//!
//! The ticket in the tracker is the only state every okena shares (a laptop
//! and a devbox do not see each other's sessions), so a start of work claims
//! it there: the `<prefix>:running` label, which every okena's label intake
//! already skips, and a comment naming the machine and the session. Every
//! start reads the ticket first and leaves a claimed one alone, unless a
//! person says to start anyway.
//!
//! Two machines that read the ticket in the same moment both see it free and
//! both claim it. Each then reads the comments again: the claim written first
//! wins, and the other backs off before its agent starts ([`lost_race`]).
//!
//! This module is the pure part: the comment's wording and how it is read
//! back, who holds a ticket, and whether a start may go ahead. The provider
//! calls are `okena_tasks::claims`; following a claim to its end is
//! `okena_automations::claims`. See `docs/reference/automations.md#ticket-claims`.

use serde::{Deserialize, Serialize};

use crate::tasks::TaskComment;

/// The label a claim writes, after the prefix: `okena:running`.
pub const RUNNING: &str = "running";

/// Every refusal to start a claimed ticket begins with this, so a caller can
/// tell it from any other failure to start ([`is_refusal`]).
pub const REFUSED: &str = "claimed elsewhere: ";

/// Marks a claim comment and carries its token.
const MARKER: &str = "okena-claim:";

/// How a start treats the ticket's claim.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum StartClaim {
    /// Refuse a claimed ticket, else claim it. What a person's start and an
    /// agent's `okena_start_work` do.
    #[default]
    Check,
    /// A person chose "Start anyway" over a claim they know is stale: claim
    /// it whoever holds it.
    Override,
    /// An automation (the label intake, a project run) starts it: refuse a
    /// claimed ticket, never override, and leave the release to the
    /// automation, which writes its own outcome.
    Automation,
    /// The ticket is already the caller's own (a project run's QA agent on
    /// the run's Verify ticket): neither check nor claim it.
    Keep,
}

impl StartClaim {
    pub fn is_check(&self) -> bool {
        *self == StartClaim::Check
    }
}

/// Who claims a ticket: this machine, the session doing the work, its branch.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Claimant {
    pub machine: String,
    /// The session's name (its task's key).
    pub session: String,
    pub branch: String,
}

/// A claim comment read back.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ParsedClaim {
    pub machine: Option<String>,
    pub session: Option<String>,
    pub branch: Option<String>,
    /// Only okena's own claim comments carry one; an older okena's pickup
    /// comment names its machine only.
    pub token: Option<String>,
}

/// Who holds a claimed ticket, as far as its comments say.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Holder {
    pub machine: Option<String>,
    pub session: Option<String>,
}

/// The label a claim writes: `<prefix>:running`.
pub fn running_label(prefix: &str) -> String {
    format!("{}:{RUNNING}", prefix.trim())
}

/// Whether `labels` carry the claim label.
pub fn is_claimed(labels: &[String], prefix: &str) -> bool {
    let wanted = running_label(prefix);
    labels.iter().any(|l| l.eq_ignore_ascii_case(&wanted))
}

/// A fresh claim token: ten hex digits, telling this claim's comment from
/// every other one.
pub fn new_token() -> String {
    let mut bytes = [0u8; 5];
    if getrandom::getrandom(&mut bytes).is_err() {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        bytes.copy_from_slice(&nanos.to_le_bytes()[..5]);
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// This machine's short name, as claims name it: `devbox`, not
/// `devbox.example.internal`.
pub fn machine_name() -> String {
    let full = crate::handover::machine_name();
    full.split('.').next().unwrap_or(&full).to_string()
}

/// The comment a claim writes.
pub fn claim_comment(who: &Claimant, token: &str, note: Option<&str>) -> String {
    let branch = if who.branch.is_empty() {
        String::new()
    } else {
        format!(", branch `{}`", who.branch)
    };
    let mut text = format!(
        "🛠 okena is working on this on `{}` (session `{}`{branch}).",
        who.machine, who.session
    );
    if let Some(note) = note.map(str::trim).filter(|n| !n.is_empty()) {
        text.push('\n');
        text.push_str(note);
    }
    text.push_str(&format!("\n\n`{MARKER}{token}`"));
    text
}

/// The text between `` before` `` and the next backtick.
fn quoted_after(body: &str, before: &str) -> Option<String> {
    let start = body.find(before)? + before.len();
    let rest = &body[start..];
    let rest = rest.strip_prefix('`')?;
    let end = rest.find('`')?;
    Some(rest[..end].to_string()).filter(|s| !s.is_empty())
}

/// Read a claim comment: okena's own, or the pickup comment an older okena's
/// intake or project run wrote. `None` for any other comment.
pub fn parse_claim(body: &str) -> Option<ParsedClaim> {
    if let Some(at) = body.find(MARKER) {
        let token: String = body[at + MARKER.len()..]
            .chars()
            .take_while(|c| c.is_ascii_alphanumeric())
            .collect();
        return Some(ParsedClaim {
            machine: quoted_after(body, "working on this on "),
            session: quoted_after(body, "(session "),
            branch: quoted_after(body, ", branch "),
            token: Some(token).filter(|t| !t.is_empty()),
        });
    }
    // An older okena: "okena picked this up on `devbox` (`okena:build`) …"
    // and "okena project run on `devbox` started this, branch `…`."
    let machine = quoted_after(body, "okena picked this up on ")
        .or_else(|| quoted_after(body, "okena project run on "))?;
    Some(ParsedClaim {
        machine: Some(machine),
        session: None,
        branch: quoted_after(body, "branch "),
        token: None,
    })
}

/// Who holds the ticket: the newest claim comment's machine and session.
/// Empty when no comment says (a person put the label on by hand).
pub fn holder(comments: &[TaskComment]) -> Holder {
    comments
        .iter()
        .filter_map(|c| parse_claim(&c.body).map(|p| (c, p)))
        .max_by(|(a, _), (b, _)| a.created_at.cmp(&b.created_at))
        .map(|(_, p)| Holder {
            machine: p.machine,
            session: p.session,
        })
        .unwrap_or_default()
}

/// The refusal for a claimed ticket, beginning with [`REFUSED`].
pub fn refusal(key: &str, holder: &Holder) -> String {
    let place = match (&holder.machine, &holder.session) {
        (Some(m), Some(s)) => format!("on `{m}` by session `{s}`"),
        (Some(m), None) => format!("on `{m}`"),
        (None, Some(s)) => format!("by session `{s}`"),
        (None, None) => "elsewhere (it carries the running label)".to_string(),
    };
    format!("{REFUSED}{key} is being worked on {place}")
}

/// The refusal for a ticket a session on this machine already works on.
pub fn refusal_local(key: &str, session: &str) -> String {
    format!("{REFUSED}{key} is being worked on here, by session `{session}`")
}

/// The refusal after losing a race to another machine's claim.
pub fn refusal_race(key: &str, winner: &ParsedClaim) -> String {
    refusal(
        key,
        &Holder {
            machine: winner.machine.clone(),
            session: winner.session.clone(),
        },
    )
}

/// Whether an error from a start is a claim refusal.
pub fn is_refusal(error: &str) -> bool {
    error.starts_with(REFUSED) || error.contains(&format!(": {REFUSED}"))
}

/// Whether a start in `mode` may go ahead on a ticket that `claimed` or not.
pub fn may_start(mode: StartClaim, claimed: bool) -> bool {
    !claimed || mode == StartClaim::Override
}

/// After writing the claim `token`: the claim that beat it, if any.
///
/// Only claims written since this start read the ticket count (`before`
/// holds the ids of the comments it read then): an old claim was either
/// released, or overridden on purpose. Of the rest, the earliest wins; two
/// written in the same instant are told apart by token.
pub fn lost_race(before: &[String], after: &[TaskComment], token: &str) -> Option<ParsedClaim> {
    let fresh: Vec<(&TaskComment, ParsedClaim)> = after
        .iter()
        .filter(|c| !before.contains(&c.id))
        .filter_map(|c| {
            let p = parse_claim(&c.body)?;
            p.token.is_some().then_some((c, p))
        })
        .collect();
    let ours = fresh
        .iter()
        .find(|(_, p)| p.token.as_deref() == Some(token))?;
    let key = |c: &TaskComment, p: &ParsedClaim| (c.created_at.clone(), p.token.clone());
    let mine = key(ours.0, &ours.1);
    fresh
        .iter()
        .filter(|(_, p)| p.token.as_deref() != Some(token))
        .filter(|(c, p)| key(c, p) < mine)
        .min_by(|(a, pa), (b, pb)| key(a, pa).cmp(&key(b, pb)))
        .map(|(_, p)| p.clone())
}

/// The id of the comment carrying `token`.
pub fn comment_with(comments: &[TaskComment], token: &str) -> Option<String> {
    comments
        .iter()
        .find(|c| parse_claim(&c.body).and_then(|p| p.token).as_deref() == Some(token))
        .map(|c| c.id.clone())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn comment(id: &str, at: &str, body: &str) -> TaskComment {
        TaskComment {
            id: id.into(),
            body: body.into(),
            created_at: at.into(),
        }
    }

    fn alice() -> Claimant {
        Claimant {
            machine: "laptop".into(),
            session: "ENG-123".into(),
            branch: "feat/eng-123-export".into(),
        }
    }

    #[test]
    fn a_claim_comment_reads_back_as_written() {
        let body = claim_comment(&alice(), "a1b2c3", Some("From `okena:build`."));
        assert!(body.contains("on `laptop`"));
        let p = parse_claim(&body).expect("a claim");
        assert_eq!(p.machine.as_deref(), Some("laptop"));
        assert_eq!(p.session.as_deref(), Some("ENG-123"));
        assert_eq!(p.branch.as_deref(), Some("feat/eng-123-export"));
        assert_eq!(p.token.as_deref(), Some("a1b2c3"));
        assert_eq!(parse_claim("LGTM"), None);
    }

    #[test]
    fn an_older_okenas_pickup_names_its_machine() {
        let p = parse_claim(
            "🛠 okena picked this up on `devbox` (`okena:build`), model **default**. Branch `x`.",
        )
        .expect("a legacy claim");
        assert_eq!(p.machine.as_deref(), Some("devbox"));
        assert_eq!(p.token, None);
        let run = parse_claim("🛠 okena project run on `devbox` started this, branch `b`.")
            .expect("a run's claim");
        assert_eq!(run.machine.as_deref(), Some("devbox"));
        assert_eq!(run.branch.as_deref(), Some("b"));
    }

    #[test]
    fn the_holder_is_the_newest_claim() {
        let comments = [
            comment("1", "2026-01-01T10:00:00.000Z", "🛠 okena picked this up on `devbox` (x)"),
            comment("2", "2026-01-02T10:00:00.000Z", &claim_comment(&alice(), "t1", None)),
            comment("3", "2026-01-03T10:00:00.000Z", "a person's note"),
        ];
        let h = holder(&comments);
        assert_eq!(h.machine.as_deref(), Some("laptop"));
        assert_eq!(h.session.as_deref(), Some("ENG-123"));
        assert_eq!(holder(&[]), Holder::default());
    }

    #[test]
    fn refusals_say_where_and_are_recognised() {
        let r = refusal(
            "ENG-1",
            &Holder {
                machine: Some("devbox".into()),
                session: Some("ENG-1".into()),
            },
        );
        assert_eq!(
            r,
            "claimed elsewhere: ENG-1 is being worked on on `devbox` by session `ENG-1`"
        );
        assert!(is_refusal(&r));
        assert!(is_refusal(&format!("could not start: {r}")));
        assert!(is_refusal(&refusal_local("ENG-1", "ENG-1")));
        assert!(!is_refusal("project not found: x"));
        assert!(refusal("ENG-1", &Holder::default()).contains("running label"));
    }

    #[test]
    fn only_an_override_starts_a_claimed_ticket() {
        assert!(may_start(StartClaim::Check, false));
        assert!(may_start(StartClaim::Automation, false));
        assert!(!may_start(StartClaim::Check, true));
        assert!(!may_start(StartClaim::Automation, true));
        assert!(may_start(StartClaim::Override, true));
    }

    #[test]
    fn the_label_is_matched_whatever_its_case() {
        let labels = vec!["Bug".to_string(), "Okena:Running".to_string()];
        assert!(is_claimed(&labels, "okena"));
        assert!(!is_claimed(&labels, "acme"));
        assert_eq!(running_label("acme"), "acme:running");
    }

    #[test]
    fn the_earlier_of_two_fresh_claims_wins() {
        let bob = Claimant {
            machine: "devbox".into(),
            ..alice()
        };
        let old = comment("0", "2026-01-01T00:00:00.000Z", &claim_comment(&bob, "old", None));
        let theirs = comment("1", "2026-01-05T10:00:00.100Z", &claim_comment(&bob, "b", None));
        let ours = comment("2", "2026-01-05T10:00:00.200Z", &claim_comment(&alice(), "a", None));
        let after = [old.clone(), theirs.clone(), ours.clone()];
        let before = vec!["0".to_string()];

        // We wrote second: back off, naming the winner.
        let lost = lost_race(&before, &after, "a").expect("lost");
        assert_eq!(lost.machine.as_deref(), Some("devbox"));
        // They wrote first: they go on.
        assert_eq!(lost_race(&before, &after, "b"), None);
        // An old claim, read before this start (overridden or released), is
        // no race.
        assert_eq!(lost_race(&before, &[old, ours.clone()], "a"), None);
        // Our own comment not found (the write failed): nothing to compare.
        assert_eq!(lost_race(&before, &[theirs], "a"), None);
        assert_eq!(comment_with(&after, "a").as_deref(), Some("2"));
    }

    #[test]
    fn a_tie_goes_to_the_smaller_token() {
        let at = "2026-01-05T10:00:00.000Z";
        let after = [
            comment("1", at, &claim_comment(&alice(), "aaa", None)),
            comment("2", at, &claim_comment(&alice(), "bbb", None)),
        ];
        assert!(lost_race(&[], &after, "bbb").is_some());
        assert!(lost_race(&[], &after, "aaa").is_none());
    }

    #[test]
    fn tokens_differ() {
        let a = new_token();
        assert_eq!(a.len(), 10);
        assert_ne!(a, new_token());
    }
}
