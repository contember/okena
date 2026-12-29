mod detached_overlays;
mod detached_terminals;
mod extras;
mod local_build;
mod notifications;
mod presentation_requests;
mod title_repaints;
mod update_restart;

pub use detached_overlays::open_detached_overlay;

use crate::remote_client::manager::{RemoteConnectionManager, RemoteManagerEvent};
use crate::views::window::{
    TerminalsRegistry, WindowView, content_pane_registry, request_registered_content_pane_repaints,
};
use crate::workspace::state::{GlobalWorkspace, WindowId, Workspace, WorkspaceData};
use gpui::*;
use okena_ui::activity_repaint::{
    ActivityRepaintBatch, ActivityRepaintThrottle, PacedFrame, WindowRepaintPacer,
};
use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::{Duration, Instant};

/// What every okena window is opened with before its own options.
///
/// Okena paces frames itself: terminal activity in `present_paced_repaints`,
/// unfocused windows and one-line rewrites through `WindowRepaintPacer`. GPUI Fast's own caps for
/// inactive windows, low-power mode and thermal pressure are turned off, so a
/// focused window keeps the cadence terminal output arrives at.
pub fn base_window_options() -> WindowOptions {
    WindowOptions {
        inactive_frame_interval: None,
        low_power_frame_interval: None,
        thermal_frame_interval: None,
        ..Default::default()
    }
}

/// Repaint-only terminal activity is limited to one app-wide presentation frame.
/// A ~50 FPS terminal scene keeps interactive output responsive without allowing
/// independent TUI animations to drive the same OS window at aggregate rates.
/// Parsing, notifications, and OSC clipboard replies are intentionally not delayed.
const TERMINAL_ACTIVITY_REPAINT_INTERVAL: Duration = Duration::from_millis(20);
/// Sidebar state does not need terminal-scene frame rates. Preserve the first
/// activity edge, then coalesce sustained and trailing updates to ~4 FPS.
const SIDEBAR_ACTIVITY_REPAINT_INTERVAL: Duration = Duration::from_millis(250);
/// Terminal frame interval for windows without OS focus while
/// `cap_unfocused_window_fps` is on (10 FPS).
const UNFOCUSED_WINDOW_REPAINT_INTERVAL: Duration = Duration::from_millis(100);
/// Terminal frame interval while a pane's output only rewrites one line in
/// place, as a spinner or progress line does (25 FPS). The first frame of a
/// burst and the echo of user input are not delayed.
const SINGLE_LINE_REWRITE_REPAINT_INTERVAL: Duration = Duration::from_millis(40);

/// Panes paced as one-line rewrites in a frame.
enum Rewrites {
    /// A regular frame: terminals whose output since their last frame was one.
    Terminals(HashSet<String>),
    /// A flush: the panes that were deferred as one.
    Panes(HashSet<(String, WindowId)>),
}

impl Rewrites {
    fn contains(&self, terminal_id: &String, window: Option<WindowId>) -> bool {
        match self {
            Self::Terminals(terminals) => terminals.contains(terminal_id),
            Self::Panes(panes) => {
                window.is_some_and(|window| panes.contains(&(terminal_id.clone(), window)))
            }
        }
    }
}

#[derive(Default)]
struct WindowLayoutSaveTracker {
    pending: parking_lot::Mutex<usize>,
    drained: parking_lot::Condvar,
}

impl WindowLayoutSaveTracker {
    fn start(self: &Arc<Self>) -> WindowLayoutSaveJob {
        *self.pending.lock() += 1;
        WindowLayoutSaveJob {
            tracker: Arc::clone(self),
        }
    }

    fn flush(&self) {
        let mut pending = self.pending.lock();
        while *pending != 0 {
            self.drained.wait(&mut pending);
        }
    }
}

struct WindowLayoutSaveJob {
    tracker: Arc<WindowLayoutSaveTracker>,
}

impl Drop for WindowLayoutSaveJob {
    fn drop(&mut self) {
        let mut pending = self.tracker.pending.lock();
        *pending = pending.saturating_sub(1);
        if *pending == 0 {
            self.tracker.drained.notify_all();
        }
    }
}

fn flush_window_layout_saves_before_final<R>(
    tracker: &WindowLayoutSaveTracker,
    save_final: impl FnOnce() -> R,
) -> R {
    tracker.flush();
    save_final()
}

/// Identity guard for [`kill_process_by_pid`]: OS pids recycle, so a pid taken
/// from a possibly-stale `remote.json` may now belong to an unrelated process.
/// Only a process whose name or executable file name starts with "okena" (the
/// `okena`/`okena-daemon` binaries) may be killed. Pure so it's unit-testable.
fn is_okena_process(name: Option<&str>, exe_file_name: Option<&str>) -> bool {
    let is_okena = |s: &str| s.starts_with("okena");
    name.is_some_and(is_okena) || exe_file_name.is_some_and(is_okena)
}

/// Best-effort kill a process by pid — SIGKILL on Unix, `TerminateProcess` on
/// Windows, matching `std::process::Child::kill`. Used by the UI-owned daemon
/// lifecycle to reap a daemon we own but hold no `Child` for: a restart spawns a
/// *detached* successor, known to us only by the pid it advertises in
/// `remote.json`. A pid of 0 (unknown) or an already-dead process is a no-op.
/// Refuses (warn + skip) when the process at that pid doesn't look like an okena
/// binary — see [`is_okena_process`].
fn kill_process_by_pid(pid: u32) {
    if pid == 0 {
        return;
    }
    use sysinfo::{Pid, ProcessesToUpdate, System};
    let spid = Pid::from_u32(pid);
    let mut sys = System::new();
    sys.refresh_processes(ProcessesToUpdate::Some(&[spid]), true);
    if let Some(proc) = sys.process(spid) {
        let name = proc.name().to_str();
        let exe_file_name = proc
            .exe()
            .and_then(|p| p.file_name())
            .and_then(|n| n.to_str());
        if !is_okena_process(name, exe_file_name) {
            log::warn!(
                "Refusing to kill pid {pid}: process {name:?} (exe {exe_file_name:?}) is not an okena binary — the pid was likely recycled"
            );
            return;
        }
        proc.kill();
    }
}

fn hand_off_ui_owned_daemon(mut spawned_child: Option<std::process::Child>) {
    let Some(daemon) = okena_remote_server::local::running_daemon() else {
        if let Some(child) = spawned_child.as_mut() {
            let _ = child.kill();
            let _ = child.wait();
        }
        return;
    };
    if !daemon.ui_owned {
        log::info!("Leaving standalone local daemon pid {} running", daemon.pid);
        return;
    }

    let owns_current_process = spawned_child
        .as_ref()
        .is_some_and(|child| child.id() == daemon.pid);
    match okena_remote_server::local::request_local_shutdown(&daemon) {
        Ok(outcome) if outcome.accepted && outcome.active_clients == 0 => {
            if !okena_remote_server::local::wait_for_pid_exit(daemon.pid, Duration::from_secs(3)) {
                if let Some(child) = spawned_child.as_mut().filter(|_| owns_current_process) {
                    let _ = child.kill();
                } else {
                    // No owned `Child` handle — e.g. a detached post-restart
                    // successor we only know by the pid it advertises. Reap it by
                    // pid, guarded by the is_okena_process recycle check, so a
                    // UI-owned daemon we own the lifecycle of never lingers.
                    log::info!(
                        "UI-owned daemon pid {} did not exit gracefully; reaping by pid",
                        daemon.pid
                    );
                    kill_process_by_pid(daemon.pid);
                }
            }
            if let Some(child) = spawned_child.as_mut().filter(|_| owns_current_process) {
                let _ = child.wait();
            }
        }
        Ok(outcome) if outcome.accepted => {
            log::info!(
                "UI-owned daemon shutdown armed until {} other client(s) disconnect",
                outcome.active_clients
            );
        }
        Ok(_) => {
            log::info!("Local daemon declined UI lifecycle handoff");
        }
        Err(error) => {
            if let Some(child) = spawned_child.as_mut().filter(|_| owns_current_process) {
                log::warn!("Shutdown request failed ({error}); killing owned daemon child");
                let _ = child.kill();
                let _ = child.wait();
            } else {
                log::warn!(
                    "Shutdown request failed ({error}); refusing to kill daemon without a matching child handle"
                );
            }
        }
    }
}

