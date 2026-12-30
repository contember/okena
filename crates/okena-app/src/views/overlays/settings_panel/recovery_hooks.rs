use super::{SettingsPanel, components::settings_row};
use crate::settings::settings_entity;
use crate::theme::theme;
use crate::views::components::{modal_backdrop, modal_content};
use gpui::prelude::*;
use gpui::*;
use gpui_component::{h_flex, v_flex};
use okena_ui::button::{button, button_primary};
use okena_ui::tokens::{ui_text_md, ui_text_ms, ui_text_xl};
use okena_workspace::recovery_hooks::{Agent, Check, RecoveryHooks, Status};
use okena_workspace::state::Workspace;

/// Keep the last check in the shared desktop workspace. Neither a render pass
/// nor a remote daemon should ever read or edit the user's agent files.
pub(crate) fn refresh_recovery_hooks(
    workspace: &Entity<Workspace>,
    edit: Option<Check>,
    cx: &mut App,
) {
    workspace.update(cx, |ws, cx| {
        let hooks = &mut ws.recovery_hooks;
        let enabled = settings_entity(cx)
            .read(cx)
            .settings
            .auto_resume_agent_sessions;
        if hooks.enabled != enabled {
            hooks.enabled = enabled;
            hooks.checks.clear();
            // A workspace notification alone cannot reach nested cached tabs.
            cx.refresh_windows();
        }
        if hooks.busy {
            if edit.is_some() {
                hooks.error =
                    Some("Another check is in progress. Try again when it finishes.".into());
            } else {
                hooks.recheck = true;
            }
            return;
        }
        hooks.error = None;
        run_check(hooks, edit, cx);
    });
}

fn run_check(hooks: &mut RecoveryHooks, edit: Option<Check>, cx: &mut Context<Workspace>) {
    if !hooks.enabled {
        *hooks = RecoveryHooks::default();
        cx.notify();
        return;
    }
    let settings = settings_entity(cx).read(cx).settings.clone();
    hooks.busy = true;
    cx.notify();
    cx.spawn(async move |this, cx| {
        let (checks, error) =
            cx.background_executor()
                .spawn(async move {
                    let exe =
                        match crate::remote::local::remember_current_executable() {
                            Ok(path) if path.is_file() => path,
                            _ => return (
                                Vec::new(),
                                Some(
                                    "Cannot locate Okena. Restart the app before installing hooks."
                                        .into(),
                                ),
                            ),
                        };
                    let error = edit.and_then(|check| {
                        RecoveryHooks::apply(&settings, &exe, &check)
                            .err()
                            .map(|e| format!("Hook update error. {e}"))
                    });
                    (RecoveryHooks::inspect(&settings, &exe), error)
                })
                .await;
        let _ = this.update(cx, |ws, cx| {
            finish_check(&mut ws.recovery_hooks, checks, error, cx);
        });
    })
    .detach();
}

fn finish_check(
    hooks: &mut RecoveryHooks,
    checks: Vec<Check>,
    error: Option<String>,
    cx: &mut Context<Workspace>,
) {
    if error.is_some() {
        hooks.error = error;
    }
    if std::mem::take(&mut hooks.recheck) {
        run_check(hooks, None, cx);
    } else {
        if hooks.checks != checks {
            hooks.checks = checks;
            cx.refresh_windows();
        }
        hooks.busy = false;
        cx.notify();
    }
}

