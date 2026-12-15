//! Drawing the studio: edges on a paint layer, cards over it scaled with the
//! canvas, and what does not move with it — the toolbar, the legend, the
//! answer box and the wireframe lightbox.
//!
//! Every card is drawn to the size `okena_core::agent_studio::node_size`
//! gives it, part by part (header, progress, image, rows, buttons), so the
//! layout's arithmetic and what is painted agree at any zoom.

use super::{AgentStudio, AgentStudioEvent};
use crate::theme::{theme, with_alpha};
use crate::ui::tokens::{ui_text_md, ui_text_ms, ui_text_sm};
use crate::views::canvas_kit::{Drag, Stroke, View, muted, paint_stroke, toolbar_button};
use gpui::prelude::*;
use gpui::*;
use gpui_component::{h_flex, v_flex};
use okena_core::agent_studio::{
    AGENT, BUTTONS_HEIGHT, CARD_PADDING, EdgeKind, IMAGE_HEIGHT, NodeKind, PROGRESS_HEIGHT,
    StudioGraph, StudioNode, Tone, fit_view, header_height, lane_headers, node_rect, routes,
    row_height,
};
use okena_core::theme::ThemeColors;
use std::time::Duration;

/// Below this zoom a card shows its title only: rows, eyebrows and buttons
/// would be unreadable, and a clean title reads better than a smudge.
const DETAIL_MIN_ZOOM: f32 = 0.5;

fn tone_color(tone: Tone, t: &ThemeColors) -> u32 {
    match tone {
        Tone::Muted => t.text_muted,
        Tone::Live => t.term_blue,
        Tone::Good => t.success,
        Tone::Warn => t.warning,
        Tone::Bad => t.error,
        Tone::Accent => t.term_magenta,
    }
}

/// Each kind's colour: its eyebrow and its legend dot.
fn kind_color(kind: NodeKind, t: &ThemeColors) -> u32 {
    match kind {
        NodeKind::Agent | NodeKind::Run => t.button_primary_bg,
        NodeKind::Worker => t.term_cyan,
        NodeKind::Attention => t.error,
        NodeKind::SubAgent | NodeKind::Peer => t.term_cyan,
        NodeKind::Project | NodeKind::Worktree => t.folder_teal,
        NodeKind::Task => t.term_yellow,
        NodeKind::Spec | NodeKind::Wireframe => t.term_magenta,
        NodeKind::PullRequest | NodeKind::Checks | NodeKind::Loop => t.term_green,
        NodeKind::Tests => t.term_blue,
        NodeKind::TestEnv | NodeKind::Resource => t.folder_orange,
    }
}

