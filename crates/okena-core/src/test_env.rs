//! Test environments: a dev server started for one checkout, so a person can
//! try what an agent changed.
//!
//! Pure data and the rules over it, shared by the daemon (which plans and runs
//! one), the desktop (which shows it in the agent-session panel) and the MCP
//! server (which lets an agent start one). Three things live here:
//!
//! - [`TestEnvSpec`], the `test_env:` key of a repository's `okena.yaml`: the
//!   components to run (frontend, backend), the shared backends a frontend can
//!   point at instead of a local one, and the preview deployment workflow.
//! - [`detect`], what okena guesses when a repository says nothing.
//! - [`TestEnvRecord`], what a session keeps about the environment it started,
//!   carried on [`crate::harness::AgentSessionState::test_envs`].
//!
//! Templating uses `{{name}}` so a value can still hold shell `$VAR`s. See
//! `docs/reference/test-environments.md`.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

/// The backend a run points its frontend at: `local` runs every component,
/// including the backends; any other name is a shared backend from
/// [`TestEnvSpec::backends`] and runs the frontends alone.
pub const LOCAL_BACKEND: &str = "local";

/// Prefix of the service names a test environment runs under, so its rows in
/// the checkout's service list are told apart from `okena.yaml` services.
pub const SERVICE_PREFIX: &str = "test-env: ";

// ─── Config ──────────────────────────────────────────────────────────────────

/// `test_env:` in `okena.yaml`. Every field is optional.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestEnvSpec {
    /// What runs, in start order.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub components: Vec<ComponentSpec>,
    /// Shared backends a frontend can use instead of a local one, by name
    /// (`dev`, `staging`). `local` is reserved.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub backends: BTreeMap<String, RemoteBackend>,
    /// The backend a start without one uses: `local` or a name of
    /// `backends`. Unset: the first shared backend, else `local`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub default_backend: Option<String>,
    /// The workflow that deploys a preview of a branch.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub preview: Option<PreviewSpec>,
    /// Template variables of the repository's own, `{{name}}`. A shared
    /// backend's `vars` override them while it is in use.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, String>,
    /// Said to okena's detection session (`test-env-detect`) when it works
    /// out how the repository runs, after okena's own brief.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_hint: Option<String>,
    /// What must be true of the machine before a mode works: a file, a
    /// program, a command that succeeds. Checked by the daemon and shown as a
    /// checklist under Start; never enforced.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub requires: Vec<Requirement>,
}

/// Something a mode needs from the machine. Exactly one of `file`, `program`
/// and `command` says how to check it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Requirement {
    /// What it is, in a few words (`Staging web config`).
    pub label: String,
    /// The modes it is for: `local`, a shared backend's name, `preview`.
    /// Empty: every mode that runs on the machine.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub modes: Vec<String>,
    /// A file that must exist, relative to the checkout.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub file: Option<String>,
    /// A program that must be on `PATH`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program: Option<String>,
    /// A shell command that must exit 0, run in the checkout (at most a few
    /// seconds; its result is kept for a minute).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub command: Option<String>,
    /// How to fix it, shown beside a requirement that is not met.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hint: Option<String>,
}

/// The mode name a preview deployment's requirements are listed under.
pub const PREVIEW_MODE: &str = "preview";

/// Whether a requirement was found met on the machine.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RequirementState {
    Met,
    Missing,
    /// Could not be checked (the command timed out, or did not start).
    #[default]
    Unknown,
}

/// The requirements of `mode`: its own, and those for every machine mode.
pub fn requirements_for<'a>(spec: &'a TestEnvSpec, mode: &str) -> Vec<&'a Requirement> {
    spec.requires
        .iter()
        .filter(|r| {
            if r.modes.is_empty() {
                mode != PREVIEW_MODE
            } else {
                r.modes.iter().any(|m| m == mode)
            }
        })
        .collect()
}

/// A mode's name as its choice reads: `Local`, `Dev`, `Staging`.
pub fn mode_label(mode: &str) -> String {
    let mut chars = mode.chars();
    match chars.next() {
        Some(first) => first.to_uppercase().chain(chars).collect(),
        None => String::new(),
    }
}

/// The host of a URL, for saying where calls go.
fn url_host(url: &str) -> &str {
    let rest = url.split_once("://").map_or(url, |(_, rest)| rest);
    rest.split(['/', '?', '#']).next().unwrap_or(rest)
}

/// Join words as a person would: `Web`, `Web and API`, `Web, API and Docs`.
fn and_list(items: &[String]) -> String {
    match items {
        [] => String::new(),
        [one] => one.clone(),
        [head @ .., last] => format!("{} and {last}", head.join(", ")),
    }
}

/// One plain sentence on what a mode runs and where its backend is, with
/// "this machine" standing for wherever the daemon runs (a client names it).
pub fn mode_summary(spec: &TestEnvSpec, backend: &str) -> String {
    let components = components_for(spec, backend);
    let labels = |role: Role| -> Vec<String> {
        components
            .iter()
            .filter(|c| c.role == role)
            .map(|c| {
                c.label
                    .clone()
                    .filter(|l| !l.trim().is_empty())
                    .unwrap_or_else(|| default_label(role).to_string())
            })
            .collect()
    };
    let front = labels(Role::Frontend);
    let back = labels(Role::Backend);
    let front_text = if front.is_empty() {
        "Nothing to open".to_string()
    } else {
        and_list(&front)
    };
    match spec.backends.get(backend) {
        Some(shared) => format!(
            "{front_text} on this machine, API calls forwarded to {}",
            url_host(&shared.url)
        ),
        None if back.is_empty() => format!("{front_text} on this machine"),
        None => {
            let mut all = front;
            all.extend(back);
            format!("{} on this machine", and_list(&all))
        }
    }
}

/// One plain sentence on what asking for a preview does.
pub fn preview_summary(preview: &PreviewSpec) -> String {
    let wait = "the link appears when the deploy finishes";
    match (&preview.workflow, &preview.label) {
        (Some(workflow), _) => format!("Runs the {workflow} workflow on this branch; {wait}"),
        (None, Some(label)) => {
            format!("Adds the `{label}` label to this branch's pull request; {wait}")
        }
        (None, None) => "Shows this branch's preview deployment once there is one".to_string(),
    }
}

/// One process of the environment.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ComponentSpec {
    pub name: String,
    #[serde(default)]
    pub role: Role,
    /// Shell command, templated.
    pub command: String,
    /// Relative to the checkout.
    #[serde(default = "default_cwd")]
    pub cwd: String,
    /// The variable the component's own port is exported as. The port comes
    /// from the worktree's port range, so parallel checkouts never collide.
    /// Unset: the component gets no port and no link.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub port_env: Option<String>,
    /// Extra variables, values templated.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// The link to open, templated. Default `http://{{host}}:{{port}}` when
    /// the component has a port.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// What its row is called in the panel (`Web`, `API`). Default: `Web`
    /// for a frontend, `API` for a backend.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// One line on what it is, shown when the row is hovered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// How okena tells it is up: an HTTP path (`/health`) asked of its own
    /// port, where any 2xx or 3xx answer is up, or `tcp` for an open port.
    /// Unset: it is up while its process runs.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<String>,
}

fn default_cwd() -> String {
    ".".to_string()
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Role {
    /// Runs in every mode, and is what a person opens.
    #[default]
    Frontend,
    /// Runs only with the `local` backend.
    Backend,
    /// Runs only with a shared backend: a local stand-in for the backend
    /// (a forwarder to `{{backend_url}}`), for frontends that can only talk
    /// to a backend on this machine.
    Proxy,
}

/// A backend somebody else runs.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteBackend {
    /// What `{{backend_url}}` is with this backend.
    pub url: String,
    /// Extra variables frontends get with this backend, values templated.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub env: BTreeMap<String, String>,
    /// Template variables that differ with this backend, over the spec's.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub vars: BTreeMap<String, String>,
    /// One line on what it is, shown when its choice is hovered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
}

/// How a branch gets a preview deployment, and where its address is said.
///
/// Two ways to ask for one: dispatch a workflow (`workflow`), or label the
/// branch's pull request (`label`) for a workflow that runs on labelled PRs.
/// Three ways to learn the address, tried in order: a template over the PR
/// number (`url`, a deterministic host), the PR's comments (`url_contains`),
/// the branch's GitHub deployments (`environment`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct PreviewSpec {
    /// Workflow file name (`preview.yml`) or id, for `gh workflow run`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub workflow: Option<String>,
    /// `-f key=value` inputs of the dispatch, values templated.
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub inputs: BTreeMap<String, String>,
    /// The label that asks for a preview of a pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    /// The address, templated; `{{pr}}` is the PR number.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url: Option<String>,
    /// The comment that announces the preview contains this text (a hidden
    /// marker, say). Unset: any comment.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub comment_marker: Option<String>,
    /// The address is the first `https://` link in that comment whose host
    /// contains this text.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub url_contains: Option<String>,
    /// Read the address from the branch's GitHub deployments in this
    /// environment (`environment_url` of the newest successful status). A
    /// name ending in `*` matches by prefix.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub environment: Option<String>,
}

// ─── Templating ──────────────────────────────────────────────────────────────

/// What a template can name.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Vars {
    /// Host a person's browser reaches this machine at.
    pub host: String,
    /// Address a dev server listens on.
    pub bind_host: String,
    /// Absolute path of the checkout.
    pub checkout: String,
    pub branch: String,
    /// Every component's port, by component name.
    pub ports: BTreeMap<String, u16>,
    /// The backend frontends talk to; empty until known.
    pub backend_url: String,
    /// Name of the backend in use (`local`, `dev`, ...).
    pub backend: String,
    /// The port of the component standing for the backend on this machine:
    /// the local backend, or the proxy to a shared one. Filled in by [`plan`].
    pub backend_port: Option<u16>,
    /// The branch's pull request, when it has one.
    pub pr: Option<u32>,
    /// The repository's own variables, as in effect for this run.
    pub custom: BTreeMap<String, String>,
}

