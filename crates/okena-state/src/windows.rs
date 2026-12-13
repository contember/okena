//! Window-scoped operations on `WorkspaceData`.
//!
//! Pure operations that look up or mutate a single targeted window's state
//! by `WindowId`. Each setter routes through the `window_mut` lookup pair so
//! an unknown extra id (e.g. caller raced a close) becomes a silent no-op
//! rather than a panic, absorbing the close-race bookkeeping at the data
//! layer instead of forcing every call site to pre-check existence.
//!
//! These live in their own module per the slice 02 acceptance criterion that
//! a `windows` module exists with the operations listed in the PRD's "Module
//! sketch -> okena-workspace::windows" section. They are inherent methods on
//! `WorkspaceData` rather than free-standing functions because every prior
//! commit on this slice settled on that style and the operations cleanly fit
//! it; the issue's free-standing `fn` signatures are descriptive of shape,
//! not prescriptive of where they live.

use crate::window_id::WindowId;
use crate::window_state::{AgentListView, AgentSortMode, ProjectSortMode, WindowBounds, WindowState};
use crate::workspace_data::WorkspaceData;

impl WorkspaceData {
    /// Look up a window's state by id.
    ///
    /// `WindowId::Main` always returns `Some(&main_window)` (the main slot is a
    /// compile-time invariant). `WindowId::Extra(uuid)` walks `extra_windows`
    /// and returns the entry whose `state.id == uuid`, or `None` if no such
    /// extra exists. The `None` return for an unknown extra is the
    /// "targeted window was just closed" signal that window-scoped setters
    /// will treat as a silent no-op.
    pub fn window(&self, id: WindowId) -> Option<&WindowState> {
        match id {
            WindowId::Main => Some(&self.main_window),
            WindowId::Extra(uuid) => self.extra_windows.iter().find(|w| w.id == uuid),
        }
    }

    /// Mutable counterpart to `window`. Same lookup contract; returns
    /// `Some(&mut main_window)` for `WindowId::Main`, the matching extra by
    /// id for `WindowId::Extra(_)`, or `None` for an unknown extra.
    pub fn window_mut(&mut self, id: WindowId) -> Option<&mut WindowState> {
        match id {
            WindowId::Main => Some(&mut self.main_window),
            WindowId::Extra(uuid) => self.extra_windows.iter_mut().find(|w| w.id == uuid),
        }
    }

    /// Set the folder filter on the targeted window. `None` clears the filter.
    ///
    /// `WindowId::Main` always lands on `main_window`. `WindowId::Extra(_)`
    /// targets the matching extra by id; if no such extra exists (e.g. the
    /// caller raced a close), the call is a silent no-op rather than an error.
    /// This matches the `window_mut` lookup contract.
    /// Changing the filter changes which projects the grid renders, so the
    /// pixel scale is dropped — see `toggle_hidden`.
    pub fn set_folder_filter(&mut self, id: WindowId, filter: Option<String>) {
        if let Some(w) = self.window_mut(id) {
            w.folder_filter = filter;
            w.project_width_scale = None;
        }
    }

    /// Set a single project's column width in the targeted window.
    ///
    /// Inserts the (project_id, width) pair into the targeted window's
    /// `project_widths` map, overwriting any prior value for the same id. The
    /// pair-shaped API matches a single-column update, while the entity-level
    /// `update_project_widths` method batches multiple pairs in one notification.
    /// Unknown extra ids are a silent no-op, matching the `window_mut` lookup
    /// contract.
    pub fn set_project_width(&mut self, id: WindowId, project_id: &str, width: f32) {
        if let Some(w) = self.window_mut(id) {
            w.project_widths.insert(project_id.to_string(), width);
        }
    }

    /// Drop the targeted window's custom project sizes.
    ///
    /// Clears the weights *and* the pixel scale together: a weight map without
    /// its scale renders at the old pixels-per-unit, so the equal weights an
    /// empty map falls back to (`100 / n` each) would sum to whatever
    /// `100 * scale` happens to be instead of the viewport. Same invariant
    /// `scrub_orphan_window_state` keeps — no scale without weights.
    pub fn clear_project_sizes(&mut self, id: WindowId) {
        if let Some(w) = self.window_mut(id) {
            w.project_widths.clear();
            w.project_width_scale = None;
        }
    }

