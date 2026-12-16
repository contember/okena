//! Starting work on a Linear project from the Tasks view's project pane: one
//! launcher with three ways in, each a click away with sensible defaults.
//!
//! - **Agent**: one agent works on the project in its repository
//!   (`AgentStartSession`), briefed with the project's write-up and tickets.
//! - **Spec**: an agent shapes an OpenSpec change from the project and files
//!   its tickets in it (`SpecBuildStart`). Offered while the project carries
//!   no change.
//! - **Run**: agents build every ticket (`ProjectRunStart`); a project with no
//!   tickets yet has its run's lead break it down first.
//!
//! The agent and spec sessions are linked to the project as they start
//! (`AgentReportSpec` with `linear_project`), so they are listed under its
//! AGENTS at once. Where the work goes (machine, repository) and who does it
//! (agent, model) are read as one line of choices, each picked in place; the
//! defaults come from the project's change and agents, and Settings.
//! See `docs/reference/specs.md#a-linear-project-in-the-tasks-view`.

use super::HarnessPane;
use super::project_run::{agent_choices, current, next_agent};
use crate::theme::{theme, with_alpha};
use crate::ui::tokens::{ui_text, ui_text_md, ui_text_ms};
use crate::views::components::SimpleInput;
use crate::views::host_route;
use gpui::prelude::*;
use gpui::*;
use gpui_component::{h_flex, v_flex};
use okena_core::agent_loop::LoopGoal;
use okena_core::api::ActionRequest;
use okena_core::library::{LibraryOrigins, OriginType};
use okena_core::project_run::{DEFAULT_PARALLEL, MAX_PARALLEL, ProjectRunSpec};
use okena_core::spec_work::SpecLink;
use okena_core::tasks::{Task, TaskGroup};
use okena_ui::simple_input::SimpleInputState;

/// The ways to start work on a project.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum StartKind {
    #[default]
    Agent,
    Spec,
    Run,
}

impl StartKind {
    fn label(self) -> &'static str {
        match self {
            StartKind::Agent => "Agent",
            StartKind::Spec => "Spec",
            StartKind::Run => "Run",
        }
    }

    fn icon(self) -> &'static str {
        match self {
            StartKind::Agent => "icons/bot.svg",
            StartKind::Spec => "icons/file-text.svg",
            StartKind::Run => "icons/play.svg",
        }
    }

    fn button(self) -> &'static str {
        match self {
            StartKind::Agent => "Start agent",
            StartKind::Spec => "Start speccing",
            StartKind::Run => "Start run",
        }
    }
}

/// The launcher's choices. Each `None` is the default, worked out as it is
/// shown: the project's change and agents load after it is selected, and a
/// default picked then would be stale.
pub(crate) struct Launcher {
    /// The project these choices are for: another project starts afresh.
    group_id: String,
    kind: StartKind,
    /// Connection id of the machine; `None` is this one.
    machine: Option<String>,
    /// The repository, a client project id; `None` is the project's own.
    repo: Option<String>,
    /// `None` is the default agent in Settings.
    agent: Option<String>,
    /// `None` is the brief's model for the agent.
    model: Option<String>,
    max_parallel: usize,
    goal: LoopGoal,
    /// What to tell the agent, beyond the project itself. Optional.
    note: Entity<SimpleInputState>,
    busy: bool,
}

/// The ways offered for a project: a spec only while it carries no change,
/// a run only while none is active.
fn offered(has_change: bool, run_active: bool) -> Vec<StartKind> {
    let mut out = vec![StartKind::Agent];
    if !has_change {
        out.push(StartKind::Spec);
    }
    if !run_active {
        out.push(StartKind::Run);
    }
    out
}

/// The kind shown: the one picked when it is still offered, else the first.
fn shown_kind(picked: StartKind, offered: &[StartKind]) -> StartKind {
    if offered.contains(&picked) {
        picked
    } else {
        offered.first().copied().unwrap_or_default()
    }
}

/// The model after `current` for `agent`, wrapping back to the default.
fn next_model(agent: &str, current: Option<&str>) -> Option<String> {
    let choices = okena_core::agent_model::choices(agent);
    let at = current.and_then(|c| choices.iter().position(|m| *m == c));
    match at {
        None => choices.first().map(|m| m.to_string()),
        Some(i) => choices.get(i + 1).map(|m| m.to_string()),
    }
}