/// Replace `{{name}}` in `template`. Known names: `host`, `bind_host`,
/// `checkout`, `branch`, `branch_slug`, `backend`, `backend_url`,
/// `backend_port`, `pr`, `port` (with `own` as the component),
/// `port:<component>`, then the spec's own `vars`. An unknown name is an
/// error, so a typo shows instead of running with a hole in the command.
pub fn render(template: &str, vars: &Vars, own: Option<&str>) -> Result<String, String> {
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find("{{") {
        out.push_str(&rest[..start]);
        let after = &rest[start + 2..];
        let Some(end) = after.find("}}") else {
            return Err(format!("unclosed `{{{{` in `{template}`"));
        };
        let name = after[..end].trim();
        out.push_str(&lookup(name, vars, own)?);
        rest = &after[end + 2..];
    }
    out.push_str(rest);
    Ok(out)
}

fn lookup(name: &str, vars: &Vars, own: Option<&str>) -> Result<String, String> {
    let port_of = |component: &str| {
        vars.ports
            .get(component)
            .map(u16::to_string)
            .ok_or_else(|| format!("`{{{{{name}}}}}`: component `{component}` has no port"))
    };
    Ok(match name {
        "host" => vars.host.clone(),
        "bind_host" => vars.bind_host.clone(),
        "checkout" => vars.checkout.clone(),
        "branch" => vars.branch.clone(),
        "branch_slug" => slug(&vars.branch),
        "backend" => vars.backend.clone(),
        "backend_url" => vars.backend_url.clone(),
        "backend_port" => match vars.backend_port {
            Some(port) => port.to_string(),
            None => {
                return Err(
                    "`{{backend_port}}`: nothing stands for the backend on this machine"
                        .to_string(),
                );
            }
        },
        "pr" => match vars.pr {
            Some(pr) => pr.to_string(),
            None => return Err("`{{pr}}`: the branch has no pull request".to_string()),
        },
        "port" => match own {
            Some(component) => port_of(component)?,
            None => return Err("`{{port}}` outside a component".to_string()),
        },
        other => match other.strip_prefix("port:") {
            Some(component) => port_of(component.trim())?,
            None => match vars.custom.get(other) {
                Some(value) => value.clone(),
                None => return Err(format!("unknown template variable `{{{{{other}}}}}`")),
            },
        },
    })
}

/// A branch name as a DNS label: lowercase alphanumerics and `-`, no run of
/// dashes, none at either end. Preview hosts are usually named this way.
pub fn slug(branch: &str) -> String {
    let mut out = String::new();
    for c in branch.chars() {
        if c.is_ascii_alphanumeric() {
            out.push(c.to_ascii_lowercase());
        } else if !out.ends_with('-') && !out.is_empty() {
            out.push('-');
        }
    }
    out.trim_end_matches('-').to_string()
}

// ─── Planning ────────────────────────────────────────────────────────────────

/// The backend a start resolves to: `asked`, else the spec's default, else
/// the first shared backend, else `local`. A name the spec does not have is
/// an error listing the ones it does.
pub fn resolve_backend(spec: &TestEnvSpec, asked: Option<&str>) -> Result<String, String> {
    let asked = asked.map(str::trim).filter(|a| !a.is_empty());
    let name = match asked.or(spec.default_backend.as_deref()) {
        Some(name) => name.to_string(),
        None => spec
            .backends
            .keys()
            .next()
            .cloned()
            .unwrap_or_else(|| LOCAL_BACKEND.to_string()),
    };
    if name == LOCAL_BACKEND || spec.backends.contains_key(&name) {
        return Ok(name);
    }
    let mut known = vec![LOCAL_BACKEND.to_string()];
    known.extend(spec.backends.keys().cloned());
    Err(format!(
        "no backend `{name}` in test_env; choose one of: {}",
        known.join(", ")
    ))
}

/// The backends a person can choose from, `local` first when the spec has a
/// backend component to run.
pub fn backend_choices(spec: &TestEnvSpec) -> Vec<String> {
    let mut out = Vec::new();
    if spec.components.iter().any(|c| c.role == Role::Backend) || spec.backends.is_empty() {
        out.push(LOCAL_BACKEND.to_string());
    }
    out.extend(spec.backends.keys().cloned());
    out
}

/// The components a run with `backend` starts: frontends always, backends
/// with `local`, proxies with a shared backend.
pub fn components_for<'a>(spec: &'a TestEnvSpec, backend: &str) -> Vec<&'a ComponentSpec> {
    let local = backend == LOCAL_BACKEND;
    spec.components
        .iter()
        .filter(|c| match c.role {
            Role::Frontend => true,
            Role::Backend => local,
            Role::Proxy => !local,
        })
        .collect()
}

/// The template variables of a run with `backend`: the spec's, with the
/// shared backend's over them.
pub fn custom_vars(spec: &TestEnvSpec, backend: &str) -> BTreeMap<String, String> {
    let mut vars = spec.vars.clone();
    if let Some(shared) = spec.backends.get(backend) {
        vars.extend(shared.vars.clone());
    }
    vars
}

/// One component, ready to hand to the service manager.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PlannedComponent {
    pub name: String,
    /// The service name it runs under in the checkout.
    pub service_name: String,
    pub role: Role,
    pub command: String,
    pub cwd: String,
    pub env: BTreeMap<String, String>,
    pub url: Option<String>,
    /// What its row is called ([`ComponentSpec::label`] or the role's).
    pub label: String,
    pub description: Option<String>,
    /// What okena asks to tell it is up (`tcp://127.0.0.1:<port>` or an http
    /// URL on this machine's loopback), when the component says.
    pub health: Option<String>,
}

/// [`ComponentSpec::health`] for "the port accepts a connection".
pub const HEALTH_TCP: &str = "tcp";

/// The row label a component gets when it names none.
pub fn default_label(role: Role) -> &'static str {
    match role {
        Role::Frontend => "Web",
        Role::Backend => "API",
        Role::Proxy => "Backend proxy",
    }
}

/// The name a component's port is kept under on the checkout's row, beside
/// the worktree setup's own ports.
pub fn port_name(component: &str) -> String {
    format!("{PORT_PREFIX}{component}")
}

/// What every test environment port's name starts with.
pub const PORT_PREFIX: &str = "test-env:";

/// The variable a component's port is also exported as to every terminal of
/// the checkout (`OKENA_TEST_ENV_PORT_WEB`), so an agent can find it. Not the
/// component's own `port_env`: two components may both listen on `$PORT`.
pub fn port_export(component: &str) -> String {
    let mut out = String::from("OKENA_TEST_ENV_PORT_");
    for c in component.chars() {
        out.push(if c.is_ascii_alphanumeric() {
            c.to_ascii_uppercase()
        } else {
            '_'
        });
    }
    out
}

/// The `port_env` of each component a run starts, as `(component, env)`.
/// What the daemon asks the worktree's port range for.
pub fn port_requests(spec: &TestEnvSpec, backend: &str) -> Vec<(String, String)> {
    components_for(spec, backend)
        .into_iter()
        .filter_map(|c| c.port_env.clone().map(|env| (c.name.clone(), env)))
        .collect()
}

/// Render every component a run with `vars.backend` starts. `vars.ports`
/// must hold the ports of [`port_requests`]; `vars.backend_url` is filled in
/// here: the shared backend's `url`, or the first local backend's link.
pub fn plan(spec: &TestEnvSpec, vars: &Vars) -> Result<Vec<PlannedComponent>, String> {
    let mut vars = vars.clone();
    let components = components_for(spec, &vars.backend);
    if components.is_empty() {
        return Err(format!(
            "test_env has no component to run with the `{}` backend",
            vars.backend
        ));
    }
    let shared = spec.backends.get(&vars.backend);
    let stand_in = components
        .iter()
        .find(|c| matches!(c.role, Role::Backend | Role::Proxy));
    vars.backend_port = stand_in.and_then(|c| vars.ports.get(&c.name).copied());
    vars.backend_url = match shared {
        Some(backend) => render(&backend.url, &vars, None)?,
        None => match stand_in {
            Some(backend) => component_url(backend, &vars)?.unwrap_or_default(),
            None => String::new(),
        },
    };
    components
        .into_iter()
        .map(|c| {
            let own = Some(c.name.as_str());
            let mut env = BTreeMap::new();
            if let Some(port_env) = &c.port_env {
                let port = vars
                    .ports
                    .get(&c.name)
                    .ok_or_else(|| format!("component `{}` was given no port", c.name))?;
                env.insert(port_env.clone(), port.to_string());
            }
            for (key, value) in &c.env {
                env.insert(key.clone(), render(value, &vars, own)?);
            }
            if c.role != Role::Backend
                && let Some(shared) = shared
            {
                for (key, value) in &shared.env {
                    env.insert(key.clone(), render(value, &vars, own)?);
                }
            }
            Ok(PlannedComponent {
                name: c.name.clone(),
                service_name: format!("{SERVICE_PREFIX}{}", c.name),
                role: c.role,
                command: render(&c.command, &vars, own)?,
                cwd: c.cwd.clone(),
                env,
                // What a person opens or calls gets a link: the web app and
                // a local API. A proxy only stands in for a shared backend.
                url: match c.role {
                    Role::Frontend | Role::Backend => component_url(c, &vars)?,
                    Role::Proxy => None,
                },
                label: c
                    .label
                    .clone()
                    .filter(|l| !l.trim().is_empty())
                    .unwrap_or_else(|| default_label(c.role).to_string()),
                description: c.description.clone(),
                health: health_target(c, &vars)?,
            })
        })
        .collect()
}

