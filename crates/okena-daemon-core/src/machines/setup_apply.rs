//! Setup files: plan one, apply one, and write this machine's own
//! (`MachineSetupApply`, `MachineSetupExport`; `docs/reference/devbox.md`
//! § Setup file). The types are `okena_core::setup_file`.
//!
//! [`plan`] is pure over a [`BoxState`] and an [`Identity`], apart from
//! looking at the directories repositories would be cloned to; it changes
//! nothing. [`apply`] runs the `todo` steps in order through a [`Machine`],
//! planning again after each one, so a step sees what the ones before it did
//! and a second apply finds nothing to do. [`export`] writes a setup file
//! from a `BoxState`. Tests drive all three with a machine made of
//! directories; [`run`] and [`export_this_machine`] use the daemon itself,
//! whose `Machine` sends the daemon's own actions through its bridge
//! (`CloneProject`, `AddProject`, `SetWorktreeSetup`, `SetSettings`,
//! `TaskConnectionAdd`).
//!
//! Nothing here runs a command a setup file names: a file has none.

use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use okena_app_core::remote_config::{preview_settings_patch, settings_delta};
use okena_automations::config::{AutomationsConfig, Job};
use okena_core::api::ActionRequest;
use okena_core::setup_file::{
    Identity, SetupFile, SetupPlan, SetupStep, StepState, check_url, escape, map_strings,
    names_a_secret, repo_key, resolve_value,
};
use okena_core::worktree_setup::WorktreeSetup;
use okena_remote_server::bridge::{BridgeMessage, CommandResult, RemoteCommand};
use okena_workspace::persistence::AppSettings;
use serde_json::{Value, json};
use tokio::sync::oneshot;

use super::setup::{Env, Runner};

/// How long one apply waits for its clones, all together. The transport
/// gives the request eleven minutes; a clone that is still running then goes
/// on in the daemon, and applying again waits for it.
const CLONE_BUDGET: Duration = Duration::from_secs(9 * 60);
const CLONE_POLL: Duration = Duration::from_millis(400);

const GH_TIMEOUT: Duration = Duration::from_secs(8);
const GIT_TIMEOUT: Duration = Duration::from_secs(3);
const LS_REMOTE_TIMEOUT: Duration = Duration::from_secs(15);

/// The agents whose options take `extra_args`.
const AGENTS_WITH_OPTIONS: [&str; 3] = ["claude", "codex", "copilot"];

/// A project of the machine, as far as a setup file is concerned.
#[derive(Clone, Debug, Default)]
pub struct BoxProject {
    pub id: String,
    pub name: String,
    pub path: String,
    /// Where its `origin` fetches from.
    pub origin: Option<String>,
    /// The project's own setup, not the repository's `okena.yaml`.
    pub worktree_setup: WorktreeSetup,
    /// Its clone is still running.
    pub creating: bool,
}

/// What a plan is made against.
#[derive(Clone, Debug)]
pub struct BoxState {
    /// The projects a person added: no worktrees, no agent sessions, no
    /// projects of another machine, not the home directory.
    pub projects: Vec<BoxProject>,
    pub settings: AppSettings,
    /// The kind of every task connection.
    pub task_kinds: Vec<String>,
    pub home: PathBuf,
    /// Where clones go when the file names no `repos_dir`.
    pub repos_dir: PathBuf,
}

/// What applying does to a machine. Each call returns when the thing is
/// done, or with the error.
pub trait Machine {
    fn identity(&self) -> Identity;
    fn state(&self) -> Result<BoxState, String>;
    /// Clone and add as a project; returns once the clone ended.
    fn clone_project(
        &self,
        url: &str,
        parent_dir: &str,
        directory: &str,
        name: &str,
    ) -> Result<(), String>;
    /// Wait for a clone that was running already.
    fn wait_for_project(&self, project_id: &str) -> Result<(), String>;
    fn add_project(&self, name: &str, path: &str) -> Result<(), String>;
    fn set_worktree_setup(&self, project_id: &str, setup: &WorktreeSetup) -> Result<(), String>;
    /// A `SetSettings` patch.
    fn set_settings(&self, patch: Value) -> Result<(), String>;
    fn add_task_connection(&self, kind: &str, name: &str) -> Result<(), String>;
}

/// What a `todo` step does when it runs.
#[derive(Clone, Debug)]
enum Op {
    /// Waits on a step before it; skipped when that one did not make it.
    Nothing(&'static str),
    Clone {
        url: String,
        parent_dir: String,
        directory: String,
        name: String,
    },
    Wait {
        project_id: String,
    },
    Add {
        name: String,
        path: String,
    },
    WorktreeSetup {
        project_id: String,
        setup: WorktreeSetup,
    },
    Settings(Value),
    TaskConnection {
        kind: String,
        name: String,
    },
}

struct Planned {
    step: SetupStep,
    op: Option<Op>,
}

impl Planned {
    fn new(id: &str, kind: &str, title: String, detail: String, state: StepState) -> Self {
        Self {
            step: SetupStep::new(id, kind, title, detail, state),
            op: None,
        }
    }

