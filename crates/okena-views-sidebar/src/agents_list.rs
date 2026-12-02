//! The sidebar "AGENTS" section — a flat, cross-project list of panes running
//! an AI coding agent that reports its status via `OSC 9001`.
//!
//! It covers the agents no agent session owns, such as a `claude` started by
//! hand in a project; sessions have their own cards in the Agents list. Rows
//! are sorted by attention (blocked → done → working → idle), regardless of
//! which project they live in, and clicking one jumps to that pane. The
//! section hides itself when no such agent is active, and the
//! `sidebar.show_agents` setting turns it off entirely. Per-pane indicators
//! still live on the tab itself (see `okena-views-terminal`).

use gpui::*;
use gpui_component::tooltip::Tooltip;
use okena_core::agent_status::AgentStatus;
use okena_ui::theme::theme;
use okena_ui::tokens::{ui_text_md, ui_text_ms, ui_text_sm};

use crate::sidebar::Sidebar;

/// One running agent, projected for rendering (owned so we don't hold the
/// workspace / terminal-registry locks while building elements).
struct SidebarAgentInfo {
    terminal_id: String,
    project_id: String,
    display_name: String,
    project_name: String,
    status: AgentStatus,
}

/// Order agent rows by attention — blocked, then done, then working, then idle
/// — breaking ties on project name, then terminal id.
///
/// Ties never use the display name: an agent rewrites its terminal title while
/// it works (Claude Code animates a spinner glyph at its start), so two working
/// agents would swap places on every frame.
///
/// A free function rather than an inline `sort_by`, because this ordering is
/// the contract `docs/reference/agent-status.md` states, and `collect_agents` around it
/// needs a GPUI view plus the terminal registry to call. Inverting the
/// comparator would sink blocked agents to the bottom with nothing to notice.
fn sort_agents_by_attention(agents: &mut [SidebarAgentInfo]) {
    agents.sort_by(|a, b| {
        b.status
            .lifecycle
            .priority()
            .cmp(&a.status.lifecycle.priority())
            .then_with(|| a.project_name.cmp(&b.project_name))
            .then_with(|| a.terminal_id.cmp(&b.terminal_id))
    });
}

impl Sidebar {
    /// Render the AGENTS section (header + one row per active agent), or an
    /// empty element when no agent is reporting a status or the user turned
    /// the section off (`sidebar.show_agents`).
    pub fn render_agents_section(&self, cx: &mut Context<Self>) -> impl IntoElement {
        if !self.sidebar_settings(cx).show_agents {
            return div().into_any_element();
        }
        let agents = self.collect_agents(cx);
        if agents.is_empty() {
            return div().into_any_element();
        }

        let mut children: Vec<AnyElement> = Vec::new();
        children.push(
            self.render_agents_header(agents.len(), cx)
                .into_any_element(),
        );
        for agent in &agents {
            children.push(self.render_agent_row(agent, cx).into_any_element());
        }
        div().children(children).into_any_element()
    }

    /// Collect every non-hook terminal in the active space that currently has
    /// an agent status, sorted by lifecycle priority (blocked first), then
    /// project.
    ///
    /// Agent sessions are left out: the Agents list draws each as a card, and
    /// the Projects list nests them under their worktree, so listing their
    /// panes here too showed every session twice, with two status sources
    /// that could disagree. What is left is what only this section shows: an
    /// agent started by hand in an ordinary project.
    fn collect_agents(&self, cx: &mut Context<Self>) -> Vec<SidebarAgentInfo> {
        let workspace = self.workspace.read(cx);
        let terminals = self.terminals.lock();
        let mut agents: Vec<SidebarAgentInfo> = Vec::new();
        for project in workspace.projects_in_active_space() {
            if project.agent_role().is_some() {
                continue;
            }
            let Some(layout) = project.layout.as_ref() else {
                continue;
            };
            for tid in layout.collect_terminal_ids() {
                // Hook terminals have their own panel.
                if project.hook_terminals.contains_key(&tid) {
                    continue;
                }
                let Some(term) = terminals.get(tid.as_str()) else {
                    continue;
                };
                let Some(status) = term.agent_status() else {
                    continue;
                };
                let display_name = project.terminal_display_name(&tid, term.title());
                agents.push(SidebarAgentInfo {
                    terminal_id: tid,
                    project_id: project.id.clone(),
                    display_name,
                    project_name: project.name.clone(),
                    status,
                });
            }
        }
        sort_agents_by_attention(&mut agents);
        agents
    }