/// What the person sees the launcher do, for the kind and the project.
fn explain(kind: StartKind, repo: &str, tickets: usize, workers: usize) -> String {
    match kind {
        StartKind::Agent => format!(
            "One agent works on the project in {repo}: it reads the write-up and the tickets, \
             and does the work."
        ),
        StartKind::Spec => "An agent shapes an OpenSpec change from the project's write-up, \
                            asks what it leaves open, and files the change's tickets in this \
                            project."
            .to_string(),
        StartKind::Run if tickets == 0 => format!(
            "No tickets yet: the run's lead breaks the project into tickets, then up to \
             {workers} agents build them in order, and QA tests the result."
        ),
        StartKind::Run => format!(
            "Agents build the {tickets} ticket{} in blocked-by order, up to {workers} at a \
             time, then QA tests the Verify ticket.",
            if tickets == 1 { "" } else { "s" }
        ),
    }
}

/// The project as an agent is told it: name, page, write-up, open tickets.
fn project_context(group: &TaskGroup, description: Option<&str>, tasks: &[Task]) -> String {
    let mut out = format!("The Linear project \"{}\"", group.name);
    if let Some(url) = &group.url {
        out.push_str(&format!(" ({url})"));
    }
    out.push('.');
    match description.map(str::trim).filter(|d| !d.is_empty()) {
        Some(d) => out.push_str(&format!("\n\nIts write-up:\n\n{d}")),
        None => out.push_str("\n\nIt has no write-up."),
    }
    let open: Vec<String> = tasks
        .iter()
        .filter(|t| !t.state.is_closed())
        .map(|t| format!("- {} {}", t.display_key, t.title))
        .collect();
    if open.is_empty() {
        out.push_str("\n\nIt has no open tickets.");
    } else {
        out.push_str(&format!("\n\nIts open tickets:\n{}", open.join("\n")));
    }
    out
}

/// The opening brief of an agent working on the project.
fn agent_goal(project: &str, container: &str, note: &str) -> String {
    let ask = if note.is_empty() {
        "Work on this project: read the write-up and the tickets, ask me about anything they \
         leave open, then do the work."
            .to_string()
    } else {
        note.to_string()
    };
    format!(
        "{ask}\n\n{project}\n\nWhen you file a ticket for this work, file it in the project \
         (`okena_create_task` with `container` set to `{container}`)."
    )
}

/// What a spec session is told beyond the project's title.
fn spec_description(project: &str, container: &str, note: &str) -> String {
    let mut out = String::new();
    if !note.is_empty() {
        out.push_str(note);
        out.push_str("\n\n");
    }
    out.push_str(project);
    out.push_str(&format!(
        "\n\nThe project already exists: file the change's tickets in it \
         (`okena_create_task` with `container` set to `{container}`) rather than a new \
         project, and report it as the change's `linear_project`."
    ));
    out
}

/// The spec origin to shape a change in: the healthy one at the repository's
/// path. `None` leaves it to the machine's default origin.
fn spec_root_for(origins: &LibraryOrigins, repo_path: &str) -> Option<String> {
    let repo_path = repo_path.trim_end_matches('/');
    origins
        .origins
        .iter()
        .find(|o| {
            o.origin_type == OriginType::Spec
                && o.healthy
                && o.path.trim_end_matches('/') == repo_path
        })
        .map(|o| o.key.clone())
}

impl HarnessPane {
    /// The launcher for `group`, made fresh when the project changed.
    pub(super) fn ensure_launcher(&mut self, group: &TaskGroup, cx: &mut Context<Self>) {
        let pane = &mut self.tasks.projects.run;
        if pane
            .launcher
            .as_ref()
            .is_some_and(|l| l.group_id == group.id)
        {
            return;
        }
        let note = cx.new(|cx| {
            SimpleInputState::new(cx)
                .multiline()
                .placeholder("What should it focus on? (optional)")
        });
        pane.launcher = Some(Launcher {
            group_id: group.id.clone(),
            kind: StartKind::default(),
            machine: None,
            repo: None,
            agent: None,
            model: None,
            max_parallel: DEFAULT_PARALLEL,
            goal: LoopGoal::Merged,
            note,
            busy: false,
        });
    }