    fn todo(id: &str, kind: &str, title: String, detail: String, op: Op) -> Self {
        Self {
            step: SetupStep::new(id, kind, title, detail, StepState::Todo),
            op: Some(op),
        }
    }
}

/// What applying `file` to this machine would do. Changes nothing.
pub fn plan(file: &SetupFile, state: &BoxState, identity: &Identity) -> Result<SetupPlan, String> {
    Ok(SetupPlan {
        steps: planned(file, state, identity)?
            .into_iter()
            .map(|p| p.step)
            .collect(),
    })
}

/// Apply `file`: run every `todo` step in order, keep going past one that
/// fails, and return the plan with the state each step ended in.
pub fn apply(file: &SetupFile, machine: &dyn Machine) -> Result<SetupPlan, String> {
    let identity = machine.identity();
    let mut current = planned(file, &machine.state()?, &identity)?;
    let mut steps: Vec<SetupStep> = current.iter().map(|p| p.step.clone()).collect();
    let mut changed = false;
    for i in 0..steps.len() {
        // A step before this one may have made it possible, or done it.
        if changed {
            match machine
                .state()
                .and_then(|state| planned(file, &state, &identity))
            {
                Ok(again) if again.len() == steps.len() => current = again,
                Ok(_) => {
                    steps[i].state = StepState::Failed;
                    steps[i].detail = "the plan changed while it was applied".into();
                    continue;
                }
                Err(error) => {
                    steps[i].state = StepState::Failed;
                    steps[i].detail = error;
                    continue;
                }
            }
            changed = false;
        }
        let planned = &current[i];
        steps[i] = planned.step.clone();
        if planned.step.state != StepState::Todo {
            continue;
        }
        let ran = match planned.op.clone() {
            None => Ok(()),
            Some(Op::Nothing(why)) => {
                steps[i].state = StepState::Skipped;
                steps[i].detail = why.to_string();
                continue;
            }
            Some(Op::Clone {
                url,
                parent_dir,
                directory,
                name,
            }) => machine.clone_project(&url, &parent_dir, &directory, &name),
            Some(Op::Wait { project_id }) => machine.wait_for_project(&project_id),
            Some(Op::Add { name, path }) => machine.add_project(&name, &path),
            Some(Op::WorktreeSetup { project_id, setup }) => {
                machine.set_worktree_setup(&project_id, &setup)
            }
            Some(Op::Settings(patch)) => machine.set_settings(patch),
            Some(Op::TaskConnection { kind, name }) => machine.add_task_connection(&kind, &name),
        };
        changed = true;
        match ran {
            Ok(()) => steps[i].state = StepState::Done,
            Err(error) => {
                steps[i].state = StepState::Failed;
                steps[i].detail = error;
            }
        }
    }
    Ok(SetupPlan { steps })
}

fn planned(file: &SetupFile, state: &BoxState, identity: &Identity) -> Result<Vec<Planned>, String> {
    file.validate()?;
    let mut out = Vec::new();
    plan_repositories(file, state, &mut out)?;
    plan_agent(file, state, &mut out)?;
    plan_tasks(file, state, &mut out);
    plan_automations(file, state, identity, &mut out)?;
    Ok(out)
}

// ── Repositories ─────────────────────────────────────────────────────────

/// What is at the path a repository would be cloned to.
enum Target {
    Free,
    Checkout(Option<String>),
    Taken,
}

fn target_state(path: &Path) -> Target {
    if !path.exists() {
        return Target::Free;
    }
    if path.join(".git").exists() {
        return Target::Checkout(okena_git::repository::origin_url(path));
    }
    let empty = std::fs::read_dir(path).is_ok_and(|mut entries| entries.next().is_none());
    if empty { Target::Free } else { Target::Taken }
}

fn same_path(a: &Path, b: &Path) -> bool {
    let real = |p: &Path| std::fs::canonicalize(p).unwrap_or_else(|_| p.to_path_buf());
    a == b || real(a) == real(b)
}

/// `~` and `~/…` under `home`; anything else as written.
fn expand(path: &str, home: &Path) -> PathBuf {
    match path.trim() {
        "~" => home.to_path_buf(),
        other => match other.strip_prefix("~/") {
            Some(rest) => home.join(rest),
            None => PathBuf::from(other),
        },
    }
}

fn plan_repositories(
    file: &SetupFile,
    state: &BoxState,
    out: &mut Vec<Planned>,
) -> Result<(), String> {
    let repos_dir = match &file.repos_dir {
        Some(dir) => expand(dir, &state.home),
        None => state.repos_dir.clone(),
    };
    if !file.repositories.is_empty() && !repos_dir.is_absolute() {
        return Err(format!(
            "repos_dir {:?} is not an absolute path",
            repos_dir.display().to_string()
        ));
    }
    let mut names: Vec<String> = Vec::new();
    let mut directories: Vec<String> = Vec::new();
    for repository in &file.repositories {
        let url = repository.url.as_str();
        let directory = match &repository.dir {
            Some(dir) => dir.clone(),
            None => okena_git::clone_dir_name(url)
                .ok_or_else(|| format!("{url}: no folder name in the url; give it a `dir`"))?,
        };
        let name = repository.name.clone().unwrap_or_else(|| directory.clone());
        if names.contains(&name) {
            return Err(format!("two repositories are named {name:?}; give one a `name`"));
        }
        if directories.contains(&directory) {
            return Err(format!(
                "two repositories would be cloned to {directory:?}; give one a `dir`"
            ));
        }
        names.push(name.clone());
        directories.push(directory.clone());

        let target = repos_dir.join(&directory);
        let key = repo_key(url);
        let existing = state.projects.iter().find(|p| {
            same_path(Path::new(&p.path), &target)
                || p.origin.as_deref().is_some_and(|o| repo_key(o) == key)
        });
        let id = format!("repositories.{name}");
        let title = format!("Repository {name}");
        let step = match existing {
            Some(project) if project.creating => Planned::todo(
                &id,
                "repository",
                title,
                format!("is being cloned to {}", project.path),
                Op::Wait {
                    project_id: project.id.clone(),
                },
            ),
            Some(project) => Planned::new(
                &id,
                "repository",
                title,
                format!("project {} at {}", project.name, project.path),
                StepState::Done,
            ),
            None => match target_state(&target) {
                Target::Free => Planned::todo(
                    &id,
                    "repository",
                    title,
                    format!("clone {url} to {}", target.display()),
                    Op::Clone {
                        url: url.to_string(),
                        parent_dir: repos_dir.to_string_lossy().into_owned(),
                        directory: directory.clone(),
                        name: name.clone(),
                    },
                ),
                Target::Checkout(Some(origin)) if repo_key(&origin) == key => Planned::todo(
                    &id,
                    "repository",
                    title,
                    format!("add the checkout at {} as a project", target.display()),
                    Op::Add {
                        name: name.clone(),
                        path: target.to_string_lossy().into_owned(),
                    },
                ),
                Target::Checkout(origin) => Planned::new(
                    &id,
                    "repository",
                    title,
                    format!(
                        "{} is a checkout of {}; move it, or give the repository another `dir`",
                        target.display(),
                        origin.as_deref().unwrap_or("a repository without an origin")
                    ),
                    StepState::Blocked,
                ),
                Target::Taken => Planned::new(
                    &id,
                    "repository",
                    title,
                    format!(
                        "{} exists and is not a checkout; move it, or give the repository another `dir`",
                        target.display()
                    ),
                    StepState::Blocked,
                ),
            },
        };
        let repository_state = step.step.state;
        out.push(step);

        let Some(setup) = &repository.worktree_setup else {
            continue;
        };
        let id = format!("{id}.worktree_setup");
        let title = format!("Worktree setup of {name}");
        let fields = setup_fields(setup);
        out.push(match existing.filter(|p| !p.creating) {
            Some(project) if project.worktree_setup == *setup => {
                Planned::new(&id, "worktree_setup", title, fields, StepState::Done)
            }
            Some(project) => Planned::todo(
                &id,
                "worktree_setup",
                title,
                if project.worktree_setup.is_empty() {
                    format!("set {fields}")
                } else {
                    format!(
                        "set {fields}; replaces the project's {}",
                        setup_fields(&project.worktree_setup)
                    )
                },
                Op::WorktreeSetup {
                    project_id: project.id.clone(),
                    setup: setup.clone(),
                },
            ),
            None if repository_state == StepState::Blocked => Planned::new(
                &id,
                "worktree_setup",
                title,
                "waits for the repository".into(),
                StepState::Blocked,
            ),
            None => Planned::todo(
                &id,
                "worktree_setup",
                title,
                format!("set {fields}, once the repository is a project"),
                Op::Nothing("the repository was not added"),
            ),
        });
    }
    Ok(())
}

/// `copy (2), ports (1)`: what a setup holds, without its values.
fn setup_fields(setup: &WorktreeSetup) -> String {
    let parts: Vec<String> = [
        ("copy", setup.copy.len()),
        ("symlink", setup.symlink.len()),
        ("hardlink", setup.hardlink.len()),
        ("ports", setup.ports.len()),
        ("secret_files", setup.secret_files.len()),
    ]
    .iter()
    .filter(|(_, count)| *count > 0)
    .map(|(field, count)| format!("{field} ({count})"))
    .collect();
    if parts.is_empty() {
        "an empty setup".into()
    } else {
        parts.join(", ")
    }
}

// ── Settings steps ───────────────────────────────────────────────────────

/// Job and intake project references as project ids where they name a
/// project of this machine, so `app`, its id and its path compare equal.
fn canonical(mut automations: AutomationsConfig, projects: &[BoxProject]) -> AutomationsConfig {
    for job in &mut automations.jobs {
        job.project = project_id_of(&job.project, projects);
    }
    for project in automations.intake.projects.values_mut() {
        *project = project_id_of(project, projects);
    }
    automations
}

fn project_id_of(reference: &str, projects: &[BoxProject]) -> String {
    find_project(reference, projects).map_or_else(|| reference.to_string(), |p| p.id.clone())
}

fn find_project<'a>(reference: &str, projects: &'a [BoxProject]) -> Option<&'a BoxProject> {
    let reference = reference.trim();
    projects
        .iter()
        .find(|p| p.id == reference)
        .or_else(|| projects.iter().find(|p| p.path == reference))
        .or_else(|| {
            projects
                .iter()
                .find(|p| p.name.eq_ignore_ascii_case(reference))
        })
}

/// The settings as they compare: two that read the same are equal.
fn fingerprint(settings: &AppSettings, projects: &[BoxProject]) -> Value {
    let mut value = serde_json::to_value(settings).unwrap_or(Value::Null);
    if let Some(object) = value.as_object_mut() {
        object.insert(
            "automations".into(),
            serde_json::to_value(canonical(settings.automations.clone(), projects))
                .unwrap_or(Value::Null),
        );
    }
    value
}

/// A step that is one `SetSettings` patch: `done` when the settings would
/// read the same after it. A patch the settings refuse fails the plan.
fn settings_step(
    state: &BoxState,
    id: &str,
    kind: &str,
    title: String,
    patch: Value,
    change: String,
) -> Result<Planned, String> {
    let next =
        preview_settings_patch(&state.settings, patch.clone()).map_err(|e| format!("{id}: {e}"))?;
    if fingerprint(&next, &state.projects) == fingerprint(&state.settings, &state.projects) {
        Ok(Planned::new(
            id,
            kind,
            title,
            "already set".into(),
            StepState::Done,
        ))
    } else {
        Ok(Planned::todo(id, kind, title, change, Op::Settings(patch)))
    }
}

fn replaces(old: Option<&str>, new: &str) -> String {
    match old.map(str::trim).filter(|old| !old.is_empty()) {
        Some(old) => format!("set {new}; replaces {old}"),
        None => format!("set {new}"),
    }
}

/// The agent a machine launches after the file's `agent.command`, if any.
fn agent_name(file: &SetupFile, settings: &AppSettings) -> String {
    let command = file
        .agent
        .command
        .clone()
        .or_else(|| settings.harness.agent_command.clone())
        .filter(|c| !c.trim().is_empty())
        .unwrap_or_else(|| "claude".to_string());
    okena_core::agents::command_name(command.split_whitespace().next().unwrap_or("claude"))
}

/// The model in an agent's extra arguments: `--model x` or `--model=x`.
fn model_in(args: &[String]) -> Option<String> {
    let mut found = None;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--model" {
            found = args.next().cloned();
        } else if let Some(model) = arg.strip_prefix("--model=") {
            found = Some(model.to_string());
        }
    }
    found
}

fn with_model(args: &[String], model: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        if arg == "--model" {
            args.next();
        } else if !arg.starts_with("--model=") {
            out.push(arg.clone());
        }
    }
    out.push("--model".into());
    out.push(model.to_string());
    out
}

fn extra_args<'a>(settings: &'a AppSettings, agent: &str) -> &'a [String] {
    let agents = &settings.harness.agents;
    match agent {
        "claude" => &agents.claude.extra_args,
        "codex" => &agents.codex.extra_args,
        "copilot" => &agents.copilot.extra_args,
        "opencode" => &agents.opencode.extra_args,
        _ => &[],
    }
}

fn plan_agent(file: &SetupFile, state: &BoxState, out: &mut Vec<Planned>) -> Result<(), String> {
    let settings = &state.settings;
    let agent = agent_name(file, settings);
    if let Some(command) = &file.agent.command {
        out.push(settings_step(
            state,
            "agent.command",
            "agent",
            "Agent command".into(),
            json!({"harness": {"agent_command": command}}),
            replaces(settings.harness.agent_command.as_deref(), command),
        )?);
    }
    if let Some(mode) = &file.agent.permission_mode {
        let title = "Agent permission mode".to_string();
        if agent == "claude" {
            let current = settings
                .harness
                .agents
                .claude
                .permission_mode
                .map(|mode| mode.cli_value());
            out.push(settings_step(
                state,
                "agent.permission_mode",
                "agent",
                title,
                json!({"harness": {"agents": {"claude": {"permission_mode": mode}}}}),
                replaces(current, mode),
            )?);
        } else {
            out.push(Planned::new(
                "agent.permission_mode",
                "agent",
                title,
                format!("permission_mode is Claude Code's, and the agent here is {agent}"),
                StepState::Skipped,
            ));
        }
    }
    if let Some(model) = &file.agent.model {
        let title = "Agent model".to_string();
        if agent == "opencode" {
            // OpenCode's TUI has no model flag: its default model is a setting
            // of its own, handed over through its config at launch.
            let current = settings.harness.agents.opencode.model.as_deref();
            out.push(if current == Some(model.as_str()) {
                Planned::new(
                    "agent.model",
                    "agent",
                    title,
                    "already set".into(),
                    StepState::Done,
                )
            } else {
                settings_step(
                    state,
                    "agent.model",
                    "agent",
                    title,
                    json!({"harness": {"agents": {"opencode": {"model": model}}}}),
                    format!(
                        "{} (harness.agents.opencode.model)",
                        replaces(current, model)
                    ),
                )?
            });
        } else if AGENTS_WITH_OPTIONS.contains(&agent.as_str()) {
            let current = extra_args(settings, &agent);
            let mut options = serde_json::Map::new();
            options.insert(
                agent.clone(),
                json!({"extra_args": with_model(current, model)}),
            );
            let step = if model_in(current).as_deref() == Some(model.as_str()) {
                Planned::new(
                    "agent.model",
                    "agent",
                    title,
                    "already set".into(),
                    StepState::Done,
                )
            } else {
                settings_step(
                    state,
                    "agent.model",
                    "agent",
                    title,
                    json!({"harness": {"agents": options}}),
                    format!(
                        "{} (harness.agents.{agent}.extra_args)",
                        replaces(model_in(current).as_deref(), &format!("--model {model}"))
                    ),
                )?
            };
            out.push(step);
        } else {
            out.push(Planned::new(
                "agent.model",
                "agent",
                title,
                format!("okena has no options for {agent} to put a model in"),
                StepState::Skipped,
            ));
        }
    }
    Ok(())
}

