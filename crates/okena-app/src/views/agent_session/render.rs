//! Rendering for the agent-session panel.
//!
//! One implementation at two densities. The sections are the same in both and
//! in the same order — status, subject, where the work lands, what came out —
//! so a session reads identically whether you meet it in the sidebar or in the
//! overview.

use super::model::short_path;
use super::{
    AgentSessionInfo, AgentSessionKind, AgentSessionPanel, DeleteChoice, PanelTab, SessionActivity,
};
use crate::theme::{theme, with_alpha};
use crate::ui::tokens::{ui_text, ui_text_md, ui_text_ms};
use gpui::prelude::*;
use gpui::*;
use gpui_component::{h_flex, v_flex};

impl AgentSessionPanel {
    fn chip(&self, text: String, color: u32, cx: &App) -> AnyElement {
        div()
            .flex_shrink_0()
            .px(px(6.0))
            .py(px(1.0))
            .rounded(px(3.0))
            .bg(with_alpha(color, 0.15))
            .text_size(ui_text_ms(cx))
            .text_color(rgb(color))
            .child(text)
            .into_any_element()
    }

    /// The loop's state in a few words, and the colour it is drawn in.
    fn loop_summary(
        l: &okena_core::agent_loop::AgentLoop,
        t: &okena_ui::theme::ThemeColors,
    ) -> (String, u32) {
        use okena_core::agent_loop::LoopPhase;
        let color = match l.phase {
            LoopPhase::Done | LoopPhase::Merged => t.success,
            LoopPhase::Failed => t.error,
            LoopPhase::Cancelled => t.text_muted,
            _ => t.warning,
        };
        let mut text = format!("Loop → {} · {}", l.goal.label(), l.phase.label());
        if !l.phase.is_finished() {
            text.push_str(&format!(" · {}/{} nudges", l.nudges, l.max_nudges));
            if let Some(on) = &l.waiting_on {
                text.push_str(&format!(" · waiting on {on}"));
            }
        }
        (text, color)
    }

    /// A small bordered button for the PR strip and the top bar.
    pub(super) fn pill_button(
        &self,
        id: impl Into<ElementId>,
        icon: Option<&'static str>,
        label: impl Into<SharedString>,
        tone: u32,
        filled: bool,
        cx: &App,
    ) -> Stateful<Div> {
        let t = theme(cx);
        let busy = self.looping;
        h_flex()
            .id(id)
            .flex_shrink_0()
            .cursor_pointer()
            .items_center()
            .gap(px(5.0))
            .h(px(24.0))
            .px(px(9.0))
            .rounded(px(6.0))
            .border_1()
            .when(filled, |d| {
                d.bg(with_alpha(tone, 0.16))
                    .border_color(with_alpha(tone, 0.45))
                    .hover(move |s| s.bg(with_alpha(tone, 0.26)))
            })
            .when(!filled, |d| {
                d.border_color(rgb(t.border))
                    .hover(|s| s.bg(rgb(t.bg_hover)))
            })
            .text_size(ui_text_ms(cx))
            .text_color(rgb(if busy && filled { t.text_muted } else { tone }))
            .children(icon.map(|icon| {
                svg()
                    .path(icon)
                    .flex_shrink_0()
                    .size(px(12.0))
                    .text_color(rgb(tone))
            }))
            .child(label.into())
    }

