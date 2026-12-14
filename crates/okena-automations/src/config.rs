//! What the user configures: `settings.json` → `automations`.
//!
//! Secrets (the Slack bot token) are not here: settings are mirrored to every
//! client, so they live in the profile's `automations_secrets.json`.

use std::collections::BTreeMap;

use serde::{Deserialize, Serialize};

pub use okena_core::agent_loop::LoopGoal;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutomationsConfig {
    /// Master switch. Off stops every job, the intake and auto-approve
    /// without losing their configuration.
    pub enabled: bool,
    pub jobs: Vec<Job>,
    pub intake: IntakeConfig,
    pub auto_approve: AutoApproveConfig,
    pub slack: SlackConfig,
    /// Answer Claude's Fable-limit dialog by switching models and carrying
    /// on, so an agent nobody watches does not sit on it.
    pub fable_fallback: bool,
    pub main_pull: crate::chores::MainPullConfig,
    /// Carrying agents' PRs through CI, review and merge.
    pub loops: LoopsConfig,
    /// The one agent per machine that sees and steers the others.
    pub orchestrator: crate::orchestrator::OrchestratorConfig,
}

impl Default for AutomationsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            jobs: Vec::new(),
            intake: IntakeConfig::default(),
            auto_approve: AutoApproveConfig::default(),
            slack: SlackConfig::default(),
            fable_fallback: true,
            main_pull: crate::chores::MainPullConfig::default(),
            loops: LoopsConfig::default(),
            orchestrator: crate::orchestrator::OrchestratorConfig::default(),
        }
    }
}

/// A scheduled or triggered agent run.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Job {
    /// Stable id, what state and `okena automations run` key on. Empty takes
    /// one from the name.
    pub id: String,
    pub name: String,
    pub enabled: bool,
    /// The project the agent runs in, on this daemon: its id, name or path.
    pub project: String,
    pub trigger: Trigger,
    pub run: JobRun,
    /// Agent CLI to launch. `None` uses `harness.agent_command`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    pub on_conflict: OnConflict,
    /// With `append`: the text after the event that fired it. Empty uses
    /// the `automation-append` partial. Rendered with partials, like the prompt.
    pub append_prompt: String,
    /// With `append`: how many firings go into one session before the next
    /// one restarts it. 0 is no limit.
    pub append_limit: u32,
    /// Post to Slack when a run starts.
    pub notify: bool,
    /// Loop the session a run starts until its PR reaches this goal.
    #[serde(rename = "loop", skip_serializing_if = "Option::is_none")]
    pub loop_goal: Option<LoopGoal>,
}

impl Default for Job {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            enabled: true,
            project: String::new(),
            trigger: Trigger::default(),
            run: JobRun::default(),
            agent_command: None,
            model: None,
            on_conflict: OnConflict::default(),
            append_prompt: String::new(),
            append_limit: 0,
            notify: false,
            loop_goal: None,
        }
    }
}

impl Job {
    /// The id state is kept under: the configured one, else the name's slug.
    pub fn key(&self) -> String {
        if self.id.trim().is_empty() {
            slug(&self.name)
        } else {
            self.id.trim().to_string()
        }
    }

