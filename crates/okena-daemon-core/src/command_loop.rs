//! GPUI-free remote command loop: the headless daemon's faithful port of the
//! GUI's `remote_command_loop` (in `okena-app`'s `app/remote_commands.rs`).
//!
//! The GUI version runs on the GPUI main thread and dispatches each
//! [`RemoteCommand`] into `Entity<Workspace>` / `Entity<ServiceManager>` via
//! `cx.update(|cx| …)` / `entity.read(cx)` / `entity.update(cx, …)`. The daemon
//! has no entity graph: it holds the same state behind
//! `Arc<parking_lot::Mutex<…>>` and drives the identical
//! `okena-app-core` / `okena-services` code paths against the daemon reactor cx
//! types (see [`crate::workspace_cx`] / [`crate::service_cx`]).
//!
//! Each arm reproduces the GUI behavior arm-for-arm:
//!
//! * **Service actions** lock the [`ServiceManager`], mint a
//!   [`DaemonServiceCx`](crate::service_cx::DaemonServiceCx) from the shared
//!   [`ServiceReactorRef`], and call the same method with the same project-path
//!   lookup + "project not found" error as the GUI.
//! * **App-scoped settings/theme** delegate to [`DaemonConfig`] (the GUI's
//!   `remote_config` counterpart).
//! * **Command palette** is unavailable in the daemon (no GUI action registry):
//!   `ListActions` returns an empty list, `InvokeAction` returns an error.
//! * **Workspace-scoped actions** run through
//!   [`execute_action`](okena_app_core::workspace::actions::execute::execute_action)
//!   against [`WindowId::Main`] (the daemon serves a single synthetic main
//!   window, mirroring headless mode).
//! * **`GetState`** builds the [`StateResponse`](okena_core::api::StateResponse)
//!   the same way the GUI does, with the single synthetic `"main"` window.
//!
//! ## Lock discipline
//!
//! Every arm is fully synchronous: it never `.await`s while a state guard is
//! held, so each guard drops at the arm's end before the loop's next
//! `recv().await`. This mirrors the established daemon pattern in
//! [`crate::pty_loop::handle_exits`]. The single `GetState`/service-action arms
//! that touch both the workspace and service-manager locks take the workspace
//! lock first, then the service-manager lock (consistent order), and both drop
//! before looping.

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

/// Shortest gap between two clone-progress publishes. Each one takes the
/// workspace lock and pushes a snapshot to every connected client, so the
/// limit is about their cost, not about how often git has something to say.
const CLONE_PROGRESS_INTERVAL: Duration = Duration::from_millis(250);

use okena_app_core::remote_snapshot::build_state_response;
#[cfg(test)]
use okena_app_core::workspace::actions::execute::apply_loaded_session;
use okena_app_core::workspace::actions::execute::{
    PreparedContentSearch, add_project_nesting_worktree, begin_workspace_replacement,
    cleanup_stale_prepared_terminal_launches, cleanup_stale_workspace_replacement,
    clear_failed_terminal_launch_reservations, delete_project, ensure_terminal,
    ensure_workspace_replacement_allowed, execute_action,
    execute_prepared_content_search_with_cancellation, fail_workspace_replacement,
    finish_workspace_replacement, import_workspace_data, load_session_data_for_shell,
    materialize_prepared_terminal_launches, materialize_workspace_replacement,
    prepare_content_search, prepare_content_search_for_path, prepare_workspace_replacement,
    publish_prepared_terminal_launches, reserve_uninitialized_terminal_launches,
    spawn_uninitialized_terminals,
};
use okena_core::api::{
    ActionRequest, ApiGitStatus, ApiServiceInfo, ApiWindow, CommandResult, WorktreeLayout,
};
use okena_core::claude_remote::{ApiClaudeStartupDialog, ClaudeTerminalInfo};
use okena_core::git_poll::{GitPollTrigger, git_poll_trigger_for_action};
use okena_remote_server::bridge::{BridgeMessage, BridgeReceiver, RemoteCommand};
use okena_remote_server::claude_remote::ClaudeRemoteHub;
use okena_services::config::{PreparedProjectConfig, prepare_project_config};
use okena_services::manager::{
    ComposeProjectIdentity, ServiceKind, ServiceLoadStatus, ServiceManager,
    ServiceProjectStateToken,
};
use okena_terminal::TerminalsRegistry;
use okena_terminal::backend::{TerminalBackend, TerminalSessionTeardown};
use okena_workspace::actions::project::ProjectDirectoryRenamePlan;
use okena_workspace::actions::soft_close::{
    begin_soft_close_flow, close_now_flow, probe_busy, undo_soft_close_flow,
};
use okena_workspace::actions::worktree::{LinkedCheckout, WorktreeRemovalPlan, worktree_placement};
use okena_workspace::context::WorkspaceCx;
use okena_workspace::focus::FocusManager;
use okena_workspace::persistence::AppSettings;
use okena_workspace::state::{
    ProjectRuntimeQuiesce, TerminalBackendMigration, WindowId, Workspace,
};
use parking_lot::Mutex;
use tokio::sync::{Semaphore, oneshot, watch};

use crate::claude_remote::PaneEnv as ClaudePaneEnv;
use crate::daemon_config::{DaemonConfig, get_settings_schema};
use crate::service_cx::ServiceReactorRef;
use crate::soft_close::SoftCloseDeadlines;
use crate::workspace_cx::DaemonWorkspaceCx;

fn claim_input_resize_owner(action: &ActionRequest, owner_id: &str) {
    let terminal_id = match action {
        ActionRequest::SendText { terminal_id, .. }
        | ActionRequest::SendBytes { terminal_id, .. }
        | ActionRequest::RunCommand { terminal_id, .. }
        | ActionRequest::SendSpecialKey { terminal_id, .. } => Some(terminal_id.as_str()),
        _ => None,
    };

    if let Some(terminal_id) = terminal_id {
        okena_terminal::terminal::claim_resize_authority_remote_owner(terminal_id, owner_id);
    }
}

fn send_git_poll_trigger_after_success(
    result: &CommandResult,
    trigger: Option<GitPollTrigger>,
    tx: &tokio::sync::mpsc::UnboundedSender<GitPollTrigger>,
) {
    if matches!(result, CommandResult::Ok(_))
        && let Some(trigger) = trigger
    {
        let _ = tx.send(trigger);
    }
}


// ── Spaces (QBL-430) ─────────────────────────────────────────────────────────

/// Tell every client the shared state changed, so the sidebar's dots, its
/// project list and both overviews repaint after a space edit.
fn bump_state(state_version: &watch::Sender<u64>) {
    state_version.send_modify(|version| *version = version.wrapping_add(1));
}

/// What a Library action came to, with the settings change it asked for
/// saved.
///
/// A folder origin exists only as a line in its space's settings, so an add
/// that could not be saved did not add anything: the reply is the failure,
/// naming the folder that is nonetheless on disk. Clients are told through the
/// state version, as for any other settings change.
fn save_library_outcome(
    outcome: Option<okena_app_core::workspace::actions::execute::LibraryOutcome>,
    editor: &crate::daemon_config::SettingsEditor,
    state_version: &watch::Sender<u64>,
) -> CommandResult {
    use okena_app_core::workspace::actions::execute::ActionResult;
    let Some(outcome) = outcome else {
        return CommandResult::Err("not a library action".into());
    };
    if let (ActionResult::Ok(_), Some(edit)) = (&outcome.result, &outcome.edit) {
        if let Err(e) = editor.edit(|settings| edit.apply(settings)) {
            return CommandResult::Err(format!(
                "the origin could not be saved to this space's settings: {e}"
            ));
        }
        bump_state(state_version);
    }
    outcome.result.into_command_result()
}

/// A `CommandResult` carrying `value` as JSON.
fn json_ok<T: ?Sized + serde::Serialize>(value: &T) -> CommandResult {
    match serde_json::to_value(value) {
        Ok(v) => CommandResult::Ok(Some(v)),
        Err(e) => CommandResult::Err(format!("failed to serialize: {e}")),
    }
}

/// Switch to `space_id`: persist it, mirror it onto the workspace so new rows
/// are stamped with it and only its projects are visible, and drop any folder
/// filter — a folder belongs to one space, so the filter cannot survive the
/// switch.
#[allow(clippy::too_many_arguments)]
fn activate_space(
    space_id: &str,
    daemon_config: &mut DaemonConfig,
    workspace: &Arc<Mutex<Workspace>>,
    state_version: &watch::Sender<u64>,
    workspace_tick: &watch::Sender<u64>,
    hook_runner: &Option<okena_hooks::HookRunner>,
    hook_monitor: &Option<okena_hooks::HookMonitor>,
) -> CommandResult {
    match daemon_config.edit_settings(|s| okena_workspace::spaces::activate(s, space_id)) {
        Ok(false) => CommandResult::Ok(None),
        Ok(true) => {
            let mut cx = DaemonWorkspaceCx::new(workspace_tick, hook_runner, hook_monitor);
            let mut ws = workspace.lock();
            ws.set_active_space(space_id);
            ws.clear_folder_filters(&mut cx);
            drop(ws);
            bump_state(state_version);
            CommandResult::Ok(None)
        }
        Err(e) => CommandResult::Err(e),
    }
}

fn publish_config_change_after_success(result: &CommandResult, state_version: &watch::Sender<u64>) {
    if matches!(result, CommandResult::Ok(_)) {
        state_version.send_modify(|version| *version = version.wrapping_add(1));
    }
}

struct SettingsUpdateOutcome {
    result: CommandResult,
    committed: bool,
}

struct CancelCommandOnDrop(Option<okena_core::process::CommandCancellation>);

impl CancelCommandOnDrop {
    fn new(cancellation: okena_core::process::CommandCancellation) -> Self {
        Self(Some(cancellation))
    }

    fn disarm(&mut self) {
        self.0 = None;
    }
}

impl Drop for CancelCommandOnDrop {
    fn drop(&mut self) {
        if let Some(cancellation) = self.0.take() {
            cancellation.cancel();
        }
    }
}

impl SettingsUpdateOutcome {
    fn uncommitted(result: CommandResult) -> Self {
        Self {
            result,
            committed: false,
        }
    }

    fn from_store_result(result: CommandResult) -> Self {
        let committed = matches!(result, CommandResult::Ok(_));
        Self { result, committed }
    }
}

fn publish_committed_settings_change(
    outcome: &SettingsUpdateOutcome,
    state_version: &watch::Sender<u64>,
) {
    if outcome.committed {
        state_version.send_modify(|version| *version = version.wrapping_add(1));
    }
}

/// Re-apply the scrollback depth after the user edits it.
///
/// The process-wide default only affects terminals built from here on, so live
/// grids have to be resized explicitly. Shrinking frees the excess history
/// immediately, which is the point: this is the daemon's half of the ~50 MB
/// per fully-scrolled terminal that okena otherwise holds forever.
fn apply_scrollback_after_committed_settings_change(
    outcome: &SettingsUpdateOutcome,
    settings: &Arc<Mutex<AppSettings>>,
    terminals: &TerminalsRegistry,
) {
    if !outcome.committed {
        return;
    }
    let lines = settings.lock().scrollback_lines;
    okena_terminal::terminal::set_process_scrollback_lines(lines);

    // Clone the handles out before touching any terminal: `set_scrollback_lines`
    // takes the per-terminal locks, and holding the registry lock across that
    // would serialize it against the PTY loop.
    let live: Vec<_> = terminals.lock().values().cloned().collect();
    for terminal in live {
        terminal.set_scrollback_lines(lines);
    }
}

fn refresh_claude_pty_env_after_committed_settings_change(
    outcome: &SettingsUpdateOutcome,
    settings: &Arc<Mutex<AppSettings>>,
    backend: &Arc<dyn TerminalBackend>,
    claude_pane_env: &Arc<ClaudePaneEnv>,
) {
    if outcome.committed {
        backend.set_launch_environment(claude_pane_env.launch_environment(&settings.lock()));
    }
}

fn apply_pane_memory_after_committed_settings_change(
    outcome: &SettingsUpdateOutcome,
    settings: &Arc<Mutex<AppSettings>>,
    backend: &Arc<dyn TerminalBackend>,
) {
    if outcome.committed {
        backend.set_pane_memory_limits(settings.lock().pane_memory.clone());
    }
}

const MAX_CONCURRENT_CONTENT_SEARCHES: usize = 2;

fn spawn_content_search_with<Run>(
    search: PreparedContentSearch,
    reply: Option<oneshot::Sender<CommandResult>>,
    runtime: &tokio::runtime::Handle,
    permits: Arc<Semaphore>,
    run: Run,
) where
    Run: FnOnce(PreparedContentSearch, &std::sync::atomic::AtomicBool) -> CommandResult
        + Send
        + 'static,
{
    let worker_runtime = runtime.clone();
    let _task = runtime.spawn(async move {
        let _permit = match permits.acquire_owned().await {
            Ok(permit) => permit,
            Err(_) => {
                if let Some(reply) = reply {
                    let _ = reply.send(CommandResult::Err(
                        "content search executor unavailable".to_string(),
                    ));
                }
                return;
            }
        };
        if reply.as_ref().is_some_and(oneshot::Sender::is_closed) {
            return;
        }

        let cancelled = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let worker_cancelled = cancelled.clone();
        let mut worker = worker_runtime.spawn_blocking(move || run(search, &worker_cancelled));

        let result = match reply {
            Some(mut reply) => {
                tokio::select! {
                    result = &mut worker => {
                        let result = result.unwrap_or_else(|error| {
                            CommandResult::Err(format!("content search worker failed: {error}"))
                        });
                        let _ = reply.send(result);
                        return;
                    }
                    _ = reply.closed() => {
                        cancelled.store(true, std::sync::atomic::Ordering::Relaxed);
                        let _ = worker.await;
                        return;
                    }
                }
            }
            None => worker.await,
        };

        if let Err(error) = result {
            log::warn!("detached content search worker failed: {error}");
        }
    });
}

fn spawn_content_search(
    search: PreparedContentSearch,
    reply: Option<oneshot::Sender<CommandResult>>,
    runtime: &tokio::runtime::Handle,
    permits: Arc<Semaphore>,
) {
    spawn_content_search_with(search, reply, runtime, permits, |search, cancelled| {
        execute_prepared_content_search_with_cancellation(search, cancelled).into_command_result()
    });
}

/// Run an owned physical-project operation (checkout removal, directory rename)
/// as its own LocalSet task and reply when it finishes.
///
/// There is one bridge consumer: awaiting a multi-second checkout removal in the
/// loop body queues every unrelated key and resize behind it. The operation keeps
/// its authoritative reply; its own `is_closing` / quiesce claim is what fences a
/// second command for the same project.
fn spawn_owned_project_operation<Operation>(
    reply: Option<oneshot::Sender<CommandResult>>,
    operation: Operation,
) where
    Operation: std::future::Future<Output = CommandResult> + 'static,
{
    let task = tokio::task::spawn_local(async move {
        let result = operation.await;
        if let Some(reply) = reply {
            let _ = reply.send(result);
        }
    });
    // The loop no longer awaits this future, so nothing would surface a panic in
    // it: the caller would see only a dropped reply.
    let _watcher = tokio::task::spawn_local(async move {
        if let Err(error) = task.await
            && error.is_panic()
        {
            log::error!("detached project operation failed: {error}");
        }
    });
}

/// Run one command body on the blocking pool and reply from there, so unbounded
/// filesystem or subprocess work never occupies the reactor **thread**. The body
/// still takes the workspace lock for its duration — see issue 06, CORR-3.
fn spawn_blocking_command_with<Run>(
    reply: Option<oneshot::Sender<CommandResult>>,
    runtime: &tokio::runtime::Handle,
    run: Run,
) where
    Run: FnOnce() -> CommandResult + Send + 'static,
{
    let task = runtime.spawn_blocking(move || {
        let result = run();
        if let Some(reply) = reply {
            let _ = reply.send(result);
        }
    });
    let _watcher = runtime.spawn(async move {
        if let Err(error) = task.await
            && error.is_panic()
        {
            log::error!("detached blocking command failed: {error}");
        }
    });
}

/// Actions whose generic handler walks the filesystem or shells out: a recursive
/// scan, a directory delete/rename, or `gh`. Slow storage would otherwise stall
/// every other daemon task for their duration. (Both content searches are routed
/// earlier, through the cancellable capped search executor.)
fn is_blocking_filesystem_action(action: &ActionRequest) -> bool {
    matches!(
        action,
        ActionRequest::ListFiles { .. }
            | ActionRequest::ListPathFiles { .. }
            | ActionRequest::RenameFile { .. }
            | ActionRequest::DeleteFile { .. }
            | ActionRequest::RenamePath { .. }
            | ActionRequest::DeletePath { .. }
            | ActionRequest::GitListPullRequests { .. }
    )
}

/// Claim a project on the command loop for an owned physical operation, BEFORE
/// detaching it.
///
/// Every competing path (`CloseWorktree`, a second removal, a rename) gates on
/// `is_project_closing`, so the claim has to exist before the preflight awaits,
/// not after them — otherwise a close can slip into the window and remove the
/// checkout while the caller who asked first is told it is busy.
///
/// The lifecycle marker is taken without the wire-facing `is_closing` flag: a
/// preflight refusal (a dirty checkout without `force`) is an ordinary outcome
/// and must not flash "Closing…" on every client first.
fn claim_owned_project_operation(ws: &mut Workspace, project_id: &str) -> Result<(), String> {
    if ws.is_creating_project(project_id) {
        return Err("project is still being created".to_string());
    }
    if ws.is_project_closing(project_id) {
        return Err("project operation is already in progress".to_string());
    }
    ws.mark_closing_project(project_id);
    Ok(())
}

/// Release a [`claim_owned_project_operation`] claim: on any exit before the
/// runtime quiesce, and once immediately before it — the quiesce takes its own
/// claim and refuses a project that is already marked closing. Both run on the
/// LocalSet, which is what makes that hand-off atomic against every competing
/// close. Idempotent, so a direct caller that never claimed is unaffected.
fn release_owned_project_claim(workspace: &Arc<Mutex<Workspace>>, project_id: &str) {
    workspace.lock().finish_closing_project(project_id);
}

/// Run destructive cleanup only while no current project occupies the physical
/// worktree root or one of its subdirectories. The workspace guard fences
/// replacement registration against the check-to-delete window.
fn with_unclaimed_worktree_root<R>(
    workspace: &Arc<Mutex<Workspace>>,
    worktree_path: &std::path::Path,
    cleanup: impl FnOnce() -> R,
) -> Option<R> {
    let workspace = workspace.lock();
    let physical_root = Workspace::physical_path_identity(worktree_path);
    if workspace
        .projects()
        .iter()
        .map(|project| Workspace::physical_path_identity(std::path::Path::new(&project.path)))
        .any(|project_path| project_path.starts_with(&physical_root))
    {
        return None;
    }
    Some(cleanup())
}

fn cleanup_created_worktree_if_unclaimed(
    workspace: &Arc<Mutex<Workspace>>,
    worktree_path: &std::path::Path,
    git_root: &std::path::Path,
) {
    let result = with_unclaimed_worktree_root(workspace, worktree_path, || {
        okena_git::verify_linked_worktree_fresh(git_root, worktree_path)
            .and_then(|verified| okena_git::remove_worktree_fast(&verified))
    });
    match result {
        Some(Err(error)) => log::warn!(
            "worktree-create: failed to clean stale checkout at {}: {error}",
            worktree_path.display()
        ),
        None => log::info!(
            "worktree-create: retained checkout now claimed at or below {}",
            worktree_path.display()
        ),
        Some(Ok(())) => {}
    }
}

fn unload_project_services_for_background_removal(
    project_id: &str,
    service_manager: &Arc<Mutex<ServiceManager>>,
    service_tick: &watch::Sender<u64>,
    runtime: &tokio::runtime::Handle,
) -> Vec<String> {
    let reactor_ref = ServiceReactorRef::new(
        service_manager.clone(),
        runtime.clone(),
        service_tick.clone(),
    );
    let mut manager = service_manager.lock();
    let mut cx = reactor_ref.cx();
    let active_service_names = manager.active_okena_service_names(project_id);
    manager.unload_project_services(project_id, &mut cx);
    active_service_names
}

fn detach_project_services_for_runtime_quiesce(
    project_ids: &[String],
    service_manager: &Arc<Mutex<ServiceManager>>,
    service_tick: &watch::Sender<u64>,
    runtime: &tokio::runtime::Handle,
) -> HashMap<String, (Vec<String>, Vec<String>)> {
    let reactor_ref = ServiceReactorRef::new(
        service_manager.clone(),
        runtime.clone(),
        service_tick.clone(),
    );
    let mut manager = service_manager.lock();
    let mut cx = reactor_ref.cx();
    project_ids
        .iter()
        .map(|project_id| {
            let active_service_names = manager.active_okena_service_names(project_id);
            let terminal_ids =
                manager.unload_project_services_for_backend_migration(project_id, &mut cx);
            (project_id.clone(), (active_service_names, terminal_ids))
        })
        .collect()
}

struct QuiescedProjectRuntimes {
    workspace: Vec<ProjectRuntimeQuiesce>,
    active_service_names: HashMap<String, Vec<String>>,
}

#[derive(Clone)]
struct PhysicalProjectSafetyTargets {
    project_ids: HashSet<String>,
    roots: Vec<PathBuf>,
    compose_identities: HashSet<ComposeProjectIdentity>,
}

fn physical_project_safety_targets(
    project_paths: &[(String, String)],
    roots: Vec<PathBuf>,
    service_manager: &ServiceManager,
) -> PhysicalProjectSafetyTargets {
    let project_ids: HashSet<String> = project_paths
        .iter()
        .map(|(project_id, _)| project_id.clone())
        .collect();
    let paths: HashMap<&str, &str> = project_paths
        .iter()
        .map(|(project_id, path)| (project_id.as_str(), path.as_str()))
        .collect();
    let root_identities = roots
        .iter()
        .map(|root| Workspace::physical_path_identity(root))
        .collect::<Vec<_>>();
    let compose_identities = service_manager
        .instances()
        .iter()
        .filter_map(|((project_id, _), instance)| {
            let ServiceKind::DockerCompose { compose_file } = &instance.kind else {
                return None;
            };
            let project_path = service_manager
                .project_path(project_id)
                .map(String::as_str)
                .or_else(|| paths.get(project_id.as_str()).copied())?;
            let path_identity =
                Workspace::physical_path_identity(PathBuf::from(project_path).as_path());
            if !project_ids.contains(project_id)
                && !root_identities
                    .iter()
                    .any(|root| path_identity.starts_with(root))
            {
                return None;
            }
            Some(ComposeProjectIdentity::new(project_path, compose_file))
        })
        .collect();
    PhysicalProjectSafetyTargets {
        project_ids,
        roots,
        compose_identities,
    }
}

fn ensure_no_compose_mutations(
    service_manager: &ServiceManager,
    targets: &PhysicalProjectSafetyTargets,
) -> Result<(), String> {
    let activities =
        service_manager.compose_mutations_for(&targets.project_ids, &targets.compose_identities);
    if activities.is_empty() {
        return Ok(());
    }
    let blockers = activities
        .iter()
        .map(|activity| {
            format!(
                "{} {:?} for {} ({})",
                if activity.queued { "queued" } else { "active" },
                activity.kind,
                activity.service_name,
                activity.project_path
            )
        })
        .collect::<Vec<_>>()
        .join(", ");
    Err(format!(
        "cannot change project directories while Docker Compose mutations are pending: {blockers}"
    ))
}

async fn preflight_physical_project_change<Inspect>(
    targets: &PhysicalProjectSafetyTargets,
    service_manager: &Arc<Mutex<ServiceManager>>,
    runtime: &tokio::runtime::Handle,
    inspect: Inspect,
) -> Result<(), String>
where
    Inspect: FnOnce(Vec<PathBuf>) -> Result<(), String> + Send + 'static,
{
    ensure_no_compose_mutations(&service_manager.lock(), targets)?;
    let roots = targets.roots.clone();
    runtime
        .spawn_blocking(move || inspect(roots))
        .await
        .map_err(|error| format!("Docker Compose safety inspection failed: {error}"))??;
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn begin_project_runtimes_quiesce(
    project_ids: &[String],
    reject_running_hooks: bool,
    safety_targets: &PhysicalProjectSafetyTargets,
    workspace: &Arc<Mutex<Workspace>>,
    workspace_tick: &watch::Sender<u64>,
    hook_runner: &Option<okena_hooks::HookRunner>,
    hook_monitor: &Option<okena_hooks::HookMonitor>,
    settings: &AppSettings,
    service_manager: &Arc<Mutex<ServiceManager>>,
    service_tick: &watch::Sender<u64>,
    runtime: &tokio::runtime::Handle,
    terminals: &TerminalsRegistry,
    deadlines: &SoftCloseDeadlines,
) -> Result<QuiescedProjectRuntimes, String> {
    let mut snapshots = {
        let mut cx = DaemonWorkspaceCx::new(workspace_tick, hook_runner, hook_monitor);
        let mut workspace = workspace.lock();
        let service_manager = service_manager.lock();
        ensure_no_compose_mutations(&service_manager, safety_targets)?;
        workspace.begin_project_runtimes_quiesce(
            project_ids,
            &settings.default_shell,
            settings.session_backend,
            reject_running_hooks,
            &mut cx,
        )?
    };
    {
        let mut deadlines = deadlines.lock();
        for snapshot in &snapshots {
            for terminal_id in &snapshot.pending_close_terminal_ids {
                deadlines.remove(terminal_id);
            }
        }
    }
    let mut detached_services = detach_project_services_for_runtime_quiesce(
        project_ids,
        service_manager,
        service_tick,
        runtime,
    );
    let mut active_service_names = HashMap::new();
    for snapshot in &mut snapshots {
        let (active_names, service_terminal_ids) = detached_services
            .remove(&snapshot.project_id)
            .unwrap_or_default();
        active_service_names.insert(snapshot.project_id.clone(), active_names);
        snapshot.teardown_sessions.extend(
            service_terminal_ids
                .into_iter()
                .map(TerminalSessionTeardown::host),
        );
        snapshot
            .teardown_sessions
            .sort_by(|a, b| a.terminal_id.cmp(&b.terminal_id));
        snapshot
            .teardown_sessions
            .dedup_by(|a, b| a.terminal_id == b.terminal_id);
    }
    {
        let mut registry = terminals.lock();
        for snapshot in &snapshots {
            for teardown in &snapshot.teardown_sessions {
                if !snapshot
                    .preserved_registry_terminal_ids
                    .contains(&teardown.terminal_id)
                {
                    registry.remove(&teardown.terminal_id);
                }
            }
        }
    }
    if let Some(monitor) = hook_monitor {
        for snapshot in &snapshots {
            for terminal_id in &snapshot.hook_terminal_ids {
                monitor.cancel_by_terminal_id(terminal_id);
            }
        }
    }
    Ok(QuiescedProjectRuntimes {
        workspace: snapshots,
        active_service_names,
    })
}

async fn flush_project_runtime_teardown(
    snapshots: &[ProjectRuntimeQuiesce],
    backend: &Arc<dyn TerminalBackend>,
    runtime: &tokio::runtime::Handle,
) -> Result<(), String> {
    let backend = backend.clone();
    let teardown_sessions = snapshots
        .iter()
        .flat_map(|snapshot| snapshot.teardown_sessions.iter().cloned())
        .collect::<Vec<_>>();
    let teardown_terminal_ids = teardown_sessions
        .iter()
        .map(|teardown| teardown.terminal_id.clone())
        .collect::<Vec<_>>();
    runtime
        .spawn_blocking(move || {
            for teardown in &teardown_sessions {
                backend.kill_session(teardown);
            }
            backend.flush_teardown_with_timeout(Duration::from_secs(5), &teardown_terminal_ids)
        })
        .await
        .map_err(|error| format!("terminal teardown task failed: {error}"))?
        .map_err(|error| {
            format!("terminal teardown did not release project paths: {error}; checkout preserved")
        })
}

#[allow(clippy::too_many_arguments)]
async fn recover_quiesced_project_runtime(
    quiesced: &QuiescedProjectRuntimes,
    expected_paths: &HashMap<String, String>,
    workspace: &Arc<Mutex<Workspace>>,
    workspace_tick: &watch::Sender<u64>,
    hook_runner: &Option<okena_hooks::HookRunner>,
    hook_monitor: &Option<okena_hooks::HookMonitor>,
    settings: &AppSettings,
    backend: &Arc<dyn TerminalBackend>,
    terminals: &TerminalsRegistry,
    service_manager: &Arc<Mutex<ServiceManager>>,
    service_tick: &watch::Sender<u64>,
    runtime: &tokio::runtime::Handle,
) -> Result<(), String> {
    let project_ids = quiesced
        .workspace
        .iter()
        .map(|snapshot| snapshot.project_id.clone())
        .collect::<Vec<_>>();
    let launches = {
        let mut cx = DaemonWorkspaceCx::new(workspace_tick, hook_runner, hook_monitor);
        let mut workspace = workspace.lock();
        for snapshot in &quiesced.workspace {
            let expected_path = expected_paths
                .get(&snapshot.project_id)
                .ok_or_else(|| format!("missing recovery path: {}", snapshot.project_id))?;
            if !workspace.project_runtime_quiesce_is_current_at(snapshot, expected_path) {
                return Err(format!(
                    "project changed while runtimes were quiesced: {}",
                    snapshot.project_id
                ));
            }
        }
        reserve_uninitialized_terminal_launches(&mut workspace, &project_ids, settings, &mut cx)?
    };

    let (owners, publication_error) =
        match publish_prepared_terminal_launches(&launches, terminals, backend.as_ref()) {
            Ok(owners) => (Some(owners), None),
            Err(error) => {
                let mut cx = DaemonWorkspaceCx::new(workspace_tick, hook_runner, hook_monitor);
                let mut workspace = workspace.lock();
                let failed_ids = launches
                    .iter()
                    .map(|launch| launch.terminal_id().to_string())
                    .collect::<Vec<_>>();
                clear_failed_terminal_launch_reservations(
                    &mut workspace,
                    &launches,
                    &failed_ids,
                    &mut cx,
                );
                drop(workspace);
                (None, Some(error))
            }
        };

    let (failed_terminal_ids, terminal_errors) = if owners.is_some() {
        let worker_launches = launches.clone();
        let worker_backend = backend.clone();
        match runtime
            .spawn_blocking(move || {
                materialize_prepared_terminal_launches(&worker_launches, worker_backend.as_ref())
            })
            .await
        {
            Ok(outcome) => (outcome.failed_terminal_ids, outcome.errors),
            Err(error) => (
                launches
                    .iter()
                    .map(|launch| launch.terminal_id().to_string())
                    .collect(),
                vec![format!("terminal recovery task failed: {error}")],
            ),
        }
    } else {
        (
            Vec::new(),
            vec![format!(
                "terminal reservation publication failed: {}",
                publication_error.unwrap_or_else(|| "unknown error".to_string())
            )],
        )
    };

    let stale_project_id = {
        let mut cx = DaemonWorkspaceCx::new(workspace_tick, hook_runner, hook_monitor);
        let mut workspace = workspace.lock();
        let mut stale_project_id = None;
        for snapshot in &quiesced.workspace {
            let expected_path = expected_paths
                .get(&snapshot.project_id)
                .ok_or_else(|| format!("missing recovery path: {}", snapshot.project_id))?;
            if !workspace.project_runtime_quiesce_is_current_at(snapshot, expected_path) {
                stale_project_id = Some(snapshot.project_id.clone());
                break;
            }
        }
        if stale_project_id.is_none() {
            clear_failed_terminal_launch_reservations(
                &mut workspace,
                &launches,
                &failed_terminal_ids,
                &mut cx,
            );
        }
        stale_project_id
    };
    if let Some(stale_project_id) = stale_project_id {
        if let Some(owners) = owners {
            let cleanup_backend = backend.clone();
            runtime
                .spawn_blocking(move || {
                    cleanup_stale_prepared_terminal_launches(&owners, cleanup_backend.as_ref());
                    cleanup_backend.flush_teardown();
                })
                .await
                .map_err(|error| format!("stale terminal cleanup failed: {error}"))?;
        }
        return Err(format!(
            "project changed while runtimes were recovering: {stale_project_id}"
        ));
    }

    if let Some(owners) = &owners {
        let failed_owned_ids = owners.release(&failed_terminal_ids);
        if !failed_owned_ids.is_empty() {
            let cleanup_backend = backend.clone();
            runtime
                .spawn_blocking(move || {
                    for terminal_id in failed_owned_ids {
                        cleanup_backend.kill(&terminal_id);
                    }
                    cleanup_backend.flush_teardown();
                })
                .await
                .map_err(|error| format!("partial terminal cleanup failed: {error}"))?;
        }
    }

    let mut errors = terminal_errors
        .into_iter()
        .map(|error| format!("terminal recovery failed: {error}"))
        .collect::<Vec<_>>();
    for snapshot in &quiesced.workspace {
        let active_service_names = quiesced
            .active_service_names
            .get(&snapshot.project_id)
            .map(Vec::as_slice)
            .unwrap_or_default();
        if let Err(error) = recover_project_services(
            &snapshot.project_id,
            active_service_names,
            workspace,
            service_manager,
            service_tick,
            runtime,
        )
        .await
        {
            errors.push(format!(
                "service recovery failed for {}: {error}",
                snapshot.project_id
            ));
        }
    }
    {
        let mut cx = DaemonWorkspaceCx::new(workspace_tick, hook_runner, hook_monitor);
        let mut workspace = workspace.lock();
        for snapshot in &quiesced.workspace {
            let expected_path = expected_paths
                .get(&snapshot.project_id)
                .ok_or_else(|| format!("missing recovery path: {}", snapshot.project_id))?;
            if !workspace.project_runtime_quiesce_is_current_at(snapshot, expected_path) {
                return Err(format!(
                    "project changed while services were recovering: {}",
                    snapshot.project_id
                ));
            }
        }
        for snapshot in &quiesced.workspace {
            workspace.finish_project_runtime_recovery(snapshot, &mut cx);
        }
    }
    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

struct PreparedServiceOwner {
    root_project_id: String,
    project_path: String,
    data_replacement_epoch: u64,
    service_state: ServiceProjectStateToken,
}

fn snapshot_service_owner(
    project_id: &str,
    workspace: &Arc<Mutex<Workspace>>,
    service_manager: &Arc<Mutex<ServiceManager>>,
) -> Option<PreparedServiceOwner> {
    let (root_project_id, project_path, data_replacement_epoch) = {
        let workspace = workspace.lock();
        workspace.project(project_id).map(|project| {
            (
                project.root_project_id().to_owned(),
                project.path.clone(),
                workspace.data_replacement_epoch(),
            )
        })
    }?;
    let service_state = service_manager.lock().project_state_token(project_id);
    Some(PreparedServiceOwner {
        root_project_id,
        project_path,
        data_replacement_epoch,
        service_state,
    })
}

fn service_owner_is_current(
    project_id: &str,
    owner: &PreparedServiceOwner,
    workspace: &Workspace,
    service_manager: &ServiceManager,
) -> bool {
    workspace.data_replacement_epoch() == owner.data_replacement_epoch
        && workspace
            .project(project_id)
            .is_some_and(|project| project.path == owner.project_path)
        && service_manager.is_project_state_token_current(project_id, &owner.service_state)
}

async fn prepare_services_off_reactor<Prepare>(
    owner: PreparedServiceOwner,
    runtime: &tokio::runtime::Handle,
    prepare: Prepare,
) -> Result<(PreparedServiceOwner, PreparedProjectConfig), String>
where
    Prepare: FnOnce(&str) -> PreparedProjectConfig + Send + 'static,
{
    let project_path = owner.project_path.clone();
    let prepared = runtime
        .spawn_blocking(move || prepare(&project_path))
        .await
        .map_err(|error| format!("service config preparation failed: {error}"))?;
    Ok((owner, prepared))
}

async fn reload_project_services_off_reactor_with_preparer<Prepare>(
    project_id: &str,
    workspace: &Arc<Mutex<Workspace>>,
    service_manager: &Arc<Mutex<ServiceManager>>,
    service_tick: &watch::Sender<u64>,
    runtime: &tokio::runtime::Handle,
    prepare: Prepare,
) -> CommandResult
where
    Prepare: FnOnce(&str) -> PreparedProjectConfig + Send + 'static,
{
    let Some(owner) = snapshot_service_owner(project_id, workspace, service_manager) else {
        return CommandResult::Err(format!("project not found: {project_id}"));
    };
    if service_manager.lock().project_path(project_id) != Some(&owner.project_path) {
        return CommandResult::Err(format!("project not found: {project_id}"));
    }
    let (owner, prepared) = match prepare_services_off_reactor(owner, runtime, prepare).await {
        Ok(prepared) => prepared,
        Err(error) => return CommandResult::Err(error),
    };

    let workspace = workspace.lock();
    let mut manager = service_manager.lock();
    if !service_owner_is_current(project_id, &owner, &workspace, &manager)
        || manager.project_path(project_id) != Some(&owner.project_path)
    {
        return CommandResult::Err(format!(
            "project changed while services were being prepared: {project_id}"
        ));
    }
    let reactor_ref = ServiceReactorRef::new(
        service_manager.clone(),
        runtime.clone(),
        service_tick.clone(),
    );
    let mut cx = reactor_ref.cx();
    let status = manager.reload_project_services_prepared(
        project_id,
        &owner.project_path,
        prepared,
        &mut cx,
    );
    manager.set_project_writeback_owner(
        project_id,
        &owner.project_path,
        owner.data_replacement_epoch,
    );
    match status {
        ServiceLoadStatus::Loaded => CommandResult::Ok(None),
        ServiceLoadStatus::Failed => CommandResult::Err(format!(
            "failed to reload services for project: {project_id}"
        )),
    }
}

async fn reload_project_services_off_reactor(
    project_id: &str,
    workspace: &Arc<Mutex<Workspace>>,
    service_manager: &Arc<Mutex<ServiceManager>>,
    service_tick: &watch::Sender<u64>,
    runtime: &tokio::runtime::Handle,
) -> CommandResult {
    reload_project_services_off_reactor_with_preparer(
        project_id,
        workspace,
        service_manager,
        service_tick,
        runtime,
        prepare_project_config,
    )
    .await
}

async fn recover_project_services_with_preparer<Prepare>(
    project_id: &str,
    active_service_names: &[String],
    workspace: &Arc<Mutex<Workspace>>,
    service_manager: &Arc<Mutex<ServiceManager>>,
    service_tick: &watch::Sender<u64>,
    runtime: &tokio::runtime::Handle,
    prepare: Prepare,
) -> Result<(), String>
where
    Prepare: FnOnce(&str) -> PreparedProjectConfig + Send + 'static,
{
    let owner = snapshot_service_owner(project_id, workspace, service_manager)
        .ok_or_else(|| format!("service recovery owner is unavailable: {project_id}"))?;
    if service_manager.lock().project_path(project_id).is_some() {
        return Err(format!(
            "service manager already owns project during recovery: {project_id}"
        ));
    }
    let (owner, prepared) = prepare_services_off_reactor(owner, runtime, prepare).await?;
    if matches!(prepared, PreparedProjectConfig::Missing) {
        return Err(format!(
            "project path is unavailable during service recovery: {}",
            owner.project_path
        ));
    }

    let workspace = workspace.lock();
    let mut manager = service_manager.lock();
    if !service_owner_is_current(project_id, &owner, &workspace, &manager)
        || manager.project_path(project_id).is_some()
    {
        return Err(format!("service recovery owner became stale: {project_id}"));
    }
    let reactor_ref = ServiceReactorRef::new(
        service_manager.clone(),
        runtime.clone(),
        service_tick.clone(),
    );
    let mut cx = reactor_ref.cx();
    manager.set_project_writeback_owner(
        project_id,
        &owner.project_path,
        owner.data_replacement_epoch,
    );
    // The old persistent sessions were intentionally killed before removal;
    // reconnecting their ids here would race their asynchronous teardown.
    let status = manager.load_project_services_prepared_without_auto_start(
        project_id,
        &owner.root_project_id,
        &owner.project_path,
        prepared,
        &mut cx,
    );
    if status == ServiceLoadStatus::Failed {
        return Err(format!(
            "failed to load recovered services for project: {project_id}"
        ));
    }
    for service_name in active_service_names {
        manager.start_service(project_id, service_name, &owner.project_path, &mut cx);
    }
    Ok(())
}

async fn recover_project_services(
    project_id: &str,
    active_service_names: &[String],
    workspace: &Arc<Mutex<Workspace>>,
    service_manager: &Arc<Mutex<ServiceManager>>,
    service_tick: &watch::Sender<u64>,
    runtime: &tokio::runtime::Handle,
) -> Result<(), String> {
    recover_project_services_with_preparer(
        project_id,
        active_service_names,
        workspace,
        service_manager,
        service_tick,
        runtime,
        prepare_project_config,
    )
    .await
}

fn recover_project_services_for_backend_migration(
    project_id: &str,
    workspace: &Arc<Mutex<Workspace>>,
    service_manager: &Arc<Mutex<ServiceManager>>,
    service_tick: &watch::Sender<u64>,
    runtime: &tokio::runtime::Handle,
) {
    let project_owner = {
        let workspace = workspace.lock();
        workspace.project(project_id).map(|project| {
            (
                project.root_project_id().to_owned(),
                project.path.clone(),
                workspace.data_replacement_epoch(),
            )
        })
    };
    let Some((root_project_id, project_path, data_replacement_epoch)) = project_owner else {
        return;
    };
    if !std::path::Path::new(&project_path).exists() {
        return;
    }
    let reactor_ref = ServiceReactorRef::new(
        service_manager.clone(),
        runtime.clone(),
        service_tick.clone(),
    );
    let mut manager = service_manager.lock();
    let mut cx = reactor_ref.cx();
    manager.set_project_writeback_owner(project_id, &project_path, data_replacement_epoch);
    manager.load_project_services_for_backend_migration(
        project_id,
        &root_project_id,
        &project_path,
        &mut cx,
    );
}

struct TerminalBackendMigrationGuard {
    workspace: Arc<Mutex<Workspace>>,
    workspace_tick: watch::Sender<u64>,
    hook_runner: Option<okena_hooks::HookRunner>,
    hook_monitor: Option<okena_hooks::HookMonitor>,
    migration: TerminalBackendMigration,
    active: bool,
}

impl TerminalBackendMigrationGuard {
    fn new(
        workspace: Arc<Mutex<Workspace>>,
        workspace_tick: watch::Sender<u64>,
        hook_runner: Option<okena_hooks::HookRunner>,
        hook_monitor: Option<okena_hooks::HookMonitor>,
        migration: TerminalBackendMigration,
    ) -> Self {
        Self {
            workspace,
            workspace_tick,
            hook_runner,
            hook_monitor,
            migration,
            active: true,
        }
    }

    fn release(&mut self) {
        if !self.active {
            return;
        }
        let mut cx =
            DaemonWorkspaceCx::new(&self.workspace_tick, &self.hook_runner, &self.hook_monitor);
        let mut workspace = self.workspace.lock();
        if workspace.terminal_backend_migration_epoch() == Some(self.migration.epoch) {
            if let Err(error) = workspace.restore_terminal_backend_migration_slots(&self.migration)
            {
                log::error!(
                    "failed to restore terminal ownership while releasing migration: {error}"
                );
            }
            workspace.finish_terminal_backend_migration(self.migration.epoch, &mut cx);
        }
        self.active = false;
    }

    fn finish(mut self) {
        self.release();
    }
}

struct BackendReconfigurationGuard {
    backend: Arc<dyn TerminalBackend>,
    active: bool,
}

impl BackendReconfigurationGuard {
    fn new(backend: Arc<dyn TerminalBackend>) -> Self {
        Self {
            backend,
            active: true,
        }
    }

    fn cancel(&mut self) {
        if self.active {
            self.backend.cancel_session_backend_reconfiguration();
            self.active = false;
        }
    }

    fn applied(mut self) {
        self.active = false;
    }
}

impl Drop for BackendReconfigurationGuard {
    fn drop(&mut self) {
        self.cancel();
    }
}

impl Drop for TerminalBackendMigrationGuard {
    fn drop(&mut self) {
        self.release();
    }
}

struct TerminalBackendRematerializationContext<'a> {
    workspace: &'a Arc<Mutex<Workspace>>,
    workspace_tick: &'a watch::Sender<u64>,
    hook_runner: &'a Option<okena_hooks::HookRunner>,
    hook_monitor: &'a Option<okena_hooks::HookMonitor>,
    backend: &'a Arc<dyn TerminalBackend>,
    terminals: &'a TerminalsRegistry,
    service_manager: &'a Arc<Mutex<ServiceManager>>,
    service_tick: &'a watch::Sender<u64>,
    runtime: &'a tokio::runtime::Handle,
    active_services: &'a HashMap<String, Vec<String>>,
}

fn rematerialize_terminal_backend_migration(
    migration: &TerminalBackendMigration,
    app_settings: &AppSettings,
    context: &TerminalBackendRematerializationContext<'_>,
) -> Result<(), String> {
    let mut errors = Vec::new();
    {
        let mut cx = DaemonWorkspaceCx::new(
            context.workspace_tick,
            context.hook_runner,
            context.hook_monitor,
        );
        let mut ws = context.workspace.lock();
        if let Err(error) = ws.restore_terminal_backend_migration_slots(migration) {
            errors.push(error);
        } else {
            for slot in &migration.ordinary_slots {
                if ensure_terminal(
                    &slot.terminal_id,
                    context.terminals,
                    context.backend.as_ref(),
                    &ws,
                    app_settings,
                )
                .is_none()
                {
                    errors.push(format!(
                        "failed to rematerialize terminal: {}",
                        slot.terminal_id
                    ));
                }
            }
            cx.notify();
        }
    }

    for project_id in &migration.project_ids {
        recover_project_services_for_backend_migration(
            project_id,
            context.workspace,
            context.service_manager,
            context.service_tick,
            context.runtime,
        );
    }

    let service_reactor = ServiceReactorRef::new(
        context.service_manager.clone(),
        context.runtime.clone(),
        context.service_tick.clone(),
    );
    let mut manager = context.service_manager.lock();
    let mut cx = service_reactor.cx();
    for (project_id, service_names) in context.active_services {
        for service_name in service_names {
            if let CommandResult::Err(error) =
                manager.start_service_action(project_id, service_name, &mut cx)
            {
                errors.push(error);
            }
        }
    }

    if errors.is_empty() {
        Ok(())
    } else {
        Err(errors.join("; "))
    }
}

#[allow(clippy::too_many_arguments)]
async fn set_settings_with_backend_migration(
    patch: serde_json::Value,
    daemon_config: &mut DaemonConfig,
    backend: &Arc<dyn TerminalBackend>,
    workspace: &Arc<Mutex<Workspace>>,
    workspace_tick: &watch::Sender<u64>,
    hook_runner: &Option<okena_hooks::HookRunner>,
    hook_monitor: &Option<okena_hooks::HookMonitor>,
    terminals: &TerminalsRegistry,
    service_manager: &Arc<Mutex<ServiceManager>>,
    service_tick: &watch::Sender<u64>,
    runtime: &tokio::runtime::Handle,
    deadlines: &SoftCloseDeadlines,
) -> SettingsUpdateOutcome {
    let new_settings = match daemon_config.preview_settings(patch) {
        Ok(settings) => settings,
        Err(error) => return SettingsUpdateOutcome::uncommitted(CommandResult::Err(error)),
    };
    let old_settings = daemon_config
        .preview_settings(serde_json::json!({}))
        .expect(
            "the current in-memory settings were already validated during daemon initialization",
        );
    if new_settings.session_backend == old_settings.session_backend {
        return SettingsUpdateOutcome::from_store_result(
            daemon_config.store_prevalidated_settings(&new_settings),
        );
    }
    if !backend.supports_session_backend_reconfiguration() {
        return SettingsUpdateOutcome::uncommitted(CommandResult::Err(
            "terminal backend does not support live session route changes".to_string(),
        ));
    }

    if let Err(error) = backend.begin_session_backend_reconfiguration() {
        return SettingsUpdateOutcome::uncommitted(CommandResult::Err(format!(
            "failed to begin terminal backend migration: {error}"
        )));
    }
    let mut backend_guard = BackendReconfigurationGuard::new(backend.clone());

    let mut migration = {
        let mut ws = workspace.lock();
        match ws.begin_terminal_backend_migration(
            old_settings.session_backend,
            &old_settings.default_shell,
        ) {
            Ok(migration) => migration,
            Err(error) => {
                backend_guard.cancel();
                return SettingsUpdateOutcome::uncommitted(CommandResult::Err(error));
            }
        }
    };
    let guard = TerminalBackendMigrationGuard::new(
        workspace.clone(),
        workspace_tick.clone(),
        hook_runner.clone(),
        hook_monitor.clone(),
        migration.clone(),
    );

    let service_reactor = ServiceReactorRef::new(
        service_manager.clone(),
        runtime.clone(),
        service_tick.clone(),
    );
    let mut active_services = HashMap::new();
    {
        let mut manager = service_manager.lock();
        let mut cx = service_reactor.cx();
        for project_id in &migration.project_ids {
            active_services.insert(
                project_id.clone(),
                manager.active_okena_service_names(project_id),
            );
            migration.teardown_sessions.extend(
                manager
                    .unload_project_services_for_backend_migration(project_id, &mut cx)
                    .into_iter()
                    .map(TerminalSessionTeardown::host),
            );
        }
    }
    let rematerialization_context = TerminalBackendRematerializationContext {
        workspace,
        workspace_tick,
        hook_runner,
        hook_monitor,
        backend,
        terminals,
        service_manager,
        service_tick,
        runtime,
        active_services: &active_services,
    };

    let registry_ids: Vec<String> = terminals.lock().keys().cloned().collect();
    migration.teardown_sessions.extend(
        registry_ids
            .iter()
            .cloned()
            .map(TerminalSessionTeardown::host),
    );
    migration
        .teardown_sessions
        .sort_by(|a, b| a.terminal_id.cmp(&b.terminal_id));
    migration
        .teardown_sessions
        .dedup_by(|a, b| a.terminal_id == b.terminal_id);
    {
        let mut deadlines = deadlines.lock();
        let mut registry = terminals.lock();
        for teardown in &migration.teardown_sessions {
            deadlines.remove(&teardown.terminal_id);
            registry.remove(&teardown.terminal_id);
        }
    }
    if let Some(monitor) = hook_monitor {
        for terminal_id in &migration.hook_terminal_ids {
            monitor.cancel_by_terminal_id(terminal_id);
        }
    }

    let teardown_backend = backend.clone();
    let teardown_sessions = migration.teardown_sessions.clone();
    let teardown_result = runtime
        .spawn_blocking(move || {
            for teardown in &teardown_sessions {
                teardown_backend.kill_session(teardown);
            }
            teardown_backend.flush_teardown();
            teardown_backend.ensure_session_backend_reconfigurable()
        })
        .await;
    let teardown_result = match teardown_result {
        Ok(result) => result.map_err(|error| error.to_string()),
        Err(error) => Err(format!("terminal teardown task failed: {error}")),
    };
    if let Err(error) = teardown_result {
        backend_guard.cancel();
        let recovery = rematerialize_terminal_backend_migration(
            &migration,
            &old_settings,
            &rematerialization_context,
        );
        guard.finish();
        return SettingsUpdateOutcome::uncommitted(CommandResult::Err(match recovery {
            Ok(()) => error,
            Err(recovery_error) => format!("{error}; rollback failed: {recovery_error}"),
        }));
    }

    let store_result = daemon_config.store_prevalidated_settings(&new_settings);
    if let CommandResult::Err(error) = store_result {
        backend_guard.cancel();
        let recovery = rematerialize_terminal_backend_migration(
            &migration,
            &old_settings,
            &rematerialization_context,
        );
        guard.finish();
        return SettingsUpdateOutcome::uncommitted(CommandResult::Err(match recovery {
            Ok(()) => error,
            Err(recovery_error) => format!("{error}; rollback failed: {recovery_error}"),
        }));
    }

    if let Err(error) = backend.apply_session_backend(new_settings.session_backend) {
        backend_guard.cancel();
        let restore_settings = daemon_config.store_prevalidated_settings(&old_settings);
        let recovery = rematerialize_terminal_backend_migration(
            &migration,
            &old_settings,
            &rematerialization_context,
        );
        guard.finish();
        let mut failures = vec![format!("failed to switch terminal backend: {error}")];
        if let CommandResult::Err(error) = restore_settings {
            failures.push(format!("settings rollback failed: {error}"));
        }
        if let Err(error) = recovery {
            failures.push(format!("terminal rollback failed: {error}"));
        }
        return SettingsUpdateOutcome::uncommitted(CommandResult::Err(failures.join("; ")));
    }
    backend_guard.applied();

    let recovery = rematerialize_terminal_backend_migration(
        &migration,
        &new_settings,
        &rematerialization_context,
    );
    guard.finish();
    let result = match recovery {
        Ok(()) => store_result,
        Err(error) => CommandResult::Err(format!(
            "settings changed, but terminal rematerialization failed: {error}"
        )),
    };
    SettingsUpdateOutcome {
        result,
        committed: true,
    }
}

fn apply_deferred_hook_actions(
    ws: &mut Workspace,
    project_id: &str,
    outcome: okena_hooks::HookActionOutcome,
    backend: &dyn TerminalBackend,
    terminals: &TerminalsRegistry,
    settings: &AppSettings,
    cx: &mut impl WorkspaceCx,
) -> okena_app_core::workspace::actions::execute::ActionResult {
    let (terminal_actions, hook_results) = outcome;
    let needs_materialization = !terminal_actions.is_empty();
    ws.register_hook_results(hook_results, cx);
    for (command, env) in terminal_actions {
        ws.add_terminal_with_command(project_id, &command, &env, cx);
    }
    if needs_materialization {
        spawn_uninitialized_terminals(ws, project_id, backend, terminals, settings, None, cx)
    } else {
        okena_app_core::workspace::actions::execute::ActionResult::Ok(None)
    }
}

/// Synchronous phase 1 of a direct worktree removal: validate, snapshot the
/// removal plan, and claim the project. Runs on the command loop so the claim is
/// in place before the operation detaches (see [`claim_owned_project_operation`]).
fn claim_worktree_removal(
    project_id: &str,
    global_hooks: &okena_workspace::persistence::HooksConfig,
    workspace: &Arc<Mutex<Workspace>>,
    workspace_tick: &watch::Sender<u64>,
    hook_runner: &Option<okena_hooks::HookRunner>,
    hook_monitor: &Option<okena_hooks::HookMonitor>,
) -> Result<(WorktreeRemovalPlan, String), String> {
    let mut cx = DaemonWorkspaceCx::new(workspace_tick, hook_runner, hook_monitor);
    let mut ws = workspace.lock();
    claim_owned_project_operation(&mut ws, project_id)?;
    let project_path = ws.project(project_id).map(|project| project.path.clone());
    match (
        ws.begin_worktree_removal(project_id, global_hooks, &mut cx),
        project_path,
    ) {
        (Ok(plan), Some(project_path)) => Ok((plan, project_path)),
        (Err(error), _) => {
            ws.finish_closing_project(project_id);
            Err(error)
        }
        (Ok(_), None) => {
            ws.finish_closing_project(project_id);
            Err(format!("project not found: {project_id}"))
        }
    }
}

/// Claim + run in one call. The loop splits the two around its detach point, so
/// this is the direct-call entry the removal tests drive.
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn remove_worktree_project_off_reactor_with<Inspect, Remove>(
    project_id: String,
    force: bool,
    global_hooks: okena_workspace::persistence::HooksConfig,
    workspace: &Arc<Mutex<Workspace>>,
    workspace_tick: &watch::Sender<u64>,
    hook_runner: &Option<okena_hooks::HookRunner>,
    hook_monitor: &Option<okena_hooks::HookMonitor>,
    focus_manager: &mut FocusManager,
    backend: &Arc<dyn TerminalBackend>,
    terminals: &TerminalsRegistry,
    settings: &AppSettings,
    service_manager: &Arc<Mutex<ServiceManager>>,
    service_tick: &watch::Sender<u64>,
    deadlines: &SoftCloseDeadlines,
    runtime: &tokio::runtime::Handle,
    inspect_compose_containers: Inspect,
    remove: Remove,
) -> CommandResult
where
    Inspect: FnOnce(Vec<PathBuf>) -> Result<(), String> + Send + 'static,
    Remove: FnOnce(&WorktreeRemovalPlan, bool) -> Result<(), String> + Send + 'static,
{
    let (plan, project_path) = match claim_worktree_removal(
        &project_id,
        &global_hooks,
        workspace,
        workspace_tick,
        hook_runner,
        hook_monitor,
    ) {
        Ok(claimed) => claimed,
        Err(error) => return CommandResult::Err(error),
    };
    run_worktree_removal_plan(
        plan,
        project_path,
        force,
        global_hooks,
        workspace,
        workspace_tick,
        hook_runner,
        hook_monitor,
        focus_manager,
        backend,
        terminals,
        settings,
        service_manager,
        service_tick,
        deadlines,
        runtime,
        inspect_compose_containers,
        remove,
    )
    .await
}

/// Everything a worktree removal does once its plan exists: preflight, quiesce
/// the project's runtimes, run the close hooks and the deletion off the reactor,
/// then finalize state — restoring the quiesced runtimes on any failure.
///
/// Split out of [`remove_worktree_project_off_reactor_with`] so the force-remove
/// path, whose plan comes from `begin_orphaned_worktree_removal` instead, gets
/// the same teardown and recovery rather than a parallel copy of it.
#[allow(clippy::too_many_arguments)]
async fn run_worktree_removal_plan<Inspect, Remove>(
    plan: WorktreeRemovalPlan,
    project_path: String,
    force: bool,
    global_hooks: okena_workspace::persistence::HooksConfig,
    workspace: &Arc<Mutex<Workspace>>,
    workspace_tick: &watch::Sender<u64>,
    hook_runner: &Option<okena_hooks::HookRunner>,
    hook_monitor: &Option<okena_hooks::HookMonitor>,
    focus_manager: &mut FocusManager,
    backend: &Arc<dyn TerminalBackend>,
    terminals: &TerminalsRegistry,
    settings: &AppSettings,
    service_manager: &Arc<Mutex<ServiceManager>>,
    service_tick: &watch::Sender<u64>,
    deadlines: &SoftCloseDeadlines,
    runtime: &tokio::runtime::Handle,
    inspect_compose_containers: Inspect,
    remove: Remove,
) -> CommandResult
where
    Inspect: FnOnce(Vec<PathBuf>) -> Result<(), String> + Send + 'static,
    Remove: FnOnce(&WorktreeRemovalPlan, bool) -> Result<(), String> + Send + 'static,
{
    let project_id = plan.project_id.clone();
    let preflight_plan = plan.clone();
    match runtime
        .spawn_blocking(move || preflight_plan.preflight_remove(force))
        .await
    {
        Ok(Ok(())) => {}
        Ok(Err(error)) => {
            release_owned_project_claim(workspace, &project_id);
            return CommandResult::Err(error);
        }
        Err(error) => {
            release_owned_project_claim(workspace, &project_id);
            return CommandResult::Err(format!("worktree removal preflight failed: {error}"));
        }
    }
    let safety_targets = {
        let manager = service_manager.lock();
        physical_project_safety_targets(
            &[(project_id.clone(), project_path)],
            vec![plan.worktree_path().to_path_buf()],
            &manager,
        )
    };
    if let Err(error) = preflight_physical_project_change(
        &safety_targets,
        service_manager,
        runtime,
        inspect_compose_containers,
    )
    .await
    {
        release_owned_project_claim(workspace, &project_id);
        return CommandResult::Err(error);
    }
    release_owned_project_claim(workspace, &project_id);
    let quiesced = match begin_project_runtimes_quiesce(
        std::slice::from_ref(&project_id),
        false,
        &safety_targets,
        workspace,
        workspace_tick,
        hook_runner,
        hook_monitor,
        settings,
        service_manager,
        service_tick,
        runtime,
        terminals,
        deadlines,
    ) {
        Ok(quiesced) => quiesced,
        Err(error) => return CommandResult::Err(error),
    };
    if let Err(error) = flush_project_runtime_teardown(&quiesced.workspace, backend, runtime).await
    {
        let expected_paths = quiesced
            .workspace
            .iter()
            .map(|snapshot| (snapshot.project_id.clone(), snapshot.project_path.clone()))
            .collect();
        let recovery = recover_quiesced_project_runtime(
            &quiesced,
            &expected_paths,
            workspace,
            workspace_tick,
            hook_runner,
            hook_monitor,
            settings,
            backend,
            terminals,
            service_manager,
            service_tick,
            runtime,
        )
        .await;
        return CommandResult::Err(match recovery {
            Ok(()) => error,
            Err(recovery_error) => format!("{error}; recovery failed: {recovery_error}"),
        });
    }

    let blocking_hooks = global_hooks.clone();
    let blocking_monitor = hook_monitor.clone();
    let outcome = runtime
        .spawn_blocking(move || {
            plan.fire_close_hooks_headless(&blocking_hooks, blocking_monitor.as_ref());
            let result = remove(&plan, force);
            (plan, result)
        })
        .await;

    let (plan, removal) = match outcome {
        Ok(outcome) => outcome,
        Err(error) => {
            let error = format!("worktree removal task failed: {error}");
            let expected_paths = quiesced
                .workspace
                .iter()
                .map(|snapshot| (snapshot.project_id.clone(), snapshot.project_path.clone()))
                .collect();
            let recovery = recover_quiesced_project_runtime(
                &quiesced,
                &expected_paths,
                workspace,
                workspace_tick,
                hook_runner,
                hook_monitor,
                settings,
                backend,
                terminals,
                service_manager,
                service_tick,
                runtime,
            )
            .await;
            return CommandResult::Err(match recovery {
                Ok(()) => error,
                Err(recovery_error) => format!("{error}; recovery failed: {recovery_error}"),
            });
        }
    };
    if let Err(error) = removal {
        let expected_paths = quiesced
            .workspace
            .iter()
            .map(|snapshot| (snapshot.project_id.clone(), snapshot.project_path.clone()))
            .collect();
        let recovery = recover_quiesced_project_runtime(
            &quiesced,
            &expected_paths,
            workspace,
            workspace_tick,
            hook_runner,
            hook_monitor,
            settings,
            backend,
            terminals,
            service_manager,
            service_tick,
            runtime,
        )
        .await;
        return CommandResult::Err(match recovery {
            Ok(()) => error,
            Err(recovery_error) => format!("{error}; recovery failed: {recovery_error}"),
        });
    }

    let terminal_ids = {
        let mut cx = DaemonWorkspaceCx::new(workspace_tick, hook_runner, hook_monitor);
        let mut workspace = workspace.lock();
        let Some(snapshot) = quiesced.workspace.first() else {
            return CommandResult::Err("worktree removal lost its runtime owner".to_string());
        };
        if !workspace.project_runtime_quiesce_is_current(snapshot) {
            return CommandResult::Err(format!(
                "workspace changed while worktree was being removed: {project_id}"
            ));
        }
        workspace.finish_worktree_removal(focus_manager, &plan, &global_hooks, &mut cx);
        workspace.drain_pending_terminal_kills()
    };
    for terminal_id in terminal_ids {
        backend.kill(&terminal_id);
        terminals.lock().remove(&terminal_id);
    }
    CommandResult::Ok(None)
}

/// What [`claim_project_directory_rename`] snapshots under its single lock.
struct ClaimedDirectoryRename {
    workspace_data: okena_state::WorkspaceData,
    owner_epoch: u64,
    old_path: PathBuf,
    new_path: PathBuf,
}

/// Synchronous phase 1 of a directory rename: validate, snapshot the planning
/// inputs, and claim the project. Runs on the command loop so the claim is in
/// place before the operation detaches (see [`claim_owned_project_operation`]).
fn claim_project_directory_rename(
    project_id: &str,
    new_name: &str,
    workspace: &Arc<Mutex<Workspace>>,
) -> Result<ClaimedDirectoryRename, String> {
    let mut ws = workspace.lock();
    claim_owned_project_operation(&mut ws, project_id)?;
    let claimed = (|| {
        let Some(project) = ws.project(project_id) else {
            return Err(format!("project not found: {project_id}"));
        };
        let old_path = std::path::PathBuf::from(&project.path);
        let Some(parent) = old_path.parent() else {
            return Err("cannot determine parent directory".to_string());
        };
        Ok(ClaimedDirectoryRename {
            new_path: parent.join(new_name),
            workspace_data: ws.data().clone(),
            owner_epoch: ws.data_replacement_epoch(),
            old_path,
        })
    })();
    if claimed.is_err() {
        ws.finish_closing_project(project_id);
    }
    claimed
}

/// Claim + run in one call, as [`remove_worktree_project_off_reactor_with`].
#[cfg(test)]
#[allow(clippy::too_many_arguments)]
async fn rename_project_directory_off_reactor_with<Inspect, Move>(
    project_id: String,
    new_name: String,
    workspace: &Arc<Mutex<Workspace>>,
    workspace_tick: &watch::Sender<u64>,
    hook_runner: &Option<okena_hooks::HookRunner>,
    hook_monitor: &Option<okena_hooks::HookMonitor>,
    backend: &Arc<dyn TerminalBackend>,
    terminals: &TerminalsRegistry,
    settings: &AppSettings,
    service_manager: &Arc<Mutex<ServiceManager>>,
    service_tick: &watch::Sender<u64>,
    deadlines: &SoftCloseDeadlines,
    runtime: &tokio::runtime::Handle,
    inspect_compose_containers: Inspect,
    move_directory: Move,
) -> CommandResult
where
    Inspect: FnOnce(Vec<PathBuf>) -> Result<(), String> + Send + 'static,
    Move: FnOnce(
            &ProjectDirectoryRenamePlan,
        )
            -> Result<okena_workspace::actions::project::ProjectDirectoryRenameResult, String>
        + Send
        + 'static,
{
    let claimed = match claim_project_directory_rename(&project_id, &new_name, workspace) {
        Ok(claimed) => claimed,
        Err(error) => return CommandResult::Err(error),
    };
    run_project_directory_rename(
        claimed,
        project_id,
        new_name,
        workspace,
        workspace_tick,
        hook_runner,
        hook_monitor,
        backend,
        terminals,
        settings,
        service_manager,
        service_tick,
        deadlines,
        runtime,
        inspect_compose_containers,
        move_directory,
    )
    .await
}

/// Everything a directory rename does once it owns its claim: plan off the
/// reactor, preflight, quiesce, move the directory, then retarget state.
#[allow(clippy::too_many_arguments)]
async fn run_project_directory_rename<Inspect, Move>(
    claimed: ClaimedDirectoryRename,
    project_id: String,
    new_name: String,
    workspace: &Arc<Mutex<Workspace>>,
    workspace_tick: &watch::Sender<u64>,
    hook_runner: &Option<okena_hooks::HookRunner>,
    hook_monitor: &Option<okena_hooks::HookMonitor>,
    backend: &Arc<dyn TerminalBackend>,
    terminals: &TerminalsRegistry,
    settings: &AppSettings,
    service_manager: &Arc<Mutex<ServiceManager>>,
    service_tick: &watch::Sender<u64>,
    deadlines: &SoftCloseDeadlines,
    runtime: &tokio::runtime::Handle,
    inspect_compose_containers: Inspect,
    move_directory: Move,
) -> CommandResult
where
    Inspect: FnOnce(Vec<PathBuf>) -> Result<(), String> + Send + 'static,
    Move: FnOnce(
            &ProjectDirectoryRenamePlan,
        )
            -> Result<okena_workspace::actions::project::ProjectDirectoryRenameResult, String>
        + Send
        + 'static,
{
    let ClaimedDirectoryRename {
        workspace_data,
        owner_epoch,
        old_path,
        new_path,
    } = claimed;
    let plan_project_id = project_id.clone();
    let plan_new_name = new_name.clone();
    let plan_new_path = new_path.to_string_lossy().into_owned();
    let plan = match runtime
        .spawn_blocking(move || {
            let active_projects: Vec<(String, bool, bool)> = workspace_data
                .projects
                .iter()
                .map(|project| (project.id.clone(), project.is_creating, project.is_closing))
                .collect();
            let mut planning_workspace = Workspace::new(workspace_data);
            for (project_id, is_creating, is_closing) in active_projects {
                if is_creating {
                    planning_workspace.mark_creating_project(&project_id);
                }
                if is_closing {
                    planning_workspace.mark_closing_project_authoritative(&project_id);
                }
            }
            planning_workspace.prepare_project_directory_rename(
                &plan_project_id,
                plan_new_path,
                plan_new_name,
            )
        })
        .await
    {
        Ok(Ok(plan)) => plan,
        Ok(Err(error)) => {
            release_owned_project_claim(workspace, &project_id);
            return CommandResult::Err(error);
        }
        Err(error) => {
            release_owned_project_claim(workspace, &project_id);
            return CommandResult::Err(format!("directory rename preparation failed: {error}"));
        }
    };

    {
        let ws = workspace.lock();
        if ws.data_replacement_epoch() != owner_epoch
            || ws
                .project(&project_id)
                .is_none_or(|project| std::path::Path::new(&project.path) != old_path)
        {
            drop(ws);
            release_owned_project_claim(workspace, &project_id);
            return CommandResult::Err(format!(
                "project changed while its directory rename was being prepared: {project_id}"
            ));
        }
    }
    let affected_project_ids = plan
        .affected_project_ids()
        .map(str::to_string)
        .collect::<Vec<_>>();
    let affected_project_paths = plan
        .affected_translations()
        .iter()
        .map(|translation| {
            (
                translation.project_id().to_string(),
                translation.old_path().to_string(),
            )
        })
        .collect::<Vec<_>>();
    let safety_targets = {
        let manager = service_manager.lock();
        physical_project_safety_targets(
            &affected_project_paths,
            vec![plan.old_path().to_path_buf()],
            &manager,
        )
    };
    if let Err(error) = preflight_physical_project_change(
        &safety_targets,
        service_manager,
        runtime,
        inspect_compose_containers,
    )
    .await
    {
        release_owned_project_claim(workspace, &project_id);
        return CommandResult::Err(error);
    }
    release_owned_project_claim(workspace, &project_id);
    let quiesced = match begin_project_runtimes_quiesce(
        &affected_project_ids,
        true,
        &safety_targets,
        workspace,
        workspace_tick,
        hook_runner,
        hook_monitor,
        settings,
        service_manager,
        service_tick,
        runtime,
        terminals,
        deadlines,
    ) {
        Ok(quiesced) => quiesced,
        Err(error) => return CommandResult::Err(error),
    };
    if let Err(error) = flush_project_runtime_teardown(&quiesced.workspace, backend, runtime).await
    {
        let expected_paths = quiesced
            .workspace
            .iter()
            .map(|snapshot| (snapshot.project_id.clone(), snapshot.project_path.clone()))
            .collect();
        let recovery = recover_quiesced_project_runtime(
            &quiesced,
            &expected_paths,
            workspace,
            workspace_tick,
            hook_runner,
            hook_monitor,
            settings,
            backend,
            terminals,
            service_manager,
            service_tick,
            runtime,
        )
        .await;
        return CommandResult::Err(match recovery {
            Ok(()) => error,
            Err(recovery_error) => format!("{error}; recovery failed: {recovery_error}"),
        });
    }

    let moved = {
        let plan = plan.clone();
        runtime
            .spawn_blocking(move || move_directory(&plan).map(|result| (plan, result)))
            .await
    };
    let (plan, move_result) = match moved {
        Ok(Ok(moved)) => moved,
        Ok(Err(error)) => {
            let expected_paths = quiesced
                .workspace
                .iter()
                .map(|snapshot| (snapshot.project_id.clone(), snapshot.project_path.clone()))
                .collect();
            let recovery = recover_quiesced_project_runtime(
                &quiesced,
                &expected_paths,
                workspace,
                workspace_tick,
                hook_runner,
                hook_monitor,
                settings,
                backend,
                terminals,
                service_manager,
                service_tick,
                runtime,
            )
            .await;
            return CommandResult::Err(match recovery {
                Ok(()) => error,
                Err(recovery_error) => format!("{error}; recovery failed: {recovery_error}"),
            });
        }
        Err(error) => {
            let error = format!("directory rename task failed: {error}");
            let expected_paths = quiesced
                .workspace
                .iter()
                .map(|snapshot| (snapshot.project_id.clone(), snapshot.project_path.clone()))
                .collect();
            let recovery = recover_quiesced_project_runtime(
                &quiesced,
                &expected_paths,
                workspace,
                workspace_tick,
                hook_runner,
                hook_monitor,
                settings,
                backend,
                terminals,
                service_manager,
                service_tick,
                runtime,
            )
            .await;
            return CommandResult::Err(match recovery {
                Ok(()) => error,
                Err(recovery_error) => format!("{error}; recovery failed: {recovery_error}"),
            });
        }
    };

    let expected_paths = {
        let mut cx = DaemonWorkspaceCx::new(workspace_tick, hook_runner, hook_monitor);
        let mut workspace = workspace.lock();
        for snapshot in &quiesced.workspace {
            if !workspace.project_runtime_quiesce_is_current(snapshot) {
                return CommandResult::Err(format!(
                    "workspace changed while project directory was being renamed: {}",
                    snapshot.project_id
                ));
            }
        }
        if let Err(error) = workspace.finish_project_directory_rename(&plan, move_result, &mut cx) {
            return CommandResult::Err(error);
        }
        plan.affected_translations()
            .iter()
            .map(|translation| {
                (
                    translation.project_id().to_string(),
                    translation.new_path().to_string(),
                )
            })
            .collect::<HashMap<_, _>>()
    };
    let recovery = recover_quiesced_project_runtime(
        &quiesced,
        &expected_paths,
        workspace,
        workspace_tick,
        hook_runner,
        hook_monitor,
        settings,
        backend,
        terminals,
        service_manager,
        service_tick,
        runtime,
    )
    .await;
    match recovery {
        Ok(()) => CommandResult::Ok(None),
        Err(error) => CommandResult::Err(format!("directory renamed, but {error}")),
    }
}

/// Run physical worktree removal off the reactor while the daemon keeps the
/// authoritative project row in `is_closing` state. State is deleted only after
/// Git confirms the checkout is gone; failures restore normal terminal slots.
///
/// `extra_teardown_terminal_ids` names terminals inside the checkout that the
/// caller already killed and the project row therefore no longer lists (a
/// completed before-remove hook shell); they are verified as released alongside
/// the project's own terminals before anything is deleted.
#[allow(clippy::too_many_arguments)]
pub(crate) fn spawn_background_worktree_removal(
    plan: WorktreeRemovalPlan,
    operation_epoch: u64,
    did_stash: bool,
    delete_branch: bool,
    extra_teardown_terminal_ids: &[String],
    global_hooks: &okena_workspace::persistence::HooksConfig,
    workspace: &Arc<Mutex<Workspace>>,
    workspace_tick: &watch::Sender<u64>,
    hook_runner: &Option<okena_hooks::HookRunner>,
    hook_monitor: &Option<okena_hooks::HookMonitor>,
    backend: &Arc<dyn TerminalBackend>,
    terminals: &TerminalsRegistry,
    settings: &Arc<Mutex<AppSettings>>,
    service_manager: &Arc<Mutex<ServiceManager>>,
    service_tick: &watch::Sender<u64>,
    runtime: &tokio::runtime::Handle,
) -> CommandResult {
    let terminal_ids = {
        let mut cx = DaemonWorkspaceCx::new(workspace_tick, hook_runner, hook_monitor);
        let mut ws = workspace.lock();
        match ws.prepare_background_worktree_removal(&plan.project_id, &mut cx) {
            Ok(ids) => ids,
            Err(error) => return CommandResult::Err(error),
        }
    };
    // ServiceManager owns restart-on-crash. Unload before killing project PTYs
    // so their exit events cannot schedule replacement services mid-removal.
    let active_service_names = unload_project_services_for_background_removal(
        &plan.project_id,
        service_manager,
        service_tick,
        runtime,
    );
    for id in &terminal_ids {
        backend.kill(id);
        terminals.lock().remove(id);
    }
    // Every terminal whose CWD is inside the checkout, including any the caller
    // already tore down (a keep-alive before-remove hook shell), must be
    // verified as released before the directory is deleted.
    let mut teardown_terminal_ids = terminal_ids;
    teardown_terminal_ids.extend(extra_teardown_terminal_ids.iter().cloned());

    let workspace = workspace.clone();
    let workspace_tick = workspace_tick.clone();
    let hook_runner = hook_runner.clone();
    let hook_monitor = hook_monitor.clone();
    let global_hooks = global_hooks.clone();
    let backend = backend.clone();
    let terminals = terminals.clone();
    let settings = settings.clone();
    let service_manager = service_manager.clone();
    let service_tick = service_tick.clone();
    let runtime = runtime.clone();
    tokio::task::spawn_local(async move {
        let task_project_id = plan.project_id.clone();
        let global_hooks_blocking = global_hooks.clone();
        let monitor = hook_monitor.clone();
        let teardown_backend = backend.clone();
        let outcome = tokio::task::spawn_blocking(move || {
            // `kill` is asynchronous for local PTYs. Do not race destructive
            // removal with a process that may still own the checkout CWD: a
            // bounded failure restores the project instead of deleting it.
            if let Err(error) = teardown_backend
                .flush_teardown_with_timeout(Duration::from_secs(5), &teardown_terminal_ids)
            {
                return (
                    plan,
                    Err(format!(
                        "terminal teardown did not release the worktree: {error}; checkout preserved"
                    )),
                    None,
                    None,
                );
            }
            let worktree_path = plan.worktree_path.clone();
            // force_remove = is_dirty && !did_stash — same condition the sync
            // close_worktree path uses to fire the dirty-close safety net. Runs
            // before close hooks and removal, matching the canonical sync flow.
            let dirty_hook = if !did_stash && okena_git::has_uncommitted_changes(&worktree_path) {
                Some(plan.fire_on_dirty_close_headless(&global_hooks_blocking, monitor.as_ref()))
            } else {
                None
            };
            plan.fire_close_hooks_headless(&global_hooks_blocking, monitor.as_ref());
            let removal = if did_stash && okena_git::has_uncommitted_changes(&worktree_path) {
                Err(
                    "checkout became dirty after stash; preserved it instead of removing it"
                        .to_string(),
                )
            } else {
                plan.remove_fast().map_err(|error| error.to_string())
            };
            let surviving_branch = if delete_branch && removal.is_ok() {
                okena_workspace::actions::worktree::delete_closed_worktree_branch(
                    &plan.main_repo_path,
                    plan.branch(),
                )
                .err()
                .map(|error| (plan.branch().to_string(), error))
            } else {
                None
            };
            (plan, removal, dirty_hook, surviving_branch)
        })
        .await;
        match outcome {
            Ok((plan, removal, dirty_hook, surviving_branch)) => {
                if let Some(Err(error)) = dirty_hook {
                    log::error!(
                        "worktree-close: dirty-close hook failed for {}: {error}",
                        plan.project_id
                    );
                }
                if let Some((branch, error)) = surviving_branch
                    && let Some(hm) = &hook_monitor
                {
                    hm.push_toast(okena_workspace::actions::worktree::surviving_branch_toast(
                        &branch, &error,
                    ));
                }
                match removal {
                    Ok(()) => {
                        let mut cx =
                            DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
                        let mut ws = workspace.lock();
                        if ws.data_replacement_epoch() != operation_epoch {
                            log::info!(
                                "worktree-close: ignoring stale completion for {}",
                                plan.project_id
                            );
                            return;
                        }
                        let mut focus_manager = FocusManager::new();
                        ws.finish_worktree_removal(
                            &mut focus_manager,
                            &plan,
                            &global_hooks,
                            &mut cx,
                        );
                        for id in ws.drain_pending_terminal_kills() {
                            backend.kill(&id);
                            terminals.lock().remove(&id);
                        }
                    }
                    Err(e) => {
                        log::error!(
                            "worktree-close: git removal failed for {}: {e}",
                            plan.project_id
                        );
                        let app_settings = settings.lock().clone();
                        {
                            let mut cx = DaemonWorkspaceCx::new(
                                &workspace_tick,
                                &hook_runner,
                                &hook_monitor,
                            );
                            let mut ws = workspace.lock();
                            if ws.data_replacement_epoch() != operation_epoch {
                                log::info!(
                                    "worktree-close: ignoring stale failure for {}",
                                    plan.project_id
                                );
                                return;
                            }
                            if let okena_app_core::workspace::actions::execute::ActionResult::Err(
                                spawn_error,
                            ) = spawn_uninitialized_terminals(
                                &mut ws,
                                &plan.project_id,
                                backend.as_ref(),
                                &terminals,
                                &app_settings,
                                None,
                                &mut cx,
                            ) {
                                log::error!(
                                    "worktree-close: failed to restore terminals for {}: {spawn_error}",
                                    plan.project_id
                                );
                            }
                            if let Some(hm) = &hook_monitor {
                                hm.push_toast(okena_state::Toast::error(format!(
                                    "Worktree checkout could not be removed and remains open at {}: {e}",
                                    plan.worktree_path.display()
                                )));
                            }
                        }
                        if let Err(error) = recover_project_services(
                            &plan.project_id,
                            &active_service_names,
                            &workspace,
                            &service_manager,
                            &service_tick,
                            &runtime,
                        )
                        .await
                        {
                            log::error!(
                                "worktree-close: failed to recover services for {}: {error}",
                                plan.project_id
                            );
                        }
                        let mut cx =
                            DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
                        let mut ws = workspace.lock();
                        if ws.data_replacement_epoch() == operation_epoch {
                            ws.finish_closing_project(&plan.project_id);
                            cx.notify();
                        }
                    }
                }
            }
            Err(e) => {
                log::error!("worktree-close: removal task failed: {e}");
                let app_settings = settings.lock().clone();
                {
                    let mut cx =
                        DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
                    let mut ws = workspace.lock();
                    if ws.data_replacement_epoch() != operation_epoch {
                        log::info!(
                            "worktree-close: ignoring stale task failure for {task_project_id}"
                        );
                        return;
                    }
                    if let okena_app_core::workspace::actions::execute::ActionResult::Err(
                        spawn_error,
                    ) = spawn_uninitialized_terminals(
                        &mut ws,
                        &task_project_id,
                        backend.as_ref(),
                        &terminals,
                        &app_settings,
                        None,
                        &mut cx,
                    ) {
                        log::error!(
                            "worktree-close: failed to restore terminals for {task_project_id}: {spawn_error}"
                        );
                    }
                }
                if let Err(error) = recover_project_services(
                    &task_project_id,
                    &active_service_names,
                    &workspace,
                    &service_manager,
                    &service_tick,
                    &runtime,
                )
                .await
                {
                    log::error!(
                        "worktree-close: failed to recover services for {task_project_id}: {error}"
                    );
                }
                let mut cx = DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
                let mut ws = workspace.lock();
                if ws.data_replacement_epoch() == operation_epoch {
                    ws.finish_closing_project(&task_project_id);
                    cx.notify();
                }
            }
        }
    });

    CommandResult::Ok(Some(serde_json::json!({ "pending": true })))
}

fn abort_background_worktree_close(
    project_id: &str,
    operation_epoch: u64,
    error: String,
    workspace: &Arc<Mutex<Workspace>>,
    workspace_tick: &watch::Sender<u64>,
    hook_runner: &Option<okena_hooks::HookRunner>,
    hook_monitor: &Option<okena_hooks::HookMonitor>,
) {
    let project_name = {
        let mut cx = DaemonWorkspaceCx::new(workspace_tick, hook_runner, hook_monitor);
        let mut ws = workspace.lock();
        if ws.data_replacement_epoch() != operation_epoch {
            log::info!("worktree-close: ignoring stale abort for {project_id}");
            return;
        }
        let name = ws
            .project(project_id)
            .map(|project| project.name.clone())
            .unwrap_or_else(|| project_id.to_string());
        ws.finish_closing_project(project_id);
        cx.notify();
        name
    };
    log::error!("worktree-close: merge close failed for {project_id}: {error}");
    if let Some(monitor) = hook_monitor {
        monitor.push_toast(okena_state::Toast::error(format!(
            "\"{project_name}\" was not closed: {error}"
        )));
    }
}

/// Re-enter the close pipeline after its merge phase already ran off-reactor.
///
/// Calls the workspace API directly rather than dispatching an
/// `ActionRequest::CloseWorktree`: the wire action cannot carry `did_stash`, and
/// this pass (with `merge` off) cannot recompute it, so routing through the
/// action would register a pending close claiming nothing was stashed.
#[allow(clippy::too_many_arguments)]
fn resume_worktree_close_after_merge(
    project_id: &str,
    did_stash: bool,
    delete_branch: bool,
    global_hooks: &okena_workspace::persistence::HooksConfig,
    workspace: &Arc<Mutex<Workspace>>,
    workspace_tick: &watch::Sender<u64>,
    hook_runner: &Option<okena_hooks::HookRunner>,
    hook_monitor: &Option<okena_hooks::HookMonitor>,
    backend: &Arc<dyn TerminalBackend>,
    terminals: &TerminalsRegistry,
) -> CommandResult {
    let (result, queued_terminal_ids) = {
        let mut cx = DaemonWorkspaceCx::new(workspace_tick, hook_runner, hook_monitor);
        let mut ws = workspace.lock();
        if ws.project(project_id).is_none() {
            return CommandResult::Err(format!("project not found: {project_id}"));
        }
        let mut focus_manager = FocusManager::new();
        let result = ws.close_worktree_after_merge(
            &mut focus_manager,
            project_id,
            false,
            false,
            false,
            false,
            delete_branch,
            did_stash,
            global_hooks,
            &mut cx,
        );
        (result, ws.drain_pending_terminal_kills())
    };
    // Mirrors `run_main_workspace_action`: PTY teardown only after the
    // authoritative state lock is released.
    for terminal_id in queued_terminal_ids {
        backend.kill(&terminal_id);
        terminals.lock().remove(&terminal_id);
    }
    match result {
        Ok(()) => CommandResult::Ok(None),
        Err(error) => CommandResult::Err(error),
    }
}

#[allow(clippy::too_many_arguments)]
fn spawn_merge_worktree_close(
    project_id: String,
    stash: bool,
    fetch: bool,
    push: bool,
    delete_branch: bool,
    global_hooks: okena_workspace::persistence::HooksConfig,
    workspace: &Arc<Mutex<Workspace>>,
    workspace_tick: &watch::Sender<u64>,
    hook_runner: &Option<okena_hooks::HookRunner>,
    hook_monitor: &Option<okena_hooks::HookMonitor>,
    runtime: &tokio::runtime::Handle,
    backend: &Arc<dyn TerminalBackend>,
    terminals: &TerminalsRegistry,
    settings: &Arc<Mutex<AppSettings>>,
    service_manager: &Arc<Mutex<ServiceManager>>,
    service_tick: &watch::Sender<u64>,
) -> CommandResult {
    let prep = {
        let mut cx = DaemonWorkspaceCx::new(workspace_tick, hook_runner, hook_monitor);
        let mut ws = workspace.lock();
        if ws.is_creating_project(&project_id) {
            return CommandResult::Err("worktree is still being created".to_string());
        }
        if ws.is_project_closing(&project_id) {
            return CommandResult::Err("worktree is already closing".to_string());
        }
        if let Err(error) = ws.ensure_worktree_removal_claim_allowed(&project_id) {
            return CommandResult::Err(error);
        }
        let Some(project) = ws
            .project(&project_id)
            .filter(|project| project.worktree_info.is_some())
        else {
            return CommandResult::Err(format!("not a worktree project: {project_id}"));
        };
        let project_name = project.name.clone();
        let project_path = project.path.clone();
        let project_hooks = project.hooks.clone();
        let root_project_id = project.root_project_id().to_owned();
        let main_repo_path = ws.worktree_parent_path(&project_id).unwrap_or_default();
        let folder = ws.folder_for_project_or_parent(&project_id);
        let folder_id = folder.map(|folder| folder.id.clone());
        let folder_name = folder.map(|folder| folder.name.clone());
        ws.mark_closing_project_authoritative(&project_id);
        cx.notify();
        (
            ws.data_replacement_epoch(),
            root_project_id,
            project_name,
            project_path,
            project_hooks,
            main_repo_path,
            folder_id,
            folder_name,
        )
    };

    let workspace = workspace.clone();
    let workspace_tick = workspace_tick.clone();
    let hook_runner = hook_runner.clone();
    let hook_monitor = hook_monitor.clone();
    let runtime = runtime.clone();
    let backend = backend.clone();
    let terminals = terminals.clone();
    let settings = settings.clone();
    let service_manager = service_manager.clone();
    let service_tick = service_tick.clone();
    tokio::task::spawn_local(async move {
        use okena_workspace::actions::worktree::{
            CloseWorktreeGitOutcome, close_worktree_merge_git,
        };
        let (
            operation_epoch,
            root_project_id,
            project_name,
            project_path,
            project_hooks,
            main_repo_path,
            folder_id,
            folder_name,
        ) = prep;
        let blocking_project_id = project_id.clone();
        let blocking_global_hooks = global_hooks.clone();
        let blocking_monitor = hook_monitor.clone();
        let outcome = runtime
            .spawn_blocking(move || {
                use std::path::Path;
                let branch =
                    okena_git::get_current_branch(Path::new(&project_path)).unwrap_or_default();
                let default_branch =
                    okena_git::get_default_branch(Path::new(&main_repo_path)).unwrap_or_default();
                let is_dirty = okena_git::has_uncommitted_changes(Path::new(&project_path));
                let merge_enabled =
                    (!is_dirty || stash) && !branch.is_empty() && !default_branch.is_empty();
                let outcome = if merge_enabled {
                    close_worktree_merge_git(
                        stash && is_dirty,
                        fetch,
                        push,
                        &blocking_project_id,
                        &root_project_id,
                        &project_name,
                        &project_path,
                        &branch,
                        &default_branch,
                        &main_repo_path,
                        &project_hooks,
                        &blocking_global_hooks,
                        folder_id.as_deref(),
                        folder_name.as_deref(),
                        blocking_monitor.as_ref(),
                    )
                } else {
                    CloseWorktreeGitOutcome::Ok { did_stash: false }
                };
                (outcome, merge_enabled)
            })
            .await;

        if workspace.lock().data_replacement_epoch() != operation_epoch {
            log::info!("worktree-close: ignoring stale merge completion for {project_id}");
            return;
        }

        let (did_stash, merged) = match outcome {
            Err(error) => {
                abort_background_worktree_close(
                    &project_id,
                    operation_epoch,
                    format!("worktree close task failed: {error}"),
                    &workspace,
                    &workspace_tick,
                    &hook_runner,
                    &hook_monitor,
                );
                return;
            }
            Ok((CloseWorktreeGitOutcome::Err(error), _)) => {
                abort_background_worktree_close(
                    &project_id,
                    operation_epoch,
                    error,
                    &workspace,
                    &workspace_tick,
                    &hook_runner,
                    &hook_monitor,
                );
                return;
            }
            Ok((CloseWorktreeGitOutcome::RebaseConflict { error, hook_plan }, _)) => {
                if let Some(hook_plan) = hook_plan {
                    let outcome = okena_hooks::execute_hook_action_plan(
                        hook_plan,
                        hook_monitor.as_ref(),
                        hook_runner.as_ref(),
                    );
                    let app_settings = settings.lock().clone();
                    let mut cx =
                        DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
                    let mut ws = workspace.lock();
                    if let okena_app_core::workspace::actions::execute::ActionResult::Err(
                        spawn_error,
                    ) = apply_deferred_hook_actions(
                        &mut ws,
                        &project_id,
                        outcome,
                        backend.as_ref(),
                        &terminals,
                        &app_settings,
                        &mut cx,
                    ) {
                        log::error!(
                            "worktree-close: failed to materialize rebase hook terminal for {project_id}: {spawn_error}"
                        );
                    }
                }
                abort_background_worktree_close(
                    &project_id,
                    operation_epoch,
                    error,
                    &workspace,
                    &workspace_tick,
                    &hook_runner,
                    &hook_monitor,
                );
                return;
            }
            Ok((CloseWorktreeGitOutcome::Ok { did_stash }, merged)) => (did_stash, merged),
        };

        let plan = {
            let mut cx = DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
            let mut ws = workspace.lock();
            let has_before_remove = ws.project(&project_id).is_some_and(|project| {
                project.hooks.worktree.before_remove.is_some()
                    || global_hooks.worktree.before_remove.is_some()
            });
            if has_before_remove {
                None
            } else {
                Some(ws.begin_worktree_removal(&project_id, &global_hooks, &mut cx))
            }
        };

        if let Some(plan) = plan {
            match plan {
                Ok(plan) => {
                    let _ = spawn_background_worktree_removal(
                        plan,
                        operation_epoch,
                        did_stash,
                        delete_branch && merged,
                        &[],
                        &global_hooks,
                        &workspace,
                        &workspace_tick,
                        &hook_runner,
                        &hook_monitor,
                        &backend,
                        &terminals,
                        &settings,
                        &service_manager,
                        &service_tick,
                        &runtime,
                    );
                }
                Err(error) => abort_background_worktree_close(
                    &project_id,
                    operation_epoch,
                    error,
                    &workspace,
                    &workspace_tick,
                    &hook_runner,
                    &hook_monitor,
                ),
            }
            return;
        }

        {
            let mut cx = DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
            let mut ws = workspace.lock();
            ws.finish_closing_project(&project_id);
            cx.notify();
        }
        let result = resume_worktree_close_after_merge(
            &project_id,
            did_stash,
            delete_branch && merged,
            &global_hooks,
            &workspace,
            &workspace_tick,
            &hook_runner,
            &hook_monitor,
            &backend,
            &terminals,
        );
        if let CommandResult::Err(error) = result {
            abort_background_worktree_close(
                &project_id,
                operation_epoch,
                error,
                &workspace,
                &workspace_tick,
                &hook_runner,
                &hook_monitor,
            );
        }
    });

    CommandResult::Ok(Some(serde_json::json!({ "pending": true })))
}

/// Fails while a Docker Compose container still points inside one of the
/// roots: checked before a checkout is removed or renamed. A parameter of the
/// loop so tests answer it instead of the host's Docker.
pub type ComposeContainerInspection = fn(&[PathBuf]) -> Result<(), String>;

/// The daemon's [`ComposeContainerInspection`]: a fresh `docker ps -a`.
pub fn inspect_docker_compose_containers(roots: &[PathBuf]) -> Result<(), String> {
    okena_services::docker_compose::ensure_no_compose_containers_under(roots)
        .map_err(|error| error.to_string())
}

/// GPUI-free remote command loop for the headless daemon.
///
/// Processes [`RemoteCommand`]s off the [`BridgeReceiver`] until every bridge
/// sender is dropped (server shutdown), replying via each message's `oneshot`
/// when present. The single dormant `FocusManager` is owned by the loop (which
/// is single-threaded), mirroring the GUI's per-window focus-manager but with no
/// view to drive.
// Bridge loop: each param is a distinct channel / shared-state dependency.
#[allow(clippy::too_many_arguments)]
pub async fn daemon_command_loop(
    bridge_rx: BridgeReceiver,
    backend: Arc<dyn TerminalBackend>,
    workspace: Arc<Mutex<Workspace>>,
    workspace_tick: watch::Sender<u64>,
    hook_runner: Option<okena_hooks::HookRunner>,
    hook_monitor: Option<okena_hooks::HookMonitor>,
    terminals: TerminalsRegistry,
    state_version: Arc<watch::Sender<u64>>,
    git_status_tx: Arc<watch::Sender<HashMap<String, ApiGitStatus>>>,
    service_manager: Arc<Mutex<ServiceManager>>,
    service_tick: watch::Sender<u64>,
    runtime: tokio::runtime::Handle,
    settings: Arc<Mutex<AppSettings>>,
    mut daemon_config: DaemonConfig,
    deadlines: SoftCloseDeadlines,
    git_poll_trigger_tx: tokio::sync::mpsc::UnboundedSender<GitPollTrigger>,
    agent_activity: Arc<crate::agent_activity::AgentActivityTracker>,
    agent_usage: Arc<crate::agent_usage::AgentUsageTracker>,
    extension_host: Option<Arc<okena_extension_host::host::ExtensionHost>>,
    // Back into this loop, for extension actions that start agent sessions.
    self_bridge: Option<okena_remote_server::bridge::BridgeSender>,
    claude_pane_env: Arc<ClaudePaneEnv>,
    claude_hub: Weak<ClaudeRemoteHub>,
    ai_proxy_poll: crate::ai_proxy::AiProxyPoll,
    inspect_compose_containers: ComposeContainerInspection,
    // Every listed pull request's checks, as the git poller last read them.
    pr_checks: crate::git_poll::PrChecksCache,
) {
    // Single dormant "main" FocusManager. The loop is single-threaded, so it
    // owns the FM directly instead of resolving a per-window entity like the
    // GUI. Focus state never drives a render here, so it is effectively dormant.
    let mut focus_manager = FocusManager::new();

    // Shared service reactor: built once, `cx()` re-borrowed per service arm.
    // It re-locks `service_manager` internally on reentry, so the loop locks the
    // manager itself only while the cx is alive — never across an await.
    let service_reactor = ServiceReactorRef::new(
        service_manager.clone(),
        runtime.clone(),
        service_tick.clone(),
    );
    let content_search_permits = Arc::new(Semaphore::new(MAX_CONCURRENT_CONTENT_SEARCHES));
    // Launch context: one live index for the loop's lifetime, so its cached
    // roots, watchers and frecency outlast any one search.
    let context_index = Arc::new(crate::context::open_index());

    loop {
        let BridgeMessage { command, mut reply } = match bridge_rx.recv().await {
            Ok(m) => m,
            Err(_) => break,
        };

        let command = match command {
            // Identityless actions (HTTP /v1/actions: CLI, agents) do NOT
            // touch resize authority — nulling the owner here handed the next
            // arriving resize to a random client. Only input from an
            // identified WS connection ("someone typed at that window")
            // transfers ownership.
            RemoteCommand::ActionFromConnection {
                action,
                connection_id,
            } => {
                if let ActionRequest::SendBytes { terminal_id, .. } = &action {
                    okena_core::latency_probe::daemon_bridge_received(terminal_id);
                }
                claim_input_resize_owner(&action, &connection_id);
                RemoteCommand::Action(action)
            }
            command => command,
        };

        let command = match command {
            // Answered by the automations loop, which may be busy for a
            // while (a run starts a session), so it is awaited off this loop.
            RemoteCommand::Action(
                action @ (ActionRequest::AutomationsStatus
                | ActionRequest::AutomationsRun { .. }
                | ActionRequest::AutomationsIntakeRun { .. }
                | ActionRequest::AutomationsApproveRun { .. }
                | ActionRequest::LoopSet { .. }
                | ActionRequest::LoopStatus
                | ActionRequest::PrReviewCandidates { .. }
                | ActionRequest::PrRequestReview { .. }
                | ActionRequest::OrchestratorTool { .. }
                | ActionRequest::OrchestratorOpen
                | ActionRequest::OrchestratorStatus
                | ActionRequest::ProjectRunStart { .. }
                | ActionRequest::ProjectRunControl { .. }),
            ) => {
                runtime.spawn(async move {
                    use crate::automations::{Request, ask};
                    let result = match action {
                        ActionRequest::ProjectRunStart { spec } => {
                            ask(|reply| Request::ProjectRunStart { spec, reply })
                                .await
                                .and_then(|r| r)
                        }
                        ActionRequest::ProjectRunControl { run_id, control } => {
                            ask(|reply| Request::ProjectRunControl {
                                run_id,
                                control,
                                reply,
                            })
                            .await
                            .and_then(|r| r)
                        }
                        ActionRequest::AutomationsStatus => ask(Request::Status).await,
                        ActionRequest::AutomationsRun { job } => {
                            ask(|reply| Request::RunJob { job, reply })
                                .await
                                .and_then(|r| r)
                        }
                        ActionRequest::AutomationsIntakeRun { dry_run } => {
                            ask(|reply| Request::RunIntake { dry_run, reply })
                                .await
                                .and_then(|r| r)
                        }
                        ActionRequest::AutomationsApproveRun { dry_run } => {
                            ask(|reply| Request::RunApprove { dry_run, reply })
                                .await
                                .and_then(|r| r)
                        }
                        ActionRequest::LoopSet { project_id, goal } => {
                            ask(|reply| Request::LoopSet {
                                project_id,
                                goal,
                                reply,
                            })
                            .await
                            .and_then(|r| r)
                        }
                        ActionRequest::LoopStatus => ask(Request::LoopStatus).await,
                        ActionRequest::PrReviewCandidates { project_id, pr_url } => {
                            ask(|reply| Request::PrReviewCandidates {
                                project_id,
                                pr_url,
                                reply,
                            })
                            .await
                            .and_then(|r| r)
                        }
                        ActionRequest::PrRequestReview {
                            project_id,
                            pr_url,
                            reviewer,
                        } => ask(|reply| Request::PrRequestReview {
                            project_id,
                            pr_url,
                            reviewer,
                            reply,
                        })
                        .await
                        .and_then(|r| r),
                        ActionRequest::OrchestratorTool {
                            terminal_id,
                            tool,
                            args,
                        } => ask(|reply| Request::OrchestratorTool {
                            terminal_id,
                            tool,
                            args,
                            reply,
                        })
                        .await
                        .and_then(|r| r),
                        ActionRequest::OrchestratorOpen => {
                            ask(Request::OrchestratorOpen).await.and_then(|r| r)
                        }
                        ActionRequest::OrchestratorStatus => ask(Request::OrchestratorStatus).await,
                        _ => unreachable!(),
                    };
                    if let Some(reply) = reply {
                        let _ = reply.send(match result {
                            Ok(value) => CommandResult::Ok(Some(value)),
                            Err(e) => CommandResult::Err(e),
                        });
                    }
                });
                continue;
            }
            // Read from the runs the automations loop last published, so a
            // studio polling it never waits on a minute that starts worktrees.
            RemoteCommand::Action(ActionRequest::ProjectRunStatus { group_id }) => {
                if let Some(reply) = reply {
                    let _ = reply.send(CommandResult::Ok(Some(
                        crate::automations::project_run::snapshot(group_id.as_deref()),
                    )));
                }
                continue;
            }
            // Secrets and integration checks touch the network and files,
            // never the automations loop's state.
            RemoteCommand::Action(
                action @ (ActionRequest::AutomationsSetSecret { .. }
                | ActionRequest::AutomationsIntegrations
                | ActionRequest::PullRequestsMine),
            ) => {
                runtime.spawn(async move {
                    let result = tokio::task::spawn_blocking(move || {
                        use crate::automations::integrations;
                        match action {
                            ActionRequest::AutomationsSetSecret { name, value } => {
                                integrations::set_secret(&name, &value)
                            }
                            ActionRequest::PullRequestsMine => {
                                crate::automations::my_prs::fetch()
                            }
                            _ => {
                                let settings = okena_workspace::settings::load_settings();
                                Ok(integrations::check(&settings.automations.intake.connection))
                            }
                        }
                    })
                    .await
                    .unwrap_or_else(|e| Err(e.to_string()));
                    if let Some(reply) = reply {
                        let _ = reply.send(match result {
                            Ok(value) => CommandResult::Ok(Some(value)),
                            Err(e) => CommandResult::Err(e),
                        });
                    }
                });
                continue;
            }
            // One pull request's checks: from the poller's last list, else a
            // GitHub request, so off the loop.
            RemoteCommand::Action(ActionRequest::GitPrChecks { project_id, number }) => {
                let path = workspace
                    .lock()
                    .project(&project_id)
                    .map(|project| project.path.clone());
                let pr_checks = pr_checks.clone();
                runtime.spawn(async move {
                    let result =
                        crate::git_poll::pr_checks(&pr_checks, &project_id, path, number).await;
                    if let Some(reply) = reply {
                        let _ = reply.send(match result {
                            Ok(value) => CommandResult::Ok(Some(value)),
                            Err(e) => CommandResult::Err(e),
                        });
                    }
                });
                continue;
            }
            // Fetching secret files waits on 1Password once per file, so it
            // runs off the loop.
            RemoteCommand::Action(ActionRequest::WorktreeSetupSyncSecrets { project_id }) => {
                let workspace = workspace.clone();
                let secrets = settings.lock().secrets.clone();
                runtime.spawn(async move {
                    let result =
                        crate::worktree_setup::sync_secrets(&workspace, &project_id, secrets).await;
                    if let Some(reply) = reply {
                        let _ = reply.send(match result {
                            Ok(value) => CommandResult::Ok(Some(value)),
                            Err(e) => CommandResult::Err(e),
                        });
                    }
                });
                continue;
            }
            // A handover runs git and HTTP for a while, and its last step
            // comes back through this loop, so it is awaited off it.
            RemoteCommand::Action(
                action @ (ActionRequest::AgentHandover { .. }
                | ActionRequest::AgentHandoverUpload { .. }
                | ActionRequest::AgentHandoverReceive { .. }),
            ) => {
                runtime.spawn(async move {
                    let result = crate::handover::handle(action).await;
                    if let Some(reply) = reply {
                        let _ = reply.send(match result {
                            Ok(value) => CommandResult::Ok(Some(value)),
                            Err(e) => CommandResult::Err(e),
                        });
                    }
                });
                continue;
            }
            // A join runs `ssh` for minutes, the setup checklist runs `gh`
            // and `git`; the rest read settings and the tunnels. All off the
            // loop.
            RemoteCommand::Action(
                action @ (ActionRequest::MachineJoin { .. }
                | ActionRequest::MachineJoinStatus { .. }
                | ActionRequest::MachineList
                | ActionRequest::MachineRemove { .. }
                | ActionRequest::MachineSetupStatus
                | ActionRequest::MachineSetupApply { .. }
                | ActionRequest::MachineSetupExport
                | ActionRequest::MachineImport { .. }),
            ) => {
                runtime.spawn(async move {
                    let result = crate::machines::handle(action).await;
                    if let Some(reply) = reply {
                        let _ = reply.send(match result {
                            Ok(value) => CommandResult::Ok(Some(value)),
                            Err(e) => CommandResult::Err(e),
                        });
                    }
                });
                continue;
            }
            // Talks to the AI proxy over its management socket (and may start
            // it), so it runs off the loop.
            RemoteCommand::Action(ActionRequest::AiProxy { request }) => {
                let ai_proxy_poll = ai_proxy_poll.clone();
                let changes_accounts = crate::ai_proxy::changes_accounts(&request);
                runtime.spawn(async move {
                    let state = crate::ai_proxy::execute(request).await;
                    if changes_accounts {
                        ai_proxy_poll.refresh();
                    }
                    if let Some(reply) = reply {
                        let _ = reply.send(CommandResult::Ok(serde_json::to_value(state).ok()));
                    }
                });
                continue;
            }
            RemoteCommand::Action(ActionRequest::SearchContent {
                project_id,
                query,
                case_sensitive,
                mode,
                max_results,
                file_glob,
                context_lines,
                show_ignored,
            }) => {
                let prepared = {
                    let workspace = workspace.lock();
                    prepare_content_search(
                        &workspace,
                        project_id,
                        query,
                        case_sensitive,
                        mode,
                        max_results,
                        file_glob,
                        context_lines,
                        show_ignored,
                    )
                };
                match prepared {
                    Ok(search) => spawn_content_search(
                        search,
                        reply,
                        &runtime,
                        content_search_permits.clone(),
                    ),
                    Err(error) => {
                        if let Some(reply) = reply {
                            let _ = reply.send(CommandResult::Err(error));
                        }
                    }
                }
                continue;
            }
            // ── Starting work: the ticket is claimed first, off the loop ──
            // `claims::start_work` reads and claims the ticket on the provider,
            // then sends the start back as `ClaimedStart`, which runs it here.
            RemoteCommand::Action(action @ ActionRequest::TaskStartWork { .. })
                if self_bridge.is_some() =>
            {
                let bridge = self_bridge.clone().expect("checked above");
                let workspace = workspace.clone();
                let settings = settings.clone();
                runtime.spawn(async move {
                    let result =
                        crate::claims::start_work(action, bridge, workspace, settings).await;
                    if let Some(reply) = reply {
                        let _ = reply.send(result);
                    }
                });
                continue;
            }
            RemoteCommand::ClaimedStart(action) => RemoteCommand::Action(action),
            // ── Task-provider calls: off the queue and the workspace lock ──
            // Each is one or more round trips to Linear or Azure DevOps — a
            // state change is three — and none of them touches the workspace.
            // Run inline, every terminal would wait on the provider.
            RemoteCommand::Action(
                action @ (ActionRequest::TasksConnectApiKey { .. }
                | ActionRequest::TasksList { .. }
                | ActionRequest::TaskContainers { .. }
                | ActionRequest::TaskCreate { .. }
                | ActionRequest::TaskChildren { .. }
                | ActionRequest::TaskGet { .. }
                | ActionRequest::TaskUpdate { .. }
                | ActionRequest::TaskSetState { .. }
                | ActionRequest::TaskComment { .. }
                | ActionRequest::TaskGetMany { .. }
                | ActionRequest::TaskGroupList { .. }
                | ActionRequest::TaskGroupDetail { .. }
                | ActionRequest::TaskMemberGroups { .. }),
            ) => {
                let workspace = workspace.clone();
                let workspace_tick = workspace_tick.clone();
                let hook_runner = hook_runner.clone();
                let hook_monitor = hook_monitor.clone();
                spawn_blocking_command_with(reply, &runtime, move || {
                    use okena_app_core::workspace::actions::execute::{
                        ActionResult, execute_task_provider_action, record_created_task,
                    };
                    let result = execute_task_provider_action(&action)
                        .unwrap_or_else(|| ActionResult::Err("not a task provider action".into()));
                    // A task an agent filed is recorded on its session. The
                    // provider call ran without the workspace; the lock is
                    // taken only for the append.
                    if let (
                        ActionRequest::TaskCreate {
                            project_id: Some(project_id),
                            ..
                        },
                        ActionResult::Ok(Some(created)),
                    ) = (&action, &result)
                    {
                        let mut ws = workspace.lock();
                        let mut cx =
                            DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
                        record_created_task(&mut ws, project_id, created, &mut cx);
                    }
                    result.into_command_result()
                });
                continue;
            }
            // ── Library: off the queue and the workspace lock ──
            // Every Library action but the two that start an agent session.
            // They run git — `status` in each checkout even for a listing,
            // `clone`, `fetch` and `push` over the network, `commit` with the
            // user's hooks — a search reads every origin's files, and a change
            // to a spec origin may wait up to 5 s on the lock an `openspec`
            // command holds. None of them changes the workspace, so what
            // discovery needs is copied under a brief lock and the work runs
            // on the blocking pool with a settings snapshot.
            //
            // Adding or removing a folder origin is the one thing that has to
            // be written back: a folder is a line in the space's settings. The
            // worker says what to write and it is saved here, once the work is
            // done, through the same path every other settings write takes.
            RemoteCommand::Action(action)
                if okena_app_core::workspace::actions::execute::is_library_action(&action) =>
            {
                let app_settings = settings.lock().clone();
                let sources = okena_app_core::workspace::actions::execute::library_sources(
                    &workspace.lock().data.projects,
                    &app_settings,
                );
                let editor = daemon_config.editor();
                let state_version = state_version.clone();
                let worker_runtime = runtime.clone();
                let _task = runtime.spawn(async move {
                    let result = worker_runtime
                        .spawn_blocking(move || {
                            let outcome =
                                okena_app_core::workspace::actions::execute::execute_library_action(
                                    &action,
                                    &sources,
                                    &app_settings,
                                );
                            save_library_outcome(outcome, &editor, &state_version)
                        })
                        .await
                        .unwrap_or_else(|e| {
                            CommandResult::Err(format!("library worker failed: {e}"))
                        });
                    if let Some(reply) = reply {
                        let _ = reply.send(result);
                    }
                });
                continue;
            }
            // ── Extensions: off the queue and the workspace lock ──
            // Installing runs git and may build with cargo for minutes; actions
            // and queries wait on the extension's own worker. None of it
            // touches the workspace.
            RemoteCommand::Action(action) if crate::extensions::is_extension_action(&action) => {
                let Some(host) = extension_host.clone() else {
                    if let Some(reply) = reply {
                        let _ = reply.send(CommandResult::Err(
                            "extensions are unavailable in this okena (the WASM runtime did not start)".into(),
                        ));
                    }
                    continue;
                };
                let Some(bridge) = self_bridge.clone() else {
                    if let Some(reply) = reply {
                        let _ = reply.send(CommandResult::Err("extensions are unavailable".into()));
                    }
                    continue;
                };
                let cx = crate::extensions::Context {
                    settings: settings.clone(),
                    state_version: state_version.clone(),
                    workspace: workspace.clone(),
                    bridge,
                    runtime: runtime.clone(),
                };
                let _task = runtime.spawn(async move {
                    let result = crate::extensions::run(host, action, cx).await;
                    if let Some(reply) = reply {
                        let _ = reply.send(result);
                    }
                });
                continue;
            }
            // ── Launch context: off the queue and the workspace lock ──
            // A search runs discovery and may read roots from disk. The
            // projects and settings are copied under a brief lock; the index
            // serializes itself.
            RemoteCommand::Action(
                action @ (ActionRequest::ContextSearch { .. }
                | ActionRequest::ContextHit { .. }
                | ActionRequest::ContextRead { .. }),
            ) => {
                let app_settings = settings.lock().clone();
                let projects = workspace.lock().data.projects.clone();
                let index = context_index.clone();
                let worker_runtime = runtime.clone();
                let _task = runtime.spawn(async move {
                    let result = worker_runtime
                        .spawn_blocking(move || {
                            crate::context::run(&index, &action, &projects, &app_settings)
                        })
                        .await
                        .unwrap_or_else(|e| {
                            CommandResult::Err(format!("context worker failed: {e}"))
                        });
                    if let Some(reply) = reply {
                        let _ = reply.send(result);
                    }
                });
                continue;
            }
            // ── Spec work: a disk and git read off the workspace lock ──
            // The session's change is found in its worktree, its checkout or
            // on `origin/spec/<id>` (a `git show`); the projects are copied
            // under a brief lock.
            // ── Spec detection: git, GitHub, Linear and a headless model, off
            // the loop and the lock. Marked running first, so the panel says
            // "Detecting…" at once; the first pass answers the caller, the
            // classifier's answer is written to the session when it comes.
            RemoteCommand::Action(ActionRequest::SpecDetect { project_id, again }) => {
                use okena_app_core::workspace::actions::execute::spec_detect;
                let projects = workspace.lock().data.projects.clone();
                let screen = projects
                    .iter()
                    .find(|p| p.id == project_id)
                    .and_then(|p| p.layout.as_ref())
                    .and_then(|l| l.agent_terminal_id())
                    .and_then(|tid| terminals.lock().get(&tid).cloned())
                    .map(|t| t.tail_text(150))
                    .unwrap_or_default();
                let app_settings = settings.lock().clone();
                let workspace = workspace.clone();
                let workspace_tick = workspace_tick.clone();
                let hook_runner = hook_runner.clone();
                let hook_monitor = hook_monitor.clone();
                {
                    let mut ws = workspace.lock();
                    let mut cx = DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
                    spec_detect::mark_running(&mut ws, &project_id, &mut cx);
                }
                let task = runtime.spawn_blocking(move || {
                    let write = |f: &dyn Fn(
                        &mut Workspace,
                        &mut DaemonWorkspaceCx<'_>,
                    ) -> okena_app_core::workspace::actions::execute::ActionResult| {
                        let mut ws = workspace.lock();
                        let mut cx =
                            DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
                        f(&mut ws, &mut cx)
                    };
                    let gathered = match spec_detect::gather(&projects, &project_id) {
                        Ok(g) => g,
                        Err(e) => {
                            write(&|ws, cx| {
                                spec_detect::record_classified(ws, &project_id, Err(e.clone()), cx)
                            });
                            if let Some(reply) = reply {
                                let _ = reply.send(CommandResult::Err(e));
                            }
                            return;
                        }
                    };
                    let found = spec_detect::first_pass(&gathered);
                    let none = found.is_none();
                    let result = write(&|ws, cx| {
                        spec_detect::record_found(ws, &project_id, found.clone(), cx)
                    });
                    let state = workspace
                        .lock()
                        .project(&project_id)
                        .and_then(|p| p.agent.clone());
                    if let Some(reply) = reply {
                        let _ = reply.send(result.into_command_result());
                    }
                    if none && spec_detect::wants_classifier(state.as_ref(), again) {
                        let classified = spec_detect::classify(
                            &projects,
                            &app_settings,
                            &project_id,
                            &gathered,
                            &screen,
                        );
                        write(&|ws, cx| {
                            spec_detect::record_classified(ws, &project_id, classified.clone(), cx)
                        });
                    }
                });
                let _watcher = runtime.spawn(async move {
                    if let Err(error) = task.await
                        && error.is_panic()
                    {
                        log::error!("spec detection failed: {error}");
                    }
                });
                continue;
            }
            // A link naming a ticket is completed from Linear first.
            RemoteCommand::Action(ActionRequest::SpecLinkSet { project_id, link }) => {
                use okena_app_core::workspace::actions::execute::spec_detect;
                let workspace = workspace.clone();
                let workspace_tick = workspace_tick.clone();
                let hook_runner = hook_runner.clone();
                let hook_monitor = hook_monitor.clone();
                spawn_blocking_command_with(reply, &runtime, move || {
                    let link = link.map(spec_detect::complete_link);
                    let mut ws = workspace.lock();
                    let mut cx = DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
                    spec_detect::set_link(&mut ws, &project_id, link, &mut cx).into_command_result()
                });
                continue;
            }
            RemoteCommand::Action(ActionRequest::SpecCandidates { project_id }) => {
                let projects = workspace.lock().data.projects.clone();
                spawn_blocking_command_with(reply, &runtime, move || {
                    okena_app_core::workspace::actions::execute::spec_detect::candidates(
                        &projects,
                        &project_id,
                    )
                    .into_command_result()
                });
                continue;
            }
            RemoteCommand::Action(ActionRequest::SpecChangeStatus { project_id }) => {
                let projects = workspace.lock().data.projects.clone();
                spawn_blocking_command_with(reply, &runtime, move || {
                    okena_app_core::workspace::actions::execute::spec_change_status(
                        &projects,
                        &project_id,
                    )
                    .into_command_result()
                });
                continue;
            }
            RemoteCommand::Action(ActionRequest::SpecChangeLocate { change }) => {
                let projects = workspace.lock().data.projects.clone();
                spawn_blocking_command_with(reply, &runtime, move || {
                    okena_app_core::workspace::actions::execute::spec_change_locate(
                        &projects, &change,
                    )
                    .into_command_result()
                });
                continue;
            }
            // ── Wireframes (docs/reference/wireframes.md) ──
            // Registering and reviewing change the session under a brief
            // lock; telling agents, starting a wireframe agent and posting to
            // Linear go back through this loop or to the blocking pool.
            RemoteCommand::Action(
                action @ (ActionRequest::WireframeRegister { .. }
                | ActionRequest::WireframeStatus { .. }
                | ActionRequest::WireframeReview { .. }
                | ActionRequest::WireframeCreate { .. }
                | ActionRequest::WireframeShare { .. }
                | ActionRequest::WireframeOpen { .. }),
            ) => {
                let ctx = crate::wireframe::Ctx {
                    workspace: workspace.clone(),
                    settings: settings.clone(),
                    workspace_tick: workspace_tick.clone(),
                    hook_runner: hook_runner.clone(),
                    hook_monitor: hook_monitor.clone(),
                    bridge: self_bridge.clone(),
                    runtime: runtime.clone(),
                };
                let _task = runtime.spawn(async move {
                    let result = crate::wireframe::handle(action, ctx).await;
                    if let Some(reply) = reply {
                        let _ = reply.send(result);
                    }
                });
                continue;
            }
            // ── Agent studio: the change and its wireframes, off the lock ──
            RemoteCommand::Action(ActionRequest::AgentStudio { project_id }) => {
                let projects = workspace.lock().data.projects.clone();
                spawn_blocking_command_with(reply, &runtime, move || {
                    okena_app_core::workspace::actions::execute::agent_studio_facts(
                        &projects,
                        &project_id,
                    )
                    .into_command_result()
                });
                continue;
            }
            // ── Project maps: a read off the workspace lock ──
            // Only the project's path is needed, copied out under a brief lock;
            // reading and validating the manifest runs on the blocking pool.
            RemoteCommand::Action(ActionRequest::ProjectMapRead { project_id }) => {
                let path = workspace
                    .lock()
                    .data
                    .projects
                    .iter()
                    .find(|p| p.id == project_id)
                    .map(|p| p.path.clone());
                let worker_runtime = runtime.clone();
                let _task = runtime.spawn(async move {
                    let result = worker_runtime
                        .spawn_blocking(move || {
                            okena_app_core::workspace::actions::execute::read_project_map(
                                path.as_deref(),
                                &project_id,
                            )
                            .into_command_result()
                        })
                        .await
                        .unwrap_or_else(|e| {
                            CommandResult::Err(format!("project map worker failed: {e}"))
                        });
                    if let Some(reply) = reply {
                        let _ = reply.send(result);
                    }
                });
                continue;
            }
            // ── Project links: every map read off the workspace lock ──
            RemoteCommand::Action(ActionRequest::ProjectLinks) => {
                let sources = okena_app_core::workspace::actions::execute::map_sources(
                    &workspace.lock().data.projects,
                );
                let worker_runtime = runtime.clone();
                let _task = runtime.spawn(async move {
                    let result = worker_runtime
                        .spawn_blocking(move || {
                            okena_app_core::workspace::actions::execute::read_project_links(
                                &sources,
                            )
                            .into_command_result()
                        })
                        .await
                        .unwrap_or_else(|e| {
                            CommandResult::Err(format!("project links worker failed: {e}"))
                        });
                    if let Some(reply) = reply {
                        let _ = reply.send(result);
                    }
                });
                continue;
            }
            // The path-scoped twin runs the same executor and is the one the
            // remote file search fires per keystroke, so it needs the same
            // concurrency cap and drop-cancellation, not a bare offload.
            RemoteCommand::Action(ActionRequest::SearchPathContent {
                root,
                query,
                case_sensitive,
                mode,
                max_results,
                file_glob,
                context_lines,
                show_ignored,
            }) => {
                match prepare_content_search_for_path(
                    &root,
                    query,
                    case_sensitive,
                    mode,
                    max_results,
                    file_glob,
                    context_lines,
                    show_ignored,
                ) {
                    Ok(search) => spawn_content_search(
                        search,
                        reply,
                        &runtime,
                        content_search_permits.clone(),
                    ),
                    Err(error) => {
                        if let Some(reply) = reply {
                            let _ = reply.send(CommandResult::Err(error));
                        }
                    }
                }
                continue;
            }
            command => command,
        };

        let command = match command {
            RemoteCommand::Action(action) if is_blocking_filesystem_action(&action) => {
                let app_settings = settings.lock().clone();
                let workspace = workspace.clone();
                let workspace_tick = workspace_tick.clone();
                let hook_runner = hook_runner.clone();
                let hook_monitor = hook_monitor.clone();
                let backend = backend.clone();
                let terminals = terminals.clone();
                spawn_blocking_command_with(reply, &runtime, move || {
                    let mut focus_manager = FocusManager::new();
                    run_main_workspace_action(
                        action,
                        &workspace,
                        &mut focus_manager,
                        &backend,
                        &terminals,
                        &app_settings,
                        &workspace_tick,
                        &hook_runner,
                        &hook_monitor,
                    )
                });
                continue;
            }
            command => command,
        };

        let result: CommandResult = match command {
            RemoteCommand::Action(action) => {
                match action {
                    // ── Service actions ──────────────────────────────────────────
                    ActionRequest::StartService {
                        project_id,
                        service_name,
                    } => {
                        let mut sm = service_manager.lock();
                        let mut cx = service_reactor.cx();
                        sm.start_service_action(&project_id, &service_name, &mut cx)
                    }
                    ActionRequest::StopService {
                        project_id,
                        service_name,
                    } => {
                        let mut sm = service_manager.lock();
                        let mut cx = service_reactor.cx();
                        sm.stop_service_action(&project_id, &service_name, &mut cx)
                    }
                    ActionRequest::RestartService {
                        project_id,
                        service_name,
                    } => {
                        let mut sm = service_manager.lock();
                        let mut cx = service_reactor.cx();
                        sm.restart_service_action(&project_id, &service_name, &mut cx)
                    }
                    ActionRequest::StartAllServices { project_id } => {
                        let mut sm = service_manager.lock();
                        let mut cx = service_reactor.cx();
                        sm.start_all_action(&project_id, &mut cx)
                    }
                    ActionRequest::StopAllServices { project_id } => {
                        let mut sm = service_manager.lock();
                        let mut cx = service_reactor.cx();
                        sm.stop_all_action(&project_id, &mut cx)
                    }
                    ActionRequest::ReloadServices { project_id } => {
                        reload_project_services_off_reactor(
                            &project_id,
                            &workspace,
                            &service_manager,
                            &service_tick,
                            &runtime,
                        )
                        .await
                    }

                    // ── Spaces (QBL-430) ─────────────────────────────────────────
                    // A space spans settings.json and workspace.json, and the
                    // daemon is the only place that holds both. The rules live
                    // in `okena_workspace::spaces`; these arms only carry the
                    // two files and, on a delete, tear the projects down.
                    ActionRequest::SpaceCreate {
                        name,
                        connection,
                        tasks,
                    } => match daemon_config.edit_settings(|s| {
                        okena_workspace::spaces::create(s, &name, connection.clone(), tasks.clone())
                    }) {
                        Ok(space) => {
                            bump_state(&state_version);
                            json_ok(&space)
                        }
                        Err(e) => CommandResult::Err(e),
                    },
                    ActionRequest::SpaceRename { space_id, name } => {
                        match daemon_config
                            .edit_settings(|s| okena_workspace::spaces::rename(s, &space_id, &name))
                        {
                            Ok(()) => {
                                bump_state(&state_version);
                                CommandResult::Ok(None)
                            }
                            Err(e) => CommandResult::Err(e),
                        }
                    }
                    // ── Test environments (docs/reference/test-environments.md) ──
                    ActionRequest::TestEnvStart {
                        project_id,
                        checkout_id,
                        backend: _,
                        target: okena_core::test_env::Target::Preview,
                    } => {
                        let found = crate::test_env::checkouts(&workspace.lock(), &project_id)
                            .and_then(|list| crate::test_env::pick(list, checkout_id.as_deref()));
                        match found {
                            Err(error) => CommandResult::Err(error),
                            Ok(checkout) => {
                                let workspace = workspace.clone();
                                let workspace_tick = workspace_tick.clone();
                                let hook_runner = hook_runner.clone();
                                let hook_monitor = hook_monitor.clone();
                                // gh, several times: off the loop.
                                spawn_blocking_command_with(reply, &runtime, move || {
                                    let spec = match crate::test_env::load_spec(&checkout.path) {
                                        Ok(Some((spec, _))) => spec,
                                        Ok(None) => {
                                            return CommandResult::Err(
                                                "this checkout's okena.yaml has no test_env.preview"
                                                    .to_string(),
                                            );
                                        }
                                        Err(error) => return CommandResult::Err(error),
                                    };
                                    let record = crate::test_env::preview(
                                        &crate::test_env::SystemGh,
                                        &spec,
                                        &checkout,
                                        true,
                                    );
                                    let mut cx = DaemonWorkspaceCx::new(
                                        &workspace_tick,
                                        &hook_runner,
                                        &hook_monitor,
                                    );
                                    match crate::test_env::store(
                                        &mut workspace.lock(),
                                        &project_id,
                                        record.clone(),
                                        &mut cx,
                                    ) {
                                        Ok(()) => json_ok(&record),
                                        Err(error) => CommandResult::Err(error),
                                    }
                                });
                                continue;
                            }
                        }
                    }
                    ActionRequest::TestEnvStart {
                        project_id,
                        checkout_id,
                        backend: asked_backend,
                        target: okena_core::test_env::Target::Machine,
                    } => {
                        let app_settings = settings.lock().clone();
                        match test_env_start_machine(
                            &project_id,
                            checkout_id.as_deref(),
                            asked_backend.as_deref(),
                            &TestEnvCtx {
                                workspace: &workspace,
                                backend: &backend,
                                terminals: &terminals,
                                settings: &app_settings,
                                service_manager: &service_manager,
                                service_reactor: &service_reactor,
                                workspace_tick: &workspace_tick,
                                hook_runner: &hook_runner,
                                hook_monitor: &hook_monitor,
                            },
                        ) {
                            Ok(record) => json_ok(&record),
                            Err(error) => CommandResult::Err(error),
                        }
                    }
                    ActionRequest::TestEnvDetect {
                        project_id,
                        checkout_id,
                        start,
                        backend: asked_backend,
                    } => {
                        let app_settings = settings.lock().clone();
                        let ctx = TestEnvCtx {
                            workspace: &workspace,
                            backend: &backend,
                            terminals: &terminals,
                            settings: &app_settings,
                            service_manager: &service_manager,
                            service_reactor: &service_reactor,
                            workspace_tick: &workspace_tick,
                            hook_runner: &hook_runner,
                            hook_monitor: &hook_monitor,
                        };
                        match test_env_detect(
                            &project_id,
                            checkout_id.as_deref(),
                            start,
                            asked_backend.as_deref(),
                            &ctx,
                        ) {
                            Ok(value) => CommandResult::Ok(Some(value)),
                            Err(error) => CommandResult::Err(error),
                        }
                    }
                    ActionRequest::TestEnvPropose {
                        project_id,
                        config,
                        done,
                        verified,
                        notes,
                    } => {
                        let app_settings = settings.lock().clone();
                        let ctx = TestEnvCtx {
                            workspace: &workspace,
                            backend: &backend,
                            terminals: &terminals,
                            settings: &app_settings,
                            service_manager: &service_manager,
                            service_reactor: &service_reactor,
                            workspace_tick: &workspace_tick,
                            hook_runner: &hook_runner,
                            hook_monitor: &hook_monitor,
                        };
                        match test_env_propose(
                            &project_id,
                            config.as_deref(),
                            done,
                            verified,
                            notes,
                            &ctx,
                        ) {
                            Ok(value) => CommandResult::Ok(Some(value)),
                            Err(error) => CommandResult::Err(error),
                        }
                    }
                    ActionRequest::TestEnvSave {
                        project_id,
                        checkout_id,
                    } => {
                        let found = crate::test_env::checkouts(&workspace.lock(), &project_id)
                            .and_then(|list| crate::test_env::pick(list, checkout_id.as_deref()));
                        match found.and_then(|checkout| {
                            let repo = crate::test_env::repo_of(&checkout.path);
                            let dir = crate::test_env::store_dir()
                                .ok_or_else(|| "okena has no profile folder".to_string())?;
                            let stored = crate::test_env::read_stored(&dir, &repo.key)?
                                .ok_or_else(|| {
                                    format!("okena has detected nothing for {} to save", repo.key)
                                })?;
                            crate::test_env::save_to_okena_yaml(&repo, &stored.test_env)
                        }) {
                            Ok(file) => CommandResult::Ok(Some(serde_json::json!({ "path": file }))),
                            Err(error) => CommandResult::Err(error),
                        }
                    }
                    ActionRequest::TestEnvStop {
                        project_id,
                        checkout_id,
                        target,
                        remove,
                    } => {
                        let mut cx =
                            DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
                        // The services are stopped after the workspace lock
                        // is let go: never hold both.
                        let mut to_stop: Option<(String, Vec<String>)> = None;
                        let stopped = crate::test_env::stop(
                            &mut workspace.lock(),
                            &project_id,
                            checkout_id.as_deref(),
                            target,
                            |checkout_id, names| {
                                to_stop = Some((checkout_id.to_string(), names.to_vec()));
                            },
                            &mut cx,
                        );
                        if let Some((checkout_id, names)) = to_stop {
                            let mut sm = service_manager.lock();
                            let mut scx = service_reactor.cx();
                            sm.remove_test_env_services(&checkout_id, &names, &mut scx);
                        }
                        let stopped = match stopped {
                            Ok(record) if remove => crate::test_env::remove(
                                &mut workspace.lock(),
                                &project_id,
                                &record.checkout_id,
                                record.target,
                                &mut cx,
                            )
                            .map(|()| record),
                            other => other,
                        };
                        match stopped {
                            Ok(record) => json_ok(&record),
                            Err(error) => CommandResult::Err(error),
                        }
                    }
                    ActionRequest::TestEnvReport {
                        project_id,
                        url,
                        label,
                        checkout_id,
                        role,
                        tags,
                        description,
                    } => {
                        let mut cx =
                            DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
                        match crate::test_env::report(
                            &mut workspace.lock(),
                            &project_id,
                            &url,
                            label.as_deref(),
                            checkout_id.as_deref(),
                            role.as_deref(),
                            tags,
                            description.as_deref(),
                            &mut cx,
                        ) {
                            Ok(record) => json_ok(&record),
                            Err(error) => CommandResult::Err(error),
                        }
                    }
                    ActionRequest::TestEnvStatus {
                        project_id,
                        refresh,
                    } => {
                        let previews = if refresh {
                            crate::test_env::previews_of(&workspace.lock(), &project_id)
                        } else {
                            Vec::new()
                        };
                        let workspace = workspace.clone();
                        let service_manager = service_manager.clone();
                        let workspace_tick = workspace_tick.clone();
                        let hook_runner = hook_runner.clone();
                        let hook_monitor = hook_monitor.clone();
                        // gh for previews, a health probe per link, files
                        // read: off the loop.
                        spawn_blocking_command_with(reply, &runtime, move || {
                            let fresh = crate::test_env::refresh_previews(
                                &crate::test_env::SystemGh,
                                previews,
                            );
                            let mut cx =
                                DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
                            for record in fresh {
                                if let Err(error) = crate::test_env::store(
                                    &mut workspace.lock(),
                                    &project_id,
                                    record,
                                    &mut cx,
                                ) {
                                    return CommandResult::Err(error);
                                }
                            }
                            let status = {
                                let ws = workspace.lock();
                                let sm = service_manager.lock();
                                crate::test_env::status(&ws, &sm, &project_id)
                            };
                            match status {
                                Ok(mut value) => {
                                    crate::test_env::annotate_health(&mut value, |target| {
                                        crate::test_env::probe(
                                            target,
                                            Duration::from_millis(400),
                                        )
                                    });
                                    crate::test_env::annotate_requirements(
                                        &mut value,
                                        crate::test_env::store_dir().as_deref(),
                                        &crate::test_env::ShellChecker,
                                    );
                                    CommandResult::Ok(Some(value))
                                }
                                Err(error) => CommandResult::Err(error),
                            }
                        });
                        continue;
                    }
                    ActionRequest::GetWorktreeSetup { project_id } => {
                        // The lock is released before `okena.yaml` is read.
                        let query = crate::worktree_setup::query(&workspace.lock(), &project_id);
                        match query {
                            Ok(query) => json_ok(&crate::worktree_setup::describe(query)),
                            Err(error) => CommandResult::Err(error),
                        }
                    }
                    ActionRequest::SetWorktreeSetup { project_id, setup } => {
                        let mut cx =
                            DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
                        let result = crate::worktree_setup::set(
                            &mut workspace.lock(),
                            &project_id,
                            setup,
                            &mut cx,
                        );
                        match result {
                            Ok(value) => {
                                // The new setup's secret files, into the main
                                // checkout, when there is a token to fetch
                                // them with. Off the loop; the reply does
                                // not wait for it.
                                runtime.spawn(crate::worktree_setup::sync_secrets_after_set(
                                    workspace.clone(),
                                    project_id,
                                    settings.lock().secrets.clone(),
                                    hook_monitor.clone(),
                                ));
                                CommandResult::Ok(Some(value))
                            }
                            Err(error) => CommandResult::Err(error),
                        }
                    }
                    ActionRequest::SpaceContents { space_id } => {
                        let held = okena_workspace::spaces::contents(
                            workspace.lock().data(),
                            &space_id,
                        );
                        json_ok(&serde_json::json!({
                            "projects": held.projects,
                            "agents": held.agents,
                            "project_ids": held.project_ids,
                        }))
                    }
                    ActionRequest::SpaceDelete { space_id } => {
                        // Every project in the space goes through the ordinary
                        // delete, so hooks run and agents stop exactly as they
                        // would one at a time. Files on disk are untouched —
                        // `DeleteProject` removes the row, not the checkout.
                        let held = okena_workspace::spaces::contents(
                            workspace.lock().data(),
                            &space_id,
                        );
                        let mut failures: Vec<String> = Vec::new();
                        for project_id in &held.project_ids {
                            let app_settings = settings.lock().clone();
                            if let CommandResult::Err(e) = run_main_workspace_action(
                                ActionRequest::DeleteProject {
                                    project_id: project_id.clone(),
                                },
                                &workspace,
                                &mut focus_manager,
                                &backend,
                                &terminals,
                                &app_settings,
                                &workspace_tick,
                                &hook_runner,
                                &hook_monitor,
                            ) {
                                failures.push(format!("{project_id}: {e}"));
                            }
                        }
                        if failures.is_empty() {
                            // The projects are gone; its folders would linger in
                            // workspace.json, invisible and unreachable.
                            {
                                let mut cx = DaemonWorkspaceCx::new(
                                    &workspace_tick,
                                    &hook_runner,
                                    &hook_monitor,
                                );
                                workspace
                                    .lock()
                                    .delete_folders_in_space(&space_id, &mut cx);
                            }
                            match daemon_config
                                .edit_settings(|s| okena_workspace::spaces::remove(s, &space_id))
                            {
                                Ok(active) => {
                                    workspace.lock().set_active_space(active.clone());
                                    bump_state(&state_version);
                                    json_ok(&serde_json::json!({ "active_space": active }))
                                }
                                Err(e) => CommandResult::Err(e),
                            }
                        } else {
                            // The space stays, so nothing is half-deleted and
                            // the user can see what refused to go.
                            bump_state(&state_version);
                            CommandResult::Err(format!(
                                "could not remove everything in the space: {}",
                                failures.join("; ")
                            ))
                        }
                    }
                    ActionRequest::SpaceActivate { space_id } => {
                        activate_space(
                            &space_id,
                            &mut daemon_config,
                            &workspace,
                            &state_version,
                            &workspace_tick,
                            &hook_runner,
                            &hook_monitor,
                        )
                    }
                    ActionRequest::SpaceStep { by } => {
                        let next = {
                            let s = settings.lock();
                            let step = if by >= 0 {
                                okena_core::spaces::next_space(&s.spaces, &s.active_space)
                            } else {
                                okena_core::spaces::previous_space(&s.spaces, &s.active_space)
                            };
                            step.map(|s| s.id.clone())
                        };
                        match next {
                            Some(id) => activate_space(
                                &id,
                                &mut daemon_config,
                                &workspace,
                                &state_version,
                                &workspace_tick,
                                &hook_runner,
                                &hook_monitor,
                            ),
                            None => CommandResult::Ok(None),
                        }
                    }
                    ActionRequest::SpaceActivateNth { n } => {
                        let wanted = {
                            let s = settings.lock();
                            okena_core::spaces::nth_space(&s.spaces, n as usize)
                                .map(|s| s.id.clone())
                        };
                        match wanted {
                            Some(id) => activate_space(
                                &id,
                                &mut daemon_config,
                                &workspace,
                                &state_version,
                                &workspace_tick,
                                &hook_runner,
                                &hook_monitor,
                            ),
                            // Cmd+5 with four spaces does nothing rather than
                            // erroring at the user.
                            None => CommandResult::Ok(None),
                        }
                    }
                    ActionRequest::SpaceSetConnection {
                        space_id,
                        connection,
                    } => match daemon_config.edit_settings(|s| {
                        okena_workspace::spaces::set_connection(s, &space_id, connection.clone())
                    }) {
                        Ok(()) => {
                            bump_state(&state_version);
                            CommandResult::Ok(None)
                        }
                        Err(e) => CommandResult::Err(e),
                    },
                    ActionRequest::SpaceSetFilters { space_id, tasks } => {
                        match daemon_config.edit_settings(|s| {
                            okena_workspace::spaces::set_task_scope(s, &space_id, tasks.clone())
                        }) {
                            Ok(()) => {
                                bump_state(&state_version);
                                CommandResult::Ok(None)
                            }
                            Err(e) => CommandResult::Err(e),
                        }
                    }

                    // ── Task backend connections ─────────────────────────────────
                    ActionRequest::TaskConnections => {
                        json_ok(&okena_tasks::store::connections())
                    }
                    ActionRequest::TaskConnectionAdd { kind, name } => {
                        match okena_tasks::store::add_connection(&kind, &name) {
                            Ok(c) => json_ok(&c),
                            Err(e) => CommandResult::Err(e),
                        }
                    }
                    ActionRequest::TaskConnectionRename {
                        connection_id,
                        name,
                    } => match okena_tasks::store::rename_connection(&connection_id, &name) {
                        Ok(()) => {
                            bump_state(&state_version);
                            CommandResult::Ok(None)
                        }
                        Err(e) => CommandResult::Err(e),
                    },
                    ActionRequest::TaskConnectionRemove { connection_id } => {
                        // A connection a space still reads cannot be removed:
                        // the space would be left pointing at nothing, and the
                        // message has to say which spaces are in the way.
                        let allowed = okena_workspace::spaces::refuse_removing_connection(
                            &settings.lock(),
                            &connection_id,
                        );
                        match allowed {
                            Ok(()) => match okena_tasks::store::remove_connection(&connection_id) {
                                Ok(()) => CommandResult::Ok(None),
                                Err(e) => CommandResult::Err(e),
                            },
                            Err(e) => CommandResult::Err(e),
                        }
                    }

                    // ── App-scoped: settings / theme ─────────────────────────────
                    ActionRequest::GetSettings => daemon_config.get_settings(),
                    ActionRequest::GetSettingsSchema => get_settings_schema(),
                    ActionRequest::SetSettings { patch } => {
                        let ai_proxy_before = crate::ai_proxy::ProxySettings::of(&settings.lock());
                        let outcome = set_settings_with_backend_migration(
                            patch,
                            &mut daemon_config,
                            &backend,
                            &workspace,
                            &workspace_tick,
                            &hook_runner,
                            &hook_monitor,
                            &terminals,
                            &service_manager,
                            &service_tick,
                            &runtime,
                            &deadlines,
                        )
                        .await;
                        refresh_claude_pty_env_after_committed_settings_change(
                            &outcome,
                            &settings,
                            &backend,
                            &claude_pane_env,
                        );
                        apply_pane_memory_after_committed_settings_change(
                            &outcome, &settings, &backend,
                        );
                        if outcome.committed {
                            crate::ai_proxy::apply_settings_change(
                                &ai_proxy_before,
                                &settings,
                                &backend,
                                &claude_pane_env,
                                &runtime,
                                &ai_proxy_poll,
                            );
                        }
                        apply_scrollback_after_committed_settings_change(
                            &outcome, &settings, &terminals,
                        );
                        publish_committed_settings_change(&outcome, &state_version);
                        // Enabling, disabling or configuring an extension
                        // takes effect now, without a restart.
                        if outcome.committed
                            && let Some(host) = &extension_host
                        {
                            host.apply_settings(crate::extensions::host_settings(&settings.lock()));
                        }
                        outcome.result
                    }
                    ActionRequest::GetThemes => daemon_config.get_themes(),
                    ActionRequest::GetTheme { id } => daemon_config.get_theme(id),
                    ActionRequest::SetSystemAppearance { is_dark } => {
                        daemon_config.set_system_appearance(is_dark)
                    }
                    ActionRequest::SetTheme { id } => {
                        let result = daemon_config.set_theme(id);
                        publish_config_change_after_success(&result, &state_version);
                        result
                    }
                    ActionRequest::SaveCustomTheme {
                        id,
                        config,
                        activate,
                    } => {
                        let result = daemon_config.save_custom_theme(id, config, activate);
                        publish_config_change_after_success(&result, &state_version);
                        result
                    }

                    // ── Command palette ──────────────────────────────────────────
                    // The daemon has no GUI action registry, so there are no
                    // invokable commands to list or dispatch (the agreed parity
                    // decision; the GUI's headless mode rejects these too).
                    ActionRequest::ListActions => {
                        CommandResult::Ok(Some(serde_json::json!({ "actions": [] })))
                    }
                    ActionRequest::InvokeAction { .. } => {
                        CommandResult::Err("command palette unavailable in daemon mode".to_string())
                    }

                    // Session parsing, migration, and worktree validation touch
                    // disk and Git. Keep both the workspace lock and LocalSet
                    // reactor free until the prepared data is ready to swap.
                    ActionRequest::LoadSession { name } => {
                        let app_settings = settings.lock().clone();
                        let session_backend = app_settings.session_backend;
                        let default_shell = app_settings.default_shell.clone();
                        replace_workspace_off_reactor(
                            &workspace,
                            &workspace_tick,
                            &hook_runner,
                            &hook_monitor,
                            &backend,
                            &terminals,
                            &mut focus_manager,
                            &runtime,
                            app_settings,
                            move || {
                                let loaded = load_session_data_for_shell(
                                    &name,
                                    session_backend,
                                    &default_shell,
                                )?;
                                Ok((loaded.data, loaded.stale_terminal_ids))
                            },
                        )
                        .await
                    }
                    ActionRequest::ImportWorkspace { path } => {
                        let app_settings = settings.lock().clone();
                        replace_workspace_off_reactor(
                            &workspace,
                            &workspace_tick,
                            &hook_runner,
                            &hook_monitor,
                            &backend,
                            &terminals,
                            &mut focus_manager,
                            &runtime,
                            app_settings,
                            move || import_workspace_data(&path).map(|data| (data, Vec::new())),
                        )
                        .await
                    }

                    // ── Soft-close: undo (restore the ejected pane) ──────────────
                    // ── Agent hook events ────────────────────────────────────────
                    // Activity is runtime state kept beside the PTYs rather than
                    // workspace data; the activity poll publishes the result.
                    //
                    // A push the hook saw, or a turn's end, is also when this
                    // session may have a new branch or PR: the branch is
                    // recorded on the session and its PRs looked up now,
                    // instead of on the next ~60s PR cadence.
                    ActionRequest::AgentHookEvent {
                        terminal_id,
                        event,
                        pushed_from,
                    } => {
                        agent_activity.record_hook_event(&terminal_id, event);
                        let turn_ended =
                            event == okena_core::agent_activity::AgentHookEvent::TurnEnded;
                        // A turn's end looks only in a checkout the session has
                        // to itself: in one shared with others, or in a repo's
                        // main checkout, the branch there is not its work.
                        let session = {
                            let ws = workspace.lock();
                            ws.find_project_for_terminal(&terminal_id).map(|p| {
                                let shared = ws.data.projects.iter().any(|o| {
                                    o.id != p.id
                                        && o.is_any_agent_session()
                                        && !o.is_closed()
                                        && o.path == p.path
                                });
                                (p.id.clone(), p.path.clone(), shared)
                            })
                        };
                        if let Some((session_id, root, shared)) = session
                            && (pushed_from.is_some() || (turn_ended && !shared))
                        {
                            let found = tokio::task::spawn_blocking(move || match pushed_from {
                                Some(dir) => crate::session_pushes::pushed_branch_at(
                                    std::path::Path::new(&dir),
                                    true,
                                ),
                                None => crate::session_pushes::turn_end_branch(
                                    std::path::Path::new(&root),
                                ),
                            })
                            .await
                            .ok()
                            .flatten();
                            if let Some(pushed) = found {
                                let mut ws = workspace.lock();
                                if crate::session_pushes::record_pushed_branch(
                                    &mut ws.data.projects,
                                    &session_id,
                                    pushed,
                                ) {
                                    let mut cx = DaemonWorkspaceCx::new(
                                        &workspace_tick,
                                        &hook_runner,
                                        &hook_monitor,
                                    );
                                    ws.notify_data(&mut cx);
                                }
                            }
                            let _ = git_poll_trigger_tx
                                .send(GitPollTrigger::linked_worktrees(session_id));
                        }
                        CommandResult::Ok(None)
                    }

                    // ── Agent usage reports ──────────────────────────────────────
                    // Claude's status line: where its transcript is, which the
                    // usage poll reads the tokens from, and the cost it has
                    // counted, which goes on the session as it stands.
                    ActionRequest::AgentUsageReport {
                        terminal_id,
                        cost_usd,
                        transcript_path,
                    } => {
                        if let Some(path) = transcript_path {
                            agent_usage.record_transcript(&terminal_id, path.into());
                        }
                        if let Some(cost_usd) = cost_usd {
                            let mut ws = workspace.lock();
                            let session = ws
                                .find_project_for_terminal(&terminal_id)
                                .filter(|p| p.is_any_agent_session())
                                .map(|p| p.id.clone());
                            let changed = session.is_some_and(|session_id| {
                                ws.data
                                    .projects
                                    .iter_mut()
                                    .find(|p| p.id == session_id)
                                    .is_some_and(|p| {
                                        let next = crate::agent_usage::with_cost(
                                            p.agent_usage.as_ref(),
                                            cost_usd,
                                        );
                                        let changed = next.is_some();
                                        if changed {
                                            p.agent_usage = next;
                                        }
                                        changed
                                    })
                            });
                            if changed {
                                let mut cx = DaemonWorkspaceCx::new(
                                    &workspace_tick,
                                    &hook_runner,
                                    &hook_monitor,
                                );
                                ws.notify_data(&mut cx);
                            }
                        }
                        CommandResult::Ok(None)
                    }

                    ActionRequest::UndoSoftClose { terminal_id } => {
                        let mut cx =
                            DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
                        let mut ws = workspace.lock();
                        undo_soft_close_flow(
                            &deadlines,
                            &mut ws,
                            &mut focus_manager,
                            &terminals,
                            &terminal_id,
                            &mut cx,
                        );
                        CommandResult::Ok(None)
                    }

                    // ── Soft-close: finalize now ("Close now") ───────────────────
                    ActionRequest::CloseTerminalNow { terminal_id } => finalize_soft_close_now(
                        &workspace,
                        &backend,
                        &terminals,
                        &workspace_tick,
                        &hook_runner,
                        &hook_monitor,
                        &deadlines,
                        &terminal_id,
                    ),

                    // ── Close terminal: grace-aware soft close ───────────────────
                    // Faithful daemon-side port of the GUI's optimistic close. A
                    // busy terminal is ejected from the layout (mirrors to clients)
                    // but its PTY is kept alive for the grace period; the finalizer
                    // loop ([`crate::soft_close::run_soft_close_poll`]) kills it on
                    // expiry. Idle terminals and `grace == 0` keep the immediate
                    // close. The Undo / Close-now toast buttons are built here but
                    // are inert until the client wires their actions.
                    ActionRequest::CloseTerminal {
                        project_id,
                        terminal_id,
                    } => {
                        let grace = settings.lock().terminal_close_grace_secs;
                        let waiting = workspace
                            .lock()
                            .project(&project_id)
                            .and_then(|project| project.layout.as_ref())
                            .and_then(|layout| {
                                layout
                                    .find_terminal_path(&terminal_id)
                                    .and_then(|path| layout.get_at_path(&path))
                            })
                            .is_some_and(|node| node.start_page().is_some());

                        if grace == 0 || waiting {
                            // Feature off → immediate close (unchanged behavior).
                            // Snapshot settings BEFORE locking the workspace.
                            let app_settings = settings.lock().clone();
                            run_main_workspace_action(
                                ActionRequest::CloseTerminal {
                                    project_id,
                                    terminal_id,
                                },
                                &workspace,
                                &mut focus_manager,
                                &backend,
                                &terminals,
                                &app_settings,
                                &workspace_tick,
                                &hook_runner,
                                &hook_monitor,
                            )
                        } else {
                            // Probe busy-ness OFF the loop thread (forks
                            // tmux/lsof/pgrep). Hold NO locks across the await. Also
                            // grab the foreground command for the toast label.
                            let probe = {
                                let backend = backend.clone();
                                let tid = terminal_id.clone();
                                runtime.spawn_blocking(move || probe_busy(&*backend, &tid))
                            };
                            let (busy, command) = probe.await.unwrap_or((false, None));

                            if !busy {
                                // Idle → immediate close.
                                let app_settings = settings.lock().clone();
                                run_main_workspace_action(
                                    ActionRequest::CloseTerminal {
                                        project_id,
                                        terminal_id,
                                    },
                                    &workspace,
                                    &mut focus_manager,
                                    &backend,
                                    &terminals,
                                    &app_settings,
                                    &workspace_tick,
                                    &hook_runner,
                                    &hook_monitor,
                                )
                            } else {
                                // Soft close: eject the pane (mirrors back), keep the
                                // PTY, surface an Undo/Close-now toast, and arm the
                                // grace deadline for the finalizer loop. `None` from
                                // the flow means the terminal wasn't in the layout —
                                // fall back to an immediate close.
                                let toast = {
                                    let mut cx = DaemonWorkspaceCx::new(
                                        &workspace_tick,
                                        &hook_runner,
                                        &hook_monitor,
                                    );
                                    let mut ws = workspace.lock();
                                    begin_soft_close_flow(
                                        &deadlines,
                                        &mut ws,
                                        &mut focus_manager,
                                        &terminals,
                                        &project_id,
                                        &terminal_id,
                                        grace,
                                        command,
                                        &mut cx,
                                    )
                                };
                                match toast {
                                    Some(toast) => {
                                        if let Some(hm) = &hook_monitor {
                                            hm.push_toast(toast);
                                        }
                                        CommandResult::Ok(None)
                                    }
                                    None => {
                                        // Not in the layout — immediate close.
                                        let app_settings = settings.lock().clone();
                                        run_main_workspace_action(
                                            ActionRequest::CloseTerminal {
                                                project_id,
                                                terminal_id,
                                            },
                                            &workspace,
                                            &mut focus_manager,
                                            &backend,
                                            &terminals,
                                            &app_settings,
                                            &workspace_tick,
                                            &hook_runner,
                                            &hook_monitor,
                                        )
                                    }
                                }
                            }
                        }
                    }

                    // ── Clone project: run the blocking git off the reactor ──────
                    // Same split as `CreateWorktree` below, for the same reason —
                    // only more so: `git clone` is network-bound and unbounded in
                    // duration, so holding the workspace lock for it would freeze
                    // the daemon for however long the repo takes to fetch.
                    // Register an optimistic row (no layout → the client renders
                    // the "creating" placeholder), clone with NO lock held, then
                    // seed the layout + fire on_project_open + spawn PTYs under a
                    // brief lock. On failure the row is rolled back and toasted.
                    ActionRequest::CloneProject {
                        start_page,
                        url,
                        parent_dir,
                        directory,
                        name,
                    } => {
                        // Phase 0: validate + resolve the target, no lock held. An
                        // unusable URL or directory name fails the request outright
                        // instead of creating a row that vanishes a moment later.
                        let prepared = okena_git::validate_clone_url(&url)
                            .map_err(|e| e.to_string())
                            .and_then(|_| {
                                okena_workspace::actions::project::resolve_clone_target(
                                    &parent_dir,
                                    &directory,
                                )
                            });
                        match prepared {
                            Err(e) => CommandResult::Err(e),
                            Ok(target) => {
                                let target_path = target.to_string_lossy().into_owned();
                                let project_name =
                                    okena_workspace::actions::project::clone_project_name(
                                        &name, &directory,
                                    );
                                let app_settings = settings.lock().clone();
                                let registered = {
                                    let mut cx = DaemonWorkspaceCx::new(
                                        &workspace_tick,
                                        &hook_runner,
                                        &hook_monitor,
                                    );
                                    let mut ws = workspace.lock();
                                    let registered = ws.register_pending_project(
                                        project_name,
                                        target_path.clone(),
                                        WindowId::Main,
                                        &mut cx,
                                    );
                                    // Mark creating only on success, so a rejected
                                    // path claim propagates its own error.
                                    if let Ok(id) = &registered {
                                        ws.mark_creating_project(id);
                                    }
                                    let operation_epoch = ws.data_replacement_epoch();
                                    registered.map(|id| (id, operation_epoch))
                                };
                                match registered {
                                    Err(e) => CommandResult::Err(e),
                                    Ok((new_id, operation_epoch)) => 'start_clone: {
                                        let clone_command = match okena_git::start_clone_repository(
                                            &url,
                                            &target,
                                            {
                                                let workspace = workspace.clone();
                                                let workspace_tick = workspace_tick.clone();
                                                let hook_runner = hook_runner.clone();
                                                let hook_monitor = hook_monitor.clone();
                                                let project_id = new_id.clone();
                                                // git reports several updates a
                                                // second and each publish takes the
                                                // workspace lock and broadcasts a
                                                // snapshot to every client, so rate
                                                // limit. 100% always goes through so
                                                // a phase never appears to stall
                                                // short of finishing.
                                                let last: parking_lot::Mutex<Option<Instant>> =
                                                    parking_lot::Mutex::new(None);
                                                move |progress: okena_git::CloneProgress| {
                                                    {
                                                        let mut last = last.lock();
                                                        let now = Instant::now();
                                                        let due = progress.percent == 100
                                                            || last.is_none_or(|at| {
                                                                now.duration_since(at)
                                                                    >= CLONE_PROGRESS_INTERVAL
                                                            });
                                                        if !due {
                                                            return;
                                                        }
                                                        *last = Some(now);
                                                    }
                                                    let mut cx = DaemonWorkspaceCx::new(
                                                        &workspace_tick,
                                                        &hook_runner,
                                                        &hook_monitor,
                                                    );
                                                    let mut ws = workspace.lock();
                                                    if ws.set_creating_progress(
                                                        &project_id,
                                                        progress.summary(),
                                                    ) {
                                                        ws.notify_data(&mut cx);
                                                    }
                                                }
                                            },
                                        ) {
                                            Ok(command) => command,
                                            Err(error) => {
                                                let mut cx = DaemonWorkspaceCx::new(
                                                    &workspace_tick,
                                                    &hook_runner,
                                                    &hook_monitor,
                                                );
                                                let mut ws = workspace.lock();
                                                ws.finish_creating_project(&new_id);
                                                ws.remove_pending_project(&new_id);
                                                ws.notify_data(&mut cx);
                                                break 'start_clone CommandResult::Err(
                                                    error.to_string(),
                                                );
                                            }
                                        };
                                        let clone_cancellation = clone_command.cancellation();
                                        let workspace = workspace.clone();
                                        let workspace_tick = workspace_tick.clone();
                                        let hook_runner = hook_runner.clone();
                                        let hook_monitor = hook_monitor.clone();
                                        let backend = backend.clone();
                                        let terminals = terminals.clone();
                                        let app_settings = app_settings.clone();
                                        let new_id_task = new_id.clone();
                                        let cancel_on_drop =
                                            CancelCommandOnDrop::new(clone_cancellation);
                                        tokio::task::spawn_local(async move {
                                            // `spawn_blocking` itself cannot be aborted. Keep a
                                            // separate command-bus cancellation capability in
                                            // the async task so dropping this future at daemon
                                            // shutdown kills the git process tree and releases
                                            // the blocking waiter.
                                            let mut cancel_on_drop = cancel_on_drop;
                                            let git = tokio::task::spawn_blocking(move || {
                                                okena_git::finish_clone_repository(clone_command)
                                            })
                                            .await;
                                            cancel_on_drop.disarm();

                                            // The workspace was replaced under us (session
                                            // load / import): the row this clone belongs to
                                            // is gone. Unlike a worktree checkout, the
                                            // clone is left on disk — it is a plain
                                            // directory of the user's code, and deleting it
                                            // unprompted is worse than leaving it.
                                            if workspace.lock().data_replacement_epoch()
                                                != operation_epoch
                                            {
                                                log::info!(
                                                    "clone-project: ignoring stale completion for {new_id_task}"
                                                );
                                                return;
                                            }

                                            match git {
                                                Ok(Ok(())) => {
                                                    let mut cx = DaemonWorkspaceCx::new(
                                                        &workspace_tick,
                                                        &hook_runner,
                                                        &hook_monitor,
                                                    );
                                                    let mut ws = workspace.lock();
                                                    // Seeds the layout, then fires on_project_open.
                                                    ws.finish_pending_project(
                                                        &new_id_task,
                                                        &app_settings.hooks,
                                                        &mut cx,
                                                    );
                                                    if start_page {
                                                        ws.defer_initial_terminals(
                                                            &new_id_task,
                                                            &mut cx,
                                                        );
                                                    }
                                                    // Clear creating BEFORE spawning —
                                                    // spawn_uninitialized_terminals no-ops
                                                    // while the project is creating.
                                                    ws.finish_creating_project(&new_id_task);
                                                    let _ = spawn_uninitialized_terminals(
                                                        &mut ws,
                                                        &new_id_task,
                                                        &*backend,
                                                        &terminals,
                                                        &app_settings,
                                                        None,
                                                        &mut cx,
                                                    );
                                                    ws.notify_data(&mut cx);
                                                }
                                                result => {
                                                    // Two renderings: the whole
                                                    // thing for the log, git's own
                                                    // error line for the toast.
                                                    let (msg, detail) = match result {
                                                        Ok(Err(e)) => {
                                                            (e.to_string(), e.user_detail())
                                                        }
                                                        Err(join) => {
                                                            let m = format!(
                                                                "clone task failed: {join}"
                                                            );
                                                            (m.clone(), m)
                                                        }
                                                        Ok(Ok(())) => {
                                                            unreachable!("success handled above")
                                                        }
                                                    };
                                                    // Roll the optimistic row back. Clear
                                                    // creating FIRST — remove_pending_project
                                                    // skips projects still marked creating.
                                                    {
                                                        let mut cx = DaemonWorkspaceCx::new(
                                                            &workspace_tick,
                                                            &hook_runner,
                                                            &hook_monitor,
                                                        );
                                                        let mut ws = workspace.lock();
                                                        ws.finish_creating_project(&new_id_task);
                                                        ws.remove_pending_project(&new_id_task);
                                                        ws.notify_data(&mut cx);
                                                    }
                                                    log::error!(
                                                        "clone-project: {url} failed: {msg}"
                                                    );
                                                    if let Some(hm) = &hook_monitor {
                                                        hm.push_toast(
                                                            okena_state::Toast::error(
                                                                "Clone failed",
                                                            )
                                                            .with_detail(detail),
                                                        );
                                                    }
                                                }
                                            }
                                        });
                                        // OPTIMISTIC reply, same contract as
                                        // `CreateWorktree`: `pending: true` means the
                                        // checkout is still running, so `path` does not
                                        // exist on disk yet.
                                        CommandResult::Ok(Some(serde_json::json!({
                                            "project_id": new_id,
                                            "path": target_path,
                                            "pending": true,
                                        })))
                                    }
                                }
                            }
                        }
                    }

                    // ── Create worktree: run the blocking git off the reactor ────
                    // `git fetch` + `git worktree add` are network/disk-heavy (up to
                    // seconds on a cold fetch). Routing them through the synchronous
                    // `execute_action` path holds the workspace lock the whole time,
                    // stalling EVERY other daemon action. Split it (mirroring the
                    // `CloseTerminal` busy-probe): resolve paths under a brief lock,
                    // run the git on a blocking thread with NO lock held, then do the
                    // fast workspace mutation (register project + fire on_worktree_create
                    // + spawn PTYs) under the lock.
                    // `window` is desktop placement, pushed by the server after
                    // success; the daemon only rejects a malformed id.
                    ActionRequest::CreateWorktree {
                        window: Some(ref raw),
                        ..
                    } if WindowId::from_wire(raw).is_none() => {
                        CommandResult::Err(format!("invalid window id: {raw}"))
                    }
                    ActionRequest::CreateWorktree {
                        project_id,
                        branch,
                        create_branch,
                        window: _,
                        layout,
                        terminal_name,
                        wait,
                        start_page,
                    } => {
                        let defer_terminal =
                            start_page && !wait && layout.is_none() && terminal_name.is_none();
                        // Phase 0: resolve paths. Read settings first, then the
                        // workspace (settings-before-workspace lock order), and drop
                        // both before the blocking git runs.
                        let template = settings.lock().worktree.path_template.clone();
                        let prepared = {
                            let ws = workspace.lock();
                            ws.project(&project_id).map(|p| {
                                let (git_root, subdir) = okena_git::resolve_git_root_and_subdir(
                                    std::path::Path::new(&p.path),
                                );
                                let (worktree_path, wt_project_path) =
                                    okena_git::compute_target_paths(
                                        &git_root, &subdir, &template, &branch,
                                    );
                                (git_root, worktree_path, wt_project_path)
                            })
                        };
                        // Refused here, before the optimistic row: a background
                        // failure reaches a caller without `wait` only as a toast.
                        let prepared =
                            prepared.map(|(git_root, worktree_path, wt_project_path)| {
                                match okena_git::branch_in_use(&git_root, &branch, create_branch) {
                                    Some(in_use) => Err(workspace
                                        .lock()
                                        .branch_in_use_message(&project_id, &in_use)),
                                    None => Ok((git_root, worktree_path, wt_project_path)),
                                }
                            });

                        match prepared {
                            None => CommandResult::Err(format!("project not found: {project_id}")),
                            Some(Err(error)) => CommandResult::Err(error),
                            Some(Ok((git_root, worktree_path, wt_project_path))) => {
                                // OPTIMISTIC CREATE (symmetric with the optimistic close):
                                // register the worktree row NOW — deferred hooks, no
                                // terminals, layout stays None so the client renders the
                                // "Setting up worktree…" placeholder — then return Ok and
                                // run the slow `git worktree add` checkout in the
                                // BACKGROUND. Previously the checkout was awaited before the
                                // row was even created, so its (repo-scaling) duration WAS
                                // the perceived latency. When the checkout finishes we seed
                                // the layout + spawn the PTY + fire on_worktree_create; on
                                // failure we roll the row back + toast.
                                let app_settings = settings.lock().clone();
                                let new_id = {
                                    let mut cx = DaemonWorkspaceCx::new(
                                        &workspace_tick,
                                        &hook_runner,
                                        &hook_monitor,
                                    );
                                    let mut ws = workspace.lock();
                                    let registered = ws.register_worktree_project_deferred_hooks(
                                        &project_id,
                                        &branch,
                                        &git_root,
                                        &worktree_path,
                                        &wt_project_path,
                                        &app_settings.hooks,
                                        WindowId::Main,
                                        &mut cx,
                                    );
                                    // Mark creating only on success; propagate the
                                    // registration error (parent-missing OR the
                                    // same-branch/path dedupe) to the caller instead of
                                    // masking it as "project not found".
                                    if let Ok(id) = &registered {
                                        ws.mark_creating_project(id);
                                    }
                                    let operation_epoch = ws.data_replacement_epoch();
                                    registered.map(|id| (id, operation_epoch))
                                };
                                match new_id {
                                    Err(e) => CommandResult::Err(e),
                                    Ok((new_id, operation_epoch)) => {
                                        let workspace = workspace.clone();
                                        let workspace_tick = workspace_tick.clone();
                                        let hook_runner = hook_runner.clone();
                                        let hook_monitor = hook_monitor.clone();
                                        let backend = backend.clone();
                                        let terminals = terminals.clone();
                                        let app_settings = app_settings.clone();
                                        let git_root = git_root.clone();
                                        let branch = branch.clone();
                                        let worktree_path = worktree_path.clone();
                                        let new_id_task = new_id.clone();
                                        let wt_project_path_task = wt_project_path.clone();
                                        // `wait`: the task answers once the worktree is
                                        // ready or rolled back.
                                        let waiter = if wait { reply.take() } else { None };
                                        tokio::task::spawn_local(async move {
                                            let git = {
                                                let git_root = git_root.clone();
                                                let branch = branch.clone();
                                                let target =
                                                    std::path::PathBuf::from(&worktree_path);
                                                tokio::task::spawn_blocking(move || {
                                                    if !create_branch {
                                                        return okena_git::create_worktree(
                                                            &git_root, &branch, &target, false,
                                                        );
                                                    }
                                                    let default =
                                                        okena_git::get_default_branch(&git_root);
                                                    let created =
                                                        okena_git::create_worktree_with_start_point(
                                                            &git_root,
                                                            &branch,
                                                            &target,
                                                            default.as_deref(),
                                                        );
                                                    // Only a branch started from the default is freshened:
                                                    // fast-forwarding an existing local or remote branch
                                                    // would move it onto the default.
                                                    if matches!(
                                                        created,
                                                        Ok(okena_git::WorktreeBranch::Created)
                                                    ) && let Some(default_branch) = default
                                                    {
                                                        okena_git::fetch_and_fast_forward(
                                                            &git_root,
                                                            &target,
                                                            &default_branch,
                                                        );
                                                    }
                                                    created.map(drop)
                                                })
                                                .await
                                            };
                                            // Worktree setup, first half: files, on the
                                            // blocking pool with no lock held. Before the
                                            // staleness check, so nothing awaits between
                                            // that check and the workspace mutation below.
                                            let (setup, setup_report) = if matches!(&git, Ok(Ok(()))) {
                                                let project_setup = workspace
                                                    .lock()
                                                    .worktree_setup_owner(&new_id_task)
                                                    .map(|owner| owner.worktree_setup.clone())
                                                    .unwrap_or_default();
                                                let main_root = git_root.clone();
                                                let worktree_root =
                                                    std::path::PathBuf::from(&worktree_path);
                                                let secrets = app_settings.secrets.clone();
                                                tokio::task::spawn_blocking(move || {
                                                    crate::worktree_setup::apply_files_with_system_secrets(
                                                        &project_setup,
                                                        &main_root,
                                                        &worktree_root,
                                                        &secrets,
                                                    )
                                                })
                                                .await
                                                .unwrap_or_else(|join| {
                                                    log::error!(
                                                        "worktree-setup: task failed: {join}"
                                                    );
                                                    Default::default()
                                                })
                                            } else {
                                                Default::default()
                                            };
                                            let stale = workspace.lock().data_replacement_epoch()
                                                != operation_epoch;
                                            if stale {
                                                log::info!(
                                                    "worktree-create: ignoring stale completion for {new_id_task}"
                                                );
                                                if matches!(&git, Ok(Ok(()))) {
                                                    let _ =
                                                        tokio::task::spawn_blocking(move || {
                                                            cleanup_created_worktree_if_unclaimed(
                                                                &workspace,
                                                                std::path::Path::new(
                                                                    &worktree_path,
                                                                ),
                                                                &git_root,
                                                            );
                                                        })
                                                        .await;
                                                }
                                                if let Some(waiter) = waiter {
                                                    let _ = waiter.send(CommandResult::Err(
                                                        "the workspace was replaced while the worktree was being created"
                                                            .to_string(),
                                                    ));
                                                }
                                                return;
                                            }
                                            match git {
                                                Ok(Ok(())) => {
                                                    {
                                                        let mut cx = DaemonWorkspaceCx::new(
                                                            &workspace_tick,
                                                            &hook_runner,
                                                            &hook_monitor,
                                                        );
                                                        let mut ws = workspace.lock();
                                                        // Second half: ports, under the lock,
                                                        // still before the hook fires.
                                                        crate::worktree_setup::finish(
                                                            &mut ws,
                                                            &new_id_task,
                                                            &setup,
                                                            setup_report,
                                                            app_settings.worktree_ports,
                                                            &mut cx,
                                                        );
                                                        if layout == Some(WorktreeLayout::Single) {
                                                            ws.use_single_terminal_layout(
                                                                &new_id_task,
                                                            );
                                                        }
                                                        // Seeds the layout from the parent unless set
                                                        // above, then fires on_worktree_create.
                                                        ws.fire_worktree_hooks(
                                                            &new_id_task,
                                                            &app_settings.hooks,
                                                            &mut cx,
                                                        );
                                                        if defer_terminal {
                                                            ws.defer_initial_terminals(
                                                                &new_id_task,
                                                                &mut cx,
                                                            );
                                                        }
                                                        // Clear creating BEFORE spawning — spawn_uninitialized_terminals
                                                        // no-ops while is_creating (guards against spawning into a
                                                        // not-yet-checked-out worktree). The checkout is done here, so the
                                                        // dir exists and the PTYs must actually spawn.
                                                        ws.finish_creating_project(&new_id_task);
                                                        let spawned = spawn_uninitialized_terminals(
                                                            &mut ws,
                                                            &new_id_task,
                                                            &*backend,
                                                            &terminals,
                                                            &app_settings,
                                                            None,
                                                            &mut cx,
                                                        );
                                                        if let Some(name) = terminal_name {
                                                            ws.name_first_terminal(
                                                                &new_id_task,
                                                                name,
                                                                &mut cx,
                                                            );
                                                        }
                                                        ws.notify_data(&mut cx);
                                                        if let Some(waiter) = waiter {
                                                            let _ = waiter.send(
                                                                created_worktree_reply(
                                                                    &ws,
                                                                    &new_id_task,
                                                                    &wt_project_path_task,
                                                                    spawned,
                                                                ),
                                                            );
                                                        }
                                                    }
                                                }
                                                result => {
                                                    let msg = match result {
                                                        Ok(Err(
                                                            okena_git::GitError::WorktreeExists {
                                                                path,
                                                            },
                                                        )) => format!(
                                                            "Directory '{}' already exists",
                                                            path.display()
                                                        ),
                                                        Ok(Err(e)) => e.to_string(),
                                                        Err(join) => format!(
                                                            "worktree creation task failed: {join}"
                                                        ),
                                                        Ok(Ok(())) => {
                                                            unreachable!("success handled above")
                                                        }
                                                    };
                                                    // Roll the optimistic row back. Clear creating
                                                    // FIRST — remove_stale_worktree skips creating
                                                    // projects.
                                                    let terminal_ids = {
                                                        let mut cx = DaemonWorkspaceCx::new(
                                                            &workspace_tick,
                                                            &hook_runner,
                                                            &hook_monitor,
                                                        );
                                                        let mut ws = workspace.lock();
                                                        ws.finish_creating_project(&new_id_task);
                                                        ws.remove_stale_worktree(
                                                            &new_id_task,
                                                            &mut cx,
                                                        );
                                                        ws.notify_data(&mut cx);
                                                        ws.drain_pending_terminal_kills()
                                                    };
                                                    for terminal_id in terminal_ids {
                                                        backend.kill(&terminal_id);
                                                        terminals.lock().remove(&terminal_id);
                                                    }
                                                    log::error!(
                                                        "worktree-create: {branch} failed: {msg}"
                                                    );
                                                    if let Some(waiter) = waiter {
                                                        let _ = waiter
                                                            .send(CommandResult::Err(msg.clone()));
                                                    }
                                                    if let Some(hm) = &hook_monitor {
                                                        hm.push_toast(okena_state::Toast::error(
                                                            msg,
                                                        ));
                                                    }
                                                    // A failed git command does not prove ownership of
                                                    // anything left at the target, so cleanup is manual.
                                                }
                                            }
                                        });
                                        // OPTIMISTIC reply: the row exists but the
                                        // checkout is still running in the background,
                                        // so `path` does NOT exist on disk yet.
                                        // `pending: true` is the machine-readable signal
                                        // that callers (REST/CLI/agents) must not treat
                                        // this path as ready — it materializes when the
                                        // background checkout finishes, or the row is
                                        // removed from state (+ a toast) on failure. Old
                                        // clients that ignore unknown fields keep working.
                                        CommandResult::Ok(Some(serde_json::json!({
                                            "project_id": new_id,
                                            "path": wt_project_path,
                                            "pending": true,
                                        })))
                                    }
                                }
                            }
                        }
                    }

                    // ── Close worktree: run the blocking git removal off the reactor ─
                    // A plain (non-merge) close of a worktree with NO before_remove
                    // hook does a bare `git worktree remove`, whose expensive status
                    // checks + directory delete can block for SECONDS on a busy
                    // worktree (Docker holding files, a large tree), freezing the whole
                    // UI. Run that git off the command-loop thread: snapshot inputs +
                    // fire on_worktree_close under a brief lock, remove the git worktree
                    // on spawn_blocking with NO lock held, then finalize state under the
                    // lock. Merge closes run their whole Git pipeline in a detached
                    // task; before_remove-hook closes finish from the PTY-exit loop.
                    ActionRequest::CloseWorktree {
                        project_id,
                        merge,
                        stash,
                        fetch,
                        push,
                        delete_branch,
                    } => {
                        let global_hooks = settings.lock().hooks.clone();
                        if merge {
                            spawn_merge_worktree_close(
                                project_id,
                                stash,
                                fetch,
                                push,
                                delete_branch,
                                global_hooks,
                                &workspace,
                                &workspace_tick,
                                &hook_runner,
                                &hook_monitor,
                                &runtime,
                                &backend,
                                &terminals,
                                &settings,
                                &service_manager,
                                &service_tick,
                            )
                        } else if workspace.lock().is_project_closing(&project_id) {
                            CommandResult::Err("worktree is already closing".to_string())
                        } else {
                            let plan = {
                                let mut cx = DaemonWorkspaceCx::new(
                                    &workspace_tick,
                                    &hook_runner,
                                    &hook_monitor,
                                );
                                let mut ws = workspace.lock();
                                let fast = ws.project(&project_id).is_some_and(|project| {
                                    project.worktree_info.is_some()
                                        && project.hooks.worktree.before_remove.is_none()
                                        && global_hooks.worktree.before_remove.is_none()
                                });
                                if fast {
                                    Some((
                                        ws.data_replacement_epoch(),
                                        ws.begin_worktree_removal(
                                            &project_id,
                                            &global_hooks,
                                            &mut cx,
                                        ),
                                    ))
                                } else {
                                    None
                                }
                            };
                            match plan {
                                None => {
                                    let app_settings = settings.lock().clone();
                                    run_main_workspace_action(
                                        ActionRequest::CloseWorktree {
                                            project_id,
                                            merge: false,
                                            stash,
                                            fetch,
                                            push,
                                            delete_branch,
                                        },
                                        &workspace,
                                        &mut focus_manager,
                                        &backend,
                                        &terminals,
                                        &app_settings,
                                        &workspace_tick,
                                        &hook_runner,
                                        &hook_monitor,
                                    )
                                }
                                Some((_, Err(error))) => CommandResult::Err(error),
                                Some((operation_epoch, Ok(plan))) => {
                                    spawn_background_worktree_removal(
                                        plan,
                                        operation_epoch,
                                        false,
                                        false,
                                        &[],
                                        &global_hooks,
                                        &workspace,
                                        &workspace_tick,
                                        &hook_runner,
                                        &hook_monitor,
                                        &backend,
                                        &terminals,
                                        &settings,
                                        &service_manager,
                                        &service_tick,
                                        &runtime,
                                    )
                                }
                            }
                        }
                    }

                    // ── Direct worktree removal: keeps its authoritative reply ──
                    ActionRequest::RemoveWorktreeProject { project_id, force } => {
                        let trigger =
                            git_poll_trigger_for_action(&ActionRequest::RemoveWorktreeProject {
                                project_id: project_id.clone(),
                                force,
                            });
                        let global_hooks = settings.lock().hooks.clone();
                        let app_settings = settings.lock().clone();
                        // Claim + plan under one lock HERE, on the loop: the
                        // operation detaches next, and a close arriving during
                        // its preflight must lose to the caller who asked first.
                        let claimed = claim_worktree_removal(
                            &project_id,
                            &global_hooks,
                            &workspace,
                            &workspace_tick,
                            &hook_runner,
                            &hook_monitor,
                        );
                        match claimed {
                            Err(error) => CommandResult::Err(error),
                            Ok((plan, project_path)) => {
                                let workspace = workspace.clone();
                                let workspace_tick = workspace_tick.clone();
                                let hook_runner = hook_runner.clone();
                                let hook_monitor = hook_monitor.clone();
                                let backend = backend.clone();
                                let terminals = terminals.clone();
                                let service_manager = service_manager.clone();
                                let service_tick = service_tick.clone();
                                let deadlines = deadlines.clone();
                                let runtime = runtime.clone();
                                let git_poll_trigger_tx = git_poll_trigger_tx.clone();
                                spawn_owned_project_operation(reply, async move {
                                    let mut focus_manager = FocusManager::new();
                                    let result = run_worktree_removal_plan(
                                        plan,
                                        project_path,
                                        force,
                                        global_hooks,
                                        &workspace,
                                        &workspace_tick,
                                        &hook_runner,
                                        &hook_monitor,
                                        &mut focus_manager,
                                        &backend,
                                        &terminals,
                                        &app_settings,
                                        &service_manager,
                                        &service_tick,
                                        &deadlines,
                                        &runtime,
                                        move |roots| inspect_compose_containers(&roots),
                                        |plan, force| plan.remove(force),
                                    )
                                    .await;
                                    send_git_poll_trigger_after_success(
                                        &result,
                                        trigger,
                                        &git_poll_trigger_tx,
                                    );
                                    result
                                });
                                continue;
                            }
                        }
                    }

                    // ── Force-remove a checkout Git no longer tracks ──
                    // Same teardown/recovery pipeline as the standard removal;
                    // only the plan differs, because no Git operation can reach
                    // an orphaned checkout.
                    ActionRequest::ForceRemoveWorktreeProject { project_id } => {
                        let global_hooks = settings.lock().hooks.clone();
                        let app_settings = settings.lock().clone();
                        let workspace = workspace.clone();
                        let workspace_tick = workspace_tick.clone();
                        let hook_runner = hook_runner.clone();
                        let hook_monitor = hook_monitor.clone();
                        let backend = backend.clone();
                        let terminals = terminals.clone();
                        let service_manager = service_manager.clone();
                        let service_tick = service_tick.clone();
                        let deadlines = deadlines.clone();
                        let runtime = runtime.clone();
                        // Claim + plan on the loop, as the standard removal does.
                        let planned = {
                            let mut ws = workspace.lock();
                            claim_owned_project_operation(&mut ws, &project_id).and_then(|()| {
                                let project_path =
                                    ws.project(&project_id).map(|project| project.path.clone());
                                let planned = match (
                                    ws.begin_orphaned_worktree_removal(&project_id),
                                    project_path,
                                ) {
                                    (Ok(plan), Some(project_path)) => Ok((plan, project_path)),
                                    (Err(error), _) => Err(error),
                                    (Ok(_), None) => {
                                        Err(format!("project not found: {project_id}"))
                                    }
                                };
                                if planned.is_err() {
                                    ws.finish_closing_project(&project_id);
                                }
                                planned
                            })
                        };
                        match planned {
                            Err(error) => CommandResult::Err(error),
                            Ok((plan, project_path)) => {
                                spawn_owned_project_operation(reply, async move {
                                    let mut focus_manager = FocusManager::new();
                                    run_worktree_removal_plan(
                                        plan,
                                        project_path,
                                        true,
                                        global_hooks,
                                        &workspace,
                                        &workspace_tick,
                                        &hook_runner,
                                        &hook_monitor,
                                        &mut focus_manager,
                                        &backend,
                                        &terminals,
                                        &app_settings,
                                        &service_manager,
                                        &service_tick,
                                        &deadlines,
                                        &runtime,
                                        move |roots| inspect_compose_containers(&roots),
                                        |plan, force| plan.remove(force),
                                    )
                                    .await
                                });
                                continue;
                            }
                        }
                    }

                    ActionRequest::RenameProjectDirectory {
                        project_id,
                        new_name,
                    } => {
                        let trigger =
                            git_poll_trigger_for_action(&ActionRequest::RenameProjectDirectory {
                                project_id: project_id.clone(),
                                new_name: new_name.clone(),
                            });
                        let app_settings = settings.lock().clone();
                        // Claim + snapshot on the loop, before detaching.
                        let claimed =
                            claim_project_directory_rename(&project_id, &new_name, &workspace);
                        let claimed = match claimed {
                            Ok(claimed) => claimed,
                            Err(error) => {
                                if let Some(reply) = reply {
                                    let _ = reply.send(CommandResult::Err(error));
                                }
                                continue;
                            }
                        };
                        let workspace = workspace.clone();
                        let workspace_tick = workspace_tick.clone();
                        let hook_runner = hook_runner.clone();
                        let hook_monitor = hook_monitor.clone();
                        let backend = backend.clone();
                        let terminals = terminals.clone();
                        let service_manager = service_manager.clone();
                        let service_tick = service_tick.clone();
                        let deadlines = deadlines.clone();
                        let runtime = runtime.clone();
                        let git_poll_trigger_tx = git_poll_trigger_tx.clone();
                        spawn_owned_project_operation(reply, async move {
                            let result = run_project_directory_rename(
                                claimed,
                                project_id,
                                new_name,
                                &workspace,
                                &workspace_tick,
                                &hook_runner,
                                &hook_monitor,
                                &backend,
                                &terminals,
                                &app_settings,
                                &service_manager,
                                &service_tick,
                                &deadlines,
                                &runtime,
                                move |roots| inspect_compose_containers(&roots),
                                |plan| plan.execute(),
                            )
                            .await;
                            send_git_poll_trigger_after_success(
                                &result,
                                trigger,
                                &git_poll_trigger_tx,
                            );
                            result
                        });
                        continue;
                    }

                    // ── Add a project that may nest: read repositories off the lock ──
                    ActionRequest::AddProject {
                        start_page,
                        name,
                        path,
                        nest_worktree: true,
                    } => {
                        let app_settings = settings.lock().clone();
                        let candidates = workspace.lock().worktree_parent_candidates();
                        let placement = {
                            let path = path.clone();
                            let candidates = candidates.clone();
                            runtime
                                .spawn_blocking(move || {
                                    worktree_placement(std::path::Path::new(&path), &candidates)
                                })
                                .await
                                .ok()
                        };
                        run_main_workspace_mutation(
                            &workspace,
                            &backend,
                            &terminals,
                            &workspace_tick,
                            &hook_runner,
                            &hook_monitor,
                            |ws, deferred_backend, cx| {
                                add_project_nesting_worktree(
                                    ws,
                                    WindowId::Main,
                                    name,
                                    path,
                                    start_page,
                                    placement.map(|placement| (candidates, placement)),
                                    deferred_backend,
                                    &terminals,
                                    &app_settings,
                                    cx,
                                )
                                .into_command_result()
                            },
                        )
                    }

                    // ── Delete project: resolve its checkout off the lock ────────
                    ActionRequest::DeleteProject { project_id } => {
                        let app_settings = settings.lock().clone();
                        delete_project_resolved_off_lock(
                            project_id,
                            &workspace,
                            &mut focus_manager,
                            &backend,
                            &terminals,
                            &app_settings,
                            &workspace_tick,
                            &hook_runner,
                            &hook_monitor,
                            &runtime,
                        )
                        .await
                    }

                    // ── Default: workspace-scoped action ─────────────────────────
                    action => {
                        let git_poll_trigger = git_poll_trigger_for_action(&action);
                        let presentation_only_window = matches!(
                            &action,
                            ActionRequest::FocusTerminal { .. }
                                | ActionRequest::SetProjectLayout { .. }
                                | ActionRequest::SetOverviewStatusLanes { .. }
                        );
                        // Resolve the action's explicit target window (if any)
                        // BEFORE moving `action` into `execute_action`. The daemon
                        // serves only the synthetic main window. FocusTerminal,
                        // SetProjectLayout and SetOverviewStatusLanes run here for
                        // an extra UI window too; the
                        // other per-window actions are only validated, and the
                        // server pushes them to the desktop that owns the window.
                        let parsed_target = match action.target_window() {
                            None => Ok(None),
                            Some(s) => match WindowId::from_wire(s) {
                                Some(wid) => Ok(Some(wid)),
                                None => Err(s.to_string()),
                            },
                        };
                        match parsed_target {
                            Err(bad) => {
                                // Malformed window id: rejected up front.
                                CommandResult::Err(format!("invalid window id: {bad}"))
                            }
                            Ok(Some(WindowId::Extra(uuid))) if !presentation_only_window => {
                                validate_extra_window_action(&action, &workspace.lock())
                                    .unwrap_or_else(|| {
                                        CommandResult::Err(format!("window not found: {uuid}"))
                                    })
                            }
                            Ok(_) => {
                                // Snapshot app settings to thread into the gpui-free
                                // `execute_action` (hooks / worktree template /
                                // default shell). Read before locking the workspace.
                                // The daemon always targets `WindowId::Main`; the
                                // mutators notify via `cx` themselves, so there is no
                                // separate `cx.notify()` like the GUI's view-refresh.
                                let app_settings = settings.lock().clone();
                                let result = run_main_workspace_action(
                                    action,
                                    &workspace,
                                    &mut focus_manager,
                                    &backend,
                                    &terminals,
                                    &app_settings,
                                    &workspace_tick,
                                    &hook_runner,
                                    &hook_monitor,
                                );
                                send_git_poll_trigger_after_success(
                                    &result,
                                    git_poll_trigger,
                                    &git_poll_trigger_tx,
                                );
                                result
                            }
                        }
                    }
                }
            }

            RemoteCommand::ResizeFromConnection {
                terminal_id,
                cols,
                rows,
                connection_id,
            } => {
                if !okena_terminal::terminal::claim_remote_resize_if_allowed(
                    &terminal_id,
                    &connection_id,
                ) {
                    // Denied: reply with the authoritative size so the stream
                    // handler can correct the client's optimistically-resized
                    // grid and make it cede (server_owns), instead of leaving
                    // it silently diverged from the PTY.
                    let denied_size = terminals
                        .lock()
                        .get(&terminal_id)
                        .map(|term| term.resize_state.lock().size);
                    match denied_size {
                        Some(size) => CommandResult::Ok(Some(serde_json::json!({
                            "denied": true,
                            "cols": size.cols,
                            "rows": size.rows,
                        }))),
                        None => CommandResult::Ok(None),
                    }
                } else {
                    let app_settings = settings.lock().clone();
                    run_main_workspace_action(
                        ActionRequest::Resize {
                            terminal_id,
                            cols,
                            rows,
                        },
                        &workspace,
                        &mut focus_manager,
                        &backend,
                        &terminals,
                        &app_settings,
                        &workspace_tick,
                        &hook_runner,
                        &hook_monitor,
                    )
                }
            }
            RemoteCommand::ActionFromConnection { .. } => {
                CommandResult::Err("internal action normalization error".to_string())
            }

            // ── GetState: full workspace snapshot ────────────────────────────
            // Turned into a plain action before this match.
            RemoteCommand::ClaimedStart(_) => {
                CommandResult::Err("a claimed start reached the wrong arm".into())
            }
            RemoteCommand::GetState => {
                // Taken before the state locks: the hub has its own lock.
                let (claude_dialogs, claude_sessions, claude_pr_links) = claude_hub
                    .upgrade()
                    .map(|hub| {
                        // Terminals close through many paths; this sees all of them.
                        hub.retain_terminals(&known_terminal_ids(&terminals, &workspace));
                        (
                            hub.dialog_counts(),
                            hub.session_terminals(),
                            hub.session_pr_links(),
                        )
                    })
                    .unwrap_or_default();
                // The board the snapshot's status ids refer to. Read and
                // released before the state locks below.
                let status_board = settings.lock().status_board.to_api();
                // Lock order: workspace first, then service manager (kept
                // consistent across the loop). The whole arm is synchronous, so
                // both guards drop before the next `recv().await`.
                let ws = workspace.lock();
                let sm = service_manager.lock();
                let sv = *state_version.borrow();
                let git_statuses = git_status_tx.borrow().clone();
                let data = ws.data();

                // Build terminal size map from the registry.
                let size_map: HashMap<String, (u16, u16)> = {
                    let registry = terminals.lock();
                    registry
                        .iter()
                        .map(|(id, term)| {
                            let size = term.resize_state.lock().size;
                            (id.clone(), (size.cols, size.rows))
                        })
                        .collect()
                };
                let mut live_terminal_ids: Vec<String> = size_map.keys().cloned().collect();
                live_terminal_ids.sort();

                // Agent status is runtime-only and lives on the terminal
                // registry, so gather it alongside the terminal sizes.
                let agent_statuses: HashMap<String, okena_core::agent_status::AgentStatus> = {
                    let registry = terminals.lock();
                    registry
                        .iter()
                        .filter_map(|(id, term)| {
                            term.agent_status().map(|status| (id.clone(), status))
                        })
                        .collect()
                };

                // Source of truth for runtime visibility (per-window viewport).
                let hidden_project_ids = &data.main_window.hidden_project_ids;

                // Pre-build the per-project wire service lists from THIS caller's
                // `ServiceManager` (keeps the `okena-services` dependency in the
                // daemon; the shared builder in `okena-app-core` never sees it).
                // The `ServiceInstance -> ApiServiceInfo` mapping is
                // `ServiceInstance::to_api`, shared with the GUI loop.
                let services_by_project: HashMap<String, Vec<ApiServiceInfo>> = data
                    .projects
                    .iter()
                    .map(|p| {
                        let services = sm
                            .services_for_project(&p.id)
                            .into_iter()
                            .map(|inst| inst.to_api())
                            .collect();
                        (p.id.clone(), services)
                    })
                    .collect();

                // The daemon serves a SINGLE synthetic main window (ported from
                // the former GUI-headless windows resolver). No GUI, so it's always
                // "active" and has no per-window focus/fullscreen/bounds. Its
                // hidden set is the daemon's own (`SetProjectShowInOverview`);
                // desktops keep separate per-window hidden sets.
                let visible_project_ids: Vec<String> = ws
                    .visible_projects(WindowId::Main, None, false)
                    .iter()
                    .map(|p| p.id.clone())
                    .collect();
                let windows = vec![ApiWindow {
                    id: "main".into(),
                    kind: "main".into(),
                    active: true,
                    focused_project_id: None,
                    focused_terminal_id: None,
                    fullscreen: None,
                    visible_project_ids,
                    folder_filter: None,
                    bounds: None,
                    sidebar_open: None,
                }];

                // Hook execution history so thin clients can render the hook
                // log (the hooks run here on the daemon, not on the client).
                let hooks = hook_monitor
                    .as_ref()
                    .map(|m| m.history().iter().map(|e| e.to_api()).collect())
                    .unwrap_or_default();

                // Shared projection: ordered projects + folders + flat back-compat
                // fields → `StateResponse` (identical to the GUI loop).
                let mut resp = build_state_response(
                    sv,
                    data,
                    &git_statuses,
                    &services_by_project,
                    hidden_project_ids,
                    &size_map,
                    &agent_activity.activities(),
                    &agent_statuses,
                    windows,
                    hooks,
                );
                resp.claude_dialogs = claude_dialogs;
                resp.claude_sessions = claude_sessions;
                resp.claude_pr_links = claude_pr_links;
                resp.live_terminal_ids = live_terminal_ids;
                resp.status_board = Some(status_board);
                resp.terminal_attention = {
                    let registry = terminals.lock();
                    registry
                        .iter()
                        .filter_map(|(id, term)| match term.attention() {
                            (None, None) => None,
                            (bell_at, notification_at) => Some((
                                id.clone(),
                                okena_core::api::ApiTerminalAttention {
                                    bell_at,
                                    notification_at,
                                },
                            )),
                        })
                        .collect()
                };
                if let Some(host) = &extension_host {
                    resp.extensions = host.snapshot();
                }
                // The spaces and which one is showing, so every client can draw
                // the selector and tell which of the projects it was sent
                // belong to the space showing.
                {
                    let s = settings.lock();
                    resp.spaces = okena_app_core::remote_snapshot::build_spaces(
                        &s.spaces,
                        &resp.projects,
                    );
                    resp.active_space = s.active_space.clone();
                    resp.orchestrator_enabled = s.automations.orchestrator.enabled;
                }

                // `match` (not `.expect`) so the daemon-core crate stays clean
                // under `clippy::expect_used` had it been enabled — the serialize
                // is unreachable-fail for a well-formed DTO.
                match serde_json::to_value(resp) {
                    Ok(v) => CommandResult::Ok(Some(v)),
                    Err(e) => CommandResult::Err(format!("failed to serialize state: {e}")),
                }
            }

            // ── GetTerminalSizes ─────────────────────────────────────────────
            RemoteCommand::GetTerminalSizes { terminal_ids } => {
                let terms = terminals.lock();
                let mut sizes: HashMap<String, (u16, u16)> = HashMap::new();
                for id in &terminal_ids {
                    if let Some(term) = terms.get(id) {
                        let s = term.resize_state.lock().size;
                        sizes.insert(id.clone(), (s.cols, s.rows));
                    }
                }
                match serde_json::to_value(sizes) {
                    Ok(v) => CommandResult::Ok(Some(v)),
                    Err(e) => CommandResult::Err(format!("failed to serialize sizes: {e}")),
                }
            }

            // ── RenderSnapshot ───────────────────────────────────────────────
            RemoteCommand::RenderSnapshot { terminal_id } => {
                let app_settings = settings.lock().clone();
                let ws = workspace.lock();
                match ensure_terminal(&terminal_id, &terminals, &*backend, &ws, &app_settings) {
                    Some(term) => {
                        let (data, sequence) = term.render_snapshot_with_sequence();
                        CommandResult::OkSnapshot { data, sequence }
                    }
                    None => CommandResult::Err(format!("terminal not found: {terminal_id}")),
                }
            }

            // ── PastePath ────────────────────────────────────────────────────
            RemoteCommand::PastePath { terminal_id, text } => {
                let app_settings = settings.lock().clone();
                let ws = workspace.lock();
                match ensure_terminal(&terminal_id, &terminals, &*backend, &ws, &app_settings) {
                    Some(term) => {
                        term.send_paste(&text);
                        CommandResult::Ok(None)
                    }
                    None => CommandResult::Err(format!("terminal not found: {terminal_id}")),
                }
            }

            // ── ClaudeTerminalInfo ───────────────────────────────────────────
            RemoteCommand::ClaudeTerminalInfo {
                terminal_id,
                probe_foreground,
                read_screen,
            } => {
                // A persisted pane nothing has touched since a restart is not
                // spawned yet; a headless daemon has no view that would.
                let terminal = {
                    let app_settings = settings.lock().clone();
                    let ws = workspace.lock();
                    ensure_terminal(&terminal_id, &terminals, &*backend, &ws, &app_settings)
                };
                match terminal {
                    Some(terminal) => {
                        let screen = read_screen.then(|| terminal.visible_text());
                        let startup_dialog =
                            screen.as_deref().and_then(ApiClaudeStartupDialog::detect);
                        let info = ClaudeTerminalInfo {
                            session: terminal.agent_session(),
                            lifecycle: terminal.agent_status().map(|status| status.lifecycle),
                            foreground_command: None,
                            shell_idle: false,
                            startup_dialog,
                            startup_text: startup_dialog
                                .and(screen.as_deref())
                                .and_then(ApiClaudeStartupDialog::describe),
                        };
                        if !probe_foreground {
                            serialize_terminal_info(info)
                        } else {
                            let backend = backend.clone();
                            // The foreground probe forks tmux or scans /proc.
                            spawn_blocking_command_with(reply, &runtime, move || {
                                let shell_pid = backend.get_foreground_shell_pid(&terminal_id);
                                serialize_terminal_info(ClaudeTerminalInfo {
                                    foreground_command: shell_pid
                                        .and_then(okena_terminal::terminal::foreground_command),
                                    shell_idle: shell_pid.is_some_and(shell_is_idle),
                                    ..info
                                })
                            });
                            continue;
                        }
                    }
                    None => CommandResult::Err(format!("terminal not found: {terminal_id}")),
                }
            }
        };

        if let Some(reply) = reply {
            let _ = reply.send(result);
        }
    }
}

/// The pane's shell is known to run nothing. A shell replaced by
/// `exec claude` is `claude` itself, which may run no child either.
fn shell_is_idle(shell_pid: u32) -> bool {
    okena_terminal::terminal::process_name(shell_pid).is_some_and(|name| name != "claude")
        && okena_terminal::terminal::has_no_child_processes(shell_pid)
}

/// The `wait` reply of `CreateWorktree`: the ready worktree and its terminals,
/// first terminal first, or why they did not start.
fn created_worktree_reply(
    ws: &Workspace,
    project_id: &str,
    path: &str,
    spawned: okena_app_core::workspace::actions::execute::ActionResult,
) -> CommandResult {
    if let okena_app_core::workspace::actions::execute::ActionResult::Err(error) = spawned {
        return CommandResult::Err(format!(
            "worktree created at {path}, but its terminals did not start: {error}"
        ));
    }
    // Layout terminals only: hook terminals (`on_worktree_create`) run their own command.
    let terminal_ids = ws
        .project(project_id)
        .and_then(|project| project.layout.as_ref())
        .map(|layout| layout.collect_terminal_ids())
        .unwrap_or_default();
    CommandResult::Ok(Some(serde_json::json!({
        "project_id": project_id,
        "path": path,
        "pending": false,
        "terminal_id": terminal_ids.first(),
        "terminal_ids": terminal_ids,
    })))
}

fn serialize_terminal_info(info: ClaudeTerminalInfo) -> CommandResult {
    match serde_json::to_value(info) {
        Ok(v) => CommandResult::Ok(Some(v)),
        Err(e) => CommandResult::Err(format!("failed to serialize terminal info: {e}")),
    }
}

/// Every terminal the daemon still has: the registry plus the workspace's
/// panes, which after a restart join the registry only once a client attaches.
fn known_terminal_ids(
    terminals: &TerminalsRegistry,
    workspace: &Arc<Mutex<Workspace>>,
) -> HashSet<String> {
    let mut terminal_ids: HashSet<String> = terminals.lock().keys().cloned().collect();
    let ws = workspace.lock();
    for project in &ws.data().projects {
        terminal_ids.extend(ws.all_terminal_ids_for_project(&project.id));
    }
    terminal_ids
}

/// Load replacement data on the blocking pool, then atomically apply it.
#[cfg(test)]
async fn load_workspace_off_reactor<T, Load, Apply>(
    workspace: &Arc<Mutex<Workspace>>,
    runtime: &tokio::runtime::Handle,
    loader: Load,
    apply: Apply,
) -> CommandResult
where
    T: Send + 'static,
    Load: FnOnce() -> Result<T, String> + Send + 'static,
    Apply: FnOnce(&mut Workspace, T) -> CommandResult,
{
    if let Err(error) = ensure_workspace_replacement_allowed(&workspace.lock()) {
        return CommandResult::Err(error);
    }

    let loaded = match runtime.spawn_blocking(loader).await {
        Ok(Ok(loaded)) => loaded,
        Ok(Err(error)) => return CommandResult::Err(error),
        Err(error) => {
            return CommandResult::Err(format!("workspace loader task failed: {error}"));
        }
    };

    // `apply` repeats the conflict check while this guard is held, closing the
    // race with worktree operations that started while loading was in flight.
    apply(&mut workspace.lock(), loaded)
}

/// Load, reserve, publish, and materialize a workspace without blocking the reactor.
#[allow(clippy::too_many_arguments)]
async fn replace_workspace_off_reactor<Load>(
    workspace: &Arc<Mutex<Workspace>>,
    workspace_tick: &watch::Sender<u64>,
    hook_runner: &Option<okena_hooks::HookRunner>,
    hook_monitor: &Option<okena_hooks::HookMonitor>,
    backend: &Arc<dyn TerminalBackend>,
    terminals: &TerminalsRegistry,
    focus_manager: &mut FocusManager,
    runtime: &tokio::runtime::Handle,
    app_settings: AppSettings,
    loader: Load,
) -> CommandResult
where
    Load: FnOnce() -> Result<
            (
                okena_workspace::state::WorkspaceData,
                Vec<TerminalSessionTeardown>,
            ),
            String,
        > + Send
        + 'static,
{
    if let Err(error) = ensure_workspace_replacement_allowed(&workspace.lock()) {
        return CommandResult::Err(error);
    }

    let prepare_settings = app_settings.clone();
    let prepared = match runtime
        .spawn_blocking(move || {
            let (data, stale_terminal_ids) = loader()?;
            Ok::<_, String>((
                prepare_workspace_replacement(data, &prepare_settings),
                stale_terminal_ids,
            ))
        })
        .await
    {
        Ok(Ok(prepared)) => prepared,
        Ok(Err(error)) => return CommandResult::Err(error),
        Err(error) => {
            return CommandResult::Err(format!("workspace loader task failed: {error}"));
        }
    };

    let plan = {
        let mut cx = DaemonWorkspaceCx::new(workspace_tick, hook_runner, hook_monitor);
        let mut workspace = workspace.lock();
        match begin_workspace_replacement(
            &mut workspace,
            focus_manager,
            prepared.0,
            prepared.1,
            terminals,
            backend.as_ref(),
            &mut cx,
        ) {
            Ok(plan) => plan,
            Err(error) => return CommandResult::Err(error),
        }
    };

    // The owned local task keeps finalization alive if the request future is
    // cancelled. Daemon shutdown observes the transition gate and polls the
    // command loop until this task releases it.
    let task_workspace = workspace.clone();
    let task_tick = workspace_tick.clone();
    let task_runner = hook_runner.clone();
    let task_monitor = hook_monitor.clone();
    let task_backend = backend.clone();
    let task_runtime = runtime.clone();
    let task = tokio::task::spawn_local(async move {
        let materialization_backend = task_backend.clone();
        let recovery_plan = plan.clone();
        let completion = match task_runtime
            .spawn_blocking(move || {
                materialize_workspace_replacement(plan, materialization_backend.as_ref())
            })
            .await
        {
            Ok(completion) => completion,
            Err(error) => fail_workspace_replacement(
                recovery_plan,
                format!("workspace materialization task failed: {error}"),
            ),
        };
        let mut cx = DaemonWorkspaceCx::new(&task_tick, &task_runner, &task_monitor);
        let stale = {
            let workspace = task_workspace.lock();
            workspace.terminal_backend_migration_epoch() != Some(completion.epoch())
                || workspace.data_replacement_epoch() != completion.epoch()
        };
        if stale {
            let cleanup_backend = task_backend.clone();
            let _ = task_runtime
                .spawn_blocking(move || {
                    cleanup_stale_workspace_replacement(completion, cleanup_backend.as_ref());
                })
                .await;
            return CommandResult::Err("stale workspace replacement completion".to_string());
        }
        let mut workspace = task_workspace.lock();
        finish_workspace_replacement(&mut workspace, completion, &mut cx).into_command_result()
    });
    match task.await {
        Ok(result) => result,
        Err(error) => CommandResult::Err(format!("workspace replacement task failed: {error}")),
    }
}

/// Materialize the PTYs for every restored project's uninitialized terminal
/// slots at daemon startup, then fire each restored project's `on_project_open`
/// lifecycle hook.
///
/// Persisted `workspace.json` layouts carry terminal slots with
/// `terminal_id: None` (the normal saved state). In daemon-client mode nobody
/// ever materializes them: the GUI client cannot self-spawn over a remote
/// backend, and the daemon only calls
/// [`spawn_uninitialized_terminals`](okena_app_core::workspace::actions::execute::spawn_uninitialized_terminals)
/// from the `CreateTerminal` / `SplitTerminal` / `AddProject` action arms — not
/// on boot. A restored slot therefore never gets a PTY and renders blank
/// forever.
///
/// This is the daemon's boot-time analogue of the GUI's
/// `spawn_terminals_for_project` (fired on project creation): it walks EVERY
/// loaded project and assigns ids + creates PTYs for its uninitialized slots,
/// so `/v1/state` serves real ids and the snapshot/live-PTY path works.
///
/// All projects (not just the visible ones): the prior in-process GUI eagerly
/// spawned terminals when a project column was created, regardless of overview
/// visibility, and `hidden_project_ids` is a per-window viewport concern, not a
/// "don't run this project" signal. Spawning everything keeps behavior simple
/// and correct; project counts are small (one column per project), so this is
/// not too heavy.
///
/// Runs on the LocalSet thread (mirroring the command loop's `execute_action`):
/// PTY spawning and hook execution may reach the reactor, and the
/// `WorkspaceCx::notify` bumps the `workspace_tick` whose observer task bumps
/// `state_version`. The freshly-assigned ids bump `data_version`, so the
/// existing autosave observer persists them — this introduces NO second writer.
///
/// Must be invoked AFTER `spawn_observers` (so the tick reaches them) and BEFORE
/// the command loop starts serving clients (so `/v1/state` never exposes the
/// transient null slots).
pub fn materialize_uninitialized_terminals(
    backend: &dyn TerminalBackend,
    workspace: &Arc<Mutex<Workspace>>,
    workspace_tick: &watch::Sender<u64>,
    hook_runner: &Option<okena_hooks::HookRunner>,
    hook_monitor: &Option<okena_hooks::HookMonitor>,
    terminals: &TerminalsRegistry,
    settings: &Arc<Mutex<AppSettings>>,
) {
    // Snapshot the project ids under a short lock, then drop it before spawning
    // (each `spawn_uninitialized_terminals` call re-locks the workspace itself).
    let project_ids: Vec<String> = {
        let ws = workspace.lock();
        ws.data().projects.iter().map(|p| p.id.clone()).collect()
    };

    // Snapshot settings once, mirroring the command loop's `execute_action` arm.
    let app_settings = settings.lock().clone();

    // Hook panels are persisted, but their PTYs are not reconnected. Tear down
    // persistent backend sessions before dropping the only ids that own them.
    for project_id in &project_ids {
        let stale_ids = {
            let mut cx = DaemonWorkspaceCx::new(workspace_tick, hook_runner, hook_monitor);
            workspace
                .lock()
                .clear_stale_hook_terminals(project_id, &mut cx)
        };
        for terminal_id in stale_ids {
            backend.kill(&terminal_id);
            terminals.lock().remove(&terminal_id);
        }
    }

    for project_id in &project_ids {
        let mut cx = DaemonWorkspaceCx::new(workspace_tick, hook_runner, hook_monitor);
        let mut ws = workspace.lock();
        match spawn_uninitialized_terminals(
            &mut ws,
            project_id,
            backend,
            terminals,
            &app_settings,
            None,
            &mut cx,
        ) {
            okena_app_core::workspace::actions::execute::ActionResult::Err(e) => {
                log::error!(
                    "startup: failed to materialize terminals for project {project_id}: {e}"
                );
            }
            okena_app_core::workspace::actions::execute::ActionResult::Ok(_) => {}
        }
    }

    // Fire `on_project_open` for every restored project. `add_project` fires it
    // for NEW projects, but the daemon restores existing projects via
    // `Workspace::new` (never `add_project`), so without this their lifecycle
    // open hook — global or per-project — never runs on restart. Runs AFTER
    // terminal materialization so the hook sees a settled registry; the hook's
    // own PTY (if any) is registered via `register_hook_results`.
    for project_id in &project_ids {
        let mut cx = DaemonWorkspaceCx::new(workspace_tick, hook_runner, hook_monitor);
        let mut ws = workspace.lock();
        ws.fire_project_open_hooks(project_id, &app_settings.hooks, &mut cx);
    }
}

/// Backend teardown requested while a workspace action is mutating state.
enum DeferredTerminalKill {
    Terminal(String),
    Session(TerminalSessionTeardown),
}

impl DeferredTerminalKill {
    fn terminal_id(&self) -> &str {
        match self {
            Self::Terminal(terminal_id) => terminal_id,
            Self::Session(teardown) => &teardown.terminal_id,
        }
    }
}

struct DeferredKillBackend<'a> {
    backend: &'a dyn TerminalBackend,
    pending: Mutex<Vec<DeferredTerminalKill>>,
}

impl<'a> DeferredKillBackend<'a> {
    fn new(backend: &'a dyn TerminalBackend) -> Self {
        Self {
            backend,
            pending: Mutex::new(Vec::new()),
        }
    }

    fn take_pending(&self) -> Vec<DeferredTerminalKill> {
        std::mem::take(&mut *self.pending.lock())
    }
}

impl TerminalBackend for DeferredKillBackend<'_> {
    fn transport(&self) -> Arc<dyn okena_terminal::terminal::TerminalTransport> {
        self.backend.transport()
    }

    fn create_terminal(
        &self,
        cwd: &str,
        shell: Option<&okena_terminal::shell_config::ShellType>,
    ) -> anyhow::Result<String> {
        self.backend.create_terminal(cwd, shell)
    }

    fn create_terminal_with_plan(
        &self,
        cwd: &str,
        plan: &okena_terminal::backend::TerminalLaunchPlan,
    ) -> anyhow::Result<String> {
        self.backend.create_terminal_with_plan(cwd, plan)
    }

    fn reconnect_terminal(
        &self,
        terminal_id: &str,
        cwd: &str,
        shell: Option<&okena_terminal::shell_config::ShellType>,
    ) -> anyhow::Result<String> {
        self.backend.reconnect_terminal(terminal_id, cwd, shell)
    }

    fn reconnect_terminal_with_plan(
        &self,
        terminal_id: &str,
        cwd: &str,
        plan: &okena_terminal::backend::TerminalLaunchPlan,
    ) -> anyhow::Result<String> {
        self.backend
            .reconnect_terminal_with_plan(terminal_id, cwd, plan)
    }

    fn kill(&self, terminal_id: &str) {
        self.pending
            .lock()
            .push(DeferredTerminalKill::Terminal(terminal_id.to_string()));
    }

    fn kill_session(&self, teardown: &TerminalSessionTeardown) {
        self.pending
            .lock()
            .push(DeferredTerminalKill::Session(teardown.clone()));
    }

    fn flush_teardown(&self) {
        self.backend.flush_teardown();
    }

    fn supports_session_backend_reconfiguration(&self) -> bool {
        self.backend.supports_session_backend_reconfiguration()
    }

    fn begin_session_backend_reconfiguration(&self) -> anyhow::Result<()> {
        self.backend.begin_session_backend_reconfiguration()
    }

    fn ensure_session_backend_reconfigurable(&self) -> anyhow::Result<()> {
        self.backend.ensure_session_backend_reconfigurable()
    }

    fn apply_session_backend(
        &self,
        backend: okena_terminal::session_backend::SessionBackend,
    ) -> anyhow::Result<()> {
        self.backend.apply_session_backend(backend)
    }

    fn cancel_session_backend_reconfiguration(&self) {
        self.backend.cancel_session_backend_reconfiguration();
    }

    fn capture_buffer(&self, terminal_id: &str) -> Option<std::path::PathBuf> {
        self.backend.capture_buffer(terminal_id)
    }

    fn supports_buffer_capture(&self) -> bool {
        self.backend.supports_buffer_capture()
    }

    fn is_remote(&self) -> bool {
        self.backend.is_remote()
    }

    fn get_shell_pid(&self, terminal_id: &str) -> Option<u32> {
        self.backend.get_shell_pid(terminal_id)
    }

    fn has_live_terminal(&self, terminal_id: &str) -> bool {
        self.backend.has_live_terminal(terminal_id)
    }

    fn get_foreground_shell_pid(&self, terminal_id: &str) -> Option<u32> {
        self.backend.get_foreground_shell_pid(terminal_id)
    }

    fn get_service_pids(&self, terminal_id: &str) -> Vec<u32> {
        self.backend.get_service_pids(terminal_id)
    }

    fn get_batch_service_pids(&self, terminal_ids: &[&str]) -> HashMap<String, Vec<u32>> {
        self.backend.get_batch_service_pids(terminal_ids)
    }
}

/// Validate a per-window action aimed at a desktop's extra window without
/// applying it: the window's state lives on that desktop. `None` for an action
/// the daemon has no desktop-side counterpart for.
fn validate_extra_window_action(action: &ActionRequest, ws: &Workspace) -> Option<CommandResult> {
    let (project_id, terminal_id) = match action {
        ActionRequest::SetProjectShowInOverview { project_id, .. }
        | ActionRequest::SetStatusLanes { project_id, .. } => (project_id, None),
        ActionRequest::SetFullscreen {
            project_id,
            terminal_id,
            ..
        } => (project_id, terminal_id.as_deref()),
        _ => return None,
    };
    let Some(project) = ws.project(project_id) else {
        return Some(CommandResult::Err(format!(
            "project not found: {project_id}"
        )));
    };
    if let Some(terminal_id) = terminal_id
        && project
            .layout
            .as_ref()
            .and_then(|layout| layout.find_terminal_path(terminal_id))
            .is_none()
    {
        return Some(CommandResult::Err(format!(
            "terminal not found: {terminal_id}"
        )));
    }
    Some(CommandResult::Ok(None))
}

/// Run a workspace-scoped action against the synthetic main window.
///
/// Shared by the generic default arm and the `CloseTerminal` immediate-close
/// fallbacks. The state mutation and kill-queue drain happen under the workspace
/// lock; PTY teardown happens only after that lock is released.
#[allow(clippy::too_many_arguments)]
fn run_main_workspace_action(
    action: ActionRequest,
    workspace: &Arc<Mutex<Workspace>>,
    focus_manager: &mut FocusManager,
    backend: &Arc<dyn TerminalBackend>,
    terminals: &TerminalsRegistry,
    app_settings: &AppSettings,
    workspace_tick: &watch::Sender<u64>,
    hook_runner: &Option<okena_hooks::HookRunner>,
    hook_monitor: &Option<okena_hooks::HookMonitor>,
) -> CommandResult {
    run_main_workspace_mutation(
        workspace,
        backend,
        terminals,
        workspace_tick,
        hook_runner,
        hook_monitor,
        |ws, deferred_backend, cx| {
            execute_action(
                action,
                ws,
                WindowId::Main,
                focus_manager,
                deferred_backend,
                terminals,
                app_settings,
                cx,
            )
            .into_command_result()
        },
    )
}

/// Delete a project, resolving the linked checkout it leaves for worktree
/// discovery to skip before taking the workspace lock: that reads the
/// repository. `delete_project` refuses the result if the project's paths
/// changed in between.
#[allow(clippy::too_many_arguments)]
async fn delete_project_resolved_off_lock(
    project_id: String,
    workspace: &Arc<Mutex<Workspace>>,
    focus_manager: &mut FocusManager,
    backend: &Arc<dyn TerminalBackend>,
    terminals: &TerminalsRegistry,
    app_settings: &AppSettings,
    workspace_tick: &watch::Sender<u64>,
    hook_runner: &Option<okena_hooks::HookRunner>,
    hook_monitor: &Option<okena_hooks::HookMonitor>,
    runtime: &tokio::runtime::Handle,
) -> CommandResult {
    let project = workspace.lock().project(&project_id).cloned();
    let checkout = match project {
        Some(project) => runtime
            .spawn_blocking(move || LinkedCheckout::resolve(&project))
            .await
            .ok(),
        None => None,
    };
    run_main_workspace_mutation(
        workspace,
        backend,
        terminals,
        workspace_tick,
        hook_runner,
        hook_monitor,
        |ws, _backend, cx| {
            delete_project(ws, focus_manager, project_id, checkout, app_settings, cx)
                .into_command_result()
        },
    )
}

/// Run `mutate` under the workspace lock, then tear down the terminals it
/// closed once the lock is released.
fn run_main_workspace_mutation(
    workspace: &Arc<Mutex<Workspace>>,
    backend: &Arc<dyn TerminalBackend>,
    terminals: &TerminalsRegistry,
    workspace_tick: &watch::Sender<u64>,
    hook_runner: &Option<okena_hooks::HookRunner>,
    hook_monitor: &Option<okena_hooks::HookMonitor>,
    mutate: impl FnOnce(&mut Workspace, &DeferredKillBackend, &mut DaemonWorkspaceCx) -> CommandResult,
) -> CommandResult {
    let deferred_backend = DeferredKillBackend::new(&**backend);
    let (result, queued_terminal_ids) = {
        let mut cx = DaemonWorkspaceCx::new(workspace_tick, hook_runner, hook_monitor);
        let mut ws = workspace.lock();
        let result = mutate(&mut ws, &deferred_backend, &mut cx);
        (result, ws.drain_pending_terminal_kills())
    };

    // The GUI client tears these down from a workspace observer. The daemon has
    // no equivalent observer, so it owns the drain while keeping backend waits
    // outside the authoritative state lock.
    let mut pending = deferred_backend.take_pending();
    for terminal_id in queued_terminal_ids {
        if !pending
            .iter()
            .any(|teardown| teardown.terminal_id() == terminal_id)
        {
            pending.push(DeferredTerminalKill::Terminal(terminal_id));
        }
    }
    for teardown in pending {
        let terminal_id = teardown.terminal_id().to_string();
        match teardown {
            DeferredTerminalKill::Terminal(terminal_id) => backend.kill(&terminal_id),
            DeferredTerminalKill::Session(teardown) => backend.kill_session(&teardown),
        }
        terminals.lock().remove(&terminal_id);
    }

    result
}

#[allow(clippy::too_many_arguments)]
fn finalize_soft_close_now(
    workspace: &Arc<Mutex<Workspace>>,
    backend: &Arc<dyn TerminalBackend>,
    terminals: &TerminalsRegistry,
    workspace_tick: &watch::Sender<u64>,
    hook_runner: &Option<okena_hooks::HookRunner>,
    hook_monitor: &Option<okena_hooks::HookMonitor>,
    deadlines: &SoftCloseDeadlines,
    terminal_id: &str,
) -> CommandResult {
    let terminal_ids = {
        let mut cx = DaemonWorkspaceCx::new(workspace_tick, hook_runner, hook_monitor);
        let mut ws = workspace.lock();
        close_now_flow(deadlines, &mut ws, terminal_id, &mut cx)
    };
    for terminal_id in terminal_ids {
        backend.kill(&terminal_id);
        terminals.lock().remove(&terminal_id);
    }
    CommandResult::Ok(None)
}

// ─── Test environments (docs/reference/test-environments.md) ─────────────────

/// What a test-env start needs of the command loop.
struct TestEnvCtx<'a> {
    workspace: &'a Arc<Mutex<Workspace>>,
    backend: &'a Arc<dyn TerminalBackend>,
    terminals: &'a TerminalsRegistry,
    settings: &'a AppSettings,
    service_manager: &'a Arc<Mutex<ServiceManager>>,
    service_reactor: &'a ServiceReactorRef,
    workspace_tick: &'a watch::Sender<u64>,
    hook_runner: &'a Option<okena_hooks::HookRunner>,
    hook_monitor: &'a Option<okena_hooks::HookMonitor>,
}

/// Start a session's environment on this machine and keep its record. When
/// okena does not know how to run the checkout, open the repository's
/// detection session instead, and keep a record that waits on it.
fn test_env_start_machine(
    project_id: &str,
    checkout_id: Option<&str>,
    asked_backend: Option<&str>,
    ctx: &TestEnvCtx<'_>,
) -> Result<okena_core::test_env::TestEnvRecord, String> {
    use okena_core::test_env::{EnvState, Source, Target, TestEnvRecord};
    let mut cx = DaemonWorkspaceCx::new(ctx.workspace_tick, ctx.hook_runner, ctx.hook_monitor);
    let started = crate::test_env::start_on_machine(
        ctx.workspace,
        project_id,
        checkout_id,
        asked_backend,
        okena_core::test_env::test_env_ports(
            ctx.settings.worktree_ports,
            ctx.settings.test_env.ports,
        ),
        &ctx.settings.test_env,
        &mut cx,
        |checkout_id, definitions| {
            let mut sm = ctx.service_manager.lock();
            let mut scx = ctx.service_reactor.cx();
            crate::test_env::start_services(&mut sm, checkout_id, definitions, &mut scx)
        },
    )?;
    let record = match started {
        crate::test_env::Started::Running(record) => record,
        crate::test_env::Started::NeedsDetection(checkout) => {
            let repo = crate::test_env::repo_of(&checkout.path);
            let (_, name) = test_env_open_detection(&repo, ctx)?;
            crate::test_env::wait_for(
                &repo.key,
                crate::test_env::Waiting {
                    session_id: project_id.to_string(),
                    checkout_id: Some(checkout.id.clone()),
                    backend: asked_backend.map(str::to_string),
                },
            );
            TestEnvRecord {
                checkout_id: checkout.id,
                target: Target::Machine,
                source: Source::Proposed,
                state: EnvState::WaitingForAgent,
                detail: Some(format!(
                    "okena is working out how to run {} in \u{201c}{name}\u{201d}; it starts here once that is done",
                    repo.name
                )),
                updated_at: std::time::SystemTime::now()
                    .duration_since(std::time::UNIX_EPOCH)
                    .map(|d| d.as_millis() as u64)
                    .unwrap_or(0),
                ..TestEnvRecord::default()
            }
        }
    };
    crate::test_env::store(&mut ctx.workspace.lock(), project_id, record.clone(), &mut cx)?;
    Ok(record)
}

/// The repository's open detection session, else a new one. `(id, name)`.
fn test_env_open_detection(
    repo: &crate::test_env::Repo,
    ctx: &TestEnvCtx<'_>,
) -> Result<(String, String), String> {
    let store = crate::test_env::store_dir();
    let stored = store
        .as_deref()
        .and_then(|dir| crate::test_env::read_stored(dir, &repo.key).ok().flatten());
    if let Some(open) = crate::test_env::detecting(&ctx.workspace.lock(), &repo.key, stored.as_ref())
    {
        return Ok(open);
    }
    let current = crate::test_env::current_note(repo, store.as_deref());
    let path = repo.root.to_string_lossy().into_owned();
    let result = run_main_workspace_mutation(
        ctx.workspace,
        ctx.backend,
        ctx.terminals,
        ctx.workspace_tick,
        ctx.hook_runner,
        ctx.hook_monitor,
        |ws, deferred_backend, cx| {
            use okena_app_core::workspace::actions::execute::test_env_detect::{
                DetectBrief, open_detect_session,
            };
            let brief = DetectBrief {
                project: &repo.name,
                path: &path,
                repo: &repo.key,
                current: &current,
                example: crate::test_env::EXAMPLE,
            };
            match open_detect_session(
                ws,
                WindowId::Main,
                &brief,
                deferred_backend,
                ctx.terminals,
                ctx.settings,
                cx,
            ) {
                Ok(session) => CommandResult::Ok(Some(serde_json::json!({
                    "project_id": session.project_id,
                    "name": session.name,
                }))),
                Err(error) => CommandResult::Err(error),
            }
        },
    );
    match result {
        CommandResult::Ok(Some(value)) => Ok((
            value["project_id"].as_str().unwrap_or_default().to_string(),
            value["name"].as_str().unwrap_or_default().to_string(),
        )),
        CommandResult::Err(error) => Err(error),
        _ => Err("the detection session did not open".to_string()),
    }
}

/// `TestEnvDetect`: open (or reuse) the repository's detection session, and
/// keep a waiting start when asked.
fn test_env_detect(
    project_id: &str,
    checkout_id: Option<&str>,
    start: bool,
    asked_backend: Option<&str>,
    ctx: &TestEnvCtx<'_>,
) -> Result<serde_json::Value, String> {
    if start {
        let record = test_env_start_machine(project_id, checkout_id, asked_backend, ctx)?;
        return Ok(serde_json::json!({ "record": record }));
    }
    let checkout = crate::test_env::checkouts(&ctx.workspace.lock(), project_id)
        .and_then(|list| crate::test_env::pick(list, checkout_id))?;
    let repo = crate::test_env::repo_of(&checkout.path);
    let (session_id, name) = test_env_open_detection(&repo, ctx)?;
    Ok(serde_json::json!({ "session_id": session_id, "name": name, "repo": repo.key }))
}

/// `TestEnvPropose`: check and keep a detection session's spec; when it is
/// done, start every environment that was waiting on it.
fn test_env_propose(
    project_id: &str,
    config: Option<&str>,
    done: bool,
    verified: Vec<String>,
    notes: Option<String>,
    ctx: &TestEnvCtx<'_>,
) -> Result<serde_json::Value, String> {
    let (path, purpose_repo) = {
        let ws = ctx.workspace.lock();
        let project = ws
            .project(project_id)
            .ok_or_else(|| format!("project not found: {project_id}"))?;
        let repo = match &project.agent_purpose {
            Some(okena_core::harness::AgentPurpose::TestEnvDetect { repo }) => Some(repo.clone()),
            _ => None,
        };
        (PathBuf::from(&project.path), repo)
    };
    let mut repo = crate::test_env::repo_of(&path);
    if let Some(key) = purpose_repo {
        // The key okena opened the session for, should origin have moved.
        repo.key = key;
    }
    let dir = crate::test_env::store_dir().ok_or_else(|| "okena has no profile folder".to_string())?;
    let (stored, file) =
        crate::test_env::propose(&dir, &repo, project_id, config, done, verified, notes).map_err(
            |problems| {
                format!(
                    "the test_env was not kept; fix these and propose again:\n- {}",
                    problems.join("\n- ")
                )
            },
        )?;
    let mut started = Vec::new();
    if done {
        for waiting in crate::test_env::take_waiting(&repo.key) {
            let outcome = test_env_start_machine(
                &waiting.session_id,
                waiting.checkout_id.as_deref(),
                waiting.backend.as_deref(),
                ctx,
            );
            if let Err(error) = &outcome
                && let Some(checkout_id) = &waiting.checkout_id
            {
                let record = okena_core::test_env::TestEnvRecord {
                    checkout_id: checkout_id.clone(),
                    source: okena_core::test_env::Source::Proposed,
                    state: okena_core::test_env::EnvState::Failed,
                    detail: Some(error.clone()),
                    ..Default::default()
                };
                let mut cx =
                    DaemonWorkspaceCx::new(ctx.workspace_tick, ctx.hook_runner, ctx.hook_monitor);
                let _ = crate::test_env::store(
                    &mut ctx.workspace.lock(),
                    &waiting.session_id,
                    record,
                    &mut cx,
                );
            }
            started.push(serde_json::json!({
                "session_id": waiting.session_id,
                "started": outcome.is_ok(),
                "error": outcome.err(),
            }));
        }
    }
    Ok(serde_json::json!({
        "kept": file,
        "repo": repo.key,
        "modes": okena_core::test_env::backend_choices(&stored.test_env),
        "done": done,
        "started": started,
        "next": if done {
            "Detection finished."
        } else {
            "Kept. Verify each mode with okena_test_env_start / okena_test_env_status / okena_test_env_stop, then propose again with done: true."
        },
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::test_support::{
        RecordingBackend, StubBackend, StubTransport, default_settings, empty_workspace_data,
        plain_project,
    };
    use okena_core::api::StateResponse;
    use okena_terminal::session_backend::SessionBackend;
    use std::collections::HashSet;
    use std::sync::atomic::{AtomicBool, Ordering};

    use okena_remote_server::bridge::{BridgeReceiver, BridgeSender, bridge_channel};
    use okena_state::{LayoutNode, WorkspaceData};
    use okena_terminal::backend::TerminalBackend;
    use okena_terminal::shell_config::ShellType;
    use okena_terminal::terminal::TerminalTransport;
    use okena_terminal::terminal::{Terminal, TerminalSize};
    use tokio::sync::oneshot;

    /// Bundle of the shared state + channels the loop needs, so each test can
    /// spawn the loop and keep handles to inspect afterwards.
    struct Harness {
        workspace: Arc<Mutex<Workspace>>,
        backend: Arc<dyn TerminalBackend>,
        workspace_tick: watch::Sender<u64>,
        terminals: TerminalsRegistry,
        state_version: Arc<watch::Sender<u64>>,
        git_status_tx: Arc<watch::Sender<HashMap<String, ApiGitStatus>>>,
        service_manager: Arc<Mutex<ServiceManager>>,
        service_tick: watch::Sender<u64>,
        settings: Arc<Mutex<AppSettings>>,
        daemon_config: DaemonConfig,
        agent_activity: Arc<crate::agent_activity::AgentActivityTracker>,
        hook_runner: Option<okena_hooks::HookRunner>,
        hook_monitor: Option<okena_hooks::HookMonitor>,
        inspect_compose_containers: ComposeContainerInspection,
    }

    impl Harness {
        fn spawn_loop(self, bridge_rx: BridgeReceiver) -> tokio::task::JoinHandle<()> {
            tokio::task::spawn_local(daemon_command_loop(
                bridge_rx,
                self.backend,
                self.workspace,
                self.workspace_tick,
                self.hook_runner,
                self.hook_monitor,
                self.terminals,
                self.state_version,
                self.git_status_tx,
                self.service_manager,
                self.service_tick,
                tokio::runtime::Handle::current(),
                self.settings,
                self.daemon_config,
                Arc::new(Mutex::new(HashMap::new())),
                tokio::sync::mpsc::unbounded_channel().0,
                self.agent_activity,
                Default::default(),
                None,
                None,
                Arc::new(ClaudePaneEnv::resolve()),
                Weak::new(),
                crate::ai_proxy::AiProxyPoll::default(),
                self.inspect_compose_containers,
                crate::git_poll::PrChecksCache::default(),
            ))
        }
    }

    #[test]
    fn a_folder_origin_is_saved_to_the_space_it_was_added_from() {
        use okena_app_core::workspace::actions::execute::{
            ActionResult, LibraryOutcome, SettingsEdit,
        };
        let settings = Arc::new(Mutex::new(default_settings()));
        {
            let mut held = settings.lock();
            held.ensure_spaces();
            held.spaces
                .push(okena_core::spaces::SpaceData::new("client-a", "Client A"));
        }
        let saves = Arc::new(Mutex::new(Vec::<AppSettings>::new()));
        let recorded = saves.clone();
        let config = DaemonConfig::with_persistence(
            settings.clone(),
            Arc::new(move |s| {
                recorded.lock().push(s.clone());
                Ok(())
            }),
        );
        let (state_version, _rx) = watch::channel(0u64);
        let added = |folder: &str| {
            Some(LibraryOutcome {
                result: ActionResult::Ok(Some(serde_json::json!({ "root": folder }))),
                edit: Some(SettingsEdit::AddFreeformFolder {
                    space: "client-a".into(),
                    folder: folder.into(),
                }),
            })
        };

        let reply = save_library_outcome(added("/notes"), &config.editor(), &state_version);
        assert!(matches!(reply, CommandResult::Ok(Some(_))));
        let held = settings.lock().clone();
        assert_eq!(
            held.space("client-a").unwrap().library.freeform.folders,
            ["/notes"]
        );
        assert!(
            held.active_space().library.freeform.folders.is_empty(),
            "the active space was not the one the origin was added from"
        );
        assert_eq!(saves.lock().len(), 1, "written to settings.json once");
        assert_eq!(*state_version.borrow(), 1, "clients are told");

        // An action with nothing to save writes nothing and announces nothing.
        let plain = Some(LibraryOutcome {
            result: ActionResult::Ok(None),
            edit: None,
        });
        save_library_outcome(plain, &config.editor(), &state_version);
        // Neither does one that failed, whatever it would have asked for.
        let failed = Some(LibraryOutcome {
            result: ActionResult::Err("clone failed".into()),
            edit: Some(SettingsEdit::AddFreeformFolder {
                space: "client-a".into(),
                folder: "/never".into(),
            }),
        });
        assert!(matches!(
            save_library_outcome(failed, &config.editor(), &state_version),
            CommandResult::Err(_)
        ));
        assert_eq!(saves.lock().len(), 1);
        assert_eq!(*state_version.borrow(), 1);
    }

    #[test]
    fn an_origin_that_could_not_be_saved_is_reported_and_not_kept() {
        use okena_app_core::workspace::actions::execute::{
            ActionResult, LibraryOutcome, SettingsEdit,
        };
        let settings = Arc::new(Mutex::new(default_settings()));
        let config = DaemonConfig::with_persistence(
            settings.clone(),
            Arc::new(|_| Err("disk full".to_string())),
        );
        let (state_version, _rx) = watch::channel(0u64);
        let outcome = Some(LibraryOutcome {
            result: ActionResult::Ok(Some(serde_json::json!({ "root": "/notes" }))),
            edit: Some(SettingsEdit::AddFreeformFolder {
                space: "default".into(),
                folder: "/notes".into(),
            }),
        });
        let CommandResult::Err(e) =
            save_library_outcome(outcome, &config.editor(), &state_version)
        else {
            panic!("a save that failed must not read as an origin added");
        };
        assert!(e.contains("disk full"), "{e}");
        assert!(
            settings.lock().active_space().library.freeform.folders.is_empty(),
            "the held settings were rolled back with the file"
        );
        assert_eq!(*state_version.borrow(), 0);
    }

    fn harness() -> Harness {
        let workspace = Arc::new(Mutex::new(Workspace::new(empty_workspace_data())));
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));
        let backend: Arc<dyn TerminalBackend> = Arc::new(StubBackend);
        let service_manager = Arc::new(Mutex::new(ServiceManager::new(
            backend.clone(),
            terminals.clone(),
        )));
        let settings = Arc::new(Mutex::new(default_settings()));
        let daemon_config = DaemonConfig::new(settings.clone());
        let (workspace_tick, _wtrx) = watch::channel(0u64);
        let (service_tick, _strx) = watch::channel(0u64);
        let (state_version, _svrx) = watch::channel(0u64);
        let (git_status_tx, _gsrx) = watch::channel(HashMap::new());
        Harness {
            workspace,
            backend,
            workspace_tick,
            terminals,
            state_version: Arc::new(state_version),
            git_status_tx: Arc::new(git_status_tx),
            service_manager,
            service_tick,
            settings,
            daemon_config,
            agent_activity: Default::default(),
            hook_runner: None,
            hook_monitor: None,
            // No Compose containers: the host's Docker must not decide a test.
            inspect_compose_containers: |_| Ok(()),
        }
    }

    struct RecordingMigrationBackend {
        events: Arc<Mutex<Vec<String>>>,
        session_backend: Mutex<SessionBackend>,
        reconfiguration: AtomicBool,
        fail_apply: bool,
        fail_reconnect: bool,
    }

    impl RecordingMigrationBackend {
        fn new(
            events: Arc<Mutex<Vec<String>>>,
            session_backend: SessionBackend,
            fail_apply: bool,
            fail_reconnect: bool,
        ) -> Self {
            Self {
                events,
                session_backend: Mutex::new(session_backend),
                reconfiguration: AtomicBool::new(false),
                fail_apply,
                fail_reconnect,
            }
        }
    }

    impl TerminalBackend for RecordingMigrationBackend {
        fn transport(&self) -> Arc<dyn TerminalTransport> {
            Arc::new(StubTransport)
        }

        fn create_terminal(
            &self,
            _cwd: &str,
            _shell: Option<&ShellType>,
        ) -> anyhow::Result<String> {
            anyhow::bail!("unexpected fresh terminal creation")
        }

        fn reconnect_terminal(
            &self,
            terminal_id: &str,
            _cwd: &str,
            _shell: Option<&ShellType>,
        ) -> anyhow::Result<String> {
            self.events.lock().push(format!(
                "reconnect:{:?}:{terminal_id}",
                *self.session_backend.lock()
            ));
            if self.fail_reconnect {
                anyhow::bail!("injected reconnect failure");
            }
            Ok(terminal_id.to_string())
        }

        fn kill(&self, terminal_id: &str) {
            self.events.lock().push(format!("kill:{terminal_id}"));
        }

        fn flush_teardown(&self) {
            self.events.lock().push("flush".to_string());
        }

        fn set_launch_environment(&self, _environment: okena_terminal::backend::LaunchEnvironment) {
            self.events.lock().push("env".to_string());
        }

        fn set_pane_memory_limits(&self, limits: okena_terminal::pane_scope::PaneMemoryLimits) {
            self.events
                .lock()
                .push(format!("memory:{}:{}", limits.enabled, limits.memory_max));
        }

        fn supports_session_backend_reconfiguration(&self) -> bool {
            true
        }

        fn begin_session_backend_reconfiguration(&self) -> anyhow::Result<()> {
            assert!(!self.reconfiguration.swap(true, Ordering::SeqCst));
            self.events.lock().push("begin".to_string());
            Ok(())
        }

        fn ensure_session_backend_reconfigurable(&self) -> anyhow::Result<()> {
            assert!(self.reconfiguration.load(Ordering::SeqCst));
            self.events.lock().push("preflight".to_string());
            Ok(())
        }

        fn apply_session_backend(&self, backend: SessionBackend) -> anyhow::Result<()> {
            self.events.lock().push(format!("switch:{backend:?}"));
            if self.fail_apply {
                anyhow::bail!("injected backend switch failure");
            }
            *self.session_backend.lock() = backend;
            self.reconfiguration.store(false, Ordering::SeqCst);
            Ok(())
        }

        fn cancel_session_backend_reconfiguration(&self) {
            if self.reconfiguration.swap(false, Ordering::SeqCst) {
                self.events.lock().push("cancel".to_string());
            }
        }

        fn capture_buffer(&self, _terminal_id: &str) -> Option<std::path::PathBuf> {
            None
        }

        fn supports_buffer_capture(&self) -> bool {
            false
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

    fn workspace_with_migration_terminals(path: &str) -> Workspace {
        use okena_state::{HookTerminalEntry, HookTerminalStatus};

        let mut data = workspace_with_uninitialized_terminal(path);
        let project = &mut data.projects[0];
        let Some(LayoutNode::Terminal { terminal_id, .. }) = project.layout.as_mut() else {
            panic!("terminal fixture")
        };
        *terminal_id = Some("ordinary".to_string());
        project.hook_terminals.insert(
            "hook".to_string(),
            HookTerminalEntry {
                label: "hook".to_string(),
                status: HookTerminalStatus::Running,
                hook_type: "on_project_open".to_string(),
                command: "echo hook".to_string(),
                cwd: path.to_string(),
                finished_at: None,
            },
        );
        Workspace::new(data)
    }

    async fn run_recorded_backend_migration(
        fail_store: bool,
        fail_apply: bool,
        fail_reconnect: bool,
    ) -> (
        SettingsUpdateOutcome,
        Vec<String>,
        Arc<Mutex<Workspace>>,
        Arc<Mutex<AppSettings>>,
        std::path::PathBuf,
    ) {
        let project_dir =
            std::env::temp_dir().join(format!("okena-backend-migration-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&project_dir).expect("create migration fixture");
        std::fs::write(project_dir.join("okena.yaml"), "services: []\n")
            .expect("write migration services");
        let project_path = project_dir.to_string_lossy().into_owned();

        let events = Arc::new(Mutex::new(Vec::new()));
        let backend: Arc<dyn TerminalBackend> = Arc::new(RecordingMigrationBackend::new(
            events.clone(),
            SessionBackend::None,
            fail_apply,
            fail_reconnect,
        ));
        let workspace = Arc::new(Mutex::new(workspace_with_migration_terminals(
            &project_path,
        )));
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
        let service_manager = Arc::new(Mutex::new(ServiceManager::new(
            backend.clone(),
            terminals.clone(),
        )));
        let settings = Arc::new(Mutex::new(default_settings()));
        settings.lock().session_backend = SessionBackend::None;
        let persistence_events = events.clone();
        let mut daemon_config = DaemonConfig::with_persistence(
            settings.clone(),
            Arc::new(move |_| {
                persistence_events.lock().push("store".to_string());
                if fail_store {
                    Err("injected persistence failure".to_string())
                } else {
                    Ok(())
                }
            }),
        );
        let (workspace_tick, _workspace_rx) = watch::channel(0u64);
        let (service_tick, _service_rx) = watch::channel(0u64);
        let no_hook_runner = None;
        let no_hook_monitor = None;
        let result = set_settings_with_backend_migration(
            serde_json::json!({ "session_backend": "Tmux" }),
            &mut daemon_config,
            &backend,
            &workspace,
            &workspace_tick,
            &no_hook_runner,
            &no_hook_monitor,
            &terminals,
            &service_manager,
            &service_tick,
            &tokio::runtime::Handle::current(),
            &Arc::new(Mutex::new(HashMap::new())),
        )
        .await;
        let recorded_events = events.lock().clone();
        (result, recorded_events, workspace, settings, project_dir)
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn backend_migration_cleans_before_store_and_materializes_on_new_route() {
        let (outcome, events, workspace, settings, project_dir) =
            run_recorded_backend_migration(false, false, false).await;

        assert!(matches!(outcome.result, CommandResult::Ok(_)));
        assert!(outcome.committed);
        assert_eq!(
            events,
            vec![
                "begin",
                "kill:hook",
                "kill:ordinary",
                "flush",
                "preflight",
                "store",
                "switch:Tmux",
                "reconnect:Tmux:ordinary",
            ]
        );
        assert_eq!(settings.lock().session_backend, SessionBackend::Tmux);
        let workspace = workspace.lock();
        assert_eq!(workspace.terminal_backend_migration_epoch(), None);
        let project = workspace.project("p1").expect("project survives migration");
        assert!(project.hook_terminals.is_empty());
        assert!(matches!(
            project.layout.as_ref(),
            Some(LayoutNode::Terminal {
                terminal_id: Some(terminal_id),
                ..
            }) if terminal_id == "ordinary"
        ));
        drop(workspace);
        std::fs::remove_dir_all(project_dir).expect("remove migration fixture");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn backend_migration_save_failure_rematerializes_the_old_route() {
        let (outcome, events, workspace, settings, project_dir) =
            run_recorded_backend_migration(true, false, false).await;

        assert!(
            matches!(outcome.result, CommandResult::Err(ref error) if error.contains("injected persistence failure"))
        );
        assert!(!outcome.committed);
        assert_eq!(
            events,
            vec![
                "begin",
                "kill:hook",
                "kill:ordinary",
                "flush",
                "preflight",
                "store",
                "cancel",
                "reconnect:None:ordinary",
            ]
        );
        assert_eq!(settings.lock().session_backend, SessionBackend::None);
        let workspace = workspace.lock();
        assert_eq!(workspace.terminal_backend_migration_epoch(), None);
        assert!(matches!(
            workspace
                .project("p1")
                .and_then(|project| project.layout.as_ref()),
            Some(LayoutNode::Terminal {
                terminal_id: Some(terminal_id),
                ..
            }) if terminal_id == "ordinary"
        ));
        drop(workspace);
        std::fs::remove_dir_all(project_dir).expect("remove migration fixture");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn backend_migration_recovery_failure_still_publishes_committed_settings() {
        let (outcome, events, _workspace, settings, project_dir) =
            run_recorded_backend_migration(false, false, true).await;
        let (state_version, receiver) = watch::channel(9u64);

        publish_committed_settings_change(&outcome, &state_version);

        assert!(matches!(
            outcome.result,
            CommandResult::Err(ref error)
                if error.contains("settings changed, but terminal rematerialization failed")
        ));
        assert!(outcome.committed);
        assert_eq!(*receiver.borrow(), 10);
        assert_eq!(settings.lock().session_backend, SessionBackend::Tmux);
        assert_eq!(
            events,
            vec![
                "begin",
                "kill:hook",
                "kill:ordinary",
                "flush",
                "preflight",
                "store",
                "switch:Tmux",
                "reconnect:Tmux:ordinary",
            ]
        );
        std::fs::remove_dir_all(project_dir).expect("remove migration fixture");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn backend_migration_rollback_does_not_publish_settings_change() {
        let (outcome, events, _workspace, settings, project_dir) =
            run_recorded_backend_migration(false, true, false).await;
        let (state_version, receiver) = watch::channel(9u64);

        publish_committed_settings_change(&outcome, &state_version);

        assert!(matches!(
            outcome.result,
            CommandResult::Err(ref error) if error.contains("injected backend switch failure")
        ));
        assert!(!outcome.committed);
        assert_eq!(*receiver.borrow(), 9);
        assert_eq!(settings.lock().session_backend, SessionBackend::None);
        assert_eq!(
            events,
            vec![
                "begin",
                "kill:hook",
                "kill:ordinary",
                "flush",
                "preflight",
                "store",
                "switch:Tmux",
                "cancel",
                "store",
                "reconnect:None:ordinary",
            ]
        );
        std::fs::remove_dir_all(project_dir).expect("remove migration fixture");
    }

    #[test]
    fn claude_pty_env_refreshes_only_after_committed_settings_changes() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let backend: Arc<dyn TerminalBackend> = Arc::new(RecordingMigrationBackend::new(
            events.clone(),
            SessionBackend::None,
            false,
            false,
        ));
        let settings = Arc::new(Mutex::new(default_settings()));
        let claude_pane_env = Arc::new(ClaudePaneEnv::resolve());

        refresh_claude_pty_env_after_committed_settings_change(
            &SettingsUpdateOutcome {
                result: CommandResult::Ok(None),
                committed: true,
            },
            &settings,
            &backend,
            &claude_pane_env,
        );
        refresh_claude_pty_env_after_committed_settings_change(
            &SettingsUpdateOutcome::uncommitted(CommandResult::Err("rejected".to_string())),
            &settings,
            &backend,
            &claude_pane_env,
        );

        assert_eq!(&*events.lock(), &["env".to_string()]);
    }

    #[test]
    fn pane_memory_limits_apply_only_after_committed_settings_changes() {
        let events = Arc::new(Mutex::new(Vec::new()));
        let backend: Arc<dyn TerminalBackend> = Arc::new(RecordingMigrationBackend::new(
            events.clone(),
            SessionBackend::None,
            false,
            false,
        ));
        let mut changed = default_settings();
        changed.pane_memory.memory_max = "20G".parse().expect("limit");
        let settings = Arc::new(Mutex::new(changed));

        apply_pane_memory_after_committed_settings_change(
            &SettingsUpdateOutcome::uncommitted(CommandResult::Err("rejected".to_string())),
            &settings,
            &backend,
        );
        apply_pane_memory_after_committed_settings_change(
            &SettingsUpdateOutcome {
                result: CommandResult::Ok(None),
                committed: true,
            },
            &settings,
            &backend,
        );

        assert_eq!(&*events.lock(), &["memory:true:20G".to_string()]);
    }

    #[test]
    fn backend_migration_guard_releases_the_gate_and_publishes_a_fresh_tick() {
        let workspace = Arc::new(Mutex::new(workspace_with_migration_terminals("/tmp")));
        let (workspace_tick, workspace_rx) = watch::channel(0u64);
        let migration = workspace
            .lock()
            .begin_terminal_backend_migration(SessionBackend::None, &ShellType::Default)
            .expect("begin migration");

        drop(TerminalBackendMigrationGuard::new(
            workspace.clone(),
            workspace_tick,
            None,
            None,
            migration,
        ));

        let workspace = workspace.lock();
        assert_eq!(workspace.terminal_backend_migration_epoch(), None);
        assert!(matches!(
            workspace
                .project("p1")
                .and_then(|project| project.layout.as_ref()),
            Some(LayoutNode::Terminal {
                terminal_id: Some(terminal_id),
                ..
            }) if terminal_id == "ordinary"
        ));
        assert_eq!(*workspace_rx.borrow(), 1);
    }

    async fn request(
        bridge_tx: &BridgeSender,
        command: RemoteCommand,
        label: &str,
    ) -> CommandResult {
        let (reply_tx, reply_rx) = oneshot::channel();
        bridge_tx
            .send(BridgeMessage {
                command,
                reply: Some(reply_tx),
            })
            .await
            .unwrap_or_else(|_| panic!("send {label}"));
        reply_rx.await.unwrap_or_else(|_| panic!("{label} reply"))
    }

    // ── Pure unit tests ──────────────────────────────────────────────────────

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_close_service_recovery_rearms_current_writeback_owner() {
        let project_dir =
            std::env::temp_dir().join(format!("okena-service-recovery-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&project_dir).expect("create project fixture");
        std::fs::write(project_dir.join("okena.yaml"), "services: []\n")
            .expect("write project services");

        let project_path = project_dir.to_string_lossy().into_owned();
        let mut data = workspace_with_uninitialized_terminal(&project_path);
        data.projects[0]
            .service_terminals
            .insert("stale".to_string(), "old-session".to_string());
        let (workspace_tick, _workspace_rx) = watch::channel(0u64);
        let no_hook_runner = None;
        let no_hook_monitor = None;
        let mut workspace_value = Workspace::new(data);
        let replacement = workspace_value.data().clone();
        let mut workspace_cx =
            DaemonWorkspaceCx::new(&workspace_tick, &no_hook_runner, &no_hook_monitor);
        workspace_value.replace_data(&mut FocusManager::new(), replacement, &mut workspace_cx);
        let current_epoch = workspace_value.data_replacement_epoch();
        let workspace = Arc::new(Mutex::new(workspace_value));

        let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
        let backend: Arc<dyn TerminalBackend> = Arc::new(StubBackend);
        let service_manager = Arc::new(Mutex::new(ServiceManager::new(backend, terminals)));
        service_manager.lock().set_project_writeback_owner(
            "p1",
            "/stale/path",
            current_epoch.wrapping_sub(1),
        );
        let (service_tick, _service_rx) = watch::channel(0u64);
        let runtime = tokio::runtime::Handle::current();

        let active_service_names = unload_project_services_for_background_removal(
            "p1",
            &service_manager,
            &service_tick,
            &runtime,
        );
        assert!(
            service_manager
                .lock()
                .service_terminal_writebacks()
                .is_empty()
        );

        recover_project_services(
            "p1",
            &active_service_names,
            &workspace,
            &service_manager,
            &service_tick,
            &runtime,
        )
        .await
        .expect("recover project services");

        let writebacks = service_manager.lock().service_terminal_writebacks();
        assert_eq!(writebacks.len(), 1);
        let writeback = &writebacks[0];
        assert_eq!(writeback.project_id, "p1");
        assert_eq!(writeback.project_path, project_path);
        assert_eq!(writeback.data_replacement_epoch, current_epoch);
        assert!(writeback.terminal_ids.is_empty());

        let mut workspace = workspace.lock();
        assert_eq!(
            workspace.data_replacement_epoch(),
            writeback.data_replacement_epoch
        );
        assert_eq!(
            workspace.project("p1").map(|project| project.path.as_str()),
            Some(project_path.as_str())
        );
        workspace.sync_service_terminals("p1", writeback.terminal_ids.clone(), &mut workspace_cx);
        assert!(
            workspace
                .project("p1")
                .expect("project")
                .service_terminals
                .is_empty()
        );
        drop(workspace);

        std::fs::remove_dir_all(project_dir).expect("remove project fixture");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_close_service_recovery_preserves_inverted_manual_intent() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let project_dir = std::env::temp_dir().join(format!(
                    "okena-service-intent-recovery-{}",
                    uuid::Uuid::new_v4()
                ));
                std::fs::create_dir_all(&project_dir).expect("create project fixture");
                std::fs::write(
                    project_dir.join("okena.yaml"),
                    "services:\n  - name: configured-on\n    command: echo configured\n    auto_start: true\n  - name: manual-on\n    command: echo manual\n    auto_start: false\n",
                )
                .expect("write project services");

                let project_path = project_dir.to_string_lossy().into_owned();
                let workspace = Arc::new(Mutex::new(Workspace::new(
                    workspace_with_uninitialized_terminal(&project_path),
                )));
                let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
                let backend: Arc<dyn TerminalBackend> = Arc::new(RecordingMigrationBackend::new(
                    Arc::new(Mutex::new(Vec::new())),
                    SessionBackend::None,
                    false,
                    false,
                ));
                let service_manager = Arc::new(Mutex::new(ServiceManager::new(backend, terminals)));
                let (service_tick, _service_rx) = watch::channel(0u64);
                let runtime = tokio::runtime::Handle::current();
                let current_epoch = workspace.lock().data_replacement_epoch();
                {
                    let reactor_ref = ServiceReactorRef::new(
                        service_manager.clone(),
                        runtime.clone(),
                        service_tick.clone(),
                    );
                    let mut manager = service_manager.lock();
                    let mut cx = reactor_ref.cx();
                    manager.set_project_writeback_owner("p1", &project_path, current_epoch);
                    manager.load_project_services_prepared(
                        "p1",
                        "p1",
                        &project_path,
                        &HashMap::new(),
                        prepare_project_config(&project_path),
                        &mut cx,
                    );
                    manager.stop_service("p1", "configured-on", &mut cx);
                    manager.start_service("p1", "manual-on", &project_path, &mut cx);
                }

                let active_service_names = unload_project_services_for_background_removal(
                    "p1",
                    &service_manager,
                    &service_tick,
                    &runtime,
                );
                assert_eq!(active_service_names, vec!["manual-on"]);

                recover_project_services(
                    "p1",
                    &active_service_names,
                    &workspace,
                    &service_manager,
                    &service_tick,
                    &runtime,
                )
                .await
                .expect("recover project services");

                let manager = service_manager.lock();
                let statuses: HashMap<&str, &okena_services::manager::ServiceStatus> = manager
                    .services_for_project("p1")
                    .into_iter()
                    .map(|service| (service.definition.name.as_str(), &service.status))
                    .collect();
                assert_eq!(
                    statuses.get("configured-on"),
                    Some(&&okena_services::manager::ServiceStatus::Stopped)
                );
                assert!(matches!(
                    statuses.get("manual-on"),
                    Some(
                        okena_services::manager::ServiceStatus::Starting
                            | okena_services::manager::ServiceStatus::Running
                    )
                ));
                drop(manager);

                std::fs::remove_dir_all(project_dir).expect("remove project fixture");
            })
            .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_service_recovery_reports_error_and_retains_writeback_owner() {
        let project_dir = std::env::temp_dir().join(format!(
            "okena-service-recovery-failure-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&project_dir).expect("create service recovery fixture");
        let project_path = project_dir.to_string_lossy().into_owned();
        let workspace = Arc::new(Mutex::new(Workspace::new(
            workspace_with_uninitialized_terminal(&project_path),
        )));
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
        let backend: Arc<dyn TerminalBackend> = Arc::new(StubBackend);
        let service_manager = Arc::new(Mutex::new(ServiceManager::new(backend, terminals)));
        let (service_tick, _service_rx) = watch::channel(0u64);
        let runtime = tokio::runtime::Handle::current();

        let error = recover_project_services_with_preparer(
            "p1",
            &["manual-on".to_string()],
            &workspace,
            &service_manager,
            &service_tick,
            &runtime,
            |_| PreparedProjectConfig::Failed("injected parse failure".to_string()),
        )
        .await
        .expect_err("service recovery failure is propagated");

        assert!(error.contains("failed to load recovered services"));
        let writebacks = service_manager.lock().service_terminal_writebacks();
        assert_eq!(writebacks.len(), 1);
        assert_eq!(writebacks[0].project_id, "p1");
        assert_eq!(writebacks[0].project_path, project_path);
        assert_eq!(
            writebacks[0].data_replacement_epoch,
            workspace.lock().data_replacement_epoch()
        );
        std::fs::remove_dir_all(project_dir).expect("remove service recovery fixture");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_close_service_recovery_discards_stale_workspace_epoch() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let project_path = "/captured/project";
                let workspace = Arc::new(Mutex::new(Workspace::new(
                    workspace_with_uninitialized_terminal(project_path),
                )));
                let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
                let backend: Arc<dyn TerminalBackend> = Arc::new(StubBackend);
                let service_manager = Arc::new(Mutex::new(ServiceManager::new(backend, terminals)));
                let (service_tick, _service_rx) = watch::channel(0u64);
                let runtime = tokio::runtime::Handle::current();
                let (started_tx, started_rx) = oneshot::channel();
                let (release_tx, release_rx) = std::sync::mpsc::channel();
                let task_workspace = workspace.clone();
                let task_manager = service_manager.clone();
                let task_tick = service_tick.clone();
                let task_runtime = runtime.clone();
                let recovery = tokio::task::spawn_local(async move {
                    recover_project_services_with_preparer(
                        "p1",
                        &["manual-on".to_string()],
                        &task_workspace,
                        &task_manager,
                        &task_tick,
                        &task_runtime,
                        move |_| {
                            let _ = started_tx.send(());
                            release_rx.recv().expect("release service preparation");
                            PreparedProjectConfig::Loaded {
                                config: None,
                                detected_compose_file: None,
                            }
                        },
                    )
                    .await
                });

                started_rx.await.expect("service preparation started");
                {
                    let mut workspace = workspace.lock();
                    let mut replacement = workspace.data().clone();
                    replacement.projects[0].path = "/replacement/project".to_string();
                    let (workspace_tick, _workspace_rx) = watch::channel(0u64);
                    let mut cx = DaemonWorkspaceCx::new(&workspace_tick, &None, &None);
                    workspace.replace_data(&mut FocusManager::new(), replacement, &mut cx);
                }
                release_tx.send(()).expect("release service preparation");
                let error = recovery
                    .await
                    .expect("recovery task completed")
                    .expect_err("stale workspace owner is rejected");
                assert!(error.contains("stale") || error.contains("already owns"));

                let manager = service_manager.lock();
                assert_eq!(manager.project_path("p1"), None);
                assert!(manager.service_terminal_writebacks().is_empty());
            })
            .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_close_service_recovery_discards_stale_manager_ownership() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let project_path = "/captured/project";
                let workspace = Arc::new(Mutex::new(Workspace::new(
                    workspace_with_uninitialized_terminal(project_path),
                )));
                let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
                let backend: Arc<dyn TerminalBackend> = Arc::new(StubBackend);
                let service_manager = Arc::new(Mutex::new(ServiceManager::new(backend, terminals)));
                let (service_tick, _service_rx) = watch::channel(0u64);
                let runtime = tokio::runtime::Handle::current();
                let (started_tx, started_rx) = oneshot::channel();
                let (release_tx, release_rx) = std::sync::mpsc::channel();
                let task_workspace = workspace.clone();
                let task_manager = service_manager.clone();
                let task_tick = service_tick.clone();
                let task_runtime = runtime.clone();
                let recovery = tokio::task::spawn_local(async move {
                    recover_project_services_with_preparer(
                        "p1",
                        &["manual-on".to_string()],
                        &task_workspace,
                        &task_manager,
                        &task_tick,
                        &task_runtime,
                        move |_| {
                            let _ = started_tx.send(());
                            release_rx.recv().expect("release service preparation");
                            prepare_project_config(project_path)
                        },
                    )
                    .await
                });

                started_rx.await.expect("service preparation started");
                {
                    let reactor_ref = ServiceReactorRef::new(
                        service_manager.clone(),
                        runtime.clone(),
                        service_tick.clone(),
                    );
                    let mut manager = service_manager.lock();
                    let mut cx = reactor_ref.cx();
                    manager.load_project_services_prepared(
                        "p1",
                        "p1",
                        project_path,
                        &HashMap::new(),
                        PreparedProjectConfig::Loaded {
                            config: None,
                            detected_compose_file: None,
                        },
                        &mut cx,
                    );
                }
                release_tx.send(()).expect("release service preparation");
                let error = recovery
                    .await
                    .expect("recovery task completed")
                    .expect_err("stale manager owner is rejected");
                assert!(!error.is_empty());

                let manager = service_manager.lock();
                assert_eq!(
                    manager.project_path("p1").map(String::as_str),
                    Some(project_path)
                );
                assert!(manager.services_for_project("p1").is_empty());
            })
            .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn blocking_workspace_loader_does_not_stall_local_reactor() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let workspace = Arc::new(Mutex::new(Workspace::new(empty_workspace_data())));
                let runtime = tokio::runtime::Handle::current();
                let (started_tx, started_rx) = oneshot::channel();
                let (release_tx, release_rx) = std::sync::mpsc::channel();
                let task_workspace = workspace.clone();
                let load = tokio::task::spawn_local(async move {
                    load_workspace_off_reactor(
                        &task_workspace,
                        &runtime,
                        move || {
                            let _ = started_tx.send(());
                            release_rx.recv().map_err(|error| error.to_string())?;
                            Ok(empty_workspace_data())
                        },
                        |_workspace, _data| CommandResult::Ok(None),
                    )
                    .await
                });

                started_rx.await.expect("blocking loader started");
                let reactor_progressed = Arc::new(AtomicBool::new(false));
                let progressed = reactor_progressed.clone();
                tokio::task::spawn_local(async move {
                    tokio::task::yield_now().await;
                    progressed.store(true, Ordering::Release);
                })
                .await
                .expect("reactor task completed");
                assert!(
                    reactor_progressed.load(Ordering::Acquire),
                    "LocalSet tasks must progress while the loader is blocked"
                );

                release_tx.send(()).expect("release blocking loader");
                assert!(matches!(
                    load.await.expect("workspace loader task joined"),
                    CommandResult::Ok(_)
                ));
            })
            .await;
    }

    struct BlockingReplacementBackend {
        started: Mutex<Option<oneshot::Sender<()>>>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl TerminalBackend for BlockingReplacementBackend {
        fn transport(&self) -> Arc<dyn TerminalTransport> {
            Arc::new(StubTransport)
        }

        fn create_terminal(
            &self,
            _cwd: &str,
            _shell: Option<&ShellType>,
        ) -> anyhow::Result<String> {
            anyhow::bail!("replacement must launch its reserved id")
        }

        fn reconnect_terminal(
            &self,
            terminal_id: &str,
            _cwd: &str,
            _shell: Option<&ShellType>,
        ) -> anyhow::Result<String> {
            if let Some(started) = self.started.lock().take() {
                let _ = started.send(());
            }
            self.release
                .lock()
                .recv()
                .map_err(|error| anyhow::anyhow!(error.to_string()))?;
            Ok(terminal_id.to_string())
        }

        fn kill(&self, _terminal_id: &str) {}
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

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn blocking_replacement_materialization_keeps_localset_and_workspace_live() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let workspace = Arc::new(Mutex::new(Workspace::new(empty_workspace_data())));
                let (workspace_tick, _workspace_rx) = watch::channel(0u64);
                let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));
                let (started_tx, started_rx) = oneshot::channel();
                let (release_tx, release_rx) = std::sync::mpsc::channel();
                let backend: Arc<dyn TerminalBackend> = Arc::new(BlockingReplacementBackend {
                    started: Mutex::new(Some(started_tx)),
                    release: Mutex::new(release_rx),
                });
                let runtime = tokio::runtime::Handle::current();
                let mut incoming = workspace_with_uninitialized_terminal("/replacement");
                incoming.projects[0].hooks = Default::default();

                let task_workspace = workspace.clone();
                let task_tick = workspace_tick.clone();
                let task_backend = backend.clone();
                let task_terminals = terminals.clone();
                let task_runtime = runtime.clone();
                let replacement = tokio::task::spawn_local(async move {
                    let mut focus_manager = FocusManager::new();
                    replace_workspace_off_reactor(
                        &task_workspace,
                        &task_tick,
                        &None,
                        &None,
                        &task_backend,
                        &task_terminals,
                        &mut focus_manager,
                        &task_runtime,
                        default_settings(),
                        move || Ok((incoming, Vec::new())),
                    )
                    .await
                });

                started_rx.await.expect("reserved reconnect started");
                let reader_workspace = workspace.clone();
                let reader = tokio::task::spawn_local(async move {
                    tokio::task::yield_now().await;
                    let workspace = reader_workspace.lock();
                    assert!(workspace.project("p1").is_some());
                    assert!(workspace.terminal_backend_migration_epoch().is_some());
                });
                reader.await.expect("workspace reader progressed");

                release_tx.send(()).expect("release reconnect");
                assert!(matches!(
                    replacement.await.expect("replacement task joined"),
                    CommandResult::Ok(_)
                ));
                assert_eq!(workspace.lock().terminal_backend_migration_epoch(), None);
            })
            .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn blocking_service_reload_keeps_localset_live_and_discards_stale_owner() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let project_path = "/captured/project";
                let workspace = Arc::new(Mutex::new(Workspace::new(
                    workspace_with_uninitialized_terminal(project_path),
                )));
                let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
                let backend: Arc<dyn TerminalBackend> = Arc::new(StubBackend);
                let service_manager = Arc::new(Mutex::new(ServiceManager::new(backend, terminals)));
                let (service_tick, _service_rx) = watch::channel(0u64);
                let runtime = tokio::runtime::Handle::current();
                {
                    let reactor_ref = ServiceReactorRef::new(
                        service_manager.clone(),
                        runtime.clone(),
                        service_tick.clone(),
                    );
                    let mut manager = service_manager.lock();
                    let mut cx = reactor_ref.cx();
                    manager.load_project_services_prepared(
                        "p1",
                        "p1",
                        project_path,
                        &HashMap::new(),
                        PreparedProjectConfig::Loaded {
                            config: None,
                            detected_compose_file: None,
                        },
                        &mut cx,
                    );
                }

                let (started_tx, started_rx) = oneshot::channel();
                let (release_tx, release_rx) = std::sync::mpsc::channel();
                let task_workspace = workspace.clone();
                let task_manager = service_manager.clone();
                let task_tick = service_tick.clone();
                let task_runtime = runtime.clone();
                let reload = tokio::task::spawn_local(async move {
                    reload_project_services_off_reactor_with_preparer(
                        "p1",
                        &task_workspace,
                        &task_manager,
                        &task_tick,
                        &task_runtime,
                        move |_| {
                            let _ = started_tx.send(());
                            release_rx.recv().expect("release service preparation");
                            PreparedProjectConfig::Loaded {
                                config: None,
                                detected_compose_file: None,
                            }
                        },
                    )
                    .await
                });

                started_rx.await.expect("service preparation started");
                let progressed = Arc::new(AtomicBool::new(false));
                let progressed_task = progressed.clone();
                let progress_manager = service_manager.clone();
                tokio::task::spawn_local(async move {
                    let _manager = progress_manager.lock();
                    progressed_task.store(true, Ordering::Release);
                })
                .await
                .expect("sibling LocalSet task completed");

                {
                    let mut workspace = workspace.lock();
                    let mut replacement = workspace.data().clone();
                    replacement.projects[0].path = "/replacement/project".to_string();
                    let (workspace_tick, _workspace_rx) = watch::channel(0u64);
                    let mut cx = DaemonWorkspaceCx::new(&workspace_tick, &None, &None);
                    workspace.replace_data(&mut FocusManager::new(), replacement, &mut cx);
                }
                release_tx.send(()).expect("release service preparation");

                let result = reload.await.expect("reload task completed");
                assert!(progressed.load(Ordering::Acquire));
                assert!(matches!(
                    result,
                    CommandResult::Err(ref error) if error.contains("project changed")
                ));
                assert_eq!(
                    service_manager
                        .lock()
                        .project_path("p1")
                        .map(String::as_str),
                    Some(project_path)
                );
            })
            .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn service_reload_preserves_writeback_owner_and_reports_prepare_failure() {
        let project_path = "/project";
        let workspace = Arc::new(Mutex::new(Workspace::new(
            workspace_with_uninitialized_terminal(project_path),
        )));
        let current_epoch = workspace.lock().data_replacement_epoch();
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
        let backend: Arc<dyn TerminalBackend> = Arc::new(StubBackend);
        let service_manager = Arc::new(Mutex::new(ServiceManager::new(backend, terminals)));
        let (service_tick, _service_rx) = watch::channel(0u64);
        let runtime = tokio::runtime::Handle::current();
        {
            let reactor_ref = ServiceReactorRef::new(
                service_manager.clone(),
                runtime.clone(),
                service_tick.clone(),
            );
            let mut manager = service_manager.lock();
            let mut cx = reactor_ref.cx();
            manager.load_project_services_prepared(
                "p1",
                "p1",
                project_path,
                &HashMap::new(),
                PreparedProjectConfig::Loaded {
                    config: None,
                    detected_compose_file: None,
                },
                &mut cx,
            );
            manager.set_project_writeback_owner("p1", project_path, current_epoch);
        }

        let result = reload_project_services_off_reactor_with_preparer(
            "p1",
            &workspace,
            &service_manager,
            &service_tick,
            &runtime,
            |_| PreparedProjectConfig::Loaded {
                config: None,
                detected_compose_file: None,
            },
        )
        .await;

        assert!(matches!(result, CommandResult::Ok(None)));
        assert_eq!(
            service_manager.lock().service_terminal_writebacks(),
            vec![okena_services::manager::ServiceTerminalWriteback {
                project_id: "p1".to_string(),
                project_path: project_path.to_string(),
                data_replacement_epoch: current_epoch,
                terminal_ids: HashMap::new(),
            }]
        );

        let result = reload_project_services_off_reactor_with_preparer(
            "p1",
            &workspace,
            &service_manager,
            &service_tick,
            &runtime,
            |_| PreparedProjectConfig::Failed("invalid config".to_string()),
        )
        .await;

        assert!(matches!(
            result,
            CommandResult::Err(ref error) if error == "failed to reload services for project: p1"
        ));
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn workspace_conflict_started_during_load_rejects_atomic_swap() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let workspace = Arc::new(Mutex::new(Workspace::new(
                    workspace_with_worktree_child(),
                )));
                let runtime = tokio::runtime::Handle::current();
                let (workspace_tick, _workspace_rx) = watch::channel(0u64);
                let backend: Arc<dyn TerminalBackend> = Arc::new(StubBackend);
                let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));
                let settings = default_settings();
                let (started_tx, started_rx) = oneshot::channel();
                let (release_tx, release_rx) = std::sync::mpsc::channel();
                let task_workspace = workspace.clone();
                let task_backend = backend.clone();
                let task_terminals = terminals.clone();
                let load = tokio::task::spawn_local(async move {
                    let mut focus_manager = FocusManager::new();
                    load_workspace_off_reactor(
                        &task_workspace,
                        &runtime,
                        move || {
                            let _ = started_tx.send(());
                            release_rx.recv().map_err(|error| error.to_string())?;
                            Ok(okena_workspace::persistence::LoadedWorkspace {
                                data: empty_workspace_data(),
                                stale_terminal_ids: Vec::new(),
                                removed_worktrees: Vec::new(),
                            })
                        },
                        |ws, loaded| {
                            let mut cx = DaemonWorkspaceCx::new(
                                &workspace_tick,
                                &None,
                                &None,
                            );
                            apply_loaded_session(
                                ws,
                                &mut focus_manager,
                                loaded,
                                &*task_backend,
                                &task_terminals,
                                &settings,
                                &mut cx,
                            )
                            .into_command_result()
                        },
                    )
                    .await
                });

                started_rx.await.expect("blocking loader started");
                let protected_epoch = {
                    let mut ws = workspace.lock();
                    ws.mark_creating_project("wt1");
                    ws.data_replacement_epoch()
                };
                release_tx.send(()).expect("release blocking loader");

                let result = load.await.expect("workspace loader task joined");
                assert!(matches!(
                    result,
                    CommandResult::Err(ref error)
                        if error == "cannot replace workspace while worktree 'Project wt1' is being created"
                ));
                let ws = workspace.lock();
                assert!(ws.project("p1").is_some());
                assert!(ws.project("wt1").is_some());
                assert!(ws.is_creating_project("wt1"));
                assert_eq!(ws.data_replacement_epoch(), protected_epoch);
            })
            .await;
    }

    #[test]
    fn deferred_hook_terminal_actions_are_materialized_immediately() {
        let mut data = workspace_with_worktree_child();
        data.projects[1].layout = None;
        let mut workspace = Workspace::new(data);
        let backend = RestoringBackend;
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));
        let (workspace_tick, _receiver) = watch::channel(0u64);
        let hook_runner = None;
        let hook_monitor = None;
        let mut cx = DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);

        let result = apply_deferred_hook_actions(
            &mut workspace,
            "wt1",
            (vec![("git status".to_string(), HashMap::new())], Vec::new()),
            &backend,
            &terminals,
            &default_settings(),
            &mut cx,
        );

        assert!(matches!(
            result,
            okena_app_core::workspace::actions::execute::ActionResult::Ok(_)
        ));
        assert!(matches!(
            workspace.project("wt1").and_then(|project| project.layout.as_ref()),
            Some(LayoutNode::Terminal {
                terminal_id: Some(id),
                ..
            }) if id == "restored-terminal"
        ));
        assert!(terminals.lock().contains_key("restored-terminal"));
    }

    #[test]
    fn api_project_visibility_reads_from_hidden_set() {
        use okena_app_core::remote_snapshot::api_project_visibility;
        let hidden: HashSet<String> = ["p1".to_string()].into_iter().collect();
        assert!(!api_project_visibility("p1", &hidden));
        assert!(api_project_visibility("p2", &hidden));
    }

    #[test]
    fn api_project_visibility_empty_hidden_set_is_visible() {
        use okena_app_core::remote_snapshot::api_project_visibility;
        let hidden: HashSet<String> = HashSet::new();
        assert!(api_project_visibility("p1", &hidden));
    }

    #[test]
    fn git_poll_trigger_is_sent_only_after_success() {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();

        send_git_poll_trigger_after_success(
            &CommandResult::Err("nope".to_string()),
            Some(GitPollTrigger::branch_change("p1".to_string())),
            &tx,
        );
        assert!(rx.try_recv().is_err());

        send_git_poll_trigger_after_success(
            &CommandResult::Ok(None),
            Some(GitPollTrigger::branch_change("p1".to_string())),
            &tx,
        );
        let trigger = rx.try_recv().expect("success sends trigger");
        assert_eq!(trigger.project_id.as_deref(), Some("p1"));
        assert!(trigger.poll_github);
        assert!(trigger.invalidate_github);
    }

    #[test]
    fn stale_create_cleanup_skips_root_claimed_by_replacement_project() {
        let claimed_root = std::env::temp_dir().join("replacement-worktree");
        let mut data = workspace_with_worktree_child();
        data.projects[1].path = claimed_root.to_string_lossy().into_owned();
        let workspace = Arc::new(Mutex::new(Workspace::new(data)));
        let unnormalized_root = claimed_root.join("subdir").join("..");

        let result = with_unclaimed_worktree_root(&workspace, &unnormalized_root, || {
            panic!("claimed replacement root must not be cleaned")
        });

        assert!(result.is_none());
    }

    #[test]
    fn stale_create_cleanup_skips_descendant_claimed_by_replacement_project() {
        let worktree_root = std::env::temp_dir().join("replacement-worktree");
        let claimed_project = worktree_root.join("packages").join("app");
        let mut data = workspace_with_worktree_child();
        data.projects[1].path = claimed_project.to_string_lossy().into_owned();
        let workspace = Arc::new(Mutex::new(Workspace::new(data)));

        let result = with_unclaimed_worktree_root(&workspace, &worktree_root, || {
            panic!("replacement project below the checkout root must prevent cleanup")
        });

        assert!(result.is_none());
    }

    #[test]
    fn stale_create_cleanup_holds_ownership_guard_through_delete() {
        let workspace = Arc::new(Mutex::new(Workspace::new(empty_workspace_data())));
        let worktree_root = std::env::temp_dir().join("unclaimed-worktree");

        let result = with_unclaimed_worktree_root(&workspace, &worktree_root, || {
            assert!(
                workspace.try_lock().is_none(),
                "replacement registration must not interleave after the ownership check"
            );
            "cleaned"
        });

        assert_eq!(result, Some("cleaned"));
    }

    // ── Loop round-trip tests ─────────────────────────────────────────────────

    /// `GetState` returns `Ok(Some(v))` that deserializes into a `StateResponse`
    /// with the single synthetic `"main"` window.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn get_state_round_trip() {
        let h = harness();
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);
                let result = request(&bridge_tx, RemoteCommand::GetState, "GetState").await;
                let value = match result {
                    CommandResult::Ok(Some(v)) => v,
                    other => panic!("expected Ok(Some), got {other:?}"),
                };
                let resp: StateResponse =
                    serde_json::from_value(value).expect("deserialize StateResponse");
                assert!(resp.supports_start_page);
                assert!(resp.supports_command_tabs);
                assert_eq!(resp.windows.len(), 1, "single synthetic window");
                assert_eq!(resp.windows[0].id, "main");
                assert_eq!(resp.windows[0].kind, "main");
                assert!(resp.windows[0].active);

                // Drop the sender so `recv` errors and the loop task joins.
                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;
    }

    /// Claude Code's hook events reach the daemon through the action surface
    /// and show in the next snapshot, for an agent no pane has open.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn claude_hook_events_reach_the_snapshot() {
        use okena_core::agent_activity::{AgentActivity, AgentHookEvent};

        let h = harness();
        let mut project: okena_workspace::state::ProjectData =
            serde_json::from_value(serde_json::json!({
                "id": "s1", "name": "session", "path": "/tmp", "custom_session": "go",
            }))
            .expect("project");
        project.layout = Some(LayoutNode::Terminal {
            terminal_id: Some("t1".into()),
            minimized: false,
            detached: false,
            shell_type: ShellType::Custom {
                path: "claude".into(),
                args: Vec::new(),
            },
            zoom_level: 1.0,
            agent: false,
            pending_agent_resume: None,
            start_page: None,
        });
        {
            let mut ws = h.workspace.lock();
            ws.data.project_order.push("s1".into());
            ws.data.projects.push(project);
        }
        h.terminals.lock().insert(
            "t1".into(),
            Arc::new(Terminal::new(
                "t1".into(),
                TerminalSize {
                    cols: 80,
                    rows: 24,
                    cell_width: 8.0,
                    cell_height: 16.0,
                },
                Arc::new(crate::test_support::StubTransport),
                "/tmp".into(),
            )),
        );
        let tracker = h.agent_activity.clone();
        let workspace = h.workspace.clone();
        let terminals = h.terminals.clone();
        let workspace_tick = h.workspace_tick.clone();
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);
                for (event, expected) in [
                    (AgentHookEvent::TurnStarted, AgentActivity::Working),
                    (AgentHookEvent::NeedsInput, AgentActivity::NeedsInput),
                    (AgentHookEvent::TurnEnded, AgentActivity::Waiting),
                ] {
                    let result = request(
                        &bridge_tx,
                        RemoteCommand::Action(ActionRequest::AgentHookEvent {
                            terminal_id: "t1".into(),
                            event,
                            pushed_from: None,
                        }),
                        "AgentHookEvent",
                    )
                    .await;
                    assert!(matches!(result, CommandResult::Ok(None)), "{result:?}");

                    // What the activity poll does on its next tick.
                    let mut cx = DaemonWorkspaceCx::new(&workspace_tick, &None, &None);
                    tracker.refresh(&workspace, &terminals, &mut cx);

                    let value = match request(&bridge_tx, RemoteCommand::GetState, "GetState").await
                    {
                        CommandResult::Ok(Some(v)) => v,
                        other => panic!("expected Ok(Some), got {other:?}"),
                    };
                    let resp: StateResponse = serde_json::from_value(value).expect("state");
                    let project = resp
                        .projects
                        .iter()
                        .find(|p| p.id == "s1")
                        .expect("session in snapshot");
                    assert_eq!(
                        project.agent_activity.get("t1"),
                        Some(&expected),
                        "after {event:?}"
                    );
                }

                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;
    }

    /// The cost Claude's status line reports lands on its session and shows
    /// in the next snapshot, beside whatever tokens the poll has read.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_status_lines_cost_reaches_the_snapshot() {
        let h = harness();
        let session = |id: &str, terminal: &str, kind: &str| {
            let mut project: okena_workspace::state::ProjectData =
                serde_json::from_value(serde_json::json!({
                    "id": id, "name": id, "path": "/tmp", kind: "go",
                }))
                .expect("project");
            project.layout = Some(LayoutNode::Terminal {
                terminal_id: Some(terminal.into()),
                minimized: false,
                detached: false,
                shell_type: ShellType::Custom {
                    path: "claude".into(),
                    args: Vec::new(),
                },
                zoom_level: 1.0,
                agent: false,
                pending_agent_resume: None,
                start_page: None,
            });
            project
        };
        {
            let mut ws = h.workspace.lock();
            let mut read = session("s1", "t1", "custom_session");
            read.agent_usage = Some(okena_core::agent_usage::AgentUsage {
                tokens: 45_000,
                output_only: false,
                cost_usd: None,
            });
            // An ordinary project someone runs claude in: not a session.
            let repo = session("repo", "t2", "unused");
            ws.data.project_order.extend(["s1".into(), "repo".into()]);
            ws.data.projects.extend([read, repo]);
        }
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);
                let usage_after = |terminal: &'static str, cost_usd: Option<f64>| {
                    let bridge_tx = bridge_tx.clone();
                    async move {
                        let result = request(
                            &bridge_tx,
                            RemoteCommand::Action(ActionRequest::AgentUsageReport {
                                terminal_id: terminal.into(),
                                cost_usd,
                                transcript_path: Some("/x/c1.jsonl".into()),
                            }),
                            "AgentUsageReport",
                        )
                        .await;
                        assert!(matches!(result, CommandResult::Ok(None)), "{result:?}");
                        let value =
                            match request(&bridge_tx, RemoteCommand::GetState, "GetState").await {
                                CommandResult::Ok(Some(v)) => v,
                                other => panic!("expected Ok(Some), got {other:?}"),
                            };
                        let resp: StateResponse = serde_json::from_value(value).expect("state");
                        resp.projects
                            .into_iter()
                            .map(|p| (p.id, p.agent_usage))
                            .collect::<HashMap<_, _>>()
                    }
                };

                let priced = usage_after("t1", Some(1.25)).await;
                let usage = priced["s1"].clone().expect("usage");
                assert_eq!((usage.tokens, usage.cost_usd), (45_000, Some(1.25)));
                // No cost in the report: what is known stands.
                let unchanged = usage_after("t1", None).await;
                assert_eq!(unchanged["s1"], priced["s1"]);
                // Not an agent session, and a terminal nobody has.
                assert_eq!(usage_after("t2", Some(9.0)).await["repo"], None);
                usage_after("gone", Some(9.0)).await;

                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;
    }

    /// `GetState` carries the daemon's status board, so a client resolves
    /// this daemon's status ids against this daemon's columns.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn get_state_carries_the_status_board() {
        let h = harness();
        let qa = {
            let mut settings = h.settings.lock();
            settings.status_board.enabled = true;
            settings.status_board.set_no_status_index(0);
            settings.status_board.add_column("QA")
        };
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);
                let result = request(&bridge_tx, RemoteCommand::GetState, "GetState").await;
                let value = match result {
                    CommandResult::Ok(Some(v)) => v,
                    other => panic!("expected Ok(Some), got {other:?}"),
                };
                let resp: StateResponse =
                    serde_json::from_value(value).expect("deserialize StateResponse");
                let board = resp.status_board.expect("the daemon sends its board");
                assert!(board.enabled);
                assert_eq!(
                    board
                        .columns
                        .last()
                        .map(|c| (c.id.as_str(), c.name.as_str())),
                    Some((qa.as_str(), "QA"))
                );
                assert_eq!(board.no_status_at, 0);

                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;
    }

    /// A pane no project layout lists (its project was removed while the PTY
    /// lived on) is still listed in the state and readable by id.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_terminal_outside_every_layout_is_listed_and_readable() {
        let h = harness();
        let terminal = Arc::new(Terminal::new(
            "orphan".to_string(),
            TerminalSize::default(),
            h.backend.transport(),
            "/tmp".to_string(),
        ));
        terminal.process_output(b"still here\r\n");
        h.terminals.lock().insert("orphan".to_string(), terminal);
        assert!(
            h.workspace.lock().data().projects.iter().all(|p| p
                .layout
                .as_ref()
                .and_then(|l| l.find_terminal_path("orphan"))
                .is_none()),
            "precondition: no layout lists the pane"
        );
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);

                let value = match request(&bridge_tx, RemoteCommand::GetState, "GetState").await {
                    CommandResult::Ok(Some(v)) => v,
                    other => panic!("expected Ok(Some), got {other:?}"),
                };
                let resp: StateResponse =
                    serde_json::from_value(value).expect("deserialize StateResponse");
                assert_eq!(resp.live_terminal_ids, vec!["orphan".to_string()]);

                let read = request(
                    &bridge_tx,
                    RemoteCommand::Action(ActionRequest::ReadContent {
                        terminal_id: "orphan".into(),
                        scrollback: None,
                    }),
                    "ReadContent",
                )
                .await;
                assert!(matches!(
                    read,
                    CommandResult::Ok(Some(ref v)) if v["content"] == "still here"
                ));

                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;
    }

    /// `read_content` with `scrollback` returns rows that scrolled off a
    /// 24-row screen; without it only the screen.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn read_content_with_scrollback_reaches_rows_above_the_screen() {
        let h = harness();
        let terminal = Arc::new(Terminal::new(
            "tall".to_string(),
            TerminalSize::default(),
            h.backend.transport(),
            "/tmp".to_string(),
        ));
        let output: String = (1..=40).map(|n| format!("row {n}\r\n")).collect();
        terminal.process_output(output.as_bytes());
        h.terminals.lock().insert("tall".to_string(), terminal);
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);
                let read = |scrollback| {
                    request(
                        &bridge_tx,
                        RemoteCommand::Action(ActionRequest::ReadContent {
                            terminal_id: "tall".into(),
                            scrollback,
                        }),
                        "ReadContent",
                    )
                };
                let content = |result: CommandResult| match result {
                    CommandResult::Ok(Some(v)) => v["content"].as_str().unwrap().to_string(),
                    other => panic!("expected Ok(Some), got {other:?}"),
                };

                let screen = content(read(None).await);
                assert!(!screen.contains("row 10\n"), "{screen}");
                assert!(screen.ends_with("row 40"), "{screen}");

                let tail = content(read(std::num::NonZeroU32::new(35)).await);
                let expected: Vec<String> = (6..=40).map(|n| format!("row {n}")).collect();
                assert_eq!(tail, expected.join("\n"));

                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;
    }

    /// Without a tmux session to capture, an export returns the terminal's
    /// whole history from memory, rows already moved to the compressed
    /// archive included.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn export_without_a_tmux_capture_returns_the_archived_history() {
        let h = harness();
        let terminal = Arc::new(Terminal::new(
            "long".to_string(),
            TerminalSize::default(),
            h.backend.transport(),
            "/tmp".to_string(),
        ));
        let rows = okena_terminal::terminal::LIVE_HISTORY_LINES + 500;
        let output: String = (1..=rows).map(|n| format!("row {n}\r\n")).collect();
        terminal.process_output(output.as_bytes());
        h.terminals.lock().insert("long".to_string(), terminal);
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);
                let exported = request(
                    &bridge_tx,
                    RemoteCommand::Action(ActionRequest::ExportBuffer {
                        terminal_id: "long".into(),
                    }),
                    "ExportBuffer",
                )
                .await;
                let content = match exported {
                    CommandResult::Ok(Some(v)) => v["content"].as_str().unwrap().to_string(),
                    other => panic!("expected Ok(Some), got {other:?}"),
                };
                let expected: Vec<String> = (1..=rows).map(|n| format!("row {n}")).collect();
                assert_eq!(content, expected.join("\n"));

                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;
    }

    /// Show/hide and fullscreen aimed at a desktop's extra window are
    /// validated and accepted (the server pushes them to that desktop) without
    /// touching the daemon's own main window.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn extra_window_show_hide_and_fullscreen_are_validated_not_applied() {
        let h = harness();
        {
            let mut data = workspace_with_worktree_child();
            for (project, id) in data.projects.iter_mut().zip(["t1", "t2"]) {
                if let Some(LayoutNode::Terminal { terminal_id, .. }) = &mut project.layout {
                    *terminal_id = Some(id.into());
                }
            }
            *h.workspace.lock() = Workspace::new(data);
        }
        let workspace = h.workspace.clone();
        let extra = uuid::Uuid::new_v4().to_string();
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);
                let act = |action| request(&bridge_tx, RemoteCommand::Action(action), "action");
                let hide =
                    |project_id: &str, window: &str| ActionRequest::SetProjectShowInOverview {
                        project_id: project_id.into(),
                        show: false,
                        window: Some(window.into()),
                    };
                let fullscreen = |terminal_id: Option<&str>| ActionRequest::SetFullscreen {
                    project_id: "p1".into(),
                    terminal_id: terminal_id.map(str::to_string),
                    window: Some(extra.clone()),
                };

                assert!(matches!(
                    act(hide("p1", &extra)).await,
                    CommandResult::Ok(None)
                ));
                assert!(matches!(
                    act(fullscreen(Some("t1"))).await,
                    CommandResult::Ok(None)
                ));
                // Leaving fullscreen names no terminal.
                assert!(matches!(
                    act(fullscreen(None)).await,
                    CommandResult::Ok(None)
                ));
                assert!(
                    workspace
                        .lock()
                        .data()
                        .main_window
                        .hidden_project_ids
                        .is_empty(),
                    "an extra window's hide must not hide the project in main"
                );

                assert!(matches!(
                    act(hide("missing", &extra)).await,
                    CommandResult::Err(e) if e == "project not found: missing"
                ));
                assert!(matches!(
                    act(fullscreen(Some("missing"))).await,
                    CommandResult::Err(e) if e == "terminal not found: missing"
                ));
                // `t2` exists, but in another project's layout.
                assert!(matches!(
                    act(fullscreen(Some("t2"))).await,
                    CommandResult::Err(e) if e == "terminal not found: t2"
                ));

                // The daemon's own main window still applies the change.
                assert!(matches!(
                    act(hide("p1", "main")).await,
                    CommandResult::Ok(None)
                ));
                assert!(
                    workspace
                        .lock()
                        .data()
                        .main_window
                        .hidden_project_ids
                        .contains("p1")
                );

                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn claude_terminal_info_reports_the_registry_agent_state() {
        let h = harness();
        let terminal = Arc::new(Terminal::new(
            "claude-pane".to_string(),
            TerminalSize::default(),
            h.backend.transport(),
            "/tmp".to_string(),
        ));
        terminal.hydrate_agent_status(Some(okena_core::agent_status::AgentStatus::new_clamped(
            okena_core::agent_status::AgentLifecycle::Working,
            None,
            Default::default(),
        )));
        terminal.process_output(
            b"WARNING: Loading development channels\r\n\xe2\x9d\xaf 1. I am using this for local development\r\n",
        );
        h.terminals
            .lock()
            .insert("claude-pane".to_string(), terminal);
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);

                let known = request(
                    &bridge_tx,
                    RemoteCommand::ClaudeTerminalInfo {
                        terminal_id: "claude-pane".to_string(),
                        probe_foreground: false,
                        read_screen: true,
                    },
                    "ClaudeTerminalInfo",
                )
                .await;
                let value = match known {
                    CommandResult::Ok(Some(v)) => v,
                    other => panic!("expected Ok(Some), got {other:?}"),
                };
                let info: ClaudeTerminalInfo =
                    serde_json::from_value(value).expect("deserialize ClaudeTerminalInfo");
                assert_eq!(
                    info,
                    ClaudeTerminalInfo {
                        session: None,
                        lifecycle: Some(okena_core::agent_status::AgentLifecycle::Working),
                        foreground_command: None,
                        shell_idle: false,
                        startup_dialog: Some(ApiClaudeStartupDialog::Channels),
                        startup_text: Some(
                            "WARNING: Loading development channels [1. I am using this for local development]"
                                .to_string()
                        ),
                    }
                );

                let unknown = request(
                    &bridge_tx,
                    RemoteCommand::ClaudeTerminalInfo {
                        terminal_id: "missing".to_string(),
                        probe_foreground: true,
                        read_screen: false,
                    },
                    "ClaudeTerminalInfo unknown",
                )
                .await;
                assert!(matches!(
                    unknown,
                    CommandResult::Err(ref error) if error == "terminal not found: missing"
                ));

                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;
    }

    /// Reattaches every terminal it is asked to, recording the ids.
    struct ReconnectingBackend {
        reconnected: Arc<Mutex<Vec<String>>>,
    }

    impl TerminalBackend for ReconnectingBackend {
        fn transport(&self) -> Arc<dyn TerminalTransport> {
            Arc::new(crate::test_support::StubTransport)
        }

        fn create_terminal(
            &self,
            _cwd: &str,
            _shell: Option<&ShellType>,
        ) -> anyhow::Result<String> {
            anyhow::bail!("reconnecting backend: create_terminal not supported")
        }

        fn reconnect_terminal(
            &self,
            terminal_id: &str,
            _cwd: &str,
            _shell: Option<&ShellType>,
        ) -> anyhow::Result<String> {
            self.reconnected.lock().push(terminal_id.to_string());
            Ok(terminal_id.to_string())
        }

        fn kill(&self, _terminal_id: &str) {}

        fn capture_buffer(&self, _terminal_id: &str) -> Option<std::path::PathBuf> {
            None
        }

        fn supports_buffer_capture(&self) -> bool {
            false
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

    /// After a restart a headless daemon has spawned no pane; a Claude session
    /// read must spawn a persisted one, as a screen read does, instead of
    /// answering "terminal not found".
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn claude_terminal_info_spawns_a_persisted_pane() {
        let mut h = harness();
        let reconnected = Arc::new(Mutex::new(Vec::new()));
        h.backend = Arc::new(ReconnectingBackend {
            reconnected: reconnected.clone(),
        });
        h.workspace = Arc::new(Mutex::new(Workspace::new(
            workspace_with_initialized_terminal("persisted"),
        )));
        let terminals = h.terminals.clone();
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);

                let info = request(
                    &bridge_tx,
                    RemoteCommand::ClaudeTerminalInfo {
                        terminal_id: "persisted".to_string(),
                        probe_foreground: false,
                        read_screen: true,
                    },
                    "ClaudeTerminalInfo persisted",
                )
                .await;
                assert!(
                    matches!(info, CommandResult::Ok(Some(_))),
                    "expected the pane's info, got {info:?}"
                );
                assert_eq!(*reconnected.lock(), ["persisted"]);
                assert!(terminals.lock().contains_key("persisted"));

                // A terminal in no project's layout is still unknown.
                let unknown = request(
                    &bridge_tx,
                    RemoteCommand::ClaudeTerminalInfo {
                        terminal_id: "missing".to_string(),
                        probe_foreground: false,
                        read_screen: false,
                    },
                    "ClaudeTerminalInfo missing",
                )
                .await;
                assert!(matches!(
                    unknown,
                    CommandResult::Err(ref error) if error == "terminal not found: missing"
                ));
                assert_eq!(*reconnected.lock(), ["persisted"]);

                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;
    }

    /// Reports `shell_pid` as every terminal's foreground shell and counts the
    /// lookups. Linux only, like the one test that uses it.
    #[cfg(target_os = "linux")]
    struct ShellPidBackend {
        shell_pid: u32,
        foreground_lookups: Arc<std::sync::atomic::AtomicUsize>,
    }

    #[cfg(target_os = "linux")]
    impl TerminalBackend for ShellPidBackend {
        fn transport(&self) -> Arc<dyn TerminalTransport> {
            Arc::new(StubTransport)
        }
        fn create_terminal(
            &self,
            _cwd: &str,
            _shell: Option<&ShellType>,
        ) -> anyhow::Result<String> {
            anyhow::bail!("shell pid backend does not create terminals")
        }
        fn reconnect_terminal(
            &self,
            _terminal_id: &str,
            _cwd: &str,
            _shell: Option<&ShellType>,
        ) -> anyhow::Result<String> {
            anyhow::bail!("shell pid backend does not reconnect terminals")
        }
        fn kill(&self, _terminal_id: &str) {}
        fn capture_buffer(&self, _terminal_id: &str) -> Option<std::path::PathBuf> {
            None
        }
        fn supports_buffer_capture(&self) -> bool {
            false
        }
        fn is_remote(&self) -> bool {
            false
        }
        fn get_shell_pid(&self, _terminal_id: &str) -> Option<u32> {
            Some(self.shell_pid)
        }
        fn get_foreground_shell_pid(&self, _terminal_id: &str) -> Option<u32> {
            self.foreground_lookups
                .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
            Some(self.shell_pid)
        }
        fn get_service_pids(&self, _terminal_id: &str) -> Vec<u32> {
            Vec::new()
        }
    }

    #[cfg(target_os = "linux")]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn claude_terminal_info_probes_the_foreground_only_on_request() {
        use std::os::unix::process::CommandExt as _;

        let directory = std::env::temp_dir().join(format!("okena-fg-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&directory).expect("create fixture dir");
        let claude = directory.join("claude");
        std::fs::copy("/bin/sh", &claude).expect("copy sh as claude");
        // `; :` keeps both shells from exec-ing their last command.
        let mut shell = std::process::Command::new("sh")
            .arg("-c")
            .arg(format!("{} -c 'sleep 30; :'; :", claude.display()))
            .process_group(0)
            .spawn()
            .expect("spawn shell");
        let shell_pid = shell.id();
        let children_file = format!("/proc/{shell_pid}/task/{shell_pid}/children");
        let mut child_pid = None;
        for _ in 0..200 {
            child_pid = std::fs::read_to_string(&children_file)
                .ok()
                .and_then(|children| children.split_whitespace().next().map(str::to_string));
            if child_pid.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }

        let foreground_lookups = Arc::new(std::sync::atomic::AtomicUsize::new(0));
        let mut h = harness();
        h.backend = Arc::new(ShellPidBackend {
            shell_pid,
            foreground_lookups: foreground_lookups.clone(),
        });
        let terminal = Arc::new(Terminal::new(
            "claude-pane".to_string(),
            TerminalSize::default(),
            h.backend.transport(),
            "/tmp".to_string(),
        ));
        h.terminals
            .lock()
            .insert("claude-pane".to_string(), terminal);
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        let (read, probed) = local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);
                let mut results = Vec::new();
                for probe_foreground in [false, true] {
                    let result = request(
                        &bridge_tx,
                        RemoteCommand::ClaudeTerminalInfo {
                            terminal_id: "claude-pane".to_string(),
                            probe_foreground,
                            read_screen: false,
                        },
                        "ClaudeTerminalInfo",
                    )
                    .await;
                    let value = match result {
                        CommandResult::Ok(Some(v)) => v,
                        other => panic!("expected Ok(Some), got {other:?}"),
                    };
                    let info: ClaudeTerminalInfo =
                        serde_json::from_value(value).expect("deserialize ClaudeTerminalInfo");
                    let lookups = foreground_lookups.load(std::sync::atomic::Ordering::Relaxed);
                    results.push((info.foreground_command, lookups));
                }
                drop(bridge_tx);
                handle.await.expect("loop task joins");
                (results[0].clone(), results[1].clone())
            })
            .await;

        let _ = std::process::Command::new("kill")
            .arg("--")
            .arg(format!("-{shell_pid}"))
            .status();
        let _ = shell.wait();
        let _ = std::fs::remove_dir_all(&directory);

        assert!(child_pid.is_some(), "shell never started its child");
        assert_eq!(read, (None, 0), "a read without the probe looks nothing up");
        assert_eq!(probed, (Some("claude".to_string()), 1));
    }

    #[test]
    fn known_terminal_ids_cover_the_registry_and_the_workspace() {
        let workspace = Arc::new(Mutex::new(workspace_with_migration_terminals("/tmp")));
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));
        terminals.lock().insert(
            "registered".to_string(),
            Arc::new(Terminal::new(
                "registered".to_string(),
                TerminalSize::default(),
                Arc::new(StubTransport),
                "/tmp".to_string(),
            )),
        );

        assert_eq!(
            known_terminal_ids(&terminals, &workspace),
            HashSet::from([
                "registered".to_string(),
                "ordinary".to_string(),
                "hook".to_string()
            ])
        );
    }

    /// App-scoped `GetSettingsSchema` returns `Ok(Some(_))` with settings keys.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn get_settings_schema_round_trip() {
        let h = harness();
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);
                let result = request(
                    &bridge_tx,
                    RemoteCommand::Action(ActionRequest::GetSettingsSchema),
                    "GetSettingsSchema",
                )
                .await;
                match result {
                    CommandResult::Ok(Some(v)) => {
                        let obj = v.as_object().expect("schema is an object");
                        assert!(obj.contains_key("font_size"));
                        assert!(obj.contains_key("theme_mode"));
                    }
                    other => panic!("expected Ok(Some), got {other:?}"),
                }

                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;
    }

    /// A workspace-scoped action (`CreateFolder`) returns `Ok(_)` and mutates the
    /// shared workspace.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn create_folder_action_mutates_workspace() {
        let h = harness();
        let workspace_for_assert = h.workspace.clone();
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);
                let result = request(
                    &bridge_tx,
                    RemoteCommand::Action(ActionRequest::CreateFolder { name: "f".into() }),
                    "CreateFolder",
                )
                .await;
                assert!(
                    matches!(result, CommandResult::Ok(_)),
                    "expected Ok, got {result:?}"
                );

                // The shared workspace now has the folder.
                {
                    let ws = workspace_for_assert.lock();
                    assert_eq!(ws.data().folders.len(), 1, "folder was created");
                    assert_eq!(ws.data().folders[0].name, "f");
                }

                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn merge_close_rejects_worktree_still_being_created() {
        let h = harness();
        {
            let mut workspace = h.workspace.lock();
            *workspace = Workspace::new(workspace_with_worktree_child());
            workspace.mark_creating_project("wt1");
        }
        let workspace_for_assert = h.workspace.clone();
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);
                let result = request(
                    &bridge_tx,
                    RemoteCommand::Action(ActionRequest::CloseWorktree {
                        project_id: "wt1".into(),
                        merge: true,
                        stash: false,
                        fetch: false,
                        push: false,
                        delete_branch: false,
                    }),
                    "CloseWorktree",
                )
                .await;

                assert!(
                    matches!(&result, CommandResult::Err(error) if error == "worktree is still being created"),
                    "mid-create merge close must be rejected: {result:?}"
                );
                {
                    let workspace = workspace_for_assert.lock();
                    assert!(workspace.project("wt1").is_some());
                    assert!(workspace.is_creating_project("wt1"));
                    assert!(!workspace.is_project_closing("wt1"));
                }

                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn non_merge_close_rejects_worktree_already_closing() {
        let h = harness();
        {
            let mut workspace = h.workspace.lock();
            *workspace = Workspace::new(workspace_with_worktree_child());
            workspace.mark_closing_project_authoritative("wt1");
        }
        let workspace_for_assert = h.workspace.clone();
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);
                let result = request(
                    &bridge_tx,
                    RemoteCommand::Action(ActionRequest::CloseWorktree {
                        project_id: "wt1".into(),
                        merge: false,
                        stash: false,
                        fetch: false,
                        push: false,
                        delete_branch: false,
                    }),
                    "CloseWorktree",
                )
                .await;

                assert!(matches!(
                    &result,
                    CommandResult::Err(error) if error == "worktree is already closing"
                ));
                {
                    let workspace = workspace_for_assert.lock();
                    assert!(workspace.project("wt1").is_some());
                    assert!(workspace.is_project_closing("wt1"));
                }

                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn merge_close_keeps_command_loop_responsive_during_hook() {
        use std::process::Command;
        use std::time::Duration;

        let repo = std::env::temp_dir().join(format!(
            "okena-close-responsive-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let worktree = repo.with_extension("worktree");
        std::fs::create_dir_all(&repo).expect("create repository directory");
        let git = |cwd: &std::path::Path, args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .expect("run git");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "test@okena.local"]);
        git(&repo, &["config", "user.name", "Okena Test"]);
        // Never sign fixture commits: see `direct_removal_fixture`.
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("file.txt"), "base\n").expect("write fixture");
        git(&repo, &["add", "file.txt"]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                worktree.to_str().expect("utf-8 worktree path"),
            ],
        );

        let h = harness();
        {
            let mut data = workspace_with_worktree_child();
            data.projects[0].path = repo.to_string_lossy().into_owned();
            data.projects[1].path = worktree.to_string_lossy().into_owned();
            let metadata = data.projects[1]
                .worktree_info
                .as_mut()
                .expect("worktree metadata");
            metadata.main_repo_path = repo.to_string_lossy().into_owned();
            metadata.worktree_path = worktree.to_string_lossy().into_owned();
            metadata.branch_name = "feature".into();
            *h.workspace.lock() = Workspace::new(data);
            h.settings.lock().hooks.worktree.pre_merge = Some("sleep 1".into());
        }
        let workspace_for_assert = h.workspace.clone();
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);
                let close = tokio::time::timeout(
                    Duration::from_millis(500),
                    request(
                        &bridge_tx,
                        RemoteCommand::Action(ActionRequest::CloseWorktree {
                            project_id: "wt1".into(),
                            merge: true,
                            stash: false,
                            fetch: false,
                            push: false,
                            delete_branch: false,
                        }),
                        "CloseWorktree",
                    ),
                )
                .await
                .expect("close is accepted before the slow hook finishes");
                assert!(
                    matches!(close, CommandResult::Ok(Some(ref value)) if value["pending"] == true),
                    "background close must report pending: {close:?}"
                );

                tokio::time::timeout(
                    Duration::from_millis(500),
                    request(&bridge_tx, RemoteCommand::GetState, "GetState during close"),
                )
                .await
                .expect("command loop remains responsive while pre_merge runs");
                assert!(workspace_for_assert.lock().is_project_closing("wt1"));

                tokio::time::timeout(Duration::from_secs(5), async {
                    loop {
                        if workspace_for_assert.lock().project("wt1").is_none() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(25)).await;
                    }
                })
                .await
                .expect("background close completes");

                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;

        std::fs::remove_dir_all(&repo).ok();
        std::fs::remove_dir_all(&worktree).ok();
    }

    // ── Startup terminal materialization ──────────────────────────────────────

    /// A `WorkspaceData` carrying one project whose layout is a single
    /// uninitialized terminal slot (`terminal_id: None`) — the normal persisted
    /// state for a restored project. `path` is the project cwd the PTY spawns in.
    fn workspace_with_uninitialized_terminal(path: &str) -> WorkspaceData {
        use okena_state::{LayoutNode, ProjectData};
        let project = ProjectData {
            worktree_ports: Vec::new(),
            worktree_setup: Default::default(),
            space_id: okena_core::spaces::default_space_id(),
            id: "p1".to_string(),
            name: "Project p1".to_string(),
            path: path.to_string(),
            layout: Some(LayoutNode::Terminal {
                terminal_id: None,
                start_page: None,
                pending_agent_resume: None,
                minimized: false,
                detached: false,
                shell_type: ShellType::Default,
                zoom_level: 1.0,
                agent: false,
            }),
            terminal_names: Default::default(),
            status: None,
            hidden_terminals: Default::default(),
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
            service_terminals: Default::default(),
            agent_sessions: Default::default(),
            default_shell: None,
            hook_terminals: Default::default(),
            pinned: false,
            last_activity_at: None,
            is_creating: false,
            is_closing: false,
            creating_progress: None,
            verification_runs: Vec::new(),
        };
        WorkspaceData {
            version: 1,
            agent_session_history: Default::default(),
            dismissed_worktree_paths: Vec::new(),
            projects: vec![project],
            project_order: vec!["p1".to_string()],
            folders: Vec::new(),
            service_panel_heights: Default::default(),
            hook_panel_heights: Default::default(),
            main_window: Default::default(),
            extra_windows: Vec::new(),
        }
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn blocked_content_search_keeps_workspace_live_and_replies_after_release() {
        let fixture =
            std::env::temp_dir().join(format!("okena-content-search-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&fixture).expect("create content search fixture");
        let fixture_path = fixture.to_str().expect("fixture path is utf-8");
        let workspace = Arc::new(Mutex::new(Workspace::new(
            workspace_with_uninitialized_terminal(fixture_path),
        )));
        let search = {
            let workspace = workspace.lock();
            prepare_content_search(
                &workspace,
                "p1".to_string(),
                "needle".to_string(),
                false,
                "literal".to_string(),
                1000,
                None,
                0,
                false,
            )
            .expect("prepare content search")
        };

        let (started_tx, started_rx) = oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let (reply_tx, reply_rx) = oneshot::channel();
        spawn_content_search_with(
            search,
            Some(reply_tx),
            &tokio::runtime::Handle::current(),
            Arc::new(Semaphore::new(1)),
            move |_search, cancelled| {
                started_tx.send(()).expect("signal blocked search");
                release_rx.recv().expect("release blocked search");
                assert!(!cancelled.load(std::sync::atomic::Ordering::Relaxed));
                CommandResult::Ok(Some(serde_json::json!(["done"])))
            },
        );

        started_rx.await.expect("content search worker started");

        let backend: Arc<dyn TerminalBackend> = Arc::new(StubBackend);
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));
        let settings = default_settings();
        let (workspace_tick, _workspace_rx) = watch::channel(0u64);
        let mut focus_manager = FocusManager::new();
        let unrelated_result = run_main_workspace_action(
            ActionRequest::RenameProject {
                project_id: "p1".to_string(),
                name: "Renamed while searching".to_string(),
            },
            &workspace,
            &mut focus_manager,
            &backend,
            &terminals,
            &settings,
            &workspace_tick,
            &None,
            &None,
        );
        assert!(matches!(unrelated_result, CommandResult::Ok(None)));
        assert_eq!(
            workspace
                .lock()
                .project("p1")
                .map(|project| project.name.clone()),
            Some("Renamed while searching".to_string()),
            "unrelated action can acquire and mutate the workspace"
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(25), async {
                tokio::task::yield_now().await;
            })
            .await
            .is_ok(),
            "runtime remains live while search worker is blocked"
        );

        release_tx.send(()).expect("release content search worker");
        let result = tokio::time::timeout(std::time::Duration::from_secs(1), reply_rx)
            .await
            .expect("content search reply timeout")
            .expect("content search reply");
        assert!(matches!(result, CommandResult::Ok(Some(_))));

        std::fs::remove_dir_all(fixture).expect("remove content search fixture");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dropped_search_reply_cancels_only_its_worker_and_releases_its_permit() {
        let fixture = std::env::temp_dir().join(format!(
            "okena-content-search-cancel-{}",
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&fixture).expect("create content search fixture");
        let fixture_path = fixture.to_str().expect("fixture path is utf-8");
        let workspace = Workspace::new(workspace_with_uninitialized_terminal(fixture_path));
        let prepare_search = || {
            prepare_content_search(
                &workspace,
                "p1".to_string(),
                "needle".to_string(),
                false,
                "literal".to_string(),
                1000,
                None,
                0,
                false,
            )
            .expect("prepare content search")
        };
        let permits = Arc::new(Semaphore::new(2));

        let (a_started_tx, a_started_rx) = oneshot::channel();
        let (a_cancelled_tx, a_cancelled_rx) = oneshot::channel();
        let (a_reply_tx, a_reply_rx) = oneshot::channel();
        spawn_content_search_with(
            prepare_search(),
            Some(a_reply_tx),
            &tokio::runtime::Handle::current(),
            permits.clone(),
            move |_search, cancelled| {
                a_started_tx.send(()).expect("signal search A started");
                while !cancelled.load(std::sync::atomic::Ordering::Relaxed) {
                    std::thread::sleep(std::time::Duration::from_millis(1));
                }
                a_cancelled_tx.send(()).expect("signal search A cancelled");
                CommandResult::Ok(None)
            },
        );
        a_started_rx.await.expect("search A started");

        let (b_started_tx, b_started_rx) = oneshot::channel();
        let (b_release_tx, b_release_rx) = std::sync::mpsc::channel();
        let (b_reply_tx, b_reply_rx) = oneshot::channel();
        spawn_content_search_with(
            prepare_search(),
            Some(b_reply_tx),
            &tokio::runtime::Handle::current(),
            permits.clone(),
            move |_search, cancelled| {
                b_started_tx.send(()).expect("signal search B started");
                b_release_rx.recv().expect("release search B");
                assert!(
                    !cancelled.load(std::sync::atomic::Ordering::Relaxed),
                    "cancelling search A must not cancel search B"
                );
                CommandResult::Ok(Some(serde_json::json!(["b"])))
            },
        );
        b_started_rx.await.expect("search B started");

        let (c_started_tx, mut c_started_rx) = oneshot::channel();
        let (c_reply_tx, c_reply_rx) = oneshot::channel();
        spawn_content_search_with(
            prepare_search(),
            Some(c_reply_tx),
            &tokio::runtime::Handle::current(),
            permits,
            move |_search, cancelled| {
                assert!(!cancelled.load(std::sync::atomic::Ordering::Relaxed));
                c_started_tx.send(()).expect("signal search C started");
                CommandResult::Ok(Some(serde_json::json!(["c"])))
            },
        );
        assert!(
            tokio::time::timeout(std::time::Duration::from_millis(25), &mut c_started_rx)
                .await
                .is_err(),
            "search C must wait while A and B own both permits"
        );

        drop(a_reply_rx);
        tokio::time::timeout(std::time::Duration::from_secs(1), a_cancelled_rx)
            .await
            .expect("search A cancellation timeout")
            .expect("search A observes cancellation");
        tokio::time::timeout(std::time::Duration::from_secs(1), c_started_rx)
            .await
            .expect("search C start timeout")
            .expect("search C starts after A releases its permit");

        b_release_tx.send(()).expect("release search B");
        let b_result = b_reply_rx.await.expect("search B reply");
        let c_result = c_reply_rx.await.expect("search C reply");
        assert!(matches!(b_result, CommandResult::Ok(Some(_))));
        assert!(matches!(c_result, CommandResult::Ok(Some(_))));

        std::fs::remove_dir_all(fixture).expect("remove content search fixture");
    }

    /// An owned project operation runs as its own task: the caller keeps making
    /// progress while it is parked, and the reply still arrives when it ends.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn owned_project_operation_leaves_its_caller_free_and_keeps_its_reply() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (release_tx, release_rx) = oneshot::channel::<()>();
                let (reply_tx, mut reply_rx) = oneshot::channel();
                spawn_owned_project_operation(Some(reply_tx), async move {
                    release_rx.await.expect("operation released");
                    CommandResult::Err("checkout preserved".to_string())
                });

                for _ in 0..4 {
                    tokio::task::yield_now().await;
                }
                assert!(
                    matches!(
                        reply_rx.try_recv(),
                        Err(oneshot::error::TryRecvError::Empty)
                    ),
                    "the operation is still running, so its reply is still owed"
                );

                release_tx.send(()).expect("release operation");
                assert!(matches!(
                    reply_rx.await.expect("owned operation reply"),
                    CommandResult::Err(error) if error == "checkout preserved"
                ));
            })
            .await;
    }

    /// Detaching the owned worktree/rename operations must not drop their
    /// replies: each still answers its bridge caller authoritatively.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn detached_project_operations_still_reply_through_the_bridge() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (bridge_tx, bridge_rx) = bridge_channel();
                let handle = harness().spawn_loop(bridge_rx);
                for (command, label) in [
                    (
                        RemoteCommand::Action(ActionRequest::RemoveWorktreeProject {
                            project_id: "missing".to_string(),
                            force: false,
                        }),
                        "remove worktree project",
                    ),
                    (
                        RemoteCommand::Action(ActionRequest::ForceRemoveWorktreeProject {
                            project_id: "missing".to_string(),
                        }),
                        "force remove worktree project",
                    ),
                    (
                        RemoteCommand::Action(ActionRequest::RenameProjectDirectory {
                            project_id: "missing".to_string(),
                            new_name: "renamed".to_string(),
                        }),
                        "rename project directory",
                    ),
                ] {
                    assert!(
                        matches!(
                            request(&bridge_tx, command, label).await,
                            CommandResult::Err(_)
                        ),
                        "{label} keeps its authoritative reply"
                    );
                }
                drop(bridge_tx);
                handle.await.expect("command loop joins");
            })
            .await;
    }

    /// The blocking command body runs on the blocking pool, never on the thread
    /// driving the LocalSet, and its reply is delivered from there.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn blocking_command_runs_off_the_reactor_thread() {
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let reactor_thread = std::thread::current().id();
                let (started_tx, started_rx) = std::sync::mpsc::channel();
                let (release_tx, release_rx) = std::sync::mpsc::channel();
                let (reply_tx, mut reply_rx) = oneshot::channel();
                spawn_blocking_command_with(
                    Some(reply_tx),
                    &tokio::runtime::Handle::current(),
                    move || {
                        started_tx
                            .send(std::thread::current().id())
                            .expect("signal blocking body started");
                        release_rx.recv().expect("release blocking body");
                        CommandResult::Ok(None)
                    },
                );

                let body_thread = started_rx.recv().expect("blocking body started");
                assert_ne!(
                    body_thread, reactor_thread,
                    "the blocking body must not run on the reactor thread"
                );
                assert!(
                    matches!(
                        reply_rx.try_recv(),
                        Err(oneshot::error::TryRecvError::Empty)
                    ),
                    "the reply waits for the blocking body"
                );

                release_tx.send(()).expect("release blocking body");
                assert!(matches!(
                    reply_rx.await.expect("blocking command reply"),
                    CommandResult::Ok(None)
                ));
            })
            .await;
    }

    /// The offloaded filesystem actions keep producing their authoritative
    /// results through the real bridge, error replies included.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn blocking_filesystem_actions_reply_through_the_bridge() {
        let fixture =
            std::env::temp_dir().join(format!("okena-blocking-actions-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&fixture).expect("create fixture");
        std::fs::write(fixture.join("needle.txt"), "needle\n").expect("write fixture file");
        let root = fixture.to_string_lossy().into_owned();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (bridge_tx, bridge_rx) = bridge_channel();
                let handle = harness().spawn_loop(bridge_rx);

                let listed = request(
                    &bridge_tx,
                    RemoteCommand::Action(ActionRequest::ListPathFiles {
                        root: root.clone(),
                        show_ignored: false,
                    }),
                    "list path files",
                )
                .await;
                let CommandResult::Ok(Some(listed)) = listed else {
                    panic!("list path files must reply with a listing");
                };
                assert!(listed.to_string().contains("needle.txt"));

                let found = request(
                    &bridge_tx,
                    RemoteCommand::Action(ActionRequest::SearchPathContent {
                        root: root.clone(),
                        query: "needle".to_string(),
                        case_sensitive: false,
                        mode: "literal".to_string(),
                        max_results: 10,
                        file_glob: None,
                        context_lines: 0,
                        show_ignored: false,
                    }),
                    "search path content",
                )
                .await;
                let CommandResult::Ok(Some(found)) = found else {
                    panic!("path content search must reply with results");
                };
                assert!(found.to_string().contains("needle.txt"));

                let deleted = request(
                    &bridge_tx,
                    RemoteCommand::Action(ActionRequest::DeletePath {
                        root: root.clone(),
                        relative_path: "needle.txt".to_string(),
                    }),
                    "delete path",
                )
                .await;
                assert!(matches!(deleted, CommandResult::Ok(_)));
                assert!(!fixture.join("needle.txt").exists());

                assert!(
                    matches!(
                        request(
                            &bridge_tx,
                            RemoteCommand::Action(ActionRequest::GitListPullRequests {
                                project_id: "missing".to_string(),
                                limit: 5,
                                query: String::new(),
                            }),
                            "list pull requests",
                        )
                        .await,
                        CommandResult::Err(_)
                    ),
                    "an offloaded failure still replies"
                );

                drop(bridge_tx);
                handle.await.expect("command loop joins");
            })
            .await;

        std::fs::remove_dir_all(&fixture).expect("remove fixture");
    }

    /// The acceptance for CORR-2: a worktree removal parked in its physical
    /// phase must not hold the sole bridge consumer. The removal's own
    /// `on_worktree_close` hook is the park — it runs inside the removal's
    /// blocking phase and waits for the test — and terminal input for an
    /// unrelated live terminal must be answered while it waits.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_parked_worktree_removal_still_serves_terminal_input() {
        let (fixture, workspace) = direct_removal_fixture("responsive");
        let started = fixture.join("close-hook-started");
        let release = fixture.join("close-hook-release");

        let mut h = harness();
        h.workspace = workspace.clone();
        h.settings.lock().hooks.worktree.on_close = Some(format!(
            "touch '{}'; for _ in $(seq 1 300); do [ -e '{}' ] && break; sleep 0.02; done",
            started.display(),
            release.display(),
        ));
        // A live terminal in the OTHER project: nothing about it is torn down by
        // the worktree removal, so its input has no reason to wait.
        h.terminals.lock().insert(
            "unrelated-terminal".to_string(),
            Arc::new(Terminal::new(
                "unrelated-terminal".to_string(),
                TerminalSize::default(),
                h.backend.transport(),
                fixture.join("main").to_string_lossy().into_owned(),
            )),
        );

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let (bridge_tx, bridge_rx) = bridge_channel();
                let handle = h.spawn_loop(bridge_rx);

                let (remove_reply_tx, mut remove_reply_rx) = oneshot::channel();
                bridge_tx
                    .send(BridgeMessage {
                        command: RemoteCommand::Action(ActionRequest::RemoveWorktreeProject {
                            project_id: "wt1".to_string(),
                            force: true,
                        }),
                        reply: Some(remove_reply_tx),
                    })
                    .await
                    .expect("send worktree removal");

                // A removal refused before its hook answers at once; waiting
                // out the timeout would hide its error.
                let parked = tokio::time::timeout(Duration::from_secs(20), async {
                    while !started.exists() {
                        if let Ok(early) = remove_reply_rx.try_recv() {
                            return Err(early);
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                    Ok(())
                })
                .await;
                match parked {
                    Ok(Ok(())) => {}
                    Ok(Err(early)) => panic!("the removal ended before its close hook: {early:?}"),
                    Err(_) => panic!("the removal did not reach its close hook within 20 s"),
                }

                let input = tokio::time::timeout(
                    Duration::from_millis(500),
                    request(
                        &bridge_tx,
                        RemoteCommand::Action(ActionRequest::SendBytes {
                            terminal_id: "unrelated-terminal".to_string(),
                            data: b"ls\n".to_vec(),
                        }),
                        "SendBytes during removal",
                    ),
                )
                .await
                .expect("input is served while the removal is parked");
                assert!(matches!(input, CommandResult::Ok(_)));
                assert!(
                    matches!(
                        remove_reply_rx.try_recv(),
                        Err(oneshot::error::TryRecvError::Empty)
                    ),
                    "the removal is still parked, so the input overtook it"
                );

                std::fs::write(&release, b"").expect("release the close hook");
                let removed = tokio::time::timeout(Duration::from_secs(20), remove_reply_rx)
                    .await
                    .expect("removal reply timeout")
                    .expect("removal reply");
                assert!(
                    matches!(removed, CommandResult::Ok(_)),
                    "the detached removal still finishes and answers its caller"
                );

                drop(bridge_tx);
                handle.await.expect("command loop joins");
            })
            .await;

        std::fs::remove_dir_all(&fixture).ok();
    }

    /// The claim is taken on the command loop, before the operation detaches: a
    /// close arriving during the removal's preflight must lose to the caller who
    /// asked first, instead of removing the checkout out from under it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn a_detached_removal_claims_its_project_before_a_racing_close() {
        let (fixture, workspace) = direct_removal_fixture("claim");
        let mut h = harness();
        h.workspace = workspace.clone();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let (bridge_tx, bridge_rx) = bridge_channel();
                let handle = h.spawn_loop(bridge_rx);

                let (remove_reply_tx, remove_reply_rx) = oneshot::channel();
                bridge_tx
                    .send(BridgeMessage {
                        command: RemoteCommand::Action(ActionRequest::RemoveWorktreeProject {
                            project_id: "wt1".to_string(),
                            force: true,
                        }),
                        reply: Some(remove_reply_tx),
                    })
                    .await
                    .expect("send worktree removal");

                let close = request(
                    &bridge_tx,
                    RemoteCommand::Action(ActionRequest::CloseWorktree {
                        project_id: "wt1".to_string(),
                        merge: false,
                        stash: false,
                        fetch: false,
                        push: false,
                        delete_branch: false,
                    }),
                    "CloseWorktree racing the removal",
                )
                .await;
                assert!(
                    matches!(&close, CommandResult::Err(error) if error.contains("already closing")),
                    "a racing close must see the removal's claim"
                );

                // Let the removal finish either way — its own result is not what
                // this test is about.
                let _ = tokio::time::timeout(Duration::from_secs(20), remove_reply_rx).await;
                drop(bridge_tx);
                handle.await.expect("command loop joins");
            })
            .await;

        std::fs::remove_dir_all(&fixture).ok();
    }

    /// `materialize_uninitialized_terminals` assigns a real `terminal_id` to a
    /// restored `terminal_id: None` slot, creates the backing PTY (so it lands
    /// in the registry), bumps `data_version` (so the autosave observer persists
    /// the assigned id) and the `workspace_tick` (so the state-version observer
    /// fires). This is the boot fix for blank restored terminals in
    /// daemon-client mode.
    #[test]
    fn materialize_assigns_ids_and_spawns_ptys_for_restored_projects() {
        use okena_terminal::backend::LocalBackend;
        use okena_terminal::pty_manager::PtyManager;
        use okena_terminal::session_backend::SessionBackend;
        use okena_workspace::state::LayoutNode;

        // A real, existing cwd for the spawned shell.
        let tmp = std::env::temp_dir();
        let tmp_path = tmp.to_str().expect("temp dir is utf-8");

        let (pty_manager, _pty_events) = PtyManager::new(SessionBackend::None);
        let pty_manager = Arc::new(pty_manager);
        let backend: Arc<dyn TerminalBackend> = Arc::new(LocalBackend::new(pty_manager.clone()));
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));

        let workspace = Arc::new(Mutex::new(Workspace::new(
            workspace_with_uninitialized_terminal(tmp_path),
        )));
        let settings = Arc::new(Mutex::new(default_settings()));
        let (workspace_tick, _wtrx) = watch::channel(0u64);

        // Preconditions: slot is uninitialized, registry empty, tick at 0.
        let version_before = workspace.lock().data_version();
        let tick_before = *workspace_tick.borrow();
        assert!(terminals.lock().is_empty(), "registry starts empty");

        materialize_uninitialized_terminals(
            &*backend,
            &workspace,
            &workspace_tick,
            &None,
            &None,
            &terminals,
            &settings,
        );

        // The slot now has an id, the PTY is in the registry, and both the
        // persistent data_version and the notify tick advanced.
        let ws = workspace.lock();
        let project = ws.project("p1").expect("project p1 exists");
        let assigned = match project.layout.as_ref().expect("layout present") {
            LayoutNode::Terminal { terminal_id, .. } => terminal_id.clone(),
            other => panic!("expected a Terminal layout node, got {other:?}"),
        };
        let assigned = assigned.expect("terminal slot got a real id");
        assert!(
            terminals.lock().contains_key(&assigned),
            "spawned PTY is registered under the assigned id"
        );
        assert!(
            ws.data_version() > version_before,
            "data_version advanced so autosave persists the assigned id"
        );
        assert!(
            *workspace_tick.borrow() > tick_before,
            "workspace_tick advanced so the state-version observer fires"
        );
    }

    /// A finished hook keeps its entry after its PTY is gone. Tearing down its
    /// project must not wait for that terminal to release anything (#214).
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn project_teardown_releases_finished_hook_without_pty() {
        use okena_state::{HookTerminalEntry, HookTerminalStatus};
        use okena_terminal::backend::LocalBackend;
        use okena_terminal::pty_manager::PtyManager;

        let tmp = std::env::temp_dir();
        let tmp_path = tmp.to_str().expect("temp dir is utf-8");
        let mut data = workspace_with_uninitialized_terminal(tmp_path);
        data.projects[0].hook_terminals.insert(
            "finished-hook".to_string(),
            HookTerminalEntry {
                label: "on_worktree_create".to_string(),
                status: HookTerminalStatus::Succeeded,
                hook_type: "on_worktree_create".to_string(),
                command: "true".to_string(),
                cwd: tmp_path.to_string(),
                finished_at: Some(1),
            },
        );
        let mut workspace = Workspace::new(data);
        let (workspace_tick, _wtrx) = watch::channel(0u64);
        let mut cx = DaemonWorkspaceCx::new(&workspace_tick, &None, &None);
        let snapshot = workspace
            .begin_project_runtime_quiesce(
                "p1",
                &ShellType::Default,
                SessionBackend::None,
                false,
                &mut cx,
            )
            .expect("quiesce project");
        let (pty_manager, _pty_events) = PtyManager::new(SessionBackend::None);
        let backend: Arc<dyn TerminalBackend> = Arc::new(LocalBackend::new(Arc::new(pty_manager)));

        let result = flush_project_runtime_teardown(
            &[snapshot],
            &backend,
            &tokio::runtime::Handle::current(),
        )
        .await;

        assert_eq!(result, Ok(()));
    }

    /// On an empty workspace `materialize_uninitialized_terminals` is a no-op:
    /// no terminals spawned and the data_version is untouched.
    #[test]
    fn materialize_is_noop_for_empty_workspace() {
        let workspace = Arc::new(Mutex::new(Workspace::new(empty_workspace_data())));
        let backend: Arc<dyn TerminalBackend> = Arc::new(StubBackend);
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));
        let settings = Arc::new(Mutex::new(default_settings()));
        let (workspace_tick, _wtrx) = watch::channel(0u64);

        let version_before = workspace.lock().data_version();
        materialize_uninitialized_terminals(
            &*backend,
            &workspace,
            &workspace_tick,
            &None,
            &None,
            &terminals,
            &settings,
        );

        assert!(terminals.lock().is_empty(), "no terminals spawned");
        assert_eq!(
            workspace.lock().data_version(),
            version_before,
            "data_version untouched on empty workspace"
        );
    }

    // ── PROOF: does a lifecycle hook actually execute in the daemon path? ─────
    //
    // These two tests are a matched pair driving the SAME real HookRunner +
    // HookMonitor + real LocalBackend/PtyManager the daemon builds at boot
    // (daemon.rs:199/211). The only variable is the entrypoint.
    //
    //  * `restore_boot_path_fires_on_project_open` drives the actual daemon-boot
    //    entrypoint (`materialize_uninitialized_terminals`, called from
    //    `daemon.run()`) against a RESTORED project that has `project.on_open`
    //    configured. Result: the monitor records exactly one execution -> the
    //    on_project_open hook fires on restore, via `fire_project_open_hooks`
    //    (okena-workspace actions/project.rs) — the daemon restores projects
    //    through `Workspace::new`, never `add_project`, so the boot path needs
    //    its own fire.
    //
    //  * `add_project_fires_on_project_open` drives `ws.add_project` (the OTHER
    //    fire_on_project_open call site) with the SAME services. Result: the
    //    monitor records exactly one `on_project_open` execution -> the firing
    //    machinery works from both entrypoints.

    /// Build a restored project that BOTH has an uninitialized terminal slot
    /// AND a configured `project.on_open` hook, at a real cwd.
    fn workspace_restored_with_on_open(path: &str, on_open: &str) -> WorkspaceData {
        use okena_state::{HooksConfig, LayoutNode, ProjectData, ProjectHooks};
        let project = ProjectData {
            worktree_ports: Vec::new(),
            worktree_setup: Default::default(),
            space_id: okena_core::spaces::default_space_id(),
            id: "p1".to_string(),
            name: "Project p1".to_string(),
            path: path.to_string(),
            layout: Some(LayoutNode::Terminal {
                terminal_id: None,
                start_page: None,
                pending_agent_resume: None,
                minimized: false,
                detached: false,
                shell_type: ShellType::Default,
                zoom_level: 1.0,
                agent: false,
            }),
            terminal_names: Default::default(),
            status: None,
            hidden_terminals: Default::default(),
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
            hooks: HooksConfig {
                project: ProjectHooks {
                    on_open: Some(on_open.to_string()),
                    on_close: None,
                },
                ..Default::default()
            },
            connection_id: None,
            service_terminals: Default::default(),
            agent_sessions: Default::default(),
            default_shell: None,
            hook_terminals: Default::default(),
            pinned: false,
            last_activity_at: None,
            is_creating: false,
            is_closing: false,
            creating_progress: None,
            verification_runs: Vec::new(),
        };
        WorkspaceData {
            version: 1,
            agent_session_history: Default::default(),
            dismissed_worktree_paths: Vec::new(),
            projects: vec![project],
            project_order: vec!["p1".to_string()],
            folders: Vec::new(),
            service_panel_heights: Default::default(),
            hook_panel_heights: Default::default(),
            main_window: Default::default(),
            extra_windows: Vec::new(),
        }
    }

    /// FIXED behavior: the daemon boot path materializes the restored project's
    /// terminals AND fires its configured `on_project_open` hook. Uses a real
    /// backend + real HookRunner/HookMonitor so the pass reflects genuine
    /// execution, not a stub. (This is the same project the pre-fix proof used
    /// to demonstrate the break — the assertion is flipped.)
    #[test]
    fn restore_boot_path_fires_on_project_open() {
        use okena_hooks::{HookMonitor, HookRunner};
        use okena_terminal::backend::LocalBackend;
        use okena_terminal::pty_manager::PtyManager;
        use okena_terminal::session_backend::SessionBackend;
        use okena_workspace::state::LayoutNode;

        let tmp = std::env::temp_dir();
        let tmp_path = tmp.to_str().expect("temp dir is utf-8");

        let (pty_manager, _pty_events) = PtyManager::new(SessionBackend::None);
        let pty_manager = Arc::new(pty_manager);
        let backend: Arc<dyn TerminalBackend> = Arc::new(LocalBackend::new(pty_manager.clone()));
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));

        // The real services the daemon threads through (daemon.rs:211).
        let hook_runner = Some(HookRunner::new(backend.clone(), terminals.clone()));
        let hook_monitor = Some(HookMonitor::new());

        // Restored project carries a PER-PROJECT on_open (global settings empty),
        // proving the fire resolves per-project hooks reloaded from workspace.json.
        let workspace = Arc::new(Mutex::new(Workspace::new(workspace_restored_with_on_open(
            tmp_path,
            "echo HOOK_MARKER",
        ))));
        let settings = Arc::new(Mutex::new(default_settings()));
        let (workspace_tick, _wtrx) = watch::channel(0u64);

        materialize_uninitialized_terminals(
            &*backend,
            &workspace,
            &workspace_tick,
            &hook_runner,
            &hook_monitor,
            &terminals,
            &settings,
        );

        // The restored terminal slot was materialized (boot path ran)...
        let assigned = {
            let ws = workspace.lock();
            match ws
                .project("p1")
                .expect("p1")
                .layout
                .as_ref()
                .expect("layout")
            {
                LayoutNode::Terminal { terminal_id, .. } => terminal_id.clone(),
                other => panic!("expected Terminal node, got {other:?}"),
            }
        };
        let assigned = assigned.expect("restored terminal slot got a real id");
        assert!(
            terminals.lock().contains_key(&assigned),
            "boot path spawned the layout terminal PTY"
        );

        // ...and the restored project's per-project on_project_open hook fired.
        let history = hook_monitor.as_ref().unwrap().history();
        assert_eq!(
            history.len(),
            1,
            "restore must fire on_project_open exactly once, got: {:?}",
            history.iter().map(|h| h.hook_type).collect::<Vec<_>>()
        );
        assert_eq!(history[0].hook_type, "on_project_open");

        // The fire registered a live hook terminal in the project's map.
        assert_eq!(
            workspace
                .lock()
                .project("p1")
                .expect("p1")
                .hook_terminals
                .len(),
            1,
            "one live hook terminal registered after boot fire"
        );
    }

    /// Restored projects that carry NO `on_open` hook (and no global hook) must
    /// NOT fire anything at boot — no spurious hook executions.
    #[test]
    fn restore_boot_path_no_hook_does_not_fire() {
        use okena_hooks::{HookMonitor, HookRunner};
        use okena_terminal::backend::LocalBackend;
        use okena_terminal::pty_manager::PtyManager;
        use okena_terminal::session_backend::SessionBackend;

        let tmp = std::env::temp_dir();
        let tmp_path = tmp.to_str().expect("temp dir is utf-8");

        let (pty_manager, _pty_events) = PtyManager::new(SessionBackend::None);
        let pty_manager = Arc::new(pty_manager);
        let backend: Arc<dyn TerminalBackend> = Arc::new(LocalBackend::new(pty_manager.clone()));
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));
        let hook_runner = Some(HookRunner::new(backend.clone(), terminals.clone()));
        let hook_monitor = Some(HookMonitor::new());

        // Restored project with an uninitialized terminal slot but EMPTY hooks.
        let workspace = Arc::new(Mutex::new(Workspace::new(
            workspace_with_uninitialized_terminal(tmp_path),
        )));
        let settings = Arc::new(Mutex::new(default_settings())); // global hooks empty
        let (workspace_tick, _wtrx) = watch::channel(0u64);

        materialize_uninitialized_terminals(
            &*backend,
            &workspace,
            &workspace_tick,
            &hook_runner,
            &hook_monitor,
            &terminals,
            &settings,
        );

        assert!(
            hook_monitor.as_ref().unwrap().history().is_empty(),
            "no hook configured → nothing fires on restore"
        );
        assert!(
            workspace
                .lock()
                .project("p1")
                .expect("p1")
                .hook_terminals
                .is_empty(),
            "no hook terminals registered when no hook is configured"
        );
    }

    /// Stale `hook_terminals` restored from disk (dead PTYs from a prior session)
    /// are dropped on boot before the fresh fire registers a live entry — so the
    /// map does not accumulate phantoms across restarts.
    #[test]
    fn restore_boot_path_clears_stale_hook_terminals() {
        use okena_hooks::{HookMonitor, HookRunner};
        use okena_terminal::backend::LocalBackend;
        use okena_terminal::pty_manager::PtyManager;
        use okena_terminal::session_backend::SessionBackend;
        use okena_workspace::state::{HookTerminalEntry, HookTerminalStatus};

        let tmp = std::env::temp_dir();
        let tmp_path = tmp.to_str().expect("temp dir is utf-8");

        let (pty_manager, _pty_events) = PtyManager::new(SessionBackend::None);
        let pty_manager = Arc::new(pty_manager);
        let backend: Arc<dyn TerminalBackend> = Arc::new(LocalBackend::new(pty_manager.clone()));
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));
        let hook_runner = Some(HookRunner::new(backend.clone(), terminals.clone()));
        let hook_monitor = Some(HookMonitor::new());

        // Restored project has BOTH a persisted (dead) hook terminal AND an
        // on_open hook to re-fire.
        let mut data = workspace_restored_with_on_open(tmp_path, "echo HOOK_MARKER");
        data.projects[0].hook_terminals.insert(
            "stale-dead-id".to_string(),
            HookTerminalEntry {
                label: "on_project_open".to_string(),
                status: HookTerminalStatus::Succeeded,
                hook_type: "on_project_open".to_string(),
                command: "echo old".to_string(),
                cwd: tmp_path.to_string(),
                finished_at: None,
            },
        );
        let workspace = Arc::new(Mutex::new(Workspace::new(data)));
        let settings = Arc::new(Mutex::new(default_settings()));
        let (workspace_tick, _wtrx) = watch::channel(0u64);

        materialize_uninitialized_terminals(
            &*backend,
            &workspace,
            &workspace_tick,
            &hook_runner,
            &hook_monitor,
            &terminals,
            &settings,
        );

        let ws = workspace.lock();
        let hooks = &ws.project("p1").expect("p1").hook_terminals;
        assert!(
            !hooks.contains_key("stale-dead-id"),
            "stale persisted hook terminal must be dropped on boot"
        );
        assert_eq!(
            hooks.len(),
            1,
            "exactly one live hook terminal after re-fire"
        );
    }

    #[test]
    fn restore_boot_path_kills_persistent_stale_hook_session() {
        struct RecordingKillBackend {
            killed: Arc<Mutex<Vec<String>>>,
        }

        impl TerminalBackend for RecordingKillBackend {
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

        use okena_workspace::state::{HookTerminalEntry, HookTerminalStatus};

        let mut data = workspace_restored_with_on_open("/tmp", "");
        data.projects[0].layout = None;
        data.projects[0].hooks = Default::default();
        data.projects[0].hook_terminals.insert(
            "persistent-stale-hook".to_string(),
            HookTerminalEntry {
                label: "on_project_open".to_string(),
                status: HookTerminalStatus::Succeeded,
                hook_type: "on_project_open".to_string(),
                command: "echo old".to_string(),
                cwd: "/tmp".to_string(),
                finished_at: None,
            },
        );
        let workspace = Arc::new(Mutex::new(Workspace::new(data)));
        let killed = Arc::new(Mutex::new(Vec::new()));
        let backend: Arc<dyn TerminalBackend> = Arc::new(RecordingKillBackend {
            killed: killed.clone(),
        });
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));
        let settings = Arc::new(Mutex::new(default_settings()));
        let (workspace_tick, _wtrx) = watch::channel(0u64);

        materialize_uninitialized_terminals(
            &*backend,
            &workspace,
            &workspace_tick,
            &None,
            &None,
            &terminals,
            &settings,
        );

        assert_eq!(killed.lock().as_slice(), &["persistent-stale-hook"]);
        assert!(
            workspace
                .lock()
                .project("p1")
                .unwrap()
                .hook_terminals
                .is_empty()
        );
    }

    /// CONTRAST (machinery works): calling `add_project` with the SAME real
    /// services DOES fire `on_project_open` and records exactly one execution.
    /// Proves the failure above is the missing restore trigger, not a broken
    /// runner or gpui-gated code path.
    #[test]
    fn add_project_fires_on_project_open() {
        use okena_hooks::{HookMonitor, HookRunner};
        use okena_terminal::backend::LocalBackend;
        use okena_terminal::pty_manager::PtyManager;
        use okena_terminal::session_backend::SessionBackend;

        let tmp = std::env::temp_dir();
        let tmp_path = tmp.to_str().expect("temp dir is utf-8").to_string();

        let (pty_manager, _pty_events) = PtyManager::new(SessionBackend::None);
        let pty_manager = Arc::new(pty_manager);
        let backend: Arc<dyn TerminalBackend> = Arc::new(LocalBackend::new(pty_manager.clone()));
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));

        let hook_runner = Some(HookRunner::new(backend.clone(), terminals.clone()));
        let hook_monitor = Some(HookMonitor::new());

        // Global settings carry the on_open hook (add_project builds the new
        // ProjectData with empty per-project hooks and resolves against global).
        let mut app_settings = default_settings();
        app_settings.hooks.project.on_open = Some("echo HOOK_MARKER".to_string());

        let mut workspace = Workspace::new(empty_workspace_data());
        let (workspace_tick, _wtrx) = watch::channel(0u64);
        let mut cx = DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);

        workspace
            .add_project(
                "Test".to_string(),
                tmp_path,
                true,
                &app_settings.hooks,
                WindowId::Main,
                &mut cx,
            )
            .expect("add project");

        let history = hook_monitor.as_ref().unwrap().history();
        assert_eq!(
            history.len(),
            1,
            "add_project must fire exactly one hook, got: {:?}",
            history.iter().map(|h| h.hook_type).collect::<Vec<_>>()
        );
        assert_eq!(history[0].hook_type, "on_project_open");
    }

    struct KillBarrierBackend {
        killed: Arc<Mutex<Vec<String>>>,
        started: std::sync::mpsc::Sender<String>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl TerminalBackend for KillBarrierBackend {
        fn transport(&self) -> Arc<dyn TerminalTransport> {
            Arc::new(StubTransport)
        }
        fn create_terminal(
            &self,
            _cwd: &str,
            _shell: Option<&ShellType>,
        ) -> anyhow::Result<String> {
            anyhow::bail!("kill barrier backend: create_terminal not supported")
        }
        fn reconnect_terminal(
            &self,
            _terminal_id: &str,
            _cwd: &str,
            _shell: Option<&ShellType>,
        ) -> anyhow::Result<String> {
            anyhow::bail!("kill barrier backend: reconnect_terminal not supported")
        }
        fn kill(&self, terminal_id: &str) {
            self.killed.lock().push(terminal_id.to_string());
            self.started
                .send(terminal_id.to_string())
                .expect("kill waiter remains alive");
            self.release
                .lock()
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("test releases kill barrier");
        }
        fn capture_buffer(&self, _terminal_id: &str) -> Option<std::path::PathBuf> {
            None
        }
        fn supports_buffer_capture(&self) -> bool {
            false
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

    struct RestoringBackend;

    impl TerminalBackend for RestoringBackend {
        fn transport(&self) -> Arc<dyn TerminalTransport> {
            Arc::new(StubTransport)
        }
        fn create_terminal(
            &self,
            _cwd: &str,
            _shell: Option<&ShellType>,
        ) -> anyhow::Result<String> {
            Ok("restored-terminal".to_string())
        }
        fn reconnect_terminal(
            &self,
            _terminal_id: &str,
            _cwd: &str,
            _shell: Option<&ShellType>,
        ) -> anyhow::Result<String> {
            anyhow::bail!("restoring backend: reconnect not supported")
        }
        fn kill(&self, _terminal_id: &str) {}
        fn capture_buffer(&self, _terminal_id: &str) -> Option<std::path::PathBuf> {
            None
        }
        fn supports_buffer_capture(&self) -> bool {
            false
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

    struct RemovalBarrierBackend {
        killed: std::sync::atomic::AtomicBool,
        flush_started: std::sync::atomic::AtomicBool,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
        timeout_result: Option<Result<(), okena_terminal::backend::TeardownIncomplete>>,
    }

    struct RenameRecordingBackend {
        events: Arc<Mutex<Vec<String>>>,
        next_id: std::sync::atomic::AtomicUsize,
        fail_after: Option<usize>,
    }

    struct ReconnectBarrierBackend {
        blocked: AtomicBool,
        started: Mutex<Option<oneshot::Sender<()>>>,
        release: Mutex<std::sync::mpsc::Receiver<()>>,
    }

    impl TerminalBackend for ReconnectBarrierBackend {
        fn transport(&self) -> Arc<dyn TerminalTransport> {
            Arc::new(StubTransport)
        }

        fn create_terminal(
            &self,
            _cwd: &str,
            _shell: Option<&ShellType>,
        ) -> anyhow::Result<String> {
            anyhow::bail!("recovery must use reserved reconnect")
        }

        fn reconnect_terminal(
            &self,
            terminal_id: &str,
            _cwd: &str,
            _shell: Option<&ShellType>,
        ) -> anyhow::Result<String> {
            if !self.blocked.swap(true, Ordering::SeqCst) {
                if let Some(started) = self.started.lock().take() {
                    let _ = started.send(());
                }
                self.release
                    .lock()
                    .recv()
                    .map_err(|error| anyhow::anyhow!(error.to_string()))?;
            }
            Ok(terminal_id.to_string())
        }

        fn kill(&self, _terminal_id: &str) {}

        fn capture_buffer(&self, _terminal_id: &str) -> Option<std::path::PathBuf> {
            None
        }

        fn supports_buffer_capture(&self) -> bool {
            false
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

    impl TerminalBackend for RenameRecordingBackend {
        fn transport(&self) -> Arc<dyn TerminalTransport> {
            Arc::new(StubTransport)
        }

        fn create_terminal(&self, cwd: &str, _shell: Option<&ShellType>) -> anyhow::Result<String> {
            self.events.lock().push(format!("create:{cwd}"));
            let id = self
                .next_id
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.fail_after.is_some_and(|fail_after| id >= fail_after) {
                anyhow::bail!("injected terminal creation failure");
            }
            Ok(format!("replacement-{id}"))
        }

        fn reconnect_terminal(
            &self,
            terminal_id: &str,
            cwd: &str,
            _shell: Option<&ShellType>,
        ) -> anyhow::Result<String> {
            self.events.lock().push(format!("create:{cwd}"));
            let id = self
                .next_id
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
            if self.fail_after.is_some_and(|fail_after| id >= fail_after) {
                anyhow::bail!("injected terminal creation failure");
            }
            Ok(terminal_id.to_string())
        }

        fn kill(&self, terminal_id: &str) {
            self.events.lock().push(format!("kill:{terminal_id}"));
        }

        fn flush_teardown(&self) {
            self.events.lock().push("flush".to_string());
        }

        fn capture_buffer(&self, _terminal_id: &str) -> Option<std::path::PathBuf> {
            None
        }

        fn supports_buffer_capture(&self) -> bool {
            false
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

    impl TerminalBackend for RemovalBarrierBackend {
        fn transport(&self) -> Arc<dyn TerminalTransport> {
            Arc::new(StubTransport)
        }

        fn create_terminal(
            &self,
            _cwd: &str,
            _shell: Option<&ShellType>,
        ) -> anyhow::Result<String> {
            anyhow::bail!("removal barrier backend does not create terminals")
        }

        fn reconnect_terminal(
            &self,
            _terminal_id: &str,
            _cwd: &str,
            _shell: Option<&ShellType>,
        ) -> anyhow::Result<String> {
            anyhow::bail!("removal barrier backend does not reconnect terminals")
        }

        fn kill(&self, _terminal_id: &str) {
            self.killed.store(true, std::sync::atomic::Ordering::SeqCst);
        }

        fn flush_teardown(&self) {
            assert!(
                self.killed.load(std::sync::atomic::Ordering::SeqCst),
                "project PTYs must be killed before the teardown barrier"
            );
            self.flush_started
                .store(true, std::sync::atomic::Ordering::SeqCst);
            self.release
                .lock()
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("test releases teardown barrier");
        }

        fn flush_teardown_with_timeout(
            &self,
            _timeout: Duration,
            _terminal_ids: &[String],
        ) -> Result<(), okena_terminal::backend::TeardownIncomplete> {
            if let Some(result) = self.timeout_result.clone() {
                assert!(
                    self.killed.load(std::sync::atomic::Ordering::SeqCst),
                    "project PTYs must be killed before bounded teardown verification"
                );
                self.flush_started
                    .store(true, std::sync::atomic::Ordering::SeqCst);
                result
            } else {
                self.flush_teardown();
                Ok(())
            }
        }

        fn capture_buffer(&self, _terminal_id: &str) -> Option<std::path::PathBuf> {
            None
        }

        fn supports_buffer_capture(&self) -> bool {
            false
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

    /// A single-terminal project whose terminal already has a real id.
    fn workspace_with_initialized_terminal(terminal_id: &str) -> WorkspaceData {
        use okena_state::{LayoutNode, ProjectData};
        let project = ProjectData {
            worktree_ports: Vec::new(),
            worktree_setup: Default::default(),
            space_id: okena_core::spaces::default_space_id(),
            id: "p1".to_string(),
            name: "Project p1".to_string(),
            path: "/tmp".to_string(),
            layout: Some(LayoutNode::Terminal {
                terminal_id: Some(terminal_id.to_string()),
                start_page: None,
                pending_agent_resume: None,
                minimized: false,
                detached: false,
                shell_type: ShellType::Default,
                zoom_level: 1.0,
                agent: false,
            }),
            terminal_names: Default::default(),
            status: None,
            hidden_terminals: Default::default(),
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
            service_terminals: Default::default(),
            agent_sessions: Default::default(),
            default_shell: None,
            hook_terminals: Default::default(),
            pinned: false,
            last_activity_at: None,
            is_creating: false,
            is_closing: false,
            creating_progress: None,
            verification_runs: Vec::new(),
        };
        WorkspaceData {
            version: 1,
            agent_session_history: Default::default(),
            dismissed_worktree_paths: Vec::new(),
            projects: vec![project],
            project_order: vec!["p1".to_string()],
            folders: Vec::new(),
            service_panel_heights: Default::default(),
            hook_panel_heights: Default::default(),
            main_window: Default::default(),
            extra_windows: Vec::new(),
        }
    }

    /// Deleting a project through the generic daemon action path must tear down
    /// its terminals' PTYs. `run_main_workspace_action` drains the kill queue
    /// `delete_project` fills — the GUI does this via a `Workspace` observer, but
    /// the daemon has none, so without the drain the PTY/session would leak.
    #[test]
    fn delete_project_drains_and_kills_queued_terminals() {
        let killed = Arc::new(Mutex::new(Vec::new()));
        let backend: Arc<dyn TerminalBackend> = Arc::new(RecordingBackend {
            killed: killed.clone(),
        });
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));
        let workspace = Arc::new(Mutex::new(Workspace::new(
            workspace_with_initialized_terminal("t1"),
        )));
        let mut focus_manager = FocusManager::new();
        let settings = default_settings();
        let (workspace_tick, _wtrx) = watch::channel(0u64);

        let result = run_main_workspace_action(
            ActionRequest::DeleteProject {
                project_id: "p1".to_string(),
            },
            &workspace,
            &mut focus_manager,
            &backend,
            &terminals,
            &settings,
            &workspace_tick,
            &None,
            &None,
        );

        assert!(
            matches!(result, CommandResult::Ok(_)),
            "delete should succeed: {result:?}"
        );
        assert!(
            workspace.lock().project("p1").is_none(),
            "project removed from state"
        );
        assert_eq!(
            &*killed.lock(),
            &vec!["t1".to_string()],
            "the deleted project's terminal PTY was killed, not leaked"
        );
    }

    #[tokio::test]
    async fn delete_project_dismisses_the_checkout_and_kills_its_terminals() {
        let killed = Arc::new(Mutex::new(Vec::new()));
        let backend: Arc<dyn TerminalBackend> = Arc::new(RecordingBackend {
            killed: killed.clone(),
        });
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));
        let mut data = workspace_with_initialized_terminal("t1");
        data.projects[0].worktree_info = Some(okena_state::WorktreeMetadata {
            parent_project_id: "parent".to_string(),
            color_override: None,
            custom_name: false,
            main_repo_path: String::new(),
            worktree_path: "/tmp/okena-checkout".to_string(),
            branch_name: "topic".to_string(),
        });
        let workspace = Arc::new(Mutex::new(Workspace::new(data)));
        let (workspace_tick, _wtrx) = watch::channel(0u64);

        let result = delete_project_resolved_off_lock(
            "p1".to_string(),
            &workspace,
            &mut FocusManager::new(),
            &backend,
            &terminals,
            &default_settings(),
            &workspace_tick,
            &None,
            &None,
            &tokio::runtime::Handle::current(),
        )
        .await;

        assert!(matches!(result, CommandResult::Ok(_)), "{result:?}");
        let workspace = workspace.lock();
        assert!(workspace.project("p1").is_none());
        assert!(workspace.is_worktree_dismissed(std::path::Path::new("/tmp/okena-checkout")));
        assert_eq!(&*killed.lock(), &vec!["t1".to_string()]);
    }

    #[test]
    fn generic_terminal_teardown_releases_workspace_before_kill() {
        let cases = [
            (
                ActionRequest::DeleteProject {
                    project_id: "p1".to_string(),
                },
                true,
            ),
            (
                ActionRequest::CloseTerminal {
                    project_id: "p1".to_string(),
                    terminal_id: "t1".to_string(),
                },
                false,
            ),
        ];

        for (action, project_deleted) in cases {
            let workspace = Arc::new(Mutex::new(Workspace::new(
                workspace_with_initialized_terminal("t1"),
            )));
            let killed = Arc::new(Mutex::new(Vec::new()));
            let (started_tx, started_rx) = std::sync::mpsc::channel();
            let (release_tx, release_rx) = std::sync::mpsc::channel();
            let backend: Arc<dyn TerminalBackend> = Arc::new(KillBarrierBackend {
                killed: killed.clone(),
                started: started_tx,
                release: Mutex::new(release_rx),
            });
            let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));
            let settings = default_settings();
            let (workspace_tick, _workspace_rx) = watch::channel(0u64);

            let action_workspace = workspace.clone();
            let action_backend = backend.clone();
            let action_terminals = terminals.clone();
            let action_thread = std::thread::spawn(move || {
                let mut focus_manager = FocusManager::new();
                run_main_workspace_action(
                    action,
                    &action_workspace,
                    &mut focus_manager,
                    &action_backend,
                    &action_terminals,
                    &settings,
                    &workspace_tick,
                    &None,
                    &None,
                )
            });

            assert_eq!(
                started_rx
                    .recv_timeout(std::time::Duration::from_secs(2))
                    .expect("backend kill started"),
                "t1"
            );
            let ws = workspace
                .try_lock()
                .expect("workspace remains available while backend kill waits");
            assert_eq!(ws.project("p1").is_none(), project_deleted);
            if !project_deleted {
                assert!(
                    ws.project("p1")
                        .is_some_and(|project| project.layout.is_none()),
                    "terminal close state is visible before PTY teardown completes"
                );
            }
            drop(ws);
            release_tx.send(()).expect("release backend kill");

            let result = action_thread.join().expect("action thread completes");
            assert!(matches!(result, CommandResult::Ok(_)), "{result:?}");
            assert_eq!(&*killed.lock(), &["t1".to_string()]);
        }
    }

    #[test]
    fn close_now_releases_workspace_before_kill() {
        let workspace = Arc::new(Mutex::new(Workspace::new(
            workspace_with_initialized_terminal("t1"),
        )));
        let deadlines: SoftCloseDeadlines = Arc::new(Mutex::new(HashMap::new()));
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));
        let killed = Arc::new(Mutex::new(Vec::new()));
        let (started_tx, started_rx) = std::sync::mpsc::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let backend: Arc<dyn TerminalBackend> = Arc::new(KillBarrierBackend {
            killed: killed.clone(),
            started: started_tx,
            release: Mutex::new(release_rx),
        });
        let (workspace_tick, _workspace_rx) = watch::channel(0u64);

        {
            let mut focus_manager = FocusManager::new();
            let mut cx = DaemonWorkspaceCx::new(&workspace_tick, &None, &None);
            workspace.lock().begin_soft_close(
                &mut focus_manager,
                "p1",
                &[],
                "t1",
                "soft-close:t1",
                &mut cx,
            );
            deadlines.lock().insert(
                "t1".to_string(),
                std::time::Instant::now() + std::time::Duration::from_secs(60),
            );
        }

        let action_workspace = workspace.clone();
        let action_backend = backend.clone();
        let action_terminals = terminals.clone();
        let action_deadlines = deadlines.clone();
        let action_thread = std::thread::spawn(move || {
            finalize_soft_close_now(
                &action_workspace,
                &action_backend,
                &action_terminals,
                &workspace_tick,
                &None,
                &None,
                &action_deadlines,
                "t1",
            )
        });

        assert_eq!(
            started_rx
                .recv_timeout(std::time::Duration::from_secs(2))
                .expect("backend kill started"),
            "t1"
        );
        assert!(
            !workspace
                .try_lock()
                .expect("workspace remains available while backend kill waits")
                .has_pending_close("t1")
        );
        assert!(deadlines.lock().is_empty());
        release_tx.send(()).expect("release backend kill");

        let result = action_thread.join().expect("action thread completes");
        assert!(matches!(result, CommandResult::Ok(_)), "{result:?}");
        assert_eq!(&*killed.lock(), &["t1".to_string()]);
    }

    /// A parent project plus a worktree child whose row is present but whose
    /// checkout is still being created (marked via `mark_creating_project` by
    /// the caller). Mirrors the optimistic-create window where the row exists
    /// but `git worktree add` hasn't finished.
    fn workspace_with_worktree_child() -> WorkspaceData {
        use okena_state::{LayoutNode, ProjectData, WorktreeMetadata};
        let mk = |id: &str, worktree_info: Option<WorktreeMetadata>, worktree_ids: Vec<String>| {
            ProjectData {
                worktree_ports: Vec::new(),
                worktree_setup: Default::default(),
                space_id: okena_core::spaces::default_space_id(),
                id: id.to_string(),
                name: format!("Project {id}"),
                path: "/tmp".to_string(),
                layout: Some(LayoutNode::Terminal {
                    terminal_id: None,
                    start_page: None,
                    pending_agent_resume: None,
                    minimized: false,
                    detached: false,
                    shell_type: ShellType::Default,
                    zoom_level: 1.0,
                    agent: false,
                }),
                terminal_names: Default::default(),
                status: None,
                hidden_terminals: Default::default(),
                worktree_info,
                worktree_ids,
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
                service_terminals: Default::default(),
                agent_sessions: Default::default(),
                default_shell: None,
                hook_terminals: Default::default(),
                pinned: false,
                last_activity_at: None,
                is_creating: false,
                is_closing: false,
                creating_progress: None,
                verification_runs: Vec::new(),
            }
        };
        let parent = mk("p1", None, vec!["wt1".to_string()]);
        let child = mk(
            "wt1",
            Some(WorktreeMetadata {
                parent_project_id: "p1".to_string(),
                color_override: None,
                custom_name: false,
                main_repo_path: "/tmp".to_string(),
                worktree_path: "/tmp/worktrees/wt1".to_string(),
                branch_name: String::new(),
            }),
            Vec::new(),
        );
        WorkspaceData {
            version: 1,
            agent_session_history: Default::default(),
            dismissed_worktree_paths: Vec::new(),
            projects: vec![parent, child],
            project_order: vec!["p1".to_string()],
            folders: Vec::new(),
            service_panel_heights: Default::default(),
            hook_panel_heights: Default::default(),
            main_window: Default::default(),
            extra_windows: Vec::new(),
        }
    }

    fn direct_removal_fixture(label: &str) -> (std::path::PathBuf, Arc<Mutex<Workspace>>) {
        use std::process::Command;

        let fixture = std::env::temp_dir().join(format!(
            "okena-direct-remove-{label}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let repo = fixture.join("main");
        let worktree = fixture.join("worktree");
        let git = |cwd: &std::path::Path, args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .expect("run git");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        std::fs::create_dir_all(&repo).expect("create repository");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "test@okena.local"]);
        git(&repo, &["config", "user.name", "Okena Test"]);
        // A global `commit.gpgsign = true` would sign the fixture commit, and
        // parallel tests signing at once make gpg-agent fail ("Cannot allocate
        // memory"). Repo-local, so it also covers the linked worktree.
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("base.txt"), "base\n").expect("write base");
        git(&repo, &["add", "base.txt"]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                worktree.to_str().expect("utf-8 worktree path"),
            ],
        );

        let mut data = workspace_with_worktree_child();
        data.projects[0].path = repo.to_string_lossy().into_owned();
        data.projects[1].path = worktree.to_string_lossy().into_owned();
        data.projects[1].layout = Some(LayoutNode::Split {
            direction: okena_state::SplitDirection::Vertical,
            sizes: vec![50.0, 50.0],
            children: vec![
                LayoutNode::Terminal {
                    terminal_id: Some("active-in-checkout".to_string()),
                    start_page: None,
                    pending_agent_resume: None,
                    minimized: false,
                    detached: false,
                    shell_type: ShellType::Default,
                    zoom_level: 1.0,
                    agent: false,
                },
                LayoutNode::Terminal {
                    terminal_id: Some("second-in-checkout".to_string()),
                    start_page: None,
                    pending_agent_resume: None,
                    minimized: false,
                    detached: false,
                    shell_type: ShellType::Default,
                    zoom_level: 1.0,
                    agent: false,
                },
            ],
        });
        data.projects[1].hook_terminals.insert(
            "running-hook".to_string(),
            okena_state::HookTerminalEntry {
                label: "Running hook".to_string(),
                status: okena_state::HookTerminalStatus::Running,
                hook_type: "on_project_open".to_string(),
                command: "echo hook".to_string(),
                cwd: worktree.to_string_lossy().into_owned(),
                finished_at: None,
            },
        );
        data.projects[1]
            .terminal_names
            .insert("running-hook".to_string(), "Running hook".to_string());
        data.projects[1].hook_terminals.insert(
            "completed-hook".to_string(),
            okena_state::HookTerminalEntry {
                label: "Completed hook".to_string(),
                status: okena_state::HookTerminalStatus::Succeeded,
                hook_type: "on_project_open".to_string(),
                command: "echo completed".to_string(),
                cwd: worktree.to_string_lossy().into_owned(),
                finished_at: None,
            },
        );
        let metadata = data.projects[1]
            .worktree_info
            .as_mut()
            .expect("worktree metadata");
        metadata.main_repo_path = repo.to_string_lossy().into_owned();
        metadata.worktree_path = worktree.to_string_lossy().into_owned();
        metadata.branch_name = "feature".to_string();

        (fixture, Arc::new(Mutex::new(Workspace::new(data))))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn direct_worktree_removal_keeps_localset_and_workspace_live() {
        let (fixture, workspace) = direct_removal_fixture("reactor");
        let hook_monitor_service = okena_hooks::HookMonitor::new();
        let hook_monitor = Some(hook_monitor_service.clone());
        let global_hooks = okena_workspace::persistence::HooksConfig {
            worktree: okena_workspace::persistence::WorktreeHooks {
                after_remove: Some("true".to_string()),
                ..Default::default()
            },
            ..Default::default()
        };
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (workspace_tick, _workspace_rx) = watch::channel(0u64);
                let (teardown_release_tx, teardown_release_rx) = std::sync::mpsc::channel();
                let backend: Arc<dyn TerminalBackend> = Arc::new(RemovalBarrierBackend {
                    killed: std::sync::atomic::AtomicBool::new(false),
                    flush_started: std::sync::atomic::AtomicBool::new(false),
                    release: Mutex::new(teardown_release_rx),
                    timeout_result: None,
                });
                let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
                let service_manager = Arc::new(Mutex::new(ServiceManager::new(
                    backend.clone(),
                    terminals.clone(),
                )));
                let (service_tick, _service_rx) = watch::channel(0u64);
                let deadlines: SoftCloseDeadlines = Default::default();
                let app_settings = default_settings();
                let runtime = tokio::runtime::Handle::current();
                let (started_tx, mut started_rx) = oneshot::channel();
                let (release_tx, release_rx) = std::sync::mpsc::channel();
                let task_workspace = workspace.clone();
                let task_tick = workspace_tick.clone();
                let task_backend = backend.clone();
                let task_terminals = terminals.clone();
                let task_runtime = runtime.clone();
                let task_service_manager = service_manager.clone();
                let task_service_tick = service_tick.clone();
                let task_deadlines = deadlines.clone();
                let task_hook_monitor = hook_monitor.clone();
                let task_global_hooks = global_hooks.clone();
                let removal = tokio::task::spawn_local(async move {
                    let mut focus_manager = FocusManager::new();
                    remove_worktree_project_off_reactor_with(
                        "wt1".to_string(),
                        true,
                        task_global_hooks,
                        &task_workspace,
                        &task_tick,
                        &None,
                        &task_hook_monitor,
                        &mut focus_manager,
                        &task_backend,
                        &task_terminals,
                        &app_settings,
                        &task_service_manager,
                        &task_service_tick,
                        &task_deadlines,
                        &task_runtime,
                        |_| Ok(()),
                        move |_plan, force| {
                            assert!(force, "the caller's force flag reaches git removal");
                            let _ = started_tx.send(());
                            release_rx.recv().map_err(|error| error.to_string())?;
                            Ok(())
                        },
                    )
                    .await
                });

                assert!(
                    tokio::time::timeout(std::time::Duration::from_millis(50), &mut started_rx,)
                        .await
                        .is_err(),
                    "physical removal must wait for terminal teardown flush"
                );
                teardown_release_tx
                    .send(())
                    .expect("release terminal teardown");
                started_rx.await.expect("blocking removal started");
                let reader_workspace = workspace.clone();
                tokio::task::spawn_local(async move {
                    tokio::task::yield_now().await;
                    assert!(reader_workspace.lock().project("wt1").is_some());
                })
                .await
                .expect("sibling LocalSet task reads workspace");

                release_tx.send(()).expect("release blocking removal");
                assert!(matches!(
                    removal.await.expect("removal task joined"),
                    CommandResult::Ok(None)
                ));
                assert!(workspace.lock().project("wt1").is_none());
                let history = hook_monitor_service.history();
                assert_eq!(history.len(), 1);
                assert_eq!(history[0].hook_type, "worktree_removed");
                assert!(history[0].terminal_id.is_none());
                tokio::time::timeout(std::time::Duration::from_secs(2), async {
                    loop {
                        if matches!(
                            hook_monitor_service.history()[0].status,
                            okena_hooks::HookStatus::Succeeded { .. }
                        ) {
                            break;
                        }
                        tokio::time::sleep(std::time::Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("worktree_removed hook completes");
            })
            .await;
        std::fs::remove_dir_all(fixture).expect("remove fixture");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn direct_worktree_removal_does_not_finalize_into_replaced_workspace() {
        let (fixture, workspace) = direct_removal_fixture("stale");
        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let (workspace_tick, _workspace_rx) = watch::channel(0u64);
                let backend: Arc<dyn TerminalBackend> = Arc::new(StubBackend);
                let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
                let service_manager = Arc::new(Mutex::new(ServiceManager::new(
                    backend.clone(),
                    terminals.clone(),
                )));
                let (service_tick, _service_rx) = watch::channel(0u64);
                let deadlines: SoftCloseDeadlines = Default::default();
                let app_settings = default_settings();
                let runtime = tokio::runtime::Handle::current();
                let (started_tx, started_rx) = oneshot::channel();
                let (release_tx, release_rx) = std::sync::mpsc::channel();
                let task_workspace = workspace.clone();
                let task_tick = workspace_tick.clone();
                let task_backend = backend.clone();
                let task_terminals = terminals.clone();
                let task_runtime = runtime.clone();
                let task_service_manager = service_manager.clone();
                let task_service_tick = service_tick.clone();
                let task_deadlines = deadlines.clone();
                let removal = tokio::task::spawn_local(async move {
                    let mut focus_manager = FocusManager::new();
                    remove_worktree_project_off_reactor_with(
                        "wt1".to_string(),
                        false,
                        Default::default(),
                        &task_workspace,
                        &task_tick,
                        &None,
                        &None,
                        &mut focus_manager,
                        &task_backend,
                        &task_terminals,
                        &app_settings,
                        &task_service_manager,
                        &task_service_tick,
                        &task_deadlines,
                        &task_runtime,
                        |_| Ok(()),
                        move |_plan, _force| {
                            let _ = started_tx.send(());
                            release_rx.recv().map_err(|error| error.to_string())?;
                            Ok(())
                        },
                    )
                    .await
                });

                started_rx.await.expect("blocking removal started");
                {
                    let mut workspace = workspace.lock();
                    let mut replacement = workspace.data().clone();
                    replacement.projects[1].name = "Replacement project".to_string();
                    let mut focus_manager = FocusManager::new();
                    let mut cx = DaemonWorkspaceCx::new(&workspace_tick, &None, &None);
                    workspace.replace_data(&mut focus_manager, replacement, &mut cx);
                }
                release_tx.send(()).expect("release blocking removal");

                let result = removal.await.expect("removal task joined");
                assert!(
                    matches!(result, CommandResult::Err(ref error) if error.contains("workspace changed"))
                );
                assert_eq!(
                    workspace
                        .lock()
                        .project("wt1")
                        .map(|project| project.name.as_str()),
                    Some("Replacement project")
                );
            })
            .await;
        std::fs::remove_dir_all(fixture).expect("remove fixture");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn dirty_direct_removal_preflight_leaves_runtimes_and_services_untouched() {
        let (fixture, workspace) = direct_removal_fixture("dirty-preflight");
        let worktree_path = fixture.join("worktree");
        std::fs::write(worktree_path.join("dirty.txt"), "dirty\n").expect("dirty worktree");
        let events = Arc::new(Mutex::new(Vec::new()));
        let backend: Arc<dyn TerminalBackend> = Arc::new(RenameRecordingBackend {
            events: events.clone(),
            next_id: std::sync::atomic::AtomicUsize::new(1),
            fail_after: None,
        });
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
        let service_manager = Arc::new(Mutex::new(ServiceManager::new(
            backend.clone(),
            terminals.clone(),
        )));
        let (workspace_tick, _workspace_rx) = watch::channel(0u64);
        let (service_tick, _service_rx) = watch::channel(0u64);
        let deadlines: SoftCloseDeadlines = Default::default();
        let runtime = tokio::runtime::Handle::current();
        let settings = default_settings();
        let before_workspace = serde_json::to_value(workspace.lock().data())
            .expect("serialize workspace before preflight");
        let workspace_epoch = workspace.lock().data_replacement_epoch();
        let before_service_token = {
            let reactor_ref = ServiceReactorRef::new(
                service_manager.clone(),
                runtime.clone(),
                service_tick.clone(),
            );
            let mut manager = service_manager.lock();
            let mut cx = reactor_ref.cx();
            manager.set_project_writeback_owner(
                "wt1",
                &worktree_path.to_string_lossy(),
                workspace_epoch,
            );
            assert_eq!(
                manager.load_project_services_prepared_without_auto_start(
                    "wt1",
                    "p1",
                    &worktree_path.to_string_lossy(),
                    PreparedProjectConfig::Loaded {
                        config: None,
                        detected_compose_file: None,
                    },
                    &mut cx,
                ),
                ServiceLoadStatus::Loaded
            );
            manager.project_state_token("wt1")
        };

        let mut focus_manager = FocusManager::new();
        let result = remove_worktree_project_off_reactor_with(
            "wt1".to_string(),
            false,
            Default::default(),
            &workspace,
            &workspace_tick,
            &None,
            &None,
            &mut focus_manager,
            &backend,
            &terminals,
            &settings,
            &service_manager,
            &service_tick,
            &deadlines,
            &runtime,
            |_| Ok(()),
            |_plan, _force| panic!("dirty checkout must fail before physical removal"),
        )
        .await;

        assert!(
            matches!(result, CommandResult::Err(ref error) if error.contains("uncommitted changes")),
            "{result:?}"
        );
        assert!(events.lock().is_empty(), "no terminal teardown or flush");
        assert_eq!(
            serde_json::to_value(workspace.lock().data())
                .expect("serialize workspace after preflight"),
            before_workspace
        );
        let manager = service_manager.lock();
        assert_eq!(
            manager.project_path("wt1").map(String::as_str),
            Some(worktree_path.to_string_lossy().as_ref())
        );
        assert!(manager.is_project_state_token_current("wt1", &before_service_token));
        drop(manager);
        std::fs::remove_dir_all(fixture).expect("remove fixture");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn docker_container_preflight_blocks_removal_before_runtime_mutation() {
        let (fixture, workspace) = direct_removal_fixture("docker-preflight");
        let before = serde_json::to_value(workspace.lock().data()).expect("snapshot workspace");
        let events = Arc::new(Mutex::new(Vec::new()));
        let backend: Arc<dyn TerminalBackend> = Arc::new(RenameRecordingBackend {
            events: events.clone(),
            next_id: std::sync::atomic::AtomicUsize::new(1),
            fail_after: None,
        });
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
        let service_manager = Arc::new(Mutex::new(ServiceManager::new(
            backend.clone(),
            terminals.clone(),
        )));
        let (workspace_tick, _) = watch::channel(0u64);
        let (service_tick, _) = watch::channel(0u64);
        let deadlines: SoftCloseDeadlines = Default::default();
        let mut focus_manager = FocusManager::new();

        let result = remove_worktree_project_off_reactor_with(
            "wt1".to_string(),
            true,
            Default::default(),
            &workspace,
            &workspace_tick,
            &None,
            &None,
            &mut focus_manager,
            &backend,
            &terminals,
            &default_settings(),
            &service_manager,
            &service_tick,
            &deadlines,
            &tokio::runtime::Handle::current(),
            |_| Err("Compose containers still use the checkout".to_string()),
            |_plan, _force| panic!("physical removal must not run"),
        )
        .await;

        assert!(
            matches!(result, CommandResult::Err(ref error) if error.contains("Compose containers"))
        );
        assert_eq!(
            serde_json::to_value(workspace.lock().data()).expect("snapshot workspace"),
            before
        );
        assert!(events.lock().is_empty());
        std::fs::remove_dir_all(fixture).expect("remove fixture");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_partial_runtime_recovery_cleans_created_ptys_and_lifecycle() {
        let (fixture, workspace) = direct_removal_fixture("partial-recovery");
        let events = Arc::new(Mutex::new(Vec::new()));
        let backend: Arc<dyn TerminalBackend> = Arc::new(RenameRecordingBackend {
            events: events.clone(),
            next_id: std::sync::atomic::AtomicUsize::new(1),
            fail_after: Some(2),
        });
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
        let completed_hook = Arc::new(Terminal::new(
            "completed-hook".to_string(),
            TerminalSize::default(),
            backend.transport(),
            fixture.join("worktree").to_string_lossy().into_owned(),
        ));
        completed_hook.process_output(b"retained hook output");
        terminals
            .lock()
            .insert("completed-hook".to_string(), completed_hook.clone());
        let service_manager = Arc::new(Mutex::new(ServiceManager::new(
            backend.clone(),
            terminals.clone(),
        )));
        let (workspace_tick, _workspace_rx) = watch::channel(0u64);
        let (service_tick, _service_rx) = watch::channel(0u64);
        let deadlines: SoftCloseDeadlines = Default::default();
        let runtime = tokio::runtime::Handle::current();
        let settings = default_settings();
        let mut focus_manager = FocusManager::new();

        let result = remove_worktree_project_off_reactor_with(
            "wt1".to_string(),
            true,
            Default::default(),
            &workspace,
            &workspace_tick,
            &None,
            &None,
            &mut focus_manager,
            &backend,
            &terminals,
            &settings,
            &service_manager,
            &service_tick,
            &deadlines,
            &runtime,
            |_| Ok(()),
            |_plan, _force| Err("injected removal failure".to_string()),
        )
        .await;

        assert!(
            matches!(result, CommandResult::Err(ref error)
                if error.contains("injected removal failure")
                    && error.contains("terminal recovery failed")),
            "{result:?}"
        );
        let workspace = workspace.lock();
        let project = workspace
            .project("wt1")
            .expect("project remains after failure");
        assert!(!workspace.is_project_closing("wt1"));
        let recovered_ids = project
            .layout
            .as_ref()
            .expect("layout retained")
            .collect_terminal_ids();
        assert_eq!(
            recovered_ids.len(),
            1,
            "only the failed reservation is cleared"
        );
        assert!(
            !project.hook_terminals.contains_key("running-hook"),
            "cancelled active hook entry is not left dead after recovery"
        );
        assert_eq!(
            project
                .hook_terminals
                .get("completed-hook")
                .map(|entry| entry.cwd.as_str()),
            Some(fixture.join("worktree").to_string_lossy().as_ref())
        );
        drop(workspace);
        assert_eq!(terminals.lock().len(), 2);
        assert!(terminals.lock().contains_key(&recovered_ids[0]));
        assert!(Arc::ptr_eq(
            terminals
                .lock()
                .get("completed-hook")
                .expect("completed hook buffer retained"),
            &completed_hook
        ));
        assert!(
            String::from_utf8_lossy(&completed_hook.render_snapshot())
                .contains("retained hook output")
        );
        let events = events.lock();
        assert!(events.iter().any(|event| event.starts_with("kill:")));
        assert_eq!(events.iter().filter(|event| *event == "flush").count(), 2);
        drop(events);
        std::fs::remove_dir_all(fixture).expect("remove fixture");
    }

    fn rename_runtime_fixture(label: &str) -> (std::path::PathBuf, Arc<Mutex<Workspace>>) {
        let fixture = std::env::temp_dir().join(format!(
            "okena-rename-runtime-{label}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let old_path = fixture.join("old");
        std::fs::create_dir_all(old_path.join("nested")).expect("create rename fixture");
        let mut data = workspace_with_initialized_terminal("live-in-old-directory");
        data.projects[0].path = old_path.to_string_lossy().into_owned();
        data.projects[0].hook_terminals.insert(
            "completed-hook".to_string(),
            okena_state::HookTerminalEntry {
                label: "Completed hook".to_string(),
                status: okena_state::HookTerminalStatus::Succeeded,
                hook_type: "on_project_open".to_string(),
                command: "echo completed".to_string(),
                cwd: old_path.to_string_lossy().into_owned(),
                finished_at: None,
            },
        );
        let mut nested = data.projects[0].clone();
        nested.id = "nested".to_string();
        nested.name = "Nested".to_string();
        nested.path = old_path.join("nested").to_string_lossy().into_owned();
        nested.hook_terminals.clear();
        nested.terminal_names.clear();
        nested.layout = Some(LayoutNode::Terminal {
            terminal_id: Some("live-in-nested-directory".to_string()),
            start_page: None,
            pending_agent_resume: None,
            minimized: false,
            detached: false,
            shell_type: ShellType::Default,
            zoom_level: 1.0,
            agent: false,
        });
        let mut unaffected = data.projects[0].clone();
        unaffected.id = "unaffected".to_string();
        unaffected.name = "Unaffected".to_string();
        unaffected.path = fixture.join("outside").to_string_lossy().into_owned();
        unaffected.hook_terminals.clear();
        unaffected.terminal_names.clear();
        unaffected.layout = Some(LayoutNode::Terminal {
            terminal_id: Some("unaffected-live".to_string()),
            start_page: None,
            pending_agent_resume: None,
            minimized: false,
            detached: false,
            shell_type: ShellType::Default,
            zoom_level: 1.0,
            agent: false,
        });
        data.projects.push(nested);
        data.projects.push(unaffected);
        data.project_order.push("nested".to_string());
        data.project_order.push("unaffected".to_string());
        (fixture, Arc::new(Mutex::new(Workspace::new(data))))
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn directory_rename_flushes_runtimes_then_materializes_new_path() {
        let (fixture, workspace) = rename_runtime_fixture("success");
        let old_path = fixture.join("old");
        let new_path = fixture.join("renamed");
        let events = Arc::new(Mutex::new(Vec::new()));
        let backend: Arc<dyn TerminalBackend> = Arc::new(RenameRecordingBackend {
            events: events.clone(),
            next_id: std::sync::atomic::AtomicUsize::new(1),
            fail_after: None,
        });
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
        let completed_hook = Arc::new(Terminal::new(
            "completed-hook".to_string(),
            TerminalSize::default(),
            backend.transport(),
            old_path.to_string_lossy().into_owned(),
        ));
        completed_hook.process_output(b"renamed hook output");
        terminals
            .lock()
            .insert("completed-hook".to_string(), completed_hook.clone());
        let service_manager = Arc::new(Mutex::new(ServiceManager::new(
            backend.clone(),
            terminals.clone(),
        )));
        let (workspace_tick, _workspace_rx) = watch::channel(0u64);
        let (service_tick, _service_rx) = watch::channel(0u64);
        let deadlines: SoftCloseDeadlines = Default::default();
        let runtime = tokio::runtime::Handle::current();
        let settings = default_settings();

        let result = tokio::task::LocalSet::new()
            .run_until(rename_project_directory_off_reactor_with(
                "p1".to_string(),
                "renamed".to_string(),
                &workspace,
                &workspace_tick,
                &None,
                &None,
                &backend,
                &terminals,
                &settings,
                &service_manager,
                &service_tick,
                &deadlines,
                &runtime,
                |_| Ok(()),
                {
                    let events = events.clone();
                    move |plan| {
                        assert_eq!(
                            events.lock().as_slice(),
                            &[
                                "kill:completed-hook",
                                "kill:live-in-old-directory",
                                "kill:live-in-nested-directory",
                                "flush",
                            ]
                        );
                        plan.execute()
                    }
                },
            ))
            .await;

        assert!(matches!(result, CommandResult::Ok(None)), "{result:?}");
        assert!(!old_path.exists());
        assert!(new_path.exists());
        let workspace = workspace.lock();
        assert_eq!(
            workspace.project("p1").map(|project| project.path.as_str()),
            Some(new_path.to_string_lossy().as_ref())
        );
        assert_eq!(
            workspace
                .project("nested")
                .map(|project| project.path.as_str()),
            Some(new_path.join("nested").to_string_lossy().as_ref())
        );
        assert!(matches!(
            workspace
                .project("unaffected")
                .and_then(|project| project.layout.as_ref()),
            Some(LayoutNode::Terminal {
                terminal_id: Some(id),
                ..
            }) if id == "unaffected-live"
        ));
        assert!(!workspace.is_project_closing("p1"));
        assert_eq!(
            workspace
                .project("p1")
                .and_then(|project| project.hook_terminals.get("completed-hook"))
                .map(|entry| entry.cwd.as_str()),
            Some(new_path.to_string_lossy().as_ref())
        );
        let recovered_id = match workspace
            .project("p1")
            .and_then(|project| project.layout.as_ref())
        {
            Some(LayoutNode::Terminal {
                terminal_id: Some(id),
                ..
            }) => id.clone(),
            _ => panic!("renamed terminal was not recovered"),
        };
        drop(workspace);
        assert!(Arc::ptr_eq(
            terminals
                .lock()
                .get("completed-hook")
                .expect("completed hook buffer retained across rename"),
            &completed_hook
        ));
        assert!(
            String::from_utf8_lossy(&completed_hook.render_snapshot())
                .contains("renamed hook output")
        );
        assert!(terminals.lock().contains_key(&recovered_id));
        assert_eq!(
            events.lock().as_slice(),
            &[
                "kill:completed-hook".to_string(),
                "kill:live-in-old-directory".to_string(),
                "kill:live-in-nested-directory".to_string(),
                "flush".to_string(),
                format!("create:{}", new_path.display()),
                format!("create:{}", new_path.join("nested").display()),
            ]
        );
        std::fs::remove_dir_all(fixture).expect("remove rename fixture");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn directory_rename_reconnect_keeps_localset_and_workspace_live() {
        let (fixture, workspace) = rename_runtime_fixture("reconnect-barrier");
        let new_path = fixture.join("renamed");
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
        let (started_tx, started_rx) = oneshot::channel();
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let backend: Arc<dyn TerminalBackend> = Arc::new(ReconnectBarrierBackend {
            blocked: AtomicBool::new(false),
            started: Mutex::new(Some(started_tx)),
            release: Mutex::new(release_rx),
        });
        let service_manager = Arc::new(Mutex::new(ServiceManager::new(
            backend.clone(),
            terminals.clone(),
        )));
        let (workspace_tick, _workspace_rx) = watch::channel(0u64);
        let (service_tick, _service_rx) = watch::channel(0u64);
        let deadlines: SoftCloseDeadlines = Default::default();
        let runtime = tokio::runtime::Handle::current();
        let settings = default_settings();

        tokio::task::LocalSet::new()
            .run_until(async {
                let task_workspace = workspace.clone();
                let task_backend = backend.clone();
                let task_terminals = terminals.clone();
                let task_service_manager = service_manager.clone();
                let task_tick = workspace_tick.clone();
                let task_service_tick = service_tick.clone();
                let task_deadlines = deadlines.clone();
                let task_runtime = runtime.clone();
                let rename = tokio::task::spawn_local(async move {
                    rename_project_directory_off_reactor_with(
                        "p1".to_string(),
                        "renamed".to_string(),
                        &task_workspace,
                        &task_tick,
                        &None,
                        &None,
                        &task_backend,
                        &task_terminals,
                        &settings,
                        &task_service_manager,
                        &task_service_tick,
                        &task_deadlines,
                        &task_runtime,
                        |_| Ok(()),
                        |plan| plan.execute(),
                    )
                    .await
                });

                started_rx.await.expect("reconnect reached barrier");
                assert_eq!(
                    workspace
                        .try_lock()
                        .expect("workspace remains unlocked during reconnect")
                        .project("p1")
                        .map(|project| project.path.as_str()),
                    Some(new_path.to_string_lossy().as_ref())
                );
                let sibling_workspace = workspace.clone();
                tokio::task::spawn_local(async move {
                    tokio::task::yield_now().await;
                    assert!(sibling_workspace.lock().project("nested").is_some());
                })
                .await
                .expect("sibling LocalSet task progressed");

                release_tx.send(()).expect("release reconnect");
                assert!(matches!(
                    rename.await.expect("rename task joined"),
                    CommandResult::Ok(None)
                ));
            })
            .await;
        std::fs::remove_dir_all(fixture).expect("remove rename fixture");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn docker_container_preflight_blocks_rename_before_runtime_mutation() {
        let (fixture, workspace) = rename_runtime_fixture("docker-preflight");
        let before = serde_json::to_value(workspace.lock().data()).expect("snapshot workspace");
        let events = Arc::new(Mutex::new(Vec::new()));
        let backend: Arc<dyn TerminalBackend> = Arc::new(RenameRecordingBackend {
            events: events.clone(),
            next_id: std::sync::atomic::AtomicUsize::new(1),
            fail_after: None,
        });
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
        let service_manager = Arc::new(Mutex::new(ServiceManager::new(
            backend.clone(),
            terminals.clone(),
        )));
        let (workspace_tick, _) = watch::channel(0u64);
        let (service_tick, _) = watch::channel(0u64);
        let deadlines: SoftCloseDeadlines = Default::default();

        let result = rename_project_directory_off_reactor_with(
            "p1".to_string(),
            "renamed".to_string(),
            &workspace,
            &workspace_tick,
            &None,
            &None,
            &backend,
            &terminals,
            &default_settings(),
            &service_manager,
            &service_tick,
            &deadlines,
            &tokio::runtime::Handle::current(),
            |_| Err("Compose containers still use the directory".to_string()),
            |_plan| panic!("physical rename must not run"),
        )
        .await;

        assert!(
            matches!(result, CommandResult::Err(ref error) if error.contains("Compose containers"))
        );
        assert_eq!(
            serde_json::to_value(workspace.lock().data()).expect("snapshot workspace"),
            before
        );
        assert!(events.lock().is_empty());
        std::fs::remove_dir_all(fixture).expect("remove rename fixture");
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn failed_directory_rename_recovers_old_path_runtime() {
        let (fixture, workspace) = rename_runtime_fixture("failure");
        let old_path = fixture.join("old");
        let events = Arc::new(Mutex::new(Vec::new()));
        let backend: Arc<dyn TerminalBackend> = Arc::new(RenameRecordingBackend {
            events: events.clone(),
            next_id: std::sync::atomic::AtomicUsize::new(1),
            fail_after: None,
        });
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(HashMap::new()));
        let service_manager = Arc::new(Mutex::new(ServiceManager::new(
            backend.clone(),
            terminals.clone(),
        )));
        let (workspace_tick, _workspace_rx) = watch::channel(0u64);
        let (service_tick, _service_rx) = watch::channel(0u64);
        let deadlines: SoftCloseDeadlines = Default::default();
        let runtime = tokio::runtime::Handle::current();
        let settings = default_settings();

        let result = tokio::task::LocalSet::new()
            .run_until(rename_project_directory_off_reactor_with(
                "p1".to_string(),
                "renamed".to_string(),
                &workspace,
                &workspace_tick,
                &None,
                &None,
                &backend,
                &terminals,
                &settings,
                &service_manager,
                &service_tick,
                &deadlines,
                &runtime,
                |_| Ok(()),
                |_plan| Err("injected move failure".to_string()),
            ))
            .await;

        assert!(
            matches!(result, CommandResult::Err(ref error) if error == "injected move failure"),
            "{result:?}"
        );
        let workspace = workspace.lock();
        assert_eq!(
            workspace.project("p1").map(|project| project.path.as_str()),
            Some(old_path.to_string_lossy().as_ref())
        );
        assert!(!workspace.is_project_closing("p1"));
        let recovered_id = match workspace
            .project("p1")
            .and_then(|project| project.layout.as_ref())
        {
            Some(LayoutNode::Terminal {
                terminal_id: Some(id),
                ..
            }) => id.clone(),
            _ => panic!("failed rename terminal was not recovered"),
        };
        drop(workspace);
        assert!(terminals.lock().contains_key(&recovered_id));
        let events = events.lock();
        assert!(events.contains(&format!("create:{}", old_path.display())));
        assert!(events.contains(&format!("create:{}", old_path.join("nested").display())));
        std::fs::remove_dir_all(fixture).expect("remove rename fixture");
    }

    /// A worktree row whose optimistic create is still in flight (`is_creating`)
    /// must reject a generic `DeleteProject` action rather than dropping the row
    /// mid-checkout — otherwise the delete races the background `git worktree
    /// add` and strands an orphaned, git-registered worktree with no row. The
    /// guard lives in the generic `delete_project` execute wrapper, so it must
    /// hold on this daemon path too.
    #[test]
    fn delete_project_rejected_while_worktree_creating() {
        let backend: Arc<dyn TerminalBackend> = Arc::new(StubBackend);
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));
        let workspace = Arc::new(Mutex::new(Workspace::new(workspace_with_worktree_child())));
        // Seed the transient creating state the way the daemon does — a freshly
        // constructed `Workspace` starts with an empty lifecycle tracker, so the
        // persisted `is_creating` mirror alone would not trip the guard.
        workspace.lock().mark_creating_project("wt1");
        let mut focus_manager = FocusManager::new();
        let settings = default_settings();
        let (workspace_tick, _wtrx) = watch::channel(0u64);

        let result = run_main_workspace_action(
            ActionRequest::DeleteProject {
                project_id: "wt1".to_string(),
            },
            &workspace,
            &mut focus_manager,
            &backend,
            &terminals,
            &settings,
            &workspace_tick,
            &None,
            &None,
        );

        assert!(
            matches!(&result, CommandResult::Err(e) if e == "worktree is still being created"),
            "mid-create delete must be rejected: {result:?}"
        );
        assert!(
            workspace.lock().project("wt1").is_some(),
            "the worktree row survives the rejected delete"
        );
        assert!(
            workspace.lock().is_creating_project("wt1"),
            "creating flag untouched by the rejected delete"
        );
    }

    #[test]
    fn stale_background_close_abort_cannot_mutate_reused_project_id() {
        let workspace = Arc::new(Mutex::new(Workspace::new(workspace_with_worktree_child())));
        let hook_monitor = Some(okena_hooks::HookMonitor::new());
        let hook_runner = None;
        let (workspace_tick, _receiver) = watch::channel(0u64);

        {
            let mut ws = workspace.lock();
            ws.mark_closing_project_authoritative("wt1");
            let mut replacement = workspace_with_worktree_child();
            replacement.projects[1].name = "Replacement project".to_string();
            let mut focus_manager = FocusManager::new();
            let mut cx = DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
            ws.replace_data(&mut focus_manager, replacement, &mut cx);
        }

        abort_background_worktree_close(
            "wt1",
            0,
            "old operation failed".to_string(),
            &workspace,
            &workspace_tick,
            &hook_runner,
            &hook_monitor,
        );

        let ws = workspace.lock();
        let project = ws.project("wt1").expect("replacement project retained");
        assert_eq!(project.name, "Replacement project");
        assert!(!project.is_closing);
        assert!(
            hook_monitor
                .as_ref()
                .expect("monitor")
                .drain_pending_toasts()
                .is_empty()
        );
    }

    /// The merge phase runs off-reactor, so the close that fires the
    /// `before_remove` hook is a second pass with `merge` off. That pass cannot
    /// recompute the stash, so the resume must carry it into the pending record
    /// — otherwise the hook exit removes the checkout with the post-stash guard
    /// disarmed.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn resume_after_merge_carries_the_real_stash_into_the_pending_close() {
        use okena_terminal::backend::LocalBackend;
        use okena_terminal::pty_manager::PtyManager;
        use std::process::Command;

        let fixture = std::env::temp_dir().join(format!(
            "okena-resume-stash-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let repo = fixture.join("main");
        let checkout = fixture.join("worktree");
        let git = |cwd: &std::path::Path, args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .expect("run git");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        std::fs::create_dir_all(&repo).expect("create repository");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "test@okena.local"]);
        git(&repo, &["config", "user.name", "Okena Test"]);
        // Never sign fixture commits: see `direct_removal_fixture`.
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("base.txt"), "base\n").expect("write base");
        git(&repo, &["add", "base.txt"]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                checkout.to_str().expect("utf-8 worktree path"),
            ],
        );

        let mut data = workspace_with_worktree_child();
        data.projects[0].path = repo.to_string_lossy().into_owned();
        data.projects[1].path = checkout.to_string_lossy().into_owned();
        data.projects[1].hooks.worktree.before_remove = Some("true".to_string());
        let metadata = data.projects[1]
            .worktree_info
            .as_mut()
            .expect("worktree metadata");
        metadata.worktree_path = checkout.to_string_lossy().into_owned();
        metadata.main_repo_path = repo.to_string_lossy().into_owned();
        metadata.branch_name = "feature".to_string();

        let workspace = Arc::new(Mutex::new(Workspace::new(data)));
        let (pty_manager, _pty_events) = PtyManager::new(SessionBackend::None);
        let pty_manager = Arc::new(pty_manager);
        let backend: Arc<dyn TerminalBackend> = Arc::new(LocalBackend::new(pty_manager.clone()));
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));
        let hook_runner = Some(okena_hooks::HookRunner::new(
            backend.clone(),
            terminals.clone(),
        ));
        let hook_monitor = Some(okena_hooks::HookMonitor::new());
        let (workspace_tick, _receiver) = watch::channel(0u64);

        let result = resume_worktree_close_after_merge(
            "wt1",
            true,
            false,
            &Default::default(),
            &workspace,
            &workspace_tick,
            &hook_runner,
            &hook_monitor,
            &backend,
            &terminals,
        );
        assert!(
            matches!(result, CommandResult::Ok(_)),
            "resume must defer removal to the before_remove hook: {result:?}"
        );

        let pending = {
            let mut ws = workspace.lock();
            let ids = ws.pending_worktree_close_terminal_ids();
            assert_eq!(ids.len(), 1, "the before_remove hook registered one close");
            ws.take_pending_worktree_close(&ids[0])
                .expect("pending close is registered under its hook terminal")
        };
        assert!(
            pending.did_stash,
            "the merge phase stashed; the pending close must say so"
        );

        for terminal_id in terminals.lock().keys() {
            pty_manager.kill(terminal_id);
        }
        std::fs::remove_dir_all(&fixture).ok();
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn background_removal_failure_restores_authoritative_project() {
        use std::process::Command;
        use std::time::Duration;

        let fixture = std::env::temp_dir().join(format!(
            "okena-remove-failure-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let repo = fixture.join("main");
        let invalid_worktree = fixture.join("worktree");
        let git = |cwd: &std::path::Path, args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .expect("run git");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        std::fs::create_dir_all(&repo).expect("create repository");
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "test@okena.local"]);
        git(&repo, &["config", "user.name", "Okena Test"]);
        // Never sign fixture commits: see `direct_removal_fixture`.
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("base.txt"), "base\n").expect("write base");
        git(&repo, &["add", "base.txt"]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                invalid_worktree.to_str().expect("utf-8 worktree path"),
            ],
        );

        let mut data = workspace_with_worktree_child();
        data.projects[0].path = repo.to_string_lossy().into_owned();
        data.projects[1].path = invalid_worktree.to_string_lossy().into_owned();
        let metadata = data.projects[1]
            .worktree_info
            .as_mut()
            .expect("worktree metadata");
        metadata.worktree_path = invalid_worktree.to_string_lossy().into_owned();
        metadata.main_repo_path = repo.to_string_lossy().into_owned();
        metadata.branch_name = "feature".to_string();
        if let Some(LayoutNode::Terminal { terminal_id, .. }) = data.projects[1].layout.as_mut() {
            *terminal_id = Some("terminal-1".into());
        }
        let workspace = Arc::new(Mutex::new(Workspace::new(data)));
        let backend: Arc<dyn TerminalBackend> = Arc::new(RestoringBackend);
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));
        let settings = Arc::new(Mutex::new(default_settings()));
        let hook_monitor_service = okena_hooks::HookMonitor::new();
        let hook_monitor = Some(hook_monitor_service.clone());
        let hook_runner = None;
        let (workspace_tick, _receiver) = watch::channel(0u64);
        let service_manager = Arc::new(Mutex::new(ServiceManager::new(
            backend.clone(),
            terminals.clone(),
        )));
        let (service_tick, _service_receiver) = watch::channel(0u64);
        let runtime = tokio::runtime::Handle::current();
        let (operation_epoch, plan) = {
            let mut cx = DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
            let mut ws = workspace.lock();
            let operation_epoch = ws.data_replacement_epoch();
            let plan = ws
                .begin_worktree_removal("wt1", &Default::default(), &mut cx)
                .expect("build removal plan");
            (operation_epoch, plan)
        };

        // Provenance is valid when the plan is built. Replace the checkout
        // afterwards; the unrelated directory must never be recursively removed.
        std::fs::remove_dir_all(&invalid_worktree).expect("remove checkout directory");
        std::fs::create_dir(&invalid_worktree).expect("create unrelated replacement");
        let sentinel = invalid_worktree.join("must-survive.txt");
        std::fs::write(&sentinel, "unrelated data").expect("write sentinel");

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let result = spawn_background_worktree_removal(
                    plan,
                    operation_epoch,
                    false,
                    false,
                    &[],
                    &Default::default(),
                    &workspace,
                    &workspace_tick,
                    &hook_runner,
                    &hook_monitor,
                    &backend,
                    &terminals,
                    &settings,
                    &service_manager,
                    &service_tick,
                    &runtime,
                );
                assert!(
                    matches!(result, CommandResult::Ok(Some(ref value)) if value["pending"] == true)
                );

                tokio::time::timeout(Duration::from_secs(2), async {
                    loop {
                        if !workspace.lock().is_project_closing("wt1") {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("failed removal rolls back");
            })
            .await;

        let workspace_guard = workspace.lock();
        let project = workspace_guard
            .project("wt1")
            .expect("project row retained");
        assert!(!project.is_closing);
        assert!(matches!(
            project.layout,
            Some(LayoutNode::Terminal {
                terminal_id: Some(ref id),
                ..
            }) if id == "restored-terminal"
        ));
        drop(workspace_guard);
        let expected_service_path = invalid_worktree.to_string_lossy().into_owned();
        assert_eq!(
            service_manager.lock().project_path("wt1"),
            Some(&expected_service_path),
            "failed removal restores service ownership"
        );
        assert!(terminals.lock().contains_key("restored-terminal"));
        assert_eq!(
            std::fs::read_to_string(&sentinel).expect("replacement survives"),
            "unrelated data"
        );
        assert_eq!(
            hook_monitor_service.drain_pending_toasts().len(),
            1,
            "failure is surfaced to clients"
        );
        std::fs::remove_dir_all(fixture).ok();
    }

    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn background_removal_waits_for_teardown_then_runs_hooks_in_order() {
        use std::process::Command;
        use std::time::Duration;

        let repo = std::env::temp_dir().join(format!(
            "okena-close-hook-order-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let worktree = repo.with_extension("worktree");
        let marker = repo.with_extension("hooks.log");
        std::fs::create_dir_all(&repo).expect("create repository directory");
        let git = |cwd: &std::path::Path, args: &[&str]| {
            let output = Command::new("git")
                .args(args)
                .current_dir(cwd)
                .output()
                .expect("run git");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        git(&repo, &["init", "-q", "-b", "main"]);
        git(&repo, &["config", "user.email", "test@okena.local"]);
        git(&repo, &["config", "user.name", "Okena Test"]);
        // Never sign fixture commits: see `direct_removal_fixture`.
        git(&repo, &["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("file.txt"), "base\n").expect("write fixture");
        git(&repo, &["add", "file.txt"]);
        git(&repo, &["commit", "-q", "-m", "base"]);
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "feature",
                worktree.to_str().expect("utf-8 worktree path"),
            ],
        );
        std::fs::write(worktree.join("file.txt"), "dirty\n").expect("dirty worktree");

        let mut data = workspace_with_worktree_child();
        data.projects[0].path = repo.to_string_lossy().into_owned();
        data.projects[1].path = worktree.to_string_lossy().into_owned();
        let metadata = data.projects[1]
            .worktree_info
            .as_mut()
            .expect("worktree metadata");
        metadata.main_repo_path = repo.to_string_lossy().into_owned();
        metadata.worktree_path = worktree.to_string_lossy().into_owned();
        metadata.branch_name = "feature".into();
        if let Some(LayoutNode::Terminal { terminal_id, .. }) = data.projects[1].layout.as_mut() {
            *terminal_id = Some("terminal-1".to_string());
        }
        let workspace = Arc::new(Mutex::new(Workspace::new(data)));
        let (release_tx, release_rx) = std::sync::mpsc::channel();
        let barrier_backend = Arc::new(RemovalBarrierBackend {
            killed: std::sync::atomic::AtomicBool::new(false),
            flush_started: std::sync::atomic::AtomicBool::new(false),
            release: Mutex::new(release_rx),
            timeout_result: None,
        });
        let backend: Arc<dyn TerminalBackend> = barrier_backend.clone();
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));
        let mut settings_value = default_settings();
        settings_value.hooks.worktree.on_dirty_close = Some(format!(
            "printf 'dirty\\n' >> '{}'",
            marker.to_string_lossy()
        ));
        settings_value.hooks.worktree.on_close = Some(format!(
            "printf 'close\\n' >> '{}'",
            marker.to_string_lossy()
        ));
        settings_value.hooks.worktree.after_remove = Some(format!(
            "printf 'removed\\n' >> '{}'",
            marker.to_string_lossy()
        ));
        let global_hooks = settings_value.hooks.clone();
        let settings = Arc::new(Mutex::new(settings_value));
        let hook_runner = None;
        let hook_monitor = None;
        let (workspace_tick, _receiver) = watch::channel(0u64);
        let service_manager = Arc::new(Mutex::new(ServiceManager::new(
            backend.clone(),
            terminals.clone(),
        )));
        let (service_tick, _service_receiver) = watch::channel(0u64);
        let runtime = tokio::runtime::Handle::current();
        let (operation_epoch, plan) = {
            let mut cx = DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
            let mut ws = workspace.lock();
            let operation_epoch = ws.data_replacement_epoch();
            let plan = ws
                .begin_worktree_removal("wt1", &global_hooks, &mut cx)
                .expect("build removal plan");
            (operation_epoch, plan)
        };

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async {
                let result = spawn_background_worktree_removal(
                    plan,
                    operation_epoch,
                    false,
                    false,
                    &[],
                    &global_hooks,
                    &workspace,
                    &workspace_tick,
                    &hook_runner,
                    &hook_monitor,
                    &backend,
                    &terminals,
                    &settings,
                    &service_manager,
                    &service_tick,
                    &runtime,
                );
                assert!(matches!(
                    result,
                    CommandResult::Ok(Some(ref value)) if value["pending"] == true
                ));

                tokio::time::timeout(Duration::from_secs(1), async {
                    while !barrier_backend
                        .flush_started
                        .load(std::sync::atomic::Ordering::SeqCst)
                    {
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("removal reaches teardown barrier");
                assert!(
                    worktree.exists(),
                    "checkout survives while teardown is pending"
                );
                assert!(
                    !marker.exists(),
                    "close hooks wait behind terminal teardown"
                );
                let registration_error = {
                    let mut cx =
                        DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);
                    workspace
                        .lock()
                        .add_project(
                            "late claimant".to_string(),
                            worktree
                                .join("packages/late")
                                .to_string_lossy()
                                .into_owned(),
                            false,
                            &global_hooks,
                            WindowId::Main,
                            &mut cx,
                        )
                        .unwrap_err()
                };
                assert!(
                    registration_error.contains("active worktree operation"),
                    "closing lease must reject registration at the teardown barrier"
                );
                release_tx.send(()).expect("release teardown barrier");

                tokio::time::timeout(Duration::from_secs(3), async {
                    loop {
                        if workspace.lock().project("wt1").is_none() {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("background removal completes");

                tokio::time::timeout(Duration::from_secs(3), async {
                    loop {
                        if std::fs::read_to_string(&marker).ok().as_deref()
                            == Some("dirty\nclose\nremoved\n")
                        {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(10)).await;
                    }
                })
                .await
                .expect("worktree_removed hook completes");
            })
            .await;

        assert_eq!(
            std::fs::read_to_string(&marker).expect("read hook order"),
            "dirty\nclose\nremoved\n"
        );
        std::fs::remove_dir_all(&repo).ok();
        std::fs::remove_file(&marker).ok();
    }

    #[test]
    fn successful_config_changes_advance_state_version() {
        let (state_version, receiver) = watch::channel(7);
        publish_config_change_after_success(&CommandResult::Ok(None), &state_version);
        assert_eq!(*receiver.borrow(), 8);

        publish_config_change_after_success(
            &CommandResult::Err("invalid settings".to_string()),
            &state_version,
        );
        assert_eq!(*receiver.borrow(), 8);
    }

    /// A temp git repo with one commit, removed (with its worktrees) on drop.
    struct TempRepo(std::path::PathBuf);

    impl TempRepo {
        fn new() -> Self {
            let repo = std::env::temp_dir().join(format!(
                "okena-wt-wait-{}-{}",
                std::process::id(),
                uuid::Uuid::new_v4()
            ));
            std::fs::create_dir_all(&repo).expect("mk repo dir");
            for args in [
                &["init", "-q", "-b", "main"][..],
                &["config", "user.email", "wait@okena.test"],
                &["config", "user.name", "Wait"],
                &["config", "commit.gpgsign", "false"],
                &["commit", "-q", "--allow-empty", "-m", "seed"],
            ] {
                let out = std::process::Command::new("git")
                    .args(args)
                    .current_dir(&repo)
                    .output()
                    .expect("run git");
                assert!(out.status.success(), "git {args:?} failed");
            }
            Self(repo)
        }
    }

    impl Drop for TempRepo {
        fn drop(&mut self) {
            std::fs::remove_dir_all(&self.0).ok();
            if let Some(parent) = self.0.parent() {
                let name = self.0.file_name().unwrap_or_default().to_string_lossy();
                std::fs::remove_dir_all(parent.join(format!("{name}-wt"))).ok();
            }
        }
    }

    /// Project `p1` at `repo` whose layout splits two terminals, optionally
    /// with an `on_worktree_create` hook.
    fn split_parent_workspace(repo: &TempRepo, on_create: Option<&str>) -> WorkspaceData {
        use okena_state::LayoutNode;

        let mut parent = plain_project("p1", repo.0.to_str().expect("utf-8 path"));
        let terminal = || LayoutNode::Terminal {
            agent: false,
            terminal_id: None,
            start_page: None,
            pending_agent_resume: None,
            minimized: false,
            detached: false,
            shell_type: ShellType::Default,
            zoom_level: 1.0,
        };
        parent.layout = Some(LayoutNode::Split {
            direction: okena_core::types::SplitDirection::Vertical,
            sizes: vec![50.0, 50.0],
            children: vec![terminal(), terminal()],
        });
        parent.hooks.worktree.on_create = on_create.map(str::to_string);
        let mut data = empty_workspace_data();
        data.projects.push(parent);
        data.project_order.push("p1".to_string());
        data
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn waited_create_worktree_lists_the_cloned_layout_without_hook_terminals() {
        use okena_hooks::{HookMonitor, HookRunner};
        use okena_terminal::backend::LocalBackend;
        use okena_terminal::pty_manager::PtyManager;
        use okena_terminal::session_backend::SessionBackend;

        let repo = TempRepo::new();
        let mut h = harness();
        let (pty_manager, _pty_events) = PtyManager::new(SessionBackend::None);
        h.backend = Arc::new(LocalBackend::new(Arc::new(pty_manager)));
        h.hook_runner = Some(HookRunner::new(h.backend.clone(), h.terminals.clone()));
        h.hook_monitor = Some(HookMonitor::new());
        *h.workspace.lock() = Workspace::new(split_parent_workspace(&repo, Some("true")));
        let workspace = h.workspace.clone();
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);
                let create = RemoteCommand::Action(ActionRequest::CreateWorktree {
                    project_id: "p1".to_string(),
                    branch: "feature".to_string(),
                    create_branch: true,
                    window: None,
                    layout: None,
                    terminal_name: None,
                    wait: true,
                    start_page: false,
                });

                let created = request(&bridge_tx, create, "create").await;
                let CommandResult::Ok(Some(reply)) = created else {
                    panic!("expected a ready worktree, got {created:?}");
                };
                {
                    let ws = workspace.lock();
                    let project_id = reply["project_id"].as_str().expect("project id");
                    let project = ws.project(project_id).expect("worktree project");
                    assert_eq!(
                        project.hook_terminals.len(),
                        1,
                        "the hook got its own terminal"
                    );
                    let layout_ids = project
                        .layout
                        .as_ref()
                        .expect("cloned layout")
                        .collect_terminal_ids();
                    assert_eq!(layout_ids.len(), 2);
                    assert_eq!(reply["terminal_ids"], serde_json::json!(layout_ids));
                    assert_eq!(reply["terminal_id"], serde_json::json!(layout_ids[0]));
                }

                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;
    }

    /// The whole create path: the setup from `okena.yaml` and from the project
    /// is applied after the checkout and before `on_worktree_create`, whose
    /// terminal sees the files and the port.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn create_worktree_applies_its_setup_before_the_create_hook() {
        use okena_hooks::{HookMonitor, HookRunner};
        use okena_terminal::backend::LocalBackend;
        use okena_terminal::pty_manager::PtyManager;
        use okena_terminal::session_backend::SessionBackend;

        let repo = TempRepo::new();
        std::fs::write(
            repo.0.join("okena.yaml"),
            r#"
worktree_setup:
  copy: [".env", "absent.txt"]
  symlink: ["node_modules"]
  hardlink: ["repo-cache.bin"]
  ports:
    - name: web
      env: FIXTURE_E2E_PORT
  secret_files:
    - vault: team
      item: api
      field: env
      dest: .env.secret
"#,
        )
        .expect("write okena.yaml");
        std::fs::write(repo.0.join(".env"), "A=1\n").expect("write .env");
        std::fs::create_dir_all(repo.0.join("node_modules/pkg")).expect("mk node_modules");
        std::fs::write(repo.0.join("repo-cache.bin"), "repo").expect("write repo cache");
        std::fs::write(repo.0.join("mine.bin"), "mine").expect("write project cache");

        let mut h = harness();
        let (pty_manager, _pty_events) = PtyManager::new(SessionBackend::None);
        h.backend = Arc::new(LocalBackend::new(Arc::new(pty_manager)));
        h.hook_runner = Some(HookRunner::new(h.backend.clone(), h.terminals.clone()));
        h.hook_monitor = Some(HookMonitor::new());
        let hook = "{ cat .env; printf 'port=%s\\n' \"$FIXTURE_E2E_PORT\"; } > hook.out";
        *h.workspace.lock() = Workspace::new(split_parent_workspace(&repo, Some(hook)));
        let workspace = h.workspace.clone();
        let monitor = h.hook_monitor.clone().expect("monitor");
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);

                // The project overrides one field; the others stay the repository's.
                let set = RemoteCommand::Action(ActionRequest::SetWorktreeSetup {
                    project_id: "p1".to_string(),
                    setup: okena_core::worktree_setup::WorktreeSetup {
                        hardlink: vec!["mine.bin".to_string()],
                        ..Default::default()
                    },
                });
                assert!(matches!(
                    request(&bridge_tx, set, "set").await,
                    CommandResult::Ok(_)
                ));

                let create = |branch: &str| {
                    RemoteCommand::Action(ActionRequest::CreateWorktree {
                        project_id: "p1".to_string(),
                        branch: branch.to_string(),
                        create_branch: true,
                        window: None,
                        layout: Some(WorktreeLayout::Single),
                        terminal_name: None,
                        wait: true,
                        start_page: false,
                    })
                };
                let created = request(&bridge_tx, create("feature-a"), "create").await;
                let CommandResult::Ok(Some(reply)) = created else {
                    panic!("expected a ready worktree, got {created:?}");
                };
                let first_id = reply["project_id"].as_str().expect("project id").to_string();
                let root = std::path::PathBuf::from(reply["path"].as_str().expect("path"));

                assert_eq!(std::fs::read_to_string(root.join(".env")).unwrap(), "A=1\n");
                assert!(
                    std::fs::symlink_metadata(root.join("node_modules"))
                        .unwrap()
                        .file_type()
                        .is_symlink()
                );
                assert_eq!(std::fs::read_to_string(root.join("mine.bin")).unwrap(), "mine");
                assert!(!root.join("repo-cache.bin").exists(), "the project's hardlink won");
                assert!(!root.join(".env.secret").exists(), "nothing fetches secrets");

                let first_port = {
                    let ws = workspace.lock();
                    let ports = &ws.project(&first_id).expect("worktree").worktree_ports;
                    assert_eq!(ports.len(), 1);
                    assert_eq!(ports[0].env, "FIXTURE_E2E_PORT");
                    ports[0].port
                };
                assert!((41000..=49999).contains(&first_port));

                // The hook's terminal started after the setup.
                let expected = format!("A=1\nport={first_port}\n");
                tokio::time::timeout(Duration::from_secs(20), async {
                    loop {
                        if std::fs::read_to_string(root.join("hook.out")).ok().as_deref()
                            == Some(expected.as_str())
                        {
                            break;
                        }
                        tokio::time::sleep(Duration::from_millis(20)).await;
                    }
                })
                .await
                .unwrap_or_else(|_| {
                    panic!(
                        "hook output: {:?}",
                        std::fs::read_to_string(root.join("hook.out"))
                    )
                });

                // A missing source and an unfetched secret fail nothing.
                assert!(monitor.drain_pending_toasts().is_empty());

                // A second worktree gets a port of its own.
                let created = request(&bridge_tx, create("feature-b"), "create").await;
                let CommandResult::Ok(Some(reply)) = created else {
                    panic!("expected a ready worktree, got {created:?}");
                };
                let second_id = reply["project_id"].as_str().expect("project id").to_string();
                let second_port = workspace
                    .lock()
                    .project(&second_id)
                    .expect("worktree")
                    .worktree_ports[0]
                    .port;
                assert_ne!(first_port, second_port);

                let get = RemoteCommand::Action(ActionRequest::GetWorktreeSetup {
                    project_id: second_id.clone(),
                });
                let CommandResult::Ok(Some(setup)) = request(&bridge_tx, get, "get").await else {
                    panic!("expected the setup");
                };
                assert_eq!(setup["project_id"], "p1");
                assert_eq!(setup["sources"]["hardlink"], "project");
                assert_eq!(setup["sources"]["copy"], "repository");
                assert_eq!(setup["effective"]["hardlink"], serde_json::json!(["mine.bin"]));
                assert_eq!(setup["ports"][0]["port"], second_port);
                assert_eq!(setup["worktrees"].as_array().expect("worktrees").len(), 2);

                // Syncing secrets answers for the parent's main checkout. No
                // token is set here, so the file is reported, not fetched.
                let sync = RemoteCommand::Action(ActionRequest::WorktreeSetupSyncSecrets {
                    project_id: second_id.clone(),
                });
                let CommandResult::Ok(Some(synced)) = request(&bridge_tx, sync, "sync").await
                else {
                    panic!("expected the sync report");
                };
                assert_eq!(synced["project_id"], "p1");
                assert_eq!(synced["items"].as_array().expect("items").len(), 1);
                assert_eq!(synced["items"][0]["target"], ".env.secret");
                assert_eq!(synced["items"][0]["state"], "skipped");
                assert!(
                    synced["items"][0]["detail"]
                        .as_str()
                        .expect("detail")
                        .contains("no 1Password service-account token")
                );
                assert!(!repo.0.join(".env.secret").exists());

                for id in [&first_id, &second_id] {
                    let ws = workspace.lock();
                    let project = ws.project(id).expect("worktree");
                    okena_terminal::checkout_env::clear(
                        okena_workspace::persistence::worktree_checkout_path(project),
                    );
                }
                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn waited_create_worktree_replies_with_its_single_named_terminal() {
        use okena_state::LayoutNode;
        use okena_terminal::backend::LocalBackend;
        use okena_terminal::pty_manager::PtyManager;
        use okena_terminal::session_backend::SessionBackend;

        let repo = TempRepo::new();
        let mut h = harness();
        let (pty_manager, _pty_events) = PtyManager::new(SessionBackend::None);
        h.backend = Arc::new(LocalBackend::new(Arc::new(pty_manager)));
        *h.workspace.lock() = Workspace::new(split_parent_workspace(&repo, None));
        let workspace = h.workspace.clone();
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);
                let create = |branch: &str, create_branch: bool| {
                    RemoteCommand::Action(ActionRequest::CreateWorktree {
                        project_id: "p1".to_string(),
                        branch: branch.to_string(),
                        create_branch,
                        window: None,
                        layout: Some(WorktreeLayout::Single),
                        terminal_name: Some("agent".to_string()),
                        wait: true,
                        start_page: true,
                    })
                };

                let created = request(&bridge_tx, create("feature", true), "create").await;
                let CommandResult::Ok(Some(reply)) = created else {
                    panic!("expected a ready worktree, got {created:?}");
                };
                assert_eq!(reply["pending"], false);
                let terminal_id = reply["terminal_id"].as_str().expect("terminal id");
                assert_eq!(reply["terminal_ids"], serde_json::json!([terminal_id]));
                {
                    let ws = workspace.lock();
                    let project_id = reply["project_id"].as_str().expect("project id");
                    let project = ws.project(project_id).expect("worktree project");
                    assert!(matches!(project.layout, Some(LayoutNode::Terminal { .. })));
                    assert_eq!(
                        project.terminal_names.get(terminal_id).map(String::as_str),
                        Some("agent")
                    );
                    assert!(!project.is_creating);
                }

                // An unknown branch without --new-branch fails the checkout: the
                // waiting caller gets git's reason and the row is rolled back.
                let failed = request(&bridge_tx, create("missing", false), "fail").await;
                assert!(
                    matches!(&failed, CommandResult::Err(message) if !message.is_empty()),
                    "expected the checkout error, got {failed:?}"
                );
                assert_eq!(workspace.lock().data().projects.len(), 2);

                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;
    }

    /// A branch checked out in another worktree is refused before the
    /// optimistic row exists, so a caller without `wait` gets the reason too.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn create_worktree_refuses_a_checked_out_branch_up_front() {
        let repo = TempRepo::new();
        let checkout = repo.0.with_extension("feat");
        let out = std::process::Command::new("git")
            .args(["worktree", "add", "-q", "-b", "feat"])
            .arg(&checkout)
            .current_dir(&repo.0)
            .output()
            .expect("run git");
        assert!(out.status.success(), "git worktree add failed");

        let h = harness();
        *h.workspace.lock() = Workspace::new(split_parent_workspace(&repo, None));
        let projects_before = h.workspace.lock().data().projects.len();
        let workspace = h.workspace.clone();
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);
                let create = |branch: &str| {
                    RemoteCommand::Action(ActionRequest::CreateWorktree {
                        project_id: "p1".to_string(),
                        branch: branch.to_string(),
                        create_branch: false,
                        window: None,
                        layout: None,
                        terminal_name: None,
                        wait: false,
                        start_page: false,
                    })
                };
                let refused = request(&bridge_tx, create("feat"), "feat").await;
                let CommandResult::Err(message) = &refused else {
                    panic!("expected a refusal, got {refused:?}");
                };
                assert!(
                    message.contains("'feat' is already checked out"),
                    "{message}"
                );
                assert!(message.contains("okena project add"), "{message}");
                let refused = request(&bridge_tx, create("main"), "main").await;
                assert!(
                    matches!(&refused, CommandResult::Err(m) if m.contains("main checkout")),
                    "{refused:?}"
                );
                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;

        assert_eq!(workspace.lock().data().projects.len(), projects_before);
        std::fs::remove_dir_all(&checkout).ok();
    }

    /// `--new-branch` on a branch that already exists checks it out where it
    /// is: the freshen that follows a create must not fast-forward it to
    /// `origin/main`, even when it is a strict ancestor of it.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn create_worktree_with_new_branch_leaves_an_existing_branch_where_it_is() {
        use okena_terminal::backend::LocalBackend;
        use okena_terminal::pty_manager::PtyManager;
        use okena_terminal::session_backend::SessionBackend;

        let repo = TempRepo::new();
        let remote = tempfile::tempdir().expect("create remote dir");
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo.0)
                .output()
                .expect("run git");
            assert!(out.status.success(), "git {args:?} failed");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let remote_path = remote.path().to_str().expect("utf-8 path");
        git(&["init", "-q", "--bare", remote_path]);
        git(&["remote", "add", "origin", remote_path]);
        git(&["branch", "existing"]);
        git(&["commit", "-q", "--allow-empty", "-m", "ahead"]);
        git(&["push", "-q", "origin", "main"]);
        let existing_tip = git(&["rev-parse", "existing"]);
        assert_ne!(existing_tip, git(&["rev-parse", "origin/main"]));

        let mut h = harness();
        let (pty_manager, _pty_events) = PtyManager::new(SessionBackend::None);
        h.backend = Arc::new(LocalBackend::new(Arc::new(pty_manager)));
        *h.workspace.lock() = Workspace::new(split_parent_workspace(&repo, None));
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);
                let create = RemoteCommand::Action(ActionRequest::CreateWorktree {
                    project_id: "p1".to_string(),
                    branch: "existing".to_string(),
                    create_branch: true,
                    window: None,
                    layout: Some(WorktreeLayout::Single),
                    terminal_name: None,
                    wait: true,
                    start_page: false,
                });
                let created = request(&bridge_tx, create, "create").await;
                assert!(
                    matches!(created, CommandResult::Ok(Some(_))),
                    "expected the existing branch checked out, got {created:?}"
                );
                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;

        assert_eq!(git(&["rev-parse", "existing"]), existing_tip);
    }

    /// `--new-branch` on a branch that exists only as `origin/<name>` makes a
    /// local branch tracking it, at the remote tip: the freshen must not
    /// fast-forward it to `origin/main`, even when it is a strict ancestor.
    #[tokio::test(flavor = "multi_thread", worker_threads = 2)]
    async fn create_worktree_with_new_branch_tracks_a_remote_only_branch() {
        use okena_terminal::backend::LocalBackend;
        use okena_terminal::pty_manager::PtyManager;
        use okena_terminal::session_backend::SessionBackend;

        let repo = TempRepo::new();
        let remote = tempfile::tempdir().expect("create remote dir");
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&repo.0)
                .output()
                .expect("run git");
            assert!(out.status.success(), "git {args:?} failed");
            String::from_utf8_lossy(&out.stdout).trim().to_string()
        };
        let remote_path = remote.path().to_str().expect("utf-8 path");
        git(&["init", "-q", "--bare", remote_path]);
        git(&["remote", "add", "origin", remote_path]);
        git(&["branch", "remote-only"]);
        git(&["push", "-q", "origin", "remote-only"]);
        git(&["branch", "-D", "remote-only"]);
        git(&["commit", "-q", "--allow-empty", "-m", "ahead"]);
        git(&["push", "-q", "origin", "main"]);
        git(&["fetch", "-q", "origin"]);
        let remote_tip = git(&["rev-parse", "origin/remote-only"]);
        assert_ne!(remote_tip, git(&["rev-parse", "origin/main"]));

        let mut h = harness();
        let (pty_manager, _pty_events) = PtyManager::new(SessionBackend::None);
        h.backend = Arc::new(LocalBackend::new(Arc::new(pty_manager)));
        *h.workspace.lock() = Workspace::new(split_parent_workspace(&repo, None));
        let (bridge_tx, bridge_rx) = bridge_channel();

        let local = tokio::task::LocalSet::new();
        local
            .run_until(async move {
                let handle = h.spawn_loop(bridge_rx);
                let create = RemoteCommand::Action(ActionRequest::CreateWorktree {
                    project_id: "p1".to_string(),
                    branch: "remote-only".to_string(),
                    create_branch: true,
                    window: None,
                    layout: Some(WorktreeLayout::Single),
                    terminal_name: None,
                    wait: true,
                    start_page: false,
                });
                let created = request(&bridge_tx, create, "create").await;
                assert!(
                    matches!(created, CommandResult::Ok(Some(_))),
                    "expected a local branch tracking origin/remote-only, got {created:?}"
                );
                drop(bridge_tx);
                handle.await.expect("loop task joins");
            })
            .await;

        assert_eq!(git(&["rev-parse", "remote-only"]), remote_tip);
        assert_eq!(
            git(&["rev-parse", "--abbrev-ref", "remote-only@{upstream}"]),
            "origin/remote-only"
        );
    }

    // ── PROOF: does the DAEMON side of quick-create-worktree work? ────────────
    //
    // Drives the REAL CreateWorktree action end-to-end through `execute_action`
    // (the exact arm the daemon command loop dispatches at command_loop.rs:737)
    // against a REAL temp git repo, a REAL LocalBackend over
    // PtyManager(SessionBackend::None), and REAL HookRunner + HookMonitor (the
    // same services daemon.rs:199/211 builds). The parent project HAS a layout
    // with a terminal AND a `worktree.on_create` hook configured — mirroring an
    // actively-used project the user quick-creates a worktree from.
    //
    // Asserts BOTH reported symptoms are daemon-side-clean:
    //   (a) the new worktree project's layout carries a Terminal node with a
    //       real (Some) terminal_id whose PTY is in the TerminalsRegistry;
    //   (b) the on_worktree_create hook recorded exactly one execution in the
    //       HookMonitor AND a live hook terminal was registered on the project.
    #[test]
    fn create_worktree_materializes_terminal_and_fires_on_worktree_create() {
        use okena_hooks::{HookMonitor, HookRunner};
        use okena_state::{HooksConfig, LayoutNode, ProjectData, WorktreeHooks};
        use okena_terminal::backend::LocalBackend;
        use okena_terminal::pty_manager::PtyManager;
        use okena_terminal::session_backend::SessionBackend;
        use std::process::Command;

        // A real temp git repo with one commit — `git worktree add` needs a base.
        let repo = std::env::temp_dir().join(format!(
            "okena-wt-proof-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        std::fs::create_dir_all(&repo).expect("mk repo dir");
        let git = |args: &[&str]| {
            let ok = Command::new("git")
                .args(args)
                .current_dir(&repo)
                .output()
                .expect("run git");
            assert!(
                ok.status.success(),
                "git {:?} failed: {}",
                args,
                String::from_utf8_lossy(&ok.stderr)
            );
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.email", "proof@okena.test"]);
        git(&["config", "user.name", "Proof"]);
        // Never sign fixture commits: see `direct_removal_fixture`.
        git(&["config", "commit.gpgsign", "false"]);
        std::fs::write(repo.join("README.md"), "seed\n").expect("seed file");
        git(&["add", "."]);
        git(&["commit", "-qm", "seed"]);

        // A bare origin remote, like a real user project — the daemon bases new
        // worktree branches on origin/{default}, so origin/main must exist.
        let origin = repo.with_extension("origin.git");
        std::fs::create_dir_all(&origin).expect("mk origin dir");
        assert!(
            Command::new("git")
                .args(["init", "-q", "--bare", origin.to_str().unwrap()])
                .status()
                .expect("git init bare")
                .success()
        );
        git(&["remote", "add", "origin", origin.to_str().unwrap()]);
        git(&["push", "-q", "-u", "origin", "main"]);
        git(&["remote", "set-head", "origin", "main"]);

        let repo_path = repo.to_str().expect("repo path utf-8").to_string();

        // Parent project: real layout with a materialized terminal (simulating an
        // actively-used project) + a per-project worktree.on_create hook.
        let parent = ProjectData {
            worktree_ports: Vec::new(),
            worktree_setup: Default::default(),
            space_id: okena_core::spaces::default_space_id(),
            id: "p1".to_string(),
            name: "Parent".to_string(),
            path: repo_path.clone(),
            layout: Some(LayoutNode::Terminal {
                terminal_id: Some("parent-term".to_string()),
                start_page: None,
                pending_agent_resume: None,
                minimized: false,
                detached: false,
                shell_type: ShellType::Default,
                zoom_level: 1.0,
                agent: false,
            }),
            terminal_names: Default::default(),
            status: None,
            hidden_terminals: Default::default(),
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
            hooks: HooksConfig {
                worktree: WorktreeHooks {
                    on_create: Some("echo WT_HOOK_MARKER".to_string()),
                    ..Default::default()
                },
                ..Default::default()
            },
            connection_id: None,
            service_terminals: Default::default(),
            agent_sessions: Default::default(),
            default_shell: None,
            hook_terminals: Default::default(),
            pinned: false,
            last_activity_at: None,
            is_creating: false,
            is_closing: false,
            creating_progress: None,
            verification_runs: Vec::new(),
        };
        let data = WorkspaceData {
            version: 1,
            agent_session_history: Default::default(),
            dismissed_worktree_paths: Vec::new(),
            projects: vec![parent],
            project_order: vec!["p1".to_string()],
            folders: Vec::new(),
            service_panel_heights: Default::default(),
            hook_panel_heights: Default::default(),
            main_window: Default::default(),
            extra_windows: Vec::new(),
        };

        // Real daemon services.
        let (pty_manager, _pty_events) = PtyManager::new(SessionBackend::None);
        let pty_manager = Arc::new(pty_manager);
        let backend: Arc<dyn TerminalBackend> = Arc::new(LocalBackend::new(pty_manager.clone()));
        let terminals: TerminalsRegistry = Arc::new(Mutex::new(Default::default()));
        let hook_runner = Some(HookRunner::new(backend.clone(), terminals.clone()));
        let hook_monitor = Some(HookMonitor::new());

        let mut workspace = Workspace::new(data);
        let mut focus_manager = FocusManager::new();
        let settings = default_settings(); // default worktree.path_template
        let (workspace_tick, _wtrx) = watch::channel(0u64);
        let mut cx = DaemonWorkspaceCx::new(&workspace_tick, &hook_runner, &hook_monitor);

        // Drive the REAL action the daemon dispatches for quick-create.
        let result = execute_action(
            ActionRequest::CreateWorktree {
                project_id: "p1".to_string(),
                branch: "neumie/tezky-medovnik".to_string(),
                create_branch: true,
                window: None,
                layout: None,
                terminal_name: None,
                wait: false,
                start_page: false,
            },
            &mut workspace,
            WindowId::Main,
            &mut focus_manager,
            &*backend,
            &terminals,
            &settings,
            &mut cx,
        );
        if let okena_app_core::workspace::actions::execute::ActionResult::Err(e) = &result {
            panic!("CreateWorktree action failed: {e}");
        }

        // Find the new worktree project (the non-parent one).
        let new_id = workspace
            .data()
            .projects
            .iter()
            .find(|p| p.id != "p1")
            .map(|p| p.id.clone())
            .expect("a new worktree project was created");

        // (a) INITIAL TERMINAL: layout has a Terminal node with a real id whose
        //     PTY is in the registry.
        let assigned = {
            let p = workspace.project(&new_id).expect("new project");
            match p.layout.as_ref().expect("worktree layout present") {
                LayoutNode::Terminal { terminal_id, .. } => terminal_id.clone(),
                other => panic!("expected Terminal layout node, got {other:?}"),
            }
        };
        let assigned = assigned.expect("worktree initial terminal got a real id");
        assert!(
            terminals.lock().contains_key(&assigned),
            "daemon spawned + registered the worktree's initial terminal PTY"
        );

        // (b) HOOK: on_worktree_create ran exactly once and a live hook terminal
        //     was registered on the new project.
        let history = hook_monitor.as_ref().unwrap().history();
        let wt_hooks: Vec<_> = history
            .iter()
            .filter(|h| h.hook_type == "on_worktree_create")
            .collect();
        assert_eq!(
            wt_hooks.len(),
            1,
            "on_worktree_create must fire exactly once, full history: {:?}",
            history.iter().map(|h| h.hook_type).collect::<Vec<_>>()
        );
        assert_eq!(
            workspace
                .project(&new_id)
                .expect("new project")
                .hook_terminals
                .len(),
            1,
            "one live on_worktree_create hook terminal registered on the worktree project"
        );

        // The hook PTY is a SEPARATE terminal from the initial shell (both live in
        // the registry) — proving the hook does NOT consume the initial slot.
        assert!(
            terminals.lock().len() >= 2,
            "initial terminal + hook terminal both in registry"
        );

        // cleanup
        std::fs::remove_dir_all(&repo).ok();
        std::fs::remove_dir_all(&origin).ok();
        if let Some(parent) = repo.parent() {
            std::fs::remove_dir_all(parent.join(format!(
                "{}-wt",
                repo.file_name().unwrap().to_string_lossy()
            )))
            .ok();
        }
    }
}
