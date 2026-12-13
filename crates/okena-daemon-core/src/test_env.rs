//! Test environments, the daemon's half (`docs/reference/test-environments.md`):
//! answer `TestEnvStart` / `TestEnvStop` / `TestEnvReport` / `TestEnvStatus`.
//!
//! A session's environment runs for one of its checkouts — a worktree of its
//! task, or the session's own directory when it has none. On this machine it
//! is that checkout's test-env services (`okena_services::manager::test_env`),
//! planned from the checkout's `okena.yaml` `test_env:`, else the spec okena's
//! detection session proposed for the repository (kept in the profile's
//! `test-envs/`), else a guess, with ports from the worktree port range, so
//! parallel checkouts never collide. A checkout okena cannot plan for gets a
//! detection session of okena's own (`TestEnvDetect`, answered with
//! `TestEnvPropose`); the session's own agent is never asked. A preview is
//! asked of GitHub through `gh` and its address read back.
//!
//! What a session started is kept on it
//! ([`okena_core::harness::AgentSessionState::test_envs`]); the rules are in
//! [`okena_core::test_env`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use okena_core::test_env::{
    self, DeploymentSeen, EnvState, Link, Source, Target, TestEnvRecord, TestEnvSpec, Vars,
};
use okena_core::worktree_setup::{PortRange, PortSpec};
use okena_services::config::{ServiceDefinition, load_project_config};
use okena_services::manager::{ServiceCx, ServiceManager};
use okena_state::agent_links::is_related;
use okena_workspace::context::WorkspaceCx;
use okena_workspace::settings::TestEnvSettings;
use okena_workspace::state::Workspace;
use okena_workspace::worktree_setup::port_is_free;
use serde_json::{Value, json};

/// A checkout a session's environment can run in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Checkout {
    pub id: String,
    pub name: String,
    /// The project's directory: where its `okena.yaml` and services live.
    pub path: PathBuf,
}

/// The session's checkouts: the worktrees of its tasks, else the session's
/// own directory.
pub(crate) fn checkouts(ws: &Workspace, session_id: &str) -> Result<Vec<Checkout>, String> {
    let session = ws
        .project(session_id)
        .ok_or_else(|| format!("project not found: {session_id}"))?;
    let tasks: Vec<String> = session
        .linked_tasks()
        .map(|t| t.id.external_id.clone())
        .collect();
    let mut out: Vec<Checkout> = ws
        .data
        .projects
        .iter()
        .filter(|p| p.worktree_info.is_some() && !p.is_closed())
        .filter(|p| is_related(session_id, &tasks, &p.id, p.linked_tasks()))
        .map(|p| Checkout {
            id: p.id.clone(),
            name: p.name.clone(),
            path: PathBuf::from(&p.path),
        })
        .collect();
    if out.is_empty() {
        out.push(Checkout {
            id: session.id.clone(),
            name: session.name.clone(),
            path: PathBuf::from(&session.path),
        });
    }
    Ok(out)
}

/// The checkout asked for, or the only one. Several and none asked is an
/// error naming them.
pub(crate) fn pick(list: Vec<Checkout>, asked: Option<&str>) -> Result<Checkout, String> {
    if let Some(asked) = asked.map(str::trim).filter(|a| !a.is_empty()) {
        return list
            .iter()
            .find(|c| c.id == asked || c.name == asked)
            .cloned()
            .ok_or_else(|| {
                format!(
                    "checkout `{asked}` is not one of this session's: {}",
                    names(&list)
                )
            });
    }
    match list.len() {
        1 => Ok(list.into_iter().next().expect("one")),
        _ => Err(format!(
            "this session has several checkouts; say which (checkout_id): {}",
            names(&list)
        )),
    }
}

fn names(list: &[Checkout]) -> String {
    list.iter()
        .map(|c| format!("{} ({})", c.name, c.id))
        .collect::<Vec<_>>()
        .join(", ")
}

/// How a checkout is run ([`test_env::choose`]): its `okena.yaml`
/// `test_env:`, else the spec okena's detection session proposed for its
/// repository, else a guess. `None` when none says. A broken `okena.yaml` is
/// an error rather than a guess.
pub(crate) fn load_spec(path: &Path) -> Result<Option<(TestEnvSpec, Source)>, String> {
    load_spec_in(path, store_dir().as_deref())
}

/// [`load_spec`] with the folder detected specs are kept in.
pub(crate) fn load_spec_in(
    path: &Path,
    store: Option<&Path>,
) -> Result<Option<(TestEnvSpec, Source)>, String> {
    let config = load_project_config(&path.to_string_lossy()).map_err(|e| e.to_string())?;
    let proposed = match store {
        Some(dir) => read_stored(dir, &repo_of(path).key)?.map(|s| s.test_env),
        None => None,
    };
    Ok(test_env::choose(
        config.and_then(|c| c.test_env),
        proposed,
        || test_env::detect(|file| std::fs::read_to_string(path.join(file)).ok()),
    ))
}

// ─── The repository, and what okena keeps for it ─────────────────────────────

/// The repository a checkout belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Repo {
    /// [`test_env::repo_key`].
    pub key: String,
    /// The main checkout: where the detection session runs, and the
    /// `okena.yaml` "Save" writes.
    pub root: PathBuf,
    /// The main checkout's directory name.
    pub name: String,
}

pub(crate) fn repo_of(path: &Path) -> Repo {
    let root = okena_git::repository::get_repo_common_dir(path)
        .filter(|dir| dir.file_name().is_some_and(|n| n == ".git"))
        .and_then(|dir| dir.parent().map(Path::to_path_buf))
        .or_else(|| okena_git::repository::get_repo_root(path))
        .unwrap_or_else(|| path.to_path_buf());
    let github = okena_git::repository::github_origin_key(&root);
    Repo {
        key: test_env::repo_key(github.as_deref(), &root.to_string_lossy()),
        name: root
            .file_name()
            .map(|n| n.to_string_lossy().into_owned())
            .unwrap_or_else(|| "repository".into()),
        root,
    }
}

/// The profile's folder of detected specs, one YAML file per repository.
pub(crate) fn store_dir() -> Option<PathBuf> {
    okena_core::profiles::try_current().map(|p| p.root.join("test-envs"))
}

pub(crate) fn read_stored(
    dir: &Path,
    repo: &str,
) -> Result<Option<test_env::StoredTestEnv>, String> {
    let file = dir.join(test_env::stored_file_name(repo));
    let text = match std::fs::read_to_string(&file) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    let stored: test_env::StoredTestEnv =
        serde_yaml_ng::from_str(&text).map_err(|e| format!("{}: {e}", file.display()))?;
    // Two keys may slug to one file name; the one written last owns it.
    Ok((stored.repo == repo).then_some(stored))
}

fn write_stored(dir: &Path, stored: &test_env::StoredTestEnv) -> Result<PathBuf, String> {
    std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    let file = dir.join(test_env::stored_file_name(&stored.repo));
    let yaml = serde_yaml_ng::to_string(stored).map_err(|e| e.to_string())?;
    let text = format!(
        "# How okena runs {} for testing: proposed by its test-env detection session.\n\
         # okena.yaml's test_env: wins over this file. See\n\
         # docs/reference/test-environments.md in okena.\n{yaml}",
        stored.repo
    );
    let tmp = file.with_extension("yaml.tmp");
    std::fs::write(&tmp, text).map_err(|e| format!("{}: {e}", tmp.display()))?;
    std::fs::rename(&tmp, &file).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(file)
}

/// A proposal's YAML: the `test_env:` block, or a whole `okena.yaml`.
pub(crate) fn parse_proposal(text: &str) -> Result<TestEnvSpec, String> {
    let value: serde_yaml_ng::Value =
        serde_yaml_ng::from_str(text).map_err(|e| format!("not YAML: {e}"))?;
    let value = match value.get("test_env") {
        Some(inner) => inner.clone(),
        None => value,
    };
    serde_yaml_ng::from_value(value).map_err(|e| format!("not a test_env: {e}"))
}

/// Check a detection session's proposal and keep it for the repository.
/// `config` may be left out to only finish (`done`) or say what was verified.
/// The error is every problem found, so the session can fix them at once.
#[allow(clippy::too_many_arguments)]
pub(crate) fn propose(
    dir: &Path,
    repo: &Repo,
    session_id: &str,
    config: Option<&str>,
    done: bool,
    verified: Vec<String>,
    notes: Option<String>,
) -> Result<(test_env::StoredTestEnv, PathBuf), Vec<String>> {
    let earlier = read_stored(dir, &repo.key).map_err(|e| vec![e])?;
    let spec = match (config.map(str::trim).filter(|c| !c.is_empty()), &earlier) {
        (Some(text), _) => parse_proposal(text).map_err(|e| vec![e])?,
        (None, Some(earlier)) => earlier.test_env.clone(),
        (None, None) => return Err(vec!["no config: propose the test_env YAML first".into()]),
    };
    let problems = test_env::validate(&spec, |dir| repo.root.join(dir).is_dir());
    if !problems.is_empty() {
        return Err(problems);
    }
    let changed = earlier.as_ref().is_none_or(|e| e.test_env != spec);
    let stored = test_env::StoredTestEnv {
        repo: repo.key.clone(),
        updated_at: now_millis(),
        session: Some(session_id.to_string()),
        // A new spec has not been run yet, whatever the old one was.
        verified: if verified.is_empty() && !changed {
            earlier
                .as_ref()
                .map(|e| e.verified.clone())
                .unwrap_or_default()
        } else {
            verified
        },
        notes: notes.or_else(|| earlier.as_ref().and_then(|e| e.notes.clone())),
        done,
        test_env: spec,
    };
    let file = write_stored(dir, &stored).map_err(|e| vec![e])?;
    Ok((stored, file))
}

