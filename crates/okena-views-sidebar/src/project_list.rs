//! Project and terminal list rendering for the sidebar

use gpui::prelude::*;
use gpui::*;
use okena_core::api::ActionRequest;
use okena_core::types::WorktreeMarker;
use okena_ui::color_dot::color_dot;
use okena_ui::icon_button::icon_button;
use okena_ui::rename_state::is_renaming;
use okena_ui::theme::theme;
use okena_ui::tokens::ui_text_sm;
use okena_views_terminal::actions::{MinimizeTerminal, ToggleFullscreen};

use crate::drag::{FolderDrag, ProjectDrag, ProjectDragView, WorktreeDrag, WorktreeDragView};
use crate::item_widgets::*;
use crate::sidebar::status_groups::FamilyDropSpot;
use crate::sidebar::{Sidebar, SidebarProjectInfo};
use std::collections::HashMap;

/// Drag/drop configuration for group header rendering.
/// Determines how project drag and folder drag are handled.
pub enum GroupHeaderDragConfig {
    /// Top-level group header: reorder projects/folders by index.
    TopLevel { index: usize },
    /// Group header inside a folder: move projects into folder at position.
    InFolder { folder_id: String },
}

/// Determines how a project row renders its color dot, badges, and visibility toggle.
pub enum ProjectRowStyle {
    /// Standard project: clickable color dot, worktree badge, rename support.
    Project,
    /// Worktree item: plain hollow dot, optional busy state, rename support.
    Worktree {
        is_orphan: bool,
        is_busy: bool,
        busy_label: String,
        marker: WorktreeMarker,
        /// A terminal in this worktree has an unseen bell or notification and
        /// the `sidebar.worktree_attention` setting is on.
        has_attention: bool,
    },
    /// Child under a group header: plain solid dot, no rename.
    GroupChild,
}

impl Sidebar {
    /// Sidebar rows address explicit terminals; keyboard commands address focus.
    fn is_shortcut_terminal(
        &self,
        project_id: &str,
        terminal_id: &str,
        window: &Window,
        cx: &App,
    ) -> bool {
        if !window
            .context_stack()
            .iter()
            .any(|context| context.contains("TerminalPane"))
        {
            return false;
        }
        let fm = self.focus_manager.read(cx);
        let Some(focused) = fm.focused_terminal_state() else {
            return false;
        };
        focused.project_id == project_id
            && self
                .workspace
                .read(cx)
                .project(project_id)
                .and_then(|project| project.layout.as_ref())
                .and_then(|layout| layout.get_at_path(&focused.layout_path))
                .is_some_and(|node| node.pane_id() == Some(terminal_id))
    }