    fn launcher_mut(&mut self) -> Option<&mut Launcher> {
        self.tasks.projects.run.launcher.as_mut()
    }

    /// The launcher's choices with their defaults filled in:
    /// (machine, repository, agent).
    fn launcher_choices(&self, l: &Launcher, cx: &App) -> (String, Option<String>, Option<String>) {
        let machine = l
            .machine
            .clone()
            .unwrap_or_else(|| self.client.connection_id().to_string());
        let repos = self.run_repos(&machine, cx);
        let repo = l
            .repo
            .clone()
            .filter(|r| repos.iter().any(|(id, _)| id == r))
            .or_else(|| self.default_run_repo(&machine, cx));
        let agent = l.agent.clone().or_else(|| {
            crate::settings::settings(cx)
                .harness
                .agent_command
                .clone()
                .map(|a| a.trim().to_string())
                .filter(|a| !a.is_empty())
        });
        (machine, repo, agent)
    }

    /// The project's write-up, when it was read.
    fn project_description(&self, group: &TaskGroup) -> Option<String> {
        self.tasks
            .projects
            .detail
            .as_ref()
            .filter(|d| d.group.id == group.id)
            .and_then(|d| d.description.clone())
    }

    /// Start what the launcher shows, on its machine.
    fn start_from_launcher(
        &mut self,
        group: TaskGroup,
        kind: StartKind,
        change: Option<String>,
        tasks: Vec<Task>,
        cx: &mut Context<Self>,
    ) {
        let Some(l) = self.tasks.projects.run.launcher.as_ref() else {
            return;
        };
        if l.busy {
            return;
        }
        let (machine, repo, agent) = self.launcher_choices(l, cx);
        let Some(agent) = agent else {
            self.report_error(NO_AGENT, cx);
            return;
        };
        let client = match self.run_client(&machine, cx) {
            Ok(c) => c,
            Err(e) => {
                self.report_error(e, cx);
                return;
            }
        };
        let note = l.note.read(cx).value().trim().to_string();
        let model = l.model.clone();
        let (max_parallel, goal) = (l.max_parallel, l.goal);
        let daemon_repo = repo
            .as_deref()
            .map(|id| okena_transport::client::strip_prefix(id, client.connection_id()))
            .unwrap_or_default();
        let repo_path = repo
            .as_deref()
            .and_then(|id| self.workspace.read(cx).project(id).map(|p| p.path.clone()))
            .unwrap_or_default();
        if kind != StartKind::Run && repo.is_none() {
            self.report_error("Add the project's repository to okena first: the agent works in it", cx);
            return;
        }
        let description = self.project_description(&group);
        let context = project_context(&group, description.as_deref(), &tasks);
        // Linear's `container` takes the project by name; the link by page.
        let container = group.name.clone();
        let link_to = group.url.clone().unwrap_or_else(|| group.name.clone());
        let provider = self.tasks.provider.clone();

        if let Some(l) = self.launcher_mut() {
            l.busy = true;
        }
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || -> Result<&'static str, String> {
                // The session's id, to link to the project.
                let session = |v: Option<serde_json::Value>| {
                    v.and_then(|v| v["project_id"].as_str().map(str::to_string))
                        .ok_or_else(|| "the session started without an id".to_string())
                };
                let link = |project_id: String| {
                    let spec = SpecLink {
                        linear_project: Some(link_to.clone()),
                        ..Default::default()
                    };
                    // Best effort: the agent is up either way.
                    if let Err(e) =
                        client.post_action(ActionRequest::AgentReportSpec { project_id, spec })
                    {
                        log::info!("[tasks] linking the session to its project: {e}");
                    }
                };
                match kind {
                    StartKind::Agent => {
                        let reply = client.post_action(ActionRequest::AgentStartSession {
                            goal: agent_goal(&context, &container, &note),
                            brief: None,
                            name: container.clone(),
                            root: repo_path,
                            project_ids: vec![daemon_repo],
                            agent_command: Some(agent),
                            model,
                            task_draft: None,
                            task: None,
                            purpose: None,
                            context: Vec::new(),
                        })?;
                        link(session(reply)?);
                        Ok("Agent started on the project")
                    }
                    StartKind::Spec => {
                        // Shape it in the repository's own OpenSpec tree when
                        // it has one, else the machine's default origin.
                        let root = client
                            .post_action(ActionRequest::LibraryOrigins)
                            .ok()
                            .flatten()
                            .and_then(|v| serde_json::from_value::<LibraryOrigins>(v).ok())
                            .and_then(|o| spec_root_for(&o, &repo_path))
                            .unwrap_or_default();
                        let reply = client.post_action(ActionRequest::SpecBuildStart {
                            root,
                            title: container.clone(),
                            description: spec_description(&context, &container, &note),
                            sources: Vec::new(),
                            kind: None,
                            agent_command: Some(agent),
                            model,
                            context: Vec::new(),
                        })?;
                        link(session(reply)?);
                        Ok("Spec agent started on the project")
                    }
                    StartKind::Run => {
                        let mut spec = ProjectRunSpec::new(provider, group.id.clone());
                        spec.group_name = group.name.clone();
                        spec.group_url = group.url.clone();
                        spec.change = change;
                        spec.repo = daemon_repo;
                        spec.max_parallel = max_parallel;
                        spec.goal = goal;
                        spec.agent_command = Some(agent);
                        spec.model = model;
                        client.post_action(ActionRequest::ProjectRunStart { spec })?;
                        Ok("Project run started")
                    }
                }
            })
            .await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    if let Some(l) = this.launcher_mut() {
                        l.busy = false;
                    }
                    match result {
                        Ok(done) => {
                            this.report(done, cx);
                            if let Some(l) = this.tasks.projects.run.launcher.as_ref() {
                                let note = l.note.clone();
                                note.update(cx, |n, cx| n.set_value("", cx));
                            }
                            this.load_runs(cx);
                        }
                        Err(e) if crate::views::agent_session::is_older_daemon(&e) => {
                            this.report_error(crate::views::agent_session::OLDER_DAEMON, cx)
                        }
                        Err(e) => this.report_error(format!("Could not start: {e}"), cx),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// The START section: the active run, when there is one, then the
    /// launcher.
    pub(super) fn render_project_start(
        &self,
        group: &TaskGroup,
        change: Option<String>,
        tasks: &[Task],
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let pane = &self.tasks.projects.run;
        let mut body = v_flex().w_full().min_w_0().gap(px(8.0));
        let shown = (pane.loaded_for.as_deref() == Some(group.id.as_str()))
            .then(|| current(&pane.runs))
            .flatten();
        let run_active = shown.is_some_and(|(_, r)| r.status.is_active());
        if let Some((machine, run)) = shown {
            body = body.child(self.render_run_card(machine, run, cx));
        }
        if let Some(l) = &pane.launcher {
            body = body.child(self.render_launcher(group, l, change, tasks, run_active, cx));
        }
        let studio_group = group.clone();
        body = body.child(
            div()
                .id("project-run-studio")
                .cursor_pointer()
                .text_size(ui_text_ms(cx))
                .text_color(rgb(t.text_muted))
                .hover(|s| s.underline().text_color(rgb(t.button_primary_bg)))
                .child("Open the project studio")
                .on_click(cx.listener(move |this, _, _window, cx| {
                    this.open_project_studio(&studio_group, cx);
                })),
        );
        if !pane.older.is_empty() {
            body = body.child(
                div()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(format!(
                        "{} cannot run projects yet: update okena there.",
                        pane.older
                            .iter()
                            .map(|m| host_route::host_name(m, cx))
                            .collect::<Vec<_>>()
                            .join(", ")
                    )),
            );
        }
        body.into_any_element()
    }

    fn render_launcher(
        &self,
        group: &TaskGroup,
        l: &Launcher,
        change: Option<String>,
        tasks: &[Task],
        run_active: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let kinds = offered(change.is_some(), run_active);
        let kind = shown_kind(l.kind, &kinds);
        let (machine, repo, agent) = self.launcher_choices(l, cx);
        let repos = self.run_repos(&machine, cx);
        let repo_name = repo
            .as_ref()
            .and_then(|id| repos.iter().find(|(r, _)| r == id))
            .map(|(_, n)| n.clone());

        // The kinds, as tabs.
        let mut tabs = h_flex()
            .p(px(2.0))
            .gap(px(2.0))
            .rounded(px(6.0))
            .bg(rgb(t.bg_primary));
        for k in &kinds {
            let k = *k;
            let on = k == kind;
            tabs = tabs.child(
                h_flex()
                    .id(SharedString::from(format!("project-start-{}", k.label())))
                    .cursor_pointer()
                    .gap(px(5.0))
                    .items_center()
                    .px(px(10.0))
                    .py(px(3.0))
                    .rounded(px(4.0))
                    .when(on, |d| d.bg(rgb(t.bg_hover)))
                    .when(!on, |d| d.hover(|s| s.bg(with_alpha(t.bg_hover, 0.5))))
                    .child(
                        svg()
                            .path(k.icon())
                            .size(px(13.0))
                            .text_color(rgb(if on { t.text_primary } else { t.text_muted })),
                    )
                    .child(
                        div()
                            .text_size(ui_text_md(cx))
                            .text_color(rgb(if on { t.text_primary } else { t.text_secondary }))
                            .child(k.label()),
                    )
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        if let Some(l) = this.launcher_mut() {
                            l.kind = k;
                        }
                        cx.notify();
                    })),
            );
        }

        let small = ui_text_ms(cx);
        let muted = t.text_muted;
        let word = move |text: &str| {
            div()
                .text_size(small)
                .text_color(rgb(muted))
                .child(text.to_string())
        };
        // A choice, read as part of the line; a click picks the next one.
        let pick = |id: &'static str,
                    text: String,
                    warn: bool,
                    cx: &mut Context<Self>,
                    f: fn(&mut HarnessPane, &mut Context<HarnessPane>)| {
            div()
                .id(id)
                .cursor_pointer()
                .px(px(5.0))
                .py(px(1.0))
                .rounded(px(4.0))
                .text_size(ui_text_ms(cx))
                .text_color(rgb(if warn { t.warning } else { t.text_primary }))
                .bg(with_alpha(if warn { t.warning } else { t.text_muted }, 0.12))
                .hover(|s| s.bg(rgb(t.bg_hover)))
                .child(text)
                .on_click(cx.listener(move |this, _, _window, cx| {
                    f(this, cx);
                    cx.notify();
                }))
        };

        let mut choices = h_flex()
            .gap(px(4.0))
            .flex_wrap()
            .items_center()
            .child(word("in"))
            .child(pick(
                "project-start-repo",
                repo_name.clone().unwrap_or_else(|| {
                    if kind == StartKind::Run {
                        "the team's repository".into()
                    } else {
                        "no repository".into()
                    }
                }),
                repo.is_none() && kind != StartKind::Run,
                cx,
                cycle_repo,
            ))
            .child(word("with"))
            .child(pick(
                "project-start-agent",
                agent.clone().unwrap_or_else(|| "pick an agent".into()),
                agent.is_none(),
                cx,
                cycle_agent,
            ));
        if agent
            .as_deref()
            .is_some_and(|a| !okena_core::agent_model::choices(a).is_empty())
        {
            choices = choices.child(pick(
                "project-start-model",
                l.model.clone().unwrap_or_else(|| "default model".into()),
                false,
                cx,
                cycle_model,
            ));
        }
        let machines = self.run_machines(cx);
        if machines.len() > 1 {
            let name = machines
                .iter()
                .find(|(id, _)| *id == machine)
                .map(|(_, n)| n.clone())
                .unwrap_or_else(|| machine.clone());
            choices = choices
                .child(word("on"))
                .child(pick("project-start-machine", name, false, cx, cycle_machine));
        }
        if kind == StartKind::Run {
            choices = choices
                .child(word("·"))
                .child(pick("project-start-fewer", "−".into(), false, cx, |this, _| {
                    if let Some(l) = this.launcher_mut() {
                        l.max_parallel = l.max_parallel.saturating_sub(1).max(1);
                    }
                }))
                .child(word(&format!(
                    "{} worker{}",
                    l.max_parallel,
                    if l.max_parallel == 1 { "" } else { "s" }
                )))
                .child(pick("project-start-more", "+".into(), false, cx, |this, _| {
                    if let Some(l) = this.launcher_mut() {
                        l.max_parallel = (l.max_parallel + 1).min(MAX_PARALLEL);
                    }
                }))
                .child(word("until"))
                .child(pick(
                    "project-start-goal",
                    match l.goal {
                        LoopGoal::Merged => "merged".into(),
                        LoopGoal::Reviewed => "reviewed".into(),
                    },
                    false,
                    cx,
                    |this, _| {
                        if let Some(l) = this.launcher_mut() {
                            l.goal = match l.goal {
                                LoopGoal::Merged => LoopGoal::Reviewed,
                                LoopGoal::Reviewed => LoopGoal::Merged,
                            };
                        }
                    },
                ));
        }

        let open_tickets = tasks.iter().filter(|t| !t.state.is_closed()).count();
        let explained = explain(
            kind,
            repo_name.as_deref().unwrap_or("its repository"),
            open_tickets,
            l.max_parallel,
        );
        let busy = l.busy;
        let start_group = group.clone();
        let start_tasks = tasks.to_vec();
        let start = div()
            .id("project-start-go")
            .flex_shrink_0()
            .cursor_pointer()
            .px(px(14.0))
            .py(px(5.0))
            .rounded(px(5.0))
            .bg(rgb(t.button_primary_bg))
            .hover(|s| s.bg(rgb(t.button_primary_hover)))
            .text_size(ui_text_md(cx))
            .text_color(rgb(t.button_primary_fg))
            .child(if busy { "Starting…" } else { kind.button() })
            .on_click(cx.listener(move |this, _, _window, cx| {
                this.start_from_launcher(
                    start_group.clone(),
                    kind,
                    change.clone(),
                    start_tasks.clone(),
                    cx,
                );
            }));

        let mut card = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(8.0))
            .p(px(10.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(rgb(t.border))
            .bg(rgb(t.bg_secondary))
            .child(tabs)
            .child(
                div()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_secondary))
                    .child(explained),
            );
        if kind != StartKind::Run {
            card = card.child(
                div()
                    .w_full()
                    .min_w_0()
                    .min_h(px(44.0))
                    .px(px(8.0))
                    .py(px(5.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(rgb(t.border))
                    .bg(rgb(t.bg_primary))
                    .child(SimpleInput::new(&l.note).text_size(ui_text(12.0, cx))),
            );
        }
        card.child(
            h_flex()
                .w_full()
                .min_w_0()
                .gap(px(8.0))
                .items_center()
                .child(div().flex_1().min_w_0().child(choices))
                .child(start),
        )
        .into_any_element()
    }
}

