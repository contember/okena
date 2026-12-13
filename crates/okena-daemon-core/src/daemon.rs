//! Final GPUI-free daemon assembly shared by both headless entry points.
//!
//! [`DaemonCore`] stands up the workspace, PTY and service managers, git watcher,
//! remote command bridge, and
//! [`RemoteServer`](okena_remote_server::server::RemoteServer) without GPUI. The
//! shared state lives behind `Arc<parking_lot::Mutex<…>>` in
//! [`DaemonReactor`](crate::reactor::DaemonReactor), the `cx.observe` closures
//! become the `watch`-channel-driven observer tasks
//! ([`spawn_observers`](crate::reactor::DaemonReactor::spawn_observers)), and the
//! command bridge is driven by [`daemon_command_loop`](crate::command_loop).
//!
//! [`DaemonCore::new`] builds everything and starts the remote server (so its
//! port + pairing info are printed before [`run`](DaemonCore::run) blocks);
//! [`DaemonCore::run`] drives the reactor tasks on a
//! [`LocalSet`](tokio::task::LocalSet) until the bridge closes or the process
//! receives ctrl-c.
//!
//! ## Why a `LocalSet`
//!
//! The reactor tasks ([`spawn_observers`](crate::reactor::DaemonReactor::spawn_observers),
//! [`run_pty_loop`](crate::pty_loop::run_pty_loop), the service manager's
//! `spawn_main` restarts, and the service arms of
//! [`daemon_command_loop`](crate::command_loop::daemon_command_loop)) use
//! `tokio::task::spawn_local`, which requires a running `LocalSet`. They are
//! therefore spawned from inside [`LocalSet::block_on`](tokio::task::LocalSet::block_on)
//! on the multi-thread runtime; the blocking subprocess offloads still reach the
//! multi-thread pool via the held [`Handle`](tokio::runtime::Handle).
//!
//! ## Lifecycle
//!
//! [`run`](DaemonCore::run) blocks until ctrl-c, a bridge failure, or a graceful
//! shutdown request. A UI-owned daemon shuts down when its final owning desktop
//! client hands off ownership.
//!
//! ## Testing
//!
//! This type is integration-verified via the `okena-daemon` binary (the next
//! step), not unit tests: [`new`](DaemonCore::new) binds a real TCP port and
//! writes `remote.json` to the real config dir, which would be flaky and racy
//! with any other running instance. The wired-together pieces each have their
//! own unit tests in their respective modules.
//!
//! ## Lifecycle hooks
//!
//! The reactor is built with a real `HookRunner` / `HookMonitor` (constructed
//! from the daemon's terminal backend + registry). The action layer reaches
//! them through `WorkspaceCx::{hook_runner,hook_monitor}`, so project/worktree
//! lifecycle hooks fire in the daemon and their PTYs reach clients over the
//! normal remote terminal path. (Surfacing the `HookMonitor`'s in-flight/run
//! status into `StateResponse` for a client-side hooks panel is a follow-up.)

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::net::IpAddr;
use std::pin::Pin;
use std::sync::atomic::AtomicU64;
use std::sync::{Arc, Weak};

use async_channel::Receiver;
use okena_core::api::{ApiGitStatus, ApiProcessMemory, ApiToast};
use okena_core::git_poll::GitPollTrigger;
use okena_core::ws::ClientPresentationRequest;
use okena_hooks::{HookMonitor, HookRunner};
use okena_remote_server::auth::AuthStore;
use okena_remote_server::bridge::{self, BridgeReceiver};
use okena_remote_server::claude_remote::ClaudeRemoteHub;
use okena_remote_server::pty_broadcaster::PtyBroadcaster;
use okena_remote_server::server::RemoteServer;
use okena_remote_server::usage::UsageHub;
use okena_terminal::TerminalsRegistry;
use okena_terminal::backend::{LocalBackend, TerminalBackend, TerminalSessionTeardown};
use okena_terminal::dtach_pool::DtachPoolLease;
use okena_terminal::pty_manager::{PtyEvent, PtyManager};
use okena_terminal::session_backend::{SessionBackend, reconcile_dtach_sessions};
use okena_workspace::persistence::{self, AppSettings, LockGuard, acquire_instance_lock};
use okena_workspace::state::{Workspace, WorkspaceData};
use parking_lot::Mutex;
use tokio::sync::{mpsc, watch};

use crate::daemon_config::DaemonConfig;
use crate::reactor::DaemonReactor;

fn workspace_terminal_ids(data: &WorkspaceData) -> HashSet<String> {
    data.projects
        .iter()
        .flat_map(|project| {
            let mut ids = project
                .layout
                .as_ref()
                .map_or_else(Vec::new, okena_state::LayoutNode::collect_terminal_ids);
            ids.extend(project.service_terminals.values().cloned());
            ids.extend(project.hook_terminals.keys().cloned());
            ids
        })
        .collect()
}

/// The terminals each profile's workspace holds, keyed by profile id, for
/// dtach reconciliation. The default profile owns the pre-profile shared dtach
/// directory: during the migration window, every profile's terminals are
/// included, so a legacy socket is not classified as orphaned and each is
/// tagged with its own profile. Named profiles reconcile only their isolated
/// directories, so they list only themselves.
fn reconciliation_terminal_owners(
    data: &WorkspaceData,
) -> Option<HashMap<String, HashSet<String>>> {
    let own = workspace_terminal_ids(data);
    let Some(active_profile) = okena_core::profiles::try_current() else {
        return Some(HashMap::from([("default".to_string(), own)]));
    };
    let mut owners = HashMap::from([(active_profile.id.clone(), own)]);
    if active_profile.id != "default" {
        return Some(owners);
    }

    let index = match okena_core::profiles::ProfileIndex::load(&active_profile.config_root) {
        Ok(index) => index,
        Err(error) => {
            log::warn!("Skipping dtach reconciliation: cannot read profile index: {error:#}");
            return None;
        }
    };
    for profile in index
        .profiles
        .iter()
        .filter(|profile| profile.id != active_profile.id)
    {
        let path = active_profile
            .config_root
            .join("profiles")
            .join(&profile.id)
            .join("workspace.json");
        let content = match std::fs::read_to_string(&path) {
            Ok(content) => content,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                log::warn!(
                    "Skipping dtach reconciliation: cannot read {}: {error}",
                    path.display()
                );
                return None;
            }
        };
        let profile_workspace: WorkspaceData = match serde_json::from_str(&content) {
            Ok(workspace) => workspace,
            Err(error) => {
                log::warn!(
                    "Skipping dtach reconciliation: cannot parse {}: {error}",
                    path.display()
                );
                return None;
            }
        };
        owners.insert(
            profile.id.clone(),
            workspace_terminal_ids(&profile_workspace),
        );
    }
    Some(owners)
}

fn kill_stale_terminal_sessions(
    backend: &dyn TerminalBackend,
    sessions: &[TerminalSessionTeardown],
) {
    for session in sessions {
        backend.kill_session(session);
    }
}

/// How long the removed-worktrees notice stays up; long enough to read a list
/// of names on a client that is still starting.
const REMOVED_WORKTREES_TOAST_TTL: std::time::Duration = std::time::Duration::from_secs(30);

/// Names listed in the removed-worktrees notice; the rest are counted.
const REMOVED_WORKTREES_LISTED: usize = 5;

