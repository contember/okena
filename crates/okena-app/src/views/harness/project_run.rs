//! A project run from the Tasks view's project pane: the RUN section, with
//! the run's state and controls, and the small form that starts one.
//!
//! A run lives on the machine that runs it — this one or a connected remote
//! — so the section asks every connected machine for the project's runs
//! (`ProjectRunStatus`) and sends a control to the one that answered with
//! it. See `docs/reference/automations.md#project-runs`.

use super::HarnessPane;
use crate::theme::theme;
use crate::ui::tokens::{ui_text, ui_text_md, ui_text_ms};
use crate::views::components::SimpleInput;
use crate::views::host_route;
use gpui::prelude::*;
use gpui::*;
use gpui_component::{h_flex, v_flex};
use okena_core::agent_loop::LoopGoal;
use okena_core::api::ActionRequest;
use okena_core::project_run::{
    DEFAULT_PARALLEL, MAX_PARALLEL, ProjectRun, ProjectRunSpec, QaPhase, RunControl, RunStatus,
    TicketPhase,
};
use okena_core::tasks::TaskGroup;
use okena_transport::remote_action::RemoteActionClient;
use okena_ui::simple_input::SimpleInputState;
use std::time::Duration;

/// How often the section reads the runs again while a project is shown.
const POLL: Duration = Duration::from_secs(5);

/// The RUN section's state.
#[derive(Default)]
pub(crate) struct RunPane {
    /// The selected project's runs, with the machine (connection id) each is on.
    runs: Vec<(String, ProjectRun)>,
    /// The project they were read for.
    loaded_for: Option<String>,
    loading: bool,
    polling: bool,
    form: Option<RunForm>,
    busy: bool,
    /// The machines that answered they are older than project runs.
    older: Vec<String>,
}

pub(crate) struct RunForm {
    /// Connection id of the machine to run on.
    machine: String,
    /// The repository: a client project id, or `None` for the intake's
    /// mapping by team.
    repo: Option<String>,
    max_parallel: usize,
    goal: LoopGoal,
    /// The agent every session of the run launches. Starts on this machine's
    /// default; with none set, the person picks one: a run never starts with
    /// no agent.
    agent: Option<String>,
    model: Entity<SimpleInputState>,
}

/// The agents the form offers, the default first: the default agent (which
/// may be a path), then each one okena knows.
fn agent_choices(default: Option<&str>) -> Vec<String> {
    let default = default.map(str::trim).filter(|d| !d.is_empty());
    let mut out: Vec<String> = default.map(str::to_string).into_iter().collect();
    for known in okena_core::agents::AGENT_COMMANDS {
        let same = default.is_some_and(|d| okena_core::agents::command_name(d) == *known);
        if !same {
            out.push((*known).to_string());
        }
    }
    out
}

/// The agent after `current` in `choices`, wrapping; the first when none is
/// picked yet.
fn next_agent(choices: &[String], current: Option<&str>) -> Option<String> {
    let at = current.and_then(|c| choices.iter().position(|a| a == c));
    match at {
        Some(i) => choices.get((i + 1) % choices.len()).cloned(),
        None => choices.first().cloned(),
    }
}

/// The run a project's section shows: the active one, else the newest.
pub(crate) fn current(runs: &[(String, ProjectRun)]) -> Option<&(String, ProjectRun)> {
    runs.iter()
        .find(|(_, r)| r.status.is_active())
        .or_else(|| runs.iter().max_by_key(|(_, r)| r.updated_at))
}

/// One line saying where a run is: `3/7 built · QA testing`.
pub(crate) fn summary(run: &ProjectRun) -> String {
    let (done, total) = run.progress();
    let mut parts = vec![format!("{done}/{total} built")];
    let working = run.tickets.iter().filter(|t| t.phase.is_working()).count();
    if working > 0 {
        parts.push(format!("{working} working"));
    }
    if run.verify().is_some() && run.qa.phase != QaPhase::Waiting {
        parts.push(format!("QA {}", run.qa.phase.label()));
    }
    parts.join(" · ")
}

