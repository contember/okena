//! Desktop notifications for `OSC 9` / `OSC 777` terminal alerts.
//!
//! The terminal's OSC sidecar queues notifications (`OSC 9 ; body` or
//! `OSC 777 ; notify ; title ; body`); the centralized PTY event loop drains
//! those queues here via [`Okena::process_terminal_notifications`] for every
//! terminal that produced output in the batch — visible *or* background.
//!
//! A notification fires unless the emitting pane is the one the user is
//! actively looking at (the focused pane in a window that currently holds OS
//! focus). So background tabs, inactive detached windows, and "the whole app
//! isn't focused" all notify, matching the issue's intent.
//!
//! On Windows and XDG, clicking an alert sends its [`NotificationJump`] to
//! the running GPUI client to focus the originating pane and raise its window.

use crate::views::window::WindowView;
use crate::workspace::state::WindowId;
use gpui::*;
#[cfg(not(windows))]
use notify_rust::Notification;

use super::Okena;

/// Where a clicked desktop notification should send the user: the exact
/// terminal that raised the alert.
#[derive(Clone, Debug)]
pub(crate) struct NotificationJump {
    pub terminal_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct NotificationWindowCandidate {
    id: WindowId,
    active: bool,
    terminal_focused: bool,
    project_visible: bool,
}

fn choose_notification_window(candidates: &[NotificationWindowCandidate]) -> WindowId {
    candidates
        .iter()
        .find(|candidate| candidate.active)
        .or_else(|| {
            candidates
                .iter()
                .find(|candidate| candidate.terminal_focused)
        })
        .or_else(|| {
            candidates
                .iter()
                .find(|candidate| candidate.project_visible)
        })
        .map(|candidate| candidate.id)
        .unwrap_or(WindowId::Main)
}

fn notification_title(source: Option<(&str, &str)>, title: Option<String>) -> String {
    let source = match source {
        Some((project, terminal)) if !terminal.is_empty() && terminal != project => {
            format!("{project} · {terminal}")
        }
        Some((project, _)) => project.to_string(),
        None => return title.unwrap_or_else(|| "Okena".to_string()),
    };
    match title {
        Some(title) => format!("{source} — {title}"),
        None => source,
    }
}

/// Okena's toast AppUserModelID (same as `WindowOptions::app_id`). Unpackaged
/// apps must register it under `HKCU\...\AppUserModelId` once per process.
#[cfg(windows)]
fn windows_app_id() -> Option<&'static str> {
    const APP_ID: &str = "okena";
    static REGISTERED: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    let registered = *REGISTERED.get_or_init(|| {
        let result = windows_registry::CURRENT_USER
            .create(format!(r"Software\Classes\AppUserModelId\{APP_ID}"))
            .and_then(|key| key.set_string("DisplayName", "Okena"));
        if let Err(error) = &result {
            // Without the entry Windows drops toasts sent under our ID, so keep
            // the PowerShell fallback instead.
            log::warn!("cannot register the Windows notification identity: {error}");
        }
        result.is_ok()
    });
    registered.then_some(APP_ID)
}

/// Show a WinRT toast whose activation callback belongs to this exact pane.
#[cfg(windows)]
pub(crate) fn show_notification(
    title: String,
    body: String,
    jump: Option<NotificationJump>,
    tx: async_channel::Sender<NotificationJump>,
) {
    use tauri_winrt_notification::{Duration, Toast};

    std::thread::spawn(move || {
        let mut toast = Toast::new(windows_app_id().unwrap_or(Toast::POWERSHELL_APP_ID))
            .title(&title)
            .text1(&body)
            .sound(None)
            .duration(Duration::Short);
        if let Some(jump) = jump {
            toast = toast.on_activated(move |_| {
                let _ = tx.try_send(jump.clone());
                Ok(())
            });
        }
        if let Err(error) = toast.show() {
            log::warn!("desktop notification failed: {error}");
        }
    });
}