fn plan_tasks(file: &SetupFile, state: &BoxState, out: &mut Vec<Planned>) {
    let Some(provider) = &file.tasks.provider else {
        return;
    };
    let kind = provider.trim().to_ascii_lowercase();
    let title = format!("Task tracker {kind}");
    out.push(if state.task_kinds.contains(&kind) {
        Planned::new(
            "tasks.provider",
            "tasks",
            title,
            format!("a {kind} connection exists"),
            StepState::Done,
        )
    } else if !okena_tasks::KNOWN_PROVIDERS.contains(&kind.as_str()) {
        Planned::new(
            "tasks.provider",
            "tasks",
            title,
            format!(
                "okena connects to {}, not to {kind}",
                okena_tasks::KNOWN_PROVIDERS.join(", ")
            ),
            StepState::Blocked,
        )
    } else {
        Planned::todo(
            "tasks.provider",
            "tasks",
            title,
            format!("add a {kind} connection; sign it in under Settings → Tasks"),
            Op::TaskConnection {
                name: connection_name(&kind),
                kind,
            },
        )
    });
}

/// `linear` is called `Linear`.
fn connection_name(kind: &str) -> String {
    let mut chars = kind.replace(['_', '-'], " ").chars().collect::<Vec<_>>();
    if let Some(first) = chars.first_mut() {
        *first = first.to_ascii_uppercase();
    }
    chars.into_iter().collect()
}

// ── Automations ──────────────────────────────────────────────────────────

fn blocked_on(names: &[&'static str]) -> String {
    names
        .iter()
        .map(|name| Identity::missing_reason(name))
        .collect::<Vec<_>>()
        .join("; ")
}

/// The first key of `given` that the settings do not have. `known` is what
/// the settings wrote back after reading `given`; a key they left out is
/// unknown unless its value is one they leave out for being empty.
fn unknown_key(given: &Value, known: &Value, path: &str) -> Option<String> {
    let blank = |value: &Value| match value {
        Value::Null => true,
        Value::Bool(b) => !b,
        Value::Number(n) => n.as_f64() == Some(0.0),
        Value::String(s) => s.is_empty(),
        Value::Array(a) => a.is_empty(),
        Value::Object(o) => o.is_empty(),
    };
    match (given, known) {
        (Value::Object(given), Value::Object(known)) => given.iter().find_map(|(key, value)| {
            let at = format!("{path}.{key}");
            match known.get(key) {
                Some(known) => unknown_key(value, known, &at),
                None if blank(value) => None,
                None => Some(at),
            }
        }),
        (Value::Array(given), Value::Array(known)) if given.len() == known.len() => given
            .iter()
            .zip(known)
            .enumerate()
            .find_map(|(i, (given, known))| unknown_key(given, known, &format!("{path}[{i}]"))),
        _ => None,
    }
}

fn short(value: &Value) -> String {
    let text = match value {
        Value::String(s) => s.clone(),
        other => other.to_string(),
    };
    if text.chars().count() > 60 {
        format!("{}…", text.chars().take(60).collect::<String>())
    } else {
        text
    }
}

/// Merge a file's value into the settings' one: objects key by key, lists
/// unioned (items with a `name` are matched by it and merged), anything else
/// replaced. `changes` collects what differs, one entry per leaf.
fn merge(current: Option<&Value>, file: &Value, path: &str, changes: &mut Vec<String>) -> Value {
    match (current, file) {
        (Some(Value::Object(current)), Value::Object(file)) => {
            let mut merged = current.clone();
            for (key, value) in file {
                let at = format!("{path}.{key}");
                merged.insert(key.clone(), merge(current.get(key), value, &at, changes));
            }
            Value::Object(merged)
        }
        (Some(Value::Array(current)), Value::Array(file)) => {
            let mut merged = current.clone();
            let name_of = |item: &Value| item.get("name").and_then(Value::as_str).map(str::to_string);
            for item in file {
                let same_name = name_of(item)
                    .and_then(|name| merged.iter().position(|m| name_of(m).as_ref() == Some(&name)));
                match same_name {
                    Some(at) => {
                        let named = format!("{path}.{}", name_of(item).unwrap_or_default());
                        merged[at] = merge(Some(&merged[at].clone()), item, &named, changes);
                    }
                    // Logins and team keys are one whatever their case.
                    None if merged.iter().any(|m| match (m, item) {
                        (Value::String(a), Value::String(b)) => a.eq_ignore_ascii_case(b),
                        _ => m == item,
                    }) => {}
                    None => {
                        changes.push(format!("{path}: + {}", short(item)));
                        merged.push(item.clone());
                    }
                }
            }
            Value::Array(merged)
        }
        (Some(current), file) if current == file => file.clone(),
        (Some(current), file)
            if !current.is_object()
                && !current.is_array()
                && current.as_str().is_none_or(|old| !old.is_empty()) =>
        {
            changes.push(format!(
                "{path}: {} replaces {}",
                short(file),
                short(current)
            ));
            file.clone()
        }
        (_, file) => {
            changes.push(format!("{path}: {}", short(file)));
            file.clone()
        }
    }
}

fn plan_automations(
    file: &SetupFile,
    state: &BoxState,
    identity: &Identity,
    out: &mut Vec<Planned>,
) -> Result<(), String> {
    let current = serde_json::to_value(&state.settings.automations).map_err(|e| e.to_string())?;
    for (key, value) in &file.automations {
        if key == "jobs" {
            continue;
        }
        let id = format!("automations.{key}");
        let title = format!("Automations: {key}");
        let resolved = match resolve_value(value, identity) {
            Ok(resolved) => resolved,
            Err(missing) => {
                out.push(Planned::new(
                    &id,
                    "automations",
                    title,
                    blocked_on(&missing),
                    StepState::Blocked,
                ));
                continue;
            }
        };
        // Read alone first: an unknown key is a typo, and the settings
        // would drop it without a word.
        let alone = json!({ key.as_str(): resolved });
        let read: AutomationsConfig =
            serde_json::from_value(alone.clone()).map_err(|e| format!("{id}: {e}"))?;
        let written = serde_json::to_value(&read).map_err(|e| e.to_string())?;
        if let Some(unknown) = unknown_key(&alone, &written, "automations") {
            return Err(format!("{unknown} is not a setting"));
        }
        let mut changes = Vec::new();
        let merged = merge(current.get(key), &resolved, key, &mut changes);
        out.push(settings_step(
            state,
            &id,
            "automations",
            title,
            json!({"automations": { key.as_str(): merged }}),
            changes.join("; "),
        )?);
    }

    let Some(jobs) = file.automations.get("jobs").and_then(Value::as_array) else {
        return Ok(());
    };
    let existing = &state.settings.automations.jobs;
    for job in jobs {
        let name = job.get("name").and_then(Value::as_str).unwrap_or("").trim();
        let id = format!("automations.jobs.{name}");
        let title = format!("Job {name}");
        let resolved = match resolve_value(job, identity) {
            Ok(resolved) => resolved,
            Err(missing) => {
                out.push(Planned::new(
                    &id,
                    "job",
                    title,
                    blocked_on(&missing),
                    StepState::Blocked,
                ));
                continue;
            }
        };
        let mut wanted: Job =
            serde_json::from_value(resolved.clone()).map_err(|e| format!("{id}: {e}"))?;
        let written = serde_json::to_value(&wanted).map_err(|e| e.to_string())?;
        if let Some(unknown) = unknown_key(&resolved, &written, &id) {
            return Err(format!("{unknown} is not a setting"));
        }
        wanted.name = name.to_string();
        let at = existing.iter().position(|job| job.name.trim() == name);
        let mut next = existing.clone();
        let change = match at {
            Some(at) => {
                // A job keeps the id its state is filed under.
                if wanted.id.trim().is_empty() {
                    wanted.id = existing[at].id.clone();
                }
                let differs = differing_fields(&existing[at], &wanted, &state.projects);
                next[at] = wanted;
                if differs.is_empty() {
                    out.push(Planned::new(
                        &id,
                        "job",
                        title,
                        "already there".into(),
                        StepState::Done,
                    ));
                    continue;
                }
                format!("replace: differs in {}", differs.join(", "))
            }
            None => {
                let project = wanted.project.clone();
                next.push(wanted);
                if project.is_empty() {
                    "add".to_string()
                } else {
                    format!("add, in project {project}")
                }
            }
        };
        out.push(settings_step(
            state,
            &id,
            "job",
            title,
            json!({"automations": {"jobs": next}}),
            change,
        )?);
    }
    Ok(())
}

/// The fields two jobs differ in, a project named two ways counting as one.
fn differing_fields(a: &Job, b: &Job, projects: &[BoxProject]) -> Vec<String> {
    let value = |job: &Job| {
        let mut job = job.clone();
        job.project = project_id_of(&job.project, projects);
        serde_json::to_value(job).unwrap_or(Value::Null)
    };
    let (a, b) = (value(a), value(b));
    let (Some(a), Some(b)) = (a.as_object(), b.as_object()) else {
        return Vec::new();
    };
    let mut keys: Vec<&String> = a.keys().chain(b.keys()).collect();
    keys.sort_unstable();
    keys.dedup();
    keys.into_iter()
        .filter(|key| a.get(*key) != b.get(*key))
        .cloned()
        .collect()
}

// ── Export ───────────────────────────────────────────────────────────────

/// This machine's setup as a file for the next one: repositories with an
/// `origin` to clone from, the agent settings, the tracker's kind, and the
/// automations that differ from a new profile's. No credential is read to
/// make it; what is the person's own becomes a placeholder.
pub fn export(state: &BoxState, identity: &Identity) -> Result<SetupFile, String> {
    let mut file = SetupFile {
        version: okena_core::setup_file::VERSION,
        ..SetupFile::default()
    };
    let mut parents: Vec<PathBuf> = Vec::new();
    for project in state.projects.iter().filter(|p| !p.creating) {
        let Some(url) = project.origin.as_deref().and_then(shareable_url) else {
            continue;
        };
        if file.repositories.iter().any(|r| repo_key(&r.url) == repo_key(&url)) {
            continue;
        }
        let path = Path::new(&project.path);
        let folder = path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_default();
        if let Some(parent) = path.parent() {
            parents.push(parent.to_path_buf());
        }
        file.repositories.push(okena_core::setup_file::Repository {
            dir: (okena_git::clone_dir_name(&url).as_deref() != Some(folder.as_str())
                && !folder.is_empty())
            .then(|| folder.clone()),
            name: (project.name != folder).then(|| project.name.clone()),
            worktree_setup: (!project.worktree_setup.is_empty())
                .then(|| project.worktree_setup.clone()),
            url,
        });
    }
    // One folder for every clone, when that is how this machine has them.
    if let Some(first) = parents.first()
        && parents.iter().all(|parent| parent == first)
        && *first != state.repos_dir
    {
        file.repos_dir = Some(match first.strip_prefix(&state.home) {
            Ok(rest) if rest.as_os_str().is_empty() => "~".to_string(),
            Ok(rest) => format!("~/{}", rest.to_string_lossy()),
            Err(_) => first.to_string_lossy().into_owned(),
        });
    }

    let settings = &state.settings;
    let command = settings
        .harness
        .agent_command
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty() && c.split_whitespace().count() == 1);
    file.agent.command = command.map(str::to_string);
    let agent = okena_core::agents::command_name(command.unwrap_or("claude"));
    if agent == "claude" {
        file.agent.permission_mode = settings
            .harness
            .agents
            .claude
            .permission_mode
            .map(|mode| mode.cli_value().to_string());
    }
    file.agent.model = if agent == "opencode" {
        settings.harness.agents.opencode.model.clone()
    } else {
        model_in(extra_args(settings, &agent))
    }
    .filter(|model| !model.starts_with('-') && model.split_whitespace().count() == 1);
    file.tasks.provider = state.task_kinds.first().cloned();
    file.automations = export_automations(state, identity)?;
    file.validate()
        .map_err(|e| format!("this machine's setup does not fit a setup file: {e}"))?;
    Ok(file)
}

