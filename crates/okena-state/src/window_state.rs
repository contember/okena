//! Per-window viewport state.
//!
//! A `WindowState` is the filter/UI state for one window onto the shared
//! workspace: which projects are hidden in this window, the active folder
//! filter, per-project column widths, sidebar folder-collapse map, and OS
//! window bounds. Pure data — see ADR `docs/decisions/0002-window-as-viewport.md`.

pub use okena_core::types::ProjectLayoutMode;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use uuid::Uuid;

/// How the sidebar orders projects in a window.
///
/// `Manual` (default) follows the persisted `project_order` and folder
/// grouping — the user's hand-arranged layout. `Activity` ignores
/// `project_order` and folders and instead groups projects into fixed tiers
/// (pinned, needs-attention, running, rest) sorted by recent activity, so the
/// projects that need attention float to the top. Stored per-window so each
/// window can flip its own view independently.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectSortMode {
    /// Hand-arranged order from `project_order` + folders. Default.
    #[default]
    Manual,
    /// Tiered, activity-sorted view that ignores `project_order` and folders.
    Activity,
}

/// How the sidebar orders the agent sessions that are not pinned.
///
/// Deliberately not `ProjectSortMode`: its `Manual` arm means "follow
/// `project_order` and the folder grouping", and nobody files agent sessions
/// or arranges all of them — they are created by starting work and disappear
/// when the work is done. Recency and name are the two axes that actually
/// distinguish them.
///
/// The few a user does want kept in place are pinned instead: pinned agents
/// lead the list in a hand-arranged order whichever mode this is. See
/// [`crate::agent_order`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentSortMode {
    /// Most recently active first. Default: the session you want is nearly
    /// always the one that just did something.
    #[default]
    Activity,
    /// Alphabetical by session name, for a stable order that does not move
    /// under the cursor while agents work.
    Name,
}

impl AgentSortMode {
    pub fn is_activity(self) -> bool {
        matches!(self, AgentSortMode::Activity)
    }

    pub fn label(self) -> &'static str {
        match self {
            AgentSortMode::Activity => "By activity",
            AgentSortMode::Name => "By name",
        }
    }
}

/// How the sidebar's Agents list is laid out in a window.
///
/// `ByProject` groups agents under the repo they work in, pinned ones first:
/// the hand-arranged view. `Active` is one flat list across every project,
/// the agents that need you first, then the busy ones, then the quiet ones,
/// with long-quiet ones left out — see [`crate::active_agents`].
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AgentListView {
    /// Grouped under each agent's project. Default.
    #[default]
    ByProject,
    /// One flat list, ordered by what needs you.
    Active,
}

impl AgentListView {
    /// Return the other view.
    pub fn toggled(self) -> Self {
        match self {
            AgentListView::ByProject => AgentListView::Active,
            AgentListView::Active => AgentListView::ByProject,
        }
    }

    pub fn is_active(self) -> bool {
        matches!(self, AgentListView::Active)
    }
}

impl ProjectSortMode {
    /// Return the other mode.
    pub fn toggled(self) -> Self {
        match self {
            ProjectSortMode::Manual => ProjectSortMode::Activity,
            ProjectSortMode::Activity => ProjectSortMode::Manual,
        }
    }

    /// True when the sidebar should use the activity-sorted view.
    pub fn is_activity(self) -> bool {
        matches!(self, ProjectSortMode::Activity)
    }
}

/// Restore bounds for an OS window: origin + size in screen pixels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct WindowBounds {
    pub origin_x: f32,
    pub origin_y: f32,
    pub width: f32,
    pub height: f32,
}

/// Expansion preferences for project branches and terminal lists in one sidebar.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SidebarTreeState {
    #[serde(default, skip_serializing_if = "HashSet::is_empty")]
    pub expanded_projects: HashSet<String>,
    #[serde(default, skip_serializing_if = "HashSet::is_empty")]
    pub collapsed_worktrees: HashSet<String>,
    #[serde(default, skip_serializing_if = "HashSet::is_empty")]
    pub collapsed_terminals: HashSet<String>,
    /// Agent sessions whose sub-agents are folded away in the Agents list,
    /// by the id of the session at the top of the group.
    #[serde(default, skip_serializing_if = "HashSet::is_empty")]
    pub collapsed_agent_groups: HashSet<String>,
}