/// What a start with no agent is refused with, worded as the daemon words it.
const NO_AGENT: &str = "Pick an agent, or set a default agent in Settings › Harness";

fn cycle_agent(this: &mut HarnessPane, cx: &mut Context<HarnessPane>) {
    let default = crate::settings::settings(cx).harness.agent_command.clone();
    let choices = agent_choices(default.as_deref());
    let Some(l) = this.tasks.projects.run.launcher.as_ref() else {
        return;
    };
    let current = this.launcher_choices(l, cx).2;
    if let Some(l) = this.launcher_mut() {
        l.agent = next_agent(&choices, current.as_deref());
        // A model is one agent's: the next starts on its default.
        l.model = None;
    }
}

fn cycle_model(this: &mut HarnessPane, cx: &mut Context<HarnessPane>) {
    let Some(l) = this.tasks.projects.run.launcher.as_ref() else {
        return;
    };
    let Some(agent) = this.launcher_choices(l, cx).2 else {
        return;
    };
    if let Some(l) = this.launcher_mut() {
        l.model = next_model(&agent, l.model.as_deref());
    }
}

/// The next machine, wrapping; the repository goes back to that machine's
/// default.
fn cycle_machine(this: &mut HarnessPane, cx: &mut Context<HarnessPane>) {
    let Some(l) = this.tasks.projects.run.launcher.as_ref() else {
        return;
    };
    let machines = this.run_machines(cx);
    let current = this.launcher_choices(l, cx).0;
    let at = machines.iter().position(|(id, _)| *id == current);
    let next = machines[at.map_or(0, |i| (i + 1) % machines.len())].0.clone();
    if let Some(l) = this.launcher_mut() {
        l.machine = Some(next);
        l.repo = None;
    }
}

