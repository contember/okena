//! AGENTS section — agent sessions, separated from the repos.
//!
//! An agent session is a project rooted at the configured projects directory
//! rather than a repo, created when a task spans several of them. Listing it
//! among the repos makes it look like one; it isn't, so it gets its own
//! section with the task it belongs to.
//!
//! Both kinds — sessions working a task and sessions writing a spec — share one
//! list, told apart by a coloured kind badge on each row. Separate sections
//! made the list taller than it needed to be and forced a heading onto a group
//! that was often a single row; the badge carries the same information without
//! spending a line on it.

use gpui::prelude::*;
use gpui::*;
use gpui_component::{h_flex, v_flex};
use okena_ui::theme::theme;
use okena_ui::tokens::ui_text_ms;

use super::{Sidebar, SidebarList, SidebarProjectInfo};

use crate::agent_card::{AgentTier, CardEmphasis, CardState, card_state};
use okena_workspace::state::agent_groups;
use crate::drag::{AgentDrag, AgentDragView};
use crate::item_widgets::sidebar_rename_input;
use okena_core::api::ActionRequest;
use okena_ui::rename_state::is_renaming;
use okena_workspace::state::AgentRole;
use okena_workspace::state::agent_order::{self, AgentDrop, OrderedAgent};
use std::collections::HashMap;

/// Colour for a role's badge.
///
/// Distinct hues rather than shades of one, so the kinds are told apart at a
/// glance in a mixed list. Implementing is the primary colour because it is
/// the one that means work is actually happening.
pub(super) fn role_color(role: AgentRole, t: &okena_ui::theme::ThemeColors) -> u32 {
    match role {
        AgentRole::Implement => t.button_primary_bg,
        AgentRole::Task => t.term_cyan,
        AgentRole::Spec => t.success,
        AgentRole::Knowledge => t.term_magenta,
        AgentRole::Scan => t.term_blue,
        AgentRole::Custom => t.warning,
    }
}

/// The entries of `project_order` that belong to the daemon owning `id`, in
/// order: the list a `MoveProject` for `id` indexes into.
///
/// The sidebar's `project_order` is a mirror, with every daemon's entries in
/// it under a `remote:<connection>:` prefix. The action goes to one daemon and
/// is applied to that daemon's own order, so an index counted across all of
/// them would land in the wrong place.
fn order_of_owner(project_order: &[String], id: &str) -> Vec<String> {
    let owner = |id: &str| {
        id.strip_prefix("remote:")
            .and_then(|rest| rest.split_once(':'))
            .map(|(connection, _)| connection.to_string())
    };
    let wanted = owner(id);
    project_order
        .iter()
        .filter(|entry| owner(entry) == wanted)
        .cloned()
        .collect()
}

/// A session row: the project, its kind, and what it is working on.
pub(super) struct SessionRow {
    pub(super) info: SidebarProjectInfo,
    pub(super) role: AgentRole,
    /// How deep the ticket hierarchy puts it. Filled in after sorting.
    pub(super) depth: usize,
    /// Whether it is in the pinned tier: a pinned top-level agent, or a
    /// sub-agent of one. Filled in after sorting, like `depth`.
    pub(super) pinned: bool,
    /// Whether this is the session currently open in the main area.
    pub(super) focused: bool,
    /// Task key for a task session, change name for a spec session.
    pub(super) subtitle: Option<String>,
    /// How it is doing: the terminal's state and the agent's report combined.
    pub(super) card: CardState,
    /// What the agent last said it was doing.
    pub(super) status: Option<String>,
    /// The tokens it has used, pre-formatted; `None` when none are known.
    pub(super) tokens: Option<String>,
    /// The tickets it works on, its own first: key and title.
    pub(super) tickets: Vec<(String, String)>,
    /// The repos it works in, first the one it is most about: id and name.
    /// Filled in by the Agents list, which groups by the first.
    pub(super) repos: Vec<(String, String)>,
    /// Whether it is its machine's orchestrator, which the list keeps on top.
    pub(super) orchestrator: bool,
    /// How long ago it was last active ("5 min ago"); set by the Active view,
    /// which is ordered by it.
    pub(super) last_active: Option<String>,
    /// The OpenSpec change it is linked to, for the spec chip beside the
    /// ticket chip. `None` without one, or when the subtitle names it.
    pub(super) spec: Option<String>,
    /// Agents opened in other panes of its window, each its own agent:
    /// listed under its card as lines.
    pub(super) panes: Vec<PaneRow>,
}

impl SessionRow {
    /// The strongest tier among the session's own agent and its pane agents.
    pub(super) fn tier(&self) -> AgentTier {
        self.panes
            .iter()
            .map(|pane| AgentTier::of(pane.card))
            .chain(std::iter::once(AgentTier::of(self.card)))
            .min()
            .unwrap_or(AgentTier::Idle)
    }

    /// Whether it, or an agent in one of its panes, wants you.
    pub(super) fn wants_attention(&self) -> bool {
        self.card.wants_attention() || self.panes.iter().any(|pane| pane.card.wants_attention())
    }
}

/// An agent in a pane of a session's window that is not the session's own:
/// someone split the pane and ran `claude`, or opened OpenCode in a tab.
#[derive(Clone)]
pub(super) struct PaneRow {
    pub(super) project_id: String,
    pub(super) terminal_id: String,
    /// The pane's name: the one the user gave it, else its title.
    pub(super) name: String,
    pub(super) card: CardState,
    /// What it last reported, if it did.
    pub(super) status: Option<String>,
}

/// A project heading in the Agents list: the repo, and the agent groups
/// under it.
struct ProjectBucket {
    /// The repo's project id; `None` for agents tied to no repo.
    id: Option<String>,
    name: String,
    /// The machine's orchestrator, when it runs in this repo: above all else
    /// under the heading.
    lead: Vec<AnyElement>,
    /// The pinned agent groups, first under the heading, as arranged.
    pinned: Vec<AnyElement>,
    /// The rest, in the header's sort.
    groups: Vec<AnyElement>,
    /// Top-level agents in it, sub-agents not counted.
    agents: usize,
    /// Whether any agent in it wants you.
    attention: bool,
}

/// A closed session's row: who it was and when it was closed.
pub(super) struct ClosedRow {
    pub(super) info: SidebarProjectInfo,
    pub(super) role: AgentRole,
    pub(super) subtitle: Option<String>,
    /// "closed 3h ago".
    pub(super) when: String,
    /// Whether this is the session currently open in the main area.
    pub(super) focused: bool,
}

/// The closed agent sessions, most recently closed first.
fn closed_sessions(
    projects: &[okena_workspace::state::ProjectData],
) -> Vec<&okena_workspace::state::ProjectData> {
    let mut closed: Vec<_> = projects
        .iter()
        .filter(|p| p.is_closed() && p.agent_role().is_some())
        .collect();
    closed.sort_by(|a, b| {
        b.closed_at
            .cmp(&a.closed_at)
            .then_with(|| a.name.cmp(&b.name))
    });
    closed
}

impl Sidebar {
    /// How a session row names itself: its project info with a tidied name,
    /// and what it is working on when that is not already the name.
    ///
    /// One place for both lists, so a closed session reads exactly as it did
    /// while it was live.
    fn session_identity(
        &self,
        p: &okena_workspace::state::ProjectData,
        role: AgentRole,
        workspace: &okena_workspace::state::Workspace,
    ) -> (SidebarProjectInfo, Option<String>) {
        // The subtitle used to repeat the name — a row read "add-login (spec)"
        // over "add-login" — which cost a line to say nothing.
        let subtitle = match role {
            // A session refining a spec document has no change; its goal
            // names the document instead.
            AgentRole::Spec => p.spec_change.clone().or_else(|| p.custom_session.clone()),
            AgentRole::Knowledge => p.custom_session.clone(),
            AgentRole::Task | AgentRole::Implement => {
                p.task_ref.as_ref().map(|t| t.display_key.clone())
            }
            AgentRole::Custom => p.custom_session.clone(),
            // The repository it maps, or the repositories it links.
            AgentRole::Scan => p.project_scan.clone(),
        };
        let mut info = SidebarProjectInfo::from_project(p, workspace, self.window_id);
        // The badge says "spec"; the name saying "(spec)" as well says it
        // twice. Stripped at display rather than left to a migration: the
        // name is the user's to rename, and rewriting it under them would be
        // worse than showing it tidily.
        if let Some(suffix) = role.legacy_name_suffix()
            && let Some(trimmed) = info.name.strip_suffix(suffix)
        {
            info.name = trimmed.to_string();
        }
        let subtitle = subtitle.filter(|s| s != &info.name);
        (info, subtitle)
    }

    /// Colour for a card state: running, waiting and attention states each have
    /// their own signal colour, while finished/stopped sessions recede.
    pub(super) fn card_color(state: CardState, t: &okena_ui::theme::ThemeColors) -> u32 {
        match state {
            CardState::NeedsInput | CardState::ReadyForReview | CardState::Unknown => t.warning,
            CardState::Blocked => t.error,
            CardState::Working => t.success,
            CardState::Waiting => t.term_blue,
            CardState::Done | CardState::Stopped => t.text_muted,
        }
    }