    /// Place a project's card on the targeted window's canvas.
    pub fn set_canvas_position(
        &mut self,
        id: WindowId,
        project_id: &str,
        point: crate::window_state::CanvasPoint,
    ) {
        if point.x.is_finite()
            && point.y.is_finite()
            && let Some(w) = self.window_mut(id)
        {
            w.canvas_positions.insert(project_id.to_string(), point);
        }
    }

    /// Forget every hand-placed card on the targeted window's canvas, so the
    /// automatic layout places them all again.
    pub fn clear_canvas_positions(&mut self, id: WindowId) {
        if let Some(w) = self.window_mut(id) {
            w.canvas_positions.clear();
        }
    }

    /// Record the targeted window's canvas pan and zoom.
    pub fn set_canvas_viewport(
        &mut self,
        id: WindowId,
        viewport: Option<crate::window_state::CanvasViewport>,
    ) {
        let valid = viewport.is_none_or(|v| {
            v.x.is_finite() && v.y.is_finite() && v.zoom.is_finite() && v.zoom > 0.0
        });
        if valid && let Some(w) = self.window_mut(id) {
            w.canvas_viewport = viewport;
        }
    }

    /// Set the pixel scale used by the targeted window's project-size weights.
    pub fn set_project_width_scale(&mut self, id: WindowId, scale: f32) {
        if scale.is_finite()
            && scale > 0.0
            && let Some(w) = self.window_mut(id)
        {
            w.project_width_scale = Some(scale);
        }
    }

    /// Toggle a project's hidden state in the targeted window.
    ///
    /// If `project_id` is absent from the window's `hidden_project_ids` set, it
    /// is inserted (project becomes hidden). If present, it is removed (project
    /// becomes visible). Unknown extra ids are a silent no-op, matching the
    /// `window_mut` lookup contract.
    ///
    /// Drops `project_width_scale`: it is pixels per weight unit captured
    /// while dragging over the *previous* visible set, so keeping it would
    /// leave the surviving projects at their old pixel sizes and a gap where
    /// the hidden one was. The weights stay, so relative sizing survives —
    /// they just refit to the viewport, as they did before the scale existed.
    pub fn toggle_hidden(&mut self, id: WindowId, project_id: &str) {
        if let Some(w) = self.window_mut(id) {
            if !w.hidden_project_ids.remove(project_id) {
                w.hidden_project_ids.insert(project_id.to_string());
            }
            w.project_width_scale = None;
        }
    }

    /// Set a project's hidden state in the targeted window. A no-op when the
    /// project is already in that state; otherwise behaves like
    /// [`Self::toggle_hidden`] (including dropping `project_width_scale`).
    pub fn set_hidden(&mut self, id: WindowId, project_id: &str, hidden: bool) {
        let is_hidden = self
            .window(id)
            .is_some_and(|w| w.hidden_project_ids.contains(project_id));
        if is_hidden != hidden {
            self.toggle_hidden(id, project_id);
        }
    }

    /// Set a folder's collapsed state in the targeted window's sidebar.
    ///
    /// `collapsed = true` inserts `(folder_id, true)` into the targeted window's
    /// `folder_collapsed` map. `collapsed = false` removes any existing entry --
    /// the runtime convention is "absence == expanded", so the map only stores
    /// `true` values. Mirrors the entity-level `Workspace::toggle_folder_collapsed`
    /// behavior, in contrast to a hypothetical `insert(folder_id, collapsed)`
    /// shape that would store explicit `false` entries. Unknown extra ids are
    /// a silent no-op, matching the `window_mut` lookup contract.
    pub fn set_folder_collapsed(&mut self, id: WindowId, folder_id: &str, collapsed: bool) {
        if let Some(w) = self.window_mut(id) {
            if collapsed {
                w.folder_collapsed.insert(folder_id.to_string(), true);
            } else {
                w.folder_collapsed.remove(folder_id);
            }
        }
    }

