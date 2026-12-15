//! The agent launcher: a quick-pick for starting an agent, like the command
//! palette is for commands.
//!
//! Two steps, each one searchable list:
//!
//! 1. **Where.** One machine's projects at a time, and the machine with no
//!    project. Machines are tabs: Cmd/Ctrl+1..9 picks the Nth, Tab cycles
//!    them, and `@name` in the search jumps to the first machine it names.
//! 2. **What.** Each agent okena can start, a plain terminal, work on a task
//!    (a third list, of the space's open tasks) or the New agent dialog for a
//!    goal, context and the rest.
//!
//! Shortcuts skip the second step: Cmd/Ctrl+Enter on a place opens the dialog,
//! Alt+Enter lists its tasks.

use crate::keybindings::{
    Cancel, SwitchToSpace1, SwitchToSpace2, SwitchToSpace3, SwitchToSpace4, SwitchToSpace5,
    SwitchToSpace6, SwitchToSpace7, SwitchToSpace8, SwitchToSpace9,
};
use crate::theme::{theme, with_alpha};
use crate::ui::tokens::{ui_text, ui_text_ms};
use crate::views::components::list_overlay::FilterResult;
use crate::views::components::{
    ListOverlayConfig, ListOverlayState, badge, keyboard_hints_footer, modal_backdrop,
    modal_content,
};
use crate::views::host_route;
use crate::workspace::focus::FocusManager;
use crate::workspace::state::{WindowId, Workspace};
use gpui::prelude::*;
use gpui::*;
use gpui_component::{h_flex, v_flex};
use okena_core::api::ActionRequest;
use okena_core::tasks::{Task, TaskState};
use okena_transport::remote_action::RemoteActionClient;
use okena_ui::empty_state::empty_state;
use okena_ui::selectable_list::selectable_list_item;
use okena_workspace::requests::NewAgentPrefill;

/// How many places the launcher remembers to list first.
const RECENT_LIMIT: usize = 20;

/// What the last launches were, so the next one starts there.
#[derive(Default, Clone)]
struct AgentLauncherMemory {
    /// Places, most recent first, by [`Target::key`].
    recent: Vec<String>,
    /// The machine last launched on.
    host: Option<String>,
    /// The command last started: an agent, or empty for a plain terminal.
    command: Option<String>,
}

impl Global for AgentLauncherMemory {}

fn memory(cx: &App) -> AgentLauncherMemory {
    cx.try_global::<AgentLauncherMemory>()
        .cloned()
        .unwrap_or_default()
}

pub enum AgentLauncherEvent {
    Close,
    /// Close, and open the New agent dialog filled in with this.
    Configure(Box<NewAgentPrefill>),
}

/// A machine agents can run on.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Host {
    id: String,
    name: String,
}

/// Somewhere an agent can run.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Target {
    /// The project, by the id this client shows; `None` runs the agent in
    /// the machine's projects root.
    project_id: Option<String>,
    name: String,
    path: String,
    /// The connection the agent runs on.
    host: String,
    host_name: String,
}

impl Target {
    /// What the launcher remembers a launch by.
    fn key(&self) -> String {
        format!("{}\u{0}{}", self.host, self.project_id.as_deref().unwrap_or(""))
    }
}

/// What to start in a place.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Kind {
    /// An agent, or with an empty command a plain terminal.
    Start {
        command: String,
        label: String,
        icon: String,
        accent: u32,
    },
    Task,
    Configure,
}

impl Kind {
    fn label(&self) -> &str {
        match self {
            Kind::Start { label, .. } => label,
            Kind::Task => "Work on a task…",
            Kind::Configure => "Goal & options…",
        }
    }

    fn description(&self) -> &'static str {
        match self {
            Kind::Start { command, .. } if command.is_empty() => "A plain shell, no agent",
            Kind::Start { .. } => "With okena's MCP, waiting for you — no opening prompt",
            Kind::Task => "Pick one of the space's tasks; work starts on its branch",
            Kind::Configure => "The full dialog: a goal, context, model, name",
        }
    }
}

#[derive(Clone)]
enum Row {
    Place(Target),
    Kind(Kind),
    Task(Task),
}

/// Which list is showing.
#[derive(Clone)]
enum Step {
    Places,
    Kinds { target: Target },
    Tasks { target: Target, loading: bool },
}

/// Every term of `query` is in some field, in any order.
fn matches(fields: &[&str], terms: &[&str]) -> bool {
    terms.iter().all(|term| {
        let term = term.to_lowercase();
        fields.iter().any(|f| f.to_lowercase().contains(&term))
    })
}

