//! Project, folder, and worktree action handlers.

// Handlers take the workspace, focus manager, terminals registry and cx as
// distinct dependencies; bundling them into a context struct would obscure
// more than it clarifies here.
#![allow(clippy::too_many_arguments)]

use super::{ActionResult, find_first_terminal_id, spawn_uninitialized_terminals};
use crate::workspace::focus::FocusManager;
use crate::workspace::persistence::AppSettings;
use crate::workspace::state::{HookTerminalStatus, WindowId, Workspace};
use okena_core::api::WorktreeLayout;
use okena_core::theme::FolderColor;
use okena_terminal::TerminalsRegistry;
use okena_terminal::backend::{TerminalBackend, TerminalLaunchPlan};
use okena_terminal::terminal::{Terminal, TerminalSize};
use okena_workspace::actions::worktree::{
    LinkedCheckout, WorktreeParentCandidate, WorktreePlacement,
};
use okena_workspace::context::WorkspaceCx;
use okena_workspace::hook_monitor::HookStatus;
use std::sync::Arc;

fn project_not_found(project_id: &str) -> ActionResult {
    ActionResult::Err(format!("project not found: {}", project_id))
}

fn with_existing_project(
    ws: &mut Workspace,
    project_id: &str,
    f: impl FnOnce(&mut Workspace),
) -> ActionResult {
    if ws.project(project_id).is_none() {
        return project_not_found(project_id);
    }
    f(ws);
    ActionResult::Ok(None)
}

fn with_existing_project_result(
    ws: &mut Workspace,
    project_id: &str,
    f: impl FnOnce(&mut Workspace) -> Result<(), String>,
) -> ActionResult {
    if ws.project(project_id).is_none() {
        return project_not_found(project_id);
    }
    match f(ws) {
        Ok(()) => ActionResult::Ok(None),
        Err(e) => ActionResult::Err(e),
    }
}

pub(super) fn add_project(
    ws: &mut Workspace,
    window_id: WindowId,
    name: String,
    path: String,
    start_page: bool,
    backend: &dyn TerminalBackend,
    terminals: &TerminalsRegistry,
    settings: &AppSettings,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    let project_id = match ws.add_project(name, path, true, &settings.hooks, window_id, cx) {
        Ok(project_id) => project_id,
        Err(error) => return ActionResult::Err(error),
    };
    // Surface the newly-created project's id alongside the spawned terminal
    // ids so callers (e.g. the CLI `add-project` verb) can address the project
    // they just created without re-fetching state. `spawn_uninitialized_terminals`
    // returns `{ "terminal_ids": [...] }`; we merge `project_id` into that
    // object, leaving its terminal-spawning behavior unchanged.
    if start_page {
        ws.defer_initial_terminals(&project_id, cx);
    }
    match spawn_uninitialized_terminals(ws, &project_id, backend, terminals, settings, None, cx) {
        ActionResult::Ok(Some(serde_json::Value::Object(mut map))) => {
            map.insert(
                "project_id".to_string(),
                serde_json::Value::String(project_id),
            );
            ActionResult::Ok(Some(serde_json::Value::Object(map)))
        }
        ActionResult::Ok(_) => ActionResult::Ok(Some(serde_json::json!({
            "project_id": project_id,
            "terminal_ids": [],
        }))),
        err => err,
    }
}

/// `AddProject` with `nest_worktree`: a path in a linked worktree goes under
/// the project of its repository's main checkout, anything else is added like
/// [`add_project`]. The reply names the parent (`parent_project_id`), or why a
/// linked worktree stayed top-level (`not_nested`).
///
/// `resolved` is a placement worked out off the lock for the candidates it
/// names; it is worked out again here when they no longer match, or when the
/// caller has none.
pub fn add_project_nesting_worktree(
    ws: &mut Workspace,
    window_id: WindowId,
    name: String,
    path: String,
    start_page: bool,
    resolved: Option<(Vec<WorktreeParentCandidate>, WorktreePlacement)>,
    backend: &dyn TerminalBackend,
    terminals: &TerminalsRegistry,
    settings: &AppSettings,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    let placement = match resolved {
        Some((candidates, placement)) if candidates == ws.worktree_parent_candidates() => placement,
        _ => ws.worktree_placement(std::path::Path::new(&path)),
    };
    match placement {
        WorktreePlacement::NotLinked => add_project(
            ws, window_id, name, path, start_page, backend, terminals, settings, cx,
        ),
        WorktreePlacement::TopLevel { reason } => with_reply_field(
            add_project(
                ws, window_id, name, path, start_page, backend, terminals, settings, cx,
            ),
            "not_nested",
            reason,
        ),
        WorktreePlacement::Nest { parent_id, found } => {
            let worktree_path = found.worktree_path.clone();
            let added = ws.add_found_worktree(found, &parent_id, window_id);
            let started = start_tracked_worktree(
                ws,
                added,
                &parent_id,
                &worktree_path,
                start_page,
                backend,
                terminals,
                settings,
                cx,
            );
            with_reply_field(started, "parent_project_id", parent_id)
        }
    }
}

/// Add `value` under `key` to a successful object reply.
fn with_reply_field(result: ActionResult, key: &str, value: String) -> ActionResult {
    match result {
        ActionResult::Ok(Some(serde_json::Value::Object(mut map))) => {
            map.insert(key.to_string(), serde_json::Value::String(value));
            ActionResult::Ok(Some(serde_json::Value::Object(map)))
        }
        other => other,
    }
}

pub(super) fn set_project_parent(
    ws: &mut Workspace,
    project_id: String,
    parent_project_id: Option<String>,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    match ws.set_project_parent(&project_id, parent_project_id.as_deref(), cx) {
        Ok(()) => ActionResult::Ok(None),
        Err(error) => ActionResult::Err(error),
    }
}

/// Clone `url` into `parent_dir`/`directory`, then add the checkout as a project.
///
/// Blocking end-to-end: the clone runs before the project row exists. The
/// daemon command loop intercepts `CloneProject` before this and does the same
/// work optimistically off the reactor; this path serves callers that drive
/// `execute_action` directly (tests, non-daemon hosts).
pub(super) fn clone_project(
    ws: &mut Workspace,
    window_id: WindowId,
    url: String,
    parent_dir: String,
    directory: String,
    name: String,
    start_page: bool,
    backend: &dyn TerminalBackend,
    terminals: &TerminalsRegistry,
    settings: &AppSettings,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    let target =
        match okena_workspace::actions::project::resolve_clone_target(&parent_dir, &directory) {
            Ok(target) => target,
            Err(error) => return ActionResult::Err(error),
        };
    let name = okena_workspace::actions::project::clone_project_name(&name, &directory);
    if let Err(error) = okena_git::clone_repository(&url, &target) {
        return ActionResult::Err(error.to_string());
    }
    add_project(
        ws,
        window_id,
        name,
        target.to_string_lossy().into_owned(),
        start_page,
        backend,
        terminals,
        settings,
        cx,
    )
}

pub(super) fn reorder_in_folder(
    ws: &mut Workspace,
    folder_id: String,
    project_id: String,
    new_index: usize,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    ws.reorder_project_in_folder(&folder_id, &project_id, new_index, cx);
    ActionResult::Ok(None)
}

pub(super) fn set_project_color(
    ws: &mut Workspace,
    project_id: String,
    color: FolderColor,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    ws.set_folder_color(&project_id, color, cx);
    ActionResult::Ok(None)
}

pub(super) fn set_folder_color(
    ws: &mut Workspace,
    folder_id: String,
    color: FolderColor,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    ws.set_folder_item_color(&folder_id, color, cx);
    ActionResult::Ok(None)
}

pub(super) fn rename_project(
    ws: &mut Workspace,
    project_id: String,
    name: String,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    with_existing_project(ws, &project_id, |ws| {
        ws.rename_project(&project_id, name, cx)
    })
}

