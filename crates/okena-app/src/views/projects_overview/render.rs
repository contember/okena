//! Drawing the Projects overview's cards.
//!
//! A card reads top to bottom from what wants you to what is merely there:
//! the repository and where it is checked out, what needs attention, its
//! agents on every machine, its open pull requests, then whatever later
//! sections add.

use super::ProjectsOverview;
use super::model::{
    Attention, CardAgent, CardCheckout, CardExtras, CardPullRequest, ProjectCard, project_cards,
};
use crate::theme::{theme, with_alpha};
use crate::ui::tokens::{ui_text, ui_text_md, ui_text_ms, ui_text_xl};
use crate::views::components::agent_state::state_color;
use crate::views::components::asset_row::{
    AgentAsks, ChecksOnDemand, OnChecksOpen, checks_left_out, ci_checks_chip, ci_checks_chip_with,
    readiness_chips,
};
use crate::views::components::worktree_card::{chip, pr_chip_style};
use crate::views::host_route::host_name;
use crate::views::project_info::{PrChecks, checkout_chips, ci_rollup, stale_pr_checks};
use gpui::prelude::*;
use gpui::*;
use gpui_component::{h_flex, v_flex};

/// Narrowest a card gets before the page drops a column.
const MIN_CARD_WIDTH: f32 = 380.0;
/// Space between cards, and around them.
const GAP: f32 = 12.0;
/// Most columns, however wide the window: past this a card's rows get too
/// long to scan.
const MAX_COLUMNS: u16 = 4;
/// Most open pull requests a card lists; the rest are a count.
const PR_ROWS: usize = 6;

/// How many columns of cards fit in `width` pixels: one when narrow, more as
/// it widens.
pub(super) fn card_columns(width: f32) -> u16 {
    let usable = (width - 2.0 * GAP).max(0.0);
    let fit = ((usable + GAP) / (MIN_CARD_WIDTH + GAP)).floor() as u16;
    fit.clamp(1, MAX_COLUMNS)
}

impl Render for ProjectsOverview {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let cards: Vec<ProjectCard> = {
            let ws = self.workspace.read(cx);
            let registry = self.terminals.lock();
            project_cards(
                ws,
                self.window_id,
                &|tid| registry.contains_key(tid),
                self.login.as_deref(),
                okena_ui::ago::now_millis(),
            )
        };
        let total = cards.len();
        let columns = card_columns(f32::from(self.bounds.borrow().size.width));

        // Checks read for a rollup the list has since moved past are read
        // again, so an open popover follows the run.
        for card in &cards {
            let (Some(prs), Some(repo)) =
                (&card.pull_requests, self.pr_checks.get(&card.project_id))
            else {
                continue;
            };
            let stale = stale_pr_checks(prs.iter().map(|p| &p.pr), &repo.read, &repo.reading);
            for (number, rollup) in stale {
                self.read_pr_checks(card.project_id.clone(), number, rollup, cx);
            }
        }

        let body = if total == 0 {
            self.render_empty(cx)
        } else {
            let rendered: Vec<AnyElement> = cards
                .iter()
                .map(|card| self.render_card(card, cx))
                .collect();
            div()
                .w_full()
                .grid()
                .grid_cols(columns)
                .gap(px(GAP))
                .p(px(GAP))
                .children(rendered)
                .into_any_element()
        };

        let bounds = self.bounds.clone();
        let view = cx.entity().downgrade();
        div()
            .id("projects-overview")
            .debug_selector(|| "projects-overview".to_string())
            .relative()
            .size_full()
            .min_w_0()
            .min_h_0()
            .bg(rgb(t.bg_primary))
            .overflow_y_scroll()
            .track_scroll(&self.scroll)
            .child(
                canvas(
                    move |b, window, _| {
                        let resized = bounds.borrow().size != b.size;
                        *bounds.borrow_mut() = b;
                        // The column count derives from this size: draw once
                        // more so a resize reflows the cards.
                        if resized {
                            let view = view.clone();
                            window.on_next_frame(move |_, cx| {
                                view.update(cx, |_, cx| cx.notify()).ok();
                            });
                        }
                    },
                    |_, _, _, _| {},
                )
                .absolute()
                .size_full(),
            )
            .child(body)
    }
}