/// A URL another machine can clone from: not a path on this one, and
/// without the user or token an https URL may carry.
fn shareable_url(url: &str) -> Option<String> {
    let url = url.trim();
    if url.starts_with('/') || url.starts_with("file://") {
        return None;
    }
    let cleaned = match url.split_once("://") {
        Some((scheme, rest)) if scheme.eq_ignore_ascii_case("https") => {
            let (authority, path) = rest.split_once('/').unwrap_or((rest, ""));
            let host = authority.rsplit_once('@').map_or(authority, |(_, host)| host);
            format!("https://{host}/{path}")
        }
        _ => url.to_string(),
    };
    check_url(&cleaned).ok().map(|()| cleaned)
}

fn without_nulls(value: Value) -> Value {
    match value {
        Value::Object(map) => Value::Object(
            map.into_iter()
                .filter(|(key, value)| !value.is_null() && !names_a_secret(key))
                .map(|(key, value)| (key, without_nulls(value)))
                .collect(),
        ),
        Value::Array(items) => Value::Array(items.into_iter().map(without_nulls).collect()),
        other => other,
    }
}

fn export_automations(
    state: &BoxState,
    identity: &Identity,
) -> Result<serde_json::Map<String, Value>, String> {
    let to_value = |v: &AutomationsConfig| serde_json::to_value(v).map_err(|e| e.to_string());
    // Project ids and paths mean nothing on another machine; names do.
    let mut automations = state.settings.automations.clone();
    let name_of = |reference: &str| {
        find_project(reference, &state.projects)
            .map_or_else(|| reference.to_string(), |p| p.name.clone())
    };
    for job in &mut automations.jobs {
        job.project = name_of(&job.project);
    }
    for project in automations.intake.projects.values_mut() {
        *project = name_of(project);
    }

    let defaults = AutomationsConfig::default();
    let mut delta = without_nulls(settings_delta(&to_value(&defaults)?, &to_value(&automations)?));
    let Some(map) = delta.as_object_mut() else {
        return Ok(serde_json::Map::new());
    };
    // A job is written as what it says beyond an empty job, under its name.
    if !automations.jobs.is_empty() {
        let blank = serde_json::to_value(Job::default()).map_err(|e| e.to_string())?;
        let jobs: Vec<Value> = automations
            .jobs
            .iter()
            .map(|job| {
                let mut job = job.clone();
                if job.id == okena_automations::config::slug(&job.name) {
                    job.id.clear();
                }
                // Field by field and whole: a job read alone gets no
                // defaults merged under its trigger or its run.
                let mut written = match serde_json::to_value(&job) {
                    Ok(Value::Object(full)) => full,
                    _ => serde_json::Map::new(),
                };
                written.retain(|key, value| {
                    key == "name"
                        || (blank.get(key.as_str()) != Some(&*value)
                            && !value.is_null()
                            && !names_a_secret(key))
                });
                Value::Object(written)
            })
            .collect();
        map.insert("jobs".into(), Value::Array(jobs));
    }

    let login = identity.github_login.as_deref().map(str::trim).filter(|v| !v.is_empty());
    let email = identity.git_email.as_deref().map(str::trim).filter(|v| !v.is_empty());
    let name = identity.git_name.as_deref().map(str::trim).filter(|v| !v.is_empty());
    let mut personal = |text: &str| {
        let text = escape(text);
        if login.is_some_and(|login| text.eq_ignore_ascii_case(login)) {
            return "{github_login}".to_string();
        }
        if name.is_some_and(|name| text == name) {
            return "{git_name}".to_string();
        }
        // Inside a longer text: the email always, the name when it is more
        // than one word (a single word is too likely to be something else).
        let text = match email {
            Some(email) => replace_ignoring_case(&text, email, "{git_email}"),
            None => text,
        };
        match name.filter(|name| name.split_whitespace().count() > 1) {
            Some(name) => text.replace(name, "{git_name}"),
            None => text,
        }
    };
    let mut out = match map_strings(&delta, &mut personal) {
        Value::Object(map) => map,
        _ => serde_json::Map::new(),
    };
    // Where Slack reaches the person is theirs, whatever it is set to.
    if let Some(dm_user) = out
        .get_mut("slack")
        .and_then(Value::as_object_mut)
        .and_then(|slack| slack.get_mut("dm_user"))
        && dm_user.as_str().is_some_and(|v| !v.is_empty())
    {
        *dm_user = Value::String("{git_email}".into());
    }
    out.retain(|_, value| value.as_object().is_none_or(|object| !object.is_empty()));
    Ok(out)
}

fn replace_ignoring_case(text: &str, needle: &str, with: &str) -> String {
    let (lower, needle) = (text.to_ascii_lowercase(), needle.to_ascii_lowercase());
    if needle.is_empty() || !lower.contains(&needle) {
        return text.to_string();
    }
    let mut out = String::with_capacity(text.len());
    let mut at = 0;
    while let Some(found) = lower[at..].find(&needle) {
        out.push_str(&text[at..at + found]);
        out.push_str(with);
        at += found + needle.len();
    }
    out.push_str(&text[at..]);
    out
}

// ── This machine ─────────────────────────────────────────────────────────

/// Where clones go when a file does not say: `/data/repos` on a box with a
/// writable `/data` (the persistent disk of a devbox), else `~/repos`.
pub fn default_repos_dir(home: &Path) -> PathBuf {
    repos_dir_under(Path::new("/data"), home)
}

fn repos_dir_under(data: &Path, home: &Path) -> PathBuf {
    if data.is_dir() && writable(data) {
        data.join("repos")
    } else {
        home.join("repos")
    }
}

#[cfg(unix)]
fn writable(path: &Path) -> bool {
    use std::os::unix::ffi::OsStrExt;
    let Ok(path) = std::ffi::CString::new(path.as_os_str().as_bytes()) else {
        return false;
    };
    // SAFETY: `path` is a NUL-terminated string that outlives the call.
    unsafe { libc::access(path.as_ptr(), libc::W_OK) == 0 }
}

#[cfg(not(unix))]
fn writable(path: &Path) -> bool {
    std::fs::metadata(path).is_ok_and(|meta| !meta.permissions().readonly())
}

/// Who the person on this machine is: `gh`'s login and git's global
/// identity. A program that is missing or does not answer leaves its part
/// unset.
pub fn identity(runner: &dyn Runner) -> Identity {
    let said = |program: &str, args: &[&str], timeout: Duration| -> Option<String> {
        let program = runner.find(program)?;
        let ran = runner.run(&program, args, timeout).ok()?;
        let text = ran.stdout.trim().to_string();
        (ran.ok && !text.is_empty()).then_some(text)
    };
    let github_login = said("gh", &["api", "user", "--jq", ".login"], GH_TIMEOUT).or_else(|| {
        // An older gh, or a token that may not read the user: the status
        // line names the account.
        let gh = runner.find("gh")?;
        let ran = runner.run(&gh, &["auth", "status"], GH_TIMEOUT).ok()?;
        ran.ok
            .then(|| super::setup::gh_login(&format!("{}\n{}", ran.stdout, ran.stderr)))
            .flatten()
    });
    Identity {
        github_login,
        git_email: said("git", &["config", "--global", "user.email"], GIT_TIMEOUT),
        git_name: said("git", &["config", "--global", "user.name"], GIT_TIMEOUT),
    }
}