impl HarnessPane {
    /// The machines a run can go to: this one, then each connected remote.
    fn run_machines(&self, cx: &App) -> Vec<(String, String)> {
        let mut out = vec![(
            self.client.connection_id().to_string(),
            "This machine".to_string(),
        )];
        out.extend(host_route::connected_remotes(cx));
        out
    }

    /// The repositories on `machine`: its projects that are neither agent
    /// sessions nor worktrees, as (client id, name).
    fn run_repos(&self, machine: &str, cx: &App) -> Vec<(String, String)> {
        let local = self.client.connection_id();
        self.workspace
            .read(cx)
            .projects()
            .iter()
            .filter(|p| !p.is_any_agent_session() && p.worktree_info.is_none())
            .filter(|p| host_route::connection_of(&p.id).unwrap_or(local) == machine)
            .map(|p| (p.id.clone(), p.name.clone()))
            .collect()
    }

    /// The repository a new run on `machine` starts on: the one the
    /// selected project's change or agents live in, else the machine's only
    /// or first repository. `None` (the intake's mapping by team) only when
    /// the machine has no repository at all.
    fn default_run_repo(&self, machine: &str, cx: &App) -> Option<String> {
        let repos = self.run_repos(machine, cx);
        let hints = self
            .tasks
            .selected_project
            .as_ref()
            .map(|group| self.run_repo_hints(group, cx))
            .unwrap_or_default();
        let workspace = self.workspace.read(cx);
        let with_paths: Vec<(String, String)> = repos
            .iter()
            .filter_map(|(id, _)| workspace.project(id).map(|p| (id.clone(), p.path.clone())))
            .collect();
        pick_repo(&with_paths, &hints).or_else(|| repos.first().map(|(id, _)| id.clone()))
    }

    fn run_client(&self, machine: &str, cx: &App) -> Result<RemoteActionClient, String> {
        host_route::client_for_host(&self.client, machine, cx)
    }