pub(super) fn update_project_hooks(
    ws: &mut Workspace,
    project_id: String,
    hooks: okena_core::api::ApiHooksConfig,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    let new_hooks = crate::workspace::settings::HooksConfig::from_api(&hooks);
    // Dirty-check inside the closure: clients flush hooks on every panel
    // close/project-switch even when unchanged, so skip the notify (→ state bump
    // → full-snapshot churn to all clients) when the hooks are identical.
    let mut existed = false;
    ws.with_project(&project_id, cx, |p| {
        existed = true;
        if p.hooks == new_hooks {
            false
        } else {
            p.hooks = new_hooks;
            true
        }
    });
    if !existed {
        return ActionResult::Err(format!("project not found: {}", project_id));
    }
    ActionResult::Ok(None)
}

pub(super) fn rename_project_directory(
    ws: &mut Workspace,
    project_id: String,
    new_name: String,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    if let Err(e) = super::validate_leaf_name(&new_name) {
        return ActionResult::Err(e);
    }
    let current_path = match ws.project(&project_id) {
        Some(p) => p.path.clone(),
        None => return ActionResult::Err(format!("project not found: {}", project_id)),
    };
    let old_path = std::path::Path::new(&current_path);
    let parent = match old_path.parent() {
        Some(p) => p,
        None => return ActionResult::Err("cannot determine parent directory".to_string()),
    };
    let new_path = parent.join(&new_name);
    let new_path_str = new_path.to_string_lossy().to_string();
    match ws.rename_project_directory(&project_id, new_path_str, new_name, cx) {
        Ok(()) => ActionResult::Ok(None),
        Err(error) => ActionResult::Err(error),
    }
}

pub(super) fn change_project_path(
    ws: &mut Workspace,
    project_id: String,
    new_path: String,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    // Every check this needs — existence, directory-ness, collisions, missing
    // project — belongs to the workspace, which owns the path invariants.
    match ws.change_project_path(&project_id, new_path, cx) {
        Ok(()) => ActionResult::Ok(None),
        Err(error) => ActionResult::Err(error),
    }
}

/// Delete a project row. `checkout` is the project's [`LinkedCheckout`],
/// resolved by the caller before it took the workspace lock; `None` when the
/// project was not found then.
pub fn delete_project(
    ws: &mut Workspace,
    focus_manager: &mut FocusManager,
    project_id: String,
    checkout: Option<LinkedCheckout>,
    settings: &AppSettings,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    let Some(project) = ws.project(&project_id) else {
        return project_not_found(&project_id);
    };
    let checkout = checkout.filter(|checkout| checkout.is_current(project));
    // Reject while the worktree is still being created: the optimistic create
    // registers the row and returns before its background `git worktree add`
    // finishes, so dropping the row now would race the in-flight checkout and
    // strand an orphaned, git-registered worktree with no workspace entry.
    // Mirrors the `is_creating` guard on the close/removal routes
    // (`close_worktree`, `begin_worktree_removal`). Guarded here, not inside
    // `Workspace::delete_project` — its finalize/rollback callers invoke that
    // AFTER their own guards.
    if ws.is_creating_project(&project_id) {
        return ActionResult::Err("worktree is still being created".to_string());
    }
    if ws.is_project_closing(&project_id) {
        return ActionResult::Err("project is already being closed".to_string());
    }
    let Some(checkout) = checkout else {
        return ActionResult::Err("project changed while it was being deleted".to_string());
    };
    // Deleting a worktree row leaves its checkout alone. Remember that, or
    // worktree discovery would add the row straight back on its next scan.
    if let Some(root) = checkout.root() {
        ws.dismiss_worktree(root);
    }
    let global_hooks = settings.hooks.clone();
    ws.delete_project(focus_manager, &project_id, &global_hooks, cx);
    ActionResult::Ok(None)
}

pub(super) fn set_show_in_overview(
    ws: &mut Workspace,
    focus_manager: &mut FocusManager,
    window_id: WindowId,
    project_id: String,
    show: bool,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    apply_set_project_show_in_overview(ws, focus_manager, window_id, &project_id, show, cx)
}

/// Apply the SetProjectShowInOverview action against the targeted window.
///
/// `window_id` carries through from `execute_action` so remote-bridge
/// invocations land on whichever window currently has OS focus. Setting the
/// state the window already has is a no-op.
fn apply_set_project_show_in_overview(
    ws: &mut Workspace,
    focus_manager: &mut FocusManager,
    window_id: WindowId,
    project_id: &str,
    show: bool,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    if ws.project(project_id).is_none() {
        return ActionResult::Err(format!("project not found: {}", project_id));
    }
    ws.set_project_overview_visibility(focus_manager, window_id, project_id, show, cx);
    ActionResult::Ok(None)
}

pub(super) fn remove_worktree_project(
    ws: &mut Workspace,
    focus_manager: &mut FocusManager,
    project_id: String,
    force: bool,
    settings: &AppSettings,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    if ws.project(&project_id).is_none() {
        return project_not_found(&project_id);
    }
    if ws.is_project_closing(&project_id) {
        return ActionResult::Err("worktree is already closing".to_string());
    }
    let global_hooks = settings.hooks.clone();
    match ws.remove_worktree_project(focus_manager, &project_id, force, &global_hooks, cx) {
        Ok(()) => ActionResult::Ok(None),
        Err(error) => ActionResult::Err(error),
    }
}

pub(super) fn force_remove_worktree_project(
    ws: &mut Workspace,
    focus_manager: &mut FocusManager,
    project_id: String,
    settings: &AppSettings,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    if ws.project(&project_id).is_none() {
        return project_not_found(&project_id);
    }
    if ws.is_project_closing(&project_id) {
        return ActionResult::Err("worktree is already closing".to_string());
    }
    let global_hooks = settings.hooks.clone();
    match ws.force_remove_worktree_project(focus_manager, &project_id, &global_hooks, cx) {
        Ok(()) => ActionResult::Ok(None),
        Err(error) => ActionResult::Err(error),
    }
}

pub(super) fn close_worktree(
    ws: &mut Workspace,
    focus_manager: &mut FocusManager,
    project_id: String,
    merge: bool,
    stash: bool,
    fetch: bool,
    push: bool,
    delete_branch: bool,
    settings: &AppSettings,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    with_existing_project_result(ws, &project_id, |ws| {
        ws.close_worktree(
            focus_manager,
            &project_id,
            merge,
            stash,
            fetch,
            push,
            delete_branch,
            &settings.hooks,
            cx,
        )
    })
}

pub(super) fn create_folder(
    ws: &mut Workspace,
    name: String,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    let id = ws.create_folder(name, cx);
    ActionResult::Ok(Some(serde_json::json!({ "folder_id": id })))
}

pub(super) fn delete_folder(
    ws: &mut Workspace,
    folder_id: String,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    ws.delete_folder(&folder_id, cx);
    ActionResult::Ok(None)
}

pub(super) fn rename_folder(
    ws: &mut Workspace,
    folder_id: String,
    name: String,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    ws.rename_folder(&folder_id, name, cx);
    ActionResult::Ok(None)
}

pub(super) fn move_to_folder(
    ws: &mut Workspace,
    project_id: String,
    folder_id: String,
    position: Option<usize>,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    with_existing_project(ws, &project_id, |ws| {
        ws.move_project_to_folder(&project_id, &folder_id, position, cx);
    })
}

pub(super) fn move_out_of_folder(
    ws: &mut Workspace,
    project_id: String,
    top_level_index: usize,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    with_existing_project(ws, &project_id, |ws| {
        ws.move_project_out_of_folder(&project_id, top_level_index, cx);
    })
}

pub(super) fn move_project(
    ws: &mut Workspace,
    project_id: String,
    new_index: usize,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    with_existing_project(ws, &project_id, |ws| {
        ws.move_project(&project_id, new_index, cx);
    })
}

pub(super) fn move_item_in_order(
    ws: &mut Workspace,
    item_id: String,
    new_index: usize,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    // `item_id` may be a folder id or a top-level project id; the workspace
    // method is a no-op when the id isn't in `project_order`.
    ws.move_item_in_order(&item_id, new_index, cx);
    ActionResult::Ok(None)
}

pub(super) fn toggle_project_pinned(
    ws: &mut Workspace,
    project_id: String,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    with_existing_project(ws, &project_id, |ws| {
        ws.toggle_project_pinned(&project_id, cx);
    })
}