    /// Apply the multi-window new-project visibility rule.
    ///
    /// ADR `docs/decisions/0002-window-as-viewport.md`: "I want to add a project
    /// from any window so that the project lands in that window only
    /// (visible there, hidden everywhere else by default)." Walks
    /// `main_window` plus every entry in `extra_windows` and inserts
    /// `project_id` into each window's `hidden_project_ids` set EXCEPT the
    /// `spawning_window`'s. Called from project-creation paths after the
    /// project is pushed onto `projects` so the new project becomes visible
    /// in the spawning window only.
    ///
    /// Idempotent: a window that already has the id in its set is a no-op
    /// for that window (HashSet::insert returns bool but never panics on a
    /// duplicate). Other per-window fields (`project_widths`,
    /// `folder_collapsed`, `folder_filter`, `os_bounds`) are left untouched
    /// since the rule is scoped to the visibility set.
    ///
    /// `WindowId::Extra(uuid)` for an unknown extra (e.g. the caller raced
    /// a close, or a sentinel id is passed for the no-spawning-window case)
    /// degenerates to "hide in main + every extra" -- the spawning window
    /// doesn't exist as a viewport that would benefit from default
    /// visibility, so the rule defaults to fully hidden. Mirrors the
    /// silent-no-op shape of the window-scoped setters when targeted at an
    /// already-closed extra.
    ///
    /// Mirrors the inverse helper `delete_project_scrub_all_windows`,
    /// which removes the id from every window's per-project storage on
    /// project-delete so no orphan entries survive.
    pub fn add_project_hide_in_other_windows(
        &mut self,
        project_id: &str,
        spawning_window: WindowId,
    ) {
        if spawning_window != WindowId::Main {
            self.main_window
                .hidden_project_ids
                .insert(project_id.to_string());
        }
        for extra in &mut self.extra_windows {
            if spawning_window != WindowId::Extra(extra.id) {
                extra.hidden_project_ids.insert(project_id.to_string());
            }
        }
    }

    /// The first window (main, then extras in order) whose hidden set does not
    /// contain `project_id`, or `None` when every window hides it.
    pub fn first_window_showing(&self, project_id: &str) -> Option<WindowId> {
        if !self.main_window.hidden_project_ids.contains(project_id) {
            return Some(WindowId::Main);
        }
        self.extra_windows
            .iter()
            .find(|w| !w.hidden_project_ids.contains(project_id))
            .map(|w| WindowId::Extra(w.id))
    }

    /// Show an already-materialized project in `window` and hide it in every
    /// other window, through [`Self::set_hidden`] so each changed window drops
    /// its pixel scale. The caller checks that `window` exists.
    pub fn show_project_only_in(&mut self, project_id: &str, window: WindowId) {
        let ids: Vec<WindowId> = std::iter::once(WindowId::Main)
            .chain(self.extra_windows.iter().map(|w| WindowId::Extra(w.id)))
            .collect();
        for id in ids {
            self.set_hidden(id, project_id, id != window);
        }
    }

    /// Hide a project in every persisted window state.
    ///
    /// Used for remote projects whose server-side `show_in_overview` flag is
    /// false. Unlike `add_project_hide_in_other_windows`, there is no spawning
    /// window that should see the project by default; every open viewport must
    /// start hidden.
    pub fn hide_project_in_all_windows(&mut self, project_id: &str) {
        self.main_window
            .hidden_project_ids
            .insert(project_id.to_string());
        for extra in &mut self.extra_windows {
            extra.hidden_project_ids.insert(project_id.to_string());
        }
    }

    /// Remove a project's id from every client-owned presentation store.
    ///
    /// Removes the project's visibility, sizing and sidebar tree preferences
    /// from every window, plus the shared service/hook panel-height caches.
    ///
    /// Called from the project-delete path so no orphan per-project entries
    /// survive the delete on any window.
    /// Returns whether a client-owned sidebar tree changed.
    pub fn delete_project_scrub_all_windows(&mut self, project_id: &str) -> bool {
        let mut sidebar_tree_changed = false;
        for window in std::iter::once(&mut self.main_window).chain(&mut self.extra_windows) {
            window.hidden_project_ids.remove(project_id);
            sidebar_tree_changed |= window.sidebar_tree.remove_project(project_id);
            window.project_widths.remove(project_id);
            window.info_panel_choice.remove(project_id);
            window.canvas_positions.remove(project_id);
            if window.project_widths.is_empty() {
                window.project_width_scale = None;
            }
        }
        self.service_panel_heights.remove(project_id);
        self.hook_panel_heights.remove(project_id);
        sidebar_tree_changed
    }