impl SidebarTreeState {
    fn is_empty(&self) -> bool {
        self.expanded_projects.is_empty()
            && self.collapsed_worktrees.is_empty()
            && self.collapsed_terminals.is_empty()
            && self.collapsed_agent_groups.is_empty()
    }

    pub fn set_project_expanded(&mut self, project_id: &str, expanded: bool) -> bool {
        if expanded {
            self.expanded_projects.insert(project_id.to_owned())
        } else {
            self.expanded_projects.remove(project_id)
        }
    }

    pub fn expand_terminal_list(&mut self, project_id: &str) -> bool {
        let project_changed = self.set_project_expanded(project_id, true);
        let terminals_changed = self.collapsed_terminals.remove(project_id);
        project_changed || terminals_changed
    }

    fn project_sets_mut(&mut self) -> [&mut HashSet<String>; 4] {
        [
            &mut self.expanded_projects,
            &mut self.collapsed_worktrees,
            &mut self.collapsed_terminals,
            &mut self.collapsed_agent_groups,
        ]
    }

    pub(crate) fn remove_project(&mut self, project_id: &str) -> bool {
        let mut removed = false;
        for set in self.project_sets_mut() {
            removed |= set.remove(project_id);
        }
        removed
    }

    pub fn retain_projects(&mut self, mut keep: impl FnMut(&str) -> bool) -> bool {
        let mut changed = false;
        for set in self.project_sets_mut() {
            let old_len = set.len();
            set.retain(|id| keep(id));
            changed |= set.len() != old_len;
        }
        changed
    }

    pub fn remap_project_ids(&mut self, remap: impl Fn(&str) -> String) {
        for set in self.project_sets_mut() {
            *set = set.drain().map(|id| remap(&id)).collect();
        }
    }
}

/// Per-window viewport state. One instance per open window (main + extras).
///
/// `id` is the stable identity that pairs with `WindowId::Extra(Uuid)`. It is
/// load-bearing only for extras: the main slot is addressed by
/// `WindowId::Main` (not by id), so `main_window.id` is effectively ignored at
/// runtime. The field defaults to a fresh `Uuid::new_v4()` both for in-process
/// construction (`Default::default()`) and for deserialization of older
/// `workspace.json` files written before the field existed (via
/// `#[serde(default = "Uuid::new_v4")]`). Keeping the field present on every
/// `WindowState` -- main included -- avoids a per-variant struct fork and
/// keeps the on-disk shape uniform.
/// Where a project card sits on the canvas, in canvas units (pixels at 100%).
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
pub struct CanvasPoint {
    pub x: f32,
    pub y: f32,
}

/// What part of the canvas a window shows: the screen offset of the canvas
/// origin, and the zoom.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
pub struct CanvasViewport {
    pub x: f32,
    pub y: f32,
    pub zoom: f32,
}

