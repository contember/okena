use super::grid_layout::{GridLayout, GridSpan, LANE_SEPARATOR, LANE_SPINE_WIDTH};
use super::tile_grid::TileGrid;
use crate::app_menu::AppMenuAction;
use crate::keybindings::{
    About, AddTab, CheckForUpdates, ClearFocus, CloseWindow, CreateWorktree, EqualizeLayout,
    FocusActiveProject, FocusSidebar, InstallUpdate, NewProject, NewWindow, OpenSettingsFile,
    FocusIslandSearch, NextSpace, PreviousSpace, RestartDaemon, ReviewChanges, ShowAiProxyActivity,
    ShowBranchSwitcher, ToggleInfoPanel, ToggleInfoPanelExpanded, ShowCommandPalette, ShowAgentLauncher, ShowContentSearch, ShowDiffViewer, ShowFileSearch,
    ShowHarness, ShowHookLog, ShowKeybindings, ShowLogConsole, ShowPairingDialog,
    ShowProfileManager, ShowProjectSwitcher, ShowQuickSwitcher, ShowSessionManager, ShowSettings,
    ShowThemeSelector,
    ShowWhatsNew, StartAllServices, StopAllServices, SwitchToSpace1, SwitchToSpace2,
    SwitchToSpace3, SwitchToSpace4, SwitchToSpace5, SwitchToSpace6, SwitchToSpace7, SwitchToSpace8,
    SwitchToSpace9, ToggleOverviewSearch, TogglePaneSwitcher, ToggleProjectLayout,
    ToggleProjectVisibility, ToggleSidebar, ToggleSidebarAutoHide, ToggleStatusLanes,
};
use crate::settings::{open_settings_file, settings_entity};
use crate::theme::theme;
use crate::ui::tokens::{ui_text_md, ui_text_xl, ui_text_xs};
use crate::views::chrome::title_bar::TITLE_BAR_HEIGHT;
use crate::views::layout::navigation::{get_pane_map, prune_pane_map};
use crate::views::layout::split_pane::{
    DragState, compute_resize, project_pixel_widths, render_project_divider, render_sidebar_divider,
};
use crate::views::panels::status_bar::STATUS_BAR_HEIGHT;
use crate::workspace::requests::{OverlayRequest, ProjectOverlay, ProjectOverlayKind};
use crate::workspace::state::ProjectLayoutMode;
use gpui::prelude::*;
use gpui::*;
use unicode_segmentation::UnicodeSegmentation;

use super::harness_columns::MainView;
use super::{WINDOW_CONTEXT, WindowView};

impl WindowView {
    pub(super) fn handle_app_menu_action(
        &mut self,
        action: AppMenuAction,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        match action {
            AppMenuAction::About => {
                self.overlay_manager
                    .update(cx, |manager, cx| manager.toggle_about(cx));
            }
            AppMenuAction::Settings => {
                let endpoint = self.local_daemon_endpoint(cx);
                let client = self.local_daemon_action_client(cx).ok();
                self.overlay_manager.update(cx, |manager, cx| {
                    manager.toggle_settings_panel(endpoint, client, cx);
                });
            }
            AppMenuAction::Profiles => {
                self.overlay_manager
                    .update(cx, |manager, cx| manager.toggle_profile_manager(cx));
            }
            AppMenuAction::CommandPalette => {
                self.overlay_manager
                    .update(cx, |manager, cx| manager.toggle_command_palette(cx));
            }
            AppMenuAction::Theme => {
                self.overlay_manager
                    .update(cx, |manager, cx| manager.toggle_theme_selector(cx));
            }
            AppMenuAction::Keybindings => {
                self.overlay_manager
                    .update(cx, |manager, cx| manager.toggle_keybindings_help(cx));
            }
            AppMenuAction::WhatsNew => {
                self.overlay_manager
                    .update(cx, |manager, cx| manager.toggle_whats_new(cx));
            }
            AppMenuAction::NewWindow => {
                let bounds = window.window_bounds().get_bounds();
                let spawning_bounds = crate::workspace::state::WindowBounds {
                    origin_x: f32::from(bounds.origin.x),
                    origin_y: f32::from(bounds.origin.y),
                    width: f32::from(bounds.size.width),
                    height: f32::from(bounds.size.height),
                };
                self.workspace.update(cx, |workspace, cx| {
                    workspace.spawn_extra_window(Some(spawning_bounds), cx);
                });
            }
            AppMenuAction::Quit => cx.quit(),
        }
    }
}

impl WindowView {
    /// `chrome` is the grid's non-column size along the axis, see
    /// [`GridLayout::chrome`].
    fn to_pixel_widths(
        widths: &[f32],
        container_width: f32,
        chrome: f32,
        min_col_width: f32,
        persisted_scale: Option<f32>,
    ) -> Vec<f32> {
        let available_width = (container_width - chrome).max(0.0);
        project_pixel_widths(widths, available_width, min_col_width, persisted_scale)
    }

    /// The grid's column order and spans: lanes by status while the current
    /// view has them on (the focused family's flag, or the overview's when
    /// nothing is focused), the flat grid otherwise. A single column needs no
    /// lane either way, and the tile grid keeps the window's order.
    fn grid_layout(&self, visible: Vec<String>, cx: &App) -> GridLayout {
        if visible.len() <= 1 || !okena_ui::board::status_board_enabled(cx) {
            return GridLayout::flat(visible);
        }
        let workspace = self.workspace.read(cx);
        if workspace.grid_layout_mode(self.window_id).is_grid() {
            return GridLayout::flat(visible);
        }
        let focused = self.focus_manager.read(cx).focused_project_id().cloned();
        let lanes_on = workspace.status_lanes_for_view(self.window_id, focused.as_deref());
        if !lanes_on {
            return GridLayout::flat(visible);
        }
        // Each status resolves against the columns of the daemon its project
        // comes from. The lanes follow that daemon's board when every visible
        // project shares one (a family always does), else this app's, with
        // the other daemons' columns merged in by name.
        let projects: Vec<(Option<&str>, Option<&str>)> = visible
            .iter()
            .map(|id| {
                let project = workspace.project(id);
                (
                    project.and_then(|p| p.status.as_deref()),
                    project.and_then(|p| p.connection_id.as_deref()),
                )
            })
            .collect();
        let view_connection = match projects.split_first() {
            Some(((_, first), rest)) if rest.iter().all(|(_, c)| c == first) => *first,
            _ => None,
        };
        let board = okena_ui::board::status_board_for(view_connection, cx);
        let items: Vec<(Option<&str>, &[okena_core::types::BoardColumn])> = projects
            .iter()
            .map(|(status, connection)| {
                (*status, okena_ui::board::board_columns_for(*connection, cx))
            })
            .collect();
        match okena_workspace::status_board::lanes_across(&items, board.columns, board.no_status_at)
        {
            Some(lanes) => GridLayout::with_lanes(&visible, lanes, board.no_status_color),
            None => GridLayout::flat(visible),
        }
    }

    /// Scroll the projects grid horizontally to ensure the focused project column is visible.
    /// Scroll the project grid to reveal the focused project.
    ///
    /// `center: true` centers it in the viewport — used when actively
    /// navigating to a project (project switcher Tab, switching the active
    /// project) so it lands in the middle rather than flush against an edge.
    /// `center: false` scrolls the minimum needed and is a no-op when the
    /// project is already fully visible.
    pub(super) fn scroll_to_focused_project(
        &self,
        focused_id: Option<&str>,
        center: bool,
        cx: &Context<Self>,
    ) {
        let focused_id = match focused_id {
            Some(id) => id,
            None => return,
        };

        let workspace = self.workspace.read(cx);
        let fm = self.focus_manager.read(cx);

        // Don't scroll when zoomed to a single project
        if fm.fullscreen_project_id().is_some() {
            return;
        }

        let visible_projects: Vec<String> = workspace
            .visible_projects(
                self.window_id,
                fm.focused_project_id(),
                fm.is_focus_individual(),
            )
            .iter()
            .map(|p| p.id.clone())
            .collect();
        let layout = self.grid_layout(visible_projects, cx);
        let visible_projects = &layout.order;
        let num_projects = visible_projects.len();
        if num_projects <= 1 {
            return;
        }

        // Find the focused project's index
        let focused_idx = match visible_projects.iter().position(|id| id == focused_id) {
            Some(idx) => idx,
            None => return,
        };

        let mode = workspace.grid_layout_mode(self.window_id);
        // The tile grid scrolls vertically like rows.
        let is_rows = matches!(mode, ProjectLayoutMode::Rows | ProjectLayoutMode::Grid);
        let settings = settings_entity(cx).read(cx).settings.clone();
        let bounds_size = self.projects_grid_bounds.borrow().size;
        let container_size = f32::from(if is_rows {
            bounds_size.height
        } else {
            bounds_size.width
        });

        let (col_lead, col_size) = if mode.is_grid() {
            let grid = TileGrid::compute(
                f32::from(bounds_size.width),
                f32::from(bounds_size.height),
                num_projects,
                settings.min_tile_width,
                settings.min_tile_height,
            );
            let tile = grid.tiles[focused_idx];
            (tile.y, tile.height)
        } else {
            let raw_widths: Vec<f32> = visible_projects
                .iter()
                .map(|id| workspace.get_project_width(self.window_id, id, num_projects))
                .collect();
            let persisted_scale = workspace.get_project_width_scale(self.window_id);
            let pixel_widths = Self::to_pixel_widths(
                &raw_widths,
                container_size,
                layout.chrome(is_rows),
                settings.min_column_width,
                persisted_scale,
            );
            (
                layout.leading_edges(&pixel_widths, is_rows)[focused_idx],
                pixel_widths[focused_idx],
            )
        };

        let current_offset_axis = {
            let o = self.projects_scroll_handle.offset();
            f32::from(if is_rows { o.y } else { o.x })
        };

        let new_offset = if center {
            // Center the focused project in the viewport.
            let col_center = col_lead + col_size / 2.0;
            -(col_center - container_size / 2.0)
        } else {
            let col_trail = col_lead + col_size;
            let viewport_lead = -current_offset_axis;
            let viewport_trail = viewport_lead + container_size;

            if col_lead < viewport_lead {
                -col_lead
            } else if col_trail > viewport_trail {
                -(col_trail - container_size)
            } else {
                return; // already visible
            }
        };

        let max_offset = self.projects_scroll_handle.max_offset();
        if is_rows {
            let clamped = new_offset.clamp(-f32::from(max_offset.y), 0.0);
            self.projects_scroll_handle
                .set_offset(point(px(0.0), px(clamped)));
        } else {
            let clamped = new_offset.clamp(-f32::from(max_offset.x), 0.0);
            self.projects_scroll_handle
                .set_offset(point(px(clamped), px(0.0)));
        }
    }

