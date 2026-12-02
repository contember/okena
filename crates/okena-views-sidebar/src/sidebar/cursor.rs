//! Keyboard cursor navigation: flat item list, cursor movement, action
//! handlers for `SidebarUp`/`Down`/`Confirm`/`ToggleExpand`/`Escape`.

use super::{GroupKind, Sidebar, SidebarCursorItem, SidebarProjectInfo};
use crate::{SidebarConfirm, SidebarDown, SidebarEscape, SidebarToggleExpand, SidebarUp};
use gpui::*;
use okena_workspace::state::ProjectData;
use okena_workspace::state::agent_links::SessionPlacement;
use std::collections::HashMap;

impl Sidebar {
    /// Initialize cursor to the focused project or first item
    pub fn activate_cursor(&mut self, cx: &mut Context<Self>) {
        let items = self.build_cursor_items(cx);
        if items.is_empty() {
            self.cursor_index = None;
            return;
        }
        // Try to place cursor on the focused project
        let focused_id = self.focus_manager.read(cx).focused_project_id().cloned();
        if let Some(ref focused_id) = focused_id
            && let Some(pos) = items.iter().position(|item| match item {
                SidebarCursorItem::Project { project_id }
                | SidebarCursorItem::WorktreeProject { project_id }
                | SidebarCursorItem::Agent { project_id } => project_id == focused_id,
                _ => false,
            })
        {
            self.cursor_index = Some(pos);
            cx.notify();
            return;
        }
        self.cursor_index = Some(0);
        cx.notify();
    }

    /// Build a flat list of cursor items matching the visual render order.
    ///
    /// In the activity view the rendered order is tiered and activity-sorted,
    /// not the manual `project_order`+folder walk below, so we return the list
    /// the render path already built (`activity_cursor_items`) verbatim — it is
    /// kept 1:1 with the rows on screen.
    pub(super) fn build_cursor_items(&self, cx: &mut Context<Self>) -> Vec<SidebarCursorItem> {
        if self.is_activity_sort_mode(cx) {
            return self.activity_cursor_items.clone();
        }
        let agents = self.agent_placement(cx);
        let workspace = self.workspace.read(cx);
        // The same map the render walk resolves through: the cursor has to
        // reach exactly the rows on screen, no more and no fewer.
        let (all_projects, all_project_ids) = super::visible_projects_by_id(workspace);

        // Pre-collect service names per project (avoids borrow issues with cx)
        let service_names: HashMap<String, Vec<String>> = if let Some(ref sm) = self.service_manager
        {
            let sm = sm.read(cx);
            workspace
                .data()
                .projects
                .iter()
                .filter(|p| sm.has_services(&p.id))
                .map(|p| {
                    let names = sm
                        .services_for_project(&p.id)
                        .into_iter()
                        .map(|inst| inst.definition.name.clone())
                        .collect();
                    (p.id.clone(), names)
                })
                .collect()
        } else {
            HashMap::new()
        };

        // Pre-collect hook terminal IDs per project
        let hook_terminal_ids: HashMap<String, Vec<String>> = workspace
            .data()
            .projects
            .iter()
            .filter(|p| !p.hook_terminals.is_empty())
            .map(|p| {
                let ids = p.hook_terminals.keys().cloned().collect();
                (p.id.clone(), ids)
            })
            .collect();

        // Build worktree children map
        let mut worktree_children_map: HashMap<String, Vec<&ProjectData>> = HashMap::new();
        for parent in workspace.projects_in_active_space() {
            if !parent.worktree_ids.is_empty() {
                let mut children = Vec::new();
                for wt_id in &parent.worktree_ids {
                    if let Some(&child) = all_projects.get(wt_id.as_str()) {
                        children.push(child);
                    }
                }
                if !children.is_empty() {
                    worktree_children_map.insert(parent.id.clone(), children);
                }
            }
        }

        let mut cursor_items = Vec::new();

        // Same host-section order as the render path (see `sections.rs`), so
        // cursor index `i` always lands on the `i`-th rendered row.
        let ordered_ids = self.ordered_project_ids(workspace, cx);
        for id in &ordered_ids {
            // Check if this is a folder
            if let Some(folder) = super::visible_folder(workspace, id) {
                cursor_items.push(SidebarCursorItem::Folder {
                    folder_id: folder.id.clone(),
                });

                if !workspace.is_folder_collapsed(self.window_id, &folder.id) {
                    for pid in &folder.project_ids {
                        if let Some(&project) = all_projects.get(pid.as_str()) {
                            if project.agent_role().is_some() {
                                continue;
                            }
                            // Skip worktree children that have a parent in the project list
                            if project.worktree_info.as_ref().is_some_and(|w| {
                                all_project_ids.contains(w.parent_project_id.as_str())
                            }) {
                                continue;
                            }
                            self.push_project_cursor_items(
                                project,
                                &agents,
                                &worktree_children_map,
                                &service_names,
                                &hook_terminal_ids,
                                &mut cursor_items,
                                cx,
                            );
                        }
                    }
                }
                continue;
            }

            // Top-level project (not a worktree child of another)
            if let Some(&project) = all_projects.get(id.as_str()) {
                if project
                    .worktree_info
                    .as_ref()
                    .is_some_and(|w| all_project_ids.contains(w.parent_project_id.as_str()))
                {
                    continue;
                }
                // Agent sessions are not drawn among the repos.
                if project.agent_role().is_some() {
                    continue;
                }
                self.push_project_cursor_items(
                    project,
                    &agents,
                    &worktree_children_map,
                    &service_names,
                    &hook_terminal_ids,
                    &mut cursor_items,
                    cx,
                );
            }
        }

        cursor_items
    }