/// The daemon as a [`Machine`]: reads its workspace and settings, and acts
/// by sending itself actions. Blocking; runs on the blocking pool.
struct Daemon {
    ctx: &'static super::Context,
    runtime: tokio::runtime::Handle,
    /// When this apply stops waiting for clones.
    until: Instant,
}

/// Send the daemon one of its own actions and wait for the answer. Blocking:
/// call it from the blocking pool, never from the command loop.
pub(super) fn act(
    ctx: &super::Context,
    runtime: &tokio::runtime::Handle,
    action: ActionRequest,
) -> Result<Option<Value>, String> {
    let bridge = ctx.bridge.clone();
    runtime.block_on(async move {
        let (reply, answer) = oneshot::channel();
        bridge
            .send(BridgeMessage {
                command: RemoteCommand::Action(action),
                reply: Some(reply),
            })
            .await
            .map_err(|_| "the daemon is shutting down".to_string())?;
        match answer
            .await
            .map_err(|_| "no answer from the daemon".to_string())?
        {
            CommandResult::Ok(value) => Ok(value),
            CommandResult::Err(e) => Err(e),
            other => Err(format!("unexpected answer: {other:?}")),
        }
    })
}

impl Daemon {
    fn act(&self, action: ActionRequest) -> Result<Option<Value>, String> {
        act(self.ctx, &self.runtime, action)
    }

    /// Wait until the project's clone ended: it is a project, or it is gone.
    fn wait(&self, project_id: &str, url: Option<&str>) -> Result<(), String> {
        loop {
            {
                let workspace = self.ctx.workspace.lock();
                match workspace.project(project_id) {
                    None => break,
                    Some(project)
                        if !project.is_creating && !workspace.is_creating_project(project_id) =>
                    {
                        return Ok(());
                    }
                    Some(_) => {}
                }
            }
            if Instant::now() >= self.until {
                return Err(format!(
                    "still cloning after {}; it goes on in the background, apply again to wait for it",
                    super::format_duration(CLONE_BUDGET)
                ));
            }
            std::thread::sleep(CLONE_POLL);
        }
        // The clone task removed the row and told the log and a toast why.
        // Ask the remote once more for a reason to put in the plan.
        Err(match url.and_then(why_unreachable) {
            Some(why) => format!("git clone failed: {why}"),
            None => "git clone failed; the daemon's log has git's message".to_string(),
        })
    }
}

/// What `git ls-remote` says about a URL that could not be cloned.
fn why_unreachable(url: &str) -> Option<String> {
    let mut command = okena_core::process::command("git");
    command
        .args(["ls-remote", "--heads", "--", url])
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null());
    let output = okena_core::process::safe_output_with_timeout(&mut command, LS_REMOTE_TIMEOUT).ok()?;
    if output.status.success() {
        return None;
    }
    String::from_utf8_lossy(&output.stderr)
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty())
        .map(str::to_string)
}

impl Machine for Daemon {
    fn identity(&self) -> Identity {
        identity(Env::system().runner.as_ref())
    }

    fn state(&self) -> Result<BoxState, String> {
        let home = dirs::home_dir().ok_or("no home directory")?;
        let mut projects: Vec<BoxProject> = {
            let workspace = self.ctx.workspace.lock();
            workspace
                .projects()
                .iter()
                .filter(|p| {
                    p.worktree_info.is_none()
                        && p.connection_id.is_none()
                        && p.agent.is_none()
                        && p.spec_change.is_none()
                        && p.task_draft.is_none()
                        && p.knowledge_root.is_none()
                        && p.project_scan.is_none()
                        && p.custom_session.is_none()
                        && p.closed_at.is_none()
                })
                .filter(|p| super::setup::counts_as_project(&p.path, Some(&home)))
                .map(|p| BoxProject {
                    id: p.id.clone(),
                    name: p.name.clone(),
                    path: p.path.clone(),
                    origin: None,
                    worktree_setup: p.worktree_setup.clone(),
                    creating: p.is_creating || workspace.is_creating_project(&p.id),
                })
                .collect()
        };
        for project in projects.iter_mut().filter(|p| !p.creating) {
            project.origin = okena_git::repository::origin_url(Path::new(&project.path));
        }
        Ok(BoxState {
            projects,
            settings: self.ctx.settings.lock().clone(),
            task_kinds: okena_tasks::store::connections()
                .into_iter()
                .map(|c| c.kind)
                .collect(),
            repos_dir: default_repos_dir(&home),
            home,
        })
    }

    fn clone_project(
        &self,
        url: &str,
        parent_dir: &str,
        directory: &str,
        name: &str,
    ) -> Result<(), String> {
        std::fs::create_dir_all(parent_dir).map_err(|e| format!("{parent_dir}: {e}"))?;
        let reply = self.act(ActionRequest::CloneProject {
            start_page: false,
            url: url.to_string(),
            parent_dir: parent_dir.to_string(),
            directory: directory.to_string(),
            name: name.to_string(),
        })?;
        let project_id = reply
            .as_ref()
            .and_then(|reply| reply.get("project_id"))
            .and_then(Value::as_str)
            .ok_or("the clone did not name its project")?
            .to_string();
        self.wait(&project_id, Some(url))
    }

    fn wait_for_project(&self, project_id: &str) -> Result<(), String> {
        self.wait(project_id, None)
    }

    fn add_project(&self, name: &str, path: &str) -> Result<(), String> {
        self.act(ActionRequest::AddProject {
            start_page: false,
            name: name.to_string(),
            path: path.to_string(),
            nest_worktree: false,
        })
        .map(|_| ())
    }

    fn set_worktree_setup(&self, project_id: &str, setup: &WorktreeSetup) -> Result<(), String> {
        self.act(ActionRequest::SetWorktreeSetup {
            project_id: project_id.to_string(),
            setup: setup.clone(),
        })
        .map(|_| ())
    }

    fn set_settings(&self, patch: Value) -> Result<(), String> {
        self.act(ActionRequest::SetSettings { patch }).map(|_| ())
    }

    fn add_task_connection(&self, kind: &str, name: &str) -> Result<(), String> {
        self.act(ActionRequest::TaskConnectionAdd {
            kind: kind.to_string(),
            name: name.to_string(),
        })
        .map(|_| ())
    }
}

fn daemon() -> Result<Daemon, String> {
    Ok(Daemon {
        ctx: super::CONTEXT
            .get()
            .ok_or("this daemon does not apply setup files yet")?,
        runtime: tokio::runtime::Handle::current(),
        until: Instant::now() + CLONE_BUDGET,
    })
}

/// Plan `file` on this daemon's machine, and apply it unless `dry_run`.
/// One apply at a time: a second one is refused while the first runs.
///
/// This is what `MachineSetupApply` runs, and what a caller that builds a
/// [`SetupFile`] in Rust (an importer) calls. Such a caller appends steps of
/// its own to the returned plan with [`SetupStep::new`].
pub async fn run(file: SetupFile, dry_run: bool) -> Result<SetupPlan, String> {
    let machine = daemon()?;
    let applying = if dry_run {
        None
    } else {
        Some(
            machine
                .ctx
                .applying
                .try_lock()
                .map_err(|_| "a setup file is being applied already".to_string())?,
        )
    };
    let result = tokio::task::spawn_blocking(move || {
        if dry_run {
            plan(&file, &machine.state()?, &machine.identity())
        } else {
            apply(&file, &machine)
        }
    })
    .await
    .map_err(|e| format!("setup task failed: {e}"))?;
    drop(applying);
    result
}

/// This daemon's machine as a setup file (`MachineSetupExport`).
pub async fn export_this_machine() -> Result<SetupFile, String> {
    let machine = daemon()?;
    tokio::task::spawn_blocking(move || export(&machine.state()?, &machine.identity()))
        .await
        .map_err(|e| format!("setup task failed: {e}"))?
}

/// Answer `MachineSetupApply`.
pub(super) async fn handle_apply(file: Value, dry_run: bool) -> Result<Value, String> {
    let file = SetupFile::from_json(file)?;
    serde_json::to_value(run(file, dry_run).await?).map_err(|e| e.to_string())
}

/// Answer `MachineSetupExport`.
pub(super) async fn handle_export() -> Result<Value, String> {
    Ok(export_this_machine().await?.to_json())
}

#[cfg(test)]
mod tests {
    use super::*;
    use parking_lot::Mutex;
    use std::process::Command;