    /// Remove a folder id from every window's per-folder storage.
    ///
    /// Clears `folder_filter` when it points at the deleted folder and removes
    /// any collapsed-state entry for the same folder. Idempotent, mirroring the
    /// project scrub helper.
    pub fn delete_folder_scrub_all_windows(&mut self, folder_id: &str) {
        if self.main_window.folder_filter.as_deref() == Some(folder_id) {
            self.main_window.folder_filter = None;
        }
        self.main_window.folder_collapsed.remove(folder_id);
        for extra in &mut self.extra_windows {
            if extra.folder_filter.as_deref() == Some(folder_id) {
                extra.folder_filter = None;
            }
            extra.folder_collapsed.remove(folder_id);
        }
    }

    /// Set the OS window bounds on the targeted window.
    ///
    /// `Some(bounds)` records the latest OS-reported origin/size so the next
    /// launch can restore the window in the same place. `None` clears the
    /// bounds (the next launch falls back to the OS default / cascade-offset).
    /// Mirrors `set_folder_filter` shape since both fields are `Option`-typed.
    /// Unknown extra ids are a silent no-op, matching the `window_mut` lookup
    /// contract.
    pub fn set_os_bounds(&mut self, id: WindowId, bounds: Option<WindowBounds>) {
        if let Some(w) = self.window_mut(id) {
            w.os_bounds = bounds;
        }
    }

    /// Set the sidebar open/closed state on the targeted window. Unknown
    /// extra ids are a silent no-op, matching the `window_mut` contract.
    pub fn set_sidebar_open(&mut self, id: WindowId, open: bool) {
        if let Some(w) = self.window_mut(id) {
            w.sidebar_open = Some(open);
        }
    }

    /// Set the project sort mode (manual vs activity) on the targeted window.
    /// Unknown extra ids are a silent no-op, matching the `window_mut` contract.
    pub fn set_project_sort_mode(&mut self, id: WindowId, mode: ProjectSortMode) {
        if let Some(w) = self.window_mut(id) {
            w.project_sort_mode = mode;
        }
    }

    /// Flip the project sort mode on the targeted window and return the new
    /// value. Unknown extra ids are a silent no-op and return `None`.
    pub fn toggle_project_sort_mode(&mut self, id: WindowId) -> Option<ProjectSortMode> {
        let w = self.window_mut(id)?;
        w.project_sort_mode = w.project_sort_mode.toggled();
        Some(w.project_sort_mode)
    }

    /// Set how the targeted window orders agent sessions. Unknown extra ids are
    /// a silent no-op (`None`).
    pub fn set_agent_sort_mode(
        &mut self,
        id: WindowId,
        mode: AgentSortMode,
    ) -> Option<AgentSortMode> {
        let w = self.window_mut(id)?;
        w.agent_sort_mode = mode;
        Some(w.agent_sort_mode)
    }

    /// Set how the targeted window lays out its Agents list. `None` for an
    /// unknown extra, or when it already showed that view.
    pub fn set_agent_list_view(&mut self, id: WindowId, view: AgentListView) -> Option<()> {
        let w = self.window_mut(id)?;
        if w.agent_list_view == view {
            return None;
        }
        w.agent_list_view = view;
        Some(())
    }

    /// Record which harness view the targeted window shows. `None` for an
    /// unknown extra, or when it already showed that one — so re-selecting a
    /// view does not rewrite the layout file.
    pub fn set_harness_section(
        &mut self,
        id: WindowId,
        section: Option<okena_core::harness::HarnessSection>,
    ) -> Option<()> {
        let w = self.window_mut(id)?;
        if w.harness_section == section {
            return None;
        }
        w.harness_section = section;
        Some(())
    }

    /// Show or hide the agents overview in the targeted window.
    ///
    /// Turning it on clears the folder filter: the two select different things
    /// (a kind of project vs a folder of repos) and leaving a stale filter
    /// behind would silently narrow the overview when it is turned off again.
    pub fn set_agents_overview(&mut self, id: WindowId, on: bool) -> Option<bool> {
        let w = self.window_mut(id)?;
        w.agents_overview = on;
        if on {
            w.folder_filter = None;
        }
        Some(w.agents_overview)
    }