/// Main application state and view
pub struct Okena {
    /// The single, always-present main window. Closing it quits the app
    /// (per the multi-window PRD's main-is-special invariant).
    main_window: Entity<WindowView>,
    /// OS window handle of the main window. Captured from `window.window_handle()`
    /// in `Okena::new`'s `cx.open_window` build closure (see main.rs). Used by
    /// the remote-bridge command loop to resolve actions to the focused
    /// window's per-window `FocusManager` per PRD cri 13.
    pub(super) main_window_handle: AnyWindowHandle,
    /// Ephemeral extras spawned at runtime, keyed by `WindowId::Extra(uuid)`.
    /// Populated by the workspace observer in `handle_extra_windows_changed`
    /// when `WorkspaceData.extra_windows` gains a new entry; the matching
    /// `Entity<WindowView>` is registered immediately after `cx.open_window`
    /// succeeds (see `extras.rs`).
    extra_windows: HashMap<WindowId, Entity<WindowView>>,
    /// OS window handles for extras, keyed by `WindowId::Extra(uuid)`. Populated
    /// alongside `extra_windows` in `extras.rs::open_extra_window`. Same
    /// purpose as `main_window_handle` — focused-window resolution at the
    /// remote-bridge boundary (PRD cri 13).
    pub(super) extra_window_handles: HashMap<WindowId, AnyWindowHandle>,
    pub(crate) workspace: Entity<Workspace>,
    pub(crate) terminals: TerminalsRegistry,
    /// Visible-project set the scrollback pass last acted on, so it can skip
    /// the walk when nothing moved. Cleared when the depth itself changes.
    scrollback_visible_projects: parking_lot::Mutex<Option<std::collections::HashSet<String>>>,
    /// Track which detached windows we've already opened
    pub(crate) opened_detached_windows: HashSet<String>,
    /// Remote connection manager. Held so extras spawned at runtime can
    /// be wired with the same singleton main was wired with at startup
    /// (`open_extra_window` calls `set_remote_manager` on the new view).
    remote_manager: Entity<RemoteConnectionManager>,
    /// The settings this client last mirrored to the daemon (minus the
    /// client-local `remote_connections`). Local edits are sent as a delta
    /// against it, so a stale field never overwrites another client's change.
    last_settings_sent: serde_json::Value,
    /// Exact terminal panes dirtied during the current app-wide frame window.
    /// The idle-to-active edge is presented immediately; sustained activity is
    /// coalesced while parsing and notification handling remain immediate.
    terminal_activity_repaints: ActivityRepaintBatch<String>,
    /// Independent, lower-frequency presentation stream for sidebar activity
    /// indicators and activity ordering. Terminal panes retain their 20 ms path.
    sidebar_activity_repaints: ActivityRepaintThrottle,
    /// Paces terminal repaints of windows without OS focus while
    /// `cap_unfocused_window_fps` is on and of panes that only rewrite one
    /// line, and holds the panes it deferred.
    repaint_pacer: WindowRepaintPacer<WindowId, String>,
    pending_title_repaints: title_repaints::PendingTitleRepaints<WindowId>,
    /// Native notification clicks are routed to the originating pane on the UI thread.
    notification_jump_tx: async_channel::Sender<notifications::NotificationJump>,
    /// Child this GUI spawned, retained for owner-checked recovery fallback.
    spawned_daemon: Option<std::process::Child>,
    /// A rebuilt successor already owns the daemon; quitting must not shut it down.
    preserve_daemon_on_quit: bool,
    /// Single-flight guard for the relaunch into an update: a repeated restart
    /// push must not start a second successor.
    relaunching_for_update: bool,
    /// Single-flight guard for the local-daemon recovery task: set while a
    /// recovery loop runs so repeat `LocalConnectionFailed` events don't stack
    /// up parallel recoveries (each would re-run `ensure_local_daemon`).
    recovering: Arc<AtomicBool>,
    /// Set at the start of the quit handler so an in-flight (or newly triggered)
    /// recovery bails instead of resurrecting the connection or spawning a
    /// daemon we'd immediately orphan. Guards the part-B quit path's
    /// `remove_connection` from being mistaken for a recoverable failure.
    /// Also set from the main window's close handler (see main.rs) so pending
    /// extra-window forgets never commit during app teardown.
    quitting: Arc<AtomicBool>,
    /// Deferred forgets for OS-closed extra windows — see
    /// `extras.rs::handle_extra_window_os_close` for the quit-vs-close story.
    pending_extra_forgets: extras::PendingExtraForgets,
}

/// Serialize the settings this client mirrors to the daemon. On failure the
/// baseline becomes `Null`, which makes the next delta the full settings.
fn mirrored_settings(settings: &crate::workspace::persistence::AppSettings) -> serde_json::Value {
    okena_app_core::remote_config::shared_settings_value(settings).unwrap_or_else(|error| {
        log::error!("Failed to encode settings update: {error}");
        serde_json::Value::Null
    })
}

/// Record the running version as seen, posting the one-time post-update toast
/// first when it is due — see
/// `okena_ext_updater::whats_new::whats_new_nudge` for the rules.
fn nudge_whats_new(cx: &mut App) {
    use crate::workspace::toast::{Toast, ToastAction, ToastActionStyle, ToastManager};
    use okena_ext_updater::whats_new::{Nudge, whats_new_nudge};

    let Some(running) = cx
        .try_global::<okena_ext_updater::GlobalUpdateInfo>()
        .map(|global| global.0.app_version())
    else {
        return;
    };
    let settings = crate::settings::settings_entity(cx);
    let (seen, enabled) = {
        let settings = &settings.read(cx).settings;
        (
            settings.whats_new_seen_version.clone(),
            settings.show_whats_new_after_update,
        )
    };
    match whats_new_nudge(seen.as_deref(), &running, enabled) {
        Nudge::Nothing => return,
        Nudge::RecordOnly => {}
        Nudge::Toast => ToastManager::post(
            Toast::info(format!("Okena v{running} — see what's new"))
                .with_ttl(Duration::from_secs(30))
                .with_actions(vec![ToastAction::new(
                    crate::soft_close::WHATS_NEW_OPEN_ACTION,
                    "What's new",
                    ToastActionStyle::Primary,
                )]),
            cx,
        ),
    }
    settings.update(cx, |state, cx| {
        state.set_whats_new_seen_version(Some(running), cx);
    });
}