/// Write the repository's detected spec into its main checkout's
/// `okena.yaml` as `test_env:`, keeping the file's other keys (not its
/// comments). Returns the file written.
pub(crate) fn save_to_okena_yaml(repo: &Repo, spec: &TestEnvSpec) -> Result<PathBuf, String> {
    let file = repo.root.join("okena.yaml");
    let mut doc = match std::fs::read_to_string(&file) {
        Ok(text) if !text.trim().is_empty() => {
            serde_yaml_ng::from_str::<serde_yaml_ng::Value>(&text)
                .map_err(|e| format!("{}: {e}", file.display()))?
        }
        Ok(_) => serde_yaml_ng::Value::Mapping(Default::default()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            serde_yaml_ng::Value::Mapping(Default::default())
        }
        Err(e) => return Err(format!("{}: {e}", file.display())),
    };
    let serde_yaml_ng::Value::Mapping(map) = &mut doc else {
        return Err(format!("{} is not a mapping", file.display()));
    };
    map.insert(
        serde_yaml_ng::Value::String("test_env".into()),
        serde_yaml_ng::to_value(spec).map_err(|e| e.to_string())?,
    );
    let text = serde_yaml_ng::to_string(&doc).map_err(|e| e.to_string())?;
    std::fs::write(&file, text).map_err(|e| format!("{}: {e}", file.display()))?;
    Ok(file)
}

// ─── Detection sessions ──────────────────────────────────────────────────────

/// A start waiting for a repository's detection to finish.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Waiting {
    pub session_id: String,
    pub checkout_id: Option<String>,
    pub backend: Option<String>,
}

/// Starts waiting on each repository's detection, by [`Repo::key`]. Lost
/// with the daemon: a restarted daemon's waiting records say so, and Start
/// works again once the detection is done.
static WAITING: std::sync::LazyLock<parking_lot::Mutex<HashMap<String, Vec<Waiting>>>> =
    std::sync::LazyLock::new(Default::default);

pub(crate) fn wait_for(repo: &str, waiting: Waiting) {
    let mut all = WAITING.lock();
    let list = all.entry(repo.to_string()).or_default();
    list.retain(|w| w.session_id != waiting.session_id || w.checkout_id != waiting.checkout_id);
    list.push(waiting);
}

fn forget_waiting(session_id: &str, checkout_id: &str) {
    for list in WAITING.lock().values_mut() {
        list.retain(|w| {
            w.session_id != session_id || w.checkout_id.as_deref().is_some_and(|c| c != checkout_id)
        });
    }
}

pub(crate) fn take_waiting(repo: &str) -> Vec<Waiting> {
    WAITING.lock().remove(repo).unwrap_or_default()
}

/// The open detection session of `repo`, as `(project id, name)`: one okena
/// opened for it that has not finished (`done`) since.
pub(crate) fn detecting(
    ws: &Workspace,
    repo: &str,
    stored: Option<&test_env::StoredTestEnv>,
) -> Option<(String, String)> {
    ws.data
        .projects
        .iter()
        .rev()
        .filter(|p| !p.is_closed())
        .filter(|p| {
            matches!(&p.agent_purpose,
                Some(okena_core::harness::AgentPurpose::TestEnvDetect { repo: r }) if r == repo)
        })
        .find(|p| !stored.is_some_and(|s| s.done && s.session.as_deref() == Some(p.id.as_str())))
        .map(|p| (p.id.clone(), p.name.clone()))
}

/// The gold example the detection brief shows.
pub(crate) const EXAMPLE: &str = include_str!("../../../docs/reference/examples/test-env-okena.yaml");

/// What the detection brief says okena runs today.
pub(crate) fn current_note(repo: &Repo, store: Option<&Path>) -> String {
    let fence = |spec: &TestEnvSpec| {
        format!(
            "```yaml\n{}```",
            serde_yaml_ng::to_string(spec).unwrap_or_default()
        )
    };
    let hint = load_project_config(&repo.root.to_string_lossy())
        .ok()
        .flatten()
        .and_then(|c| c.test_env)
        .and_then(|spec| spec.agent_hint)
        .filter(|h| !h.trim().is_empty())
        .map(|h| format!("\n\nThe repository's okena.yaml says: {}", h.trim()))
        .unwrap_or_default();
    let note = match load_spec_in(&repo.root, store) {
        Ok(Some((spec, Source::Config))) => format!(
            "The repository's okena.yaml already has this `test_env:`. Improve it where it \
             falls short, keep what works:\n\n{}",
            fence(&spec)
        ),
        Ok(Some((spec, Source::Proposed))) => format!(
            "An earlier detection proposed this. Improve it where it falls short, keep what \
             works:\n\n{}",
            fence(&spec)
        ),
        Ok(Some((spec, _))) => format!(
            "okena's own guess, from a package.json alone, is below. It is likely incomplete \
             (no backend, no shared backends, no health checks):\n\n{}",
            fence(&spec)
        ),
        Ok(None) => "okena has no guess for it.".to_string(),
        Err(e) => format!("The repository's okena.yaml does not parse: {e}"),
    };
    note + &hint
}

fn now_millis() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn branch_of(path: &Path) -> String {
    okena_git::repository::get_current_branch(path).unwrap_or_default()
}

/// Give the checkout a port per `(component, _)` of `requests`, beside the
/// ports it already holds, and return them by component.
fn assign_ports(
    ws: &mut Workspace,
    checkout_id: &str,
    components: &[String],
    range: PortRange,
    cx: &mut impl WorkspaceCx,
) -> Result<HashMap<String, u16>, String> {
    // A test environment's port kept from before outside today's range
    // (from when they shared the bottom of the worktree range) is given
    // again from the range.
    if let Some(project) = ws.data.projects.iter_mut().find(|p| p.id == checkout_id) {
        project.worktree_ports.retain(|p| {
            !p.name.starts_with(test_env::PORT_PREFIX) || (range.start..=range.end).contains(&p.port)
        });
    }
    let existing = ws
        .project(checkout_id)
        .map(|p| p.worktree_ports.clone())
        .unwrap_or_default();
    let mut specs: Vec<PortSpec> = existing
        .iter()
        .map(|p| PortSpec {
            name: p.name.clone(),
            env: p.env.clone(),
        })
        .collect();
    for component in components {
        let name = test_env::port_name(component);
        if !specs.iter().any(|s| s.name == name) {
            specs.push(PortSpec {
                name,
                env: test_env::port_export(component),
            });
        }
    }
    let items = ws.assign_worktree_ports(checkout_id, &specs, range, port_is_free, cx);
    let failed: Vec<String> = items
        .iter()
        .filter(|i| i.state == okena_workspace::worktree_setup::ItemState::Failed)
        .map(|i| format!("{}: {}", i.target, i.detail))
        .collect();
    if !failed.is_empty() {
        return Err(format!(
            "no port for the test environment: {}",
            failed.join("; ")
        ));
    }
    let held = ws
        .project(checkout_id)
        .map(|p| p.worktree_ports.clone())
        .unwrap_or_default();
    components
        .iter()
        .map(|component| {
            let name = test_env::port_name(component);
            held.iter()
                .find(|p| p.name == name)
                .map(|p| (component.clone(), p.port))
                .ok_or_else(|| format!("component `{component}` was given no port"))
        })
        .collect()
}

/// Keep `record` on the session and tell clients.
pub(crate) fn store(
    ws: &mut Workspace,
    session_id: &str,
    record: TestEnvRecord,
    cx: &mut impl WorkspaceCx,
) -> Result<(), String> {
    let project = ws
        .data
        .projects
        .iter_mut()
        .find(|p| p.id == session_id)
        .ok_or_else(|| format!("project not found: {session_id}"))?;
    let state = project.agent.get_or_insert_with(Default::default);
    test_env::upsert(&mut state.test_envs, record);
    ws.notify_data(cx);
    Ok(())
}

fn records(ws: &Workspace, session_id: &str) -> Vec<TestEnvRecord> {
    ws.project(session_id)
        .and_then(|p| p.agent.as_ref())
        .map(|a| a.test_envs.clone())
        .unwrap_or_default()
}

/// What starting on this machine decided, before anything is kept.
pub(crate) enum Started {
    /// The services run; this is the record.
    Running(TestEnvRecord),
    /// okena does not know how to run this checkout: detect it first.
    NeedsDetection(Checkout),
}

/// Start the session's environment on this machine. Reads `okena.yaml`
/// (small), assigns ports under the workspace lock and hands the services to
/// `start_services` (the checkout's id and the definitions). Does not store the record: the caller does,
/// after it has sent the agent its instruction when there is one.
#[allow(clippy::too_many_arguments)]
pub(crate) fn start_on_machine(
    workspace: &parking_lot::Mutex<Workspace>,
    session_id: &str,
    checkout_id: Option<&str>,
    backend: Option<&str>,
    range: PortRange,
    settings: &TestEnvSettings,
    workspace_cx: &mut impl WorkspaceCx,
    start_services: impl FnOnce(&str, Vec<ServiceDefinition>) -> Result<(), String>,
) -> Result<Started, String> {
    let checkout = pick(checkouts(&workspace.lock(), session_id)?, checkout_id)?;
    let spec = load_spec(&checkout.path)?;
    let host = settings.host();
    let mut record = TestEnvRecord {
        checkout_id: checkout.id.clone(),
        target: Target::Machine,
        updated_at: now_millis(),
        ..TestEnvRecord::default()
    };

    let Some((spec, source)) = spec.filter(|(s, _)| !s.components.is_empty()) else {
        return Ok(Started::NeedsDetection(checkout));
    };

    let problems = test_env::problems(&spec);
    if !problems.is_empty() {
        let from = match source {
            Source::Proposed => "the detected test_env",
            _ => "test_env in okena.yaml",
        };
        return Err(format!("{from}: {}", problems.join("; ")));
    }
    let backend = test_env::resolve_backend(&spec, backend)?;
    let components: Vec<String> = test_env::port_requests(&spec, &backend)
        .into_iter()
        .map(|(component, _)| component)
        .collect();
    let ports = assign_ports(
        &mut workspace.lock(),
        &checkout.id,
        &components,
        range,
        workspace_cx,
    )?;
    let vars = Vars {
        host,
        bind_host: settings.bind_host(),
        checkout: checkout.path.to_string_lossy().into_owned(),
        branch: branch_of(&checkout.path),
        ports: ports.into_iter().collect(),
        backend: backend.clone(),
        custom: test_env::custom_vars(&spec, &backend),
        ..Vars::default()
    };
    let planned = test_env::plan(&spec, &vars)?;
    let definitions = definitions(&planned);
    start_services(&checkout.id, definitions)?;

    record.source = source;
    record.state = EnvState::Running;
    record.backend = backend.clone();
    record.services = planned.iter().map(|c| c.service_name.clone()).collect();
    record.links = test_env::links_of(&planned, &backend);
    Ok(Started::Running(record))
}