    /// Show or hide session info on every agent column in the targeted window.
    /// Unknown extra ids are a silent no-op (`None`).
    pub fn set_agents_show_info(&mut self, id: WindowId, on: bool) -> Option<bool> {
        let w = self.window_mut(id)?;
        w.agents_show_info = on;
        Some(w.agents_show_info)
    }

    /// Show or hide project info on every project column in the targeted
    /// window. Unknown extra ids are a silent no-op (`None`).
    pub fn set_projects_show_info(&mut self, id: WindowId, on: bool) -> Option<bool> {
        let w = self.window_mut(id)?;
        w.projects_show_info = on;
        Some(w.projects_show_info)
    }

    /// Show or hide agent sessions in the targeted window's Projects list.
    /// Unknown extra ids are a silent no-op (`None`).
    pub fn set_projects_show_agents(&mut self, id: WindowId, on: bool) -> Option<bool> {
        let w = self.window_mut(id)?;
        w.projects_show_agents = on;
        Some(w.projects_show_agents)
    }

    /// Set the info switch of whichever grid the targeted window is showing.
    /// Unknown extra ids are a silent no-op (`None`).
    pub fn set_grid_show_info(&mut self, id: WindowId, on: bool) -> Option<bool> {
        let w = self.window_mut(id)?;
        w.set_grid_show_info(on);
        Some(on)
    }

    /// Flip the "needs attention" section opt-in on the targeted window and
    /// return the new value. Unknown extra ids are a silent no-op (`None`).
    pub fn toggle_show_attention_section(&mut self, id: WindowId) -> Option<bool> {
        let w = self.window_mut(id)?;
        w.show_attention_section = !w.show_attention_section;
        Some(w.show_attention_section)
    }

    /// Flip the status-lanes view of `project_id`'s family in the targeted
    /// window and return the new value. Unknown extra ids are a silent
    /// no-op (`None`).
    pub fn toggle_status_lanes(&mut self, id: WindowId, project_id: &str) -> Option<bool> {
        let w = self.window_mut(id)?;
        if w.status_lanes_projects.remove(project_id) {
            Some(false)
        } else {
            w.status_lanes_projects.insert(project_id.to_string());
            Some(true)
        }
    }

    /// Show (`on`) or flatten the status-lanes view of `project_id`'s family
    /// in the targeted window. Returns whether anything changed; unknown extra
    /// ids are a silent no-op (`None`).
    pub fn set_status_lanes(&mut self, id: WindowId, project_id: &str, on: bool) -> Option<bool> {
        let w = self.window_mut(id)?;
        Some(if on {
            w.status_lanes_projects.insert(project_id.to_string())
        } else {
            w.status_lanes_projects.remove(project_id)
        })
    }

    /// Show (`on`) or flatten the status-lanes view of the targeted window's
    /// overview. Returns whether anything changed; unknown extra ids are a
    /// silent no-op (`None`).
    pub fn set_status_lanes_overview(&mut self, id: WindowId, on: bool) -> Option<bool> {
        let w = self.window_mut(id)?;
        let changed = w.status_lanes_overview != on;
        w.status_lanes_overview = on;
        Some(changed)
    }

    /// Flip the status-lanes view of the targeted window's overview and
    /// return the new value. Unknown extra ids are a silent no-op (`None`).
    pub fn toggle_status_lanes_overview(&mut self, id: WindowId) -> Option<bool> {
        let w = self.window_mut(id)?;
        w.status_lanes_overview = !w.status_lanes_overview;
        Some(w.status_lanes_overview)
    }