/// Show a notification off the UI thread. XDG waits for the default action.
#[cfg(not(windows))]
pub(crate) fn show_notification(
    title: String,
    body: String,
    jump: Option<NotificationJump>,
    tx: async_channel::Sender<NotificationJump>,
) {
    std::thread::spawn(move || {
        let mut builder = Notification::new();
        builder.summary(&title).body(&body).appname("Okena");

        // A "default" action makes the whole bubble clickable on XDG; only add
        // it when we actually have somewhere to jump.
        #[cfg(all(unix, not(target_os = "macos")))]
        if jump.is_some() {
            builder.action("default", "Open");
        }

        match builder.show() {
            Ok(_handle) => {
                #[cfg(all(unix, not(target_os = "macos")))]
                if let Some(jump) = jump.as_ref() {
                    // Blocks until the bubble is actioned or closed by the daemon.
                    _handle.wait_for_action(|action| {
                        if action == "default" {
                            let _ = tx.send_blocking(jump.clone());
                        }
                    });
                }
                // Click-to-focus is unsupported here; keep params "used".
                #[cfg(not(all(unix, not(target_os = "macos"))))]
                let _ = (&jump, &tx);
            }
            Err(e) => log::warn!("desktop notification failed: {e}"),
        }
    });
}

impl Okena {
    /// Dispatch native notification clicks on the GPUI thread.
    pub(super) fn start_notification_click_loop(
        &mut self,
        rx: async_channel::Receiver<NotificationJump>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this: WeakEntity<Okena>, cx| {
            while let Ok(jump) = rx.recv().await {
                let _ = this.update(cx, |this, cx| {
                    // Resolve ownership at click time: the pane may have moved or closed.
                    if let Some(project) = this
                        .workspace
                        .read(cx)
                        .find_project_for_terminal(&jump.terminal_id)
                    {
                        let project_id = project.id.clone();
                        this.jump_to_terminal(&project_id, &jump.terminal_id, None, None, cx);
                    }
                });
            }
        })
        .detach();
    }

    /// Drain `OSC 9` / `OSC 777` notifications for the terminals that produced
    /// output this PTY batch and fire OS notifications for the ones the user
    /// isn't already watching. Always drains (even when disabled) so the
    /// per-terminal queues can't grow unbounded.
    pub(super) fn process_terminal_notifications(
        &mut self,
        dirty_terminal_ids: &[String],
        cx: &mut Context<Self>,
    ) {
        // Drain first — almost every batch has nothing queued, and this is the
        // PTY hot path. Both drains are a quick lock + take/swap, so we drain
        // unconditionally to keep the queues bounded (and clear a stale bell
        // edge), then bail before touching settings when there's nothing.
        let mut drained = Vec::new();
        {
            let reg = self.terminals.lock();
            for tid in dirty_terminal_ids {
                if let Some(term) = reg.get(tid) {
                    let osc = term.take_pending_notifications();
                    let bell = term.take_pending_bell();
                    if !osc.is_empty() || bell {
                        drained.push((tid.clone(), osc, bell, term.title()));
                    }
                }
            }
        }
        if drained.is_empty() {
            return;
        }

        // Activity stamping for bell/OSC alerts now happens on the DAEMON
        // (`pty_loop::process_activity_edges`), which owns the authoritative
        // `last_activity_at` and persists it. Bumping the client mirror here would
        // only be overwritten on the next state sync, so we don't — we keep
        // draining the edges above purely to fire OS notification bubbles below.

        // Read the (small) notification settings; bail if the feature is off.
        // Draining above already cleared the queues, so nothing accumulates
        // while disabled.
        let n = crate::settings::settings_entity(cx)
            .read(cx)
            .get()
            .notifications
            .clone();
        if !n.enabled || (!n.osc && !n.bell) {
            return;
        }

        for (tid, osc, bell, osc_title) in drained {
            // Resolve the owning project + pane for focus suppression and
            // click-to-focus. Unmapped terminals (e.g. some service/hook PTYs)
            // still notify — just without suppression or a jump target.
            let resolved = {
                let ws = self.workspace.read(cx);
                ws.find_project_for_terminal(&tid).and_then(|project| {
                    let path = project.layout.as_ref()?.find_terminal_path(&tid)?;
                    let terminal_name = project.terminal_display_name(&tid, osc_title);
                    Some((
                        project.id.clone(),
                        project.name.clone(),
                        path,
                        terminal_name,
                    ))
                })
            };

            if let Some((project_id, _, path, _)) = &resolved
                && self.pane_focused_in_active_window(project_id, path, cx)
            {
                continue;
            }

            let jump = resolved.as_ref().map(|_| NotificationJump {
                terminal_id: tid.clone(),
            });
            let source = resolved
                .as_ref()
                .map(|(_, project, _, terminal)| (project.as_str(), terminal.as_str()));

            if n.osc && !osc.is_empty() {
                for notification in osc {
                    show_notification(
                        notification_title(source, notification.title),
                        notification.body,
                        jump.clone(),
                        self.notification_jump_tx.clone(),
                    );
                }
                // Light the pane's attention border (mirrors the bell), cleared
                // when the user focuses it. Only set on the fire path, so it
                // already respects the settings + focused-pane suppression.
                if let Some(term) = self.terminals.lock().get(&tid) {
                    term.mark_notification();
                }
            }

            if bell && n.bell {
                show_notification(
                    notification_title(source, None),
                    "🔔 Terminal bell".to_string(),
                    jump,
                    self.notification_jump_tx.clone(),
                );
            }
        }
    }

    /// Apply OSC 52 clipboard *writes* queued by terminals that produced output.
    ///
    /// This side effect is intentionally drained from the immediate activity
    /// handler rather than relying on `TerminalContent::render`: background-only
    /// panes may remain inactive indefinitely, while clipboard semantics must not.
    /// The render path keeps a fallback drain for non-remote terminal producers.
    pub(super) fn process_clipboard_writes(
        &mut self,
        dirty_terminal_ids: &[String],
        cx: &mut Context<Self>,
    ) {
        let writes = {
            let reg = self.terminals.lock();
            let mut writes = Vec::new();
            for terminal_id in dirty_terminal_ids {
                if let Some(terminal) = reg.get(terminal_id) {
                    writes.extend(terminal.take_pending_clipboard_writes());
                }
            }
            writes
        };

        for text in writes {
            cx.write_to_clipboard(ClipboardItem::new_string(text));
        }
    }

    /// Answer (or silently deny) OSC 52 clipboard *read* requests
    /// (`OSC 52 ; c ; ?`) queued by terminals that produced output this batch.
    /// Runs here, in the PTY event loop, because this is where the opt-in
    /// setting and the system clipboard are reachable — the event listener
    /// that enqueues the requests has neither.
    ///
    /// Clipboard read is gated behind `allow_clipboard_read` (off by default):
    /// a program reading the clipboard can exfiltrate whatever the user has
    /// copied. When allowed, every requesting terminal gets the current
    /// clipboard contents; when not, the requests are dropped without a reply
    /// so the per-terminal queues stay bounded.
    pub(super) fn process_clipboard_reads(
        &mut self,
        dirty_terminal_ids: &[String],
        cx: &mut Context<Self>,
    ) {
        // Collect the terminals that actually have a queued read. Almost every
        // batch has none, so we bail before touching settings or the clipboard.
        let pending: Vec<String> = {
            let reg = self.terminals.lock();
            dirty_terminal_ids
                .iter()
                .filter(|tid| {
                    reg.get(*tid)
                        .is_some_and(|t| t.has_pending_clipboard_reads())
                })
                .cloned()
                .collect()
        };
        if pending.is_empty() {
            return;
        }

        // Read the opt-in setting once for the whole batch.
        let allow = crate::settings::settings_entity(cx)
            .read(cx)
            .get()
            .allow_clipboard_read;

        if allow {
            // Read the system clipboard once; hand the same contents to every
            // requesting terminal. An empty/imageless clipboard answers "".
            let content = cx
                .read_from_clipboard()
                .and_then(|item| item.text())
                .unwrap_or_default();
            let reg = self.terminals.lock();
            for tid in &pending {
                if let Some(term) = reg.get(tid) {
                    term.answer_clipboard_reads(&content);
                }
            }
        } else {
            // Silently deny: drop the queued requests without replying so the
            // queue stays bounded while the feature is off.
            let reg = self.terminals.lock();
            for tid in &pending {
                if let Some(term) = reg.get(tid) {
                    term.drop_clipboard_reads();
                }
            }
        }
    }

    /// True when `(project_id, path)` is the focused pane in a window that
    /// currently holds OS focus. Background tabs, inactive detached windows,
    /// and "no Okena window focused" all return false, so they notify.
    fn pane_focused_in_active_window(
        &self,
        project_id: &str,
        path: &[usize],
        cx: &mut Context<Self>,
    ) -> bool {
        let mut windows: Vec<(Entity<WindowView>, AnyWindowHandle)> =
            vec![(self.main_window.clone(), self.main_window_handle)];
        for (wid, view) in &self.extra_windows {
            if let Some(handle) = self.extra_window_handles.get(wid) {
                windows.push((view.clone(), *handle));
            }
        }
        for (view, handle) in windows {
            let active = handle
                .update(cx, |_, window, _| window.is_window_active())
                .unwrap_or(false);
            if !active {
                continue;
            }
            if view
                .read(cx)
                .focus_manager()
                .read(cx)
                .is_focused(project_id, path)
            {
                return true;
            }
        }
        false
    }

    /// Focus an exact terminal in the requested or best matching window.
    /// `Some(expand)` queues an external request until its layout arrives;
    /// `None` keeps notification navigation immediate without replacing that intent.
    pub(super) fn jump_to_terminal(
        &mut self,
        project_id: &str,
        terminal_id: &str,
        requested_window: Option<WindowId>,
        expand_terminal_list: Option<bool>,
        cx: &mut Context<Self>,
    ) {
        let target = requested_window.unwrap_or_else(|| {
            choose_notification_window(&self.notification_window_candidates(
                project_id,
                terminal_id,
                cx,
            ))
        });

        let Some((view, handle)) = self.window_view_and_handle(target) else {
            return;
        };
        let workspace = self.workspace.clone();
        let focus_manager = view.read(cx).focus_manager();
        let pid = project_id.to_string();
        let tid = terminal_id.to_string();
        focus_manager.update(cx, |fm, cx| {
            workspace.update(cx, |ws, cx| {
                // Revealing an off-screen project is `focus_terminal_by_id`'s
                // job now. Zooming here first cancelled fullscreen (changing the
                // focused project drops that context) before the reveal could
                // retarget it, so a jump out of a fullscreened pane dumped the
                // user back into the overview.
                if let Some(expand) = expand_terminal_list {
                    ws.request_terminal_focus(fm, target, pid, tid, expand, cx);
                } else {
                    ws.focus_terminal_by_id(fm, target, &pid, &tid, cx);
                }
            });
            cx.notify();
        });

        // Best-effort raise — see `jump_to_project_terminal` for the platform
        // caveats (X11 raises; Wayland only flags "demands attention").
        let _ = handle.update(cx, |_, window, _| {
            window.activate_window();
            window.refresh();
        });
    }

    /// Resolve a window's view entity + OS handle, or `None` if the id names an
    /// extra that has been dropped (close race).
    pub(super) fn window_view_and_handle(
        &self,
        window_id: WindowId,
    ) -> Option<(Entity<WindowView>, AnyWindowHandle)> {
        match window_id {
            WindowId::Main => Some((self.main_window.clone(), self.main_window_handle)),
            id => match (
                self.extra_windows.get(&id),
                self.extra_window_handles.get(&id),
            ) {
                (Some(v), Some(h)) => Some((v.clone(), *h)),
                _ => None,
            },
        }
    }

    fn notification_window_candidates(
        &self,
        project_id: &str,
        terminal_id: &str,
        cx: &App,
    ) -> Vec<NotificationWindowCandidate> {
        let active_window = cx.active_window();
        let terminal_path = self
            .workspace
            .read(cx)
            .project(project_id)
            .and_then(|project| {
                project
                    .layout
                    .as_ref()
                    .and_then(|layout| layout.find_terminal_path(terminal_id))
            });

        let mut window_ids = vec![WindowId::Main];
        window_ids.extend(
            self.workspace
                .read(cx)
                .data()
                .extra_windows
                .iter()
                .map(|window| WindowId::Extra(window.id)),
        );

        window_ids
            .into_iter()
            .filter_map(|id| {
                let (view, handle) = self.window_view_and_handle(id)?;
                let project_visible = self.project_visible_in(id, &view, project_id, cx);
                let terminal_focused = project_visible
                    && terminal_path.as_ref().is_some_and(|path| {
                        view.read(cx)
                            .focus_manager()
                            .read(cx)
                            .is_focused(project_id, path)
                    });
                Some(NotificationWindowCandidate {
                    id,
                    active: Some(handle) == active_window,
                    terminal_focused,
                    project_visible,
                })
            })
            .collect()
    }

    /// Whether `project_id` is in `window`'s currently visible set — accounting
    /// for the hidden set, folder filter, and that window's own zoom/focus
    /// state (read from its `FocusManager`).
    fn project_visible_in(
        &self,
        window_id: WindowId,
        view: &Entity<WindowView>,
        project_id: &str,
        cx: &App,
    ) -> bool {
        let (focused, individual) = {
            let fm = view.read(cx).focus_manager();
            let fm = fm.read(cx);
            (fm.focused_project_id().cloned(), fm.is_focus_individual())
        };
        self.workspace
            .read(cx)
            .visible_projects(window_id, focused.as_ref(), individual)
            .iter()
            .any(|p| p.id == project_id)
    }
}