    /// Helper: push a project row + its expanded terminals/services + worktree children into cursor items
    #[allow(clippy::too_many_arguments)]
    fn push_project_cursor_items(
        &self,
        project: &ProjectData,
        agents: &SessionPlacement,
        worktree_children_map: &HashMap<String, Vec<&ProjectData>>,
        service_names: &HashMap<String, Vec<String>>,
        hook_terminal_ids: &HashMap<String, Vec<String>>,
        cursor_items: &mut Vec<SidebarCursorItem>,
        cx: &App,
    ) {
        let has_worktrees = worktree_children_map
            .get(&project.id)
            .is_some_and(|c| !c.is_empty());
        let is_orphan = project.worktree_info.is_some();

        if has_worktrees && !is_orphan {
            // Group header mode: Project = group header, WorktreeProject = main project child
            cursor_items.push(SidebarCursorItem::Project {
                project_id: project.id.clone(),
            });

            let is_expanded = self.are_worktrees_expanded(&project.id, cx);
            if is_expanded {
                // The main checkout and its worktrees, in the grouped order
                // the rows are drawn in.
                let children: &[_] = worktree_children_map
                    .get(&project.id)
                    .map_or(&[], |c| c.as_slice());
                let statuses: Vec<Option<&str>> =
                    children.iter().map(|c| c.status.as_deref()).collect();
                for row in
                    super::status_groups::family_rows(project.status.as_deref(), &statuses, cx)
                {
                    let member = match row.member {
                        super::status_groups::FamilyMember::Main => project,
                        super::status_groups::FamilyMember::Worktree(i) => children[i],
                    };
                    cursor_items.push(SidebarCursorItem::WorktreeProject {
                        project_id: member.id.clone(),
                    });
                    if self.is_project_expanded(&member.id, cx) {
                        self.push_group_cursor_items(
                            member,
                            service_names,
                            hook_terminal_ids,
                            cursor_items,
                            cx,
                        );
                    }
                    // A worktree's agent sessions sit under its row; the main
                    // checkout's are pushed for the whole repo below.
                    if let super::status_groups::FamilyMember::Worktree(_) = row.member {
                        Self::push_agent_cursor_items(
                            agents.for_worktree(&member.id),
                            cursor_items,
                        );
                    }
                }
                Self::push_agent_cursor_items(agents.for_repo(&project.id), cursor_items);
            }
        } else {
            // Standard mode: no worktrees
            cursor_items.push(SidebarCursorItem::Project {
                project_id: project.id.clone(),
            });

            if self.is_project_expanded(&project.id, cx) {
                self.push_group_cursor_items(
                    project,
                    service_names,
                    hook_terminal_ids,
                    cursor_items,
                    cx,
                );
            }
            Self::push_agent_cursor_items(
                if is_orphan {
                    agents.for_worktree(&project.id)
                } else {
                    agents.for_repo(&project.id)
                },
                cursor_items,
            );
        }
    }