/// A query split into the machine it names with `@`, if any, and the rest.
fn parse_query(query: &str) -> (Option<&str>, Vec<&str>) {
    let mut machine = None;
    let mut terms = Vec::new();
    for word in query.split_whitespace() {
        match word.strip_prefix('@') {
            Some(name) => machine = Some(name),
            None => terms.push(word),
        }
    }
    (machine, terms)
}

/// The first machine whose name starts with `name`, else contains it.
fn find_host(hosts: &[Host], name: &str) -> Option<usize> {
    let name = name.to_lowercase();
    if name.is_empty() {
        return None;
    }
    hosts
        .iter()
        .position(|h| h.name.to_lowercase().starts_with(&name))
        .or_else(|| {
            hosts
                .iter()
                .position(|h| h.name.to_lowercase().contains(&name))
        })
}

/// Recently used first, in the order they were used; the rest keep theirs.
fn order_by_recent(targets: &mut [Target], recent: &[String]) {
    let rank = |t: &Target| recent.iter().position(|k| *k == t.key()).unwrap_or(usize::MAX);
    targets.sort_by_key(rank);
}

/// The kinds offered in a place: the agents, the last one used first, then a
/// plain terminal, then the two that go further.
fn kinds(agents: Vec<Kind>, has_project: bool, last: Option<&str>) -> Vec<Kind> {
    let mut starts = agents;
    if let Some(last) = last
        && let Some(at) = starts
            .iter()
            .position(|k| matches!(k, Kind::Start { command, .. } if command == last))
    {
        let kind = starts.remove(at);
        starts.insert(0, kind);
    }
    if has_project {
        starts.push(Kind::Task);
    }
    starts.push(Kind::Configure);
    starts
}

/// A task someone could still start work on.
fn is_open(task: &Task) -> bool {
    !matches!(task.state, TaskState::Done | TaskState::Canceled)
}

pub struct AgentLauncher {
    client: RemoteActionClient,
    workspace: Entity<Workspace>,
    focus_manager: Entity<FocusManager>,
    window_id: WindowId,
    focus_handle: FocusHandle,
    state: ListOverlayState<Row>,
    hosts: Vec<Host>,
    /// Index into `hosts` of the machine whose places show.
    host: usize,
    /// Every place on every machine, recent first.
    targets: Vec<Target>,
    step: Step,
    starting: bool,
    error: Option<String>,
    /// The task whose start is being sent, by provider id.
    pending_task: Option<String>,
    /// A task refused for its claim (`okena_core::claims`): choosing it again
    /// starts it anyway.
    claimed: Option<String>,
}

impl AgentLauncher {
    pub fn new(
        client: RemoteActionClient,
        workspace: Entity<Workspace>,
        focus_manager: Entity<FocusManager>,
        window_id: WindowId,
        cx: &mut Context<Self>,
    ) -> Self {
        let (hosts, targets) = Self::collect(&client, &workspace, cx);
        let host = memory(cx)
            .host
            .and_then(|last| hosts.iter().position(|h| h.id == last))
            .unwrap_or(0);
        let config = ListOverlayConfig::new("Start an agent")
            .searchable(SEARCH_PLACES)
            .size(620.0, 480.0)
            .key_context("AgentLauncher");
        let state = ListOverlayState::new(Vec::new(), config, cx);
        let focus_handle = state.focus_handle.clone();
        state.on_search_changed(cx, |this: &mut Self, cx| this.refresh(cx));
        let mut this = Self {
            client,
            workspace,
            focus_manager,
            window_id,
            focus_handle,
            state,
            hosts,
            host,
            targets,
            step: Step::Places,
            starting: false,
            error: None,
            pending_task: None,
            claimed: None,
        };
        this.refresh(cx);
        this
    }

    /// The machines, this one first, and every place on them.
    fn collect(
        client: &RemoteActionClient,
        workspace: &Entity<Workspace>,
        cx: &App,
    ) -> (Vec<Host>, Vec<Target>) {
        let local = client.connection_id().to_string();
        let mut hosts = vec![Host {
            id: local.clone(),
            name: host_route::host_name(&local, cx),
        }];
        for (id, name) in host_route::connected_remotes(cx) {
            hosts.push(Host { id, name });
        }

        let mut targets: Vec<Target> = Vec::new();
        for p in workspace.read(cx).projects() {
            // Repositories: a worktree belongs to work in flight and a session
            // is an agent, so neither is somewhere to start one — the same
            // rule the New agent dialog's project picker follows.
            if p.worktree_info.is_some() || p.is_any_agent_session() {
                continue;
            }
            let host = host_route::connection_of(&p.id).unwrap_or(&local).to_string();
            if !hosts.iter().any(|h| h.id == host) {
                hosts.push(Host {
                    id: host.clone(),
                    name: host_route::host_name(&host, cx),
                });
            }
            targets.push(Target {
                project_id: Some(p.id.clone()),
                name: p.name.clone(),
                path: p.path.clone(),
                host_name: host_route::host_name(&host, cx),
                host,
            });
        }
        order_by_recent(&mut targets, &memory(cx).recent);
        (hosts, targets)
    }

