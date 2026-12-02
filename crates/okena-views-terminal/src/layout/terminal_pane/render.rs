//! Render implementation for TerminalPane.

use crate::ActionDispatch;
use crate::actions::{
    AddTab, AnnotateSelection, CloseSearch, CloseTerminal, Copy, DetachTerminal,
    ExportTerminalBuffer, FocusDown, FocusLeft, FocusNextTerminal, FocusPrevTerminal, FocusRight,
    FocusUp, FullscreenNextTerminal, FullscreenPrevTerminal, JumpToNextFailedCommand,
    JumpToNextPrompt, JumpToPreviousFailedCommand, JumpToPreviousPrompt, MinimizeTerminal, Paste,
    ResetZoom, ScrollDown, ScrollUp, Search, SearchNext, SearchPrev, SendBacktab, SendEscape,
    SendTab, SplitHorizontal, SplitVertical, ToggleFullscreen, ToggleUnread, ZoomIn, ZoomOut,
};
use crate::layout::navigation::NavigationDirection;
use crate::terminal_view_settings;
use gpui::prelude::FluentBuilder;
use gpui::*;
use okena_files::theme::theme;
use okena_workspace::state::SplitDirection;

use super::TerminalPane;

impl<D: ActionDispatch + Send + Sync> Render for TerminalPane<D> {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);

        // Refresh search results if terminal content changed (scroll, new output)
        self.search_bar
            .update(cx, |bar, cx| bar.refresh_if_needed(cx));
        if self.minimized || self.detached {
            self.deregister_resize_viewer(cx);
        }

        let focus_handle = self.focus_handle.clone();
        let id_suffix = self.id_suffix();

        let is_modal = {
            let fm = self.focus_manager.read(cx);
            let is_modal = fm.is_modal();
            let search_active = self.search_bar.read(cx).is_active();

            if !search_active && !is_modal {
                if let Some(focused) = fm.focused_terminal_state()
                    && focused.project_id == self.project_id
                    && focused.layout_path == self.layout_path
                    && !focus_handle.is_focused(window)
                {
                    self.pending_focus = true;
                }

                if let Some(ref tid) = self.terminal_id
                    && fm.is_terminal_fullscreened(&self.project_id, tid)
                    && !focus_handle.is_focused(window)
                {
                    self.pending_focus = true;
                }
            }
            is_modal
        };

        let search_active = self.search_bar.read(cx).is_active();
        if self.pending_focus && self.terminal.is_some() && !search_active && !is_modal {
            self.pending_focus = false;
            window.focus(&self.focus_handle, cx);
        }

        let is_focused = window.is_window_active() && focus_handle.is_focused(window);

        let view_settings = terminal_view_settings(cx);
        let overlay_name = self
            .terminal
            .as_ref()
            .filter(|_| view_settings.show_name_when_inactive && !is_focused && !search_active)
            .and_then(|terminal| {
                self.workspace
                    .read(cx)
                    .project(&self.project_id)
                    .map(|project| {
                        project.terminal_display_name(&terminal.terminal_id, terminal.title())
                    })
            });

        let has_bell = self.terminal.as_ref().is_some_and(|t| t.has_bell());
        // A hand-set "unread" mark holds the bell against this clear, or
        // marking the focused pane would be undone on the very next frame.
        if is_focused
            && has_bell
            && let Some(ref terminal) = self.terminal
            && !terminal.is_manually_unread()
        {
            terminal.clear_bell();
        }

        let has_notification = self.terminal.as_ref().is_some_and(|t| t.has_notification());
        if is_focused
            && has_notification
            && let Some(ref terminal) = self.terminal
        {
            terminal.clear_notification();
        }

        if is_focused
            && let Some(ref terminal) = self.terminal
            && terminal.is_waiting_for_input()
        {
            terminal.clear_waiting();
        }

        if self.was_focused
            && !is_focused
            && let Some(ref terminal) = self.terminal
        {
            terminal.mark_as_viewed();
            // Focus has left, so the mark no longer needs holding: the bell
            // stays lit and the next visit clears it like any other.
            terminal.release_manual_unread();
            // AppKit does not always unmark when focus moves mid-composition.
            terminal.clear_marked_text();
        }
        self.was_focused = is_focused;

        let show_focused_border = view_settings.show_focused_border;
        // A terminal running an agent is waiting when the daemon says so; a
        // plain shell when the idle loop does.
        let agent_activity = self.terminal_id.as_ref().and_then(|tid| {
            self.workspace
                .read(cx)
                .agent_activity(&self.project_id, tid)
        });
        let is_waiting = !is_focused
            && match agent_activity {
                Some(activity) => activity.is_idle(),
                None => self
                    .terminal
                    .as_ref()
                    .is_some_and(|t| t.is_waiting_for_input()),
            };
        // Deliberately no agent-lifecycle border: it sticks until the next
        // status (no activity clears it, unlike the bell), so it read as a
        // permanent alarm. The tab indicator and the sidebar AGENTS list carry
        // the lifecycle instead.
        let show_border =
            (is_focused && show_focused_border) || has_bell || has_notification || is_waiting;
        // OSC 9/777 notifications share the bell's attention color.
        let border_color = if is_focused && show_focused_border {
            rgb(t.border_focused)
        } else if has_bell || has_notification {
            rgb(t.border_bell)
        } else {
            rgb(t.border_idle)
        };

        let is_zoomed = self.is_zoomed(cx);
        let zoom_header = if is_zoomed {
            Some(self.render_zoom_header(cx))
        } else {
            None
        };

        div()
            .id(format!("terminal-pane-main-{}", id_suffix))
            .track_focus(&focus_handle)
            .key_context("TerminalPane")
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _event: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus_handle, cx);
                    let project_id = this.project_id.clone();
                    let layout_path = this.layout_path.clone();
                    let workspace = this.workspace.clone();
                    this.focus_manager.update(cx, |fm, cx| {
                        workspace.update(cx, |ws, cx| {
                            ws.set_focused_terminal(fm, project_id, layout_path, cx);
                        });
                        cx.notify();
                    });
                }),
            )
            .on_action(cx.listener(|this, _: &SplitVertical, _window, cx| {
                this.handle_split(SplitDirection::Vertical, cx);
            }))
            .on_action(cx.listener(|this, _: &SplitHorizontal, _window, cx| {
                this.handle_split(SplitDirection::Horizontal, cx);
            }))
            .on_action(cx.listener(|this, _: &AddTab, _window, cx| {
                this.handle_add_tab(cx);
            }))
            .on_action(cx.listener(|this, _: &CloseTerminal, _window, cx| {
                this.handle_close(cx);
            }))
            .on_action(cx.listener(|this, _: &MinimizeTerminal, _window, cx| {
                this.handle_minimize(cx);
            }))
            .on_action(cx.listener(|this, _: &ExportTerminalBuffer, _window, cx| {
                this.handle_export_buffer(cx);
            }))
            .on_action(cx.listener(|this, _: &DetachTerminal, _window, cx| {
                this.handle_detach(cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleUnread, _window, cx| {
                this.handle_toggle_unread(cx);
            }))
            .on_action(cx.listener(|this, _: &Copy, _window, cx| {
                this.handle_copy(cx);
            }))
            .on_action(cx.listener(|this, _: &AnnotateSelection, _window, cx| {
                this.handle_annotate_selection(cx);
            }))
            .on_action(cx.listener(|this, _: &Paste, _window, cx| {
                this.handle_paste(cx);
            }))
            .on_action(cx.listener(|this, _: &Search, window, cx| {
                if !this.search_bar.read(cx).is_active() {
                    this.start_search(window, cx);
                }
            }))
            .on_action(cx.listener(|this, _: &CloseSearch, _window, cx| {
                if this.search_bar.read(cx).is_active() {
                    this.close_search(cx);
                }
            }))
            .on_action(cx.listener(|this, _: &SearchNext, _window, cx| {
                this.next_match(cx);
            }))
            .on_action(cx.listener(|this, _: &SearchPrev, _window, cx| {
                this.prev_match(cx);
            }))
            .on_action(cx.listener(|this, _: &JumpToPreviousPrompt, _window, cx| {
                this.handle_jump_prev_prompt(cx);
            }))
            .on_action(cx.listener(|this, _: &JumpToNextPrompt, _window, cx| {
                this.handle_jump_next_prompt(cx);
            }))
            .on_action(
                cx.listener(|this, _: &JumpToPreviousFailedCommand, _window, cx| {
                    this.handle_jump_prev_failed(cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &JumpToNextFailedCommand, _window, cx| {
                    this.handle_jump_next_failed(cx);
                }),
            )
            .on_action(cx.listener(|this, _: &FocusLeft, window, cx| {
                this.handle_navigation(NavigationDirection::Left, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusRight, window, cx| {
                this.handle_navigation(NavigationDirection::Right, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusUp, window, cx| {
                this.handle_navigation(NavigationDirection::Up, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusDown, window, cx| {
                this.handle_navigation(NavigationDirection::Down, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusNextTerminal, window, cx| {
                this.handle_sequential_navigation(true, window, cx);
            }))
            .on_action(cx.listener(|this, _: &FocusPrevTerminal, window, cx| {
                this.handle_sequential_navigation(false, window, cx);
            }))
            .on_action(cx.listener(|this, _: &SendTab, _window, _cx| {
                if let Some(ref terminal) = this.terminal {
                    terminal.send_tab();
                }
            }))
            .on_action(cx.listener(|this, _: &SendBacktab, _window, _cx| {
                if let Some(ref terminal) = this.terminal {
                    terminal.send_backtab();
                }
            }))
            .on_action(cx.listener(|this, _: &SendEscape, _window, _cx| {
                if let Some(ref terminal) = this.terminal {
                    terminal.send_escape();
                }
            }))
            .on_action(cx.listener(|this, _: &ScrollUp, _window, cx| {
                this.content
                    .update(cx, |content, cx| content.scroll_by_page(true, cx));
            }))
            .on_action(cx.listener(|this, _: &ScrollDown, _window, cx| {
                this.content
                    .update(cx, |content, cx| content.scroll_by_page(false, cx));
            }))
            .on_action(cx.listener(|this, _: &ZoomIn, _window, cx| {
                let current = this
                    .workspace
                    .read(cx)
                    .get_terminal_zoom(&this.project_id, &this.layout_path);
                let new_zoom = (current + 0.1).clamp(0.5, 3.0);
                let project_id = this.project_id.clone();
                let layout_path = this.layout_path.clone();
                this.workspace.update(cx, |ws, cx| {
                    ws.set_terminal_zoom(&project_id, &layout_path, new_zoom, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &ZoomOut, _window, cx| {
                let current = this
                    .workspace
                    .read(cx)
                    .get_terminal_zoom(&this.project_id, &this.layout_path);
                let new_zoom = (current - 0.1).clamp(0.5, 3.0);
                let project_id = this.project_id.clone();
                let layout_path = this.layout_path.clone();
                this.workspace.update(cx, |ws, cx| {
                    ws.set_terminal_zoom(&project_id, &layout_path, new_zoom, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &ResetZoom, _window, cx| {
                let project_id = this.project_id.clone();
                let layout_path = this.layout_path.clone();
                this.workspace.update(cx, |ws, cx| {
                    ws.set_terminal_zoom(&project_id, &layout_path, 1.0, cx);
                });
            }))
            .on_action(cx.listener(|this, _: &ToggleFullscreen, _window, cx| {
                let is_fullscreen = this.focus_manager.read(cx).has_fullscreen();
                if is_fullscreen {
                    if let Some(ref dispatcher) = this.action_dispatcher {
                        dispatcher.dispatch(
                            crate::layout::header_actions::exit_zoom_request(&this.project_id),
                            cx,
                        );
                    }
                } else {
                    this.handle_fullscreen(cx);
                }
            }))
            .on_action(
                cx.listener(|this, _: &FullscreenNextTerminal, _window, cx| {
                    this.navigate_zoom(true, cx);
                }),
            )
            .on_action(
                cx.listener(|this, _: &FullscreenPrevTerminal, _window, cx| {
                    this.navigate_zoom(false, cx);
                }),
            )
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                this.handle_key(event, cx);
            }))
            .on_click(cx.listener(|this, _, window, cx| {
                window.focus(&this.focus_handle, cx);
                let project_id = this.project_id.clone();
                let layout_path = this.layout_path.clone();
                let workspace = this.workspace.clone();
                this.focus_manager.update(cx, |fm, cx| {
                    workspace.update(cx, |ws, cx| {
                        ws.set_focused_terminal(fm, project_id, layout_path, cx);
                    });
                    cx.notify();
                });
            }))
            .on_drop(cx.listener(|this, paths: &ExternalPaths, _window, cx| {
                this.handle_file_drop(paths, cx);
            }))
            .flex()
            .flex_col()
            .size_full()
            .min_h_0()
            .min_w_0()
            .bg(rgb(t.bg_primary))
            .group("terminal-pane")
            .relative()
            .children(zoom_header)
            .when(!self.minimized && !self.detached, |el| {
                el.child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .min_w_0()
                        .overflow_hidden()
                        .relative()
                        .child(
                            AnyView::from(self.content.clone())
                                .cached(StyleRefinement::default().size_full()),
                        )
                        .when_some(overlay_name, |content, name| {
                            content.child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .flex()
                                    .items_start()
                                    .justify_center()
                                    .overflow_hidden()
                                    .px(px(24.0))
                                    .pt(px(20.0))
                                    .text_size(px(48.0))
                                    .font_weight(FontWeight::BOLD)
                                    .text_color(rgba((t.text_primary << 8) | 0xD9))
                                    .child(
                                        div()
                                            .max_w_full()
                                            .px(px(20.0))
                                            .py(px(8.0))
                                            .rounded(px(8.0))
                                            .border_1()
                                            .border_color(rgba((t.text_primary << 8) | 0x33))
                                            .bg(rgba((t.term_background << 8) | 0xE0))
                                            .shadow_xl()
                                            .truncate()
                                            .child(name),
                                    ),
                            )
                        })
                        .when(show_border, |el| {
                            el.child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .border_1()
                                    .border_color(border_color),
                            )
                        }),
                )
            })
            .when(search_active, |el: Stateful<Div>| {
                el.child(self.search_bar.clone())
            })
    }
}
