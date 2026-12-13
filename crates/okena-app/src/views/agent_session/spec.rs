//! The OpenSpec change a session works on, on its panel.
//!
//! No page of its own: a change is shown where its agents are. Every session
//! on one — the agent that shaped it, the ticket agents, their sub-agents —
//! shows the change, its part in it, the `tasks.md` progress per group with
//! each group's ticket and its state, the Verify ticket, and a line saying
//! when the change needs a person.
//!
//! What the change holds is read by the daemon (`SpecChangeStatus`, off its
//! workspace lock); the tickets' states and labels come from the task
//! provider (`TaskGetMany`); whether it needs someone is
//! `okena_core::spec_work::attention`. See `docs/reference/specs.md#spec-work`.

use super::AgentSessionPanel;
use crate::theme::{theme, with_alpha};
use crate::ui::tokens::{ui_text, ui_text_ms};
use gpui::prelude::*;
use gpui::*;
use gpui_component::{h_flex, v_flex};
use okena_app_core::workspace::actions::execute::{
    ChangeSession, sessions_on_change, spec_link_of,
};
use okena_core::api::ActionRequest;
use okena_core::harness::AgentSessionState;
use okena_core::spec_detect::{DetectState, should_detect};
use okena_core::spec_card::{self, Chip, ChipKind, ChipTarget, SpecAction, phase};
use okena_core::spec_work::{
    SpecAttention, SpecChangeStatus, SpecLink, SpecPhase, TicketFacts, attention,
};
use okena_core::tasks::Task;
use std::collections::HashMap;
use std::time::{Duration, Instant};

/// How long a change's files are trusted before the panel reads them again.
const STATUS_STALE_AFTER: Duration = Duration::from_secs(30);
/// How long tickets' states are trusted: a provider is polled no harder than
/// the panel's other task states.
const TICKETS_STALE_AFTER: Duration = crate::views::known_tasks::STATE_STALE_AFTER;
/// The provider `/build` files a change's tickets in.
const TICKET_PROVIDER: &str = "linear";

/// What the panel last learned about its session's change.
#[derive(Default)]
pub(super) struct SpecPanelState {
    /// The session these answers are for: the panel can be pointed at another.
    project_id: String,
    /// The link the status was read for; a new one is read at once.
    link: Option<SpecLink>,
    status: Option<SpecChangeStatus>,
    status_at: Option<Instant>,
    fetching: bool,
    tickets: HashMap<String, Task>,
    tickets_at: Option<Instant>,
    error: Option<String>,
    /// Detection was asked for while this panel showed the session, so a
    /// frame does not ask again before the snapshot says it is running.
    detect_asked: bool,
    /// The Link existing… picker is open, and what it offers.
    picking: bool,
    candidates: Option<Candidates>,
    candidates_loading: bool,
    /// A link, detection or start is on its way.
    busy: bool,
    /// The session's daemon is older than spec work: ask it nothing more.
    unsupported: bool,
    /// The section's ⋯ menu is open.
    menu_open: bool,
}

/// What a session can be linked to, as `SpecCandidates` answers.
#[derive(Clone, Debug, Default, serde::Deserialize)]
struct Candidates {
    #[serde(default)]
    changes: Vec<ChangeCandidate>,
    #[serde(default)]
    tickets: Vec<TicketCandidate>,
}

#[derive(Clone, Debug, serde::Deserialize)]
struct ChangeCandidate {
    change: String,
    #[serde(default)]
    title: Option<String>,
    #[serde(default)]
    root: Option<String>,
}

#[derive(Clone, Debug, serde::Deserialize)]
struct TicketCandidate {
    key: String,
    #[serde(default)]
    title: String,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    change: Option<String>,
}

impl AgentSessionPanel {
    /// The session's id as its daemon knows it: a remote session's id
    /// carries its connection's prefix in this client.
    fn daemon_project_id(&self) -> String {
        okena_transport::client::strip_prefix(&self.project_id, self.client.connection_id())
    }

    /// What the session's agent state says, from the workspace mirror.
    fn agent_state(&self, cx: &App) -> Option<AgentSessionState> {
        self.workspace
            .read(cx)
            .projects()
            .iter()
            .find(|p| p.id == self.project_id)
            .and_then(|p| p.agent.clone())
    }

    /// The session's link, as the workspace mirror has it.
    fn spec_link(&self, cx: &App) -> Option<SpecLink> {
        spec_link_of(self.workspace.read(cx).projects(), &self.project_id).map(|(l, _)| l)
    }