    /// The places on the machine showing: its projects, then no project.
    fn places(&self) -> Vec<Target> {
        let Some(host) = self.hosts.get(self.host) else {
            return Vec::new();
        };
        let mut places: Vec<Target> = self
            .targets
            .iter()
            .filter(|t| t.host == host.id)
            .cloned()
            .collect();
        places.push(Target {
            project_id: None,
            name: "No project".to_string(),
            path: "The projects root".to_string(),
            host: host.id.clone(),
            host_name: host.name.clone(),
        });
        places
    }

    /// The agents okena offers, the configured one first, and a terminal.
    fn agent_kinds(cx: &App) -> Vec<Kind> {
        let t = theme(cx);
        let configured = crate::settings::settings(cx).harness.agent_command.clone();
        let mut options = crate::views::agent_session::launch_options(configured.as_deref(), &t);
        options.push(crate::views::agent_session::no_agent_option("Terminal", &t));
        options
            .into_iter()
            .map(|o| Kind::Start {
                command: o.command.to_string(),
                label: o.label.to_string(),
                icon: o.icon.to_string(),
                accent: o.accent,
            })
            .collect()
    }

    /// The agent a start with no kind picked runs: the last one used, else
    /// the first offered. Never the daemon's fallback, which with no agent
    /// configured is a plain shell.
    fn default_command(cx: &App) -> String {
        let configured = crate::settings::settings(cx).harness.agent_command.clone();
        memory(cx)
            .command
            .filter(|c| !c.is_empty())
            .or_else(|| {
                crate::views::agent_session::offered_commands(configured.as_deref())
                    .into_iter()
                    .next()
            })
            .unwrap_or_else(|| "claude".to_string())
    }

    fn remember(target: &Target, command: Option<&str>, cx: &mut App) {
        let mut memory = memory(cx);
        let key = target.key();
        memory.recent.retain(|k| *k != key);
        memory.recent.insert(0, key);
        memory.recent.truncate(RECENT_LIMIT);
        memory.host = Some(target.host.clone());
        if let Some(command) = command {
            memory.command = Some(command.to_string());
        }
        cx.set_global(memory);
    }

    /// Rebuild the list for the step and the query.
    fn refresh(&mut self, cx: &mut Context<Self>) {
        let query = self.state.search_query(cx);
        let (machine, terms) = parse_query(&query);
        if matches!(self.step, Step::Places)
            && let Some(at) = machine.and_then(|m| find_host(&self.hosts, m))
        {
            self.host = at;
        }
        let rows: Vec<Row> = match &self.step {
            Step::Places => self.places().into_iter().map(Row::Place).collect(),
            Step::Kinds { target } => kinds(
                Self::agent_kinds(cx),
                target.project_id.is_some(),
                memory(cx).command.as_deref(),
            )
            .into_iter()
            .map(Row::Kind)
            .collect(),
            // Tasks arrive from the daemon; filtering keeps what came.
            Step::Tasks { .. } => std::mem::take(&mut self.state.items),
        };
        let filtered = rows
            .iter()
            .enumerate()
            .filter(|(_, row)| match row {
                Row::Place(t) => matches(&[&t.name, &t.path], &terms),
                Row::Kind(k) => matches(&[k.label()], &terms),
                Row::Task(t) => matches(&[&t.display_key, &t.title, &t.state_name], &terms),
            })
            .map(|(i, _)| FilterResult::new(i))
            .collect();
        self.state.items = rows;
        self.state.set_filtered(filtered);
        cx.notify();
    }

    /// Move to `step`, with an empty query.
    fn go(&mut self, step: Step, cx: &mut Context<Self>) {
        self.step = step;
        self.error = None;
        let placeholder = match &self.step {
            Step::Places => SEARCH_PLACES,
            Step::Kinds { .. } => "Start…",
            Step::Tasks { .. } => "Search tasks",
        };
        if let Some(input) = self.state.search_input.clone() {
            input.update(cx, |input, cx| {
                input.set_placeholder(placeholder);
                // Refilters through the input's change event when it changes.
                input.set_value("", cx);
            });
        }
        self.refresh(cx);
    }