    /// Read the selected project's runs from every machine, and keep reading
    /// them while a project is shown.
    pub(super) fn load_runs(&mut self, cx: &mut Context<Self>) {
        let Some(group) = self.tasks.selected_project.clone() else {
            return;
        };
        if !self.tasks.projects.run.polling {
            self.tasks.projects.run.polling = true;
            cx.spawn(async move |this: WeakEntity<Self>, cx| {
                loop {
                    smol::Timer::after(POLL).await;
                    let alive = this.update(cx, |this, cx| {
                        if this.tasks.selected_project.is_some() {
                            this.load_runs(cx);
                        }
                    });
                    if alive.is_err() {
                        break;
                    }
                }
            })
            .detach();
        }
        let pane = &mut self.tasks.projects.run;
        if pane.loading {
            return;
        }
        if pane.loaded_for.as_deref() != Some(group.id.as_str()) {
            pane.runs.clear();
        }
        pane.loading = true;
        let clients: Vec<(String, RemoteActionClient)> = self
            .run_machines(cx)
            .into_iter()
            .filter_map(|(id, _)| Some((id.clone(), self.run_client(&id, cx).ok()?)))
            .collect();
        let group_id = group.id.clone();
        cx.spawn(async move |this, cx| {
            let gid = group_id.clone();
            let answers = crate::blocking::unblock(move || {
                clients
                    .into_iter()
                    .map(|(machine, client)| {
                        let runs = client
                            .post_action(ActionRequest::ProjectRunStatus {
                                group_id: Some(gid.clone()),
                            })
                            .and_then(|v| {
                                serde_json::from_value::<Vec<ProjectRun>>(
                                    v.unwrap_or_default()["runs"].clone(),
                                )
                                .map_err(|e| e.to_string())
                            });
                        (machine, runs)
                    })
                    .collect::<Vec<_>>()
            })
            .await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    let pane = &mut this.tasks.projects.run;
                    pane.loading = false;
                    let still = this
                        .tasks
                        .selected_project
                        .as_ref()
                        .is_some_and(|g| g.id == group_id);
                    if !still {
                        return;
                    }
                    let mut runs = Vec::new();
                    pane.older.clear();
                    for (machine, answer) in answers {
                        match answer {
                            Ok(list) => runs.extend(list.into_iter().map(|r| (machine.clone(), r))),
                            Err(e) if crate::views::agent_session::is_older_daemon(&e) => {
                                pane.older.push(machine)
                            }
                            Err(e) => log::debug!("[run] {machine}: {e}"),
                        }
                    }
                    if pane.runs != runs || pane.loaded_for.as_deref() != Some(group_id.as_str()) {
                        pane.runs = runs;
                        pane.loaded_for = Some(group_id.clone());
                        cx.notify();
                    }
                });
            });
        })
        .detach();
    }

    fn open_run_form(&mut self, cx: &mut Context<Self>) {
        let machine = self.client.connection_id().to_string();
        let agent = crate::settings::settings(cx)
            .harness
            .agent_command
            .clone()
            .map(|a| a.trim().to_string())
            .filter(|a| !a.is_empty());
        let model = cx.new(|cx| SimpleInputState::new(cx).placeholder("opus (empty: the brief's)"));
        let repo = self.default_run_repo(&machine, cx);
        self.tasks.projects.run.form = Some(RunForm {
            machine,
            repo,
            max_parallel: DEFAULT_PARALLEL,
            goal: LoopGoal::Merged,
            agent,
            model,
        });
        cx.notify();
    }

    /// Start the run the form describes, on its machine.
    fn start_run(&mut self, group: TaskGroup, change: Option<String>, cx: &mut Context<Self>) {
        let Some(form) = self.tasks.projects.run.form.as_ref() else {
            return;
        };
        let client = match self.run_client(&form.machine, cx) {
            Ok(c) => c,
            Err(e) => {
                self.report_error(e, cx);
                return;
            }
        };
        let text = |input: &Entity<SimpleInputState>, cx: &App| {
            let v = input.read(cx).value().trim().to_string();
            (!v.is_empty()).then_some(v)
        };
        let mut spec = ProjectRunSpec::new(self.tasks.provider.clone(), group.id.clone());
        spec.group_name = group.name.clone();
        spec.group_url = group.url.clone();
        spec.change = change;
        spec.repo = form
            .repo
            .as_deref()
            .map(|id| okena_transport::client::strip_prefix(id, client.connection_id()))
            .unwrap_or_default();
        spec.max_parallel = form.max_parallel;
        spec.goal = form.goal;
        let Some(agent) = form.agent.clone() else {
            self.report_error(NO_AGENT, cx);
            return;
        };
        spec.agent_command = Some(agent);
        spec.model = text(&form.model, cx);
        self.tasks.projects.run.busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || {
                client.post_action(ActionRequest::ProjectRunStart { spec })
            })
            .await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    this.tasks.projects.run.busy = false;
                    match result {
                        Ok(_) => {
                            this.tasks.projects.run.form = None;
                            this.report("Project run started", cx);
                            this.load_runs(cx);
                        }
                        Err(e) if crate::views::agent_session::is_older_daemon(&e) => {
                            this.report_error(crate::views::agent_session::OLDER_DAEMON, cx)
                        }
                        Err(e) => this.report_error(format!("Could not start the run: {e}"), cx),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Open the project studio on `group`, on the machine its run is on
    /// (this one when the pane knows of no run).
    pub(super) fn open_project_studio(&self, group: &TaskGroup, cx: &mut App) {
        let pane = &self.tasks.projects.run;
        let machine = (pane.loaded_for.as_deref() == Some(group.id.as_str()))
            .then(|| current(&pane.runs).map(|(m, _)| m.clone()))
            .flatten()
            .filter(|m| m != self.client.connection_id());
        let centre = okena_core::project_studio::StudioCentre {
            provider: self.tasks.provider.clone(),
            group_id: group.id.clone(),
            title: group.name.clone(),
            url: group.url.clone(),
        };
        self.request_broker.update(cx, |broker, cx| {
            broker.push_overlay_request(
                okena_workspace::requests::OverlayRequest::ProjectStudio {
                    connection_id: machine,
                    centre,
                },
                cx,
            );
        });
    }

    /// Send `control` to the machine running `run_id`.
    pub(super) fn control_run(
        &mut self,
        machine: String,
        run_id: String,
        control: RunControl,
        cx: &mut Context<Self>,
    ) {
        let client = match self.run_client(&machine, cx) {
            Ok(c) => c,
            Err(e) => {
                self.report_error(e, cx);
                return;
            }
        };
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || {
                client.post_action(ActionRequest::ProjectRunControl { run_id, control })
            })
            .await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    if let Err(e) = result {
                        this.report_error(e, cx);
                    }
                    this.load_runs(cx);
                });
            });
        })
        .detach();
    }

    /// The RUN section: the run and its controls, the form, or the button.
    pub(super) fn render_project_run(
        &self,
        group: &TaskGroup,
        change: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let pane = &self.tasks.projects.run;
        let mut body = v_flex().w_full().min_w_0().gap(px(6.0));
        if let Some(form) = &pane.form {
            return self.render_run_form(group, change, form, cx);
        }
        let shown = (pane.loaded_for.as_deref() == Some(group.id.as_str()))
            .then(|| current(&pane.runs))
            .flatten();
        match shown {
            Some((machine, run)) => {
                body = body.child(self.render_run_card(machine, run, cx));
                if !run.status.is_active() {
                    body = body.child(self.run_button("project-run-again", "Run again", cx));
                }
            }
            None => {
                body = body
                    .child(
                        div()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child(
                                "Build every ticket with agents, in blocked-by order, then QA \
                                 on the Verify ticket.",
                            ),
                    )
                    .child(self.run_button("project-run-start", "Run project", cx));
            }
        }
        let studio_group = group.clone();
        body = body.child(
            div()
                .id("project-run-studio")
                .cursor_pointer()
                .text_size(ui_text_ms(cx))
                .text_color(rgb(t.button_primary_bg))
                .hover(|s| s.underline())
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

    fn run_button(
        &self,
        id: &'static str,
        label: &'static str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        div()
            .id(id)
            .cursor_pointer()
            .flex_shrink_0()
            .w_auto()
            .px(px(12.0))
            .py(px(4.0))
            .rounded(px(4.0))
            .bg(rgb(t.button_primary_bg))
            .hover(|s| s.bg(rgb(t.button_primary_hover)))
            .text_size(ui_text_md(cx))
            .text_color(rgb(t.button_primary_fg))
            .child(label)
            .on_click(cx.listener(|this, _, _window, cx| this.open_run_form(cx)))
            .into_any_element()
    }

    /// A small text button that sends `control` to the run.
    fn control_button(
        &self,
        id: String,
        label: &str,
        machine: &str,
        run: &ProjectRun,
        control: RunControl,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let (machine, run_id) = (machine.to_string(), run.id.clone());
        div()
            .id(SharedString::from(id))
            .cursor_pointer()
            .flex_shrink_0()
            .px(px(8.0))
            .py(px(2.0))
            .rounded(px(4.0))
            .bg(rgb(t.bg_secondary))
            .hover(|s| s.bg(rgb(t.bg_hover)))
            .text_size(ui_text_ms(cx))
            .text_color(rgb(t.text_primary))
            .child(label.to_string())
            .on_click(cx.listener(move |this, _, _window, cx| {
                this.control_run(machine.clone(), run_id.clone(), control.clone(), cx);
            }))
            .into_any_element()
    }

    fn render_run_card(
        &self,
        machine: &str,
        run: &ProjectRun,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let tone = match run.status {
            RunStatus::Running => t.term_blue,
            RunStatus::Paused | RunStatus::Stopped => t.warning,
            RunStatus::Done => t.success,
            RunStatus::Failed | RunStatus::Unknown => t.error,
        };
        let small = ui_text_ms(cx);
        let muted_color = t.text_muted;
        let muted = move |text: String| {
            div()
                .text_size(small)
                .text_color(rgb(muted_color))
                .child(text)
        };
        let mut head = h_flex()
            .gap(px(6.0))
            .items_center()
            .flex_wrap()
            .child(self.chip(run.status.label().to_string(), tone, cx))
            .child(muted(format!(
                "on {} · up to {} · to {}",
                host_route::host_name(machine, cx),
                run.spec.max_parallel,
                run.spec.goal.label()
            )));
        head = head.child(div().flex_1());
        let (done, total) = run.progress();
        let mut card = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(5.0))
            .px(px(8.0))
            .py(px(6.0))
            .rounded(px(4.0))
            .bg(rgb(t.bg_secondary))
            .child(head)
            .child(
                div()
                    .text_size(ui_text_md(cx))
                    .text_color(rgb(t.text_primary))
                    .child(summary(run)),
            )
            .child(super::project_detail::bar_element(
                done, total, t.success, cx,
            ));
        let counts = run.counts();
        if !counts.is_empty() {
            card = card.child(
                h_flex().gap(px(4.0)).flex_wrap().children(
                    counts
                        .iter()
                        .map(|(phase, n)| {
                            let color = match phase {
                                TicketPhase::Failed => t.error,
                                TicketPhase::Done => t.success,
                                TicketPhase::Building
                                | TicketPhase::Starting
                                | TicketPhase::InReview => t.term_blue,
                                _ => t.text_muted,
                            };
                            self.chip(format!("{n} {}", phase.label()), color, cx)
                        })
                        .collect::<Vec<_>>(),
                ),
            );
        }
        // The run's lead, the orchestrator its workers are nested under.
        if let Some(lead) = &run.lead {
            let ws = self.workspace.read(cx);
            let prefixed = okena_transport::client::make_prefixed_id(machine, lead);
            let found = ws.project(&prefixed).or_else(|| ws.project(lead));
            if let Some(p) = found {
                let state = if p.is_closed() { " (closed)" } else { "" };
                card = card.child(muted(format!("Lead: {}{state}", p.name)));
            }
        }
        for line in run.attention() {
            card = card.child(
                div()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.error))
                    .child(line),
            );
        }
        for event in run.events.iter().take(3) {
            card = card.child(muted(event.text.clone()));
        }
        // Controls.
        let mut row = h_flex().gap(px(4.0)).flex_wrap().items_center();
        let id = |s: &str| format!("run-{}-{s}", run.id);
        match run.status {
            RunStatus::Running => {
                row = row.child(self.control_button(
                    id("pause"),
                    "Pause",
                    machine,
                    run,
                    RunControl::Pause,
                    cx,
                ));
            }
            RunStatus::Paused | RunStatus::Stopped | RunStatus::Failed => {
                row = row.child(self.control_button(
                    id("resume"),
                    "Resume",
                    machine,
                    run,
                    RunControl::Resume,
                    cx,
                ));
            }
            _ => {}
        }
        if run.status.is_active() {
            row = row.child(self.control_button(
                id("stop"),
                "Stop",
                machine,
                run,
                RunControl::Stop,
                cx,
            ));
            let n = run.spec.max_parallel;
            row = row
                .child(self.control_button(
                    id("fewer"),
                    "−",
                    machine,
                    run,
                    RunControl::SetParallel {
                        max_parallel: n.saturating_sub(1).max(1),
                    },
                    cx,
                ))
                .child(muted(format!("{n} workers")))
                .child(self.control_button(
                    id("more"),
                    "+",
                    machine,
                    run,
                    RunControl::SetParallel {
                        max_parallel: (n + 1).min(MAX_PARALLEL),
                    },
                    cx,
                ));
        }
        if matches!(run.qa.phase, QaPhase::Abandoned | QaPhase::GaveUp) {
            row = row.child(self.control_button(
                id("qa"),
                "Retry QA",
                machine,
                run,
                RunControl::RetryQa,
                cx,
            ));
        }
        card.child(row).into_any_element()
    }

    fn render_run_form(
        &self,
        group: &TaskGroup,
        change: Option<String>,
        form: &RunForm,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let small = ui_text_ms(cx);
        let field = ui_text(12.0, cx);
        let muted_color = t.text_muted;
        let label = move |text: &'static str| {
            div()
                .w(px(92.0))
                .flex_shrink_0()
                .text_size(small)
                .text_color(rgb(muted_color))
                .child(text)
        };
        let value_button =
            |id: &'static str,
             text: String,
             cx: &mut Context<Self>,
             f: fn(&mut HarnessPane, &mut Context<HarnessPane>)| {
                div()
                    .id(id)
                    .cursor_pointer()
                    .px(px(8.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .border_1()
                    .border_color(rgb(t.border))
                    .hover(|s| s.bg(rgb(t.bg_hover)))
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_primary))
                    .child(text)
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        f(this, cx);
                        cx.notify();
                    }))
            };
        let machines = self.run_machines(cx);
        let machine_name = machines
            .iter()
            .find(|(id, _)| *id == form.machine)
            .map(|(_, n)| n.clone())
            .unwrap_or_else(|| form.machine.clone());
        let repos = self.run_repos(&form.machine, cx);
        let repo_name = form
            .repo
            .as_ref()
            .and_then(|id| repos.iter().find(|(r, _)| r == id))
            .map(|(_, n)| n.clone())
            .unwrap_or_else(|| "By team (intake mapping)".to_string());
        let row = |l: AnyElement, v: AnyElement| {
            h_flex()
                .w_full()
                .gap(px(8.0))
                .items_center()
                .child(l)
                .child(v)
        };
        let input = |e: &Entity<SimpleInputState>| {
            div()
                .flex_1()
                .min_w_0()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(4.0))
                .border_1()
                .border_color(rgb(t.border))
                .child(SimpleInput::new(e).text_size(field))
        };
        let start_group = group.clone();
        let busy = self.tasks.projects.run.busy;
        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(6.0))
            .px(px(8.0))
            .py(px(8.0))
            .rounded(px(4.0))
            .bg(rgb(t.bg_secondary))
            .child(row(
                label("Machine").into_any_element(),
                value_button("run-form-machine", machine_name, cx, cycle_machine)
                    .into_any_element(),
            ))
            .child(row(
                label("Repository").into_any_element(),
                value_button("run-form-repo", repo_name, cx, cycle_repo).into_any_element(),
            ))
            .child(row(
                label("Workers").into_any_element(),
                h_flex()
                    .gap(px(4.0))
                    .items_center()
                    .child(value_button(
                        "run-form-fewer",
                        "−".into(),
                        cx,
                        |this, _| {
                            if let Some(f) = this.tasks.projects.run.form.as_mut() {
                                f.max_parallel = f.max_parallel.saturating_sub(1).max(1);
                            }
                        },
                    ))
                    .child(
                        div()
                            .text_size(ui_text_md(cx))
                            .text_color(rgb(t.text_primary))
                            .child(format!("{}", form.max_parallel)),
                    )
                    .child(value_button("run-form-more", "+".into(), cx, |this, _| {
                        if let Some(f) = this.tasks.projects.run.form.as_mut() {
                            f.max_parallel = (f.max_parallel + 1).min(MAX_PARALLEL);
                        }
                    }))
                    .into_any_element(),
            ))
            .child(row(
                label("Goal").into_any_element(),
                value_button(
                    "run-form-goal",
                    match form.goal {
                        LoopGoal::Merged => "Merged: each PR merged".to_string(),
                        LoopGoal::Reviewed => "Reviewed: approved, CI green".to_string(),
                    },
                    cx,
                    |this, _| {
                        if let Some(f) = this.tasks.projects.run.form.as_mut() {
                            f.goal = match f.goal {
                                LoopGoal::Merged => LoopGoal::Reviewed,
                                LoopGoal::Reviewed => LoopGoal::Merged,
                            };
                        }
                    },
                )
                .into_any_element(),
            ))
            .child(row(
                label("Agent").into_any_element(),
                match &form.agent {
                    Some(agent) => value_button("run-form-agent", agent.clone(), cx, cycle_agent),
                    None => value_button(
                        "run-form-agent",
                        "Pick an agent".to_string(),
                        cx,
                        cycle_agent,
                    )
                    .border_color(rgb(t.warning))
                    .text_color(rgb(t.warning)),
                }
                .into_any_element(),
            ))
            .child(row(
                label("Model").into_any_element(),
                input(&form.model).into_any_element(),
            ))
            .child(
                h_flex()
                    .gap(px(6.0))
                    .pt(px(4.0))
                    .child(
                        div()
                            .id("run-form-start")
                            .cursor_pointer()
                            .px(px(12.0))
                            .py(px(4.0))
                            .rounded(px(4.0))
                            .bg(rgb(t.button_primary_bg))
                            .hover(|s| s.bg(rgb(t.button_primary_hover)))
                            .text_size(ui_text_md(cx))
                            .text_color(rgb(t.button_primary_fg))
                            .child(if busy { "Starting…" } else { "Start" })
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                if !this.tasks.projects.run.busy {
                                    this.start_run(start_group.clone(), change.clone(), cx);
                                }
                            })),
                    )
                    .child(
                        div()
                            .id("run-form-cancel")
                            .cursor_pointer()
                            .px(px(10.0))
                            .py(px(4.0))
                            .rounded(px(4.0))
                            .hover(|s| s.bg(rgb(t.bg_hover)))
                            .text_size(ui_text_md(cx))
                            .text_color(rgb(t.text_secondary))
                            .child("Cancel")
                            .on_click(cx.listener(|this, _, _window, cx| {
                                this.tasks.projects.run.form = None;
                                cx.notify();
                            })),
                    ),
            )
            .into_any_element()
    }
}

