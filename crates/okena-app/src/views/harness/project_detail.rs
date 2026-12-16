//! A Linear project in the Tasks view: its heading's compact status, and the
//! detail pane shown when the heading is selected.
//!
//! The project is read in full by the daemon (`TaskGroupDetail`); the
//! OpenSpec change it carries is resolved from the workspace mirror
//! (`project_change`) and read from disk by the daemon (`SpecChangeLocate`,
//! else `SpecChangeStatus` through a session on the change, for a daemon
//! older than the first). See `docs/reference/specs.md#where-else-a-change-shows`.

use super::HarnessPane;
use super::markdown::MarkdownCache;
use super::tasks_view::state_color;
use crate::theme::{theme, with_alpha};
use crate::ui::tokens::{ui_text, ui_text_md, ui_text_ms};
use gpui::prelude::*;
use gpui::*;
use gpui_component::{h_flex, v_flex};
use okena_app_core::workspace::actions::execute::{
    ChangeSession, ProjectChange, ProjectChangeSource, project_change, project_sessions,
    sessions_on_change,
};
use okena_core::api::ActionRequest;
use okena_core::spec_card::{self, ChipKind, ChipTarget};
use okena_core::spec_work::{SpecChangeStatus, SpecLink};
use okena_core::tasks::{
    GroupAxis, Task, TaskGroup, TaskGroupDetail, milestone_progress, state_counts,
};
use std::collections::{HashMap, HashSet};

/// What the Tasks view knows about projects beyond their headings.
#[derive(Default)]
pub(crate) struct ProjectsState {
    /// The selected project, read in full.
    pub(super) detail: Option<TaskGroupDetail>,
    loading: bool,
    error: Option<String>,
    /// The daemon cannot read a project in full: it is older than that.
    detail_unsupported: bool,
    /// Changes read from disk, by change id.
    changes: HashMap<String, SpecChangeStatus>,
    /// Changes asked for since the list was last loaded, so a render does
    /// not ask twice.
    changes_asked: HashSet<String>,
    /// The daemon cannot look a change up without a session on it.
    locate_unsupported: bool,
    /// The selected project's write-up, parsed as Markdown.
    description: MarkdownCache,
    /// The START section: the project's runs, and the launcher that starts an
    /// agent, a spec or a run on it.
    pub(super) run: super::project_run::RunPane,
}

/// A change and what the daemon read of it, as a heading or the pane shows it.
struct SpecSummary {
    found: ProjectChange,
    status: Option<SpecChangeStatus>,
    target: ChipTarget,
    tooltip: String,
}

impl SpecSummary {
    /// `done/total` tasks, when the change was read and has any.
    fn progress(&self) -> Option<(usize, usize)> {
        self.status
            .as_ref()
            .map(|s| s.progress())
            .filter(|(_, total)| *total > 0)
    }
}

impl HarnessPane {
    // ─── Data ────────────────────────────────────────────────────────────────

    /// Select a project's heading: its detail takes the pane, in place of a
    /// task's.
    pub(super) fn select_project(&mut self, group: TaskGroup, cx: &mut Context<Self>) {
        self.tasks.new_task_open = false;
        self.tasks.selected = None;
        let same = self
            .tasks
            .selected_project
            .as_ref()
            .is_some_and(|g| g.id == group.id);
        if !same {
            self.tasks.projects.detail = None;
            self.tasks.projects.error = None;
        }
        self.tasks.selected_project = Some(group.clone());
        self.ensure_launcher(&group, cx);
        self.load_project_detail(group.id.clone(), cx);
        self.request_project_change(&group, cx);
        self.load_runs(cx);
        cx.notify();
    }