pub(super) fn reorder_worktree(
    ws: &mut Workspace,
    parent_id: String,
    worktree_id: String,
    new_index: usize,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    with_existing_project(ws, &parent_id, |ws| {
        ws.reorder_worktree(&parent_id, &worktree_id, new_index, cx);
    })
}

pub(super) fn set_worktree_color_override(
    ws: &mut Workspace,
    project_id: String,
    color: Option<FolderColor>,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    with_existing_project(ws, &project_id, |ws| {
        ws.set_worktree_color_override(&project_id, color, cx);
    })
}

#[allow(clippy::too_many_arguments)]
pub(super) fn create_worktree(
    ws: &mut Workspace,
    window_id: WindowId,
    project_id: String,
    branch: String,
    create_branch: bool,
    layout: Option<WorktreeLayout>,
    terminal_name: Option<String>,
    start_page: bool,
    // Shell the new worktree's terminals run. `None` keeps the ordinary
    // default; the harness passes an agent command here so the worktree opens
    // with the agent already running. Applied before terminals are spawned —
    // setting it afterwards would only affect the *next* terminal. An explicit
    // shell also skips the Start Page: the caller asked for a running agent.
    default_shell: Option<okena_terminal::shell_config::ShellType>,
    backend: &dyn TerminalBackend,
    terminals: &TerminalsRegistry,
    settings: &AppSettings,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    let project = match ws.project(&project_id) {
        Some(p) => p,
        None => return ActionResult::Err(format!("project not found: {}", project_id)),
    };
    let project_path = std::path::PathBuf::from(&project.path);
    let (git_root, subdir) = okena_git::resolve_git_root_and_subdir(&project_path);
    if let Some(in_use) = okena_git::branch_in_use(&git_root, &branch, create_branch) {
        return ActionResult::Err(ws.branch_in_use_message(&project_id, &in_use));
    }
    let path_template = settings.worktree.path_template.clone();
    let (worktree_path, wt_project_path) =
        okena_git::compute_target_paths(&git_root, &subdir, &path_template, &branch);
    let global_hooks = settings.hooks.clone();

    match ws.create_worktree_project(
        &project_id,
        &branch,
        &git_root,
        &worktree_path,
        &wt_project_path,
        create_branch,
        &global_hooks,
        window_id,
        cx,
    ) {
        Ok(new_project_id) => {
            if layout == Some(WorktreeLayout::Single) {
                ws.use_single_terminal_layout(&new_project_id);
            }
            let explicit_shell = default_shell.is_some();
            if let Some(shell) = default_shell
                && let Some(p) = ws.data.projects.iter_mut().find(|p| p.id == new_project_id)
            {
                p.default_shell = Some(shell);
            }
            if start_page && !explicit_shell && layout.is_none() && terminal_name.is_none() {
                ws.defer_initial_terminals(&new_project_id, cx);
            }
            let result = spawn_uninitialized_terminals(
                ws,
                &new_project_id,
                backend,
                terminals,
                settings,
                None,
                cx,
            );
            if let Some(name) = terminal_name {
                ws.name_first_terminal(&new_project_id, name, cx);
            }
            let terminal_id = ws
                .project(&new_project_id)
                .and_then(|p| p.layout.as_ref())
                .and_then(find_first_terminal_id);
            match result {
                ActionResult::Ok(_) => ActionResult::Ok(Some(serde_json::json!({
                    "project_id": new_project_id,
                    "terminal_id": terminal_id,
                    "path": wt_project_path,
                }))),
                err => err,
            }
        }
        Err(e) => ActionResult::Err(e),
    }
}

/// Register an already-on-disk git worktree as a tracked project under its
/// parent. The worktree path is discovered client-side from a local git scan
/// (same filesystem for a local daemon) and passed verbatim — the daemon
/// creates the project, links it to the parent's worktree list, and initializes
/// its first pane. Mirrors the old in-process `add_discovered_worktree` +
/// `add_to_worktree_ids` GUI path.
pub(super) fn add_discovered_worktree(
    ws: &mut Workspace,
    window_id: WindowId,
    parent_project_id: String,
    worktree_path: String,
    branch: String,
    start_page: bool,
    backend: &dyn TerminalBackend,
    terminals: &TerminalsRegistry,
    settings: &AppSettings,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    if ws.project(&parent_project_id).is_none() {
        return project_not_found(&parent_project_id);
    }
    let added = ws.add_discovered_worktree(&worktree_path, &branch, &parent_project_id, window_id);
    start_tracked_worktree(
        ws,
        added,
        &parent_project_id,
        &worktree_path,
        start_page,
        backend,
        terminals,
        settings,
        cx,
    )
}

/// Link the worktree row `added` just made to its parent and start its first
/// pane. Replies with `project_id` and `terminal_id`.
fn start_tracked_worktree(
    ws: &mut Workspace,
    added: Result<String, String>,
    parent_project_id: &str,
    worktree_path: &str,
    start_page: bool,
    backend: &dyn TerminalBackend,
    terminals: &TerminalsRegistry,
    settings: &AppSettings,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    let new_id = match added {
        Ok(id) => id,
        Err(error) => return ActionResult::Err(error),
    };
    // Tracking it again is the user's answer to an earlier untrack.
    ws.undismiss_worktree(std::path::Path::new(worktree_path));
    ws.add_to_worktree_ids(parent_project_id, &new_id);
    if start_page {
        ws.defer_initial_terminals(&new_id, cx);
    }
    ws.notify_data(cx);
    let result = spawn_uninitialized_terminals(ws, &new_id, backend, terminals, settings, None, cx);
    let terminal_id = ws
        .project(&new_id)
        .and_then(|p| p.layout.as_ref())
        .and_then(find_first_terminal_id);
    match result {
        ActionResult::Ok(_) => ActionResult::Ok(Some(serde_json::json!({
            "project_id": new_id,
            "terminal_id": terminal_id,
        }))),
        err => err,
    }
}

/// Rerun a lifecycle-hook terminal: kill the old PTY, spawn a fresh shell at the
/// same cwd, swap the id in state (status back to Running), and type the stored
/// command into the new shell. The daemon is authoritative for the hook's
/// command + cwd (read from `hook_terminals`), so the action only carries the
/// project + terminal ids. Mirrors the old in-process `rerun_hook` GUI path.
pub(super) fn rerun_hook(
    ws: &mut Workspace,
    project_id: String,
    terminal_id: String,
    backend: &dyn TerminalBackend,
    terminals: &TerminalsRegistry,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    let (command, cwd, hook_type, project_name, root_project_id, status) =
        match ws.project(&project_id).and_then(|p| {
            p.hook_terminals.get(&terminal_id).map(|entry| {
                (
                    entry.command.clone(),
                    entry.cwd.clone(),
                    entry.hook_type.clone(),
                    p.name.clone(),
                    p.root_project_id().to_owned(),
                    entry.status.clone(),
                )
            })
        }) {
            Some(details) => details,
            None => return ActionResult::Err(format!("hook terminal not found: {}", terminal_id)),
        };
    if status == HookTerminalStatus::Running {
        return ActionResult::Err("hook is still running".to_string());
    }
    let monitor = cx.hook_monitor();
    let plan =
        TerminalLaunchPlan::for_shell(okena_workspace::hooks::keep_alive_hook_shell(&command))
            .for_project(&root_project_id);
    let new_id = match backend.create_terminal_with_plan(&cwd, &plan) {
        Ok(id) => id,
        Err(e) => {
            let message = format!("failed to spawn hook terminal: {e}");
            if let Some(monitor) = monitor.as_ref() {
                let execution_id =
                    monitor.record_start_named(&hook_type, &command, &project_name, None);
                monitor.record_finish(
                    execution_id,
                    HookStatus::SpawnError {
                        message: message.clone(),
                    },
                );
            }
            return ActionResult::Err(message);
        }
    };
    backend.kill(&terminal_id);
    if let Some(monitor) = monitor.as_ref() {
        monitor.cancel_by_terminal_id(&terminal_id);
    }
    let transport = backend.transport();
    let terminal = Arc::new(Terminal::new(
        new_id.clone(),
        TerminalSize::default(),
        transport.clone(),
        cwd.clone(),
    ));
    {
        let mut guard = terminals.lock();
        guard.remove(&terminal_id);
        guard.insert(new_id.clone(), terminal);
    }
    ws.swap_hook_terminal_id(&project_id, &terminal_id, &new_id, cx);
    if let Some(monitor) = monitor {
        monitor.record_start_named(&hook_type, &command, &project_name, Some(new_id.clone()));
    }
    ActionResult::Ok(Some(serde_json::json!({ "terminal_id": new_id })))
}