/// What a run with no agent is refused with, worded as the daemon words it.
const NO_AGENT: &str = "Pick an agent for the run, or set a default agent in Settings › Harness";

/// The next agent the form offers.
fn cycle_agent(this: &mut HarnessPane, cx: &mut Context<HarnessPane>) {
    let default = crate::settings::settings(cx).harness.agent_command.clone();
    let choices = agent_choices(default.as_deref());
    if let Some(form) = this.tasks.projects.run.form.as_mut() {
        form.agent = next_agent(&choices, form.agent.as_deref());
    }
}

/// The next machine, wrapping; the repository goes back to that machine's
/// default.
fn cycle_machine(this: &mut HarnessPane, cx: &mut Context<HarnessPane>) {
    let machines = this.run_machines(cx);
    let Some(current) = this.tasks.projects.run.form.as_ref().map(|f| f.machine.clone()) else {
        return;
    };
    let at = machines.iter().position(|(id, _)| *id == current);
    let next = machines[at.map_or(0, |i| (i + 1) % machines.len())].0.clone();
    let repo = this.default_run_repo(&next, cx);
    if let Some(form) = this.tasks.projects.run.form.as_mut() {
        form.machine = next;
        form.repo = repo;
    }
}

/// The repository, of `repos` as (id, path), that the first hint that lies
/// in one of them lies in: the deepest such repository, so a repository
/// nested in another wins for its own paths.
fn pick_repo(repos: &[(String, String)], hints: &[String]) -> Option<String> {
    let inside = |hint: &str, root: &str| {
        let root = root.trim_end_matches('/');
        !root.is_empty()
            && (hint == root || hint.strip_prefix(root).is_some_and(|rest| rest.starts_with('/')))
    };
    hints.iter().find_map(|hint| {
        let hint = hint.trim_end_matches('/');
        repos
            .iter()
            .filter(|(_, root)| inside(hint, root))
            .max_by_key(|(_, root)| root.len())
            .map(|(id, _)| id.clone())
    })
}