    fn set_host(&mut self, index: usize, cx: &mut Context<Self>) {
        if index >= self.hosts.len() {
            return;
        }
        if !matches!(self.step, Step::Places) {
            self.go(Step::Places, cx);
        }
        self.host = index;
        self.error = None;
        // A typed `@machine` would pull it straight back.
        let query = self.state.search_query(cx);
        if query.contains('@')
            && let Some(input) = self.state.search_input.clone()
        {
            let kept = parse_query(&query).1.join(" ");
            input.update(cx, |input, cx| input.set_value(&kept, cx));
        }
        self.refresh(cx);
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(AgentLauncherEvent::Close);
    }

    /// Esc: one step back, closing from the first.
    fn back(&mut self, cx: &mut Context<Self>) {
        match self.step.clone() {
            Step::Places => self.close(cx),
            Step::Kinds { target } => {
                self.go(Step::Places, cx);
                self.select_place(&target);
            }
            Step::Tasks { target, .. } => self.go(Step::Kinds { target }, cx),
        }
    }

    /// Put the highlight back on `target`, coming back to the places.
    fn select_place(&mut self, target: &Target) {
        if let Some(at) = self.state.filtered.iter().position(
            |f| matches!(&self.state.items[f.index], Row::Place(t) if t == target),
        ) {
            self.state.selected_index = at;
            self.state.scroll_to_selected();
        }
    }

    /// The client of the daemon `target` runs on, and its project ids as that
    /// daemon knows them.
    fn route(&self, target: &Target, cx: &App) -> Result<(RemoteActionClient, Vec<String>), String> {
        match &target.project_id {
            Some(id) => host_route::route(&self.client, std::slice::from_ref(id), cx),
            None => host_route::client_for_host(&self.client, &target.host, cx)
                .map(|client| (client, Vec::new())),
        }
    }

    fn fail(&mut self, error: String, cx: &mut Context<Self>) {
        self.starting = false;
        let pending = self.pending_task.take();
        let error = match pending {
            Some(id) if okena_core::claims::is_refusal(&error) => {
                self.claimed = Some(id);
                let said = error
                    .split_once(okena_core::claims::REFUSED)
                    .map(|(_, rest)| rest.to_string())
                    .unwrap_or(error);
                format!("{said}. Choose it again to start anyway.")
            }
            _ => error,
        };
        self.error = Some(error);
        cx.notify();
    }

    /// Start `command` in `target`: an agent with no opening prompt, or with
    /// an empty command a plain terminal.
    fn start(&mut self, target: Target, command: String, cx: &mut Context<Self>) {
        if self.starting {
            return;
        }
        let (client, project_ids) = match self.route(&target, cx) {
            Ok(routed) => routed,
            Err(e) => return self.fail(e, cx),
        };
        Self::remember(&target, Some(&command), cx);
        self.starting = true;
        self.error = None;
        cx.notify();
        let request = ActionRequest::AgentStartSession {
            // No goal and no brief: the daemon starts the agent with no
            // opening prompt.
            goal: String::new(),
            brief: None,
            name: String::new(),
            root: String::new(),
            project_ids,
            // Always named: left to the daemon, an unconfigured agent is a
            // plain shell.
            agent_command: Some(command),
            model: None,
            task_draft: None,
            task: None,
            purpose: None,
            context: Vec::new(),
        };
        self.post(client, request, true, cx);
    }

