//! The Agents tab's **Active** view: every live agent session of the space
//! showing, in one flat list, the ones that need you on top.
//!
//! The alternative to grouping agents under their project. The unit listed is
//! the agent *group* — a session with the sessions grouped under it and the
//! agents opened in its panes (`okena_state::agent_groups`) — placed by the
//! member that asks most of you, drawn as the top session's card with the
//! others as lines. Ordering and the idle cutoff are
//! `okena_state::active_agents`, pure and unit-tested; this file gathers the
//! inputs from what the desktop already mirrors from the daemon (each
//! session's resolved activity and `last_activity_at`) and draws the answer
//! with the same cards the grouped view uses. Nothing here writes
//! daemon-owned state: the view choice is the window's own, like its sort.
//!
//! The order is held while the pointer is over the list (the same hover
//! freeze the Projects activity view uses), so a row never moves away from
//! under a click; cards still restyle live.

use gpui::prelude::*;
use gpui::*;
use gpui_component::{h_flex, v_flex};
use okena_ui::theme::theme;
use okena_ui::tokens::ui_text_ms;
use okena_workspace::state::AgentListView;
use okena_workspace::state::active_agents::{
    self, ActiveAgent, AgentTier, DEFAULT_IDLE_CUTOFF_MS,
};
use okena_workspace::state::agent_groups;
use std::collections::HashMap;

use super::agents_section::SessionRow;
use super::{Sidebar, SidebarList};

impl Sidebar {
    /// How this window's Agents list is laid out.
    pub(super) fn agent_list_view(&self, cx: &App) -> AgentListView {
        self.workspace.read(cx).agent_list_view(self.window_id)
    }

    /// Set how this window's Agents list is laid out.
    pub(super) fn set_agent_list_view(&mut self, view: AgentListView, cx: &mut Context<Self>) {
        let window_id = self.window_id;
        self.workspace.update(cx, |ws, cx| {
            ws.set_agent_list_view(window_id, view, cx);
        });
        // A held order belongs to the view that is going away.
        self.active_agents_order.clear();
        self.header_menu = None;
        cx.notify();
    }

    /// Flip between the Active view and the project-grouped one, showing the
    /// live Agents tab either way: what the `ToggleActiveAgents` action does.
    pub fn toggle_active_agents_view(&mut self, cx: &mut Context<Self>) {
        let next = if self.list == SidebarList::Agents && !self.show_closed_agents {
            self.agent_list_view(cx).toggled()
        } else {
            // Coming from elsewhere, the shortcut means "show me the active
            // agents", not "flip whatever the Agents tab was on".
            AgentListView::Active
        };
        self.list = SidebarList::Agents;
        self.show_closed_agents = false;
        self.cursor_index = None;
        self.set_agent_list_view(next, cx);
    }

    /// Show the live Agents tab in the Active view.
    pub fn show_active_agents_view(&mut self, cx: &mut Context<Self>) {
        self.list = SidebarList::Agents;
        self.show_closed_agents = false;
        self.cursor_index = None;
        self.set_agent_list_view(AgentListView::Active, cx);
    }

    /// The Active view's agents, in the order last drawn: each group's top
    /// session, then the rest of its group. What Next Agent steps through
    /// while the view is on, so the shortcut and the list agree.
    pub(super) fn active_agents_step_order(&self, cx: &App) -> Vec<String> {
        let workspace = self.workspace.read(cx);
        let rows: Vec<(String, usize)> = self
            .live_agent_order(workspace)
            .into_iter()
            .map(|placed| (placed.id, placed.depth))
            .collect();
        let groups = agent_groups::groups_of(&rows);
        self.active_agents_order
            .iter()
            .flat_map(|(_, root)| {
                let members: Vec<String> = groups
                    .iter()
                    .find(|g| &g.root == root)
                    .map(|g| g.members.iter().map(|(id, _)| id.clone()).collect())
                    .unwrap_or_default();
                std::iter::once(root.clone()).chain(members)
            })
            .collect()
    }