    /// What can be done with the session's open PR, under it: loop the agent
    /// on it until it is reviewed, or carry it all the way to merged. While a
    /// loop runs, where it is and the way to stop it.
    fn render_pr_loop(&self, info: &AgentSessionInfo, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let running = info.looped.as_ref().filter(|l| !l.phase.is_finished());
        let merging = running.is_some_and(|l| l.goal == okena_core::agent_loop::LoopGoal::Merged);
        let mut strip = v_flex().w_full().min_w_0().gap(px(6.0));
        if let Some(l) = &info.looped {
            let (text, color) = Self::loop_summary(l, &t);
            strip = strip.child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_shrink_0()
                            .size(px(6.0))
                            .rounded_full()
                            .bg(rgb(color)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(color))
                            .child(text),
                    ),
            );
            if let Some(detail) = l.detail.clone() {
                strip = strip.child(self.note(detail, cx));
            }
        }
        let mut buttons = h_flex().gap(px(6.0)).flex_wrap();
        if running.is_some() {
            buttons = buttons.child(
                self.pill_button(
                    "agent-panel-loop-stop",
                    Some("icons/stop.svg"),
                    "Stop loop",
                    t.text_secondary,
                    false,
                    cx,
                )
                .tooltip(|window, cx| {
                    gpui_component::tooltip::Tooltip::new(
                        "Stop waking the agent about its PR, and disarm the auto-merge the loop armed",
                    )
                    .build(window, cx)
                })
                .on_click(cx.listener(|this, _, _window, cx| this.set_loop(None, cx))),
            );
        } else {
            buttons = buttons.child(
                self.pill_button(
                    "agent-panel-loop",
                    Some("icons/refresh.svg"),
                    "Loop until reviewed",
                    t.text_secondary,
                    false,
                    cx,
                )
                .tooltip(|window, cx| {
                    gpui_component::tooltip::Tooltip::new(
                        "Wake the agent whenever its PR has something new for it (red CI, review threads, conflicts) until it is approved",
                    )
                    .build(window, cx)
                })
                .on_click(cx.listener(|this, _, _window, cx| this.set_loop(Some(""), cx))),
            );
        }
        if !merging {
            buttons = buttons.child(
                self.pill_button(
                    "agent-panel-merge-it",
                    Some("icons/git-pull-request.svg"),
                    "Merge it",
                    t.success,
                    true,
                    cx,
                )
                .tooltip(|window, cx| {
                    gpui_component::tooltip::Tooltip::new(
                        "Loop until the PR is merged: arm auto-merge, ask a reviewer, and wake the agent for anything in the way",
                    )
                    .build(window, cx)
                })
                .on_click(cx.listener(|this, _, _window, cx| this.set_loop(Some("merged"), cx))),
            );
        }
        strip.child(buttons).into_any_element()
    }

    /// A section's label with its count.
    fn section_heading(&self, label: &str, count: Option<usize>, cx: &App) -> AnyElement {
        let t = theme(cx);
        h_flex()
            .w_full()
            .items_center()
            .gap(px(6.0))
            .pt(px(14.0))
            .pb(px(4.0))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(ui_text_ms(cx))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(t.text_muted))
                    .child(label.to_string()),
            )
            // The count is optional: a bare "0" beside a heading that is not a
            // list reads as "none found" rather than "not countable".
            .children(count.map(|n| {
                div()
                    .flex_shrink_0()
                    .px(px(5.0))
                    .rounded(px(8.0))
                    .bg(rgb(t.bg_secondary))
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(format!("{n}"))
                    .into_any_element()
            }))
            .into_any_element()
    }

    fn note(&self, text: impl Into<String>, cx: &App) -> AnyElement {
        let t = theme(cx);
        div()
            .text_size(ui_text_ms(cx))
            .text_color(rgb(t.text_muted))
            .child(text.into())
            .into_any_element()
    }

    /// Everything that acts on the session, in the order the ⋯ menu lists
    /// them. Empty when there is nothing to do.
    pub(super) fn menu_entries(&self, info: &AgentSessionInfo, cx: &App) -> Vec<MenuEntry> {
        let mut entries = vec![MenuEntry::new(
            "studio",
            "icons/network.svg",
            "Open studio",
            Some("OpenAgentStudio"),
        )];
        if !info.closed() {
            // Another agent on the same work, listed in this one's group.
            let label = {
                let ws = self.workspace.read(cx);
                ws.project(&self.project_id).map(|p| {
                    crate::workspace::state::agent_groups::start_label(
                        p.spec_key().is_some(),
                        p.task_ref.is_some(),
                    )
                })
            };
            if let Some(label) = label {
                entries.push(MenuEntry::new("start-in-group", "icons/plus.svg", label, None));
            }
            if info.resumable {
                entries.push(MenuEntry::new(
                    "resume",
                    "icons/refresh.svg",
                    if info.running {
                        "Restart, resuming the conversation"
                    } else {
                        "Resume the conversation"
                    },
                    Some("RestartAgentSession"),
                ));
            }
            entries.push(if info.running {
                MenuEntry::new("stop", "icons/stop.svg", "Stop the agent", Some("StopAgentSession"))
            } else {
                MenuEntry::new(
                    "start",
                    "icons/play.svg",
                    "Start again from its brief",
                    Some("StartAgentSessionFresh"),
                )
            });
            // No confirm: nothing is lost, and the closed view resumes it.
            entries.push(MenuEntry::new(
                "close",
                "icons/close.svg",
                "Close, keeping its worktrees",
                Some("CloseAgentSession"),
            ));
            // Only for a session on this machine: the daemon here carries it,
            // and it needs one that okena can resume.
            if info.resumable && self.client.is_local_daemon() {
                for (id, name) in crate::views::host_route::connected_remotes(cx) {
                    let label = match &self.moving {
                        Some(to) if *to == name => format!("Moving to {name}…"),
                        _ => format!("Move to {name}"),
                    };
                    entries.push(MenuEntry::new(format!("move:{id}:{name}"), "icons/server.svg", label, None));
                }
            }
        }
        if self.density.allows_delete() {
            let mut delete = MenuEntry::new(
                "delete",
                "icons/trash.svg",
                "Delete session…",
                Some("DeleteAgentSession"),
            );
            delete.danger = true;
            entries.push(delete);
        }
        entries
    }

    /// The pinned actions that apply now, as buttons beside the ⋯ menu, in the
    /// order they were pinned.
    fn render_pinned(&self, info: &AgentSessionInfo, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let pins = pinned_actions(cx);
        let entries = self.menu_entries(info, cx);
        let mut row = h_flex().flex_shrink_0().gap(px(2.0));
        for pin in pins {
            let Some(entry) = entries.iter().find(|e| e.id == pin && e.pinnable()) else {
                continue;
            };
            let tip = match entry.shortcut_text() {
                Some(keys) => format!("{} · {keys}", entry.label),
                None => entry.label.clone(),
            };
            let id = entry.id.clone();
            row = row.child(
                okena_ui::icon_button::icon_button_sized(
                    SharedString::from(format!("agent-panel-pin-{}-{}", entry.id, self.project_id)),
                    entry.icon,
                    24.0,
                    14.0,
                    &t,
                )
                .when(entry.danger, |b| b.text_color(rgb(t.error)))
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                })
                .on_click(cx.listener(move |this, _, _window, cx| {
                    cx.stop_propagation();
                    this.run_menu_entry(&id, cx);
                    cx.notify();
                })),
            );
        }
        row.into_any_element()
    }

    /// The ⋯ button that opens the session's menu, with the menu when open.
    fn render_menu_button(&self, info: &AgentSessionInfo, cx: &mut Context<Self>) -> AnyElement {
        const SIZE: f32 = 24.0;
        let t = theme(cx);
        let open = self.menu_open;
        div()
            .relative()
            .flex_shrink_0()
            .size(px(SIZE))
            .child(
                okena_ui::icon_button::icon_button_sized(
                    SharedString::from(format!("agent-panel-menu-{}", self.project_id)),
                    "icons/more-horizontal.svg",
                    SIZE,
                    14.0,
                    &t,
                )
                .when(open, |b| b.bg(rgb(t.bg_hover)))
                .tooltip(|window, cx| {
                    gpui_component::tooltip::Tooltip::new("Session actions").build(window, cx)
                })
                .on_click(cx.listener(|this, _, _window, cx| {
                    cx.stop_propagation();
                    this.menu_open = !this.menu_open;
                    cx.notify();
                })),
            )
            .children(open.then(|| self.render_menu(info, SIZE, cx)))
            .into_any_element()
    }

    /// The open ⋯ menu, under its button and right-aligned with it.
    ///
    /// Placed relative to the button (`Local`), not from measured window
    /// bounds: inside the column's floating card, measured bounds and the
    /// offset the menu is painted at disagree by the card's own offset.
    fn render_menu(&self, info: &AgentSessionInfo, button: f32, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let entries = self.menu_entries(info, cx);
        let mut panel = okena_ui::menu::context_menu_panel(
            SharedString::from(format!("agent-panel-menu-list-{}", self.project_id)),
            &t,
        )
        .min_w(px(300.0))
        .on_mouse_down_out(cx.listener(|this, _, _, cx| {
            this.menu_open = false;
            cx.notify();
        }));
        let pins = pinned_actions(cx);
        let full = pins.len() >= okena_workspace::settings::MAX_AGENT_PANEL_PINS;
        for (i, entry) in entries.into_iter().enumerate() {
            // Destructive last, set apart.
            if entry.danger && i > 0 {
                panel = panel.child(okena_ui::menu::menu_separator(&t));
            }
            let row_id = SharedString::from(format!("agent-menu-{}", entry.id));
            let mut item = if entry.danger {
                okena_ui::menu::menu_item_with_color(
                    row_id.clone(),
                    entry.icon,
                    entry.label.clone(),
                    t.error,
                    t.error,
                    &t,
                )
            } else {
                okena_ui::menu::menu_item(row_id.clone(), entry.icon, entry.label.clone(), &t)
            };
            item = item.group(row_id.clone()).child(div().flex_1());
            // What does it from the keyboard, so the menu teaches the keys.
            if let Some(keys) = entry.shortcut_text() {
                item = item.child(
                    div()
                        .flex_shrink_0()
                        .text_size(ui_text_ms(cx))
                        .text_color(rgb(t.text_muted))
                        .child(keys),
                );
            }
            if entry.pinnable() {
                let pinned = pins.contains(&entry.id);
                let blocked = !pinned && full;
                let tip = if pinned {
                    "Unpin from beside the ⋯ menu".to_string()
                } else if blocked {
                    format!(
                        "Up to {} actions can be pinned: unpin one first",
                        okena_workspace::settings::MAX_AGENT_PANEL_PINS
                    )
                } else {
                    "Pin beside the ⋯ menu".to_string()
                };
                let pin_id = entry.id.clone();
                item = item.child(
                    div()
                        .id(SharedString::from(format!("agent-menu-pin-{}", entry.id)))
                        .flex_shrink_0()
                        .p(px(3.0))
                        .rounded(px(4.0))
                        .cursor_pointer()
                        .hover(|s| s.bg(rgb(t.bg_secondary)))
                        // Pinned stays visible; the rest show on the row's hover.
                        .when(!pinned, |d| {
                            d.opacity(0.0)
                                .group_hover(row_id.clone(), |s| s.opacity(if blocked { 0.35 } else { 1.0 }))
                        })
                        .child(
                            svg()
                                .path("icons/pin.svg")
                                .size(px(13.0))
                                .text_color(rgb(if pinned { t.text_primary } else { t.text_muted })),
                        )
                        .tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                        })
                        .on_click(cx.listener(move |_this, _, _window, cx| {
                            // Pinning is not running it: keep the menu open.
                            cx.stop_propagation();
                            let changed = crate::settings::settings_entity(cx)
                                .update(cx, |s, cx| s.toggle_agent_panel_pin(&pin_id, cx));
                            if !changed {
                                crate::views::panels::toast::ToastManager::info(
                                    "Unpin an action first: up to three fit beside the ⋯ menu",
                                    cx,
                                );
                            }
                            cx.notify();
                        })),
                );
            }
            let id = entry.id;
            panel = panel.child(item.on_click(cx.listener(move |this, _, _window, cx| {
                cx.stop_propagation();
                this.menu_open = false;
                this.run_menu_entry(&id, cx);
                cx.notify();
            })));
        }
        div()
            .absolute()
            .top_0()
            .left_0()
            .child(
                deferred(
                    anchored()
                        .position_mode(AnchoredPositionMode::Local)
                        .position(point(px(button), px(button + 4.0)))
                        .anchor(Anchor::TopRight)
                        .snap_to_window()
                        .child(div().occlude().child(panel)),
                )
                .with_priority(1),
            )
            .into_any_element()
    }

    fn run_menu_entry(&mut self, id: &str, cx: &mut Context<Self>) {
        match id {
            "resume" => self.resume_agent(cx),
            "stop" => self.stop_agent(cx),
            "start" => self.restart_agent(cx),
            "close" => self.close_session(cx),
            "studio" => self.open_studio(false, cx),
            "start-in-group" => self.start_in_group(cx),
            // Two steps on purpose: this removes checkouts. The defaults come
            // back every time it opens.
            "delete" => self.pending_delete = Some(DeleteChoice::default()),
            other => {
                if let Some((host, name)) = other
                    .strip_prefix("move:")
                    .and_then(|rest| rest.split_once(':'))
                {
                    self.move_to(host.to_string(), name.to_string(), cx);
                }
            }
        }
    }

    /// The working directory as a chip: its end on the chip, all of it on
    /// hover, and a click copies it.
    fn path_chip(&self, path: &str, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let full = path.to_string();
        let tip = SharedString::from(format!("{path}\nClick to copy"));
        h_flex()
            .id(SharedString::from(format!(
                "agent-path-{}",
                self.project_id
            )))
            .min_w_0()
            .items_center()
            .gap(px(5.0))
            .px(px(7.0))
            .py(px(2.0))
            .rounded(px(10.0))
            .border_1()
            .border_color(rgb(t.border))
            .bg(rgb(t.bg_secondary))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(t.bg_hover)))
            .child(
                svg()
                    .path("icons/folder.svg")
                    .flex_shrink_0()
                    .size(px(11.0))
                    .text_color(rgb(t.text_muted)),
            )
            .child(
                div()
                    .min_w_0()
                    .truncate()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_secondary))
                    .child(short_path(path, 2)),
            )
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
            })
            .on_click(move |_, _window, cx| {
                cx.write_to_clipboard(ClipboardItem::new_string(full.clone()));
                crate::workspace::toast::ToastManager::success("Copied the working directory", cx);
            })
            .into_any_element()
    }

    /// The task this agent works on, as a card: click to open it in Tasks,
    /// with its link one click away to copy or open in the provider.
    fn task_card(&self, task: &okena_core::tasks::TaskRef, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let external_id = task.id.external_id.clone();
        let task_provider = task.id.provider.clone();
        let open_url = task.url.clone();
        let copy_url = task.url.clone();
        let provider = crate::views::harness::provider_label(&task.id.provider).to_string();
        let open_tip = SharedString::from(format!("Open in {provider}"));
        let has_url = !task.url.is_empty();

        v_flex()
            .id(SharedString::from(format!(
                "agent-task-{}-{}",
                self.project_id, task.id.external_id
            )))
            .cursor_pointer()
            .w_full()
            .min_w_0()
            .gap(px(4.0))
            .px(px(10.0))
            .py(px(8.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(rgb(t.border))
            .bg(rgb(t.bg_secondary))
            .hover(|s| s.bg(rgb(t.bg_hover)))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.0))
                    .child(self.chip(task.display_key.clone(), t.button_primary_bg, cx))
                    .children(task.parent_key.as_ref().map(|key| {
                        div()
                            .flex_shrink_0()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child(format!("↳ {key}"))
                            .into_any_element()
                    }))
                    .child(div().flex_1().min_w_0())
                    .when(has_url, |row| {
                        row.child(
                            okena_ui::icon_button::icon_button_sized(
                                "agent-task-copy-link",
                                "icons/link.svg",
                                22.0,
                                13.0,
                                &t,
                            )
                            .tooltip(|window, cx| {
                                gpui_component::tooltip::Tooltip::new("Copy link").build(window, cx)
                            })
                            .on_click(move |_, _window, cx| {
                                // The card opens the task; this button only copies.
                                cx.stop_propagation();
                                cx.write_to_clipboard(ClipboardItem::new_string(copy_url.clone()));
                                crate::workspace::toast::ToastManager::success(
                                    "Copied the task link",
                                    cx,
                                );
                            }),
                        )
                        .child(
                            okena_ui::icon_button::icon_button_sized(
                                "agent-task-open-provider",
                                "icons/external-link.svg",
                                22.0,
                                13.0,
                                &t,
                            )
                            .tooltip(move |window, cx| {
                                gpui_component::tooltip::Tooltip::new(open_tip.clone())
                                    .build(window, cx)
                            })
                            .on_click(move |_, _window, cx| {
                                cx.stop_propagation();
                                okena_core::process::open_url(&open_url);
                            }),
                        )
                    }),
            )
            .child(
                div()
                    .w_full()
                    .min_w_0()
                    .line_clamp(2)
                    .text_size(ui_text(13.0, cx))
                    .text_color(rgb(t.text_primary))
                    .child(task.title.clone()),
            )
            .child(
                h_flex()
                    .items_center()
                    .gap(px(4.0))
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child("Open in Tasks")
                    .child(
                        svg()
                            .path("icons/chevron-right.svg")
                            .size(px(10.0))
                            .text_color(rgb(t.text_muted)),
                    ),
            )
            .on_click(cx.listener(move |this, _, _window, cx| {
                let external_id = external_id.clone();
                let provider = task_provider.clone();
                this.request_broker.update(cx, |broker, cx| {
                    broker.push_workbench_request(
                        crate::workspace::requests::WorkbenchRequest::OpenTask {
                            provider,
                            external_id,
                        },
                        cx,
                    );
                });
            }))
            .into_any_element()
    }

    /// The status pill: what the terminal says, not what the agent claims.
    ///
    /// An agent that stopped reporting still shows as waiting when its prompt
    /// is waiting, which is the state you actually need to act on.
    fn status_pill(&self, info: &AgentSessionInfo, cx: &App) -> AnyElement {
        let t = theme(cx);
        let activity = info.activity();
        self.chip(activity.label(), activity.color(&t), cx)
    }

    /// The panel's top, outside the scroll: who the session is and how it is
    /// doing, what it runs on, and everything that acts on the session as a
    /// whole — its agent's controls, and closing, moving or deleting it.
    fn render_hero(&self, info: &AgentSessionInfo, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let mut facts = vec![self.chip(info.kind.label().to_string(), t.button_primary_bg, cx)];
        if let Some((extension, item)) = &info.origin {
            // Named as the user knows it, when this client has the extension.
            let name = okena_workspace::extensions_state::extensions_entity(cx)
                .and_then(|e| {
                    e.read(cx)
                        .list()
                        .iter()
                        .find(|x| &x.ext.id == extension)
                        .map(|x| x.ext.name.clone())
                })
                .unwrap_or_else(|| extension.clone());
            facts.push(self.chip(
                match item {
                    Some(item) => format!("from {name} · {item}"),
                    None => format!("from {name}"),
                },
                t.term_magenta,
                cx,
            ));
        }
        if let Some(agent) = &info.agent {
            facts.push(self.chip(agent.clone(), t.text_secondary, cx));
        }
        // Everything running in the session's terminals: the agent, what it
        // spawned, and the shells beside it. Absent while nothing runs.
        if let Some(bytes) = okena_workspace::process_memory::project_memory(&info.project_id, cx) {
            facts.push(self.chip(
                format!(
                    "{} memory",
                    okena_workspace::process_memory::format_memory(bytes)
                ),
                t.text_secondary,
                cx,
            ));
        }
        // What the agent has used, as its own CLI counts it: tokens, and a
        // cost only from a CLI that reports one. Stays after it stops.
        if let Some(usage) = &info.usage {
            if let Some(tokens) = usage.tokens_label() {
                facts.push(self.chip(tokens, t.text_secondary, cx));
            }
            if let Some(cost) = usage.cost_label() {
                facts.push(self.chip(format!("{cost} cost"), t.text_secondary, cx));
            }
        }
        if let Some(closed_at) = info.closed_at {
            let ago = okena_ui::ago::format_ago(closed_at, okena_ui::ago::now_millis());
            facts.push(self.chip(format!("closed {ago}"), t.text_muted, cx));
        } else {
            facts.push(if info.mcp {
                self.chip("okena mcp".to_string(), t.success, cx)
            } else {
                // Not an error: an agent started outside okena simply was not
                // handed the config, so it cannot report back.
                self.chip("no okena mcp".to_string(), t.text_muted, cx)
            });
        }

        // A loop with no open PR to sit on (still implementing, or its PR
        // closed): said here, with the way to stop it.
        let open_pr = info.assets.iter().any(crate::views::components::is_open_pr);
        let stray_loop = (!open_pr && !info.closed())
            .then_some(info.looped.as_ref())
            .flatten()
            .map(|l| {
                let (text, color) = Self::loop_summary(l, &t);
                let running = !l.phase.is_finished();
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(color))
                            .child(text),
                    )
                    .when(running, |row| {
                        row.child(
                            self.pill_button(
                                "agent-panel-loop-stop",
                                None,
                                "Stop loop",
                                t.text_secondary,
                                false,
                                cx,
                            )
                            .on_click(cx.listener(|this, _, _window, cx| this.set_loop(None, cx))),
                        )
                    })
                    .into_any_element()
            });

        let embedded = !self.density.has_header();
        let activity = info.activity();
        let title_row = embedded.then(|| {
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap(px(8.0))
                .child(
                    div()
                        .flex_shrink_0()
                        .size(px(8.0))
                        .rounded_full()
                        .bg(rgb(activity.color(&t))),
                )
                .child(
                    v_flex()
                        .flex_1()
                        .min_w_0()
                        .child(
                            div()
                                .w_full()
                                .min_w_0()
                                .truncate()
                                .text_size(ui_text(14.0, cx))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(t.text_primary))
                                .child(info.name.clone()),
                        )
                        .child(
                            div()
                                .text_size(ui_text_ms(cx))
                                .text_color(rgb(activity.color(&t)))
                                .child(activity.label()),
                        ),
                )
                .child(self.render_pinned(info, cx))
                .when(!self.menu_entries(info, cx).is_empty(), |row| {
                    row.child(self.render_menu_button(info, cx))
                })
                .into_any_element()
        });

        v_flex()
            .flex_shrink_0()
            .w_full()
            .min_w_0()
            .gap(px(8.0))
            .px(px(12.0))
            .pt(px(10.0))
            .pb(px(10.0))
            .border_b_1()
            .border_color(rgb(t.border))
            .children(title_row)
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(h_flex().min_w_0().gap(px(4.0)).flex_wrap().children(facts))
                    // Where the panel has its own header, the ⋯ menu is in the
                    // title row; here it sits with the facts.
                    .when(!embedded, |row| {
                        row.child(
                            h_flex()
                                .flex_shrink_0()
                                .gap(px(2.0))
                                .child(self.render_pinned(info, cx))
                                .when(!self.menu_entries(info, cx).is_empty(), |row| {
                                    row.child(self.render_menu_button(info, cx))
                                }),
                        )
                    }),
            )
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .child(self.path_chip(&info.root, cx)),
            )
            .children(stray_loop)
            .into_any_element()
    }

    /// The scrolling body: every section, in the same order at both densities.
    fn render_info(&self, info: &AgentSessionInfo, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);

        let mut body = v_flex()
            .id(SharedString::from(format!(
                "agent-panel-body-{}",
                info.project_id
            )))
            .flex_1()
            .min_h_0()
            .overflow_y_scroll()
            .px(px(10.0))
            .pb(px(12.0))
            .gap(px(4.0));

        // The armed delete first: it is the answer to the top bar's button.
        if self.density.allows_delete()
            && let Some(choice) = self.pending_delete
        {
            body = body.child(self.render_delete_confirm(info, choice, cx));
        }

        // What it needs from you, first: an agent waiting on a decision is
        // the one thing on this panel that is blocking work.
        if let Some(attention) = self.render_attention(info, cx) {
            body = body.child(attention);
        }
        // The OpenSpec change it is on, with what the change needs from you.
        if let Some(spec) = self.render_spec(cx) {
            body = body.child(spec);
        }

        // What a closed agent last said, since nothing is running to show it:
        // where it was when it was closed is what you reopen it to continue.
        if info.closed() {
            body = body.child(self.render_last_report(info, cx));
        }

        // The agent's own suggested next steps, as one-click instructions.
        // Only these: anything else you want to say, you say in its terminal,
        // where the conversation is — a second text box here was a worse copy
        // of that prompt.
        if info.running && !info.suggestions.is_empty() {
            body = body.child(self.render_suggestions(info, cx));
        }

        // ── What it is working on ────────────────────────────────────────────
        if !info.tasks.is_empty() {
            // Every task it was started on, the one it is named after first: a
            // session on several picked tasks is not a session on the first.
            body = body.child(match info.tasks.len() {
                1 => self.section_heading("TASK", None, cx),
                n => self.section_heading("TASKS", Some(n), cx),
            });
            for task in &info.tasks {
                body = body.child(self.task_card(task, cx));
            }
        } else if let Some(subject) = info.kind.subject() {
            let heading = match info.kind {
                AgentSessionKind::Spec { .. } => "CHANGE",
                _ => "GOAL",
            };
            body = body.child(self.section_heading(heading, None, cx)).child(
                div()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_secondary))
                    .child(subject),
            );
        }

        // ── The breakdown around it ──────────────────────────────────────────
        if info.parent.is_some() || !info.children.is_empty() {
            if let Some(parent) = &info.parent {
                body = body
                    .child(self.section_heading("PARENT AGENT", None, cx))
                    .child(self.related_agent_row(parent, cx));
            }
            if !info.children.is_empty() {
                let waiting = info
                    .children
                    .iter()
                    .filter(|c| c.activity.wants_attention())
                    .count();
                body =
                    body.child(self.section_heading("SUB-AGENTS", Some(info.children.len()), cx));
                // Said once above the list: which of several sub-agents is
                // waiting is the question you open a parent's panel to answer.
                if waiting > 0 {
                    body = body.child(self.note(format!("{waiting} waiting on you",), cx));
                }
                for child in &info.children {
                    body = body.child(self.related_agent_row(child, cx));
                }
            }
        }

        // ── Where to try it (test_env.rs) ────────────────────────────────────
        if !info.closed() {
            body = body.child(self.render_test_env(cx));
        }

        // ── Where the work lands ─────────────────────────────────────────────
        body = body.child(self.section_heading(
            info.kind.workspace_heading(),
            Some(info.workspaces.len()),
            cx,
        ));
        if info.workspaces.is_empty() {
            body = body.child(self.note(info.kind.empty_workspace_note(), cx));
        }
        for w in &info.workspaces {
            // Read fresh rather than from the session's snapshot: the card
            // shows push and review state, which the session model does not
            // carry and which changes without the session changing.
            let Some(summary) = crate::views::components::WorktreeSummary::collect(
                self.workspace.read(cx),
                &w.project_id,
            ) else {
                continue;
            };
            body = body.child(crate::views::components::render_worktree_card(
                &summary,
                &self.request_broker,
                |this, id, cx| this.open_project(id.to_string(), cx),
                |this, id, mode, cx| this.open_diff(id, mode, cx),
                cx,
            ));
        }

        // ── What came out ────────────────────────────────────────────────────
        body = body.child(self.section_heading("PRODUCED", Some(info.assets.len()), cx));
        if info.assets.is_empty() {
            body = body.child(self.note(
                if info.mcp {
                    // Distinguishes "produced nothing" from "cannot tell us",
                    // which look identical without this.
                    "Nothing produced yet."
                } else {
                    "Nothing detected, and cannot report — no okena MCP."
                },
                cx,
            ));
        }
        // The loop is about a PR, so it lives on one: the first open one.
        let loop_on = (!info.closed())
            .then(|| info.assets.iter().position(crate::views::components::is_open_pr))
            .flatten();
        for (i, asset) in info.assets.iter().enumerate() {
            let footer = (loop_on == Some(i)).then(|| self.render_pr_loop(info, cx));
            let agent = self.agent_asks(info.closed(), info.running, cx);
            body = body.child(crate::views::components::render_asset_row_opts(
                asset,
                theme(cx).bg_primary,
                crate::views::components::AssetRowOptions { footer, agent },
                cx,
            ));
        }

        body.into_any_element()
    }

    /// What it needs from you, when it is waiting: the reason and its question.
    fn render_attention(&self, info: &AgentSessionInfo, cx: &App) -> Option<AnyElement> {
        let t = theme(cx);
        let activity = info.activity();
        let SessionActivity::NeedsAttention { reason } = activity else {
            return None;
        };
        let accent = activity.color(&t);
        let mut attention = v_flex()
            .mt(px(4.0))
            .gap(px(4.0))
            .px(px(8.0))
            .py(px(6.0))
            .rounded(px(4.0))
            .border_l_2()
            .border_color(rgb(accent))
            .bg(with_alpha(accent, 0.1))
            .child(
                div()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(accent))
                    .child(reason.label().to_uppercase()),
            );
        if let Some(question) = &info.question {
            attention = attention.child(
                div()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_primary))
                    .child(question.clone()),
            );
        }
        Some(attention.into_any_element())
    }

    /// The summary the column's floating card shows: how it is doing and its
    /// status line, what it needs from you, its suggested next steps, one line
    /// of facts, and the pull requests it opened. Everything else is one
    /// expand away.
    pub(super) fn render_summary(&self, info: &AgentSessionInfo, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let activity = info.activity();
        let color = activity.color(&t);

        let mut facts: Vec<String> = Vec::new();
        if let Some(agent) = &info.agent {
            facts.push(agent.clone());
        }
        if let Some(key) = info.tasks.first().map(|task| task.display_key.clone()) {
            facts.push(match info.tasks.len() {
                1 => key,
                n => format!("{key} +{}", n - 1),
            });
        }
        if let Some(usage) = &info.usage {
            facts.extend(usage.tokens_label());
            facts.extend(usage.cost_label());
        }
        let waiting = info
            .children
            .iter()
            .filter(|c| c.activity.wants_attention())
            .count();
        if !info.children.is_empty() {
            facts.push(match waiting {
                0 => format!("{} sub-agents", info.children.len()),
                n => format!("{} sub-agents, {n} waiting", info.children.len()),
            });
        }
        if !info.mcp && !info.closed() {
            facts.push("no okena mcp".to_string());
        }

        let mut body = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(6.0))
            .px(px(12.0))
            .py(px(10.0))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(8.0))
                    .child(div().flex_shrink_0().size(px(8.0)).rounded_full().bg(rgb(color)))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(ui_text_md(cx))
                            .text_color(rgb(color))
                            .child(activity.label()),
                    )
                    .child(self.render_pinned(info, cx))
                    .when(!self.menu_entries(info, cx).is_empty(), |row| {
                        row.child(self.render_menu_button(info, cx))
                    }),
            )
            .children(info.status.clone().map(|status| {
                div()
                    .w_full()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_secondary))
                    .child(status)
                    .into_any_element()
            }))
            .children(self.render_attention(info, cx))
            .children(self.render_spec_line(cx));
        if self.density.allows_delete()
            && let Some(choice) = self.pending_delete
        {
            body = body.child(self.render_delete_confirm(info, choice, cx));
        }
        if info.running && !info.suggestions.is_empty() {
            body = body.child(self.render_suggestions(info, cx));
        }
        if !facts.is_empty() {
            body = body.child(
                div()
                    .w_full()
                    .truncate()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(facts.join(" · ")),
            );
        }
        // Where to try it (test_env.rs), before the pull requests.
        if !info.closed() {
            body = body.children(self.render_test_env_compact(cx));
        }
        let loop_on = (!info.closed())
            .then(|| info.assets.iter().position(crate::views::components::is_open_pr))
            .flatten();
        for (i, asset) in info.assets.iter().enumerate() {
            if !crate::views::components::is_open_pr(asset) {
                continue;
            }
            let footer = (loop_on == Some(i)).then(|| self.render_pr_loop(info, cx));
            let agent = self.agent_asks(info.closed(), info.running, cx);
            body = body.child(crate::views::components::render_asset_row_opts(
                asset,
                t.bg_primary,
                crate::views::components::AssetRowOptions { footer, agent },
                cx,
            ));
        }
        body.into_any_element()
    }

    /// What a closed agent last reported: its state, its status line, its
    /// question and what it suggested — read-only, with nothing to send them to.
    fn render_last_report(&self, info: &AgentSessionInfo, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let mut report = v_flex().gap(px(4.0)).child(self.section_heading("LAST REPORT", None, cx));
        if info.reported.is_none() && info.status.is_none() && info.question.is_none() {
            return report
                .child(self.note("It reported nothing before it was closed.", cx))
                .into_any_element();
        }
        let state = info.reported.map(|state| {
            let color = if state.wants_attention() {
                t.warning
            } else {
                t.text_secondary
            };
            self.chip(state.label().to_string(), color, cx)
        });
        report = report.child(
            h_flex()
                .w_full()
                .min_w_0()
                .items_start()
                .gap(px(6.0))
                .children(state)
                .children(info.status.clone().map(|status| {
                    div()
                        .flex_1()
                        .min_w_0()
                        .text_size(ui_text_ms(cx))
                        .text_color(rgb(t.text_secondary))
                        .child(status)
                        .into_any_element()
                })),
        );
        if let Some(question) = &info.question {
            report = report.child(
                div()
                    .px(px(8.0))
                    .py(px(4.0))
                    .rounded(px(4.0))
                    .border_l_2()
                    .border_color(rgb(t.border))
                    .bg(rgb(t.bg_secondary))
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_primary))
                    .child(question.clone()),
            );
        }
        if !info.suggestions.is_empty() {
            report = report.child(
                h_flex().gap(px(4.0)).flex_wrap().children(
                    info.suggestions
                        .iter()
                        .map(|s| self.chip(s.label.clone(), t.text_muted, cx)),
                ),
            );
        }
        report.into_any_element()
    }

    /// The agent's suggested next steps, each a button that sends it.
    fn render_suggestions(&self, info: &AgentSessionInfo, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let mut row = h_flex().mt(px(4.0)).gap(px(4.0)).flex_wrap();
        for (i, suggestion) in info.suggestions.iter().enumerate() {
            let instruction = suggestion.instruction.clone();
            row = row.child(
                div()
                    .id(SharedString::from(format!(
                        "agent-suggest-{}-{i}",
                        info.project_id
                    )))
                    .cursor_pointer()
                    .flex_shrink_0()
                    .px(px(8.0))
                    .py(px(3.0))
                    .rounded(px(4.0))
                    .bg(rgb(t.button_primary_bg))
                    .hover(|s| s.bg(rgb(t.button_primary_hover)))
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.button_primary_fg))
                    .child(suggestion.label.clone())
                    .tooltip({
                        let text: SharedString = suggestion.instruction.clone().into();
                        move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(text.clone()).build(window, cx)
                        }
                    })
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _window, cx| {
                            this.send_instruction(instruction.clone(), cx);
                        }),
                    ),
            );
        }
        row.into_any_element()
    }

    /// One neighbouring agent: which ticket, how it is doing, and a way in.
    fn related_agent_row(&self, agent: &super::RelatedAgent, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let id = agent.project_id.clone();
        let color = agent.activity.color(&t);
        h_flex()
            .id(SharedString::from(format!(
                "related-agent-{}",
                agent.project_id
            )))
            .cursor_pointer()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(6.0))
            .px(px(8.0))
            .py(px(5.0))
            .rounded(px(4.0))
            .bg(rgb(t.bg_secondary))
            .hover(|s| s.bg(rgb(t.bg_hover)))
            // The rows that need you stand out without reading every label.
            .when(agent.activity.wants_attention(), |d| {
                d.border_l_2().border_color(rgb(color))
            })
            .child(
                div()
                    .flex_shrink_0()
                    .size(px(6.0))
                    .rounded_full()
                    .bg(rgb(color)),
            )
            .children(agent.key.clone().map(|key| {
                div()
                    .flex_shrink_0()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_secondary))
                    .child(key)
                    .into_any_element()
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_primary))
                    .child(agent.name.clone()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(color))
                    .child(agent.activity.label()),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _window, cx| {
                    this.open_project(id.clone(), cx);
                }),
            )
            .into_any_element()
    }

    /// The armed delete, shown in place of the button.
    fn render_delete_confirm(
        &self,
        info: &AgentSessionInfo,
        choice: DeleteChoice,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let count = info.workspaces.len();
        let title = match count {
            0 => "Delete this session? It has no checkouts.".to_string(),
            1 => "Delete this session and its 1 checkout?".to_string(),
            n => format!("Delete this session and its {n} checkouts?"),
        };

        let mut card = v_flex()
            // Opened by its shortcut the card has the keyboard: Enter is the
            // Delete button, Escape is Cancel.
            .track_focus(&self.delete_focus)
            .on_key_down(cx.listener(move |this, event: &KeyDownEvent, window, cx| {
                match event.keystroke.key.as_str() {
                    "enter" if !event.is_held => {
                        cx.stop_propagation();
                        this.delete_workspace(choice, cx);
                    }
                    "escape" => {
                        cx.stop_propagation();
                        this.cancel_delete(window, cx);
                    }
                    _ => {}
                }
            }))
            .mt(px(10.0))
            .gap(px(10.0))
            .p(px(12.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(with_alpha(t.error, 0.5))
            .bg(with_alpha(t.error, 0.06))
            .child(
                div()
                    .text_size(ui_text(13.0, cx))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(t.text_primary))
                    .child(title),
            );

        // Nothing on disk to choose about.
        if count > 0 {
            let mut switches = v_flex().gap(px(8.0)).child(self.delete_switch_row(
                "agent-panel-delete-worktrees",
                "Remove worktrees",
                choice.remove_worktrees,
                DeleteChoice {
                    remove_worktrees: !choice.remove_worktrees,
                    // Turning it back on starts the branch switch off again.
                    delete_branches: false,
                },
                cx,
            ));
            if choice.remove_worktrees {
                switches = switches.child(self.delete_switch_row(
                    "agent-panel-delete-branches",
                    "Delete local branches",
                    choice.delete_branches,
                    DeleteChoice {
                        delete_branches: !choice.delete_branches,
                        ..choice
                    },
                    cx,
                ));
            }
            card = card.child(switches);
        }

        card.child(
            h_flex()
                .justify_end()
                .gap(px(6.0))
                .child(
                    div()
                        .id("agent-panel-delete-cancel")
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(4.0))
                        .bg(rgb(t.bg_secondary))
                        .hover(|s| s.bg(rgb(t.bg_hover)))
                        .text_size(ui_text_ms(cx))
                        .text_color(rgb(t.text_primary))
                        .child("Cancel")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, window, cx| {
                                this.cancel_delete(window, cx);
                            }),
                        ),
                )
                .child(
                    div()
                        .id("agent-panel-delete-go")
                        .cursor_pointer()
                        .px(px(10.0))
                        .py(px(4.0))
                        .rounded(px(4.0))
                        .bg(rgb(t.error))
                        .hover(|s| s.bg(with_alpha(t.error, 0.85)))
                        .text_size(ui_text_ms(cx))
                        .font_weight(FontWeight::MEDIUM)
                        .text_color(rgb(t.button_primary_fg))
                        .child("Delete")
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _, _window, cx| {
                                this.delete_workspace(choice, cx);
                            }),
                        ),
                ),
        )
        .into_any_element()
    }

    /// One labelled switch on the delete card, laid out like a settings row:
    /// label on the left, switch on the right. Clicking anywhere on the row
    /// sets the card to `next`.
    fn delete_switch_row(
        &self,
        id: &'static str,
        label: &'static str,
        enabled: bool,
        next: DeleteChoice,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        h_flex()
            .id(id)
            .cursor_pointer()
            .items_center()
            .justify_between()
            .gap(px(16.0))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_secondary))
                    .child(label),
            )
            .child(okena_ui::toggle::toggle_switch(
                format!("{id}-toggle"),
                enabled,
                &t,
            ))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _window, cx| {
                    this.pending_delete = Some(next);
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    /// One tab of the strip. `live` adds a dot after the label, so a user on
    /// another tab can see something is happening in this one.
    fn tab_button(
        &self,
        label: &'static str,
        value: PanelTab,
        shown: PanelTab,
        live: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let selected = shown == value;
        h_flex()
            .id(ElementId::Name(
                format!("agent-tab-{}-{label}", self.project_id).into(),
            ))
            .items_center()
            .gap(px(5.0))
            .cursor_pointer()
            .px(px(8.0))
            .py(px(2.0))
            .rounded(px(4.0))
            .when(selected, |d| {
                d.bg(with_alpha(t.button_primary_bg, 0.2))
                    .text_color(rgb(t.text_primary))
            })
            .when(!selected, |d| {
                d.text_color(rgb(t.text_muted))
                    .hover(|s| s.bg(rgb(t.bg_hover)))
            })
            .text_size(ui_text_ms(cx))
            .child(label)
            .when(live, |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .size(px(6.0))
                        .rounded_full()
                        .bg(rgb(t.term_blue)),
                )
            })
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _window, cx| {
                    this.tab = value;
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    /// Info and Testing, for a panel without a header of its own. Only drawn
    /// once the agent has a run: until then the panel is Info alone and looks
    /// as it always has.
    fn render_tab_strip(
        &self,
        tab: PanelTab,
        testing_live: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        h_flex()
            .flex_shrink_0()
            .gap(px(2.0))
            .px(px(10.0))
            .py(px(6.0))
            .border_b_1()
            .border_color(rgb(t.border))
            .child(self.tab_button("Info", PanelTab::Info, tab, false, cx))
            .child(self.tab_button("Testing", PanelTab::Testing, tab, testing_live, cx))
            .into_any_element()
    }

    /// Header: who this session is, how it is doing, and the way into it.
    fn render_header(
        &self,
        info: &AgentSessionInfo,
        tab: PanelTab,
        testing: Option<bool>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let open_id = info.project_id.clone();

        let mut header = v_flex()
            .gap(px(6.0))
            .px(px(10.0))
            .py(px(8.0))
            .border_b_1()
            .border_color(rgb(t.border))
            .child(
                h_flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(ui_text(13.0, cx))
                            .text_color(rgb(t.text_primary))
                            .child(info.name.clone()),
                    )
                    .child(self.status_pill(info, cx)),
            );

        // The tab strip only exists where the terminal isn't already on screen,
        // which is exactly where the panel draws its own header.
        {
            let mut tabs = h_flex()
                .gap(px(2.0))
                .child(self.tab_button("Info", PanelTab::Info, tab, false, cx))
                .child(self.tab_button("Terminal", PanelTab::Terminal, tab, false, cx));
            if let Some(testing_live) = testing {
                tabs = tabs.child(self.tab_button(
                    "Testing",
                    PanelTab::Testing,
                    tab,
                    testing_live,
                    cx,
                ));
            }
            header = header.child(
                h_flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .child(tabs)
                    .child(
                        div()
                            .id(ElementId::Name(
                                format!("agent-open-{}", info.project_id).into(),
                            ))
                            .cursor_pointer()
                            .px(px(8.0))
                            .py(px(2.0))
                            .rounded(px(4.0))
                            .bg(rgb(t.bg_secondary))
                            .hover(|s| s.bg(rgb(t.bg_hover)))
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_primary))
                            .child("Open")
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(move |this, _, _window, cx| {
                                    this.open_project(open_id.clone(), cx);
                                }),
                            ),
                    ),
            );
        }

        header.into_any_element()
    }
}