    /// Push group headers and their child cursor items for an expanded project.
    fn push_group_cursor_items(
        &self,
        project: &ProjectData,
        service_names: &HashMap<String, Vec<String>>,
        hook_terminal_ids: &HashMap<String, Vec<String>>,
        cursor_items: &mut Vec<SidebarCursorItem>,
        cx: &App,
    ) {
        let project_id = project.id.as_str();
        // Terminals group: keyboard navigation follows the rendered tree.
        let pane_ids = SidebarProjectInfo::listed_pane_ids(project);
        if !pane_ids.is_empty() {
            cursor_items.push(SidebarCursorItem::GroupHeader {
                project_id: project_id.to_string(),
                group: GroupKind::Terminals,
            });

            if !self.is_group_collapsed(project_id, &GroupKind::Terminals, cx) {
                cursor_items.extend(pane_ids.into_iter().map(|terminal_id| {
                    SidebarCursorItem::Terminal {
                        project_id: project_id.to_string(),
                        terminal_id,
                    }
                }));
            }
        }

        // Services group
        if let Some(names) = service_names.get(project_id)
            && !names.is_empty()
        {
            cursor_items.push(SidebarCursorItem::GroupHeader {
                project_id: project_id.to_string(),
                group: GroupKind::Services,
            });

            if !self.is_group_collapsed(project_id, &GroupKind::Services, cx) {
                for name in names {
                    cursor_items.push(SidebarCursorItem::Service {
                        project_id: project_id.to_string(),
                        service_name: name.clone(),
                    });
                }
            }
        }

        // Hooks group
        if let Some(tids) = hook_terminal_ids.get(project_id)
            && !tids.is_empty()
        {
            cursor_items.push(SidebarCursorItem::GroupHeader {
                project_id: project_id.to_string(),
                group: GroupKind::Hooks,
            });

            if !self.is_group_collapsed(project_id, &GroupKind::Hooks, cx) {
                for tid in tids {
                    cursor_items.push(SidebarCursorItem::Hook {
                        project_id: project_id.to_string(),
                        terminal_id: tid.clone(),
                    });
                }
            }
        }
    }

    /// Clamp cursor to valid range
    pub(super) fn validate_cursor(&mut self, item_count: usize) {
        if item_count == 0 {
            self.cursor_index = None;
        } else if let Some(ref mut idx) = self.cursor_index
            && *idx >= item_count
        {
            *idx = item_count - 1;
        }
    }

    /// Check if any rename is active (blocks keyboard nav)
    fn is_interactive_mode_active(&self) -> bool {
        self.terminal_rename.is_some()
            || self.project_rename.is_some()
            || self.folder_rename.is_some()
    }

    /// While a rename is open, hand the key that fired a navigation action
    /// back to the rename box, and say so.
    ///
    /// The sidebar's bindings sit on its own key context, which the rename
    /// box is inside, and a binding is tried before any key listener. So
    /// space and the arrows became `SidebarToggleExpand` and never reached the
    /// box as typing. Declining the action lets the keystroke carry on to it.
    fn yield_key_to_rename(&self, cx: &mut Context<Self>) -> bool {
        let renaming = self.is_interactive_mode_active();
        if renaming {
            cx.propagate();
        }
        renaming
    }

    /// True when this window's sidebar is in the activity-sorted view. Used to
    /// dispatch `build_cursor_items` to the activity cursor list (built by the
    /// render path to match the tiered rows 1:1) instead of the manual
    /// `project_order`+folder walk.
    pub(super) fn is_activity_sort_mode(&self, cx: &App) -> bool {
        self.workspace
            .read(cx)
            .data()
            .window(self.window_id)
            .map(|w| w.project_sort_mode.is_activity())
            .unwrap_or(false)
    }

    pub(super) fn handle_sidebar_up(
        &mut self,
        _: &SidebarUp,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.yield_key_to_rename(cx) {
            return;
        }
        let items = self.build_cursor_items(cx);
        if items.is_empty() {
            return;
        }
        match self.cursor_index {
            Some(idx) if idx > 0 => self.cursor_index = Some(idx - 1),
            None => self.cursor_index = Some(items.len() - 1),
            _ => {}
        }
        self.scroll_to_cursor();
        cx.notify();
    }