/// The service each planned component runs as.
pub(crate) fn definitions(planned: &[test_env::PlannedComponent]) -> Vec<ServiceDefinition> {
    planned
        .iter()
        .map(|c| {
            let mut env: HashMap<String, String> = c.env.clone().into_iter().collect();
            env.insert("OKENA_TEST_ENV".to_string(), c.name.clone());
            ServiceDefinition {
                name: c.service_name.clone(),
                command: c.command.clone(),
                cwd: c.cwd.clone(),
                env,
                auto_start: false,
                restart_on_crash: false,
                restart_delay_ms: 1000,
            }
        })
        .collect()
}

/// Stop the session's environment of one checkout and target. A preview is
/// only forgotten: it is the repository's to tear down.
pub(crate) fn stop(
    ws: &mut Workspace,
    session_id: &str,
    checkout_id: Option<&str>,
    target: Target,
    stop_services: impl FnOnce(&str, &[String]),
    cx: &mut impl WorkspaceCx,
) -> Result<TestEnvRecord, String> {
    let all = records(ws, session_id);
    let mut matching = all
        .iter()
        .filter(|r| r.target == target && checkout_id.is_none_or(|id| r.checkout_id == id));
    let found = match (matching.next(), matching.next()) {
        (Some(one), None) => one.clone(),
        (None, _) => return Err("no test environment to stop".to_string()),
        (Some(_), Some(_)) => {
            return Err(
                "this session has several test environments; say which (checkout_id)".into(),
            );
        }
    };
    let found_waiting = found.state == EnvState::WaitingForAgent;
    if target == Target::Machine {
        stop_services(&found.checkout_id, &found.services);
    }
    let mut record = found;
    record.state = EnvState::Stopped;
    record.updated_at = now_millis();
    if record.source == Source::Agent || record.source == Source::Agentic {
        record.detail = Some("the agent started it; ask it to stop the process".into());
    }
    if found_waiting {
        // It was waiting on a detection: the detection goes on, the start
        // does not.
        forget_waiting(session_id, &record.checkout_id);
        record.detail = None;
    }
    store(ws, session_id, record.clone(), cx)?;
    Ok(record)
}

/// An agent's own environment: a link on the session, for the checkout it
/// names, else the one waiting for it, else the only one.
#[allow(clippy::too_many_arguments)]
pub(crate) fn report(
    ws: &mut Workspace,
    session_id: &str,
    url: &str,
    label: Option<&str>,
    checkout_id: Option<&str>,
    role: Option<&str>,
    tags: Vec<String>,
    description: Option<&str>,
    cx: &mut impl WorkspaceCx,
) -> Result<TestEnvRecord, String> {
    let url = url.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err(format!("`{url}` is not an http(s) URL"));
    }
    let existing = records(ws, session_id);
    let waiting = existing
        .iter()
        .find(|r| r.target == Target::Machine && r.state == EnvState::WaitingForAgent);
    let checkout_id = match (checkout_id, waiting) {
        (Some(id), _) => pick(checkouts(ws, session_id)?, Some(id))?.id,
        (None, Some(waiting)) => waiting.checkout_id.clone(),
        (None, None) => pick(checkouts(ws, session_id)?, None)?.id,
    };
    let mut record = existing
        .into_iter()
        .find(|r| r.checkout_id == checkout_id && r.target == Target::Machine)
        .filter(|r| r.state != EnvState::Stopped)
        .unwrap_or_else(|| TestEnvRecord {
            checkout_id: checkout_id.clone(),
            target: Target::Machine,
            ..TestEnvRecord::default()
        });
    if record.source != Source::Config && record.source != Source::Detected
        || record.services.is_empty()
    {
        record.source = Source::Agent;
    }
    let role = role.map(str::trim).filter(|r| !r.is_empty());
    let label = label
        .map(str::trim)
        .filter(|l| !l.is_empty())
        .map(str::to_string)
        .unwrap_or_else(|| match role {
            Some("api") => "API".into(),
            Some("preview") => "Preview".into(),
            _ => "Web".into(),
        });
    record.links.retain(|l| l.url != url);
    record.links.push(Link {
        label,
        url: url.to_string(),
        role: Some(role.unwrap_or("web").to_string()),
        tags: tags
            .into_iter()
            .map(|t| t.trim().to_string())
            .filter(|t| !t.is_empty())
            .collect(),
        description: description
            .map(str::trim)
            .filter(|d| !d.is_empty())
            .map(str::to_string),
        health: None,
    });
    record.state = EnvState::Running;
    record.detail = None;
    record.updated_at = now_millis();
    store(ws, session_id, record.clone(), cx)?;
    Ok(record)
}

/// The status reply: each environment with its services' state, and what
/// each checkout offers. Reads `okena.yaml` and the profile's detected
/// specs; probes nothing ([`annotate_health`] does, after the locks are let
/// go).
pub(crate) fn status(
    ws: &Workspace,
    sm: &ServiceManager,
    session_id: &str,
) -> Result<Value, String> {
    status_in(ws, sm, session_id, store_dir().as_deref())
}

pub(crate) fn status_in(
    ws: &Workspace,
    sm: &ServiceManager,
    session_id: &str,
    store: Option<&Path>,
) -> Result<Value, String> {
    let list = checkouts(ws, session_id)?;
    let environments: Vec<Value> = records(ws, session_id)
        .into_iter()
        .map(|record| {
            let services: Vec<Value> = sm
                .services_for_project(&record.checkout_id)
                .into_iter()
                .filter(|s| record.services.contains(&s.definition.name))
                .map(|s| serde_json::to_value(s.to_api()).unwrap_or(Value::Null))
                .collect();
            let mut value = serde_json::to_value(&record).unwrap_or(Value::Null);
            value["service_status"] = Value::Array(services);
            value
        })
        .collect();
    Ok(json!({ "environments": environments, "checkouts": offers(ws, &list, store) }))
}

/// What each checkout offers: its modes in words, its config, who is
/// detecting it.
fn offers(ws: &Workspace, list: &[Checkout], store: Option<&Path>) -> Vec<Value> {
    list.iter()
        .map(|c| {
            let repo = repo_of(&c.path);
            let stored = store.and_then(|dir| read_stored(dir, &repo.key).ok().flatten());
            let detecting = detecting(ws, &repo.key, stored.as_ref());
            let spec = load_spec_in(&c.path, store);
            let (modes, preview_summary, config) = match &spec {
                Ok(Some((spec, source))) => (
                    test_env::backend_choices(spec)
                        .into_iter()
                        .map(|name| {
                            json!({
                                "name": name,
                                "label": test_env::mode_label(&name),
                                "summary": test_env::mode_summary(spec, &name),
                                "description": spec.backends.get(&name).and_then(|b| b.description.clone()),
                            })
                        })
                        .collect::<Vec<_>>(),
                    spec.preview.as_ref().map(test_env::preview_summary),
                    json!({
                        "source": source,
                        // Where it is kept: the checkout's okena.yaml, or
                        // okena's file for the repository. None for a guess.
                        "path": match source {
                            Source::Config => Some(c.path.join("okena.yaml")),
                            Source::Proposed => store.map(|dir| {
                                dir.join(test_env::stored_file_name(&repo.key))
                            }),
                            _ => None,
                        },
                        "yaml": serde_yaml_ng::to_string(spec).unwrap_or_default(),
                    }),
                ),
                _ => (Vec::new(), None, Value::Null),
            };
            let (backends, default_backend, preview, source, error) = match &spec {
                Ok(Some((spec, source))) => (
                    test_env::backend_choices(spec)
                        .into_iter()
                        .map(|name| {
                            let description = spec
                                .backends
                                .get(&name)
                                .and_then(|b| b.description.clone());
                            json!({ "name": name, "description": description })
                        })
                        .collect::<Vec<_>>(),
                    test_env::resolve_backend(spec, None).ok(),
                    spec.preview.is_some(),
                    Some(*source),
                    None,
                ),
                Ok(None) => (Vec::new(), None, false, None, None),
                Err(e) => (Vec::new(), None, false, None, Some(e.clone())),
            };
            json!({
                "checkout_id": c.id,
                "name": c.name,
                "path": c.path,
                "repo": repo.key,
                "backends": backends,
                "default_backend": default_backend,
                "preview": preview,
                // `null`: okena does not know how to run it yet; a start
                // detects it first.
                "source": source,
                "error": error,
                // okena's detection session working on it, when one is.
                "detecting": detecting.map(|(id, name)| json!({ "session_id": id, "name": name })),
                "verified": stored.as_ref().map(|s| s.verified.clone()).unwrap_or_default(),
                "notes": stored.as_ref().and_then(|s| s.notes.clone()),
                // Each mode in words, for the Start group.
                "modes": modes,
                "preview_summary": preview_summary,
                "config": config,
                // Filled by `annotate_requirements`, off the locks.
                "requirements": [],
            })
        })
        .collect()
}