#[cfg(test)]
mod tests {
    use super::{NotificationWindowCandidate, choose_notification_window, notification_title};
    use crate::workspace::state::WindowId;
    use uuid::Uuid;

    #[test]
    fn notification_title_includes_the_source_with_or_without_a_supplied_title() {
        let source = Some(("Okena", "Překlad"));
        assert_eq!(notification_title(source, None), "Okena · Překlad");
        assert_eq!(
            notification_title(source, Some("Build finished".into())),
            "Okena · Překlad — Build finished"
        );
    }

    #[test]
    fn notification_title_uses_the_project_when_the_tab_name_is_empty_or_identical() {
        assert_eq!(notification_title(Some(("Okena", "")), None), "Okena");
        assert_eq!(notification_title(Some(("Okena", "Okena")), None), "Okena");
    }

    #[test]
    fn notification_title_keeps_the_fallback_for_unmapped_terminals() {
        assert_eq!(notification_title(None, None), "Okena");
        assert_eq!(
            notification_title(None, Some("Build finished".into())),
            "Build finished"
        );
    }

    fn candidate(
        id: WindowId,
        active: bool,
        terminal_focused: bool,
        project_visible: bool,
    ) -> NotificationWindowCandidate {
        NotificationWindowCandidate {
            id,
            active,
            terminal_focused,
            project_visible,
        }
    }