fn component_url(c: &ComponentSpec, vars: &Vars) -> Result<Option<String>, String> {
    let own = Some(c.name.as_str());
    match (&c.url, &c.port_env) {
        (Some(url), _) => render(url, vars, own).map(Some),
        (None, Some(_)) => render("http://{{host}}:{{port}}", vars, own).map(Some),
        (None, None) => Ok(None),
    }
}

/// What okena probes for a component's health: `tcp`, or the path asked of
/// the component's own port on this machine's loopback.
fn health_target(c: &ComponentSpec, vars: &Vars) -> Result<Option<String>, String> {
    let Some(health) = c.health.as_deref().map(str::trim).filter(|h| !h.is_empty()) else {
        return Ok(None);
    };
    let Some(port) = vars.ports.get(&c.name) else {
        return Err(format!(
            "component `{}`: health needs a port (set port_env)",
            c.name
        ));
    };
    if health == HEALTH_TCP {
        return Ok(Some(format!("tcp://127.0.0.1:{port}")));
    }
    if !health.starts_with('/') {
        return Err(format!(
            "component `{}`: health is an http path starting with `/`, or `tcp`",
            c.name
        ));
    }
    Ok(Some(format!(
        "http://127.0.0.1:{port}{}",
        render(health, vars, Some(&c.name))?
    )))
}

/// Problems with a spec, one line each; empty when it is usable.
pub fn problems(spec: &TestEnvSpec) -> Vec<String> {
    let mut out = Vec::new();
    let mut names = std::collections::HashSet::new();
    for c in &spec.components {
        if c.name.trim().is_empty() {
            out.push("a component has no name".to_string());
        } else if !names.insert(c.name.as_str()) {
            out.push(format!("component `{}` is named twice", c.name));
        }
        if c.command.trim().is_empty() {
            out.push(format!("component `{}` has no command", c.name));
        }
        if let Some(health) = c.health.as_deref().map(str::trim).filter(|h| !h.is_empty()) {
            if c.port_env.is_none() {
                out.push(format!(
                    "component `{}`: health needs a port (set port_env)",
                    c.name
                ));
            } else if health != HEALTH_TCP && !health.starts_with('/') {
                out.push(format!(
                    "component `{}`: health is an http path starting with `/`, or `tcp`",
                    c.name
                ));
            }
        }
        if crate::worktree_setup::validate_relative_path(&c.cwd).is_err() && c.cwd != "." {
            out.push(format!(
                "component `{}`: cwd must stay inside the checkout",
                c.name
            ));
        }
    }
    let mut modes: Vec<String> = backend_choices(spec);
    modes.push(PREVIEW_MODE.to_string());
    for r in &spec.requires {
        let ways = [&r.file, &r.program, &r.command]
            .iter()
            .filter(|w| w.as_deref().is_some_and(|w| !w.trim().is_empty()))
            .count();
        if r.label.trim().is_empty() {
            out.push("a requirement has no label".to_string());
        }
        if ways != 1 {
            out.push(format!(
                "requirement `{}`: say exactly one of file, program, command",
                r.label
            ));
        }
        for mode in &r.modes {
            if !modes.contains(mode) {
                out.push(format!(
                    "requirement `{}`: no mode `{mode}`; modes are {}",
                    r.label,
                    modes.join(", ")
                ));
            }
        }
        if let Some(file) = &r.file
            && crate::worktree_setup::validate_relative_path(file).is_err()
        {
            out.push(format!(
                "requirement `{}`: file must stay inside the checkout",
                r.label
            ));
        }
    }
    if spec.backends.contains_key(LOCAL_BACKEND) {
        out.push("`local` is reserved and cannot name a shared backend".to_string());
    }
    if let Some(default) = &spec.default_backend
        && default != LOCAL_BACKEND
        && !spec.backends.contains_key(default)
    {
        out.push(format!("default_backend `{default}` is not in backends"));
    }
    out
}

// ─── Detection ───────────────────────────────────────────────────────────────

/// Where detection looks for a JavaScript app, in order.
pub const DETECT_DIRS: &[&str] = &[".", "frontend", "web", "client", "apps/web", "app"];

/// Guess a one-component spec for a checkout that has no `test_env:`.
///
/// `read` returns the contents of a file relative to the checkout, or `None`.
/// Today this knows JavaScript apps with a `dev` (else `start`) script: the
/// package manager comes from the lockfile, and Vite and Next.js are told the
/// port and address on the command line (other tools get `PORT`). `None` when
/// nothing is recognized: okena's detection session works it out instead.
pub fn detect(read: impl Fn(&str) -> Option<String>) -> Option<TestEnvSpec> {
    for dir in DETECT_DIRS {
        let at = |file: &str| {
            if *dir == "." {
                file.to_string()
            } else {
                format!("{dir}/{file}")
            }
        };
        let Some(package) = read(&at("package.json")) else {
            continue;
        };
        let Ok(json) = serde_json::from_str::<serde_json::Value>(&package) else {
            continue;
        };
        let scripts = json.get("scripts");
        let script_of = |name: &str| scripts.and_then(|s| s.get(name)).and_then(|v| v.as_str());
        let (script, body) = match (script_of("dev"), script_of("start")) {
            (Some(body), _) => ("dev", body),
            (None, Some(body)) => ("start", body),
            (None, None) => continue,
        };
        let has_dep = |dep: &str| {
            ["dependencies", "devDependencies"]
                .iter()
                .any(|k| json.get(*k).and_then(|d| d.get(dep)).is_some())
        };
        let manager = package_manager(|file| read(&at(file)).or_else(|| read(file)).is_some());
        let flags = if body.contains("vite") || (has_dep("vite") && !body.contains("next")) {
            " --port {{port}} --host {{bind_host}} --strictPort"
        } else if body.contains("next") || has_dep("next") {
            " -p {{port}} -H {{bind_host}}"
        } else {
            ""
        };
        let run = match (manager, flags.is_empty()) {
            ("npm", false) => format!("npm run {script} --{flags}"),
            ("npm", true) => format!("npm run {script}"),
            (other, _) => format!("{other} run {script}{flags}"),
        };
        return Some(TestEnvSpec {
            components: vec![ComponentSpec {
                name: "app".to_string(),
                role: Role::Frontend,
                command: run,
                cwd: dir.to_string(),
                port_env: Some("PORT".to_string()),
                env: BTreeMap::new(),
                url: None,
                label: None,
                description: None,
                health: None,
            }],
            ..TestEnvSpec::default()
        });
    }
    None
}

fn package_manager(exists: impl Fn(&str) -> bool) -> &'static str {
    if exists("pnpm-lock.yaml") {
        "pnpm"
    } else if exists("yarn.lock") {
        "yarn"
    } else if exists("bun.lockb") || exists("bun.lock") {
        "bun"
    } else {
        "npm"
    }
}

// ─── Preview deployments ─────────────────────────────────────────────────────

/// The `gh` arguments that ask for a preview of `vars.branch`: dispatch the
/// workflow, else label the PR (`vars.pr`). `None` when the spec names
/// neither, and an error when it needs a PR the branch does not have.
pub fn preview_request_args(
    preview: &PreviewSpec,
    repo: &str,
    vars: &Vars,
) -> Result<Option<Vec<String>>, String> {
    if let Some(args) = preview_dispatch_args(preview, repo, vars)? {
        return Ok(Some(args));
    }
    let Some(label) = preview.label.as_deref().filter(|l| !l.trim().is_empty()) else {
        return Ok(None);
    };
    let pr = vars
        .pr
        .ok_or("the preview is asked for by labelling the pull request, and the branch has none yet: push it and open one first")?;
    Ok(Some(vec![
        "pr".to_string(),
        "edit".to_string(),
        pr.to_string(),
        "--repo".to_string(),
        repo.to_string(),
        "--add-label".to_string(),
        label.to_string(),
    ]))
}

/// The `gh` arguments that dispatch the preview workflow for `branch`.
/// `None` when the spec names no workflow.
pub fn preview_dispatch_args(
    preview: &PreviewSpec,
    repo: &str,
    vars: &Vars,
) -> Result<Option<Vec<String>>, String> {
    let Some(workflow) = preview.workflow.as_deref().filter(|w| !w.trim().is_empty()) else {
        return Ok(None);
    };
    let mut args = vec![
        "workflow".to_string(),
        "run".to_string(),
        workflow.to_string(),
        "--repo".to_string(),
        repo.to_string(),
        "--ref".to_string(),
        vars.branch.clone(),
    ];
    for (key, value) in &preview.inputs {
        args.push("-f".to_string());
        args.push(format!("{key}={}", render(value, vars, None)?));
    }
    Ok(Some(args))
}

/// One GitHub deployment of the branch with its newest status, as the
/// REST API gives them (`GET /repos/{repo}/deployments?ref=` then
/// `/statuses`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DeploymentSeen {
    pub environment: String,
    /// Newest status first: `(state, environment_url)`.
    pub statuses: Vec<(String, Option<String>)>,
}

/// The preview address among `deployments` (newest first): the newest
/// successful status with an address, in an environment the spec names.
pub fn preview_url_from_deployments(
    preview: &PreviewSpec,
    deployments: &[DeploymentSeen],
) -> Option<String> {
    let wanted = preview.environment.as_deref()?;
    deployments
        .iter()
        .filter(|d| environment_matches(wanted, &d.environment))
        .find_map(|d| {
            d.statuses
                .iter()
                .find(|(state, _)| state == "success")
                .and_then(|(_, url)| url.clone())
                .filter(|u| !u.is_empty())
        })
}