/// The next repository on the launcher's machine, wrapping.
fn cycle_repo(this: &mut HarnessPane, cx: &mut Context<HarnessPane>) {
    let Some(l) = this.tasks.projects.run.launcher.as_ref() else {
        return;
    };
    let (machine, repo, _) = this.launcher_choices(l, cx);
    let repos = this.run_repos(&machine, cx);
    if repos.is_empty() {
        return;
    }
    let at = repo.and_then(|r| repos.iter().position(|(id, _)| *id == r));
    let next = repos[at.map_or(0, |i| (i + 1) % repos.len())].0.clone();
    if let Some(l) = this.launcher_mut() {
        l.repo = Some(next);
    }
}

#[cfg(test)]
mod tests {
    use super::{
        LibraryOrigins, StartKind, TaskGroup, agent_goal, explain, next_model, offered,
        project_context, shown_kind, spec_description, spec_root_for,
    };

    #[test]
    fn a_spec_is_offered_only_without_a_change_and_a_run_only_without_an_active_one() {
        use StartKind::*;
        assert_eq!(offered(false, false), [Agent, Spec, Run]);
        assert_eq!(offered(true, false), [Agent, Run]);
        assert_eq!(offered(true, true), [Agent]);
        // A kind no longer offered falls back to the agent.
        assert_eq!(shown_kind(Spec, &offered(true, false)), Agent);
        assert_eq!(shown_kind(Run, &offered(false, false)), Run);
    }