impl Default for CanvasViewport {
    fn default() -> Self {
        Self {
            x: 0.0,
            y: 0.0,
            zoom: 1.0,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct WindowState {
    /// Stable identity for this window. Matches `WindowId::Extra(_)` for
    /// extras; unused for the main slot (addressed by variant).
    ///
    /// **DO NOT compare `main_window.id` across `WorkspaceData` instances.**
    /// Main is addressed by `WindowId::Main`, never by id. Every default
    /// construction mints a fresh uuid, and the serde default behaves the
    /// same for legacy files written before this field existed, so two
    /// instances loaded from the same JSON can have different
    /// `main_window.id` values. Treat the field as identity-only for
    /// extras; for main it is opaque persistence padding.
    #[serde(default = "Uuid::new_v4")]
    pub id: Uuid,
    /// Project IDs hidden in this window's grid.
    #[serde(default)]
    pub hidden_project_ids: HashSet<String>,
    /// Folder filter (folder ID) limiting visible projects in this window.
    #[serde(default)]
    pub folder_filter: Option<String>,
    /// Relative project sizes scoped to this window.
    ///
    /// Axis-agnostic: in `ProjectLayoutMode::Columns` these are widths, in
    /// `Rows` they are heights. The same weight carries over when the
    /// orientation flips, so a window's relative sizing survives a toggle.
    #[serde(default)]
    pub project_widths: HashMap<String, f32>,
    /// Whether each project's info panel was opened or closed by hand in
    /// this window, by project id. Absent follows the default: shown for an
    /// agent session with room beside it, else the grid's switch. Cleared
    /// when the grid's switch flips, which speaks for every column.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub info_panel_choice: HashMap<String, bool>,
    /// Persisted pixels per project-width unit after the first resize.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub project_width_scale: Option<f32>,
    /// Orientation of the project grid in this window (columns vs rows).
    #[serde(default)]
    pub project_layout: ProjectLayoutMode,
    /// How the sidebar orders projects in this window (manual vs activity).
    #[serde(default)]
    pub project_sort_mode: ProjectSortMode,
    /// How the sidebar orders agent sessions in this window.
    #[serde(default)]
    pub agent_sort_mode: AgentSortMode,
    /// Orientation of the agents overview grid in this window.
    ///
    /// Its own setting rather than sharing `project_layout`: the two overviews
    /// hold different things in different numbers — a handful of agents whose
    /// output you read, versus your repos — and the orientation that suits one
    /// rarely suits the other.
    #[serde(default)]
    pub agent_layout: ProjectLayoutMode,
    /// Whether agent-session columns open on their info instead of their
    /// terminal.
    ///
    /// The overview-wide default. A column can still be flipped on its own; it
    /// follows this again the next time this changes, so the switch always
    /// means "all of them" rather than "all the ones I haven't touched".
    #[serde(default)]
    pub agents_show_info: bool,
    /// Whether project columns open on their info instead of their terminal.
    ///
    /// The projects overview's counterpart to `agents_show_info`, and separate
    /// from it for the same reason the two overviews keep their own
    /// orientation: reading an agent's context and reading a repo's are
    /// different habits, and turning one on should not flip the other.
    #[serde(default)]
    pub projects_show_info: bool,
    /// Whether the sidebar's Projects list shows each worktree's agent
    /// sessions under it, and a coordinator's under the repos it was given.
    ///
    /// On by default, and so on for a window saved before the setting
    /// existed: seeing which agents work in a repo is what the list is for.
    #[serde(default = "default_true")]
    pub projects_show_agents: bool,
    /// Whether the main area is showing every agent session at once.
    ///
    /// The agents-tab counterpart to clearing the folder filter: it is what
    /// "Overview" means on that tab. Separate from `folder_filter` because it
    /// selects a *kind* of project rather than a folder, and the two must not
    /// be able to contradict each other.
    #[serde(default)]
    pub agents_overview: bool,
    /// Opt-in: in the manual (`ProjectSortMode::Manual`) view, surface a
    /// "needs attention" section at the top of the sidebar that *duplicates*
    /// the projects with an unseen bell/notification, so they're reachable
    /// without losing the hand-arranged folder layout below. Default off.
    /// Irrelevant in the activity view, which already has a NEEDS ATTENTION
    /// tier. Per-window so each window opts in independently.
    #[serde(default)]
    pub show_attention_section: bool,
    /// Parent projects whose family (main checkout + worktrees) this window
    /// shows in status lanes (one lane per board column, "No status" where
    /// the board settings put it)
    /// while focused. Only honoured while the status board is enabled.
    #[serde(default, skip_serializing_if = "HashSet::is_empty")]
    pub status_lanes_projects: HashSet<String>,
    /// Whether this window's overview (no project focused) stands its
    /// columns in status lanes, every visible column grouped by its own
    /// status. Independent of `status_lanes_projects`, which applies only
    /// while a family is focused. Only honoured while the status board is
    /// enabled.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub status_lanes_overview: bool,
    /// Per-folder collapsed state in this window's sidebar.
    #[serde(default)]
    pub folder_collapsed: HashMap<String, bool>,
    #[serde(default, skip_serializing_if = "SidebarTreeState::is_empty")]
    pub sidebar_tree: SidebarTreeState,
    /// Last-known OS window bounds (used to restore position on next launch).
    #[serde(default)]
    pub os_bounds: Option<WindowBounds>,
    /// Whether the sidebar is open in this window. `None` means no per-window
    /// value has been recorded yet, so callers should fall back to app settings.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sidebar_open: Option<bool>,
    /// Canvas cards this window's user placed by hand, by project id. A
    /// project without an entry is placed by the canvas's automatic layout.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub canvas_positions: HashMap<String, CanvasPoint>,
    /// The canvas pan and zoom this window last showed. `None` fits the
    /// canvas to its cards.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub canvas_viewport: Option<CanvasViewport>,
    /// The harness view this window last showed, so it reopens on it. `None`
    /// when it showed the projects grid or an overview.
    ///
    /// Read by slug and leniently: a section a newer okena wrote, or one since
    /// removed, reopens on no view instead of discarding the whole layout file.
    #[serde(
        default,
        skip_serializing_if = "Option::is_none",
        deserialize_with = "lenient_harness_section"
    )]
    pub harness_section: Option<okena_core::harness::HarnessSection>,
    /// How the sidebar's Agents list is laid out in this window: grouped by
    /// project, or the flat Active view.
    #[serde(default, skip_serializing_if = "is_default_agent_list_view")]
    pub agent_list_view: AgentListView,
    /// Worktrees hidden on a studio's compact worktrees card, by the studio's
    /// centre (a session's project id, or `project:<provider>:<group>`), as
    /// project ids. Presentation only: hiding one removes nothing.
    #[serde(default, skip_serializing_if = "HashMap::is_empty")]
    pub studio_hidden_worktrees: HashMap<String, Vec<String>>,
}

fn is_default_agent_list_view(view: &AgentListView) -> bool {
    *view == AgentListView::default()
}

fn default_true() -> bool {
    true
}

/// A persisted harness section, or `None` for one this build does not know.
fn lenient_harness_section<'de, D>(
    deserializer: D,
) -> Result<Option<okena_core::harness::HarnessSection>, D::Error>
where
    D: serde::Deserializer<'de>,
{
    let slug: Option<String> = Option::deserialize(deserializer)?;
    Ok(slug
        .as_deref()
        .and_then(okena_core::harness::HarnessSection::from_slug))
}