    /// The grid layout's content: every project as an equal tile, positioned
    /// by [`TileGrid`] inside a box as tall as all rows, so the surrounding
    /// scroll container scrolls once the rows outgrow the viewport.
    fn render_tile_grid(
        &self,
        visible_projects: &[String],
        viewport: Size<Pixels>,
        hovered_project: Option<&str>,
        ring_color: u32,
        cx: &App,
    ) -> AnyElement {
        let settings = &settings_entity(cx).read(cx).settings;
        let grid = TileGrid::compute(
            f32::from(viewport.width),
            f32::from(viewport.height),
            visible_projects.len(),
            settings.min_tile_width,
            settings.min_tile_height,
        );
        let tiles = visible_projects
            .iter()
            .zip(&grid.tiles)
            .filter_map(|(project_id, tile)| {
                let col = self.project_columns.get(project_id).cloned()?;
                let is_hovered = hovered_project == Some(project_id.as_str());
                Some(
                    div()
                        .absolute()
                        .left(px(tile.x))
                        .top(px(tile.y))
                        .w(px(tile.width))
                        .h(px(tile.height))
                        .child(AnyView::from(col).cached(StyleRefinement::default().size_full()))
                        .when(is_hovered, |d| {
                            d.child(
                                div()
                                    .absolute()
                                    .inset_0()
                                    .border_2()
                                    .border_color(rgb(ring_color))
                                    .rounded(px(4.0)),
                            )
                        }),
                )
            });
        div()
            .relative()
            .w_full()
            .flex_shrink_0()
            .h(px(grid.content_height))
            .children(tiles)
            .into_any_element()
    }

    /// This window's canvas, created on first use. `None` until the local
    /// daemon connection is up, since the canvas reads maps from it.
    fn project_canvas_entity(
        &mut self,
        cx: &mut Context<Self>,
    ) -> Option<Entity<crate::views::project_canvas::ProjectCanvas>> {
        if let Some(canvas) = &self.project_canvas {
            return Some(canvas.clone());
        }
        let client = self.local_daemon_action_client(cx).ok()?;
        let workspace = self.workspace.clone();
        let focus_manager = self.focus_manager.clone();
        let window_id = self.window_id;
        let terminals = self.terminals.clone();
        let canvas = cx.new(|cx| {
            crate::views::project_canvas::ProjectCanvas::new(
                client,
                workspace,
                focus_manager,
                window_id,
                terminals,
                cx,
            )
        });
        self.project_canvas = Some(canvas.clone());
        Some(canvas)
    }

    pub(super) fn render_projects_grid(&mut self, cx: &mut Context<Self>) -> AnyElement {
        // The Projects overview is a page of cards, one per repository, with
        // no terminals; a focused project and the Agents overview are columns.
        if self.project_cards_showing(cx) {
            return self.render_project_cards(cx);
        }

        // Restore the grid scroll position saved when project focus was entered,
        // deferred from unfocus so the overview can re-expand first. We wait until
        // the scroll handle reports overflow (max_offset > 0), which means the
        // layout has been recalculated with all projects visible. This keeps the
        // unfocused project in the same place instead of jumping it to center.
        if let Some(project_id) = self.pending_center_scroll.take() {
            let workspace = self.workspace.read(cx);
            let fm = self.focus_manager.read(cx);
            let num_visible = workspace
                .visible_projects(
                    self.window_id,
                    fm.focused_project_id(),
                    fm.is_focus_individual(),
                )
                .len();
            let is_zoomed = fm.focused_project_id().is_some();

            let is_rows = matches!(
                workspace.grid_layout_mode(self.window_id),
                ProjectLayoutMode::Rows | ProjectLayoutMode::Grid
            );
            let max_offset = self.projects_scroll_handle.max_offset();
            let axis_overflow = if is_rows { max_offset.y } else { max_offset.x };
            if is_zoomed || num_visible <= 1 {
                // Still zoomed or only one project — nothing to restore.
                self.saved_grid_offset = None;
            } else if axis_overflow > px(0.0) {
                if let Some(saved) = self.saved_grid_offset.take() {
                    // Re-clamp against the freshly recomputed max offset.
                    let off = point(
                        saved.x.clamp(-max_offset.x, px(0.0)),
                        saved.y.clamp(-max_offset.y, px(0.0)),
                    );
                    self.projects_scroll_handle.set_offset(off);
                } else {
                    // No saved position (e.g. focus entered before this window
                    // observed it) — fall back to just ensuring it's visible.
                    self.scroll_to_focused_project(Some(&project_id), false, cx);
                }
            } else {
                // Layout hasn't updated yet — re-queue for next frame
                self.pending_center_scroll = Some(project_id);
                cx.notify();
            }
        }

        // Sync project columns to handle newly added projects
        self.sync_project_columns(cx);

        let visible_projects: Vec<String> = {
            let workspace = self.workspace.read(cx);
            let fm = self.focus_manager.read(cx);
            // When zoomed, show only the zoomed project's column
            if let Some(pid) = fm.fullscreen_project_id() {
                vec![pid.to_string()]
            } else {
                workspace
                    .visible_projects(
                        self.window_id,
                        fm.focused_project_id(),
                        fm.is_focus_individual(),
                    )
                    .iter()
                    .map(|p| p.id.clone())
                    .collect()
            }
        };

        self.render_grid(visible_projects, cx)
    }