impl Render for AgentSessionPanel {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let Some(info) = self.info(cx) else {
            // The session went away — deleted, or its window closed. Say so
            // rather than rendering an empty shell that looks like a loading
            // state that never resolves.
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .bg(rgb(t.bg_primary))
                .child(self.note("This session is gone.", cx));
        };
        self.fetch_task_states(&info.assets, cx);
        self.poll_spec(cx);

        // The floating card: sized to what it says, not to the column.
        if self.summary && !self.density.has_header() {
            return v_flex()
                .w_full()
                .bg(rgb(t.bg_primary))
                .child(self.render_summary(&info, cx));
        }

        let runs = self.verification_runs(cx);
        let tab = super::testing::visible_tab(self.tab, !runs.is_empty());
        // Whether the Testing tab is offered, and if so whether it is live.
        let testing = (!runs.is_empty()).then(|| super::testing::any_run_in_progress(&runs));

        // Bind the terminal here rather than only on the tab switch: a session
        // that has just restarted has no terminal in the snapshot yet, and its
        // layout arrives a frame or two later.
        if self.density.has_header() && tab == PanelTab::Terminal {
            self.sync_terminal(cx);
        }

        let body = match tab {
            PanelTab::Terminal if self.density.has_header() => self.render_terminal(cx),
            PanelTab::Testing => self.render_testing(&runs, cx),
            _ => self.render_info(&info, cx),
        };