    /// A live session as its row in the Agents list shows it: identity,
    /// state and last report, read from the workspace and the terminals.
    ///
    /// Shared with the Projects list, so an agent under a worktree carries
    /// the same badge and state as it does here.
    pub(super) fn live_session_row(
        &self,
        p: &okena_workspace::state::ProjectData,
        role: AgentRole,
        workspace: &okena_workspace::state::Workspace,
        focused_id: Option<&str>,
    ) -> SessionRow {
        let (info, subtitle) = self.session_identity(p, role, workspace);
        // Whether its agent runs, live from the registry like the project
        // rows; what each agent is doing, from the daemon. The card is the
        // session's own agent's; agents opened in its other panes are lines
        // of their own.
        let (running, activity, panes) = {
            let registry = self.terminals.lock();
            let split = p.pane_split(|tid| {
                registry.contains_key(tid) && workspace.agent_activity(&p.id, tid).is_some()
            });
            let has_agent_pane = p
                .layout
                .as_ref()
                .is_some_and(|l| l.agent_terminal_path().is_some());
            let running = match &split.lead {
                Some(lead) => registry.contains_key(lead),
                // A session with an agent pane runs only while that does;
                // one without counts any live pane, as it always did.
                None if has_agent_pane => false,
                None => info.terminal_ids.iter().any(|tid| registry.contains_key(tid)),
            };
            let activity = split
                .lead
                .as_deref()
                .and_then(|lead| workspace.agent_activity(&p.id, lead));
            let panes: Vec<PaneRow> = split
                .others
                .iter()
                .map(|tid| {
                    let title = registry.get(tid).and_then(|t| t.title());
                    let report = p.agent.as_ref().and_then(|a| a.panes.get(tid));
                    PaneRow {
                        project_id: p.id.clone(),
                        terminal_id: tid.clone(),
                        name: p.terminal_display_name(tid, title),
                        card: card_state(true, workspace.agent_activity(&p.id, tid)),
                        status: report
                            .and_then(|r| r.status.clone())
                            .filter(|s| !s.trim().is_empty()),
                    }
                })
                .collect();
            (running, activity, panes)
        };
        let status = p
            .agent
            .as_ref()
            .and_then(|a| a.status.clone())
            .filter(|s| !s.trim().is_empty());
        SessionRow {
            info,
            role,
            depth: 0,
            pinned: false,
            focused: focused_id == Some(p.id.as_str()),
            card: card_state(running, activity),
            status,
            tokens: p.agent_usage.as_ref().and_then(|usage| usage.tokens_short()),
            tickets: p
                .linked_tasks()
                .map(|t| (t.display_key.clone(), t.title.clone()))
                .collect(),
            repos: Vec::new(),
            orchestrator: matches!(
                p.purpose(),
                Some(okena_core::harness::AgentPurpose::Orchestrator)
            ),
            last_active: None,
            spec: p
                .agent
                .as_ref()
                .and_then(|a| a.spec.as_ref())
                .and_then(|l| l.change.clone())
                .filter(|c| subtitle.as_deref() != Some(c.as_str())),
            subtitle,
            panes,
        }
    }

    /// A closed session as the history shows it: its identity as it was
    /// while live, and when it was closed.
    pub(super) fn closed_session_row(
        &self,
        p: &okena_workspace::state::ProjectData,
        role: AgentRole,
        workspace: &okena_workspace::state::Workspace,
        focused_id: Option<&str>,
        now: u64,
    ) -> ClosedRow {
        let (info, subtitle) = self.session_identity(p, role, workspace);
        let when = p
            .closed_at
            .map(|at| format!("closed {}", okena_ui::ago::format_ago(at, now)))
            .unwrap_or_default();
        ClosedRow {
            info,
            role,
            subtitle,
            when,
            focused: focused_id == Some(p.id.as_str()),
        }
    }