/// Stop and remove a lifecycle-hook terminal from authoritative daemon state.
pub(super) fn dismiss_hook(
    ws: &mut Workspace,
    project_id: String,
    terminal_id: String,
    backend: &dyn TerminalBackend,
    terminals: &TerminalsRegistry,
    cx: &mut impl WorkspaceCx,
) -> ActionResult {
    let exists = ws
        .project(&project_id)
        .is_some_and(|project| project.hook_terminals.contains_key(&terminal_id));
    if !exists {
        return ActionResult::Err(format!("hook terminal not found: {terminal_id}"));
    }

    teardown_hook_terminal(ws, &terminal_id, backend, terminals, cx);
    ActionResult::Ok(None)
}

/// Kill a hook terminal's PTY and drop every trace of it: monitor entry, any
/// pending worktree close it gated, the workspace record, and the registry
/// handle holding its scrollback grid.
///
/// Shared by the user-driven dismiss above and the daemon's automatic eviction
/// of old finished hooks, so both release exactly the same things.
pub fn teardown_hook_terminal(
    ws: &mut Workspace,
    terminal_id: &str,
    backend: &dyn TerminalBackend,
    terminals: &TerminalsRegistry,
    cx: &mut impl WorkspaceCx,
) {
    backend.kill(terminal_id);
    if let Some(monitor) = cx.hook_monitor() {
        monitor.cancel_by_terminal_id(terminal_id);
    }
    ws.cancel_pending_worktree_close(terminal_id);
    ws.remove_hook_terminal(terminal_id, cx);
    terminals.lock().remove(terminal_id);
}

/// How many finished hook terminals a project keeps before the oldest are
/// retired. Each one holds a scrollback grid in the daemon and in every client
/// mirroring it, so an unbounded list is a slow leak; a handful is enough to
/// still read what recently ran.
pub const MAX_FINISHED_HOOK_TERMINALS: usize = 5;

/// Retire finished hook terminals beyond [`MAX_FINISHED_HOOK_TERMINALS`].
///
/// Called after a hook reaches a terminal status. Skips anything still gating a
/// pending worktree close — that path removes the terminal itself once it
/// resolves, and tearing it down early would drop the gate.
pub fn evict_stale_hook_terminals(
    ws: &mut Workspace,
    project_id: &str,
    backend: &dyn TerminalBackend,
    terminals: &TerminalsRegistry,
    cx: &mut impl WorkspaceCx,
) {
    let stale = ws.finished_hook_terminals_to_evict(project_id, MAX_FINISHED_HOOK_TERMINALS);
    if stale.is_empty() {
        return;
    }
    let gated = ws.pending_worktree_close_terminal_ids();
    for terminal_id in stale {
        if gated.contains(&terminal_id) {
            continue;
        }
        teardown_hook_terminal(ws, &terminal_id, backend, terminals, cx);
    }
}

#[cfg(test)]
mod hook_action_tests {
    use super::{ActionResult, delete_project, dismiss_hook, remove_worktree_project, rerun_hook};
    use crate::workspace::focus::FocusManager;
    use crate::workspace::state::{
        HookTerminalEntry, HookTerminalStatus, LayoutNode, ProjectData, WindowState, Workspace,
        WorkspaceData,
    };
    use okena_core::theme::FolderColor;
    use okena_terminal::TerminalsRegistry;
    use okena_terminal::backend::{TerminalBackend, TerminalLaunchPlan};
    use okena_terminal::shell_config::ShellType;
    use okena_terminal::terminal::TerminalTransport;
    use okena_workspace::actions::worktree::{
        LinkedCheckout, WorktreeParentCandidate, WorktreePlacement,
    };
    use okena_workspace::context::WorkspaceCx;
    use okena_workspace::hook_monitor::{HookMonitor, HookStatus};
    use okena_workspace::hooks::HookRunner;
    use okena_workspace::settings::{AppSettings, HooksConfig};
    use std::collections::HashMap;
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::sync::{Arc, Mutex};

    #[derive(Default)]
    struct RecordingTransport {
        inputs: Mutex<Vec<(String, Vec<u8>)>>,
    }

    impl TerminalTransport for RecordingTransport {
        fn send_input(&self, terminal_id: &str, data: &[u8]) {
            self.inputs
                .lock()
                .unwrap()
                .push((terminal_id.to_string(), data.to_vec()));
        }

        fn resize(&self, _terminal_id: &str, _cols: u16, _rows: u16) {}

        fn uses_mouse_backend(&self) -> bool {
            false
        }
    }

    #[derive(Default)]
    pub(super) struct RecordingBackend {
        transport: Arc<RecordingTransport>,
        next_id: AtomicUsize,
        shells: Mutex<Vec<Option<ShellType>>>,
        plan_project_ids: Mutex<Vec<Option<String>>>,
        killed: Mutex<Vec<String>>,
        fail_create: AtomicBool,
    }

    impl TerminalBackend for RecordingBackend {
        fn transport(&self) -> Arc<dyn TerminalTransport> {
            self.transport.clone()
        }

        fn create_terminal(&self, _cwd: &str, shell: Option<&ShellType>) -> anyhow::Result<String> {
            self.shells.lock().unwrap().push(shell.cloned());
            if self.fail_create.load(Ordering::Relaxed) {
                anyhow::bail!("spawn failed");
            }
            let id = self.next_id.fetch_add(1, Ordering::Relaxed);
            Ok(format!("rerun-{id}"))
        }

        fn create_terminal_with_plan(
            &self,
            cwd: &str,
            plan: &TerminalLaunchPlan,
        ) -> anyhow::Result<String> {
            self.plan_project_ids
                .lock()
                .unwrap()
                .push(plan.project_id.clone());
            self.create_terminal(cwd, Some(&plan.route))
        }

        fn reconnect_terminal(
            &self,
            _terminal_id: &str,
            _cwd: &str,
            _shell: Option<&ShellType>,
        ) -> anyhow::Result<String> {
            unreachable!("tests do not reconnect terminals")
        }