    /// Gather every live group of the space showing — its rows in list
    /// order, the top session first — plus the Active ordering of the groups.
    fn collect_active_agents(
        &self,
        now: u64,
        cx: &App,
    ) -> (HashMap<String, Vec<SessionRow>>, active_agents::ActiveList) {
        let workspace = self.workspace.read(cx);
        let focused_id = self.focus_manager.read(cx).focused_project_id().cloned();
        let projects = &workspace.data().projects;
        // The space showing, like every other list in the sidebar: remote and
        // devbox sessions are in it too, mirrored into the same workspace.
        let placed = self.live_agent_order(workspace);
        let mut rows: Vec<SessionRow> = Vec::new();
        for agent in &placed {
            let Some(p) = workspace.project(&agent.id) else {
                continue;
            };
            let Some(role) = p.agent_role() else {
                continue;
            };
            let mut row = self.live_session_row(p, role, workspace, focused_id.as_deref());
            row.depth = agent.depth;
            row.repos = okena_workspace::state::agent_links::session_repos(p, projects)
                .into_iter()
                .filter_map(|id| {
                    let name = workspace.project(&id)?.name.clone();
                    Some((id, name))
                })
                .collect();
            row.last_active = p
                .last_activity_at
                .map(|at| okena_ui::ago::format_ago(at, now));
            rows.push(row);
        }

        let depths: Vec<(String, usize)> = rows
            .iter()
            .map(|row| (row.info.id.clone(), row.depth))
            .collect();
        let mut by_group: HashMap<String, Vec<SessionRow>> = HashMap::new();
        let mut entries: Vec<ActiveAgent> = Vec::new();
        let mut rows = rows.into_iter();
        for group in agent_groups::groups_of(&depths) {
            let members: Vec<SessionRow> = rows.by_ref().take(1 + group.members.len()).collect();
            let agents: Vec<ActiveAgent> = members
                .iter()
                .flat_map(|row| {
                    let last = workspace
                        .project(&row.info.id)
                        .and_then(|p| p.last_activity_at);
                    std::iter::once(ActiveAgent {
                        id: row.info.id.clone(),
                        activity: row.card,
                        last_activity_at: last,
                    })
                    .chain(row.panes.iter().map(move |pane| ActiveAgent {
                        id: format!("{}/{}", pane.project_id, pane.terminal_id),
                        activity: pane.card,
                        last_activity_at: last,
                    }))
                })
                .collect();
            if let Some(entry) = agent_groups::as_entry(&group.root, &agents) {
                entries.push(entry);
            }
            by_group.insert(group.root, members);
        }
        let list = active_agents::arrange(
            entries,
            now,
            DEFAULT_IDLE_CUTOFF_MS,
            self.active_agents_show_all,
        );
        (by_group, list)
    }

    /// The Active view: section headers ("Needs you", "Working", "Recent"),
    /// one card per agent, and a footer saying how many quiet agents it left
    /// out, with the switch to show them.
    pub(super) fn render_active_agents_list(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let now = okena_ui::ago::now_millis();
        let (mut rows, list) = self.collect_active_agents(now, cx);
        let order = active_agents::hold_order(
            &self.active_agents_order,
            &list.rows,
            self.activity_pointer_inside,
        );
        self.active_agents_order = order.clone();

        let t = theme(cx);
        let mut children: Vec<AnyElement> = Vec::new();
        let mut current: Option<AgentTier> = None;
        for (tier, id) in &order {
            let Some(group) = rows.remove(id) else { continue };
            if group.is_empty() {
                continue;
            }
            if current != Some(*tier) {
                current = Some(*tier);
                let count = order.iter().filter(|(t, _)| t == tier).count();
                children.push(self.render_active_tier_header(*tier, count, cx));
            }
            children.push(self.render_agent_group(&group, None, cx).0);
        }

        let empty = order.is_empty().then(|| {
            div()
                .px(px(4.0))
                .py(px(10.0))
                .text_size(ui_text_ms(cx))
                .text_color(rgb(t.text_muted))
                .child(if list.hidden > 0 {
                    "No active agents in the last day."
                } else {
                    "No agent sessions. Start work on a task, draft a change \
                     in the Library, or use + above."
                })
                .into_any_element()
        });

        v_flex()
            .w_full()
            .px(px(8.0))
            .pb(px(4.0))
            .gap(px(6.0))
            .children(children)
            .children(empty)
            .children(self.render_active_footer(list.hidden, cx))
            .into_any_element()
    }

    /// A compact section header: the tier's name, coloured as its cards are
    /// when it is the one that needs you, and how many are in it.
    fn render_active_tier_header(
        &self,
        tier: AgentTier,
        count: usize,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let color = match tier {
            AgentTier::NeedsYou => t.warning,
            AgentTier::Working => t.text_secondary,
            AgentTier::Idle => t.text_muted,
        };
        h_flex()
            .debug_selector(move || format!("active-agents-tier-{}", tier.label()))
            .w_full()
            .px(px(2.0))
            .pt(px(2.0))
            .gap(px(6.0))
            .items_center()
            .child(
                div()
                    .text_size(ui_text_ms(cx))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(color))
                    .child(tier.label()),
            )
            .child(
                div()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(count.to_string()),
            )
            .into_any_element()
    }

    /// How many quiet agents the view leaves out, and the switch to show them
    /// all — or, while showing all, to hide them again. Nothing when there is
    /// nothing to hide.
    fn render_active_footer(&self, hidden: usize, cx: &mut Context<Self>) -> Option<AnyElement> {
        let showing_all = self.active_agents_show_all;
        if hidden == 0 && !showing_all {
            return None;
        }
        let t = theme(cx);
        let text = if showing_all {
            "Hide agents quiet for over a day".to_string()
        } else if hidden == 1 {
            "1 agent quiet for over a day · Show all".to_string()
        } else {
            format!("{hidden} agents quiet for over a day · Show all")
        };
        Some(
            div()
                .id("active-agents-show-all")
                .debug_selector(|| "active-agents-show-all".to_string())
                .w_full()
                .px(px(4.0))
                .py(px(4.0))
                .rounded(px(4.0))
                .cursor_pointer()
                .text_size(ui_text_ms(cx))
                .text_color(rgb(t.text_muted))
                .hover(|s| s.bg(rgb(t.bg_hover)).text_color(rgb(t.text_primary)))
                .child(text)
                .on_click(cx.listener(|this, _, _window, cx| {
                    this.active_agents_show_all = !this.active_agents_show_all;
                    // Showing more is asked for: let the rows move now.
                    this.active_agents_order.clear();
                    cx.notify();
                }))
                .into_any_element(),
        )
    }
}