impl Okena {
    pub fn new(
        workspace_data: WorkspaceData,
        client_project_layouts: HashMap<String, crate::workspace::state::LayoutNode>,
        local_daemon: okena_remote_server::local::EnsuredDaemon,
        window: &mut Window,
        cx: &mut Context<Self>,
    ) -> Self {
        // Create workspace entity. The GUI is always a thin daemon client: the
        // daemon owns persistence + the instance lock and is the single writer,
        // so the GUI's `Workspace` is a pure mirror with no autosave.
        let (show_hidden_worktrees_when_focused, hide_projects_without_terminals) = {
            let settings = &crate::settings::settings_entity(cx).read(cx).settings;
            (
                settings.worktree.show_hidden_when_focused,
                settings.hide_projects_without_terminals,
            )
        };
        let workspace = cx.new(|_cx| {
            let mut workspace = Workspace::new(workspace_data);
            workspace.seed_client_project_layouts(client_project_layouts);
            workspace.set_show_hidden_worktrees_when_focused(show_hidden_worktrees_when_focused);
            workspace.set_hide_projects_without_terminals(hide_projects_without_terminals);
            workspace
        });
        cx.set_global(GlobalWorkspace(workspace.clone()));
        {
            use crate::views::overlays::settings_panel::refresh_recovery_hooks;
            let workspace = workspace.clone();
            let settings = crate::settings::settings_entity(cx);
            let key = |s: &okena_workspace::settings::AppSettings| {
                (
                    s.auto_resume_agent_sessions,
                    s.extension_settings
                        .get("claude-code")
                        .and_then(|v| v.get("config_dir"))
                        .cloned(),
                )
            };
            let mut last = key(&settings.read(cx).settings);
            refresh_recovery_hooks(&workspace, None, cx);
            cx.observe(&settings, move |_, settings, cx| {
                let next = key(&settings.read(cx).settings);
                if last != next {
                    last = next;
                    refresh_recovery_hooks(&workspace, None, cx);
                }
            })
            .detach();
        }

        // Shared terminals registry — one per Okena instance, threaded into
        // every WindowView (main + extras). Each TerminalPane looks up the
        // existing Arc<Terminal> for its terminal_id from this registry; if
        // each window had its own registry, an extra rendering a project
        // already shown in main would create a NEW Terminal model and PTY
        // bytes (which feed the original Arc<Terminal>) would never reach
        // the extra's content pane.
        let terminals: TerminalsRegistry =
            Arc::new(parking_lot::Mutex::new(std::collections::HashMap::new()));

        // Create the main window's per-window view, sharing the registry.
        let terminals_for_main = terminals.clone();
        let main_window = cx.new(|cx| {
            WindowView::new(
                WindowId::Main,
                workspace.clone(),
                terminals_for_main,
                window,
                cx,
            )
        });

        // Listen for cross-window requests (e.g. "jump into a project's terminal"
        // from the Switch Project overlay). Okena is the only place that holds
        // every window's view + OS handle, so it executes these.
        cx.subscribe(&main_window, Self::handle_window_view_event)
            .detach();

        // Create remote connection manager and wire to main window
        let remote_manager = cx.new(|cx| RemoteConnectionManager::new(terminals.clone(), cx));
        let extension_manager = remote_manager.downgrade();
        cx.set_global(okena_extensions::ExtensionActions::new(
            move |connection_id, action, cx| {
                let Some(manager) = extension_manager.upgrade() else {
                    return gpui::Task::ready(Err("Daemon connection is unavailable".into()));
                };
                manager.update(cx, |manager, cx| {
                    manager.send_action_with_result(connection_id, action, cx)
                })
            },
        ));
        main_window.update(cx, |rv, cx| {
            rv.set_remote_manager(remote_manager.clone(), window, cx);
        });

        // Register the implicit, trusted loopback connection to our local
        // daemon so its projects mirror into the GUI. A spawned child handle is
        // retained for bounded fallback cleanup if graceful UI lifecycle handoff
        // fails; an attached daemon is never force-killed. The connection uses a
        // fixed id so it's recognizable and dedup-safe, and is never written to
        // settings — `add_connection` does not persist, and the only insertion
        // site (`OverlayManagerEvent::RemoteConnected`) is never fired for it.
        let spawned_daemon = {
            let ensured = local_daemon;
            let cfg = ensured.connection_config();
            if let Err(e) = remote_manager.update(cx, |rm, cx| rm.add_connection(cfg, cx)) {
                eprintln!("Failed to register local-daemon loopback connection: {e}");
                std::process::exit(1);
            }
            ensured.spawned
        };

        // Auto-connect to saved connections with valid tokens after the
        // reserved local-daemon connection is present. Saved user-managed
        // remotes that point at the same endpoint are skipped by the manager;
        // the implicit local connection is the authoritative one.
        remote_manager.update(cx, |rm, cx| {
            rm.auto_connect_all(cx);
            rm.start_token_refresh_task(cx);
        });

        // Observe window bounds changes to force re-render
        cx.observe_window_bounds(window, |_this, _window, cx| {
            cx.notify();
        })
        .detach();

        // Channel for clicked desktop notifications → "jump to that pane".
        let (notification_jump_tx, notification_jump_rx) = async_channel::unbounded();

        let main_window_handle = window.window_handle();

        let mut manager = Self {
            main_window,
            main_window_handle,
            extra_windows: HashMap::new(),
            extra_window_handles: HashMap::new(),
            workspace: workspace.clone(),
            terminals,
            scrollback_visible_projects: parking_lot::Mutex::new(None),
            opened_detached_windows: HashSet::new(),
            remote_manager: remote_manager.clone(),
            last_settings_sent: mirrored_settings(&crate::settings::settings(cx)),
            terminal_activity_repaints: ActivityRepaintBatch::default(),
            sidebar_activity_repaints: ActivityRepaintThrottle::default(),
            repaint_pacer: WindowRepaintPacer::new(),
            pending_title_repaints: Default::default(),
            notification_jump_tx,
            spawned_daemon,
            preserve_daemon_on_quit: false,
            relaunching_for_update: false,
            recovering: Arc::new(AtomicBool::new(false)),
            quitting: Arc::new(AtomicBool::new(false)),
            pending_extra_forgets: extras::PendingExtraForgets::default(),
        };

        // Route clicked desktop notifications back to their originating pane.
        manager.start_notification_click_loop(notification_jump_rx, cx);

        // Only the PTY-owning daemon answers OSC color queries. Share the
        // resolved OS appearance with our local daemon so Auto matches the
        // desktop, including OS appearance changes. Never persist this as a
        // theme preference or send it to user-managed remote connections.
        let theme = crate::theme::theme_entity(cx);
        let mut last_is_dark = theme.read(cx).system_is_dark();
        manager.sync_system_appearance(cx);
        cx.observe(&theme, move |this, theme, cx| {
            let is_dark = theme.read(cx).system_is_dark();
            if is_dark != last_is_dark {
                last_is_dark = is_dark;
                this.sync_system_appearance(cx);
            }
        })
        .detach();

        // Keep the workspace's copies of `worktree.show_hidden_when_focused`
        // and `hide_projects_without_terminals` in step with settings — both
        // local edits and ones the daemon pushes — so every window's
        // visible-project set follows the toggles live.
        {
            let workspace = workspace.clone();
            let settings = crate::settings::settings_entity(cx);
            cx.observe(&settings, move |_this, settings, cx| {
                let settings = &settings.read(cx).settings;
                let show = settings.worktree.show_hidden_when_focused;
                let hide_empty = settings.hide_projects_without_terminals;
                workspace.update(cx, |ws, cx| {
                    let show_changed = ws.set_show_hidden_worktrees_when_focused(show);
                    let hide_changed = ws.set_hide_projects_without_terminals(hide_empty);
                    if show_changed || hide_changed {
                        cx.notify();
                    }
                });
            })
            .detach();
        }

        // Fire OS notifications for remote (daemon-served) terminals. Their PTY
        // output never reaches the local PTY event loop above — it arrives over
        // the WS and is only parsed by the remote activity pump, which drains
        // each terminal's pending bytes (populating the OSC 9/777/99 + bell
        // queues) but doesn't fire OS bubbles. The pump emits the advanced
        // terminal ids here so we reuse the exact same focus-suppressed,
        // settings-gated notification path the local loop uses. Without this,
        // notifications from real (remote) terminals would be parsed and then
        // silently dropped in the daemon-client model.
        {
            let remote_manager = remote_manager.clone();
            let settings = crate::settings::settings_entity(cx);
            cx.subscribe(&settings, move |this, _settings, event, cx| {
                let crate::settings::SettingsEvent::Changed(settings) = event;
                let next = mirrored_settings(settings);
                let patch =
                    okena_app_core::remote_config::settings_delta(&this.last_settings_sent, &next);
                this.last_settings_sent = next;
                if patch.as_object().is_some_and(|fields| fields.is_empty()) {
                    return;
                }
                remote_manager.update(cx, |manager, cx| {
                    manager.send_action(
                        okena_transport::client::LOCAL_DAEMON_CONNECTION_ID,
                        okena_core::api::ActionRequest::SetSettings { patch },
                        cx,
                    );
                });
            })
            .detach();
        }

        // Agent usage: the daemon polls Claude Code / Codex. Mirror its
        // snapshot into the global the usage widgets read, and route their
        // refresh requests (popover opened) and pool history reads back to
        // the daemons.
        {
            let store = okena_usage::GlobalDaemonUsage::entity(cx);
            let weak_manager = remote_manager.downgrade();
            let history_manager = remote_manager.downgrade();
            store.update(cx, |store, _| {
                store.set_refresh(std::rc::Rc::new(move |provider, cx: &mut App| {
                    weak_manager.upgrade().is_some_and(|manager| {
                        manager.read(cx).request_usage_refresh(
                            okena_transport::client::LOCAL_DAEMON_CONNECTION_ID,
                            Some(provider),
                        )
                    })
                }));
                store.set_pool_history(std::rc::Rc::new(
                    move |connection_id, account_id, cx: &mut App| {
                        let Some(manager) = history_manager.upgrade() else {
                            return gpui::Task::ready(Err(
                                "Daemon connection is unavailable".into()
                            ));
                        };
                        manager.update(cx, |manager, cx| {
                            manager.pool_account_history(connection_id, account_id, cx)
                        })
                    },
                ));
            });
        }

        // The first start after an update gets a one-time toast that opens
        // What's New; a fresh install only records the running version.
        // Placed after the settings subscription above so the recorded version
        // reaches the daemon (the action queue holds it until the loopback
        // connection is up).
        nudge_whats_new(cx);

        cx.subscribe(&remote_manager, |this, _rm, event, cx| match event {
            RemoteManagerEvent::TerminalTitlesChanged(ids) => {
                // Only windows showing the terminal; others would spend a paced
                // frame slot and a flush timer on nothing.
                for view in std::iter::once(&this.main_window).chain(this.extra_windows.values()) {
                    let view = view.read(cx);
                    let shown: Vec<String> = ids
                        .iter()
                        .filter(|id| view.shows_terminal(id, cx))
                        .cloned()
                        .collect();
                    if !shown.is_empty() {
                        this.pending_title_repaints
                            .queue([view.window_id()], &shown);
                    }
                }
                // The pump emits TerminalActivity for these IDs immediately
                // afterwards. Schedule only there to avoid a duplicate frame.
            }
            RemoteManagerEvent::TerminalActivity(terminal_ids) => {
                if !terminal_ids.is_empty() {
                    for terminal_id in terminal_ids {
                        okena_core::latency_probe::client_activity_received(terminal_id);
                    }
                    // Parsing already happened in the manager pump. Present the
                    // first output immediately, then coalesce sustained output,
                    // while notification and clipboard semantics stay immediate.
                    this.queue_terminal_activity_repaints(terminal_ids, cx);
                    this.process_terminal_notifications(terminal_ids, cx);
                    this.process_clipboard_writes(terminal_ids, cx);
                    // Answer (or, when disabled, drop) OSC 52 clipboard *read*
                    // requests for remote terminals. The clipboard physically
                    // lives on this client machine, so the reply must be
                    // produced here and written back over the terminal's
                    // RemoteTransport to the daemon PTY. Without this the dead
                    // local PTY loop's clipboard-read handling no longer runs,
                    // leaving remote OSC 52 reads unanswered.
                    this.process_clipboard_reads(terminal_ids, cx);
                }
            }
            RemoteManagerEvent::TerminalFocusRequested {
                project_id,
                terminal_id,
                window,
            } => {
                let expand_terminal_list = crate::settings::settings_entity(cx)
                    .read(cx)
                    .settings
                    .expand_terminal_list_on_open;
                this.jump_to_terminal(
                    project_id,
                    terminal_id,
                    *window,
                    Some(expand_terminal_list),
                    cx,
                );
            }
            RemoteManagerEvent::ProjectVisibilityRequested {
                project_id,
                show,
                window,
            } => {
                this.apply_project_visibility_request(project_id, *show, *window, cx);
            }
            RemoteManagerEvent::FullscreenRequested {
                project_id,
                terminal_id,
                window,
            } => {
                this.apply_fullscreen_request(project_id, terminal_id.as_deref(), *window, cx);
            }
            RemoteManagerEvent::ProjectPlacementRequested { project_id, window } => {
                let window = *window;
                this.workspace.update(cx, |ws, cx| {
                    ws.request_project_placement(window, project_id, cx);
                });
            }
            RemoteManagerEvent::ProjectLayoutRequested { mode, window } => {
                this.apply_project_layout_request(*mode, *window, cx);
            }
            RemoteManagerEvent::StatusLanesRequested {
                project_id,
                on,
                window,
            } => {
                this.apply_status_lanes_request(project_id, *on, *window, cx);
            }
            RemoteManagerEvent::OverviewStatusLanesRequested { on, window } => {
                this.apply_overview_status_lanes_request(*on, *window, cx);
            }
            RemoteManagerEvent::AppRestartRequested(request) => {
                this.relaunch_for_update(request.clone(), cx);
            }
            // Local daemon connection dead-ended — re-run discovery/ensure so
            // the GUI recovers instead of staying wedged on a dead socket.
            RemoteManagerEvent::LocalConnectionFailed => {
                this.recover_local_daemon(cx);
            }
            // Every host's usage is mirrored per connection; the widgets'
            // main snapshot stays the desktop's own daemon.
            RemoteManagerEvent::UsageChanged { connection_id } => {
                this.sync_host_usage(connection_id, cx);
                if connection_id == okena_transport::client::LOCAL_DAEMON_CONNECTION_ID {
                    this.sync_daemon_usage(cx);
                }
            }
            RemoteManagerEvent::SettingsChanged(settings) => {
                // Initial/reconnected daemon snapshots also restore the
                // transient appearance after a daemon restart.
                this.sync_system_appearance(cx);
                let settings = settings.as_ref().clone();
                let mode = settings.theme_mode;
                let custom_id = settings.custom_theme_id.clone();
                // The daemon's copy is now this client's baseline, so the next
                // local edit diffs against it instead of re-sending its fields.
                this.last_settings_sent = mirrored_settings(&settings);
                this.apply_scrollback_setting(settings.scrollback_lines, cx);
                crate::settings::settings_entity(cx).update(cx, |state, cx| {
                    state.replace_from_daemon(settings.clone(), cx);
                });

                if let Some(global_theme) = cx.try_global::<crate::theme::GlobalTheme>() {
                    let theme = global_theme.0.clone();
                    theme.update(cx, |theme, cx| {
                        if mode == crate::theme::ThemeMode::Custom
                            && let Some(custom_id) = custom_id.as_ref()
                            && let Some((_, colors)) = crate::theme::load_custom_themes()
                                .into_iter()
                                .find(|(info, _)| info.id == format!("custom:{custom_id}"))
                        {
                            theme.set_custom_colors(colors);
                            theme.set_mode(crate::theme::ThemeMode::Custom);
                        } else {
                            theme.set_mode(mode);
                        }
                        cx.notify();
                    });
                }
            }
        })
        .detach();

        // Kill orphaned terminals when projects are deleted
        cx.observe(&workspace, move |this, workspace, cx| {
            let kills = workspace.update(cx, |ws, _| ws.drain_pending_terminal_kills());
            if !kills.is_empty() {
                let mut reg = this.terminals.lock();
                for tid in &kills {
                    reg.remove(tid);
                }
            }
        })
        .detach();

        let window_layout_saves = Arc::new(WindowLayoutSaveTracker::default());

        // Flush soft-closed terminals on quit. Their grace timer can't fire once
        // the app is gone, so tear the PTYs down here — otherwise a terminal
        // closed seconds before quitting would leak its persistent (dtach/tmux)
        // session. on_app_quit fires for every exit path.
        cx.on_app_quit(move |this: &mut Self, cx| {
            let ids = this.workspace.update(cx, |ws, _| ws.drain_pending_closes());
            if !ids.is_empty() {
                let mut reg = this.terminals.lock();
                for tid in &ids {
                    reg.remove(tid);
                }
            }
            async {}
        })
        .detach();

        // Hand UI-owned lifecycle to the daemon on quit. It exits after the
        // final client disconnects; standalone daemons are left running.
        let final_window_layout_saves = window_layout_saves.clone();
        cx.on_app_quit(move |this: &mut Self, cx| {
            // Stop any recovery from resurrecting the connection or spawning a
            // daemon while we tear down (esp. the remove_connection just below).
            this.quitting.store(true, Ordering::SeqCst);
            let (final_layout, project_layouts) = {
                let workspace = this.workspace.read(cx);
                (workspace.data().clone(), workspace.client_project_layouts())
            };
            // Disconnect our own loopback connection before handing lifecycle
            // to the daemon, so its live-client count excludes this GUI.
            this.remote_manager.update(cx, |rm, cx| {
                rm.remove_connection(okena_transport::client::LOCAL_DAEMON_CONNECTION_ID, cx);
            });
            if this.preserve_daemon_on_quit {
                if let Some(child) = this.spawned_daemon.as_mut() {
                    let _ = child.try_wait();
                }
                this.spawned_daemon = None;
            } else {
                hand_off_ui_owned_daemon(this.spawned_daemon.take());
            }
            let window_layout_saves = final_window_layout_saves.clone();
            async move {
                if let Err(error) = smol::unblock(move || {
                    flush_window_layout_saves_before_final(&window_layout_saves, || {
                        crate::workspace::persistence::save_window_layout(
                            &final_layout,
                            project_layouts,
                        )
                    })
                })
                .await
                {
                    log::error!("Failed to save final window layout: {error}");
                }
            }
        })
        .detach();

        // Set up observer for detached terminals
        cx.observe(&workspace, move |this, workspace, cx| {
            this.handle_detached_terminals_changed(workspace, cx);
        })
        .detach();

        // Open an OS window per fresh `WorkspaceData.extra_windows` entry —
        // slice 05 keystone. The data-layer `Workspace::spawn_extra_window`
        // mutation push fires this observer; the diff against
        // `Okena.extra_windows` is the spawn signal.
        cx.observe(&workspace, |this, _workspace, cx| {
            this.handle_extra_windows_changed(cx);
        })
        .detach();

        // Client-owned window-layout autosave. The GUI (not the daemon) owns its
        // window PRESENTATION — which windows are open, their OS bounds, and
        // per-window viewport. The `observe_window_bounds → set_os_bounds` wiring
        // in `WindowView::new` and the spawn/close mutations all bump
        // `data_version`; this debounced observer persists the window layout to
        // window-layout.json (NEVER workspace.json — the daemon is its single
        // writer). Mirrors the daemon's workspace autosave. Without it, the
        // captured bounds + extra-window set are lost on exit and only one window
        // reopens next launch.
        {
            let save_pending = Arc::new(AtomicBool::new(false));
            let last_saved_version = Arc::new(AtomicU64::new(0));
            let workspace_for_save = workspace.clone();
            let window_layout_saves = window_layout_saves.clone();
            cx.observe(&workspace, move |this, ws_entity, cx| {
                let current_version = ws_entity.read(cx).data_version();
                if current_version == last_saved_version.load(Ordering::Relaxed) {
                    return;
                }
                save_pending.store(true, Ordering::Relaxed);

                let save_pending = save_pending.clone();
                let last_saved = last_saved_version.clone();
                let workspace = workspace_for_save.clone();
                let window_layout_saves = window_layout_saves.clone();
                let quitting = this.quitting.clone();
                cx.spawn(async move |_, cx| {
                    smol::Timer::after(Duration::from_millis(500)).await;
                    // Quit already captured the layout before disconnecting the daemon.
                    if !quitting.load(Ordering::SeqCst)
                        && save_pending.swap(false, Ordering::Relaxed)
                    {
                        let (data, project_layouts, version) = cx.update(|cx| {
                            let ws = workspace.read(cx);
                            (
                                ws.data().clone(),
                                ws.client_project_layouts(),
                                ws.data_version(),
                            )
                        });
                        // Register after the snapshot but before the first yield,
                        // so quit cannot miss a stale snapshot queued for blocking I/O.
                        let save_job = window_layout_saves.start();
                        let save_result = smol::unblock(move || {
                            let _save_job = save_job;
                            crate::workspace::persistence::save_window_layout(
                                &data,
                                project_layouts,
                            )
                        })
                        .await;
                        match save_result {
                            Ok(()) => last_saved.store(version, Ordering::Relaxed),
                            Err(e) => log::error!("Failed to save window layout: {}", e),
                        }
                    }
                })
                .detach();
            })
            .detach();
        }

        // Scrub stale focus across every window's FocusManager on each
        // workspace change. Deleting a project from one window can leave
        // another window's focus pointing at a now-gone project; without
        // this, the orphaned window renders a ghost zoom of the deleted
        // project (or worse, panics on missing data).
        cx.observe(&workspace, |this, workspace, cx| {
            let valid_ids: HashSet<String> = workspace
                .read(cx)
                .projects()
                .iter()
                .map(|p| p.id.clone())
                .collect();
            let mut fms: Vec<Entity<crate::workspace::focus::FocusManager>> =
                Vec::with_capacity(1 + this.extra_windows.len());
            fms.push(this.main_window.read(cx).focus_manager());
            for view in this.extra_windows.values() {
                fms.push(view.read(cx).focus_manager());
            }
            for fm in fms {
                fm.update(cx, |fm, cx| {
                    if fm.clear_stale_focus(|id| valid_ids.contains(id)) {
                        cx.notify();
                    }
                });
            }
        })
        .detach();

        // Keep the daemon's view of this client's viewport current — it scopes
        // the `gh` PR/CI fan-out to it. See `publish_visible_projects`.
        cx.observe(&workspace, |this, _workspace, cx| {
            this.publish_visible_projects(cx);
            this.publish_windows(cx);
        })
        .detach();

        // Linux starts its platform event loop only after the application
        // startup callback returns. Use the foreground executor so restored
        // Wayland windows are created on the first live event-loop turn, while
        // retaining Okena strongly until the one-shot restore has completed.
        let okena = cx.entity();
        cx.spawn(async move |_, cx| {
            cx.update(|cx| {
                okena.update(cx, |this, cx| {
                    this.handle_extra_windows_changed(cx);
                });
            });
        })
        .detach();

        // Note: updater is now handled by the okena-ext-updater extension.
        // GlobalUpdateInfo is set in main.rs via okena_ext_updater::init().

        manager
    }
}