        fn kill(&self, terminal_id: &str) {
            self.killed.lock().unwrap().push(terminal_id.to_string());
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

    struct TestCx {
        monitor: HookMonitor,
    }

    impl WorkspaceCx for TestCx {
        fn notify(&mut self) {}

        fn refresh_views(&mut self) {}

        fn hook_runner(&self) -> Option<HookRunner> {
            None
        }

        fn hook_monitor(&self) -> Option<HookMonitor> {
            Some(self.monitor.clone())
        }
    }

    fn workspace_with_hook_status(terminal_id: &str, status: HookTerminalStatus) -> Workspace {
        let mut hook_terminals = HashMap::new();
        hook_terminals.insert(
            terminal_id.to_string(),
            HookTerminalEntry {
                label: "on_project_open (Project p1)".to_string(),
                status,
                hook_type: "on_project_open".to_string(),
                command: "export OKENA_PROJECT_ID='p1'; echo test".to_string(),
                cwd: "/tmp/test".to_string(),
                finished_at: None,
            },
        );
        let project = ProjectData {
            space_id: okena_core::spaces::default_space_id(),
            id: "p1".to_string(),
            name: "Project p1".to_string(),
            path: "/tmp/test".to_string(),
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
            folder_color: FolderColor::default(),
            hooks: HooksConfig::default(),
            connection_id: None,
            service_terminals: HashMap::new(),
            agent_sessions: HashMap::new(),
            default_shell: None,
            hook_terminals,
            pinned: false,
            last_activity_at: None,
            is_creating: false,
            is_closing: false,
            creating_progress: None,
            verification_runs: Vec::new(),
        };
        Workspace::new(WorkspaceData {
            version: 1,
            agent_session_history: Default::default(),
            dismissed_worktree_paths: Vec::new(),
            projects: vec![project],
            project_order: vec!["p1".to_string()],
            service_panel_heights: HashMap::new(),
            hook_panel_heights: HashMap::new(),
            folders: Vec::new(),
            main_window: WindowState::default(),
            extra_windows: Vec::new(),
        })
    }

    fn workspace_with_hook(terminal_id: &str) -> Workspace {
        workspace_with_hook_status(terminal_id, HookTerminalStatus::Succeeded)
    }

    fn workspace_with_worktree_hook(terminal_id: &str) -> Workspace {
        let workspace = workspace_with_hook(terminal_id);
        let mut data = workspace.data().clone();
        data.projects[0].worktree_info = Some(crate::workspace::state::WorktreeMetadata {
            parent_project_id: "parent".to_string(),
            color_override: None,
            custom_name: false,
            main_repo_path: "/tmp/main".to_string(),
            worktree_path: "/tmp/test".to_string(),
            branch_name: "topic".to_string(),
        });
        Workspace::new(data)
    }

    #[test]
    fn rerun_hook_uses_completion_wrapper_and_records_fresh_execution() {
        let mut workspace = workspace_with_hook("old-hook");
        let backend = RecordingBackend::default();
        let terminals: TerminalsRegistry = Default::default();
        let monitor = HookMonitor::new();
        monitor.record_start(
            "on_project_open",
            "echo test",
            "Project p1",
            Some("old-hook".to_string()),
        );
        let mut cx = TestCx {
            monitor: monitor.clone(),
        };

        let result = rerun_hook(
            &mut workspace,
            "p1".to_string(),
            "old-hook".to_string(),
            &backend,
            &terminals,
            &mut cx,
        );

        assert!(matches!(result, ActionResult::Ok(_)));
        let entry = workspace
            .project("p1")
            .unwrap()
            .hook_terminals
            .get("rerun-0")
            .unwrap();
        assert_eq!(entry.status, HookTerminalStatus::Running);
        assert!(
            !workspace
                .project("p1")
                .unwrap()
                .hook_terminals
                .contains_key("old-hook")
        );
        assert!(backend.transport.inputs.lock().unwrap().is_empty());

        let shells = backend.shells.lock().unwrap();
        let ShellType::Custom { args, .. } = shells[0].as_ref().unwrap() else {
            panic!("rerun should use a completion-wrapped custom shell");
        };
        assert!(args.iter().any(|arg| arg.contains("__okena_hook_exit")));

        let history = monitor.history();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].terminal_id.as_deref(), Some("rerun-0"));
        assert!(matches!(history[0].status, HookStatus::Running));
        assert!(monitor.drain_pending_toasts().is_empty());
    }

    #[test]
    fn rerun_hook_launches_a_worktree_hook_under_its_main_project() {
        let mut workspace = workspace_with_worktree_hook("old-hook");
        let backend = RecordingBackend::default();
        let terminals: TerminalsRegistry = Default::default();
        let mut cx = TestCx {
            monitor: HookMonitor::new(),
        };

        let result = rerun_hook(
            &mut workspace,
            "p1".to_string(),
            "old-hook".to_string(),
            &backend,
            &terminals,
            &mut cx,
        );

        assert!(matches!(result, ActionResult::Ok(_)));
        assert_eq!(
            backend.plan_project_ids.lock().unwrap().as_slice(),
            [Some("parent".to_string())]
        );
    }

    #[test]
    fn rerun_hook_rejects_a_running_authoritative_execution() {
        let mut workspace = workspace_with_hook_status("running-hook", HookTerminalStatus::Running);
        let backend = RecordingBackend::default();
        let terminals: TerminalsRegistry = Default::default();
        let mut cx = TestCx {
            monitor: HookMonitor::new(),
        };

        let result = rerun_hook(
            &mut workspace,
            "p1".to_string(),
            "running-hook".to_string(),
            &backend,
            &terminals,
            &mut cx,
        );

        assert!(matches!(
            result,
            ActionResult::Err(message) if message == "hook is still running"
        ));
        assert!(backend.shells.lock().unwrap().is_empty());
        assert!(backend.killed.lock().unwrap().is_empty());
        assert!(
            workspace
                .project("p1")
                .unwrap()
                .hook_terminals
                .contains_key("running-hook")
        );
    }

    #[test]
    fn dismiss_hook_cancels_running_execution_before_removing_owner() {
        let mut workspace = workspace_with_hook("hook-1");
        let backend = RecordingBackend::default();
        let terminals: TerminalsRegistry = Default::default();
        let monitor = HookMonitor::new();
        monitor.record_start(
            "on_project_open",
            "echo test",
            "Project p1",
            Some("hook-1".to_string()),
        );
        let mut cx = TestCx {
            monitor: monitor.clone(),
        };

        let result = dismiss_hook(
            &mut workspace,
            "p1".to_string(),
            "hook-1".to_string(),
            &backend,
            &terminals,
            &mut cx,
        );

        assert!(matches!(result, ActionResult::Ok(None)));
        assert!(workspace.project("p1").unwrap().hook_terminals.is_empty());
        assert!(monitor.history().is_empty());
        assert!(monitor.drain_pending_toasts().is_empty());
        assert_eq!(backend.killed.lock().unwrap().as_slice(), ["hook-1"]);
    }

    #[test]
    fn rerun_spawn_failure_preserves_the_existing_hook_owner() {
        let mut workspace = workspace_with_hook("old-hook");
        let backend = RecordingBackend::default();
        backend.fail_create.store(true, Ordering::Relaxed);
        let terminals: TerminalsRegistry = Default::default();
        let monitor = HookMonitor::new();
        monitor.record_start(
            "on_project_open",
            "echo test",
            "Project p1",
            Some("old-hook".to_string()),
        );
        let mut cx = TestCx {
            monitor: monitor.clone(),
        };

        let result = rerun_hook(
            &mut workspace,
            "p1".to_string(),
            "old-hook".to_string(),
            &backend,
            &terminals,
            &mut cx,
        );

        assert!(matches!(result, ActionResult::Err(message) if message.contains("spawn failed")));
        assert!(
            workspace
                .project("p1")
                .unwrap()
                .hook_terminals
                .contains_key("old-hook")
        );
        assert!(backend.killed.lock().unwrap().is_empty());
        let history = monitor.history();
        assert!(matches!(history[0].status, HookStatus::SpawnError { .. }));
        assert!(matches!(history[1].status, HookStatus::Running));
    }

    #[test]
    fn delete_project_rejects_an_authoritative_close_in_progress() {
        let mut workspace = workspace_with_hook("hook-1");
        workspace.mark_closing_project_authoritative("p1");
        let mut focus_manager = FocusManager::default();
        let monitor = HookMonitor::new();
        let mut cx = TestCx { monitor };

        let checkout = workspace.project("p1").map(LinkedCheckout::resolve);
        let result = delete_project(
            &mut workspace,
            &mut focus_manager,
            "p1".to_string(),
            checkout,
            &AppSettings::default(),
            &mut cx,
        );

        assert!(matches!(
            result,
            ActionResult::Err(message) if message == "project is already being closed"
        ));
        assert!(workspace.project("p1").is_some());
    }

    #[test]
    fn deleting_a_worktree_row_dismisses_its_checkout_from_discovery() {
        let mut workspace = workspace_with_worktree_hook("hook-1");

        assert!(matches!(delete_p1(&mut workspace), ActionResult::Ok(_)));
        assert!(workspace.is_worktree_dismissed(std::path::Path::new("/tmp/test")));
    }

    #[test]
    fn deleting_a_plain_project_dismisses_nothing() {
        let mut workspace = workspace_with_hook("hook-1");

        assert!(matches!(delete_p1(&mut workspace), ActionResult::Ok(_)));
        assert!(workspace.data().dismissed_worktree_paths.is_empty());
    }