    /// Read the selected project in full. What was loaded stays on screen
    /// until the answer lands.
    fn load_project_detail(&mut self, group_id: String, cx: &mut Context<Self>) {
        let state = &mut self.tasks.projects;
        if state.detail_unsupported || state.loading {
            return;
        }
        state.loading = true;
        let client = self.client.clone();
        let provider = self.tasks.provider.clone();
        cx.spawn(async move |this, cx| {
            let request = ActionRequest::TaskGroupDetail {
                provider: provider.clone(),
                axis: GroupAxis::Project,
                group_id: group_id.clone(),
            };
            let result = crate::blocking::unblock(move || {
                client
                    .post_action(request)
                    .and_then(|v| v.ok_or_else(|| "the answer had no project".to_string()))
                    .and_then(|v| {
                        serde_json::from_value::<TaskGroupDetail>(v)
                            .map_err(|e| format!("unexpected project: {e}"))
                    })
            })
            .await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    this.tasks.projects.loading = false;
                    let still = this.tasks.provider == provider
                        && this
                            .tasks
                            .selected_project
                            .as_ref()
                            .is_some_and(|g| g.id == group_id);
                    match result {
                        Ok(detail) if still => {
                            crate::views::known_tasks::remember(&detail.tasks, cx);
                            this.tasks.projects.error = None;
                            this.tasks.projects.detail = Some(detail);
                            if let Some(group) = this.tasks.selected_project.clone() {
                                this.request_project_change(&group, cx);
                            }
                        }
                        Ok(_) => {}
                        // An older daemon: the pane shows what the list holds.
                        Err(e) if crate::views::agent_session::is_older_daemon(&e) => {
                            this.tasks.projects.detail_unsupported = true;
                        }
                        Err(e) if still => this.tasks.projects.error = Some(e),
                        Err(_) => {}
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Ask, once per list load, for every listed project's change.
    pub(super) fn request_project_changes(&mut self, cx: &mut Context<Self>) {
        self.tasks.projects.changes_asked.clear();
        let mut seen = HashSet::new();
        let groups: Vec<TaskGroup> = self
            .tasks
            .tasks
            .iter()
            .filter_map(|t| t.group(&GroupAxis::Project))
            // And the projects you lead or belong to, headed with none of
            // your tasks in them.
            .chain(self.tasks.member_groups.iter().map(|g| &g.group))
            .filter(|g| seen.insert(g.id.clone()))
            .cloned()
            .collect();
        for group in groups {
            self.request_project_change(&group, cx);
        }
    }

    /// Read `group`'s change from disk, when it has one not yet asked for.
    fn request_project_change(&mut self, group: &TaskGroup, cx: &mut Context<Self>) {
        let Some(found) = self.change_of(group, cx) else {
            return;
        };
        let change = found.change;
        if !self.tasks.projects.changes_asked.insert(change.clone()) {
            return;
        }
        // For a daemon that cannot look a change up: a session on it can.
        let via_session = sessions_on_change(self.workspace.read(cx).projects(), &change)
            .first()
            .map(|s| okena_transport::client::strip_prefix(&s.project_id, self.client.connection_id()));
        let locate = !self.tasks.projects.locate_unsupported;
        let client = self.client.clone();
        cx.spawn(async move |this, cx| {
            let wanted = change.clone();
            let (status, older) = crate::blocking::unblock(move || {
                let read = |request: ActionRequest| {
                    client
                        .post_action(request)
                        .and_then(|v| v.ok_or_else(|| "no change status came back".to_string()))
                        .and_then(|v| {
                            serde_json::from_value::<SpecChangeStatus>(v)
                                .map_err(|e| format!("unexpected change status: {e}"))
                        })
                };
                let mut older = false;
                if locate {
                    match read(ActionRequest::SpecChangeLocate {
                        change: wanted.clone(),
                    }) {
                        Ok(status) => return (Some(status), false),
                        Err(e) if crate::views::agent_session::is_older_daemon(&e) => older = true,
                        Err(e) => {
                            log::debug!("[tasks] change {wanted} could not be looked up: {e}");
                            return (None, false);
                        }
                    }
                }
                let status = via_session.and_then(|project_id| {
                    read(ActionRequest::SpecChangeStatus { project_id })
                        .map_err(|e| log::debug!("[tasks] change {wanted} could not be read: {e}"))
                        .ok()
                });
                (status, older)
            })
            .await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    if older {
                        this.tasks.projects.locate_unsupported = true;
                    }
                    if let Some(status) = status {
                        this.tasks.projects.changes.insert(change, status);
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Every task okena knows in `group`: the full read when it is the
    /// selected project, else what the list and its whole-project view hold.
    fn project_tasks(&self, group: &TaskGroup) -> Vec<Task> {
        if let Some(detail) = self
            .tasks
            .projects
            .detail
            .as_ref()
            .filter(|d| d.group.id == group.id)
        {
            return detail.tasks.clone();
        }
        let mut seen = HashSet::new();
        self.tasks
            .tasks
            .iter()
            .chain(self.tasks.project_issues.get(&group.id).into_iter().flatten())
            .filter(|t| t.group(&GroupAxis::Project).is_some_and(|g| g.id == group.id))
            .filter(|t| seen.insert(t.id.external_id.clone()))
            .cloned()
            .collect()
    }

    /// The selected project's full read, when it is `group`.
    fn detail_of(&self, group: &TaskGroup) -> Option<&TaskGroupDetail> {
        self.tasks
            .projects
            .detail
            .as_ref()
            .filter(|d| d.group.id == group.id)
    }

    /// Where the project's work lives, most telling first: the root of its
    /// change, the roots its agents' links name, then the agents' own
    /// checkouts. A run's form picks its repository from these.
    pub(super) fn run_repo_hints(&self, group: &TaskGroup, cx: &App) -> Vec<String> {
        let mut hints = Vec::new();
        let found = self.change_of(group, cx);
        if let Some(found) = &found {
            hints.extend(found.root.clone());
            if let Some(status) = self.tasks.projects.changes.get(&found.change) {
                hints.extend(status.link.as_ref().and_then(|l| l.root.clone()));
            }
        }
        let tasks = self.project_tasks(group);
        let workspace = self.workspace.read(cx);
        let sessions = project_sessions(
            workspace.projects(),
            &group.name,
            group.url.as_deref(),
            &tasks,
            found.as_ref().map(|f| f.change.as_str()),
        );
        hints.extend(sessions.iter().filter_map(|s| s.link.root.clone()));
        hints.extend(
            sessions
                .iter()
                .filter_map(|s| workspace.project(&s.project_id).map(|p| p.path.clone())),
        );
        hints.retain(|h| !h.is_empty());
        hints
    }

    /// The change `group` carries, from the workspace's links and its tasks.
    fn change_of(&self, group: &TaskGroup, cx: &App) -> Option<ProjectChange> {
        let tasks = self.project_tasks(group);
        let description = self.detail_of(group).and_then(|d| d.description.as_deref());
        project_change(
            self.workspace.read(cx).projects(),
            &group.name,
            group.url.as_deref(),
            description,
            &tasks,
        )
    }

    /// The change, what was read of it, and where a click on it leads: its
    /// proposal in the Library, as the session panel's SPEC card opens it.
    fn spec_summary(&self, group: &TaskGroup, cx: &App) -> Option<SpecSummary> {
        let found = self.change_of(group, cx)?;
        let status = self.tasks.projects.changes.get(&found.change).cloned();
        let link = SpecLink {
            root: found.root.clone(),
            ..SpecLink::to_change(found.change.clone())
        };
        let chip = spec_card::chips(
            &link,
            status.as_ref(),
            found.root.as_deref().unwrap_or_default(),
            &[],
        )
        .into_iter()
        .find(|c| c.kind == ChipKind::Change);
        let (target, mut tooltip) = chip
            .map(|c| (c.target, c.tooltip))
            .unwrap_or((ChipTarget::Nothing, format!("OpenSpec change {}", found.change)));
        if status.is_none() {
            tooltip.push_str("\nnot found on this machine yet");
        }
        tooltip.push_str(match found.source {
            ProjectChangeSource::Description => "\nnamed in the project's description",
            ProjectChangeSource::Session => "\nlinked to the project by a session",
            ProjectChangeSource::Tickets => "\nnamed by the project's tasks",
            ProjectChangeSource::TicketSession => "\nlinked to one of its tasks by a session",
        });
        Some(SpecSummary {
            found,
            status,
            target,
            tooltip,
        })
    }

    /// Open what a spec link names, the way the session panel does.
    fn open_spec_target(&mut self, target: &ChipTarget, cx: &mut Context<Self>) {
        use okena_workspace::requests::WorkbenchRequest;
        let request = match target {
            ChipTarget::Url(url) => return cx.open_url(url),
            ChipTarget::Ticket(key) => WorkbenchRequest::OpenTask {
                provider: self.tasks.provider.clone(),
                external_id: key.clone(),
            },
            ChipTarget::LibraryDoc { root_key, path } => WorkbenchRequest::OpenLibraryDoc {
                root_key: root_key.clone(),
                path: path.clone(),
            },
            ChipTarget::Nothing => return,
        };
        self.request_broker.update(cx, |broker, cx| {
            broker.push_workbench_request(request, cx);
        });
    }

    // ─── Heading ─────────────────────────────────────────────────────────────

    /// The heading's spec chip: the change, its tasks done, and the agents on
    /// the project. A click opens the change.
    pub(super) fn project_spec_chip(
        &self,
        key: &str,
        group: &TaskGroup,
        cx: &Context<Self>,
    ) -> Option<AnyElement> {
        let t = theme(cx);
        let summary = self.spec_summary(group, cx)?;
        let tasks = self.project_tasks(group);
        let sessions = project_sessions(
            self.workspace.read(cx).projects(),
            &group.name,
            group.url.as_deref(),
            &tasks,
            Some(&summary.found.change),
        );
        let waiting = sessions.iter().any(|s| s.waiting);
        let mut text = format!("spec {}", summary.found.change);
        if let Some((done, total)) = summary.progress() {
            text.push_str(&format!(" · {done}/{total}"));
        }
        if !sessions.is_empty() {
            text.push_str(&format!(" · {} agent{}", sessions.len(), plural(sessions.len())));
        }
        let color = if waiting { t.warning } else { t.term_cyan };
        let tooltip: SharedString = summary.tooltip.clone().into();
        let target = summary.target.clone();
        Some(
            div()
                .id(SharedString::from(format!("task-{key}-spec")))
                .flex_shrink_0()
                .cursor_pointer()
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(3.0))
                .bg(with_alpha(color, 0.15))
                .text_size(ui_text_ms(cx))
                .text_color(rgb(color))
                .child(text)
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
                })
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .on_click(cx.listener(move |this, _, _window, cx| {
                    this.open_spec_target(&target, cx);
                }))
                .into_any_element(),
        )
    }

    // ─── Detail pane ─────────────────────────────────────────────────────────

    /// The selected project: where it stands, how to start work on it, its
    /// agents, its change, its tasks by status, its milestones and its
    /// write-up.
    pub(super) fn render_project_detail(&self, share: f32, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let Some(heading) = self.tasks.selected_project.clone() else {
            return div().into_any_element();
        };
        let detail = self.detail_of(&heading).cloned();
        let group = detail.as_ref().map_or(heading.clone(), |d| d.group.clone());
        let tasks = self.project_tasks(&group);
        let spec = self.spec_summary(&group, cx);
        let sessions = project_sessions(
            self.workspace.read(cx).projects(),
            &group.name,
            group.url.as_deref(),
            &tasks,
            spec.as_ref().map(|s| s.found.change.as_str()),
        );
        let small = ui_text_ms(cx);
        let muted_color = t.text_muted;
        let muted = move |text: String| {
            div()
                .text_size(small)
                .text_color(rgb(muted_color))
                .child(text)
        };

        // Name, where it stands, and the way to it in Linear.
        let mut top = h_flex()
            .gap(px(6.0))
            .flex_wrap()
            .items_center()
            .child(self.chip("Project".into(), t.term_cyan, cx));
        if let Some(status) = group.status.clone() {
            top = top.child(self.chip(status, t.button_primary_bg, cx));
        }
        if let Some(progress) = group.progress {
            top = top.child(muted(format!("{progress}% done")));
        }
        top = top.child(div().flex_1().min_w_0());
        if let Some(url) = group.url.clone() {
            let copy = url.clone();
            top = top
                .child(self.link_button(
                    format!("project-copy-{}", group.id),
                    "icons/copy.svg",
                    "Copy link",
                    move |_this, _, _window, cx| {
                        cx.write_to_clipboard(ClipboardItem::new_string(copy.clone()));
                    },
                    cx,
                ))
                .child(self.link_button(
                    format!("project-open-{}", group.id),
                    "icons/external-link.svg",
                    "Open in Linear",
                    move |_this, _, _window, _cx| okena_core::process::open_url(&url),
                    cx,
                ));
        }

        let mut body = v_flex()
            .id("project-detail-body")
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .gap(px(10.0))
            .px(px(16.0))
            .py(px(14.0))
            .child(top)
            .child(
                div()
                    .text_size(ui_text(15.0, cx))
                    .text_color(rgb(t.text_primary))
                    .child(group.name.clone()),
            );
        if let Some(progress) = group.progress {
            body = body.child(bar(progress as usize, 100, t.success, cx));
        }
        let facts: Vec<String> = detail
            .as_ref()
            .map(|d| {
                [
                    d.lead.as_ref().map(|l| format!("Lead {l}")),
                    d.start_date.as_ref().map(|s| format!("Start {s}")),
                    d.target_date.as_ref().map(|s| format!("Target {s}")),
                ]
                .into_iter()
                .flatten()
                .collect()
            })
            .unwrap_or_default();
        if !facts.is_empty() {
            body = body.child(muted(facts.join(" · ")));
        }
        if self.tasks.projects.detail_unsupported {
            body = body.child(muted(crate::views::agent_session::OLDER_DAEMON.to_string()));
        } else if let Some(error) = self.tasks.projects.error.clone() {
            body = body.child(
                div()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.error))
                    .child(format!("Could not read the project: {error}")),
            );
        } else if detail.is_none() && self.tasks.projects.loading {
            body = body.child(muted("Loading…".into()));
        }

        let change = spec.as_ref().map(|s| s.found.change.clone());
        body = body.child(self.detail_label("START", cx));
        body = body.child(self.render_project_start(&group, change, &tasks, cx));

        if !sessions.is_empty() {
            body = body.child(self.detail_label_with_count("AGENTS", Some(sessions.len()), cx));
            for session in &sessions {
                body = body.child(self.render_project_session(session, cx));
            }
        }

        // With no change the launcher offers to shape one: no empty section.
        if let Some(spec) = spec {
            body = body.child(self.detail_label("SPEC", cx));
            body = body.child(self.render_project_spec(&group, spec, cx));
        }

        // The tickets, with where they stand by status above them.
        let counts = state_counts(&tasks);
        body = body.child(self.detail_label_with_count("TASKS", Some(tasks.len()), cx));
        if counts.is_empty() {
            body = body.child(muted(
                "No tickets yet. Start an agent or a spec above, or a run, whose lead breaks \
                 the project down."
                    .into(),
            ));
        } else {
            let mut row = h_flex().gap(px(4.0)).flex_wrap().children(
                counts
                    .iter()
                    .map(|c| self.chip(format!("{} {}", c.count, c.name), state_color(c.state, &t), cx))
                    .collect::<Vec<_>>(),
            );
            if detail.as_ref().is_some_and(|d| d.truncated) {
                row = row.child(muted("and more".into()));
            } else if detail.is_none() {
                row = row.child(muted("of the tasks listed here".into()));
            }
            body = body.child(row);
        }
        let mut ordered = tasks.clone();
        ordered.sort_by_key(|t| t.state.sort_rank());
        for task in &ordered {
            body = body.child(self.render_related_task(task, cx));
        }

        if let Some(detail) = detail.as_ref().filter(|d| !d.milestones.is_empty()) {
            body = body.child(self.detail_label_with_count(
                "MILESTONES",
                Some(detail.milestones.len()),
                cx,
            ));
            for milestone in &detail.milestones {
                let (done, total) = milestone_progress(&tasks, &milestone.id);
                let mut line = milestone.name.clone();
                if let Some(target) = &milestone.target_date {
                    line.push_str(&format!(" · {target}"));
                }
                body = body.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(8.0))
                        .items_center()
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(ui_text_ms(cx))
                                .text_color(rgb(t.text_secondary))
                                .child(line),
                        )
                        .child(muted(format!("{done}/{total}")))
                        .child(div().w(px(80.0)).child(bar(done, total, t.success, cx))),
                );
            }
        }

        if let Some(description) = detail
            .as_ref()
            .and_then(|d| d.description.as_deref())
            .map(str::trim)
            .filter(|d| !d.is_empty())
        {
            let doc = self.tasks.projects.description.get(description, t.is_dark());
            body = body.child(self.detail_label("DESCRIPTION", cx)).child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .children(self.render_markdown_blocks(&doc, cx)),
            );
        }