impl SettingsPanel {
    pub(super) fn render_recovery_summary(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let hooks = &self.workspace.read(cx).recovery_hooks;
        let configured = hooks
            .checks
            .iter()
            .filter(|check| check.status.configured())
            .count();
        let pending = hooks.busy || hooks.checks.is_empty();
        let text = if hooks.checks.is_empty() && hooks.error.is_some() {
            "Cannot check".into()
        } else if pending {
            "Checking…".into()
        } else {
            format!("{configured} of 2 configured")
        };
        let color = if pending {
            t.text_muted
        } else if configured == 2 {
            t.success
        } else {
            t.folder_orange
        };
        settings_row("recovery-hook-summary", "Agent hooks", &t, cx, true)
            .pl(px(28.0))
            .child(
                div()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(color))
                    .child(text),
            )
            .child(
                button("manage-agent-hooks", "Manage…", &t)
                    .debug_selector(|| "manage-agent-hooks".into())
                    .border_1()
                    .border_color(rgb(t.border))
                    .py(px(3.0))
                    .on_click(cx.listener(|this, _, _, cx| {
                        this.recovery_dialog = true;
                        refresh_recovery_hooks(&this.workspace, None, cx);
                        cx.notify();
                    })),
            )
    }

    pub(super) fn render_recovery_dialog(&self, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let hooks = &self.workspace.read(cx).recovery_hooks;
        let busy = hooks.busy;
        let checks = hooks.checks.clone();
        let error = hooks.error.clone();
        let mut content = v_flex().gap(px(12.0))
            .child(div().text_size(ui_text_xl(cx)).font_weight(FontWeight::SEMIBOLD)
                .child("Agent hooks"))
            .child("Install a SessionStart hook to save conversation IDs for Auto-Resume. Install, Replace and Remove edit the agent’s user settings, so they affect every project and Okena profile that uses them. Turning off Auto-Resume keeps installed hooks.");
        for check in checks {
            content = content.child(self.recovery_card(check, busy, cx));
        }
        modal_backdrop("recovery-backdrop", &t)
            .items_center()
            .on_mouse_down(
                MouseButton::Left,
                cx.listener(|this, _, _, cx| {
                    cx.stop_propagation();
                    this.recovery_dialog = false;
                    cx.notify();
                }),
            )
            .child(
                modal_content("recovery-dialog", &t)
                    .w(px(530.0))
                    .max_w_full()
                    .max_h_full()
                    .text_color(rgb(t.text_primary))
                    .text_size(ui_text_md(cx))
                    .child(
                        div()
                            .id("recovery-scroll")
                            .overflow_y_scroll()
                            .min_h_0()
                            .p(px(18.0))
                            .child(content)
                            .when_some(error, |d, error| {
                                d.child(div().mt(px(8.0)).text_color(rgb(t.error)).child(error))
                            }),
                    )
                    .child(
                        h_flex()
                            .flex_shrink_0()
                            .justify_between()
                            .p(px(12.0))
                            .border_t_1()
                            .border_color(rgb(t.border))
                            .child(
                                button(
                                    "check-agent-hooks",
                                    if busy { "Checking…" } else { "Check again" },
                                    &t,
                                )
                                .when(!busy, |d| {
                                    d.on_click(cx.listener(|this, _, _, cx| {
                                        refresh_recovery_hooks(&this.workspace, None, cx);
                                    }))
                                }),
                            )
                            .child(
                                button_primary("close-agent-hooks", "Done", &t)
                                    .debug_selector(|| "close-agent-hooks".into())
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.recovery_dialog = false;
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
    }

    fn recovery_card(&self, check: Check, busy: bool, cx: &mut Context<Self>) -> impl IntoElement {
        let t = theme(cx);
        let (name, icon, next) = match check.agent {
            Agent::Codex => (
                "Codex",
                "icons/codex.svg",
                "The saved approval matches this command. Run codex --no-daemon and send a prompt. Existing chats may need to be reopened.",
            ),
            Agent::Claude => (
                "Claude Code",
                "icons/claude.svg",
                "Check /hooks in Claude Code. Start a new conversation or use /resume to capture an existing one.",
            ),
        };
        let (label, help) = match &check.status {
            Status::Installed if check.agent == Agent::Codex => ("Trusted", next),
            Status::Installed => ("Installed", next),
            Status::NeedsTrust => (
                "Approval needed",
                "Review “Okena session recovery” in Codex /hooks, then check again here.",
            ),
            Status::Modified => (
                "Approval mismatch",
                "The saved approval does not match this command. Check it in Codex /hooks. If Codex shows it as trusted, nothing else is needed.",
            ),
            Status::OtherInstallation { .. } => (
                "Different installation",
                if check.agent == Agent::Codex {
                    "Replace the hook only if you want to use this copy of Okena instead, then approve it in Codex /hooks."
                } else {
                    "Replace the hook only if you want to use this copy of Okena instead."
                },
            ),
            Status::External => (
                "Custom hook",
                "This hook reports sessions, but Okena cannot verify which copy of Okena it runs. Check it in /hooks.",
            ),
            Status::Plugin => ("Plugin enabled", next),
            Status::Missing => (
                "Not found",
                "Install to report the session ID to this Okena executable when the agent starts or resumes inside Okena.",
            ),
            Status::Review => (
                "Check manually",
                "Check for custom or duplicate session hooks in /hooks before making changes.",
            ),
            Status::Disabled { .. } => (
                "Disabled",
                "Enable the hook in /hooks or in the agent settings, then check again.",
            ),
            Status::Error(error) => ("Cannot check", error.as_str()),
        };
        let color = if check.status == Status::External {
            t.text_muted
        } else if check.status.configured() {
            t.success
        } else {
            t.folder_orange
        };
        let action = match check.status {
            Status::Missing => Some("Install"),
            _ if check.status.removable() => Some("Remove"),
            Status::OtherInstallation { .. } => Some("Replace"),
            _ => None,
        };
        let path = check.path.display().to_string();
        let help = if let Status::OtherInstallation {
            registered,
            current,
        } = &check.status
        {
            format!(
                "Hook → {}\nOkena → {}\n{help}",
                registered.display(),
                current.display()
            )
        } else {
            help.to_owned()
        };
        let id = check.agent.id();
        v_flex()
            .p(px(12.0))
            .gap(px(6.0))
            .rounded(px(6.0))
            .border_1()
            .border_color(rgb(t.border))
            .bg(rgb(t.bg_secondary))
            .child(
                h_flex()
                    .gap(px(8.0))
                    .child(
                        svg()
                            .path(icon)
                            .size(px(16.0))
                            .text_color(rgb(t.text_primary)),
                    )
                    .child(div().font_weight(FontWeight::SEMIBOLD).child(name))
                    .child(
                        div()
                            .flex_1()
                            .text_size(ui_text_ms(cx))
                            .text_color(rgb(color))
                            .child(label),
                    )
                    .when_some(action.filter(|_| !busy), |row, label| {
                        let button = if check.status == Status::Missing {
                            button_primary(id, label, &t)
                        } else {
                            button(id, label, &t).border_1().border_color(rgb(t.border))
                        };
                        row.child(button.on_click(cx.listener(move |this, _, _, cx| {
                            refresh_recovery_hooks(&this.workspace, Some(check.clone()), cx);
                        })))
                    }),
            )
            .child(
                div()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_secondary))
                    .child(help),
            )
            .child(
                div()
                    .text_size(ui_text_ms(cx))
                    .text_color(rgb(t.text_muted))
                    .child(path),
            )
    }
}