        let mut root = v_flex().size_full().bg(rgb(t.bg_primary));
        if self.density.has_header() {
            root = root.child(self.render_header(&info, tab, testing, cx));
        } else {
            // Who the session is stays on top whatever tab is showing.
            root = root.child(self.render_hero(&info, cx));
            if let Some(testing_live) = testing {
                root = root.child(self.render_tab_strip(tab, testing_live, cx));
            }
        }
        if self.density.has_header() && tab == PanelTab::Info {
            root = root.child(self.render_hero(&info, cx));
        }
        root.child(body)
    }
}

/// One action of the session's ⋯ menu.
pub(super) struct MenuEntry {
    pub id: String,
    pub icon: &'static str,
    pub label: String,
    /// Destructive: set apart and red.
    pub danger: bool,
    /// The keyboard action that does the same, by its keybindings name.
    pub shortcut: Option<&'static str>,
}

impl MenuEntry {
    fn new(
        id: impl Into<String>,
        icon: &'static str,
        label: impl Into<String>,
        shortcut: Option<&'static str>,
    ) -> Self {
        Self {
            id: id.into(),
            icon,
            label: label.into(),
            danger: false,
            shortcut,
        }
    }

    /// The user's binding for it on this platform, as shown (e.g. "⌥⌘O").
    fn shortcut_text(&self) -> Option<String> {
        self.shortcut.and_then(crate::keybindings::shortcut_for_action)
    }

    /// Whether it can sit beside the ⋯ menu: the fixed actions can, a move to
    /// one machine (whose id changes with the connection) cannot.
    pub fn pinnable(&self) -> bool {
        PINNABLE.contains(&self.id.as_str())
    }
}

/// The menu entries that can be pinned beside the ⋯ menu.
pub(super) const PINNABLE: &[&str] = &["studio", "resume", "start", "stop", "close", "delete"];

/// The actions pinned beside the ⋯ menu; the studio alone when settings are not
/// loaded (a view test).
fn pinned_actions(cx: &App) -> Vec<String> {
    if cx.has_global::<crate::settings::GlobalSettings>() {
        crate::settings::settings_entity(cx).read(cx).settings.agent_panel_pins.clone()
    } else {
        vec!["studio".to_string()]
    }
}