    /// List the space's open tasks, to start work on one in `target`.
    fn pick_task(&mut self, target: Target, cx: &mut Context<Self>) {
        if target.project_id.is_none() {
            self.error = Some("Work on a task starts in a project: pick one first.".into());
            cx.notify();
            return;
        }
        self.state.items = Vec::new();
        self.go(
            Step::Tasks {
                target,
                loading: true,
            },
            cx,
        );

        let (provider, scope) = {
            let settings = crate::settings::settings_entity(cx).read(cx);
            let space = settings.settings.active_space();
            (space.connection_id().to_string(), space.tasks.clone())
        };
        // Listed by this machine's daemon, which holds the task credential —
        // as the Tasks view lists them.
        let client = self.client.clone();
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || {
                client
                    .post_action(ActionRequest::TasksList { provider, scope })
                    .and_then(|v| v.ok_or_else(|| "Missing task list".to_string()))
                    .and_then(|v| {
                        serde_json::from_value::<Vec<Task>>(v["tasks"].clone())
                            .map_err(|e| format!("Invalid task list: {e}"))
                    })
            })
            .await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    let Step::Tasks { loading, .. } = &mut this.step else {
                        return;
                    };
                    *loading = false;
                    match result {
                        Ok(tasks) => {
                            this.state.items =
                                tasks.into_iter().filter(is_open).map(Row::Task).collect();
                            this.refresh(cx);
                        }
                        Err(e) => this.fail(e, cx),
                    }
                });
            });
        })
        .detach();
    }

    /// Start work on `task` in the place picked.
    fn start_task(&mut self, task: Task, cx: &mut Context<Self>) {
        let Step::Tasks { target, .. } = &self.step else {
            return;
        };
        if self.starting {
            return;
        }
        let target = target.clone();
        let (client, project_ids) = match self.route(&target, cx) {
            Ok(routed) => routed,
            Err(e) => return self.fail(e, cx),
        };
        let command = Self::default_command(cx);
        // Chosen again after a refusal for its claim: start anyway.
        let claim = if self.claimed.as_deref() == Some(task.id.external_id.as_str()) {
            okena_core::claims::StartClaim::Override
        } else {
            okena_core::claims::StartClaim::Check
        };
        self.claimed = None;
        self.pending_task = Some(task.id.external_id.clone());
        // One agent per task: a session this desktop shows already on it.
        if claim == okena_core::claims::StartClaim::Check
            && let Some(busy) = self
                .workspace
                .read(cx)
                .projects()
                .iter()
                .find(|p| p.is_work_on(&task.id.external_id))
        {
            let message = okena_core::claims::refusal_local(&task.display_key, &busy.name);
            return self.fail(message, cx);
        }
        Self::remember(&target, None, cx);
        self.starting = true;
        self.error = None;
        cx.notify();
        let provider = crate::settings::settings_entity(cx)
            .read(cx)
            .settings
            .active_space()
            .connection_id()
            .to_string();
        let request = ActionRequest::TaskStartWork {
            provider,
            task_external_id: task.id.external_id.clone(),
            project_ids,
            agent_root: None,
            // The provider's branch name for the task.
            branch: None,
            agent_command: Some(command),
            model: None,
            note: None,
            coordinate: false,
            also: Vec::new(),
            siblings: Vec::new(),
            branches: Default::default(),
            hand_picked: false,
            context: Vec::new(),
            started_by: None,
            claim,
            claim_note: None,
        };
        // Started from the launcher, so there is no place to keep: land in
        // its session, as for a bare agent.
        self.post(client, request, true, cx);
    }

    /// The New agent dialog, filled in with `target`.
    fn configure(&mut self, target: Target, cx: &mut Context<Self>) {
        let (client, project_ids) = match self.route(&target, cx) {
            Ok(routed) => routed,
            Err(e) => return self.fail(e, cx),
        };
        Self::remember(&target, None, cx);
        cx.emit(AgentLauncherEvent::Configure(Box::new(NewAgentPrefill {
            project_ids,
            connection_id: Some(client.connection_id().to_string()),
            ..Default::default()
        })));
    }

    /// Send a start, then close; with `focus`, land in the new session.
    fn post(
        &mut self,
        client: RemoteActionClient,
        request: ActionRequest,
        focus: bool,
        cx: &mut Context<Self>,
    ) {
        let workspace = self.workspace.clone();
        let focus_manager = self.focus_manager.clone();
        let window_id = self.window_id;
        let connection_id = client.connection_id().to_string();
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || {
                client
                    .post_action(request)
                    .and_then(|v| v.ok_or_else(|| "The daemon sent no result".to_string()))
            })
            .await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| match result {
                    Ok(value) => {
                        // A bare agent answers `project_id`; work on a task
                        // answers its session under `agent_session`.
                        if focus
                            && let Some(id) = value
                                .get("project_id")
                                .or_else(|| value.get("agent_session").and_then(|s| s.get("project_id")))
                                .and_then(|v| v.as_str())
                        {
                            crate::views::components::project_nav::focus_started(
                                &workspace,
                                &focus_manager,
                                window_id,
                                &connection_id,
                                id,
                                cx,
                            );
                        }
                        this.starting = false;
                        this.close(cx);
                    }
                    Err(e) => this.fail(e, cx),
                });
            });
        })
        .detach();
    }

    /// Enter with its modifiers, on the selected row.
    fn confirm(&mut self, modifiers: Modifiers, cx: &mut Context<Self>) {
        match self.state.selected_item().cloned() {
            Some(Row::Place(target)) => {
                if modifiers.platform || modifiers.control {
                    self.configure(target, cx);
                } else if modifiers.alt {
                    self.pick_task(target, cx);
                } else {
                    self.go(Step::Kinds { target }, cx);
                }
            }
            Some(Row::Kind(kind)) => {
                let Step::Kinds { target } = self.step.clone() else {
                    return;
                };
                match kind {
                    Kind::Start { command, .. } => self.start(target, command, cx),
                    Kind::Task => self.pick_task(target, cx),
                    Kind::Configure => self.configure(target, cx),
                }
            }
            Some(Row::Task(task)) => self.start_task(task, cx),
            None => {}
        }
    }

    fn render_hosts(&self, cx: &mut Context<Self>) -> Div {
        let t = theme(cx);
        h_flex()
            .gap(px(4.0))
            .px(px(12.0))
            .pt(px(10.0))
            .children(self.hosts.iter().enumerate().map(|(i, host)| {
                let active = i == self.host;
                h_flex()
                    .id(ElementId::Name(format!("agent-launcher-host-{i}").into()))
                    .gap(px(6.0))
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .when(active, |d| d.bg(rgb(t.bg_selection)))
                    .when(!active, |d| d.hover(|s| s.bg(rgb(t.bg_hover))))
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _window, cx| {
                            cx.stop_propagation();
                            this.set_host(i, cx);
                        }),
                    )
                    .child(
                        svg()
                            .path(if i == 0 {
                                "icons/laptop.svg"
                            } else {
                                "icons/server.svg"
                            })
                            .size(px(12.0))
                            .text_color(rgb(if active { t.text_primary } else { t.text_muted })),
                    )
                    .child(
                        div()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(if active { t.text_primary } else { t.text_secondary }))
                            .child(host.name.clone()),
                    )
                    .when(i < 9, |d| {
                        d.child(
                            div()
                                .text_size(ui_text(10.0, cx))
                                .text_color(rgb(t.text_muted))
                                .child(format!("{MOD}{}", i + 1)),
                        )
                    })
            }))
    }

    fn render_place(&self, target: &Target, selected: bool, cx: &App) -> Div {
        let t = theme(cx);
        h_flex()
            .flex_1()
            .min_w_0()
            .gap(px(10.0))
            .child(
                svg()
                    .path(if target.project_id.is_some() {
                        "icons/folder.svg"
                    } else {
                        "icons/terminal.svg"
                    })
                    .size(px(14.0))
                    .flex_shrink_0()
                    .text_color(rgb(if selected { t.text_primary } else { t.text_muted })),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(ui_text(13.0, cx))
                    .font_weight(FontWeight::MEDIUM)
                    .text_color(rgb(t.text_primary))
                    .child(target.name.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(target.path.clone()),
            )
    }

    fn render_kind(&self, kind: &Kind, cx: &App) -> Div {
        let t = theme(cx);
        let (icon, color) = match kind {
            Kind::Start { icon, accent, .. } => (icon.clone(), *accent),
            Kind::Task => ("icons/kanban.svg".to_string(), t.text_secondary),
            Kind::Configure => ("icons/settings.svg".to_string(), t.text_secondary),
        };
        h_flex()
            .flex_1()
            .min_w_0()
            .gap(px(10.0))
            .child(
                div()
                    .size(px(22.0))
                    .flex_shrink_0()
                    .rounded(px(4.0))
                    .bg(with_alpha(color, 0.14))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(svg().path(icon).size(px(13.0)).text_color(rgb(color))),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .text_size(ui_text(13.0, cx))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(t.text_primary))
                            .child(kind.label().to_string()),
                    )
                    .child(
                        div()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child(kind.description()),
                    ),
            )
    }

    fn render_task(&self, task: &Task, cx: &App) -> Div {
        let t = theme(cx);
        h_flex()
            .flex_1()
            .min_w_0()
            .gap(px(10.0))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(ui_text_ms(cx))
                    .font_family("monospace")
                    .text_color(rgb(t.text_secondary))
                    .child(task.display_key.clone()),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_ellipsis()
                    .whitespace_nowrap()
                    .text_size(ui_text(13.0, cx))
                    .text_color(rgb(t.text_primary))
                    .child(task.title.clone()),
            )
            .child(badge(task.state_name.clone(), &t))
    }

    fn render_row(
        &self,
        filtered_index: usize,
        item_index: usize,
        cx: &mut Context<Self>,
    ) -> impl IntoElement + use<> {
        let t = theme(cx);
        let selected = filtered_index == self.state.selected_index;
        let content = match &self.state.items[item_index] {
            Row::Place(target) => self.render_place(target, selected, cx),
            Row::Kind(kind) => self.render_kind(kind, cx),
            Row::Task(task) => self.render_task(task, cx),
        };
        selectable_list_item(
            ElementId::Name(format!("agent-launcher-{filtered_index}").into()),
            selected,
            &t,
        )
        .on_mouse_down(
            MouseButton::Left,
            cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                cx.stop_propagation();
                this.state.selected_index = filtered_index;
                this.confirm(event.modifiers, cx);
            }),
        )
        .child(content)
    }

    /// The line above the list once a place is picked.
    fn heading(&self) -> Option<String> {
        match &self.step {
            Step::Places => None,
            Step::Kinds { target } => Some(format!("{} · {}", target.name, target.host_name)),
            Step::Tasks { target, .. } => Some(format!(
                "Work on a task in {} · {}",
                target.name, target.host_name
            )),
        }
    }

    /// What the footer says the keys do.
    fn hints(&self) -> Vec<(&'static str, &'static str)> {
        if self.starting {
            return vec![("", "Starting…")];
        }
        match &self.step {
            Step::Places => {
                let mut hints = vec![("↵", "choose"), (MORE_KEY, "goal & options")];
                if !matches!(
                    self.state.selected_item(),
                    Some(Row::Place(Target { project_id: None, .. }))
                ) {
                    hints.push(("⌥↵", "task"));
                }
                if self.hosts.len() > 1 {
                    hints.push(("Tab", "machine"));
                }
                hints.push(("Esc", "close"));
                hints
            }
            Step::Kinds { .. } => vec![("↵", "start"), ("Esc", "back")],
            Step::Tasks { .. } => vec![("↵", "start work"), ("Esc", "back")],
        }
    }
}

