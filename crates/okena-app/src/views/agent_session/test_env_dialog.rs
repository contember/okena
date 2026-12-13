//! The Start a test environment dialog: what a session's checkouts can start,
//! in one place. Backend and Where, one line on what the choice does, one
//! button saying exactly that, the choice's requirements, and where the
//! config comes from. Opened from the session panel's TEST ENVIRONMENT
//! section and its floating summary (`ProjectOverlayKind::TestEnvStart`),
//! shown by the `OverlayManager`. Closes once a start succeeds; the new
//! environment then shows in the panel. `docs/reference/test-environments.md`.

use super::test_env::{
    Offer, StatusReply, error_line, fetch_status, field, local_id, localize_summary, machine_label,
    modes_of, note, note_points, repo_name, requirement_row, requirements_for, segment, segmented,
    source_text, spinner, start_label, text_link, tilde,
};
use crate::keybindings::Cancel;
use crate::theme::theme;
use crate::ui::tokens::{ui_text, ui_text_ms};
use gpui::prelude::*;
use gpui::*;
use gpui_component::{h_flex, v_flex};
use okena_core::api::ActionRequest;
use okena_core::test_env::{LOCAL_BACKEND, PREVIEW_MODE, Source, Target};
use okena_ui::modal::{modal_backdrop, modal_content};
use std::collections::{HashMap, HashSet};
use std::time::Duration;

/// How often the dialog asks again while okena detects.
const POLL: Duration = Duration::from_secs(3);

/// What the dialog tells the overlay manager.
#[derive(Clone)]
pub enum TestEnvDialogEvent {
    /// Closed, or a start went through.
    Close,
    /// Show okena's detection session.
    OpenProject(String),
}

impl okena_ui::overlay::CloseEvent for TestEnvDialogEvent {
    fn is_close(&self) -> bool {
        true
    }
}

impl EventEmitter<TestEnvDialogEvent> for TestEnvDialog {}

pub struct TestEnvDialog {
    client: okena_transport::remote_action::RemoteActionClient,
    /// The session, as this client knows it.
    project_id: String,
    /// "Start a test environment · <session>".
    title: String,
    /// Where "this machine" is, for the Where choice.
    machine: String,
    offers: Option<Result<Vec<Offer>, String>>,
    /// The backend picked per checkout.
    picked: HashMap<String, String>,
    /// Where to start, per checkout.
    target: HashMap<String, Target>,
    /// Checkouts whose config is shown.
    config_open: HashSet<String>,
    /// Why the last start of a checkout failed.
    errors: HashMap<String, String>,
    busy: bool,
    polling: bool,
    focus_handle: FocusHandle,
    focused: bool,
}

okena_ui::impl_focusable!(TestEnvDialog);

/// The dialog's title: the session's name after the action.
pub(super) fn dialog_title(name: Option<&str>) -> String {
    match name.map(str::trim).filter(|n| !n.is_empty()) {
        Some(name) => format!("Start a test environment \u{b7} {name}"),
        None => "Start a test environment".to_string(),
    }
}

impl TestEnvDialog {
    pub fn new(
        client: okena_transport::remote_action::RemoteActionClient,
        workspace: &Entity<crate::workspace::state::Workspace>,
        project_id: String,
        cx: &mut Context<Self>,
    ) -> Self {
        let (name, host) = {
            let ws = workspace.read(cx);
            let name = ws.project(&project_id).map(|p| p.name.clone());
            let host = ws.remote_snapshot(&project_id).and_then(|s| s.host.clone());
            (name, host)
        };
        let mut dialog = Self {
            client,
            project_id,
            title: dialog_title(name.as_deref()),
            machine: machine_label(host.as_deref()),
            offers: None,
            picked: HashMap::new(),
            target: HashMap::new(),
            config_open: HashSet::new(),
            errors: HashMap::new(),
            busy: false,
            polling: false,
            focus_handle: cx.focus_handle(),
            focused: false,
        };
        dialog.fetch(false, cx);
        dialog
    }

    fn daemon_id(&self) -> String {
        okena_transport::client::strip_prefix(&self.project_id, self.client.connection_id())
    }

    fn close(&mut self, cx: &mut Context<Self>) {
        cx.emit(TestEnvDialogEvent::Close);
    }