    /// Append a fresh extra window onto `extra_windows` and return its id.
    ///
    /// Snapshots the current set of project IDs into the new window's
    /// `hidden_project_ids` so the spawned window's grid is empty at first
    /// render -- the user sees a blank viewport they then curate via the
    /// per-window "Show in this window" sidebar action.
    ///
    /// `spawning_bounds` carries the live OS bounds of the window that
    /// triggered the spawn (read by the action handler from
    /// `gpui::Window::window_bounds()`). When `Some`, the new entry's
    /// `os_bounds` is seeded with origin shifted by `+30,+30` and size
    /// preserved (the cascade-offset rule from PRD line 27 + slice 05
    /// notes line 57). When `None` (e.g. the action handler could not
    /// read its window's live bounds), `os_bounds` stays `None` and the
    /// OS picks a default position when the observer opens the window.
    /// The data layer takes the caller-supplied bounds rather than
    /// reaching into GPUI itself so this function stays GPUI-free and
    /// unit-testable. Other per-window fields (`folder_filter`,
    /// `project_widths`, `folder_collapsed`) are left at default.
    pub fn spawn_extra_window(&mut self, spawning_bounds: Option<WindowBounds>) -> WindowId {
        let state = WindowState {
            hidden_project_ids: self.projects.iter().map(|p| p.id.clone()).collect(),
            os_bounds: spawning_bounds.map(|b| WindowBounds {
                origin_x: b.origin_x + 30.0,
                origin_y: b.origin_y + 30.0,
                width: b.width,
                height: b.height,
            }),
            ..WindowState::default()
        };
        let id = state.id;
        self.extra_windows.push(state);
        WindowId::Extra(id)
    }

    /// Remove per-window references to projects/folders that no longer exist.
    ///
    /// Walks `main_window` plus every extra and drops any `hidden_project_ids`
    /// / project width / sidebar tree entry whose project is no longer present, any
    /// `folder_collapsed` entry whose folder id is not in `self.folders`, and
    /// clears a `folder_filter` that points at a gone folder.
    ///
    /// The in-app delete actions already scrub eagerly via
    /// `delete_project_scrub_all_windows` / `delete_folder_scrub_all_windows`.
    /// This is the load-time safety net for state that arrived any other way
    /// (a crash between delete and save, a hand-edited file, a project removed
    /// by a path the delete actions don't cover), so a stale id can never
    /// linger across launches. Pure and idempotent.
    pub fn scrub_orphan_window_state(&mut self) {
        let valid_projects: std::collections::HashSet<String> =
            self.projects.iter().map(|p| p.id.clone()).collect();
        let valid_folders: std::collections::HashSet<String> =
            self.folders.iter().map(|f| f.id.clone()).collect();

        for window in std::iter::once(&mut self.main_window).chain(self.extra_windows.iter_mut()) {
            window
                .hidden_project_ids
                .retain(|id| valid_projects.contains(id));
            window
                .sidebar_tree
                .retain_projects(|id| valid_projects.contains(id));
            window
                .project_widths
                .retain(|id, _| valid_projects.contains(id));
            window
                .canvas_positions
                .retain(|id, _| valid_projects.contains(id));
            if window.project_widths.is_empty() {
                window.project_width_scale = None;
            }
            window
                .folder_collapsed
                .retain(|id, _| valid_folders.contains(id));
            if let Some(filter) = &window.folder_filter
                && !valid_folders.contains(filter)
            {
                window.folder_filter = None;
            }
        }
    }

    /// Drop the extra window with the given id from `extra_windows`.
    ///
    /// Lifecycle counterpart to `spawn_extra_window` — the slice 07 close-flow
    /// calls this when the user closes an extra OS window so the entry stops
    /// being persisted (PRD user story 22 + slice 07 cri 3). `WindowId::Main`
    /// is a silent no-op: main is the always-present slot that closing-main
    /// cannot remove (PRD line 53 + slice 07 cri 4 — closing main quits the
    /// app via `LastWindowClosed`, it does not delete persisted state).
    /// `WindowId::Extra(uuid)` for an unknown extra (e.g. a double-close
    /// race where two close events fire for the same window) is also a
    /// silent no-op, mirroring the close-race contract of every other
    /// window-scoped operation in this module.
    pub fn close_extra_window(&mut self, id: WindowId) {
        if let WindowId::Extra(uuid) = id {
            self.extra_windows.retain(|w| w.id != uuid);
        }
    }
}

#[cfg(test)]
mod agents_overview_tests {
    use crate::window_id::WindowId;
    use crate::window_state::{AgentListView, AgentSortMode};
    use crate::workspace_data::WorkspaceData;