    pub(super) fn handle_sidebar_down(
        &mut self,
        _: &SidebarDown,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.yield_key_to_rename(cx) {
            return;
        }
        let items = self.build_cursor_items(cx);
        if items.is_empty() {
            return;
        }
        match self.cursor_index {
            Some(idx) if idx < items.len() - 1 => self.cursor_index = Some(idx + 1),
            None => self.cursor_index = Some(0),
            _ => {}
        }
        self.scroll_to_cursor();
        cx.notify();
    }

    pub(super) fn handle_sidebar_confirm(
        &mut self,
        _: &SidebarConfirm,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.project_rename.is_some() {
            self.finish_project_rename(cx);
            return;
        }
        if self.folder_rename.is_some() {
            self.finish_folder_rename(cx);
            return;
        }
        if self.terminal_rename.is_some() {
            self.finish_rename(cx);
            return;
        }
        if self.is_interactive_mode_active() {
            return;
        }
        let items = self.build_cursor_items(cx);
        let Some(idx) = self.cursor_index else { return };
        let Some(item) = items.get(idx) else { return };

        match item.clone() {
            SidebarCursorItem::Project { project_id } => {
                // Selecting a project leaves any harness view, so the grid is
                // actually visible when focus lands.
                // A group header (one with worktrees) keeps them visible
                // alongside it; a leaf row narrows to itself.
                let has_worktrees = !self
                    .workspace
                    .read(cx)
                    .worktree_child_ids(&project_id)
                    .is_empty();
                self.focus_project_from_sidebar(project_id.clone(), !has_worktrees, cx);
                if let Some(ref saved) = self.saved_focus {
                    window.focus(saved, cx);
                }
                self.saved_focus = None;
            }
            SidebarCursorItem::WorktreeProject { project_id }
            | SidebarCursorItem::Agent { project_id } => {
                // An agent opens its panel, or its history once closed, as a
                // click on its row does.
                self.focus_project_from_sidebar(project_id.clone(), true, cx);
                self.cursor_index = None;
                if let Some(ref saved) = self.saved_focus {
                    window.focus(saved, cx);
                }
                self.saved_focus = None;
            }
            SidebarCursorItem::Terminal {
                project_id,
                terminal_id,
            } => {
                let workspace = self.workspace.clone();
                let window_id = self.window_id;
                self.focus_manager.update(cx, |fm, cx| {
                    workspace.update(cx, |ws, cx| {
                        ws.focus_terminal_by_id(fm, window_id, &project_id, &terminal_id, cx);
                    });
                    cx.notify();
                });
                self.cursor_index = None;
                if let Some(ref saved) = self.saved_focus {
                    window.focus(saved, cx);
                }
                self.saved_focus = None;
            }
            SidebarCursorItem::Folder { folder_id } => {
                let window_id = self.window_id;
                self.workspace.update(cx, |ws, cx| {
                    ws.toggle_folder_collapsed(window_id, &folder_id, cx);
                });
            }
            SidebarCursorItem::GroupHeader { project_id, group } => {
                self.toggle_group(&project_id, group, cx);
            }
            SidebarCursorItem::Service {
                project_id,
                service_name,
            } => {
                // Toggle start/stop for the service
                if let Some(ref sm) = self.service_manager {
                    sm.update(cx, |sm, cx| {
                        let key = (project_id.clone(), service_name.clone());
                        if let Some(inst) = sm.instances().get(&key) {
                            match inst.status {
                                okena_services::manager::ServiceStatus::Running
                                | okena_services::manager::ServiceStatus::Starting => {
                                    sm.stop_service(&project_id, &service_name, cx);
                                }
                                _ => {
                                    if let Some(path) = sm.project_path(&project_id) {
                                        let path = path.clone();
                                        sm.start_service(&project_id, &service_name, &path, cx);
                                    }
                                }
                            }
                        }
                    });
                }
            }
            SidebarCursorItem::RemoteConnection { connection_id } => {
                let collapsed = self
                    .collapsed_connections
                    .get(&connection_id)
                    .copied()
                    .unwrap_or(false);
                self.collapsed_connections.insert(connection_id, !collapsed);
            }
            SidebarCursorItem::RemoteProject { project_id, .. } => {
                // Remote projects are materialized in the workspace, so they
                // focus like any other.
                self.focus_project_from_sidebar(project_id.clone(), true, cx);
                if let Some(ref saved) = self.saved_focus {
                    window.focus(saved, cx);
                }
                self.saved_focus = None;
            }
            SidebarCursorItem::Hook {
                project_id,
                terminal_id,
            } => {
                // Mirror the mouse path: hook terminals live in
                // `ProjectData::hook_terminals`, outside the layout tree, so
                // `focus_terminal_by_id` — whose whole body is guarded by
                // `find_terminal_path` — could never match one and Enter here
                // did nothing at all. The overlay is what a click opens.
                self.request_broker.update(cx, |broker, cx| {
                    broker.push_overlay_request(
                        okena_workspace::requests::OverlayRequest::Project(
                            okena_workspace::requests::ProjectOverlay {
                                project_id: project_id.clone(),
                                kind:
                                    okena_workspace::requests::ProjectOverlayKind::ShowHookTerminal {
                                        terminal_id: terminal_id.clone(),
                                    },
                            },
                        ),
                        cx,
                    );
                });
                self.cursor_index = None;
                if let Some(ref saved) = self.saved_focus {
                    window.focus(saved, cx);
                }
                self.saved_focus = None;
            }
        }
        cx.notify();
    }