    #[test]
    fn active_window_keeps_priority() {
        let extra = WindowId::Extra(Uuid::new_v4());
        let candidates = [
            candidate(WindowId::Main, false, true, true),
            candidate(extra, true, false, false),
        ];

        assert_eq!(choose_notification_window(&candidates), extra);
    }

    #[test]
    fn focused_terminal_wins_when_app_is_inactive() {
        let extra = WindowId::Extra(Uuid::new_v4());
        let candidates = [
            candidate(WindowId::Main, false, false, false),
            candidate(extra, false, true, true),
        ];

        assert_eq!(choose_notification_window(&candidates), extra);
    }

    #[test]
    fn visible_project_wins_when_no_window_has_terminal_focus() {
        let extra = WindowId::Extra(Uuid::new_v4());
        let candidates = [
            candidate(WindowId::Main, false, false, false),
            candidate(extra, false, false, true),
        ];

        assert_eq!(choose_notification_window(&candidates), extra);
    }

    #[test]
    fn focused_terminal_beats_an_earlier_visible_project() {
        let extra = WindowId::Extra(Uuid::new_v4());
        let candidates = [
            candidate(WindowId::Main, false, false, true),
            candidate(extra, false, true, true),
        ];

        assert_eq!(choose_notification_window(&candidates), extra);
    }

    #[test]
    fn main_is_the_fallback_without_a_matching_window() {
        assert_eq!(choose_notification_window(&[]), WindowId::Main);
    }
}
