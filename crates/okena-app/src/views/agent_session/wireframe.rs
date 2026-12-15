//! The WIREFRAMES section of the session panel: each wireframe the session
//! waits on or draws (status, revision, screens) with Approve, Review (the
//! studio, where it is seen large and changes are asked for) and Add to
//! Linear; with none, the Create wireframe offer, suggested when the work
//! looks like UI. The sending is `views::wireframes`; what is offered is
//! `okena_core::wireframe::offer`. See `docs/reference/wireframes.md`.

use super::{AgentSessionInfo, AgentSessionPanel};
use crate::theme::{theme, with_alpha};
use crate::ui::tokens::ui_text_ms;
use gpui::prelude::*;
use gpui::*;
use gpui_component::{h_flex, v_flex};
use okena_core::wireframe::{CreateMode, CreateOffer, WireframeRecord, WireframeStatus};

impl AgentSessionPanel {
    fn wireframe_owner(&self) -> String {
        okena_transport::client::strip_prefix(&self.project_id, self.client.connection_id())
    }

    fn wireframe_after(&self, cx: &mut Context<Self>) -> impl FnOnce(&mut App) + 'static {
        let this = cx.entity().downgrade();
        move |cx| {
            let _ = this.update(cx, |_, cx| cx.notify());
        }
    }

    fn create_wireframe(&mut self, mode: CreateMode, cx: &mut Context<Self>) {
        let after = self.wireframe_after(cx);
        crate::views::wireframes::create(&self.client, self.wireframe_owner(), mode, after, cx);
    }

    /// The section, or nothing when there is no wireframe and none to offer.
    pub(super) fn render_wireframes(
        &self,
        info: &AgentSessionInfo,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let ws = self.workspace.read(cx);
        let records = crate::views::agent_studio::wireframe_records(ws, &self.project_id);
        let detection = crate::views::agent_studio::wireframe_detection(
            ws,
            &self.project_id,
            None,
            &Default::default(),
            info,
        );
        let offer = okena_core::wireframe::offer(&records, &detection, info.closed());
        if records.is_empty() && offer == CreateOffer::None {
            return None;
        }
        let t = theme(cx);
        let mut body = v_flex().w_full().gap(px(6.0)).child(self.section_heading(
            "WIREFRAMES",
            Some(records.len()),
            cx,
        ));
        for (i, record) in records.iter().enumerate() {
            body = body.child(self.wireframe_row(i, record, cx));
        }
        let reasons = match &offer {
            CreateOffer::Suggested(reasons) => Some(reasons.join(", ")),
            _ => None,
        };
        if offer != CreateOffer::None {
            if let Some(reasons) = reasons {
                body = body.child(
                    div()
                        .text_size(ui_text_ms(cx))
                        .text_color(rgb(t.text_secondary))
                        .child(format!("A wireframe is suggested: {reasons}.")),
                );
            }
            let mut buttons =
                h_flex()
                    .gap(px(6.0))
                    .flex_wrap()
                    .child(
                        self.pill_button(
                            "wf-create-agent",
                            None,
                            "Ask this agent",
                            t.text_secondary,
                            false,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.create_wireframe(CreateMode::Agent, cx)
                        })),
                    )
                    .child(
                        self.pill_button(
                            "wf-create-new",
                            None,
                            "New wireframe agent",
                            t.text_secondary,
                            false,
                            cx,
                        )
                        .on_click(cx.listener(|this, _, _, cx| {
                            this.create_wireframe(CreateMode::NewAgent, cx)
                        })),
                    );
            if self.client.connection_id() != okena_transport::client::LOCAL_DAEMON_CONNECTION_ID {
                buttons = buttons.child(
                    self.pill_button(
                        "wf-create-here",
                        None,
                        "Draw on this desktop",
                        t.text_secondary,
                        false,
                        cx,
                    )
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.create_wireframe(CreateMode::Elsewhere, cx)
                    })),
                );
            }
            body = body.child(buttons);
        }
        Some(body.into_any_element())
    }

    fn wireframe_row(
        &self,
        index: usize,
        record: &WireframeRecord,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let tone = match record.status {
            WireframeStatus::Draft => t.text_muted,
            WireframeStatus::InReview => t.warning,
            WireframeStatus::ChangesRequested => t.term_blue,
            WireframeStatus::Approved => t.success,
        };
        let mut facts = vec![format!("rev {}", record.revision)];
        facts.push(match record.screens.len() {
            0 => match &record.made_on {
                Some(on) => format!("being drawn on {on}"),
                None => "being drawn".to_string(),
            },
            1 => "1 screen".into(),
            n => format!("{n} screens"),
        });
        let shared = record.shared_now();
        if !shared.is_empty() {
            facts.push(format!("on {}", shared.join(", ")));
        }
        let mut buttons = h_flex().gap(px(6.0)).flex_wrap();
        let reviewable = !record.screens.is_empty() || record.made_on.is_some();
        if reviewable && record.status != WireframeStatus::Approved {
            let r = record.clone();
            buttons = buttons.child(
                self.pill_button(("wf-approve", index), None, "Approve", t.success, true, cx)
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let after = this.wireframe_after(cx);
                        crate::views::wireframes::review(
                            &this.client,
                            this.wireframe_owner(),
                            &r,
                            true,
                            "",
                            after,
                            cx,
                        );
                    })),
            );
        }
        buttons = buttons.child(
            self.pill_button(
                ("wf-review", index),
                None,
                "Review",
                t.text_secondary,
                false,
                cx,
            )
            .on_click(cx.listener(|this, _, _, cx| this.open_studio(false, cx))),
        );
        if record.screens.iter().any(|s| s.image.is_some()) {
            let id = record.id.clone();
            buttons = buttons.child(
                self.pill_button(
                    ("wf-share", index),
                    None,
                    "Add to Linear",
                    t.text_secondary,
                    false,
                    cx,
                )
                .on_click(cx.listener(move |this, _, _, cx| {
                    let after = this.wireframe_after(cx);
                    crate::views::wireframes::share(
                        &this.client,
                        this.wireframe_owner(),
                        id.clone(),
                        after,
                        cx,
                    );
                })),
            );
        }
        v_flex()
            .w_full()
            .gap(px(4.0))
            .child(
                h_flex()
                    .w_full()
                    .gap(px(6.0))
                    .items_center()
                    .child(
                        div()
                            .flex_1()
                            .min_w_0()
                            .truncate()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(t.text_primary))
                            .child(record.title.clone()),
                    )
                    .child(
                        div()
                            .flex_shrink_0()
                            .px(px(6.0))
                            .rounded(px(8.0))
                            .bg(with_alpha(tone, 0.16))
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(tone))
                            .child(record.status.label()),
                    ),
            )
            .child(
                div()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(facts.join(" · ")),
            )
            .child(buttons)
            .into_any_element()
    }
}
