//! Tab bar rendering and management

pub(super) mod shell_selector;

#[cfg(test)]
mod tests;

use super::header_actions::{TabActionContext, render_action_buttons};
use crate::ActionDispatch;
use crate::actions::Cancel;
use crate::layout::layout_container::{
    LayoutContainer, NewTerminalMenu, NewTerminalTarget, is_renaming, rename_input,
};
use crate::layout::new_terminal_menu::default_choice;
use crate::layout::pane_drag::{PaneDrag, PaneDragView};
use crate::simple_input::SimpleInput;
use crate::terminal_view_settings;
use gpui::prelude::*;
use gpui::*;
use gpui_component::tooltip::Tooltip;
use gpui_component::{h_flex, v_flex};
use okena_files::theme::theme;
use okena_terminal::terminal::TerminalProgressState;
use okena_ui::header_action_bar::HeaderActionBar;
use okena_ui::header_buttons::{ButtonSize, HeaderAction, header_button_plain};
use okena_ui::theme::with_alpha;
use okena_ui::tokens::{ui_text_md, ui_text_sm};
use okena_ui::truncated_text::{adaptive_label_container, truncated_text};
use okena_workspace::state::{LayoutNode, SplitDirection};
use std::collections::HashSet;

impl<D: ActionDispatch + Send + Sync> LayoutContainer<D> {
    pub(super) fn start_drop_animation(&mut self, tab_index: usize, cx: &mut Context<Self>) {
        self.drop_animation = Some((tab_index, 1.0));
        cx.notify();

        cx.spawn(async move |this: WeakEntity<LayoutContainer<D>>, cx| {
            let duration_ms = 200;
            let frame_time_ms = 33;
            let steps = duration_ms / frame_time_ms;
            let step_duration = std::time::Duration::from_millis(frame_time_ms as u64);

            for i in 1..=steps {
                smol::Timer::after(step_duration).await;

                let t = i as f32 / steps as f32;
                let progress = 1.0 - t * t;

                let result = this.update(cx, |this, cx| {
                    if let Some((idx, _)) = this.drop_animation {
                        this.drop_animation = Some((idx, progress));
                        cx.notify();
                    }
                });
                if result.is_err() {
                    break;
                }
            }

            let _ = this.update(cx, |this, cx| {
                this.drop_animation = None;
                cx.notify();
            });
        })
        .detach();
    }