impl Default for WindowState {
    fn default() -> Self {
        // Fresh Uuid per default-construction so two extras minted at runtime
        // never collide. Matches the serde default for missing-on-disk ids.
        Self {
            id: Uuid::new_v4(),
            hidden_project_ids: HashSet::new(),
            folder_filter: None,
            project_widths: HashMap::new(),
            info_panel_choice: HashMap::new(),
            project_width_scale: None,
            project_layout: ProjectLayoutMode::default(),
            project_sort_mode: ProjectSortMode::default(),
            agent_sort_mode: AgentSortMode::default(),
            agent_layout: ProjectLayoutMode::default(),
            agents_overview: false,
            agents_show_info: false,
            projects_show_info: false,
            projects_show_agents: true,
            show_attention_section: false,
            status_lanes_projects: HashSet::new(),
            status_lanes_overview: false,
            folder_collapsed: HashMap::new(),
            sidebar_tree: SidebarTreeState::default(),
            os_bounds: None,
            sidebar_open: None,
            canvas_positions: HashMap::new(),
            canvas_viewport: None,
            harness_section: None,
            agent_list_view: AgentListView::default(),
            studio_hidden_worktrees: HashMap::new(),
        }
    }
}

impl WindowState {
    /// Whether the grid this window is showing opens its columns on their info.
    ///
    /// Picks by what is on screen, the way the grid's orientation does, so the
    /// control above the grid and every column in it read the same switch.
    pub fn grid_show_info(&self) -> bool {
        if self.agents_overview {
            self.agents_show_info
        } else {
            self.projects_show_info
        }
    }