    /// Which machine runs the agent: a laptop for this one, a server and the
    /// connection's name for a remote one. Nothing while there is no remote
    /// connection, when every agent is this machine's anyway.
    fn render_agent_machine(&self, id: &str, cx: &mut Context<Self>) -> Option<AnyElement> {
        let local_id = okena_transport::client::LOCAL_DAEMON_CONNECTION_ID;
        let connections = self.remote_connection_snapshots(cx);
        if !connections.iter().any(|c| c.config.id != local_id) {
            return None;
        }
        let connection = self
            .workspace
            .read(cx)
            .project(id)
            .and_then(|p| p.connection_id.clone())
            .filter(|c| c != local_id);
        let t = theme(cx);
        let (icon, label, color, tip) = match connection {
            None => (
                "icons/laptop.svg",
                None,
                t.text_muted,
                "Runs on this machine".to_string(),
            ),
            Some(conn) => {
                let name = connections
                    .iter()
                    .find(|c| c.config.id == conn)
                    .map(|c| c.config.name.clone())
                    .unwrap_or(conn);
                (
                    "icons/server.svg",
                    Some(name.clone()),
                    t.term_cyan,
                    format!("Runs on {name}"),
                )
            }
        };
        Some(
            h_flex()
                .id(SharedString::from(format!("agent-machine-{id}")))
                .flex_shrink_0()
                .max_w(px(110.0))
                .items_center()
                .gap(px(3.0))
                .text_color(rgb(color))
                .child(svg().path(icon).flex_shrink_0().size(px(12.0)).text_color(rgb(color)))
                .children(label.map(|name| {
                    div()
                        .min_w_0()
                        .truncate()
                        .text_size(ui_text_ms(cx))
                        .child(name)
                }))
                .tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                })
                .into_any_element(),
        )
    }

    /// One agent as a card: kind, name and state, then what it last said.
    ///
    /// The agent's own status line is the body because it is the most useful
    /// thing to read about an agent at a glance — more than the task key,
    /// which the name usually already is. An agent that wants you gets an
    /// accent edge and a filled pill, so a list of ten reads as "these two".
    /// The card's badge: its ticket's key when it works on one, its kind
    /// otherwise. More tickets add a "+N" whose tooltip lists them all; the
    /// key alone shows the ticket's title on hover.
    fn render_agent_badge(
        &self,
        row: &SessionRow,
        kind_color: u32,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let chip = |text: String| {
            div()
                .flex_shrink_0()
                .px(px(5.0))
                .rounded(px(3.0))
                .bg(okena_ui::theme::with_alpha(kind_color, 0.15))
                .text_size(ui_text_ms(cx))
                .text_color(rgb(kind_color))
                .child(text)
        };
        if row.orchestrator {
            return div()
                .flex_shrink_0()
                .px(px(5.0))
                .rounded(px(3.0))
                .bg(okena_ui::theme::with_alpha(t.term_magenta, 0.15))
                .text_size(ui_text_ms(cx))
                .text_color(rgb(t.term_magenta))
                .child("orchestrator")
                .into_any_element();
        }
        let Some((key, _)) = row.tickets.first() else {
            return chip(row.role.badge().to_string()).into_any_element();
        };
        let tip: SharedString = row
            .tickets
            .iter()
            .map(|(key, title)| {
                if title.trim().is_empty() {
                    key.clone()
                } else {
                    format!("{key}  {title}")
                }
            })
            .collect::<Vec<_>>()
            .join("\n")
            .into();
        let more = row.tickets.len() - 1;
        h_flex()
            .id(SharedString::from(format!("agent-tickets-{}", row.info.id)))
            .debug_selector(|| format!("agent-tickets-{}", row.info.id))
            .flex_shrink_0()
            .gap(px(3.0))
            .items_center()
            .child(chip(key.clone()))
            .when(more > 0, |d| {
                d.child(
                    div()
                        .flex_shrink_0()
                        .px(px(4.0))
                        .rounded(px(3.0))
                        .border_1()
                        .border_color(okena_ui::theme::with_alpha(kind_color, 0.4))
                        .text_size(ui_text_ms(cx))
                        .text_color(rgb(t.text_secondary))
                        .child(format!("+{more}")),
                )
            })
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
            })
            .into_any_element()
    }

    /// A sub-agent as one line under its parent: state dot, ticket key,
    /// name, state. The parent's card already says where the work is and
    /// what it is for; a sub-agent only needs to say which one and how it is
    /// doing. Same click, double-click rename and menu as a card.
    /// Whether the grid is showing the Agents overview, so the list is also
    /// where you pick which agents are in it.
    ///
    /// Only then: with one session focused, or a harness view over the grid,
    /// a tick box would be choosing for a view that is not on screen.
    pub(super) fn picks_overview(&self, cx: &App) -> bool {
        okena_workspace::harness_state::active_harness(self.window_id, cx).is_none()
            && self.overview_is_active(SidebarList::Agents, cx)
    }

    /// Show or hide `ids` in this window's grid. Goes through the same
    /// per-window hidden set as a column's own hide button.
    pub(super) fn set_overview_shown(&mut self, ids: &[String], shown: bool, cx: &mut Context<Self>) {
        let window_id = self.window_id;
        let workspace = self.workspace.clone();
        self.focus_manager.update(cx, |fm, cx| {
            workspace.update(cx, |ws, cx| {
                for id in ids {
                    if ws.is_project_hidden(window_id, id) == shown {
                        ws.toggle_project_overview_visibility(fm, window_id, id, cx);
                    }
                }
            });
        });
        cx.notify();
    }

    /// The tick box on an agent's card or line while the list picks the
    /// overview: ticked means the agent has a column there.
    fn render_overview_check(&self, row: &SessionRow, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let id = row.info.id.clone();
        let shown = row.info.show_in_overview;
        div()
            .id(SharedString::from(format!("agent-overview-check-{id}")))
            .debug_selector(|| format!("agent-overview-check-{id}"))
            .flex_shrink_0()
            .size(px(14.0))
            .rounded(px(3.0))
            .border_1()
            .flex()
            .items_center()
            .justify_center()
            .cursor_pointer()
            .when(shown, |d| {
                d.border_color(rgb(t.button_primary_bg))
                    .bg(rgb(t.button_primary_bg))
                    .child(
                        svg()
                            .path("icons/check.svg")
                            .size(px(10.0))
                            .text_color(rgb(t.button_primary_fg)),
                    )
            })
            .when(!shown, |d| {
                d.border_color(rgb(t.text_muted))
                    .hover(|s| s.border_color(rgb(t.text_primary)))
            })
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(if shown {
                    "Shown in the Agents overview. Click to hide it there."
                } else {
                    "Hidden from the Agents overview. Click to show it there."
                })
                .build(window, cx)
            })
            // The card under it starts a drag or a rename on the same press.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .on_click(cx.listener(move |this, _, _window, cx| {
                this.set_overview_shown(std::slice::from_ref(&id), !shown, cx);
                cx.stop_propagation();
            }))
            .into_any_element()
    }

    /// The row above the list while it picks the overview: how many agents
    /// are in it, and all or none of them at once.
    fn render_overview_picker(
        &self,
        agents: Vec<(String, bool)>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let shown = agents.iter().filter(|(_, shown)| *shown).count();
        let total = agents.len();
        let ids: Vec<String> = agents.into_iter().map(|(id, _)| id).collect();
        let button = |id: &'static str, label: &'static str, enabled: bool| {
            div()
                .id(id)
                .debug_selector(|| id.to_string())
                .flex_shrink_0()
                .px(px(6.0))
                .py(px(1.0))
                .rounded(px(3.0))
                .text_size(ui_text_ms(cx))
                .text_color(rgb(if enabled { t.text_secondary } else { t.text_muted }))
                .when(!enabled, |d| d.opacity(0.5))
                .when(enabled, |d| {
                    d.cursor_pointer()
                        .hover(|s| s.bg(rgb(t.bg_hover)).text_color(rgb(t.text_primary)))
                })
                .child(label)
        };
        h_flex()
            .w_full()
            .min_w_0()
            .px(px(4.0))
            .pb(px(6.0))
            .gap(px(4.0))
            .items_center()
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(format!("In overview: {shown} of {total}")),
            )
            .child(
                button("agent-overview-all", "All", shown < total).when(shown < total, |d| {
                    let ids = ids.clone();
                    d.on_click(cx.listener(move |this, _, _window, cx| {
                        this.set_overview_shown(&ids, true, cx);
                    }))
                }),
            )
            .child(
                button("agent-overview-none", "None", shown > 0).when(shown > 0, |d| {
                    let ids = ids.clone();
                    d.on_click(cx.listener(move |this, _, _window, cx| {
                        this.set_overview_shown(&ids, false, cx);
                    }))
                }),
            )
            .into_any_element()
    }

    fn render_agent_line(
        &self,
        row: &SessionRow,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let id = row.info.id.clone();
        let renaming = is_renaming(&self.project_rename, &id);
        let name = row.info.name.clone();
        let state_color = Self::card_color(row.card, &t);
        let attention = row.card.wants_attention();
        let focused = row.focused;
        let key = row.tickets.first().map(|(key, _)| key.clone());
        let title = match row.tickets.first() {
            Some((key, title)) if &row.info.name == key && !title.trim().is_empty() => {
                title.clone()
            }
            _ => row.info.name.clone(),
        };
        // What it last said, on hover: the line has no room for it.
        let tip: Option<SharedString> = row
            .status
            .clone()
            .filter(|s| !s.trim().is_empty())
            .map(|s| format!("{title}\n{s}").into());
        let hover_fill = okena_ui::theme::with_alpha(t.bg_hover, 1.0);
        let picking = self.picks_overview(cx);
        // The same three tiers as a card, on a line: the dot's strength, and
        // an idle line dimmed until pointed at.
        let emphasis = CardEmphasis::of_state(row.card);
        let dim = (!focused && emphasis.opacity < 1.0).then_some(emphasis.opacity);

        h_flex()
            .id(SharedString::from(format!("agent-session-{id}")))
            .debug_selector(|| format!("agent-card-{}", row.info.id))
            .cursor_pointer()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(6.0))
            .px(px(6.0))
            .py(px(3.0))
            .rounded(px(5.0))
            .when(focused, |d| {
                d.bg(okena_ui::theme::with_alpha(t.button_primary_bg, 0.08))
            })
            .when_some(dim, |d, dim| d.opacity(dim))
            .when(!focused, |d| d.hover(move |s| s.bg(hover_fill).opacity(1.0)))
            .when(picking, |d| {
                d.when(!row.info.show_in_overview, |d| d.opacity(0.6))
                    .child(self.render_overview_check(row, cx))
            })
            .child(
                div()
                    .flex_shrink_0()
                    .size(px(6.0))
                    .rounded_full()
                    .bg(okena_ui::theme::with_alpha(state_color, emphasis.bar_alpha)),
            )
            .children(key.map(|key| {
                div()
                    .flex_shrink_0()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(key)
            }))
            .child(if renaming {
                sidebar_rename_input(
                    ElementId::Name(format!("agent-rename-{id}").into()),
                    &self.project_rename,
                    &t,
                    cx,
                )
                .map(IntoElement::into_any_element)
                .unwrap_or_else(|| div().flex_1().into_any_element())
            } else {
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(okena_ui::tokens::ui_text(12.0, cx))
                    .text_color(rgb(if focused || attention {
                        t.text_primary
                    } else {
                        t.text_secondary
                    }))
                    .child(title)
                    .into_any_element()
            })
            .child(
                div()
                    .flex_shrink_0()
                    .px(px(4.0))
                    .rounded(px(3.0))
                    .when(attention, |d| {
                        d.bg(okena_ui::theme::with_alpha(state_color, 0.2))
                    })
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(if attention { state_color } else { t.text_muted }))
                    .child(row.card.label()),
            )
            .when_some(tip, |d, tip| {
                d.tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                })
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener({
                    let id = id.clone();
                    move |this, event: &MouseDownEvent, _window, cx| {
                        this.agent_menu = Some((id.clone(), event.position));
                        cx.stop_propagation();
                        cx.notify();
                    }
                }),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.check_project_double_click(&id) {
                    this.start_project_rename(id.clone(), name.clone(), window, cx);
                } else {
                    this.focus_project_from_sidebar(id.clone(), true, cx);
                }
            }))
            .into_any_element()
    }

    /// A pane agent as a line under its session's card: the same state dot
    /// and tiers as a sub-agent's line, the pane's name, and its state. A
    /// click focuses its pane.
    fn render_pane_agent_line(&self, pane: &PaneRow, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let state_color = Self::card_color(pane.card, &t);
        let attention = pane.card.wants_attention();
        let emphasis = CardEmphasis::of_state(pane.card);
        let dim = (emphasis.opacity < 1.0).then_some(emphasis.opacity);
        let hover_fill = okena_ui::theme::with_alpha(t.bg_hover, 1.0);
        let tip: SharedString = match &pane.status {
            Some(status) => format!("{} — in a pane of this session\n{status}", pane.name),
            None => format!("{} — in a pane of this session", pane.name),
        }
        .into();
        let project_id = pane.project_id.clone();
        let terminal_id = pane.terminal_id.clone();
        h_flex()
            .id(SharedString::from(format!(
                "agent-pane-{}-{}",
                pane.project_id, pane.terminal_id
            )))
            .debug_selector({
                let id = pane.terminal_id.clone();
                move || format!("agent-pane-{id}")
            })
            .cursor_pointer()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(6.0))
            .px(px(6.0))
            .py(px(3.0))
            .rounded(px(5.0))
            .when_some(dim, |d, dim| d.opacity(dim))
            .hover(move |s| s.bg(hover_fill).opacity(1.0))
            .child(
                div()
                    .flex_shrink_0()
                    .size(px(6.0))
                    .rounded_full()
                    .bg(okena_ui::theme::with_alpha(state_color, emphasis.bar_alpha)),
            )
            .child(
                svg()
                    .path("icons/terminal.svg")
                    .flex_shrink_0()
                    .size(px(10.0))
                    .text_color(rgb(t.text_muted)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(okena_ui::tokens::ui_text(12.0, cx))
                    .text_color(rgb(if attention {
                        t.text_primary
                    } else {
                        t.text_secondary
                    }))
                    .child(pane.name.clone()),
            )
            .child(
                div()
                    .flex_shrink_0()
                    .px(px(4.0))
                    .rounded(px(3.0))
                    .when(attention, |d| {
                        d.bg(okena_ui::theme::with_alpha(state_color, 0.2))
                    })
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(if attention { state_color } else { t.text_muted }))
                    .child(pane.card.label()),
            )
            .tooltip(move |window, cx| {
                gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
            })
            .on_click(cx.listener(move |this, _, _window, cx| {
                this.cursor_index = None;
                let workspace = this.workspace.clone();
                let window_id = this.window_id;
                let (project_id, terminal_id) = (project_id.clone(), terminal_id.clone());
                this.focus_manager.update(cx, |fm, cx| {
                    workspace.update(cx, |ws, cx| {
                        ws.focus_terminal_by_id(fm, window_id, &project_id, &terminal_id, cx);
                    });
                    cx.notify();
                });
            }))
            .into_any_element()
    }

    pub(super) fn render_agent_card(
        &self,
        row: &SessionRow,
        nested: bool,
        group_repo: Option<&str>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let id = row.info.id.clone();
        let renaming = is_renaming(&self.project_rename, &id);
        let name = row.info.name.clone();
        let role = row.role;
        let kind_color = role_color(role, &t);
        let state_color = Self::card_color(row.card, &t);
        let attention = row.card.wants_attention();
        let focused = row.focused;
        let ticket = row.tickets.first();
        // A ticket session is usually named after its ticket, which the badge
        // now shows; the ticket's title says more than its key twice.
        let title = match ticket {
            Some((key, title)) if &row.info.name == key && !title.trim().is_empty() => {
                title.clone()
            }
            _ => row.info.name.clone(),
        };
        // The subtitle of a ticket session is the ticket's key, already the badge.
        let subtitle = row
            .subtitle
            .clone()
            .filter(|s| !row.tickets.iter().any(|(key, _)| key == s));
        let body = row.status.clone().or(subtitle);
        // The project, where the heading above it does not already say it:
        // a pinned card, or one working in more repos than its heading's.
        let project = (row.repos.len() > 1
            || row.repos.first().map(|(id, _)| id.as_str()) != group_repo)
            .then(|| {
                row.repos
                    .iter()
                    .map(|(_, name)| name.as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
            })
            .filter(|names| !names.is_empty());
        // What its terminals hold, split and tab shells included; nothing
        // while no process runs in it.
        let memory = okena_workspace::process_memory::project_memory(&row.info.id, cx)
            .map(okena_workspace::process_memory::format_memory);
        let machine = self.render_agent_machine(&id, cx);
        // Flat and neutral, so a list of ten is calm. The thin bar on the left
        // edge carries the agent's status colour (working, waiting, needs input,
        // blocked, stopped) so state is readable at a glance without arbitrary
        // per-card rainbow hues. The selected card stands out by a primary
        // border over a faint primary wash, and stays exactly that under the
        // pointer: hovering what is already selected should not look like a
        // second, different state.
        //
        // How strongly the card is drawn follows its tier (needs you, working,
        // idle): an agent that wants you carries a strong bar, a wash and a
        // status edge; a working one a clear bar and a light wash; an idle
        // one is dimmed until pointed at. See `CardEmphasis`.
        let emphasis = CardEmphasis::of_state(row.card);
        let status_bar = okena_ui::theme::with_alpha(state_color, emphasis.bar_alpha);
        // A pinned card is one you chose to keep in view, so it stands a step
        // above the rest: a primary-tinted edge and wash, short of the
        // selected card's.
        let pinned = row.pinned && !nested;
        let border = if focused {
            okena_ui::theme::with_alpha(t.button_primary_bg, 0.7)
        } else if let Some(edge) = emphasis.edge_alpha {
            okena_ui::theme::with_alpha(state_color, edge)
        } else if pinned {
            okena_ui::theme::with_alpha(t.button_primary_bg, 0.35)
        } else {
            okena_ui::theme::with_alpha(t.border, if nested { 0.5 } else { 0.7 })
        };
        let fill = if focused {
            okena_ui::theme::with_alpha(t.button_primary_bg, 0.06)
        } else if emphasis.tint_alpha > 0.0 {
            okena_ui::theme::with_alpha(state_color, emphasis.tint_alpha)
        } else if pinned {
            okena_ui::theme::with_alpha(t.button_primary_bg, 0.035)
        } else {
            okena_ui::theme::with_alpha(t.bg_secondary, 1.0)
        };
        // The selected card is never dimmed: it is the one you are on.
        let dim = (!focused && emphasis.opacity < 1.0).then_some(emphasis.opacity);
        let last_active = row.last_active.clone();
        // Unselected cards answer the pointer with the list's usual hover
        // fill and a firmer edge; the selected one does not change.
        let hover_fill = okena_ui::theme::with_alpha(t.bg_hover, 1.0);
        let hover_border = okena_ui::theme::with_alpha(t.border_active, 0.8);
        let picking = self.picks_overview(cx);

        v_flex()
            .id(SharedString::from(format!("agent-session-{id}")))
            .relative()
            .cursor_pointer()
            .w_full()
            .min_w_0()
            .gap(px(3.0))
            .pl(px(11.0))
            .pr(px(8.0))
            .py(px(6.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(border)
            .bg(fill)
            // Left out of the overview, it steps back in the list that picks it.
            .when(picking && !row.info.show_in_overview, |d| d.opacity(0.6))
            // An idle agent steps back; pointing at it brings it forward.
            .when_some(dim, |d, dim| d.opacity(dim))
            .when(!focused, |d| {
                d.hover(move |s| s.bg(hover_fill).border_color(hover_border).opacity(1.0))
            })
            .child(
                div()
                    .absolute()
                    .left(px(3.0))
                    .top(px(7.0))
                    .bottom(px(7.0))
                    .w(px(3.0))
                    .rounded(px(2.0))
                    .bg(status_bar),
            )
            // Line 1: title gets the full row so sessions stay readable even in
            // a narrow sidebar.
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.0))
                    .when(picking, |d| d.child(self.render_overview_check(row, cx)))
                    .child(if renaming {
                        // Renamed in place, like a project row: a session's
                        // name is the user's, and the list is where it is read.
                        sidebar_rename_input(
                            ElementId::Name(format!("agent-rename-{id}").into()),
                            &self.project_rename,
                            &t,
                            cx,
                        )
                        .map(IntoElement::into_any_element)
                        .unwrap_or_else(|| div().flex_1().into_any_element())
                    } else {
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(okena_ui::tokens::ui_text(13.0, cx))
                            .when(emphasis.bold_title, |d| d.font_weight(FontWeight::SEMIBOLD))
                            .text_color(rgb(t.text_primary))
                            .child(title)
                            .into_any_element()
                    })
                    // The pin is the group's, so only its top-level card
                    // says so.
                    .when(pinned, |d| {
                        d.child(
                            svg()
                                .path("icons/bookmark.svg")
                                .flex_shrink_0()
                                .size(px(11.0))
                                .text_color(rgb(t.button_primary_bg)),
                        )
                    }),
            )
            // Line 2: ticket/role badge, state label, and quiet memory/token
            // stats tucked beneath the title.
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.0))
                    .child(self.render_agent_badge(row, kind_color, cx))
                    .children(row.spec.as_ref().map(|change| {
                        let t = theme(cx);
                        div()
                            .flex_shrink_0()
                            .max_w(px(120.0))
                            .truncate()
                            .px(px(5.0))
                            .rounded(px(3.0))
                            .bg(okena_ui::theme::with_alpha(t.term_cyan, 0.15))
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.term_cyan))
                            .child(format!("spec {change}"))
                    }))
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(5.0))
                            .rounded(px(3.0))
                            .when(attention, |d| {
                                d.bg(okena_ui::theme::with_alpha(state_color, 0.2))
                            })
                            .text_size(ui_text_ms(cx))
                            // Secondary to the bar and the card's emphasis:
                            // coloured only when it is asking for you.
                            .text_color(rgb(if attention { state_color } else { t.text_muted }))
                            .child(row.card.label()),
                    )
                    .child(div().flex_1())
                    .children(last_active.map(|ago| {
                        div()
                            .flex_shrink_0()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child(ago)
                    }))
                    .children(memory.map(|memory| {
                        div()
                            .flex_shrink_0()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child(memory)
                    }))
                    // Beside the memory, in the same quiet type: tokens only,
                    // the cost is the Info tab's.
                    .children(row.tokens.clone().map(|tokens| {
                        div()
                            .flex_shrink_0()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child(tokens)
                    })),
            )
            .children(body.map(|text| {
                // Two lines: enough to say what it is doing, short enough that
                // a long report does not turn the list into a transcript.
                div()
                    .w_full()
                    .min_w_0()
                    .line_clamp(2)
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_secondary))
                    .child(text)
                    .into_any_element()
            }))
            // Where it runs, at the foot: the machine, and the project when
            // the heading above does not already say it. Off the title line,
            // which is for what the agent is and how it is doing.
            .when(project.is_some() || machine.is_some(), |d| {
                d.child(
                    h_flex()
                        .w_full()
                        .min_w_0()
                        .gap(px(8.0))
                        .items_center()
                        .children(machine)
                        .children(project.map(|names| {
                            h_flex()
                                .min_w_0()
                                .gap(px(4.0))
                                .items_center()
                                .child(
                                    svg()
                                        .path("icons/folder.svg")
                                        .flex_shrink_0()
                                        .size(px(10.0))
                                        .text_color(rgb(t.text_muted)),
                                )
                                .child(
                                    div()
                                        .min_w_0()
                                        .truncate()
                                        .text_size(ui_text_ms(cx))
                                        .text_color(rgb(t.text_muted))
                                        .child(names),
                                )
                        })),
                )
            })
            .debug_selector(|| format!("agent-card-{}", row.info.id))
            // Picked up to be placed among the pinned agents, or back out of
            // them. A sub-agent is not: it goes where its parent goes.
            .when(!nested, |d| {
                d.on_drag(
                    AgentDrag {
                        project_id: row.info.id.clone(),
                        name: row.info.name.clone(),
                        pinned: row.pinned,
                    },
                    |drag, _position, _window, cx| {
                        cx.new(|_| AgentDragView {
                            name: drag.name.clone(),
                        })
                    },
                )
            })
            .on_mouse_down(
                MouseButton::Right,
                cx.listener({
                    let id = id.clone();
                    move |this, event: &MouseDownEvent, _window, cx| {
                        this.agent_menu = Some((id.clone(), event.position));
                        cx.stop_propagation();
                        cx.notify();
                    }
                }),
            )
            .on_click(cx.listener(move |this, _, window, cx| {
                // Second click on the card the user is already on: rename it,
                // the same gesture a project row takes.
                if this.check_project_double_click(&id) {
                    this.start_project_rename(id.clone(), name.clone(), window, cx);
                } else {
                    this.focus_project_from_sidebar(id.clone(), true, cx);
                }
            }))
            .into_any_element()
    }

    /// An agent and its group's other members as lines under it: the agents
    /// opened in other panes of its window, then the sessions listed under
    /// it (started beside it or by it, on its task's sub-tasks, on the same
    /// task or the same OpenSpec change).
    ///
    /// The card is the top session's; every member is one line, so a group
    /// reads as one piece of work without a card per agent. The fold row
    /// counts the members and those that want you. Folding hides only the
    /// quiet members (`agent_groups::shown_members`): an agent that needs
    /// you or is working stays in view, as the Active view's emphasis asks.
    ///
    /// `rows` is in `agent_tree` order, so a node's descendants follow it with
    /// a greater depth; this consumes them and returns how many rows it used.
    pub(super) fn render_agent_group(
        &self,
        rows: &[SessionRow],
        group_repo: Option<&str>,
        cx: &mut Context<Self>,
    ) -> (AnyElement, usize) {
        let root = &rows[0];
        let mut used = 1;
        // Each member under the card, with the strongest tier in it: its own
        // and its pane agents', and its sub-agents' for a nested group.
        let mut children: Vec<(AnyElement, AgentTier)> = Vec::new();
        for pane in &root.panes {
            children.push((self.render_pane_agent_line(pane, cx), AgentTier::of(pane.card)));
        }
        while used < rows.len() && rows[used].depth > root.depth {
            let (child, consumed) = self.render_agent_group(&rows[used..], group_repo, cx);
            let tier = rows[used..used + consumed.max(1)]
                .iter()
                .map(SessionRow::tier)
                .min()
                .unwrap_or(AgentTier::Idle);
            children.push((child, tier));
            used += consumed.max(1);
        }
        let nested = root.depth > 0;
        let card = if nested {
            self.render_agent_line(root, cx)
        } else {
            self.render_agent_card(root, false, group_repo, cx)
        };
        if children.is_empty() {
            return (card, used);
        }

        let t = theme(cx);
        let tiers: Vec<AgentTier> = children.iter().map(|(_, tier)| *tier).collect();
        let attention = tiers.contains(&AgentTier::NeedsYou);
        let folded = self
            .sidebar_tree(cx)
            .is_some_and(|tree| tree.collapsed_agent_groups.contains(&root.info.id));
        // Folding tidies away the quiet members only: one that needs you or
        // works stays in view under its group.
        let (shown, hidden) = agent_groups::shown_members(&tiers, folded);
        let summary = agent_groups::fold_summary(&tiers, hidden);
        let fold_id = root.info.id.clone();
        // No frame: the members hang off a thin guide under the card, one
        // line each, so a group of five reads as one card and a short list
        // rather than six cards.
        let guide = if attention {
            okena_ui::theme::with_alpha(t.warning, 0.6)
        } else {
            okena_ui::theme::with_alpha(t.border, 0.9)
        };
        let members: Vec<AnyElement> = children
            .into_iter()
            .zip(shown)
            .filter_map(|((child, _), shown)| shown.then_some(child))
            .collect();
        let group = v_flex()
            .w_full()
            .min_w_0()
            .gap(px(1.0))
            .child(card)
            .child(
                v_flex()
                    .w_full()
                    .min_w_0()
                    .ml(px(if nested { 6.0 } else { 9.0 }))
                    .pl(px(4.0))
                    .border_l_1()
                    .border_color(guide)
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("agent-group-fold-{fold_id}")))
                            .debug_selector(|| format!("agent-fold-{fold_id}"))
                            .px(px(4.0))
                            .py(px(1.0))
                            .gap(px(3.0))
                            .items_center()
                            .cursor_pointer()
                            .rounded(px(3.0))
                            .hover(|s| s.bg(rgb(t.bg_hover)))
                            .child(
                                svg()
                                    .path(if folded {
                                        "icons/chevron-right.svg"
                                    } else {
                                        "icons/chevron-down.svg"
                                    })
                                    .flex_shrink_0()
                                    .size(px(9.0))
                                    .text_color(rgb(t.text_muted)),
                            )
                            .child(
                                div()
                                    .text_size(ui_text_ms(cx))
                                    .text_color(rgb(if attention {
                                        t.warning
                                    } else {
                                        t.text_muted
                                    }))
                                    .child(summary),
                            )
                            .on_click(cx.listener({
                                let fold_id = fold_id.clone();
                                move |this, _, _window, cx| {
                                    this.toggle_agent_group(&fold_id, cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                }
                            })),
                    )
                    .children(members),
            );
        (group.into_any_element(), used)
    }

    /// The live agent sessions of the space showing, in the order both lists
    /// draw them: pinned groups first, then the header's sort.
    pub(super) fn live_agent_order(
        &self,
        workspace: &okena_workspace::state::Workspace,
    ) -> Vec<OrderedAgent> {
        let live: Vec<&okena_workspace::state::ProjectData> = workspace
            .projects_in_active_space()
            // Closed sessions are the history's, behind the header's button.
            .filter(|p| p.agent_role().is_some() && !p.is_closed())
            .collect();
        let sort_mode = workspace
            .data()
            .window(self.window_id)
            .map(|w| w.agent_sort_mode)
            .unwrap_or_default();
        agent_order::order_live(&live, &workspace.data().project_order, sort_mode)
    }

    /// The agent to move to from `current` by `delta` steps through `order`,
    /// wrapping at the ends. With nothing current, a step forward starts at
    /// the top and a step back at the bottom.
    pub(super) fn step_through(order: &[String], current: Option<&str>, delta: isize) -> Option<String> {
        if order.is_empty() {
            return None;
        }
        let len = order.len() as isize;
        let at = current.and_then(|id| order.iter().position(|o| o == id));
        let next = match at {
            Some(at) => (at as isize + delta).rem_euclid(len),
            None if delta >= 0 => 0,
            None => len - 1,
        };
        Some(order[next as usize].clone())
    }

    /// The live agents in list order; with `waiting_only`, just the ones
    /// whose card wants you.
    pub(super) fn agent_step_order(&self, waiting_only: bool, cx: &App) -> Vec<String> {
        let workspace = self.workspace.read(cx);
        // The Active view steps in the order it shows.
        let order: Vec<String> = if self.agent_list_view(cx).is_active()
            && !self.active_agents_order.is_empty()
        {
            self.active_agents_step_order(cx)
        } else {
            self.live_agent_order(workspace)
                .into_iter()
                .map(|placed| placed.id)
                .collect()
        };
        order
            .into_iter()
            .filter(|id| {
                !waiting_only
                    || workspace
                        .project(id)
                        .and_then(|p| Some((p, p.agent_role()?)))
                        .is_some_and(|(p, role)| {
                            // Its own agent, or one in its panes: the stop
                            // is the session, whose window holds both.
                            self.live_session_row(p, role, workspace, None)
                                .wants_attention()
                        })
            })
            .collect()
    }

    /// Go to the next (`delta` 1) or previous (-1) agent session in the
    /// order the Agents list draws them, from the project on screen. With
    /// `waiting_only`, only agents waiting on you are stops. Returns whether
    /// there was one to go to.
    pub fn step_agent(&mut self, delta: isize, waiting_only: bool, cx: &mut Context<Self>) -> bool {
        let order = self.agent_step_order(waiting_only, cx);
        let current = {
            let fm = self.focus_manager.read(cx);
            fm.focused_project_id()
                .cloned()
                .or_else(|| fm.focused_terminal_state().map(|state| state.project_id))
        };
        let Some(next) = Self::step_through(&order, current.as_deref(), delta) else {
            return false;
        };
        self.focus_project_from_sidebar(next, true, cx);
        true
    }

    /// Fold or unfold the sub-agents under the agent `id`. Kept in the
    /// window's sidebar tree, so a fold outlasts a restart like the rest of it.
    pub(super) fn toggle_agent_group(&mut self, id: &str, cx: &mut Context<Self>) {
        self.workspace.update(cx, |ws, cx| {
            ws.update_sidebar_tree(
                self.window_id,
                |tree| {
                    if !tree.collapsed_agent_groups.remove(id) {
                        tree.collapsed_agent_groups.insert(id.to_owned());
                    }
                },
                cx,
            );
        });
    }

    /// Place the agent `dragged` at `drop`: pin it there, move it within the
    /// pinned agents, or unpin it. Used by a drop and by the menu's pin item,
    /// which is a drop at the end of the pinned tier.
    ///
    /// Daemon-owned: the move and the pin are dispatched and mirror back, the
    /// move first so the agent is already in its place when it becomes pinned.
    pub(super) fn drop_agent(&mut self, dragged: &str, drop: AgentDrop, cx: &mut Context<Self>) {
        let plan = {
            let workspace = self.workspace.read(cx);
            let roots: Vec<(String, bool)> = self
                .live_agent_order(workspace)
                .into_iter()
                .filter(|agent| agent.depth == 0)
                .map(|agent| (agent.id, agent.pinned))
                .collect();
            let order = order_of_owner(&workspace.data().project_order, dragged);
            agent_order::plan_drop(dragged, &drop, &roots, &order)
        };
        let Some(plan) = plan else { return };
        if let Some(new_index) = plan.move_to {
            self.dispatch_action_for_project(
                dragged,
                ActionRequest::MoveProject {
                    project_id: dragged.to_string(),
                    new_index,
                },
                cx,
            );
        }
        if plan.toggle_pinned {
            self.dispatch_action_for_project(
                dragged,
                ActionRequest::ToggleProjectPinned {
                    project_id: dragged.to_string(),
                },
                cx,
            );
        }
    }

    /// A strip of the Agents list an agent can be dropped on to pin it: above
    /// the first pinned agent, or below the last.
    fn render_pin_zone(
        &self,
        id: impl Into<SharedString>,
        drop: AgentDrop,
        invite: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let active = t.border_active;
        let id: SharedString = id.into();
        let selector = id.to_string();
        div()
            .id(id)
            .debug_selector(move || selector.clone())
            .w_full()
            .h(px(6.0))
            // With nothing pinned yet there is no tier to aim at, so while an
            // agent is being carried the strip opens up and says what it is.
            .when(invite, |d| {
                d.h(px(26.0))
                    .mb(px(6.0))
                    .flex()
                    .items_center()
                    .justify_center()
                    .rounded(px(7.0))
                    .border_1()
                    .border_dashed()
                    .border_color(okena_ui::theme::with_alpha(t.border, 0.9))
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child("Drop here to pin")
            })
            .drag_over::<AgentDrag>(move |style, _, _, _| {
                style
                    .border_color(rgb(active))
                    .bg(okena_ui::theme::with_alpha(active, 0.25))
            })
            .on_drop(cx.listener(move |this, drag: &AgentDrag, _window, cx| {
                this.drop_agent(&drag.project_id, drop.clone(), cx);
            }))
            .into_any_element()
    }

    /// The agent sessions in this workspace: the pinned ones as arranged,
    /// then the rest ordered by the header's sort.
    pub(super) fn render_agents_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let workspace = self.workspace.read(cx);

        let focused_id = self.focus_manager.read(cx).focused_project_id().cloned();

        let by_id: HashMap<&str, &okena_workspace::state::ProjectData> = workspace
            .projects_in_active_space()
            .map(|p| (p.id.as_str(), p))
            .collect();
        let projects = &workspace.data().projects;
        let sessions: Vec<SessionRow> = self
            .live_agent_order(workspace)
            .into_iter()
            .filter_map(|placed| {
                let p = by_id.get(placed.id.as_str())?;
                let mut row =
                    self.live_session_row(p, p.agent_role()?, workspace, focused_id.as_deref());
                row.depth = placed.depth;
                row.pinned = placed.pinned;
                row.repos = okena_workspace::state::agent_links::session_repos(p, projects)
                    .into_iter()
                    .filter_map(|id| {
                        let name = workspace.project(&id)?.name.clone();
                        Some((id, name))
                    })
                    .collect();
                Some(row)
            })
            .collect();

        // While the grid is the Agents overview, the list picks what is in it.
        let overview_picks: Option<Vec<(String, bool)>> = self.picks_overview(cx).then(|| {
            sessions
                .iter()
                .map(|row| (row.info.id.clone(), row.info.show_in_overview))
                .collect()
        });

        // Every machine's orchestrator on top: its session when it runs, a
        // card that starts it when it does not.
        let local = okena_transport::client::LOCAL_DAEMON_CONNECTION_ID;
        let snapshots = self.remote_connection_snapshots(cx);
        let local_orchestrator_enabled = snapshots
            .iter()
            .find(|c| c.config.id == local)
            .map(|c| c.orchestrator_enabled)
            .unwrap_or(true);
        let mut machines: Vec<(String, Option<String>)> = if local_orchestrator_enabled {
            vec![(local.to_string(), None)]
        } else {
            Vec::new()
        };
        machines.extend(
            snapshots
                .into_iter()
                .filter(|c| {
                    c.config.id != local
                        && c.orchestrator_enabled
                        && matches!(
                            c.status,
                            okena_transport::client::ConnectionStatus::Connected
                        )
                })
                .map(|c| (c.config.id, Some(c.config.name))),
        );
        // Read now: the workspace borrow cannot outlast the cards drawn below.
        let machine_of: HashMap<String, String> = sessions
            .iter()
            .filter(|row| row.orchestrator)
            .map(|row| {
                let machine = by_id
                    .get(row.info.id.as_str())
                    .and_then(|p| p.connection_id.clone())
                    .unwrap_or_else(|| local.to_string());
                (row.info.id.clone(), machine)
            })
            .collect();

        // Each top-level agent with its sub-agents is one group, and the unit
        // that is pinned and arranged. Every group sits under the project it
        // works in, the pinned ones first under the heading.
        let mut orchestrators: Vec<(String, AnyElement)> = Vec::new();
        let mut running_orchestrators: Vec<String> = Vec::new();
        let mut buckets: Vec<ProjectBucket> = Vec::new();
        let mut first_pinned: Option<String> = None;
        let active = t.border_active;
        let mut i = 0;
        while i < sessions.len() {
            let root = &sessions[i];
            let repo = root.repos.first().cloned();
            // An orchestrator tied to no repo has no section: it goes on top
            // with the placeholders.
            if root.orchestrator && repo.is_none() {
                let (group, used) = self.render_agent_group(&sessions[i..], None, cx);
                i += used.max(1);
                let machine = machine_of.get(&root.info.id).cloned().unwrap_or_default();
                orchestrators.push((machine, group));
                continue;
            }
            let (group, used) = self.render_agent_group(
                &sessions[i..],
                repo.as_ref().map(|(id, _)| id.as_str()),
                cx,
            );
            let attention = sessions[i..i + used.max(1)]
                .iter()
                .any(SessionRow::wants_attention);
            i += used.max(1);
            let id = repo.as_ref().map(|(id, _)| id.clone());
            let at = match buckets.iter().position(|b| b.id == id) {
                Some(at) => at,
                None => {
                    buckets.push(ProjectBucket {
                        id,
                        name: repo.map_or_else(|| "No project".to_string(), |(_, name)| name),
                        lead: Vec::new(),
                        pinned: Vec::new(),
                        groups: Vec::new(),
                        agents: 0,
                        attention: false,
                    });
                    buckets.len() - 1
                }
            };
            let bucket = &mut buckets[at];
            bucket.agents += 1;
            bucket.attention |= attention;
            // Its machine's orchestrator leads the section of the repo it runs in.
            if root.orchestrator {
                bucket.lead.push(group);
                running_orchestrators.push(machine_of.get(&root.info.id).cloned().unwrap_or_default());
                continue;
            }
            if !root.pinned {
                bucket.groups.push(group);
                continue;
            }
            // Dropped on a pinned agent, another lands just above it.
            let target = root.info.id.clone();
            first_pinned.get_or_insert_with(|| target.clone());
            bucket.pinned.push(
                div()
                    .id(SharedString::from(format!("agent-pinned-{target}")))
                    .w_full()
                    .drag_over::<AgentDrag>(move |style, _, _, _| {
                        style.border_t_2().border_color(rgb(active))
                    })
                    .on_drop(cx.listener(move |this, drag: &AgentDrag, _window, cx| {
                        this.drop_agent(
                            &drag.project_id,
                            AgentDrop::BeforePinned(target.clone()),
                            cx,
                        );
                    }))
                    .child(group)
                    .into_any_element(),
            );
        }

        let mut top: Vec<AnyElement> = Vec::new();
        for (machine, name) in machines {
            match orchestrators.iter().position(|(m, _)| *m == machine) {
                Some(at) => top.push(orchestrators.remove(at).1),
                None if running_orchestrators.contains(&machine) => {}
                None => top.push(self.render_orchestrator_placeholder(machine, name, cx)),
            }
        }
        // An orchestrator of a machine no longer connected still shows.
        top.extend(orchestrators.into_iter().map(|(_, group)| group));

        let has_pinned = first_pinned.is_some();
        let head = self.render_pin_zone(
            "agent-pin-head",
            match first_pinned {
                Some(first) => AgentDrop::BeforePinned(first),
                None => AgentDrop::EndOfPinned,
            },
            !has_pinned && cx.has_active_drag(),
            cx,
        );
        // The tab header already says AGENTS, so an empty list says why it is
        // empty rather than showing nothing at all.
        let empty = sessions.iter().all(|row| row.orchestrator).then(|| {
            div()
                .px(px(4.0))
                .py(px(10.0))
                .text_size(ui_text_ms(cx))
                .text_color(rgb(t.text_muted))
                .child(
                    "No agent sessions. Start work on a task, draft a change \
                     in the Library, or use + above.",
                )
        });
        let picker = overview_picks
            .filter(|picks| !picks.is_empty())
            .map(|picks| self.render_overview_picker(picks, cx));
        v_flex()
            .w_full()
            .px(px(8.0))
            .pb(px(4.0))
            .children(picker)
            .child(v_flex().w_full().gap(px(6.0)).children(top))
            .child(head)
            .children(empty)
            .child(
                v_flex()
                    .w_full()
                    .gap(px(6.0))
                    .children(self.render_project_buckets(buckets, cx)),
            )
            .into_any_element()
    }

    /// A machine's orchestrator while it is not running: a quiet dashed card
    /// that starts it, so the one agent that steers the others is always a
    /// click away in the list where the others are.
    fn render_orchestrator_placeholder(
        &self,
        connection_id: String,
        machine: Option<String>,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let hover_border = okena_ui::theme::with_alpha(t.term_magenta, 0.6);
        let broker = self.request_broker.clone();
        let selector = format!("agent-orchestrator-start-{connection_id}");
        h_flex()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector.clone())
            .cursor_pointer()
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(8.0))
            .px(px(10.0))
            .py(px(7.0))
            .rounded(px(7.0))
            .border_1()
            .border_dashed()
            .border_color(okena_ui::theme::with_alpha(t.border, 0.9))
            .hover(move |s| s.border_color(hover_border))
            .child(
                svg()
                    .path("icons/sparkles.svg")
                    .flex_shrink_0()
                    .size(px(13.0))
                    .text_color(rgb(t.term_magenta)),
            )
            .child(
                v_flex()
                    .flex_1()
                    .min_w_0()
                    .child(
                        div()
                            .truncate()
                            .text_size(okena_ui::tokens::ui_text(13.0, cx))
                            .text_color(rgb(t.text_primary))
                            .child(match &machine {
                                Some(name) => format!("Orchestrator · {name}"),
                                None => "Orchestrator".to_string(),
                            }),
                    )
                    .child(
                        div()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child("Not running · click to start"),
                    ),
            )
            .child(
                svg()
                    .path("icons/play.svg")
                    .flex_shrink_0()
                    .size(px(12.0))
                    .text_color(rgb(t.text_muted)),
            )
            .on_click(move |_, _window, cx| {
                let connection_id = connection_id.clone();
                broker.update(cx, |b, cx| {
                    b.push_workbench_request(
                        okena_workspace::requests::WorkbenchRequest::OpenOrchestrator {
                            connection_id,
                        },
                        cx,
                    );
                });
            })
            .into_any_element()
    }

    /// The unpinned agents under a heading per project: the project's name,
    /// its machine, and how many agents work in it. Projects by name, agents
    /// tied to no repo last. A heading folds its agents away like a group's
    /// header does, kept in the same fold set under a `project:` key.
    fn render_project_buckets(
        &self,
        mut buckets: Vec<ProjectBucket>,
        cx: &mut Context<Self>,
    ) -> Vec<AnyElement> {
        buckets.sort_by(|a, b| {
            a.id.is_none()
                .cmp(&b.id.is_none())
                .then_with(|| a.name.to_lowercase().cmp(&b.name.to_lowercase()))
        });
        let t = theme(cx);
        let folds = self
            .sidebar_tree(cx)
            .map(|tree| tree.collapsed_agent_groups.clone())
            .unwrap_or_default();
        buckets
            .into_iter()
            .map(|bucket| {
                let fold_id = format!("project:{}", bucket.id.as_deref().unwrap_or(""));
                let folded = folds.contains(&fold_id);
                let machine = bucket
                    .id
                    .as_deref()
                    .and_then(|id| self.render_agent_machine(id, cx));
                let count = if bucket.agents == 1 {
                    "1 agent".to_string()
                } else {
                    format!("{} agents", bucket.agents)
                };
                v_flex()
                    .w_full()
                    .min_w_0()
                    .gap(px(6.0))
                    .child(
                        h_flex()
                            .id(SharedString::from(format!("agent-project-{fold_id}")))
                            .debug_selector(|| format!("agent-project-{fold_id}"))
                            .w_full()
                            .min_w_0()
                            .px(px(2.0))
                            .pt(px(2.0))
                            .gap(px(5.0))
                            .items_center()
                            .cursor_pointer()
                            .rounded(px(3.0))
                            .hover(|s| s.bg(rgb(t.bg_hover)))
                            .child(
                                svg()
                                    .path(if folded {
                                        "icons/chevron-right.svg"
                                    } else {
                                        "icons/chevron-down.svg"
                                    })
                                    .flex_shrink_0()
                                    .size(px(10.0))
                                    .text_color(rgb(t.text_muted)),
                            )
                            .child(
                                div()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(ui_text_ms(cx))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text_secondary))
                                    .child(bucket.name.clone()),
                            )
                            .children(machine)
                            .child(div().flex_1())
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(ui_text_ms(cx))
                                    // Folded, the heading is all that shows of
                                    // its agents, so it says when one wants you.
                                    .text_color(rgb(if folded && bucket.attention {
                                        t.warning
                                    } else {
                                        t.text_muted
                                    }))
                                    .child(count),
                            )
                            .on_click(cx.listener({
                                let fold_id = fold_id.clone();
                                move |this, _, _window, cx| {
                                    this.toggle_agent_group(&fold_id, cx);
                                    cx.stop_propagation();
                                    cx.notify();
                                }
                            })),
                    )
                    .when(!folded, |d| {
                        let key = bucket.id.clone().unwrap_or_default();
                        let has_pinned = !bucket.pinned.is_empty();
                        d.children(bucket.lead)
                            .children(bucket.pinned)
                            // Below its last pinned agent: still pinned, after
                            // every pinned one.
                            .when(has_pinned, |d| {
                                d.child(self.render_pin_zone(
                                    format!("agent-pin-tail-{key}"),
                                    AgentDrop::EndOfPinned,
                                    false,
                                    cx,
                                ))
                            })
                            // Let go anywhere among the rest, a pinned agent
                            // is unpinned and the sort places it; an unpinned
                            // one has nowhere new to go.
                            .child(
                                v_flex()
                                    .id(SharedString::from(format!("agent-unpinned-{key}")))
                                    .w_full()
                                    .gap(px(6.0))
                                    .rounded(px(8.0))
                                    .can_drop(|drag, _, _| {
                                        drag.downcast_ref::<AgentDrag>()
                                            .is_some_and(|drag| drag.pinned)
                                    })
                                    .drag_over::<AgentDrag>(move |style, _, _, _| {
                                        style.bg(okena_ui::theme::with_alpha(t.border_active, 0.12))
                                    })
                                    .on_drop(cx.listener(|this, drag: &AgentDrag, _window, cx| {
                                        this.drop_agent(&drag.project_id, AgentDrop::Unpinned, cx);
                                    }))
                                    .children(bucket.groups),
                            )
                    })
                    .into_any_element()
            })
            .collect()
    }

    /// The menu a right-click on an agent opens: pin it or unpin it, and
    /// rename it.
    pub(super) fn render_agent_menu(&mut self, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let Some((id, at)) = self.agent_menu.clone() else {
            return div().into_any_element();
        };
        let (name, placed) = {
            let workspace = self.workspace.read(cx);
            (
                workspace.project(&id).map(|p| p.name.clone()),
                self.live_agent_order(workspace)
                    .into_iter()
                    .find(|agent| agent.id == id),
            )
        };
        let Some(name) = name else {
            return div().into_any_element();
        };
        // The other spaces it can go to: none for an agent on a remote
        // connection, whose spaces are that machine's.
        let destinations: Vec<(String, String)> = {
            let workspace = self.workspace.read(cx);
            match workspace.project(&id) {
                Some(project) => okena_workspace::spaces_state::spaces(cx)
                    .into_iter()
                    .filter(|space| super::space_selector::movable_to(project, &space.id))
                    .map(|space| (space.id, space.name))
                    .collect(),
                None => Vec::new(),
            }
        };
        let mut panel = okena_ui::menu::context_menu_panel("agent-menu", &t)
            .min_w(px(180.0))
            .on_mouse_down_out(cx.listener(|this, _, _, cx| {
                this.agent_menu = None;
                cx.notify();
            }));
        // Only a live, top-level agent has a place of its own to pin: a
        // sub-agent goes where its parent goes, and a closed one is history.
        if let Some(placed) = placed.filter(|agent| agent.depth == 0) {
            let for_pin = id.clone();
            let (label, drop) = if placed.pinned {
                ("Unpin", AgentDrop::Unpinned)
            } else {
                ("Pin to top", AgentDrop::EndOfPinned)
            };
            panel = panel.child(
                okena_ui::menu::menu_item("agent-menu-pin", "icons/bookmark.svg", label, &t)
                    .debug_selector(|| "agent-menu-pin".to_string())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _window, cx| {
                            this.agent_menu = None;
                            this.drop_agent(&for_pin, drop.clone(), cx);
                            cx.notify();
                        }),
                    ),
            );
        }
        // Another agent on the same work, grouped with this one.
        let start_label = {
            let workspace = self.workspace.read(cx);
            workspace.project(&id).map(|p| {
                agent_groups::start_label(p.spec_key().is_some(), p.task_ref.is_some())
            })
        };
        if let Some(label) = start_label {
            let for_start = id.clone();
            panel = panel.child(
                okena_ui::menu::menu_item("agent-menu-start-in-group", "icons/plus.svg", label, &t)
                    .debug_selector(|| "agent-menu-start-in-group".to_string())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _, _window, cx| {
                            this.agent_menu = None;
                            this.dispatch_action_for_project(
                                &for_start,
                                ActionRequest::AgentStartInGroup {
                                    project_id: for_start.clone(),
                                    agent_command: None,
                                    goal: String::new(),
                                },
                                cx,
                            );
                            cx.notify();
                        }),
                    ),
            );
        }
        let rename_id = id.clone();
        panel = panel.child(
            okena_ui::menu::menu_item("agent-menu-rename", "icons/edit.svg", "Rename", &t)
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        this.agent_menu = None;
                        this.start_project_rename(rename_id.clone(), name.clone(), window, cx);
                    }),
                ),
        );
        if !destinations.is_empty() {
            panel = panel.child(okena_ui::menu::menu_section("Move to space", &t));
        }
        for (space_id, space_name) in destinations {
            let project_id = id.clone();
            panel = panel.child(
                okena_ui::menu::menu_item(
                    SharedString::from(format!("agent-menu-move-{space_id}")),
                    "icons/folder.svg",
                    SharedString::from(space_name),
                    &t,
                )
                .debug_selector({
                    let space_id = space_id.clone();
                    move || format!("agent-menu-move-{space_id}")
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, _window, cx| {
                        this.agent_menu = None;
                        this.move_agent_to_space(project_id.clone(), space_id.clone(), cx);
                        cx.notify();
                    }),
                ),
            );
        }
        // Deferred so it paints over the cards it was opened from, which come
        // later in the sidebar than this does.
        deferred(anchored().position(at).snap_to_window().child(panel))
            .with_priority(1)
            .into_any_element()
    }

    /// The closed agents: the history the header's button swaps in.
    ///
    /// Newest closed first, each row named as it was while live and saying
    /// when it was closed. A row opens the session like a live one does,
    /// where it can be resumed.
    pub(super) fn render_closed_agents_list(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let workspace = self.workspace.read(cx);
        let focused_id = self.focus_manager.read(cx).focused_project_id().cloned();
        let now = okena_ui::ago::now_millis();

        // A space's closed-agent history is its own, like its live agents'.
        let in_space: Vec<_> = workspace.projects_in_active_space().cloned().collect();
        let closed: Vec<ClosedRow> = closed_sessions(&in_space)
            .into_iter()
            .filter_map(|p| {
                let role = p.agent_role()?;
                Some(self.closed_session_row(p, role, workspace, focused_id.as_deref(), now))
            })
            .collect();
        let rows: Vec<AnyElement> = closed
            .iter()
            .map(|row| self.render_closed_row(row, cx))
            .collect();

        // What this list is, at its top. Not a button: the history toggle in
        // the header is the one way back to the live agents.
        let heading = h_flex()
            .mx(px(8.0))
            .px(px(6.0))
            .py(px(4.0))
            .gap(px(6.0))
            .items_center()
            .child(
                div()
                    .flex_1()
                    .text_size(ui_text_ms(cx))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(t.text_secondary))
                    .child("Closed agents"),
            )
            .child(
                div()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(format!("{}", rows.len())),
            );

        let body = if rows.is_empty() {
            div()
                .px(px(12.0))
                .py(px(10.0))
                .text_size(ui_text_ms(cx))
                .text_color(rgb(t.text_muted))
                .child(
                    "No closed agents. Close one with Close on its session panel; \
                     it stays here, ready to resume, until you delete it.",
                )
                .into_any_element()
        } else {
            v_flex()
                .w_full()
                .gap(px(6.0))
                .px(px(8.0))
                .children(rows)
                .into_any_element()
        };
        v_flex()
            .w_full()
            .gap(px(4.0))
            .py(px(4.0))
            .child(heading)
            .child(body)
            .into_any_element()
    }

    /// One closed session: kind, name and when it was closed, then what it
    /// worked on.
    fn render_closed_row(&self, row: &ClosedRow, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let ClosedRow {
            info,
            role,
            subtitle,
            when: closed,
            focused,
        } = row;
        let (role, focused) = (*role, *focused);
        let id = info.id.clone();
        let renaming = is_renaming(&self.project_rename, &id);
        let name = info.name.clone();
        let kind_color = role_color(role, &t);
        v_flex()
            .id(SharedString::from(format!("closed-agent-{id}")))
            .cursor_pointer()
            .w_full()
            .min_w_0()
            .gap(px(3.0))
            .px(px(8.0))
            .py(px(6.0))
            .rounded(px(7.0))
            .border_1()
            .border_color(if focused {
                okena_ui::theme::with_alpha(t.button_primary_bg, 0.7)
            } else {
                okena_ui::theme::with_alpha(t.border, 0.7)
            })
            .bg(if focused {
                okena_ui::theme::with_alpha(t.button_primary_bg, 0.06)
            } else {
                okena_ui::theme::with_alpha(t.bg_secondary, 1.0)
            })
            .when(!focused, |d| {
                d.hover(|s| s.bg(okena_ui::theme::with_alpha(t.bg_hover, 1.0)))
            })
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(5.0))
                            .rounded(px(3.0))
                            .bg(okena_ui::theme::with_alpha(kind_color, 0.15))
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(kind_color))
                            .child(role.badge()),
                    )
                    .child(if renaming {
                        sidebar_rename_input(
                            ElementId::Name(format!("closed-agent-rename-{id}").into()),
                            &self.project_rename,
                            &t,
                            cx,
                        )
                        .map(IntoElement::into_any_element)
                        .unwrap_or_else(|| div().flex_1().into_any_element())
                    } else {
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(okena_ui::tokens::ui_text(13.0, cx))
                            .text_color(rgb(t.text_secondary))
                            .child(info.name.clone())
                            .into_any_element()
                    })
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child(closed.clone()),
                    ),
            )
            .children(subtitle.clone().map(|text| {
                div()
                    .w_full()
                    .min_w_0()
                    .truncate()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(text)
                    .into_any_element()
            }))
            .on_click(cx.listener(move |this, _, window, cx| {
                if this.check_project_double_click(&id) {
                    this.start_project_rename(id.clone(), name.clone(), window, cx);
                } else {
                    this.focus_project_from_sidebar(id.clone(), true, cx);
                }
            }))
            .into_any_element()
    }
}