    /// Read the change again when it is stale or the link moved. Called each
    /// frame; asks only when due.
    pub(super) fn poll_spec(&mut self, cx: &mut Context<Self>) {
        let link = self.spec_link(cx);
        if self.spec.project_id != self.project_id {
            self.spec = SpecPanelState {
                project_id: self.project_id.clone(),
                ..Default::default()
            };
        }
        if self.spec.unsupported {
            return;
        }
        let Some(link) = link else {
            self.spec.link = None;
            self.spec.status = None;
            // An unlinked session nobody has looked into yet: look, once.
            if !self.spec.detect_asked && should_detect(self.agent_state(cx).as_ref()) {
                self.spec.detect_asked = true;
                self.post_spec(
                    |id| ActionRequest::SpecDetect {
                        project_id: id,
                        again: false,
                    },
                    "Could not look for the session's spec",
                    cx,
                );
            }
            return;
        };
        let moved = self.spec.link.as_ref() != Some(&link);
        let stale = self
            .spec
            .status_at
            .is_none_or(|at| at.elapsed() >= STATUS_STALE_AFTER);
        if self.spec.fetching || !(moved || stale) {
            return;
        }
        self.spec.link = Some(link);
        self.spec.fetching = true;
        let client = self.client.clone();
        let project_id = self.daemon_project_id();
        let tickets_due = self
            .spec
            .tickets_at
            .is_none_or(|at| at.elapsed() >= TICKETS_STALE_AFTER);
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || {
                let status = client
                    .post_action(ActionRequest::SpecChangeStatus {
                        project_id: project_id.clone(),
                    })
                    .and_then(|v| v.ok_or_else(|| "no change status came back".to_string()))
                    .and_then(|v| {
                        serde_json::from_value::<SpecChangeStatus>(v)
                            .map_err(|e| format!("unexpected change status: {e}"))
                    })?;
                let keys = status.ticket_keys();
                // A provider that is not connected, or a key it does not
                // know, leaves the tickets without a state: not an error worth
                // more than the log.
                let tickets = if tickets_due && !keys.is_empty() {
                    match client
                        .post_action(ActionRequest::TaskGetMany {
                            provider: TICKET_PROVIDER.into(),
                            task_external_ids: keys,
                        })
                        .and_then(|v| v.ok_or_else(|| "no tasks came back".to_string()))
                        .and_then(|v| {
                            serde_json::from_value::<Vec<Task>>(v["tasks"].clone())
                                .map_err(|e| format!("unexpected tasks: {e}"))
                        }) {
                        Ok(tasks) => Some(tasks),
                        Err(e) => {
                            log::debug!("[specs] the change's tickets could not be read: {e}");
                            Some(Vec::new())
                        }
                    }
                } else {
                    None
                };
                Ok::<_, String>((status, tickets))
            })
            .await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    this.spec.fetching = false;
                    this.spec.status_at = Some(Instant::now());
                    match result {
                        Ok((status, tickets)) => {
                            this.spec.error = None;
                            this.spec.status = Some(status);
                            if let Some(tasks) = tickets {
                                crate::views::known_tasks::remember(&tasks, cx);
                                this.spec.tickets = tasks
                                    .into_iter()
                                    .map(|t| (t.display_key.clone(), t))
                                    .collect();
                                this.spec.tickets_at = Some(Instant::now());
                            }
                        }
                        Err(e) if super::is_older_daemon(&e) => {
                            this.spec.unsupported = true;
                            this.spec.error = Some(super::OLDER_DAEMON.into());
                        }
                        Err(e) => this.spec.error = Some(e),
                    }
                    cx.notify();
                });
            });
            // One wake-up when the answer goes stale, so a panel left open
            // reads the change again. The next read schedules the next one.
            smol::Timer::after(STATUS_STALE_AFTER).await;
            let _ = this.update(cx, |_, cx| cx.notify());
        })
        .detach();
    }

    fn ticket_facts(&self) -> Vec<TicketFacts> {
        self.spec
            .tickets
            .values()
            .map(|t| TicketFacts {
                key: t.display_key.clone(),
                state: t.state,
                labels: t.labels.clone(),
            })
            .collect()
    }

    /// The sessions on this change, and whether it needs someone.
    fn spec_attention(&self, cx: &App) -> (Vec<ChangeSession>, Option<SpecAttention>) {
        let Some(status) = self.spec.status.as_ref() else {
            return (Vec::new(), None);
        };
        let sessions = status
            .link
            .as_ref()
            .and_then(|l| l.change.as_deref())
            .map(|change| sessions_on_change(self.workspace.read(cx).projects(), change))
            .unwrap_or_default();
        let waiting = sessions.iter().filter(|s| s.waiting).count();
        let attention = attention(status, &self.ticket_facts(), waiting);
        (sessions, attention)
    }

    /// The tickets okena fetched, for the card's chips.
    fn known_tickets(&self) -> Vec<Task> {
        self.spec.tickets.values().cloned().collect()
    }

    /// Where the change lives: the link's root, else the session's directory.
    fn spec_root(&self, link: &SpecLink, cx: &App) -> String {
        link.root
            .clone()
            .or_else(|| self.spec.status.as_ref()?.link.as_ref()?.root.clone())
            .or_else(|| {
                self.workspace
                    .read(cx)
                    .projects()
                    .iter()
                    .find(|p| p.id == self.project_id)
                    .map(|p| p.path.clone())
            })
            .unwrap_or_default()
    }

    /// What the card's title says: the proposal's title, else the link's.
    fn spec_title(&self, link: &SpecLink) -> String {
        self.spec
            .status
            .as_ref()
            .and_then(|s| s.title.clone())
            .or_else(|| link.title.clone())
            .or_else(|| link.name().map(str::to_string))
            .unwrap_or_else(|| "Change".into())
    }

    /// Open what a chip or the title names.
    fn open_target(&mut self, target: &ChipTarget, cx: &mut Context<Self>) {
        match target {
            ChipTarget::Url(url) => cx.open_url(url),
            ChipTarget::Ticket(key) => {
                let request = okena_workspace::requests::WorkbenchRequest::OpenTask {
                    provider: TICKET_PROVIDER.into(),
                    external_id: key.clone(),
                };
                self.request_broker.update(cx, |broker, cx| {
                    broker.push_workbench_request(request, cx);
                });
            }
            ChipTarget::LibraryDoc { root_key, path } => {
                let request = okena_workspace::requests::WorkbenchRequest::OpenLibraryDoc {
                    root_key: root_key.clone(),
                    path: path.clone(),
                };
                self.request_broker.update(cx, |broker, cx| {
                    broker.push_workbench_request(request, cx);
                });
            }
            ChipTarget::Nothing => {}
        }
    }

    /// The phase as a coloured chip.
    fn phase_chip(&self, phase: SpecPhase, cx: &App) -> AnyElement {
        let t = theme(cx);
        let color = match phase {
            SpecPhase::Shaping => t.term_blue,
            SpecPhase::Building => t.button_primary_bg,
            SpecPhase::Testing => t.warning,
            SpecPhase::Done => t.success,
        };
        div()
            .flex_shrink_0()
            .px(px(6.0))
            .py(px(1.0))
            .rounded(px(4.0))
            .bg(with_alpha(color, 0.16))
            .text_size(ui_text_ms(cx))
            .text_color(rgb(color))
            .child(phase.label().to_lowercase())
            .into_any_element()
    }

    /// One line for the summary card: a chip with the phase and the title,
    /// cut with an ellipsis, the whole title on hover; it opens the change.
    pub(super) fn render_spec_line(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = theme(cx);
        let link = self.spec.link.clone()?;
        let status = self.spec.status.as_ref();
        let (_, attention) = self.spec_attention(cx);
        let (short, full) = spec_card::compact_title(&self.spec_title(&link), 48);
        let chips = spec_card::chips(&link, status, &self.spec_root(&link, cx), &self.known_tickets());
        let target = spec_card::title_target(&chips);
        let (done, total) = status.map(|s| s.progress()).unwrap_or((0, 0));
        let mut tip = full;
        if total > 0 {
            tip.push_str(&format!("\n{done}/{total} tasks"));
        }
        let accent = match &attention {
            Some(a) if a.is_blocking() => Some(t.error),
            Some(_) => Some(t.warning),
            None => None,
        };
        if let Some(a) = &attention {
            tip.push_str(&format!("\n{}", a.headline()));
        }
        let tip = SharedString::from(tip);
        let clickable = target != ChipTarget::Nothing;
        Some(
            h_flex()
                .id("agent-panel-spec-line")
                .max_w_full()
                .min_w_0()
                .gap(px(6.0))
                .items_center()
                .px(px(6.0))
                .py(px(2.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(rgb(accent.unwrap_or(t.border)))
                .when(clickable, |d| d.cursor_pointer().hover(|s| s.bg(rgb(t.bg_hover))))
                .children(phase(&link, status).map(|p| self.phase_chip(p, cx)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(ui_text_ms(cx))
                        .text_color(rgb(t.text_secondary))
                        .child(short),
                )
                .when(total > 0, |d| {
                    d.child(
                        div()
                            .flex_shrink_0()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child(format!("{done}/{total}")),
                    )
                })
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                })
                .on_click(cx.listener(move |this, _, _, cx| this.open_target(&target, cx)))
                .into_any_element(),
        )
    }

    /// The section's header: "SPEC", how it is linked, and the ⋯ menu.
    fn spec_header(&self, note: Option<&str>, more: &[SpecAction], linked: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        h_flex()
            .w_full()
            .items_center()
            .gap(px(8.0))
            .pt(px(12.0))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(ui_text_ms(cx))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(t.text_muted))
                    .child("SPEC"),
            )
            .children(note.map(|n| {
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(n.to_string())
            }))
            .child(div().flex_1())
            .when(!more.is_empty(), |d| d.child(self.spec_menu_button(more, linked, cx)))
            .into_any_element()
    }

    /// The ⋯ menu with the section's other actions.
    fn spec_menu_button(&self, more: &[SpecAction], linked: bool, cx: &mut Context<Self>) -> AnyElement {
        const SIZE: f32 = 20.0;
        let t = theme(cx);
        let open = self.spec.menu_open;
        let mut el = div().relative().flex_shrink_0().size(px(SIZE)).child(
            okena_ui::icon_button::icon_button_sized(
                SharedString::from(format!("agent-spec-menu-{}", self.project_id)),
                "icons/more-horizontal.svg",
                SIZE,
                13.0,
                &t,
            )
            .when(open, |b| b.bg(rgb(t.bg_hover)))
            .tooltip(|window, cx| gpui_component::tooltip::Tooltip::new("Spec actions").build(window, cx))
            .on_click(cx.listener(|this, _, _, cx| {
                cx.stop_propagation();
                this.spec.menu_open = !this.spec.menu_open;
                cx.notify();
            })),
        );
        if open {
            let mut panel = okena_ui::menu::context_menu_panel(
                SharedString::from(format!("agent-spec-menu-list-{}", self.project_id)),
                &t,
            )
            .min_w(px(200.0))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.spec.menu_open = false;
                cx.notify();
            }));
            for &action in more {
                let icon = match action {
                    SpecAction::OpenChange => "icons/file-text.svg",
                    SpecAction::OpenInLinear => "icons/external-link.svg",
                    SpecAction::Link | SpecAction::Accept => "icons/link.svg",
                    SpecAction::Unlink | SpecAction::Dismiss => "icons/close.svg",
                    SpecAction::UndoAutoLink => "icons/history.svg",
                    SpecAction::Detect => "icons/search.svg",
                    SpecAction::CreateSpec => "icons/sparkles.svg",
                    SpecAction::MakeTask => "icons/kanban.svg",
                    SpecAction::NewAgent => "icons/plus.svg",
                };
                if action == SpecAction::Unlink {
                    panel = panel.child(okena_ui::menu::menu_separator(&t));
                }
                panel = panel.child(
                    okena_ui::menu::menu_item(
                        SharedString::from(format!("agent-spec-menu-{}", action.id())),
                        icon,
                        action.label(linked),
                        &t,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        cx.stop_propagation();
                        this.spec.menu_open = false;
                        this.run_spec_action(action, cx);
                        cx.notify();
                    })),
                );
            }
            el = el.child(
                div().absolute().top_0().left_0().child(
                    deferred(
                        anchored()
                            .position_mode(AnchoredPositionMode::Local)
                            .position(point(px(SIZE), px(SIZE + 4.0)))
                            .anchor(Anchor::TopRight)
                            .snap_to_window()
                            .child(div().occlude().child(panel)),
                    )
                    .with_priority(1),
                ),
            );
        }
        el.into_any_element()
    }

    /// Do one of the card's actions.
    fn run_spec_action(&mut self, action: SpecAction, cx: &mut Context<Self>) {
        match action {
            SpecAction::Link => self.toggle_picker(cx),
            SpecAction::Unlink => self.link_to(None, cx),
            SpecAction::Accept => self.answer_detection("accept", cx),
            SpecAction::Dismiss => self.answer_detection("dismiss", cx),
            SpecAction::UndoAutoLink => self.answer_detection("undo", cx),
            SpecAction::Detect => self.detect_again(cx),
            SpecAction::CreateSpec => self.make_tracked("spec", cx),
            SpecAction::MakeTask => self.make_tracked("task", cx),
            SpecAction::NewAgent => self.start_in_group(cx),
            SpecAction::OpenChange | SpecAction::OpenInLinear => {
                let Some(link) = self.spec.link.clone() else { return };
                let chips = spec_card::chips(&link, self.spec.status.as_ref(), &self.spec_root(&link, cx), &self.known_tickets());
                let kinds: &[ChipKind] = if action == SpecAction::OpenChange {
                    &[ChipKind::Change]
                } else {
                    &[ChipKind::Project, ChipKind::Ticket]
                };
                if let Some(target) = kinds
                    .iter()
                    .filter_map(|k| chips.iter().find(|c| c.kind == *k))
                    .map(|c| c.target.clone())
                    .find(|t| *t != ChipTarget::Nothing)
                {
                    self.open_target(&target, cx);
                }
            }
        }
    }

    fn progress_bar(&self, done: usize, total: usize, cx: &App) -> AnyElement {
        let t = theme(cx);
        let share = if total == 0 { 0.0 } else { done as f32 / total as f32 };
        let color = if total > 0 && done == total { t.success } else { t.button_primary_bg };
        div()
            .w(px(48.0))
            .h(px(4.0))
            .flex_shrink_0()
            .rounded(px(2.0))
            .bg(rgb(t.bg_secondary))
            .child(div().h_full().w(relative(share)).rounded(px(2.0)).bg(rgb(color)))
            .into_any_element()
    }

    /// An identifier as a link: its label, the full name and state on hover,
    /// a click opens it.
    fn link_chip(&self, chip: &Chip, flagged: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let clickable = chip.target != ChipTarget::Nothing;
        let color = if flagged {
            t.warning
        } else if clickable {
            t.border_active
        } else {
            t.text_secondary
        };
        let icon = match chip.kind {
            ChipKind::Change => "icons/file-text.svg",
            ChipKind::Ticket | ChipKind::Verify => "icons/kanban.svg",
            ChipKind::Project => "icons/layout-grid.svg",
        };
        let tip = SharedString::from(chip.tooltip.clone());
        let target = chip.target.clone();
        h_flex()
            .id(SharedString::from(format!("spec-chip-{:?}-{}", chip.kind, chip.label)))
            .max_w_full()
            .min_w_0()
            .gap(px(4.0))
            .items_center()
            .px(px(6.0))
            .py(px(1.0))
            .rounded(px(4.0))
            .bg(with_alpha(color, 0.1))
            .when(clickable, |d| {
                d.cursor_pointer().hover(move |s| s.bg(with_alpha(color, 0.2)))
            })
            .child(svg().path(icon).flex_shrink_0().size(px(11.0)).text_color(rgb(color)))
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(color))
                    .child(chip.label.clone()),
            )
            .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
            .on_click(cx.listener(move |this, _, _, cx| this.open_target(&target, cx)))
            .into_any_element()
    }

    /// A small text link: the secondary actions, inline.
    fn text_action(&self, action: SpecAction, linked: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        div()
            .id(SharedString::from(format!("spec-text-{}", action.id())))
            .flex_shrink_0()
            .cursor_pointer()
            .text_size(ui_text_ms(cx))
            .text_color(rgb(t.border_active))
            .hover(|s| s.underline())
            .child(action.label(linked))
            .on_click(cx.listener(move |this, _, _, cx| this.run_spec_action(action, cx)))
            .into_any_element()
    }

    /// Text links joined by a muted dot.
    fn text_actions(&self, actions: &[SpecAction], linked: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let mut row = h_flex().flex_wrap().items_center().gap(px(6.0));
        for (i, &a) in actions.iter().enumerate() {
            if i > 0 {
                row = row.child(div().text_size(ui_text_ms(cx)).text_color(rgb(t.text_muted)).child("·"));
            }
            row = row.child(self.text_action(a, linked, cx));
        }
        row.into_any_element()
    }

    /// The one primary action, as a filled button.
    fn primary_button(&self, action: SpecAction, linked: bool, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        self.pill_button(
            SharedString::from(format!("spec-primary-{}", action.id())),
            None,
            action.label(linked),
            t.button_primary_bg,
            true,
            cx,
        )
        .when(self.spec.busy, |d| d.opacity(0.5))
        .on_click(cx.listener(move |this, _, _, cx| this.run_spec_action(action, cx)))
        .into_any_element()
    }

    /// The SPEC section of the info body: a card for a linked session, the
    /// placeholder for one that is not.
    pub(super) fn render_spec(&self, cx: &mut Context<Self>) -> Option<AnyElement> {
        let t = theme(cx);
        let Some(link) = self.spec.link.clone() else {
            return Some(self.render_spec_unlinked(cx));
        };
        let status = self.spec.status.clone();
        let detect = self.agent_state(cx).and_then(|s| s.spec_detect);
        let inherited = status.as_ref().and_then(|s| s.inherited_from.clone()).is_some();
        let chips = spec_card::chips(&link, status.as_ref(), &self.spec_root(&link, cx), &self.known_tickets());
        let actions = spec_card::actions(Some(&link), inherited, detect.as_ref(), &chips);
        let (sessions, attention) = self.spec_attention(cx);

        let mut col = v_flex().w_full().gap(px(8.0));
        col = col.child(self.spec_header(inherited.then_some("via the session that started it"), &actions.more, true, cx));

        // What needs a person, first.
        if let Some(a) = &attention {
            let accent = if a.is_blocking() { t.error } else { t.warning };
            col = col.child(
                div()
                    .px(px(8.0))
                    .py(px(6.0))
                    .rounded(px(6.0))
                    .border_l_2()
                    .border_color(rgb(accent))
                    .bg(with_alpha(accent, 0.1))
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(accent))
                    .child(a.headline()),
            );
        }

        // The card: icon, title, phase; then the identifiers.
        let title = self.spec_title(&link);
        let title_target = spec_card::title_target(&chips);
        let clickable = title_target != ChipTarget::Nothing;
        let kind_icon = if link.change.is_some() { "icons/file-text.svg" } else { "icons/kanban.svg" };
        let title_tip = SharedString::from(title.clone());
        let mut card = v_flex()
            .w_full()
            .gap(px(8.0))
            .p(px(12.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(rgb(t.border))
            .child(
                h_flex()
                    .id("agent-panel-spec-title")
                    .w_full()
                    .min_w_0()
                    .items_start()
                    .gap(px(8.0))
                    .when(clickable, |d| d.cursor_pointer().hover(|s| s.opacity(0.85)))
                    .child(
                        svg()
                            .path(kind_icon)
                            .flex_shrink_0()
                            .mt(px(2.0))
                            .size(px(14.0))
                            .text_color(rgb(t.text_secondary)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .line_clamp(2)
                            .text_ellipsis()
                            .text_size(ui_text(13.0, cx))
                            .font_weight(FontWeight::MEDIUM)
                            .text_color(rgb(t.text_primary))
                            .child(title),
                    )
                    .children(phase(&link, status.as_ref()).map(|p| self.phase_chip(p, cx)))
                    .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(title_tip.clone()).build(window, cx))
                    .on_click(cx.listener(move |this, _, _, cx| this.open_target(&title_target, cx))),
            );
        if !chips.is_empty() {
            let mut row = h_flex().w_full().flex_wrap().gap(px(6.0));
            for chip in &chips {
                let flagged = self.spec.tickets.get(&chip.label).is_some_and(|task| {
                    task.labels.iter().any(|l| l.ends_with(":needs-you") || l.ends_with(":failed"))
                });
                row = row.child(self.link_chip(chip, flagged, cx));
            }
            card = card.child(row);
        }
        // A ticket or project with no change: one subtle line, one action.
        if actions.primary == Some(SpecAction::CreateSpec) {
            card = card.child(
                h_flex()
                    .gap(px(6.0))
                    .items_center()
                    .child(
                        div()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child("No OpenSpec change yet ·"),
                    )
                    .child(self.text_action(SpecAction::CreateSpec, true, cx)),
            );
        }

        // Progress: overall, then each group; a group opens its ticket.
        let own_group = link.group.or_else(|| {
            let ticket = link.ticket.as_deref()?;
            status.as_ref()?.groups.iter().find(|g| g.ticket.as_deref() == Some(ticket)).map(|g| g.number)
        });
        if let Some(status) = &status {
            let (done, total) = status.progress();
            if total > 0 {
                card = card.child(
                    h_flex()
                        .gap(px(8.0))
                        .items_center()
                        .child(self.progress_bar(done, total, cx))
                        .child(
                            div()
                                .text_size(ui_text_ms(cx))
                                .text_color(rgb(t.text_secondary))
                                .child(format!("{done}/{total} tasks")),
                        ),
                );
            }
            let tickets = self.known_tickets();
            let mut groups = v_flex().w_full().gap(px(2.0));
            for g in &status.groups {
                let mine = Some(g.number) == own_group;
                let target = g.ticket.as_ref().map(|k| {
                    spec_card::chips(&SpecLink { ticket: Some(k.clone()), ..Default::default() }, None, "", &tickets)
                        .remove(0)
                });
                let state = g
                    .ticket
                    .as_ref()
                    .and_then(|k| self.spec.tickets.get(k))
                    .map(|task| task.status_name().to_string());
                let tip = SharedString::from(match (&g.ticket, &state) {
                    (Some(k), Some(s)) => format!("{}. {}\n{k} · {s}", g.number, g.title),
                    (Some(k), None) => format!("{}. {}\n{k}", g.number, g.title),
                    _ => format!("{}. {}", g.number, g.title),
                });
                let open = target.as_ref().map(|c| c.target.clone()).unwrap_or(ChipTarget::Nothing);
                let clickable = open != ChipTarget::Nothing;
                groups = groups.child(
                    h_flex()
                        .id(SharedString::from(format!("spec-group-{}", g.number)))
                        .w_full()
                        .min_w_0()
                        .gap(px(8.0))
                        .items_center()
                        .px(px(4.0))
                        .py(px(2.0))
                        .rounded(px(4.0))
                        .when(mine, |d| d.bg(with_alpha(t.button_primary_bg, 0.12)))
                        .when(clickable, |d| d.cursor_pointer().hover(|s| s.bg(rgb(t.bg_hover))))
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(ui_text_ms(cx))
                                .text_color(rgb(if g.cancelled.is_some() { t.text_muted } else { t.text_primary }))
                                .when(g.cancelled.is_some(), |d| d.line_through())
                                .child(if g.number == 0 { g.title.clone() } else { format!("{}. {}", g.number, g.title) }),
                        )
                        .children(g.ticket.as_ref().map(|k| {
                            div()
                                .flex_shrink_0()
                                .text_size(ui_text_ms(cx))
                                .text_color(rgb(if clickable { t.border_active } else { t.text_muted }))
                                .child(k.clone())
                        }))
                        .child(self.progress_bar(g.done, g.total, cx))
                        .tooltip(move |window, cx| gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx))
                        .on_click(cx.listener(move |this, _, _, cx| this.open_target(&open, cx))),
                );
            }
            if !status.groups.is_empty() {
                card = card.child(groups);
            }
        }
        col = col.child(card);

        // Provenance: a muted line, Undo only for an automatic link.
        if !inherited && let Some(source) = &link.source {
            let auto = detect.as_ref().is_some_and(|d| d.state == DetectState::Linked);
            col = col.child(
                h_flex()
                    .gap(px(6.0))
                    .items_center()
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child(format!("Linked from {source}")),
                    )
                    .when(auto, |d| {
                        d.child(div().text_size(ui_text_ms(cx)).text_color(rgb(t.text_muted)).child("·"))
                            .child(self.text_action_labelled(SpecAction::UndoAutoLink, "Undo", cx))
                    }),
            );
        }

        // The other agents on it; a click opens one.
        let others: Vec<&ChangeSession> = sessions.iter().filter(|s| s.project_id != self.project_id).collect();
        if !others.is_empty() {
            let mut list = v_flex().w_full().gap(px(2.0)).child(
                div()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(format!("Agents on this change ({})", others.len())),
            );
            for s in others {
                let part = match (&s.link.ticket, s.link.group) {
                    (Some(k), _) => format!(" · {k}"),
                    (None, Some(g)) => format!(" · group {g}"),
                    _ => String::new(),
                };
                let id = s.project_id.clone();
                list = list.child(
                    div()
                        .id(SharedString::from(format!("spec-agent-{}", s.project_id)))
                        .cursor_pointer()
                        .truncate()
                        .hover(|d| d.underline())
                        .text_size(ui_text_ms(cx))
                        .text_color(rgb(if s.waiting { t.warning } else { t.text_secondary }))
                        .child(format!("{}{part}{}", s.name, if s.waiting { " · waiting on you" } else { "" }))
                        .on_click(cx.listener(move |this, _, _, cx| this.open_project(id.clone(), cx))),
                );
            }
            col = col.child(list);
        }

        if let Some(e) = &self.spec.error {
            col = col.child(
                div().text_size(ui_text_ms(cx)).text_color(rgb(t.text_muted)).child(if self.spec.unsupported {
                    e.clone()
                } else {
                    format!("Could not read the change: {e}")
                }),
            );
        }
        if self.spec.picking {
            col = col.child(self.render_picker(cx));
        }
        Some(col.into_any_element())
    }

    // ── Linking ────────────────────────────────────────────────────────────

    /// Post a spec action for this session; a failure is a toast.
    fn post_spec(
        &mut self,
        make: impl FnOnce(String) -> ActionRequest + Send + 'static,
        failure: &'static str,
        cx: &mut Context<Self>,
    ) {
        let client = self.client.clone();
        let id = self.daemon_project_id();
        self.spec.busy = true;
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || client.post_action(make(id))).await;
            cx.update(|cx| {
                let older = matches!(&result, Err(e) if super::is_older_daemon(e));
                if let Err(error) = &result
                    && !older
                {
                    crate::views::panels::toast::ToastManager::error(format!("{failure}: {error}"), cx);
                }
                let _ = this.update(cx, |this, cx| {
                    this.spec.busy = false;
                    if older {
                        this.spec.unsupported = true;
                        this.spec.error = Some(super::OLDER_DAEMON.into());
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn link_to(&mut self, link: Option<SpecLink>, cx: &mut Context<Self>) {
        self.spec.picking = false;
        self.post_spec(
            move |id| ActionRequest::SpecLinkSet { project_id: id, link },
            "Could not link the session",
            cx,
        );
    }

    fn answer_detection(&mut self, answer: &'static str, cx: &mut Context<Self>) {
        self.post_spec(
            move |id| ActionRequest::SpecDetectAnswer {
                project_id: id,
                answer: answer.into(),
            },
            "Could not answer the suggestion",
            cx,
        );
    }

    fn detect_again(&mut self, cx: &mut Context<Self>) {
        self.spec.detect_asked = true;
        self.post_spec(
            |id| ActionRequest::SpecDetect {
                project_id: id,
                again: true,
            },
            "Could not look for the session's spec",
            cx,
        );
    }

    /// Start the agent that makes a spec (`spec`) or a ticket (`task`) of the
    /// session's work.
    fn make_tracked(&mut self, mode: &'static str, cx: &mut Context<Self>) {
        let client = self.client.clone();
        let id = self.daemon_project_id();
        self.spec.busy = true;
        cx.notify();
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || {
                client.post_action(ActionRequest::SpecFromSession {
                    project_id: id,
                    mode: mode.into(),
                    root: None,
                    agent_command: None,
                    model: None,
                })
            })
            .await;
            cx.update(|cx| {
                match &result {
                    Ok(v) => {
                        let name = v
                            .as_ref()
                            .and_then(|v| v["name"].as_str())
                            .unwrap_or("the agent")
                            .to_string();
                        crate::views::panels::toast::ToastManager::success(
                            format!("Started {name}: it links this session when it is done"),
                            cx,
                        );
                    }
                    Err(e) => crate::views::panels::toast::ToastManager::error(
                        if mode == "spec" {
                            format!("Could not start the spec: {e}")
                        } else {
                            format!("Could not start the task: {e}")
                        },
                        cx,
                    ),
                }
                let _ = this.update(cx, |this, cx| {
                    this.spec.busy = false;
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// Open or close the picker; opening reads what it offers.
    fn toggle_picker(&mut self, cx: &mut Context<Self>) {
        self.spec.picking = !self.spec.picking;
        cx.notify();
        if !self.spec.picking || self.spec.candidates_loading {
            return;
        }
        self.spec.candidates_loading = true;
        let client = self.client.clone();
        let id = self.daemon_project_id();
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || {
                client
                    .post_action(ActionRequest::SpecCandidates { project_id: id })
                    .and_then(|v| v.ok_or_else(|| "nothing came back".to_string()))
                    .and_then(|v| {
                        serde_json::from_value::<Candidates>(v)
                            .map_err(|e| format!("unexpected candidates: {e}"))
                    })
            })
            .await;
            cx.update(|cx| {
                if let Err(e) = &result {
                    crate::views::panels::toast::ToastManager::error(
                        format!("Could not list specs and tickets: {e}"),
                        cx,
                    );
                }
                let _ = this.update(cx, |this, cx| {
                    this.spec.candidates_loading = false;
                    this.spec.candidates = Some(result.unwrap_or_default());
                    cx.notify();
                });
            });
        })
        .detach();
    }

    /// A text link with its own words.
    fn text_action_labelled(&self, action: SpecAction, label: &'static str, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        div()
            .id(SharedString::from(format!("spec-text-{}", action.id())))
            .flex_shrink_0()
            .cursor_pointer()
            .text_size(ui_text_ms(cx))
            .text_color(rgb(t.border_active))
            .hover(|s| s.underline())
            .child(label)
            .on_click(cx.listener(move |this, _, _, cx| this.run_spec_action(action, cx)))
            .into_any_element()
    }

    /// The SPEC section of a session with no link: detecting, a suggestion,
    /// or one sentence and Link…, with the rest as text links.
    fn render_spec_unlinked(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let detect = self.agent_state(cx).and_then(|s| s.spec_detect);
        let state = detect.as_ref().map(|d| d.state);
        let actions = spec_card::actions(None, false, detect.as_ref(), &[]);
        let mut col = v_flex().w_full().gap(px(8.0));
        col = col.child(self.spec_header(None, &[], false, cx));

        let note = |text: String, color: u32| {
            div().text_size(ui_text_ms(cx)).text_color(rgb(color)).child(text)
        };
        let mut card = v_flex()
            .w_full()
            .gap(px(8.0))
            .p(px(12.0))
            .rounded(px(8.0))
            .border_1()
            .border_color(rgb(t.border))
            .bg(with_alpha(t.bg_secondary, 0.5));
        let suggestion = detect.as_ref().and_then(|d| d.suggestion.clone());
        match (state, suggestion) {
            (Some(DetectState::Running), _) => {
                card = card.child(note("Looking for this session's spec…".into(), t.text_secondary));
            }
            (_, Some(suggestion)) => {
                let name = suggestion.name().unwrap_or("this work").to_string();
                let sure = detect
                    .as_ref()
                    .and_then(|d| d.confidence)
                    .map(|c| format!(" · {c}% sure"))
                    .unwrap_or_default();
                let what = match (&suggestion.change, &suggestion.ticket) {
                    (Some(_), _) => "change",
                    (None, Some(_)) => "ticket",
                    _ => "project",
                };
                card = card.child(
                    h_flex()
                        .gap(px(8.0))
                        .items_start()
                        .child(svg().path("icons/lightbulb.svg").flex_shrink_0().mt(px(2.0)).size(px(13.0)).text_color(rgb(t.warning)))
                        .child(
                            v_flex()
                                .flex_1()
                                .min_w_0()
                                .gap(px(2.0))
                                .child(
                                    div()
                                        .text_size(ui_text(13.0, cx))
                                        .text_color(rgb(t.text_primary))
                                        .child(format!("Looks like {what} {name}")),
                                )
                                .child(note(
                                    format!(
                                        "{}{sure}",
                                        detect.as_ref().and_then(|d| d.reason.clone()).unwrap_or_else(|| "Suggested by detection".into())
                                    ),
                                    t.text_muted,
                                )),
                        ),
                );
            }
            _ => {
                let text = match state {
                    Some(DetectState::NotFound) => "No spec, Linear project or ticket found for this session.".to_string(),
                    Some(DetectState::Failed) => format!(
                        "Detection failed: {}",
                        detect.as_ref().and_then(|d| d.error.clone()).unwrap_or_default()
                    ),
                    _ => "Not linked to a spec, Linear project or ticket.".to_string(),
                };
                card = card.child(note(text, t.text_secondary));
            }
        }
        if let Some(primary) = actions.primary {
            card = card.child(
                h_flex()
                    .w_full()
                    .flex_wrap()
                    .items_center()
                    .gap(px(12.0))
                    .child(self.primary_button(primary, false, cx))
                    .child(self.text_actions(&actions.more, false, cx)),
            );
        }
        col = col.child(card);
        if self.spec.picking {
            col = col.child(self.render_picker(cx));
        }
        col.into_any_element()
    }

    /// Link existing…: the open changes, then the person's Linear tickets by
    /// project. A ticket links its project and change too, when it has them.
    fn render_picker(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let mut col = v_flex()
            .id("spec-picker")
            .w_full()
            .max_h(px(320.0))
            .overflow_y_scroll()
            .gap(px(2.0))
            .p(px(6.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(rgb(t.border));
        let caption = |text: String| {
            div()
                .pt(px(4.0))
                .text_size(ui_text_ms(cx))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(t.text_muted))
                .child(text)
        };
        let Some(c) = self.spec.candidates.clone() else {
            return col
                .child(caption("Reading specs and tickets…".into()))
                .into_any_element();
        };
        if c.changes.is_empty() && c.tickets.is_empty() {
            col = col.child(caption(
                "No open spec changes here, and no Linear tickets (is Linear connected?)".into(),
            ));
        }
        let row = |id: String, title: String, detail: String| {
            h_flex()
                .id(SharedString::from(id))
                .w_full()
                .min_w_0()
                .gap(px(6.0))
                .px(px(4.0))
                .py(px(2.0))
                .rounded(px(3.0))
                .cursor_pointer()
                .hover(|s| s.bg(rgb(t.bg_hover)))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(ui_text_ms(cx))
                        .text_color(rgb(t.text_primary))
                        .child(title),
                )
                .child(
                    div()
                        .flex_shrink_0()
                        .text_size(ui_text_ms(cx))
                        .text_color(rgb(t.text_muted))
                        .child(detail),
                )
        };
        if !c.changes.is_empty() {
            col = col.child(caption("OpenSpec changes".into()));
            for ch in c.changes {
                let title = ch.title.clone().unwrap_or_else(|| ch.change.clone());
                let link = SpecLink {
                    change: Some(ch.change.clone()),
                    root: ch.root.clone(),
                    ..Default::default()
                };
                col = col.child(
                    row(format!("spec-pick-{}", ch.change), title, ch.change.clone()).on_click(
                        cx.listener(move |this, _, _, cx| this.link_to(Some(link.clone()), cx)),
                    ),
                );
            }
        }
        if !c.tickets.is_empty() {
            let mut tickets = c.tickets;
            tickets.sort_by(|a, b| a.project.cmp(&b.project).then(a.key.cmp(&b.key)));
            let mut current: Option<Option<String>> = None;
            for tk in tickets {
                if current.as_ref() != Some(&tk.project) {
                    current = Some(tk.project.clone());
                    col = col.child(caption(match &tk.project {
                        Some(p) => format!("Linear · {p}"),
                        None => "Linear · no project".into(),
                    }));
                }
                let link = SpecLink {
                    ticket: Some(tk.key.clone()),
                    linear_project: tk.project.clone(),
                    change: tk.change.clone(),
                    title: Some(tk.title.clone()).filter(|t| !t.is_empty()),
                    ..Default::default()
                };
                let detail = match &tk.change {
                    Some(ch) => format!("{} · {ch}", tk.key),
                    None => tk.key.clone(),
                };
                col = col.child(
                    row(format!("spec-pick-{}", tk.key), tk.title.clone(), detail).on_click(
                        cx.listener(move |this, _, _, cx| this.link_to(Some(link.clone()), cx)),
                    ),
                );
            }
        }
        col.into_any_element()
    }
}