    /// A split or new-tab button: a click opens the pane on the last kind of
    /// session chosen, and hovering opens the strip to choose another. No
    /// tooltip, which would sit on top of that strip.
    ///
    /// Replaces the plain split / add-tab buttons `render_action_buttons`
    /// builds, so the tab header keeps the session strip while sharing the
    /// rest of its actions with the zoom header.
    fn render_new_pane_button(
        &self,
        action: HeaderAction,
        target: NewTerminalTarget,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let id_suffix = format!("tabs-{:?}", self.layout_path);
        let index = target.button_index();
        let menu = NewTerminalMenu {
            target: target.clone(),
            layout_path: self.layout_path.clone(),
        };
        let hover_path = self.layout_path.clone();
        let entity = cx.entity().downgrade();
        header_button_plain(action, &id_suffix, ButtonSize::COMPACT, &t)
            .relative()
            .child(
                canvas(
                    move |bounds, _window, app| {
                        if let Some(entity) = entity.upgrade() {
                            entity.update(app, |this, _| {
                                this.new_terminal_anchors[index] = bounds;
                            });
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .top_0()
                .left_0()
                .size_full(),
            )
            .on_hover(cx.listener(move |this, hovered: &bool, _window, cx| {
                this.hover_new_terminal_button(target.clone(), hover_path.clone(), *hovered, cx);
            }))
            .on_click(cx.listener(move |this, _, _window, cx| {
                let choice = default_choice(cx);
                this.create_new_terminal(menu.clone(), choice, cx);
            }))
            .into_any_element()
    }

    pub(super) fn render_tabs(
        &mut self,
        children: &[LayoutNode],
        active_tab: usize,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        if let Some(zoomed_idx) = self.find_zoomed_child_index(children, cx) {
            let mut child_path = self.layout_path.clone();
            child_path.push(zoomed_idx);

            let visible_paths = HashSet::from([child_path.clone()]);
            self.deregister_child_resize_viewers_except(&visible_paths, cx);

            let container = self
                .child_containers
                .entry(child_path.clone())
                .or_insert_with(|| {
                    cx.new(|cx| {
                        LayoutContainer::new(
                            self.workspace.clone(),
                            self.focus_manager.clone(),
                            self.request_broker.clone(),
                            self.window_id,
                            self.project_id.clone(),
                            self.project_path.clone(),
                            child_path.clone(),
                            self.backend.clone(),
                            self.terminals.clone(),
                            self.active_drag.clone(),
                            self.pane_move.clone(),
                            self.action_dispatcher.clone(),
                            self.new_tip_card,
                            cx,
                        )
                    })
                })
                .clone();

            return v_flex()
                .size_full()
                .child(AnyView::from(container).cached(StyleRefinement::default().size_full()));
        }

        let num_children = children.len();
        let valid_paths: HashSet<Vec<usize>> = (0..num_children)
            .map(|i| {
                let mut path = self.layout_path.clone();
                path.push(i);
                path
            })
            .collect();
        let active_path = {
            let mut path = self.layout_path.clone();
            path.push(active_tab);
            path
        };
        let visible_paths = HashSet::from([active_path]);
        self.deregister_child_resize_viewers_except(&visible_paths, cx);
        self.child_containers
            .retain(|path, _| valid_paths.contains(path));

        // Deregister pane map entries for inactive tabs so stale entries
        // don't interfere with spatial navigation
        let mut path = self.layout_path.clone();
        let base_len = path.len();
        for i in 0..num_children {
            if i != active_tab {
                path.truncate(base_len);
                path.push(i);
                crate::layout::navigation::deregister_pane_bounds(
                    self.window_id,
                    &self.project_id,
                    &path,
                );
            }
        }

        let container_bounds_ref = self.container_bounds_ref.clone();

        v_flex()
            .size_full()
            .relative()
            .child(
                canvas(
                    {
                        let container_bounds_ref = container_bounds_ref.clone();
                        move |bounds, _window, _cx| {
                            *container_bounds_ref.borrow_mut() = bounds;
                        }
                    },
                    |_bounds, _prepaint, _window, _cx| {},
                )
                .absolute()
                .size_full(),
            )
            .child(self.render_tab_bar(children, active_tab, false, cx))
            .child(div().flex_1().child({
                let mut child_path = self.layout_path.clone();
                child_path.push(active_tab);

                let container = self
                    .child_containers
                    .entry(child_path.clone())
                    .or_insert_with(|| {
                        cx.new(|cx| {
                            LayoutContainer::new(
                                self.workspace.clone(),
                                self.focus_manager.clone(),
                                self.request_broker.clone(),
                                self.window_id,
                                self.project_id.clone(),
                                self.project_path.clone(),
                                child_path.clone(),
                                self.backend.clone(),
                                self.terminals.clone(),
                                self.active_drag.clone(),
                                self.pane_move.clone(),
                                self.action_dispatcher.clone(),
                                self.new_tip_card,
                                cx,
                            )
                        })
                    })
                    .clone();

                AnyView::from(container).cached(StyleRefinement::default().size_full())
            }))
    }

    pub(super) fn render_standalone_tab_bar(
        &mut self,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> HeaderActionBar {
        let node = {
            let ws = self.workspace.read(cx);
            self.get_layout(ws).cloned()
        };

        let children: &[LayoutNode] = match node {
            Some(ref n @ LayoutNode::Terminal { .. }) => std::slice::from_ref(n),
            _ => &[],
        };

        self.render_tab_bar(children, 0, true, cx)
    }

    fn render_tab_bar(
        &mut self,
        children: &[LayoutNode],
        active_tab: usize,
        standalone: bool,
        cx: &mut Context<Self>,
    ) -> HeaderActionBar {
        let t = theme(cx);
        let workspace = self.workspace.clone();
        let project_id = self.project_id.clone();
        let layout_path = self.layout_path.clone();
        let num_children = children.len();

        let drop_animation = self.drop_animation;

        let terminals = self.terminals.clone();
        let workspace_reader = self.workspace.read(cx);
        let project = workspace_reader.project(&self.project_id);
        let project_for_names = project.cloned();
        // What each tab's agent is doing, as the daemon decided it. A tab
        // running an agent shows that instead of the idle loop's guess.
        let agent_activity = workspace_reader
            .remote_snapshot(&self.project_id)
            .map(|s| s.agent_activity.clone())
            .unwrap_or_default();

        let is_pane_focused = self
            .focus_manager
            .read(cx)
            .focused_terminal_state()
            .is_some_and(|f| {
                f.project_id == self.project_id && f.layout_path.starts_with(&self.layout_path)
            });

        let mut active_pane_id = None;
        let mut active_is_start_page = false;
        let tab_elements: Vec<_> = children.iter().enumerate().map(|(i, child)| {
            let is_active = i == active_tab;
            let workspace = workspace.clone();
            let project_id = project_id.clone();
            let project_id_for_drag = project_id.clone();
            let project_id_for_drop = project_id.clone();
            let layout_path = layout_path.clone();
            let layout_path_for_drag = layout_path.clone();
            let layout_path_for_drop = layout_path.clone();

            let (terminal_id, start_page) = match child {
                LayoutNode::Terminal { terminal_id, start_page, .. } => (terminal_id.clone(), start_page.as_ref()),
                _ => (None, None),
            };
            let pane_id = terminal_id.clone().or_else(|| start_page.map(|page| page.id.clone()));

            let (is_waiting, idle_label, progress, agent_status, has_bell) =
                terminal_id.as_ref().map_or((false, None, None, None, false), |tid| {
                    let guard = terminals.lock();
                    guard.get(tid).map_or((false, None, None, None, false), |t| {
                        let progress = t.progress();
                        let agent_status = t.agent_status();
                        // An inactive tab hides its pane, so the tab stands in for the
                        // pane's attention border and reports the same two signals.
                        let bell = t.has_bell() || t.has_notification();
                        let waiting = match agent_activity.get(tid) {
                            Some(activity) => activity.is_idle(),
                            None => t.is_waiting_for_input(),
                        };
                        if waiting {
                            (true, Some(t.idle_duration_display()), progress, agent_status, bell)
                        } else {
                            (false, None, progress, agent_status, bell)
                        }
                    })
                });

            // Agent lifecycle (if the pane is running an agent that reports via
            // OSC 9001) takes precedence over the generic idle/hook coloring,
            // and its free-form text shows in the tab tooltip.
            let agent_tooltip: Option<String> = agent_status.as_ref().map(|a| {
                let life = a.lifecycle.label();
                // The text is agent-supplied and only byte-bounded, so flatten
                // and clip it — the tooltip is the one surface with no ellipsis.
                match a
                    .custom
                    .as_deref()
                    .map(okena_core::agent_status::display_snippet)
                    .filter(|c| !c.is_empty())
                {
                    Some(c) => format!("{life} · {c}"),
                    None => format!("agent {life}"),
                }
            });

            let is_hook = terminal_id.as_ref().is_some_and(|tid| {
                project_for_names.as_ref().is_some_and(|p| p.hook_terminals.contains_key(tid))
            });

            // An agent session's agent pane says so, and which agent; the
            // session's other panes are ordinary terminals.
            let agent_badge = child.is_agent().then(|| {
                match project_for_names.as_ref().and_then(|p| p.agent_pane_agent()) {
                    Some(agent) => format!("Agent · {}", okena_core::agents::display_name(&agent)),
                    None => "Agent".to_string(),
                }
            });
            let agent_stopped = child.is_agent() && terminal_id.is_none();

            let tab_label = if start_page.is_some() {
                "Start Page".to_owned()
            } else if agent_stopped {
                "stopped".to_string()
            } else if let Some(ref tid) = terminal_id {
                if let Some(ref p) = project_for_names {
                    let osc_title = terminals.lock().get(tid).and_then(|t| t.title());
                    p.terminal_display_name(tid, osc_title)
                } else {
                    format!("Tab {}", i + 1)
                }
            } else {
                format!("Tab {}", i + 1)
            };

            let has_drop_animation = drop_animation.map(|(idx, _)| idx == i).unwrap_or(false);
            let animation_progress = drop_animation
                .filter(|(idx, _)| *idx == i)
                .map(|(_, p)| p)
                .unwrap_or(0.0);

            if is_active {
                active_pane_id = pane_id.clone();
                active_is_start_page = start_page.is_some();
            }

            div()
                .id(ElementId::Name(format!("tab-{}-{:?}", i, layout_path).into()))
                .debug_selector(|| format!("hover-source-{i}"))
                .cursor_pointer()
                .when_some(agent_tooltip.clone(), |d, text| {
                    d.tooltip(move |window, cx| Tooltip::new(text.clone()).build(window, cx))
                })
                .relative()
                .flex_shrink_0()
                .max_w(relative(1.0))
                .overflow_hidden()
                .px(px(8.0))
                .pt(px(4.0))
                .pb(px(4.0))
                .border_r_1()
                .border_color(rgb(t.border))
                .text_size(ui_text_md(cx))
                .items_center()
                .when(is_active && is_pane_focused, |d| {
                    d.bg(rgb(t.term_background))
                        .text_color(rgb(t.text_primary))
                })
                .when(is_active && !is_pane_focused, |d| {
                    d.bg(rgb(t.term_background_unfocused))
                        .text_color(rgb(t.text_primary))
                })
                .when(!is_active && is_pane_focused, |d| {
                    d.bg(rgb(t.term_background_unfocused))
                        .text_color(rgb(t.text_secondary))
                        .hover(|s| s.bg(rgb(t.bg_hover)))
                })
                .when(!is_active && !is_pane_focused, |d| {
                    d.bg(rgb(t.bg_header))
                        .text_color(rgb(t.text_secondary))
                        .hover(|s| s.bg(rgb(t.bg_hover)))
                })
                .when(has_drop_animation, |d| {
                    let glow_alpha = animation_progress * 0.5;
                    d.bg(with_alpha(t.border_active, glow_alpha))
                        .border_1()
                        .border_color(with_alpha(t.border_active, animation_progress * 0.9))
                        .rounded(px(4.0))
                })
                .child({
                    let is_renaming_this = terminal_id.as_ref().is_some_and(|tid| {
                        is_renaming(&self.tab_rename_state, tid)
                    });
                    if let Some(input) = is_renaming_this.then(|| rename_input(&self.tab_rename_state)).flatten() {
                        div()
                            .id(format!("tab-rename-{}", i))
                            .key_context("TerminalRename")
                            .flex_1()
                            .min_w(px(80.0))
                            .bg(rgb(t.bg_secondary))
                            .border_1()
                            .border_color(rgb(t.border_active))
                            .rounded(px(4.0))
                            .child(SimpleInput::new(input).text_size(ui_text_md(cx)))
                            .on_mouse_down(MouseButton::Left, |_, _, cx| {
                                cx.stop_propagation();
                            })
                            .on_click(|_, _window, cx| {
                                cx.stop_propagation();
                            })
                            .on_action(cx.listener(|this, _: &Cancel, _window, cx| {
                                this.cancel_tab_rename(cx);
                            }))
                            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                                cx.stop_propagation();
                                if event.keystroke.key.as_str() == "enter" {
                                    this.finish_tab_rename(cx);
                                }
                            }))
                            .into_any_element()
                    } else {
                        let (icon_path, icon_color) = crate::layout::layout_container::terminal_status_icon(
                            has_bell,
                            agent_status.as_ref(),
                            is_hook,
                            is_waiting,
                            is_active,
                            &t,
                        );
                        let icon_color = rgb(icon_color);
                        h_flex()
                            .min_w_0()
                            .gap(px(6.0))
                            .overflow_hidden()
                            .child(svg().path(icon_path).size(px(12.0)).flex_shrink_0().text_color(icon_color))
                            .children(agent_badge.as_ref().map(|badge| {
                                div()
                                    .flex_shrink_0()
                                    .px(px(4.0))
                                    .rounded(px(3.0))
                                    .text_size(ui_text_sm(cx))
                                    .bg(with_alpha(t.border_active, 0.15))
                                    .text_color(rgb(t.border_active))
                                    .child(badge.clone())
                            }))
                            // `min_w_0` lets the title shrink below its text width, so
                            // a long title ends in "…" instead of being cut by the tab.
                            .child(
                                adaptive_label_container(ui_text_md(cx))
                                    // The hovered title's tooltip wins over the tab's,
                                    // so it carries the agent status along with it.
                                    .child(truncated_text(
                                        "tab-title",
                                        tab_label.clone(),
                                        agent_tooltip.map(SharedString::from),
                                    )),
                            )
                            .children(idle_label.as_ref().map(|d| {
                                div().flex_shrink_0().text_size(ui_text_sm(cx)).text_color(rgb(t.border_idle)).child(d.clone())
                            }))
                            // Determinate OSC 9;4 progress also shows a percentage in
                            // the label, so it reads even when the bar is a thin sliver.
                            // Indeterminate progress has no meaningful value, so it's
                            // bar-only.
                            .children(
                                progress
                                    .and_then(|p| match p.state {
                                        TerminalProgressState::Indeterminate => None,
                                        _ => Some(p.value.min(100)),
                                    })
                                    .map(|pct| {
                                        div()
                                            .flex_shrink_0()
                                            .text_size(ui_text_sm(cx))
                                            .text_color(rgb(t.text_muted))
                                            .child(format!("{pct}%"))
                                    }),
                            )
                            .into_any_element()
                    }
                })
                .children(progress.map(|p| {
                    // Color the bar by reported progress state.
                    let fill_color = match p.state {
                        TerminalProgressState::Normal => t.border_active,
                        TerminalProgressState::Error => t.error,
                        TerminalProgressState::Paused => t.warning,
                        TerminalProgressState::Indeterminate => t.border_active,
                    };
                    // Determinate states fill `value`%; an indeterminate "busy"
                    // bar is rendered full width at a reduced alpha (no animation).
                    let (fill_fraction, fill_alpha) = match p.state {
                        TerminalProgressState::Indeterminate => (1.0_f32, 0.5_f32),
                        _ => (p.value.min(100) as f32 / 100.0, 1.0_f32),
                    };
                    // Absolutely-positioned track pinned to the bottom edge,
                    // overlaying the tab's bottom border.
                    div()
                        .absolute()
                        .bottom_0()
                        .left_0()
                        .right_0()
                        .h(px(3.0))
                        .bg(with_alpha(t.border_active, 0.15))
                        .child(
                            div()
                                .h_full()
                                .w(relative(fill_fraction))
                                .bg(with_alpha(fill_color, fill_alpha)),
                        )
                }))
                .on_mouse_down(MouseButton::Right, {
                    let project_id = project_id.clone();
                    let layout_path = layout_path.clone();
                    cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                        this.request_broker.update(cx, |broker, cx| {
                            broker.push_overlay_request(
                                okena_workspace::requests::OverlayRequest::Project(okena_workspace::requests::ProjectOverlay {
                                    project_id: project_id.clone(),
                                    kind: okena_workspace::requests::ProjectOverlayKind::TabContextMenu {
                                        tab_index: i,
                                        num_tabs: num_children,
                                        layout_path: layout_path.clone(),
                                        position: event.position,
                                    },
                                }),
                                cx,
                            );
                        });
                        cx.stop_propagation();
                    })
                })
                .on_mouse_down(MouseButton::Middle, {
                    let project_id = project_id.clone();
                    let terminal_id = pane_id.clone();
                    let action_dispatcher = self.action_dispatcher.clone();
                    cx.listener(move |_this, _event: &MouseDownEvent, _window, cx| {
                        if let Some(ref tid) = terminal_id
                            && let Some(ref dispatcher) = action_dispatcher {
                                dispatcher.dispatch(okena_core::api::ActionRequest::CloseTerminal {
                                    project_id: project_id.clone(),
                                    terminal_id: tid.clone(),
                                }, cx);
                            }
                        cx.stop_propagation();
                    })
                })
                .when_some(pane_id.clone(), |el, tid| {
                    let terminal_path = if standalone {
                        layout_path_for_drag.clone()
                    } else {
                        let mut p = layout_path_for_drag.clone();
                        p.push(i);
                        p
                    };
                    el.on_drag(
                        PaneDrag {
                            project_id: project_id_for_drag.clone(),
                            layout_path: terminal_path,
                            terminal_id: tid,
                            terminal_name: tab_label.clone(),
                        },
                        move |drag, _position, _window, cx| {
                            cx.new(|_| PaneDragView::new(drag.terminal_name.clone()))
                        },
                    )
                })
                .when(!standalone, |el| {
                    el.drag_over::<PaneDrag>({
                        let active_drag = self.active_drag.clone();
                        move |style, _, _, _| {
                            if active_drag.borrow().is_some() {
                                return style;
                            }
                            style
                                .border_l(px(3.0))
                                .border_color(rgb(t.border_active))
                                .bg(with_alpha(t.border_active, 0.15))
                        }
                    })
                    .on_drop(cx.listener({
                        let active_drag = self.active_drag.clone();
                        let dispatcher_for_drop = self.action_dispatcher.clone();
                        move |this, drag: &PaneDrag, _window, cx| {
                            if active_drag.borrow().is_some() {
                                return;
                            }

                            let drag_parent = &drag.layout_path[..drag.layout_path.len().saturating_sub(1)];
                            let drag_tab_index = drag.layout_path.last().copied();

                            if drag.project_id == project_id_for_drop
                                && drag_parent == layout_path_for_drop.as_slice()
                            {
                                if let Some(from_index) = drag_tab_index
                                    && from_index != i {
                                        let target_index = if from_index < i { i - 1 } else { i };
                                        if let Some(ref dispatcher) = dispatcher_for_drop {
                                            dispatcher.dispatch(okena_core::api::ActionRequest::MoveTab {
                                                project_id: project_id_for_drop.clone(),
                                                path: layout_path_for_drop.clone(),
                                                from_index,
                                                to_index: i,
                                            }, cx);
                                        }
                                        this.start_drop_animation(target_index, cx);
                                    }
                            } else if let Some(ref dispatcher) = dispatcher_for_drop {
                                dispatcher.dispatch(okena_core::api::ActionRequest::MoveTerminalToTabGroup {
                                    project_id: drag.project_id.clone(),
                                    terminal_id: drag.terminal_id.clone(),
                                    target_path: layout_path_for_drop.clone(),
                                    position: Some(i),
                                    target_project_id: Some(project_id_for_drop.clone()),
                                }, cx);
                            }
                        }
                    }))
                })
                .on_click({
                    let workspace = workspace.clone();
                    let project_id = project_id.clone();
                    let layout_path = layout_path.clone();
                    let terminal_id = terminal_id.clone();
                    let tab_label = tab_label.clone();
                    let dispatcher_for_click = self.action_dispatcher.clone();
                    cx.listener(move |this, _, window, cx| {
                        let is_double_click = this.tab_click_detector.check(i);

                        if this.tab_rename_state.is_some() && !is_double_click {
                            let is_renaming_this = terminal_id.as_ref().is_some_and(|tid| {
                                is_renaming(&this.tab_rename_state, tid)
                            });
                            if !is_renaming_this {
                                this.cancel_tab_rename(cx);
                            }
                        }

                        if !standalone
                            && let Some(ref dispatcher) = dispatcher_for_click {
                                dispatcher.dispatch(okena_core::api::ActionRequest::SetActiveTab {
                                    project_id: project_id.clone(),
                                    path: layout_path.clone(),
                                    index: i,
                                }, cx);
                            }

                        if pane_id.is_some() {
                            let terminal_path = if standalone {
                                layout_path.clone()
                            } else {
                                let mut p = layout_path.clone();
                                p.push(i);
                                p
                            };
                            let workspace_clone = workspace.clone();
                            let pid = project_id.clone();
                            this.focus_manager.update(cx, |fm, cx| {
                                workspace_clone.update(cx, |ws, cx| {
                                    ws.set_focused_terminal(fm, pid, terminal_path, cx);
                                });
                                cx.notify();
                            });
                        }

                        if is_double_click
                            && let Some(ref tid) = terminal_id {
                                this.start_tab_rename(tid.clone(), tab_label.clone(), window, cx);
                            }
                    })
                })
        }).collect();