/// The notice for worktree projects the load dropped, or `None` when it dropped
/// none. Their terminals are gone with them, so the user must hear of it.
fn removed_worktrees_toast(names: &[String]) -> Option<ApiToast> {
    let message = match names {
        [] => return None,
        [_] => "Removed a worktree project whose checkout is missing".to_string(),
        _ => format!(
            "Removed {} worktree projects whose checkout is missing",
            names.len()
        ),
    };
    let mut detail = names
        .iter()
        .take(REMOVED_WORKTREES_LISTED)
        .map(String::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    if names.len() > REMOVED_WORKTREES_LISTED {
        detail.push_str(&format!(
            " and {} more",
            names.len() - REMOVED_WORKTREES_LISTED
        ));
    }
    Some(
        okena_state::Toast::warning(message)
            .with_detail(detail)
            .with_ttl(REMOVED_WORKTREES_TOAST_TTL)
            .to_api(),
    )
}

/// Keep polling the command loop until its provisional backend migration ends.
async fn finish_backend_migration_before_shutdown<F>(
    workspace: &Arc<Mutex<Workspace>>,
    workspace_tick: &mut watch::Receiver<u64>,
    mut command_loop: Pin<&mut F>,
) where
    F: Future<Output = ()>,
{
    while workspace
        .lock()
        .terminal_backend_migration_epoch()
        .is_some()
    {
        tokio::select! {
            _ = command_loop.as_mut() => return,
            changed = workspace_tick.changed() => {
                if changed.is_err() {
                    return;
                }
            }
        }
    }
}

/// Inputs needed to construct a daemon.
pub struct DaemonParams {
    /// The persisted workspace state to drive (projects, layouts, windows).
    pub workspace_data: WorkspaceData,
    /// Persistent sessions whose stale worktree rows were discarded on load.
    pub stale_terminal_ids: Vec<TerminalSessionTeardown>,
    /// Names of the worktree projects discarded on load because their checkout
    /// is gone; the first desktop client to connect is told about them.
    pub removed_worktrees: Vec<String>,
    /// The app settings (font / theme / shell / session backend), loaded once at
    /// startup and shared with [`DaemonConfig`] as the settings write path.
    pub settings: AppSettings,
    /// The session backend (tmux / dtach / screen / none) the PTY manager uses
    /// to spawn terminals.
    pub session_backend: SessionBackend,
    /// TCP addresses the remote server binds to. The UI-owned daemon always
    /// includes loopback for same-host clients; remote mode may add a LAN bind.
    pub listen_addrs: Vec<IpAddr>,
    /// Whether TLS is enabled. Non-loopback listeners require it; loopback also
    /// accepts plain HTTP for local clients.
    pub tls_enabled: bool,
    /// Whether desktop clients own this daemon's process lifetime.
    pub ui_owned: bool,
}

/// The assembled, GPUI-free daemon: owns the tokio runtime, the shared reactor
/// state, the running remote server, and the channels the reactor tasks use.
///
/// Built by [`new`](DaemonCore::new); driven by [`run`](DaemonCore::run). See the
/// module docs for the lifecycle and the `LocalSet` requirement.
pub struct DaemonCore {
    /// The multi-thread tokio runtime the reactor tasks run on (via a
    /// `LocalSet` in [`run`](DaemonCore::run)).
    runtime: tokio::runtime::Runtime,
    /// Shared, GPUI-free daemon state (workspace + service manager + ticks).
    reactor: Arc<DaemonReactor>,
    /// The running remote server. Kept alive for the daemon's lifetime; dropping
    /// it stops the server and removes `remote.json`.
    remote_server: RemoteServer,
    /// Receiving end of the command bridge — the remote server sends commands,
    /// the command loop consumes them.
    bridge_rx: BridgeReceiver,
    self_bridge: bridge::BridgeSender,
    /// Terminal backend over the PTY manager, threaded into the command loop's
    /// `execute_action` / `ensure_terminal`.
    backend: Arc<dyn TerminalBackend>,
    /// Shared terminal registry: PTY `Data` events route into it, the command
    /// loop reads sizes / snapshots from it.
    terminals: TerminalsRegistry,
    /// The PTY manager, for `cleanup_exited` / `kill` in the PTY loop.
    pty_manager: Arc<PtyManager>,
    /// PTY event receiver, drained by [`run_pty_loop`](crate::pty_loop::run_pty_loop).
    pty_events: Receiver<PtyEvent>,
    /// Server-readable view of the reactor's `state_version` (shared channel —
    /// see [`new`](DaemonCore::new)).
    state_version: Arc<watch::Sender<u64>>,
    /// Git-status channel the poll loop publishes into and the server broadcasts.
    git_status_tx: Arc<watch::Sender<HashMap<String, ApiGitStatus>>>,
    /// Memory figures the memory poll publishes and the server attaches to
    /// each `SystemStatsChanged`.
    process_memory_tx: Arc<watch::Sender<Option<ApiProcessMemory>>>,
    /// Toast broadcast: a periodic drain task (see [`run`](DaemonCore::run))
    /// pushes the `HookMonitor`'s pending toasts here as [`ApiToast`]s and the
    /// server fans them out to clients. The daemon has no surface of its own, so
    /// this is how hook-failure notifications reach the GUI.
    toast_tx: Arc<tokio::sync::broadcast::Sender<ApiToast>>,
    /// Client terminal subscriptions (connection id -> subscribed terminal ids),
    /// shared with the remote server. The git poll reads it to fan out the
    /// expensive `gh` PR/CI lookups only for projects a client is viewing.
    remote_subscribed_terminals:
        Arc<std::sync::RwLock<HashMap<u64, std::collections::HashSet<String>>>>,
    /// Projects each client currently renders (connection id -> project ids),
    /// shared with the remote server. This — not the daemon's own copy of the
    /// hidden set — is what tells the `gh` fan-out which badges are on screen.
    remote_visible_projects:
        Arc<std::sync::RwLock<HashMap<u64, std::collections::HashSet<String>>>>,
    /// Git poll wake-up sender shared by command handling and the remote server.
    git_poll_trigger_tx: mpsc::UnboundedSender<GitPollTrigger>,
    /// Git poll wake-up receiver consumed by [`run`](DaemonCore::run).
    git_poll_trigger_rx: mpsc::UnboundedReceiver<GitPollTrigger>,
    /// Shared settings cell (the [`DaemonConfig`] write path; also read by the
    /// command loop's `execute_action` for hooks / worktree / default shell).
    settings: Arc<Mutex<AppSettings>>,
    /// GPUI-free settings/theme handler for the app-scoped remote actions.
    daemon_config: DaemonConfig,
    /// Recomputes the PTY env (Claude account + Claude remote) on settings changes.
    claude_pane_env: Arc<crate::claude_remote::PaneEnv>,
    /// Open Claude dialogs for `GetState`. Weak: the hub holds a bridge sender,
    /// and the command loop must still end once the server drops its senders.
    claude_hub: Weak<ClaudeRemoteHub>,
    /// Agent usage state shared with the remote server; the usage poller
    /// (spawned in [`run`](DaemonCore::run)) publishes into it.
    usage_hub: UsageHub,
    /// Refresh requests from `POST /v1/usage/refresh`, drained by the poller.
    usage_refresh_rx: mpsc::UnboundedReceiver<okena_remote_server::usage::UsageRefresh>,
    /// This daemon's lease on the dtach session pool it shares with every other
    /// daemon of the user (`okena_terminal::dtach_pool`). While held, no other
    /// daemon's start-up reconciliation kills our sessions. `None` when it could
    /// not be taken; this daemon then skipped its own reconciliation too.
    _dtach_pool_lease: Option<DtachPoolLease>,
    /// Single-writer instance lock (§5). The daemon is the sole owner of the
    /// profile's `workspace.json` + lock; held for the daemon's lifetime so a
    /// second instance (or a classic in-process GUI) cannot clobber the profile.
    /// Released on drop at the end of [`run`](DaemonCore::run).
    /// Declared after `_dtach_pool_lease`, so the lease goes first.
    _instance_lock: LockGuard,
    /// Graceful-shutdown trigger fired by `POST /v1/shutdown` (via the remote
    /// server's `AppState`). [`run`](DaemonCore::run) awaits it and returns,
    /// which drops the server (socket unlink + remote.json removal) and releases
    /// the instance lock on drop — a clean teardown, no SIGKILL.
    shutdown_requested: Arc<tokio::sync::Notify>,
}

impl DaemonCore {
    /// Build the daemon and start its remote server.
    ///
    /// Stands up the PTY manager + broadcaster, the terminal registry + backend,
    /// the workspace + reactor, the settings + config, and the server wiring
    /// channels, then starts the [`RemoteServer`] and prints its pairing info.
    /// The reactor tasks are NOT started here — that is [`run`](DaemonCore::run)'s
    /// job (they need a `LocalSet`).
    pub fn new(params: DaemonParams) -> anyhow::Result<Self> {
        let mut params = params;
        // ── 0. Acquire the single-writer instance lock FIRST ─────────────────
        // §5: exactly one process owns the profile's persistence + lock. The
        // daemon is that process; the `--daemon-client` GUI deliberately skips
        // the lock. Acquire before binding a port / writing `remote.json` so a
        // collision fails fast with no side effects. Held for the daemon's
        // lifetime (dropped at the end of `run`).
        let instance_lock = acquire_instance_lock()?;

        // The caller loads before it can acquire this lock. Re-read now so an
        // outgoing owner cannot save newer authoritative state between that
        // initial snapshot and our reconciliation pass.
        let workspace_revalidated = match persistence::load_workspace_with_cleanup_for_shell(
            params.session_backend,
            &params.settings.default_shell,
        ) {
            Ok(latest) => {
                params.workspace_data = latest.data;
                params.stale_terminal_ids = latest.stale_terminal_ids;
                params.removed_worktrees = latest.removed_worktrees;
                true
            }
            Err(error) => {
                // The caller snapshot predates this lock and is therefore not
                // safe authority for destructive reconciliation.
                log::warn!(
                    "Could not revalidate workspace after acquiring the instance lock; skipping dtach reconciliation and using the caller snapshot: {error:#}"
                );
                false
            }
        };

        // Reconcile only after acquiring the profile's single-writer lock and
        // successfully reloading authoritative state, before starting a PTY
        // manager. This closes the crash window where workspace state no longer
        // owns a terminal but its persistent dtach process tree survived.
        //
        // The dtach pool is shared with every other daemon of this user, so take
        // our lease on it first: from here on no other daemon's reconciliation
        // treats our sessions as orphans, and ours stands down while another
        // daemon holds one.
        let dtach_pool_lease = match DtachPoolLease::acquire() {
            Ok(lease) => Some(lease),
            Err(error) => {
                log::warn!(
                    "Could not take a dtach pool lease; skipping dtach reconciliation: {error}"
                );
                None
            }
        };
        if workspace_revalidated
            && let Some(lease) = dtach_pool_lease.as_ref()
            && let Some(terminal_owners) = reconciliation_terminal_owners(&params.workspace_data)
        {
            reconcile_dtach_sessions(lease, &terminal_owners);
        }

        // ── 1. Multi-thread tokio runtime backing the reactor ────────────────
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .enable_all()
            .thread_name("okena-daemon")
            .build()?;
        let handle = runtime.handle().clone();

        // ── 2. PTY manager + broadcaster + registry + backend ────────────────
        let (pty_manager, pty_events) = PtyManager::new(params.session_backend);
        let pty_manager = Arc::new(pty_manager);
        // Per-profile Claude account isolation: push CLAUDE_CONFIG_DIR (or its
        // active removal for the default ~/.claude) into the PTYs the daemon
        // spawns, so `claude` invocations inside daemon-served terminals read the
        // right account — the same override the GUI's `sync_claude_pty_env`
        // applies, computed by the gpui-free `okena_workspace::claude_env` from
        // the daemon's own settings (the GUI's `ExtensionSettingsStore` is gpui).
        // With the AI proxy enabled, new shells also get its ANTHROPIC_BASE_URL;
        // Claude remote's preload env rides along when that setting is on.
        let claude_pane_env = Arc::new(crate::claude_remote::PaneEnv::resolve());
        pty_manager.set_launch_environment(claude_pane_env.launch_environment(&params.settings));
        pty_manager.set_pane_memory_limits(params.settings.pane_memory.clone());
        let broadcaster = Arc::new(PtyBroadcaster::new());
        pty_manager.set_output_sink(broadcaster.clone());
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
        let backend: Arc<dyn TerminalBackend> = Arc::new(LocalBackend::new(pty_manager.clone()));
        kill_stale_terminal_sessions(backend.as_ref(), &params.stale_terminal_ids);
        let startup_toasts: Vec<ApiToast> = removed_worktrees_toast(&params.removed_worktrees)
            .into_iter()
            .collect();

        // ── 3. Workspace + reactor ───────────────────────────────────────────
        let mut workspace = Workspace::new(params.workspace_data);
        // The active space is persisted in settings; the workspace holds the
        // copy the action layer stamps new rows with and filters by, so seed it
        // here, before anything can create a project in the wrong space.
        workspace.set_active_space(params.settings.active_space.clone());
        // Test environments okena started went with the old daemon's
        // processes: mark them stopped rather than trust the saved state.
        crate::test_env::settle_after_restart(&mut workspace);
        // Worktree ports are part of what a pane starts with, so they are
        // published before anything spawns one. The workspace observer keeps
        // them in step from here on.
        for project in &workspace.data().projects {
            if !project.worktree_ports.is_empty() {
                okena_workspace::worktree_setup::publish_checkout_env(project);
            }
        }
        // Lifecycle hooks: construct the same services the GUI sets as globals
        // (`HookRunner::new(backend, terminals)` in app/mod.rs, `HookMonitor::new()`
        // in main.rs). The action layer already reaches them through
        // `WorkspaceCx::{hook_runner,hook_monitor}` (the daemon's
        // `DaemonWorkspaceCx` returns these), and hook PTYs register in the same
        // `terminals` registry + broadcast over the same `PtyBroadcaster`, so
        // hook terminals reach clients via the normal remote terminal path. Both
        // ctors are gpui-free (okena-hooks built without the gpui feature here).
        let hook_runner = HookRunner::new(backend.clone(), terminals.clone());
        let hook_monitor = HookMonitor::new();
        let reactor = Arc::new(DaemonReactor::new(
            workspace,
            backend.clone(),
            terminals.clone(),
            Some(hook_runner),
            Some(hook_monitor),
            handle.clone(),
        ));

        // Agent usage hub, seeded from the settings so clients connecting
        // before the poller's first pass already see which providers are on.
        let (usage_hub, usage_refresh_rx) =
            UsageHub::new(crate::usage_poll::initial_usage(&params.settings));

        // ── 4. Settings + config ─────────────────────────────────────────────
        // The GitHub poller reads Settings' enterprise hosts process-wide;
        // `DaemonConfig` keeps them current from here on.
        okena_git::repository::set_enterprise_hosts(&params.settings.github_enterprise_hosts);
        okena_git::repository::set_gh_path(params.settings.gh_path.as_deref());
        let settings = Arc::new(Mutex::new(params.settings));
        let mut daemon_config = DaemonConfig::new(settings.clone());
        // Seed the process palette from the active theme so daemon terminals
        // answer OSC color queries (no views push per-terminal palettes here;
        // client mirrors deliberately don't answer). Kept in sync afterwards by
        // `DaemonConfig::apply_active_theme` on theme changes.
        {
            use okena_app_core::remote_config::ConfigBackend as _;
            let (mode, custom_id) = {
                let s = settings.lock();
                (s.theme_mode, s.custom_theme_id.clone())
            };
            let colors = daemon_config.active_theme_colors(mode, custom_id.as_deref());
            okena_terminal::terminal::set_process_palette(colors);
        }

        // Scrollback depth, same shape as the palette above: one user setting
        // that has to reach terminals built anywhere in the process (hook
        // runner, service manager, PTY loop), most of which have no route to
        // `AppSettings`. Terminals created before this point would silently get
        // alacritty's 10 000-line default, so set it before any PTY spawns.
        okena_terminal::terminal::set_process_scrollback_lines(settings.lock().scrollback_lines);

        // The proxy outlives daemons; this starts it only if none is running.
        crate::ai_proxy::start_if_enabled(&settings, &backend, &claude_pane_env, &handle);

        // Retire hook terminals that piled up before eviction existed (or under
        // an older build). Their PTYs did not survive the restart, so this only
        // drops persisted records — no terminal is registered yet at this point.
        {
            let no_hook_runner = None;
            let no_hook_monitor = None;
            let mut cx = crate::workspace_cx::DaemonWorkspaceCx::new(
                &reactor.workspace_tick,
                &no_hook_runner,
                &no_hook_monitor,
            );
            let mut ws = reactor.workspace.lock();
            let project_ids: Vec<String> = ws
                .projects()
                .iter()
                .map(|project| project.id.clone())
                .collect();
            for project_id in project_ids {
                for terminal_id in ws.finished_hook_terminals_to_evict(
                    &project_id,
                    okena_app_core::workspace::actions::execute::MAX_FINISHED_HOOK_TERMINALS,
                ) {
                    ws.remove_hook_terminal(&terminal_id, &mut cx);
                }
            }
        }

        // ── 5. Server wiring channels ────────────────────────────────────────
        // Shared-watch trick: `tokio::sync::watch::Sender` is `Clone` and clones
        // share one underlying channel. The server + command loop READ this
        // `state_version`; the reactor's observers / PTY loop / git poll BUMP
        // `reactor.state_version` (the same channel), so reads observe the bumps.
        let state_version = Arc::new(reactor.state_version.clone());
        let git_status_tx = Arc::new(watch::Sender::new(HashMap::new()));
        let process_memory_tx = Arc::new(watch::Sender::new(None));
        // Toast broadcast: the periodic drain task in `run()` is the sole
        // producer; each connected client subscribes a receiver. Capacity bounds
        // the per-client backlog — a lagging client drops non-critical toasts.
        let toast_tx = Arc::new(tokio::sync::broadcast::channel::<ApiToast>(64).0);
        let presentation_tx =
            Arc::new(tokio::sync::broadcast::channel::<ClientPresentationRequest>(64).0);
        let auth_store = Arc::new(AuthStore::new());
        let remote_subscribed_terminals = Arc::new(std::sync::RwLock::new(HashMap::new()));
        let remote_visible_projects = Arc::new(std::sync::RwLock::new(HashMap::new()));
        let next_connection_id = Arc::new(AtomicU64::new(0));
        // Live-WS-connection count + graceful-shutdown trigger for `/v1/shutdown`.
        let active_connections = Arc::new(AtomicU64::new(0));
        let shutdown_requested = Arc::new(tokio::sync::Notify::new());
        let (bridge_tx, bridge_rx) = bridge::bridge_channel();
        // The daemon's own way into its command loop, for extension actions
        // that start agent sessions.
        let self_bridge = bridge_tx.clone();
        let (git_poll_trigger_tx, git_poll_trigger_rx) = mpsc::unbounded_channel();

        // ── 6. Start the remote server ───────────────────────────────────────
        // It owns its OWN internal tokio runtime and talks to us only via the
        // channels above; that is fine — the daemon's runtime drives the reactor.
        let claude_hub = ClaudeRemoteHub::new(bridge_tx.clone(), state_version.clone());
        let command_loop_claude_hub = Arc::downgrade(&claude_hub);
        let remote_server = RemoteServer::start(
            bridge_tx,
            claude_hub,
            auth_store.clone(),
            broadcaster.clone(),
            state_version.clone(),
            params.listen_addrs,
            git_status_tx.clone(),
            process_memory_tx.clone(),
            toast_tx.clone(),
            presentation_tx,
            remote_subscribed_terminals.clone(),
            remote_visible_projects.clone(),
            Some(git_poll_trigger_tx.clone()),
            next_connection_id,
            active_connections,
            shutdown_requested.clone(),
            params.ui_owned,
            params.tls_enabled,
            env!("CARGO_PKG_VERSION"),
            usage_hub.clone(),
            startup_toasts,
        )?;

        // ── 7. Print pairing info to stdout ──────────────────────────────────
        let port = remote_server.port();
        let code = auth_store.get_or_create_code();
        log::info!("Remote server started on port {port}");
        println!("Remote server listening on port {port}");
        println!("Pairing code: {code} (expires in 60s)");
        if let Some(fp) = remote_server.cert_fingerprint() {
            // Print the raw fingerprint string rather than pulling in
            // okena-transport's formatter, keeping daemon-core's dep set lean.
            println!("TLS cert fingerprint (SHA-256): {fp}");
        }
        println!("Run `okena pair` for a fresh code.");

        // ── 8. Store exactly what `run()` needs ──────────────────────────────
        // `broadcaster` and `auth_store` are now owned by the server; no
        // duplicates are kept here.
        Ok(Self {
            runtime,
            reactor,
            remote_server,
            bridge_rx,
            self_bridge,
            backend,
            terminals,
            pty_manager,
            pty_events,
            state_version,
            git_status_tx,
            process_memory_tx,
            toast_tx,
            remote_subscribed_terminals,
            remote_visible_projects,
            git_poll_trigger_tx,
            git_poll_trigger_rx,
            settings,
            daemon_config,
            claude_pane_env,
            claude_hub: command_loop_claude_hub,
            usage_hub,
            usage_refresh_rx,
            _dtach_pool_lease: dtach_pool_lease,
            _instance_lock: instance_lock,
            shutdown_requested,
        })
    }

    /// Drive the reactor on a [`LocalSet`](tokio::task::LocalSet) until shutdown.
    ///
    /// Spawns the observer tasks, the PTY loop, and the git poll, then runs the
    /// command loop as the "main" task — racing it against ctrl-c so the daemon
    /// can shut down cleanly in dev. Blocks until the bridge closes (the remote
    /// server is gone) or ctrl-c arrives, then drops the server (stopping it and
    /// removing `remote.json`). See the module docs for why this blocks.
    pub fn run(self) -> anyhow::Result<()> {
        let DaemonCore {
            runtime,
            reactor,
            mut remote_server,
            bridge_rx,
            self_bridge,
            backend,
            terminals,
            pty_manager,
            pty_events,
            state_version,
            git_status_tx,
            process_memory_tx,
            toast_tx,
            remote_subscribed_terminals,
            remote_visible_projects,
            git_poll_trigger_tx,
            git_poll_trigger_rx,
            settings,
            daemon_config,
            claude_pane_env,
            claude_hub,
            usage_hub,
            usage_refresh_rx,
            // Bound (not `..`) so the lock is held until the end of `run`, then
            // released on drop after the server is stopped.
            _instance_lock,
            // Bound after `_instance_lock`, so it drops first: a successor that
            // takes the freed instance lock never sees our lease and skips its
            // reconciliation for nothing.
            _dtach_pool_lease,
            shutdown_requested,
        } = self;
        let handle = runtime.handle().clone();
        let local = tokio::task::LocalSet::new();
        let shutdown_workspace = reactor.workspace.clone();
        let shutdown_backend = backend.clone();
        let shutdown_terminals = terminals.clone();
        let shutdown_pty_manager = pty_manager.clone();
        let shutdown_autosaves = reactor.autosave_tracker.clone();
        // What each agent terminal is doing: fed by the PTY loop (bells,
        // notifications) and the command loop (native hook events), resolved by
        // its own poll, read by `GetState`.
        let agent_activity = Arc::new(crate::agent_activity::AgentActivityTracker::default());
        // What each agent session has used: read from the agent CLIs' own
        // records by its poll, told where Claude's are by the command loop.
        let agent_usage = Arc::new(crate::agent_usage::AgentUsageTracker::default());
        // Extensions installed from git. Starting one loads and compiles its
        // component, so the host does it on each extension's own thread.
        let extension_host = crate::extensions::start_host(
            reactor.workspace.clone(),
            &settings,
            state_version.clone(),
        );
        local.block_on(&runtime, async move {
            // Observers MUST be spawned inside the LocalSet (they `spawn_local`).
            reactor.spawn_observers();
            tokio::task::spawn_local(crate::pty_loop::run_pty_loop(
                pty_events,
                terminals.clone(),
                pty_manager.clone(),
                reactor.service_manager.clone(),
                handle.clone(),
                reactor.service_tick.clone(),
                // Daemon-owned workspace + hooks: the PTY loop runs the full
                // terminal-exit lifecycle (hook-terminal exits, terminal.on_close,
                // OSC hook-exit, soft-close reap) directly against this state.
                crate::pty_loop::PtyLoopReactor {
                    workspace: reactor.workspace.clone(),
                    backend: backend.clone(),
                    hook_runner: reactor.hook_runner.clone(),
                    hook_monitor: reactor.hook_monitor.clone(),
                    workspace_tick: reactor.workspace_tick.clone(),
                    settings: settings.clone(),
                    agent_activity: agent_activity.clone(),
                },
                reactor.state_version.clone(),
            ));
            tokio::task::spawn_local(crate::agent_activity::run_agent_activity_poll(
                agent_activity.clone(),
                reactor.workspace.clone(),
                terminals.clone(),
                backend.clone(),
                reactor.workspace_tick.clone(),
                reactor.hook_runner.clone(),
                reactor.hook_monitor.clone(),
                reactor.state_version.clone(),
            ));
            let (git_index_change_tx, git_index_change_rx) = mpsc::unbounded_channel();
            let pr_checks = crate::git_poll::PrChecksCache::default();
            tokio::task::spawn_local(crate::git_poll::run_git_poll(
                reactor.workspace.clone(),
                git_status_tx.clone(),
                reactor.workspace_tick.clone(),
                remote_subscribed_terminals.clone(),
                remote_visible_projects.clone(),
                git_poll_trigger_rx,
                crate::git_poll::GitChangeSignals {
                    terminals: terminals.clone(),
                    index_change_rx: git_index_change_rx,
                    pr_checks: pr_checks.clone(),
                },
            ));
            let ai_proxy_poll = claude_pane_env.ai_proxy().clone();
            tokio::task::spawn_local(crate::ai_proxy::run_accounts_poll(
                ai_proxy_poll.clone(),
                settings.clone(),
                usage_hub.clone(),
            ));
            tokio::task::spawn_local(crate::agent_usage::run_agent_usage_poll(
                agent_usage.clone(),
                reactor.workspace.clone(),
                settings.clone(),
                reactor.workspace_tick.clone(),
                reactor.hook_runner.clone(),
                reactor.hook_monitor.clone(),
            ));
            tokio::task::spawn_local(crate::memory_poll::run_memory_poll(
                reactor.workspace.clone(),
                pty_manager.clone(),
                process_memory_tx,
            ));
            tokio::task::spawn_local(crate::git_poll::run_git_head_poll(
                reactor.workspace.clone(),
                remote_subscribed_terminals,
                remote_visible_projects,
                git_poll_trigger_tx.clone(),
                git_index_change_tx,
            ));
            tokio::task::spawn_local(crate::claude_remote::run_preload_refresh(
                claude_pane_env.clone(),
                settings.clone(),
            ));
            // Claude Code / Codex usage for the remote API (`/v1/usage`) and
            // the `usage_changed` WS push. Reads the extension toggles from
            // the daemon's settings.
            tokio::task::spawn_local(crate::usage_poll::run_usage_poll(
                settings.clone(),
                usage_hub,
                usage_refresh_rx,
            ));
            // Forward the daemon's HookMonitor toasts to clients. The daemon has
            // no surface; this drains its pending toasts and broadcasts them over
            // the same channel the remote server fans out (`WsOutbound::Toast`).
            // `(*toast_tx).clone()` clones the inner `broadcast::Sender` (cheap,
            // shares the channel) so the task can outlive this `Arc` handle.
            tokio::task::spawn_local(crate::toast_poll::run_toast_poll(
                reactor.hook_monitor.clone(),
                (*toast_tx).clone(),
                reactor.state_version.clone(),
            ));

            if let Some(host) = &extension_host {
                tokio::task::spawn_local(crate::extensions::run_update_checks(
                    host.clone(),
                    handle.clone(),
                ));
            }

            // Materialize PTYs for every restored project's uninitialized
            // terminal slots BEFORE the command loop starts serving clients.
            // Persisted layouts carry `terminal_id: None` slots that nobody
            // else spawns in daemon-client mode (the GUI client can't self-spawn
            // over a remote backend), so they would render blank forever. This
            // assigns ids + creates PTYs for all loaded projects; the assigned
            // ids bump `data_version` (the existing autosave observer persists
            // them — no second writer) and `workspace_tick` (whose observer,
            // spawned above, bumps `state_version`). Runs on the LocalSet thread
            // because PTY/hook spawning may reach the reactor.
            crate::command_loop::materialize_uninitialized_terminals(
                &*backend,
                &reactor.workspace,
                &reactor.workspace_tick,
                &reactor.hook_runner,
                &reactor.hook_monitor,
                &terminals,
                &settings,
            );

            // Shared soft-close deadline map: the command loop arms a deadline
            // when it ejects a busy terminal; the finalizer loop kills the PTY
            // once it elapses. Spawn the finalizer BEFORE `backend`/`settings`
            // are consumed by the command loop, cloning what both tasks need.
            let soft_close_deadlines: crate::soft_close::SoftCloseDeadlines =
                Arc::new(Mutex::new(HashMap::new()));
            tokio::task::spawn_local(crate::soft_close::run_soft_close_poll(
                reactor.workspace.clone(),
                backend.clone(),
                terminals.clone(),
                reactor.workspace_tick.clone(),
                reactor.hook_runner.clone(),
                reactor.hook_monitor.clone(),
                soft_close_deadlines.clone(),
            ));
            // Missing-PTY reconciliation deliberately has no hook-duration
            // timeout: it only aborts a pending worktree close after the PTY
            // manager itself no longer owns that hook terminal.
            tokio::task::spawn_local(crate::worktree_close_watchdog::run_worktree_close_watchdog(
                reactor.workspace.clone(),
                pty_manager.clone(),
                reactor.workspace_tick.clone(),
                reactor.hook_runner.clone(),
                reactor.hook_monitor.clone(),
            ));
            // Drop worktree rows whose checkout was deleted outside Okena. Used
            // to run in the GUI, which no longer owns any of these projects.
            tokio::task::spawn_local(crate::worktree_stale_sweep::run_worktree_stale_sweep(
                reactor.workspace.clone(),
                backend.clone(),
                terminals.clone(),
                reactor.workspace_tick.clone(),
                reactor.hook_runner.clone(),
                reactor.hook_monitor.clone(),
            ));
            // Schedules, GitHub-run triggers, the Linear label intake, PR
            // auto-approve: started through the daemon's own bridge.
            tokio::task::spawn_local(crate::automations::run_automations(
                reactor.workspace.clone(),
                settings.clone(),
                self_bridge.clone(),
                agent_activity.clone(),
                reactor.hook_monitor.clone(),
                reactor.workspace_tick.clone(),
                reactor.hook_runner.clone(),
            ));
            // Moving agent sessions between machines, run through the same bridge.
            crate::handover::init(reactor.workspace.clone(), self_bridge.clone());
            // Machines joined over SSH: joins, and the tunnels to them.
            crate::machines::init(
                reactor.workspace.clone(),
                settings.clone(),
                self_bridge.clone(),
            );
            // Track worktrees created outside Okena (a terminal, Claude Code).
            tokio::task::spawn_local(crate::worktree_discovery::run_worktree_discovery(
                reactor.workspace.clone(),
                reactor.workspace_tick.clone(),
                reactor.hook_runner.clone(),
                reactor.hook_monitor.clone(),
                settings.clone(),
            ));

            // The command loop is the "main" task; it runs until the bridge
            // closes. Race it against ctrl-c so the daemon can shut down cleanly.
            let cmd = crate::command_loop::daemon_command_loop(
                bridge_rx,
                backend,
                reactor.workspace.clone(),
                reactor.workspace_tick.clone(),
                reactor.hook_runner.clone(),
                reactor.hook_monitor.clone(),
                terminals.clone(),
                state_version,
                git_status_tx.clone(),
                reactor.service_manager.clone(),
                reactor.service_tick.clone(),
                handle.clone(),
                settings,
                daemon_config,
                soft_close_deadlines,
                git_poll_trigger_tx,
                agent_activity,
                agent_usage.clone(),
                extension_host,
                Some(self_bridge),
                claude_pane_env,
                claude_hub,
                ai_proxy_poll,
                crate::command_loop::inspect_docker_compose_containers,
                pr_checks,
            );
            tokio::pin!(cmd);
            let interrupted = tokio::select! {
                _ = &mut cmd => {
                    log::info!("daemon command loop ended (remote server gone)");
                    false
                },
                r = tokio::signal::ctrl_c() => {
                    if let Err(e) = r {
                        log::warn!("ctrl-c handler error: {e}");
                    }
                    log::info!("daemon received ctrl-c, shutting down");
                    true
                }
                // A client-aware `POST /v1/shutdown` accepted: return so the
                // teardown below runs cleanly (no successor to hand off to).
                _ = shutdown_requested.notified() => {
                    log::info!("daemon received shutdown request, shutting down");
                    true
                }
            };
            if interrupted {
                let mut migration_tick = reactor.workspace_tick.subscribe();
                finish_backend_migration_before_shutdown(
                    &reactor.workspace,
                    &mut migration_tick,
                    cmd.as_mut(),
                )
                .await;
            }
        });
        // Cancel every LocalSet task first, then stop accepting new requests.
        // The reactor Arc remains available for the final authoritative save.
        drop(local);
        // Flush BEFORE stopping the server so `remote.json` stays present for the
        // whole teardown. Otherwise `RemoteServer::stop` removes the discovery
        // file up front, leaving a window where the daemon is alive and still
        // holding the instance lock but undiscoverable — a GUI reopening in that
        // window can't attach, spawns a fresh daemon that collides on the lock,
        // and surfaces "Another Okena instance is already running". The command
        // loop is already gone (drop(local)), so no client can mutate state
        // during the flush; the stop below removes the discovery file last,
        // right before the instance lock drops as `run()` returns.
        flush_shutdown_state(
            &shutdown_workspace,
            &*shutdown_backend,
            &shutdown_terminals,
            || shutdown_autosaves.flush(),
            || {
                // Shutdown only needs the queue to drain; per-terminal session
                // verification is the destructive paths' concern.
                if shutdown_pty_manager
                    .flush_teardown_with_timeout(std::time::Duration::from_secs(5), &[])
                    .is_err()
                {
                    log::warn!("terminal teardown still owns a process at daemon shutdown");
                }
            },
            persistence::save_workspace,
            || remote_server.stop(),
        )
    }
}

fn flush_shutdown_state(
    workspace: &Arc<Mutex<Workspace>>,
    backend: &dyn TerminalBackend,
    terminals: &TerminalsRegistry,
    flush_autosaves: impl FnOnce(),
    flush_teardown: impl FnOnce(),
    save: impl FnOnce(&WorkspaceData) -> anyhow::Result<()>,
    stop_server: impl FnOnce(),
) -> anyhow::Result<()> {
    flush_autosaves();
    let (data, terminal_ids) = {
        let mut ws = workspace.lock();
        let terminal_ids: HashSet<String> = ws
            .drain_pending_closes()
            .into_iter()
            .chain(ws.drain_pending_terminal_kills())
            .chain(
                ws.projects()
                    .iter()
                    .flat_map(|project| project.hook_terminals.keys().cloned()),
            )
            .collect();
        (ws.data().clone(), terminal_ids)
    };

    for terminal_id in terminal_ids {
        backend.kill(&terminal_id);
        terminals.lock().remove(&terminal_id);
    }
    flush_teardown();

    // The server stops even when the save failed: `_instance_lock` is bound
    // after `remote_server` and so drops first, and a GUI that takes the freed
    // lock while `remote.json` still names this daemon attaches to a corpse.
    let saved = save(&data);
    stop_server();
    saved
}

#[cfg(test)]
mod shutdown_tests {
    use super::*;
    use okena_terminal::shell_config::ShellType;
    use okena_terminal::terminal::TerminalTransport;
    use std::sync::atomic::{AtomicBool, Ordering};

    struct StubTransport;

    impl TerminalTransport for StubTransport {
        fn send_input(&self, _terminal_id: &str, _data: &[u8]) {}
        fn resize(&self, _terminal_id: &str, _cols: u16, _rows: u16) {}
        fn uses_mouse_backend(&self) -> bool {
            false
        }
    }

    struct RecordingBackend {
        killed: Arc<Mutex<Vec<String>>>,
        routed: Arc<Mutex<Vec<TerminalSessionTeardown>>>,
    }

    impl TerminalBackend for RecordingBackend {
        fn transport(&self) -> Arc<dyn TerminalTransport> {
            Arc::new(StubTransport)
        }

        fn create_terminal(
            &self,
            _cwd: &str,
            _shell: Option<&ShellType>,
        ) -> anyhow::Result<String> {
            anyhow::bail!("not used")
        }

        fn reconnect_terminal(
            &self,
            _terminal_id: &str,
            _cwd: &str,
            _shell: Option<&ShellType>,
        ) -> anyhow::Result<String> {
            anyhow::bail!("not used")
        }

        fn kill(&self, terminal_id: &str) {
            self.killed.lock().push(terminal_id.to_string());
        }

        fn kill_session(&self, teardown: &TerminalSessionTeardown) {
            self.killed.lock().push(teardown.terminal_id.clone());
            self.routed.lock().push(teardown.clone());
        }

        fn supports_buffer_capture(&self) -> bool {
            false
        }

        fn capture_buffer(&self, _terminal_id: &str) -> Option<std::path::PathBuf> {
            None
        }

        fn is_remote(&self) -> bool {
            false
        }

        fn get_shell_pid(&self, _terminal_id: &str) -> Option<u32> {
            None
        }

        fn get_service_pids(&self, _terminal_id: &str) -> Vec<u32> {
            Vec::new()
        }
    }

    #[test]
    fn startup_retains_every_workspace_owned_terminal_kind() {
        let mut data = WorkspaceData::empty();
        let mut project = okena_state::ProjectData {
            worktree_ports: Vec::new(),
            worktree_setup: Default::default(),
            space_id: okena_core::spaces::default_space_id(),
            id: "p1".to_string(),
            name: "Project".to_string(),
            path: "/tmp".to_string(),
            layout: Some(okena_state::LayoutNode::Terminal {
                terminal_id: Some("layout".to_string()),
                start_page: None,
                pending_agent_resume: None,
                minimized: false,
                detached: false,
                shell_type: Default::default(),
                zoom_level: 1.0,
                agent: false,
            }),
            terminal_names: HashMap::new(),
            status: None,
            hidden_terminals: HashMap::new(),
            worktree_info: None,
            worktree_ids: Vec::new(),
            task_ref: None,
            also_tasks: Vec::new(),
            repo_ids: Vec::new(),
            started_by: None,
            spec_change: None,
            knowledge_root: None,
            project_scan: None,
            task_draft: None,
            custom_session: None,
            agent_purpose: None,
            context_projects: Vec::new(),
            closed_at: None,
            agent_usage: None,
            agent: None,
            folder_color: Default::default(),
            hooks: Default::default(),
            connection_id: None,
            service_terminals: HashMap::from([("web".to_string(), "service".to_string())]),
            agent_sessions: HashMap::new(),
            default_shell: None,
            hook_terminals: HashMap::from([(
                "hook".to_string(),
                okena_state::HookTerminalEntry {
                    label: "Hook".to_string(),
                    status: okena_state::HookTerminalStatus::Running,
                    hook_type: "on_project_open".to_string(),
                    command: "true".to_string(),
                    cwd: "/tmp".to_string(),
                    finished_at: None,
                },
            )]),
            pinned: false,
            last_activity_at: None,
            is_creating: false,
            is_closing: false,
            creating_progress: None,
            verification_runs: Vec::new(),
        };
        project
            .terminal_names
            .insert("layout".to_string(), "Shell".to_string());
        data.projects.push(project);

        assert_eq!(
            workspace_terminal_ids(&data),
            HashSet::from([
                "layout".to_string(),
                "service".to_string(),
                "hook".to_string(),
            ])
        );
    }

    #[test]
    fn startup_kills_sessions_owned_by_discarded_worktrees() {
        let killed = Arc::new(Mutex::new(Vec::new()));
        let backend = RecordingBackend {
            killed: killed.clone(),
            routed: Arc::new(Mutex::new(Vec::new())),
        };

        kill_stale_terminal_sessions(
            &backend,
            &[
                TerminalSessionTeardown::host("layout".to_string()),
                TerminalSessionTeardown::host("service".to_string()),
                TerminalSessionTeardown::host("hook".to_string()),
            ],
        );

        assert_eq!(
            *killed.lock(),
            vec![
                "layout".to_string(),
                "service".to_string(),
                "hook".to_string(),
            ]
        );
    }

    #[cfg(windows)]
    #[test]
    fn startup_preserves_wsl_route_for_stale_session_cleanup() {
        use okena_terminal::backend::TerminalTeardownRoute;
        use okena_terminal::session_backend::ResolvedBackend;

        let routed = Arc::new(Mutex::new(Vec::new()));
        let backend = RecordingBackend {
            killed: Arc::new(Mutex::new(Vec::new())),
            routed: routed.clone(),
        };
        let stale = TerminalSessionTeardown {
            terminal_id: "wsl-terminal".to_string(),
            route: TerminalTeardownRoute::Wsl {
                distro: Some("Ubuntu".to_string()),
                backend: ResolvedBackend::Dtach,
            },
        };

        kill_stale_terminal_sessions(&backend, std::slice::from_ref(&stale));

        assert_eq!(routed.lock().as_slice(), &[stale]);
    }

    #[test]
    fn shutdown_drains_terminal_kills_before_saving() {
        let mut data = WorkspaceData::empty();
        let mut project = okena_state::ProjectData {
            worktree_ports: Vec::new(),
            worktree_setup: Default::default(),
            space_id: okena_core::spaces::default_space_id(),
            id: "p1".to_string(),
            name: "Project".to_string(),
            path: "/tmp".to_string(),
            layout: None,
            terminal_names: HashMap::new(),
            status: None,
            hidden_terminals: HashMap::new(),
            worktree_info: None,
            worktree_ids: Vec::new(),
            task_ref: None,
            also_tasks: Vec::new(),
            repo_ids: Vec::new(),
            started_by: None,
            spec_change: None,
            knowledge_root: None,
            project_scan: None,
            task_draft: None,
            custom_session: None,
            agent_purpose: None,
            context_projects: Vec::new(),
            closed_at: None,
            agent_usage: None,
            agent: None,
            folder_color: Default::default(),
            hooks: Default::default(),
            connection_id: None,
            service_terminals: HashMap::new(),
            agent_sessions: HashMap::new(),
            default_shell: None,
            hook_terminals: HashMap::new(),
            pinned: false,
            last_activity_at: None,
            is_creating: false,
            is_closing: false,
            creating_progress: None,
            verification_runs: Vec::new(),
        };
        project.hook_terminals.insert(
            "persistent-hook".to_string(),
            okena_state::HookTerminalEntry {
                label: "on_project_open".to_string(),
                status: okena_state::HookTerminalStatus::Running,
                hook_type: "on_project_open".to_string(),
                command: "echo hook".to_string(),
                cwd: "/tmp".to_string(),
                finished_at: None,
            },
        );
        data.projects.push(project);
        data.project_order.push("p1".to_string());
        let workspace = Arc::new(Mutex::new(Workspace::new(data)));
        workspace.lock().queue_terminal_kills([
            "terminal-a".to_string(),
            "terminal-a".to_string(),
            "terminal-b".to_string(),
        ]);
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
        let killed = Arc::new(Mutex::new(Vec::new()));
        let backend = RecordingBackend {
            killed: killed.clone(),
            routed: Arc::new(Mutex::new(Vec::new())),
        };
        let saved = AtomicBool::new(false);
        let flushed = AtomicBool::new(false);

        flush_shutdown_state(
            &workspace,
            &backend,
            &terminals,
            || {},
            || {
                assert_eq!(killed.lock().len(), 3, "all kills precede teardown flush");
                flushed.store(true, Ordering::Relaxed);
            },
            |_| {
                assert_eq!(killed.lock().len(), 3, "cleanup precedes final save");
                assert!(
                    flushed.load(Ordering::Relaxed),
                    "teardown flush precedes save"
                );
                saved.store(true, Ordering::Relaxed);
                Ok(())
            },
            || {},
        )
        .unwrap();

        assert!(saved.load(Ordering::Relaxed));
        assert!(killed.lock().contains(&"persistent-hook".to_string()));
        assert!(workspace.lock().drain_pending_terminal_kills().is_empty());
    }

    #[tokio::test]
    async fn shutdown_waits_for_backend_migration_before_final_save() {
        let mut data = WorkspaceData::empty();
        data.projects.push(okena_state::ProjectData {
            worktree_ports: Vec::new(),
            worktree_setup: Default::default(),
            space_id: okena_core::spaces::default_space_id(),
            id: "p1".to_string(),
            name: "Project".to_string(),
            path: "/tmp".to_string(),
            layout: Some(okena_state::LayoutNode::Terminal {
                terminal_id: Some("ordinary".to_string()),
                start_page: None,
                pending_agent_resume: None,
                minimized: false,
                detached: false,
                shell_type: ShellType::Default,
                zoom_level: 1.0,
                agent: false,
            }),
            terminal_names: HashMap::new(),
            status: None,
            hidden_terminals: HashMap::new(),
            worktree_info: None,
            worktree_ids: Vec::new(),
            task_ref: None,
            also_tasks: Vec::new(),
            repo_ids: Vec::new(),
            started_by: None,
            spec_change: None,
            knowledge_root: None,
            project_scan: None,
            task_draft: None,
            custom_session: None,
            agent_purpose: None,
            context_projects: Vec::new(),
            closed_at: None,
            agent_usage: None,
            agent: None,
            folder_color: Default::default(),
            hooks: Default::default(),
            connection_id: None,
            service_terminals: HashMap::new(),
            agent_sessions: HashMap::new(),
            default_shell: None,
            hook_terminals: HashMap::new(),
            pinned: false,
            last_activity_at: None,
            is_creating: false,
            is_closing: false,
            creating_progress: None,
            verification_runs: Vec::new(),
        });
        data.project_order.push("p1".to_string());
        let workspace = Arc::new(Mutex::new(Workspace::new(data)));
        let migration = workspace
            .lock()
            .begin_terminal_backend_migration(SessionBackend::None, &ShellType::Default)
            .expect("begin migration");
        let (workspace_tick, mut migration_tick) = watch::channel(0u64);
        let completion_workspace = workspace.clone();
        let completion_tick = workspace_tick.clone();
        let completion_migration = migration.clone();
        let command = async move {
            tokio::task::yield_now().await;
            let no_hook_runner = None;
            let no_hook_monitor = None;
            let mut cx = crate::workspace_cx::DaemonWorkspaceCx::new(
                &completion_tick,
                &no_hook_runner,
                &no_hook_monitor,
            );
            let mut workspace = completion_workspace.lock();
            workspace
                .restore_terminal_backend_migration_slots(&completion_migration)
                .expect("restore ownership");
            workspace.finish_terminal_backend_migration(completion_migration.epoch, &mut cx);
        };
        tokio::pin!(command);

        finish_backend_migration_before_shutdown(&workspace, &mut migration_tick, command.as_mut())
            .await;

        let backend = RecordingBackend {
            killed: Arc::new(Mutex::new(Vec::new())),
            routed: Arc::new(Mutex::new(Vec::new())),
        };
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
        flush_shutdown_state(
            &workspace,
            &backend,
            &terminals,
            || {},
            || {},
            |saved| {
                assert!(matches!(
                    saved.projects[0].layout.as_ref(),
                    Some(okena_state::LayoutNode::Terminal {
                        terminal_id: Some(terminal_id),
                        ..
                    }) if terminal_id == "ordinary"
                ));
                Ok(())
            },
            || {},
        )
        .expect("save restored workspace");
    }

    #[test]
    fn shutdown_stops_the_server_even_when_the_final_save_fails() {
        // `_instance_lock` is bound after `remote_server`, so it drops first.
        // Returning the save error before the stop frees the lock while
        // `remote.json` still names a daemon that is already going away.
        let workspace = Arc::new(Mutex::new(Workspace::new(WorkspaceData::empty())));
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
        let backend = RecordingBackend {
            killed: Arc::new(Mutex::new(Vec::new())),
            routed: Arc::new(Mutex::new(Vec::new())),
        };
        let events = Arc::new(Mutex::new(Vec::new()));
        let save_events = events.clone();
        let stop_events = events.clone();

        let result = flush_shutdown_state(
            &workspace,
            &backend,
            &terminals,
            || {},
            || {},
            |_| {
                save_events.lock().push("save");
                Err(anyhow::anyhow!("workspace not saved"))
            },
            || stop_events.lock().push("stop"),
        );

        assert_eq!(&*events.lock(), &["save", "stop"]);
        assert!(
            result.is_err_and(|error| error.to_string().contains("workspace not saved")),
            "the failed save is still reported to the caller"
        );
    }

    #[test]
    fn shutdown_waits_for_older_autosave_before_final_save() {
        let tracker = Arc::new(crate::observers::AutosaveTracker::default());
        let autosave_job = tracker.start();
        let events = Arc::new(Mutex::new(Vec::new()));
        let (autosave_started_tx, autosave_started_rx) = std::sync::mpsc::channel();
        let (release_autosave_tx, release_autosave_rx) = std::sync::mpsc::channel();
        let (flush_started_tx, flush_started_rx) = std::sync::mpsc::channel();
        let workspace = Arc::new(Mutex::new(Workspace::new(WorkspaceData::empty())));
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
        let backend = RecordingBackend {
            killed: Arc::new(Mutex::new(Vec::new())),
            routed: Arc::new(Mutex::new(Vec::new())),
        };

        std::thread::scope(|scope| {
            let autosave_events = events.clone();
            scope.spawn(move || {
                autosave_started_tx.send(()).unwrap();
                release_autosave_rx.recv().unwrap();
                autosave_events.lock().push("autosave");
                drop(autosave_job);
            });
            autosave_started_rx.recv().unwrap();

            let shutdown_events = events.clone();
            let shutdown = scope.spawn(move || {
                flush_shutdown_state(
                    &workspace,
                    &backend,
                    &terminals,
                    || {
                        flush_started_tx.send(()).unwrap();
                        tracker.flush();
                    },
                    || {},
                    |_| {
                        assert_eq!(&*shutdown_events.lock(), &["autosave"]);
                        shutdown_events.lock().push("final");
                        Ok(())
                    },
                    || {},
                )
            });

            flush_started_rx.recv().unwrap();
            assert!(
                events.lock().is_empty(),
                "final save must wait for autosave"
            );
            release_autosave_tx.send(()).unwrap();
            shutdown.join().unwrap().unwrap();
        });

        assert_eq!(&*events.lock(), &["autosave", "final"]);
    }
}

#[cfg(test)]
mod removed_worktrees_toast_tests {
    use super::*;

    #[test]
    fn no_removed_worktree_raises_no_toast() {
        assert!(removed_worktrees_toast(&[]).is_none());
    }

    #[test]
    fn removed_worktrees_are_named_in_a_warning() {
        let toast = removed_worktrees_toast(&["feature-x".to_string(), "fix-y".to_string()])
            .expect("a removal is reported");

        assert_eq!(toast.level, "warning");
        assert_eq!(
            toast.message,
            "Removed 2 worktree projects whose checkout is missing"
        );
        assert_eq!(toast.detail.as_deref(), Some("feature-x, fix-y"));
        assert_eq!(toast.ttl_ms, 30_000);
    }

    #[test]
    fn a_long_list_of_removed_worktrees_is_counted_past_five() {
        let names: Vec<String> = (1..=7).map(|i| format!("wt{i}")).collect();

        let toast = removed_worktrees_toast(&names).expect("a removal is reported");

        assert_eq!(
            toast.detail.as_deref(),
            Some("wt1, wt2, wt3, wt4, wt5 and 2 more")
        );
    }
}
