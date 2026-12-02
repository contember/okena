use crate::connection::RemoteConnection;
use okena_terminal::TerminalsRegistry;
use okena_terminal::backend::TerminalBackend;
use okena_terminal::terminal::Terminal;
use okena_workspace::settings::{AppSettings, load_settings, update_remote_connections};
use okena_workspace::state::{ProjectLayoutMode, WindowId};
use okena_workspace::toast::{Toast, ToastManager};

use okena_core::api::{ActionRequest, ApiSystemStats, ApiWindow, StateResponse};
use okena_core::soft_close::{
    SOFT_CLOSE_KILL_PREFIX, SOFT_CLOSE_UNDO_PREFIX, decode_action, encode_action,
};
use okena_core::ws::ClientPresentationRequest;
use okena_transport::client::connection::try_refresh_token;
use okena_transport::client::{
    ConnectionEvent, ConnectionStatus, LOCAL_DAEMON_CONNECTION_ID, RemoteConnectionConfig,
    is_remote_terminal, make_prefixed_id, strip_prefix,
};

use gpui::*;
use std::collections::{HashMap, HashSet};
use std::sync::Arc;

struct QueuedAction {
    config: RemoteConnectionConfig,
    token: String,
    action: ActionRequest,
    result_tx: Option<async_channel::Sender<Result<serde_json::Value, String>>>,
}

/// An action that could not be queued. `notify_user` marks the failures
/// `send_action` toasts; the rest are only logged.
struct ActionPreflightError {
    message: String,
    notify_user: bool,
}

impl QueuedAction {
    fn can_coalesce_settings(&self) -> bool {
        self.result_tx.is_none() && matches!(self.action, ActionRequest::SetSettings { .. })
    }
}

struct PasteUpload {
    endpoint: &'static str,
    content_type: String,
    extension: Option<String>,
    bytes: Vec<u8>,
}

struct ActionQueues {
    runtime: Arc<tokio::runtime::Runtime>,
    event_tx: async_channel::Sender<ConnectionEvent>,
    senders: parking_lot::Mutex<HashMap<String, async_channel::Sender<QueuedAction>>>,
}

impl ActionQueues {
    fn new(
        runtime: Arc<tokio::runtime::Runtime>,
        event_tx: async_channel::Sender<ConnectionEvent>,
    ) -> Self {
        Self {
            runtime,
            event_tx,
            senders: parking_lot::Mutex::new(HashMap::new()),
        }
    }

    fn enqueue(
        &self,
        connection_id: &str,
        action: QueuedAction,
    ) -> async_channel::Sender<QueuedAction> {
        let sender = self
            .senders
            .lock()
            .entry(connection_id.to_string())
            .or_insert_with(|| {
                let (tx, rx) = async_channel::unbounded();
                let connection_id = connection_id.to_string();
                let event_tx = self.event_tx.clone();
                self.runtime.spawn(async move {
                    run_action_queue(connection_id, rx, event_tx).await;
                });
                tx
            })
            .clone();

        if sender.try_send(action).is_err() {
            log::error!("action queue unexpectedly closed for {connection_id}");
        }
        sender
    }
}

async fn run_action_queue(
    connection_id: String,
    receiver: async_channel::Receiver<QueuedAction>,
    event_tx: async_channel::Sender<ConnectionEvent>,
) {
    let mut pending = None;
    loop {
        let mut action = match pending.take() {
            Some(action) => action,
            None => match receiver.recv().await {
                Ok(action) => action,
                Err(_) => break,
            },
        };
        if action.can_coalesce_settings() {
            while let Ok(next) = receiver.try_recv() {
                if next.can_coalesce_settings() {
                    action = coalesce_settings_actions(action, next);
                } else {
                    pending = Some(next);
                    break;
                }
            }
        }
        send_queued_action(&connection_id, action, &event_tx).await;
    }
}

/// File a daemon's memory figures where the views read them; `None` forgets
/// that daemon's.
fn file_process_memory(
    connection_id: &str,
    memory: Option<okena_core::api::ApiProcessMemory>,
    cx: &mut App,
) {
    if let Some(entity) = okena_workspace::process_memory::process_memory_entity(cx) {
        entity.update(cx, |m, cx| m.set(connection_id, memory, cx));
    }
}

/// Fold an older settings patch under a newer one so coalescing keeps both
/// deltas; where they touch the same field the newer value wins.
fn coalesce_settings_actions(older: QueuedAction, newer: QueuedAction) -> QueuedAction {
    let QueuedAction {
        config,
        token,
        action,
        result_tx,
    } = newer;
    let action = match (older.action, action) {
        (
            ActionRequest::SetSettings { patch: mut merged },
            ActionRequest::SetSettings { patch: newer_patch },
        ) => {
            merge_settings_patches(&mut merged, newer_patch);
            ActionRequest::SetSettings { patch: merged }
        }
        (_, newer_action) => newer_action,
    };
    QueuedAction {
        config,
        token,
        action,
        result_tx,
    }
}

/// Deep-merge one settings patch into another: objects merge key-by-key, and
/// everything else — scalars, arrays and the `null` clear token — is replaced
/// wholesale by the newer patch.
fn merge_settings_patches(base: &mut serde_json::Value, newer: serde_json::Value) {
    match (base, newer) {
        (serde_json::Value::Object(base), serde_json::Value::Object(newer)) => {
            for (key, value) in newer {
                merge_settings_patches(base.entry(key).or_insert(serde_json::Value::Null), value);
            }
        }
        (base, newer) => *base = newer,
    }
}

fn action_for_daemon(
    mut action: ActionRequest,
    supports_start_page: bool,
    supports_command_tabs: bool,
) -> Result<ActionRequest, &'static str> {
    if matches!(&action, ActionRequest::AddCommandTab { .. }) && !supports_command_tabs {
        return Err("Command tabs are unavailable on this daemon");
    }
    if supports_start_page {
        return Ok(action);
    }
    action.set_show_start_page(false);
    match action {
        ActionRequest::LaunchStartPage {
            project_id,
            page_id: None,
            shell: okena_core::shell::ShellType::Default,
            command: None,
        } => Ok(ActionRequest::CreateTerminal {
            project_id,
            start_page: false,
        }),
        ActionRequest::LaunchStartPage { .. } => Err("Start Page is unavailable on this daemon"),
        _ => Ok(action),
    }
}

async fn send_queued_action(
    connection_id: &str,
    queued: QueuedAction,
    event_tx: &async_channel::Sender<ConnectionEvent>,
) {
    let QueuedAction {
        config,
        token,
        action,
        result_tx,
    } = queued;
    let name = config.name.clone();
    let result = okena_transport::remote_action::post_action_async(&config, &token, action).await;

    let message = match &result {
        Ok(_) => {
            log::debug!("send_action: success for {name}");
            None
        }
        Err(error) => {
            log::error!("send_action: request error for {name}: {error}");
            Some(format!("Action request failed: {error}"))
        }
    };
    if let Some(result_tx) = result_tx {
        let _ = result_tx
            .try_send(result.map(|body| body.unwrap_or_else(|| serde_json::json!({ "ok": true }))));
    }
    if let Some(message) = message {
        let _ = event_tx
            .send(ConnectionEvent::ServerWarning {
                connection_id: connection_id.to_string(),
                message,
            })
            .await;
    }
}

/// Lightweight events emitted by [`RemoteConnectionManager`] that must NOT go
/// through `cx.notify()`.
///
/// `cx.notify()` on the manager fans out to the project-sync observer
/// (`WindowView::sync_remote_projects_into_workspace`), which clones every
/// connection's full `StateResponse` and diffs it into the workspace. That is
/// the right cost for a discrete state change, but ruinous at the cadence of
/// terminal output. These events let high-frequency, repaint-only signals
/// reach just the views that care (the sidebar) without triggering that sync.
pub enum RemoteManagerEvent {
    /// A remote terminal produced output / changed derived state (bell, idle).
    /// Subscribers should repaint indicators but must not re-sync project state.
    ///
    /// Carries the ids of the remote terminals whose `content_generation`
    /// advanced this wake. The sidebar ignores the payload (it re-reads every
    /// terminal's flags), but `Okena` uses it to drain OSC 9/777/99 + bell
    /// notifications for exactly those terminals — the daemon-client equivalent
    /// of the local PTY loop's `process_terminal_notifications` pass. Remote
    /// PTY output never goes through that loop (it arrives over the WS and is
    /// only buffered via `enqueue_output`), so without this the per-terminal
    /// notification queues would be parsed here but never fire an OS bubble.
    TerminalActivity(Vec<String>),

    /// OSC titles changed after parsing output. Invalidate title-bearing views,
    /// including cached ancestors, without synchronizing daemon workspace state.
    TerminalTitlesChanged(Vec<String>),

    /// An external API client asked the desktop to focus and raise an exact
    /// remote terminal. IDs are already prefixed for this manager connection;
    /// `window: None` leaves the choice to the desktop.
    TerminalFocusRequested {
        project_id: String,
        terminal_id: String,
        window: Option<WindowId>,
    },

    /// An external API client showed or hid a project. The desktop applies the
    /// requested state to its own window (`None` = its active window). The
    /// project id is already prefixed for this manager connection.
    ProjectVisibilityRequested {
        project_id: String,
        show: bool,
        window: Option<WindowId>,
    },

    /// An external API client entered (`terminal_id: Some`) or exited
    /// fullscreen. The desktop applies it to its own window (`None` = its
    /// active window). IDs are already prefixed for this manager connection.
    FullscreenRequested {
        project_id: String,
        terminal_id: Option<String>,
        window: Option<WindowId>,
    },

    /// An external API client created a project (`okena worktree add --window`)
    /// for one window: the desktop shows it there and hides it elsewhere. The
    /// project id is already prefixed for this manager connection.
    ProjectPlacementRequested {
        project_id: String,
        window: WindowId,
    },

    /// An external API client set a window's project layout mode. The desktop
    /// applies it to its own window (`None` = its active window).
    ProjectLayoutRequested {
        mode: ProjectLayoutMode,
        window: Option<WindowId>,
    },

    /// An external API client showed or flattened a project family's status
    /// lanes. The project id is already prefixed for this manager connection;
    /// the desktop applies it to its own window (`None` = its active window).
    StatusLanesRequested {
        project_id: String,
        on: bool,
        window: Option<WindowId>,
    },