    /// Appends standard project row content (expand arrow, color dot, name, badges, visibility)
    /// to a pre-configured container div. Each caller sets up its own container with drag/drop.
    pub fn append_project_row_content(
        &self,
        row: Stateful<Div>,
        project: &SidebarProjectInfo,
        id_prefix: &str,
        group_name: &'static str,
        style: &ProjectRowStyle,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        let t = theme(cx);
        let is_expanded = self.is_project_expanded(&project.id, cx);
        let project_id = project.id.clone();
        let project_name = project.name.clone();
        let is_renaming_now = is_renaming(&self.project_rename, &project.id);
        let is_busy = matches!(style, ProjectRowStyle::Worktree { is_busy: true, .. });
        let is_worktree_style = matches!(style, ProjectRowStyle::Worktree { .. });
        let has_attention = matches!(
            style,
            ProjectRowStyle::Worktree {
                has_attention: true,
                ..
            }
        );
        let supports_rename = !matches!(style, ProjectRowStyle::GroupChild);

        let has_expandable = match style {
            ProjectRowStyle::Project => {
                project.has_layout || project.worktree_count > 0 || !project.services.is_empty()
            }
            _ => project.has_layout || !project.services.is_empty(),
        };

        let idle_count = if !is_expanded {
            self.count_waiting_terminals(&project.terminal_ids)
        } else {
            0
        };

        // Hide the terminal count badge when expanded (terminals are visible), busy, or shown in overview
        let hide_terminal_badge = is_expanded || is_busy || project.show_in_overview;

        let (vis_tooltip_show, vis_tooltip_hide): (&'static str, &'static str) =
            if is_worktree_style {
                ("Show Worktree", "Hide Worktree")
            } else {
                ("Show Project", "Hide Project")
            };

        row
            // 1. Expand arrow
            .child(if has_expandable {
                sidebar_expand_arrow(
                    ElementId::Name(format!("expand-{}-{}", id_prefix, project.id).into()),
                    is_expanded,
                    &t,
                )
                .on_click(cx.listener({
                    let project_id = project_id.clone();
                    move |this, _, _window, cx| {
                        this.toggle_expanded(&project_id, cx);
                        cx.notify();
                        cx.stop_propagation();
                    }
                }))
                .into_any_element()
            } else {
                sidebar_expand_spacer().into_any_element()
            })
            // 2. Color dot
            .child(match style {
                ProjectRowStyle::Project => {
                    let folder_color = t.get_folder_color(project.folder_color);
                    let pid = project.id.clone();
                    sidebar_color_indicator(
                        ElementId::Name(format!("{}-icon-{}", id_prefix, project.id).into()),
                        color_dot(folder_color, project.is_worktree),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                            this.show_color_picker(pid.clone(), event.position, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .into_any_element()
                }
                ProjectRowStyle::Worktree {
                    is_orphan, marker, ..
                } => {
                    let base_color = match marker {
                        WorktreeMarker::Status => okena_ui::board::status_color(
                            project.connection_id.as_deref(),
                            project.status.as_deref(),
                            cx,
                        )
                        .unwrap_or(project.folder_color),
                        _ => project.folder_color,
                    };
                    let folder_color = t.get_folder_color(base_color);
                    let dot_color = if *is_orphan { t.warning } else { folder_color };
                    let pid = project.id.clone();
                    sidebar_color_indicator(
                        ElementId::Name(format!("{}-icon-{}", id_prefix, project.id).into()),
                        color_dot(dot_color, true),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                            this.show_color_picker(pid.clone(), event.position, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .into_any_element()
                }
                ProjectRowStyle::GroupChild => {
                    let folder_color = t.get_folder_color(project.folder_color);
                    let pid = project.id.clone();
                    sidebar_color_indicator(
                        ElementId::Name(format!("{}-icon-{}", id_prefix, project.id).into()),
                        color_dot(folder_color, false),
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                            this.show_color_picker(pid.clone(), event.position, cx);
                            cx.stop_propagation();
                        }),
                    )
                    .into_any_element()
                }
            })
            // 3. Name / rename / name+badge
            .child(if is_renaming_now {
                sidebar_rename_input(
                    ElementId::Name(format!("{}-rename-input", id_prefix).into()),
                    &self.project_rename,
                    &t,
                    cx,
                )
                .map(|el| el.into_any_element())
                .unwrap_or_else(|| div().flex_1().into_any_element())
            } else {
                let name_label = sidebar_name_label(
                    ElementId::Name(format!("{}-name-{}", id_prefix, project.id).into()),
                    project_name.clone(),
                    &t,
                    cx,
                )
                .on_click(cx.listener({
                    let project_id = project_id.clone();
                    let project_name = project_name.clone();
                    move |this, _event: &ClickEvent, window, cx| {
                        if supports_rename && this.check_project_double_click(&project_id) {
                            this.start_project_rename(
                                project_id.clone(),
                                project_name.clone(),
                                window,
                                cx,
                            );
                        } else {
                            this.cursor_index = None;
                            let workspace = this.workspace.clone();
                            this.focus_manager.update(cx, |fm, cx| {
                                workspace.update(cx, |ws, cx| {
                                    ws.set_focused_project_individual(
                                        fm,
                                        Some(project_id.clone()),
                                        cx,
                                    );
                                });
                                cx.notify();
                            });
                        }
                        cx.stop_propagation();
                    }
                }));
                sidebar_name_or_badge(
                    name_label,
                    &project_name,
                    hide_terminal_badge,
                    project.terminal_ids.len(),
                    &t,
                    cx,
                )
            })
            // 3b. Pin marker
            .when(project.pinned, |d| {
                d.child(
                    svg()
                        .path("icons/bookmark.svg")
                        .size(px(11.0))
                        .text_color(rgb(t.text_secondary)),
                )
            })
            // 4. Idle dot
            .when(idle_count > 0 && !is_busy, |d| {
                d.child(sidebar_idle_dot(&t))
            })
            // 4b. Attention bell (Worktree style, opt-in): the same bell the
            // terminal row shows, so a finished agent reads on the collapsed row.
            .when(has_attention && !is_busy, |d| {
                d.child(
                    svg()
                        .flex_shrink_0()
                        .path("icons/bell.svg")
                        .size(px(12.0))
                        .text_color(rgb(t.border_bell)),
                )
            })
            // 5. Worktree badge (Project style only)
            .when(
                matches!(style, ProjectRowStyle::Project) && project.worktree_count > 0,
                |d| d.child(sidebar_worktree_badge(project.worktree_count, &t, cx)),
            )
            // 6. Busy label (Worktree busy only)
            .when(is_busy, |d| {
                let label = match style {
                    ProjectRowStyle::Worktree { busy_label, .. } => busy_label.clone(),
                    _ => String::new(),
                };
                d.child(
                    div()
                        .ml_auto()
                        .text_size(ui_text_sm(cx))
                        .text_color(rgb(t.text_secondary))
                        .child(label),
                )
            })
            // 7. Visibility button
            .when(!is_busy, |d| {
                d.child(
                    sidebar_visibility_button(
                        ElementId::Name(format!("{}-vis-{}", id_prefix, project_id).into()),
                        project.show_in_overview,
                        group_name,
                        if project.show_in_overview {
                            vis_tooltip_hide
                        } else {
                            vis_tooltip_show
                        },
                        &t,
                        (!is_worktree_style)
                            .then(|| (self.focus_manager.clone(), project_id.clone())),
                    )
                    .on_click(cx.listener({
                        let project_id = project_id.clone();
                        move |this, _, _window, cx| {
                            let window_id = this.window_id;
                            let workspace = this.workspace.clone();
                            this.focus_manager.update(cx, |fm, cx| {
                                workspace.update(cx, |ws, cx| {
                                    if is_worktree_style {
                                        ws.toggle_worktree_visibility(window_id, &project_id, cx);
                                    } else {
                                        ws.toggle_project_overview_visibility(
                                            fm,
                                            window_id,
                                            &project_id,
                                            cx,
                                        );
                                    }
                                });
                            });
                            cx.stop_propagation();
                        }
                    })),
                )
            })
    }

    pub fn render_project_item(
        &self,
        project: &SidebarProjectInfo,
        index: usize,
        is_cursor: bool,
        is_focused_project: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = theme(cx);
        let project_id = project.id.clone();
        let project_name = project.name.clone();

        let row = div()
            .id(ElementId::Name(
                format!("project-row-{}", project.id).into(),
            ))
            .group("project-item")
            .h(px(24.0))
            .pl(px(4.0))
            .pr(px(8.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(t.bg_hover)))
            .when(is_focused_project, |d| d.bg(rgb(t.bg_hover)))
            .when(is_cursor, |d| {
                d.border_l_2().border_color(rgb(t.border_active))
            })
            .when(!project.show_in_overview, |d| d.opacity(0.75))
            .on_drag(
                ProjectDrag {
                    project_id: project_id.clone(),
                    project_name: project_name.clone(),
                },
                move |drag, _position, _window, cx| {
                    cx.new(|_| ProjectDragView {
                        name: drag.project_name.clone(),
                    })
                },
            )
            .drag_over::<ProjectDrag>(move |style, _, _, _| {
                style.border_t_2().border_color(rgb(t.border_active))
            })
            .on_drop(cx.listener({
                let project_id = project_id.clone();
                move |this, drag: &ProjectDrag, _window, cx| {
                    if drag.project_id != project_id {
                        this.dispatch_action_for_project(
                            &drag.project_id,
                            ActionRequest::MoveProject {
                                project_id: drag.project_id.clone(),
                                new_index: index,
                            },
                            cx,
                        );
                    }
                }
            }))
            .drag_over::<FolderDrag>(move |style, _, _, _| {
                style.border_t_2().border_color(rgb(t.border_active))
            })
            .on_drop(cx.listener(move |this, drag: &FolderDrag, _window, cx| {
                this.dispatch_action_for_folder(
                    &drag.folder_id,
                    ActionRequest::MoveItemInOrder {
                        item_id: drag.folder_id.clone(),
                        new_index: index,
                    },
                    cx,
                );
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener({
                    let project_id = project_id.clone();
                    move |this, event: &MouseDownEvent, _window, cx| {
                        this.request_context_menu(project_id.clone(), event.position, cx);
                        cx.stop_propagation();
                    }
                }),
            )
            .on_click(cx.listener({
                let project_id = project_id.clone();
                move |this, _, _window, cx| {
                    this.cursor_index = None;
                    let workspace = this.workspace.clone();
                    this.focus_manager.update(cx, |fm, cx| {
                        workspace.update(cx, |ws, cx| {
                            ws.set_focused_project_individual(fm, Some(project_id.clone()), cx);
                        });
                        cx.notify();
                    });
                }
            }));

        self.append_project_row_content(
            row,
            project,
            "project",
            "project-item",
            &ProjectRowStyle::Project,
            cx,
        )
    }

    /// Renders a worktree project row. Promoted worktrees use the same indent as their parent
    /// (solid dot, conditional expand arrow). Nested worktrees are indented with a hollow circle.
    // GPUI render helper: params are render inputs (indent, indices, state flags).
    #[allow(clippy::too_many_arguments)]
    pub fn render_worktree_item(
        &self,
        project: &SidebarProjectInfo,
        indent: f32,
        worktree_index: usize,
        is_cursor: bool,
        is_focused_project: bool,
        marker: WorktreeMarker,
        focused_terminal_id: Option<&str>,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = theme(cx);
        let is_closing = project.is_closing;
        let is_creating = project.is_creating;
        let is_busy = is_closing || is_creating;
        let project_id = project.id.clone();
        let project_name = project.name.clone();
        // The family the row is drawn in: none for an orphan, whose parent
        // is gone and which stands alone.
        let family_id = project
            .parent_project_id
            .clone()
            .filter(|_| !project.is_orphan);

        let row = div()
            .id(ElementId::Name(
                format!("worktree-row-{}", project.id).into(),
            ))
            .group("worktree-item")
            .h(px(24.0))
            .pl(px(indent))
            .pr(px(8.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .when(!is_busy, |d| d.cursor_pointer())
            .when(is_busy, |d| d.opacity(0.5))
            .when(!is_busy, |d| d.hover(|s| s.bg(rgb(t.bg_hover))))
            .when(is_focused_project && !is_busy, |d| d.bg(rgb(t.bg_hover)))
            .when(is_cursor, |d| {
                d.border_l_2().border_color(rgb(t.border_active))
            })
            .when(!project.show_in_overview && !is_busy, |d| d.opacity(0.75))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener({
                    let project_id = project_id.clone();
                    move |this, event: &MouseDownEvent, _window, cx| {
                        this.request_context_menu(project_id.clone(), event.position, cx);
                        cx.stop_propagation();
                    }
                }),
            )
            .on_click(cx.listener({
                let project_id = project_id.clone();
                move |this, _, _window, cx| {
                    this.cursor_index = None;
                    let workspace = this.workspace.clone();
                    this.focus_manager.update(cx, |fm, cx| {
                        workspace.update(cx, |ws, cx| {
                            ws.set_focused_project_individual(fm, Some(project_id.clone()), cx);
                        });
                        cx.notify();
                    });
                }
            }));

        // A family member drags within its family: to reorder inside its
        // status group, or to another status.
        let row = match family_id {
            Some(family_id) => self.family_drop_target(
                row.on_drag(
                    WorktreeDrag {
                        worktree_id: project_id.clone(),
                        parent_id: family_id.clone(),
                        worktree_name: project_name.clone(),
                        main_checkout: false,
                    },
                    |drag, _position, _window, cx| {
                        cx.new(|_| WorktreeDragView {
                            name: drag.worktree_name.clone(),
                        })
                    },
                ),
                family_id,
                FamilyDropSpot::Row {
                    project_id: project_id.clone(),
                    status: project.status.clone(),
                    worktree_index: Some(worktree_index),
                },
                cx,
            ),
            None => row,
        };

        let busy_label = if is_creating {
            // Prefer git's own percentage: a clone can run for minutes, and a
            // bare "Creating…" gives no way to tell it apart from a hang.
            project
                .creating_progress
                .clone()
                .unwrap_or_else(|| "Creating\u{2026}".to_string())
        } else {
            "Closing\u{2026}".to_string()
        };
        self.append_project_row_content(
            row,
            project,
            "wt",
            "worktree-item",
            &ProjectRowStyle::Worktree {
                is_orphan: project.is_orphan,
                is_busy,
                busy_label,
                marker,
                has_attention: self.sidebar_settings(cx).worktree_attention
                    && self.terminals_need_attention(&project.terminal_ids, focused_terminal_id),
            },
            cx,
        )
    }

    // GPUI render helper: params are render inputs (indent, indices, state flags).
    #[allow(clippy::too_many_arguments)]
    pub fn render_terminal_item(
        &self,
        project_id: &str,
        terminal_id: &str,
        terminal_names: &HashMap<String, String>,
        is_minimized: bool,
        is_inactive_tab: bool,
        is_in_tab_group: bool,
        left_padding: f32,
        id_prefix: &str,
        is_cursor: bool,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = theme(cx);
        let project_id = project_id.to_string();
        let terminal_id = terminal_id.to_string();

        let ws = self.workspace.read(cx);
        let project = ws.project(&project_id);
        let layout = project.and_then(|project| project.layout.as_ref());
        let pane_path = layout.and_then(|layout| layout.find_terminal_path(&terminal_id));
        let is_start_page = layout
            .zip(pane_path.as_deref())
            .and_then(|(layout, path)| layout.get_at_path(path))
            .is_some_and(|pane| pane.start_page().is_some());

        let (terminal_name, has_bell, is_waiting, idle_label) = if is_start_page {
            ("Start Page".to_owned(), false, false, None)
        } else {
            // User-set name > non-prompt OSC title > directory fallback.
            let terminals = self.terminals.lock();
            let terminal = terminals.get(terminal_id.as_str());
            let osc_title = terminal.and_then(|t| t.title());
            let name = if let Some(custom_name) = terminal_names.get(terminal_id.as_str()) {
                custom_name.clone()
            } else if let Some(p) = project {
                p.terminal_display_name(terminal_id.as_str(), osc_title)
            } else {
                "Terminal".to_string()
            };
            let bell = terminal.is_some_and(|t| t.has_bell());
            let waiting = terminal.is_some_and(|t| t.is_waiting_for_input());
            let idle = terminal
                .filter(|_| waiting)
                .map(|t| t.idle_duration_display());
            (name, bell, waiting, idle)
        };

        let is_renaming = !is_start_page
            && is_renaming(
                &self.terminal_rename,
                &(project_id.clone(), terminal_id.clone()),
            );
        let is_focused = pane_path
            .as_ref()
            .is_some_and(|path| self.focus_manager.read(cx).is_focused(&project_id, path));

        div()
            .id(ElementId::Name(
                format!("{}terminal-item-{}", id_prefix, terminal_id).into(),
            ))
            .group("terminal-item")
            .h(px(22.0))
            .when(is_in_tab_group, |d| {
                d.ml(px(left_padding - 6.0))
                    .pl(px(4.0))
                    .border_l_2()
                    .border_color(rgb(t.border))
            })
            .when(!is_in_tab_group, |d| d.pl(px(left_padding)))
            .pr(px(8.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(t.bg_hover)))
            .when(is_minimized, |d| d.opacity(0.5))
            .when(is_inactive_tab && !is_minimized, |d| d.opacity(0.5))
            .when(is_focused, |d| d.bg(rgb(t.bg_selection)))
            .when(is_cursor && !is_in_tab_group, |d| {
                d.border_l_2().border_color(rgb(t.border_active))
            })
            // Click to focus this terminal
            .on_click(cx.listener({
                let project_id = project_id.clone();
                let terminal_id = terminal_id.clone();
                move |this, _, _window, cx| {
                    this.cursor_index = None;
                    let workspace = this.workspace.clone();
                    let window_id = this.window_id;
                    this.focus_manager.update(cx, |fm, cx| {
                        workspace.update(cx, |ws, cx| {
                            ws.focus_terminal_by_id(fm, window_id, &project_id, &terminal_id, cx);
                        });
                        cx.notify();
                    });
                }
            }))
            .child(
                // Terminal icon - different for minimized and bell state
                div()
                    .flex_shrink_0()
                    .w(px(14.0))
                    .h(px(14.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        svg()
                            .path(if has_bell {
                                "icons/bell.svg"
                            } else if is_minimized {
                                "icons/terminal-minimized.svg"
                            } else {
                                "icons/terminal.svg"
                            })
                            .size(px(12.0))
                            .text_color(if has_bell {
                                rgb(t.border_bell)
                            } else if is_waiting {
                                rgb(t.border_idle)
                            } else if is_minimized || is_inactive_tab {
                                rgb(t.text_muted)
                            } else {
                                rgb(t.success)
                            }),
                    ),
            )
            .child(
                // Terminal name (or input if renaming)
                if is_renaming {
                    sidebar_rename_input(
                        ElementId::Name(format!("{}terminal-rename-input", id_prefix).into()),
                        &self.terminal_rename,
                        &t,
                        cx,
                    )
                    .map(|el| el.into_any_element())
                    .unwrap_or_else(|| div().flex_1().min_w_0().into_any_element())
                } else {
                    sidebar_name_label(
                        ElementId::Name(
                            format!("{}terminal-name-{}", id_prefix, terminal_id).into(),
                        ),
                        terminal_name.clone(),
                        &t,
                        cx,
                    )
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(|_this, _, _, cx| {
                            cx.stop_propagation();
                        }),
                    )
                    .on_click(cx.listener({
                        let project_id = project_id.clone();
                        let terminal_id = terminal_id.clone();
                        let terminal_name = terminal_name.clone();
                        move |this, _event: &ClickEvent, window, cx| {
                            if !is_start_page && this.check_double_click(&terminal_id) {
                                this.start_rename(
                                    project_id.clone(),
                                    terminal_id.clone(),
                                    terminal_name.clone(),
                                    window,
                                    cx,
                                );
                            } else {
                                this.cursor_index = None;
                                let workspace = this.workspace.clone();
                                let window_id = this.window_id;
                                let pid = project_id.clone();
                                let tid = terminal_id.clone();
                                this.focus_manager.update(cx, |fm, cx| {
                                    workspace.update(cx, |ws, cx| {
                                        ws.focus_terminal_by_id(fm, window_id, &pid, &tid, cx);
                                    });
                                    cx.notify();
                                });
                            }
                            cx.stop_propagation();
                        }
                    }))
                    .into_any_element()
                },
            )
            .children(idle_label.map(|d| {
                div()
                    .text_size(ui_text_sm(cx))
                    .text_color(rgb(t.border_idle))
                    .flex_shrink_0()
                    .child(d)
            }))
            .child(
                // Action buttons - show on hover
                div()
                    .flex()
                    .flex_shrink_0()
                    .gap(px(2.0))
                    .opacity(0.0)
                    .group_hover("terminal-item", |s| s.opacity(1.0))
                    .when(!is_start_page, |actions| {
                        actions.child(
                            // Minimize/restore button
                            icon_button(
                                ElementId::Name(
                                    format!("{}minimize-{}", id_prefix, terminal_id).into(),
                                ),
                                "icons/minimize.svg",
                                &t,
                            )
                            .on_mouse_down(
                                MouseButton::Left,
                                cx.listener(|_this, _, _, cx| {
                                    cx.stop_propagation();
                                }),
                            )
                            .on_click(cx.listener({
                                let project_id = project_id.clone();
                                let terminal_id = terminal_id.clone();
                                move |this, _, _window, cx| {
                                    cx.stop_propagation();
                                    this.dispatch_action_for_project(
                                        &project_id,
                                        ActionRequest::ToggleMinimized {
                                            project_id: project_id.clone(),
                                            terminal_id: terminal_id.clone(),
                                        },
                                        cx,
                                    );
                                }
                            }))
                            .tooltip({
                                let tooltip_text =
                                    if is_minimized { "Restore" } else { "Minimize" };
                                let sidebar = cx.entity().downgrade();
                                let project_id = project_id.clone();
                                let terminal_id = terminal_id.clone();
                                move |window, cx| {
                                    let matches = sidebar.upgrade().is_some_and(|sidebar| {
                                        sidebar.read(cx).is_shortcut_terminal(
                                            &project_id,
                                            &terminal_id,
                                            window,
                                            cx,
                                        )
                                    });
                                    okena_ui::shortcuts::action_tooltip(
                                        tooltip_text,
                                        matches.then_some(&MinimizeTerminal as &dyn Action),
                                        window,
                                        cx,
                                    )
                                }
                            }),
                        )
                    })
                    .child(
                        // Fullscreen button
                        icon_button(
                            ElementId::Name(
                                format!("{}fullscreen-{}", id_prefix, terminal_id).into(),
                            ),
                            "icons/fullscreen.svg",
                            &t,
                        )
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(|_this, _, _, cx| {
                                cx.stop_propagation();
                            }),
                        )
                        .on_click(cx.listener({
                            let project_id = project_id.clone();
                            let terminal_id = terminal_id.clone();
                            move |this, _, _window, cx| {
                                cx.stop_propagation();
                                this.dispatch_action_for_project(
                                    &project_id,
                                    ActionRequest::SetFullscreen {
                                        project_id: project_id.clone(),
                                        terminal_id: Some(terminal_id.clone()),
                                        window: None,
                                    },
                                    cx,
                                );
                            }
                        }))
                        .tooltip({
                            let sidebar = cx.entity().downgrade();
                            let project_id = project_id.clone();
                            let terminal_id = terminal_id.clone();
                            move |window, cx| {
                                let matches = sidebar.upgrade().is_some_and(|sidebar| {
                                    let sidebar = sidebar.read(cx);
                                    !sidebar.focus_manager.read(cx).has_fullscreen()
                                        && sidebar.is_shortcut_terminal(
                                            &project_id,
                                            &terminal_id,
                                            window,
                                            cx,
                                        )
                                });
                                okena_ui::shortcuts::action_tooltip(
                                    "Fullscreen",
                                    matches.then_some(&ToggleFullscreen as &dyn Action),
                                    window,
                                    cx,
                                )
                            }
                        }),
                    ),
            )
    }

    /// Render project as a group header when it has worktrees.
    /// Click = show parent + all worktrees (non-individual focus).
    // GPUI render helper: params are render inputs (indent, indices, state flags).
    #[allow(clippy::too_many_arguments)]
    pub fn render_project_group_header(
        &self,
        project: &SidebarProjectInfo,
        left_padding: f32,
        id_prefix: &str,
        group_name: &'static str,
        drag_config: GroupHeaderDragConfig,
        all_hidden: bool,
        is_cursor: bool,
        is_focused_project: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = theme(cx);
        let is_expanded = self.are_worktrees_expanded(&project.id, cx);
        let project_id = project.id.clone();
        let project_name = project.name.clone();
        let is_renaming = is_renaming(&self.project_rename, &project.id);

        let idle_count = if !is_expanded {
            self.count_waiting_terminals(&project.terminal_ids)
        } else {
            0
        };

        let base = div()
            .id(ElementId::Name(
                format!("{}-{}", id_prefix, project.id).into(),
            ))
            .group(group_name)
            .h(px(24.0))
            .pl(px(left_padding))
            .pr(px(8.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(t.bg_hover)))
            .when(is_focused_project, |d| d.bg(rgb(t.bg_hover)))
            .when(is_cursor, |d| {
                d.border_l_2().border_color(rgb(t.border_active))
            })
            .when(all_hidden, |d| d.opacity(0.75))
            .on_drag(
                ProjectDrag {
                    project_id: project_id.clone(),
                    project_name: project_name.clone(),
                },
                move |drag, _position, _window, cx| {
                    cx.new(|_| ProjectDragView {
                        name: drag.project_name.clone(),
                    })
                },
            )
            .drag_over::<ProjectDrag>(move |style, _, _, _| {
                style.border_t_2().border_color(rgb(t.border_active))
            });

        let base = match drag_config {
            GroupHeaderDragConfig::TopLevel { index } => base
                .on_drop(cx.listener({
                    let project_id = project_id.clone();
                    move |this, drag: &ProjectDrag, _window, cx| {
                        if drag.project_id != project_id {
                            this.dispatch_action_for_project(
                                &drag.project_id,
                                ActionRequest::MoveProject {
                                    project_id: drag.project_id.clone(),
                                    new_index: index,
                                },
                                cx,
                            );
                        }
                    }
                }))
                .drag_over::<FolderDrag>(move |style, _, _, _| {
                    style.border_t_2().border_color(rgb(t.border_active))
                })
                .on_drop(cx.listener(move |this, drag: &FolderDrag, _window, cx| {
                    this.dispatch_action_for_folder(
                        &drag.folder_id,
                        ActionRequest::MoveItemInOrder {
                            item_id: drag.folder_id.clone(),
                            new_index: index,
                        },
                        cx,
                    );
                })),
            GroupHeaderDragConfig::InFolder { folder_id } => base.on_drop(cx.listener({
                let folder_id = folder_id.clone();
                let project_id = project_id.clone();
                move |this, drag: &ProjectDrag, _window, cx| {
                    if drag.project_id != project_id {
                        let pos =
                            this.workspace.read(cx).folder(&folder_id).and_then(|f| {
                                f.project_ids.iter().position(|id| id == &project_id)
                            });
                        if let Some(pos) = pos {
                            this.dispatch_action_for_project(
                                &drag.project_id,
                                ActionRequest::MoveProjectToFolder {
                                    project_id: drag.project_id.clone(),
                                    folder_id: folder_id.clone(),
                                    position: Some(pos),
                                },
                                cx,
                            );
                        }
                    }
                }
            })),
        };

        base.on_mouse_down(
            MouseButton::Right,
            cx.listener({
                let project_id = project_id.clone();
                move |this, event: &MouseDownEvent, _window, cx| {
                    this.request_context_menu(project_id.clone(), event.position, cx);
                    cx.stop_propagation();
                }
            }),
        )
        .on_click(cx.listener({
            let project_id = project_id.clone();
            move |this, _, _window, cx| {
                this.cursor_index = None;
                let window_id = this.window_id;
                let workspace = this.workspace.clone();
                this.focus_manager.update(cx, |fm, cx| {
                    workspace.update(cx, |ws, cx| {
                        ws.set_focused_project(fm, window_id, Some(project_id.clone()), cx);
                    });
                    cx.notify();
                });
            }
        }))
        .child(
            sidebar_expand_arrow(
                ElementId::Name(format!("expand-{}-{}", id_prefix, project.id).into()),
                is_expanded,
                &t,
            )
            .on_click(cx.listener({
                let project_id = project_id.clone();
                move |this, _, _window, cx| {
                    this.toggle_worktrees_collapsed(&project_id, cx);
                    cx.notify();
                    cx.stop_propagation();
                }
            })),
        )
        .child({
            let folder_color = t.get_folder_color(project.folder_color);
            let project_id = project.id.clone();
            sidebar_color_indicator(
                ElementId::Name(format!("{}-icon-{}", id_prefix, project.id).into()),
                color_dot(folder_color, false),
            )
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                    this.show_color_picker(project_id.clone(), event.position, cx);
                    cx.stop_propagation();
                }),
            )
        })
        .child(if is_renaming {
            sidebar_rename_input(
                ElementId::Name(format!("{}-rename-input", id_prefix).into()),
                &self.project_rename,
                &t,
                cx,
            )
            .map(|el| el.into_any_element())
            .unwrap_or_else(|| div().flex_1().into_any_element())
        } else {
            sidebar_name_label(
                ElementId::Name(format!("{}-name-{}", id_prefix, project.id).into()),
                project_name.clone(),
                &t,
                cx,
            )
            .font_weight(FontWeight::MEDIUM)
            .on_click(cx.listener({
                let project_id = project_id.clone();
                let project_name = project_name.clone();
                move |this, _event: &ClickEvent, window, cx| {
                    if this.check_project_double_click(&project_id) {
                        this.start_project_rename(
                            project_id.clone(),
                            project_name.clone(),
                            window,
                            cx,
                        );
                    } else {
                        this.cursor_index = None;
                        let window_id = this.window_id;
                        let workspace = this.workspace.clone();
                        let pid = project_id.clone();
                        this.focus_manager.update(cx, |fm, cx| {
                            workspace.update(cx, |ws, cx| {
                                ws.set_focused_project(fm, window_id, Some(pid), cx);
                            });
                            cx.notify();
                        });
                    }
                    cx.stop_propagation();
                }
            }))
            .into_any_element()
        })
        .when(idle_count > 0, |d| d.child(sidebar_idle_dot(&t)))
    }

    /// Render main project as a child row under a group header.
    /// Click = show just this project (individual focus).
    // GPUI render helper: params are render inputs (indent, indices, state flags).
    #[allow(clippy::too_many_arguments)]
    pub fn render_project_group_child(
        &self,
        project: &SidebarProjectInfo,
        left_padding: f32,
        id_prefix: &str,
        group_name: &'static str,
        is_cursor: bool,
        is_focused_project: bool,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = theme(cx);
        let project_id = project.id.clone();

        let row = div()
            .id(ElementId::Name(
                format!("{}-{}", id_prefix, project.id).into(),
            ))
            .group(group_name)
            .h(px(24.0))
            .pl(px(left_padding))
            .pr(px(8.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(t.bg_hover)))
            .when(is_focused_project, |d| d.bg(rgb(t.bg_hover)))
            .when(is_cursor, |d| {
                d.border_l_2().border_color(rgb(t.border_active))
            })
            .when(!project.show_in_overview, |d| d.opacity(0.75))
            .on_click(cx.listener({
                let project_id = project_id.clone();
                move |this, _, _window, cx| {
                    this.cursor_index = None;
                    let workspace = this.workspace.clone();
                    this.focus_manager.update(cx, |fm, cx| {
                        workspace.update(cx, |ws, cx| {
                            ws.set_focused_project_individual(fm, Some(project_id.clone()), cx);
                        });
                        cx.notify();
                    });
                }
            }))
            .on_mouse_down(
                MouseButton::Right,
                cx.listener({
                    let project_id = project_id.clone();
                    move |this, event: &MouseDownEvent, _window, cx| {
                        this.request_context_menu(project_id.clone(), event.position, cx);
                        cx.stop_propagation();
                    }
                }),
            );

        // With the board on, the main checkout moves from status to status
        // like its worktrees (it has no place in the worktree order), and a
        // member dropped on it takes its status.
        let row = if okena_ui::board::status_board_enabled(cx) {
            self.family_drop_target(
                row.on_drag(
                    WorktreeDrag {
                        worktree_id: project_id.clone(),
                        parent_id: project_id.clone(),
                        worktree_name: project.name.clone(),
                        main_checkout: true,
                    },
                    |drag, _position, _window, cx| {
                        cx.new(|_| WorktreeDragView {
                            name: drag.worktree_name.clone(),
                        })
                    },
                ),
                project_id.clone(),
                FamilyDropSpot::Row {
                    project_id: project_id.clone(),
                    status: project.status.clone(),
                    worktree_index: None,
                },
                cx,
            )
        } else {
            row
        };

        self.append_project_row_content(
            row,
            project,
            id_prefix,
            group_name,
            &ProjectRowStyle::GroupChild,
            cx,
        )
    }
}