fn environment_matches(wanted: &str, environment: &str) -> bool {
    match wanted.strip_suffix('*') {
        Some(prefix) => environment.starts_with(prefix),
        None => environment == wanted,
    }
}

/// What a PR's comments say of its preview.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PreviewSeen {
    pub url: String,
    /// The comment names the commit `head_sha` begins with (its 7-character
    /// short form), so the preview is of the branch as it is now.
    pub current: bool,
}

/// The preview in a PR's comments (oldest first, as GitHub lists them): the
/// newest comment with the marker, its first `https://` link whose host
/// contains `url_contains`.
pub fn preview_from_comments(
    preview: &PreviewSpec,
    comments: &[String],
    head_sha: Option<&str>,
) -> Option<PreviewSeen> {
    let needle = preview.url_contains.as_deref().filter(|n| !n.is_empty())?;
    let marker = preview.comment_marker.as_deref().filter(|m| !m.is_empty());
    let body = comments
        .iter()
        .rev()
        .find(|body| marker.is_none_or(|m| body.contains(m)))?;
    let url = preview_url_in(needle, body)?;
    let current = head_sha
        .map(|sha| sha.get(..7).unwrap_or(sha))
        .is_some_and(|short| !short.is_empty() && body.contains(short));
    Some(PreviewSeen { url, current })
}

/// The preview address in a PR's comments (oldest first): the newest
/// comment with a matching `https://` link.
pub fn preview_url_from_comments(preview: &PreviewSpec, comments: &[String]) -> Option<String> {
    let needle = preview.url_contains.as_deref().filter(|n| !n.is_empty())?;
    comments
        .iter()
        .rev()
        .find_map(|body| preview_url_in(needle, body))
}

fn preview_url_in(needle: &str, body: &str) -> Option<String> {
    {
        links(body).into_iter().find(|url| {
            let host = url
                .trim_start_matches("https://")
                .split(['/', '?', '#'])
                .next()
                .unwrap_or("");
            host.contains(needle)
        })
    }
}

/// Every `https://` link in `text`, ended by whitespace or markdown/HTML
/// punctuation.
fn links(text: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = text;
    while let Some(at) = rest.find("https://") {
        let tail = &rest[at..];
        let end = tail
            .find(|c: char| {
                c.is_whitespace()
                    || matches!(c, ')' | ']' | '>' | '<' | '"' | '\'' | '`' | '|' | '*')
            })
            .unwrap_or(tail.len());
        let url = tail[..end].trim_end_matches(['.', ',', ';', ':']);
        if url.len() > "https://".len() {
            out.push(url.to_string());
        }
        rest = &tail[end..];
    }
    out
}

// ─── Validation, precedence, what okena keeps ────────────────────────────────

/// Everything wrong with a spec, one line each: [`problems`], directories
/// that are not there, then every mode planned with stand-in ports, so a
/// template that cannot render shows now rather than at the first start.
/// `dir_exists` says whether a path relative to the checkout is a directory.
///
/// What the daemon answers `okena_test_env_propose` with, so the detection
/// session can fix its proposal and send it again.
pub fn validate(spec: &TestEnvSpec, dir_exists: impl Fn(&str) -> bool) -> Vec<String> {
    let mut out = problems(spec);
    if spec.components.is_empty() && spec.preview.is_none() {
        out.push("test_env has no components and no preview: nothing to run".to_string());
    }
    for c in &spec.components {
        let cwd = c.cwd.trim();
        if cwd != "." && !cwd.is_empty() && !dir_exists(cwd) {
            out.push(format!(
                "component `{}`: cwd `{cwd}` is not a directory of the checkout",
                c.name
            ));
        }
    }
    if !out.is_empty() {
        // Planning a spec already known to be broken only repeats it.
        return out;
    }
    if !spec.components.is_empty() {
        for backend in backend_choices(spec) {
            let vars = trial_vars(spec, &backend);
            match plan(spec, &vars) {
                Err(e) => out.push(format!("mode `{backend}`: {e}")),
                Ok(planned) if planned.iter().all(|c| c.url.is_none()) => out.push(format!(
                    "mode `{backend}`: nothing to open; give the frontend a port_env (or a url)"
                )),
                Ok(_) => {}
            }
        }
    }
    if let Some(preview) = &spec.preview {
        let asks = preview.workflow.is_some() || preview.label.is_some();
        let finds = preview.url.is_some()
            || preview.url_contains.is_some()
            || preview.environment.is_some();
        if !asks && !finds {
            out.push(
                "preview says neither how to ask for one (workflow, label) nor where it is \
                 (url, url_contains, environment)"
                    .to_string(),
            );
        }
        let vars = Vars {
            branch: "feature/x".into(),
            pr: Some(1),
            custom: spec.vars.clone(),
            ..Vars::default()
        };
        if let Some(url) = &preview.url
            && let Err(e) = render(url, &vars, None)
        {
            out.push(format!("preview.url: {e}"));
        }
        for (key, value) in &preview.inputs {
            if let Err(e) = render(value, &vars, None) {
                out.push(format!("preview.inputs.{key}: {e}"));
            }
        }
    }
    out
}

/// Stand-in values for planning `backend` without running it.
fn trial_vars(spec: &TestEnvSpec, backend: &str) -> Vars {
    Vars {
        host: "localhost".into(),
        bind_host: "127.0.0.1".into(),
        checkout: "/checkout".into(),
        branch: "feature/x".into(),
        ports: port_requests(spec, backend)
            .into_iter()
            .enumerate()
            .map(|(i, (component, _))| (component, 40000 + i as u16))
            .collect(),
        backend: backend.to_string(),
        pr: Some(1),
        custom: custom_vars(spec, backend),
        ..Vars::default()
    }
}

/// Which spec runs a checkout, and so where it came from: `okena.yaml`'s
/// `test_env:` when it says anything, else the one okena's detection session
/// wrote for the repository, else what [`detect`] guesses (only asked when
/// the two before say nothing).
pub fn choose(
    config: Option<TestEnvSpec>,
    proposed: Option<TestEnvSpec>,
    guess: impl FnOnce() -> Option<TestEnvSpec>,
) -> Option<(TestEnvSpec, Source)> {
    let says = |s: &TestEnvSpec| !s.components.is_empty() || s.preview.is_some();
    if let Some(spec) = config.filter(says) {
        return Some((spec, Source::Config));
    }
    if let Some(spec) = proposed.filter(says) {
        return Some((spec, Source::Proposed));
    }
    guess().map(|spec| (spec, Source::Detected))
}

/// The key okena keeps a repository's detected spec under: its GitHub
/// `owner/name` as `github.com/owner/name` when it has one, so every clone
/// and worktree of it shares one, else the main checkout's path.
pub fn repo_key(github: Option<&str>, root: &str) -> String {
    match github.map(str::trim).filter(|g| !g.is_empty()) {
        Some(repo) => format!("github.com/{}", repo.to_ascii_lowercase()),
        None => root.to_string(),
    }
}

/// What okena keeps of a repository's spec found by its detection session,
/// one YAML file per repository in the profile's `test-envs/` folder.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct StoredTestEnv {
    /// [`repo_key`] of the repository.
    pub repo: String,
    /// Unix millis it was last written.
    #[serde(default)]
    pub updated_at: u64,
    /// The detection session that wrote it, by project id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub session: Option<String>,
    /// The modes (backends) the session started and saw healthy.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub verified: Vec<String>,
    /// What the session wants a person to know (setup it could not do).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub notes: Option<String>,
    /// The session said it is done; until then it is still detecting.
    #[serde(default)]
    pub done: bool,
    pub test_env: TestEnvSpec,
}

/// The file a repository's [`StoredTestEnv`] is kept in.
pub fn stored_file_name(repo: &str) -> String {
    let name = slug(repo);
    if name.is_empty() {
        "repository.yaml".to_string()
    } else {
        format!("{name}.yaml")
    }
}

/// The links a run shows, one per planned component that has one, tagged
/// with the backend it talks to.
pub fn links_of(planned: &[PlannedComponent], backend: &str) -> Vec<Link> {
    planned
        .iter()
        .filter_map(|c| {
            let url = c.url.clone()?;
            Some(Link {
                label: c.label.clone(),
                url,
                role: Some(
                    match c.role {
                        Role::Frontend => "web",
                        Role::Backend => "api",
                        Role::Proxy => "proxy",
                    }
                    .to_string(),
                ),
                tags: vec![backend.to_string()],
                description: c.description.clone(),
                health: c.health.clone(),
            })
        })
        .collect()
}

// ─── What a session keeps ────────────────────────────────────────────────────

/// Where an environment runs.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Target {
    /// On the machine whose daemon owns the checkout: the Mac for a local
    /// project, the devbox for one on a devbox daemon.
    #[default]
    Machine,
    /// A preview deployment built by the repository's own workflow.
    Preview,
}

/// How okena knew what to run.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Source {
    /// `test_env:` in the checkout's `okena.yaml`.
    #[default]
    Config,
    /// Guessed by [`detect`].
    Detected,
    /// The agent was asked to start it.
    Agentic,
    /// The agent started something and reported it.
    Agent,
    /// Written by okena's detection session (`okena_test_env_propose`) and
    /// kept in okena's profile for the repository.
    Proposed,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum EnvState {
    /// Its services are running or starting; read them for which.
    #[default]
    Running,
    /// Waiting for the agent to start it and report back.
    WaitingForAgent,
    /// The preview workflow was dispatched; its address is not known yet.
    Deploying,
    /// Stopped by a person or an agent.
    Stopped,
    /// Could not start; `detail` says why.
    Failed,
}