impl Okena {
    /// Declare this client's viewport to every connection.
    ///
    /// The daemon scopes its `gh` PR/CI fan-out to the projects it believes are
    /// visible, but visibility is client-owned presentation state — it lives in
    /// `window-layout.json` under client-side window ids the daemon never sees.
    /// Without this declaration a project the user is looking at can sit
    /// outside that scope and keep a stale PR/CI badge indefinitely.
    ///
    /// A window's fullscreen project counts as rendered even when hidden in
    /// that window's overview: fullscreen draws the project's git header too.
    fn publish_visible_projects(&self, cx: &mut Context<Self>) {
        let mut visible = self.workspace.read(cx).all_visible_project_ids();
        let focus_managers: Vec<Entity<crate::workspace::focus::FocusManager>> =
            std::iter::once(&self.main_window)
                .chain(self.extra_windows.values())
                .map(|view| view.read(cx).focus_manager())
                .collect();
        for focus_manager in focus_managers {
            if let Some(project_id) = focus_manager.read(cx).fullscreen_project_id() {
                visible.insert(project_id.to_string());
            }
        }
        self.remote_manager.update(cx, |manager, _cx| {
            manager.publish_visible_projects(&visible)
        });
        self.sync_hidden_project_scrollback(&visible, cx);
    }