    /// An external API client showed or flattened a window's overview status
    /// lanes. The desktop applies it to its own window (`None` = its active
    /// window).
    OverviewStatusLanesRequested { on: bool, window: Option<WindowId> },

    /// The local daemon is restarting into an installed update and asks this
    /// desktop to relaunch once the replacement is up. Emitted ONLY for
    /// `LOCAL_DAEMON_CONNECTION_ID`: a remote host's update does not replace
    /// this desktop's binary.
    AppRestartRequested(okena_core::api::ApiAppRestartRequest),

    /// The implicit local-daemon loopback connection reached a terminal failed
    /// state (its own connect/reconnect retries are exhausted against a dead
    /// endpoint). The manager stays generic — it only reports; the app decides
    /// to re-run daemon discovery/ensure and re-point the connection. Emitted
    /// ONLY for `LOCAL_DAEMON_CONNECTION_ID`, never for user-managed remotes.
    LocalConnectionFailed,

    /// The local daemon published a new authoritative settings snapshot.
    SettingsChanged(Box<AppSettings>),

    /// A connection's agent usage snapshot changed: the server pushed a new
    /// one, or it was dropped because the connection was removed or ended in
    /// `Disconnected` / `Error` (a transient `Reconnecting` keeps it). Read it
    /// with [`RemoteConnectionManager::usage`], which is then `None`.
    UsageChanged { connection_id: String },
}

/// GPUI Entity managing all remote connections.
///
/// Observed by the Sidebar for rendering remote projects,
/// and by WindowView for focus coordination.
pub struct RemoteConnectionManager {
    connections: HashMap<String, RemoteConnection>,
    terminals: TerminalsRegistry,
    runtime: Arc<tokio::runtime::Runtime>,

    /// Channel for events coming from tokio tasks
    event_tx: async_channel::Sender<ConnectionEvent>,

    /// Per-connection FIFO queues for state-changing HTTP actions.
    action_queues: ActionQueues,

    /// Coalescing doorbell rung by the tokio reader whenever a remote terminal
    /// produces output. Capacity 1: a wake already pending absorbs further
    /// output until the GPUI side drains, so output bursts collapse into a
    /// single repaint pass. Handed to every connection's `ConnectionHandler`.
    activity_tx: async_channel::Sender<()>,

    /// How many times each connection has come up. The daemon on the far side
    /// may have been replaced across a reconnect, so what a client learned
    /// about it — an action it does not know — holds for one generation only.
    connected_generations: HashMap<String, u64>,
}

