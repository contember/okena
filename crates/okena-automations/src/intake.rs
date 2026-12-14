//! Linear label intake: a trigger label on a ticket hands it to an agent.
//!
//! The daemon polls for tickets carrying `<prefix>:<trigger>`, starts work on
//! each (worktree, branch and agent, as the Tasks pane does), and follows the
//! agent session to an outcome. Two guards stop a second pickup: the ledger
//! entry, written before the start, and the ticket's claim (the
//! `<prefix>:running` label and a comment, `okena_core::claims`), which the
//! start writes and every machine respects.

use serde::{Deserialize, Serialize};

use crate::config::{IntakeConfig, IntakeTrigger};

/// Labels the intake writes, after the prefix.
pub const RUNNING: &str = "running";
pub const DONE: &str = "done";
pub const FAILED: &str = "failed";

/// How long a start may stay unconfirmed before it counts as lost.
pub const LAUNCH_TIMEOUT_SECS: i64 = 10 * 60;
/// Terminal write-backs tried before giving up on one.
pub const MAX_SYNC_FAILURES: u32 = 5;
/// Finished entries are kept this long.
pub const KEEP_FINISHED_DAYS: i64 = 30;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct IntakeEntry {
    /// The ticket's provider id.
    pub issue_id: String,
    pub identifier: String,
    #[serde(default)]
    pub title: String,
    #[serde(default)]
    pub url: String,
    pub status: EntryStatus,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub reason: String,
    /// The trigger label that picked it up, after the prefix.
    #[serde(default)]
    pub trigger: String,
    /// The agent session (project id) working on it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    #[serde(default)]
    pub branch: String,
    /// The repository's main checkout, where its PR is looked up.
    #[serde(default)]
    pub repo: String,
    /// Unix seconds.
    pub picked_at: i64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub finished_at: Option<i64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pr_url: Option<String>,
    /// Whether the outcome has been written to the ticket.
    #[serde(default)]
    pub synced: bool,
    #[serde(default)]
    pub sync_failures: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EntryStatus {
    /// Written before the start; becomes `running` once a session exists.
    Launching,
    Running,
    Done,
    Failed,
    /// The session went away before an outcome was known: not a failure,
    /// and nothing is written to the ticket.
    Gone,
}

impl EntryStatus {
    pub fn is_active(self) -> bool {
        matches!(self, EntryStatus::Launching | EntryStatus::Running)
    }
}

/// What a ticket's labels ask for.
#[derive(Clone, Debug, PartialEq)]
pub struct Pick<'a> {
    pub trigger: &'a IntakeTrigger,
    /// From a `model:<name>` label.
    pub model: Option<String>,
    /// Prefixed labels that are neither a trigger nor a status.
    pub ignored: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Skip {
    NoTrigger,
    /// More than one trigger label.
    Ambiguous(Vec<String>),
    /// Carries `running`, `done` or `failed`.
    HasStatusLabel(String),
    /// A ledger entry is still working on it.
    Active,
    WrongTeam,
}

/// Read a ticket's labels against the configured triggers.
pub fn pick<'a>(labels: &[String], config: &'a IntakeConfig) -> Result<Pick<'a>, Skip> {
    let prefix = format!("{}:", config.label_prefix.to_ascii_lowercase());
    let mut triggers: Vec<&IntakeTrigger> = Vec::new();
    let mut ignored = Vec::new();
    let mut model = None;
    for label in labels {
        let lower = label.to_ascii_lowercase();
        if let Some(value) = lower.strip_prefix("model:") {
            model = Some(label[label.len() - value.len()..].trim().to_string());
            continue;
        }
        let Some(name) = lower.strip_prefix(&prefix) else {
            continue;
        };
        if [RUNNING, DONE, FAILED].contains(&name) {
            return Err(Skip::HasStatusLabel(label.clone()));
        }
        match config
            .triggers
            .iter()
            .find(|t| t.name.eq_ignore_ascii_case(name))
        {
            Some(t) if !triggers.contains(&t) => triggers.push(t),
            Some(_) => {}
            None => ignored.push(label.clone()),
        }
    }
    match triggers.as_slice() {
        [] => Err(Skip::NoTrigger),
        [one] => Ok(Pick {
            trigger: one,
            model,
            ignored,
        }),
        many => Err(Skip::Ambiguous(
            many.iter().map(|t| config.label(&t.name)).collect(),
        )),
    }
}

/// A ticket's team key, from its identifier (`NAN-123` → `NAN`).
pub fn team_of(identifier: &str) -> &str {
    identifier
        .rsplit_once('-')
        .map(|(team, _)| team)
        .unwrap_or(identifier)
}

/// Whether the intake may take the ticket now.
pub fn eligible<'a>(
    identifier: &str,
    issue_id: &str,
    labels: &[String],
    config: &'a IntakeConfig,
    ledger: &[IntakeEntry],
) -> Result<Pick<'a>, Skip> {
    let picked = pick(labels, config)?;
    let team = team_of(identifier);
    if !config.teams.is_empty() && !config.teams.iter().any(|t| t.eq_ignore_ascii_case(team)) {
        return Err(Skip::WrongTeam);
    }
    if ledger
        .iter()
        .any(|e| e.issue_id == issue_id && e.status.is_active())
    {
        return Err(Skip::Active);
    }
    Ok(picked)
}