    /// The grid itself — columns, rows or canvas — over `visible_projects`.
    fn render_grid(&mut self, visible_projects: Vec<String>, cx: &mut Context<Self>) -> AnyElement {
        // Per-window mode: columns (side by side), rows (stacked), grid
        // (tiles) or canvas. The grid scrolls vertically, so it shares the
        // rows axis; the canvas returns early below and has no axis.
        let mode = self.workspace.read(cx).grid_layout_mode(self.window_id);
        let is_rows = matches!(mode, ProjectLayoutMode::Rows | ProjectLayoutMode::Grid);

        let layout = self.grid_layout(visible_projects, cx);
        let chrome = layout.chrome(is_rows);
        let GridLayout {
            order: visible_projects,
            spans,
            no_status_color,
        } = layout;

        let num_projects = visible_projects.len();

        // Evict stale pane map entries for projects no longer rendered
        // (e.g. worktree columns hidden in overview mode)
        {
            let visible_ids: std::collections::HashSet<&str> =
                visible_projects.iter().map(|s| s.as_str()).collect();
            prune_pane_map(self.window_id, &visible_ids);
        }

        // Empty state when folder filter yields no results
        if num_projects == 0 {
            let has_folder_filter = self
                .workspace
                .read(cx)
                .active_folder_filter(self.window_id)
                .is_some();
            if has_folder_filter {
                let t = theme(cx);
                let workspace = self.workspace.clone();
                let window_id = self.window_id;
                return div()
                    .id("projects-grid-empty")
                    .flex_1()
                    .h_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(ui_text_xl(cx))
                            .text_color(rgb(t.text_muted))
                            .child("No projects in this folder"),
                    )
                    .child(
                        div()
                            .id("clear-folder-filter")
                            .text_size(ui_text_md(cx))
                            .text_color(rgb(t.border_active))
                            .cursor_pointer()
                            .hover(|s| s.underline())
                            .child("Show all projects")
                            .on_click(move |_, _window, cx| {
                                workspace.update(cx, |ws, cx| {
                                    ws.set_folder_filter(window_id, None, cx);
                                });
                            }),
                    )
                    .into_any_element();
            }
            // Empty state when every project is hidden in this window
            // (e.g. fresh extra window spawned via NewWindow). Per slice 05
            // criterion 4: a placeholder is rendered when hidden_project_ids
            // covers every project in the workspace.
            if !self.workspace.read(cx).projects().is_empty() {
                let t = theme(cx);
                return div()
                    .id("projects-grid-empty")
                    .flex_1()
                    .h_full()
                    .flex()
                    .flex_col()
                    .items_center()
                    .justify_center()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_size(ui_text_xl(cx))
                            .text_color(rgb(t.text_muted))
                            .child("No projects in this window"),
                    )
                    .child(
                        div()
                            .text_size(ui_text_md(cx))
                            .text_color(rgb(t.text_muted))
                            .child("Click a project in the sidebar to show it here"),
                    )
                    .into_any_element();
            }
        }

        // The canvas shows the same projects as map cards. A focused or
        // fullscreen project still opens in its column, so double-clicking a
        // card lands somewhere to work.
        let show_canvas = {
            let fm = self.focus_manager.read(cx);
            self.workspace.read(cx).grid_is_canvas(self.window_id)
                && fm.focused_project_id().is_none()
                && fm.fullscreen_project_id().is_none()
        };
        if show_canvas && let Some(canvas) = self.project_canvas_entity(cx) {
            canvas.update(cx, |canvas, cx| {
                canvas.set_projects(visible_projects.clone(), cx);
            });
            return div()
                .id("projects-canvas-wrapper")
                .flex_1()
                .h_full()
                .min_w_0()
                .min_h_0()
                .child(canvas)
                .into_any_element();
        }

        // Persistent bounds reference for resize calculation (survives across renders)
        let container_bounds = self.projects_grid_bounds.clone();

        // Project currently hovered in the Switch Project overlay (any window).
        // Its panel gets an accent ring here so a hover also reveals where the
        // project lives — across every window it is open in.
        let hovered_project = crate::views::project_hover::hovered_project(cx);
        let ring_color = theme(cx).border_active;

        okena_core::render_probe::grid_render(num_projects);

        let mut elements: Vec<AnyElement> = Vec::new();
        if mode.is_grid() {
            elements.push(self.render_tile_grid(
                &visible_projects,
                container_bounds.borrow().size,
                hovered_project.as_deref(),
                ring_color,
                cx,
            ));
        } else {
            // Get widths for each project
            let settings = settings_entity(cx).read(cx).settings.clone();

            let widths: Vec<f32> = if num_projects <= 1 {
                vec![100.0; num_projects]
            } else {
                let workspace = self.workspace.read(cx);
                visible_projects
                    .iter()
                    .map(|id| workspace.get_project_width(self.window_id, id, num_projects))
                    .collect()
            };

            // Compute pixel sizes from weights, accounting for dividers and lanes.
            // The relevant axis is width for columns, height for rows.
            let container_size = {
                let b = container_bounds.borrow();
                f32::from(if is_rows { b.size.height } else { b.size.width })
            };
            let persisted_scale = (num_projects > 1)
                .then(|| {
                    self.workspace
                        .read(cx)
                        .get_project_width_scale(self.window_id)
                })
                .flatten();
            let pixel_widths = Self::to_pixel_widths(
                &widths,
                container_size,
                chrome,
                settings.min_column_width,
                persisted_scale,
            );

            // Build interleaved columns and dividers

            for (span_index, GridSpan { caption, range }) in spans.into_iter().enumerate() {
                let mut inner: Vec<AnyElement> = Vec::new();
                let span_end = range.end;
                let span_len = range.len();
                for i in range {
                    let project_id = &visible_projects[i];
                    let pixel_size = pixel_widths.get(i).copied().unwrap_or(200.0);

                    if let Some(col) = self.project_columns.get(project_id).cloned() {
                        let is_hovered = hovered_project.as_deref() == Some(project_id.as_str());
                        let col_element = div()
                            // Fixed size along the grid axis, stretch on the cross axis.
                            .when(is_rows, |d| d.h(px(pixel_size)).w_full())
                            .when(!is_rows, |d| d.w(px(pixel_size)).h_full())
                            .flex_shrink_0()
                            .relative()
                            .child(
                                AnyView::from(col).cached(StyleRefinement::default().size_full()),
                            )
                            // Accent ring drawn as a non-occluding overlay so it adds no
                            // layout shift and does not intercept clicks on the panel.
                            .when(is_hovered, |d| {
                                d.child(
                                    div()
                                        .absolute()
                                        .inset_0()
                                        .border_2()
                                        .border_color(rgb(ring_color))
                                        .rounded(px(4.0)),
                                )
                            })
                            .into_any_element();

                        inner.push(col_element);

                        // Add divider after each project except the last
                        if i + 1 < span_end {
                            let min_col_width =
                                settings_entity(cx).read(cx).settings.min_column_width;
                            let divider = render_project_divider(
                                self.window_id,
                                self.workspace.clone(),
                                i,
                                visible_projects.clone(),
                                container_bounds.clone(),
                                chrome,
                                &self.active_drag,
                                min_col_width,
                                is_rows,
                                cx,
                            );
                            inner.push(divider.into_any_element());
                        }
                    }
                }
                match caption {
                    None => elements.extend(inner),
                    Some(column) => {
                        let lane_t = theme(cx);
                        let accent = match column.as_ref().map_or(no_status_color, |c| c.color) {
                            okena_core::theme::FolderColor::Default => None,
                            color => Some(lane_t.get_folder_color(color)),
                        };
                        let edge = accent.unwrap_or(lane_t.text_muted);
                        let label =
                            okena_workspace::status_board::caption_label(&column).to_uppercase();
                        // GPUI cannot rotate text, so the name stands letter
                        // by letter down the spine; a space is a short gap.
                        // Grapheme clusters keep accents and emoji whole.
                        let letters = label.graphemes(true).map(|g| {
                            if g.chars().all(char::is_whitespace) {
                                div().h(px(4.0)).into_any_element()
                            } else {
                                // Full-width cell, centred text: every glyph
                                // shares one axis instead of each box
                                // centring on its own width.
                                div()
                                    .w_full()
                                    .text_center()
                                    .child(g.to_string())
                                    .into_any_element()
                            }
                        });
                        // The label sits out of flow: in a rows grid the
                        // lane's height must come from its rows alone (as
                        // `GridLayout` counts it), never from a long name.
                        let spine = div()
                            .relative()
                            .w(px(LANE_SPINE_WIDTH))
                            .flex_shrink_0()
                            .flex()
                            .justify_between()
                            .overflow_hidden()
                            .bg(rgb(crate::ui::tint_color(lane_t.bg_primary, edge, 0.12)))
                            .child(div().w(px(2.0)).h_full().flex_shrink_0().bg(rgb(edge)))
                            .child(
                                div()
                                    .absolute()
                                    .top_0()
                                    .bottom_0()
                                    .left(px(2.0))
                                    .right(px(1.0))
                                    .flex()
                                    .flex_col()
                                    .items_center()
                                    .pt(px(8.0))
                                    .gap(px(6.0))
                                    .overflow_hidden()
                                    .text_size(ui_text_xs(cx))
                                    // Monospace: equal advances keep the
                                    // stacked letters on one straight axis.
                                    .font_family("JetBrains Mono")
                                    .child(
                                        div()
                                            .w_full()
                                            .text_center()
                                            .text_color(rgb(lane_t.text_muted))
                                            .child(span_len.to_string()),
                                    )
                                    .child(
                                        div()
                                            .w_full()
                                            .flex()
                                            .flex_col()
                                            .items_center()
                                            .line_height(relative(1.05))
                                            .font_weight(FontWeight::SEMIBOLD)
                                            .text_color(
                                                rgb(accent.unwrap_or(lane_t.text_secondary)),
                                            )
                                            .children(letters),
                                    ),
                            )
                            .child(
                                div()
                                    .w(px(1.0))
                                    .h_full()
                                    .flex_shrink_0()
                                    .bg(rgb(lane_t.border)),
                            );
                        if is_rows && span_index > 0 {
                            elements.push(
                                div()
                                    .h(px(LANE_SEPARATOR))
                                    .w_full()
                                    .flex_shrink_0()
                                    .bg(rgb(lane_t.border))
                                    .into_any_element(),
                            );
                        }
                        elements.push(
                            div()
                                .flex()
                                .flex_shrink_0()
                                .when(is_rows, |d| d.w_full())
                                .when(!is_rows, |d| d.h_full())
                                .child(spine)
                                .child(
                                    div()
                                        .flex()
                                        .flex_1()
                                        .min_h_0()
                                        .min_w_0()
                                        .when(is_rows, |d| d.flex_col())
                                        .children(inner),
                                )
                                .into_any_element(),
                        );
                    }
                }
            }
        }

        let t = theme(cx);
        let scroll_handle = self.projects_scroll_handle.clone();
        let scrollbar_color = rgb(t.scrollbar);

        let scroll_handle_for_wheel = self.projects_scroll_handle.clone();

        div()
            .id("projects-grid-wrapper")
            .flex_1()
            .h_full()
            .min_w_0()
            .min_h_0()
            // Clip overflow along the grid axis; the scrollbar drives it.
            .when(is_rows, |d| d.overflow_y_hidden())
            .when(!is_rows, |d| d.overflow_x_hidden())
            .relative()
            // Scroll the project grid along its axis. Columns scroll
            // horizontally (shift+wheel or native horizontal wheel); rows
            // scroll vertically with the natural wheel.
            .on_scroll(cx.listener(move |_this, event: &ScrollEvent, _window, cx| {
                let delta = event.delta.pixel_delta(px(17.0));
                let max_offset = scroll_handle_for_wheel.max_offset();
                let current = scroll_handle_for_wheel.offset();
                if is_rows {
                    let amount = if !delta.y.is_zero() { delta.y } else { delta.x };
                    if amount.is_zero() || max_offset.y <= px(2.0) {
                        return;
                    }
                    let new_y = (current.y + amount).clamp(-max_offset.y, px(0.0));
                    scroll_handle_for_wheel.set_offset(point(current.x, new_y));
                } else {
                    let amount = if event.modifiers.shift {
                        if !delta.x.is_zero() { delta.x } else { delta.y }
                    } else if !delta.x.is_zero() {
                        delta.x
                    } else {
                        return;
                    };
                    if max_offset.x <= px(2.0) {
                        return;
                    }
                    let new_x = (current.x + amount).clamp(-max_offset.x, px(0.0));
                    scroll_handle_for_wheel.set_offset(point(new_x, current.y));
                }
                cx.notify();
            }))
            .child(
                div()
                    .id("projects-grid")
                    .size_full()
                    .flex()
                    .when(is_rows, |d| d.flex_col().overflow_y_hidden())
                    .when(!is_rows, |d| d.overflow_x_hidden())
                    .track_scroll(&self.projects_scroll_handle)
                    // Canvas to capture container bounds (updates persistent bounds for next render)
                    .child(
                        canvas(
                            {
                                let container_bounds = container_bounds.clone();
                                let view = cx.entity().downgrade();
                                move |bounds, window, _cx| {
                                    let resized = container_bounds.borrow().size != bounds.size;
                                    *container_bounds.borrow_mut() = bounds;
                                    // Column widths and tile columns derive from
                                    // this size: render once more so a resize
                                    // reflows them.
                                    if resized {
                                        window.on_next_frame(move |_, cx| {
                                            view.update(cx, |_, cx| cx.notify()).ok();
                                        });
                                    }
                                }
                            },
                            |_bounds, _prepaint, _window, _cx| {},
                        )
                        .absolute()
                        .size_full(),
                    )
                    // Mouse handlers are on root div - no need to duplicate here
                    .children(elements),
            )
            // Scrollbar overlay: along the bottom for columns, along the right
            // edge for rows. Drag state (`hscroll_*`) is axis-agnostic since
            // only one orientation is active at a time.
            .child({
                let hscroll_bounds = self.hscroll_bounds.clone();
                div()
                    .id("grid-scrollbar")
                    .absolute()
                    .when(is_rows, |d| d.top_0().bottom_0().right_0().w(px(6.0)))
                    .when(!is_rows, |d| d.bottom_0().left_0().right_0().h(px(6.0)))
                    .cursor(CursorStyle::Arrow)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, event: &MouseDownEvent, _window, cx| {
                            let max_offset = this.projects_scroll_handle.max_offset();
                            let max = if is_rows { max_offset.y } else { max_offset.x };
                            if max <= px(2.0) {
                                return;
                            }
                            this.hscroll_dragging = true;
                            // Jump to clicked position
                            if let Some(bounds) = *this.hscroll_bounds.borrow() {
                                let (track, origin, pos) = if is_rows {
                                    (
                                        f32::from(bounds.size.height),
                                        f32::from(bounds.origin.y),
                                        f32::from(event.position.y),
                                    )
                                } else {
                                    (
                                        f32::from(bounds.size.width),
                                        f32::from(bounds.origin.x),
                                        f32::from(event.position.x),
                                    )
                                };
                                let ratio = ((pos - origin) / track).clamp(0.0, 1.0);
                                let new = -ratio * f32::from(max);
                                let off = if is_rows {
                                    point(px(0.0), px(new))
                                } else {
                                    point(px(new), px(0.0))
                                };
                                this.projects_scroll_handle.set_offset(off);
                            }
                            cx.notify();
                        }),
                    )
                    .on_mouse_move(
                        cx.listener(move |this, event: &MouseMoveEvent, _window, cx| {
                            if !this.hscroll_dragging {
                                return;
                            }
                            let max_offset = this.projects_scroll_handle.max_offset();
                            let max = if is_rows { max_offset.y } else { max_offset.x };
                            if max <= px(2.0) {
                                return;
                            }
                            if let Some(bounds) = *this.hscroll_bounds.borrow() {
                                let (track, origin, pos) = if is_rows {
                                    (
                                        f32::from(bounds.size.height),
                                        f32::from(bounds.origin.y),
                                        f32::from(event.position.y),
                                    )
                                } else {
                                    (
                                        f32::from(bounds.size.width),
                                        f32::from(bounds.origin.x),
                                        f32::from(event.position.x),
                                    )
                                };
                                let ratio = ((pos - origin) / track).clamp(0.0, 1.0);
                                let new = -ratio * f32::from(max);
                                let off = if is_rows {
                                    point(px(0.0), px(new))
                                } else {
                                    point(px(new), px(0.0))
                                };
                                this.projects_scroll_handle.set_offset(off);
                            }
                            cx.notify();
                        }),
                    )
                    .on_mouse_up(
                        MouseButton::Left,
                        cx.listener(|this, _event: &MouseUpEvent, _window, cx| {
                            if this.hscroll_dragging {
                                this.hscroll_dragging = false;
                                cx.notify();
                            }
                        }),
                    )
                    .child(
                        canvas(
                            {
                                let hscroll_bounds = hscroll_bounds.clone();
                                move |bounds, _window, _cx| {
                                    *hscroll_bounds.borrow_mut() = Some(bounds);
                                }
                            },
                            move |bounds, _, window, _cx| {
                                let max_scroll = scroll_handle.max_offset();
                                let max = if is_rows { max_scroll.y } else { max_scroll.x };
                                if max <= px(2.0) {
                                    return;
                                }
                                let offset = scroll_handle.offset();
                                let off = if is_rows { offset.y } else { offset.x };
                                let track = if is_rows {
                                    f32::from(bounds.size.height)
                                } else {
                                    f32::from(bounds.size.width)
                                };
                                let content = track + f32::from(max);
                                let thumb = (track / content * track).max(30.0);
                                let scroll_ratio = f32::from(-off) / f32::from(max);
                                let thumb_pos = scroll_ratio * (track - thumb);

                                let thumb_bounds = if is_rows {
                                    Bounds {
                                        origin: point(
                                            bounds.origin.x + px(1.0),
                                            bounds.origin.y + px(thumb_pos),
                                        ),
                                        size: size(px(4.0), px(thumb)),
                                    }
                                } else {
                                    Bounds {
                                        origin: point(
                                            bounds.origin.x + px(thumb_pos),
                                            bounds.origin.y + px(1.0),
                                        ),
                                        size: size(px(thumb), px(4.0)),
                                    }
                                };
                                window.paint_quad(
                                    fill(thumb_bounds, scrollbar_color).corner_radii(px(2.0)),
                                );
                            },
                        )
                        .size_full(),
                    )
            })
            .into_any_element()
    }
}