impl RemoteConnectionManager {
    pub fn new(terminals: TerminalsRegistry, cx: &mut Context<Self>) -> Self {
        #[allow(
            clippy::expect_used,
            reason = "tokio runtime build only fails on OS resource exhaustion at startup — nothing recoverable"
        )]
        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .worker_threads(2)
                .enable_all()
                .thread_name("remote-client")
                .build()
                .expect("Failed to create tokio runtime for remote client"),
        );

        let (event_tx, event_rx) = async_channel::bounded::<ConnectionEvent>(256);

        // Spawn event processing loop
        cx.spawn({
            let event_rx = event_rx.clone();
            async move |this: WeakEntity<Self>, cx| {
                while let Ok(event) = event_rx.recv().await {
                    let should_continue = this
                        .update(cx, |this, cx| {
                            this.handle_event(event, cx);
                        })
                        .is_ok();
                    if !should_continue {
                        break;
                    }
                }
            }
        })
        .detach();

        // Coalescing doorbell for remote terminal output (see field docs).
        let (activity_tx, activity_rx) = async_channel::bounded::<()>(1);

        let action_queues = ActionQueues::new(runtime.clone(), event_tx.clone());
        let manager = Self {
            connections: HashMap::new(),
            terminals,
            runtime,
            event_tx,
            action_queues,
            activity_tx,
            connected_generations: HashMap::new(),
        };
        manager.start_terminal_activity_pump(activity_rx, cx);
        manager
    }

    /// Drive sidebar repaints from incoming remote terminal output — reactively,
    /// woken by the `activity_rx` doorbell rather than by polling.
    ///
    /// Remote output arrives on a tokio task that only buffers bytes via
    /// `Terminal::enqueue_output`; it cannot touch GPUI directly. Each enqueue
    /// rings a capacity-1 doorbell (`try_send`, so bursts coalesce). On every
    /// wake this drains and parses pending output for all remote terminals on
    /// the GPUI thread, then watches `content_generation` to identify which
    /// terminals advanced.
    ///
    /// `RemoteManagerEvent::TerminalActivity` carries those terminal ids to
    /// `WindowView`, which directly notifies their registered content panes and
    /// repaints each window's sidebar. This keeps mounted and background bell /
    /// idle state current without a per-pane 8 ms polling task. While idle this
    /// task parks on `recv()`, consuming no CPU.
    fn start_terminal_activity_pump(
        &self,
        activity_rx: async_channel::Receiver<()>,
        cx: &mut Context<Self>,
    ) {
        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            // Per-terminal `content_generation` snapshots from the previous
            // wake. A terminal whose generation advanced (or that appeared /
            // disappeared) means derived state the sidebar reads may have
            // changed.
            let mut last_generations: HashMap<String, u64> = HashMap::new();
            let mut last_title_stamps: HashMap<String, u64> = HashMap::new();

            while activity_rx.recv().await.is_ok() {
                let result = this.update(cx, |this, cx| {
                    let terminals: Vec<(String, Arc<Terminal>)> = {
                        let registry = this.terminals.lock();
                        registry
                            .iter()
                            .filter(|(id, _)| id.starts_with("remote:"))
                            .map(|(id, terminal)| (id.clone(), terminal.clone()))
                            .collect()
                    };

                    let mut next_generations = HashMap::with_capacity(terminals.len());
                    let mut next_title_stamps = HashMap::with_capacity(terminals.len());
                    let mut changed_titles = Vec::new();
                    // Terminals whose generation advanced this wake — i.e. ones
                    // that actually parsed new output. `Okena` drains their
                    // notification/bell queues; an OSC alert or bell always
                    // bumps the generation (via `drain_pending_output`), so this
                    // set is a superset of the terminals that have something to
                    // fire.
                    let mut advanced: Vec<String> = Vec::new();
                    for (id, terminal) in &terminals {
                        // Consume the edge-triggered dirty marker before parsing.
                        // Any bytes arriving after this point enqueue another
                        // activity wake, so no per-pane polling is needed.
                        terminal.take_dirty();
                        // Parse on the GPUI thread so bell/idle flags are
                        // current even for terminals with no mounted pane.
                        terminal.process_pending_output();
                        // A stamp compare, not a title clone, per terminal and wake.
                        let title_stamp = terminal.title_stamp();
                        let title_changed =
                            last_title_stamps.get(id).copied().unwrap_or(0) != title_stamp;
                        if title_changed {
                            changed_titles.push(id.clone());
                        }
                        next_title_stamps.insert(id.clone(), title_stamp);
                        okena_core::latency_probe::client_output_parsed(id);
                        let generation = terminal.content_generation();
                        // Every title event must be followed by activity for
                        // the same ID, even if a replacement has the same content
                        // generation. The app queues titles and schedules once
                        // on activity, through its existing repaint throttles.
                        if title_changed || last_generations.get(id) != Some(&generation) {
                            advanced.push(id.clone());
                        }
                        next_generations.insert(id.clone(), generation);
                    }
                    let changed = !advanced.is_empty()
                        || activity_changed(&last_generations, &next_generations);
                    last_generations = next_generations;
                    last_title_stamps = next_title_stamps;

                    if !changed_titles.is_empty() {
                        cx.emit(RemoteManagerEvent::TerminalTitlesChanged(changed_titles));
                    }

                    if changed {
                        for terminal_id in &advanced {
                            okena_core::latency_probe::client_activity_emitted(terminal_id);
                        }
                        // Emit (not notify): repaint the sidebar's bell/idle
                        // indicators without dragging in the heavy project-sync
                        // observer that fires on `cx.notify()`, and let `Okena`
                        // fire OS notifications for the advanced terminals.
                        cx.emit(RemoteManagerEvent::TerminalActivity(advanced));
                    }
                });
                if result.is_err() {
                    break; // Entity dropped
                }
            }
        })
        .detach();
    }

    /// Check if a connection to the given host:port already exists.
    pub fn find_by_host_port(&self, host: &str, port: u16) -> Option<&str> {
        self.connections
            .values()
            .find(|c| c.config().host == host && c.config().port == port)
            .map(|c| c.config().name.as_str())
    }

    /// Add a new connection and start connecting.
    /// Returns Err if a connection to the same host:port already exists.
    pub fn add_connection(
        &mut self,
        config: RemoteConnectionConfig,
        cx: &mut Context<Self>,
    ) -> Result<(), String> {
        if let Some(name) = self.find_by_host_port(&config.host, config.port) {
            return Err(format!(
                "Already connected to {}:{} as '{}'",
                config.host, config.port, name
            ));
        }
        let id = config.id.clone();
        let mut conn = RemoteConnection::new(
            config,
            self.runtime.clone(),
            self.terminals.clone(),
            self.event_tx.clone(),
            self.activity_tx.clone(),
        );
        conn.connect();
        self.connections.insert(id, conn);
        cx.notify();
        Ok(())
    }

    /// Reconnect without discarding the last state or live terminal objects.
    pub fn reconnect(&mut self, connection_id: &str, cx: &mut Context<Self>) {
        if let Some(conn) = self.connections.get_mut(connection_id) {
            conn.reconnect();
            cx.notify();
        }
    }

    /// Re-point an existing connection at a (possibly new) local daemon + token, then
    /// reconnect. Used after a local-daemon restart: the replacement daemon may
    /// bind a DIFFERENT port (the old one can linger in TIME_WAIT), so a plain
    /// `reconnect` — which reuses the old config — could dial a dead endpoint.
    /// The caller re-reads `remote.json` and passes the full fresh config here.
    ///
    /// `connect()` clones the config at call time, so replacing it first and
    /// reconnecting picks up the new endpoint. The token usually survives a
    /// restart (the daemon reloads `remote_tokens.json` at startup), so `token`
    /// is normally the existing one; it is refreshed here for completeness. Does
    /// nothing if the connection id is unknown.
    pub fn redirect_and_reconnect(
        &mut self,
        connection_id: &str,
        next_config: RemoteConnectionConfig,
        token: Option<String>,
        cx: &mut Context<Self>,
    ) {
        if let Some(conn) = self.connections.get_mut(connection_id) {
            *conn.config_mut() = next_config;
            if let Some(token) = token {
                conn.config_mut().saved_token = Some(token);
            }
            conn.reconnect();
            cx.notify();
        }
    }

    /// Remove a connection (disconnects first).
    pub fn remove_connection(&mut self, connection_id: &str, cx: &mut Context<Self>) {
        if let Some(mut conn) = self.connections.remove(connection_id) {
            let had_usage = conn.usage().is_some();
            conn.disconnect();
            if had_usage {
                cx.emit(RemoteManagerEvent::UsageChanged {
                    connection_id: connection_id.to_string(),
                });
            }
        }
        file_process_memory(connection_id, None, cx);
        // Remove from saved settings (off GPUI thread)
        let id = connection_id.to_string();
        cx.background_executor()
            .spawn(async move {
                let _ = update_remote_connections(|conns| conns.retain(|c| c.id != id));
            })
            .detach();
        cx.notify();
    }

    /// Get a handle to the tokio runtime (for running reqwest in dialogs).
    pub fn runtime(&self) -> Arc<tokio::runtime::Runtime> {
        self.runtime.clone()
    }

    /// Pair with a remote server using a code.
    pub fn pair(&mut self, connection_id: &str, code: &str, cx: &mut Context<Self>) {
        if let Some(conn) = self.connections.get_mut(connection_id) {
            conn.pair(code);
            cx.notify();
        }
    }

    /// Flip a saved connection's TLS flag and persist it, clearing any stale pin
    /// so the next pairing captures a fresh one. Does not reconnect/re-pair — the
    /// caller typically follows this by opening the pair dialog.
    pub fn set_connection_tls(&mut self, connection_id: &str, tls: bool, cx: &mut Context<Self>) {
        if let Some(conn) = self.connections.get_mut(connection_id) {
            conn.config_mut().tls = tls;
            conn.config_mut().pinned_cert_sha256 = None;
        }
        let id = connection_id.to_string();
        cx.background_executor()
            .spawn(async move {
                let _ = update_remote_connections(|conns| {
                    if let Some(c) = conns.iter_mut().find(|c| c.id == id) {
                        c.tls = tls;
                        c.pinned_cert_sha256 = None;
                    }
                });
            })
            .detach();
        cx.notify();
    }

    /// Get all connections for sidebar rendering.
    pub fn connections(
        &self,
    ) -> Vec<(
        &RemoteConnectionConfig,
        &ConnectionStatus,
        Option<&StateResponse>,
    )> {
        self.connections
            .values()
            .map(|conn| (conn.config(), conn.status(), conn.remote_state()))
            .collect()
    }

    pub fn connections_with_system_stats(
        &self,
    ) -> Vec<(
        &RemoteConnectionConfig,
        &ConnectionStatus,
        Option<&StateResponse>,
        Option<&ApiSystemStats>,
    )> {
        self.connections
            .values()
            .map(|conn| {
                (
                    conn.config(),
                    conn.status(),
                    conn.remote_state(),
                    conn.system_stats(),
                )
            })
            .collect()
    }

    /// Which time `connection_id` has come up: changes on every reconnect, and
    /// is 0 before its first.
    pub fn connected_generation(&self, connection_id: &str) -> u64 {
        self.connected_generations
            .get(connection_id)
            .copied()
            .unwrap_or(0)
    }

    /// Get the backend for a specific connection.
    pub fn backend_for(&self, connection_id: &str) -> Option<Arc<dyn TerminalBackend>> {
        self.connections
            .get(connection_id)
            .map(|conn| conn.backend())
    }

    /// Get the remote state for a specific connection.
    #[allow(dead_code)]
    pub fn remote_state(&self, connection_id: &str) -> Option<&StateResponse> {
        self.connections
            .get(connection_id)
            .and_then(|conn| conn.remote_state())
    }

    /// Read from the last state the daemon sent, so a reconnect does not
    /// briefly downgrade Start Page actions.
    pub fn supports_start_page(&self, connection_id: &str) -> bool {
        self.connections
            .get(connection_id)
            .and_then(|connection| connection.remote_state())
            .is_some_and(|state| state.supports_start_page)
    }

    pub fn supports_command_tabs(&self, connection_id: &str) -> bool {
        self.connections
            .get(connection_id)
            .and_then(|connection| connection.remote_state())
            .is_some_and(|state| state.supports_command_tabs)
    }

    /// Auto-connect to all saved connections with valid tokens.
    pub fn auto_connect_all(&mut self, cx: &mut Context<Self>) {
        let settings = load_settings();
        for config in settings.remote_connections {
            if config.saved_token.is_some()
                && !self.connections.contains_key(&config.id)
                && self.find_by_host_port(&config.host, config.port).is_none()
            {
                let id = config.id.clone();
                let mut conn = RemoteConnection::new(
                    config,
                    self.runtime.clone(),
                    self.terminals.clone(),
                    self.event_tx.clone(),
                    self.activity_tx.clone(),
                );
                conn.connect();
                self.connections.insert(id, conn);
            }
        }
        cx.notify();
    }

    /// Tell every connection which of its projects this client renders.
    ///
    /// `visible_ids` are client-side (prefixed) project ids; each connection
    /// receives only its own, unprefixed. A connection with nothing visible is
    /// told so explicitly, so the server drops it from the `gh` PR/CI scope
    /// instead of keeping a stale viewport. Sorted for a stable no-op check.
    pub fn publish_visible_projects(&self, visible_ids: &HashSet<String>) {
        for (connection_id, connection) in &self.connections {
            let mut project_ids: Vec<String> = visible_ids
                .iter()
                .filter(|id| is_remote_terminal(id, connection_id))
                .map(|id| strip_prefix(id, connection_id))
                .collect();
            project_ids.sort();
            connection.set_visible_projects(project_ids);
        }
    }

    /// Tell every connection which windows this client has. `windows` carry
    /// client-side (prefixed) project ids; each connection receives the list
    /// with only its own projects, unprefixed.
    pub fn publish_windows(&self, windows: &[ApiWindow]) {
        for (connection_id, connection) in &self.connections {
            connection.set_windows(windows_for_connection(windows, connection_id));
        }
    }

    /// Send an action to a remote server via HTTP POST /v1/actions.
    ///
    /// Fire-and-forget from the UI thread, but FIFO within each connection.
    pub fn send_action(&self, connection_id: &str, action: ActionRequest, cx: &mut Context<Self>) {
        match self.queued_action(connection_id, action, None) {
            Ok(queued) => {
                self.action_queues.enqueue(connection_id, queued);
            }
            Err(error) if error.notify_user => ToastManager::error(error.message, cx),
            Err(error) => log::error!("send_action: {}", error.message),
        }
    }

    /// Resolve an action and its connection's credentials before it is queued.
    fn queued_action(
        &self,
        connection_id: &str,
        action: ActionRequest,
        result_tx: Option<async_channel::Sender<Result<serde_json::Value, String>>>,
    ) -> Result<QueuedAction, ActionPreflightError> {
        let Some(connection) = self.connections.get(connection_id) else {
            return Err(ActionPreflightError {
                message: format!("Connection {connection_id} not found"),
                notify_user: false,
            });
        };
        let action = action_for_daemon(
            action,
            self.supports_start_page(connection_id),
            self.supports_command_tabs(connection_id),
        )
        .map_err(|error| ActionPreflightError {
            message: error.to_string(),
            notify_user: true,
        })?;
        let config = connection.config().clone();
        let Some(token) = config.effective_auth_token() else {
            return Err(ActionPreflightError {
                message: "No auth token for remote connection".to_string(),
                notify_user: true,
            });
        };
        Ok(QueuedAction {
            config,
            token,
            action,
            result_tx,
        })
    }

    /// Latest agent usage snapshot pushed by `connection_id`'s server.
    pub fn usage(&self, connection_id: &str) -> Option<&okena_core::api::ApiUsage> {
        self.connections.get(connection_id)?.usage()
    }

    /// Ask `connection_id`'s server to refetch agent usage
    /// (`POST /v1/usage/refresh`). Fire-and-forget: the fetched result arrives
    /// as a `usage_changed` push. Returns whether a request was sent (false
    /// when the connection is unknown, not connected, or has no token).
    pub fn request_usage_refresh(
        &self,
        connection_id: &str,
        provider: Option<okena_core::api::ApiUsageProvider>,
    ) -> bool {
        let Some(connection) = self.connections.get(connection_id) else {
            return false;
        };
        if !matches!(connection.status(), ConnectionStatus::Connected) {
            return false;
        }
        let config = connection.config().clone();
        let Some(token) = config.effective_auth_token() else {
            return false;
        };
        self.runtime.spawn(async move {
            if let Err(error) = okena_transport::remote_action::request_usage_refresh_async(
                &config, &token, provider,
            )
            .await
            {
                log::debug!("usage refresh for {} failed: {error}", config.name);
            }
        });
        true
    }

    /// One AI proxy pool account's windows with their history
    /// (`GET /v1/usage/pool/{account_id}`), from `connection_id`'s server.
    pub fn pool_account_history(
        &self,
        connection_id: &str,
        account_id: &str,
        cx: &mut Context<Self>,
    ) -> gpui::Task<Result<okena_core::api::ApiPoolAccountHistory, String>> {
        let Some(connection) = self.connections.get(connection_id) else {
            return Task::ready(Err(format!("Connection {connection_id} not found")));
        };
        let config = connection.config().clone();
        let Some(token) = config.effective_auth_token() else {
            return Task::ready(Err("No auth token for remote connection".to_string()));
        };
        let account_id = account_id.to_string();
        let request = self.runtime.spawn(async move {
            okena_transport::remote_action::get_json_async(
                &config,
                &token,
                &["v1", "usage", "pool", &account_id],
                &[],
            )
            .await
            .map_err(|error| match error {
                okena_transport::remote_action::JsonRequestError::Status {
                    status: 404, ..
                } => "History is unavailable from this host".to_string(),
                error => error.to_string(),
            })
        });
        cx.background_executor().spawn(async move {
            request
                .await
                .unwrap_or_else(|error| Err(format!("History request failed: {error}")))
        })
    }

    /// Send through the same FIFO as `send_action` and return the API response.
    /// Void responses use the canonical `{"ok": true}` envelope.
    pub fn send_action_with_result(
        &self,
        connection_id: &str,
        action: ActionRequest,
        cx: &mut Context<Self>,
    ) -> gpui::Task<Result<serde_json::Value, String>> {
        self.send_action_returning_result(connection_id, action, false, cx)
    }

    /// Return a desktop action's result while retaining the usual action error toasts.
    pub fn send_user_action_with_result(
        &self,
        connection_id: &str,
        action: ActionRequest,
        cx: &mut Context<Self>,
    ) -> gpui::Task<Result<serde_json::Value, String>> {
        self.send_action_returning_result(connection_id, action, true, cx)
    }

    fn send_action_returning_result(
        &self,
        connection_id: &str,
        action: ActionRequest,
        show_preflight_errors: bool,
        cx: &mut Context<Self>,
    ) -> gpui::Task<Result<serde_json::Value, String>> {
        let (result_tx, result_rx) = async_channel::bounded(1);
        let queued = match self.queued_action(connection_id, action, Some(result_tx)) {
            Ok(queued) => queued,
            Err(error) => {
                if show_preflight_errors && error.notify_user {
                    ToastManager::error(error.message.clone(), cx);
                }
                return Task::ready(Err(error.message));
            }
        };
        let queue = self.action_queues.enqueue(connection_id, queued);
        cx.background_executor().spawn(async move {
            let mut result = std::pin::pin!(result_rx.recv());
            let mut closed = std::pin::pin!(queue.closed());
            // A closed queue can retain buffered items while its sender is cached.
            std::future::poll_fn(|cx| {
                use std::future::Future as _;
                use std::task::Poll;
                match result.as_mut().poll(cx) {
                    Poll::Ready(Ok(result)) => return Poll::Ready(result),
                    Poll::Ready(Err(_)) => {}
                    Poll::Pending if closed.as_mut().poll(cx).is_pending() => return Poll::Pending,
                    Poll::Pending => {}
                }
                Poll::Ready(Err(
                    "Action queue closed before returning a result".to_string()
                ))
            })
            .await
        })
    }

    /// Upload a pasted clipboard image to the remote server, which writes it to
    /// a temp file on its own filesystem and bracketed-pastes that path into the
    /// terminal (so a server-side TUI like Claude Code can read it).
    ///
    /// `terminal_id` is the server-local id (already stripped of the
    /// `remote:{cid}:` prefix). Mirrors [`send_action`]'s fire-and-forget HTTP
    /// pattern: spawns on the tokio runtime, logs errors and warns on failure.
    pub fn upload_paste_image(
        &self,
        connection_id: &str,
        terminal_id: &str,
        mime: &str,
        bytes: Vec<u8>,
        cx: &mut Context<Self>,
    ) {
        self.upload_pastes(
            connection_id,
            terminal_id,
            "Image paste",
            vec![PasteUpload {
                endpoint: "paste-image",
                content_type: mime.to_string(),
                extension: None,
                bytes,
            }],
            cx,
        );
    }

    /// Upload dropped files sequentially so their pasted paths preserve order.
    pub fn upload_paste_files(
        &self,
        connection_id: &str,
        terminal_id: &str,
        files: Vec<(String, Vec<u8>)>,
        cx: &mut Context<Self>,
    ) {
        let uploads = files
            .into_iter()
            .map(|(extension, bytes)| PasteUpload {
                endpoint: "paste-file",
                content_type: "application/octet-stream".to_string(),
                extension: Some(extension),
                bytes,
            })
            .collect();
        self.upload_pastes(connection_id, terminal_id, "File drop", uploads, cx);
    }

    fn upload_pastes(
        &self,
        connection_id: &str,
        terminal_id: &str,
        label: &'static str,
        uploads: Vec<PasteUpload>,
        cx: &mut Context<Self>,
    ) {
        if uploads.is_empty() {
            return;
        }
        let config = match self.connections.get(connection_id) {
            Some(conn) => conn.config().clone(),
            None => {
                log::error!("paste upload: connection {} not found", connection_id);
                return;
            }
        };
        let token = match config.effective_auth_token() {
            Some(t) => t,
            None => {
                log::error!(
                    "paste upload: no auth token for connection {}",
                    connection_id
                );
                ToastManager::error("No auth token for remote connection".to_string(), cx);
                return;
            }
        };

        let name = config.name.clone();
        let event_tx = self.event_tx.clone();
        let connection_id = connection_id.to_string();
        let terminal_id = terminal_id.to_string();

        self.runtime.spawn(async move {
            let (client, base_url) =
                match okena_transport::remote_http::async_client_and_url(&config, "") {
                    Ok(client_and_url) => client_and_url,
                    Err(error) => {
                        let _ = event_tx.try_send(ConnectionEvent::ServerWarning {
                            connection_id,
                            message: format!("{label} client initialisation failed: {error}"),
                        });
                        return;
                    }
                };
            for upload in uploads {
                let url = format!("{base_url}/v1/terminals/{terminal_id}/{}", upload.endpoint);
                let mut request = client
                    .post(&url)
                    .header("Authorization", format!("Bearer {}", token))
                    .header("Content-Type", upload.content_type)
                    .body(upload.bytes)
                    .timeout(std::time::Duration::from_secs(90));
                if let Some(extension) = upload.extension {
                    request = request.header("X-Okena-File-Extension", extension);
                }
                let result = request.send().await;

                let message = match result {
                    Ok(response) if response.status().is_success() => {
                        log::debug!("paste upload: success for {}", name);
                        continue;
                    }
                    Ok(response) => {
                        let status = response.status();
                        let body = response.text().await.unwrap_or_default();
                        log::error!("paste upload failed ({status}): {body} for {name}");
                        format!("{label} failed ({status}): {body}")
                    }
                    Err(error) => {
                        log::error!("paste upload request error for {name}: {error}");
                        format!("{label} request failed: {error}")
                    }
                };
                let _ = event_tx.try_send(ConnectionEvent::ServerWarning {
                    connection_id: connection_id.clone(),
                    message,
                });
            }
        });
    }

    /// Handle an event from a connection's tokio task.
    fn handle_event(&mut self, event: ConnectionEvent, cx: &mut Context<Self>) {
        let event_label: &'static str = match &event {
            ConnectionEvent::StatusChanged { .. } => "StatusChanged",
            ConnectionEvent::TokenObtained { .. } => "TokenObtained",
            ConnectionEvent::TlsUpgraded { .. } => "TlsUpgraded",
            ConnectionEvent::StateReceived { .. } => "StateReceived",
            ConnectionEvent::SettingsChanged { .. } => "SettingsChanged",
            ConnectionEvent::SubscriptionMappings { .. } => "SubscriptionMappings",
            ConnectionEvent::GitStatusChanged { .. } => "GitStatusChanged",
            ConnectionEvent::SystemStatsChanged { .. } => "SystemStatsChanged",
            ConnectionEvent::UsageChanged { .. } => "UsageChanged",
            ConnectionEvent::Toast { .. } => "Toast",
            ConnectionEvent::PresentationRequested { .. } => "PresentationRequested",
            ConnectionEvent::AppRestartRequested { .. } => "AppRestartRequested",
            ConnectionEvent::ServerWarning { .. } => "ServerWarning",
            ConnectionEvent::TokenRefreshed { .. } => "TokenRefreshed",
        };
        let _slow = okena_core::timing::SlowGuard::with_detail(
            "RemoteConnectionManager::handle_event",
            event_label,
        );
        match event {
            ConnectionEvent::StatusChanged {
                connection_id,
                status,
            } => {
                if let Some(conn) = self.connections.get_mut(&connection_id) {
                    let prev = std::mem::replace(conn.status_mut(), status.clone());
                    if matches!(status, ConnectionStatus::Connected)
                        && !matches!(prev, ConnectionStatus::Connected)
                    {
                        *self
                            .connected_generations
                            .entry(connection_id.clone())
                            .or_default() += 1;
                    }
                    let name = &conn.config().name;
                    match &status {
                        ConnectionStatus::Error(msg) => {
                            ToastManager::error(format!("{}: {}", name, msg), cx);
                        }
                        ConnectionStatus::Reconnecting { attempt: 1 } => {
                            ToastManager::warning(
                                format!("{}: Connection lost, reconnecting...", name),
                                cx,
                            );
                        }
                        ConnectionStatus::Connected
                            if matches!(prev, ConnectionStatus::Reconnecting { .. }) =>
                        {
                            ToastManager::info(format!("{}: Reconnected", name), cx);
                        }
                        _ => {}
                    }
                    // A dead connection's usage is stale; drop it so the
                    // widgets stop showing old numbers. Reconnects re-push.
                    if matches!(
                        status,
                        ConnectionStatus::Disconnected | ConnectionStatus::Error(_)
                    ) && conn.usage().is_some()
                    {
                        conn.set_usage(None);
                        cx.emit(RemoteManagerEvent::UsageChanged {
                            connection_id: connection_id.clone(),
                        });
                    }
                }
                // The local daemon backs the whole GUI; when its connection
                // dead-ends, ask the app to self-heal (re-run discovery/ensure).
                if is_local_connection_terminal_failure(&connection_id, &status) {
                    cx.emit(RemoteManagerEvent::LocalConnectionFailed);
                }
                // A daemon out of reach has no current figures; the next
                // stats after it reconnects bring them back.
                if !matches!(status, ConnectionStatus::Connected) {
                    file_process_memory(&connection_id, None, cx);
                }
                cx.notify();
            }
            ConnectionEvent::TokenObtained {
                connection_id,
                token,
                cert_fingerprint,
            } => {
                let now = now_unix_timestamp();
                if let Some(conn) = self.connections.get_mut(&connection_id) {
                    conn.config_mut().saved_token = Some(token.clone());
                    conn.config_mut().token_obtained_at = Some(now);
                    // Pin the cert on first successful TLS pairing (TOFU).
                    if cert_fingerprint.is_some() {
                        conn.config_mut().pinned_cert_sha256 = cert_fingerprint.clone();
                    }
                }
                // Persist token (+ pinned cert) to settings (off GPUI thread)
                let cid = connection_id.clone();
                let tok = token.clone();
                let fp = cert_fingerprint.clone();
                cx.background_executor()
                    .spawn(async move {
                        let _ = update_remote_connections(|conns| {
                            if let Some(saved) = conns.iter_mut().find(|c| c.id == cid) {
                                saved.saved_token = Some(tok);
                                saved.token_obtained_at = Some(now);
                                if fp.is_some() {
                                    saved.pinned_cert_sha256 = fp;
                                }
                            }
                        });
                    })
                    .detach();
                cx.notify();
            }
            ConnectionEvent::TlsUpgraded {
                connection_id,
                cert_fingerprint,
            } => {
                if let Some(conn) = self.connections.get_mut(&connection_id) {
                    conn.config_mut().tls = true;
                    conn.config_mut().pinned_cert_sha256 = cert_fingerprint.clone();
                }
                let cid = connection_id.clone();
                let fp = cert_fingerprint.clone();
                cx.background_executor()
                    .spawn(async move {
                        let _ = update_remote_connections(|conns| {
                            if let Some(saved) = conns.iter_mut().find(|c| c.id == cid) {
                                saved.tls = true;
                                saved.pinned_cert_sha256 = fp;
                            }
                        });
                    })
                    .detach();
                cx.notify();
            }
            ConnectionEvent::StateReceived {
                connection_id,
                state,
            } => {
                if let Some(conn) = self.connections.get_mut(&connection_id) {
                    conn.set_remote_state(Some(*state));
                }
                cx.notify();
            }
            ConnectionEvent::SettingsChanged {
                connection_id,
                settings,
            } => {
                if connection_id == LOCAL_DAEMON_CONNECTION_ID {
                    match serde_json::from_value::<AppSettings>(settings) {
                        Ok(settings) => {
                            cx.emit(RemoteManagerEvent::SettingsChanged(Box::new(settings)))
                        }
                        Err(error) => {
                            log::warn!("Failed to decode daemon settings: {error}");
                        }
                    }
                }
            }
            ConnectionEvent::SubscriptionMappings {
                connection_id,
                mappings,
            } => {
                if let Some(conn) = self.connections.get_mut(&connection_id) {
                    conn.update_stream_mappings(mappings);
                }
            }
            ConnectionEvent::GitStatusChanged {
                connection_id,
                statuses,
            } => {
                if let Some(conn) = self.connections.get_mut(&connection_id)
                    && let Some(state) = conn.remote_state_mut()
                {
                    for project in &mut state.projects {
                        project.git_status = statuses.get(&project.id).cloned();
                    }
                }
                cx.notify();
            }
            ConnectionEvent::SystemStatsChanged {
                connection_id,
                stats,
            } => {
                file_process_memory(&connection_id, stats.memory.clone(), cx);
                if let Some(conn) = self.connections.get_mut(&connection_id) {
                    conn.set_system_stats(Some(stats));
                }
            }
            ConnectionEvent::UsageChanged {
                connection_id,
                usage,
            } => {
                if let Some(conn) = self.connections.get_mut(&connection_id) {
                    conn.set_usage(Some(usage));
                    cx.emit(RemoteManagerEvent::UsageChanged { connection_id });
                }
            }
            ConnectionEvent::PresentationRequested {
                connection_id,
                request,
            } => match presentation_event(&connection_id, request) {
                Ok(event) => cx.emit(event),
                Err(window) => {
                    log::warn!("Ignoring presentation request for invalid window id: {window}");
                }
            },
            ConnectionEvent::AppRestartRequested {
                connection_id,
                request,
            } => {
                if connection_id == LOCAL_DAEMON_CONNECTION_ID {
                    cx.emit(RemoteManagerEvent::AppRestartRequested(request));
                } else {
                    log::warn!("Ignoring app restart request from remote {connection_id}");
                }
            }
            ConnectionEvent::Toast {
                connection_id,
                mut toast,
            } => {
                // A daemon-originated toast: reconstruct the local `Toast` (fresh
                // `created` timestamp, ttl from `ttl_ms`) and show it the same way
                // local toasts are shown.
                //
                // Daemon toasts carry daemon-side project/terminal ids in their
                // soft-close action ids; prefix them with this connection so the
                // GUI's dispatcher routing + prefix-strip-on-dispatch line up.
                for action in &mut toast.actions {
                    for prefix in [SOFT_CLOSE_UNDO_PREFIX, SOFT_CLOSE_KILL_PREFIX] {
                        if let Some((p, t)) = decode_action(&action.id, prefix) {
                            action.id = encode_action(
                                prefix,
                                &make_prefixed_id(&connection_id, &p),
                                &make_prefixed_id(&connection_id, &t),
                            );
                            break;
                        }
                    }
                }
                ToastManager::post(Toast::from_api(&toast), cx);
            }
            ConnectionEvent::ServerWarning {
                connection_id,
                message,
            } => {
                let name = self
                    .connections
                    .get(&connection_id)
                    .map(|c| c.config().name.as_str())
                    .unwrap_or("Remote");
                ToastManager::warning(format!("{}: {}", name, message), cx);
            }
            ConnectionEvent::TokenRefreshed {
                connection_id,
                token,
            } => {
                let now = now_unix_timestamp();
                if let Some(conn) = self.connections.get_mut(&connection_id) {
                    conn.config_mut().saved_token = Some(token.clone());
                    conn.config_mut().token_obtained_at = Some(now);
                    conn.update_shared_token(&token);
                }
                let cid = connection_id.clone();
                let tok = token.clone();
                cx.background_executor()
                    .spawn(async move {
                        let _ = update_remote_connections(|conns| {
                            if let Some(saved) = conns.iter_mut().find(|c| c.id == cid) {
                                saved.saved_token = Some(tok);
                                saved.token_obtained_at = Some(now);
                            }
                        });
                    })
                    .detach();
            }
        }
    }

    /// Start a periodic token refresh task.
    /// Checks every 10 minutes and refreshes tokens older than 3 days.
    pub fn start_token_refresh_task(&self, cx: &mut Context<Self>) {
        let event_tx = self.event_tx.clone();
        let runtime = self.runtime.clone();

        cx.spawn(async move |this: WeakEntity<Self>, cx| {
            loop {
                // Sleep 10 minutes between checks
                cx.background_executor()
                    .timer(std::time::Duration::from_secs(600))
                    .await;

                // Collect configs of Connected connections
                let configs: Vec<RemoteConnectionConfig> = match this.update(cx, |this, _cx| {
                    this.connections
                        .values()
                        .filter(|c| matches!(c.status(), ConnectionStatus::Connected))
                        .map(|c| c.config().clone())
                        .collect()
                }) {
                    Ok(configs) => configs,
                    Err(_) => break, // Entity dropped
                };

                // Try refresh for each (runs on tokio runtime)
                for config in configs {
                    let event_tx = event_tx.clone();
                    runtime.spawn(async move {
                        try_refresh_token(&config, &event_tx).await;
                    });
                }
            }
        })
        .detach();
    }
}