/// The line the intake adds to the claim comment of a ticket it picks up
/// (`okena_core::claims::claim_comment`).
pub fn pickup_note(label: &str, model: Option<&str>, ignored: &[String]) -> String {
    let mut text = format!(
        "Picked up from `{label}`, model **{}**.",
        model.unwrap_or("default")
    );
    if !ignored.is_empty() {
        let list: Vec<String> = ignored.iter().map(|l| format!("`{l}`")).collect();
        text.push_str(&format!("\nIgnored labels: {}", list.join(", ")));
    }
    text
}

pub fn ambiguous_comment(labels: &[String]) -> String {
    let list: Vec<String> = labels.iter().map(|l| format!("`{l}`")).collect();
    format!(
        "okena: this ticket asks for more than one agent ({}). Keep one trigger label and it \
         will be picked up on the next poll.",
        list.join(", ")
    )
}

pub fn start_failed_comment(prefix: &str, detail: &str) -> String {
    format!("okena could not start: {detail}. Remove `{prefix}:{FAILED}` to retry.")
}

/// The comment closing an entry.
pub fn outcome_comment(prefix: &str, entry: &IntakeEntry) -> String {
    match entry.status {
        EntryStatus::Done => match &entry.pr_url {
            Some(url) => format!("✅ Done: {url}"),
            None => "✅ Done.".to_string(),
        },
        _ => {
            let reason = if entry.reason.is_empty() {
                "unknown reason"
            } else {
                &entry.reason
            };
            format!("❌ Agent failed: {reason}. Remove `{prefix}:{FAILED}` to retry.")
        }
    }
}

/// Labels to add and remove when an entry closes.
pub fn outcome_labels(config: &IntakeConfig, status: EntryStatus) -> (Vec<String>, Vec<String>) {
    let add = match status {
        EntryStatus::Done => config.label(DONE),
        _ => config.label(FAILED),
    };
    (vec![add], vec![config.label(RUNNING)])
}

/// Drop finished entries older than [`KEEP_FINISHED_DAYS`].
pub fn prune(ledger: &mut Vec<IntakeEntry>, now: i64) {
    let cutoff = now - KEEP_FINISHED_DAYS * 86_400;
    ledger.retain(|e| e.status.is_active() || !e.synced || e.finished_at.unwrap_or(now) >= cutoff);
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    fn config() -> IntakeConfig {
        let mut c = IntakeConfig::default();
        c.triggers.push(IntakeTrigger {
            name: "analyze".into(),
            ..IntakeTrigger::default()
        });
        c
    }

    #[test]
    fn a_trigger_label_picks_with_its_model() {
        let c = config();
        let p = pick(
            &labels(&["Bug", "Okena:Build", "model:Opus", "okena:what"]),
            &c,
        )
        .unwrap();
        assert_eq!(p.trigger.name, "build");
        assert_eq!(p.model.as_deref(), Some("Opus"));
        assert_eq!(p.ignored, ["okena:what"]);
    }

    #[test]
    fn status_labels_and_two_triggers_skip() {
        let c = config();
        assert_eq!(pick(&labels(&["bug"]), &c), Err(Skip::NoTrigger));
        assert_eq!(
            pick(&labels(&["okena:build", "okena:running"]), &c),
            Err(Skip::HasStatusLabel("okena:running".into()))
        );
        assert_eq!(
            pick(&labels(&["okena:build", "okena:analyze"]), &c),
            Err(Skip::Ambiguous(vec![
                "okena:build".into(),
                "okena:analyze".into()
            ]))
        );
    }

    #[test]
    fn teams_and_the_ledger_gate_a_ticket() {
        let mut c = config();
        c.teams = vec!["nan".into()];
        let l = labels(&["okena:build"]);
        assert_eq!(
            eligible("QBL-1", "x", &l, &c, &[]).unwrap_err(),
            Skip::WrongTeam
        );
        let entry = IntakeEntry {
            issue_id: "x".into(),
            identifier: "NAN-1".into(),
            title: String::new(),
            url: String::new(),
            status: EntryStatus::Running,
            reason: String::new(),
            trigger: "build".into(),
            session: None,
            branch: String::new(),
            repo: String::new(),
            picked_at: 0,
            finished_at: None,
            pr_url: None,
            synced: false,
            sync_failures: 0,
        };
        assert_eq!(
            eligible("NAN-1", "x", &l, &c, std::slice::from_ref(&entry)).unwrap_err(),
            Skip::Active
        );
        let done = IntakeEntry {
            status: EntryStatus::Done,
            ..entry
        };
        assert!(eligible("NAN-1", "x", &l, &c, &[done]).is_ok());
    }

    #[test]
    fn finished_entries_are_pruned_after_thirty_days() {
        let e = |status, finished_at, synced| IntakeEntry {
            issue_id: "x".into(),
            identifier: "NAN-1".into(),
            title: String::new(),
            url: String::new(),
            status,
            reason: String::new(),
            trigger: String::new(),
            session: None,
            branch: String::new(),
            repo: String::new(),
            picked_at: 0,
            finished_at,
            pr_url: None,
            synced,
            sync_failures: 0,
        };
        let now = 100 * 86_400;
        let mut ledger = vec![
            e(EntryStatus::Done, Some(0), true),
            e(EntryStatus::Done, Some(now - 86_400), true),
            e(EntryStatus::Failed, Some(0), false),
            e(EntryStatus::Running, None, false),
        ];
        prune(&mut ledger, now);
        assert_eq!(ledger.len(), 3);
    }

    #[test]
    fn comments() {
        assert_eq!(team_of("NAN-123"), "NAN");
        assert!(pickup_note("okena:build", None, &[]).contains("model **default**"));
        assert!(
            start_failed_comment("okena", "no project")
                .ends_with("Remove `okena:failed` to retry.")
        );
    }
}