    #[test]
    fn a_checkout_resolved_for_an_older_path_is_refused() {
        let workspace = workspace_with_worktree_hook("hook-1");
        let checkout = workspace.project("p1").map(LinkedCheckout::resolve);
        let mut data = workspace.data().clone();
        data.projects[0]
            .worktree_info
            .as_mut()
            .unwrap()
            .worktree_path = "/tmp/moved".into();
        let mut workspace = Workspace::new(data);
        let mut cx = TestCx {
            monitor: HookMonitor::new(),
        };

        let result = delete_project(
            &mut workspace,
            &mut FocusManager::default(),
            "p1".to_string(),
            checkout,
            &AppSettings::default(),
            &mut cx,
        );

        assert!(matches!(
            result,
            ActionResult::Err(message) if message == "project changed while it was being deleted"
        ));
        assert!(workspace.project("p1").is_some());
        assert!(workspace.data().dismissed_worktree_paths.is_empty());
    }

    /// A repository with one commit and a linked worktree of it. Returns the
    /// fixture directory (remove it when done) and the worktree checkout.
    fn linked_worktree_fixture(name: &str) -> (std::path::PathBuf, std::path::PathBuf) {
        let git = |dir: &std::path::Path, args: &[&str]| {
            let output = std::process::Command::new("git")
                .current_dir(dir)
                .args(args)
                .output()
                .expect("run git");
            assert!(
                output.status.success(),
                "git {args:?} failed: {}",
                String::from_utf8_lossy(&output.stderr)
            );
        };
        let dir = std::env::temp_dir().join(format!("okena-dismiss-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let main = dir.join("main");
        std::fs::create_dir_all(main.join("packages/app")).expect("create repo dir");
        git(&main, &["init", "--initial-branch=main"]);
        git(&main, &["config", "user.email", "test@example.com"]);
        git(&main, &["config", "user.name", "Test"]);
        std::fs::write(main.join("packages/app/README.md"), b"hello").expect("write file");
        git(&main, &["add", "."]);
        git(&main, &["commit", "-m", "init"]);
        let worktree = dir.join("wt");
        git(
            &main,
            &["worktree", "add", worktree.to_str().unwrap(), "-b", "topic"],
        );
        let worktree = std::fs::canonicalize(&worktree).expect("canonicalize worktree");
        (dir, worktree)
    }

    fn delete_p1(workspace: &mut Workspace) -> ActionResult {
        let mut cx = TestCx {
            monitor: HookMonitor::new(),
        };
        let checkout = workspace.project("p1").map(LinkedCheckout::resolve);
        delete_project(
            workspace,
            &mut FocusManager::default(),
            "p1".to_string(),
            checkout,
            &AppSettings::default(),
            &mut cx,
        )
    }

    #[test]
    fn deleting_a_linked_worktree_added_as_a_plain_project_dismisses_its_checkout() {
        let (dir, worktree) = linked_worktree_fixture("plain");
        let mut data = workspace_with_hook("hook-1").data().clone();
        data.projects[0].path = worktree.to_string_lossy().into_owned();
        let mut workspace = Workspace::new(data);

        assert!(matches!(delete_p1(&mut workspace), ActionResult::Ok(_)));

        assert!(workspace.is_worktree_dismissed(&worktree));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn deleting_a_worktree_row_without_a_recorded_checkout_dismisses_the_checkout_root() {
        let (dir, worktree) = linked_worktree_fixture("subdir");
        let subdir = worktree.join("packages/app");
        let mut data = workspace_with_worktree_hook("hook-1").data().clone();
        data.projects[0].path = subdir.to_string_lossy().into_owned();
        data.projects[0]
            .worktree_info
            .as_mut()
            .unwrap()
            .worktree_path = String::new();
        let mut workspace = Workspace::new(data);

        assert!(matches!(delete_p1(&mut workspace), ActionResult::Ok(_)));

        assert!(workspace.is_worktree_dismissed(&worktree));
        assert!(!workspace.is_worktree_dismissed(&subdir));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn start_page_defers_every_pane_of_a_cloned_worktree_layout() {
        let (dir, checkout) = linked_worktree_fixture("multiple-panes");
        let main = dir.join("main");
        let mut data = workspace_with_hook("hook-1").data().clone();
        data.projects[0].path = main.to_string_lossy().into_owned();
        data.projects[0].layout = Some(LayoutNode::Tabs {
            active_tab: 1,
            children: vec![LayoutNode::new_terminal(), LayoutNode::new_terminal()],
        });
        let mut ws = Workspace::new(data);
        let mut cx = TestCx {
            monitor: HookMonitor::new(),
        };
        let cwd = checkout.to_str().unwrap();
        let settings = AppSettings::default();
        let project_id = ws
            .register_worktree_project(
                "p1",
                "multiple-panes",
                &main,
                cwd,
                cwd,
                &settings.hooks,
                crate::workspace::state::WindowId::Main,
                &mut cx,
            )
            .unwrap();
        ws.defer_initial_terminals(&project_id, &mut cx);
        let backend = RecordingBackend::default();
        let result = super::spawn_uninitialized_terminals(
            &mut ws,
            &project_id,
            &backend,
            &Default::default(),
            &settings,
            None,
            &mut cx,
        );
        assert!(matches!(result, ActionResult::Ok(_)));
        assert!(backend.shells.lock().unwrap().is_empty());
        let layout = ws.project(&project_id).unwrap().layout.as_ref().unwrap();
        let pages: Vec<_> = (0..2)
            .map(|i| layout.get_at_path(&[i]).unwrap().start_page().unwrap())
            .collect();
        assert!(pages.iter().all(|page| page.cwd == cwd));
        assert_ne!(pages[0].id, pages[1].id);
        let _ = std::fs::remove_dir_all(dir);
    }

    fn add_nesting(workspace: &mut Workspace, path: &std::path::Path) -> serde_json::Value {
        add_nesting_resolved(workspace, path, None)
    }

    fn add_nesting_resolved(
        workspace: &mut Workspace,
        path: &std::path::Path,
        resolved: Option<(Vec<WorktreeParentCandidate>, WorktreePlacement)>,
    ) -> serde_json::Value {
        let mut cx = TestCx {
            monitor: HookMonitor::new(),
        };
        let result = super::add_project_nesting_worktree(
            workspace,
            crate::workspace::state::WindowId::Main,
            "given name".to_string(),
            path.to_string_lossy().into_owned(),
            false,
            resolved,
            &RecordingBackend::default(),
            &TerminalsRegistry::default(),
            &AppSettings::default(),
            &mut cx,
        );
        let ActionResult::Ok(Some(reply)) = result else {
            panic!("expected a reply naming the new project");
        };
        reply
    }

    #[test]
    fn adding_a_linked_worktree_as_a_project_nests_it_under_its_main_checkout() {
        let (dir, worktree) = linked_worktree_fixture("nest-add");
        let main = std::fs::canonicalize(dir.join("main")).unwrap();
        let mut data = workspace_with_hook("hook-1").data().clone();
        data.projects[0].path = main.to_string_lossy().into_owned();
        let mut workspace = Workspace::new(data);

        let reply = add_nesting(&mut workspace, &worktree);
        assert_eq!(reply["parent_project_id"], "p1");
        assert!(reply.get("not_nested").is_none());
        let id = reply["project_id"].as_str().unwrap().to_string();
        let row = workspace.project(&id).unwrap();
        let metadata = row.worktree_info.as_ref().expect("a worktree row");
        assert_eq!(metadata.branch_name, "topic");
        assert_eq!(row.path, worktree.to_string_lossy());
        assert!(!reply["terminal_id"].is_null(), "it starts a terminal");
        assert!(workspace.project("p1").unwrap().worktree_ids.contains(&id));
        assert!(!workspace.data().project_order.contains(&id));

        // The main checkout itself is an ordinary project.
        let reply = add_nesting(&mut workspace, &main.join("packages/app"));
        assert!(reply.get("parent_project_id").is_none());
        assert!(reply.get("not_nested").is_none());
        let id = reply["project_id"].as_str().unwrap();
        assert!(workspace.project(id).unwrap().worktree_info.is_none());
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_placement_resolved_off_the_lock_is_used_only_while_its_candidates_hold() {
        let (dir, worktree) = linked_worktree_fixture("nest-resolved");
        let main = std::fs::canonicalize(dir.join("main")).unwrap();
        let mut data = workspace_with_hook("hook-1").data().clone();
        data.projects[0].path = main.to_string_lossy().into_owned();
        let mut workspace = Workspace::new(data);
        let stand_in = || WorktreePlacement::TopLevel {
            reason: "resolved off the lock".to_string(),
        };

        // Candidates unchanged: the resolved placement is used as it is.
        let current = workspace.worktree_parent_candidates();
        let reply = add_nesting_resolved(&mut workspace, &worktree, Some((current, stand_in())));
        assert_eq!(reply["not_nested"], "resolved off the lock");
        let id = reply["project_id"].as_str().unwrap().to_string();
        let mut cx = TestCx {
            monitor: HookMonitor::new(),
        };
        workspace.delete_project(
            &mut FocusManager::default(),
            &id,
            &HooksConfig::default(),
            &mut cx,
        );

        // Candidates changed since: it is worked out again under the lock.
        let reply = add_nesting_resolved(&mut workspace, &worktree, Some((Vec::new(), stand_in())));
        assert_eq!(reply["parent_project_id"], "p1");
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn a_linked_worktree_without_its_parent_project_is_added_top_level_with_the_reason() {
        let (dir, worktree) = linked_worktree_fixture("nest-orphan");
        let mut workspace = workspace_with_hook("hook-1");

        let reply = add_nesting(&mut workspace, &worktree);
        assert!(reply.get("parent_project_id").is_none());
        let reason = reply["not_nested"].as_str().expect("why it was not nested");
        assert!(reason.contains("no project"), "{reason}");
        let id = reply["project_id"].as_str().unwrap();
        let row = workspace.project(id).unwrap();
        assert!(row.worktree_info.is_none());
        assert_eq!(row.name, "given name");
        assert!(workspace.data().project_order.iter().any(|p| p == id));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn adding_a_discovered_worktree_honors_start_page_and_forgets_its_dismissal() {
        verify_discovered_worktree(false);
        verify_discovered_worktree(true);
    }

    fn verify_discovered_worktree(start_page: bool) {
        let (dir, worktree) = linked_worktree_fixture("track");
        let main = std::fs::canonicalize(dir.join("main")).unwrap();
        let mut data = workspace_with_hook("hook-1").data().clone();
        data.projects[0].path = main.to_string_lossy().into_owned();
        let mut workspace = Workspace::new(data);
        let worktree_path = worktree.to_string_lossy().into_owned();
        workspace.dismiss_worktree(&worktree_path);
        let mut cx = TestCx {
            monitor: HookMonitor::new(),
        };

        let backend = RecordingBackend::default();
        let result = super::add_discovered_worktree(
            &mut workspace,
            crate::workspace::state::WindowId::Main,
            "p1".to_string(),
            worktree_path,
            "topic".to_string(),
            start_page,
            &backend,
            &TerminalsRegistry::default(),
            &AppSettings::default(),
            &mut cx,
        );

        let ActionResult::Ok(Some(reply)) = result else {
            panic!("expected the new project in the reply");
        };
        let id = reply["project_id"].as_str().unwrap();
        let project = workspace.project(id).unwrap();
        let layout = project.layout.as_ref().unwrap();
        assert_eq!(layout.start_page().is_some(), start_page);
        assert_eq!(reply["terminal_id"].is_null(), start_page);
        assert_eq!(
            backend.shells.lock().unwrap().len(),
            usize::from(!start_page)
        );
        assert!(
            workspace
                .project("p1")
                .unwrap()
                .worktree_ids
                .iter()
                .any(|child| child == id)
        );
        assert!(!workspace.is_worktree_dismissed(&worktree));
        let _ = std::fs::remove_dir_all(dir);
    }

    #[test]
    fn remove_worktree_project_rejects_an_authoritative_close_in_progress() {
        let mut workspace = workspace_with_worktree_hook("hook-1");
        workspace.mark_closing_project_authoritative("p1");
        let mut focus_manager = FocusManager::default();
        let mut cx = TestCx {
            monitor: HookMonitor::new(),
        };

        let result = remove_worktree_project(
            &mut workspace,
            &mut focus_manager,
            "p1".to_string(),
            true,
            &AppSettings::default(),
            &mut cx,
        );

        assert!(matches!(
            result,
            ActionResult::Err(message) if message == "worktree is already closing"
        ));
        assert!(workspace.project("p1").is_some());
    }

    #[test]
    fn project_delete_cancels_owned_hook_executions_before_removal() {
        let mut workspace = workspace_with_hook("hook-1");
        let mut focus_manager = FocusManager::default();
        let monitor = HookMonitor::new();
        monitor.record_start(
            "on_project_open",
            "echo test",
            "Project p1",
            Some("hook-1".to_string()),
        );
        let mut cx = TestCx {
            monitor: monitor.clone(),
        };

        workspace.delete_project(&mut focus_manager, "p1", &HooksConfig::default(), &mut cx);

        assert!(workspace.project("p1").is_none());
        assert!(monitor.history().is_empty());
        assert!(monitor.drain_pending_toasts().is_empty());
    }
}

#[cfg(test)]
mod clone_project_tests {
    use super::{ActionResult, clone_project};
    use crate::workspace::state::{WindowId, WindowState, Workspace, WorkspaceData};
    use okena_terminal::TerminalsRegistry;
    use okena_workspace::context::WorkspaceCx;
    use okena_workspace::hook_monitor::HookMonitor;
    use okena_workspace::hooks::HookRunner;
    use okena_workspace::settings::AppSettings;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    struct TestCx;

    impl WorkspaceCx for TestCx {
        fn notify(&mut self) {}
        fn refresh_views(&mut self) {}
        fn hook_runner(&self) -> Option<HookRunner> {
            None
        }
        fn hook_monitor(&self) -> Option<HookMonitor> {
            None
        }
    }

    fn empty_workspace() -> Workspace {
        Workspace::new(WorkspaceData {
            version: 1,
            agent_session_history: Default::default(),
            dismissed_worktree_paths: Vec::new(),
            projects: vec![],
            project_order: vec![],
            service_panel_heights: HashMap::new(),
            hook_panel_heights: HashMap::new(),
            folders: vec![],
            main_window: WindowState::default(),
            extra_windows: Vec::new(),
        })
    }

    fn git(dir: &Path, args: &[&str]) {
        let output = Command::new("git")
            .current_dir(dir)
            // Never sign fixture commits: a global `commit.gpgsign = true`
            // sends every parallel test through one gpg-agent, which fails
            // some of them.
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

    /// A source repository with one commit, cloneable over a plain path URL.
    fn source_repo(fixture: &Path) -> PathBuf {
        let source = fixture.join("source");
        std::fs::create_dir_all(&source).expect("create source dir");
        git(&source, &["init", "--initial-branch=main"]);
        git(&source, &["config", "user.email", "test@example.com"]);
        git(&source, &["config", "user.name", "Test"]);
        std::fs::write(source.join("README.md"), b"hello").expect("write file");
        git(&source, &["add", "README.md"]);
        git(&source, &["commit", "-m", "init"]);
        source
    }

    fn fixture_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("okena-clone-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).expect("create fixture dir");
        dir
    }

    #[test]
    fn clone_project_checks_out_the_repo_and_registers_the_project() {
        let fixture = fixture_dir("ok");
        let source = source_repo(&fixture);
        let parent = fixture.join("parent");
        std::fs::create_dir_all(&parent).expect("create parent");

        let mut workspace = empty_workspace();
        let result = clone_project(
            &mut workspace,
            WindowId::Main,
            source.to_string_lossy().into_owned(),
            parent.to_string_lossy().into_owned(),
            "checkout".to_string(),
            "My Clone".to_string(),
            false,
            &super::hook_action_tests::RecordingBackend::default(),
            &TerminalsRegistry::default(),
            &AppSettings::default(),
            &mut TestCx,
        );

        if let ActionResult::Err(error) = &result {
            panic!("clone should succeed, got error: {error}");
        }
        assert!(
            parent.join("checkout/README.md").exists(),
            "working tree checked out"
        );
        let project = workspace
            .projects()
            .iter()
            .find(|p| p.name == "My Clone")
            .expect("project registered");
        assert_eq!(
            Path::new(&project.path),
            parent.join("checkout"),
            "project points at the checkout"
        );
        assert!(project.layout.is_some(), "terminal layout seeded");

        let _ = std::fs::remove_dir_all(&fixture);
    }

    #[test]
    fn clone_project_registers_nothing_when_the_clone_fails() {
        let fixture = fixture_dir("fail");
        let parent = fixture.join("parent");
        std::fs::create_dir_all(&parent).expect("create parent");

        let mut workspace = empty_workspace();
        let result = clone_project(
            &mut workspace,
            WindowId::Main,
            fixture.join("not-a-repo").to_string_lossy().into_owned(),
            parent.to_string_lossy().into_owned(),
            "checkout".to_string(),
            "My Clone".to_string(),
            false,
            &super::hook_action_tests::RecordingBackend::default(),
            &TerminalsRegistry::default(),
            &AppSettings::default(),
            &mut TestCx,
        );

        assert!(matches!(result, ActionResult::Err(_)));
        assert!(workspace.projects().is_empty(), "no row left behind");

        let _ = std::fs::remove_dir_all(&fixture);
    }

    #[test]
    fn clone_project_rejects_a_directory_name_that_escapes_the_parent() {
        let mut workspace = empty_workspace();
        let result = clone_project(
            &mut workspace,
            WindowId::Main,
            "https://example.com/repo.git".to_string(),
            "/tmp".to_string(),
            "../escape".to_string(),
            "Escape".to_string(),
            false,
            &super::hook_action_tests::RecordingBackend::default(),
            &TerminalsRegistry::default(),
            &AppSettings::default(),
            &mut TestCx,
        );

        // Rejected before any network access, so the test never touches git.
        assert!(matches!(result, ActionResult::Err(_)));
        assert!(workspace.projects().is_empty());
    }
}

#[cfg(all(test, feature = "gpui"))]
mod set_show_in_overview_tests {
    use super::{ActionResult, apply_set_project_show_in_overview};
    use crate::workspace::settings::HooksConfig;
    use crate::workspace::state::{ProjectData, WindowId, WindowState, Workspace, WorkspaceData};
    use gpui::AppContext as _;
    use okena_core::theme::FolderColor;
    use std::collections::HashMap;

    fn make_workspace_data() -> WorkspaceData {
        WorkspaceData {
            version: 1,
            agent_session_history: Default::default(),
            dismissed_worktree_paths: Vec::new(),
            projects: vec![],
            project_order: vec![],
            service_panel_heights: HashMap::new(),
            hook_panel_heights: HashMap::new(),
            folders: vec![],
            main_window: WindowState::default(),
            extra_windows: Vec::new(),
        }
    }

    fn make_project(id: &str) -> ProjectData {
        ProjectData {
            space_id: okena_core::spaces::default_space_id(),
            id: id.to_string(),
            name: format!("Project {}", id),
            path: "/tmp/test".to_string(),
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
            folder_color: FolderColor::default(),
            hooks: HooksConfig::default(),
            connection_id: None,
            service_terminals: HashMap::new(),
            agent_sessions: Default::default(),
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

    #[gpui::test]
    fn apply_set_project_show_in_overview_reads_hidden_set(cx: &mut gpui::TestAppContext) {
        // The action's visibility decision must read from the targeted
        // window's hidden_project_ids. This fixture starts with p1 hidden in
        // main; the action says `show: true`, so the helper toggles,
        // clearing main's hidden set.
        let mut data = make_workspace_data();
        data.projects = vec![make_project("p1")];
        data.project_order = vec!["p1".to_string()];
        data.main_window.hidden_project_ids.insert("p1".to_string());
        let workspace = cx.new(|_cx| Workspace::new(data));

        workspace.update(cx, |ws: &mut Workspace, cx| {
            let mut fm = crate::workspace::focus::FocusManager::new();
            let result =
                apply_set_project_show_in_overview(ws, &mut fm, WindowId::Main, "p1", true, cx);
            assert!(matches!(result, ActionResult::Ok(_)));
        });

        workspace.read_with(cx, |ws: &Workspace, _cx| {
            assert!(
                !ws.data().main_window.hidden_project_ids.contains("p1"),
                "action should have toggled main's hidden set off"
            );
        });
    }

    #[gpui::test]
    fn apply_set_project_show_in_overview_unknown_project_errs(cx: &mut gpui::TestAppContext) {
        let workspace = cx.new(|_cx| Workspace::new(make_workspace_data()));
        workspace.update(cx, |ws: &mut Workspace, cx| {
            let mut fm = crate::workspace::focus::FocusManager::new();
            let result = apply_set_project_show_in_overview(
                ws,
                &mut fm,
                WindowId::Main,
                "missing",
                true,
                cx,
            );
            assert!(matches!(result, ActionResult::Err(_)));
        });
    }

    #[gpui::test]
    fn apply_set_project_show_in_overview_targets_extra_when_window_id_extra(
        cx: &mut gpui::TestAppContext,
    ) {
        // PRD user story 27 / slice 05 cri 13: a remote-bridge action issued
        // while an extra window has OS focus must mutate that extra's
        // per-window hidden set, not main's. The extra starts with p1 hidden
        // (mirrors the spawn snapshot semantic where every project is hidden
        // in a fresh extra); the action says `show: true`, so the helper
        // toggles only on the extra. Main's hidden set must remain empty.
        let mut data = make_workspace_data();
        data.projects = vec![make_project("p1")];
        data.project_order = vec!["p1".to_string()];
        let mut extra = WindowState::default();
        extra.hidden_project_ids.insert("p1".to_string());
        let extra_id = extra.id;
        data.extra_windows = vec![extra];
        let workspace = cx.new(|_cx| Workspace::new(data));

        workspace.update(cx, |ws: &mut Workspace, cx| {
            let mut fm = crate::workspace::focus::FocusManager::new();
            let result = apply_set_project_show_in_overview(
                ws,
                &mut fm,
                WindowId::Extra(extra_id),
                "p1",
                true,
                cx,
            );
            assert!(matches!(result, ActionResult::Ok(_)));
        });

        workspace.read_with(cx, |ws: &Workspace, _cx| {
            let extra_state = ws
                .data()
                .window(WindowId::Extra(extra_id))
                .expect("extra still tracked");
            assert!(
                !extra_state.hidden_project_ids.contains("p1"),
                "action should have toggled the targeted extra's hidden set off",
            );
            assert!(
                ws.data().main_window.hidden_project_ids.is_empty(),
                "main's hidden set must stay untouched when routing to an extra",
            );
        });
    }

    #[gpui::test]
    fn apply_set_project_show_in_overview_extra_hide_inserts_only_on_extra(
        cx: &mut gpui::TestAppContext,
    ) {
        // The reverse direction: project visible in both main + extra,
        // action says `show: false` against the extra. Extra's hidden set
        // gains p1; main stays unchanged.
        let mut data = make_workspace_data();
        data.projects = vec![make_project("p1")];
        data.project_order = vec!["p1".to_string()];
        let extra = WindowState::default();
        let extra_id = extra.id;
        data.extra_windows = vec![extra];
        let workspace = cx.new(|_cx| Workspace::new(data));

        workspace.update(cx, |ws: &mut Workspace, cx| {
            let mut fm = crate::workspace::focus::FocusManager::new();
            let result = apply_set_project_show_in_overview(
                ws,
                &mut fm,
                WindowId::Extra(extra_id),
                "p1",
                false,
                cx,
            );
            assert!(matches!(result, ActionResult::Ok(_)));
        });

        workspace.read_with(cx, |ws: &Workspace, _cx| {
            let extra_state = ws.data().window(WindowId::Extra(extra_id)).unwrap();
            assert!(extra_state.hidden_project_ids.contains("p1"));
            assert!(ws.data().main_window.hidden_project_ids.is_empty());
        });
    }
}
