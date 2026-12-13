//! Top-level `Render` impl for the sidebar and the `render_expanded_children`
//! helper that lays out per-project terminal / service / hook groups.

use super::{
    GroupKind, Sidebar, SidebarCursorItem, SidebarItem, SidebarProjectInfo, SidebarServiceInfo,
    SidebarSettings,
};
use crate::activity_order::{ActivityEntry, ActivityTier, order_by_activity};
use crate::drag::{FolderDrag, ProjectDrag};
use gpui::*;
use okena_ui::color_dot::color_dot;
use okena_ui::theme::theme;
use okena_ui::tokens::ui_text_ms;
use okena_workspace::requests::SidebarRequest;
use okena_workspace::state::{ProjectData, Workspace};
use std::collections::HashMap;

/// One step of the manual walk: a host section header or a `project_order`
/// entry as `(merged_index, id)`.
enum SectionEntry {
    Header(super::sections::SidebarSectionInfo),
    Order((usize, String)),
}

impl Sidebar {
    /// Build the `project_id -> services` map from the local `ServiceManager`
    /// plus remote project snapshots. Shared by the manual and activity render
    /// paths. Reads only — takes the live `workspace` borrow and a `&App` so it
    /// composes with the immutable borrows already held during render.
    pub(crate) fn collect_project_services(
        &self,
        workspace: &Workspace,
        cx: &App,
    ) -> HashMap<String, Vec<SidebarServiceInfo>> {
        let mut project_services: HashMap<String, Vec<SidebarServiceInfo>> =
            if let Some(ref sm) = self.service_manager {
                let sm = sm.read(cx);
                workspace
                    .data()
                    .projects
                    .iter()
                    .filter(|p| sm.has_services(&p.id))
                    .map(|p| {
                        let services = sm
                            .services_for_project(&p.id)
                            .into_iter()
                            .filter(|inst| !inst.is_extra)
                            .map(|inst| SidebarServiceInfo {
                                name: inst.definition.name.clone(),
                                status: inst.status.clone(),
                                ports: inst.detected_ports.clone(),
                                port_host: "localhost".to_string(),
                                is_docker: matches!(
                                    inst.kind,
                                    okena_services::manager::ServiceKind::DockerCompose { .. }
                                ),
                            })
                            .collect();
                        (p.id.clone(), services)
                    })
                    .collect()
            } else {
                HashMap::new()
            };

        // Also populate services from remote project data (for projects not covered by local ServiceManager)
        for project in &workspace.data().projects {
            let Some(snapshot) = workspace.remote_snapshot(&project.id) else {
                continue;
            };
            if !snapshot.services.is_empty() && !project_services.contains_key(&project.id) {
                let port_host = snapshot
                    .host
                    .clone()
                    .unwrap_or_else(|| "localhost".to_string());
                let services = snapshot
                    .services
                    .iter()
                    .filter(|api_svc| !api_svc.is_extra)
                    .map(|api_svc| SidebarServiceInfo {
                        name: api_svc.name.clone(),
                        status: okena_services::manager::ServiceStatus::from_api(
                            &api_svc.status,
                            api_svc.exit_code,
                        ),
                        ports: api_svc.ports.clone(),
                        port_host: port_host.clone(),
                        is_docker: api_svc.kind == "docker_compose",
                    })
                    .collect();
                project_services.insert(project.id.clone(), services);
            }
        }
        project_services
    }

    /// Outer sidebar chrome shared by the manual and activity render paths:
    /// overview navigation with project controls, and the scrolling body holding
    /// `flat_elements` plus the remote section. Tracks pointer-inside for the activity view's
    /// hover-freeze.
    pub(crate) fn render_sidebar_container(
        &mut self,
        flat_elements: Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = theme(cx);
        div()
            .relative()
            .w_full()
            .h_full()
            .flex()
            .flex_col()
            .bg(rgb(t.bg_secondary))
            .track_focus(&self.focus_handle)
            .key_context("Sidebar")
            .on_action(cx.listener(Self::handle_sidebar_up))
            .on_action(cx.listener(Self::handle_sidebar_down))
            .on_action(cx.listener(Self::handle_sidebar_confirm))
            .on_action(cx.listener(Self::handle_sidebar_toggle_expand))
            .on_action(cx.listener(Self::handle_sidebar_escape))
            // The space selector sits above everything: it decides which
            // projects, agents and roots the rest of the sidebar is about.
            .child(self.render_space_selector(cx))
            .child(self.render_space_overflow_menu(cx))
            .child(self.render_space_menu(cx))
            .child(self.render_agent_menu(cx))
            .child(self.render_harness_nav(cx))
            // One header for the list: selector, overview, view options, add.
            .child(self.render_list_header(cx))
            .child(
                div()
                    .id("sidebar-scroll")
                    .flex_1()
                    .overflow_y_scroll()
                    .track_scroll(&self.scroll_handle)
                    // Freeze the activity ordering while the pointer is over the
                    // list so a finishing command / bell doesn't reshuffle rows
                    // under the cursor. Transition-only, so this is cheap.
                    .on_hover(cx.listener(|this, hovered: &bool, _window, cx| {
                        if this.activity_pointer_inside != *hovered {
                            this.activity_pointer_inside = *hovered;
                            cx.notify();
                        }
                    }))
                    .children(flat_elements)
                    .child(self.render_agents_section(cx))
                    .child(self.render_remote_section(cx)),
            )
    }