const SEARCH_PLACES: &str = "Search projects, or @machine";

#[cfg(target_os = "macos")]
const MOD: &str = "⌘";
#[cfg(not(target_os = "macos"))]
const MOD: &str = "Ctrl+";
#[cfg(target_os = "macos")]
const MORE_KEY: &str = "⌘↵";
#[cfg(not(target_os = "macos"))]
const MORE_KEY: &str = "Ctrl+↵";

impl EventEmitter<AgentLauncherEvent> for AgentLauncher {}

/// Cmd/Ctrl+N switches spaces everywhere else; in the launcher, whatever
/// those keys are bound to picks the Nth machine instead.
macro_rules! machine_keys {
    ($el:expr, $cx:expr, $($action:ident => $n:expr),* $(,)?) => {
        $el$(.on_action($cx.listener(|this, _: &$action, _window, cx| this.set_host($n, cx))))*
    };
}

impl Render for AgentLauncher {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let focus_handle = self.focus_handle.clone();
        let width = self.state.config.width;
        let max_height = self.state.config.max_height;
        self.state.focus_search(window, cx);

        let empty = match &self.step {
            Step::Tasks { loading: true, .. } => "Loading tasks…",
            Step::Tasks { .. } => "No open task matches",
            Step::Kinds { .. } => "Nothing matches",
            Step::Places => "No project on this machine matches",
        };
        let hints = self.hints();
        let heading = self.heading();
        let show_hosts = matches!(self.step, Step::Places);