/// Runs a requirement's check: `Some(passed)`, or `None` when it could not
/// tell (it did not start, or took too long).
pub(crate) trait Checker {
    fn run(&self, cwd: &Path, command: &str) -> Option<bool>;
}

/// The person's login shell, so the check sees the `PATH` their terminals
/// do (a daemon started from the Dock does not).
pub(crate) struct ShellChecker;

impl Checker for ShellChecker {
    fn run(&self, cwd: &Path, command: &str) -> Option<bool> {
        let shell = std::env::var("SHELL").unwrap_or_else(|_| "/bin/sh".into());
        let mut cmd = okena_core::process::command(&shell);
        cmd.args(["-lc", command])
            .current_dir(cwd)
            .stdin(std::process::Stdio::null());
        okena_core::process::safe_output_with_timeout(&mut cmd, std::time::Duration::from_secs(8))
            .ok()
            .map(|out| out.status.success())
    }
}

/// Command checks, kept a minute: the panel asks every few seconds, and a
/// `gcloud` call takes one.
static CHECKS: std::sync::LazyLock<parking_lot::Mutex<HashMap<CheckKey, CheckResult>>> =
    std::sync::LazyLock::new(Default::default);

/// A check: the checkout it ran in, and the command.
type CheckKey = (PathBuf, String);
/// When a check ran, and what it said.
type CheckResult = (std::time::Instant, Option<bool>);

fn cached_check(checker: &dyn Checker, cwd: &Path, command: &str) -> Option<bool> {
    let key = (cwd.to_path_buf(), command.to_string());
    if let Some((at, result)) = CHECKS.lock().get(&key)
        && at.elapsed() < std::time::Duration::from_secs(60)
    {
        return *result;
    }
    let result = checker.run(cwd, command);
    CHECKS
        .lock()
        .insert(key, (std::time::Instant::now(), result));
    result
}

/// Whether `requirement` holds for the checkout at `cwd`.
pub(crate) fn check_requirement(
    requirement: &test_env::Requirement,
    cwd: &Path,
    checker: &dyn Checker,
) -> test_env::RequirementState {
    use test_env::RequirementState::{Met, Missing, Unknown};
    let from = |ok: Option<bool>| match ok {
        Some(true) => Met,
        Some(false) => Missing,
        None => Unknown,
    };
    if let Some(file) = requirement
        .file
        .as_deref()
        .map(str::trim)
        .filter(|f| !f.is_empty())
    {
        // A symlinked folder (node_modules) counts.
        return if cwd.join(file).exists() {
            Met
        } else {
            Missing
        };
    }
    if let Some(program) = requirement.program.as_deref().map(str::trim) {
        let plain = !program.is_empty()
            && program
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || "._-+".contains(c));
        if !plain {
            return Unknown;
        }
        return from(cached_check(checker, cwd, &format!("command -v {program}")));
    }
    match requirement
        .command
        .as_deref()
        .map(str::trim)
        .filter(|c| !c.is_empty())
    {
        Some(command) => from(cached_check(checker, cwd, command)),
        None => Unknown,
    }
}

/// Put each checkout's requirements, checked, on a [`status`] reply:
/// `requirements: [{label, modes, state, hint}]`. Runs commands: call it with
/// no lock held.
pub(crate) fn annotate_requirements(
    status: &mut Value,
    store: Option<&Path>,
    checker: &dyn Checker,
) {
    let Some(offers) = status["checkouts"].as_array_mut() else {
        return;
    };
    for offer in offers {
        let Some(path) = offer["path"].as_str().map(PathBuf::from) else {
            continue;
        };
        let Ok(Some((spec, _))) = load_spec_in(&path, store) else {
            continue;
        };
        let checked: Vec<Value> = spec
            .requires
            .iter()
            .map(|r| {
                json!({
                    "label": r.label,
                    "modes": r.modes,
                    "state": check_requirement(r, &path, checker),
                    "hint": r.hint,
                })
            })
            .collect();
        offer["requirements"] = Value::Array(checked);
    }
}

/// Whether a link answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Health {
    Up,
    Down,
}


/// Ask a link's health target ([`test_env::PlannedComponent::health`]):
/// `tcp://host:port` is up when the port accepts a connection,
/// `http://host:port/path` when it answers 2xx or 3xx. Blocking, bounded by
/// `timeout` per step.
pub(crate) fn probe(target: &str, timeout: std::time::Duration) -> Health {
    use std::io::{Read, Write};
    use std::net::{TcpStream, ToSocketAddrs};
    let (tcp, rest) = if let Some(rest) = target.strip_prefix("tcp://") {
        (true, rest)
    } else if let Some(rest) = target.strip_prefix("http://") {
        (false, rest)
    } else {
        return Health::Down;
    };
    let (authority, path) = match rest.find('/') {
        Some(i) => (&rest[..i], &rest[i..]),
        None => (rest, "/"),
    };
    let Some(addr) = authority.to_socket_addrs().ok().and_then(|mut a| a.next()) else {
        return Health::Down;
    };
    let Ok(mut stream) = TcpStream::connect_timeout(&addr, timeout) else {
        return Health::Down;
    };
    if tcp {
        return Health::Up;
    }
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let request = format!("GET {path} HTTP/1.0\r\nHost: {authority}\r\nConnection: close\r\n\r\n");
    if stream.write_all(request.as_bytes()).is_err() {
        return Health::Down;
    }
    let mut head = [0u8; 32];
    let mut read = 0;
    while read < 12 {
        match stream.read(&mut head[read..]) {
            Ok(0) | Err(_) => break,
            Ok(n) => read += n,
        }
    }
    let line = String::from_utf8_lossy(&head[..read]);
    let code: Option<u16> = line.split_whitespace().nth(1).and_then(|c| c.parse().ok());
    match code {
        Some(code) if (200..400).contains(&code) => Health::Up,
        _ => Health::Down,
    }
}

/// Since when each probe target has not answered, kept across status asks
/// so "not responding" means "for a while", not "on one probe".
static DOWN_SINCE: std::sync::LazyLock<parking_lot::Mutex<HashMap<String, std::time::Instant>>> =
    std::sync::LazyLock::new(Default::default);

/// Probe every address of every running environment on this machine (its
/// `health` target, else its port, [`test_env::probe_target`]) and put
/// `health_status: "up" | "down"` and `down_for_ms` on each link of a
/// [`status`] reply, then `liveness` on each environment: how it really
/// stands ([`test_env::liveness`]), from its services and those answers.
pub(crate) fn annotate_health(status: &mut Value, probe: impl Fn(&str) -> Health) {
    let mut down_since = DOWN_SINCE.lock();
    annotate_health_with(status, probe, &mut down_since, std::time::Instant::now());
}

pub(crate) fn annotate_health_with(
    status: &mut Value,
    probe: impl Fn(&str) -> Health,
    down_since: &mut HashMap<String, std::time::Instant>,
    now: std::time::Instant,
) {
    let Some(environments) = status["environments"].as_array_mut() else {
        return;
    };
    for env in environments {
        let probed = env["state"] == json!("running") && env["target"] != json!("preview");
        let mut health: Vec<Option<test_env::HealthSeen>> = Vec::new();
        if let Some(links) = env["links"].as_array_mut() {
            for link in links {
                let parsed: Link = serde_json::from_value(link.clone()).unwrap_or_default();
                let target = probed.then(|| test_env::probe_target(&parsed)).flatten();
                let Some(target) = target else {
                    health.push(None);
                    continue;
                };
                let seen = match probe(&target) {
                    Health::Up => {
                        down_since.remove(&target);
                        test_env::HealthSeen {
                            up: true,
                            down_for_ms: 0,
                        }
                    }
                    Health::Down => {
                        let since = *down_since.entry(target).or_insert(now);
                        test_env::HealthSeen {
                            up: false,
                            down_for_ms: now.saturating_duration_since(since).as_millis() as u64,
                        }
                    }
                };
                link["health_status"] = json!(if seen.up { "up" } else { "down" });
                link["down_for_ms"] = json!(seen.down_for_ms);
                health.push(Some(seen));
            }
        }
        let record: TestEnvRecord = serde_json::from_value(env.clone()).unwrap_or_default();
        let services: Vec<test_env::ServiceSeen> = env["service_status"]
            .as_array()
            .map(|list| {
                list.iter()
                    .map(|s| test_env::ServiceSeen {
                        status: s["status"].as_str().unwrap_or_default().to_string(),
                        exit_code: s["exit_code"].as_u64().map(|c| c as u32),
                    })
                    .collect()
            })
            .unwrap_or_default();
        let liveness = test_env::liveness(&record, &services, &health);
        env["liveness"] = json!(liveness.label());
        if let test_env::Liveness::Crashed {
            exit_code: Some(code),
        } = liveness
        {
            env["exit_code"] = json!(code);
        }
    }
}

/// Stop okena's own environments after a restart: their processes went with
/// the old daemon ([`test_env::settle_after_restart`]). Run once, on start.
pub(crate) fn settle_after_restart(ws: &mut Workspace) -> bool {
    let now = now_millis();
    let mut changed = false;
    for project in ws.data.projects.iter_mut() {
        if let Some(agent) = project.agent.as_mut() {
            changed |= test_env::settle_after_restart(&mut agent.test_envs, now);
        }
    }
    changed
}