    /// A section header for one activity tier (PINNED / NEEDS ATTENTION /
    /// RUNNING / RECENT). Non-interactive — purely a visual divider.
    fn render_activity_tier_header(
        &self,
        tier: ActivityTier,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = theme(cx);
        // A small colored dot echoes the per-row indicators for the two
        // attention-worthy tiers; pinned/recent get none.
        let dot_color = match tier {
            ActivityTier::Attention => Some(t.border_active),
            ActivityTier::Running => Some(t.border_idle),
            ActivityTier::Pinned | ActivityTier::Rest => None,
        };
        div()
            .h(px(22.0))
            .px(px(12.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .children(dot_color.map(|color| div().size(px(6.0)).rounded_full().bg(rgb(color))))
            .child(
                div()
                    .text_size(ui_text_ms(cx))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(t.text_secondary))
                    .child(tier.label()),
            )
    }

    /// Build the flat element list for `ProjectSortMode::Activity`: every
    /// project as a peer (folders and worktree nesting ignored), grouped into
    /// activity tiers with section headers. Self-contained — reads its own
    /// workspace borrow and does not touch the manual path's state.
    fn build_activity_flat_elements(
        &mut self,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        // Phase 1 — gather owned per-project infos + activity inputs while the
        // workspace borrow and the terminals lock are held, then release both
        // before the &mut self render calls below.
        let project_agents = self.collect_project_agents(cx);
        let project_services;
        let mut infos: HashMap<String, SidebarProjectInfo>;
        let manual_index: HashMap<String, usize>;
        let entries: Vec<ActivityEntry>;
        {
            let workspace = self.workspace.read(cx);
            project_services = self.collect_project_services(workspace, cx);

            // Manual display rank: each project's position in the user's
            // arranged order (`project_order` with folders expanded to their
            // members), NOT the push order of the `projects` Vec. Drag-reorder
            // only ever mutates `project_order`, so the Vec order diverges from
            // the arrangement after any reorder. This rank drives the pinned
            // tier's stable order and the within-tier tiebreaker so the
            // activity view honors the same order the manual view shows. Folder
            // members live in `folder.project_ids` (not `project_order`), so
            // folders are expanded inline. Projects absent from the walk fall
            // back after all known ones (deterministic, stable among ties).
            let manual_rank: HashMap<String, usize> = {
                let data = workspace.data();
                let mut rank = HashMap::new();
                let mut next = 0usize;
                for id in &data.project_order {
                    if let Some(folder) = data.folders.iter().find(|f| &f.id == id) {
                        for pid in &folder.project_ids {
                            if !rank.contains_key(pid) {
                                rank.insert(pid.clone(), next);
                                next += 1;
                            }
                        }
                    } else if !rank.contains_key(id) {
                        rank.insert(id.clone(), next);
                        next += 1;
                    }
                }
                rank
            };

            let terminals = self.terminals.lock();
            let mut e = Vec::new();
            let mut m = HashMap::new();
            let mut idx_map = HashMap::new();
            for (idx, project) in workspace.data().projects.iter().enumerate() {
                // Only the space showing. Enumerated before the filter on
                // purpose: `idx_map` holds the position in `data().projects`,
                // which is what drag-and-drop targets by.
                if !workspace.is_in_active_space(project) {
                    continue;
                }
                // Agent sessions render in the Agents list and under their
                // worktrees, so they never appear among the repos.
                if project.agent_role().is_some() {
                    continue;
                }
                let mut info = SidebarProjectInfo::from_project(project, workspace, self.window_id);
                // Mirrored daemon flag OR the client-local optimistic flag: the
                // mirror is authoritative (and heals on abort), the local flag
                // gives instant feedback before the daemon acknowledges.
                info.is_closing = project.is_closing || workspace.is_project_closing(&project.id);
                let (has_attention, is_running) =
                    super::bulk::terminal_activity(&info.terminal_ids, &terminals);
                e.push(ActivityEntry {
                    id: project.id.clone(),
                    pinned: project.pinned,
                    // Order by the user's arrangement, not Vec push order.
                    manual_index: manual_rank.get(&project.id).copied().unwrap_or(usize::MAX),
                    last_activity_at: project.last_activity_at,
                    has_attention,
                    is_running,
                });
                // `idx_map` keeps the `projects` Vec index: it feeds
                // `render_project_item`'s drag-drop target, which is a separate
                // concern from activity ordering and unchanged by this view.
                idx_map.insert(project.id.clone(), idx);
                m.insert(project.id.clone(), info);
            }
            entries = e;
            manual_index = idx_map;
            infos = m;
        }
        for (id, info) in infos.iter_mut() {
            if let Some(services) = project_services.get(id) {
                info.services = services.clone();
            }
        }

        // Phase 2 — ordering. Reuse the cached order while the pointer is inside
        // (hover-freeze), dropping any project that has since gone; otherwise
        // recompute and refresh the cache.
        let ordering: Vec<(ActivityTier, String)> =
            if self.activity_pointer_inside && !self.activity_order_cache.is_empty() {
                self.activity_order_cache
                    .iter()
                    .filter(|(_, id)| infos.contains_key(id))
                    .cloned()
                    .collect()
            } else {
                let ord: Vec<(ActivityTier, String)> = order_by_activity(entries)
                    .into_iter()
                    .map(|(tier, entry)| (tier, entry.id))
                    .collect();
                self.activity_order_cache = ord.clone();
                ord
            };

        // Phase 2b — build the cursor-navigable item list + its scroll-index map
        // in the exact order the rows render below. `build_cursor_items` returns
        // this list verbatim in activity mode so keyboard nav lines up 1:1 with
        // the screen. Every cursor item maps to exactly one flat element and the
        // only non-navigable flat elements are tier headers, so a cursor item's
        // scroll-child index is its own index plus the headers emitted before it.
        let mut cursor_items: Vec<SidebarCursorItem> = Vec::new();
        let mut scroll_indices: Vec<usize> = Vec::new();
        {
            let mut headers_before = 0usize;
            let mut last_tier: Option<ActivityTier> = None;
            for (tier, id) in &ordering {
                if last_tier != Some(*tier) {
                    headers_before += 1;
                    last_tier = Some(*tier);
                }
                let Some(info) = infos.get(id) else { continue };
                let first = cursor_items.len();
                cursor_items.push(SidebarCursorItem::Project {
                    project_id: id.clone(),
                });
                if self.is_project_expanded(id, cx) {
                    self.push_activity_group_cursor_items(info, &mut cursor_items, cx);
                }
                Self::push_agent_cursor_items(
                    project_agents.placement.for_worktree(id),
                    &mut cursor_items,
                );
                Self::push_agent_cursor_items(
                    project_agents.placement.for_repo(id),
                    &mut cursor_items,
                );
                // No tier header falls between a project and its children, so
                // `headers_before` is constant across this project's run.
                scroll_indices.extend((first..cursor_items.len()).map(|i| i + headers_before));
            }
        }
        self.restore_bulk_cursor(&cursor_items);
        self.validate_cursor(cursor_items.len());
        let cursor_index = self.cursor_index;
        self.activity_cursor_items = cursor_items;
        self.cursor_scroll_indices = scroll_indices;

        // Phase 3 — render rows with a section header whenever the tier changes.
        let focused_project_id = self.focus_manager.read(cx).focused_project_id().cloned();
        let mut flat_elements: Vec<AnyElement> = Vec::new();
        // `flat_idx` counts cursor-navigable rows (not tier headers), matching
        // the index space of `cursor_items` built above so `is_cursor` lines up.
        let mut flat_idx: usize = 0;
        let mut last_tier: Option<ActivityTier> = None;
        for (tier, id) in ordering {
            if last_tier != Some(tier) {
                flat_elements.push(
                    self.render_activity_tier_header(tier, cx)
                        .into_any_element(),
                );
                last_tier = Some(tier);
            }
            let Some(info) = infos.get(&id) else { continue };
            let is_cursor = cursor_index == Some(flat_idx);
            let is_focused_project = focused_project_id.as_ref() == Some(&id);
            let idx = manual_index.get(&id).copied().unwrap_or(0);
            flat_elements.push(
                self.render_project_item(info, idx, is_cursor, is_focused_project, window, cx)
                    .into_any_element(),
            );
            flat_idx += 1;
            if self.is_project_expanded(&id, cx) {
                self.render_expanded_children(
                    info,
                    20.0,
                    34.0,
                    "",
                    cursor_index,
                    &mut flat_idx,
                    &mut flat_elements,
                    cx,
                );
            }
            // Every row is a peer here, so a worktree's agents sit under it
            // and a repo's under it, with no collapse to follow.
            for agents in [
                project_agents.placement.for_worktree(&id),
                project_agents.placement.for_repo(&id),
            ] {
                self.render_project_agents(
                    &project_agents,
                    agents,
                    &id,
                    20.0,
                    cursor_index,
                    &mut flat_idx,
                    &mut flat_elements,
                    cx,
                );
            }
        }
        flat_elements
    }

    /// Append the cursor-navigable rows of an expanded project (group headers +
    /// their children) for the activity view's cursor list.
    ///
    /// Reads the same `SidebarProjectInfo` fields `render_expanded_children`
    /// renders from, so the two stay aligned by construction; it MUST keep
    /// emitting one entry per element that function pushes, in the same order
    /// and under the same collapse conditions. (It can't reuse
    /// `push_group_cursor_items`, which derives terminals from the raw layout
    /// without filtering hook terminals and so diverges from the rendered rows.)
    fn push_activity_group_cursor_items(
        &self,
        info: &SidebarProjectInfo,
        cursor_items: &mut Vec<SidebarCursorItem>,
        cx: &App,
    ) {
        // Terminals group
        if !info.terminal_ids.is_empty() {
            cursor_items.push(SidebarCursorItem::GroupHeader {
                project_id: info.id.clone(),
                group: GroupKind::Terminals,
            });
            if !self.is_group_collapsed(&info.id, &GroupKind::Terminals, cx) {
                for tid in &info.terminal_ids {
                    cursor_items.push(SidebarCursorItem::Terminal {
                        project_id: info.id.clone(),
                        terminal_id: tid.clone(),
                    });
                }
            }
        }
        // Services group
        if !info.services.is_empty() {
            cursor_items.push(SidebarCursorItem::GroupHeader {
                project_id: info.id.clone(),
                group: GroupKind::Services,
            });
            if !self.is_group_collapsed(&info.id, &GroupKind::Services, cx) {
                for service in &info.services {
                    cursor_items.push(SidebarCursorItem::Service {
                        project_id: info.id.clone(),
                        service_name: service.name.clone(),
                    });
                }
            }
        }
        // Hooks group
        if !info.hook_terminals.is_empty() {
            cursor_items.push(SidebarCursorItem::GroupHeader {
                project_id: info.id.clone(),
                group: GroupKind::Hooks,
            });
            if !self.is_group_collapsed(&info.id, &GroupKind::Hooks, cx) {
                for hook in &info.hook_terminals {
                    cursor_items.push(SidebarCursorItem::Hook {
                        project_id: info.id.clone(),
                        terminal_id: hook.terminal_id.clone(),
                    });
                }
            }
        }
    }

    /// Collect, in most-recent-activity-first order, the projects with an
    /// unseen bell/notification on any of their terminals — the source for the
    /// opt-in "needs attention" section in the manual view. Owned infos so the
    /// caller can render after releasing the workspace borrow.
    ///
    /// `focused_terminal_id` (when set) is the terminal the user is actively
    /// looking at; it never counts toward attention. A bell raised on the
    /// focused terminal of the active window is cleared on the very next
    /// terminal-pane render, so without this it would flicker through the menu
    /// for a single frame.
    fn collect_attention_infos(
        &self,
        workspace: &Workspace,
        focused_terminal_id: Option<&str>,
    ) -> Vec<SidebarProjectInfo> {
        // Determine attention cheaply from raw layout + terminal state first;
        // only build the (potentially git-touching) `SidebarProjectInfo` for the
        // few projects that actually qualify. Hook terminals are excluded to
        // match the activity view's `terminal_ids` (which filters them out).
        let mut hits: Vec<(Option<u64>, &ProjectData)> = Vec::new();
        for project in workspace.projects_in_active_space() {
            // A closed session is history: nothing in it waits on you.
            if project.is_closed() {
                continue;
            }
            let terminal_ids: Vec<String> = project
                .layout
                .as_ref()
                .map(|l| l.collect_terminal_ids())
                .unwrap_or_default()
                .into_iter()
                .filter(|tid| !project.hook_terminals.contains_key(tid))
                .collect();
            if self.terminals_need_attention(&terminal_ids, focused_terminal_id) {
                hits.push((project.last_activity_at, project));
            }
        }
        // Most-recent activity first; `None` (never active) sorts last.
        hits.sort_by_key(|h| std::cmp::Reverse(h.0));
        hits.into_iter()
            .map(|(_, project)| {
                SidebarProjectInfo::from_project(project, workspace, self.window_id)
            })
            .collect()
    }

    /// The terminal the user is actively looking at — the focused terminal of
    /// this window, but only while it is the active OS window — resolved to its
    /// id. `None` when the window is in the background or nothing is focused.
    /// Used to keep that terminal out of the needs-attention section (see
    /// `collect_attention_infos`).
    fn active_focused_terminal_id(
        &self,
        workspace: &Workspace,
        window: &Window,
        cx: &App,
    ) -> Option<String> {
        if !window.is_window_active() {
            return None;
        }
        let focus = self.focus_manager.read(cx).focused_terminal_state()?;
        let node = workspace
            .data()
            .projects
            .iter()
            .find(|p| p.id == focus.project_id)?
            .layout
            .as_ref()?
            .get_at_path(&focus.layout_path)?;
        match node {
            okena_workspace::state::LayoutNode::Terminal { terminal_id, .. } => terminal_id.clone(),
            _ => None,
        }
    }

    /// One compact, non-draggable "mirror" row for the manual view's needs-
    /// attention section. Clicking focuses the canonical project (the same
    /// action as its real row below); it is not a second entity and is not part
    /// of keyboard cursor navigation.
    fn render_attention_mirror_row(
        &self,
        info: &SidebarProjectInfo,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = theme(cx);
        let project_id = info.id.clone();
        let dot_color = t.get_folder_color(info.folder_color);
        div()
            .id(ElementId::Name(
                format!("attention-mirror-{}", info.id).into(),
            ))
            .h(px(24.0))
            .pl(px(4.0))
            .pr(px(8.0))
            .flex()
            .items_center()
            .gap(px(4.0))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(t.bg_hover)))
            // Match the leading slots of the project rows below so the color
            // dot lines up: an empty expand-arrow spacer, then the dot inside
            // the same 14px indicator box (sans the color-picker affordance).
            .child(crate::item_widgets::sidebar_expand_spacer())
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(14.0))
                    .h(px(16.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(color_dot(dot_color, info.is_worktree)),
            )
            .child(crate::item_widgets::sidebar_name_label(
                ElementId::Name(format!("attention-mirror-name-{}", info.id).into()),
                info.name.clone(),
                &t,
                cx,
            ))
            // Bell in an 18px box matching the visibility (eye) button so it
            // lines up with the trailing toggles on the rows below.
            .child(
                div()
                    .flex_shrink_0()
                    .w(px(18.0))
                    .h(px(18.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .child(
                        svg()
                            .path("icons/bell.svg")
                            .size(px(12.0))
                            .text_color(rgb(t.border_active)),
                    ),
            )
            .on_click(cx.listener(move |this, _, _window, cx| {
                this.focus_project_from_sidebar(project_id.clone(), true, cx);
            }))
    }

    /// Render expanded children (terminals group + services group) for a project.
    /// Returns elements and advances flat_idx.
    // GPUI render helper: params are render inputs and traversal state.
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn render_expanded_children(
        &self,
        project: &SidebarProjectInfo,
        group_header_padding: f32,
        group_items_padding: f32,
        id_prefix: &str,
        cursor_index: Option<usize>,
        flat_idx: &mut usize,
        flat_elements: &mut Vec<AnyElement>,
        cx: &mut Context<Self>,
    ) {
        let t = theme(cx);

        // Terminals group
        if !project.terminal_ids.is_empty() {
            let is_collapsed = self.is_group_collapsed(&project.id, &GroupKind::Terminals, cx);
            let is_cursor = cursor_index == Some(*flat_idx);
            let project_id = project.id.clone();
            flat_elements.push(
                crate::item_widgets::sidebar_group_header(
                    ElementId::Name(format!("{}term-group-{}", id_prefix, project.id).into()),
                    GroupKind::Terminals.label(),
                    project.terminal_ids.len(),
                    is_collapsed,
                    is_cursor,
                    group_header_padding,
                    &t,
                    cx,
                )
                .on_click(cx.listener(move |this, _, _window, cx| {
                    this.toggle_group(&project_id, GroupKind::Terminals, cx);
                    cx.notify();
                }))
                .into_any_element(),
            );
            *flat_idx += 1;

            if !is_collapsed {
                let minimized_states: Vec<(String, bool)> = {
                    let ws = self.workspace.read(cx);
                    project
                        .terminal_ids
                        .iter()
                        .map(|id| (id.clone(), ws.is_terminal_minimized(&project.id, id)))
                        .collect()
                };
                for (tid, is_minimized) in &minimized_states {
                    let is_cursor = cursor_index == Some(*flat_idx);
                    let is_inactive_tab = project.inactive_tab_terminals.contains(tid.as_str());
                    let is_in_tab_group = project.tab_group_terminals.contains(tid.as_str());
                    flat_elements.push(
                        self.render_terminal_item(
                            &project.id,
                            tid,
                            &project.terminal_names,
                            *is_minimized,
                            is_inactive_tab,
                            is_in_tab_group,
                            group_items_padding,
                            id_prefix,
                            is_cursor,
                            cx,
                        )
                        .into_any_element(),
                    );
                    *flat_idx += 1;
                }
            }
        }

        // Services group
        if !project.services.is_empty() {
            let is_collapsed = self.is_group_collapsed(&project.id, &GroupKind::Services, cx);
            let is_cursor = cursor_index == Some(*flat_idx);
            flat_elements.push(
                self.render_services_group_header(
                    project,
                    is_collapsed,
                    is_cursor,
                    group_header_padding,
                    cx,
                )
                .into_any_element(),
            );
            *flat_idx += 1;

            if !is_collapsed {
                for service in &project.services {
                    let is_cursor = cursor_index == Some(*flat_idx);
                    flat_elements.push(
                        self.render_service_item(
                            project,
                            service,
                            group_items_padding,
                            is_cursor,
                            cx,
                        )
                        .into_any_element(),
                    );
                    *flat_idx += 1;
                }
            }
        }

        // Hooks group
        if !project.hook_terminals.is_empty() {
            let is_collapsed = self.is_group_collapsed(&project.id, &GroupKind::Hooks, cx);
            let is_cursor = cursor_index == Some(*flat_idx);
            flat_elements.push(
                self.render_hooks_group_header(
                    project,
                    is_collapsed,
                    is_cursor,
                    group_header_padding,
                    cx,
                )
                .into_any_element(),
            );
            *flat_idx += 1;

            if !is_collapsed {
                for hook in &project.hook_terminals {
                    let is_cursor = cursor_index == Some(*flat_idx);
                    flat_elements.push(
                        self.render_hook_item(project, hook, group_items_padding, is_cursor, cx)
                            .into_any_element(),
                    );
                    *flat_idx += 1;
                }
            }
        }
    }
}

impl Render for Sidebar {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let _render_probe = okena_core::render_probe::sidebar_render();
        let t = theme(cx);

        // Process pending sidebar requests (drained from Workspace by observer)
        let pending = std::mem::take(&mut self.pending_sidebar_requests);
        for request in pending {
            match request {
                SidebarRequest::SetActiveProjectsExpanded { expanded } => {
                    self.set_active_projects_expanded(expanded, cx);
                }
                SidebarRequest::RenameProject {
                    project_id,
                    project_name,
                } => {
                    self.start_project_rename(project_id, project_name, window, cx);
                }
                SidebarRequest::RenameFolder {
                    folder_id,
                    folder_name,
                } => {
                    self.start_folder_rename(folder_id, folder_name, window, cx);
                }
                SidebarRequest::QuickCreateWorktree { project_id } => {
                    self.spawn_quick_create_worktree(&project_id, cx);
                }
                SidebarRequest::ShowLiveAgents => {
                    self.list = super::SidebarList::Agents;
                    self.show_closed_agents = false;
                    self.cursor_index = None;
                }
            }
        }

        // Clear cursor when sidebar loses focus
        if self.cursor_index.is_some() && !self.focus_handle.is_focused(window) {
            self.cursor_index = None;
        }

        // Agents list: a different set of rows entirely, so skip building the
        // project tree rather than building it and throwing it away.
        if self.list == super::SidebarList::Agents {
            let agents = if self.show_closed_agents {
                self.render_closed_agents_list(cx).into_any_element()
            } else if self.agent_list_view(cx).is_active() {
                self.render_active_agents_list(cx)
            } else {
                self.render_agents_list(cx).into_any_element()
            };
            return self.render_sidebar_container(vec![agents], cx);
        }

        // Activity-sorted view is a separate, self-contained build path that
        // ignores project_order and folders. Branch early so the manual path
        // below stays untouched.
        let sort_mode = self
            .workspace
            .read(cx)
            .data()
            .window(self.window_id)
            .map(|w| w.project_sort_mode)
            .unwrap_or_default();
        if sort_mode.is_activity() {
            let flat_elements = self.build_activity_flat_elements(window, cx);
            return self.render_sidebar_container(flat_elements, cx);
        }

        // Manual path: cursor nav uses `build_cursor_items` (manual order), so
        // drop the activity-view cursor list from a previous render.
        self.activity_cursor_items.clear();
        if self.pending_bulk_cursor.is_some() {
            let items = self.build_cursor_items(cx);
            self.restore_bulk_cursor(&items);
        }

        // Agent sessions under the worktrees and repos they work in.
        let project_agents = self.collect_project_agents(cx);

        let workspace = self.workspace.read(cx);

        // Opt-in "needs attention" section: collect (owned) the attention
        // projects to mirror at the top, in most-recent-first order. Computed
        // under the workspace borrow; rendered after it is released.
        let show_attention = workspace
            .data()
            .window(self.window_id)
            .map(|w| w.show_attention_section)
            .unwrap_or(false);
        // The terminal the user is looking at never counts toward attention,
        // neither in the section nor on worktree rows.
        let focused_terminal_id = self.active_focused_terminal_id(workspace, window, cx);
        let attention_infos = if show_attention {
            self.collect_attention_infos(workspace, focused_terminal_id.as_deref())
        } else {
            Vec::new()
        };

        // Everything below resolves through this: the space showing, and
        // nothing else. Shared with the cursor walk so the two passes cannot
        // disagree about what is on screen.
        let (all_projects, all_project_ids) = super::visible_projects_by_id(workspace);

        // Build worktree children map using parent's worktree_ids for deterministic ordering
        let mut worktree_children_map: HashMap<String, Vec<SidebarProjectInfo>> = HashMap::new();
        // A worktree is in its parent's space, so filtering the parents is
        // enough to keep another space's checkouts out of the list.
        for parent in workspace.projects_in_active_space() {
            if !parent.worktree_ids.is_empty() {
                let mut children = Vec::new();
                for wt_id in &parent.worktree_ids {
                    if let Some(&p) = all_projects.get(wt_id.as_str()) {
                        let mut info =
                            SidebarProjectInfo::from_project(p, workspace, self.window_id);
                        info.is_closing = p.is_closing || workspace.is_project_closing(&p.id);
                        children.push(info);
                    }
                }
                if !children.is_empty() {
                    worktree_children_map.insert(parent.id.clone(), children);
                }
            }
        }

        // Collect services (local ServiceManager + remote snapshots) for all projects
        let mut project_services = self.collect_project_services(workspace, cx);

        // Build sidebar items from project_order, regrouped into host sections
        // when the Separate remote layout is on (a single headerless section
        // otherwise). `top_index` stays the merged `project_order` index so
        // drop targets keep dispatching valid reorder positions.
        let mut items: Vec<SidebarItem> = Vec::new();
        let sections = self.ordered_sections(workspace, cx);
        let section_entries = sections.into_iter().flat_map(|section| {
            let header = section.info.map(SectionEntry::Header).into_iter();
            header.chain(section.entries.into_iter().map(SectionEntry::Order))
        });
        for entry in section_entries {
            let (top_index, id) = match entry {
                SectionEntry::Header(section) => {
                    items.push(SidebarItem::SectionHeader { section });
                    continue;
                }
                SectionEntry::Order(pair) => pair,
            };
            let id = &id;
            // Check if this is a folder
            if let Some(folder) = super::visible_folder(workspace, id) {
                let mut folder_projects: Vec<SidebarProjectInfo> = folder
                    .project_ids
                    .iter()
                    .filter_map(|pid| all_projects.get(pid.as_str()))
                    .filter(|p| p.agent_role().is_none())
                    .filter(|p| {
                        p.worktree_info.is_none()
                            || !all_project_ids.contains(
                                p.worktree_info
                                    .as_ref()
                                    .map(|w| w.parent_project_id.as_str())
                                    .unwrap_or(""),
                            )
                    })
                    .map(|p| {
                        let mut info =
                            SidebarProjectInfo::from_project(p, workspace, self.window_id);
                        info.is_orphan = p.worktree_info.as_ref().is_some_and(|wt| {
                            !all_project_ids.contains(wt.parent_project_id.as_str())
                        });
                        info.is_closing = p.is_closing || workspace.is_project_closing(&p.id);
                        info
                    })
                    .collect();
                let mut folder_wt_children: HashMap<String, Vec<SidebarProjectInfo>> =
                    HashMap::new();
                for fp in &mut folder_projects {
                    if let Some(mut children) = worktree_children_map.remove(&fp.id) {
                        fp.worktree_count = children.len();
                        for child in &mut children {
                            if let Some(services) = project_services.remove(&child.id) {
                                child.services = services;
                            }
                        }
                        folder_wt_children.insert(fp.id.clone(), children);
                    }
                    if let Some(services) = project_services.remove(&fp.id) {
                        fp.services = services;
                    }
                }
                items.push(SidebarItem::Folder {
                    folder: folder.clone(),
                    index: top_index,
                    projects: folder_projects,
                    worktree_children: folder_wt_children,
                });
                continue;
            }

            // Check if this is a top-level project (not a worktree child)
            if let Some(&project) = all_projects.get(id.as_str()) {
                if let Some(ref wt_info) = project.worktree_info
                    && all_project_ids.contains(wt_info.parent_project_id.as_str())
                {
                    // This is a worktree child shown under its parent, skip
                    continue;
                }
                // Agent sessions of every kind belong to the Agents list, and
                // under the worktrees and repos they work in — not among the
                // repos as if they were one.
                if project.agent_role().is_some() {
                    continue;
                }
                let mut wt_children = worktree_children_map
                    .remove(&project.id)
                    .unwrap_or_default();
                let mut project_info =
                    SidebarProjectInfo::from_project(project, workspace, self.window_id);
                project_info.is_orphan = project
                    .worktree_info
                    .as_ref()
                    .is_some_and(|wt| !all_project_ids.contains(wt.parent_project_id.as_str()));
                project_info.is_closing =
                    project.is_closing || workspace.is_project_closing(&project.id);
                project_info.worktree_count = wt_children.len();

                if !wt_children.is_empty() {
                    for child in &mut wt_children {
                        if let Some(services) = project_services.remove(&child.id) {
                            child.services = services;
                        }
                    }
                }
                if let Some(services) = project_services.remove(&project.id) {
                    project_info.services = services;
                }
                items.push(SidebarItem::Project {
                    project: Box::new(project_info),
                    index: top_index,
                    worktree_children: wt_children,
                });
            }
        }

        // Index for trailing drop zone — must be project_order.len() to place after everything
        let end_index = workspace.data().project_order.len();

        // Snapshot per-window folder collapse state so the for-loop body below
        // does not hold the workspace immutable borrow across mutable
        // self.render_*(.., cx) calls.
        let folder_collapsed_map: HashMap<String, bool> = workspace
            .data()
            .window(self.window_id)
            .unwrap_or(&workspace.data().main_window)
            .folder_collapsed
            .clone();

        // Build cursor items and validate cursor position
        let cursor_items = self.build_cursor_items(cx);
        self.validate_cursor(cursor_items.len());
        let cursor_index = self.cursor_index;

        // Map each cursor index to its scroll-child index. Manual rows are 1:1
        // with cursor items, offset by the leading drop zone (1) plus the
        // attention section (header + one row per attention project + a trailing
        // divider, when shown). Host section headers (Separate remote layout)
        // are extra non-cursor scroll children; they are collected while the
        // rows are emitted below and folded in afterwards.
        let attention_section_len = if attention_infos.is_empty() {
            0
        } else {
            1 + attention_infos.len() + 1
        };
        let cursor_scroll_base = 1 + attention_section_len;
        let cursor_item_count = cursor_items.len();
        // `flat_idx` at which each section header was pushed: a header at
        // position `h` precedes every cursor item `i >= h`.
        let mut section_header_positions: Vec<usize> = Vec::new();

        // Determine which project is focused — only highlight when explicitly focused via sidebar click
        let (focused_project_id, focus_individual) = {
            let fm = self.focus_manager.read(cx);
            (fm.focused_project_id().cloned(), fm.is_focus_individual())
        };

        let SidebarSettings {
            worktree_marker,
            worktree_guide,
            ..
        } = self.sidebar_settings(cx);

        // Build flat elements with cursor tracking
        let mut flat_elements: Vec<AnyElement> = Vec::new();
        let mut flat_idx: usize = 0;
        // Non-cursor rows (status captions) by the cursor index they precede.
        let mut extra_rows: Vec<usize> = Vec::new();

        // Leading drop zone so items can be dropped before the first entry
        flat_elements.push(
            div()
                .id("sidebar-drop-head")
                .h(px(4.0))
                .w_full()
                .drag_over::<ProjectDrag>(move |style, _, _, _| {
                    style
                        .h(px(8.0))
                        .border_b_2()
                        .border_color(rgb(t.border_active))
                })
                .on_drop(cx.listener(move |this, drag: &ProjectDrag, _window, cx| {
                    this.dispatch_action_for_project(
                        &drag.project_id,
                        okena_core::api::ActionRequest::MoveProject {
                            project_id: drag.project_id.clone(),
                            new_index: 0,
                        },
                        cx,
                    );
                }))
                .drag_over::<FolderDrag>(move |style, _, _, _| {
                    style
                        .h(px(8.0))
                        .border_b_2()
                        .border_color(rgb(t.border_active))
                })
                .on_drop(cx.listener(move |this, drag: &FolderDrag, _window, cx| {
                    this.dispatch_action_for_folder(
                        &drag.folder_id,
                        okena_core::api::ActionRequest::MoveItemInOrder {
                            item_id: drag.folder_id.clone(),
                            new_index: 0,
                        },
                        cx,
                    );
                }))
                .into_any_element(),
        );

        // Opt-in "needs attention" section: mirror the attention projects at
        // the top so they're reachable without leaving the folder layout below.
        // Self-managing — only shown when something actually needs attention.
        // The mirror rows are not cursor targets (so not counted in `flat_idx`),
        // but they occupy scroll children — already accounted for in
        // `cursor_scroll_indices` above via `attention_section_len`.
        if !attention_infos.is_empty() {
            flat_elements.push(
                self.render_activity_tier_header(ActivityTier::Attention, cx)
                    .into_any_element(),
            );
            for info in &attention_infos {
                flat_elements.push(
                    self.render_attention_mirror_row(info, cx)
                        .into_any_element(),
                );
            }
            // A thin rule sets the mirrored section apart from the structured
            // folder/project layout that follows.
            flat_elements.push(
                div()
                    .h(px(1.0))
                    .mx(px(12.0))
                    .my(px(4.0))
                    .bg(rgb(t.border))
                    .into_any_element(),
            );
        }

        for item in items {
            match item {
                SidebarItem::SectionHeader { section } => {
                    section_header_positions.push(flat_idx);
                    flat_elements.push(self.render_section_header(&section, cx));
                }
                SidebarItem::Project {
                    project,
                    index,
                    worktree_children,
                } => {
                    let has_worktrees = !worktree_children.is_empty();

                    if has_worktrees && !project.is_orphan {
                        // Group header mode: project becomes a group, main project is first child
                        let is_cursor = cursor_index == Some(flat_idx);
                        // Group header highlights when focused non-individual (showing all)
                        let is_focused_group =
                            focused_project_id.as_ref() == Some(&project.id) && !focus_individual;
                        let all_hidden = !project.show_in_overview
                            && worktree_children.iter().all(|c| !c.show_in_overview);
                        flat_elements.push(
                            self.render_project_group_header(
                                &project,
                                4.0,
                                "gh",
                                "group-header-item",
                                crate::project_list::GroupHeaderDragConfig::TopLevel { index },
                                all_hidden,
                                is_cursor,
                                is_focused_group,
                                window,
                                cx,
                            )
                            .into_any_element(),
                        );
                        flat_idx += 1;

                        let is_expanded = self.are_worktrees_expanded(&project.id, cx);
                        if is_expanded {
                            let guide_start = flat_elements.len();
                            // The main checkout and its worktrees, grouped by
                            // status the way the lanes group them.
                            for row in super::status_groups::family_rows(
                                project.connection_id.as_deref(),
                                project.status.as_deref(),
                                &worktree_children
                                    .iter()
                                    .map(|c| c.status.as_deref())
                                    .collect::<Vec<_>>(),
                                cx,
                            ) {
                                if let Some(caption) = &row.caption {
                                    extra_rows.push(flat_idx);
                                    flat_elements.push(
                                        self.render_status_group_header(
                                            caption,
                                            &project.id,
                                            20.0,
                                            cx,
                                        )
                                        .into_any_element(),
                                    );
                                }
                                let is_cursor = cursor_index == Some(flat_idx);
                                match row.member {
                                    super::status_groups::FamilyMember::Main => {
                                        // Highlights when focused individual.
                                        let is_focused_project = focused_project_id.as_ref()
                                            == Some(&project.id)
                                            && focus_individual;
                                        flat_elements.push(
                                            self.render_project_group_child(
                                                &project,
                                                20.0,
                                                "gc",
                                                "group-child-item",
                                                is_cursor,
                                                is_focused_project,
                                                window,
                                                cx,
                                            )
                                            .into_any_element(),
                                        );
                                        flat_idx += 1;

                                        if self.is_project_expanded(&project.id, cx) {
                                            self.render_expanded_children(
                                                &project,
                                                34.0,
                                                48.0,
                                                "gm-",
                                                cursor_index,
                                                &mut flat_idx,
                                                &mut flat_elements,
                                                cx,
                                            );
                                        }
                                    }
                                    super::status_groups::FamilyMember::Worktree(wt_idx) => {
                                        let child = &worktree_children[wt_idx];
                                        let is_focused_project =
                                            focused_project_id.as_ref() == Some(&child.id);
                                        flat_elements.push(
                                            self.render_worktree_item(
                                                child,
                                                20.0,
                                                wt_idx,
                                                is_cursor,
                                                is_focused_project,
                                                worktree_marker,
                                                focused_terminal_id.as_deref(),
                                                window,
                                                cx,
                                            )
                                            .into_any_element(),
                                        );
                                        flat_idx += 1;

                                        if self.is_project_expanded(&child.id, cx) {
                                            self.render_expanded_children(
                                                child,
                                                34.0,
                                                48.0,
                                                "wt-",
                                                cursor_index,
                                                &mut flat_idx,
                                                &mut flat_elements,
                                                cx,
                                            );
                                        }
                                        self.render_project_agents(
                                            &project_agents,
                                            project_agents.placement.for_worktree(&child.id),
                                            &child.id,
                                            36.0,
                                            cursor_index,
                                            &mut flat_idx,
                                            &mut flat_elements,
                                            cx,
                                        );
                                    }
                                }
                            }
                            if worktree_guide {
                                // Under the group header's arrow (its padding is 4).
                                super::status_groups::add_tree_guide(
                                    &mut flat_elements[guide_start..],
                                    4.0,
                                    t.get_folder_color(project.folder_color),
                                );
                            }
                            // Sessions given this repo with no worktree yet,
                            // after its worktrees.
                            self.render_project_agents(
                                &project_agents,
                                project_agents.placement.for_repo(&project.id),
                                &project.id,
                                20.0,
                                cursor_index,
                                &mut flat_idx,
                                &mut flat_elements,
                                cx,
                            );
                        }
                    } else {
                        // No worktrees or orphan — standard rendering
                        let is_cursor = cursor_index == Some(flat_idx);
                        let is_focused_project = focused_project_id.as_ref() == Some(&project.id);
                        if project.is_orphan {
                            flat_elements.push(
                                self.render_worktree_item(
                                    &project,
                                    8.0,
                                    0,
                                    is_cursor,
                                    is_focused_project,
                                    worktree_marker,
                                    focused_terminal_id.as_deref(),
                                    window,
                                    cx,
                                )
                                .into_any_element(),
                            );
                        } else {
                            flat_elements.push(
                                self.render_project_item(
                                    &project,
                                    index,
                                    is_cursor,
                                    is_focused_project,
                                    window,
                                    cx,
                                )
                                .into_any_element(),
                            );
                        }
                        flat_idx += 1;

                        let show_children = self.is_project_expanded(&project.id, cx);
                        if show_children {
                            self.render_expanded_children(
                                &project,
                                20.0,
                                34.0,
                                "",
                                cursor_index,
                                &mut flat_idx,
                                &mut flat_elements,
                                cx,
                            );
                        }
                        // No worktree collapse here, so its agents always show.
                        self.render_project_agents(
                            &project_agents,
                            if project.is_orphan {
                                project_agents.placement.for_worktree(&project.id)
                            } else {
                                project_agents.placement.for_repo(&project.id)
                            },
                            &project.id,
                            20.0,
                            cursor_index,
                            &mut flat_idx,
                            &mut flat_elements,
                            cx,
                        );
                    }
                }
                SidebarItem::Folder {
                    folder,
                    index,
                    projects,
                    worktree_children,
                } => {
                    let is_cursor = cursor_index == Some(flat_idx);
                    let folder_collapsed = folder_collapsed_map
                        .get(&folder.id)
                        .copied()
                        .unwrap_or(false);
                    let idle_terminal_count = if folder_collapsed {
                        let terminals = self.terminals.lock();
                        projects
                            .iter()
                            .flat_map(|p| p.terminal_ids.iter())
                            .filter(|id| {
                                terminals
                                    .get(id.as_str())
                                    .is_some_and(|t| t.is_waiting_for_input())
                            })
                            .count()
                    } else {
                        0
                    };
                    let all_hidden = projects.iter().all(|p| !p.show_in_overview)
                        && worktree_children
                            .values()
                            .flat_map(|c| c.iter())
                            .all(|c| !c.show_in_overview);
                    flat_elements.push(
                        self.render_folder_header(
                            &folder,
                            index,
                            projects.len(),
                            idle_terminal_count,
                            all_hidden,
                            is_cursor,
                            window,
                            cx,
                        )
                        .into_any_element(),
                    );
                    flat_idx += 1;

                    // Folder children when not collapsed
                    if !folder_collapsed {
                        for fp in &projects {
                            let fp_wt_children = worktree_children.get(&fp.id);
                            let has_worktrees = fp_wt_children.is_some_and(|c| !c.is_empty());

                            if has_worktrees && !fp.is_orphan {
                                // Group header mode within folder
                                let is_cursor = cursor_index == Some(flat_idx);
                                let is_focused_group = focused_project_id.as_ref() == Some(&fp.id)
                                    && !focus_individual;
                                flat_elements.push({
                                    let all_hidden = !fp.show_in_overview
                                        && fp_wt_children
                                            .is_none_or(|c| c.iter().all(|c| !c.show_in_overview));
                                    self.render_project_group_header(
                                        fp,
                                        20.0,
                                        "fgh",
                                        "fgh-item",
                                        crate::project_list::GroupHeaderDragConfig::InFolder {
                                            folder_id: folder.id.clone(),
                                        },
                                        all_hidden,
                                        is_cursor,
                                        is_focused_group,
                                        window,
                                        cx,
                                    )
                                    .into_any_element()
                                });
                                flat_idx += 1;

                                let is_expanded = self.are_worktrees_expanded(&fp.id, cx);
                                if is_expanded {
                                    let guide_start = flat_elements.len();
                                    // The main checkout and its worktrees,
                                    // grouped by status the way the lanes
                                    // group them.
                                    let wt_children: &[_] =
                                        fp_wt_children.map_or(&[], |c| c.as_slice());
                                    for row in super::status_groups::family_rows(
                                        fp.connection_id.as_deref(),
                                        fp.status.as_deref(),
                                        &wt_children
                                            .iter()
                                            .map(|c| c.status.as_deref())
                                            .collect::<Vec<_>>(),
                                        cx,
                                    ) {
                                        if let Some(caption) = &row.caption {
                                            extra_rows.push(flat_idx);
                                            flat_elements.push(
                                                self.render_status_group_header(
                                                    caption, &fp.id, 36.0, cx,
                                                )
                                                .into_any_element(),
                                            );
                                        }
                                        let is_cursor = cursor_index == Some(flat_idx);
                                        match row.member {
                                            super::status_groups::FamilyMember::Main => {
                                                let is_focused_project =
                                                    focused_project_id.as_ref() == Some(&fp.id)
                                                        && focus_individual;
                                                flat_elements.push(
                                                    self.render_project_group_child(
                                                        fp,
                                                        36.0,
                                                        "fgc",
                                                        "fgc-item",
                                                        is_cursor,
                                                        is_focused_project,
                                                        window,
                                                        cx,
                                                    )
                                                    .into_any_element(),
                                                );
                                                flat_idx += 1;

                                                if self.is_project_expanded(&fp.id, cx) {
                                                    self.render_expanded_children(
                                                        fp,
                                                        50.0,
                                                        64.0,
                                                        "gm-",
                                                        cursor_index,
                                                        &mut flat_idx,
                                                        &mut flat_elements,
                                                        cx,
                                                    );
                                                }
                                            }
                                            super::status_groups::FamilyMember::Worktree(
                                                wt_idx,
                                            ) => {
                                                let child = &wt_children[wt_idx];
                                                let is_focused_project =
                                                    focused_project_id.as_ref() == Some(&child.id);
                                                flat_elements.push(
                                                    self.render_worktree_item(
                                                        child,
                                                        36.0,
                                                        wt_idx,
                                                        is_cursor,
                                                        is_focused_project,
                                                        worktree_marker,
                                                        focused_terminal_id.as_deref(),
                                                        window,
                                                        cx,
                                                    )
                                                    .into_any_element(),
                                                );
                                                flat_idx += 1;

                                                if self.is_project_expanded(&child.id, cx) {
                                                    self.render_expanded_children(
                                                        child,
                                                        50.0,
                                                        64.0,
                                                        "wt-",
                                                        cursor_index,
                                                        &mut flat_idx,
                                                        &mut flat_elements,
                                                        cx,
                                                    );
                                                }
                                                self.render_project_agents(
                                                    &project_agents,
                                                    project_agents
                                                        .placement
                                                        .for_worktree(&child.id),
                                                    &child.id,
                                                    52.0,
                                                    cursor_index,
                                                    &mut flat_idx,
                                                    &mut flat_elements,
                                                    cx,
                                                );
                                            }
                                        }
                                    }
                                    if worktree_guide {
                                        // Under the folder group header's arrow
                                        // (its padding is 20).
                                        super::status_groups::add_tree_guide(
                                            &mut flat_elements[guide_start..],
                                            20.0,
                                            t.get_folder_color(fp.folder_color),
                                        );
                                    }
                                    self.render_project_agents(
                                        &project_agents,
                                        project_agents.placement.for_repo(&fp.id),
                                        &fp.id,
                                        36.0,
                                        cursor_index,
                                        &mut flat_idx,
                                        &mut flat_elements,
                                        cx,
                                    );
                                }
                            } else {
                                // No worktrees or orphan — standard folder project rendering
                                let is_cursor = cursor_index == Some(flat_idx);
                                let is_focused_project =
                                    focused_project_id.as_ref() == Some(&fp.id);
                                if fp.is_orphan {
                                    flat_elements.push(
                                        self.render_worktree_item(
                                            fp,
                                            20.0,
                                            0,
                                            is_cursor,
                                            is_focused_project,
                                            worktree_marker,
                                            focused_terminal_id.as_deref(),
                                            window,
                                            cx,
                                        )
                                        .into_any_element(),
                                    );
                                } else {
                                    flat_elements.push(
                                        self.render_folder_project_item(
                                            fp,
                                            &folder.id,
                                            is_cursor,
                                            is_focused_project,
                                            window,
                                            cx,
                                        )
                                        .into_any_element(),
                                    );
                                }
                                flat_idx += 1;

                                let show_children = self.is_project_expanded(&fp.id, cx);
                                if show_children {
                                    self.render_expanded_children(
                                        fp,
                                        36.0,
                                        50.0,
                                        "",
                                        cursor_index,
                                        &mut flat_idx,
                                        &mut flat_elements,
                                        cx,
                                    );
                                }
                                self.render_project_agents(
                                    &project_agents,
                                    if fp.is_orphan {
                                        project_agents.placement.for_worktree(&fp.id)
                                    } else {
                                        project_agents.placement.for_repo(&fp.id)
                                    },
                                    &fp.id,
                                    36.0,
                                    cursor_index,
                                    &mut flat_idx,
                                    &mut flat_elements,
                                    cx,
                                );
                            }
                        }
                    }
                }
            }
        }

        self.cursor_scroll_indices = (0..cursor_item_count)
            .map(|i| {
                let headers_before = section_header_positions.iter().filter(|&&h| h <= i).count();
                cursor_scroll_base + i + headers_before
            })
            .collect();
        super::status_groups::fold_extra_rows(&mut self.cursor_scroll_indices, &extra_rows);

        // Trailing drop zone so items can be dropped after the last entry
        flat_elements.push(
            div()
                .id("sidebar-drop-tail")
                .h(px(24.0))
                .flex_1()
                .min_h(px(24.0))
                .drag_over::<ProjectDrag>(move |style, _, _, _| {
                    style.border_t_2().border_color(rgb(t.border_active))
                })
                .on_drop(cx.listener(move |this, drag: &ProjectDrag, _window, cx| {
                    this.dispatch_action_for_project(
                        &drag.project_id,
                        okena_core::api::ActionRequest::MoveProject {
                            project_id: drag.project_id.clone(),
                            new_index: end_index,
                        },
                        cx,
                    );
                }))
                .drag_over::<FolderDrag>(move |style, _, _, _| {
                    style.border_t_2().border_color(rgb(t.border_active))
                })
                .on_drop(cx.listener(move |this, drag: &FolderDrag, _window, cx| {
                    this.dispatch_action_for_folder(
                        &drag.folder_id,
                        okena_core::api::ActionRequest::MoveItemInOrder {
                            item_id: drag.folder_id.clone(),
                            new_index: end_index,
                        },
                        cx,
                    );
                }))
                .into_any_element(),
        );

        self.render_sidebar_container(flat_elements, cx)
    }
}