    /// Declare this client's open windows to every connection, so `okena ls`
    /// lists them and `--window` resolves to them. Windows are client-owned;
    /// the daemon otherwise only knows its synthetic main window.
    pub(super) fn publish_windows(&self, cx: &mut Context<Self>) {
        let active = self.active_window_id(cx);
        let ws = self.workspace.read(cx);
        let open = std::iter::once(WindowId::Main).chain(
            ws.data()
                .extra_windows
                .iter()
                .map(|w| WindowId::Extra(w.id))
                .filter(|id| self.extra_windows.contains_key(id)),
        );
        let windows: Vec<okena_core::api::ApiWindow> = open
            .map(|id| okena_core::api::ApiWindow {
                id: id.to_wire(),
                kind: if id == WindowId::Main {
                    "main"
                } else {
                    "extra"
                }
                .to_string(),
                active: active == Some(id),
                focused_project_id: None,
                focused_terminal_id: None,
                fullscreen: None,
                visible_project_ids: ws
                    .visible_projects(id, None, false)
                    .iter()
                    .map(|p| p.id.clone())
                    .collect(),
                folder_filter: None,
                bounds: None,
                sidebar_open: None,
            })
            .collect();
        self.remote_manager
            .update(cx, |manager, _cx| manager.publish_windows(&windows));
    }

    /// Free the scrollback of terminals in projects no window is showing, and
    /// restore it when one comes back.
    ///
    /// The client mirrors every terminal the daemon has, not just the ones it
    /// renders, because bells, OSC notifications, titles and clipboard requests
    /// from a background project still have to reach the user. What it does not
    /// need is that project's *history*: nothing can scroll a pane that is not
    /// on screen. Keeping it costs a full grid per hidden terminal, up to ~50 MB
    /// each once filled, which on a workspace with dozens of background projects
    /// is most of the client's memory.
    ///
    /// The daemon still holds the full history, so re-showing a project restores
    /// the cap and history refills from there. Scrollback recorded while hidden
    /// is lost — the same trade the web client already makes, where switching
    /// projects unsubscribes and drops the buffer outright.
    fn sync_hidden_project_scrollback(
        &self,
        visible: &std::collections::HashSet<String>,
        cx: &mut Context<Self>,
    ) {
        let full = okena_terminal::terminal::process_scrollback_lines();
        // This runs from the visible-projects tick, which fires on every
        // workspace mutation — including activity bumps on PTY output. Walking
        // every project's layout allocates, so do it only when the visible set
        // actually moved. `set_scrollback_lines` resizes the grid that holds
        // history even while the app is in the alternate screen, so there is
        // nothing to catch up on later.
        {
            let mut last = self.scrollback_visible_projects.lock();
            if last.as_ref() == Some(visible) {
                return;
            }
            *last = Some(visible.clone());
        }

        let by_project: Vec<(bool, Vec<String>)> = {
            let workspace = self.workspace.read(cx);
            workspace
                .projects()
                .iter()
                .map(|project| {
                    (
                        visible.contains(&project.id),
                        workspace.all_terminal_ids_for_project(&project.id),
                    )
                })
                .collect()
        };

        let registry = self.terminals.lock();
        for (is_visible, terminal_ids) in by_project {
            let depth = scrollback_depth_for(is_visible, full);
            for terminal_id in terminal_ids {
                if let Some(terminal) = registry.get(&terminal_id) {
                    terminal.set_scrollback_lines(depth);
                }
            }
        }
    }