fn format_native_title(enabled: bool, name: Option<String>) -> String {
    match (enabled, name) {
        (true, Some(name)) => format!("{name} – Okena"),
        _ => "Okena".to_string(),
    }
}

impl WindowView {
    /// Hand the keyboard back to the window when what holds it is no longer
    /// drawn.
    ///
    /// Leaving the grid for the Projects page or a harness page stops drawing
    /// the terminal that had the keyboard, but GPUI keeps it focused. A
    /// keystroke then goes to the outermost view, which is not this one, so
    /// none of the window's shortcuts (Cmd+P, Cmd+K Cmd+G, …) fire. The
    /// terminal takes the keyboard back by itself when it is drawn again.
    ///
    /// Checked a frame later, against the frame this render belongs to: an
    /// element focused just now (a dialog's input, say) is not in the last
    /// frame yet, and must not lose the keyboard for that.
    fn repair_stale_focus(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let Some(focused) = window.focused(cx) else {
            return;
        };
        if self.focus_check_queued || focused.is_rendered(window) {
            return;
        }
        self.focus_check_queued = true;
        let root = self.focus_handle.clone();
        let view = cx.entity().downgrade();
        window.on_next_frame(move |window, cx| {
            let _ = view.update(cx, |this, _| this.focus_check_queued = false);
            if window
                .focused(cx)
                .is_some_and(|now| now == focused && !now.is_rendered(window))
            {
                window.focus(&root, cx);
            }
        });
    }

    pub(super) fn sync_native_window_title(&mut self, window: &mut Window, cx: &Context<Self>) {
        let title = self.native_window_title(cx);
        if title != self.last_native_title {
            window.set_window_title(&title);
            self.last_native_title = title;
        }
    }

    pub(super) fn native_window_title(&self, cx: &Context<Self>) -> String {
        let enabled = settings_entity(cx)
            .read(cx)
            .settings
            .show_active_terminal_title;
        let name = enabled
            .then(|| {
                let (project_id, id) = self.focused_terminal_id(cx)?;
                let ws = self.workspace.read(cx);
                let project = ws.project(&project_id)?;
                let title = self
                    .terminals
                    .lock()
                    .get(&id)
                    .and_then(|terminal| terminal.title());
                Some(project.terminal_display_name(&id, title))
            })
            .flatten();
        format_native_title(enabled, name)
    }
}

impl Render for WindowView {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        self.sync_native_window_title(window, cx);
        okena_core::render_probe::chrome_render(okena_core::render_probe::ChromeView::Window);
        let t = theme(cx);
        let pane_move_source = self.pane_move.read(cx).source().cloned();

        // Get overlay visibility state from overlay manager
        let om = self.overlay_manager.read(cx);
        let has_context_menu = om.has_context_menu();
        let has_folder_context_menu = om.has_folder_context_menu();
        let has_remote_context_menu = om.has_remote_context_menu();
        let has_terminal_menu = om.has_terminal_menu();
        let has_tab_context_menu = om.has_tab_context_menu();
        let has_send_composer = om.has_send_composer();
        let has_worktree_list = om.has_worktree_list();
        let has_color_picker = om.has_color_picker();
        let has_status_picker = om.has_status_picker();

        // Get active drag for global mouse handling
        let active_drag = self.active_drag.clone();
        let workspace = self.workspace.clone();

        // Capture sidebar state for mouse move handler
        let sidebar_auto_hide = self.sidebar_ctrl.is_auto_hide();
        let sidebar_hover_shown = self.sidebar_ctrl.is_hover_shown();
        let current_sidebar_width = self.sidebar_ctrl.current_width();

        // Clone overlay_manager for action handlers
        let overlay_manager = self.overlay_manager.clone();

        let focus_handle = self.focus_handle.clone();

        // Focus root if nothing else is focused (allows global keybindings to work)
        if window.focused(cx).is_none() {
            window.focus(&focus_handle, cx);
        } else {
            self.repair_stale_focus(window, cx);
        }