/// A link a person opens.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Link {
    pub label: String,
    pub url: String,
    /// What it is: `web`, `api`, `preview`, or the agent's own word.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub role: Option<String>,
    /// Short words shown beside it: which backend it talks to (`dev`,
    /// `staging`, `local`), and anything an agent adds. Where it runs is
    /// added by the client, which knows the machine's name.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tags: Vec<String>,
    /// Shown when the row is hovered.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// What the daemon probes to tell it is up (see [`PlannedComponent::health`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub health: Option<String>,
}

/// One environment of a session, for one checkout and target.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct TestEnvRecord {
    /// The project (a worktree, or the session's own checkout) it serves.
    pub checkout_id: String,
    pub target: Target,
    pub source: Source,
    pub state: EnvState,
    /// `local`, a shared backend's name, or empty when unknown.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub backend: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub links: Vec<Link>,
    /// The checkout's services it runs under ([`SERVICE_PREFIX`]).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub services: Vec<String>,
    /// Why it failed, or what is going on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// Unix millis it was last started or reported.
    #[serde(default)]
    pub updated_at: u64,
}

// ─── Whether it really runs ──────────────────────────────────────────────────

/// How long an address may not answer before it counts as not responding.
pub const NOT_RESPONDING_AFTER_MS: u64 = 30_000;

/// Whether a host is this machine.
fn loopback(host: &str) -> bool {
    matches!(
        host,
        "localhost" | "127.0.0.1" | "::1" | "[::1]" | "0.0.0.0"
    )
}

/// What to ask to tell whether a link answers: its own `health` target, else
/// its address's port (`tcp://`), on this machine when the address is a
/// loopback one. `None` for an address that names no host.
pub fn probe_target(link: &Link) -> Option<String> {
    if let Some(health) = link.health.as_deref().filter(|h| !h.trim().is_empty()) {
        return Some(health.to_string());
    }
    let (default_port, rest) = match link.url.strip_prefix("http://") {
        Some(rest) => (80, rest),
        None => (443, link.url.strip_prefix("https://")?),
    };
    let authority = rest.split(['/', '?', '#']).next().unwrap_or(rest);
    let (host, port) = match authority.rsplit_once(':') {
        Some((host, port)) if !host.ends_with(']') || authority.starts_with('[') => {
            match port.parse::<u16>() {
                Ok(port) => (host, port),
                Err(_) => (authority, default_port),
            }
        }
        _ => (authority, default_port),
    };
    if host.is_empty() {
        return None;
    }
    let host = if loopback(host) { "127.0.0.1" } else { host };
    Some(format!("tcp://{host}:{port}"))
}

/// What a probe said about a link, and for how long it has not answered.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct HealthSeen {
    pub up: bool,
    /// Since when, in milliseconds, it has not answered; 0 while it does.
    #[serde(default)]
    pub down_for_ms: u64,
}

/// One of an environment's services as the service manager has it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ServiceSeen {
    /// `running`, `starting`, `restarting`, `crashed`, `stopped`.
    pub status: String,
    pub exit_code: Option<u32>,
}

/// How an environment really stands: its record, checked against its
/// services and what its addresses answer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case", tag = "state")]
pub enum Liveness {
    /// Its processes run and its addresses answer.
    Running,
    /// Its processes run; an address does not answer yet.
    Starting,
    /// An address has not answered for [`NOT_RESPONDING_AFTER_MS`].
    NotResponding,
    /// A service exited with an error.
    Crashed { exit_code: Option<u32> },
    /// Stopped, or its processes are gone (okena restarted, or they exited).
    Stopped,
    /// An agent's environment nobody has asked yet.
    Unknown,
    /// Waiting on okena's detection session.
    Detecting,
    /// A preview on its way.
    Deploying,
    /// Could not start.
    Failed,
}

impl Liveness {
    /// The word a person reads.
    pub fn label(&self) -> &'static str {
        match self {
            Liveness::Running => "running",
            Liveness::Starting => "starting",
            Liveness::NotResponding => "not responding",
            Liveness::Crashed { .. } => "crashed",
            Liveness::Stopped => "stopped",
            Liveness::Unknown => "unknown",
            Liveness::Detecting => "detecting",
            Liveness::Deploying => "deploying",
            Liveness::Failed => "failed",
        }
    }

    /// Whether the environment can be used now.
    pub fn is_up(&self) -> bool {
        matches!(self, Liveness::Running)
    }

    /// Whether its processes are gone, so it can only be started again or
    /// removed.
    pub fn is_dead(&self) -> bool {
        matches!(
            self,
            Liveness::Crashed { .. } | Liveness::Stopped | Liveness::Failed
        )
    }
}

/// How `record` really stands. `services`: those of its services the
/// service manager still has (a service okena started and no longer has is
/// gone). `health`: per link, what its last probe said, `None` before one.
///
/// "Running" needs proof: okena's own environment needs every service
/// running and every address answering; an agent's, whose process okena
/// does not hold, needs its addresses answering.
pub fn liveness(
    record: &TestEnvRecord,
    services: &[ServiceSeen],
    health: &[Option<HealthSeen>],
) -> Liveness {
    match record.state {
        EnvState::Stopped => return Liveness::Stopped,
        EnvState::Failed => return Liveness::Failed,
        EnvState::WaitingForAgent => return Liveness::Detecting,
        EnvState::Deploying => return Liveness::Deploying,
        EnvState::Running => {}
    }
    let not_responding = health
        .iter()
        .flatten()
        .any(|h| !h.up && h.down_for_ms >= NOT_RESPONDING_AFTER_MS);
    let all_up = !health.is_empty() && health.iter().all(|h| h.is_some_and(|h| h.up));
    if record.target == Target::Preview {
        // A deployment okena does not run: what GitHub says stands.
        return Liveness::Running;
    }
    if record.services.is_empty() {
        // An agent's own server: only its addresses tell.
        return if all_up {
            Liveness::Running
        } else if not_responding {
            Liveness::NotResponding
        } else {
            Liveness::Unknown
        };
    }
    if let Some(crashed) = services.iter().find(|s| s.status == "crashed") {
        return Liveness::Crashed {
            exit_code: crashed.exit_code,
        };
    }
    if services.len() < record.services.len() || services.iter().any(|s| s.status == "stopped") {
        return Liveness::Stopped;
    }
    if services.iter().any(|s| s.status != "running") {
        return Liveness::Starting;
    }
    if all_up || health.is_empty() {
        Liveness::Running
    } else if not_responding {
        Liveness::NotResponding
    } else {
        Liveness::Starting
    }
}

/// After okena restarts, its own services are gone: an environment that
/// was running or waiting on a detection is stopped, not trusted. An
/// agent's stays, to be probed; a preview stays. Returns whether anything
/// changed.
pub fn settle_after_restart(records: &mut [TestEnvRecord], now: u64) -> bool {
    let mut changed = false;
    for record in records.iter_mut() {
        if record.target != Target::Machine {
            continue;
        }
        let detail = match record.state {
            EnvState::Running if !record.services.is_empty() => {
                "okena restarted, and its processes with it; start it again"
            }
            EnvState::WaitingForAgent => "okena restarted during the detection; start it again",
            _ => continue,
        };
        record.state = EnvState::Stopped;
        record.detail = Some(detail.to_string());
        record.updated_at = now;
        changed = true;
    }
    changed
}

/// The ports okena gives test environments when settings name none: the top
/// of the worktree range, clear of the per-worktree ports repositories hand
/// out themselves from its bottom (a typical devbox setup counts backends up
/// from 41000 and frontends from 42000, 10 apart per branch).
pub const TEST_ENV_PORTS: crate::worktree_setup::PortRange = crate::worktree_setup::PortRange {
    start: 47000,
    end: 49999,
};

/// The ports test environments take from `worktree` (the `worktree_ports`
/// setting), or `configured` when set: [`TEST_ENV_PORTS`] while it lies
/// inside `worktree`, else the top quarter of `worktree`.
pub fn test_env_ports(
    worktree: crate::worktree_setup::PortRange,
    configured: Option<crate::worktree_setup::PortRange>,
) -> crate::worktree_setup::PortRange {
    if let Some(range) = configured.filter(|r| r.start > 0 && r.start <= r.end) {
        return range;
    }
    if worktree.start <= TEST_ENV_PORTS.start && TEST_ENV_PORTS.end <= worktree.end {
        return TEST_ENV_PORTS;
    }
    if worktree.start == 0 || worktree.start > worktree.end {
        return worktree;
    }
    let span = u32::from(worktree.end) - u32::from(worktree.start);
    crate::worktree_setup::PortRange {
        start: (u32::from(worktree.end) - span / 4) as u16,
        end: worktree.end,
    }
}