impl ProjectsOverview {
    /// What the page says when the window shows no repository at all.
    fn render_empty(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let folder_filter = self
            .workspace
            .read(cx)
            .active_folder_filter(self.window_id)
            .is_some();
        let (title, hint) = if folder_filter {
            ("No projects in this folder", None)
        } else {
            (
                "No projects in this window",
                Some("Add a project, or show one from the sidebar"),
            )
        };
        let workspace = self.workspace.clone();
        let window_id = self.window_id;
        v_flex()
            .id("projects-overview-empty")
            .size_full()
            .min_h(px(240.0))
            .items_center()
            .justify_center()
            .gap(px(8.0))
            .child(
                div()
                    .text_size(ui_text_xl(cx))
                    .text_color(rgb(t.text_muted))
                    .child(title),
            )
            .children(hint.map(|hint| {
                div()
                    .text_size(ui_text_md(cx))
                    .text_color(rgb(t.text_muted))
                    .child(hint)
            }))
            .when(folder_filter, |d| {
                d.child(
                    div()
                        .id("projects-overview-clear-folder")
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
            })
            .into_any_element()
    }

    fn render_card(&self, card: &ProjectCard, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let id = card.project_id.clone();
        let selector = format!("project-card-{}", card.project_id);
        let mut body = v_flex()
            .id(SharedString::from(selector.clone()))
            .debug_selector(move || selector.clone())
            .w_full()
            .min_w_0()
            .gap(px(10.0))
            .p(px(12.0))
            .rounded(px(8.0))
            .bg(rgb(t.bg_secondary))
            .border_1()
            .border_color(rgb(if card.attention.is_empty() {
                t.border
            } else {
                t.warning
            }))
            .cursor_pointer()
            .hover(|s| s.border_color(rgb(t.border_active)))
            .on_click(cx.listener(move |this, _, _window, cx| {
                this.open_project(id.clone(), cx);
            }))
            .child(self.render_header(card, cx));

        if !card.attention.is_empty() {
            body = body.child(self.render_attention(card, cx));
        }
        if !card.agents.is_empty() {
            body = body.child(self.render_agents(card, cx));
        }
        if let Some(prs) = card.pull_requests.as_ref().filter(|p| !p.is_empty()) {
            let mut rows: Vec<AnyElement> = prs
                .iter()
                .take(PR_ROWS)
                .map(|p| self.render_pull_request(&card.project_id, p, cx))
                .collect();
            if prs.len() > PR_ROWS {
                rows.push(
                    div()
                        .px(px(6.0))
                        .text_size(ui_text_ms(cx))
                        .text_color(rgb(t.text_muted))
                        .child(format!("{} more", prs.len() - PR_ROWS))
                        .into_any_element(),
                );
            }
            body = body.child(section("Open pull requests", prs.len(), rows, cx));
        }
        if let Some(extras) = render_card_extras(&card.extras, cx) {
            body = body.child(extras);
        }
        body.into_any_element()
    }

    /// Name, path, and the repository checkout's own git facts.
    fn render_header(&self, card: &ProjectCard, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let mut chips = checkout_chips(&card.git, cx);
        if let Some(summary) = card.ci.clone() {
            chips.push(stop_clicks(ci_checks_chip(
                SharedString::from(format!("project-card-ci-{}", card.project_id)),
                summary,
                card.pr_info.clone(),
                cx,
            )));
        }
        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(4.0))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(8.0))
                    .child(div().flex_shrink_0().size(px(8.0)).rounded_full().bg(rgb(
                        if card.attention.is_empty() {
                            t.text_muted
                        } else {
                            t.warning
                        },
                    )))
                    .child(
                        div()
                            .min_w_0()
                            .truncate()
                            .text_size(ui_text_xl(cx))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(t.text_primary))
                            .child(card.name.clone()),
                    ),
            )
            .map(|d| match card.checkouts.as_slice() {
                [one] if !card.spans_machines() => d.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_size(ui_text_ms(cx))
                        .text_color(rgb(t.text_muted))
                        .child(one.path.clone()),
                ),
                many => d.children(
                    many.iter()
                        .map(|c| self.render_checkout(c, cx))
                        .collect::<Vec<_>>(),
                ),
            })
            .when(!chips.is_empty(), |d| {
                d.child(h_flex().gap(px(4.0)).flex_wrap().children(chips))
            })
            .into_any_element()
    }

    /// Everything on the card that wants you, one row each.
    fn render_attention(&self, card: &ProjectCard, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let rows: Vec<AnyElement> = card
            .attention
            .iter()
            .enumerate()
            .map(|(i, item)| {
                let row = h_flex()
                    .id(SharedString::from(format!(
                        "project-card-attention-{}-{i}",
                        card.project_id
                    )))
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(7.0))
                    .px(px(6.0))
                    .py(px(3.0))
                    .rounded(px(4.0))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(t.bg_hover)));
                match item {
                    Attention::Agent {
                        project_id,
                        name,
                        state,
                    } => {
                        let color = state_color(*state, &t);
                        let open = project_id.clone();
                        row.child(dot(color))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(ui_text_md(cx))
                                    .text_color(rgb(t.text_primary))
                                    .child(name.clone()),
                            )
                            .child(
                                div()
                                    .flex_shrink_0()
                                    .text_size(ui_text_ms(cx))
                                    .text_color(rgb(color))
                                    .child(state.label()),
                            )
                            .on_click(cx.listener(move |this, _, _window, cx| {
                                cx.stop_propagation();
                                this.open_checkout(open.clone(), cx);
                            }))
                            .into_any_element()
                    }
                    Attention::PullRequest {
                        number,
                        title,
                        url,
                        problems,
                    } => {
                        let url = url.clone();
                        row.child(
                            svg()
                                .path("icons/git-pull-request.svg")
                                .flex_shrink_0()
                                .size(px(12.0))
                                .text_color(rgb(t.error)),
                        )
                        .child(
                            div()
                                .flex_shrink_0()
                                .text_size(ui_text_ms(cx))
                                .text_color(rgb(t.text_muted))
                                .child(format!("#{number}")),
                        )
                        .child(
                            div()
                                .flex_1()
                                .min_w_0()
                                .truncate()
                                .text_size(ui_text_md(cx))
                                .text_color(rgb(t.text_primary))
                                .child(title.clone()),
                        )
                        .children(problems.iter().map(|p| chip(p.label(), t.error, cx)))
                        .on_click(move |_, _window, cx| {
                            cx.stop_propagation();
                            cx.open_url(&url);
                        })
                        .into_any_element()
                    }
                }
            })
            .collect();
        v_flex()
            .w_full()
            .min_w_0()
            .gap(px(2.0))
            .p(px(6.0))
            .rounded(px(6.0))
            .bg(with_alpha(t.warning, 0.08))
            .child(heading("Needs attention", card.attention.len(), cx))
            .children(rows)
            .into_any_element()
    }

    /// The card's agents: the live and recent ones, then a quiet footer
    /// counting the older ones that expands them inline and folds them away
    /// again. The heading counts the listed ones.
    fn render_agents(&self, card: &ProjectCard, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let machines = card.spans_machines();
        let shown = card.shown_agents();
        let older = card.older_agents().len();
        let expanded = older > 0 && self.expanded_agents.contains(&card.project_id);
        let listed = if expanded { &card.agents[..] } else { shown };
        let mut rows: Vec<AnyElement> = listed
            .iter()
            .map(|a| self.render_agent(&card.project_id, a, machines, cx))
            .collect();
        if older > 0 {
            let plural = if older == 1 { "agent" } else { "agents" };
            let label = match (expanded, shown.is_empty()) {
                (true, _) => format!("Hide {older} older {plural}"),
                (false, false) => format!("{older} older {plural}"),
                (false, true) => format!("No recent agents · {older} older"),
            };
            let card_id = card.project_id.clone();
            rows.push(
                div()
                    .id(SharedString::from(format!(
                        "project-card-older-agents-{}",
                        card.project_id
                    )))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(t.bg_hover)).text_color(rgb(t.text_secondary)))
                    .child(label)
                    .on_click(cx.listener(move |this, _, _window, cx| {
                        cx.stop_propagation();
                        if !this.expanded_agents.remove(&card_id) {
                            this.expanded_agents.insert(card_id.clone());
                        }
                        cx.notify();
                    }))
                    .into_any_element(),
            );
        }
        section("Agents", shown.len(), rows, cx)
    }

    fn render_agent(
        &self,
        card_id: &str,
        agent: &CardAgent,
        machines: bool,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let color = state_color(agent.state, &t);
        let open = agent.project_id.clone();
        let machine = machines.then(|| format!("on {}", host_name(&agent.machine, cx)));
        let caption: Vec<String> = agent
            .task
            .iter()
            .cloned()
            .chain(agent.checkout.iter().map(|c| format!("in {c}")))
            .chain(machine)
            .collect();
        v_flex()
            .id(SharedString::from(format!(
                "project-card-agent-{card_id}-{}",
                agent.project_id
            )))
            .debug_selector({
                let id = agent.project_id.clone();
                move || format!("project-card-agent-{id}")
            })
            .w_full()
            .min_w_0()
            .gap(px(1.0))
            .px(px(6.0))
            .py(px(3.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(t.bg_hover)))
            .on_click(cx.listener(move |this, _, _window, cx| {
                cx.stop_propagation();
                this.open_checkout(open.clone(), cx);
            }))
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(7.0))
                    .child(dot(color))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(ui_text_md(cx))
                            .text_color(rgb(if agent.running() {
                                t.text_primary
                            } else {
                                t.text_muted
                            }))
                            .child(agent.name.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(color))
                            .child(agent.state.label()),
                    ),
            )
            .when(!caption.is_empty(), |d| {
                d.child(
                    div()
                        .pl(px(14.0))
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_size(ui_text_ms(cx))
                        .text_color(rgb(t.text_muted))
                        .child(caption.join(" · ")),
                )
            })
            .children(agent.status.clone().map(|status| {
                div()
                    .pl(px(14.0))
                    .w_full()
                    .min_w_0()
                    .truncate()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_secondary))
                    .child(format!("“{status}”"))
            }))
            .into_any_element()
    }

    /// One machine's checkout, on a card that spans machines: the machine,
    /// its branch and its path. Opens that checkout.
    fn render_checkout(&self, c: &CardCheckout, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let open = c.project_id.clone();
        h_flex()
            .id(SharedString::from(format!(
                "project-card-checkout-{}",
                c.project_id
            )))
            .debug_selector({
                let id = c.project_id.clone();
                move || format!("project-card-checkout-{id}")
            })
            .w_full()
            .min_w_0()
            .items_center()
            .gap(px(6.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .hover(|st| st.bg(rgb(t.bg_hover)))
            .on_click(cx.listener(move |this, _, _window, cx| {
                cx.stop_propagation();
                this.open_project(open.clone(), cx);
            }))
            .child(
                div()
                    .flex_shrink_0()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_secondary))
                    .child(host_name(&c.machine, cx)),
            )
            .children(c.branch.clone().map(|branch| {
                h_flex()
                    .flex_shrink_0()
                    .items_center()
                    .gap(px(3.0))
                    .child(
                        svg()
                            .path("icons/git-branch.svg")
                            .size(px(11.0))
                            .text_color(rgb(t.text_muted)),
                    )
                    .child(
                        div()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_secondary))
                            .child(branch),
                    )
            }))
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .truncate()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(c.path.clone()),
            )
            .into_any_element()
    }

    /// One open PR, compact: number, title, author, then what stands in its
    /// way. Opens on GitHub; the CI chip opens its checks.
    fn render_pull_request(
        &self,
        card_id: &str,
        p: &CardPullRequest,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let pr = &p.pr;
        let (color, _) = pr_chip_style(pr.pr.number, &pr.pr.state, &t);
        let mut chips: Vec<AnyElement> = Vec::new();
        if p.mine {
            chips.push(chip("yours".into(), t.term_cyan, cx));
        } else if p.from_here {
            chips.push(chip("from a worktree".into(), t.term_cyan, cx));
        }
        chips.extend(readiness_chips(&pr.pr, cx));
        if let Some(mut summary) = pr.ci.clone() {
            // The list brings counts; the checks are read when the chip
            // opens. A daemon that predates that sends them with the list.
            let number = pr.pr.number;
            let (checks, on_open) = if checks_left_out(&summary) {
                let rollup = ci_rollup(&summary);
                let read = self
                    .pr_checks
                    .get(card_id)
                    .and_then(|r| r.read.get(&number));
                let checks = match read {
                    Some(PrChecks::Loaded { checks, .. }) => {
                        summary.checks = checks.clone();
                        ChecksOnDemand::Held
                    }
                    Some(PrChecks::Failed) => ChecksOnDemand::Failed,
                    Some(PrChecks::Loading) | None => ChecksOnDemand::Loading,
                };
                let page = cx.entity().downgrade();
                let repo_id = card_id.to_string();
                let on_open: OnChecksOpen = std::rc::Rc::new(move |_window, cx| {
                    let _ = page.update(cx, |page, cx| {
                        page.read_pr_checks(repo_id.clone(), number, rollup.clone(), cx)
                    });
                });
                (checks, Some(on_open))
            } else {
                (ChecksOnDemand::Held, None)
            };
            chips.push(stop_clicks(ci_checks_chip_with(
                SharedString::from(format!("project-card-pr-ci-{card_id}-{}", pr.pr.url)),
                summary,
                Some(pr.pr.clone()),
                checks,
                on_open,
                AgentAsks::None,
                cx,
            )));
        }
        let url = pr.pr.url.clone();
        v_flex()
            .id(SharedString::from(format!(
                "project-card-pr-{card_id}-{}",
                pr.pr.url
            )))
            .w_full()
            .min_w_0()
            .gap(px(2.0))
            .px(px(6.0))
            .py(px(3.0))
            .rounded(px(4.0))
            .cursor_pointer()
            .hover(|s| s.bg(rgb(t.bg_hover)))
            .on_click(move |_, _window, cx| {
                cx.stop_propagation();
                cx.open_url(&url);
            })
            .child(
                h_flex()
                    .w_full()
                    .min_w_0()
                    .items_center()
                    .gap(px(7.0))
                    .child(
                        svg()
                            .path("icons/git-pull-request.svg")
                            .flex_shrink_0()
                            .size(px(12.0))
                            .text_color(rgb(color)),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child(format!("#{}", pr.pr.number)),
                    )
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(ui_text_md(cx))
                            .text_color(rgb(t.text_primary))
                            .child(pr.title.clone()),
                    )
                    .children(pr.author.clone().map(|author| {
                        div()
                            .flex_shrink_0()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_muted))
                            .child(author)
                    })),
            )
            .when(!chips.is_empty(), |d| {
                d.child(
                    h_flex()
                        .pl(px(19.0))
                        .gap(px(4.0))
                        .flex_wrap()
                        .children(chips),
                )
            })
            .into_any_element()
    }
}