        let project_id_for_new = self.project_id.clone();
        let layout_path_for_new = self.layout_path.clone();
        let dispatcher_for_new = self.action_dispatcher.clone();

        let mut end_drop_zone = div()
            .id(ElementId::Name(
                format!("tab-end-drop-{:?}", self.layout_path).into(),
            ))
            .flex_1()
            .flex_shrink_0()
            .h_full()
            .min_w(px(20.0))
            .on_click(cx.listener(move |this, _, _window, cx| {
                if this.empty_area_click_detector.check(())
                    && let Some(ref dispatcher) = dispatcher_for_new
                {
                    dispatcher.add_tab(&project_id_for_new, &layout_path_for_new, !standalone, cx);
                }
            }));

        if !standalone {
            let active_drag_for_end_hover = self.active_drag.clone();
            let active_drag_for_end_drop = self.active_drag.clone();
            let project_id_for_end = self.project_id.clone();
            let layout_path_for_end = self.layout_path.clone();
            let dispatcher_for_end = self.action_dispatcher.clone();

            end_drop_zone = end_drop_zone
                .drag_over::<PaneDrag>(move |style, _, _, _| {
                    if active_drag_for_end_hover.borrow().is_some() {
                        return style;
                    }
                    style
                        .border_l(px(3.0))
                        .border_color(rgb(t.border_active))
                        .bg(with_alpha(t.border_active, 0.1))
                })
                .on_drop(cx.listener(move |this, drag: &PaneDrag, _window, cx| {
                    if active_drag_for_end_drop.borrow().is_some() {
                        return;
                    }

                    let drag_parent = &drag.layout_path[..drag.layout_path.len().saturating_sub(1)];
                    let drag_tab_index = drag.layout_path.last().copied();

                    if drag.project_id == project_id_for_end
                        && drag_parent == layout_path_for_end.as_slice()
                    {
                        if let Some(from_index) = drag_tab_index {
                            let target_index = num_children;
                            if from_index != target_index - 1 {
                                if let Some(ref dispatcher) = dispatcher_for_end {
                                    dispatcher.dispatch(
                                        okena_core::api::ActionRequest::MoveTab {
                                            project_id: project_id_for_end.clone(),
                                            path: layout_path_for_end.clone(),
                                            from_index,
                                            to_index: target_index,
                                        },
                                        cx,
                                    );
                                }
                                this.start_drop_animation(num_children - 1, cx);
                            }
                        }
                    } else if let Some(ref dispatcher) = dispatcher_for_end {
                        dispatcher.dispatch(
                            okena_core::api::ActionRequest::MoveTerminalToTabGroup {
                                project_id: drag.project_id.clone(),
                                terminal_id: drag.terminal_id.clone(),
                                target_path: layout_path_for_end.clone(),
                                position: None,
                                target_project_id: Some(project_id_for_end.clone()),
                            },
                            cx,
                        );
                    }
                }));
        }