impl Render for AgentStudio {
    fn render(&mut self, _window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let Some((full, graph)) = self.graphs(cx) else {
            return v_flex()
                .size_full()
                .items_center()
                .justify_center()
                .gap(px(10.0))
                .bg(rgb(t.bg_primary))
                .child(muted("This session is gone.", &t, cx))
                .child(
                    toolbar_button("studio-gone-close", "Close studio", &t, cx)
                        .on_click(cx.listener(|_, _, _, cx| cx.emit(AgentStudioEvent::Close))),
                )
                .into_any_element();
        };
        let at = self.origins(&graph, cx);

        // The first view: everything fitted, once the canvas knows its size.
        if self.view.is_none() {
            let size = self.size();
            if size.0 > 0.0
                && let Some(view) = fit_view(&graph, &at, size)
            {
                self.view = Some(view);
            } else {
                // Painted once to learn the size; fitted on the next frame.
                cx.notify();
            }
        }
        let view = self.view.unwrap_or_default();

        let strokes: Vec<Stroke> = routes(&graph, &at)
            .into_iter()
            .map(|r| Stroke {
                curve: r.curve.map(|p| view.to_screen(p)),
                color: match r.kind {
                    EdgeKind::Attention => tone_color(r.tone, &t),
                    _ if r.tone == Tone::Muted => t.border_active,
                    _ => tone_color(r.tone, &t),
                },
                dashed: r.kind == EdgeKind::Session,
                width: match r.kind {
                    EdgeKind::Attention => 2.0,
                    _ => 1.5,
                } * view.zoom.clamp(0.6, 1.2),
                arrow: r.arrow,
            })
            .collect();

        let bounds = self.bounds.clone();
        let grid_color = with_alpha(t.border, 0.35);
        let grid = view;
        let edge_layer = canvas(
            move |captured, _window, _cx| {
                *bounds.borrow_mut() = captured;
            },
            move |painted, _, window, _cx| {
                paint_dots(window, painted, grid, grid_color);
                for stroke in &strokes {
                    paint_stroke(window, painted.origin, stroke);
                }
            },
        )
        .absolute()
        .top_0()
        .left_0()
        .size_full();

        let mut layer = div()
            .id("agent-studio")
            .key_context("AgentStudio")
            .track_focus(&self.focus_handle)
            .relative()
            .size_full()
            .overflow_hidden()
            .bg(rgb(t.bg_primary))
            .on_key_down(cx.listener(|this, event: &KeyDownEvent, _window, cx| {
                if event.keystroke.key != "escape" {
                    return;
                }
                cx.stop_propagation();
                if this.lightbox.take().is_some() || this.answer.take().is_some() {
                    cx.notify();
                } else {
                    cx.emit(AgentStudioEvent::Close);
                }
            }))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, event: &MouseDownEvent, window, cx| {
                    window.focus(&this.focus_handle, cx);
                    this.drag =
                        Drag::pan(this.local(event.position), this.view.unwrap_or_default());
                }),
            )
            .on_mouse_move(cx.listener(|this, event: &MouseMoveEvent, _window, cx| {
                if event.pressed_button == Some(MouseButton::Left) {
                    this.drag_to(event.position, cx);
                }
            }))
            .on_mouse_up(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, window, cx| this.end_drag(window, cx)),
            )
            .on_mouse_up_out(
                MouseButton::Left,
                cx.listener(|this, _: &MouseUpEvent, window, cx| this.end_drag(window, cx)),
            )
            .on_scroll(cx.listener(|this, event: &ScrollEvent, _window, cx| {
                let view = this.view.unwrap_or_default();
                this.view = Some(crate::views::canvas_kit::scrolled(
                    view,
                    event,
                    this.local(event.position),
                ));
                cx.notify();
            }))
            .child(edge_layer);

        if view.zoom >= DETAIL_MIN_ZOOM {
            for header in lane_headers(&graph, &at) {
                let (x, y) = view.to_screen((header.x, header.y));
                layer = layer.child(
                    div()
                        .absolute()
                        .left(px(x))
                        .top(px(y))
                        .w(px(header.w * view.zoom))
                        .truncate()
                        .text_size(px(11.0 * view.zoom))
                        .font_weight(FontWeight::SEMIBOLD)
                        .text_color(with_alpha(t.text_muted, 0.8))
                        .child(header.text.to_uppercase()),
                );
            }
        }

        for node in &graph.nodes {
            let Some(origin) = at.get(&node.id) else {
                continue;
            };
            if let Some(urgency) = node.attention {
                layer = layer.child(self.render_pulse(
                    node,
                    *origin,
                    view,
                    tone_color(urgency.tone(), &t),
                ));
            }
            layer = layer.child(self.render_card(node, *origin, view, &t, cx));
        }

        layer
            .child(self.render_toolbar(&graph, view, &t, cx))
            .child(self.render_legend(&full, &graph, &t, cx))
            .children(self.render_answer(&t, cx))
            .children(self.render_lightbox(&t, cx))
            .into_any_element()
    }
}

/// A faint dot grid that moves with the canvas, so panning reads as panning.
fn paint_dots(window: &mut Window, bounds: Bounds<Pixels>, view: View, color: Hsla) {
    let step = 28.0 * view.zoom;
    if step < 10.0 {
        return;
    }
    let (w, h) = (f32::from(bounds.size.width), f32::from(bounds.size.height));
    let start_x = view.x.rem_euclid(step);
    let start_y = view.y.rem_euclid(step);
    let dot = (1.6 * view.zoom).clamp(1.0, 2.0);
    let mut y = start_y;
    while y < h {
        let mut x = start_x;
        while x < w {
            window.paint_quad(fill(
                Bounds::new(
                    point(bounds.origin.x + px(x), bounds.origin.y + px(y)),
                    size(px(dot), px(dot)),
                ),
                color,
            ));
            x += step;
        }
        y += step;
    }
}

impl AgentStudio {
    /// The ring that breathes around a card something needs you on.
    fn render_pulse(
        &self,
        node: &StudioNode,
        origin: (f32, f32),
        view: View,
        color: u32,
    ) -> AnyElement {
        let z = view.zoom;
        let r = view.rect_to_screen(node_rect(node, origin));
        let grow = 5.0 * z;
        div()
            .id(SharedString::from(format!("studio-pulse-{}", node.id)))
            .absolute()
            .left(px(r.x - grow))
            .top(px(r.y - grow))
            .w(px(r.w + 2.0 * grow))
            .h(px(r.h + 2.0 * grow))
            .rounded(px(14.0 * z))
            .border_2()
            .border_color(rgb(color))
            .bg(with_alpha(color, 0.08))
            .with_animation(
                SharedString::from(format!("studio-pulse-anim-{}", node.id)),
                Animation::new(Duration::from_millis(1600))
                    .repeat()
                    .with_easing(pulsating_between(0.25, 1.0)),
                |el, delta| el.opacity(delta),
            )
            .into_any_element()
    }