        v_flex()
            .w(relative(share))
            .min_w_0()
            .h_full()
            .border_l_1()
            .border_color(rgb(t.border))
            .child(body)
            .into_any_element()
    }

    /// The project's change as one card: its id and title, its tasks done
    /// with a bar, and how it was found. A click opens its proposal.
    fn render_project_spec(
        &self,
        group: &TaskGroup,
        spec: SpecSummary,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let progress = spec.progress();
        let title = spec.status.as_ref().and_then(|s| s.title.clone());
        let phase = spec.status.as_ref().filter(|s| s.found()).map(|s| s.phase());
        let opens = spec.target != ChipTarget::Nothing;
        let target = spec.target.clone();
        let tooltip: SharedString = spec.tooltip.clone().into();
        let mut card = v_flex()
            .id(SharedString::from(format!("project-spec-{}", group.id)))
            .w_full()
            .min_w_0()
            .gap(px(4.0))
            .px(px(8.0))
            .py(px(6.0))
            .rounded(px(4.0))
            .bg(rgb(t.bg_secondary))
            .when(opens, |d| d.cursor_pointer().hover(|s| s.bg(rgb(t.bg_hover))))
            .child(
                h_flex()
                    .gap(px(6.0))
                    .items_center()
                    .child(self.chip(format!("spec {}", spec.found.change), t.term_cyan, cx))
                    .children(phase.map(|p| self.chip(p.label().to_string(), t.term_blue, cx)))
                    .child(div().flex_1())
                    .children(progress.map(|(done, total)| {
                        div()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child(format!("{done}/{total} tasks"))
                    })),
            )
            .children(title.map(|title| {
                div()
                    .w_full()
                    .min_w_0()
                    .text_size(ui_text_md(cx))
                    .text_color(rgb(t.text_primary))
                    .child(title)
            }))
            .children(progress.map(|(done, total)| bar(done, total, t.term_cyan, cx)))
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(tooltip.clone()).build(window, cx)
            });
        if opens {
            card = card.on_click(cx.listener(move |this, _, _window, cx| {
                this.open_spec_target(&target, cx);
            }));
        }
        card.into_any_element()
    }

    /// One agent on the project; a click focuses its session.
    fn render_project_session(&self, session: &ChangeSession, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let id = session.project_id.clone();
        let part = session
            .link
            .ticket
            .clone()
            .or_else(|| session.link.change.clone().map(|c| format!("spec {c}")));
        h_flex()
            .id(SharedString::from(format!("project-agent-{}", session.project_id)))
            .cursor_pointer()
            .w_full()
            .min_w_0()
            .gap(px(6.0))
            .items_center()
            .px(px(8.0))
            .py(px(5.0))
            .rounded(px(4.0))
            .bg(rgb(t.bg_secondary))
            .hover(|s| s.bg(rgb(t.bg_hover)))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_primary))
                    .child(session.name.clone()),
            )
            .children(part.map(|p| {
                div()
                    .flex_shrink_0()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(p)
            }))
            .when(session.waiting, |d| {
                d.child(self.chip("waiting on you".into(), t.warning, cx))
            })
            .on_click(cx.listener(move |this, _, _window, cx| {
                this.open_session(id.clone(), cx);
            }))
            .into_any_element()
    }
}

fn plural(n: usize) -> &'static str {
    if n == 1 { "" } else { "s" }
}

/// A thin progress bar, `done` of `total`, for the pane's other sections.
pub(super) fn bar_element(done: usize, total: usize, color: u32, cx: &App) -> AnyElement {
    bar(done, total, color, cx)
}

/// A thin progress bar, `done` of `total`.
fn bar(done: usize, total: usize, color: u32, cx: &App) -> AnyElement {
    let t = theme(cx);
    let fraction = if total == 0 {
        0.0
    } else {
        (done.min(total) as f32) / (total as f32)
    };
    div()
        .w_full()
        .h(px(4.0))
        .rounded(px(2.0))
        .bg(rgb(t.bg_hover))
        .child(
            div()
                .h_full()
                .w(relative(fraction))
                .rounded(px(2.0))
                .bg(rgb(color)),
        )
        .into_any_element()
}