    fn queue_terminal_activity_repaints(
        &mut self,
        terminal_ids: &[String],
        cx: &mut Context<Self>,
    ) {
        let input_response_ids: Vec<_> = {
            let registry = self.terminals.lock();
            terminal_ids
                .iter()
                .filter(|terminal_id| {
                    registry
                        .get(*terminal_id)
                        .is_some_and(|terminal| terminal.take_input_repaint_request())
                })
                .cloned()
                .collect()
        };

        let decision = self
            .terminal_activity_repaints
            .queue_activity(terminal_ids.iter().cloned(), input_response_ids);
        if !decision.immediate.is_empty() {
            let immediate_ids: Vec<_> = decision.immediate.into_iter().collect();
            self.present_terminal_activity_repaints(&immediate_ids, false, cx);
        }
        if !decision.start_timer {
            return;
        }

        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            loop {
                cx.background_executor()
                    .timer(TERMINAL_ACTIVITY_REPAINT_INTERVAL)
                    .await;
                let keep_scheduled = this
                    .update(cx, |this, cx| {
                        let Some(terminal_ids) = this.terminal_activity_repaints.take_scheduled()
                        else {
                            return false;
                        };
                        let terminal_ids: Vec<_> = terminal_ids.into_iter().collect();
                        this.present_terminal_activity_repaints(&terminal_ids, true, cx);
                        true
                    })
                    .unwrap_or(false);
                if !keep_scheduled {
                    break;
                }
            }
        })
        .detach();
    }

    /// `pace_rewrites`: a sustained-activity frame, where panes that only
    /// rewrite one line present at 25 FPS. Leading edges and input echoes don't.
    fn present_terminal_activity_repaints(
        &mut self,
        terminal_ids: &[String],
        pace_rewrites: bool,
        cx: &mut Context<Self>,
    ) {
        let rewrites: HashSet<String> = {
            let registry = self.terminals.lock();
            terminal_ids
                .iter()
                .filter(|terminal_id| {
                    // Always taken, so the next frame sees only newer output.
                    registry
                        .get(*terminal_id)
                        .is_some_and(|terminal| terminal.take_single_line_rewrite())
                        && pace_rewrites
                })
                .cloned()
                .collect()
        };
        let frame = self.repaint_pacer.frame(Instant::now());
        self.present_paced_repaints(
            terminal_ids,
            frame,
            None,
            &Rewrites::Terminals(rewrites),
            cx,
        );
        self.queue_sidebar_activity_repaint(cx);
    }

    /// `activated` names a window that just gained focus. `rewrites`: panes
    /// paced as one-line rewrites in this frame.
    fn present_paced_repaints(
        &mut self,
        terminal_ids: &[String],
        mut frame: PacedFrame<WindowId, String>,
        activated: Option<WindowId>,
        rewrites: &Rewrites,
        cx: &mut Context<Self>,
    ) {
        for terminal_id in terminal_ids {
            okena_core::latency_probe::client_repaint_dispatched(terminal_id);
        }

        // Terminal content keeps the ~50 FPS activity cadence for interactive
        // output, except in unfocused windows while the 10 FPS cap is on and
        // for one-line rewrites (25 FPS).
        let cap_unfocused = crate::settings::settings_entity(cx)
            .read(cx)
            .settings
            .cap_unfocused_window_fps;
        // On X11 `cx.active_window()` still names no window while the newly
        // focused one reports its activation.
        let active_window = if cap_unfocused {
            activated.or_else(|| self.active_window_id(cx))
        } else {
            None
        };
        let interval = |terminal_id: &String, window: Option<WindowId>| {
            if cap_unfocused && window.is_some_and(|w| Some(w) != active_window) {
                Some(UNFOCUSED_WINDOW_REPAINT_INTERVAL)
            } else if rewrites.contains(terminal_id, window) {
                Some(SINGLE_LINE_REWRITE_REPAINT_INTERVAL)
            } else {
                None
            }
        };
        let pacer = &self.repaint_pacer;
        let repaint_stats = {
            let mut registry = content_pane_registry().lock();
            request_registered_content_pane_repaints(
                &mut registry,
                terminal_ids,
                cx,
                |terminal_id, window| {
                    pacer.admit(
                        &mut frame,
                        terminal_id,
                        window,
                        interval(terminal_id, window),
                    )
                },
            )
        };
        // Use the same frame as content panes, including deferred title-only
        // updates for inactive tabs that have no registered content pane.
        for view in std::iter::once(&self.main_window).chain(self.extra_windows.values()) {
            let window_id = view.read(cx).window_id();
            let titles = self
                .pending_title_repaints
                .take_admitted(window_id, terminal_ids, |id| {
                    pacer.admit(
                        &mut frame,
                        id,
                        Some(window_id),
                        interval(id, Some(window_id)),
                    )
                });
            if !titles.is_empty() {
                view.update(cx, |view, cx| view.refresh_terminal_titles(&titles, cx));
            }
        }
        if let Some(deadline) = self.repaint_pacer.finish_frame(frame) {
            self.arm_deferred_flush(deadline, cx);
        }
        okena_core::render_probe::terminal_activity_frame(
            terminal_ids.len(),
            repaint_stats.terminals,
            repaint_stats.panes,
        );
    }

    /// Present the deferred panes at `deadline`, unless a
    /// timer with an earlier deadline or an activation flush took over.
    fn arm_deferred_flush(&mut self, deadline: Instant, cx: &mut Context<Self>) {
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            cx.background_executor()
                .timer(deadline.saturating_duration_since(Instant::now()))
                .await;
            let _ = this.update(cx, |this, cx| {
                if this.repaint_pacer.is_flush_current(deadline) {
                    this.flush_deferred_repaints(None, cx);
                }
            });
        })
        .detach();
    }

    /// Present every deferred pane now; one whose window is
    /// still not due is deferred again.
    fn flush_deferred_repaints(&mut self, activated: Option<WindowId>, cx: &mut Context<Self>) {
        let (frame, terminal_ids) = self.repaint_pacer.start_flush(Instant::now());
        if !terminal_ids.is_empty() {
            // A rewrite deferred to its 25 FPS slot stays paced at it, so the
            // flush records the frame and a later tick measures from it.
            let rewrites = Rewrites::Panes(frame.deferred_at(SINGLE_LINE_REWRITE_REPAINT_INTERVAL));
            self.present_paced_repaints(&terminal_ids, frame, activated, &rewrites, cx);
        }
    }

    fn queue_sidebar_activity_repaint(&mut self, cx: &mut Context<Self>) {
        let decision = self.sidebar_activity_repaints.on_activity();
        if decision.repaint_now {
            self.present_sidebar_activity_repaint(cx);
        }
        if !decision.start_timer {
            return;
        }

        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            loop {
                cx.background_executor()
                    .timer(SIDEBAR_ACTIVITY_REPAINT_INTERVAL)
                    .await;
                let keep_scheduled = this
                    .update(cx, |this, cx| {
                        if this.sidebar_activity_repaints.timer_tick() {
                            this.present_sidebar_activity_repaint(cx);
                            true
                        } else {
                            false
                        }
                    })
                    .unwrap_or(false);
                if !keep_scheduled {
                    break;
                }
            }
        })
        .detach();
    }

    fn present_sidebar_activity_repaint(&mut self, cx: &mut Context<Self>) {
        let mut window_views = Vec::with_capacity(1 + self.extra_windows.len());
        window_views.push(self.main_window.clone());
        window_views.extend(self.extra_windows.values().cloned());
        for window_view in window_views {
            window_view.update(cx, |window_view, cx| {
                window_view.request_sidebar_activity_repaint(cx);
            });
        }
    }

    /// Mark the app as quitting before the platform loop stops. Called from
    /// the main window's close handler (main.rs) ahead of `cx.quit()` so
    /// deferred extra-window forgets and daemon recovery bail immediately —
    /// on_app_quit alone would set this only after close events for every
    /// window have already been processed.
    pub fn note_quitting(&self) {
        self.quitting.store(true, Ordering::SeqCst);
    }
}

impl Render for Okena {
    fn render(&mut self, _window: &mut Window, _cx: &mut Context<Self>) -> impl IntoElement {
        div().size_full().child(self.main_window.clone())
    }
}

/// After this many consecutive failed recovery attempts, surface one error
/// toast. We do NOT stop retrying afterwards: the local daemon backs the whole
/// GUI, so giving up would leave the app dead until a manual restart — exactly
/// the bug this heals. Instead we keep retrying at the 30s cap (see
/// [`recovery_backoff_delay`]) and toast only once, so we never spam.
const RECOVERY_TOAST_AFTER_ATTEMPTS: u32 = 5;

/// Attach patience for the recovery path's `ensure` calls. Shorter than the 30s
/// startup default so a live-but-unreachable daemon (which makes `ensure` error
/// only after the attach timeout) is escalated on sooner.
const RECOVERY_ATTACH_TIMEOUT: Duration = Duration::from_secs(8);

/// Spawn budget for the recovery path — the full startup patience, NOT the short
/// attach patience: daemon boot loads the workspace before the server binds and
/// can take many seconds under load, and `ensure` SIGKILLs its own child on this
/// deadline — a short one would kill every mid-boot respawn forever.
const RECOVERY_SPAWN_TIMEOUT: Duration = Duration::from_secs(30);

/// After this many consecutive failed recovery attempts, escalate: if a live but
/// unreachable local daemon is what's blocking us, kill it so the next attempt
/// takes the spawn path instead of forever re-hitting the attach timeout.
const RECOVERY_ESCALATE_AFTER_ATTEMPTS: u32 = 2;

/// Confirm-probe timeout before an escalation kill. Deliberately much longer
/// than the 300ms probe `ensure` uses internally: under a system-wide stall a
/// slow-but-healthy daemon must not be misread as dead and killed, while a truly
/// dead socket still fails the connect instantly, so the extra patience is free.
const RECOVERY_HEALTH_PROBE_TIMEOUT: Duration = Duration::from_secs(3);