    fn render_card(
        &self,
        node: &StudioNode,
        origin: (f32, f32),
        view: View,
        t: &ThemeColors,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let z = view.zoom;
        let r = view.rect_to_screen(node_rect(node, origin));
        let tone = tone_color(node.tone, t);
        let accent = kind_color(node.kind, t);
        let is_agent = node.kind.is_hero();
        let detail = z >= DETAIL_MIN_ZOOM;
        let pad = CARD_PADDING * z;
        let title_color = if node.empty {
            t.text_muted
        } else {
            t.text_primary
        };

        let body = if !detail {
            // Zoomed far out: the title alone, as large as the card allows,
            // so the canvas still reads as a map.
            v_flex().size_full().justify_center().px(px(pad)).child(
                div()
                    .w_full()
                    .truncate()
                    .text_size(px((if is_agent { 22.0 } else { 17.0 } * z).max(7.0)))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(title_color))
                    .child(node.title.clone()),
            )
        } else {
            self.render_card_detail(node, r.w, view, t, cx)
        };

        let border = match node.attention {
            Some(u) => tone_color(u.tone(), t),
            None if is_agent => t.border_active,
            None => t.border,
        };
        let id = node.id.clone();
        div()
            .id(SharedString::from(format!("studio-card-{}", node.id)))
            .absolute()
            .left(px(r.x))
            .top(px(r.y))
            .w(px(r.w))
            .h(px(r.h))
            .rounded(px((if is_agent { 14.0 } else { 10.0 }) * z))
            .overflow_hidden()
            .border_1()
            .when(is_agent || node.attention.is_some(), |d| d.border_2())
            .border_color(rgb(border))
            .bg(rgb(if node.empty {
                t.bg_primary
            } else {
                t.bg_secondary
            }))
            .when(is_agent, |d| d.bg(with_alpha(accent, 0.06)).shadow_lg())
            .when(node.empty, |d| d.opacity(0.7))
            .when(!node.empty && !is_agent, |d| d.shadow_md())
            .when(node.action.is_some(), |d| d.cursor_pointer())
            .child(
                // The state, down the card's edge.
                div()
                    .absolute()
                    .left_0()
                    .top_0()
                    .bottom_0()
                    .w(px((if is_agent { 5.0 } else { 3.0 }) * z))
                    .bg(rgb(if node.empty { t.border } else { tone })),
            )
            .child(body)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, event: &MouseDownEvent, window, cx| {
                    // The card, not the canvas behind it.
                    cx.stop_propagation();
                    window.focus(&this.focus_handle, cx);
                    this.drag = Drag::card(
                        id.clone(),
                        this.local(event.position),
                        origin,
                        event.modifiers.shift,
                    );
                }),
            )
            .into_any_element()
    }

    /// A card's parts at a readable zoom: header, progress, image, rows,
    /// buttons, each to the height `node_size` gives it.
    fn render_card_detail(
        &self,
        node: &StudioNode,
        width: f32,
        view: View,
        t: &ThemeColors,
        cx: &mut Context<Self>,
    ) -> Div {
        let z = view.zoom;
        let text = |size: f32| px((size * z).max(4.0));
        let tone = tone_color(node.tone, t);
        let accent = kind_color(node.kind, t);
        let is_agent = node.kind.is_hero();
        let pad = CARD_PADDING * z;

        // ── Header: eyebrow and state, title, subtitle ──
        let status_chip = node.status.clone().map(|status| {
            div()
                .flex_shrink_0()
                .max_w(px(150.0 * z))
                .truncate()
                .px(px(7.0 * z))
                .py(px(1.0 * z))
                .rounded(px(8.0 * z))
                .bg(with_alpha(tone, 0.16))
                .text_size(text(if is_agent { 12.0 } else { 11.0 }))
                .text_color(rgb(tone))
                .child(status)
        });
        let header = v_flex()
            .h(px(header_height(node) * z))
            .px(px(pad))
            .pt(px(10.0 * z))
            .gap(px(2.0 * z))
            .child(
                h_flex()
                    .w_full()
                    .items_center()
                    .gap(px(6.0 * z))
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(text(10.5))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(if node.empty { t.text_muted } else { accent }))
                            .child(node.kind.eyebrow()),
                    )
                    .children(status_chip),
            )
            .child(
                div()
                    .w_full()
                    .truncate()
                    .text_size(text(if is_agent { 20.0 } else { 14.5 }))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(if node.empty {
                        t.text_muted
                    } else {
                        t.text_primary
                    }))
                    .child(node.title.clone()),
            )
            .children(node.subtitle.clone().map(|s| {
                div()
                    .w_full()
                    .truncate()
                    .text_size(text(if is_agent { 13.0 } else { 11.5 }))
                    .text_color(rgb(t.text_muted))
                    .child(s)
            }));

        let mut body = v_flex().w_full().child(header);

        if let Some((done, total)) = node.progress {
            let fraction = if total == 0 {
                0.0
            } else {
                done as f32 / total as f32
            };
            let inner = (width - 2.0 * pad).max(0.0);
            body = body.child(
                h_flex()
                    .h(px(PROGRESS_HEIGHT * z))
                    .px(px(pad))
                    .items_center()
                    .gap(px(6.0 * z))
                    .child(
                        div()
                            .relative()
                            .flex_1()
                            .h(px(4.0 * z))
                            .rounded(px(2.0 * z))
                            .bg(with_alpha(t.border, 0.8))
                            .child(
                                div()
                                    .absolute()
                                    .left_0()
                                    .top_0()
                                    .h_full()
                                    .w(px((inner - 44.0 * z).max(0.0) * fraction))
                                    .rounded(px(2.0 * z))
                                    .bg(rgb(tone)),
                            ),
                    )
                    .child(
                        div()
                            .w(px(38.0 * z))
                            .text_size(text(10.5))
                            .text_color(rgb(t.text_muted))
                            .child(format!("{done}/{total}")),
                    ),
            );
        }

        if let Some(screen) = &node.image {
            let image = self.images.get(screen);
            let frame = div()
                .mx(px(pad))
                .h(px((IMAGE_HEIGHT - 8.0) * z))
                .mb(px(8.0 * z))
                .rounded(px(6.0 * z))
                .overflow_hidden()
                .border_1()
                .border_color(rgb(t.border))
                .bg(rgb(t.bg_primary))
                .flex()
                .items_center()
                .justify_center();
            body = body.child(match image.and_then(|i| i.image.clone()) {
                Some(image) => frame
                    .child(img(image).size_full().object_fit(ObjectFit::Cover))
                    .into_any_element(),
                None => frame
                    .child(
                        div()
                            .text_size(text(11.5))
                            .text_color(rgb(t.text_muted))
                            .child(if image.is_some_and(|i| i.failed) {
                                "Could not read the image"
                            } else {
                                "Loading…"
                            }),
                    )
                    .into_any_element(),
            });
        }

        for (i, row) in node.rows.iter().enumerate() {
            body = body.child(self.render_row(node, i, row, view, t, cx));
        }
        if !node.buttons.is_empty() {
            let mut bar = h_flex()
                .h(px(BUTTONS_HEIGHT * z))
                .px(px(pad))
                .items_center()
                .gap(px(6.0 * z))
                .overflow_hidden();
            for (i, (label, action)) in node.buttons.iter().enumerate() {
                let primary = i == 0 && node.kind == NodeKind::Attention;
                let action = action.clone();
                bar = bar.child(
                    div()
                        .id(SharedString::from(format!("studio-btn-{}-{i}", node.id)))
                        .flex_shrink_0()
                        .px(px(9.0 * z))
                        .py(px(3.0 * z))
                        .rounded(px(5.0 * z))
                        .when(primary, |d| {
                            d.bg(rgb(t.button_primary_bg))
                                .text_color(rgb(t.button_primary_fg))
                        })
                        .when(!primary, |d| {
                            d.bg(rgb(t.bg_primary))
                                .border_1()
                                .border_color(rgb(t.border))
                                .text_color(rgb(t.text_primary))
                                .hover(|s| s.bg(rgb(t.bg_hover)))
                        })
                        .text_size(text(11.5))
                        .cursor_pointer()
                        .child(label.clone())
                        .on_mouse_down(
                            MouseButton::Left,
                            cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                                cx.stop_propagation();
                                this.act(action.clone(), window, cx);
                            }),
                        ),
                );
            }
            body = body.child(bar);
        }
        body
    }

    fn render_row(
        &self,
        node: &StudioNode,
        index: usize,
        row: &okena_core::agent_studio::NodeRow,
        view: View,
        t: &ThemeColors,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let z = view.zoom;
        let text = |size: f32| px((size * z).max(4.0));
        let color = tone_color(row.tone, t);
        let is_agent = node.kind.is_hero();
        let (font, line) = if is_agent {
            (13.5, 18.0)
        } else if node.compact {
            (11.5, 15.0)
        } else {
            (12.5, 16.5)
        };
        let height = row_height(node, row) * z;
        let row_id = SharedString::from(format!("studio-row-{}-{index}", node.id));
        let mut el = h_flex()
            .id(row_id.clone())
            .group(row_id.clone())
            .h(px(height))
            .mx(px(CARD_PADDING * z * 0.5))
            .px(px(CARD_PADDING * z * 0.5))
            .gap(px(7.0 * z))
            .rounded(px(4.0 * z))
            .when(row.tall, |d| d.items_start().pt(px(3.0 * z)))
            .when(!row.tall, |d| d.items_center())
            .when(row.highlight, |d| d.bg(with_alpha(t.term_magenta, 0.14)))
            .child(
                div()
                    .flex_shrink_0()
                    .when(row.tall, |d| d.mt(px((line - 6.0) / 2.0 * z)))
                    .size(px(6.0 * z))
                    .rounded_full()
                    .bg(rgb(color)),
            )
            .child(
                div()
                    .flex_1()
                    .min_w_0()
                    .overflow_hidden()
                    .text_size(text(font))
                    .line_height(px(line * z))
                    // One line ends in an ellipsis; a tall row in two.
                    .when(!row.tall, |d| d.truncate())
                    .when(row.tall, |d| d.line_clamp(2).text_ellipsis())
                    .text_color(rgb(if row.highlight || row.action.is_some() {
                        t.text_primary
                    } else {
                        t.text_secondary
                    }))
                    .when(row.highlight, |d| d.font_weight(FontWeight::SEMIBOLD))
                    .child(row.text.clone()),
            )
            .children(row.detail.clone().filter(|d| !d.is_empty()).map(|d| {
                div()
                    .flex_shrink_0()
                    .max_w(px(150.0 * z))
                    .truncate()
                    .text_size(text(font - 1.5))
                    .text_color(rgb(t.text_muted))
                    .child(d)
            }))
            // A worktree's Diff and Hide: shown on the line's hover.
            .children(row.buttons.iter().enumerate().map(|(i, (label, action))| {
                let action = action.clone();
                div()
                    .id(SharedString::from(format!("{row_id}-btn-{i}")))
                    .flex_shrink_0()
                    .px(px(5.0 * z))
                    .rounded(px(4.0 * z))
                    .border_1()
                    .border_color(rgb(t.border))
                    .bg(rgb(t.bg_primary))
                    .text_size(text(font - 2.0))
                    .text_color(rgb(t.text_secondary))
                    .cursor_pointer()
                    .opacity(0.0)
                    .group_hover(row_id.clone(), |s| s.opacity(1.0))
                    .hover(|s| s.bg(rgb(t.bg_hover)))
                    .child(label.clone())
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.act(action.clone(), window, cx);
                        }),
                    )
            }));
        if let Some(action) = row.action.clone() {
            el = el
                .cursor_pointer()
                .hover(|s| s.bg(rgb(t.bg_hover)))
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                        cx.stop_propagation();
                        this.act(action.clone(), window, cx);
                    }),
                );
        }
        el.into_any_element()
    }

    /// Back, the session's name, Fit, Auto layout, zoom, what needs you, and
    /// Close.
    fn render_toolbar(
        &self,
        graph: &StudioGraph,
        view: View,
        t: &ThemeColors,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let name = graph
            .node(AGENT)
            .map(|n| n.title.clone())
            .unwrap_or_default();
        let asks = graph.attention().len();
        let left = h_flex()
            .gap(px(6.0))
            .items_center()
            .when(!self.history.is_empty(), |bar| {
                bar.child(
                    toolbar_button("studio-back", "← Back", t, cx)
                        .on_click(cx.listener(|this, _, _, cx| this.back(cx))),
                )
            })
            .child(
                h_flex()
                    .gap(px(6.0))
                    .items_center()
                    .px(px(10.0))
                    .py(px(3.0))
                    .rounded(px(4.0))
                    .bg(rgb(t.bg_secondary))
                    .border_1()
                    .border_color(rgb(t.border))
                    .child(
                        svg()
                            .path("icons/network.svg")
                            .size(px(13.0))
                            .text_color(rgb(t.button_primary_bg)),
                    )
                    .child(
                        div()
                            .text_size(ui_text_md(cx))
                            .font_weight(FontWeight::SEMIBOLD)
                            .text_color(rgb(t.text_primary))
                            .child(format!("Studio · {name}")),
                    ),
            )
            .when(asks > 0, |bar| {
                bar.child(
                    div()
                        .px(px(8.0))
                        .py(px(3.0))
                        .rounded(px(10.0))
                        .bg(with_alpha(t.error, 0.18))
                        .text_size(ui_text_ms(cx))
                        .text_color(rgb(t.error))
                        .child(format!(
                            "{asks} need{} you",
                            if asks == 1 { "s" } else { "" }
                        )),
                )
            })
            .child(
                toolbar_button("studio-fit", "Fit", t, cx)
                    .on_click(cx.listener(|this, _, _, cx| this.fit(cx))),
            )
            .child(
                toolbar_button("studio-auto", "Auto layout", t, cx)
                    .on_click(cx.listener(|this, _, _, cx| this.auto_layout(cx))),
            )
            .child(muted(format!("{:.0}%", view.zoom * 100.0), t, cx))
            .children(self.reading.then(|| muted("reading…", t, cx)))
            .children(self.error.clone().map(|e| {
                div()
                    .max_w(px(360.0))
                    .truncate()
                    .text_size(ui_text_sm(cx))
                    .text_color(rgb(t.warning))
                    .child(e)
            }));

        h_flex()
            .absolute()
            .top(px(10.0))
            .left(px(10.0))
            .right(px(10.0))
            .justify_between()
            .items_center()
            // Clicks here are for the toolbar, not a pan of the canvas.
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(left)
            .child(
                h_flex()
                    .gap(px(6.0))
                    .items_center()
                    .child(muted(
                        "Drag to move · scroll to pan · ⌘/Ctrl-scroll to zoom · Esc to close",
                        t,
                        cx,
                    ))
                    .child(
                        toolbar_button("studio-close", "Close", t, cx)
                            .on_click(cx.listener(|_, _, _, cx| cx.emit(AgentStudioEvent::Close))),
                    ),
            )
            .into_any_element()
    }

    /// Every kind with its colour; clicking one hides or shows it. The agent
    /// and what needs you always show. A kind with nothing in it is greyed
    /// out, and says on hover what would appear.
    fn render_legend(
        &self,
        full: &StudioGraph,
        graph: &StudioGraph,
        t: &ThemeColors,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let empty = full.empty_kinds();
        let mut kinds: Vec<NodeKind> = graph
            .nodes
            .iter()
            .filter(|n| !n.empty)
            .map(|n| n.kind)
            .chain(self.hidden.iter().copied())
            .chain(empty.iter().map(|(k, _)| *k))
            .collect();
        kinds.sort();
        kinds.dedup();
        let mut legend = h_flex().gap(px(4.0)).flex_wrap().items_center();
        for kind in kinds {
            let note = empty
                .iter()
                .find(|(k, _)| *k == kind)
                .map(|(_, note)| note.clone());
            let is_empty = note.is_some();
            let hidden = self.hidden.contains(&kind);
            let color = if is_empty {
                t.border
            } else {
                kind_color(kind, t)
            };
            let mut chip = div()
                .id(SharedString::from(format!("studio-legend-{kind:?}")))
                .flex()
                .items_center()
                .gap(px(5.0))
                .px(px(7.0))
                .py(px(2.0))
                .rounded(px(10.0))
                .border_1()
                .border_color(rgb(t.border))
                .bg(rgb(if is_empty {
                    t.bg_primary
                } else {
                    t.bg_secondary
                }))
                .when(hidden || is_empty, |d| d.opacity(0.5))
                .child(div().size(px(7.0)).rounded_full().bg(rgb(color)))
                .child(
                    div()
                        .text_size(ui_text_sm(cx))
                        .text_color(rgb(if is_empty {
                            t.text_muted
                        } else {
                            t.text_secondary
                        }))
                        .when(hidden, |d| d.line_through())
                        .child(kind.label()),
                );
            if let Some(note) = note {
                chip = chip.tooltip(move |window, cx| {
                    gpui_component::tooltip::Tooltip::new(note.clone()).build(window, cx)
                });
            } else if kind.hideable() {
                chip = chip
                    .cursor_pointer()
                    .hover(|s| s.bg(rgb(t.bg_hover)))
                    .on_click(cx.listener(move |this, _, _, cx| this.toggle_kind(kind, cx)));
            }
            legend = legend.child(chip);
        }
        if !empty.is_empty() {
            legend = legend.child(
                toolbar_button(
                    "studio-empty-toggle",
                    if self.show_empty {
                        "Hide empty"
                    } else {
                        "Show empty"
                    },
                    t,
                    cx,
                )
                .on_click(cx.listener(|this, _, _, cx| this.toggle_empty(cx))),
            );
        }
        div()
            .absolute()
            .bottom(px(10.0))
            .left(px(10.0))
            .right(px(10.0))
            .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
            .child(legend)
            .into_any_element()
    }

    /// The box an answer to the agent is typed in, at the bottom of the
    /// canvas while open.
    fn render_answer(&self, t: &ThemeColors, cx: &mut Context<Self>) -> Option<AnyElement> {
        let input = self.answer.clone()?;
        let question = collect_question(self, cx);
        Some(
            div()
                .absolute()
                .bottom(px(56.0))
                .left_0()
                .right_0()
                .flex()
                .justify_center()
                .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
                .child(
                    v_flex()
                        .w(px(560.0))
                        .gap(px(8.0))
                        .p(px(12.0))
                        .rounded(px(10.0))
                        .bg(rgb(t.bg_secondary))
                        .border_2()
                        .border_color(rgb(t.button_primary_bg))
                        .shadow_lg()
                        .child(
                            div()
                                .text_size(ui_text_sm(cx))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(t.text_muted))
                                .child(match &self.answer_to {
                                    super::AnswerTo::Agent => "ANSWER THE AGENT".to_string(),
                                    super::AnswerTo::RunNote => {
                                        "A NOTE FOR EVERY LATER WORKER".to_string()
                                    }
                                    super::AnswerTo::Worker(key) => {
                                        format!("MESSAGE THE AGENT ON {key}")
                                    }
                                    super::AnswerTo::WireframeChanges(_) => {
                                        "WHAT TO CHANGE IN THE WIREFRAME".to_string()
                                    }
                                }),
                        )
                        .children(question.map(|q| {
                            div()
                                .text_size(ui_text_ms(cx))
                                .text_color(rgb(t.text_primary))
                                .child(q)
                        }))
                        .child(
                            okena_ui::input::input_container(t, Some(true))
                                .on_key_down(cx.listener(|this, event: &KeyDownEvent, _, cx| {
                                    if event.keystroke.key == "enter" {
                                        cx.stop_propagation();
                                        this.submit_answer(cx);
                                    }
                                }))
                                .child(
                                    okena_ui::simple_input::SimpleInput::new(&input)
                                        .text_size(ui_text_md(cx)),
                                ),
                        )
                        .child(
                            h_flex()
                                .justify_end()
                                .gap(px(6.0))
                                .child(
                                    toolbar_button("studio-answer-cancel", "Cancel", t, cx)
                                        .on_click(cx.listener(|this, _, _, cx| {
                                            this.answer = None;
                                            cx.notify();
                                        })),
                                )
                                .child(
                                    toolbar_button(
                                        "studio-answer-send",
                                        if self.sending { "Sending…" } else { "Send" },
                                        t,
                                        cx,
                                    )
                                    .on_click(cx.listener(|this, _, _, cx| this.submit_answer(cx))),
                                ),
                        ),
                )
                .into_any_element(),
        )
    }

    /// A wireframe shown large over the canvas; a click anywhere closes it.
    fn render_lightbox(&self, t: &ThemeColors, cx: &mut Context<Self>) -> Option<AnyElement> {
        let key = self.lightbox.clone()?;
        let image = self.images.get(&key).and_then(|i| i.image.clone());
        let records = self.wireframe_records(cx);
        let (record, screen) = records.iter().find_map(|r| {
            r.screens
                .iter()
                .find(|s| okena_core::agent_studio::wireframe_image_key(&r.id, &s.name) == key)
                .map(|s| (r, s))
        })?;
        let jsx = screen.source.clone();
        // Every screen of the wireframe, to page through.
        let keys: Vec<String> = record
            .screens
            .iter()
            .filter(|s| s.image.is_some())
            .map(|s| okena_core::agent_studio::wireframe_image_key(&record.id, &s.name))
            .collect();
        let at = keys.iter().position(|k| *k == key).unwrap_or(0);
        let neighbour = |step: isize| {
            let n = keys.len() as isize;
            (n > 1).then(|| keys[((at as isize + step).rem_euclid(n)) as usize].clone())
        };
        use okena_core::agent_studio::StudioAction;
        let mut actions: Vec<(String, StudioAction)> = Vec::new();
        if let Some(prev) = neighbour(-1) {
            actions.push(("‹ Previous".into(), StudioAction::OpenWireframe(prev)));
        }
        if let Some(next) = neighbour(1) {
            actions.push(("Next ›".into(), StudioAction::OpenWireframe(next)));
        }
        if record.status != okena_core::wireframe::WireframeStatus::Approved {
            actions.push((
                "Approve".into(),
                StudioAction::ReviewWireframe {
                    id: record.id.clone(),
                    approve: true,
                },
            ));
        }
        actions.push((
            "Request changes".into(),
            StudioAction::ReviewWireframe {
                id: record.id.clone(),
                approve: false,
            },
        ));
        if screen.pen.is_some() || screen.source.is_some() {
            actions.push((
                "Open in OpenPencil".into(),
                StudioAction::OpenInPencil {
                    id: record.id.clone(),
                    screen: screen.name.clone(),
                },
            ));
        }
        let title = format!(
            "{} · {} · rev {} · {}",
            record.title,
            screen.title.clone().unwrap_or_else(|| screen.name.clone()),
            record.revision,
            record.status.label()
        );
        let buttons = h_flex()
            .gap(px(6.0))
            .children(actions.into_iter().enumerate().map(|(i, (label, action))| {
                div()
                    .id(SharedString::from(format!("studio-lightbox-btn-{i}")))
                    .px(px(10.0))
                    .py(px(4.0))
                    .rounded(px(5.0))
                    .bg(rgb(t.bg_secondary))
                    .border_1()
                    .border_color(rgb(t.border))
                    .text_color(rgb(t.text_primary))
                    .hover(|s| s.bg(rgb(t.bg_hover)))
                    .text_size(ui_text_sm(cx))
                    .cursor_pointer()
                    .child(label)
                    .on_mouse_down(
                        MouseButton::Left,
                        cx.listener(move |this, _: &MouseDownEvent, window, cx| {
                            cx.stop_propagation();
                            this.act(action.clone(), window, cx);
                        }),
                    )
            }));
        Some(
            v_flex()
                .id("studio-lightbox")
                .absolute()
                .inset_0()
                .p(px(36.0))
                .gap(px(10.0))
                .bg(with_alpha(0x000000, 0.72))
                .cursor_pointer()
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(|this, _, _, cx| {
                        cx.stop_propagation();
                        this.lightbox = None;
                        cx.notify();
                    }),
                )
                .child(
                    h_flex()
                        .gap(px(10.0))
                        .items_center()
                        .child(
                            div()
                                .text_size(ui_text_md(cx))
                                .font_weight(FontWeight::SEMIBOLD)
                                .text_color(rgb(0xffffff))
                                .child(title),
                        )
                        .children(jsx.map(|j| {
                            div()
                                .text_size(ui_text_sm(cx))
                                .text_color(rgb(0xcccccc))
                                .child(format!("drawn from {j}"))
                        }))
                        .child(div().flex_1())
                        .child(buttons)
                        .child(
                            div()
                                .text_size(ui_text_sm(cx))
                                .text_color(rgb(0xcccccc))
                                .child("· click or Esc to close"),
                        ),
                )
                .child(
                    div()
                        .flex_1()
                        .min_h_0()
                        .w_full()
                        .rounded(px(8.0))
                        .overflow_hidden()
                        .bg(rgb(t.bg_primary))
                        .flex()
                        .items_center()
                        .justify_center()
                        .child(match image {
                            Some(image) => img(image)
                                .size_full()
                                .object_fit(ObjectFit::Contain)
                                .into_any_element(),
                            None => muted("Loading…", t, cx).into_any_element(),
                        }),
                )
                .into_any_element(),
        )
    }
}

/// The agent's question, for the answer box.
fn collect_question(studio: &AgentStudio, cx: &App) -> Option<String> {
    match &studio.answer_to {
        super::AnswerTo::Agent => {}
        super::AnswerTo::RunNote | super::AnswerTo::WireframeChanges(_) => return None,
        super::AnswerTo::Worker(key) => {
            let session = studio.run.run.as_ref()?.ticket(key)?.session.clone()?;
            let input = studio.project_input(cx)?;
            return input.sessions.get(&session)?.question.clone();
        }
    }
    studio
        .ctx
        .workspace
        .read(cx)
        .project(&studio.project_id)
        .and_then(|p| p.agent.as_ref())
        .and_then(|a| a.question.clone())
}