/// Put `record` in `records`, replacing the one for the same checkout and
/// target.
pub fn upsert(records: &mut Vec<TestEnvRecord>, record: TestEnvRecord) {
    match records
        .iter_mut()
        .find(|r| r.checkout_id == record.checkout_id && r.target == record.target)
    {
        Some(existing) => *existing = record,
        None => records.push(record),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn webapp_like() -> TestEnvSpec {
        serde_yaml_like(
            r#"{
            "components": [
              {"name": "api", "role": "backend", "command": "uv run api --port {{port}}",
               "cwd": "backend", "port_env": "API_PORT"},
              {"name": "web", "command": "pnpm dev --port {{port}} --host {{bind_host}}",
               "cwd": "frontend", "port_env": "PORT",
               "env": {"VITE_API_URL": "{{backend_url}}"}}
            ],
            "backends": {
              "dev": {"url": "https://api.dev.example.com"},
              "staging": {"url": "https://api.staging.example.com", "env": {"STAGE": "staging"}}
            },
            "default_backend": "dev"
        }"#,
        )
    }

    fn serde_yaml_like(json: &str) -> TestEnvSpec {
        serde_json::from_str(json).expect("spec parses")
    }

    fn vars(backend: &str, ports: &[(&str, u16)]) -> Vars {
        Vars {
            host: "devbox-me-code".into(),
            bind_host: "127.0.0.1".into(),
            checkout: "/w/feat".into(),
            branch: "feat/Login_Page".into(),
            ports: ports.iter().map(|(n, p)| (n.to_string(), *p)).collect(),
            backend: backend.into(),
            ..Vars::default()
        }
    }

    #[test]
    fn a_template_names_ports_hosts_and_the_branch() {
        let v = vars("local", &[("web", 41000), ("api", 41001)]);
        assert_eq!(
            render(
                "http://{{host}}:{{port}}/?api={{ port:api }}&b={{branch_slug}}",
                &v,
                Some("web")
            ),
            Ok("http://devbox-me-code:41000/?api=41001&b=feat-login-page".to_string())
        );
        assert_eq!(render("echo $PORT", &v, None), Ok("echo $PORT".to_string()));
    }

    #[test]
    fn a_typo_in_a_template_is_an_error_not_a_hole() {
        let v = vars("local", &[]);
        assert!(render("{{hots}}", &v, None).unwrap_err().contains("hots"));
        assert!(render("{{port}}", &v, None).is_err());
        assert!(render("{{port:web}}", &v, None).is_err());
        assert!(render("{{host", &v, None).is_err());
    }

    #[test]
    fn a_branch_slug_is_a_dns_label() {
        assert_eq!(slug("feat/QBL-12_new  thing/"), "feat-qbl-12-new-thing");
        assert_eq!(slug("--main"), "main");
    }

    #[test]
    fn the_backend_is_the_asked_one_else_the_default_else_the_first_shared() {
        let spec = webapp_like();
        assert_eq!(resolve_backend(&spec, None), Ok("dev".into()));
        assert_eq!(
            resolve_backend(&spec, Some("staging")),
            Ok("staging".into())
        );
        assert_eq!(resolve_backend(&spec, Some("local")), Ok("local".into()));
        let err = resolve_backend(&spec, Some("prod")).unwrap_err();
        assert!(err.contains("local, dev, staging"), "{err}");

        let mut no_default = spec.clone();
        no_default.default_backend = None;
        assert_eq!(resolve_backend(&no_default, None), Ok("dev".into()));
        assert_eq!(
            resolve_backend(&TestEnvSpec::default(), None),
            Ok("local".into())
        );
        assert_eq!(backend_choices(&spec), vec!["local", "dev", "staging"]);
    }

    #[test]
    fn a_shared_backend_runs_the_frontend_alone_pointed_at_it() {
        let spec = webapp_like();
        assert_eq!(
            port_requests(&spec, "staging"),
            vec![("web".into(), "PORT".into())]
        );
        let planned = plan(&spec, &vars("staging", &[("web", 41000)])).unwrap();
        assert_eq!(planned.len(), 1);
        let web = &planned[0];
        assert_eq!(web.service_name, "test-env: web");
        assert_eq!(web.command, "pnpm dev --port 41000 --host 127.0.0.1");
        assert_eq!(web.env["PORT"], "41000");
        assert_eq!(web.env["VITE_API_URL"], "https://api.staging.example.com");
        assert_eq!(web.env["STAGE"], "staging");
        assert_eq!(web.url.as_deref(), Some("http://devbox-me-code:41000"));
    }

    #[test]
    fn a_local_backend_runs_everything_and_the_frontend_talks_to_it() {
        let spec = webapp_like();
        assert_eq!(
            port_requests(&spec, "local"),
            vec![
                ("api".into(), "API_PORT".into()),
                ("web".into(), "PORT".into())
            ]
        );
        let planned = plan(&spec, &vars("local", &[("web", 41000), ("api", 41001)])).unwrap();
        assert_eq!(
            planned.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["api", "web"]
        );
        assert_eq!(planned[0].command, "uv run api --port 41001");
        assert_eq!(
            planned[1].env["VITE_API_URL"],
            "http://devbox-me-code:41001"
        );
        assert!(!planned[1].env.contains_key("STAGE"));
    }

    #[test]
    fn a_missing_port_fails_the_plan() {
        assert!(plan(&webapp_like(), &vars("local", &[("web", 1)])).is_err());
    }

    #[test]
    fn problems_name_what_is_wrong() {
        let mut spec = webapp_like();
        assert!(problems(&spec).is_empty());
        spec.components[1].command = " ".into();
        spec.components[1].cwd = "../elsewhere".into();
        spec.default_backend = Some("qa".into());
        spec.backends
            .insert("local".into(), RemoteBackend::default());
        let found = problems(&spec).join("\n");
        assert!(found.contains("no command"), "{found}");
        assert!(found.contains("cwd"), "{found}");
        assert!(found.contains("qa"), "{found}");
        assert!(found.contains("reserved"), "{found}");
    }

    fn files<'a>(list: &'a [(&'a str, &'a str)]) -> impl Fn(&str) -> Option<String> + 'a {
        move |path| {
            list.iter()
                .find(|(p, _)| *p == path)
                .map(|(_, c)| c.to_string())
        }
    }

    #[test]
    fn a_vite_app_is_detected_with_its_package_manager() {
        let found = detect(files(&[
            (
                "package.json",
                r#"{"scripts":{"dev":"vite"},"devDependencies":{"vite":"5"}}"#,
            ),
            ("pnpm-lock.yaml", ""),
        ]))
        .unwrap();
        let c = &found.components[0];
        assert_eq!(
            c.command,
            "pnpm run dev --port {{port}} --host {{bind_host}} --strictPort"
        );
        assert_eq!(c.cwd, ".");
        assert_eq!(c.port_env.as_deref(), Some("PORT"));
    }

    #[test]
    fn a_next_app_in_a_subdirectory_is_detected_with_npm() {
        let found = detect(files(&[(
            "frontend/package.json",
            r#"{"scripts":{"dev":"next dev"},"dependencies":{"next":"14"}}"#,
        )]))
        .unwrap();
        let c = &found.components[0];
        assert_eq!(c.command, "npm run dev -- -p {{port}} -H {{bind_host}}");
        assert_eq!(c.cwd, "frontend");
    }

    #[test]
    fn an_unknown_tool_gets_port_and_no_flags() {
        let found = detect(files(&[
            ("package.json", r#"{"scripts":{"start":"node server.js"}}"#),
            ("yarn.lock", ""),
        ]))
        .unwrap();
        assert_eq!(found.components[0].command, "yarn run start");
    }

    #[test]
    fn nothing_recognized_is_none() {
        assert_eq!(detect(files(&[("Cargo.toml", "")])), None);
        assert_eq!(
            detect(files(&[("package.json", r#"{"scripts":{"test":"x"}}"#)])),
            None
        );
    }

    fn preview() -> PreviewSpec {
        PreviewSpec {
            workflow: Some("preview.yml".into()),
            inputs: [("branch".to_string(), "{{branch}}".to_string())].into(),
            environment: Some("preview-*".into()),
            url_contains: Some("preview.example.com".into()),
            ..PreviewSpec::default()
        }
    }

    #[test]
    fn the_preview_dispatch_is_gh_workflow_run_on_the_branch() {
        let args = preview_dispatch_args(&preview(), "acme/app", &vars("dev", &[]))
            .unwrap()
            .unwrap();
        assert_eq!(
            args,
            [
                "workflow",
                "run",
                "preview.yml",
                "--repo",
                "acme/app",
                "--ref",
                "feat/Login_Page",
                "-f",
                "branch=feat/Login_Page"
            ]
        );
        let no_workflow = PreviewSpec {
            workflow: None,
            ..preview()
        };
        assert_eq!(
            preview_dispatch_args(&no_workflow, "acme/app", &vars("dev", &[])),
            Ok(None)
        );
    }

    #[test]
    fn the_preview_url_is_the_newest_successful_deployment_in_its_environment() {
        let seen = vec![
            DeploymentSeen {
                environment: "production".into(),
                statuses: vec![("success".into(), Some("https://prod".into()))],
            },
            DeploymentSeen {
                environment: "preview-feat".into(),
                statuses: vec![("in_progress".into(), None)],
            },
            DeploymentSeen {
                environment: "preview-feat".into(),
                statuses: vec![
                    ("inactive".into(), Some("https://old".into())),
                    (
                        "success".into(),
                        Some("https://feat.preview.example.com".into()),
                    ),
                ],
            },
        ];
        assert_eq!(
            preview_url_from_deployments(&preview(), &seen),
            Some("https://feat.preview.example.com".into())
        );
        assert_eq!(preview_url_from_deployments(&preview(), &seen[..2]), None);
    }

    #[test]
    fn the_preview_url_is_read_from_the_newest_comment_that_has_one() {
        let comments = vec![
            "Preview: [open](https://old.preview.example.com/app).".to_string(),
            "Deployed to https://new.preview.example.com/, logs at https://github.com/x"
                .to_string(),
            "LGTM https://github.com/acme/app/pull/1".to_string(),
        ];
        assert_eq!(
            preview_url_from_comments(&preview(), &comments),
            Some("https://new.preview.example.com/".into())
        );
    }

    #[test]
    fn a_record_replaces_the_one_for_its_checkout_and_target() {
        let mut records = Vec::new();
        let rec = |id: &str, target, state| TestEnvRecord {
            checkout_id: id.into(),
            target,
            state,
            ..Default::default()
        };
        upsert(&mut records, rec("a", Target::Machine, EnvState::Running));
        upsert(&mut records, rec("a", Target::Preview, EnvState::Deploying));
        upsert(&mut records, rec("a", Target::Machine, EnvState::Stopped));
        assert_eq!(records.len(), 2);
        assert_eq!(records[0].state, EnvState::Stopped);
    }

    fn with_proxy() -> TestEnvSpec {
        serde_yaml_like(
            r#"{
            "components": [
              {"name": "api", "role": "backend", "command": "serve", "port_env": "PORT"},
              {"name": "proxy", "role": "proxy", "command": "forward", "port_env": "PORT",
               "env": {"TARGET": "{{backend_url}}"}},
              {"name": "web", "command": "vite --port {{port}} {{vite_flags}}", "port_env": "PORT",
               "env": {"API_PORT": "{{backend_port}}"}}
            ],
            "vars": {"vite_flags": ""},
            "backends": {
              "staging": {"url": "https://staging.example.com", "vars": {"vite_flags": "--mode staging"}}
            }
        }"#,
        )
    }

    #[test]
    fn a_proxy_stands_for_a_shared_backend_and_the_frontend_finds_it() {
        let spec = with_proxy();
        let mut v = vars("staging", &[("proxy", 41001), ("web", 41000)]);
        v.custom = custom_vars(&spec, "staging");
        let planned = plan(&spec, &v).unwrap();
        assert_eq!(
            planned.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["proxy", "web"]
        );
        assert_eq!(planned[0].env["TARGET"], "https://staging.example.com");
        assert_eq!(planned[0].url, None, "a proxy is not something to open");
        assert_eq!(planned[1].env["API_PORT"], "41001");
        assert_eq!(planned[1].command, "vite --port 41000 --mode staging");
    }

    #[test]
    fn with_a_local_backend_the_frontend_finds_the_backend_and_no_proxy_runs() {
        let spec = with_proxy();
        let mut v = vars("local", &[("api", 41002), ("web", 41000)]);
        v.custom = custom_vars(&spec, "local");
        let planned = plan(&spec, &v).unwrap();
        assert_eq!(
            planned.iter().map(|p| p.name.as_str()).collect::<Vec<_>>(),
            ["api", "web"]
        );
        assert_eq!(planned[1].env["API_PORT"], "41002");
        assert_eq!(planned[1].command, "vite --port 41000 ");
    }

    #[test]
    fn a_labelled_preview_needs_the_branchs_pull_request() {
        let spec = PreviewSpec {
            label: Some("preview".into()),
            url: Some("https://pr-{{pr}}.preview.example.com".into()),
            ..PreviewSpec::default()
        };
        let mut v = vars("dev", &[]);
        assert!(
            preview_request_args(&spec, "acme/app", &v)
                .unwrap_err()
                .contains("pull request")
        );
        v.pr = Some(42);
        assert_eq!(
            preview_request_args(&spec, "acme/app", &v)
                .unwrap()
                .unwrap(),
            [
                "pr",
                "edit",
                "42",
                "--repo",
                "acme/app",
                "--add-label",
                "preview"
            ]
        );
        assert_eq!(
            render(spec.url.as_deref().unwrap(), &v, None),
            Ok("https://pr-42.preview.example.com".into())
        );
        assert_eq!(
            preview_request_args(&PreviewSpec::default(), "acme/app", &v),
            Ok(None)
        );
    }

    #[test]
    fn a_preview_comment_is_current_when_it_names_the_head_commit() {
        let spec = PreviewSpec {
            comment_marker: Some("<!-- preview-frontend -->".into()),
            url_contains: Some("preview.example.com".into()),
            ..PreviewSpec::default()
        };
        let comments = vec![
            "<!-- preview-frontend -->\n**https://pr-7.preview.example.com** · commit `abc1234`"
                .to_string(),
            "nice https://other.preview.example.com".to_string(),
        ];
        let seen = preview_from_comments(&spec, &comments, Some("abc1234def")).unwrap();
        assert_eq!(seen.url, "https://pr-7.preview.example.com");
        assert!(seen.current);
        assert!(
            !preview_from_comments(&spec, &comments, Some("fff0000"))
                .unwrap()
                .current
        );
        assert_eq!(preview_from_comments(&spec, &comments[1..], None), None);
    }

    #[test]
    fn a_components_port_is_kept_and_exported_under_its_own_names() {
        assert_eq!(port_name("api-proxy"), "test-env:api-proxy");
        assert_eq!(port_export("api-proxy"), "OKENA_TEST_ENV_PORT_API_PROXY");
    }

    #[test]
    fn a_local_run_links_the_web_app_and_the_api_with_their_health() {
        let mut spec = webapp_like();
        spec.components[0].health = Some("/health".into());
        spec.components[1].health = Some("tcp".into());
        spec.components[1].description = Some("The Vite app".into());
        let planned = plan(&spec, &vars("local", &[("web", 41000), ("api", 41001)])).unwrap();
        let links = links_of(&planned, "local");
        assert_eq!(
            links
                .iter()
                .map(|l| (l.label.as_str(), l.role.as_deref(), l.url.as_str()))
                .collect::<Vec<_>>(),
            [
                ("API", Some("api"), "http://devbox-me-code:41001"),
                ("Web", Some("web"), "http://devbox-me-code:41000"),
            ]
        );
        assert_eq!(
            links[0].health.as_deref(),
            Some("http://127.0.0.1:41001/health")
        );
        assert_eq!(links[1].health.as_deref(), Some("tcp://127.0.0.1:41000"));
        assert_eq!(links[1].description.as_deref(), Some("The Vite app"));
        assert_eq!(links[1].tags, ["local"]);
    }

    #[test]
    fn validation_plans_every_mode_and_names_the_one_that_breaks() {
        let all_dirs = |_: &str| true;
        assert!(validate(&webapp_like(), all_dirs).is_empty());

        let mut spec = webapp_like();
        spec.backends.get_mut("staging").unwrap().env =
            [("API".to_string(), "{{stagng_url}}".to_string())].into();
        let found = validate(&spec, all_dirs);
        assert_eq!(found.len(), 1, "{found:?}");
        assert!(found[0].starts_with("mode `staging`:"), "{found:?}");
        assert!(found[0].contains("stagng_url"), "{found:?}");
    }

    #[test]
    fn validation_names_missing_directories_and_bad_health() {
        let spec = webapp_like();
        let found = validate(&spec, |dir| dir == "frontend");
        assert_eq!(
            found,
            ["component `api`: cwd `backend` is not a directory of the checkout"]
        );

        let mut spec = webapp_like();
        spec.components[1].health = Some("health".into());
        let found = validate(&spec, |_| true);
        assert_eq!(
            found,
            ["component `web`: health is an http path starting with `/`, or `tcp`"]
        );

        let mut spec = webapp_like();
        spec.components[1].port_env = None;
        spec.components[1].health = Some("/".into());
        let found = validate(&spec, |_| true);
        assert_eq!(
            found,
            ["component `web`: health needs a port (set port_env)"]
        );
    }

    #[test]
    fn validation_wants_something_to_run_and_a_preview_it_can_find() {
        let found = validate(&TestEnvSpec::default(), |_| true);
        assert_eq!(
            found,
            ["test_env has no components and no preview: nothing to run"]
        );

        let spec = TestEnvSpec {
            preview: Some(PreviewSpec::default()),
            ..TestEnvSpec::default()
        };
        let found = validate(&spec, |_| true);
        assert!(
            found.iter().any(|f| f.starts_with("preview says neither")),
            "{found:?}"
        );

        let spec = TestEnvSpec {
            preview: Some(PreviewSpec {
                url: Some("https://pr-{{pr}}.{{zone}}".into()),
                ..PreviewSpec::default()
            }),
            ..TestEnvSpec::default()
        };
        let found = validate(&spec, |_| true);
        assert_eq!(found, ["preview.url: unknown template variable `{{zone}}`"]);
    }

    #[test]
    fn okena_yaml_wins_over_the_detected_spec_which_wins_over_the_guess() {
        let config = webapp_like();
        let mut proposed = webapp_like();
        proposed.default_backend = Some("staging".into());
        let guessed = || {
            detect(|f| (f == "package.json").then(|| r#"{"scripts":{"dev":"vite"}}"#.to_string()))
        };

        let (spec, source) = choose(Some(config.clone()), Some(proposed.clone()), guessed).unwrap();
        assert_eq!((spec, source), (config, Source::Config));

        // An okena.yaml whose test_env says nothing does not hide the rest.
        let (spec, source) = choose(
            Some(TestEnvSpec::default()),
            Some(proposed.clone()),
            guessed,
        )
        .unwrap();
        assert_eq!((spec, source), (proposed, Source::Proposed));

        let (_, source) = choose(None, None, guessed).unwrap();
        assert_eq!(source, Source::Detected);
        assert_eq!(choose(None, Some(TestEnvSpec::default()), || None), None);
    }

    #[test]
    fn a_detected_spec_is_kept_per_repository_under_a_file_name_of_its_own() {
        assert_eq!(
            repo_key(Some("Acme/webapp"), "/Users/me/p/webapp"),
            "github.com/acme/webapp"
        );
        assert_eq!(repo_key(None, "/Users/me/p/webapp"), "/Users/me/p/webapp");
        assert_eq!(
            stored_file_name("github.com/acme/webapp"),
            "github-com-acme-webapp.yaml"
        );
        assert_eq!(stored_file_name("///"), "repository.yaml");

        let stored = StoredTestEnv {
            repo: "github.com/acme/webapp".into(),
            updated_at: 7,
            verified: vec!["dev".into()],
            test_env: webapp_like(),
            ..StoredTestEnv::default()
        };
        let json = serde_json::to_string(&stored).unwrap();
        assert_eq!(
            serde_json::from_str::<StoredTestEnv>(&json).unwrap(),
            stored
        );
    }

    #[test]
    fn a_link_from_an_older_daemon_reads_without_role_or_tags() {
        let link: Link =
            serde_json::from_str(r#"{"label":"dev server","url":"http://x:1"}"#).unwrap();
        assert_eq!(link.role, None);
        assert!(link.tags.is_empty());
    }

    #[test]
    fn a_mode_is_said_in_plain_words() {
        let mut spec = webapp_like();
        assert_eq!(mode_label("local"), "Local");
        assert_eq!(mode_label("staging"), "Staging");
        assert_eq!(
            mode_summary(&spec, "dev"),
            "Web on this machine, API calls forwarded to api.dev.example.com"
        );
        assert_eq!(mode_summary(&spec, "local"), "Web and API on this machine");
        spec.components[1].label = Some("Vite".into());
        assert_eq!(mode_summary(&spec, "local"), "Vite and API on this machine");
        spec.components.remove(0);
        spec.backends.clear();
        assert_eq!(mode_summary(&spec, "local"), "Vite on this machine");
        assert_eq!(
            and_list(&["A".into(), "B".into(), "C".into()]),
            "A, B and C"
        );
    }

    #[test]
    fn a_preview_is_said_by_how_it_is_asked_for() {
        let labelled = PreviewSpec {
            label: Some("preview".into()),
            ..PreviewSpec::default()
        };
        assert_eq!(
            preview_summary(&labelled),
            "Adds the `preview` label to this branch's pull request; the link appears when the deploy finishes"
        );
        assert!(preview_summary(&preview()).starts_with("Runs the preview.yml workflow"));
        assert!(preview_summary(&PreviewSpec::default()).starts_with("Shows"));
    }

    #[test]
    fn requirements_belong_to_their_modes_and_are_checked_for_shape() {
        let mut spec = webapp_like();
        spec.requires = vec![
            Requirement {
                label: "uv".into(),
                program: Some("uv".into()),
                ..Requirement::default()
            },
            Requirement {
                label: "Staging env".into(),
                file: Some("frontend/.env.staging".into()),
                modes: vec!["staging".into()],
                ..Requirement::default()
            },
            Requirement {
                label: "gh login".into(),
                command: Some("gh auth status".into()),
                modes: vec!["preview".into()],
                ..Requirement::default()
            },
        ];
        assert!(problems(&spec).is_empty(), "{:?}", problems(&spec));
        let labels = |mode: &str| {
            requirements_for(&spec, mode)
                .iter()
                .map(|r| r.label.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(labels("staging"), ["uv", "Staging env"]);
        assert_eq!(labels("dev"), ["uv"]);
        assert_eq!(labels("preview"), ["gh login"]);

        spec.requires.push(Requirement {
            label: "both".into(),
            file: Some("a".into()),
            command: Some("true".into()),
            modes: vec!["qa".into()],
            ..Requirement::default()
        });
        spec.requires.push(Requirement {
            label: "escape".into(),
            file: Some("../secret".into()),
            ..Requirement::default()
        });
        let found = problems(&spec);
        assert!(found.iter().any(|p| p.contains("exactly one")), "{found:?}");
        assert!(
            found.iter().any(|p| p.contains("no mode `qa`")),
            "{found:?}"
        );
        assert!(
            found.iter().any(|p| p.contains("inside the checkout")),
            "{found:?}"
        );
    }

    fn link(url: &str) -> Link {
        Link {
            url: url.into(),
            ..Link::default()
        }
    }

    #[test]
    fn every_address_can_be_asked() {
        assert_eq!(
            probe_target(&link("http://localhost:41000")).as_deref(),
            Some("tcp://127.0.0.1:41000")
        );
        assert_eq!(
            probe_target(&link("http://devbox-me:42010/app?x=1")).as_deref(),
            Some("tcp://devbox-me:42010")
        );
        assert_eq!(
            probe_target(&link("https://pr-1.preview.dev.x.ai")).as_deref(),
            Some("tcp://pr-1.preview.dev.x.ai:443")
        );
        let own = Link {
            health: Some("http://127.0.0.1:41000/health".into()),
            ..link("http://localhost:41000")
        };
        assert_eq!(
            probe_target(&own).as_deref(),
            Some("http://127.0.0.1:41000/health")
        );
        assert_eq!(probe_target(&link("ftp://x")), None);
    }

    fn up() -> Option<HealthSeen> {
        Some(HealthSeen {
            up: true,
            down_for_ms: 0,
        })
    }

    fn down(ms: u64) -> Option<HealthSeen> {
        Some(HealthSeen {
            up: false,
            down_for_ms: ms,
        })
    }

    fn running(status: &str) -> ServiceSeen {
        ServiceSeen {
            status: status.into(),
            exit_code: None,
        }
    }

    #[test]
    fn okenas_own_environment_runs_only_while_its_processes_run_and_answer() {
        let record = TestEnvRecord {
            services: vec!["test-env: web".into(), "test-env: api".into()],
            links: vec![link("http://localhost:47000")],
            ..TestEnvRecord::default()
        };
        let both = [running("running"), running("running")];
        assert_eq!(liveness(&record, &both, &[up()]), Liveness::Running);
        // Alive, address not answering yet, then for too long.
        assert_eq!(liveness(&record, &both, &[down(2_000)]), Liveness::Starting);
        assert_eq!(
            liveness(&record, &both, &[down(31_000)]),
            Liveness::NotResponding
        );
        assert_eq!(liveness(&record, &both, &[None]), Liveness::Starting);
        // A process is gone (okena restarted, or it was removed).
        assert_eq!(liveness(&record, &both[..1], &[up()]), Liveness::Stopped);
        assert_eq!(liveness(&record, &[], &[up()]), Liveness::Stopped);
        // A process exited.
        let crashed = [
            ServiceSeen {
                status: "crashed".into(),
                exit_code: Some(1),
            },
            running("running"),
        ];
        assert_eq!(
            liveness(&record, &crashed, &[up()]),
            Liveness::Crashed { exit_code: Some(1) }
        );
        assert_eq!(
            liveness(&record, &[running("stopped"), running("running")], &[up()]),
            Liveness::Stopped
        );
        assert_eq!(
            liveness(
                &record,
                &[running("starting"), running("running")],
                &[down(60_000)]
            ),
            Liveness::Starting
        );
        assert!(liveness(&record, &[], &[]).is_dead());
    }

    #[test]
    fn an_agents_environment_runs_only_while_its_address_answers() {
        let record = TestEnvRecord {
            source: Source::Agent,
            links: vec![link("http://localhost:41000")],
            ..TestEnvRecord::default()
        };
        assert_eq!(liveness(&record, &[], &[None]), Liveness::Unknown);
        assert_eq!(liveness(&record, &[], &[up()]), Liveness::Running);
        assert_eq!(liveness(&record, &[], &[down(5_000)]), Liveness::Unknown);
        assert_eq!(
            liveness(&record, &[], &[down(30_000)]),
            Liveness::NotResponding
        );
        assert_eq!(
            liveness(&record, &[], &[up(), down(40_000)]),
            Liveness::NotResponding
        );
        let no_links = TestEnvRecord {
            source: Source::Agent,
            ..TestEnvRecord::default()
        };
        assert_eq!(liveness(&no_links, &[], &[]), Liveness::Unknown);
        let stopped = TestEnvRecord {
            state: EnvState::Stopped,
            ..record.clone()
        };
        assert_eq!(liveness(&stopped, &[], &[up()]), Liveness::Stopped);
    }

    #[test]
    fn a_restart_stops_okenas_environments_and_leaves_the_others_to_be_asked() {
        let mut records = vec![
            TestEnvRecord {
                checkout_id: "a".into(),
                services: vec!["test-env: web".into()],
                ..TestEnvRecord::default()
            },
            TestEnvRecord {
                checkout_id: "b".into(),
                source: Source::Agent,
                ..TestEnvRecord::default()
            },
            TestEnvRecord {
                checkout_id: "c".into(),
                state: EnvState::WaitingForAgent,
                ..TestEnvRecord::default()
            },
            TestEnvRecord {
                checkout_id: "d".into(),
                target: Target::Preview,
                ..TestEnvRecord::default()
            },
        ];
        assert!(settle_after_restart(&mut records, 7));
        assert_eq!(records[0].state, EnvState::Stopped);
        assert!(records[0].detail.as_deref().unwrap().contains("restarted"));
        assert_eq!(records[1].state, EnvState::Running);
        assert_eq!(records[2].state, EnvState::Stopped);
        assert_eq!(records[3].state, EnvState::Running);
        assert!(!settle_after_restart(&mut records, 8));
    }

    #[test]
    fn test_environment_ports_stay_clear_of_per_worktree_ones() {
        let default = crate::worktree_setup::PortRange {
            start: 41000,
            end: 49999,
        };
        let ports = test_env_ports(default, None);
        assert_eq!(ports, TEST_ENV_PORTS);
        // A typical devbox setup: backends 41000 + 10·n, frontends 42000 + 10·n,
        // n up to 90.
        for n in 0..=90u16 {
            for base in [41000u16, 42000] {
                let port = base + 10 * n;
                assert!(!(ports.start..=ports.end).contains(&port), "{port}");
            }
        }
        let narrow = crate::worktree_setup::PortRange {
            start: 20000,
            end: 20999,
        };
        assert_eq!(
            test_env_ports(narrow, None),
            crate::worktree_setup::PortRange {
                start: 20750,
                end: 20999
            }
        );
        let mine = crate::worktree_setup::PortRange {
            start: 30000,
            end: 30100,
        };
        assert_eq!(test_env_ports(default, Some(mine)), mine);
    }
}