    /// What is wrong with the job, if anything, in words for the user.
    pub fn problem(&self) -> Option<String> {
        if self.key().is_empty() {
            return Some("A job needs a name or an id".into());
        }
        if self.project.trim().is_empty() {
            return Some("A job needs a project".into());
        }
        match &self.trigger {
            Trigger::Schedule { cron, timezone } => {
                if let Err(e) = crate::cron::Cron::parse(cron) {
                    return Some(e);
                }
                if let Some(tz) = timezone.as_deref().filter(|t| !t.is_empty())
                    && jiff::tz::TimeZone::get(tz).is_err()
                {
                    return Some(format!("Unknown time zone `{tz}`"));
                }
            }
            Trigger::GithubRuns {
                watches,
                poll_minutes,
                ..
            } => {
                if watches.is_empty() {
                    return Some("A GitHub trigger needs at least one watch".into());
                }
                if watches.iter().any(|w| w.workflow.trim().is_empty()) {
                    return Some("Every watch needs a workflow".into());
                }
                if *poll_minutes == 0 {
                    return Some("poll_minutes must be at least 1".into());
                }
            }
            Trigger::Manual => {}
        }
        let empty = match &self.run {
            JobRun::Prompt { prompt } => prompt.trim().is_empty(),
            JobRun::Skill { name } | JobRun::Command { name } => name.trim().is_empty(),
        };
        empty.then(|| "The job has nothing to run".to_string())
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Trigger {
    /// A cron expression, in `timezone` (an IANA name) or the host's.
    Schedule {
        cron: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        timezone: Option<String>,
    },
    /// Completed GitHub Actions runs, polled.
    GithubRuns {
        /// `owner/name`. Empty reads it from the project's `origin`.
        #[serde(default)]
        repo: String,
        watches: Vec<GithubWatch>,
        #[serde(default = "default_poll_minutes")]
        poll_minutes: u32,
    },
    /// Only `okena automations run`.
    Manual,
}

impl Default for Trigger {
    fn default() -> Self {
        Trigger::Schedule {
            cron: "0 9 * * *".into(),
            timezone: None,
        }
    }
}

fn default_poll_minutes() -> u32 {
    2
}

/// Which completed runs of one workflow fire a job.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct GithubWatch {
    /// File name (`main.yml`) or numeric id.
    pub workflow: String,
    /// Empty is any branch.
    pub branch: String,
    /// Empty is any conclusion.
    pub conclusions: Vec<String>,
    /// Jobs that must all have succeeded. `build` also covers `build / x`.
    pub require_jobs: Vec<String>,
    /// Jobs whose outcome goes into the event, whatever it was.
    pub report_jobs: Vec<String>,
    /// Shown in the event's header ("staging release").
    pub label: String,
}

impl Default for GithubWatch {
    fn default() -> Self {
        Self {
            workflow: String::new(),
            branch: "main".into(),
            conclusions: vec!["success".into()],
            require_jobs: Vec::new(),
            report_jobs: Vec::new(),
            label: String::new(),
        }
    }
}

impl GithubWatch {
    /// What the seen-run set is kept under.
    pub fn key(&self) -> String {
        format!("{}@{}", self.workflow, self.branch)
    }
}

/// What a job's agent is told to do.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum JobRun {
    /// This text.
    Prompt { prompt: String },
    /// `/<name>`: a skill the agent has.
    Skill { name: String },
    /// The body of the project's `.claude/commands/<name>.md`.
    Command { name: String },
}

impl Default for JobRun {
    fn default() -> Self {
        JobRun::Prompt {
            prompt: String::new(),
        }
    }
}

/// What a firing does while an earlier run's session is still open.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OnConflict {
    /// Leave it; this firing does nothing.
    #[default]
    Skip,
    /// Close it and start afresh.
    Restart,
    /// Start another beside it.
    Stack,
    /// Tell it, once its agent is idle.
    Append,
}


/// Linear label intake: a label on a ticket hands it to an agent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IntakeConfig {
    pub enabled: bool,
    /// The task connection to read: its id. Empty is the first Linear one.
    pub connection: String,
    /// Every label the intake reads or writes is `<prefix>:<name>`.
    pub label_prefix: String,
    /// Only tickets assigned to the connection's own user.
    pub require_assigned_to_me: bool,
    /// Team keys to pick up from. Empty is every team.
    pub teams: Vec<String>,
    /// Where a ticket's work happens: a project id, name or path on this
    /// daemon, per team key, with `*` for any other team.
    pub projects: BTreeMap<String, String>,
    pub interval_seconds: u64,
    /// Intake agents working at once.
    pub max_concurrent: usize,
    /// Trigger labels, by name after the prefix.
    pub triggers: Vec<IntakeTrigger>,
    /// What a `model:<name>` label runs, where `<name>` is not the model's
    /// own name for the agent CLI: `{"opus-5": "opus"}`. A name that is not
    /// here and reads as a family and a version (`sonnet-5`) runs the family.
    pub model_aliases: BTreeMap<String, String>,
}

impl Default for IntakeConfig {
    fn default() -> Self {
        Self {
            enabled: false,
            connection: String::new(),
            label_prefix: "okena".into(),
            require_assigned_to_me: true,
            teams: Vec::new(),
            projects: BTreeMap::new(),
            interval_seconds: 60,
            max_concurrent: 3,
            triggers: vec![IntakeTrigger {
                name: "build".into(),
                ..IntakeTrigger::default()
            }],
            model_aliases: BTreeMap::new(),
        }
    }
}