        if self.last_scrolled_to_tab != Some(active_tab) {
            self.tab_scroll_handle.scroll_to_item(active_tab);
            self.last_scrolled_to_tab = Some(active_tab);
        }

        let header = div()
            .id("tab-bar-row")
            .group("tab-bar-row")
            .h(px(28.0))
            .px(px(0.0))
            .flex()
            .items_center()
            .gap(px(0.0))
            .child(
                div()
                    .id(ElementId::Name(
                        format!("tab-scroll-{:?}", self.layout_path).into(),
                    ))
                    .debug_selector(|| "hover-tab-scroll".into())
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .items_center()
                    .overflow_x_scroll()
                    .track_scroll(&self.tab_scroll_handle)
                    .children(tab_elements)
                    .child(end_drop_zone),
            );
        let (mut extra, always) = render_action_buttons(
            TabActionContext {
                project_id: self.project_id.clone(),
                layout_path: self.layout_path.clone(),
                active_tab,
                standalone,
                action_dispatcher: self.action_dispatcher.clone(),
            },
            active_pane_id,
            self.request_broker.clone(),
            !active_is_start_page && self.backend.supports_buffer_capture(),
            self.focus_manager.clone(),
            self.workspace.clone(),
            cx,
        );
        // The first three are split vertical, split horizontal and add tab;
        // here they open the session strip instead (see `render_new_pane_button`).
        let new_pane_buttons = [
            (HeaderAction::SplitVertical, NewTerminalTarget::Split(SplitDirection::Vertical)),
            (HeaderAction::SplitHorizontal, NewTerminalTarget::Split(SplitDirection::Horizontal)),
            (HeaderAction::AddTab, NewTerminalTarget::Tab { in_group: !standalone }),
        ];
        for (slot, (action, target)) in new_pane_buttons.into_iter().enumerate() {
            if slot < extra.len() {
                extra[slot] = self.render_new_pane_button(action, target, cx);
            }
        }
        let always = always.children(self.render_new_terminal_menu(cx));
        if !active_is_start_page && terminal_view_settings(cx).show_shell_selector {
            extra.insert(
                0,
                self.render_shell_indicator(active_tab, cx)
                    .into_any_element(),
            );
        }
        let measured_tabs = self.tab_scroll_handle.clone();
        HeaderActionBar::new("tab-header-actions", header, extra, always, move || {
            (0..num_children)
                .filter_map(|i| measured_tabs.bounds_for_item(i))
                .map(|b| b.size.width)
                .sum::<Pixels>()
                + px(20.0)
        })
        .background(rgb(if is_pane_focused {
            t.term_background_unfocused
        } else {
            t.bg_header
        }))
    }
}