/// The next repository on the form's machine, then back to "by team".
fn cycle_repo(this: &mut HarnessPane, cx: &mut Context<HarnessPane>) {
    let Some(machine) = this
        .tasks
        .projects
        .run
        .form
        .as_ref()
        .map(|f| f.machine.clone())
    else {
        return;
    };
    let repos = this.run_repos(&machine, cx);
    if let Some(form) = this.tasks.projects.run.form.as_mut() {
        form.repo = match form.repo.as_ref() {
            None => repos.first().map(|(id, _)| id.clone()),
            Some(current) => {
                let at = repos.iter().position(|(id, _)| id == current);
                at.and_then(|i| repos.get(i + 1)).map(|(id, _)| id.clone())
            }
        };
    }
}

#[cfg(test)]
mod tests {
    use super::{agent_choices, current, next_agent, pick_repo, summary};

    #[test]
    fn the_agent_picker_starts_on_the_default_and_offers_every_known_agent() {
        let choices = agent_choices(Some("/opt/bin/codex"));
        assert_eq!(choices, ["/opt/bin/codex", "claude", "copilot", "opencode"]);
        let choices = agent_choices(None);
        assert_eq!(choices.first().map(String::as_str), Some("claude"));
        // Nothing picked yet: the first click picks the first.
        assert_eq!(next_agent(&choices, None).as_deref(), Some("claude"));
        assert_eq!(
            next_agent(&choices, Some("claude")).as_deref(),
            Some("copilot")
        );
        let last = choices.last().cloned();
        assert_eq!(
            next_agent(&choices, last.as_deref()).as_deref(),
            Some("claude")
        );
    }