impl EventEmitter<RemoteManagerEvent> for RemoteConnectionManager {}

/// Decide whether the terminal-activity pump should repaint, given the previous
/// and current per-terminal `content_generation` snapshots.
///
/// Returns true when any terminal's generation advanced (new output parsed) or
/// when a terminal appeared/disappeared. A pure helper so the change-detection
/// branches stay testable without a live GPUI/tokio stack.
fn activity_changed(last: &HashMap<String, u64>, current: &HashMap<String, u64>) -> bool {
    // A pure removal (terminal gone, none added) won't show up when scanning
    // `current`, so compare counts first.
    if last.len() != current.len() {
        return true;
    }
    current
        .iter()
        .any(|(id, generation)| last.get(id) != Some(generation))
}

/// Whether a status change should trigger local-daemon recovery.
///
/// True only for the implicit local-daemon loopback connection reaching the
/// terminal `Error` state — the two dead-end paths in the client engine
/// (initial connect exhausting its attempts, and the WS reconnect loop
/// exhausting its attempts) both land here. User-managed remotes and every
/// non-terminal state (Connecting/Pairing/Reconnecting/Connected/Disconnected)
/// return false, so a normal reconnect — or `remove_connection`, which sets
/// Disconnected without emitting Error — never provokes recovery. Pure so the
/// decision is testable without a live GPUI/tokio stack.
fn is_local_connection_terminal_failure(connection_id: &str, status: &ConnectionStatus) -> bool {
    connection_id == LOCAL_DAEMON_CONNECTION_ID && matches!(status, ConnectionStatus::Error(_))
}