        div()
            .id("root")
            .size_full()
            .font_family(okena_ui::tokens::ui_font_family(cx))
            .relative()
            .flex()
            .flex_col()
            .bg(rgb(t.bg_primary))
            .track_focus(&focus_handle)
            // A context of its own, so a binding that is scoped by what it is
            // *not* in — the island's `!TerminalPane` — has something to
            // match when nothing below the window carries one.
            .key_context(WINDOW_CONTEXT)
            .on_action(cx.listener(
                |this, _: &okena_views_terminal::actions::Cancel, _window, cx| {
                    if this.pane_move.read(cx).source().is_some() {
                        this.pane_move.update(cx, |state, cx| state.cancel(cx));
                        cx.stop_propagation();
                    }
                },
            ))
            // Global mouse move handler for resize and auto-hide
            .on_mouse_move(cx.listener({
                let active_drag = active_drag.clone();
                let workspace = workspace.clone();
                move |this, event: &MouseMoveEvent, window, cx| {
                    // Handle resize drag
                    if let Some(ref state) = *active_drag.borrow() {
                        match state {
                            DragState::Sidebar => {
                                // Handle sidebar resize
                                let new_width = f32::from(event.position.x);
                                this.sidebar_ctrl.set_width(new_width);
                                // Persist through global SettingsState (debounced)
                                let width = this.sidebar_ctrl.width();
                                settings_entity(cx)
                                    .update(cx, |s, cx| s.set_sidebar_width(width, cx));
                                cx.notify();
                            }
                            DragState::ServicePanel {
                                project_id,
                                initial_mouse_y,
                                initial_height,
                            } => {
                                // Dragging up increases height, dragging down decreases
                                let delta = initial_mouse_y - f32::from(event.position.y);
                                let new_height = initial_height + delta;
                                let project_id = project_id.clone();
                                if let Some(col) = this.project_columns.get(&project_id).cloned() {
                                    col.update(cx, |col, cx| {
                                        col.set_service_panel_height(new_height, cx);
                                    });
                                }
                            }
                            DragState::HarnessLane {
                                initial_mouse_x,
                                initial_fraction,
                                total_width,
                            } => {
                                // Computed from the gesture's origin rather
                                // than per-frame deltas, which drift over a
                                // long drag.
                                if *total_width > 0.0 {
                                    let delta = f32::from(event.position.x) - initial_mouse_x;
                                    let fraction = initial_fraction + delta / total_width;
                                    if let Some(pane) = this.active_harness_pane(cx) {
                                        pane.update(cx, |pane, cx| {
                                            pane.set_lane_fraction(fraction, cx);
                                        });
                                    }
                                }
                            }
                            DragState::HookPanel {
                                project_id,
                                initial_mouse_y,
                                initial_height,
                            } => {
                                let delta = initial_mouse_y - f32::from(event.position.y);
                                let new_height = initial_height + delta;
                                let project_id = project_id.clone();
                                if let Some(col) = this.project_columns.get(&project_id).cloned() {
                                    col.update(cx, |col, cx| {
                                        col.set_hook_panel_height(new_height, cx);
                                    });
                                }
                            }
                            _ => {
                                // Handle split and project column resize
                                compute_resize(
                                    this.window_id,
                                    event.position,
                                    state,
                                    &workspace,
                                    cx,
                                );
                                // Bypass all .cached() views so terminal elements
                                // repaint with new bounds during drag.
                                window.refresh();
                            }
                        }
                    }

                    // Handle auto-hide: check if mouse left the sidebar area
                    if sidebar_auto_hide && sidebar_hover_shown {
                        // Add small margin for smoother interaction
                        let hide_threshold = current_sidebar_width + 10.0;
                        if f32::from(event.position.x) > hide_threshold {
                            this.hide_sidebar_on_leave(cx);
                        }
                    }
                }
            }))
            // Global mouse up handler to end resize (registered via window event
            // to reliably fire regardless of which child element the cursor is over)
            .child(
                canvas(|_bounds, _window, _cx| {}, {
                    let active_drag = active_drag.clone();
                    let terminals = self.terminals.clone();
                    let workspace = workspace.clone();
                    let window_id = self.window_id;
                    let focus_manager = self.focus_manager.clone();
                    let remote_manager = self.remote_manager.clone();
                    move |_bounds, _prepaint, window, _cx| {
                        let active_drag = active_drag.clone();
                        let terminals = terminals.clone();
                        let workspace = workspace.clone();
                        let focus_manager = focus_manager.clone();
                        let remote_manager = remote_manager.clone();
                        window.on_mouse_event(move |e: &MouseUpEvent, phase, _window, cx| {
                            if phase == DispatchPhase::Bubble && e.button == MouseButton::Left {
                                // Snapshot the dragged split's coordinates before
                                // clearing the drag, so we can commit its final
                                // sizes to the daemon below.
                                let split_drag = match &*active_drag.borrow() {
                                    Some(DragState::Split {
                                        project_id,
                                        layout_path,
                                        ..
                                    }) => Some((project_id.clone(), layout_path.clone())),
                                    _ => None,
                                };
                                let was_dragging = active_drag.borrow().is_some();
                                *active_drag.borrow_mut() = None;

                                if was_dragging {
                                    let terminals_guard = terminals.lock();
                                    for terminal in terminals_guard.values() {
                                        terminal.flush_pending_resize();
                                    }
                                }

                                // Commit the final split sizes to the daemon. The
                                // drag only updated the local mirror (ui_only
                                // notify); without this the dragged ratios persist
                                // nowhere and revert on reconnect / restart /
                                // second client.
                                if let Some((project_id, layout_path)) = split_drag {
                                    let final_sizes = workspace
                                        .read(cx)
                                        .project(&project_id)
                                        .and_then(|p| p.layout.as_ref())
                                        .and_then(|layout| layout.get_at_path(&layout_path))
                                        .and_then(|node| match node {
                                            okena_workspace::state::LayoutNode::Split {
                                                sizes,
                                                ..
                                            } => Some(sizes.clone()),
                                            _ => None,
                                        });
                                    if let Some(sizes) = final_sizes
                                        && let Some(dispatcher) =
                                            crate::action_dispatch::dispatcher_for_project(
                                                &project_id,
                                                window_id,
                                                &workspace,
                                                &focus_manager,
                                                &remote_manager,
                                                cx,
                                            )
                                    {
                                        dispatcher.commit_split_sizes(
                                            &project_id,
                                            &layout_path,
                                            sizes,
                                            cx,
                                        );
                                    }
                                }
                            }
                        });
                    }
                })
                .absolute()
                .size_full(),
            )
            // Handle sidebar toggle action from title bar
            .on_action(cx.listener(|this, _: &ToggleSidebar, _window, cx| {
                this.toggle_sidebar(cx);
            }))
            // Handle toggle sidebar auto-hide action
            .on_action(cx.listener(|this, _: &ToggleSidebarAutoHide, _window, cx| {
                this.toggle_sidebar_auto_hide(cx);
            }))
            // Handle clear focus action (show all projects)
            .on_action(cx.listener(|this, _: &ClearFocus, _window, cx| {
                let window_id = this.window_id;
                let workspace = this.workspace.clone();
                this.focus_manager.update(cx, |fm, cx| {
                    workspace.update(cx, |ws, cx| {
                        ws.set_focused_project(fm, window_id, None, cx);
                        ws.set_folder_filter(window_id, None, cx);
                    });
                    cx.notify();
                });
            }))
            // Toggle focus on the active terminal's project (zoom in / zoom out)
            .on_action(cx.listener(|this, _: &FocusActiveProject, _window, cx| {
                let is_focused = this.focus_manager.read(cx).focused_project_id().is_some();
                if is_focused {
                    let window_id = this.window_id;
                    let workspace = this.workspace.clone();
                    this.focus_manager.update(cx, |fm, cx| {
                        workspace.update(cx, |ws, cx| {
                            ws.set_focused_project(fm, window_id, None, cx);
                            ws.set_folder_filter(window_id, None, cx);
                        });
                        cx.notify();
                    });
                } else {
                    let project_id = this
                        .focus_manager
                        .read(cx)
                        .focused_terminal_state()
                        .map(|state| state.project_id);
                    if let Some(project_id) = project_id {
                        let window_id = this.window_id;
                        let workspace = this.workspace.clone();
                        this.focus_manager.update(cx, |fm, cx| {
                            workspace.update(cx, |ws, cx| {
                                ws.set_focused_project(fm, window_id, Some(project_id), cx);
                            });
                            cx.notify();
                        });
                    } else {
                        // Nothing has the keyboard, so there is nothing to
                        // say which card is meant: say so, not nothing.
                        crate::views::panels::toast::ToastManager::info(
                            "Click into a project or agent first, then expand it",
                            cx,
                        );
                    }
                }
            }))
            // Handle show branch switcher action (cmd-alt-b)
            .on_action(cx.listener(|this, _: &ShowBranchSwitcher, window, cx| {
                // Resolve the project that owns the focused terminal (falls
                // back to the explicitly-focused project for projects without
                // any terminal yet).
                if let Some(col) = this.focused_project_column(cx) {
                    col.update(cx, |col, cx| col.show_branch_picker(window, cx));
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleInfoPanel, _window, cx| {
                if let Some(col) = this.focused_project_column(cx) {
                    col.update(cx, |col, cx| col.toggle_info_panel(cx));
                }
            }))
            .on_action(cx.listener(|this, _: &ToggleInfoPanelExpanded, _window, cx| {
                if let Some(col) = this.focused_project_column(cx) {
                    col.update(cx, |col, cx| col.toggle_info_expanded(cx));
                }
            }))
            // Switching what the main area shows, and between agents.
            .on_action(cx.listener(|this, _: &crate::keybindings::ShowHome, _window, cx| {
                this.show_main_view(
                    MainView::Harness(okena_core::harness::HarnessSection::Home),
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &crate::keybindings::ShowLibrary, _window, cx| {
                this.show_main_view(
                    MainView::Harness(okena_core::harness::HarnessSection::Library),
                    cx,
                );
            }))
            .on_action(cx.listener(
                |this, _: &crate::keybindings::ShowAgentsOverview, _window, cx| {
                    this.show_main_view(MainView::Agents, cx);
                },
            ))
            .on_action(cx.listener(
                |this, _: &crate::keybindings::ShowProjectsOverview, _window, cx| {
                    this.show_main_view(MainView::Projects, cx);
                },
            ))
            .on_action(cx.listener(|this, _: &crate::keybindings::NextView, _window, cx| {
                this.step_main_view(1, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::keybindings::PreviousView, _window, cx| {
                this.step_main_view(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::keybindings::NextAgent, _window, cx| {
                this.step_agent(1, false, cx);
            }))
            .on_action(cx.listener(|this, _: &crate::keybindings::PreviousAgent, _window, cx| {
                this.step_agent(-1, false, cx);
            }))
            .on_action(cx.listener(
                |this, _: &crate::keybindings::NextWaitingAgent, _window, cx| {
                    this.step_agent(1, true, cx);
                },
            ))
            .on_action(cx.listener(
                |this, _: &crate::keybindings::ToggleActiveAgents, _window, cx| {
                    this.toggle_active_agents(cx);
                },
            ))
            // The focused agent session's controls.
            .on_action(cx.listener(|this, _: &crate::keybindings::RestartAgentSession, window, cx| {
                this.run_session_command(
                    crate::views::agent_session::SessionCommand::Restart,
                    window,
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &crate::keybindings::StartAgentSessionFresh, window, cx| {
                this.run_session_command(
                    crate::views::agent_session::SessionCommand::StartFresh,
                    window,
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &crate::keybindings::StopAgentSession, window, cx| {
                this.run_session_command(
                    crate::views::agent_session::SessionCommand::Stop,
                    window,
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &crate::keybindings::CloseAgentSession, window, cx| {
                this.run_session_command(
                    crate::views::agent_session::SessionCommand::Close,
                    window,
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &crate::keybindings::DeleteAgentSession, window, cx| {
                this.run_session_command(
                    crate::views::agent_session::SessionCommand::Delete,
                    window,
                    cx,
                );
            }))
            .on_action(cx.listener(|this, _: &crate::keybindings::OpenAgentStudio, window, cx| {
                this.run_session_command(
                    crate::views::agent_session::SessionCommand::OpenStudio,
                    window,
                    cx,
                );
            }))
            // Handle equalize layout action
            .on_action(cx.listener(|this, _: &EqualizeLayout, _window, cx| {
                let fm = this.focus_manager.read(cx).clone();
                let window_id = this.window_id;
                this.workspace.update(cx, |ws, cx| {
                    // Clear custom column sizes in THIS window → equal distribution
                    // across the current viewport (weights *and* pixel scale).
                    ws.data.clear_project_sizes(window_id);
                    // Equalize pane sizes in the focused terminal's parent split
                    ws.equalize_focused_split(&fm, cx);
                });
            }))
            // Cycle this window's project layout (columns → rows → grid).
            // Per-window setting persisted on WindowState; sizing percentages
            // carry over unchanged across every switch.
            // Open or close the page's search island.
            .on_action(cx.listener(|this, _: &ToggleOverviewSearch, window, cx| {
                this.toggle_overview_search(window, cx);
            }))
            // Cmd/Ctrl+F outside a terminal: the cursor goes to the island.
            .on_action(cx.listener(|this, _: &FocusIslandSearch, window, cx| {
                this.focus_island_search(window, cx);
            }))
            .on_action(cx.listener(|this, _: &ToggleProjectLayout, _window, cx| {
                let window_id = this.window_id;
                this.workspace.update(cx, |ws, cx| {
                    ws.toggle_grid_layout_mode(window_id, cx);
                });
            }))
            .on_action(cx.listener(
                |this, action: &crate::keybindings::RunStartPageCommand, _, cx| {
                    this.run_start_page_command_shortcut(&action.shortcut, cx);
                },
            ))
            // Start the first terminal in a project that has none — the
            // keyboard equivalent of the empty state's "Start Terminal" button.
            //
            // `AddTab` is normally handled by the focused TerminalPane; this
            // only runs when the focused project has no pane to handle it,
            // which is exactly the case the pane-scoped binding cannot reach. A
            // project WITH a layout falls through untouched, so an open modal
            // (which owns the keyboard while leaving a project focused) can't
            // spawn terminals behind itself either.
            .on_action(cx.listener(|this, _: &AddTab, _window, cx| {
                if this.focus_manager.read(cx).is_modal() {
                    return;
                }
                let project_id = {
                    let fm = this.focus_manager.read(cx);
                    fm.focused_terminal_state()
                        .map(|state| state.project_id)
                        .or_else(|| fm.focused_project_id().map(String::from))
                };
                let Some(project_id) = project_id else { return };
                if this
                    .workspace
                    .read(cx)
                    .project(&project_id)
                    .is_none_or(|p| p.layout.is_some())
                {
                    return;
                }
                if let Some(dispatcher) = this.dispatcher_for_project(&project_id, cx) {
                    dispatcher.dispatch(
                        okena_core::api::ActionRequest::CreateTerminal {
                            start_page: false,
                            project_id,
                        },
                        cx,
                    );
                }
            }))
            // Hide the active project from this window's overview — the
            // keyboard route to the eye toggle in the project header. Scoped to
            // this window, like every other visibility toggle. Resolving the
            // target the same way the branch switcher does keeps it usable in a
            // project that has no terminal yet.
            //
            // Only ever hides in practice: the shortcut acts on the project you
            // are in, and once it's hidden focus has moved elsewhere. Bringing
            // one back is the project switcher's job (Cmd+E, Space).
            .on_action(
                cx.listener(|this, _: &ToggleProjectVisibility, _window, cx| {
                    let project_id = {
                        let fm = this.focus_manager.read(cx);
                        fm.focused_terminal_state()
                            .map(|state| state.project_id)
                            .or_else(|| fm.focused_project_id().map(String::from))
                    };
                    if let Some(project_id) = project_id {
                        let window_id = this.window_id;
                        let workspace = this.workspace.clone();
                        this.focus_manager.update(cx, |fm, cx| {
                            workspace.update(cx, |ws, cx| {
                                ws.toggle_project_overview_visibility(
                                    fm,
                                    window_id,
                                    &project_id,
                                    cx,
                                );
                            });
                            cx.notify();
                        });
                    }
                }),
            )
            // Spawn a new extra window onto the workspace. The data-layer
            // mutation pushes a fresh `WindowState` and bumps `data_version`
            // so the auto-save observer fires; the OS window itself opens
            // when the `Okena` observer in `src/app/extras.rs` sees the new
            // `extra_windows` entry.
            //
            // Reads the spawning window's live OS bounds via
            // `window.window_bounds()` and passes them to the wrapper so
            // the data layer seeds the new entry's `os_bounds` with a
            // +30,+30 cascade offset (PRD line 27 + slice 05 cri 2 / 6).
            // Read at action-handler time -- not in the observer -- because
            // the observer fires from a workspace-data context that has no
            // gpui `Window` handle to read bounds from.
            .on_action(cx.listener(|this, _: &NewWindow, window, cx| {
                let bounds = window.window_bounds().get_bounds();
                let spawning_bounds = crate::workspace::state::WindowBounds {
                    origin_x: f32::from(bounds.origin.x),
                    origin_y: f32::from(bounds.origin.y),
                    width: f32::from(bounds.size.width),
                    height: f32::from(bounds.size.height),
                };
                this.workspace.update(cx, |ws, cx| {
                    ws.spawn_extra_window(Some(spawning_bounds), cx);
                });
            }))
            .on_action(
                cx.listener(|this, _: &CloseWindow, window, cx| match this.window_id {
                    crate::workspace::state::WindowId::Main => cx.quit(),
                    extra_id @ crate::workspace::state::WindowId::Extra(_) => {
                        this.workspace.update(cx, |ws, cx| {
                            ws.close_extra_window(extra_id, cx);
                        });
                        window.remove_window();
                    }
                }),
            )
            .on_action(cx.listener(
                |this, _: &crate::keybindings::ExpandActiveProjects, _, cx| {
                    this.request_broker.update(cx, |broker, cx| {
                        broker.push_sidebar_request(
                            okena_workspace::requests::SidebarRequest::SetActiveProjectsExpanded {
                                expanded: true,
                            },
                            cx,
                        );
                    });
                },
            ))
            .on_action(cx.listener(
                |this, _: &crate::keybindings::CollapseActiveProjects, _, cx| {
                    this.request_broker.update(cx, |broker, cx| {
                        broker.push_sidebar_request(
                            okena_workspace::requests::SidebarRequest::SetActiveProjectsExpanded {
                                expanded: false,
                            },
                            cx,
                        );
                    });
                },
            ))
            // Handle focus sidebar action (keyboard navigation)
            .on_action(cx.listener(|this, _: &FocusSidebar, window, cx| {
                // Ensure sidebar is visible
                if !this.sidebar_ctrl.is_open() && !this.sidebar_ctrl.is_hover_shown() {
                    this.toggle_sidebar(cx);
                }
                let current_focus = window.focused(cx);
                let handle = this.sidebar.read(cx).focus_handle().clone();
                this.sidebar.update(cx, |sidebar, cx| {
                    sidebar.saved_focus = current_focus;
                    sidebar.activate_cursor(cx);
                });
                window.focus(&handle, cx);
            }))
            // Handle show keybindings action
            .on_action(cx.listener({
                let overlay_manager = overlay_manager.clone();
                move |_this, _: &ShowKeybindings, _window, cx| {
                    overlay_manager.update(cx, |om, cx| om.toggle_keybindings_help(cx));
                }
            }))
            .on_action(cx.listener({
                let overlay_manager = overlay_manager.clone();
                move |_this, _: &ShowWhatsNew, _window, cx| {
                    overlay_manager.update(cx, |om, cx| om.toggle_whats_new(cx));
                }
            }))
            .on_action(cx.listener({
                let overlay_manager = overlay_manager.clone();
                move |_this, _: &About, _window, cx| {
                    overlay_manager.update(cx, |om, cx| om.toggle_about(cx));
                }
            }))
            // Handle show session manager action
            .on_action(cx.listener({
                let overlay_manager = overlay_manager.clone();
                move |this, _: &ShowSessionManager, _window, cx| match this
                    .local_daemon_action_client(cx)
                {
                    Ok(client) => {
                        overlay_manager.update(cx, |om, cx| om.toggle_session_manager(client, cx))
                    }
                    Err(error) => {
                        crate::views::panels::toast::ToastManager::error(error, cx);
                    }
                }
            }))
            // Handle open harness view action
            .on_action(cx.listener({
                move |this, _: &ShowHarness, _window, cx| {
                    this.show_harness_view(okena_core::harness::HarnessSection::Tasks, cx);
                }
            }))
            // Spaces: cycle, and jump to the Nth. The daemon owns which space
            // is showing, so each of these asks and the answer comes back on
            // the next snapshot — the same path a click on a dot takes.
            .on_action(cx.listener(|this, _: &NextSpace, _window, cx| {
                this.step_space(1, cx);
            }))
            .on_action(cx.listener(|this, _: &PreviousSpace, _window, cx| {
                this.step_space(-1, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToSpace1, _window, cx| {
                this.switch_to_nth_space(1, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToSpace2, _window, cx| {
                this.switch_to_nth_space(2, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToSpace3, _window, cx| {
                this.switch_to_nth_space(3, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToSpace4, _window, cx| {
                this.switch_to_nth_space(4, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToSpace5, _window, cx| {
                this.switch_to_nth_space(5, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToSpace6, _window, cx| {
                this.switch_to_nth_space(6, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToSpace7, _window, cx| {
                this.switch_to_nth_space(7, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToSpace8, _window, cx| {
                this.switch_to_nth_space(8, cx);
            }))
            .on_action(cx.listener(|this, _: &SwitchToSpace9, _window, cx| {
                this.switch_to_nth_space(9, cx);
            }))
            // Handle show theme selector action
            .on_action(cx.listener({
                let overlay_manager = overlay_manager.clone();
                move |_this, _: &ShowThemeSelector, _window, cx| {
                    overlay_manager.update(cx, |om, cx| om.toggle_theme_selector(cx));
                }
            }))
            // Handle show command palette action
            .on_action(cx.listener({
                let overlay_manager = overlay_manager.clone();
                move |_this, _: &ShowCommandPalette, _window, cx| {
                    overlay_manager.update(cx, |om, cx| om.toggle_command_palette(cx));
                }
            }))
            .on_action(cx.listener(|this, _: &ShowAgentLauncher, _window, cx| {
                this.toggle_agent_launcher(cx);
            }))
            // Handle show settings panel action
            .on_action(cx.listener({
                let overlay_manager = overlay_manager.clone();
                move |this, _: &ShowSettings, _window, cx| {
                    let endpoint = this.local_daemon_endpoint(cx);
                    let client = this.local_daemon_action_client(cx).ok();
                    overlay_manager.update(cx, |om, cx| om.toggle_settings_panel(endpoint, client, cx));
                }
            }))
            .on_action(cx.listener(
                |this, _: &okena_ext_updater::OpenUpdateSettings, _window, cx| {
                    let endpoint = this.local_daemon_endpoint(cx);
                    let client = this.local_daemon_action_client(cx).ok();
                    this.overlay_manager
                        .update(cx, |om, cx| om.show_update_settings(endpoint, client, cx));
                },
            ))
            // Handle show hook log action
            .on_action(cx.listener({
                let overlay_manager = overlay_manager.clone();
                move |_this, _: &ShowHookLog, _window, cx| {
                    overlay_manager.update(cx, |om, cx| om.toggle_hook_log(cx));
                }
            }))
            // Status lanes: regroup this window's columns by status — the
            // focused family's, or every overview column when nothing is
            // focused.
            .on_action(cx.listener(|this, _: &ToggleStatusLanes, _window, cx| {
                // The binding has no context: with the board off, hand the
                // keystroke on to the focused terminal instead of swallowing it.
                if !okena_ui::board::status_board_enabled(cx) {
                    cx.propagate();
                    return;
                }
                let window_id = this.window_id;
                let focused = this.focus_manager.read(cx).focused_project_id().cloned();
                this.workspace.update(cx, |ws, cx| {
                    ws.toggle_status_lanes_for_view(window_id, focused.as_deref(), cx)
                });
            }))
            // Handle show log console action
            .on_action(cx.listener({
                let overlay_manager = overlay_manager.clone();
                move |_this, _: &ShowLogConsole, _window, cx| {
                    overlay_manager.update(cx, |om, cx| om.toggle_log_console(cx));
                }
            }))
            .on_action(cx.listener({
                let overlay_manager = overlay_manager.clone();
                move |this, _: &ShowAiProxyActivity, _window, cx| {
                    let endpoint = this.local_daemon_endpoint(cx);
                    overlay_manager.update(cx, |om, cx| om.toggle_ai_proxy_activity(endpoint, cx));
                }
            }))
            // Handle show profile manager action
            .on_action(cx.listener({
                let overlay_manager = overlay_manager.clone();
                move |_this, _: &ShowProfileManager, _window, cx| {
                    overlay_manager.update(cx, |om, cx| om.toggle_profile_manager(cx));
                }
            }))
            // Handle restart-daemon action (command palette only; destructive, so
            // no default chord). Shows a confirmation toast before restarting —
            // restarting the daemon ends every terminal session.
            .on_action(cx.listener(|this, _: &RestartDaemon, _window, cx| {
                this.request_restart_daemon(cx);
            }))
            .on_action(
                cx.listener(|_this, _: &okena_ext_updater::RebuildLocal, _window, cx| {
                    cx.emit(super::WindowViewEvent::RebuildLocal);
                }),
            )
            .on_action(cx.listener(
                |_this, _: &okena_ext_updater::RestartLocalBuild, _window, cx| {
                    cx.emit(super::WindowViewEvent::RestartLocalBuild);
                },
            ))
            // Handle show pairing dialog action
            .on_action(cx.listener({
                let overlay_manager = overlay_manager.clone();
                move |this, _: &ShowPairingDialog, _window, cx| {
                    let endpoint = this.local_daemon_endpoint(cx);
                    overlay_manager.update(cx, |om, cx| om.toggle_pairing_dialog(endpoint, cx));
                }
            }))
            // Handle new project action
            .on_action(cx.listener({
                let overlay_manager = overlay_manager.clone();
                move |this, _: &NewProject, _window, cx| {
                    let rm = this.remote_manager.clone();
                    overlay_manager.update(cx, |om, cx| om.toggle_add_project_dialog(rm, None, cx));
                }
            }))
            // Handle open settings file action
            .on_action(cx.listener(|_this, _: &OpenSettingsFile, _window, _cx| {
                open_settings_file();
            }))
            // Handle check for updates action
            .on_action(cx.listener(|_this, _: &CheckForUpdates, _window, cx| {
                if let Some(update_info) = cx.try_global::<okena_ext_updater::GlobalUpdateInfo>() {
                    let info = update_info.0.clone();
                    info.set_status(okena_ext_updater::UpdateStatus::Checking);
                    cx.notify();
                    cx.spawn(async move |this, cx| {
                        match crate::blocking::unblock(okena_ext_updater::daemon_client::request_check).await {
                            Ok(snapshot) => info.apply_snapshot(snapshot),
                            Err(e) => info.set_status(okena_ext_updater::UpdateStatus::Failed {
                                error: e.to_string(),
                            }),
                        }
                        let _ = this.update(cx, |_, cx| cx.notify());
                    })
                    .detach();
                }
            }))
            // Handle install update action (dispatched from status bar)
            .on_action(cx.listener(|this, _: &InstallUpdate, _window, cx| {
                if let Some(update_info) = cx.try_global::<okena_ext_updater::GlobalUpdateInfo>() {
                    let info = update_info.0.clone();
                    if info.snapshot().stable_return {
                        let endpoint = this.local_daemon_endpoint(cx);
                        let client = this.local_daemon_action_client(cx).ok();
                        this.overlay_manager
                            .update(cx, |om, cx| om.show_update_settings(endpoint, client, cx));
                        return;
                    }
                    cx.spawn(async move |this, cx| {
                        match crate::blocking::unblock(okena_ext_updater::daemon_client::request_install).await
                        {
                            Ok(snapshot) => info.apply_snapshot(snapshot),
                            Err(e) => info.set_status(okena_ext_updater::UpdateStatus::Failed {
                                error: e.to_string(),
                            }),
                        }
                        let _ = this.update(cx, |_, cx| cx.notify());
                    })
                    .detach();
                }
            }))
            // Handle toggle pane switcher action
            .on_action(cx.listener(|this, _: &TogglePaneSwitcher, _window, cx| {
                if this.pane_switch_active {
                    this.pane_switch_active = false;
                    this.pane_switcher_entity = None;
                } else {
                    this.pane_switch_active = true;
                    let pane_map = get_pane_map(this.window_id);
                    this.show_pane_switcher(pane_map, cx);
                }
                cx.notify();
            }))
            // Handle create worktree action
            .on_action(cx.listener(|this, _: &CreateWorktree, _window, cx| {
                this.create_worktree_from_focus(cx);
            }))
            // Handle start all services action
            .on_action(cx.listener(|this, _: &StartAllServices, _window, cx| {
                if let Some(ref sm) = this.service_manager {
                    let project_id = this
                        .focus_manager
                        .read(cx)
                        .focused_terminal_state()
                        .map(|f| f.project_id.clone());
                    if let Some(pid) = project_id {
                        let path = sm.read(cx).project_path(&pid).cloned();
                        if let Some(path) = path {
                            sm.update(cx, |sm, cx| sm.start_all(&pid, &path, cx));
                        }
                    }
                }
            }))
            // Handle stop all services action
            .on_action(cx.listener(|this, _: &StopAllServices, _window, cx| {
                if let Some(ref sm) = this.service_manager {
                    let project_id = this
                        .focus_manager
                        .read(cx)
                        .focused_terminal_state()
                        .map(|f| f.project_id.clone());
                    if let Some(pid) = project_id {
                        sm.update(cx, |sm, cx| sm.stop_all(&pid, cx));
                    }
                }
            }))
            .on_action(cx.listener({
                let overlay_manager = overlay_manager.clone();
                move |_this, _: &ShowQuickSwitcher, _window, cx| {
                    overlay_manager.update(cx, |om, cx| om.toggle_quick_switcher(cx));
                }
            }))
            // Handle show file search action
            .on_action(cx.listener(|this, _: &ShowFileSearch, _window, cx| {
                let fm = this.focus_manager.read(cx);
                let ws = this.workspace.read(cx);
                let project_id = fm
                    .focused_terminal_state()
                    .map(|f| f.project_id.clone())
                    .or_else(|| {
                        ws.visible_projects(
                            this.window_id,
                            fm.focused_project_id(),
                            fm.is_focus_individual(),
                        )
                        .first()
                        .map(|p| p.id.clone())
                    });

                if let Some(project_id) = project_id {
                    this.request_broker.update(cx, |broker, cx| {
                        broker.push_overlay_request(
                            OverlayRequest::Project(ProjectOverlay {
                                project_id,
                                kind: ProjectOverlayKind::FileSearch,
                            }),
                            cx,
                        );
                    });
                }
            }))
            // Handle show content search action
            .on_action(cx.listener(|this, _: &ShowContentSearch, _window, cx| {
                let fm = this.focus_manager.read(cx);
                let ws = this.workspace.read(cx);
                let project_id = fm
                    .focused_terminal_state()
                    .map(|f| f.project_id.clone())
                    .or_else(|| {
                        ws.visible_projects(
                            this.window_id,
                            fm.focused_project_id(),
                            fm.is_focus_individual(),
                        )
                        .first()
                        .map(|p| p.id.clone())
                    });

                if let Some(project_id) = project_id {
                    this.request_broker.update(cx, |broker, cx| {
                        broker.push_overlay_request(
                            OverlayRequest::Project(ProjectOverlay {
                                project_id,
                                kind: ProjectOverlayKind::ContentSearch,
                            }),
                            cx,
                        );
                    });
                }
            }))
            // Handle show project switcher action
            .on_action(cx.listener({
                let overlay_manager = overlay_manager.clone();
                move |_this, _: &ShowProjectSwitcher, _window, cx| {
                    overlay_manager.update(cx, |om, cx| om.toggle_project_switcher(cx));
                }
            }))
            // Handle show diff viewer action (from keybinding or command palette - no path data)
            .on_action(cx.listener(|this, _: &ShowDiffViewer, _window, cx| {
                let fm = this.focus_manager.read(cx);
                let ws = this.workspace.read(cx);
                let project_id = fm
                    .focused_terminal_state()
                    .map(|f| f.project_id.clone())
                    .or_else(|| {
                        ws.visible_projects(
                            this.window_id,
                            fm.focused_project_id(),
                            fm.is_focus_individual(),
                        )
                        .first()
                        .map(|p| p.id.clone())
                    });

                if let Some(project_id) = project_id {
                    this.request_broker.update(cx, |broker, cx| {
                        broker.push_overlay_request(
                            OverlayRequest::Project(ProjectOverlay {
                                project_id,
                                kind: ProjectOverlayKind::DiffViewer {
                                    file: None,
                                    mode: None,
                                    commit_message: None,
                                    commits: None,
                                    commit_index: None,
                                },
                            }),
                            cx,
                        );
                    });
                }
            }))
            // Review the focused project's branch against its base (three-dot
            // BranchCompare). Falls back to the working-tree diff when there's
            // no resolvable base (on the default branch) or for remote projects.
            .on_action(cx.listener(|this, _: &ReviewChanges, _window, cx| {
                let target = {
                    let fm = this.focus_manager.read(cx);
                    let ws = this.workspace.read(cx);
                    let project_id = fm
                        .focused_terminal_state()
                        .map(|f| f.project_id.clone())
                        .or_else(|| {
                            ws.visible_projects(
                                this.window_id,
                                fm.focused_project_id(),
                                fm.is_focus_individual(),
                            )
                            .first()
                            .map(|p| p.id.clone())
                        });
                    project_id.and_then(|pid| {
                        let review_base = ws
                            .remote_snapshot(&pid)
                            .and_then(|s| s.git_status.as_ref())
                            .and_then(|g| g.review_base.clone());
                        ws.projects()
                            .iter()
                            .any(|p| p.id == pid)
                            .then_some((pid, review_base))
                    })
                };

                let Some((project_id, review_base)) = target else {
                    return;
                };

                // The base comes over the wire (`ApiGitStatus.review_base`) —
                // the daemon owns the repo, and on a genuinely remote one the
                // path isn't on this machine to resolve against anyway.
                let mode = review_base.map(|base| crate::git::DiffMode::BranchCompare {
                    base,
                    head: "HEAD".to_string(),
                });

                this.request_broker.update(cx, |broker, cx| {
                    broker.push_overlay_request(
                        OverlayRequest::Project(ProjectOverlay {
                            project_id,
                            kind: ProjectOverlayKind::DiffViewer {
                                file: None,
                                mode,
                                commit_message: None,
                                commits: None,
                                commit_index: None,
                            },
                        }),
                        cx,
                    );
                });
            }))
            // Title bar at the top (with window controls)
            // On macOS fullscreen: hide title bar completely (traffic lights auto-hide)
            // On macOS non-fullscreen: show minimal title bar for traffic lights
            // On other platforms: show full title bar
            .when(!cfg!(target_os = "macos") || !window.is_fullscreen(), |d| {
                d.child(
                    AnyView::from(self.title_bar.clone()).cached(
                        StyleRefinement::default()
                            .h(TITLE_BAR_HEIGHT)
                            .w_full()
                            .flex_shrink_0(),
                    ),
                )
            })
            // Main content area
            .child(
                // Content below title bar
                div()
                    .flex_1()
                    .flex()
                    .min_h_0()
                    .min_w_0()
                    .relative()
                    // Auto-hide hover zone (invisible strip on the left edge)
                    .when(
                        self.sidebar_ctrl.is_auto_hide()
                            && !self.sidebar_ctrl.is_open()
                            && !self.sidebar_ctrl.is_hover_shown(),
                        |d| {
                            d.child(
                                div()
                                    .id("sidebar-hover-zone")
                                    .absolute()
                                    .left_0()
                                    .top_0()
                                    .h_full()
                                    .w(px(8.0))
                                    .hover(|s| s.cursor_pointer())
                                    .on_mouse_down(
                                        MouseButton::Left,
                                        cx.listener(|this, _, _window, cx| {
                                            this.show_sidebar_on_hover(cx);
                                        }),
                                    )
                                    .on_mouse_move(cx.listener(|this, _, _window, cx| {
                                        this.show_sidebar_on_hover(cx);
                                    })),
                            )
                        },
                    )
                    .child(
                        // Sidebar container
                        {
                            let sidebar_width = self.sidebar_ctrl.current_width();
                            let configured_width = self.sidebar_ctrl.width();
                            let show_sidebar = self.sidebar_ctrl.should_render();

                            div()
                                .id("sidebar-container")
                                .h_full()
                                .w(px(sidebar_width))
                                .overflow_hidden()
                                .flex_shrink_0()
                                .when(show_sidebar, |d| {
                                    d.child(
                                        div().w(px(configured_width)).h_full().child(
                                            AnyView::from(self.sidebar.clone())
                                                .cached(StyleRefinement::default().size_full()),
                                        ),
                                    )
                                })
                        },
                    )
                    // Sidebar resize divider (only when sidebar is visible)
                    .when(self.sidebar_ctrl.should_render(), |d| {
                        d.child(render_sidebar_divider(&self.active_drag, cx))
                    })
                    .child(
                        // Main area
                        div()
                            .id("main-area")
                            .flex_1()
                            .flex()
                            .flex_col()
                            .min_h_0()
                            .min_w_0()
                            .child(
                                // Either the terminal workspace or the active
                                // harness view — one or the other fills the
                                // main area, never both.
                                div()
                                    .id("projects-container")
                                    .flex_1()
                                    .min_h_0()
                                    .min_w_0()
                                    .flex()
                                    .flex_row()
                                    .map(|d| match self.active_harness_pane(cx) {
                                        // The studio covers whatever is
                                        // under it, and gives it back on
                                        // close.
                                        _ if let Some(studio) = self.agent_studio.clone() => {
                                            if std::mem::take(&mut self.focus_agent_studio) {
                                                let handle = studio.read(cx).focus_handle().clone();
                                                window.focus(&handle, cx);
                                            }
                                            d.child(studio)
                                        }
                                        Some(pane) => d.child(pane),
                                        None if let Some(pane) = self.active_extension_pane(cx) => {
                                            d.child(pane)
                                        }
                                        None if let Some(page) = self.active_extensions_page(cx) => {
                                            d.child(page)
                                        }
                                        // A project's or session's context
                                        // lives in its own column, behind the
                                        // header's info toggle — not in a
                                        // second panel repeating the same
                                        // thing. How every column is arranged
                                        // and what it opens on are picked from
                                        // the footer. The one thing under the
                                        // grid is the overview's search
                                        // island: narrowing it is not a
                                        // setting.
                                        None => d.child(self.render_projects_grid(cx)),
                                    }),
                            ),
                    ),
            )
            // Status bar at the bottom
            .child(
                AnyView::from(self.status_bar.clone())
                    .cached(StyleRefinement::default().h(STATUS_BAR_HEIGHT).w_full()),
            )
            // App menu dropdown (renders on top of everything, not on macOS where native menu is used)
            .when(
                !cfg!(target_os = "macos") && self.title_bar.read(cx).is_menu_open(),
                |d| {
                    d.child(
                        self.title_bar
                            .update(cx, |tb, cx| tb.render_menu(window, cx)),
                    )
                },
            )
            // Color picker popover (positioned popup, rendered at root for full-window backdrop)
            .when(has_color_picker, |d| {
                d.children(self.overlay_manager.read(cx).render_color_picker())
            })
            .when(has_status_picker, |d| {
                d.children(self.overlay_manager.read(cx).render_status_picker())
            })
            // Worktree list popover (positioned popup, rendered at root for full-window backdrop)
            .when(has_worktree_list, |d| {
                d.children(self.overlay_manager.read(cx).render_worktree_list())
            })
            // Context menu overlay (positioned popup, separate from modals)
            .when(has_context_menu, |d| {
                d.children(self.overlay_manager.read(cx).render_context_menu())
            })
            // Folder context menu overlay (positioned popup, separate from modals)
            .when(has_folder_context_menu, |d| {
                d.children(self.overlay_manager.read(cx).render_folder_context_menu())
            })
            // Remote connection context menu overlay (positioned popup)
            .when(has_remote_context_menu, |d| {
                d.children(self.overlay_manager.read(cx).render_remote_context_menu())
            })
            // Adaptive terminal menu (right-click or header trigger)
            .when(has_terminal_menu, |d| {
                d.children(self.overlay_manager.read(cx).render_terminal_menu())
            })
            // Tab context menu overlay (positioned popup)
            .when(has_tab_context_menu, |d| {
                d.children(self.overlay_manager.read(cx).render_tab_context_menu())
            })
            // Send composer (positioned popup over the terminal selection)
            .when(has_send_composer, |d| {
                d.children(self.overlay_manager.read(cx).render_send_composer())
            })
            // Single active modal overlay (renders on top of everything)
            .when_some(self.overlay_manager.read(cx).render_modal(), |d, modal| {
                d.child(modal)
            })
            .when_some(pane_move_source, |d, source| {
                let pane_move = self.pane_move.clone();
                d.child(
                    div()
                        .id("pane-move-status")
                        .absolute()
                        .top(px(40.0))
                        .right(px(12.0))
                        .occlude()
                        .flex()
                        .items_center()
                        .gap(px(10.0))
                        .px(px(10.0))
                        .py(px(6.0))
                        .bg(rgb(t.bg_secondary))
                        .border_1()
                        .border_color(rgb(t.border_active))
                        .rounded(px(6.0))
                        .shadow_lg()
                        .text_size(ui_text_md(cx))
                        .text_color(rgb(t.text_primary))
                        .child(format!("Move {}: choose a target", source.terminal_name))
                        .child(
                            div()
                                .id("cancel-pane-move")
                                .cursor_pointer()
                                .px(px(6.0))
                                .py(px(2.0))
                                .rounded(px(4.0))
                                .text_color(rgb(t.text_secondary))
                                .hover(|style| style.bg(rgb(t.bg_hover)))
                                .on_click(move |_, _window, cx| {
                                    pane_move.update(cx, |state, cx| state.cancel(cx));
                                })
                                .child("Cancel"),
                        ),
                )
            })
            // Toast notifications (bottom-right, on top of everything)
            .child(
                AnyView::from(self.toast_overlay.clone())
                    .cached(StyleRefinement::default().absolute().inset_0()),
            )
            // Pane switcher overlay (numbered pane badges)
            .when_some(self.pane_switcher_entity.clone(), |d, entity| {
                d.child(entity)
            })
    }
}

#[cfg(test)]
mod native_title_tests {
    use super::format_native_title;

    #[test]
    fn native_title_tracks_selection_and_resets_when_disabled_or_closed() {
        assert_eq!(
            format_native_title(true, Some("Projekt Žluťoučký".into())),
            "Projekt Žluťoučký – Okena"
        );
        assert_eq!(
            format_native_title(true, Some("renamed".into())),
            "renamed – Okena"
        );
        assert_eq!(format_native_title(false, Some("renamed".into())), "Okena");
        assert_eq!(format_native_title(true, None), "Okena");
    }
}