/// Whether recovery should escalate to killing the local daemon. Escalate only
/// once we've failed enough consecutive times AND a live-but-unreachable daemon
/// is the thing blocking us (so we never kill a daemon that's merely absent, nor
/// one that's actually healthy). Pure so the decision is unit-testable.
fn should_escalate_recovery(
    failed_attempts: u32,
    live_unreachable_daemon: bool,
    owns_daemon: bool,
) -> bool {
    failed_attempts >= RECOVERY_ESCALATE_AFTER_ATTEMPTS && live_unreachable_daemon && owns_daemon
}

/// Backoff before the next local-daemon recovery attempt, given how many have
/// already failed. Ramps 1 → 2 → 5 → 10s then caps at 30s: quick enough to heal
/// a brief daemon gap (the common fast-restart race) yet without a spawn storm
/// when the daemon stays down. Pure so the schedule is unit-testable.
fn recovery_backoff_delay(failed_attempts: u32) -> Duration {
    let secs = match failed_attempts {
        0 | 1 => 1,
        2 => 2,
        3 => 5,
        4 => 10,
        _ => 30,
    };
    Duration::from_secs(secs)
}

impl Okena {
    /// Self-heal the implicit local-daemon loopback connection after it hit a
    /// terminal failure (both dead-end client paths surface `Error`). Re-runs
    /// `ensure_local_daemon` — attach to a live daemon or spawn a fresh one —
    /// then re-points the loopback connection at the new endpoint/token.
    /// Single-flight and quit-aware; mirrors `perform_restart_daemon`'s pattern
    /// of running the blocking remote-server call on the background pool.
    /// Apply the daemon's scrollback depth to this process.
    ///
    /// The client keeps its own alacritty grid per terminal, so the setting has
    /// to be honored on both sides of the wire or the mirror alone would still
    /// hold 10 000 lines (~50 MB per fully-scrolled terminal). Sets the
    /// process-wide default for terminals created later, then re-syncs the live
    /// ones — through the visibility pass, so a project nobody is showing keeps
    /// its freed history instead of being handed the new depth.
    pub(crate) fn apply_scrollback_setting(&self, lines: u32, cx: &mut Context<Self>) {
        if okena_terminal::terminal::process_scrollback_lines() == lines {
            return;
        }
        okena_terminal::terminal::set_process_scrollback_lines(lines);
        // The visible set has not moved, but the depth every visible terminal
        // should hold just did — clear the memo so the sync actually runs.
        self.scrollback_visible_projects.lock().take();
        self.publish_visible_projects(cx);
    }

    /// Copy the local daemon's usage snapshot into the widgets' global. When
    /// that daemon is reached over the network rather than this machine's
    /// socket/loopback, label the numbers with its name.
    fn sync_daemon_usage(&self, cx: &mut Context<Self>) {
        let (usage, source_label) = {
            let manager = self.remote_manager.read(cx);
            let id = okena_transport::client::LOCAL_DAEMON_CONNECTION_ID;
            let usage = manager.usage(id).cloned();
            let source_label = manager
                .connections()
                .into_iter()
                .find(|(config, _, _)| config.id == id)
                .and_then(|(config, _, _)| {
                    let on_this_machine = config.local_endpoint.is_some()
                        || config
                            .host
                            .parse::<std::net::IpAddr>()
                            .is_ok_and(|ip| ip.is_loopback())
                        || config.host.eq_ignore_ascii_case("localhost");
                    (!on_this_machine).then(|| SharedString::from(config.name.clone()))
                });
            (usage, source_label)
        };
        let store = okena_usage::GlobalDaemonUsage::entity(cx);
        store.update(cx, |store, cx| {
            store.set_source_label(source_label, cx);
            store.set_usage(usage, cx);
        });
    }

    /// Copy one connection's usage snapshot into the widgets' per-host store;
    /// a removed or dead connection has none, which clears its entry.
    fn sync_host_usage(&self, connection_id: &str, cx: &mut Context<Self>) {
        let (usage, host_name) = {
            let manager = self.remote_manager.read(cx);
            let host_name = manager
                .connections()
                .into_iter()
                .find(|(config, _, _)| config.id == connection_id)
                .map(|(config, _, _)| config.name.clone())
                .unwrap_or_default();
            (manager.usage(connection_id).cloned(), host_name)
        };
        let store = okena_usage::GlobalDaemonUsage::entity(cx);
        store.update(cx, |store, cx| {
            store.set_host_usage(connection_id, &host_name, usage, cx);
        });
    }

    fn sync_system_appearance(&self, cx: &mut Context<Self>) {
        let is_dark = crate::theme::theme_entity(cx).read(cx).system_is_dark();
        self.remote_manager.update(cx, |manager, cx| {
            manager.send_action(
                okena_transport::client::LOCAL_DAEMON_CONNECTION_ID,
                okena_core::api::ActionRequest::SetSystemAppearance { is_dark },
                cx,
            );
        });
    }

    fn recover_local_daemon(&mut self, cx: &mut Context<Self>) {
        if self.quitting.load(Ordering::SeqCst) {
            return;
        }
        // Single-flight: a recovery already running will re-point the connection
        // when it succeeds, so further failure events until then are redundant.
        if self.recovering.swap(true, Ordering::SeqCst) {
            return;
        }

        let recovering = self.recovering.clone();
        let quitting = self.quitting.clone();
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            let mut failed_attempts: u32 = 0;
            loop {
                if quitting.load(Ordering::SeqCst) {
                    break;
                }

                // `ensure_local_daemon_with_timeouts` blocks (short attach
                // patience, full spawn budget); run it on the blocking pool
                // like `perform_restart_daemon` does with restart.
                let outcome = cx
                    .background_executor()
                    .spawn(async move {
                        okena_remote_server::local::ensure_local_daemon_with_timeouts(
                            RECOVERY_ATTACH_TIMEOUT,
                            RECOVERY_SPAWN_TIMEOUT,
                        )
                    })
                    .await;

                match outcome {
                    Ok(ensured) => {
                        // Hold `ensured` outside the closure: if the entity is
                        // gone the closure never runs, and dropping a Child does
                        // not kill it — we'd orphan a daemon we just spawned.
                        let mut ensured = Some(ensured);
                        let applied = this.update(cx, |this, cx| {
                            if let Some(ensured) = ensured.take() {
                                this.apply_recovered_daemon(ensured, cx);
                            }
                        });
                        // Entity dropped mid-recovery: best-effort reap the child.
                        if applied.is_err()
                            && let Some(mut child) = ensured.and_then(|e| e.spawned)
                        {
                            let _ = child.kill();
                            let _ = child.wait();
                        }
                        break;
                    }
                    Err(msg) => {
                        failed_attempts += 1;
                        log::warn!("Local daemon recovery attempt {failed_attempts} failed: {msg}");

                        // Escalation: a live-but-unreachable daemon makes every
                        // `ensure` error at the attach timeout, forever. Once we've
                        // failed enough times, kill that wedged daemon so the next
                        // `ensure` takes the spawn path. Never while quitting; this
                        // loop only ever handles the local daemon.
                        if failed_attempts >= RECOVERY_ESCALATE_AFTER_ATTEMPTS
                            && !quitting.load(Ordering::SeqCst)
                        {
                            let stuck_daemon = cx
                                .background_executor()
                                .spawn(async {
                                    okena_remote_server::local::running_daemon().filter(|d| {
                                        !okena_remote_server::local::daemon_endpoint_responds(
                                            d,
                                            RECOVERY_HEALTH_PROBE_TIMEOUT,
                                        )
                                    })
                                })
                                .await;
                            if let Some(daemon) = stuck_daemon
                            {
                                let owns_daemon = this
                                    .update(cx, |this, _cx| {
                                        this.spawned_daemon
                                            .as_ref()
                                            .is_some_and(|child| child.id() == daemon.pid)
                                    })
                                    .unwrap_or(false);
                                if should_escalate_recovery(
                                    failed_attempts,
                                    true,
                                    owns_daemon,
                                ) {
                                    log::warn!(
                                        "Owned local daemon pid {} is live but unreachable after {failed_attempts} failed recovery attempts; killing it so the next attempt respawns",
                                        daemon.pid
                                    );
                                    kill_process_by_pid(daemon.pid);
                                    let _ = this.update(cx, |this, _cx| {
                                        if let Some(child) = this.spawned_daemon.as_mut()
                                            && child.id() == daemon.pid
                                        {
                                            let _ = child.wait();
                                            this.spawned_daemon = None;
                                        }
                                    });
                                } else {
                                    log::warn!(
                                        "Attached local daemon pid {} is unreachable; refusing to kill a process this GUI did not spawn",
                                        daemon.pid
                                    );
                                }
                            }
                        }

                        // Update every attempt so a dropped entity ends the loop
                        // (and the app isn't left spawning daemons post-quit).
                        let should_toast = failed_attempts == RECOVERY_TOAST_AFTER_ATTEMPTS;
                        let alive = this
                            .update(cx, |_this, cx| {
                                if should_toast {
                                    crate::workspace::toast::ToastManager::error(
                                        "Local daemon unreachable; still retrying in the background…"
                                            .to_string(),
                                        cx,
                                    );
                                }
                            })
                            .is_ok();
                        if !alive {
                            break;
                        }
                        cx.background_executor()
                            .timer(recovery_backoff_delay(failed_attempts))
                            .await;
                    }
                }
            }
            recovering.store(false, Ordering::SeqCst);
        })
        .detach();
    }

    /// Apply a freshly-ensured daemon on the GPUI thread: re-point the loopback
    /// connection at its endpoint/token and adopt any child we spawned. Bails
    /// (reaping a just-spawned daemon) if a quit began while we were ensuring.
    fn apply_recovered_daemon(
        &mut self,
        ensured: okena_remote_server::local::EnsuredDaemon,
        cx: &mut Context<Self>,
    ) {
        // Raced a quit: don't resurrect the connection, and don't orphan a daemon
        // we just spawned (dropping the Child doesn't kill it on Unix).
        if self.quitting.load(Ordering::SeqCst) {
            if let Some(mut child) = ensured.spawned {
                let _ = child.kill();
                let _ = child.wait();
            }
            return;
        }

        if let Some(local_build) = cx
            .try_global::<okena_ext_updater::GlobalLocalBuild>()
            .map(|global| global.0.clone())
        {
            local_build.update(cx, |state, cx| {
                state.set_daemon_ui_owned(ensured.daemon.ui_owned, cx);
            });
        }

        let cfg = ensured.connection_config();
        let token = cfg.saved_token.clone();
        self.remote_manager.update(cx, |rm, cx| {
            rm.redirect_and_reconnect(
                okena_transport::client::LOCAL_DAEMON_CONNECTION_ID,
                cfg,
                token,
                cx,
            );
        });

        // If we spawned a fresh daemon, we now own it. Reap the old (dead) child
        // handle first so we don't leak a zombie, then take over the new one.
        match ensured.spawned {
            Some(child) => {
                if let Some(mut old) = self.spawned_daemon.take() {
                    let _ = old.kill();
                    let _ = old.wait();
                }
                self.spawned_daemon = Some(child);
            }
            None => {
                // Attach path: reap our previous child only if it ALREADY exited
                // (e.g. after an escalation kill) so no zombie outlives recovery.
                // try_wait never touches a live child — the daemon we attached to
                // may well BE that child.
                if let Some(child) = self.spawned_daemon.as_mut()
                    && matches!(child.try_wait(), Ok(Some(_)))
                {
                    self.spawned_daemon = None;
                }
            }
        }

        crate::workspace::toast::ToastManager::info("Local daemon reconnected".to_string(), cx);
    }
}