fn now_unix_timestamp() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs() as i64
}

fn windows_for_connection(windows: &[ApiWindow], connection_id: &str) -> Vec<ApiWindow> {
    windows
        .iter()
        .map(|window| {
            let mut window = window.clone();
            window.visible_project_ids = window
                .visible_project_ids
                .iter()
                .filter(|id| is_remote_terminal(id, connection_id))
                .map(|id| strip_prefix(id, connection_id))
                .collect();
            window
        })
        .collect()
}

/// Map a daemon's presentation request onto this client: prefix its ids for
/// `connection_id` and parse its window. `Err` carries a malformed window id.
fn presentation_event(
    connection_id: &str,
    request: ClientPresentationRequest,
) -> Result<RemoteManagerEvent, String> {
    let parse_window = |window: Option<String>| match window {
        None => Ok(None),
        Some(raw) => WindowId::from_wire(&raw).map(Some).ok_or(raw),
    };
    Ok(match request {
        ClientPresentationRequest::FocusTerminal(request) => {
            RemoteManagerEvent::TerminalFocusRequested {
                project_id: make_prefixed_id(connection_id, &request.project_id),
                terminal_id: make_prefixed_id(connection_id, &request.terminal_id),
                window: parse_window(request.window)?,
            }
        }
        ClientPresentationRequest::ProjectVisibility(request) => {
            RemoteManagerEvent::ProjectVisibilityRequested {
                project_id: make_prefixed_id(connection_id, &request.project_id),
                show: request.show,
                window: parse_window(request.window)?,
            }
        }
        ClientPresentationRequest::Fullscreen(request) => RemoteManagerEvent::FullscreenRequested {
            project_id: make_prefixed_id(connection_id, &request.project_id),
            terminal_id: request
                .terminal_id
                .map(|terminal_id| make_prefixed_id(connection_id, &terminal_id)),
            window: parse_window(request.window)?,
        },
        ClientPresentationRequest::ProjectPlacement(request) => {
            RemoteManagerEvent::ProjectPlacementRequested {
                project_id: make_prefixed_id(connection_id, &request.project_id),
                window: WindowId::from_wire(&request.window).ok_or(request.window)?,
            }
        }
        ClientPresentationRequest::ProjectLayout(request) => {
            RemoteManagerEvent::ProjectLayoutRequested {
                mode: request.mode,
                window: parse_window(request.window)?,
            }
        }
        ClientPresentationRequest::StatusLanes(request) => {
            RemoteManagerEvent::StatusLanesRequested {
                project_id: make_prefixed_id(connection_id, &request.project_id),
                on: request.on,
                window: parse_window(request.window)?,
            }
        }
        ClientPresentationRequest::OverviewStatusLanes(request) => {
            RemoteManagerEvent::OverviewStatusLanesRequested {
                on: request.on,
                window: parse_window(request.window)?,
            }
        }
    })
}