impl IntakeConfig {
    /// The model to run for a `model:<name>` label's `name`.
    pub fn cli_model(&self, name: &str) -> String {
        let name = name.trim();
        if let Some((_, to)) = self
            .model_aliases
            .iter()
            .find(|(from, _)| from.eq_ignore_ascii_case(name))
        {
            return to.clone();
        }
        let lower = name.to_ascii_lowercase();
        if let Some((family, version)) = lower.split_once('-')
            && ["opus", "sonnet", "haiku", "fable"].contains(&family)
            && version.chars().all(|c| c.is_ascii_digit() || c == '.')
        {
            return family.to_string();
        }
        name.to_string()
    }

    pub fn label(&self, name: &str) -> String {
        format!("{}:{name}", self.label_prefix)
    }

    /// The project for a ticket of `team`.
    pub fn project_for(&self, team: &str) -> Option<&str> {
        self.projects
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(team))
            .or_else(|| self.projects.get_key_value("*"))
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.trim().is_empty())
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct IntakeTrigger {
    /// The label after the prefix: `build` is `okena:build`.
    pub name: String,
    /// More for the agent's brief.
    pub note: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_command: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// Loop the session this trigger starts until its PR reaches this goal.
    #[serde(rename = "loop", skip_serializing_if = "Option::is_none")]
    pub loop_goal: Option<LoopGoal>,
}

/// Approve review requests from trusted authors once their checks pass.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct AutoApproveConfig {
    pub enabled: bool,
    /// GitHub logins whose PRs are approved. Empty approves nothing.
    pub authors: Vec<String>,
}

/// Where Slack messages go. The bot token is a secret, kept apart.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SlackConfig {
    /// Channel id for posts; empty DMs `dm_user`.
    pub channel: String,
    /// Member id (`U…`) or email to DM.
    pub dm_user: String,
    /// Which events post.
    pub events: SlackEvents,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct SlackEvents {
    pub job_started: bool,
    pub intake_started: bool,
    pub intake_finished: bool,
    pub approved: bool,
    pub errors: bool,
    /// A loop needs a person: nobody reviewed, the budget ran out, the PR
    /// was closed.
    pub loop_escalations: bool,
    /// The orchestrator's `okena_notify`.
    pub orchestrator: bool,
}

impl Default for SlackEvents {
    fn default() -> Self {
        Self {
            job_started: true,
            intake_started: true,
            intake_finished: true,
            approved: false,
            errors: true,
            loop_escalations: true,
            orchestrator: true,
        }
    }
}

/// Loops: the supervisor that wakes an agent whenever its PR has something
/// new for it, until the PR is reviewed or merged.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct LoopsConfig {
    /// Off: looped sessions are left alone, and no new loop can be set.
    pub enabled: bool,
    /// The goal of a loop set without one (`okena project loop --goal on`).
    pub default_goal: LoopGoal,
    /// An idle agent with its goal unmet is nudged after this long.
    pub stall_minutes: u32,
    /// Nudges per loop before it ends as failed. Waiting on reviewers or CI
    /// spends none.
    pub max_nudges: u32,
    pub merge: MergeConfig,
}

impl Default for LoopsConfig {
    fn default() -> Self {
        Self {
            enabled: true,
            default_goal: LoopGoal::Merged,
            stall_minutes: 20,
            max_nudges: 8,
            merge: MergeConfig::default(),
        }
    }
}

/// How a loop gets a PR reviewed and merged.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct MergeConfig {
    /// What auto-merge is armed with, for the `merged` goal.
    pub method: MergeMethod,
    /// GitHub logins asked to review, in turn across loops. Empty asks
    /// nobody: the PR waits for whoever GitHub or CODEOWNERS assign.
    pub reviewers: Vec<String>,
    /// Remind the reviewer after this long without a review.
    pub remind_minutes: u32,
    /// Tell you (notification and Slack) after this long without a review.
    pub escalate_minutes: u32,
    /// Ask for a review only once CI is green, so nobody reviews a red PR.
    pub wait_for_ci_before_review: bool,
}