/// The sections later work adds to a card — merge queue, detected skills,
/// project map — drawn after the pull requests. Nothing today; the
/// destructuring makes a new field of [`CardExtras`] come here to be drawn.
fn render_card_extras(extras: &CardExtras, _cx: &App) -> Option<AnyElement> {
    let CardExtras {} = extras;
    None
}

/// A titled list of rows.
fn section(title: &str, count: usize, rows: Vec<AnyElement>, cx: &App) -> AnyElement {
    v_flex()
        .w_full()
        .min_w_0()
        .gap(px(2.0))
        .child(heading(title, count, cx))
        .children(rows)
        .into_any_element()
}

fn heading(title: &str, count: usize, cx: &App) -> AnyElement {
    let t = theme(cx);
    h_flex()
        .px(px(6.0))
        .gap(px(6.0))
        .items_center()
        .child(
            div()
                .text_size(ui_text(10.0, cx))
                .font_weight(FontWeight::SEMIBOLD)
                .text_color(rgb(t.text_muted))
                .child(title.to_uppercase()),
        )
        .child(
            div()
                .text_size(ui_text(10.0, cx))
                .text_color(rgb(t.text_muted))
                .child(count.to_string()),
        )
        .into_any_element()
}

fn dot(color: u32) -> Div {
    div()
        .flex_shrink_0()
        .size(px(7.0))
        .rounded_full()
        .bg(rgb(color))
}

/// Keep a press on `element` — a chip with its own popover — from also
/// opening the card under it.
fn stop_clicks(element: AnyElement) -> AnyElement {
    div()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .child(element)
        .into_any_element()
}

#[cfg(test)]
mod tests {
    use super::card_columns;

    #[test]
    fn cards_take_one_column_when_narrow_and_more_as_the_page_widens() {
        assert_eq!(card_columns(0.0), 1);
        assert_eq!(card_columns(500.0), 1);
        assert_eq!(card_columns(900.0), 2);
        assert_eq!(card_columns(1300.0), 3);
        assert_eq!(card_columns(4000.0), 4);
    }
}