/// Scrollback a client mirror should hold for a terminal, given whether any
/// window is showing its project.
///
/// Hidden means zero: the mirror still parses output so bells, notifications
/// and titles keep working, but no pane can scroll history the user cannot see,
/// and the daemon retains the real thing.
fn scrollback_depth_for(project_is_visible: bool, configured: u32) -> u32 {
    if project_is_visible { configured } else { 0 }
}

#[cfg(test)]
mod tests {
    use super::{
        RECOVERY_ESCALATE_AFTER_ATTEMPTS, RECOVERY_TOAST_AFTER_ATTEMPTS, WindowLayoutSaveTracker,
        flush_window_layout_saves_before_final, is_okena_process, recovery_backoff_delay,
        scrollback_depth_for, should_escalate_recovery,
    };
    use std::sync::{Arc, Mutex};
    use std::time::Duration;

    #[test]
    fn final_window_layout_save_waits_for_older_snapshot() {
        let tracker = Arc::new(WindowLayoutSaveTracker::default());
        let old_job = tracker.start();
        let writes = Arc::new(Mutex::new(Vec::new()));
        let (old_started_tx, old_started_rx) = std::sync::mpsc::channel();
        let (release_old_tx, release_old_rx) = std::sync::mpsc::channel();
        let (flush_started_tx, flush_started_rx) = std::sync::mpsc::channel();

        std::thread::scope(|scope| {
            let old_writes = writes.clone();
            scope.spawn(move || {
                let _old_job = old_job;
                old_started_tx.send(()).expect("signal old save");
                release_old_rx.recv().expect("release old save");
                old_writes.lock().expect("writes lock").push("old");
            });
            old_started_rx.recv().expect("old save started");

            let tracker = tracker.clone();
            let final_writes = writes.clone();
            let final_thread = scope.spawn(move || {
                flush_started_tx.send(()).expect("signal final flush");
                flush_window_layout_saves_before_final(&tracker, || {
                    assert_eq!(
                        *final_writes.lock().expect("writes lock"),
                        ["old"],
                        "the older snapshot must finish before the final write"
                    );
                    final_writes.lock().expect("writes lock").push("final");
                });
            });

            flush_started_rx.recv().expect("final flush started");
            assert!(
                writes.lock().expect("writes lock").is_empty(),
                "the final write must remain behind the older snapshot"
            );
            release_old_tx.send(()).expect("release old save");
            final_thread.join().expect("final save thread");
        });

        assert_eq!(*writes.lock().expect("writes lock"), ["old", "final"]);
    }

    #[test]
    fn okena_process_identity_guard() {
        // Our binaries — killable.
        assert!(is_okena_process(Some("okena"), None));
        assert!(is_okena_process(Some("okena-daemon"), None));
        assert!(is_okena_process(None, Some("okena-daemon")));
        // Exe name matches even when the reported name doesn't (truncation etc.).
        assert!(is_okena_process(Some("some-thread"), Some("okena")));
        // Recycled pid pointing at an unrelated process — never kill.
        assert!(!is_okena_process(Some("cargo"), Some("cargo")));
        assert!(!is_okena_process(Some("firefox"), None));
        assert!(!is_okena_process(None, None));
    }

    #[test]
    fn escalates_only_after_threshold_and_when_stuck() {
        // Below the threshold: never escalate, even if a daemon is stuck.
        assert!(!should_escalate_recovery(0, true, true));
        assert!(!should_escalate_recovery(
            RECOVERY_ESCALATE_AFTER_ATTEMPTS - 1,
            true,
            true,
        ));
        // At/after the threshold WITH a live-unreachable daemon: escalate.
        assert!(should_escalate_recovery(
            RECOVERY_ESCALATE_AFTER_ATTEMPTS,
            true,
            true,
        ));
        assert!(should_escalate_recovery(
            RECOVERY_ESCALATE_AFTER_ATTEMPTS + 5,
            true,
            true,
        ));
        // No live-unreachable daemon (absent or healthy): never kill.
        assert!(!should_escalate_recovery(
            RECOVERY_ESCALATE_AFTER_ATTEMPTS + 5,
            false,
            true,
        ));
        // A daemon this GUI merely attached to is never killable.
        assert!(!should_escalate_recovery(
            RECOVERY_ESCALATE_AFTER_ATTEMPTS + 5,
            true,
            false,
        ));
    }

    #[test]
    fn backoff_ramps_then_caps_at_30s() {
        assert_eq!(recovery_backoff_delay(0), Duration::from_secs(1));
        assert_eq!(recovery_backoff_delay(1), Duration::from_secs(1));
        assert_eq!(recovery_backoff_delay(2), Duration::from_secs(2));
        assert_eq!(recovery_backoff_delay(3), Duration::from_secs(5));
        assert_eq!(recovery_backoff_delay(4), Duration::from_secs(10));
        assert_eq!(recovery_backoff_delay(5), Duration::from_secs(30));
        assert_eq!(recovery_backoff_delay(50), Duration::from_secs(30));
    }

    #[test]
    fn backoff_is_monotonic_nondecreasing() {
        // Never speeds up as failures accumulate — guards against a spawn storm.
        let mut prev = Duration::ZERO;
        for n in 0..12 {
            let d = recovery_backoff_delay(n);
            assert!(d >= prev, "delay must not decrease at attempt {n}");
            prev = d;
        }
        // The one-shot give-up toast fires during the ramp, not only at the cap.
        const { assert!(RECOVERY_TOAST_AFTER_ATTEMPTS >= 4) };
    }

    #[test]
    fn a_visible_project_keeps_the_configured_scrollback() {
        assert_eq!(scrollback_depth_for(true, 10_000), 10_000);
        assert_eq!(scrollback_depth_for(true, 500), 500);
    }

    #[test]
    fn a_hidden_project_keeps_no_scrollback() {
        // The whole point of the pass: a mirror of a project no window shows
        // holds no history, which is where most of the client's memory went.
        assert_eq!(scrollback_depth_for(false, 10_000), 0);
    }
}
