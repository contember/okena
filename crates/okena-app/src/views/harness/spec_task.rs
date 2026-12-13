//! A task started through OpenSpec, from the New task form.
//!
//! The form's other way out: instead of filing a ticket, an agent takes the
//! idea through the repository's own process — its `/build` skill when it has
//! one — with the sources pasted here compiled into its brief. Which process
//! runs, and how the sources read, is the daemon's (`SpecBuildStart`); this
//! only collects the fields. See `docs/reference/specs.md#spec-work`.

use super::HarnessPane;
use crate::theme::{theme, with_alpha};
use crate::ui::tokens::ui_text_ms;
use gpui::prelude::*;
use gpui::*;
use gpui_component::{h_flex, v_flex};
use okena_core::api::ActionRequest;
use okena_core::library::{LibraryOrigins, OriginType};

/// A spec origin the form can start in.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct SpecRootChoice {
    /// Library key, what `SpecBuildStart` takes.
    pub key: String,
    pub name: String,
}

/// The OpenSpec half of the New task form.
#[derive(Clone, Debug, Default)]
pub(crate) struct SpecTaskForm {
    /// The form starts a spec rather than filing a ticket.
    pub on: bool,
    pub roots: Vec<SpecRootChoice>,
    pub root: Option<String>,
    /// `feature`, `bug`, `refactor` or `infra`; `None` lets the agent classify.
    pub kind: Option<&'static str>,
    pub loaded: bool,
    pub starting: bool,
}

/// The work types the `/build` flow classifies by.
const SPEC_KINDS: &[&str] = &["feature", "bug", "refactor", "infra"];

/// The healthy spec origins, a project's own first: that is where a
/// repository keeps its `/build`.
pub(crate) fn spec_roots(origins: &LibraryOrigins) -> Vec<SpecRootChoice> {
    let mut roots: Vec<(bool, SpecRootChoice)> = origins
        .origins
        .iter()
        .filter(|o| o.origin_type == OriginType::Spec && o.healthy)
        .map(|o| {
            (
                o.kind != okena_core::library::OriginKind::Project,
                SpecRootChoice {
                    key: o.key.clone(),
                    name: o.name.clone(),
                },
            )
        })
        .collect();
    roots.sort_by_key(|(not_project, _)| *not_project);
    roots.into_iter().map(|(_, r)| r).collect()
}

impl HarnessPane {
    /// Read the spec origins once per draft.
    pub(super) fn load_spec_roots(&mut self, cx: &mut Context<Self>) {
        let client = self.client.clone();
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || {
                client
                    .post_action(ActionRequest::LibraryOrigins)
                    .and_then(|v| v.ok_or_else(|| "Missing library origins".to_string()))
                    .and_then(|v| {
                        serde_json::from_value::<LibraryOrigins>(v)
                            .map_err(|e| format!("Unexpected library origins: {e}"))
                    })
            })
            .await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    let Some(form) = this.tasks.new_task.as_mut() else {
                        return;
                    };
                    form.spec.loaded = true;
                    match result {
                        Ok(origins) => {
                            form.spec.roots = spec_roots(&origins);
                            if form.spec.root.is_none() {
                                form.spec.root = form.spec.roots.first().map(|r| r.key.clone());
                            }
                        }
                        Err(e) => log::warn!("[tasks] could not list spec origins: {e}"),
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }

    fn spec_chip(
        &self,
        id: SharedString,
        label: String,
        selected: bool,
        on_click: impl Fn(&mut Self, &mut Context<Self>) + 'static,
        cx: &mut Context<Self>,
    ) -> AnyElement {
        let t = theme(cx);
        div()
            .id(id)
            .cursor_pointer()
            .px(px(10.0))
            .py(px(4.0))
            .rounded(px(4.0))
            .when(selected, |d| {
                d.bg(with_alpha(t.button_primary_bg, 0.2))
                    .text_color(rgb(t.text_primary))
            })
            .when(!selected, |d| {
                d.bg(rgb(t.bg_secondary))
                    .text_color(rgb(t.text_secondary))
                    .hover(|s| s.bg(rgb(t.bg_hover)))
            })
            .text_size(ui_text_ms(cx))
            .child(label)
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(move |this, _, _window, cx| {
                    on_click(this, cx);
                    cx.notify();
                }),
            )
            .into_any_element()
    }

    /// The switch between filing a ticket and starting a spec.
    pub(super) fn render_task_mode(&self, cx: &mut Context<Self>) -> AnyElement {
        let on = self
            .tasks
            .new_task
            .as_ref()
            .is_some_and(|f| f.spec.on);
        h_flex()
            .gap(px(6.0))
            .child(self.spec_chip(
                "new-task-mode-ticket".into(),
                "Ticket".into(),
                !on,
                |this, _| {
                    if let Some(form) = this.tasks.new_task.as_mut() {
                        form.spec.on = false;
                    }
                },
                cx,
            ))
            .child(self.spec_chip(
                "new-task-mode-spec".into(),
                "OpenSpec change".into(),
                on,
                |this, _| {
                    if let Some(form) = this.tasks.new_task.as_mut() {
                        form.spec.on = true;
                    }
                },
                cx,
            ))
            .into_any_element()
    }

    /// Repository, type and sources: what a spec needs beyond title and
    /// description.
    pub(super) fn render_spec_fields(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let Some(form) = self.tasks.new_task.as_ref().map(|f| f.spec.clone()) else {
            return div().into_any_element();
        };
        let size = ui_text_ms(cx);
        let label = |text: &'static str| {
            div()
                .text_size(size)
                .text_color(rgb(t.text_secondary))
                .child(text)
        };
        let hint = |text: &'static str| {
            div()
                .text_size(size)
                .text_color(rgb(t.text_muted))
                .child(text)
        };

        let mut roots = h_flex().gap(px(6.0)).flex_wrap();
        if form.roots.is_empty() {
            roots = roots.child(hint(if form.loaded {
                "No OpenSpec repository found. Add a project with an openspec/ folder, or a store in the Library."
            } else {
                "Looking for OpenSpec repositories…"
            }));
        }
        for root in form.roots.clone() {
            let key = root.key.clone();
            roots = roots.child(self.spec_chip(
                SharedString::from(format!("new-spec-root-{}", root.key)),
                root.name.clone(),
                form.root.as_deref() == Some(root.key.as_str()),
                move |this, _| {
                    if let Some(form) = this.tasks.new_task.as_mut() {
                        form.spec.root = Some(key.clone());
                    }
                },
                cx,
            ));
        }

        let mut kinds = h_flex().gap(px(6.0)).flex_wrap();
        kinds = kinds.child(self.spec_chip(
            "new-spec-kind-any".into(),
            "Let the agent decide".into(),
            form.kind.is_none(),
            |this, _| {
                if let Some(form) = this.tasks.new_task.as_mut() {
                    form.spec.kind = None;
                }
            },
            cx,
        ));
        for kind in SPEC_KINDS {
            let kind: &'static str = kind;
            kinds = kinds.child(self.spec_chip(
                SharedString::from(format!("new-spec-kind-{kind}")),
                kind.to_string(),
                form.kind == Some(kind),
                move |this, _| {
                    if let Some(form) = this.tasks.new_task.as_mut() {
                        form.spec.kind = Some(kind);
                    }
                },
                cx,
            ));
        }

        v_flex()
            .gap(px(14.0))
            .child(
                v_flex()
                    .gap(px(6.0))
                    .child(label("Repository"))
                    .child(roots),
            )
            .child(v_flex().gap(px(6.0)).child(label("Type")).child(kinds))
            .child(
                v_flex()
                    .gap(px(5.0))
                    .child(label("Sources"))
                    .child(hint(
                        "Meeting notes, Slack threads, Notion pages, other tickets. Links are \
                         read by the agent with its own connectors; pasted text is given to it \
                         as is.",
                    ))
                    .child(self.tasks.new_task_sources.render(120.0, cx)),
            )
            .into_any_element()
    }

    /// The launcher that starts the spec.
    pub(super) fn render_spec_launcher(&self, cx: &mut Context<Self>) -> AnyElement {
        let t = theme(cx);
        let starting = self
            .tasks
            .new_task
            .as_ref()
            .is_some_and(|f| f.spec.starting);
        okena_ui::agent_launcher::AgentLauncher::new("new-spec-launcher", "Start the spec")
            .options(crate::views::agent_session::launch_options(
                self.tasks.default_agent.as_deref(),
                &t,
            ))
            .preferred(self.tasks.default_agent.clone())
            .busy(starting.then_some("Starting…"))
            .brief(crate::views::launch_briefs::brief_for(
                &self.client,
                "spec-build",
                cx,
            ))
            .on_open_brief(self.open_brief())
            .on_launch(cx.listener(
                move |this, launch: &okena_ui::agent_launcher::Launch, _window, cx| {
                    this.start_spec(launch.command.to_string(), launch.model.clone(), cx);
                },
            ))
            .into_any_element()
    }

    /// Start the agent on the spec, then close the form: the session is where
    /// the work is from here.
    pub(super) fn start_spec(
        &mut self,
        agent: String,
        model: Option<String>,
        cx: &mut Context<Self>,
    ) {
        let Some(form) = self.tasks.new_task.as_ref() else {
            return;
        };
        if form.spec.starting {
            return;
        }
        let title = self
            .tasks
            .new_task_title
            .read(cx)
            .value()
            .trim()
            .to_string();
        let error = if title.is_empty() {
            Some("Give the spec a title first.")
        } else if form.spec.root.is_none() {
            Some("Choose the repository the spec goes in.")
        } else {
            None
        };
        if let Some(error) = error {
            if let Some(form) = self.tasks.new_task.as_mut() {
                form.error = Some(error.into());
            }
            cx.notify();
            return;
        }
        let root = form.spec.root.clone().unwrap_or_default();
        let kind = form.spec.kind.map(str::to_string);
        let description = self.tasks.new_task_body.value(cx).trim().to_string();
        let sources =
            okena_core::spec_work::parse_sources(&self.tasks.new_task_sources.value(cx));
        if let Some(form) = self.tasks.new_task.as_mut() {
            form.spec.starting = true;
            form.error = None;
        }
        cx.notify();

        let client = self.client.clone();
        cx.spawn(async move |this, cx| {
            let result = crate::blocking::unblock(move || {
                client
                    .post_action(ActionRequest::SpecBuildStart {
                        root,
                        title,
                        description,
                        sources,
                        kind,
                        agent_command: Some(agent),
                        model,
                        context: Vec::new(),
                    })
                    .and_then(|v| v.ok_or_else(|| "Missing session result".to_string()))
            })
            .await;
            cx.update(|cx| {
                let _ = this.update(cx, |this, cx| {
                    match result {
                        Ok(_) => {
                            this.tasks.new_task_sources.clear();
                            this.close_new_task(cx);
                        }
                        Err(e) => {
                            if let Some(form) = this.tasks.new_task.as_mut() {
                                form.spec.starting = false;
                                form.error = Some(e);
                            }
                        }
                    }
                    cx.notify();
                });
            });
        })
        .detach();
    }
}

#[cfg(test)]
mod tests {
    use super::spec_roots;
    use okena_core::library::LibraryOrigins;

    #[test]
    fn a_projects_own_spec_root_is_offered_first_and_broken_ones_not_at_all() {
        let origins: LibraryOrigins = serde_json::from_value(serde_json::json!({
            "origins": [
                { "key": "knowledge:store:k", "type": "knowledge", "kind": "store",
                  "name": "k", "path": "/k", "healthy": true },
                { "key": "spec:store:plans", "type": "spec", "kind": "store",
                  "name": "plans", "path": "/plans", "healthy": true },
                { "key": "spec:path:/r/webapp", "type": "spec", "kind": "project",
                  "name": "webapp", "path": "/r/webapp", "healthy": true },
                { "key": "spec:path:/r/broken", "type": "spec", "kind": "project",
                  "name": "broken", "path": "/r/broken", "healthy": false }
            ]
        }))
        .expect("origins");
        let names: Vec<String> = spec_roots(&origins).into_iter().map(|r| r.name).collect();
        assert_eq!(names, ["webapp", "plans"]);
    }
}