    fn render_agents_header(&self, count: usize, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        div()
            .h(px(28.0))
            .px(px(12.0))
            .mt(px(8.0))
            .flex()
            .items_center()
            .gap(px(6.0))
            .child(
                div()
                    .text_size(ui_text_ms(cx))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(t.text_secondary))
                    .child("AGENTS"),
            )
            .child(
                div()
                    .text_size(ui_text_sm(cx))
                    .text_color(rgb(t.text_muted))
                    .child(count.to_string()),
            )
    }

    fn render_agent_row(
        &self,
        agent: &SidebarAgentInfo,
        cx: &mut Context<Self>,
    ) -> impl IntoElement {
        let t = theme(cx);
        let dot_color = rgb(agent.status.lifecycle.theme_color(&t));
        let project_id = agent.project_id.clone();
        let terminal_id = agent.terminal_id.clone();
        // Agent-supplied text: flattened and clipped before it reaches either
        // line, since the tooltip has no ellipsis to save it.
        let custom = agent
            .status
            .custom
            .as_deref()
            .map(okena_core::agent_status::display_snippet)
            .filter(|c| !c.is_empty());

        // Two-line layout: the terminal title (usually the agent's task) on top,
        // the project — plus any free-form status the agent reports — muted
        // underneath, so a long title can no longer crowd out the project the
        // pane belongs to. Both lines ellipsize independently.
        let title = agent.display_name.clone();
        // Hover reveals whatever the lines truncate.
        let tooltip = match &custom {
            Some(c) => format!("{title} · {c}"),
            None => title.clone(),
        };
        // Second line: "project" or "project · custom status".
        let subtitle = match &custom {
            Some(c) => format!("{} · {c}", agent.project_name),
            None => agent.project_name.clone(),
        };

        div()
            .id(ElementId::Name(
                format!("agent-row-{}", agent.terminal_id).into(),
            ))
            .px(px(12.0))
            .py(px(5.0))
            .flex()
            .items_start()
            .gap(px(6.0))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(t.bg_hover)))
            .on_click(cx.listener(move |this, _, _window, cx| {
                this.cursor_index = None;
                let workspace = this.workspace.clone();
                let window_id = this.window_id;
                this.focus_manager.update(cx, |fm, cx| {
                    workspace.update(cx, |ws, cx| {
                        ws.focus_terminal_by_id(fm, window_id, &project_id, &terminal_id, cx);
                    });
                    cx.notify();
                });
            }))
            // Lifecycle status dot, nudged down to sit on the title line.
            .child(
                div()
                    .mt(px(4.0))
                    .w(px(8.0))
                    .h(px(8.0))
                    .rounded_full()
                    .bg(dot_color)
                    .flex_shrink_0(),
            )
            // Text column: title over project, each ellipsized.
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .flex()
                    .flex_col()
                    .gap(px(1.0))
                    // Line 1 — terminal title / agent task.
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(ui_text_md(cx))
                            .text_color(rgb(t.text_primary))
                            .child(title),
                    )
                    // Line 2 — project (+ optional free-form status).
                    .child(
                        div()
                            .min_w_0()
                            .overflow_hidden()
                            .whitespace_nowrap()
                            .text_ellipsis()
                            .text_size(ui_text_sm(cx))
                            .text_color(rgb(t.text_muted))
                            .child(subtitle),
                    ),
            )
            .tooltip(move |window, cx| Tooltip::new(tooltip.clone()).build(window, cx))
    }
}

#[cfg(test)]
mod tests {
    // Specific imports, not `use super::*` — this file has `use gpui::*`, whose
    // `test` proc macro shadows std's `#[test]` (see okena-app/src/CLAUDE.md).
    use super::{SidebarAgentInfo, sort_agents_by_attention};
    use okena_core::agent_status::{AgentLifecycle, AgentStatus};

    fn agent(name: &str, lifecycle: AgentLifecycle) -> SidebarAgentInfo {
        agent_in("proj", name, lifecycle)
    }

    fn agent_in(project: &str, name: &str, lifecycle: AgentLifecycle) -> SidebarAgentInfo {
        SidebarAgentInfo {
            terminal_id: format!("t-{name}"),
            project_id: "p1".to_string(),
            display_name: name.to_string(),
            project_name: project.to_string(),
            status: AgentStatus::new(lifecycle),
        }
    }

    #[test]
    fn agents_sort_by_attention_then_terminal() {
        // The documented contract: blocked → done → working → idle. The section
        // exists to surface what needs the user *now*, so an inverted comparator
        // would be the exact opposite of useful.
        let mut agents = vec![
            agent("zeta", AgentLifecycle::Idle),
            agent("beta", AgentLifecycle::Working),
            agent("alpha", AgentLifecycle::Done),
            agent("delta", AgentLifecycle::Blocked),
            agent("charlie", AgentLifecycle::Blocked),
        ];
        sort_agents_by_attention(&mut agents);

        let order: Vec<&str> = agents.iter().map(|a| a.display_name.as_str()).collect();
        assert_eq!(order, vec!["charlie", "delta", "alpha", "beta", "zeta"]);
    }

    #[test]
    fn agents_order_ignores_title_changes() {
        // Claude Code animates a spinner at the start of its title, so a
        // title-based tie-break swaps two working agents on every frame.
        let order = |a_title: &str, b_title: &str| {
            let mut a = agent_in("alpha", a_title, AgentLifecycle::Working);
            a.terminal_id = "t-a".to_string();
            let mut b = agent_in("beta", b_title, AgentLifecycle::Working);
            b.terminal_id = "t-b".to_string();
            let mut agents = vec![b, a];
            sort_agents_by_attention(&mut agents);
            agents
                .iter()
                .map(|a| a.terminal_id.clone())
                .collect::<Vec<_>>()
        };
        assert_eq!(order("◐ task", "◑ task"), vec!["t-a", "t-b"]);
        assert_eq!(order("◑ task", "◐ task"), vec!["t-a", "t-b"]);
    }

    #[test]
    fn agents_in_one_project_order_by_terminal_not_title() {
        // Title order is the reverse of terminal-id order, so only the
        // terminal tie-break yields this result.
        let mut first = agent("zulu", AgentLifecycle::Working);
        first.terminal_id = "t-1".to_string();
        let mut second = agent("alpha", AgentLifecycle::Working);
        second.terminal_id = "t-2".to_string();
        let mut agents = vec![second, first];
        sort_agents_by_attention(&mut agents);

        let order: Vec<&str> = agents.iter().map(|a| a.terminal_id.as_str()).collect();
        assert_eq!(order, vec!["t-1", "t-2"]);
    }

    #[test]
    fn agents_sort_is_stable_for_an_empty_or_single_list() {
        let mut empty: Vec<SidebarAgentInfo> = Vec::new();
        sort_agents_by_attention(&mut empty);
        assert!(empty.is_empty());

        let mut one = vec![agent("solo", AgentLifecycle::Working)];
        sort_agents_by_attention(&mut one);
        assert_eq!(one[0].display_name, "solo");
    }
}