#[cfg(test)]
mod tests {
    use super::{SettingsPanel, Workspace};
    use crate::settings::settings_entity;
    use crate::views::chrome::repaint::test_support::init_appearance_globals;
    use crate::views::overlays::settings_panel::SettingsCategory;
    use gpui::{AppContext, TestAppContext, VisualTestContext, px, size};
    use okena_workspace::state::WorkspaceData;

    #[gpui::test]
    fn disabling_recovery_takes_effect_during_a_pending_check(cx: &mut TestAppContext) {
        init_appearance_globals(cx);
        let workspace = cx.new(|_| Workspace::new(WorkspaceData::empty()));
        cx.update(|cx| {
            workspace.update(cx, |ws, _| {
                ws.recovery_hooks.enabled = true;
                ws.recovery_hooks.busy = true;
            });
            settings_entity(cx).update(cx, |state, _| {
                state.settings.auto_resume_agent_sessions = false;
            });
            super::refresh_recovery_hooks(&workspace, None, cx);
            let hooks = &workspace.read(cx).recovery_hooks;
            assert!(!hooks.enabled);
            assert!(hooks.recheck);
            workspace.update(cx, |ws, cx| {
                let hooks = &mut ws.recovery_hooks;
                let late = super::Check {
                    agent: super::Agent::Codex,
                    path: Default::default(),
                    status: super::Status::Installed,
                };
                super::finish_check(hooks, vec![late], None, cx);
                assert!(!hooks.enabled && !hooks.busy && !hooks.recheck);
                assert!(hooks.checks.is_empty());
            });
        });
    }

    #[gpui::test]
    fn manage_opens_an_inner_dialog_and_done_returns_to_terminal_settings(cx: &mut TestAppContext) {
        init_appearance_globals(cx);
        cx.update(|cx| {
            cx.set_global(okena_ui::theme::GlobalThemeProvider(|_| {
                okena_ui::theme::DARK_THEME
            }));
            settings_entity(cx).update(cx, |state, _| {
                state.settings.auto_resume_agent_sessions = true;
            });
        });
        let workspace = cx.new(|_| {
            let mut workspace = Workspace::new(WorkspaceData::empty());
            // Keep the check pending so no real agent files are read.
            workspace.recovery_hooks.busy = true;
            workspace
        });
        let window = cx.open_window(size(px(1024.), px(760.)), move |_, cx| {
            let mut panel = SettingsPanel::new(workspace, None, None, cx);
            panel.active_category = SettingsCategory::Terminal;
            panel
        });
        let mut view = VisualTestContext::from_window(window.into(), cx);
        let manage = view.debug_bounds("manage-agent-hooks").unwrap();
        assert!(view.debug_bounds("close-agent-hooks").is_none());
        view.simulate_click(manage.center(), Default::default());
        view.run_until_parked();
        let done = view.debug_bounds("close-agent-hooks").unwrap();
        view.simulate_click(done.center(), Default::default());
        view.run_until_parked();
        assert!(view.debug_bounds("close-agent-hooks").is_none());
        assert!(view.debug_bounds("manage-agent-hooks").is_some());
    }
}