        let backdrop = modal_backdrop("agent-launcher-backdrop", &t)
            .track_focus(&focus_handle)
            .key_context("AgentLauncher")
            .items_start()
            .pt(px(80.0))
            .on_action(cx.listener(|this, _: &Cancel, _window, cx| this.back(cx)));
        let backdrop = machine_keys!(backdrop, cx,
            SwitchToSpace1 => 0, SwitchToSpace2 => 1, SwitchToSpace3 => 2,
            SwitchToSpace4 => 3, SwitchToSpace5 => 4, SwitchToSpace6 => 5,
            SwitchToSpace7 => 6, SwitchToSpace8 => 7, SwitchToSpace9 => 8,
        );

        backdrop
            .capture_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                // Before the search input, which would take Tab.
                if event.keystroke.key == "tab"
                    && matches!(this.step, Step::Places)
                    && this.hosts.len() > 1
                {
                    cx.stop_propagation();
                    let n = this.hosts.len();
                    let next = if event.keystroke.modifiers.shift {
                        (this.host + n - 1) % n
                    } else {
                        (this.host + 1) % n
                    };
                    this.set_host(next, cx);
                }
            }))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                match event.keystroke.key.as_str() {
                    "up" => {
                        if this.state.select_prev() {
                            cx.notify();
                        }
                    }
                    "down" => {
                        if this.state.select_next() {
                            cx.notify();
                        }
                    }
                    "enter" => {
                        cx.stop_propagation();
                        this.confirm(event.keystroke.modifiers, cx);
                    }
                    _ => {}
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _window, cx| this.close(cx)),
            )
            .child(
                modal_content("agent-launcher-modal", &t)
                    .w(px(width))
                    .max_h(px(max_height))
                    .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                    .when(show_hosts, |d| d.child(self.render_hosts(cx)))
                    .children(heading.map(|heading| {
                        div()
                            .px(px(16.0))
                            .pt(px(10.0))
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_secondary))
                            .child(heading)
                    }))
                    .children(self.state.search_row(&t, cx))
                    .child(
                        div()
                            .id("agent-launcher-list")
                            .flex_1()
                            .overflow_y_scroll()
                            .track_scroll(&self.state.scroll_handle)
                            .children(
                                self.state
                                    .filtered
                                    .iter()
                                    .enumerate()
                                    .map(|(i, f)| (i, f.index))
                                    .collect::<Vec<_>>()
                                    .into_iter()
                                    .map(|(i, index)| self.render_row(i, index, cx)),
                            )
                            .when(self.state.is_empty(), |d| {
                                d.child(empty_state(empty, &t, cx))
                            }),
                    )
                    .children(self.error.clone().map(|e| {
                        div()
                            .mx(px(12.0))
                            .mb(px(8.0))
                            .px(px(10.0))
                            .py(px(6.0))
                            .rounded(px(4.0))
                            .bg(with_alpha(t.error, 0.1))
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.error))
                            .child(e)
                    }))
                    .child(keyboard_hints_footer(&hints, &t)),
            )
    }
}