    fn repos() -> Vec<(String, String)> {
        vec![
            ("web".into(), "/src/acme-web".into()),
            ("api".into(), "/src/acme".into()),
            ("tools".into(), "/src/acme/tools".into()),
        ]
    }

    #[test]
    fn a_run_starts_in_the_repository_its_change_lives_in() {
        assert_eq!(pick_repo(&repos(), &["/src/acme".into()]).as_deref(), Some("api"));
    }

    #[test]
    fn an_agent_worktree_inside_a_repository_picks_that_repository() {
        let hints = ["/src/acme/.claude/worktrees/add-search".to_string()];
        assert_eq!(pick_repo(&repos(), &hints).as_deref(), Some("api"));
    }

    #[test]
    fn the_deepest_repository_wins_and_a_shared_prefix_is_not_a_parent() {
        assert_eq!(pick_repo(&repos(), &["/src/acme/tools/x".into()]).as_deref(), Some("tools"));
        assert_eq!(pick_repo(&repos(), &["/src/acme-webby".into()]), None);
    }

    #[test]
    fn the_first_hint_that_lands_in_a_repository_wins() {
        let hints = ["/elsewhere".to_string(), "/src/acme-web/".into(), "/src/acme".into()];
        assert_eq!(pick_repo(&repos(), &hints).as_deref(), Some("web"));
    }
    use okena_core::project_run::{ProjectRun, ProjectRunSpec, RunStatus, RunTicket, TicketPhase};

    #[test]
    fn the_active_run_is_shown_before_a_newer_finished_one() {
        let mut old = ProjectRun::new("a", ProjectRunSpec::new("linear", "p"), 0);
        old.updated_at = 5;
        let mut done = ProjectRun::new("b", ProjectRunSpec::new("linear", "p"), 0);
        done.status = RunStatus::Done;
        done.updated_at = 9;
        let runs = vec![
            ("local".to_string(), done.clone()),
            ("local".to_string(), old),
        ];
        assert_eq!(current(&runs).unwrap().1.id, "a");
        assert_eq!(current(&[("local".to_string(), done)]).unwrap().1.id, "b");
    }

    #[test]
    fn a_summary_says_what_is_built_working_and_where_qa_is() {
        let mut run = ProjectRun::new("r", ProjectRunSpec::new("linear", "p"), 0);
        let mut a = RunTicket::new("a", "ENG-1");
        a.phase = TicketPhase::Done;
        let mut b = RunTicket::new("b", "ENG-2");
        b.phase = TicketPhase::Building;
        run.tickets = vec![a, b];
        assert_eq!(summary(&run), "1/2 built · 1 working");
    }
}