#[cfg(test)]
mod closed_tests {
    use super::{closed_sessions, order_of_owner};
    use okena_workspace::state::agent_order::{AgentDrop, plan_drop};

    #[test]
    fn a_move_is_indexed_in_the_owning_daemons_own_order() {
        // The mirror holds two daemons' entries. The local daemon's order is
        // repo, a, b; the index sent to it must count only those.
        let mirror: Vec<String> = [
            "remote:far:x",
            "remote:local:repo",
            "remote:far:y",
            "remote:local:a",
            "remote:local:b",
        ]
        .map(String::from)
        .to_vec();
        let local = order_of_owner(&mirror, "remote:local:b");
        assert_eq!(
            local,
            ["remote:local:repo", "remote:local:a", "remote:local:b"]
        );
        // Dropping b on the pinned a: index 1 of the daemon's own
        // [repo, a, b], where a sits — not 3, where it sits in the mirror.
        let roots = vec![
            ("remote:local:a".to_string(), true),
            ("remote:local:b".to_string(), false),
        ];
        let plan = plan_drop(
            "remote:local:b",
            &AgentDrop::BeforePinned("remote:local:a".into()),
            &roots,
            &local,
        )
        .unwrap();
        assert_eq!((plan.move_to, plan.toggle_pinned), (Some(1), true));
        // Ids with no prefix — a sidebar over its own workspace — are one
        // owner of their own.
        assert_eq!(
            order_of_owner(&["a".to_string(), "remote:far:x".to_string()], "a"),
            ["a"]
        );
    }
    use okena_workspace::state::ProjectData;

    fn session(id: &str, closed_at: Option<u64>) -> ProjectData {
        let mut p: ProjectData = serde_json::from_value(serde_json::json!({
            "id": id, "name": id, "path": "/p", "custom_session": "goal",
        }))
        .unwrap();
        p.closed_at = closed_at;
        p
    }

    #[test]
    fn the_history_lists_closed_sessions_newest_closed_first() {
        let repo: ProjectData = serde_json::from_value(serde_json::json!({
            "id": "repo", "name": "repo", "path": "/p/repo", "closed_at": 9,
        }))
        .unwrap();
        let projects = vec![
            session("old", Some(100)),
            session("live", None),
            session("new", Some(300)),
            repo,
            session("mid", Some(200)),
        ];
        let ids: Vec<&str> = closed_sessions(&projects)
            .iter()
            .map(|p| p.id.as_str())
            .collect();
        // Live sessions stay in the Agents list; a project that is not an
        // agent session has no place in either.
        assert_eq!(ids, ["new", "mid", "old"]);
    }
}
