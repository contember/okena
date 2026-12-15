//! A task's wireframes in its detail: what its session waits on or draws,
//! with Approve and Review (the session's studio), and, with none, Create
//! wireframe — suggested when the task reads as UI work. The sending is
//! `views::wireframes`; see `docs/reference/wireframes.md`.

use super::HarnessPane;
use crate::theme::theme;
use crate::ui::tokens::ui_text_ms;
use crate::views::agent_session::AgentSessionInfo;
use gpui::prelude::*;
use gpui::*;
use gpui_component::{h_flex, v_flex};
use okena_core::tasks::Task;
use okena_core::wireframe::{CreateMode, CreateOffer, WireframeStatus};

impl HarnessPane {
    /// The WIREFRAMES part of a task's detail, or nothing when its session
    /// has none and none is to be offered.
    pub(super) fn render_task_wireframes(
        &self,
        task: &Task,
        info: &AgentSessionInfo,
        cx: &mut Context<Self>,
    ) -> Option<AnyElement> {
        let ws = self.workspace.read(cx);
        let session = info.project_id.clone();
        let records = crate::views::agent_studio::wireframe_records(ws, &session);
        let tickets = std::collections::HashMap::from([(task.display_key.clone(), task.clone())]);
        let detection =
            crate::views::agent_studio::wireframe_detection(ws, &session, None, &tickets, info);
        let offer = okena_core::wireframe::offer(&records, &detection, info.closed());
        if records.is_empty() && offer == CreateOffer::None {
            return None;
        }
        let t = theme(cx);
        let mut out = v_flex()
            .gap(px(6.0))
            .child(self.detail_label("WIREFRAMES", cx));
        for record in &records {
            let mut facts = vec![
                record.status.label().to_string(),
                format!("rev {}", record.revision),
            ];
            match record.screens.len() {
                0 => {}
                1 => facts.push("1 screen".into()),
                n => facts.push(format!("{n} screens")),
            }
            let tone = match record.status {
                WireframeStatus::InReview => t.warning,
                WireframeStatus::Approved => t.success,
                _ => t.text_secondary,
            };
            let mut row = h_flex()
                .gap(px(8.0))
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
                        .text_size(ui_text_ms(cx))
                        .text_color(rgb(tone))
                        .child(facts.join(" · ")),
                );
            let reviewable = !record.screens.is_empty() || record.made_on.is_some();
            if reviewable && record.status != WireframeStatus::Approved {
                let r = record.clone();
                let session = session.clone();
                row = row.child(self.small_button(
                    "task-wf-approve",
                    "Approve",
                    cx.listener(move |this, _, _, cx| {
                        let Ok((client, ids)) = crate::views::host_route::route(
                            &this.client,
                            std::slice::from_ref(&session),
                            cx,
                        ) else {
                            return;
                        };
                        let owner = ids.into_iter().next().unwrap_or_default();
                        let this = cx.entity().downgrade();
                        crate::views::wireframes::review(
                            &client,
                            owner,
                            &r,
                            true,
                            "",
                            move |cx| {
                                let _ = this.update(cx, |_, cx| cx.notify());
                            },
                            cx,
                        );
                    }),
                    cx,
                ));
            }
            let session = session.clone();
            row = row.child(self.small_button(
                "task-wf-review",
                "Review",
                cx.listener(move |this, _, _, cx| {
                    let project_id = session.clone();
                    this.request_broker.update(cx, |broker, cx| {
                        broker.push_overlay_request(
                            okena_workspace::requests::OverlayRequest::AgentStudio {
                                project_id,
                                for_change: false,
                            },
                            cx,
                        );
                    });
                }),
                cx,
            ));
            out = out.child(row);
        }
        if records.is_empty() {
            if let CreateOffer::Suggested(reasons) = &offer {
                out = out.child(
                    div()
                        .text_size(ui_text_ms(cx))
                        .text_color(rgb(t.text_secondary))
                        .child(format!("A wireframe is suggested: {}.", reasons.join(", "))),
                );
            }
            let mut buttons = h_flex().gap(px(8.0));
            for (id, label, mode) in [
                ("task-wf-agent", "Ask its agent", CreateMode::Agent),
                ("task-wf-new", "New wireframe agent", CreateMode::NewAgent),
            ] {
                let session = session.clone();
                buttons = buttons.child(self.small_button(
                    id,
                    label,
                    cx.listener(move |this, _, _, cx| {
                        let Ok((client, ids)) = crate::views::host_route::route(
                            &this.client,
                            std::slice::from_ref(&session),
                            cx,
                        ) else {
                            return;
                        };
                        let owner = ids.into_iter().next().unwrap_or_default();
                        let this = cx.entity().downgrade();
                        crate::views::wireframes::create(
                            &client,
                            owner,
                            mode,
                            move |cx| {
                                let _ = this.update(cx, |_, cx| cx.notify());
                            },
                            cx,
                        );
                    }),
                    cx,
                ));
            }
            out = out.child(buttons);
        }
        Some(out.into_any_element())
    }
}