    fn git(dir: &Path, args: &[&str]) {
        let status = Command::new("git")
            .arg("-C")
            .arg(dir)
            .args([
                "-c",
                "user.name=Test",
                "-c",
                "user.email=test@example.com",
                "-c",
                "commit.gpgsign=false",
            ])
            .args(args)
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_CONFIG_SYSTEM", "/dev/null")
            .output()
            .expect("git runs");
        assert!(
            status.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&status.stderr)
        );
    }

    /// A repository with one commit, to clone from.
    fn source(root: &Path, name: &str) -> String {
        let dir = root.join("sources").join(name);
        std::fs::create_dir_all(&dir).expect("mkdir");
        git(&dir, &["init", "-q", "-b", "main"]);
        std::fs::write(dir.join("README.md"), name).expect("write");
        git(&dir, &["add", "."]);
        git(&dir, &["commit", "-q", "-m", "first"]);
        dir.to_string_lossy().into_owned()
    }

    fn clone_to(url: &str, target: &Path) {
        let cloned = Command::new("git")
            .args(["clone", "-q", "--", url])
            .arg(target)
            .status()
            .expect("git runs");
        assert!(cloned.success());
    }

    struct Inner {
        projects: Vec<BoxProject>,
        settings: AppSettings,
        task_kinds: Vec<String>,
        calls: Vec<String>,
    }

    /// A machine made of a temporary home: clones are real `git clone`s,
    /// settings are merged the way `SetSettings` merges them.
    struct FakeBox {
        root: tempfile::TempDir,
        identity: Identity,
        inner: Mutex<Inner>,
    }

    impl FakeBox {
        fn new() -> Self {
            Self {
                root: tempfile::tempdir().expect("tempdir"),
                identity: alice(),
                inner: Mutex::new(Inner {
                    projects: Vec::new(),
                    settings: AppSettings::default(),
                    task_kinds: Vec::new(),
                    calls: Vec::new(),
                }),
            }
        }

        fn home(&self) -> PathBuf {
            self.root.path().join("home")
        }

        fn calls(&self) -> Vec<String> {
            self.inner.lock().calls.clone()
        }

        fn settings(&self) -> AppSettings {
            self.inner.lock().settings.clone()
        }

        fn patch(&self, patch: Value) {
            let mut inner = self.inner.lock();
            inner.settings = preview_settings_patch(&inner.settings, patch).expect("valid patch");
        }

        fn add(&self, name: &str, path: &Path) {
            let mut inner = self.inner.lock();
            let id = format!("p{}", inner.projects.len() + 1);
            inner.projects.push(BoxProject {
                id,
                name: name.to_string(),
                path: path.to_string_lossy().into_owned(),
                origin: okena_git::repository::origin_url(path),
                ..BoxProject::default()
            });
        }

        fn plan(&self, file: &SetupFile) -> SetupPlan {
            plan(file, &self.state().expect("state"), &self.identity).expect("plans")
        }
    }

    impl Machine for FakeBox {
        fn identity(&self) -> Identity {
            self.identity.clone()
        }

        fn state(&self) -> Result<BoxState, String> {
            let inner = self.inner.lock();
            Ok(BoxState {
                projects: inner.projects.clone(),
                settings: inner.settings.clone(),
                task_kinds: inner.task_kinds.clone(),
                home: self.home(),
                repos_dir: self.home().join("repos"),
            })
        }

        fn clone_project(
            &self,
            url: &str,
            parent_dir: &str,
            directory: &str,
            name: &str,
        ) -> Result<(), String> {
            self.inner.lock().calls.push(format!("clone {name}"));
            std::fs::create_dir_all(parent_dir).map_err(|e| e.to_string())?;
            let target = Path::new(parent_dir).join(directory);
            let output = Command::new("git")
                .args(["clone", "-q", "--", url])
                .arg(&target)
                .output()
                .map_err(|e| e.to_string())?;
            if !output.status.success() {
                return Err(format!(
                    "git clone failed: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ));
            }
            self.add(name, &target);
            Ok(())
        }

        fn wait_for_project(&self, project_id: &str) -> Result<(), String> {
            let mut inner = self.inner.lock();
            inner.calls.push(format!("wait {project_id}"));
            let project = inner
                .projects
                .iter_mut()
                .find(|p| p.id == project_id)
                .ok_or("gone")?;
            project.creating = false;
            Ok(())
        }

        fn add_project(&self, name: &str, path: &str) -> Result<(), String> {
            self.inner.lock().calls.push(format!("add {name}"));
            self.add(name, Path::new(path));
            Ok(())
        }

        fn set_worktree_setup(&self, project_id: &str, setup: &WorktreeSetup) -> Result<(), String> {
            let mut inner = self.inner.lock();
            inner.calls.push(format!("worktree_setup {project_id}"));
            let project = inner
                .projects
                .iter_mut()
                .find(|p| p.id == project_id)
                .ok_or("no such project")?;
            project.worktree_setup = setup.clone();
            Ok(())
        }

        fn set_settings(&self, patch: Value) -> Result<(), String> {
            let mut inner = self.inner.lock();
            inner.calls.push("settings".into());
            inner.settings = preview_settings_patch(&inner.settings, patch)?;
            Ok(())
        }

        fn add_task_connection(&self, kind: &str, _name: &str) -> Result<(), String> {
            let mut inner = self.inner.lock();
            inner.calls.push(format!("connection {kind}"));
            inner.task_kinds.push(kind.to_string());
            Ok(())
        }
    }

    fn alice() -> Identity {
        Identity {
            github_login: Some("alice".into()),
            git_email: Some("alice@example.com".into()),
            git_name: Some("Alice Example".into()),
        }
    }

    fn file(value: Value) -> SetupFile {
        SetupFile::from_json(value).expect("a setup file")
    }

    /// A file that touches every kind of step.
    fn team_file(app: &str, docs: &str) -> SetupFile {
        file(json!({
            "version": 1,
            "repositories": [
                {"url": app, "name": "app",
                 "worktree_setup": {"copy": [".env"], "ports": [{"name": "web", "env": "PORT"}]}},
                {"url": docs, "dir": "handbook"}
            ],
            "agent": {"command": "claude", "permission_mode": "auto", "model": "sonnet"},
            "tasks": {"provider": "linear"},
            "automations": {
                "auto_approve": {"enabled": true, "authors": ["bob", "{github_login}"]},
                "intake": {"enabled": true, "projects": {"ACME": "app"},
                           "triggers": [{"name": "build"}]},
                "slack": {"dm_user": "{git_email}"},
                "jobs": [
                    {"name": "Morning brief", "project": "app",
                     "trigger": {"kind": "schedule", "cron": "30 8 * * mon-fri", "timezone": "Europe/Amsterdam"},
                     "run": {"kind": "prompt", "prompt": "Brief {git_name} on {project}"}}
                ]
            }
        }))
    }

    fn states(plan: &SetupPlan) -> Vec<(&str, StepState)> {
        plan.steps
            .iter()
            .map(|step| (step.id.as_str(), step.state))
            .collect()
    }

    fn all(plan: &SetupPlan, state: StepState) -> bool {
        !plan.steps.is_empty() && plan.steps.iter().all(|step| step.state == state)
    }

    fn step<'a>(plan: &'a SetupPlan, id: &str) -> &'a SetupStep {
        plan.steps
            .iter()
            .find(|step| step.id == id)
            .unwrap_or_else(|| panic!("no step {id} in {:?}", states(plan)))
    }

    #[test]
    fn an_empty_machine_has_everything_to_do_and_planning_changes_nothing() {
        let machine = FakeBox::new();
        let team = team_file(
            &source(machine.root.path(), "app"),
            &source(machine.root.path(), "docs"),
        );
        let plan = machine.plan(&team);
        assert!(all(&plan, StepState::Todo), "{:?}", states(&plan));
        let ids: Vec<&str> = plan.steps.iter().map(|s| s.id.as_str()).collect();
        assert_eq!(
            ids,
            [
                "repositories.app",
                "repositories.app.worktree_setup",
                "repositories.handbook",
                "agent.command",
                "agent.permission_mode",
                "agent.model",
                "tasks.provider",
                "automations.auto_approve",
                "automations.intake",
                "automations.slack",
                "automations.jobs.Morning brief",
            ]
        );
        assert_eq!(step(&plan, "repositories.app").kind, "repository");
        assert!(
            step(&plan, "repositories.handbook")
                .detail
                .ends_with(&*Path::new("repos").join("handbook").to_string_lossy())
        );
        assert!(machine.calls().is_empty());
        assert!(!machine.home().join("repos").exists());
    }

    #[test]
    fn applying_does_everything_once() {
        let machine = FakeBox::new();
        let team = team_file(
            &source(machine.root.path(), "app"),
            &source(machine.root.path(), "docs"),
        );
        let applied = apply(&team, &machine).expect("applies");
        assert!(all(&applied, StepState::Done), "{:?}", applied.steps);
        assert!(machine.home().join("repos/app/README.md").exists());
        assert!(machine.home().join("repos/handbook/README.md").exists());

        let settings = machine.settings();
        assert_eq!(settings.harness.agent_command.as_deref(), Some("claude"));
        assert_eq!(
            settings
                .harness
                .agents
                .claude
                .permission_mode
                .map(|m| m.cli_value()),
            Some("auto")
        );
        assert_eq!(
            settings.harness.agents.claude.extra_args,
            ["--model", "sonnet"]
        );
        let automations = &settings.automations;
        assert!(automations.auto_approve.enabled);
        assert_eq!(automations.auto_approve.authors, ["bob", "alice"]);
        assert_eq!(automations.slack.dm_user, "alice@example.com");
        assert_eq!(automations.intake.triggers.len(), 1);
        assert_eq!(automations.jobs.len(), 1);
        assert_eq!(automations.jobs[0].project, "app");
        let job = serde_json::to_value(&automations.jobs[0]).expect("job");
        assert_eq!(job["run"]["prompt"], "Brief Alice Example on {project}");
        {
            let inner = machine.inner.lock();
            assert_eq!(inner.task_kinds, ["linear"]);
            assert_eq!(inner.projects[0].worktree_setup.copy, [".env"]);
        }

        // A second time finds nothing to do and does nothing.
        let calls = machine.calls().len();
        let again = apply(&team, &machine).expect("applies");
        assert!(all(&again, StepState::Done), "{:?}", again.steps);
        assert_eq!(machine.calls().len(), calls);
        assert!(all(&machine.plan(&team), StepState::Done));
    }

    #[test]
    fn jobs_merge_by_name() {
        let machine = FakeBox::new();
        machine.patch(json!({"automations": {"jobs": [
            {"name": "Morning brief", "id": "brief", "project": "app",
             "run": {"kind": "prompt", "prompt": "old"}},
            {"name": "Mine", "project": "app", "run": {"kind": "prompt", "prompt": "keep me"}},
            {"name": "Same", "project": "app", "run": {"kind": "prompt", "prompt": "same"}}
        ]}}));
        let team = file(json!({"version": 1, "automations": {"jobs": [
            {"name": "Morning brief", "project": "app", "run": {"kind": "prompt", "prompt": "new"}},
            {"name": "Same", "project": "app", "run": {"kind": "prompt", "prompt": "same"}},
            {"name": "CI doctor", "project": "app", "run": {"kind": "prompt", "prompt": "look"}}
        ]}}));
        let plan = machine.plan(&team);
        assert_eq!(
            states(&plan),
            [
                ("automations.jobs.Morning brief", StepState::Todo),
                ("automations.jobs.Same", StepState::Done),
                ("automations.jobs.CI doctor", StepState::Todo),
            ]
        );
        assert_eq!(
            step(&plan, "automations.jobs.Morning brief").detail,
            "replace: differs in run"
        );
        assert!(
            step(&plan, "automations.jobs.CI doctor")
                .detail
                .starts_with("add")
        );

        let applied = apply(&team, &machine).expect("applies");
        assert!(all(&applied, StepState::Done), "{:?}", applied.steps);
        let jobs = machine.settings().automations.jobs;
        let names: Vec<&str> = jobs.iter().map(|j| j.name.as_str()).collect();
        // Replaced in place, the unmentioned one kept, the new one last.
        assert_eq!(names, ["Morning brief", "Mine", "Same", "CI doctor"]);
        assert_eq!(jobs[0].id, "brief");
        assert_eq!(
            serde_json::to_value(&jobs[0]).expect("job")["run"]["prompt"],
            "new"
        );
        assert_eq!(machine.calls(), ["settings", "settings"]);
        assert!(all(&machine.plan(&team), StepState::Done));
    }

    #[test]
    fn lists_are_unioned_and_scalars_replaced() {
        let machine = FakeBox::new();
        machine.patch(json!({"automations": {
            "auto_approve": {"enabled": false, "authors": ["carol", "bob"]},
            "intake": {"label_prefix": "old", "teams": ["OPS"],
                       "triggers": [{"name": "build", "note": "mine"}]}
        }}));
        let team = file(json!({"version": 1, "automations": {
            "auto_approve": {"enabled": true, "authors": ["bob", "dave"]},
            "intake": {"label_prefix": "okena", "teams": ["ACME"],
                       "triggers": [{"name": "build", "model": "opus"}, {"name": "plan"}]}
        }}));
        let plan = machine.plan(&team);
        let approve = &step(&plan, "automations.auto_approve").detail;
        assert!(
            approve.contains("auto_approve.enabled: true replaces false"),
            "{approve}"
        );
        assert!(approve.contains("auto_approve.authors: + dave"), "{approve}");
        assert!(!approve.contains("bob"), "{approve}");
        let intake = &step(&plan, "automations.intake").detail;
        assert!(
            intake.contains("intake.label_prefix: okena replaces old"),
            "{intake}"
        );

        apply(&team, &machine).expect("applies");
        let automations = machine.settings().automations;
        assert_eq!(automations.auto_approve.authors, ["carol", "bob", "dave"]);
        assert!(automations.auto_approve.enabled);
        assert_eq!(automations.intake.teams, ["OPS", "ACME"]);
        assert_eq!(automations.intake.label_prefix, "okena");
        // A named item is merged into the one of that name, not added twice.
        let triggers = &automations.intake.triggers;
        assert_eq!(triggers.len(), 2);
        assert_eq!(triggers[0].note, "mine");
        assert_eq!(triggers[0].model.as_deref(), Some("opus"));
        assert_eq!(triggers[1].name, "plan");
        assert!(all(&machine.plan(&team), StepState::Done));
    }

    #[test]
    fn an_unresolved_placeholder_blocks_its_step_and_nothing_else() {
        let mut machine = FakeBox::new();
        machine.identity = Identity {
            git_email: Some("alice@example.com".into()),
            ..Identity::default()
        };
        let team = file(json!({"version": 1, "automations": {
            "auto_approve": {"enabled": true, "authors": ["{github_login}"]},
            "slack": {"dm_user": "{git_email}"},
            "jobs": [
                {"name": "Brief", "run": {"kind": "prompt", "prompt": "for {git_name}, {{braces}}"}},
                {"name": "Plain", "run": {"kind": "prompt", "prompt": "{{literal}} {job}"}}
            ]
        }}));
        let applied = apply(&team, &machine).expect("applies");
        assert_eq!(
            states(&applied),
            [
                ("automations.auto_approve", StepState::Blocked),
                ("automations.slack", StepState::Done),
                ("automations.jobs.Brief", StepState::Blocked),
                ("automations.jobs.Plain", StepState::Done),
            ]
        );
        assert!(
            step(&applied, "automations.auto_approve")
                .detail
                .contains("gh auth login")
        );
        assert!(
            step(&applied, "automations.jobs.Brief")
                .detail
                .contains("user.name")
        );
        assert!(!applied.ok());

        let settings = machine.settings();
        // Nothing of a blocked step was written, least of all its braces.
        assert!(!settings.automations.auto_approve.enabled);
        assert!(settings.automations.auto_approve.authors.is_empty());
        assert_eq!(settings.automations.slack.dm_user, "alice@example.com");
        assert_eq!(settings.automations.jobs.len(), 1);
        let written = serde_json::to_string(&settings.automations).expect("json");
        assert!(!written.contains("{github_login}") && !written.contains("{git_name}"));
        // Doubled braces came out single; a job's own placeholder is kept.
        assert!(written.contains("{literal} {job}"), "{written}");
    }

    #[test]
    fn what_the_settings_would_refuse_fails_the_plan() {
        let machine = FakeBox::new();
        let refused = |value: Value| {
            plan(
                &file(value),
                &machine.state().expect("state"),
                &machine.identity,
            )
            .expect_err("refused")
        };
        let typo = refused(json!({"version": 1, "automations": {"intake": {"lable_prefix": "x"}}}));
        assert!(typo.contains("automations.intake.lable_prefix"), "{typo}");
        let typo = refused(json!({"version": 1, "automations": {"intakes": {"enabled": true}}}));
        assert!(typo.contains("automations.intakes"), "{typo}");
        let typo = refused(json!({"version": 1, "automations": {"jobs": [
            {"name": "A", "run": {"kind": "prompt", "prompt": "x"}, "projct": "app"}]}}));
        assert!(typo.contains("projct"), "{typo}");
        let wrong =
            refused(json!({"version": 1, "automations": {"auto_approve": {"authors": "bob"}}}));
        assert!(wrong.contains("automations.auto_approve"), "{wrong}");
        let wrong = refused(json!({"version": 1, "agent": {"permission_mode": "yolo"}}));
        assert!(wrong.contains("agent.permission_mode"), "{wrong}");
        assert!(machine.calls().is_empty());
    }

    #[test]
    fn a_checkout_that_is_there_is_added_and_a_taken_folder_blocks() {
        let machine = FakeBox::new();
        let app = source(machine.root.path(), "app");
        let docs = source(machine.root.path(), "docs");
        let repos = machine.home().join("repos");
        std::fs::create_dir_all(&repos).expect("mkdir");
        // `app` was cloned by hand; `docs` is a folder of something else;
        // `other` holds a checkout of another repository.
        clone_to(&app, &repos.join("app"));
        std::fs::create_dir_all(repos.join("docs")).expect("mkdir");
        std::fs::write(repos.join("docs/notes.txt"), "mine").expect("write");
        clone_to(&app, &repos.join("other"));
        std::fs::create_dir_all(repos.join("empty")).expect("mkdir");

        let team = file(json!({"version": 1, "repositories": [
            {"url": app},
            {"url": docs, "worktree_setup": {"copy": [".env"]}},
            {"url": "https://example.com/acme/other.git"},
            {"url": "https://example.com/acme/gone.git", "dir": "empty"}
        ]}));
        let plan = machine.plan(&team);
        assert_eq!(
            states(&plan),
            [
                ("repositories.app", StepState::Todo),
                ("repositories.docs", StepState::Blocked),
                ("repositories.docs.worktree_setup", StepState::Blocked),
                ("repositories.other", StepState::Blocked),
                // An empty folder is free to clone into.
                ("repositories.empty", StepState::Todo),
            ]
        );
        assert!(
            step(&plan, "repositories.app")
                .detail
                .starts_with("add the checkout")
        );
        assert!(
            step(&plan, "repositories.other")
                .detail
                .contains("is a checkout of")
        );
    }

    #[test]
    fn a_failed_clone_fails_its_step_and_the_rest_goes_on() {
        let machine = FakeBox::new();
        let docs = source(machine.root.path(), "docs");
        let missing = machine.root.path().join("sources/missing");
        let team = file(json!({"version": 1,
            "repositories": [
                {"url": missing.to_string_lossy(), "worktree_setup": {"copy": [".env"]}},
                {"url": docs}
            ],
            "tasks": {"provider": "linear"}
        }));
        let applied = apply(&team, &machine).expect("applies");
        assert_eq!(
            states(&applied),
            [
                ("repositories.missing", StepState::Failed),
                ("repositories.missing.worktree_setup", StepState::Skipped),
                ("repositories.docs", StepState::Done),
                ("tasks.provider", StepState::Done),
            ]
        );
        assert!(
            step(&applied, "repositories.missing")
                .detail
                .contains("git clone failed")
        );
        assert!(!applied.ok());
    }

    #[test]
    fn a_project_is_found_by_its_origin_and_a_running_clone_is_waited_for() {
        let machine = FakeBox::new();
        let app = source(machine.root.path(), "app");
        // The same repository, cloned somewhere else and under another name.
        let elsewhere = machine.root.path().join("work/app-checkout");
        std::fs::create_dir_all(elsewhere.parent().expect("parent")).expect("mkdir");
        clone_to(&app, &elsewhere);
        machine.add("my app", &elsewhere);
        let team = file(json!({"version": 1, "repositories": [{"url": app}]}));
        let plan = machine.plan(&team);
        assert!(all(&plan, StepState::Done), "{:?}", plan.steps);
        assert!(plan.steps[0].detail.contains("my app"));

        machine.inner.lock().projects[0].creating = true;
        assert!(
            machine.plan(&team).steps[0]
                .detail
                .starts_with("is being cloned")
        );
        let applied = apply(&team, &machine).expect("applies");
        assert!(all(&applied, StepState::Done));
        assert_eq!(machine.calls(), ["wait p1"]);
    }

    #[test]
    fn agent_options_follow_the_agent() {
        let machine = FakeBox::new();
        machine.patch(json!({"harness": {"agents": {"codex": {
            "extra_args": ["--model", "old", "--search"]}}}}));
        let team = file(json!({"version": 1,
            "agent": {"command": "codex", "permission_mode": "auto", "model": "gpt-5-codex"}}));
        let applied = apply(&team, &machine).expect("applies");
        assert_eq!(
            states(&applied),
            [
                ("agent.command", StepState::Done),
                ("agent.permission_mode", StepState::Skipped),
                ("agent.model", StepState::Done),
            ]
        );
        let settings = machine.settings();
        assert_eq!(
            settings.harness.agents.codex.extra_args,
            ["--search", "--model", "gpt-5-codex"]
        );
        assert!(settings.harness.agents.claude.permission_mode.is_none());

        // An agent okena has no options for.
        let other = file(json!({"version": 1, "agent": {"command": "aider", "model": "x"}}));
        let plan = machine.plan(&other);
        assert_eq!(step(&plan, "agent.model").state, StepState::Skipped);
        // A tracker okena does not connect to.
        let jira = file(json!({"version": 1, "tasks": {"provider": "jira"}}));
        assert_eq!(machine.plan(&jira).steps[0].state, StepState::Blocked);
    }

    #[test]
    fn opencodes_model_is_its_default_model_setting() {
        let machine = FakeBox::new();
        let team = file(json!({"version": 1,
            "agent": {"command": "opencode", "model": "anthropic/claude-sonnet-4-5"}}));
        let applied = apply(&team, &machine).expect("applies");
        assert_eq!(step(&applied, "agent.model").state, StepState::Done);
        let settings = machine.settings();
        assert_eq!(
            settings.harness.agents.opencode.model.as_deref(),
            Some("anthropic/claude-sonnet-4-5")
        );
        assert!(settings.harness.agents.opencode.extra_args.is_empty());
        // Planned again: nothing left to do.
        assert_eq!(
            step(&machine.plan(&team), "agent.model").state,
            StepState::Done
        );
    }

    #[test]
    fn two_repositories_cannot_share_a_name_or_a_folder() {
        let machine = FakeBox::new();
        let state = machine.state().expect("state");
        let same_folder = file(json!({"version": 1, "repositories": [
            {"url": "https://example.com/acme/app.git"},
            {"url": "https://example.com/other/app.git", "name": "other app"}]}));
        assert!(
            plan(&same_folder, &state, &machine.identity)
                .expect_err("refused")
                .contains("`dir`")
        );
        let same_name = file(json!({"version": 1, "repositories": [
            {"url": "https://example.com/acme/app.git"},
            {"url": "https://example.com/other/app.git", "dir": "app2", "name": "app"}]}));
        assert!(
            plan(&same_name, &state, &machine.identity)
                .expect_err("refused")
                .contains("`name`")
        );
    }

    #[test]
    fn an_export_holds_nothing_personal_and_applies_as_done() {
        let machine = FakeBox::new();
        let root = machine.root.path().to_path_buf();
        // Set the machine up the way a person would.
        let team = team_file(&source(&root, "app"), &source(&root, "docs"));
        apply(&team, &machine).expect("applies");
        // Origins another machine can reach, one with a token in it, and a
        // project whose origin is a path on this machine.
        {
            let mut inner = machine.inner.lock();
            inner.projects[0].origin =
                Some("https://alice:ghp_sekret123@example.com/acme/app.git".into());
            inner.projects[1].origin = Some("git@example.com:acme/docs.git".into());
            inner.projects.push(BoxProject {
                id: "p9".into(),
                name: "scratch".into(),
                path: root.join("scratch").to_string_lossy().into_owned(),
                origin: Some("/srv/git/scratch.git".into()),
                ..BoxProject::default()
            });
        }
        machine.patch(json!({"automations": {
            "auto_approve": {"authors": ["bob", "alice", "carol"]},
            "loops": {"merge": {"reviewers": ["Alice"]}},
            "jobs": [
                {"name": "Morning brief", "project": "p1",
                 "trigger": {"kind": "schedule", "cron": "30 8 * * mon-fri", "timezone": "Europe/Amsterdam"},
                 "run": {"kind": "prompt",
                         "prompt": "Mail alice@example.com for Alice Example about {project}, {{literally}}"}}
            ]
        }}));

        let state = machine.state().expect("state");
        let exported = export(&state, &machine.identity).expect("exports");
        let text = serde_json::to_string(&exported).expect("json");
        for personal in ["alice", "Alice", "ghp_sekret123", "scratch"] {
            assert!(!text.contains(personal), "{personal} in {text}");
        }
        assert!(!text.contains(&*root.to_string_lossy()), "{text}");

        let urls: Vec<&str> = exported
            .repositories
            .iter()
            .map(|r| r.url.as_str())
            .collect();
        assert_eq!(
            urls,
            [
                "https://example.com/acme/app.git",
                "git@example.com:acme/docs.git"
            ]
        );
        // The folder is named only where `git clone` would pick another.
        assert_eq!(exported.repositories[0].dir, None);
        assert_eq!(exported.repositories[1].dir.as_deref(), Some("handbook"));
        assert_eq!(
            exported.repositories[0]
                .worktree_setup
                .as_ref()
                .map(|s| s.copy.clone()),
            Some(vec![".env".to_string()])
        );
        assert_eq!(exported.repos_dir, None);
        assert_eq!(exported.agent.command.as_deref(), Some("claude"));
        assert_eq!(exported.agent.permission_mode.as_deref(), Some("auto"));
        assert_eq!(exported.agent.model.as_deref(), Some("sonnet"));
        assert_eq!(exported.tasks.provider.as_deref(), Some("linear"));

        let automations = Value::Object(exported.automations.clone());
        assert_eq!(
            automations["auto_approve"]["authors"],
            json!(["bob", "{github_login}", "carol"])
        );
        assert_eq!(
            automations["loops"]["merge"]["reviewers"],
            json!(["{github_login}"])
        );
        assert_eq!(automations["slack"]["dm_user"], "{git_email}");
        let job = &automations["jobs"][0];
        // The project by its name, not this machine's id for it.
        assert_eq!(job["project"], "app");
        assert_eq!(
            job["run"]["prompt"],
            "Mail {git_email} for {git_name} about {project}, {{{{literally}}}}"
        );
        assert!(
            job.get("id").is_none() && job.get("enabled").is_none(),
            "{job}"
        );

        // It reads as a setup file, and this machine already is what it says.
        let read = SetupFile::from_json(exported.to_json()).expect("reads back");
        assert_eq!(read, exported);
        let plan = machine.plan(&read);
        assert!(all(&plan, StepState::Done), "{:?}", plan.steps);
        // On an empty machine every step of it is still to do.
        let fresh = FakeBox::new().plan(&read);
        assert!(all(&fresh, StepState::Todo), "{:?}", fresh.steps);
    }

    #[test]
    fn a_new_profile_exports_an_empty_file() {
        let machine = FakeBox::new();
        let exported =
            export(&machine.state().expect("state"), &machine.identity).expect("exports");
        assert_eq!(exported.to_json(), json!({"version": 1}));
    }

    #[test]
    fn an_export_names_the_folder_clones_share() {
        let machine = FakeBox::new();
        let code = machine.home().join("code");
        {
            let mut inner = machine.inner.lock();
            for name in ["app", "docs"] {
                inner.projects.push(BoxProject {
                    id: name.into(),
                    name: name.into(),
                    path: code.join(name).to_string_lossy().into_owned(),
                    origin: Some(format!("https://example.com/acme/{name}.git")),
                    ..BoxProject::default()
                });
            }
        }
        let exported =
            export(&machine.state().expect("state"), &machine.identity).expect("exports");
        assert_eq!(exported.repos_dir.as_deref(), Some("~/code"));
        assert!(all(&machine.plan(&exported), StepState::Done));
    }

    #[test]
    fn clones_go_to_data_when_it_is_there() {
        let root = tempfile::tempdir().expect("tempdir");
        let (data, home) = (root.path().join("data"), root.path().join("home"));
        assert_eq!(repos_dir_under(&data, &home), home.join("repos"));
        std::fs::create_dir_all(&data).expect("mkdir");
        assert_eq!(repos_dir_under(&data, &home), data.join("repos"));
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o555))
                .expect("chmod");
            // Root may write anywhere; the check is for everyone else.
            if !writable(&data) {
                assert_eq!(repos_dir_under(&data, &home), home.join("repos"));
            }
            std::fs::set_permissions(&data, std::fs::Permissions::from_mode(0o755))
                .expect("chmod");
        }
    }

    #[test]
    fn identity_comes_from_gh_and_git() {
        use super::super::setup::Ran;
        struct Fake(Vec<(&'static str, bool, &'static str)>);
        impl Runner for Fake {
            fn find(&self, program: &str) -> Option<PathBuf> {
                Some(PathBuf::from(program))
            }
            fn run(&self, program: &Path, args: &[&str], _: Duration) -> Result<Ran, String> {
                let command = format!("{} {}", program.display(), args.join(" "));
                let answer = self.0.iter().find(|(c, _, _)| *c == command);
                Ok(Ran {
                    ok: answer.is_some_and(|(_, ok, _)| *ok),
                    stdout: answer
                        .map(|(_, _, out)| out.to_string())
                        .unwrap_or_default(),
                    stderr: String::new(),
                })
            }
        }
        let found = identity(&Fake(vec![
            ("gh api user --jq .login", true, "alice\n"),
            ("git config --global user.email", true, "alice@example.com\n"),
        ]));
        assert_eq!(found.github_login.as_deref(), Some("alice"));
        assert_eq!(found.git_email.as_deref(), Some("alice@example.com"));
        assert_eq!(found.git_name, None);
        // `gh api` refused, the status line still names the account.
        let found = identity(&Fake(vec![(
            "gh auth status",
            true,
            "github.com\n  ✓ Logged in to github.com account alice (keyring)\n",
        )]));
        assert_eq!(found.github_login.as_deref(), Some("alice"));
        assert_eq!(identity(&Fake(Vec::new())), Identity::default());
    }
}