    #[test]
    fn the_model_cycles_through_the_agents_choices_and_back_to_its_default() {
        assert_eq!(next_model("claude", None).as_deref(), Some("haiku"));
        assert_eq!(next_model("claude", Some("haiku")).as_deref(), Some("sonnet"));
        assert_eq!(next_model("claude", Some("opus")), None);
        assert_eq!(next_model("/usr/bin/unknown-agent", None), None);
    }

    #[test]
    fn a_run_on_a_project_with_no_tickets_says_its_lead_breaks_it_down() {
        assert!(explain(StartKind::Run, "nance", 0, 2).starts_with("No tickets yet"));
        assert!(explain(StartKind::Run, "nance", 1, 2).contains("the 1 ticket in"));
        assert!(explain(StartKind::Agent, "nance", 0, 2).contains("in nance"));
    }

    #[test]
    fn the_agent_is_told_the_project_and_where_to_file_tickets() {
        let mut group = TaskGroup::new(okena_core::tasks::GroupAxis::Project, "p1", "GCP CI runners");
        group.url = Some("https://linear.app/x/project/gcp".into());
        let context = project_context(&group, Some("Move CI to GCP."), &[]);
        assert!(context.contains("\"GCP CI runners\" (https://linear.app/x/project/gcp)"));
        assert!(context.contains("Move CI to GCP."));
        assert!(context.contains("no open tickets"));
        let goal = agent_goal(&context, "GCP CI runners", "");
        assert!(goal.starts_with("Work on this project"));
        assert!(goal.contains("`container` set to `GCP CI runners`"));
        let goal = agent_goal(&context, "GCP CI runners", "Write the comparison report");
        assert!(goal.starts_with("Write the comparison report"));
        let spec = spec_description(&context, "GCP CI runners", "");
        assert!(spec.contains("rather than a new project"));
    }

    #[test]
    fn a_spec_is_shaped_in_the_repositorys_own_origin() {
        let origins: LibraryOrigins = serde_json::from_value(serde_json::json!({
            "origins": [
                {"key": "spec:path:/src/acme", "type": "spec", "kind": "project",
                 "name": "acme", "path": "/src/acme", "healthy": true},
                {"key": "spec:store:plans", "type": "spec", "kind": "store",
                 "name": "plans", "path": "/stores/plans", "healthy": true}
            ]
        }))
        .unwrap();
        assert_eq!(spec_root_for(&origins, "/src/acme/").as_deref(), Some("spec:path:/src/acme"));
        assert_eq!(spec_root_for(&origins, "/src/other"), None);
    }
}