impl Default for MergeConfig {
    fn default() -> Self {
        Self {
            method: MergeMethod::Squash,
            reviewers: Vec::new(),
            remind_minutes: 60,
            escalate_minutes: 240,
            wait_for_ci_before_review: true,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MergeMethod {
    #[default]
    Squash,
    Merge,
    Rebase,
}

impl MergeMethod {
    /// The `gh pr merge` flag.
    pub const fn flag(self) -> &'static str {
        match self {
            MergeMethod::Squash => "--squash",
            MergeMethod::Merge => "--merge",
            MergeMethod::Rebase => "--rebase",
        }
    }
}

/// Lowercase, with every run of other characters one `-`.
pub fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_model_label_names_the_model_the_cli_knows() {
        let mut c = super::IntakeConfig::default();
        assert_eq!(c.cli_model("opus-5"), "opus");
        assert_eq!(c.cli_model("Sonnet-5"), "sonnet");
        assert_eq!(c.cli_model("fable-5.1"), "fable");
        assert_eq!(c.cli_model("claude-opus-5-5"), "claude-opus-5-5");
        assert_eq!(c.cli_model("opus"), "opus");
        c.model_aliases.insert("fable-5.1".into(), "claude-fable-5-1".into());
        assert_eq!(c.cli_model("FABLE-5.1"), "claude-fable-5-1");
    }

    use super::*;

    #[test]
    fn a_job_reads_from_minimal_json() {
        let job: Job = serde_json::from_value(serde_json::json!({
            "name": "Staging QA",
            "project": "nance",
            "trigger": {"kind": "github_runs", "watches": [{"workflow": "main.yml"}]},
            "run": {"kind": "skill", "name": "staging-qa"},
            "on_conflict": "append",
        }))
        .unwrap();
        assert_eq!(job.key(), "staging-qa");
        assert!(job.enabled);
        let Trigger::GithubRuns {
            watches,
            poll_minutes,
            ..
        } = &job.trigger
        else {
            panic!()
        };
        assert_eq!(*poll_minutes, 2);
        assert_eq!(watches[0].branch, "main");
        assert_eq!(watches[0].conclusions, ["success"]);
        assert_eq!(job.problem(), None);
    }

    #[test]
    fn a_broken_job_says_what_is_wrong() {
        let job = Job {
            name: "x".into(),
            project: "p".into(),
            trigger: Trigger::Schedule {
                cron: "61 * * * *".into(),
                timezone: None,
            },
            run: JobRun::Prompt {
                prompt: "hi".into(),
            },
            ..Job::default()
        };
        assert!(job.problem().unwrap().contains("out of range"));
        let job = Job {
            trigger: Trigger::Schedule {
                cron: "@daily".into(),
                timezone: Some("Mars/Base".into()),
            },
            ..job
        };
        assert!(job.problem().unwrap().contains("time zone"));
    }

    #[test]
    fn the_intake_finds_a_teams_project() {
        let mut intake = IntakeConfig::default();
        intake.projects.insert("NAN".into(), "nance".into());
        intake.projects.insert("*".into(), "other".into());
        assert_eq!(intake.project_for("nan"), Some("nance"));
        assert_eq!(intake.project_for("QBL"), Some("other"));
        assert_eq!(intake.label("build"), "okena:build");
    }

    #[test]
    fn loops_read_from_minimal_json() {
        let c: AutomationsConfig = serde_json::from_value(serde_json::json!({
            "loops": { "merge": { "method": "rebase", "reviewers": ["alice"] } },
            "intake": { "triggers": [ { "name": "build", "loop": "merged" } ] },
            "jobs": [ { "name": "x", "loop": "reviewed" } ],
        }))
        .unwrap();
        assert!(c.loops.enabled);
        assert_eq!(c.loops.stall_minutes, 20);
        assert_eq!(c.loops.max_nudges, 8);
        assert_eq!(c.loops.merge.method.flag(), "--rebase");
        assert_eq!(c.loops.merge.remind_minutes, 60);
        assert!(c.loops.merge.wait_for_ci_before_review);
        assert_eq!(c.intake.triggers[0].loop_goal, Some(LoopGoal::Merged));
        assert_eq!(c.jobs[0].loop_goal, Some(LoopGoal::Reviewed));
        let back = serde_json::to_value(&c.jobs[0]).unwrap();
        assert_eq!(back["loop"], "reviewed");
    }

    #[test]
    fn slugs() {
        assert_eq!(slug("Staging QA!  nightly"), "staging-qa-nightly");
        assert_eq!(slug("--"), "");
    }
}