    #[test]
    fn turning_the_agents_overview_on_clears_a_stale_folder_filter() {
        // The two select different things — a kind of project vs a folder of
        // repos. Left behind, the filter would silently narrow the projects
        // view the moment the overview was turned off again.
        let mut data = WorkspaceData::empty();
        data.main_window.folder_filter = Some("f1".into());

        data.set_agents_overview(WindowId::Main, true);

        assert!(data.main_window.agents_overview);
        assert!(data.main_window.folder_filter.is_none());
    }

    #[test]
    fn turning_it_off_leaves_the_folder_filter_alone() {
        // Turning the overview off must not reach into a filter it did not set:
        // the user may have picked a folder since.
        let mut data = WorkspaceData::empty();
        data.set_agents_overview(WindowId::Main, true);
        data.main_window.folder_filter = Some("f2".into());

        data.set_agents_overview(WindowId::Main, false);

        assert!(!data.main_window.agents_overview);
        assert_eq!(data.main_window.folder_filter.as_deref(), Some("f2"));
    }

    #[test]
    fn the_agents_info_switch_round_trips() {
        let mut data = WorkspaceData::empty();
        assert!(!data.main_window.agents_show_info, "terminals by default");

        data.set_agents_show_info(WindowId::Main, true);
        assert!(data.main_window.agents_show_info);

        data.set_agents_show_info(WindowId::Main, false);
        assert!(!data.main_window.agents_show_info);
    }

    #[test]
    fn the_harness_section_is_recorded_once_per_change() {
        use okena_core::harness::HarnessSection;
        let mut data = WorkspaceData::empty();
        assert_eq!(data.main_window.harness_section, None);

        assert!(
            data.set_harness_section(WindowId::Main, Some(HarnessSection::Library))
                .is_some()
        );
        assert_eq!(
            data.main_window.harness_section,
            Some(HarnessSection::Library)
        );
        // Re-selecting the same view is not a change, so nothing is saved.
        assert!(
            data.set_harness_section(WindowId::Main, Some(HarnessSection::Library))
                .is_none()
        );
        assert!(data.set_harness_section(WindowId::Main, None).is_some());
        let ghost = WindowId::Extra(uuid::Uuid::new_v4());
        assert!(
            data.set_harness_section(ghost, Some(HarnessSection::Tasks))
                .is_none()
        );
    }

    #[test]
    fn agent_list_view_is_set_per_window_and_only_on_change() {
        let mut data = WorkspaceData::empty();
        assert_eq!(data.main_window.agent_list_view, AgentListView::ByProject);
        assert!(data.set_agent_list_view(WindowId::Main, AgentListView::Active).is_some());
        assert_eq!(data.main_window.agent_list_view, AgentListView::Active);
        assert!(data.set_agent_list_view(WindowId::Main, AgentListView::Active).is_none());
        let ghost = WindowId::Extra(uuid::Uuid::new_v4());
        assert!(data.set_agent_list_view(ghost, AgentListView::Active).is_none());
    }

    #[test]
    fn agent_sort_mode_round_trips() {
        let mut data = WorkspaceData::empty();
        assert!(data.main_window.agent_sort_mode.is_activity(), "default");

        data.set_agent_sort_mode(WindowId::Main, AgentSortMode::Name);
        assert_eq!(data.main_window.agent_sort_mode, AgentSortMode::Name);
    }

    #[test]
    fn an_unknown_extra_window_is_a_silent_no_op() {
        // Same contract as every other window setter: the targeted window may
        // have been closed between resolve and write.
        let mut data = WorkspaceData::empty();
        let ghost = WindowId::Extra(uuid::Uuid::new_v4());

        assert!(data.set_agents_overview(ghost, true).is_none());
        assert!(data.set_agents_show_info(ghost, true).is_none());
        assert!(data.set_projects_show_info(ghost, true).is_none());
        assert!(data.set_projects_show_agents(ghost, false).is_none());
        assert!(data.set_grid_show_info(ghost, true).is_none());
        assert!(
            data.set_agent_sort_mode(ghost, AgentSortMode::Name)
                .is_none()
        );
        assert!(!data.main_window.agents_overview, "main is untouched");
    }
}