    pub(super) fn handle_sidebar_toggle_expand(
        &mut self,
        _: &SidebarToggleExpand,
        _window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.yield_key_to_rename(cx) {
            return;
        }
        let items = self.build_cursor_items(cx);
        let Some(idx) = self.cursor_index else { return };
        let Some(item) = items.get(idx) else { return };

        match item.clone() {
            SidebarCursorItem::Folder { folder_id } => {
                let window_id = self.window_id;
                self.workspace.update(cx, |ws, cx| {
                    ws.toggle_folder_collapsed(window_id, &folder_id, cx);
                });
            }
            SidebarCursorItem::Project { project_id } => {
                // Mirror mouse behavior: toggle worktree collapse for parent projects,
                // terminal details for projects without worktrees
                let has_worktrees = !self
                    .workspace
                    .read(cx)
                    .worktree_child_ids(&project_id)
                    .is_empty();
                if has_worktrees {
                    self.toggle_worktrees_collapsed(&project_id, cx);
                } else {
                    self.toggle_expanded(&project_id, cx);
                }
            }
            SidebarCursorItem::WorktreeProject { project_id } => {
                self.toggle_expanded(&project_id, cx);
            }
            SidebarCursorItem::GroupHeader { project_id, group } => {
                self.toggle_group(&project_id, group, cx);
            }
            SidebarCursorItem::Terminal { .. }
            | SidebarCursorItem::Agent { .. }
            | SidebarCursorItem::Service { .. }
            | SidebarCursorItem::Hook { .. } => {}
            SidebarCursorItem::RemoteConnection { connection_id } => {
                let collapsed = self
                    .collapsed_connections
                    .get(&connection_id)
                    .copied()
                    .unwrap_or(false);
                self.collapsed_connections.insert(connection_id, !collapsed);
            }
            SidebarCursorItem::RemoteProject { .. } => {}
        }
        cx.notify();
    }

    pub(super) fn handle_sidebar_escape(
        &mut self,
        _: &SidebarEscape,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) {
        if self.project_rename.is_some() {
            self.cancel_project_rename(cx);
            return;
        }
        if self.folder_rename.is_some() {
            self.cancel_folder_rename(cx);
            return;
        }
        if self.terminal_rename.is_some() {
            self.cancel_rename(cx);
            return;
        }
        self.cursor_index = None;
        if let Some(ref saved) = self.saved_focus {
            window.focus(saved, cx);
        }
        self.saved_focus = None;
        cx.notify();
    }

    /// Scroll the sidebar to keep the cursor item visible.
    ///
    /// `cursor_index` counts cursor-navigable rows, but the scroll container
    /// also holds non-navigable children (the leading drop zone, the opt-in
    /// attention section, the AGENTS section, the remote section, and — in the
    /// activity view — tier headers between rows). `cursor_scroll_indices`,
    /// populated by the render path, maps the cursor index to the actual
    /// scroll-child index for the current view.
    ///
    /// The AGENTS and remote sections are appended *after* every navigable row,
    /// which is the invariant that keeps this mapping append-only. Inserting a
    /// non-navigable section anywhere earlier needs the mapping updated too.
    fn scroll_to_cursor(&self) {
        if let Some(idx) = self.cursor_index
            && let Some(&target) = self.cursor_scroll_indices.get(idx)
        {
            self.scroll_handle.scroll_to_item(target);
        }
    }
}