/// Take a session's environment off its panel, stopping its services first.
pub(crate) fn remove(
    ws: &mut Workspace,
    session_id: &str,
    checkout_id: &str,
    target: Target,
    cx: &mut impl WorkspaceCx,
) -> Result<(), String> {
    let project = ws
        .data
        .projects
        .iter_mut()
        .find(|p| p.id == session_id)
        .ok_or_else(|| format!("no session {session_id}"))?;
    let agent = project
        .agent
        .as_mut()
        .ok_or_else(|| format!("{session_id} is not an agent session"))?;
    let before = agent.test_envs.len();
    agent
        .test_envs
        .retain(|r| !(r.checkout_id == checkout_id && r.target == target));
    if agent.test_envs.len() == before {
        return Err("no such test environment".to_string());
    }
    forget_waiting(session_id, checkout_id);
    ws.notify_data(cx);
    Ok(())
}

// ─── Preview deployments ─────────────────────────────────────────────────────

/// `gh`, behind a seam so tests run without GitHub.
pub(crate) trait Gh {
    fn run(&self, args: &[&str], cwd: &Path) -> Result<String, String>;
}

/// The machine's `gh`, under whatever account it is logged in as.
pub(crate) struct SystemGh;

impl Gh for SystemGh {
    fn run(&self, args: &[&str], cwd: &Path) -> Result<String, String> {
        crate::automations::gh::run(args, Some(cwd))
    }
}

/// What GitHub says of a branch's pull request.
#[derive(Debug, Default)]
struct PrSeen {
    number: Option<u32>,
    head: Option<String>,
    comments: Vec<String>,
}

fn pr_of(gh: &dyn Gh, root: &Path, branch: &str) -> PrSeen {
    let Ok(out) = gh.run(
        &["pr", "view", branch, "--json", "number,headRefOid,comments"],
        root,
    ) else {
        return PrSeen::default();
    };
    let Ok(json) = serde_json::from_str::<Value>(&out) else {
        return PrSeen::default();
    };
    PrSeen {
        number: json.get("number").and_then(Value::as_u64).map(|n| n as u32),
        head: json
            .get("headRefOid")
            .and_then(Value::as_str)
            .map(str::to_string),
        comments: json
            .get("comments")
            .and_then(Value::as_array)
            .map(|list| {
                list.iter()
                    .filter_map(|c| c.get("body").and_then(Value::as_str).map(str::to_string))
                    .collect()
            })
            .unwrap_or_default(),
    }
}

fn deployments(gh: &dyn Gh, root: &Path, repo: &str, branch: &str) -> Vec<DeploymentSeen> {
    let path = format!("repos/{repo}/deployments?ref={branch}&per_page=10");
    let Ok(out) = gh.run(&["api", &path], root) else {
        return Vec::new();
    };
    let list: Vec<Value> = serde_json::from_str(&out).unwrap_or_default();
    list.iter()
        .filter_map(|d| {
            let id = d.get("id")?.as_u64()?;
            let environment = d.get("environment")?.as_str()?.to_string();
            let path = format!("repos/{repo}/deployments/{id}/statuses?per_page=5");
            let statuses: Vec<Value> = gh
                .run(&["api", &path], root)
                .ok()
                .and_then(|s| serde_json::from_str(&s).ok())
                .unwrap_or_default();
            Some(DeploymentSeen {
                environment,
                statuses: statuses
                    .iter()
                    .filter_map(|s| {
                        Some((
                            s.get("state")?.as_str()?.to_string(),
                            s.get("environment_url")
                                .and_then(Value::as_str)
                                .map(str::to_string),
                        ))
                    })
                    .collect(),
            })
        })
        .collect()
}

/// Ask for a preview of the checkout's branch (when `request`) and read
/// where it is. Blocking: run it on the blocking pool. Never fails: a
/// failure is a `Failed` record whose `detail` says why.
pub(crate) fn preview(
    gh: &dyn Gh,
    spec: &TestEnvSpec,
    checkout: &Checkout,
    request: bool,
) -> TestEnvRecord {
    let mut record = TestEnvRecord {
        checkout_id: checkout.id.clone(),
        target: Target::Preview,
        source: Source::Config,
        updated_at: now_millis(),
        ..TestEnvRecord::default()
    };
    let fail = |mut record: TestEnvRecord, why: String| {
        record.state = EnvState::Failed;
        record.detail = Some(why);
        record
    };
    let Some(preview) = &spec.preview else {
        return fail(record, "okena.yaml has no test_env.preview".to_string());
    };
    let root = checkout.path.as_path();
    let repo = match gh.run(
        &[
            "repo",
            "view",
            "--json",
            "nameWithOwner",
            "-q",
            ".nameWithOwner",
        ],
        root,
    ) {
        Ok(repo) if !repo.trim().is_empty() => repo.trim().to_string(),
        Ok(_) => return fail(record, "gh found no GitHub repository here".into()),
        Err(e) => return fail(record, format!("gh repo view: {e}")),
    };
    let branch = branch_of(root);
    if branch.is_empty() {
        return fail(record, "the checkout is not on a branch".into());
    }
    let pr = pr_of(gh, root, &branch);
    let vars = Vars {
        branch: branch.clone(),
        pr: pr.number,
        custom: spec.vars.clone(),
        ..Vars::default()
    };
    if request {
        match test_env::preview_request_args(preview, &repo, &vars) {
            Ok(Some(args)) => {
                let args: Vec<&str> = args.iter().map(String::as_str).collect();
                if let Err(e) = gh.run(&args, root) {
                    return fail(record, format!("gh {}: {e}", args[..2].join(" ")));
                }
            }
            Ok(None) => {}
            Err(e) => return fail(record, e),
        }
    }

    // Where it is: the PR's comment, else a deployment, else the address
    // the spec says it will have.
    if let Some(seen) = test_env::preview_from_comments(preview, &pr.comments, pr.head.as_deref()) {
        record.state = if seen.current {
            EnvState::Running
        } else {
            EnvState::Deploying
        };
        if !seen.current {
            record.detail =
                Some("the preview shown is of an earlier commit; a new one is on its way".into());
        }
        record.links.push(preview_link("Preview", seen.url));
        return record;
    }
    if preview.environment.is_some()
        && let Some(url) =
            test_env::preview_url_from_deployments(preview, &deployments(gh, root, &repo, &branch))
    {
        record.state = EnvState::Running;
        record.links.push(preview_link("Preview", url));
        return record;
    }
    record.state = EnvState::Deploying;
    record.detail = Some(if request {
        "asked GitHub for a preview; its address shows once it is deployed".into()
    } else {
        "no preview deployed yet".into()
    });
    if let Some(url) = preview
        .url
        .as_deref()
        .and_then(|u| test_env::render(u, &vars, None).ok())
    {
        record
            .links
            .push(preview_link("Preview (once deployed)", url));
    }
    record
}

fn preview_link(label: &str, url: String) -> Link {
    Link {
        label: label.into(),
        url,
        role: Some("preview".into()),
        description: Some(
            "The branch's preview deployment, built by the repository's workflow".into(),
        ),
        ..Link::default()
    }
}

/// Re-read every preview of the session (`TestEnvStatus { refresh }`).
pub(crate) fn refresh_previews(
    gh: &dyn Gh,
    previews: Vec<(Checkout, TestEnvSpec)>,
) -> Vec<TestEnvRecord> {
    previews
        .iter()
        .map(|(checkout, spec)| preview(gh, spec, checkout, false))
        .collect()
}

/// The preview records of the session, with the checkout and spec each
/// needs to be re-read. Reads `okena.yaml`.
pub(crate) fn previews_of(ws: &Workspace, session_id: &str) -> Vec<(Checkout, TestEnvSpec)> {
    let Ok(list) = checkouts(ws, session_id) else {
        return Vec::new();
    };
    records(ws, session_id)
        .into_iter()
        .filter(|r| r.target == Target::Preview)
        .filter_map(|r| list.iter().find(|c| c.id == r.checkout_id).cloned())
        .filter_map(|c| {
            let (spec, _) = load_spec(&c.path).ok().flatten()?;
            Some((c, spec))
        })
        .collect()
}