    /// Set the info switch of whichever grid this window is showing.
    pub fn set_grid_show_info(&mut self, on: bool) {
        self.info_panel_choice.clear();
        if self.agents_overview {
            self.agents_show_info = on;
        } else {
            self.projects_show_info = on;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use okena_core::types::SplitDirection;

    #[test]
    fn flipping_the_info_switch_clears_each_projects_choice() {
        let mut window = WindowState::default();
        window.info_panel_choice.insert("s1".into(), false);
        window.set_grid_show_info(true);
        assert!(window.info_panel_choice.is_empty());
        assert!(window.grid_show_info());
    }

    #[test]
    fn the_harness_section_survives_a_round_trip_and_an_unknown_one_is_dropped() {
        use okena_core::harness::HarnessSection;
        for section in HarnessSection::all() {
            let window = WindowState {
                harness_section: Some(section),
                ..WindowState::default()
            };
            let json = serde_json::to_string(&window).expect("encode");
            let back: WindowState = serde_json::from_str(&json).expect("decode");
            assert_eq!(back.harness_section, Some(section));
        }
        // A layout saved before the Library reopens on it: Specs and
        // Knowledge are where its origins used to be shown (QBL-440).
        for old in ["specs", "knowledge"] {
            let back: WindowState =
                serde_json::from_str(&format!(r#"{{"harness_section":"{old}"}}"#)).expect("decode");
            assert_eq!(back.harness_section, Some(HarnessSection::Library), "{old}");
            // And it is saved back under the name it has now.
            let json = serde_json::to_string(&back).expect("encode");
            assert!(json.contains(r#""harness_section":"library""#), "got {json}");
        }
        // A section a newer okena wrote must not cost the whole layout file.
        let back: WindowState =
            serde_json::from_str(r#"{"harness_section":"deployments","sidebar_open":true}"#)
                .expect("decode");
        assert_eq!(back.harness_section, None);
        assert_eq!(back.sidebar_open, Some(true));
    }

    #[test]
    fn the_canvas_is_its_own_mode_and_flips_back_to_columns() {
        assert!(ProjectLayoutMode::Canvas.is_canvas());
        assert!(!ProjectLayoutMode::Canvas.is_rows());
        assert_eq!(
            ProjectLayoutMode::Canvas.toggled(),
            ProjectLayoutMode::Columns
        );
        assert_eq!(
            serde_json::to_value(ProjectLayoutMode::Canvas).expect("json"),
            "canvas"
        );
    }

    #[test]
    fn canvas_placement_round_trips_and_is_absent_until_used() {
        let empty = serde_json::to_value(WindowState::default()).expect("json");
        assert!(empty.get("canvas_positions").is_none());
        assert!(empty.get("canvas_viewport").is_none());

        let s = WindowState {
            project_layout: ProjectLayoutMode::Canvas,
            canvas_positions: HashMap::from([(
                "p1".to_string(),
                CanvasPoint { x: 120.0, y: -40.5 },
            )]),
            canvas_viewport: Some(CanvasViewport {
                x: 10.0,
                y: 20.0,
                zoom: 0.75,
            }),
            ..WindowState::default()
        };
        let back: WindowState =
            serde_json::from_str(&serde_json::to_string(&s).expect("encode")).expect("decode");
        assert_eq!(back.project_layout, ProjectLayoutMode::Canvas);
        assert_eq!(
            back.canvas_positions.get("p1"),
            Some(&CanvasPoint { x: 120.0, y: -40.5 })
        );
        assert_eq!(back.canvas_viewport, s.canvas_viewport);
    }

    #[test]
    fn window_state_default_is_empty() {
        let s = WindowState::default();
        assert!(s.hidden_project_ids.is_empty());
        assert!(s.folder_filter.is_none());
        assert!(s.project_widths.is_empty());
        assert!(s.project_width_scale.is_none());
        assert!(s.folder_collapsed.is_empty());
        assert!(s.os_bounds.is_none());
    }

    #[test]
    fn window_state_serde_roundtrip_populated() {
        let mut hidden = HashSet::new();
        hidden.insert("p1".to_string());
        hidden.insert("p2".to_string());

        let mut widths = HashMap::new();
        widths.insert("p3".to_string(), 0.42);

        let mut collapsed = HashMap::new();
        collapsed.insert("f1".to_string(), true);

        let original = WindowState {
            id: Uuid::new_v4(),
            hidden_project_ids: hidden,
            folder_filter: Some("folder-7".to_string()),
            project_widths: widths,
            info_panel_choice: HashMap::new(),
            project_width_scale: Some(12.5),
            project_layout: ProjectLayoutMode::Rows,
            project_sort_mode: ProjectSortMode::Activity,
            agent_sort_mode: AgentSortMode::Name,
            agent_layout: ProjectLayoutMode::Rows,
            agents_overview: true,
            agents_show_info: true,
            projects_show_info: true,
            projects_show_agents: false,
            show_attention_section: true,
            status_lanes_projects: HashSet::new(),
            status_lanes_overview: true,
            folder_collapsed: collapsed,
            sidebar_tree: SidebarTreeState {
                expanded_projects: HashSet::from(["checkout".into()]),
                collapsed_worktrees: HashSet::from(["parent".into()]),
                collapsed_terminals: HashSet::from(["checkout".into()]),
                collapsed_agent_groups: HashSet::from(["session".into()]),
            },
            os_bounds: Some(WindowBounds {
                origin_x: 100.0,
                origin_y: 50.0,
                width: 1280.0,
                height: 800.0,
            }),
            sidebar_open: Some(false),
            canvas_positions: HashMap::new(),
            canvas_viewport: None,
            harness_section: None,
            agent_list_view: AgentListView::Active,
            studio_hidden_worktrees: HashMap::from([("s1".into(), vec!["w1".into()])]),
        };

        let json = serde_json::to_string(&original).unwrap();
        let reloaded: WindowState = serde_json::from_str(&json).unwrap();

        assert_eq!(reloaded.id, original.id);
        assert_eq!(reloaded.hidden_project_ids, original.hidden_project_ids);
        assert_eq!(reloaded.folder_filter, original.folder_filter);
        assert_eq!(reloaded.project_widths, original.project_widths);
        assert_eq!(reloaded.project_width_scale, original.project_width_scale);
        assert_eq!(reloaded.project_layout, original.project_layout);
        assert_eq!(reloaded.project_sort_mode, original.project_sort_mode);
        assert_eq!(reloaded.agents_show_info, original.agents_show_info);
        assert_eq!(reloaded.projects_show_info, original.projects_show_info);
        assert_eq!(reloaded.projects_show_agents, original.projects_show_agents);
        assert_eq!(reloaded.agent_list_view, AgentListView::Active);
        assert_eq!(
            reloaded.show_attention_section,
            original.show_attention_section
        );
        assert_eq!(
            reloaded.status_lanes_overview,
            original.status_lanes_overview
        );
        assert_eq!(reloaded.folder_collapsed, original.folder_collapsed);
        assert_eq!(reloaded.sidebar_tree, original.sidebar_tree);
        assert_eq!(reloaded.os_bounds, original.os_bounds);
        assert_eq!(reloaded.sidebar_open, original.sidebar_open);
        assert_eq!(
            reloaded.studio_hidden_worktrees,
            original.studio_hidden_worktrees
        );
    }

    #[test]
    fn missing_sidebar_open_deserializes_as_unset() {
        let s: WindowState = serde_json::from_str("{}").unwrap();
        assert_eq!(s.sidebar_open, None);
    }

    #[test]
    fn agent_list_view_defaults_to_by_project_and_is_omitted_then() {
        let s: WindowState = serde_json::from_str("{}").unwrap();
        assert_eq!(s.agent_list_view, AgentListView::ByProject);
        let json = serde_json::to_value(WindowState::default()).unwrap();
        assert!(json.get("agent_list_view").is_none());
        let active = WindowState {
            agent_list_view: AgentListView::Active,
            ..Default::default()
        };
        let json = serde_json::to_value(&active).unwrap();
        assert_eq!(json["agent_list_view"], "active");
    }

    #[test]
    fn overview_lanes_default_off_and_omitted_when_off() {
        let s: WindowState = serde_json::from_str("{}").unwrap();
        assert!(!s.status_lanes_overview);
        let json = serde_json::to_value(WindowState::default()).unwrap();
        assert!(json.get("status_lanes_overview").is_none());
    }

    #[test]
    fn distinct_default_window_states_have_distinct_ids() {
        // Default minting uses Uuid::new_v4() so two extras created via
        // Default::default() never collide. Pins the runtime contract that
        // `WindowId::Extra(state.id)` is unique-by-construction.
        let a = WindowState::default();
        let b = WindowState::default();
        assert_ne!(a.id, b.id);
        // And neither is the nil uuid (which is what Uuid::default() returns).
        assert_ne!(a.id, Uuid::nil());
        assert_ne!(b.id, Uuid::nil());
    }

    #[test]
    fn deserialize_missing_id_gets_fresh_non_nil_uuid() {
        // Forward-compatibility: workspace.json files written before the id
        // field existed must still load. The serde default mints a fresh
        // Uuid::new_v4() per missing entry. Two such loads must produce
        // distinct ids (so an old file that contains two extras does not
        // collapse to a single id) and neither may be nil.
        let a: WindowState = serde_json::from_str("{}").unwrap();
        let b: WindowState = serde_json::from_str("{}").unwrap();
        assert_ne!(a.id, b.id);
        assert_ne!(a.id, Uuid::nil());
    }

    #[test]
    fn window_state_deserializes_from_empty_object() {
        // Any missing field must default — schema invariant: a window always
        // loads, even from minimal/corrupt input. Bootstrap path relies on
        // this when an old workspace.json has no per-window section.
        let s: WindowState = serde_json::from_str("{}").unwrap();
        assert!(s.hidden_project_ids.is_empty());
        assert!(s.folder_filter.is_none());
        assert!(s.project_widths.is_empty());
        assert!(s.folder_collapsed.is_empty());
        assert!(s.os_bounds.is_none());
        assert_eq!(s.sidebar_open, None);
        assert!(s.sidebar_tree.is_empty());
        assert_eq!(s.project_layout, ProjectLayoutMode::Columns);
        assert_eq!(s.project_sort_mode, ProjectSortMode::Manual);
        assert!(!s.show_attention_section);
    }

    #[test]
    fn the_info_switch_follows_the_grid_on_screen() {
        // Each overview keeps its own switch; the one read and written is
        // whichever grid is showing, so the view bar never flips a grid you
        // are not looking at.
        let mut s = WindowState::default();
        assert!(!s.grid_show_info(), "terminals by default");

        s.set_grid_show_info(true);
        assert!(s.projects_show_info);
        assert!(!s.agents_show_info, "the agents overview is untouched");

        s.agents_overview = true;
        assert!(!s.grid_show_info(), "the agents overview reads its own");
        s.set_grid_show_info(true);
        assert!(s.agents_show_info);

        s.set_grid_show_info(false);
        assert!(!s.agents_show_info);
        assert!(s.projects_show_info, "and leaves the projects one alone");
    }

    #[test]
    fn an_older_window_state_shows_agents_in_the_projects_list() {
        let s: WindowState = serde_json::from_str(r#"{"projects_show_info":true}"#).unwrap();
        assert!(s.projects_show_agents);
        assert!(WindowState::default().projects_show_agents);
    }

    #[test]
    fn an_older_window_state_opens_projects_on_their_terminals() {
        let s: WindowState = serde_json::from_str(r#"{"agents_show_info":true}"#).unwrap();
        assert!(!s.projects_show_info);
    }

    #[test]
    fn rows_present_canonical_splits_on_the_opposite_axis() {
        assert_eq!(
            ProjectLayoutMode::Columns.presented_split_direction(SplitDirection::Horizontal),
            SplitDirection::Horizontal
        );
        assert_eq!(
            ProjectLayoutMode::Rows.presented_split_direction(SplitDirection::Horizontal),
            SplitDirection::Vertical
        );
        assert_eq!(
            ProjectLayoutMode::Rows.presented_split_direction(SplitDirection::Vertical),
            SplitDirection::Horizontal
        );
    }

    #[test]
    fn grid_mode_roundtrips_and_keeps_the_rest_of_the_window() {
        let mut widths = HashMap::new();
        widths.insert("p1".to_string(), 0.3);
        let original = WindowState {
            project_layout: ProjectLayoutMode::Grid,
            project_widths: widths,
            info_panel_choice: HashMap::new(),
            ..WindowState::default()
        };

        let json = serde_json::to_value(&original).unwrap();
        assert_eq!(json["project_layout"], "grid");
        let reloaded: WindowState = serde_json::from_value(json).unwrap();
        assert_eq!(reloaded.project_layout, ProjectLayoutMode::Grid);
        assert_eq!(reloaded.project_widths, original.project_widths);
    }
}