#[cfg(test)]
mod tests {
    use super::{
        ActionQueues, QueuedAction, RemoteConnectionManager, RemoteManagerEvent, activity_changed,
        coalesce_settings_actions, is_local_connection_terminal_failure, make_prefixed_id,
        merge_settings_patches, presentation_event, run_action_queue, windows_for_connection,
    };
    use okena_core::api::{
        ActionRequest, ApiFullscreenRequest, ApiOverviewStatusLanesRequest,
        ApiProjectLayoutRequest, ApiProjectPlacementRequest, ApiProjectVisibilityRequest,
        ApiStatusLanesRequest, ApiWindow,
    };
    use okena_core::ws::ClientPresentationRequest;
    use okena_transport::client::{ConnectionStatus, LOCAL_DAEMON_CONNECTION_ID};
    use okena_workspace::state::{ProjectLayoutMode, WindowId};
    use okena_workspace::toast::ToastManager;
    use serde_json::json;
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::time::{Duration, Instant};

    #[test]
    fn old_daemon_keeps_legacy_terminal_actions() {
        use okena_core::shell::ShellType;

        let action = ActionRequest::CreateTerminal {
            project_id: "p1".into(),
            start_page: true,
        };
        let legacy = super::action_for_daemon(action.clone(), false, false).unwrap();
        assert_eq!(
            serde_json::to_value(legacy).unwrap(),
            json!({ "action": "create_terminal", "project_id": "p1" })
        );
        assert!(matches!(
            super::action_for_daemon(action, true, false).unwrap(),
            ActionRequest::CreateTerminal {
                start_page: true,
                ..
            }
        ));

        let launch = |command| ActionRequest::LaunchStartPage {
            project_id: "p1".into(),
            page_id: None,
            shell: ShellType::Default,
            command,
        };
        assert!(matches!(
            super::action_for_daemon(launch(None), false, false).unwrap(),
            ActionRequest::CreateTerminal {
                start_page: false,
                ..
            }
        ));
        assert!(
            super::action_for_daemon(launch(Some("echo original".into())), false, false).is_err()
        );
    }

    #[test]
    fn command_tabs_require_an_explicit_daemon_capability() {
        let action = ActionRequest::AddCommandTab {
            project_id: "p1".into(),
            terminal_id: "source".into(),
            shell: okena_core::shell::ShellType::Default,
            command: "echo command".into(),
        };
        for supports_start_page in [false, true] {
            assert_eq!(
                super::action_for_daemon(action.clone(), supports_start_page, false).err(),
                Some("Command tabs are unavailable on this daemon")
            );
        }
        let supported = super::action_for_daemon(action.clone(), true, true).unwrap();
        assert_eq!(
            serde_json::to_value(supported).unwrap(),
            serde_json::to_value(action).unwrap()
        );
    }

    fn accept_until(listener: &TcpListener, deadline: Instant) -> TcpStream {
        loop {
            match listener.accept() {
                Ok((stream, _)) => {
                    // Winsock inherits the listener's nonblocking mode. The
                    // HTTP request parser below expects blocking reads.
                    stream.set_nonblocking(false).unwrap();
                    let remaining = deadline
                        .saturating_duration_since(Instant::now())
                        .max(Duration::from_millis(1));
                    stream.set_read_timeout(Some(remaining)).unwrap();
                    stream.set_write_timeout(Some(remaining)).unwrap();
                    return stream;
                }
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                    assert!(Instant::now() < deadline, "timed out waiting for request");
                    std::thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("failed to accept request: {error}"),
            }
        }
    }

    fn read_request_body(stream: &mut TcpStream) -> String {
        let mut reader = BufReader::new(&mut *stream);
        let mut content_length = 0;
        loop {
            let mut line = String::new();
            assert_ne!(
                reader.read_line(&mut line).unwrap(),
                0,
                "connection closed before the HTTP headers ended"
            );
            if line == "\r\n" {
                break;
            }
            let lowercase = line.to_ascii_lowercase();
            if let Some(value) = lowercase.strip_prefix("content-length:") {
                content_length = value.trim().parse().unwrap();
            }
        }
        let mut body = vec![0; content_length];
        reader.read_exact(&mut body).unwrap();
        String::from_utf8(body).unwrap()
    }

    fn respond_ok(stream: &mut TcpStream) {
        respond_json(stream, "200 OK", json!({ "ok": true }));
    }

    fn respond_json(stream: &mut TcpStream, status: &str, body: serde_json::Value) {
        let body = body.to_string();
        stream
            .write_all(
                format!(
                    "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
                    body.len()
                )
                .as_bytes(),
            )
            .unwrap();
    }

    #[test]
    fn local_error_status_triggers_recovery() {
        assert!(is_local_connection_terminal_failure(
            LOCAL_DAEMON_CONNECTION_ID,
            &ConnectionStatus::Error("dead socket".into()),
        ));
    }

    #[test]
    fn local_non_error_states_do_not_trigger_recovery() {
        // Reconnecting/Connected/etc. are transient or healthy — not dead-ends.
        // Disconnected is what `remove_connection` (on quit) leaves behind, so
        // it must never look like a failure.
        for status in [
            ConnectionStatus::Disconnected,
            ConnectionStatus::Connecting,
            ConnectionStatus::Pairing,
            ConnectionStatus::Connected,
            ConnectionStatus::Reconnecting { attempt: 3 },
        ] {
            assert!(!is_local_connection_terminal_failure(
                LOCAL_DAEMON_CONNECTION_ID,
                &status
            ));
        }
    }

    #[test]
    fn user_remote_error_does_not_trigger_recovery() {
        // A user-managed remote failing is surfaced as a toast only; recovery is
        // reserved for the daemon the GUI depends on.
        assert!(!is_local_connection_terminal_failure(
            "some-user-remote",
            &ConnectionStatus::Error("gone".into()),
        ));
    }

    #[test]
    fn action_queue_waits_for_each_response_before_sending_the_next_action() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut first = accept_until(&listener, deadline);
            assert!(read_request_body(&mut first).contains("first"));

            std::thread::sleep(Duration::from_millis(100));
            match listener.accept() {
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Ok(_) => panic!("second action started before the first response"),
                Err(error) => panic!("failed to inspect action queue: {error}"),
            }
            respond_ok(&mut first);