/// Start the session's test-env services on the service manager.
pub(crate) fn start_services(
    sm: &mut ServiceManager,
    checkout_id: &str,
    definitions: Vec<ServiceDefinition>,
    cx: &mut impl ServiceCx,
) -> Result<(), String> {
    sm.start_test_env_services(checkout_id, definitions, cx)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;

    struct FakeGh {
        answers: Vec<(&'static str, Result<String, String>)>,
        calls: RefCell<Vec<String>>,
    }

    impl Gh for FakeGh {
        fn run(&self, args: &[&str], _cwd: &Path) -> Result<String, String> {
            let line = args.join(" ");
            self.calls.borrow_mut().push(line.clone());
            self.answers
                .iter()
                .find(|(prefix, _)| line.starts_with(prefix))
                .map(|(_, answer)| answer.clone())
                .unwrap_or_else(|| Err(format!("unexpected gh {line}")))
        }
    }

    fn webapp_spec() -> TestEnvSpec {
        let yaml = include_str!("../../../docs/reference/examples/test-env-okena.yaml");
        let dir = tempfile::tempdir().expect("tempdir");
        std::fs::write(dir.path().join("okena.yaml"), yaml).expect("write");
        load_project_config(&dir.path().to_string_lossy())
            .expect("sample parses")
            .and_then(|c| c.test_env)
            .expect("test_env")
    }

    /// A git checkout on a branch, so `branch_of` has something to read.
    fn repo_on(branch: &str) -> (tempfile::TempDir, Checkout) {
        let dir = tempfile::tempdir().expect("tempdir");
        let git = |args: &[&str]| {
            let ok = std::process::Command::new("git")
                .args(args)
                .current_dir(dir.path())
                .output()
                .expect("git")
                .status
                .success();
            assert!(ok, "git {args:?}");
        };
        git(&["init", "-q", "-b", branch]);
        git(&[
            "-c",
            "user.email=t@t",
            "-c",
            "user.name=t",
            "commit",
            "-q",
            "--allow-empty",
            "-m",
            "x",
        ]);
        let checkout = Checkout {
            id: "wt".into(),
            name: "feat".into(),
            path: dir.path().to_path_buf(),
        };
        (dir, checkout)
    }

    #[test]
    fn a_preview_labels_the_pr_and_reads_the_sticky_comment() {
        let (_dir, checkout) = repo_on("feat/x");
        let gh = FakeGh {
            answers: vec![
                ("repo view", Ok("acme/webapp\n".into())),
                (
                    "pr view feat/x",
                    Ok(json!({
                        "number": 1234,
                        "headRefOid": "abc1234ffff",
                        "comments": [{"body": "<!-- preview-frontend -->\n### Frontend preview\n\n**https://pr-1234.preview.example.com** · commit `abc1234`"}]
                    })
                    .to_string()),
                ),
                ("pr edit 1234 --repo acme/webapp --add-label preview", Ok(String::new())),
            ],
            calls: RefCell::new(Vec::new()),
        };
        let record = preview(&gh, &webapp_spec(), &checkout, true);
        assert_eq!(record.state, EnvState::Running, "{:?}", record.detail);
        assert_eq!(
            record.links[0].url,
            "https://pr-1234.preview.example.com"
        );
        assert!(
            gh.calls
                .borrow()
                .iter()
                .any(|c| c.starts_with("pr edit 1234"))
        );
    }

    #[test]
    fn a_preview_not_yet_deployed_shows_the_address_it_will_have() {
        let (_dir, checkout) = repo_on("feat/y");
        let gh = FakeGh {
            answers: vec![
                ("repo view", Ok("acme/webapp".into())),
                (
                    "pr view",
                    Ok(json!({"number": 12, "headRefOid": "fff", "comments": []}).to_string()),
                ),
            ],
            calls: RefCell::new(Vec::new()),
        };
        // A refresh never asks again.
        let record = preview(&gh, &webapp_spec(), &checkout, false);
        assert_eq!(record.state, EnvState::Deploying);
        assert_eq!(
            record.links[0].url,
            "https://pr-12.preview.example.com"
        );
        assert!(!gh.calls.borrow().iter().any(|c| c.starts_with("pr edit")));
    }

    #[test]
    fn a_labelled_preview_without_a_pr_fails_saying_so() {
        let (_dir, checkout) = repo_on("feat/z");
        let gh = FakeGh {
            answers: vec![
                ("repo view", Ok("acme/webapp".into())),
                ("pr view", Err("no pull requests found".into())),
            ],
            calls: RefCell::new(Vec::new()),
        };
        let record = preview(&gh, &webapp_spec(), &checkout, true);
        assert_eq!(record.state, EnvState::Failed);
        assert!(record.detail.unwrap().contains("pull request"));
    }

    #[test]
    fn a_dispatched_workflow_runs_on_the_branch() {
        let (_dir, checkout) = repo_on("main");
        let spec = TestEnvSpec {
            preview: Some(okena_core::test_env::PreviewSpec {
                workflow: Some("preview.yml".into()),
                environment: Some("preview".into()),
                ..Default::default()
            }),
            ..TestEnvSpec::default()
        };
        let gh = FakeGh {
            answers: vec![
                ("repo view", Ok("acme/app".into())),
                ("pr view", Err("none".into())),
                (
                    "workflow run preview.yml --repo acme/app --ref main",
                    Ok(String::new()),
                ),
                (
                    "api repos/acme/app/deployments?",
                    Ok(json!([{"id": 9, "environment": "preview"}]).to_string()),
                ),
                (
                    "api repos/acme/app/deployments/9/statuses",
                    Ok(
                        json!([{"state": "success", "environment_url": "https://main.acme.dev"}])
                            .to_string(),
                    ),
                ),
            ],
            calls: RefCell::new(Vec::new()),
        };
        let record = preview(&gh, &spec, &checkout, true);
        assert_eq!(record.state, EnvState::Running, "{:?}", record.detail);
        assert_eq!(record.links[0].url, "https://main.acme.dev");
    }

    #[test]
    fn the_only_checkout_is_picked_and_several_need_naming() {
        let one = |id: &str| Checkout {
            id: id.into(),
            name: format!("n{id}"),
            path: PathBuf::from("/x"),
        };
        assert_eq!(pick(vec![one("a")], None).unwrap().id, "a");
        assert!(
            pick(vec![one("a"), one("b")], None)
                .unwrap_err()
                .contains("na (a)")
        );
        assert_eq!(pick(vec![one("a"), one("b")], Some("nb")).unwrap().id, "b");
        assert!(pick(vec![one("a")], Some("c")).is_err());
    }

    #[test]
    fn a_checkout_with_test_env_wins_over_detection_and_nothing_is_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        assert_eq!(load_spec(dir.path()).unwrap(), None);
        std::fs::write(
            dir.path().join("package.json"),
            r#"{"scripts":{"dev":"vite"}}"#,
        )
        .unwrap();
        assert_eq!(load_spec(dir.path()).unwrap().unwrap().1, Source::Detected);
        std::fs::write(
            dir.path().join("okena.yaml"),
            "test_env:\n  components:\n    - name: web\n      command: make dev\n",
        )
        .unwrap();
        let (spec, source) = load_spec(dir.path()).unwrap().unwrap();
        assert_eq!(source, Source::Config);
        assert_eq!(spec.components[0].command, "make dev");
        std::fs::write(dir.path().join("okena.yaml"), "test_env: [").unwrap();
        assert!(load_spec(dir.path()).is_err());
    }

    struct TestCx;

    impl WorkspaceCx for TestCx {
        fn notify(&mut self) {}
        fn refresh_views(&mut self) {}
        fn hook_runner(&self) -> Option<okena_hooks::HookRunner> {
            None
        }
        fn hook_monitor(&self) -> Option<okena_hooks::HookMonitor> {
            None
        }
    }

    const RANGE: PortRange = PortRange {
        start: 45710,
        end: 45790,
    };

    /// A session with no worktree of its own, rooted in `dir`.
    fn session_in(dir: &Path) -> parking_lot::Mutex<Workspace> {
        let mut data = okena_state::WorkspaceData::empty();
        data.projects = vec![
            serde_json::from_value(json!({
                "id": "s1", "name": "session", "path": dir.to_string_lossy(),
            }))
            .unwrap(),
        ];
        data.project_order = vec!["s1".to_string()];
        parking_lot::Mutex::new(Workspace::new(data))
    }

    fn devbox() -> TestEnvSettings {
        TestEnvSettings {
            host: Some("devbox-me-code".into()),
            bind_host: None,
            ports: None,
        }
    }

    #[test]
    fn a_port_kept_from_outside_the_range_is_given_again_and_others_are_kept() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("okena.yaml"),
            "test_env:\n  components:\n    - name: web\n      command: vite --port {{port}}\n      port_env: PORT\n",
        )
        .unwrap();
        let ws = session_in(dir.path());
        {
            let mut ws = ws.lock();
            let project = ws.data.projects.iter_mut().find(|p| p.id == "s1").unwrap();
            project.worktree_ports = vec![
                okena_core::worktree_setup::AssignedPort {
                    name: "test-env:web".into(),
                    env: "OKENA_TEST_ENV_PORT_WEB".into(),
                    port: 41000,
                },
                okena_core::worktree_setup::AssignedPort {
                    name: "backend".into(),
                    env: "BACKEND_PORT".into(),
                    port: 41000 + 1,
                },
            ];
        }
        let handed = RefCell::new(Vec::new());
        start_on_machine(&ws, "s1", None, None, RANGE, &devbox(), &mut TestCx, |_, defs| {
            handed.borrow_mut().push(defs);
            Ok(())
        })
        .unwrap();
        let port: u16 = handed.borrow()[0][0].env["PORT"].parse().unwrap();
        assert!((RANGE.start..=RANGE.end).contains(&port), "{port}");
        let ports = ws.lock().project("s1").unwrap().worktree_ports.clone();
        assert!(ports.iter().any(|p| p.name == "backend" && p.port == 41001));
        assert!(!ports.iter().any(|p| p.port == 41000));
    }

    #[test]
    fn a_configured_checkout_starts_its_services_on_their_own_ports_and_is_kept() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("okena.yaml"),
            include_str!("../../../docs/reference/examples/test-env-okena.yaml"),
        )
        .unwrap();
        let ws = session_in(dir.path());
        let handed = RefCell::new(Vec::new());
        let started = start_on_machine(
            &ws,
            "s1",
            None,
            Some("staging"),
            RANGE,
            &devbox(),
            &mut TestCx,
            |checkout, defs| {
                handed.borrow_mut().push((checkout.to_string(), defs));
                Ok(())
            },
        )
        .unwrap();
        let Started::Running(record) = started else {
            panic!("expected services");
        };
        let (checkout, defs) = handed.borrow_mut().remove(0);
        assert_eq!(checkout, "s1");
        let names: Vec<&str> = defs.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["test-env: api-proxy", "test-env: frontend"]);
        let proxy_port: u16 = defs[0].env["PORT"].parse().unwrap();
        let web_port: u16 = defs[1].env["PORT"].parse().unwrap();
        assert!(RANGE.start <= proxy_port && web_port <= RANGE.end);
        assert_ne!(proxy_port, web_port);
        assert_eq!(defs[1].env["APP_PORT_BACKEND"], proxy_port.to_string());
        assert_eq!(defs[0].env["TARGET"], "https://staging.example.com");
        assert_eq!(record.backend, "staging");
        assert_eq!(
            record.links[0].url,
            format!("http://devbox-me-code:{web_port}")
        );

        // The ports are the checkout's: a second start reuses them.
        store(&mut ws.lock(), "s1", record, &mut TestCx).unwrap();
        let again = start_on_machine(
            &ws,
            "s1",
            None,
            Some("staging"),
            RANGE,
            &devbox(),
            &mut TestCx,
            |_, defs| {
                assert_eq!(defs[1].env["PORT"], web_port.to_string());
                Ok(())
            },
        );
        assert!(again.is_ok());
        let exported: Vec<String> = ws
            .lock()
            .project("s1")
            .unwrap()
            .worktree_ports
            .iter()
            .map(|p| p.env.clone())
            .collect();
        assert!(
            exported.contains(&"OKENA_TEST_ENV_PORT_FRONTEND".to_string()),
            "{exported:?}"
        );

        // Stopping hands the services back and keeps the record, stopped.
        let stopped_names = RefCell::new(Vec::new());
        let record = stop(
            &mut ws.lock(),
            "s1",
            None,
            Target::Machine,
            |id, names| {
                stopped_names
                    .borrow_mut()
                    .push((id.to_string(), names.to_vec()));
            },
            &mut TestCx,
        )
        .unwrap();
        assert_eq!(record.state, EnvState::Stopped);
        assert_eq!(stopped_names.borrow()[0].1.len(), 2);
        assert!(
            stop(
                &mut ws.lock(),
                "s1",
                None,
                Target::Preview,
                |_, _| {},
                &mut TestCx
            )
            .is_err()
        );
    }

    #[test]
    fn a_checkout_okena_cannot_plan_needs_detection_and_an_agents_report_is_a_row() {
        let dir = tempfile::tempdir().unwrap();
        let ws = session_in(dir.path());
        let started = start_on_machine(
            &ws,
            "s1",
            None,
            None,
            RANGE,
            &devbox(),
            &mut TestCx,
            |_, _| panic!("nothing to start"),
        )
        .unwrap();
        let Started::NeedsDetection(checkout) = started else {
            panic!("expected detection");
        };
        assert_eq!(checkout.id, "s1");
        // Nothing was reserved or asked of the session's agent.
        assert!(ws.lock().project("s1").unwrap().worktree_ports.is_empty());

        assert!(
            report(
                &mut ws.lock(),
                "s1",
                "localhost:3000",
                None,
                None,
                None,
                Vec::new(),
                None,
                &mut TestCx
            )
            .is_err()
        );
        let record = report(
            &mut ws.lock(),
            "s1",
            "http://devbox-me-code:45711",
            None,
            None,
            Some("api"),
            vec!["staging".into(), " ".into()],
            Some("The API, run by the agent"),
            &mut TestCx,
        )
        .unwrap();
        assert_eq!(record.state, EnvState::Running);
        assert_eq!(record.source, Source::Agent);
        let link = &record.links[0];
        assert_eq!(link.label, "API");
        assert_eq!(link.role.as_deref(), Some("api"));
        assert_eq!(link.tags, ["staging"]);
        assert_eq!(
            link.description.as_deref(),
            Some("The API, run by the agent")
        );
        let kept = records(&ws.lock(), "s1");
        assert_eq!(kept.len(), 1);
    }

    /// A repository with `frontend/`, the way the detection session sees it.
    fn repo_in(dir: &Path) -> Repo {
        std::fs::create_dir_all(dir.join("frontend")).unwrap();
        Repo {
            key: "github.com/acme/shop".into(),
            root: dir.to_path_buf(),
            name: "shop".into(),
        }
    }

    const PROPOSAL: &str = "test_env:\n  backends:\n    dev:\n      url: https://dev.acme.test\n  components:\n    - name: web\n      cwd: frontend\n      command: npm run dev -- --port {{port}}\n      port_env: PORT\n      health: /\n";

    #[test]
    fn a_proposal_is_checked_whole_and_kept_per_repository() {
        let repo_dir = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        let repo = repo_in(repo_dir.path());

        // Every problem at once, and nothing kept.
        let broken = "components:\n  - name: web\n    cwd: web\n    command: vite --port {{prot}}\n    port_env: PORT\n    health: health\n";
        let problems =
            propose(store.path(), &repo, "d1", Some(broken), false, vec![], None).unwrap_err();
        assert!(
            problems
                .iter()
                .any(|p| p.contains("health is an http path")),
            "{problems:?}"
        );
        assert!(
            problems.iter().any(|p| p.contains("cwd `web`")),
            "{problems:?}"
        );
        assert_eq!(read_stored(store.path(), &repo.key).unwrap(), None);
        assert!(
            propose(
                store.path(),
                &repo,
                "d1",
                Some("components: [1"),
                false,
                vec![],
                None
            )
            .unwrap_err()[0]
                .starts_with("not YAML")
        );
        assert!(
            propose(store.path(), &repo, "d1", None, true, vec![], None).unwrap_err()[0]
                .starts_with("no config")
        );

        let (kept, file) = propose(
            store.path(),
            &repo,
            "d1",
            Some(PROPOSAL),
            false,
            vec![],
            None,
        )
        .unwrap();
        assert_eq!(file, store.path().join("github-com-acme-shop.yaml"));
        assert!(!kept.done);
        assert_eq!(kept.session.as_deref(), Some("d1"));

        // Finishing without the YAML again keeps the spec and says what ran.
        let (done, _) = propose(
            store.path(),
            &repo,
            "d1",
            None,
            true,
            vec!["dev".into()],
            Some("run `gcloud auth application-default login` once".into()),
        )
        .unwrap();
        assert!(done.done);
        assert_eq!(done.test_env, kept.test_env);
        let read = read_stored(store.path(), &repo.key).unwrap().unwrap();
        assert_eq!(read, done);
        assert_eq!(read.verified, ["dev"]);

        // Another repository whose key slugs the same does not read it.
        assert_eq!(
            read_stored(store.path(), "github.com/acme-shop").unwrap(),
            None
        );
    }

    #[test]
    fn okena_yaml_wins_over_the_kept_spec_which_wins_over_the_guess() {
        let repo_dir = tempfile::tempdir().unwrap();
        let store = tempfile::tempdir().unwrap();
        // Not a git repository: its key is its path.
        let repo = Repo {
            key: test_env::repo_key(None, &repo_dir.path().to_string_lossy()),
            ..repo_in(repo_dir.path())
        };
        assert_eq!(repo_of(repo_dir.path()).key, repo.key);
        std::fs::write(
            repo_dir.path().join("package.json"),
            r#"{"scripts":{"dev":"vite"}}"#,
        )
        .unwrap();
        let source = |store: Option<&Path>| {
            load_spec_in(repo_dir.path(), store)
                .unwrap()
                .map(|(_, source)| source)
        };
        assert_eq!(source(Some(store.path())), Some(Source::Detected));

        propose(
            store.path(),
            &repo,
            "d1",
            Some(PROPOSAL),
            true,
            vec![],
            None,
        )
        .unwrap();
        assert_eq!(source(Some(store.path())), Some(Source::Proposed));
        assert_eq!(source(None), Some(Source::Detected));

        std::fs::write(
            repo_dir.path().join("okena.yaml"),
            "test_env:\n  components:\n    - name: app\n      command: make run\n",
        )
        .unwrap();
        assert_eq!(source(Some(store.path())), Some(Source::Config));
    }

    #[test]
    fn the_example_sample_kept_as_a_detected_config_reads_back_valid() {
        // The way a file in a profile's test-envs/ is made: a header
        // and the sample's test_env: block, comments and all.
        let block = &EXAMPLE[EXAMPLE.find("\ntest_env:\n").unwrap() + 1..];
        let text = format!(
            "# header\nrepo: github.com/acme/webapp\nupdated_at: 1\ndone: true\n\
             notes: \"local needs ADC\"\n{block}"
        );
        let store = tempfile::tempdir().unwrap();
        std::fs::write(
            store
                .path()
                .join(test_env::stored_file_name("github.com/acme/webapp")),
            text,
        )
        .unwrap();
        let stored = read_stored(store.path(), "github.com/acme/webapp")
            .unwrap()
            .expect("kept");
        assert!(stored.done);
        assert_eq!(stored.test_env, webapp_spec());
        let found = test_env::validate(&stored.test_env, |_| true);
        assert!(found.is_empty(), "{found:?}");
    }

    #[test]
    fn saving_writes_test_env_into_okena_yaml_and_keeps_its_other_keys() {
        let repo_dir = tempfile::tempdir().unwrap();
        let repo = repo_in(repo_dir.path());
        std::fs::write(
            repo_dir.path().join("okena.yaml"),
            "services:\n  - name: db\n    command: postgres\n",
        )
        .unwrap();
        let spec = parse_proposal(PROPOSAL).unwrap();
        let file = save_to_okena_yaml(&repo, &spec).unwrap();
        let config = load_project_config(&repo_dir.path().to_string_lossy())
            .unwrap()
            .unwrap();
        assert_eq!(config.test_env, Some(spec));
        assert_eq!(config.services.len(), 1);
        assert_eq!(file, repo_dir.path().join("okena.yaml"));
    }

    #[test]
    fn a_detection_is_open_until_its_session_says_done() {
        let dir = tempfile::tempdir().unwrap();
        let ws = session_in(dir.path());
        assert_eq!(detecting(&ws.lock(), "github.com/acme/shop", None), None);
        {
            let mut ws = ws.lock();
            let mut session: okena_state::ProjectData = serde_json::from_value(json!({
                "id": "d1", "name": "shop (test env)", "path": dir.path().to_string_lossy(),
            }))
            .unwrap();
            session.agent_purpose = Some(okena_core::harness::AgentPurpose::TestEnvDetect {
                repo: "github.com/acme/shop".into(),
            });
            ws.data.projects.push(session);
        }
        let open = Some(("d1".to_string(), "shop (test env)".to_string()));
        assert_eq!(detecting(&ws.lock(), "github.com/acme/shop", None), open);
        assert_eq!(detecting(&ws.lock(), "github.com/acme/other", None), None);
        let mut stored = test_env::StoredTestEnv {
            repo: "github.com/acme/shop".into(),
            session: Some("d1".into()),
            ..Default::default()
        };
        assert_eq!(
            detecting(&ws.lock(), "github.com/acme/shop", Some(&stored)),
            open
        );
        stored.done = true;
        assert_eq!(
            detecting(&ws.lock(), "github.com/acme/shop", Some(&stored)),
            None
        );
    }

    #[test]
    fn starts_wait_on_a_detection_once_per_checkout_and_a_stop_lets_go() {
        let repo = "github.com/acme/waiting-test";
        let wait = |session: &str, backend: &str| Waiting {
            session_id: session.into(),
            checkout_id: Some("c1".into()),
            backend: Some(backend.into()),
        };
        wait_for(repo, wait("s1", "dev"));
        wait_for(repo, wait("s1", "staging"));
        wait_for(repo, wait("s2", "dev"));
        forget_waiting("s2", "c1");
        assert_eq!(take_waiting(repo), [wait("s1", "staging")]);
        assert!(take_waiting(repo).is_empty());
    }

    #[test]
    fn health_is_up_when_the_port_answers_and_the_path_says_ok() {
        use std::io::{Read, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            for (i, stream) in listener.incoming().take(2).enumerate() {
                let mut stream = stream.unwrap();
                let mut buf = [0u8; 256];
                let _ = stream.read(&mut buf);
                let status = if i == 0 { "200 OK" } else { "503 Busy" };
                let _ = write!(stream, "HTTP/1.1 {status}\r\nContent-Length: 0\r\n\r\n");
            }
        });
        let timeout = std::time::Duration::from_secs(2);
        assert_eq!(
            probe(&format!("http://127.0.0.1:{port}/health"), timeout),
            Health::Up
        );
        assert_eq!(
            probe(&format!("http://127.0.0.1:{port}/health"), timeout),
            Health::Down
        );
        server.join().unwrap();
        // The listener is gone: nothing answers.
        assert_eq!(
            probe(&format!("tcp://127.0.0.1:{port}"), timeout),
            Health::Down
        );
        assert_eq!(probe("ftp://x", timeout), Health::Down);
    }

    #[test]
    fn every_address_of_a_running_environment_is_asked_and_its_state_follows() {
        let mut status = json!({ "environments": [
            { "checkout_id": "c", "target": "machine", "state": "running", "source": "agent",
              "links": [
                { "label": "Web", "url": "http://h:1", "health": "http://127.0.0.1:1/" },
                { "label": "Docs", "url": "http://localhost:2" }
            ] },
            { "checkout_id": "c", "target": "machine", "state": "stopped", "source": "config", "links": [
                { "label": "Web", "url": "http://h:3", "health": "tcp://127.0.0.1:3" }
            ] }
        ] });
        let probe = |target: &str| {
            if target.ends_with(":1/") {
                Health::Up
            } else {
                Health::Down
            }
        };
        let mut down = HashMap::new();
        let start = std::time::Instant::now();
        annotate_health_with(&mut status, probe, &mut down, start);
        let envs = status["environments"].as_array().unwrap();
        assert_eq!(envs[0]["links"][0]["health_status"], "up");
        // An agent's address with no health target is asked on its port.
        assert_eq!(envs[0]["links"][1]["health_status"], "down");
        assert!(down.contains_key("tcp://127.0.0.1:2"));
        assert_eq!(envs[0]["liveness"], "unknown");
        assert!(envs[1]["links"][0].get("health_status").is_none());
        assert_eq!(envs[1]["liveness"], "stopped");

        // Still down 31 s later: not responding.
        let mut later = status.clone();
        annotate_health_with(
            &mut later,
            probe,
            &mut down,
            start + std::time::Duration::from_secs(31),
        );
        assert_eq!(later["environments"][0]["links"][1]["down_for_ms"], 31_000);
        assert_eq!(later["environments"][0]["liveness"], "not responding");
    }

    #[test]
    fn okenas_environment_with_a_crashed_service_is_crashed_with_its_exit_code() {
        let mut status = json!({ "environments": [
            { "checkout_id": "c", "target": "machine", "state": "running", "source": "config",
              "services": ["test-env: web"],
              "service_status": [{ "name": "test-env: web", "status": "crashed", "exit_code": 2 }],
              "links": [{ "label": "Web", "url": "http://localhost:47000" }] }
        ] });
        annotate_health_with(&mut status, |_| Health::Down, &mut HashMap::new(), std::time::Instant::now());
        assert_eq!(status["environments"][0]["liveness"], "crashed");
        assert_eq!(status["environments"][0]["exit_code"], 2);
    }

    #[test]
    fn a_restart_stops_the_sessions_own_environments() {
        let dir = tempfile::tempdir().unwrap();
        let ws = session_in(dir.path());
        let mut ws = ws.lock();
        let session = ws.data.projects.iter_mut().find(|p| p.id == "s1").unwrap();
        session.agent = Some(Default::default());
        let agent = session.agent.as_mut().unwrap();
        agent.test_envs = vec![TestEnvRecord {
            checkout_id: "s1".into(),
            services: vec!["test-env: web".into()],
            ..TestEnvRecord::default()
        }];
        assert!(settle_after_restart(&mut ws));
        let record = &ws.project("s1").unwrap().agent.as_ref().unwrap().test_envs[0];
        assert_eq!(record.state, EnvState::Stopped);
        remove(&mut ws, "s1", "s1", Target::Machine, &mut TestCx).unwrap();
        assert!(ws.project("s1").unwrap().agent.as_ref().unwrap().test_envs.is_empty());
        assert!(remove(&mut ws, "s1", "s1", Target::Machine, &mut TestCx).is_err());
    }

    #[test]
    fn a_broken_test_env_is_refused_whole() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("okena.yaml"),
            "test_env:\n  default_backend: qa\n  components:\n    - name: web\n      command: x\n",
        )
        .unwrap();
        let ws = session_in(dir.path());
        let err = start_on_machine(
            &ws,
            "s1",
            None,
            None,
            RANGE,
            &devbox(),
            &mut TestCx,
            |_, _| Ok(()),
        )
        .err()
        .unwrap();
        assert!(err.contains("qa"), "{err}");
    }

    struct FakeChecker(Vec<(&'static str, Option<bool>)>);

    impl Checker for FakeChecker {
        fn run(&self, _cwd: &Path, command: &str) -> Option<bool> {
            self.0
                .iter()
                .find(|(c, _)| *c == command)
                .map(|(_, r)| *r)
                .unwrap_or(Some(false))
        }
    }

    #[test]
    fn requirements_are_checked_by_file_program_and_command() {
        use test_env::{Requirement, RequirementState};
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join(".env"), "").unwrap();
        let checker = FakeChecker(vec![
            ("command -v uv", Some(true)),
            ("slow-login-check --unique-a", None),
        ]);
        let req = |f: fn(&mut Requirement)| {
            let mut r = Requirement {
                label: "x".into(),
                ..Requirement::default()
            };
            f(&mut r);
            check_requirement(&r, dir.path(), &checker)
        };
        assert_eq!(req(|r| r.file = Some(".env".into())), RequirementState::Met);
        assert_eq!(
            req(|r| r.file = Some(".env.staging".into())),
            RequirementState::Missing
        );
        assert_eq!(
            req(|r| r.program = Some("uv".into())),
            RequirementState::Met
        );
        assert_eq!(
            req(|r| r.program = Some("gcloud".into())),
            RequirementState::Missing
        );
        assert_eq!(
            req(|r| r.program = Some("rm -rf".into())),
            RequirementState::Unknown
        );
        assert_eq!(
            req(|r| r.command = Some("slow-login-check --unique-a".into())),
            RequirementState::Unknown
        );
        assert_eq!(
            req(|r| r.command = Some("gh auth status --unique-b".into())),
            RequirementState::Missing
        );
    }

    #[test]
    fn a_status_carries_modes_in_words_and_checked_requirements() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(
            dir.path().join("okena.yaml"),
            "test_env:\n  backends:\n    dev:\n      url: https://dev.acme.test/api\n  components:\n    - name: web\n      command: vite --port {{port}}\n      port_env: PORT\n  requires:\n    - label: Env\n      file: .env\n      modes: [dev]\n      hint: copy it\n",
        )
        .unwrap();
        let ws = session_in(dir.path());
        let ws = ws.lock();
        let list = checkouts(&ws, "s1").unwrap();
        let mut value = json!({ "checkouts": offers(&ws, &list, None) });
        let offer = &value["checkouts"][0];
        assert_eq!(offer["modes"][0]["label"], "Dev");
        assert_eq!(
            offer["modes"][0]["summary"],
            "Web on this machine, API calls forwarded to dev.acme.test"
        );
        assert_eq!(offer["config"]["source"], "config");
        assert!(
            offer["config"]["yaml"]
                .as_str()
                .unwrap()
                .contains("vite --port")
        );
        annotate_requirements(&mut value, None, &FakeChecker(vec![]));
        let req = &value["checkouts"][0]["requirements"][0];
        assert_eq!(req["label"], "Env");
        assert_eq!(req["state"], "missing");
        assert_eq!(req["hint"], "copy it");
    }
}