impl_focusable!(AgentLauncher);

#[cfg(test)]
mod tests {
    // Not a glob: `gpui::*` would bring gpui's own `test` macro in.
    use super::{Host, Kind, Target, find_host, kinds, matches, order_by_recent, parse_query};

    fn target(name: &str, host: &str, project: Option<&str>) -> Target {
        Target {
            project_id: project.map(str::to_string),
            name: name.into(),
            path: format!("/p/{name}"),
            host: host.into(),
            host_name: host.into(),
        }
    }

    fn agent(command: &str) -> Kind {
        Kind::Start {
            command: command.into(),
            label: command.into(),
            icon: String::new(),
            accent: 0,
        }
    }

    #[test]
    fn every_term_matches_some_field_in_any_order() {
        let fields = ["okena", "/p/okena"];
        assert!(matches(&fields, &[]));
        assert!(matches(&fields, &["oke", "/p"]));
        assert!(matches(&fields, &["OKENA"]));
        assert!(!matches(&fields, &["okena", "nance"]));
    }

    #[test]
    fn an_at_word_names_a_machine_and_the_rest_searches() {
        assert_eq!(parse_query("@dev oke"), (Some("dev"), vec!["oke"]));
        assert_eq!(parse_query("oke"), (None, vec!["oke"]));
        let hosts = vec![
            Host { id: "local".into(), name: "This machine".into() },
            Host { id: "d".into(), name: "devbox-nima".into() },
            Host { id: "b".into(), name: "build-dev".into() },
        ];
        assert_eq!(find_host(&hosts, "dev"), Some(1), "a prefix wins");
        assert_eq!(find_host(&hosts, "-dev"), Some(2));
        assert_eq!(find_host(&hosts, "this"), Some(0));
        assert_eq!(find_host(&hosts, ""), None);
        assert_eq!(find_host(&hosts, "zz"), None);
    }

    #[test]
    fn recent_places_come_first_and_the_rest_keep_their_order() {
        let mut targets = vec![
            target("a", "local", Some("a")),
            target("b", "local", Some("b")),
            target("c", "devbox", Some("c")),
        ];
        let recent = vec![targets[2].key(), targets[1].key()];
        order_by_recent(&mut targets, &recent);
        let names: Vec<_> = targets.iter().map(|t| t.name.as_str()).collect();
        assert_eq!(names, ["c", "b", "a"]);
    }

    #[test]
    fn the_last_kind_leads_and_a_task_needs_a_project() {
        let offered = vec![agent("claude"), agent("codex"), agent("")];
        let in_project = kinds(offered.clone(), true, Some("codex"));
        assert_eq!(
            in_project,
            [agent("codex"), agent("claude"), agent(""), Kind::Task, Kind::Configure]
        );
        let no_project = kinds(offered, false, None);
        assert_eq!(
            no_project,
            [agent("claude"), agent("codex"), agent(""), Kind::Configure]
        );
    }
}