    /// Ask what the checkouts offer; again every few seconds while okena
    /// detects one.
    fn fetch(&mut self, refresh: bool, cx: &mut Context<Self>) {
        let client = self.client.clone();
        let project_id = self.daemon_id();
        cx.spawn(async move |this, cx| {
            let result: Result<StatusReply, String> =
                crate::blocking::unblock(move || fetch_status(&client, project_id, refresh)).await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    this.offers = Some(result.map(|reply| reply.checkouts));
                    this.schedule_poll(cx);
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn schedule_poll(&mut self, cx: &mut Context<Self>) {
        let detecting =
            matches!(&self.offers, Some(Ok(list)) if list.iter().any(|o| o.detecting.is_some()));
        if self.polling || !detecting {
            return;
        }
        self.polling = true;
        cx.spawn(async move |this, cx| {
            cx.background_executor().timer(POLL).await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    this.polling = false;
                    this.fetch(false, cx);
                });
            });
        })
        .detach();
    }

    /// Send an action; `done` runs with its answer on success.
    fn post(
        &mut self,
        action: ActionRequest,
        checkout_id: String,
        failure: &'static str,
        done: impl FnOnce(&mut Self, serde_json::Value, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) {
        if self.busy {
            return;
        }
        self.busy = true;
        self.errors.remove(&checkout_id);
        cx.notify();
        let client = self.client.clone();
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || client.post_action(action)).await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    this.busy = false;
                    match result {
                        Ok(value) => done(this, value.unwrap_or_default(), cx),
                        Err(error) => {
                            this.errors
                                .insert(checkout_id, format!("{failure}: {error}"));
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn start(
        &mut self,
        checkout_id: String,
        backend: Option<String>,
        target: Target,
        cx: &mut Context<Self>,
    ) {
        let action = ActionRequest::TestEnvStart {
            project_id: self.daemon_id(),
            checkout_id: Some(checkout_id.clone()),
            backend,
            target,
        };
        self.post(
            action,
            checkout_id,
            "Could not start the test environment",
            |this, _, cx| this.close(cx),
            cx,
        );
    }

    fn detect(&mut self, checkout_id: String, cx: &mut Context<Self>) {
        let action = ActionRequest::TestEnvDetect {
            project_id: self.daemon_id(),
            checkout_id: Some(checkout_id.clone()),
            start: false,
            backend: None,
        };
        self.post(
            action,
            checkout_id,
            "Could not open okena's detection session",
            |this, value, cx| {
                crate::views::panels::toast::ToastManager::success(
                    format!(
                        "Detecting in \u{201c}{}\u{201d}",
                        value["name"].as_str().unwrap_or("a new session")
                    ),
                    cx,
                );
                this.fetch(false, cx);
            },
            cx,
        );
    }

    fn save(&mut self, checkout_id: String, cx: &mut Context<Self>) {
        let action = ActionRequest::TestEnvSave {
            project_id: self.daemon_id(),
            checkout_id: Some(checkout_id.clone()),
        };
        self.post(
            action,
            checkout_id,
            "Could not write okena.yaml",
            |this, value, cx| {
                crate::views::panels::toast::ToastManager::success(
                    format!("Wrote {}", value["path"].as_str().unwrap_or("okena.yaml")),
                    cx,
                );
                this.fetch(false, cx);
            },
            cx,
        );
    }

    /// okena's detection session at work on a checkout's repository.
    fn render_detecting(&self, offer: &Offer, cx: &mut Context<Self>) -> Option<AnyElement> {
        let detecting = offer.detecting.as_ref()?;
        let t = theme(cx);
        let session = local_id(&self.project_id, &self.daemon_id(), &detecting.session_id);
        Some(
            h_flex()
                .w_full()
                .min_w_0()
                .items_center()
                .gap(px(8.0))
                .px(px(8.0))
                .py(px(6.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(rgb(t.border))
                .child(spinner(cx))
                .child(
                    div()
                        .flex_1()
                        .min_w_0()
                        .truncate()
                        .text_size(ui_text_ms(cx))
                        .text_color(rgb(t.text_primary))
                        .child(format!(
                            "Working out how to run {}\u{2026}",
                            repo_name(offer)
                        )),
                )
                .child(text_link(
                    format!("test-env-dialog-open-detect-{}", offer.checkout_id),
                    "Open session",
                    cx,
                    cx.listener(move |_, _, _, cx| {
                        cx.emit(TestEnvDialogEvent::OpenProject(session.clone()));
                    }),
                ))
                .into_any_element(),
        )
    }

    /// One checkout: detection, the choices, the button, the config line.
    fn render_offer(&self, offer: &Offer, several: bool, cx: &mut Context<Self>) -> AnyElement {
        let mut col = v_flex().w_full().min_w_0().gap(px(12.0));
        if let Some(error) = &offer.error {
            return col
                .child(error_line(
                    format!("The test_env config does not read: {error}"),
                    cx,
                ))
                .child(self.render_config_line(offer, cx))
                .into_any_element();
        }
        col = col.children(self.render_detecting(offer, cx));
        let machine = self.machine.clone();
        col = col.child(self.render_start_group(offer, several, &machine, cx));
        col.child(self.render_config_line(offer, cx))
            .into_any_element()
    }

    /// Backend, Where, the button, and what the choice needs.
    fn render_start_group(
        &self,
        offer: &Offer,
        several: bool,
        machine: &str,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        let id = offer.checkout_id.clone();
        let busy = self.busy;
        let modes = modes_of(offer);
        let target = if offer.preview {
            self.target.get(&id).copied().unwrap_or(Target::Machine)
        } else {
            Target::Machine
        };
        let picked = self
            .picked
            .get(&id)
            .filter(|p| modes.iter().any(|m| &m.name == *p))
            .cloned()
            .or_else(|| offer.default_backend.clone())
            .or_else(|| modes.first().map(|m| m.name.clone()));

        let mut group = v_flex().w_full().min_w_0().gap(px(10.0));
        if several {
            group = group.child(
                div()
                    .text_size(ui_text_ms(cx))
                    .font_weight(FontWeight::SEMIBOLD)
                    .text_color(rgb(t.text_primary))
                    .child(offer.name.clone()),
            );
        }

        // Backend: the config's modes.
        let preview = target == Target::Preview;
        if modes.len() > 1 {
            let mut row = segmented(cx);
            for mode in &modes {
                let selected = !preview && picked.as_deref() == Some(mode.name.as_str());
                let mut seg = segment(
                    format!("test-env-mode-{id}-{}", mode.name),
                    &if mode.label.is_empty() {
                        okena_core::test_env::mode_label(&mode.name)
                    } else {
                        mode.label.clone()
                    },
                    selected,
                    !preview,
                    cx,
                );
                if !preview {
                    let (checkout, choice) = (id.clone(), mode.name.clone());
                    seg = seg.on_click(cx.listener(move |this, _, _, cx| {
                        this.picked.insert(checkout.clone(), choice.clone());
                        cx.notify();
                    }));
                }
                if let Some(tip) = mode.description.clone() {
                    seg = seg.tooltip(move |window, cx| {
                        gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                    });
                }
                row = row.child(seg);
            }
            group = group.child(field("Backend", row.into_any_element(), cx));
        }

        // Where: this machine, or a preview deployment.
        if offer.preview {
            let mut row = segmented(cx);
            for (choice, label) in [
                (Target::Machine, machine.to_string()),
                (Target::Preview, "Preview deployment".to_string()),
            ] {
                let checkout = id.clone();
                row = row.child(
                    segment(
                        format!("test-env-where-{id}-{choice:?}"),
                        &label,
                        target == choice,
                        true,
                        cx,
                    )
                    .on_click(cx.listener(move |this, _, _, cx| {
                        this.target.insert(checkout.clone(), choice);
                        cx.notify();
                    })),
                );
            }
            group = group.child(field("Where", row.into_any_element(), cx));
        }

        // One line on what the choice does.
        let explain = if preview {
            offer.preview_summary.clone().unwrap_or_else(|| {
                "Deploys this branch's pull request; the link appears when the deploy finishes"
                    .to_string()
            })
        } else if offer.source.is_none() {
            "okena doesn't know how to run this yet. It opens a short detection session \
             (not this agent), then starts the dev server when that is done."
                .to_string()
        } else {
            modes
                .iter()
                .find(|m| Some(&m.name) == picked.as_ref())
                .map(|m| localize_summary(&m.summary, machine))
                .unwrap_or_default()
        };
        if !explain.trim().is_empty() {
            group = group.child(note(explain, cx));
        }

        // The one button.
        let label = start_label(target, offer, busy);
        let (checkout, backend) = (id.clone(), picked.clone());
        group = group.child(
            div()
                .id(SharedString::from(format!("test-env-start-{id}")))
                .w_full()
                .flex()
                .justify_center()
                .py(px(5.0))
                .rounded(px(4.0))
                .when(!busy, |el| el.cursor_pointer())
                .bg(rgb(t.button_primary_bg))
                .hover(|s| s.bg(rgb(t.button_primary_hover)))
                .text_size(ui_text_ms(cx))
                .font_weight(FontWeight::MEDIUM)
                .text_color(rgb(t.button_primary_fg))
                .child(label)
                .on_click(cx.listener(move |this, _, _, cx| match target {
                    Target::Preview => this.start(checkout.clone(), None, Target::Preview, cx),
                    Target::Machine => {
                        this.start(checkout.clone(), backend.clone(), Target::Machine, cx)
                    }
                })),
        );

        if let Some(error) = self.errors.get(&id) {
            group = group.child(error_line(error.clone(), cx));
        }

        // What the choice needs from the machine.
        let mode = if preview {
            PREVIEW_MODE.to_string()
        } else {
            picked.clone().unwrap_or_else(|| LOCAL_BACKEND.to_string())
        };
        let needs = requirements_for(offer, &mode);
        if !needs.is_empty() {
            let mut list = v_flex().w_full().min_w_0().gap(px(3.0));
            for (i, need) in needs.into_iter().enumerate() {
                list = list.child(requirement_row(need, &format!("{id}-{mode}-{i}"), cx));
            }
            group = group.child(list);
        }
        if let Some(notes) = offer.notes.as_deref() {
            let points = note_points(notes);
            if !points.is_empty() {
                let mut list = v_flex().w_full().min_w_0().gap(px(2.0));
                for point in points {
                    list = list.child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_start()
                            .gap(px(6.0))
                            .text_size(px(11.0))
                            .text_color(rgb(t.text_muted))
                            .child(div().flex_shrink_0().child("\u{2022}"))
                            .child(div().flex_1().min_w_0().child(point)),
                    );
                }
                group = group.child(list);
            }
        }
        group.into_any_element()
    }

    /// "Config: detected by okena · Re-detect · Save to okena.yaml · View",
    /// and the config itself when View is open.
    fn render_config_line(&self, offer: &Offer, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let id = offer.checkout_id.clone();
        let sep = || {
            div()
                .flex_shrink_0()
                .text_size(px(11.0))
                .text_color(rgb(t.text_muted))
                .child("\u{b7}")
        };
        let source_tip = match (offer.source, offer.verified.is_empty()) {
            (Some(Source::Proposed), false) => Some(format!(
                "okena's detection session saw it work: {}",
                offer.verified.join(", ")
            )),
            (Some(Source::Proposed), true) => {
                Some("Written by okena's detection session for this repository".to_string())
            }
            (Some(Source::Config), _) => Some("test_env: in the checkout's okena.yaml".to_string()),
            _ => None,
        };
        let mut line = h_flex()
            .w_full()
            .min_w_0()
            .flex_wrap()
            .items_center()
            .gap(px(4.0))
            .child(
                div()
                    .id(SharedString::from(format!("test-env-source-{id}")))
                    .flex_shrink_0()
                    .text_size(px(11.0))
                    .text_color(rgb(t.text_muted))
                    .child(format!("Config: {}", source_text(offer)))
                    .when_some(source_tip, |el, tip| {
                        el.tooltip(move |window, cx| {
                            gpui_component::tooltip::Tooltip::new(tip.clone()).build(window, cx)
                        })
                    }),
            );
        if offer.detecting.is_none() && offer.source != Some(Source::Config) {
            let checkout = id.clone();
            line = line.child(sep()).child(text_link(
                format!("test-env-detect-{id}"),
                if offer.source.is_none() {
                    "Detect"
                } else {
                    "Re-detect"
                },
                cx,
                cx.listener(move |this, _, _, cx| this.detect(checkout.clone(), cx)),
            ));
        }
        if offer.source == Some(Source::Proposed) {
            let checkout = id.clone();
            line = line.child(sep()).child(text_link(
                format!("test-env-save-{id}"),
                "Save to okena.yaml",
                cx,
                cx.listener(move |this, _, _, cx| this.save(checkout.clone(), cx)),
            ));
        }
        let config = offer.config.clone().filter(|c| !c.yaml.trim().is_empty());
        let shown = self.config_open.contains(&id);
        if config.is_some() {
            let checkout = id.clone();
            line = line.child(sep()).child(text_link(
                format!("test-env-view-{id}"),
                if shown { "Hide" } else { "View" },
                cx,
                cx.listener(move |this, _, _, cx| {
                    if !this.config_open.remove(&checkout) {
                        this.config_open.insert(checkout.clone());
                    }
                    cx.notify();
                }),
            ));
        }
        let mut col = v_flex().w_full().min_w_0().gap(px(4.0)).child(line);
        if let (true, Some(config)) = (shown, config) {
            if let Some(path) = &config.path {
                col = col.child(
                    div()
                        .w_full()
                        .min_w_0()
                        .truncate()
                        .text_size(px(11.0))
                        .text_color(rgb(t.text_muted))
                        .child(tilde(path)),
                );
            }
            col = col.child(
                div()
                    .id(SharedString::from(format!("test-env-yaml-{id}")))
                    .w_full()
                    .max_h(px(260.0))
                    .overflow_y_scroll()
                    .p(px(8.0))
                    .rounded(px(4.0))
                    .bg(rgb(t.bg_secondary))
                    .border_1()
                    .border_color(rgb(t.border))
                    .font_family("monospace")
                    .text_size(px(11.0))
                    .text_color(rgb(t.text_secondary))
                    .child(config.yaml),
            );
        }
        col.into_any_element()
    }
}

impl Render for TestEnvDialog {
    fn render(&mut self, window: &mut Window, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        if !self.focused {
            self.focused = true;
            window.focus(&self.focus_handle, cx);
        }
        let mut body = v_flex()
            .id("test-env-dialog-body")
            .w_full()
            .min_w_0()
            .max_h(px(560.0))
            .overflow_y_scroll()
            .px(px(16.0))
            .py(px(12.0))
            .gap(px(16.0));
        match self.offers.clone() {
            None => body = body.child(note("Reading how this checkout runs\u{2026}", cx)),
            Some(Err(error)) if super::is_older_daemon(&error) => {
                body = body.child(note(super::OLDER_DAEMON, cx));
            }
            Some(Err(error)) => {
                body = body.child(error_line(
                    format!("Test environments unavailable: {error}"),
                    cx,
                ));
            }
            Some(Ok(offers)) if offers.is_empty() => {
                body = body.child(note("This session has no checkout to start one in.", cx));
            }
            Some(Ok(offers)) => {
                let several = offers.len() > 1;
                for offer in &offers {
                    body = body.child(self.render_offer(offer, several, cx));
                }
            }
        }

        modal_backdrop("test-env-dialog-backdrop", &t)
            .track_focus(&self.focus_handle)
            .key_context("TestEnvDialog")
            .items_start()
            .pt(px(80.0))
            .on_action(cx.listener(|this, _: &Cancel, _, cx| this.close(cx)))
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| this.close(cx)),
            )
            .child(
                modal_content("test-env-dialog", &t)
                    .w(px(440.0))
                    .max_w(relative(0.92))
                    .child(
                        h_flex()
                            .w_full()
                            .min_w_0()
                            .items_center()
                            .gap(px(8.0))
                            .px(px(16.0))
                            .py(px(12.0))
                            .border_b_1()
                            .border_color(rgb(t.border))
                            .child(
                                div()
                                    .flex_1()
                                    .min_w_0()
                                    .truncate()
                                    .text_size(ui_text(14.0, cx))
                                    .font_weight(FontWeight::SEMIBOLD)
                                    .text_color(rgb(t.text_primary))
                                    .child(self.title.clone()),
                            )
                            .child(
                                div()
                                    .id("test-env-dialog-close")
                                    .flex_shrink_0()
                                    .cursor_pointer()
                                    .size(px(24.0))
                                    .flex()
                                    .items_center()
                                    .justify_center()
                                    .rounded(px(4.0))
                                    .hover(|s| s.bg(rgb(t.bg_hover)))
                                    .text_color(rgb(t.text_secondary))
                                    .child("\u{2715}")
                                    .on_click(cx.listener(|this, _, _, cx| this.close(cx))),
                            ),
                    )
                    .child(body),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::dialog_title;

    #[test]
    fn the_title_names_the_session() {
        assert_eq!(
            dialog_title(Some("UI Component library")),
            "Start a test environment \u{b7} UI Component library"
        );
        assert_eq!(dialog_title(Some("  ")), "Start a test environment");
        assert_eq!(dialog_title(None), "Start a test environment");
    }
}