            let mut second = accept_until(&listener, deadline);
            assert!(read_request_body(&mut second).contains("second"));
            respond_json(&mut second, "200 OK", json!({ "mission_id": "created" }));
        });

        let runtime = Arc::new(
            tokio::runtime::Builder::new_multi_thread()
                .enable_all()
                .build()
                .unwrap(),
        );
        let (event_tx, _event_rx) = async_channel::unbounded();
        let queues = ActionQueues::new(runtime.clone(), event_tx);
        let mut config = make_config("127.0.0.1", port);
        config.name = "ordered-test".to_string();
        let (result_tx, result_rx) = async_channel::bounded(1);
        for terminal_id in ["first", "second"] {
            queues.enqueue(
                "connection",
                QueuedAction {
                    config: config.clone(),
                    token: "token".to_string(),
                    result_tx: (terminal_id == "second").then(|| result_tx.clone()),
                    action: ActionRequest::SendText {
                        terminal_id: terminal_id.to_string(),
                        text: "input".to_string(),
                    },
                },
            );
        }
        drop(result_tx);

        runtime.block_on(async {
            let result = tokio::time::timeout(Duration::from_secs(3), result_rx.recv())
                .await
                .unwrap()
                .unwrap();
            assert_eq!(result.unwrap(), json!({ "mission_id": "created" }));
            assert!(result_rx.recv().await.is_err(), "result must be sent once");
        });

        server.join().unwrap();
    }

    #[test]
    fn settings_results_are_not_coalesced_and_rejections_still_warn() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            for font_size in [18, 19, 20, 21, 22] {
                let mut request = accept_until(&listener, deadline);
                let body: serde_json::Value =
                    serde_json::from_str(&read_request_body(&mut request)).unwrap();
                assert_eq!(body["patch"]["font_size"], font_size);
                if font_size == 19 {
                    respond_json(
                        &mut request,
                        "400 Bad Request",
                        json!({ "error": "rejected" }),
                    );
                } else {
                    respond_ok(&mut request);
                }
            }
        });
        let (action_tx, action_rx) = async_channel::unbounded();
        let mut results = Vec::new();
        for font_size in [18, 19, 20, 21, 22] {
            let mut action = settings_action(json!({ "font_size": font_size }), port);
            if font_size == 19 || font_size == 20 {
                let (tx, rx) = async_channel::bounded(1);
                action.result_tx = Some(tx);
                results.push(rx);
            } else if font_size == 22 {
                let (tx, rx) = async_channel::bounded(1);
                action.result_tx = Some(tx);
                drop(rx);
            }
            action_tx.try_send(action).unwrap();
        }
        drop(action_tx);
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (event_tx, event_rx) = async_channel::unbounded();
        runtime.block_on(run_action_queue(
            "connection".to_string(),
            action_rx,
            event_tx,
        ));
        assert!(
            results[0]
                .try_recv()
                .unwrap()
                .unwrap_err()
                .contains("rejected")
        );
        assert_eq!(
            results[1].try_recv().unwrap().unwrap(),
            json!({ "ok": true })
        );
        for result in results {
            assert!(result.is_closed());
            assert!(result.try_recv().is_err());
        }
        match event_rx.try_recv().unwrap() {
            okena_transport::client::ConnectionEvent::ServerWarning { message, .. } => {
                assert!(message.contains("rejected"));
            }
            _ => panic!("expected ServerWarning"),
        }
        server.join().unwrap();
    }

    #[gpui::test]
    fn action_result_reports_missing_connection_token_and_closed_queue(
        cx: &mut gpui::TestAppContext,
    ) {
        let manager = cx.new(|cx| RemoteConnectionManager::new(make_terminals(), cx));
        let missing = manager.update(cx, |rm, cx| {
            rm.send_action_with_result(
                "missing",
                ActionRequest::SetSettings { patch: json!({}) },
                cx,
            )
        });
        assert!(
            cx.foreground_executor
                .block_test(missing)
                .unwrap_err()
                .contains("not found")
        );

        let mut config = make_config("127.0.0.1", 1);
        let id = config.id.clone();
        manager.update(cx, |rm, _cx| {
            let connection = crate::connection::RemoteConnection::new(
                config.clone(),
                rm.runtime.clone(),
                rm.terminals.clone(),
                rm.event_tx.clone(),
                rm.activity_tx.clone(),
            );
            rm.connections.insert(id.clone(), connection);
        });
        let toasts = ToastManager::new();
        cx.update(|cx| cx.set_global(toasts.clone()));
        let no_token = manager.update(cx, |rm, cx| {
            rm.send_action_with_result(&id, ActionRequest::SetSettings { patch: json!({}) }, cx)
        });
        assert!(
            cx.foreground_executor
                .block_test(no_token)
                .unwrap_err()
                .contains("No auth token")
        );
        assert!(toasts.0.lock().is_empty());
        // Desktop-initiated actions keep the toast `send_action` shows.
        let user_no_token = manager.update(cx, |rm, cx| {
            rm.send_user_action_with_result(
                &id,
                ActionRequest::SetSettings { patch: json!({}) },
                cx,
            )
        });
        assert!(
            cx.foreground_executor
                .block_test(user_no_token)
                .unwrap_err()
                .contains("No auth token")
        );
        let posted: Vec<String> = toasts.0.lock().iter().map(|t| t.message.clone()).collect();
        assert_eq!(posted, ["No auth token for remote connection"]);

        config.saved_token = Some("token".to_string());
        let closed = manager.update(cx, |rm, cx| {
            *rm.connections.get_mut(&id).unwrap().config_mut() = config;
            let (tx, rx) = async_channel::unbounded();
            drop(rx);
            rm.action_queues.senders.lock().insert(id.clone(), tx);
            rm.send_action_with_result(&id, ActionRequest::SetSettings { patch: json!({}) }, cx)
        });
        assert!(
            cx.foreground_executor
                .block_test(closed)
                .unwrap_err()
                .contains("queue closed")
        );

        let (tx, rx) = async_channel::unbounded();
        let interrupted = manager.update(cx, |rm, cx| {
            rm.action_queues.senders.lock().insert(id.clone(), tx);
            rm.send_action_with_result(&id, ActionRequest::SetSettings { patch: json!({}) }, cx)
        });
        assert_eq!(rx.len(), 1);
        drop(rx);
        assert!(
            cx.foreground_executor
                .block_test(interrupted)
                .unwrap_err()
                .contains("queue closed")
        );
    }

    fn settings_action(patch: serde_json::Value, port: u16) -> QueuedAction {
        QueuedAction {
            config: make_config("127.0.0.1", port),
            token: "token".to_string(),
            action: ActionRequest::SetSettings { patch },
            result_tx: None,
        }
    }

    #[test]
    fn merge_settings_patches_keeps_disjoint_fields_and_clear_tokens() {
        let mut merged =
            json!({ "font_size": 19.0, "hooks": { "terminal": { "on_create": "a" } } });
        merge_settings_patches(
            &mut merged,
            json!({ "font_size": 21.0, "hooks": { "terminal": { "on_create": null } } }),
        );
        assert_eq!(
            merged,
            json!({ "font_size": 21.0, "hooks": { "terminal": { "on_create": null } } })
        );
    }

    #[test]
    fn coalescing_two_settings_actions_merges_their_patches() {
        let older = settings_action(json!({ "font_size": 19.0 }), 1);
        let newer = settings_action(json!({ "session_backend": "None" }), 2);

        let coalesced = coalesce_settings_actions(older, newer);

        // The newest action's connection details win; both deltas survive.
        assert_eq!(coalesced.config.port, 2);
        match coalesced.action {
            ActionRequest::SetSettings { patch } => assert_eq!(
                patch,
                json!({ "font_size": 19.0, "session_backend": "None" })
            ),
            other => panic!("expected SetSettings, got {other:?}"),
        }
    }

    #[test]
    fn queued_settings_actions_are_sent_as_one_merged_patch() {
        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        listener.set_nonblocking(true).unwrap();
        let port = listener.local_addr().unwrap().port();
        let server = std::thread::spawn(move || {
            let deadline = Instant::now() + Duration::from_secs(3);
            let mut request = accept_until(&listener, deadline);
            let body = read_request_body(&mut request);
            assert!(body.contains("font_size"), "earlier patch lost: {body}");
            assert!(body.contains("session_backend"), "later patch lost: {body}");
            respond_ok(&mut request);

            std::thread::sleep(Duration::from_millis(100));
            match listener.accept() {
                Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {}
                Ok(_) => panic!("the coalesced patches were sent as separate requests"),
                Err(error) => panic!("failed to inspect action queue: {error}"),
            }
        });

        // Both actions are queued before the loop runs, so it always coalesces.
        let (action_tx, action_rx) = async_channel::unbounded();
        action_tx
            .try_send(settings_action(json!({ "font_size": 19.0 }), port))
            .unwrap();
        action_tx
            .try_send(settings_action(json!({ "session_backend": "None" }), port))
            .unwrap();
        drop(action_tx);

        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let (event_tx, _event_rx) = async_channel::unbounded();
        runtime.block_on(run_action_queue(
            "connection".to_string(),
            action_rx,
            event_tx,
        ));

        server.join().unwrap();
    }

    fn gens(pairs: &[(&str, u64)]) -> HashMap<String, u64> {
        pairs.iter().map(|(id, g)| (id.to_string(), *g)).collect()
    }

    #[test]
    fn activity_changed_detects_generation_advance() {
        let last = gens(&[("a", 1), ("b", 5)]);
        let current = gens(&[("a", 1), ("b", 6)]); // b produced output
        assert!(activity_changed(&last, &current));
    }

    #[test]
    fn activity_changed_false_when_idle() {
        let last = gens(&[("a", 1), ("b", 5)]);
        let current = gens(&[("a", 1), ("b", 5)]);
        assert!(!activity_changed(&last, &current));
    }

    #[test]
    fn activity_changed_detects_added_and_removed_terminals() {
        let last = gens(&[("a", 1)]);
        assert!(activity_changed(&last, &gens(&[("a", 1), ("b", 1)]))); // added
        assert!(activity_changed(&last, &gens(&[]))); // removed
    }

    #[test]
    fn activity_changed_detects_swap_at_equal_count() {
        // One terminal removed, another added in the same tick — counts match
        // but the new id isn't in the previous snapshot.
        let last = gens(&[("a", 3)]);
        let current = gens(&[("b", 3)]);
        assert!(activity_changed(&last, &current));
    }
    use gpui::AppContext as _;
    use okena_terminal::TerminalsRegistry;
    use okena_transport::client::RemoteConnectionConfig;
    use parking_lot::Mutex as PMutex;
    use std::collections::HashMap;
    use std::sync::Arc;

    fn make_config(host: &str, port: u16) -> RemoteConnectionConfig {
        RemoteConnectionConfig {
            id: uuid::Uuid::new_v4().to_string(),
            name: format!("{}:{}", host, port),
            host: host.to_string(),
            port,
            saved_token: None,
            token_obtained_at: None,
            tls: false,
            pinned_cert_sha256: None,
            local_endpoint: None,
        }
    }

    fn make_terminals() -> TerminalsRegistry {
        Arc::new(PMutex::new(HashMap::new()))
    }

    #[gpui::test]
    fn title_only_output_notifies_without_focus_or_workspace_changes(
        cx: &mut gpui::TestAppContext,
    ) {
        use okena_terminal::terminal::{Terminal, TerminalSize};

        let terminals = make_terminals();
        let id = "remote:test:title".to_string();
        let (tx, _rx) = async_channel::unbounded();
        let terminal = Arc::new(Terminal::new(
            id.clone(),
            TerminalSize::default(),
            Arc::new(crate::backend::RemoteTransport::new(tx, "test".into())),
            String::new(),
        ));
        terminals.lock().insert(id.clone(), terminal.clone());
        let manager = cx.new(|cx| RemoteConnectionManager::new(terminals.clone(), cx));
        let titles = Arc::new(PMutex::new(Vec::new()));
        let awaiting_activity = Arc::new(PMutex::new(Vec::<String>::new()));
        let _subscription = cx.update({
            let titles = titles.clone();
            let awaiting_activity = awaiting_activity.clone();
            let terminals = terminals.clone();
            let id = id.clone();
            |cx| {
                cx.subscribe(&manager, move |_, event: &RemoteManagerEvent, _| {
                    if let RemoteManagerEvent::TerminalTitlesChanged(ids) = event {
                        assert_eq!(ids, &vec![id.clone()]);
                        // Subscribers must see the already parsed title.
                        titles
                            .lock()
                            .push(terminals.lock().get(&id).unwrap().title());
                        assert!(awaiting_activity.lock().is_empty());
                        *awaiting_activity.lock() = ids.clone();
                    } else if let RemoteManagerEvent::TerminalActivity(ids) = event {
                        let mut pending = awaiting_activity.lock();
                        assert!(pending.iter().all(|id| ids.contains(id)));
                        pending.clear();
                    }
                })
            }
        });
        let wake = |cx: &mut gpui::TestAppContext| {
            manager.update(cx, |manager, _| {
                manager.activity_tx.try_send(()).unwrap();
            });
            cx.run_until_parked();
            assert!(
                awaiting_activity.lock().is_empty(),
                "title event must be followed by activity"
            );
        };

        // A split OSC is not a title change until its terminator arrives.
        terminal.enqueue_output(b"\x1b]0;working");
        wake(cx);
        assert!(titles.lock().is_empty());
        terminal.enqueue_output(b"\x07");
        wake(cx);
        assert_eq!(*titles.lock(), vec![Some("working".into())]);

        // Neither identical titles nor ordinary text invalidate headers.
        terminal.enqueue_output(b"\x1b]2;working\x1b\\ordinary output");
        wake(cx);
        assert_eq!(titles.lock().len(), 1);

        // Multiple updates in one drain publish only the latest title.
        terminal.enqueue_output(b"\x1b]0;step 1\x07\x1b]2;step 2\x1b\\");
        wake(cx);
        assert_eq!(titles.lock().last(), Some(&Some("step 2".into())));
        assert_eq!(titles.lock().len(), 2);
        terminal.enqueue_output(b"\x1b]0;\x07");
        wake(cx);
        assert_eq!(titles.lock().last(), Some(&Some(String::new())));
        assert_eq!(titles.lock().len(), 3);

        // Removal prunes the remembered title; a reused ID must notify again.
        terminal.enqueue_output(b"\x1b]0;reused\x07");
        wake(cx);
        terminals.lock().remove(&id);
        wake(cx);
        terminals.lock().insert(id.clone(), terminal.clone());
        wake(cx);
        assert_eq!(titles.lock().len(), 5);
        assert_eq!(titles.lock().last(), Some(&Some("reused".into())));

        // Replacement without an intervening removal wake can reuse a content
        // generation. Its changed title still needs one scheduling activity.
        let (tx, _rx) = async_channel::unbounded();
        let replacement = Arc::new(Terminal::new(
            id.clone(),
            TerminalSize::default(),
            Arc::new(crate::backend::RemoteTransport::new(tx, "test".into())),
            String::new(),
        ));
        for _ in 0..terminal.content_generation() {
            replacement.enqueue_output(b"\x1b]0;replacement\x07");
            replacement.process_pending_output();
        }
        assert_eq!(
            replacement.content_generation(),
            terminal.content_generation()
        );
        terminals.lock().insert(id, replacement);
        wake(cx);
        assert_eq!(titles.lock().len(), 6);
        assert_eq!(titles.lock().last(), Some(&Some("replacement".into())));
    }

    #[gpui::test]
    fn test_add_duplicate_connection_returns_err(cx: &mut gpui::TestAppContext) {
        let terminals = make_terminals();
        let manager = cx.new(|cx| RemoteConnectionManager::new(terminals, cx));

        let config1 = make_config("192.168.1.10", 19100);
        let config2 = make_config("192.168.1.10", 19100); // same host:port, different ID

        manager.update(cx, |rm, cx| {
            assert!(rm.add_connection(config1, cx).is_ok());
        });

        manager.update(cx, |rm, cx| {
            let result = rm.add_connection(config2, cx);
            assert!(result.is_err(), "duplicate host:port should be rejected");
            assert!(result.unwrap_err().contains("Already connected"));
        });
    }

    #[gpui::test]
    fn dead_connection_drops_usage_and_emits_usage_changed(cx: &mut gpui::TestAppContext) {
        let manager = cx.new(|cx| RemoteConnectionManager::new(make_terminals(), cx));
        let config = make_config("127.0.0.1", 1);
        let id = config.id.clone();
        manager.update(cx, |rm, _cx| {
            let mut connection = crate::connection::RemoteConnection::new(
                config,
                rm.runtime.clone(),
                rm.terminals.clone(),
                rm.event_tx.clone(),
                rm.activity_tx.clone(),
            );
            connection.set_usage(Some(okena_core::api::ApiUsage::default()));
            rm.connections.insert(id.clone(), connection);
        });
        let events = Arc::new(PMutex::new(Vec::new()));
        let _subscription = cx.update({
            let events = events.clone();
            |cx| {
                cx.subscribe(&manager, move |_, event: &RemoteManagerEvent, _| {
                    if let RemoteManagerEvent::UsageChanged { connection_id } = event {
                        events.lock().push(connection_id.clone());
                    }
                })
            }
        });

        let status = |status| okena_transport::client::ConnectionEvent::StatusChanged {
            connection_id: id.clone(),
            status,
        };
        manager.update(cx, |rm, cx| {
            rm.handle_event(status(ConnectionStatus::Reconnecting { attempt: 2 }), cx);
            assert!(rm.usage(&id).is_some(), "a transient drop keeps usage");
            rm.handle_event(status(ConnectionStatus::Error("gone".into())), cx);
            assert!(rm.usage(&id).is_none());
            // Already empty: no second event.
            rm.handle_event(status(ConnectionStatus::Disconnected), cx);
        });
        cx.run_until_parked();
        assert_eq!(*events.lock(), vec![id.clone()]);
    }

    #[gpui::test]
    fn test_add_different_host_port_returns_ok(cx: &mut gpui::TestAppContext) {
        let terminals = make_terminals();
        let manager = cx.new(|cx| RemoteConnectionManager::new(terminals, cx));

        let config1 = make_config("192.168.1.10", 19100);
        let config2 = make_config("192.168.1.11", 19100); // different host
        let config3 = make_config("192.168.1.10", 19101); // different port

        manager.update(cx, |rm, cx| {
            assert!(rm.add_connection(config1, cx).is_ok());
            assert!(rm.add_connection(config2, cx).is_ok());
            assert!(rm.add_connection(config3, cx).is_ok());
        });
    }

    #[test]
    fn presentation_event_prefixes_ids_and_parses_window() {
        let extra = uuid::Uuid::new_v4();
        let event = presentation_event(
            "conn",
            ClientPresentationRequest::ProjectVisibility(ApiProjectVisibilityRequest {
                project_id: "p1".into(),
                show: false,
                window: Some(extra.to_string()),
            }),
        );
        assert!(matches!(
            event,
            Ok(RemoteManagerEvent::ProjectVisibilityRequested { project_id, show: false, window: Some(WindowId::Extra(id)) })
                if project_id == "remote:conn:p1" && id == extra
        ));

        let event = presentation_event(
            "conn",
            ClientPresentationRequest::Fullscreen(ApiFullscreenRequest {
                project_id: "p1".into(),
                terminal_id: Some("t1".into()),
                window: None,
            }),
        );
        assert!(matches!(
            event,
            Ok(RemoteManagerEvent::FullscreenRequested { project_id, terminal_id: Some(terminal_id), window: None })
                if project_id == "remote:conn:p1" && terminal_id == "remote:conn:t1"
        ));
    }

    #[test]
    fn presentation_event_maps_project_layout() {
        let event = presentation_event(
            "conn",
            ClientPresentationRequest::ProjectLayout(ApiProjectLayoutRequest {
                mode: ProjectLayoutMode::Grid,
                window: Some("main".into()),
            }),
        );
        assert!(matches!(
            event,
            Ok(RemoteManagerEvent::ProjectLayoutRequested {
                mode: ProjectLayoutMode::Grid,
                window: Some(WindowId::Main)
            })
        ));
    }

    #[test]
    fn presentation_event_maps_status_lanes_with_a_prefixed_project() {
        let event = presentation_event(
            "conn",
            ClientPresentationRequest::StatusLanes(ApiStatusLanesRequest {
                project_id: "p1".into(),
                on: true,
                window: None,
            }),
        );
        let Ok(RemoteManagerEvent::StatusLanesRequested {
            project_id,
            on: true,
            window: None,
        }) = event
        else {
            panic!("expected a status lanes request");
        };
        assert_eq!(project_id, make_prefixed_id("conn", "p1"));
    }

    #[test]
    fn presentation_event_maps_overview_status_lanes() {
        let event = presentation_event(
            "conn",
            ClientPresentationRequest::OverviewStatusLanes(ApiOverviewStatusLanesRequest {
                on: true,
                window: Some("main".into()),
            }),
        );
        assert!(matches!(
            event,
            Ok(RemoteManagerEvent::OverviewStatusLanesRequested {
                on: true,
                window: Some(WindowId::Main),
            })
        ));
    }

    #[test]
    fn presentation_event_rejects_a_malformed_window() {
        let event = presentation_event(
            "conn",
            ClientPresentationRequest::ProjectVisibility(ApiProjectVisibilityRequest {
                project_id: "p1".into(),
                show: true,
                window: Some("second".into()),
            }),
        );
        assert!(matches!(event, Err(window) if window == "second"));
    }

    #[test]
    fn windows_for_connection_keeps_only_its_own_unprefixed_projects() {
        let window = ApiWindow {
            id: "main".into(),
            kind: "main".into(),
            active: true,
            focused_project_id: None,
            focused_terminal_id: None,
            fullscreen: None,
            visible_project_ids: vec![
                "remote:conn:p1".into(),
                "remote:other:p2".into(),
                "remote:conn:p3".into(),
            ],
            folder_filter: None,
            bounds: None,
            sidebar_open: None,
        };
        let windows = windows_for_connection(&[window], "conn");
        assert_eq!(windows.len(), 1);
        assert_eq!(windows[0].id, "main");
        assert!(windows[0].active);
        assert_eq!(windows[0].visible_project_ids, ["p1", "p3"]);
    }

    #[test]
    fn presentation_event_maps_project_placement() {
        let extra = uuid::Uuid::new_v4();
        let event = presentation_event(
            "conn",
            ClientPresentationRequest::ProjectPlacement(ApiProjectPlacementRequest {
                project_id: "p1".into(),
                window: extra.to_string(),
            }),
        );
        assert!(matches!(
            event,
            Ok(RemoteManagerEvent::ProjectPlacementRequested { project_id, window: WindowId::Extra(id) })
                if project_id == "remote:conn:p1" && id == extra
        ));

        let event = presentation_event(
            "conn",
            ClientPresentationRequest::ProjectPlacement(ApiProjectPlacementRequest {
                project_id: "p1".into(),
                window: "second".into(),
            }),
        );
        assert!(matches!(event, Err(window) if window == "second"));
    }
}
